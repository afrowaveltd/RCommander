//! Desktop Bootstrap Agent wizard bridge (BA.1–BA.3): read-only inventory,
//! deterministic recommendation, reviewed proposal and honest verification.

use crate::model::Model;
use crate::model::bootstrap_backend::{DesktopBootstrapBackend, host_machine_id};
use rc_llm::StreamControl;
use rc_runtime::bootstrap::Workload;
use rc_runtime::bootstrap::{
    BootstrapRuntime, BootstrapWizard, InstalledModel, RecommendationOutcome, SetupMode,
    SetupProposal, SystemInventory, VerificationResult, WizardStep, collect_inventory, recommend,
    starter_catalogue,
};
use rc_runtime::bootstrap_run::{
    BootstrapRun, RunOptions, RunOutcome, advance, load_run, rollback, save_run,
};
use std::sync::{Arc, Mutex, mpsc};

pub enum BootstrapRunMsg {
    Progress { done: u64, total: u64 },
    Finished(Box<BootstrapRunFinished>),
}

pub struct BootstrapRunFinished {
    pub run: BootstrapRun,
    pub outcome: RunOutcome,
    pub error: Option<String>,
}

pub struct HfBootstrapUi {
    pub wizard: BootstrapWizard,
    pub visible: bool,
    pub approved: bool,
    pub approved_proposal: Option<SetupProposal>,
    pub message: Option<String>,
    pub error: Option<String>,
    pub run: Option<BootstrapRun>,
    pub run_running: bool,
    pub run_progress: Option<(u64, u64)>,
    pub run_outcome: Option<RunOutcome>,
    pub run_receiver: Option<mpsc::Receiver<BootstrapRunMsg>>,
    pub run_control: Option<StreamControl>,
    run_backend: Option<Arc<Mutex<DesktopBootstrapBackend>>>,
    journal_loaded: bool,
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
            run: None,
            run_running: false,
            run_progress: None,
            run_outcome: None,
            run_receiver: None,
            run_control: None,
            run_backend: None,
            journal_loaded: false,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PersistedBootstrapProfile {
    owner: String,
    profile: rc_runtime::bootstrap_agent::BootstrapAgentProfile,
}

impl Model {
    pub fn hf_bootstrap_profile_path(&self) -> std::path::PathBuf {
        self.config_dir().join("bootstrap-agent.json")
    }

    fn save_bootstrap_profile(&self, profile: &rc_runtime::bootstrap_agent::BootstrapAgentProfile) {
        let wrapper = PersistedBootstrapProfile {
            owner: self.hf_owner(),
            profile: profile.clone(),
        };
        if let Ok(bytes) = serde_json::to_vec_pretty(&wrapper) {
            let path = self.hf_bootstrap_profile_path();
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    /// Restore the saved Bootstrap Agent profile after a restart: the system prompt
    /// and model alias are applied only when the saved owner matches this profile.
    pub fn hf_bootstrap_apply_saved_profile(&mut self) -> bool {
        let Ok(bytes) = std::fs::read(self.hf_bootstrap_profile_path()) else {
            return false;
        };
        let Ok(saved) = serde_json::from_slice::<PersistedBootstrapProfile>(&bytes) else {
            return false;
        };
        if saved.owner != self.hf_owner()
            || saved.profile.qualification != "bootstrap.local-ai-setup"
        {
            return false;
        }
        self.chat().system = saved.profile.system_prompt;
        self.chat().model = saved.profile.model_alias;
        true
    }

    pub fn hf_bootstrap_journal_path(&self) -> std::path::PathBuf {
        self.config_dir().join("bootstrap-run.json")
    }

    /// Start or resume the approved setup run on a background worker.
    pub fn hf_bootstrap_run_start(&mut self) -> Result<(), String> {
        if self.hf_bootstrap.run_running {
            return Err("hf.error.busy".into());
        }
        let mut run = if let Some(run) = self.hf_bootstrap.run.clone() {
            if run.step == rc_runtime::bootstrap_run::RunStep::Done
                || run.step == rc_runtime::bootstrap_run::RunStep::RolledBack
            {
                return Err("bootstrap.err.run_finished".into());
            }
            run
        } else {
            let proposal = self
                .hf_bootstrap
                .approved_proposal
                .clone()
                .ok_or_else(|| "bootstrap.err.no_proposal".to_string())?;
            let options = RunOptions {
                mode: self.hf_bootstrap.wizard.mode,
                advanced: Default::default(),
            };
            BootstrapRun::new(
                format!("bootstrap-{}", rc_runtime::bootstrap_agent::now_millis()),
                self.hf_owner(),
                host_machine_id(),
                proposal,
                options,
                rc_runtime::bootstrap_agent::now_millis(),
            )
        };
        let control = StreamControl::default();
        let threads = self
            .hf_bootstrap
            .wizard
            .inventory
            .as_ref()
            .and_then(|inventory| inventory.cpu.logical_cores);
        let backend = match self.hf_bootstrap.run_backend.take() {
            Some(existing) => match Arc::try_unwrap(existing) {
                Ok(mutex) => mutex
                    .into_inner()
                    .unwrap_or_else(|error| error.into_inner()),
                Err(shared) => {
                    self.hf_bootstrap.run_backend = Some(shared.clone());
                    // A previous job still owns it; wait for it to finish first.
                    return Err("hf.error.busy".into());
                }
            },
            None => {
                let mut backend = DesktopBootstrapBackend::from_model(self, control.clone());
                backend.hydrate_from_run(&run);
                backend
            }
        };
        let backend = Arc::new(Mutex::new(backend));
        self.hf_bootstrap.run_backend = Some(backend.clone());
        self.hf_bootstrap.run_control = Some(control.clone());
        self.hf_bootstrap.run_running = true;
        self.hf_bootstrap.run_outcome = None;
        self.hf_bootstrap.error = None;
        self.hf_bootstrap.run_progress = Some((0, run.proposal.download_bytes));
        self.hf_bootstrap.message = Some("bootstrap.run.status.running".into());
        self.hf_bootstrap.run = Some(run.clone());
        let (sender, receiver) = mpsc::channel();
        self.hf_bootstrap.run_receiver = Some(receiver);
        let journal = self.hf_bootstrap_journal_path();
        let progress_sender = sender.clone();
        let worker = std::thread::Builder::new()
            .name("rc-bootstrap-run".into())
            .spawn(move || {
                let outcome = {
                    let mut guard = backend.lock().unwrap_or_else(|error| error.into_inner());
                    advance(
                        &mut run,
                        &mut *guard,
                        &control,
                        &mut |done, total| {
                            let _ = progress_sender.send(BootstrapRunMsg::Progress { done, total });
                        },
                        threads,
                        rc_runtime::bootstrap_agent::now_millis(),
                    )
                };
                let _ = save_run(&journal, &run);
                let _ = sender.send(BootstrapRunMsg::Finished(Box::new(BootstrapRunFinished {
                    run,
                    outcome,
                    error: None,
                })));
            });
        if worker.is_err() {
            self.hf_bootstrap.run_running = false;
            self.hf_bootstrap.error = Some("hf.error.busy".into());
            return Err("hf.error.busy".into());
        }
        Ok(())
    }

    pub fn hf_bootstrap_run_cancel(&mut self) {
        if let Some(control) = &self.hf_bootstrap.run_control {
            control.cancel();
        }
    }

    /// Apply the offered CPU alternative and resume the same run.
    pub fn hf_bootstrap_run_cpu_fallback(&mut self) -> Result<(), String> {
        let now = rc_runtime::bootstrap_agent::now_millis();
        let run = self
            .hf_bootstrap
            .run
            .as_mut()
            .ok_or_else(|| "bootstrap.err.no_run".to_string())?;
        run.apply_cpu_fallback(now)?;
        self.hf_bootstrap_run_start()
    }

    /// Choose another storage volume after the exact reviewed size did not fit.
    pub fn hf_bootstrap_run_choose_storage(&mut self, mount: &str) -> Result<(), String> {
        let run = self
            .hf_bootstrap
            .run
            .as_mut()
            .ok_or_else(|| "bootstrap.err.no_run".to_string())?;
        run.set_storage_mount(mount);
        self.hf_bootstrap_run_start()
    }

    /// Safe rollback of everything the approved run created.
    pub fn hf_bootstrap_run_rollback(&mut self) -> Result<(), String> {
        if self.hf_bootstrap.run_running {
            return Err("hf.error.busy".into());
        }
        let now = rc_runtime::bootstrap_agent::now_millis();
        let mut run = self
            .hf_bootstrap
            .run
            .clone()
            .ok_or_else(|| "bootstrap.err.no_run".to_string())?;
        let outcome = match self.hf_bootstrap.run_backend.clone() {
            Some(backend) => {
                let mut guard = backend.lock().unwrap_or_else(|error| error.into_inner());
                rollback(&mut run, &mut *guard, now)
            }
            None => {
                let mut backend =
                    DesktopBootstrapBackend::from_model(self, StreamControl::default());
                backend.hydrate_from_run(&run);
                rollback(&mut run, &mut backend, now)
            }
        };
        let _ = save_run(&self.hf_bootstrap_journal_path(), &run);
        self.hf_bootstrap.run = Some(run);
        self.hf_bootstrap.run_outcome = Some(outcome);
        self.hf_bootstrap.message = Some("bootstrap.run.status.rolled_back".into());
        Ok(())
    }

    /// Drain worker messages; called from the GUI poll loop.
    pub fn poll_hf_bootstrap_run(&mut self) {
        let mut finished = None;
        let mut messages = Vec::new();
        if let Some(receiver) = &self.hf_bootstrap.run_receiver {
            while let Ok(message) = receiver.try_recv() {
                messages.push(message);
            }
        }
        for message in messages {
            match message {
                BootstrapRunMsg::Progress { done, total } => {
                    self.hf_bootstrap.run_progress = Some((done, total));
                }
                BootstrapRunMsg::Finished(finished_run) => finished = Some(*finished_run),
            }
        }
        let Some(finished) = finished else {
            return;
        };
        self.hf_bootstrap.run_receiver = None;
        self.hf_bootstrap.run_running = false;
        self.hf_bootstrap.run_control = None;
        self.hf_bootstrap.run = Some(finished.run.clone());
        self.hf_bootstrap.run_outcome = Some(finished.outcome.clone());
        match finished.outcome {
            RunOutcome::Completed { handoff } => {
                self.hf_bootstrap.message = Some("bootstrap.run.status.completed".into());
                if let Some(verification) = finished.run.verification.clone() {
                    self.hf_bootstrap
                        .wizard
                        .record_verification(verification.clone());
                    if let (Some(loaded), Some(registered)) =
                        (finished.run.loaded.clone(), finished.run.registered.clone())
                    {
                        let gpu = verification.backend != "CPU";
                        let port = loaded
                            .base_url
                            .as_deref()
                            .and_then(|url| url.rsplit(':').next())
                            .and_then(|port| port.parse::<u16>().ok())
                            .unwrap_or(0);
                        let loaded_ui = crate::model::hf_llama::HfLlamaLoaded {
                            binding_id: handoff.binding_id.clone(),
                            model: handoff.alias.clone(),
                            alias: handoff.alias.clone(),
                            port,
                            base_url: loaded
                                .base_url
                                .clone()
                                .unwrap_or_else(|| "http://127.0.0.1".into()),
                            context_tokens: finished
                                .run
                                .proposal
                                .candidate
                                .context_tokens
                                .min(4096),
                            version: "bootstrap".into(),
                            gpu_requested: gpu.then(|| verification.backend.clone()),
                            gpu_used: gpu.then(|| verification.backend.clone()),
                            gpu_inference_verified: gpu.then(|| verification.backend.clone()),
                            log_path: self.config_dir().join("bootstrap-llama.log"),
                        };
                        let _ = registered;
                        self.hf_llama_catalogue_attach(&loaded_ui);
                    }
                }
                // Route the opened conversation to the narrow Bootstrap Agent
                // qualification: its system prompt is applied by the application,
                // not chosen by the model. Out-of-scope requests remain refused.
                let profile =
                    rc_runtime::bootstrap_agent::BootstrapAgentProfile::from_handoff(&handoff);
                self.save_bootstrap_profile(&profile);
                self.chat().system = profile.system_prompt;
                self.chat().model = profile.model_alias;
                self.show_chat_panel = true;
            }
            RunOutcome::NeedsRuntimeHelper { detail, .. } => {
                self.hf_bootstrap.error = Some(detail);
            }
            RunOutcome::AccelerationFallback { .. } => {
                self.hf_bootstrap.message =
                    Some("bootstrap.run.status.acceleration_fallback".into());
            }
            RunOutcome::NeedsStorageChoice { .. } => {
                self.hf_bootstrap.message = Some("bootstrap.run.status.storage_choice".into());
            }
            RunOutcome::NeedsAttention { detail } => {
                self.hf_bootstrap.error = Some(detail);
            }
            RunOutcome::Cancelled => {
                self.hf_bootstrap.message = Some("bootstrap.run.status.cancelled".into());
            }
            RunOutcome::RolledBack { .. } => {
                self.hf_bootstrap.message = Some("bootstrap.run.status.rolled_back".into());
            }
        }
        if let Some(error) = finished.error {
            self.hf_bootstrap.error = Some(error);
        }
    }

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
        self.hf_bootstrap.journal_loaded = true;
        if let Ok(Some(run)) = load_run(&self.hf_bootstrap_journal_path())
            && run.owner == self.hf_owner()
        {
            self.hf_bootstrap.run = Some(run);
        }
        self.hf_bootstrap_apply_saved_profile();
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
