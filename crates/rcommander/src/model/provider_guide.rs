//! Model bridge to the dynamic Setup Guide tree, staged diagnostics and typed repairs (2B).
//!
//! All read methods are passive: they inspect saved configuration, installed manifests, model
//! metadata, local files and previously recorded evidence. Active checks go through
//! `start_provider_verification` / `poll_provider_verification` in `provider_verification_job`.

use super::Model;
use rc_core::config::Settings;
use rc_core::model_catalog::{ModelCatalog, ModelProfile};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_runtime::configuration::{ApplyReceipt, ConfigError};
use rc_runtime::provider_diagnostics::{
    self, DiagnosticEnvironment, ProviderDiagnosis, RepairProposal, StrataSurface,
};
use rc_runtime::provider_inspection::CredentialAvailability;
use rc_runtime::provider_setup::{self, GuideTree};
use std::collections::BTreeMap;
use std::path::Path;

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

    fn guide_credentials(&self) -> BTreeMap<String, CredentialAvailability> {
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
        let mut environment = DiagnosticEnvironment::default();
        if connection.kind == ProviderKind::LocalMaxxer {
            if let Some(executable) = connection.executable_path() {
                environment.executable_exists = Some(Path::new(executable).is_file());
            }
            if let Some(directory) = connection.models_directory() {
                let path = Path::new(directory);
                environment.models_directory_exists = Some(path.is_dir());
                if path.is_dir() {
                    environment.recognized_models_in_directory =
                        Some(count_recognized_models(path));
                }
            }
            if connection.executable_path().is_none()
                && let Some(found) = rc_core::providers::default_localmaxxer_executable()
                && found.is_file()
            {
                environment.suggested_executable = Some(found.to_string_lossy().to_string());
            }
            if connection.models_directory().is_none()
                && let Some(found) = rc_core::providers::default_localmaxxer_models_dir()
                && found.is_dir()
            {
                environment.suggested_models_directory = Some(found.to_string_lossy().to_string());
            }
        }
        if matches!(
            connection.kind,
            ProviderKind::Ollama | ProviderKind::Strata | ProviderKind::LlamaCpp
        ) {
            environment.suggested_endpoint = Some(connection.kind.default_url().to_string());
        }
        environment.strata_surface = self
            .provider_surfaces
            .borrow()
            .get(&connection.id)
            .copied()
            .map(|surface| match surface {
                rc_llm::ProviderSurface::DirectEngine => StrataSurface::DirectEngine,
                rc_llm::ProviderSurface::DesktopHost => StrataSurface::DesktopHost,
            });
        if let Some(model) = model {
            environment.selected_model = Some(model.id.clone());
            environment.context_architectural_max = model.reported_context_tokens();
            environment.context_configured_max = model.context_tokens;
            environment.price_known = if model.price_class.is_some()
                || model.prices.input.is_some()
                || model.prices.cached_input.is_some()
                || model.prices.output.is_some()
            {
                Some(true)
            } else {
                None
            };
        }
        if connection.definition_id.is_some() && model.is_none() {
            // A static definition's declared identifiers are legitimate manual-model candidates.
            environment.suggested_manual_model = connection.manual_models.first().cloned();
        } else if let Some(model) = model
            && model.model_id.trim().is_empty()
        {
            environment.suggested_manual_model = connection.manual_models.first().cloned();
        }
        let snapshot = rc_runtime::resource_coordination::ResourceSnapshot::measure();
        environment.ram_available_bytes = snapshot.ram_available_bytes;
        environment.vram_available_bytes = snapshot.vram_available_bytes;
        environment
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
            if let Err(error) = self.settings.agent.model_catalog.validate() {
                return Err(ConfigError::InvalidValue(format!("{error:?}")));
            }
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

fn count_recognized_models(directory: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            let path = entry.path();
            if path.is_file() {
                let extension = path
                    .extension()
                    .and_then(|value| value.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                matches!(
                    extension.as_str(),
                    "gguf" | "safetensors" | "bin" | "pt" | "pth" | "onnx"
                )
            } else {
                false
            }
        })
        .count()
}

#[allow(dead_code)]
fn _keep_types(_: &Settings, _: &ModelCatalog) {}
