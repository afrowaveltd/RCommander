//! Desktop Bootstrap Agent wizard bridge (BA.1–BA.3): read-only inventory,
//! deterministic recommendation, reviewed proposal and honest verification.

use crate::model::Model;
use rc_runtime::bootstrap::Workload;
use rc_runtime::bootstrap::{
    BootstrapRuntime, BootstrapWizard, InstalledModel, RecommendationOutcome, SetupMode,
    SetupProposal, SystemInventory, VerificationResult, WizardStep, collect_inventory, recommend,
    starter_catalogue,
};

pub struct HfBootstrapUi {
    pub wizard: BootstrapWizard,
    pub visible: bool,
    pub approved: bool,
    pub approved_proposal: Option<SetupProposal>,
    pub message: Option<String>,
    pub error: Option<String>,
}

impl Default for HfBootstrapUi {
    fn default() -> Self {
        Self {
            wizard: BootstrapWizard::new(),
            visible: false,
            approved: false,
            approved_proposal: None,
            message: None,
            error: None,
        }
    }
}

impl Model {
    pub(crate) fn hf_bootstrap_reset_identity(&mut self) {
        self.hf_bootstrap = HfBootstrapUi::default();
    }

    /// Read-only inventory plus installed models from the configured libraries.
    pub fn hf_bootstrap_inventory(&mut self) {
        let mut inventory = {
            #[cfg(test)]
            if let Some(fixture) = self.hf_bootstrap_inventory_override.clone() {
                fixture
            } else {
                collect_inventory()
            }
            #[cfg(not(test))]
            collect_inventory()
        };
        if let Ok((views, _)) = self.hf_storage_libraries() {
            for view in views {
                for model in view.models {
                    inventory.existing_models.push(InstalledModel {
                        name: model.relative_path.clone(),
                        runtime: BootstrapRuntime::LlamaCpp,
                        size_bytes: Some(model.size),
                    });
                }
            }
        }
        self.hf_bootstrap.wizard.set_inventory(inventory);
        self.hf_bootstrap.approved = false;
        self.hf_bootstrap.approved_proposal = None;
        self.hf_bootstrap.error = None;
        self.hf_bootstrap.message = Some("bootstrap.status.inventoried".into());
    }

    pub fn hf_bootstrap_set_mode(&mut self, mode: SetupMode) {
        self.hf_bootstrap.wizard.set_mode(mode);
        self.hf_bootstrap.approved = false;
    }

    pub fn hf_bootstrap_set_workload(&mut self, workload: Workload) {
        self.hf_bootstrap.wizard.set_workload(workload);
        self.hf_bootstrap.approved = false;
    }

    pub fn hf_bootstrap_select_candidate(&mut self, id: &str) -> Result<(), String> {
        let result = self.hf_bootstrap.wizard.select_candidate(id);
        if result.is_err() {
            self.hf_bootstrap.error = Some("bootstrap.err.candidate_does_not_fit".into());
        } else {
            self.hf_bootstrap.error = None;
            self.hf_bootstrap.approved = false;
            self.hf_bootstrap.approved_proposal = None;
        }
        result
    }

    pub fn hf_bootstrap_build_proposal(&mut self) -> Result<SetupProposal, String> {
        match self.hf_bootstrap.wizard.build_proposal() {
            Ok(proposal) => {
                self.hf_bootstrap.error = None;
                Ok(proposal)
            }
            Err(key) => {
                self.hf_bootstrap.error = Some(key.clone());
                Err(key)
            }
        }
    }

    /// Owner approval of the reviewed proposal. Nothing is executed here; the
    /// following actions are the ordinary HF review/helper requests.
    pub fn hf_bootstrap_approve(&mut self) -> Result<SetupProposal, String> {
        let owner = self.hf_owner();
        match self.hf_bootstrap.wizard.approve(&owner) {
            Ok(proposal) => {
                self.hf_bootstrap.approved = true;
                self.hf_bootstrap.approved_proposal = Some(proposal.clone());
                self.hf_bootstrap.message = Some("bootstrap.status.approved".into());
                self.hf_bootstrap.error = None;
                Ok(proposal)
            }
            Err(key) => {
                self.hf_bootstrap.error = Some(key.clone());
                Err(key)
            }
        }
    }

    /// Open the ordinary Hugging Face browser prefilled with the chosen repo;
    /// the user still sees the normal licence/size/storage review before download.
    pub fn hf_bootstrap_open_in_browser(&mut self) -> Result<(), String> {
        let candidate = self
            .hf_bootstrap
            .approved_proposal
            .as_ref()
            .map(|proposal| proposal.candidate.clone())
            .or_else(|| match &self.hf_bootstrap.wizard.outcome {
                Some(RecommendationOutcome::Ready(recommendation)) => {
                    Some(recommendation.candidate.clone())
                }
                _ => None,
            })
            .ok_or_else(|| "bootstrap.err.no_candidate".to_string())?;
        self.hf_browser.query = candidate.repo_id;
        self.open_hf_browser();
        self.hf_bootstrap.message = Some("bootstrap.status.opened_browser".into());
        Ok(())
    }

    /// Record verification only from a real local probe/prompt already observed.
    pub fn hf_bootstrap_verify(&mut self) -> Result<(), String> {
        if let Some(loaded) = self.hf_llama.loaded.clone()
            && let Some(telemetry) = self.hf_llama.telemetry.clone()
            && telemetry.answer_tokens.is_some_and(|tokens| tokens > 0)
        {
            let ok = !self.hf_llama.streaming_text.is_empty() || self.hf_llama.reply.is_some();
            let result = VerificationResult {
                ok,
                runtime: BootstrapRuntime::LlamaCpp,
                model: Some(loaded.model.clone()),
                backend: loaded.gpu_used.clone().unwrap_or_else(|| "cpu".into()),
                tokens_per_second_tenths: telemetry
                    .tokens_per_second
                    .map(|speed| (speed * 10.0).round() as u64),
                first_token_ms: telemetry.first_token_ms,
                detail_key: if ok {
                    "bootstrap.status.verified".into()
                } else {
                    "bootstrap.err.verify_incomplete".into()
                },
            };
            self.hf_bootstrap.wizard.record_verification(result);
            self.hf_bootstrap.message = Some("bootstrap.status.verified".into());
            self.hf_bootstrap.error = None;
            return Ok(());
        }
        if let Some(binding) = self
            .hf_register
            .bindings
            .iter()
            .find(|binding| binding.last_test.as_ref().is_some_and(|test| test.ok))
            .cloned()
        {
            let tokens_per_second_tenths = binding
                .last_benchmark
                .as_ref()
                .and_then(|probe| probe.answer_tokens_per_second_tenths);
            let result = VerificationResult {
                ok: true,
                runtime: match binding.runtime {
                    rc_huggingface::gguf::RuntimeKind::Ollama => BootstrapRuntime::Ollama,
                    rc_huggingface::gguf::RuntimeKind::LlamaCpp => BootstrapRuntime::LlamaCpp,
                    rc_huggingface::gguf::RuntimeKind::Strata => BootstrapRuntime::Strata,
                },
                model: Some(binding.registered_model.clone()),
                backend: "cpu-or-engine-reported".into(),
                tokens_per_second_tenths,
                first_token_ms: None,
                detail_key: "bootstrap.status.verified".into(),
            };
            self.hf_bootstrap.wizard.record_verification(result);
            self.hf_bootstrap.message = Some("bootstrap.status.verified".into());
            self.hf_bootstrap.error = None;
            return Ok(());
        }
        self.hf_bootstrap.error = Some("bootstrap.err.verify_not_ready".into());
        Err("bootstrap.err.verify_not_ready".into())
    }

    pub fn hf_bootstrap_skip(&mut self) {
        self.hf_bootstrap.wizard.skip();
        self.hf_bootstrap.approved = false;
        self.hf_bootstrap.approved_proposal = None;
        self.hf_bootstrap.message = Some("bootstrap.status.skipped_no_changes".into());
        self.hf_bootstrap.error = None;
    }

    /// Catalogue alternatives offered by the deterministic starter list.
    pub fn hf_bootstrap_candidates(&self) -> Vec<rc_runtime::bootstrap::ModelCandidate> {
        starter_catalogue()
    }

    /// Recompute the outcome for the current mode/workload without new inventory.
    pub fn hf_bootstrap_refresh(&mut self) {
        if let Some(inventory) = self.hf_bootstrap.wizard.inventory.clone() {
            let outcome = recommend(
                &inventory,
                &starter_catalogue(),
                self.hf_bootstrap.wizard.mode,
                self.hf_bootstrap.wizard.workload,
            );
            self.hf_bootstrap.wizard.outcome = Some(outcome);
            self.hf_bootstrap.wizard.step = WizardStep::Recommendation;
            self.hf_bootstrap.approved = false;
            self.hf_bootstrap.approved_proposal = None;
        }
    }
}

/// Helper for tests and diagnostics: a compact summary of a recommendation.
pub fn recommendation_is_ready(outcome: &Option<RecommendationOutcome>) -> bool {
    matches!(outcome, Some(RecommendationOutcome::Ready(_)))
}

/// Public read-only inventory helper for the UI refresh action.
pub fn collected_inventory() -> SystemInventory {
    collect_inventory()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_huggingface::gguf::RuntimeKind as HfRuntime;
    use rc_huggingface::register::{BINDING_STORE_VERSION, RuntimeBinding};
    use rc_runtime::bootstrap::{CpuInfo, DiskInfo, RuntimePresence};

    fn inventory() -> SystemInventory {
        SystemInventory {
            os: "linux".into(),
            arch: "x86_64".into(),
            os_version: Some("Fixture".into()),
            cpu: CpuInfo {
                model: Some("Fixture CPU".into()),
                physical_cores: Some(4),
                logical_cores: Some(8),
                features: vec!["avx2".into()],
            },
            ram_total: Some(16 * 1024 * 1024 * 1024),
            ram_available: Some(8 * 1024 * 1024 * 1024),
            gpus: vec![],
            disks: vec![DiskInfo {
                mount: "/home".into(),
                label: "Disk".into(),
                total: Some(500 * 1024 * 1024 * 1024),
                available: Some(200 * 1024 * 1024 * 1024),
                removable: false,
            }],
            runtimes: vec![
                RuntimePresence {
                    runtime: BootstrapRuntime::LlamaCpp,
                    present: true,
                    version: None,
                    path: None,
                    installed_models: 0,
                    note: None,
                },
                RuntimePresence {
                    runtime: BootstrapRuntime::Ollama,
                    present: false,
                    version: None,
                    path: None,
                    installed_models: 0,
                    note: None,
                },
                RuntimePresence {
                    runtime: BootstrapRuntime::Strata,
                    present: false,
                    version: None,
                    path: None,
                    installed_models: 0,
                    note: None,
                },
            ],
            existing_models: vec![],
            proxy_configured: false,
            offline: None,
            unknowns: vec![],
        }
    }

    #[test]
    fn wizard_bridge_runs_without_model_approves_without_side_effects_and_verifies_honestly() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfg");
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(config.clone());
        model.hf_bootstrap_inventory_override = Some(inventory());
        model.hf_bootstrap_inventory();
        assert!(recommendation_is_ready(&model.hf_bootstrap.wizard.outcome));
        let RecommendationOutcome::Ready(recommendation) =
            model.hf_bootstrap.wizard.outcome.clone().unwrap()
        else {
            panic!("ready")
        };
        assert_eq!(recommendation.candidate.id, "smollm2-360m-q4");
        assert!(!recommendation.needs_runtime_install);
        model
            .hf_bootstrap_select_candidate("qwen2.5-0.5b-q4")
            .unwrap();
        let proposal = model.hf_bootstrap_build_proposal().unwrap();
        assert_eq!(proposal.candidate.id, "qwen2.5-0.5b-q4");
        assert_eq!(model.hf_bootstrap.wizard.step, WizardStep::Proposal);
        // Verification before any real local probe is refused.
        assert_eq!(
            model.hf_bootstrap_verify().unwrap_err(),
            "bootstrap.err.verify_not_ready"
        );
        let approved = model.hf_bootstrap_approve().unwrap();
        assert_eq!(
            approved.version,
            rc_runtime::bootstrap::BOOTSTRAP_PROPOSAL_VERSION
        );
        // Approving builds only a typed proposal; no runtime or model file was written.
        assert!(!config.join("models").exists());
        assert!(!config.join("llama-runtime").exists());
        model.hf_bootstrap_open_in_browser().unwrap();
        assert_eq!(model.hf_browser.query, "Qwen/Qwen2.5-0.5B-Instruct-GGUF");
        assert!(model.show_hf_browser);

        // A successful recorded local test from the register bridge verifies setup.
        model.hf_register.bindings.push(RuntimeBinding {
            version: BINDING_STORE_VERSION,
            id: "hfb-test".into(),
            owner: model.hf_owner(),
            repo_id: "org/model".into(),
            commit: "0123456789abcdef".into(),
            variant: "Q4_K_M".into(),
            library_id: rc_huggingface::library::LibraryId::parse(
                "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d",
            )
            .unwrap(),
            runtime: HfRuntime::Ollama,
            registered_model: "bootstrap-qwen".into(),
            relative_files: vec!["model.gguf".into()],
            projector: None,
            copy_required: true,
            created_at: 1,
            last_test: Some(rc_huggingface::register::LocalTestResult {
                runtime: HfRuntime::Ollama,
                model: "bootstrap-qwen".into(),
                ok: true,
                detail: "reply".into(),
                at: 2,
            }),
            last_benchmark: None,
            removed_at: None,
        });
        model.hf_bootstrap_verify().unwrap();
        assert_eq!(model.hf_bootstrap.wizard.step, WizardStep::Verified);
        let verification = model.hf_bootstrap.wizard.verification.clone().unwrap();
        assert!(verification.ok);
        assert_eq!(verification.runtime, BootstrapRuntime::Ollama);

        // A separate run can be skipped with an explicit no-change record.
        model.hf_bootstrap_inventory();
        model.hf_bootstrap_skip();
        assert_eq!(model.hf_bootstrap.wizard.step, WizardStep::Verified);
        assert!(model.hf_bootstrap.approved_proposal.is_none());
        assert_eq!(
            model
                .hf_bootstrap
                .wizard
                .verification
                .as_ref()
                .unwrap()
                .detail_key,
            "bootstrap.status.skipped_no_changes"
        );
    }
}
