//! Model bridge to the dynamic Setup Guide tree, staged diagnostics and typed repairs (2B).
//!
//! All read methods are passive: they inspect saved configuration, installed manifests, model
//! metadata, local files and previously recorded evidence. Active checks go through
//! `start_provider_verification` / `poll_provider_verification` in `provider_verification_job`.

use super::Model;
use rc_core::config::Settings;
use rc_core::model_catalog::{ModelCatalog, ModelProfile};
use rc_core::providers::ProviderConnection;
use rc_runtime::configuration::{ApplyReceipt, ConfigError};
use rc_runtime::provider_diagnostics::{
    self, DiagnosticEnvironment, ProviderDiagnosis, RepairProposal, StrataSurface,
};
use rc_runtime::provider_inspection::CredentialAvailability;
use rc_runtime::provider_setup::{self, GuideTree};
use std::collections::BTreeMap;

impl Model {
    /// The current measured snapshot, or a test's deterministic fixture snapshot.
    pub fn resource_snapshot(&self) -> rc_runtime::resource_coordination::ResourceSnapshot {
        self.resource_snapshot_override
            .clone()
            .unwrap_or_else(rc_runtime::resource_coordination::ResourceSnapshot::measure)
    }

    /// Queue/admission clock in Unix seconds; tests can freeze it.
    pub fn resource_now_seconds(&self) -> u64 {
        self.resource_clock_override
            .unwrap_or_else(rc_runtime::resource_coordination::now_seconds)
    }

    pub(crate) fn provider_definition_dirs(&self) -> Vec<std::path::PathBuf> {
        vec![
            crate::paths::providers_dir(),
            self.config_dir().join("providers"),
        ]
    }

    pub(crate) fn guide_credentials(&self) -> BTreeMap<String, CredentialAvailability> {
        self.settings
            .agent
            .model_catalog
            .connections
            .iter()
            .map(|connection| {
                (
                    connection.id.clone(),
                    self.credential_availability(connection),
                )
            })
            .collect()
    }

    /// Build the dynamic Guide tree passively. Opening or searching it never contacts a provider,
    /// starts an engine, loads a model or changes configuration.
    pub fn provider_guide_tree(&self) -> GuideTree {
        let credentials = self.guide_credentials();
        let definition_dirs = self.provider_definition_dirs();
        let evidence_path = self.provider_evidence_path();
        let plugin_root = self.plugin_dir();
        provider_setup::build_guide_tree(
            &self.settings,
            &self.settings.plugins,
            &plugin_root,
            &definition_dirs,
            crate::VERSION,
            Some(&evidence_path),
            &credentials,
            chrono::Local::now().timestamp(),
        )
    }

    pub fn provider_connection(&self, connection_id: &str) -> Option<ProviderConnection> {
        self.settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .cloned()
    }

    pub fn provider_models_for(&self, connection_id: &str) -> Vec<ModelProfile> {
        self.settings
            .agent
            .model_catalog
            .models
            .iter()
            .filter(|model| model.connection_id == connection_id)
            .cloned()
            .collect()
    }

    fn model_profile(&self, model_id: Option<&str>) -> Option<ModelProfile> {
        let wanted = model_id?;
        self.settings
            .agent
            .model_catalog
            .models
            .iter()
            .find(|model| model.id == wanted || model.model_id == wanted)
            .cloned()
    }

    /// Passive diagnostic facts. Unknown figures stay `None`; no network or process start here.
    pub fn provider_diagnostic_environment(
        &self,
        connection: &ProviderConnection,
        model: Option<&ModelProfile>,
    ) -> DiagnosticEnvironment {
        let strata_surface = self
            .provider_surfaces
            .borrow()
            .get(&connection.id)
            .copied()
            .map(|surface| match surface {
                rc_llm::ProviderSurface::DirectEngine => StrataSurface::DirectEngine,
                rc_llm::ProviderSurface::DesktopHost => StrataSurface::DesktopHost,
            });
        let snapshot = self.resource_snapshot();
        provider_diagnostics::passive_diagnostic_environment(
            connection,
            model,
            strata_surface,
            &snapshot,
        )
    }

    /// Passive staged diagnosis for one connection and optional model/model selector.
    pub fn provider_diagnosis(
        &self,
        connection_id: &str,
        model_id: Option<&str>,
    ) -> Result<ProviderDiagnosis, String> {
        let connection = self
            .provider_connection(connection_id)
            .ok_or_else(|| format!("no provider connection named '{connection_id}'"))?;
        let model = self.model_profile(model_id);
        let credential = self.credential_availability(&connection);
        let report = self.provider_capability_inspection(connection_id, model_id)?;
        let environment = self.provider_diagnostic_environment(&connection, model.as_ref());
        Ok(provider_diagnostics::diagnose_provider(
            &self.settings,
            &connection,
            &report,
            credential,
            model.as_ref(),
            &environment,
        ))
    }

    /// Passive diagnosis plus deterministic repair proposals.
    pub fn provider_repairs(
        &self,
        connection_id: &str,
        model_id: Option<&str>,
    ) -> Result<(ProviderDiagnosis, Vec<RepairProposal>), String> {
        let connection = self
            .provider_connection(connection_id)
            .ok_or_else(|| format!("no provider connection named '{connection_id}'"))?;
        let model = self.model_profile(model_id);
        let credential = self.credential_availability(&connection);
        let report = self.provider_capability_inspection(connection_id, model_id)?;
        let environment = self.provider_diagnostic_environment(&connection, model.as_ref());
        let diagnosis = provider_diagnostics::diagnose_provider(
            &self.settings,
            &connection,
            &report,
            credential,
            model.as_ref(),
            &environment,
        );
        let repairs = provider_diagnostics::propose_repairs(
            &self.settings,
            &connection,
            &diagnosis,
            model.as_ref(),
            &environment,
        );
        Ok((diagnosis, repairs))
    }

    /// Apply one reviewed repair through the shared configuration proposal/apply contract.
    /// Stale proposals are refused without any change. Wallet/settings repairs open the existing
    /// native flow and change nothing themselves.
    pub fn apply_provider_repair(
        &mut self,
        repair: &RepairProposal,
    ) -> Result<Option<ApplyReceipt>, ConfigError> {
        if repair.config_patch.is_none() {
            match repair.kind {
                rc_runtime::provider_diagnostics::RepairKind::OpenWallet => {
                    let _ = self.open_wallet_dialog(Some("setup.wallet.reason"));
                }
                rc_runtime::provider_diagnostics::RepairKind::OpenSettings => {
                    let _ = self.open_options_on(crate::model::dialogs::OptionsTab::Models);
                }
                _ => {}
            }
            self.setup_guide.message = self.t("setup.repair.action_only").to_string();
            return Ok(None);
        }
        let receipt = provider_diagnostics::apply_repair(&mut self.settings, repair)?;
        if let Some(receipt) = receipt {
            let _ = self.reload_quota_ledger();
            // `configuration::apply` already re-checks that the change introduced no new
            // catalogue finding while keeping unrelated pre-existing findings untouched.
            self.refresh_chat_context_indicator();
            self.mark_settings_dirty();
            self.setup_guide.receipt = Some(receipt.clone());
            if !self
                .setup_guide
                .completed
                .contains(&repair.kind.code().to_string())
            {
                self.setup_guide
                    .completed
                    .push(repair.kind.code().to_string());
            }
            self.setup_guide.message = self.t("setup.repair.applied").to_string();
            return Ok(Some(receipt));
        }
        Ok(None)
    }

    /// Revert the last applied repair/configuration proposal through the same receipt contract.
    pub fn revert_provider_repair(&mut self) -> Result<(), ConfigError> {
        let Some(mut receipt) = self.setup_guide.receipt.take() else {
            return Ok(());
        };
        match provider_diagnostics::revert_repair(&mut self.settings, &mut receipt) {
            Ok(()) => {
                let _ = self.reload_quota_ledger();
                self.refresh_chat_context_indicator();
                self.mark_settings_dirty();
                self.setup_guide.message = self.t("setup.repair.reverted").to_string();
                Ok(())
            }
            Err(error) => {
                self.setup_guide.receipt = Some(receipt);
                self.setup_guide.message = error.to_string();
                Err(error)
            }
        }
    }

    /// Refresh the cached inspection after a local configuration change without network access.
    pub fn refresh_provider_views_after_change(&mut self) {
        self.refresh_chat_context_indicator();
        let _ = self.reload_quota_ledger();
    }
}

#[allow(dead_code)]
fn _keep_types(_: &Settings, _: &ModelCatalog) {}
