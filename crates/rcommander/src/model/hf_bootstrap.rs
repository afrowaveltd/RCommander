//! Desktop Bootstrap Agent wizard bridge (BA.1–BA.3): read-only inventory,
//! deterministic recommendation, reviewed proposal and honest verification.

use crate::model::Model;
use crate::model::bootstrap_backend::{DesktopBootstrapBackend, host_machine_id};
use rc_huggingface::gguf::RuntimeKind;
use rc_huggingface::register::BindingStore;
use rc_llm::StreamControl;
use rc_runtime::bootstrap::Workload;
use rc_runtime::bootstrap::{
    BootstrapRuntime, BootstrapWizard, InstalledModel, RecommendationOutcome, SetupMode,
    SetupProposal, SystemInventory, VerificationResult, WizardStep, collect_inventory, recommend,
    starter_catalogue,
};
use rc_runtime::bootstrap_agent::{
    BOOTSTRAP_AGENT_QUALIFICATION, BOOTSTRAP_AGENT_SYSTEM_PROMPT, BootstrapAgentProfile,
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

struct FolderReview {
    owner: String,
    proposal: SetupProposal,
    receiver: mpsc::Receiver<Result<rc_runtime::bootstrap::StorageChoice, String>>,
}

pub struct HfBootstrapUi {
    folder_review: Option<FolderReview>,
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
    pub qualification: Option<rc_runtime::bootstrap_qualification::QualificationReport>,
    pub run_receiver: Option<mpsc::Receiver<BootstrapRunMsg>>,
    pub run_control: Option<StreamControl>,
    pending_profile: Option<BootstrapAgentProfile>,
    run_backend: Option<Arc<Mutex<DesktopBootstrapBackend>>>,
    journal_loaded: bool,
}

impl Default for HfBootstrapUi {
    fn default() -> Self {
        Self {
            folder_review: None,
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
            qualification: None,
            run_receiver: None,
            run_control: None,
            pending_profile: None,
            run_backend: None,
            journal_loaded: false,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PersistedBootstrapProfile {
    owner: String,
    #[serde(default)]
    conversation_id: String,
    profile: BootstrapAgentProfile,
}

enum ProfileRead {
    Valid(Box<PersistedBootstrapProfile>),
    Missing,
    Corrupt,
    ForeignOwner,
    Invalid,
}

fn valid_bootstrap_profile(profile: &BootstrapAgentProfile) -> bool {
    profile.qualification == BOOTSTRAP_AGENT_QUALIFICATION
        && profile.system_prompt == BOOTSTRAP_AGENT_SYSTEM_PROMPT
        && !profile.model_alias.trim().is_empty()
        && !profile.binding_id.trim().is_empty()
        && !profile.allowed_tasks.is_empty()
        && profile.allowed_tasks.iter().all(|task| {
            matches!(
                task.as_str(),
                "inspect" | "recommend" | "setup" | "verify" | "tune" | "repair"
            )
        })
}

fn valid_conversation_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

impl Model {
    pub fn hf_bootstrap_profile_path(&self) -> std::path::PathBuf {
        self.config_dir().join("bootstrap-agent.json")
    }

    fn read_saved_bootstrap_profile(&self) -> ProfileRead {
        let bytes = match std::fs::read(self.hf_bootstrap_profile_path()) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return ProfileRead::Missing;
            }
            Err(_) => return ProfileRead::Corrupt,
        };
        let Ok(saved) = serde_json::from_slice::<PersistedBootstrapProfile>(&bytes) else {
            return ProfileRead::Corrupt;
        };
        if saved.owner != self.hf_owner() {
            return ProfileRead::ForeignOwner;
        }
        if !valid_bootstrap_profile(&saved.profile)
            || !valid_conversation_id(&saved.conversation_id)
        {
            return ProfileRead::Invalid;
        }
        ProfileRead::Valid(Box::new(saved))
    }

    /// Store the Bootstrap Agent profile atomically; failures are reported rather
    /// than pretending the profile was saved and leaving a temporary file behind.
    pub(crate) fn save_bootstrap_profile(
        &self,
        profile: &BootstrapAgentProfile,
        conversation_id: &str,
    ) -> Result<(), String> {
        if !valid_bootstrap_profile(profile) || !valid_conversation_id(conversation_id) {
            return Err("bootstrap.err.profile_invalid".into());
        }
        let wrapper = PersistedBootstrapProfile {
            owner: self.hf_owner(),
            conversation_id: conversation_id.to_string(),
            profile: profile.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&wrapper)
            .map_err(|_| "bootstrap.err.profile_save".to_string())?;
        let path = self.hf_bootstrap_profile_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|_| "bootstrap.err.profile_save".to_string())?;
        }
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, bytes).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err("bootstrap.err.profile_save".into());
        }
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err("bootstrap.err.profile_rename".into());
        }
        Ok(())
    }

    /// True only when the profile names a still-active local llama.cpp binding
    /// owned by this profile, with the model alias it was approved for.
    pub(crate) fn bootstrap_binding_active(&self, profile: &BootstrapAgentProfile) -> bool {
        if !valid_bootstrap_profile(profile) {
            return false;
        }
        let Ok(store) = BindingStore::load(&self.config_dir().join("model-bindings.json")) else {
            return false;
        };
        let Some(binding) = store.active(&profile.binding_id) else {
            return false;
        };
        binding.owner == self.hf_owner()
            && binding.runtime == RuntimeKind::LlamaCpp
            && binding.registered_model == profile.model_alias
    }

    fn apply_bootstrap_specialization(&mut self, profile: &BootstrapAgentProfile) {
        self.chat_session.specialization = Some(profile.clone());
        self.chat_session.system = profile.system_prompt.clone();
        self.chat_session.model = profile.model_alias.clone();
    }

    /// Grounding block for a Bootstrap Agent request, derived only from the
    /// application's inventory and deterministic recommendation.
    pub(crate) fn bootstrap_grounding_prompt(&self) -> String {
        rc_runtime::bootstrap_qualification::bootstrap_grounding_block(
            self.hf_bootstrap.wizard.inventory.as_ref(),
            self.hf_bootstrap.wizard.outcome.as_ref(),
        )
    }

    /// Remove the specialization from the current conversation only; an
    /// ordinary conversation's own system prompt and model are never touched.
    pub(crate) fn clear_bootstrap_specialization(&mut self) {
        if let Some(profile) = self.chat_session.specialization.take() {
            if self.chat_session.system == profile.system_prompt {
                self.chat_session.system.clear();
            }
            if self.chat_session.model == profile.model_alias {
                self.chat_session.model.clear();
            }
        }
    }

    /// Restore the saved Bootstrap Agent profile after a restart: the profile and
    /// its system prompt are applied only to the conversation it was approved
    /// for, after verifying owner, binding and conversation identity. A corrupt,
    /// foreign-owner or binding-less profile never modifies another chat.
    pub fn hf_bootstrap_apply_saved_profile(&mut self) -> bool {
        let saved = match self.read_saved_bootstrap_profile() {
            ProfileRead::Valid(saved) => saved,
            _ => {
                self.clear_bootstrap_specialization();
                return false;
            }
        };
        if !self.bootstrap_binding_active(&saved.profile) {
            self.clear_bootstrap_specialization();
            return false;
        }
        let conversation = saved.conversation_id.clone();
        if self.chat_session.conversation_id != conversation
            && !self.chat_restore_persisted_conversation(&conversation)
        {
            return false;
        }
        self.apply_bootstrap_specialization(&saved.profile);
        true
    }

    /// Open a new conversation for the verified Bootstrap Agent while keeping
    /// any existing conversation's real history recoverable on disk.
    pub fn hf_bootstrap_open_agent_conversation(
        &mut self,
        profile: BootstrapAgentProfile,
    ) -> Result<(), String> {
        if !valid_bootstrap_profile(&profile) {
            return Err("bootstrap.err.profile_invalid".into());
        }
        if !self.bootstrap_binding_active(&profile) {
            return Err("bootstrap.err.binding_missing".into());
        }
        if self.chat_is_running() {
            return Err("bootstrap.err.chat_busy".into());
        }
        let new_id = crate::model::chat::recovery_persist::fresh_conversation_id();
        let has_content = !self.chat_session.lines.is_empty()
            || !self.chat_session.input.trim().is_empty()
            || self.chat_session.has_clipboard_draft()
            || self.chat_session.read_original
            || self.chat_session.document.is_some()
            || self.has_workspace()
            || self.chat_session.project_pin.is_some()
            || self.chat_session.project_remote.is_some()
            || self.chat_session.has_pending_conversation_work()
            || self.chat_session.specialization.is_some();
        if has_content {
            if self.chat_recovery_store.is_none() {
                return Err("bootstrap.err.history_unsaved".into());
            }
            self.chat_session.ensure_conversation_id();
            let state = self
                .chat_session
                .recovery_state_with(self.chat_recovery.as_ref());
            self.chat_recovery_store
                .as_ref()
                .ok_or_else(|| "bootstrap.err.history_unsaved".to_string())?
                .save(state)
                .map_err(|_| "bootstrap.err.history_unsaved".to_string())?;
            let snapshot_name = format!(
                "before-bootstrap-{}",
                rc_runtime::bootstrap_agent::now_millis()
            );
            self.chat_save_recovery_snapshot(&snapshot_name)
                .map_err(|_| "bootstrap.err.history_unsaved".to_string())?;
            self.chat_recovery_saved = Some(std::time::Instant::now());
        }
        // Persist before mutating the chat: a write or rename failure leaves
        // the current conversation exactly as it was.
        self.save_bootstrap_profile(&profile, &new_id)?;
        if has_content {
            self.clear_conversation();
        }
        self.chat_session.conversation_id = new_id;
        self.chat_session.specialization = None;
        self.apply_bootstrap_specialization(&profile);
        self.show_chat_panel = true;
        Ok(())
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
            self.try_pending_bootstrap_profile();
            return;
        };
        self.hf_bootstrap.run_receiver = None;
        self.hf_bootstrap.run_running = false;
        self.hf_bootstrap.run_control = None;
        self.hf_bootstrap.run = Some(finished.run.clone());
        self.hf_bootstrap.qualification = finished.run.qualification.clone();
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
                // Open a conversation scoped to the narrow Bootstrap Agent
                // qualification: its system prompt is applied by the application,
                // not chosen by the model, and any existing chat is preserved.
                let profile = BootstrapAgentProfile::from_handoff(&handoff);
                match self.hf_bootstrap_open_agent_conversation(profile.clone()) {
                    Ok(()) => {}
                    Err(key) if key == "bootstrap.err.chat_busy" => {
                        self.hf_bootstrap.pending_profile = Some(profile);
                        self.hf_bootstrap.message = Some("bootstrap.run.waiting_chat".into());
                    }
                    Err(key) => self.hf_bootstrap.error = Some(key),
                }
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
        self.try_pending_bootstrap_profile();
    }

    /// Open the deferred Bootstrap Agent conversation once the current chat is
    /// no longer running an answer; never interrupts an active chat.
    fn try_pending_bootstrap_profile(&mut self) {
        let Some(profile) = self.hf_bootstrap.pending_profile.clone() else {
            return;
        };
        if self.chat_is_running() {
            return;
        }
        match self.hf_bootstrap_open_agent_conversation(profile) {
            Ok(()) => {
                self.hf_bootstrap.pending_profile = None;
            }
            Err(key) => {
                self.hf_bootstrap.pending_profile = None;
                self.hf_bootstrap.error = Some(key);
            }
        }
    }

    pub(crate) fn hf_bootstrap_reset_identity(&mut self) {
        self.hf_bootstrap = HfBootstrapUi::default();
        self.clear_bootstrap_specialization();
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
        self.hf_bootstrap.folder_review = None;
        self.hf_bootstrap.wizard.set_inventory(inventory);
        self.hf_bootstrap.approved = false;
        self.hf_bootstrap.approved_proposal = None;
        self.hf_bootstrap.error = None;
        self.hf_bootstrap.message = Some("bootstrap.status.inventoried".into());
    }

    pub fn hf_bootstrap_set_mode(&mut self, mode: SetupMode) {
        self.hf_bootstrap.folder_review = None;
        self.hf_bootstrap.wizard.set_mode(mode);
        self.hf_bootstrap.approved_proposal = None;
        self.hf_bootstrap.approved = false;
    }

    pub fn hf_bootstrap_set_workload(&mut self, workload: Workload) {
        self.hf_bootstrap.folder_review = None;
        self.hf_bootstrap.wizard.set_workload(workload);
        self.hf_bootstrap.approved_proposal = None;
        self.hf_bootstrap.approved = false;
    }

    pub fn hf_bootstrap_select_candidate(&mut self, id: &str) -> Result<(), String> {
        self.hf_bootstrap.folder_review = None;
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
        self.hf_bootstrap.folder_review = None;
        self.hf_bootstrap.approved_proposal = None;
        self.hf_bootstrap.approved = false;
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

    pub fn hf_bootstrap_pick_folder(&mut self, path: std::path::PathBuf) {
        let Some(proposal) = self.hf_bootstrap.wizard.proposal.clone() else {
            return;
        };
        if self.hf_bootstrap.run.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.hf_bootstrap.approved = false;
        self.hf_bootstrap.approved_proposal = None;
        self.hf_bootstrap.error = None;
        self.hf_bootstrap.message = None;
        self.hf_bootstrap.folder_review = Some(FolderReview {
            owner: self.hf_owner(),
            proposal,
            receiver,
        });
        std::thread::spawn(move || {
            let _ = sender.send(super::bootstrap_backend::inspect_bootstrap_folder(&path));
        });
    }

    pub fn hf_bootstrap_poll_folder(&mut self) -> bool {
        let Some(review) = self.hf_bootstrap.folder_review.take() else {
            return false;
        };
        if self.hf_owner() != review.owner || self.hf_bootstrap.run.is_some() {
            return false;
        }
        let Some(proposal) = self.hf_bootstrap.wizard.proposal.as_mut() else {
            return false;
        };
        if *proposal != review.proposal {
            return false;
        }
        match review.receiver.try_recv() {
            Ok(Ok(choice)) => proposal.storage = Some(choice),
            Ok(Err(key)) => self.hf_bootstrap.error = Some(key),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.hf_bootstrap.error = Some("bootstrap.err.storage_missing".into());
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.hf_bootstrap.folder_review = Some(review);
                return true;
            }
        }
        false
    }

    /// Owner approval of the reviewed proposal. Nothing is executed here; the
    /// following actions are the ordinary HF review/helper requests.
    pub fn hf_bootstrap_approve(&mut self) -> Result<SetupProposal, String> {
        let owner = self.hf_owner();
        if self.hf_bootstrap.folder_review.is_some() {
            return Err("hf.error.busy".into());
        }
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
    use rc_runtime::bootstrap_run::BootstrapHandoff;

    fn test_profile() -> BootstrapAgentProfile {
        BootstrapAgentProfile::from_handoff(&BootstrapHandoff {
            qualification: BOOTSTRAP_AGENT_QUALIFICATION.into(),
            binding_id: "hfb-bootstrap-test".into(),
            alias: "bootstrap-test".into(),
            runtime: BootstrapRuntime::LlamaCpp,
            system_prompt_key: "bootstrap.agent.system".into(),
            allowed_tasks: vec![
                "inspect".into(),
                "recommend".into(),
                "setup".into(),
                "verify".into(),
                "tune".into(),
                "repair".into(),
            ],
            created_at_ms: 1,
        })
    }

    fn test_binding(owner: &str) -> RuntimeBinding {
        RuntimeBinding {
            version: BINDING_STORE_VERSION,
            id: "hfb-bootstrap-test".into(),
            owner: owner.into(),
            repo_id: "org/model".into(),
            commit: "0123456789abcdef".into(),
            variant: "Q4_K_M".into(),
            library_id: rc_huggingface::library::LibraryId::parse(
                "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d",
            )
            .unwrap(),
            runtime: HfRuntime::LlamaCpp,
            registered_model: "bootstrap-test".into(),
            relative_files: vec!["model.gguf".into()],
            projector: None,
            copy_required: false,
            created_at: 1,
            last_test: None,
            last_benchmark: None,
            removed_at: None,
        }
    }

    fn save_test_binding(cfg: &std::path::Path, owner: &str) {
        let mut store = BindingStore::default();
        store.upsert(test_binding(owner)).unwrap();
        store.save(&cfg.join("model-bindings.json")).unwrap();
    }

    fn setup_model(dir: &std::path::Path, cfg: &std::path::Path, owner: &str) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(cfg.to_path_buf());
        save_test_binding(cfg, owner);
        model.attach_chat_recovery_at(cfg.join("chat-recovery"));
        model
    }

    fn attach_test_catalogue(model: &mut Model) {
        let loaded = crate::model::hf_llama::HfLlamaLoaded {
            binding_id: "hfb-bootstrap-test".into(),
            model: "bootstrap-test".into(),
            alias: "bootstrap-test".into(),
            port: 18080,
            base_url: "http://127.0.0.1:18080".into(),
            context_tokens: 2048,
            version: "test".into(),
            gpu_requested: None,
            gpu_used: None,
            gpu_inference_verified: None,
            log_path: std::path::PathBuf::new(),
        };
        model.hf_llama_catalogue_attach(&loaded);
    }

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
    fn picking_a_folder_requires_fresh_approval_and_never_creates_a_library() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().join("cfg"));
        model.hf_bootstrap_inventory_override = Some(inventory());
        model.hf_bootstrap_inventory();
        model.hf_bootstrap_build_proposal().unwrap();
        model.hf_bootstrap_approve().unwrap();
        use crate::model::dir_picker::{DirPickerOutcome, DirPickerTarget};
        model.directory_picker.outcome = Some(DirPickerOutcome::Cancelled {
            target: DirPickerTarget::BootstrapStorage,
        });
        model.route_directory_picker_outcome();
        assert!(model.hf_bootstrap.approved);
        model.directory_picker.outcome = Some(DirPickerOutcome::Chosen {
            target: DirPickerTarget::BootstrapStorage,
            path: dir.path().to_owned(),
        });
        model.route_directory_picker_outcome();
        assert_eq!(model.hf_bootstrap_approve().unwrap_err(), "hf.error.busy");
        let start = std::time::Instant::now();
        while model.hf_bootstrap_poll_folder() {
            assert!(start.elapsed().as_secs() < 10);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!model.hf_bootstrap.approved);
        assert!(model.hf_bootstrap.approved_proposal.is_none());
        let approved = model.hf_bootstrap_approve().unwrap();
        let choice = approved.storage.unwrap();
        assert!(choice.exact.is_some());
        assert_eq!(
            std::fs::canonicalize(choice.mount).unwrap(),
            std::fs::canonicalize(dir.path()).unwrap()
        );
        assert!(!dir.path().join("rc-model-library.json").exists());
        model.hf_bootstrap_set_mode(SetupMode::Advanced);
        assert!(model.hf_bootstrap.approved_proposal.is_none());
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

    #[test]
    fn profile_write_and_rename_failures_are_reported_without_touching_chat() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let owner = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        )
        .hf_owner();
        let model = setup_model(dir.path(), &cfg, &owner);
        let profile = test_profile();
        let mut bad = profile.clone();
        bad.system_prompt = "You are a general assistant.".into();
        assert_eq!(
            model.save_bootstrap_profile(&bad, "chat-abc").unwrap_err(),
            "bootstrap.err.profile_invalid"
        );

        // Write failure: the config directory path is a regular file.
        let file_cfg = dir.path().join("not-a-directory");
        std::fs::write(&file_cfg, b"x").unwrap();
        let mut unwritable = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        unwritable.config_dir_override = Some(file_cfg);
        assert_eq!(
            unwritable
                .save_bootstrap_profile(&profile, "chat-abc")
                .unwrap_err(),
            "bootstrap.err.profile_save"
        );

        // Rename failure: a directory occupies the target name.
        let rename_cfg = dir.path().join("rename-cfg");
        std::fs::create_dir_all(rename_cfg.join("bootstrap-agent.json")).unwrap();
        save_test_binding(&rename_cfg, &owner);
        let mut rename_model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        rename_model.config_dir_override = Some(rename_cfg.clone());
        rename_model.attach_chat_recovery_at(rename_cfg.join("chat-recovery"));
        rename_model.chat_session.system = "Keep my chat".into();
        rename_model
            .chat_session
            .push(crate::model::chat::Speaker::User, "hello");
        rename_model.chat_session.input = "draft".into();
        assert_eq!(
            rename_model
                .save_bootstrap_profile(&profile, "chat-abc")
                .unwrap_err(),
            "bootstrap.err.profile_rename"
        );
        assert!(!rename_cfg.join("bootstrap-agent.json.tmp").exists());
        // Opening the agent conversation refuses on the same failure and leaves
        // the existing chat, prompt and draft exactly as they were.
        assert_eq!(
            rename_model
                .hf_bootstrap_open_agent_conversation(profile)
                .unwrap_err(),
            "bootstrap.err.profile_rename"
        );
        assert_eq!(rename_model.chat_session.system, "Keep my chat");
        assert_eq!(rename_model.chat_session.lines.len(), 1);
        assert_eq!(rename_model.chat_session.input, "draft");
        assert!(rename_model.chat_session.specialization.is_none());
    }

    #[test]
    fn opening_bootstrap_agent_preserves_existing_history_and_scopes_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let owner = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        )
        .hf_owner();
        let mut model = setup_model(dir.path(), &cfg, &owner);
        model.chat_session.system = "Custom system".into();
        model.chat_session.conversation_id = "chat-old".into();
        model
            .chat_session
            .push(crate::model::chat::Speaker::User, "Old question");
        model
            .chat_session
            .push(crate::model::chat::Speaker::Model, "Old answer");
        let old_state = model
            .chat_session
            .recovery_state_with(model.chat_recovery.as_ref());
        model
            .chat_recovery_store
            .as_ref()
            .unwrap()
            .save(old_state)
            .unwrap();
        model.chat_session.input = "unfinished draft".into();

        let profile = test_profile();
        model
            .hf_bootstrap_open_agent_conversation(profile.clone())
            .unwrap();
        assert_ne!(model.chat_session.conversation_id, "chat-old");
        assert!(model.chat_session.lines.is_empty());
        assert_eq!(model.chat_session.system, BOOTSTRAP_AGENT_SYSTEM_PROMPT);
        assert_eq!(model.chat_session.model, "bootstrap-test");
        assert_eq!(model.chat_session.specialization.as_ref(), Some(&profile));
        assert!(model.show_chat_panel);
        // The previous conversation stays readable and is also a named snapshot.
        let old = model
            .chat_recovery_store
            .as_ref()
            .unwrap()
            .load("chat-old")
            .unwrap()
            .unwrap();
        assert_eq!(old.lines.len(), 2);
        let snapshots = model.chat_all_recovery_snapshots();
        assert_eq!(snapshots.snapshots.len(), 1);
        assert!(snapshots.snapshots[0].name.starts_with("before-bootstrap-"));
        let saved: PersistedBootstrapProfile =
            serde_json::from_slice(&std::fs::read(model.hf_bootstrap_profile_path()).unwrap())
                .unwrap();
        assert_eq!(saved.conversation_id, model.chat_session.conversation_id);
        assert_eq!(saved.owner, owner);
    }

    #[test]
    fn saved_profile_restores_only_its_own_conversation_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let owner = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        )
        .hf_owner();
        let mut model = setup_model(dir.path(), &cfg, &owner);
        let profile = test_profile();
        model
            .hf_bootstrap_open_agent_conversation(profile.clone())
            .unwrap();
        let conversation = model.chat_session.conversation_id.clone();
        model.chat_session.push(
            crate::model::chat::Speaker::User,
            "What hardware do I have?",
        );
        model
            .chat_session
            .push(crate::model::chat::Speaker::Model, "Fixture answer");
        model.persist_chat_recovery(std::time::Instant::now(), true);

        let mut restarted = setup_model(dir.path(), &cfg, &owner);
        assert!(restarted.hf_bootstrap_apply_saved_profile());
        assert_eq!(restarted.chat_session.conversation_id, conversation);
        assert_eq!(restarted.chat_session.lines.len(), 2);
        assert_eq!(
            restarted.chat_session.lines[0].text,
            "What hardware do I have?"
        );
        assert_eq!(restarted.chat_session.system, BOOTSTRAP_AGENT_SYSTEM_PROMPT);
        assert_eq!(
            restarted.chat_session.specialization.as_ref(),
            Some(&profile)
        );

        // A different conversation already in progress is never overwritten.
        let mut other = setup_model(dir.path(), &cfg, &owner);
        other.chat_session.system = "My own prompt".into();
        other
            .chat_session
            .push(crate::model::chat::Speaker::User, "Unrelated chat");
        assert!(!other.hf_bootstrap_apply_saved_profile());
        assert_eq!(other.chat_session.system, "My own prompt");
        assert_eq!(other.chat_session.lines.len(), 1);
        assert!(other.chat_session.specialization.is_none());
    }

    #[test]
    fn corrupt_profile_owner_change_and_removed_binding_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let owner = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        )
        .hf_owner();
        let mut model = setup_model(dir.path(), &cfg, &owner);
        let profile = test_profile();
        model
            .hf_bootstrap_open_agent_conversation(profile.clone())
            .unwrap();
        let conversation = model.chat_session.conversation_id.clone();
        model
            .chat_session
            .push(crate::model::chat::Speaker::User, "Setup local AI");
        model.persist_chat_recovery(std::time::Instant::now(), true);

        // Corrupt file: refused, no chat prompt is changed.
        std::fs::write(model.hf_bootstrap_profile_path(), b"{not json").unwrap();
        let mut corrupt = setup_model(dir.path(), &cfg, &owner);
        corrupt.chat_session.system = "Ordinary chat".into();
        assert!(!corrupt.hf_bootstrap_apply_saved_profile());
        assert_eq!(corrupt.chat_session.system, "Ordinary chat");
        assert!(corrupt.chat_session.specialization.is_none());

        // Foreign owner in the saved wrapper is refused.
        model
            .save_bootstrap_profile(&profile, &conversation)
            .unwrap();
        let mut saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(model.hf_bootstrap_profile_path()).unwrap())
                .unwrap();
        saved["owner"] = serde_json::Value::String("someone-else".into());
        std::fs::write(
            model.hf_bootstrap_profile_path(),
            serde_json::to_vec(&saved).unwrap(),
        )
        .unwrap();
        let mut foreign = setup_model(dir.path(), &cfg, &owner);
        foreign.chat_session.system = "Mine".into();
        assert!(!foreign.hf_bootstrap_apply_saved_profile());
        assert_eq!(foreign.chat_session.system, "Mine");

        // A removed binding clears the active specialization and refuses sends.
        model
            .save_bootstrap_profile(&profile, &conversation)
            .unwrap();
        let mut store = BindingStore::load(&cfg.join("model-bindings.json")).unwrap();
        store.unregister("hfb-bootstrap-test", 9).unwrap();
        store.save(&cfg.join("model-bindings.json")).unwrap();
        assert!(!model.hf_bootstrap_apply_saved_profile());
        assert!(model.chat_session.specialization.is_none());
        assert_eq!(model.chat_session.system, "");
        let mut removed = setup_model(dir.path(), &cfg, &owner);
        let mut store = BindingStore::load(&cfg.join("model-bindings.json")).unwrap();
        store.unregister("hfb-bootstrap-test", 9).unwrap();
        store.save(&cfg.join("model-bindings.json")).unwrap();
        assert!(!removed.hf_bootstrap_apply_saved_profile());
        // Binding owned by another profile is refused too.
        save_test_binding(&cfg, "someone-else");
        assert!(!removed.hf_bootstrap_apply_saved_profile());
    }

    #[test]
    fn grounding_prompt_uses_deterministic_inventory_and_marks_model_explanations() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let owner = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        )
        .hf_owner();
        let mut model = setup_model(dir.path(), &cfg, &owner);
        model.hf_bootstrap.wizard.set_inventory(inventory());
        let prompt = model.bootstrap_grounding_prompt();
        assert!(prompt.contains("APPLICATION-VERIFIED LAYERS"));
        assert!(prompt.contains("Fixture CPU"));
        assert!(prompt.contains("Deterministic"));
        assert!(prompt.contains("MODEL EXPLANATION only"));
        assert!(prompt.contains("proposal requiring verification"));
        assert!(prompt.contains("authoritative"));
        assert!(prompt.contains("never as a verified fact"));
    }

    #[test]
    fn bootstrap_gate_limits_scope_and_refuses_out_of_scope_without_model_call() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let owner = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        )
        .hf_owner();
        let mut model = setup_model(dir.path(), &cfg, &owner);
        let profile = test_profile();
        model.hf_bootstrap_open_agent_conversation(profile).unwrap();
        attach_test_catalogue(&mut model);
        assert!(model.bootstrap_gate_allows_local_pin_for_test("Setup local AI"));

        // Out-of-scope request gets the fixed refusal with no job or request.
        model.chat_session.input = "Write a poem about cats".into();
        let outcome = model.chat_send_from(None);
        assert!(matches!(outcome, crate::model::CommandOutcome::Ok));
        assert!(!model.chat_is_running());
        assert_eq!(model.chat_session.lines.len(), 2);
        assert_eq!(
            model.chat_session.lines[1].text,
            rc_runtime::bootstrap_agent::OUT_OF_SCOPE_REPLY
        );
        assert_eq!(model.chat_session.input, "");

        // Sources, workspace, documents and continuation are denied by the application.
        model.chat_session.read_original = true;
        model.chat_session.input = "What hardware do I have?".into();
        let outcome = model.chat_send_from(None);
        assert!(matches!(
            outcome,
            crate::model::CommandOutcome::Failed(message)
                if message.contains("bootstrap.error.scope_limited")
        ));
        model.chat_session.read_original = false;
        assert!(!model.chat_is_running());

        // Removing the binding at runtime stops sending and clears the profile.
        let mut store = BindingStore::load(&cfg.join("model-bindings.json")).unwrap();
        store.unregister("hfb-bootstrap-test", 9).unwrap();
        store.save(&cfg.join("model-bindings.json")).unwrap();
        model.chat_session.input = "Setup local AI".into();
        let outcome = model.chat_send_from(None);
        assert!(matches!(
            outcome,
            crate::model::CommandOutcome::Failed(message)
                if message.contains("bootstrap.err.binding_missing")
        ));
        assert!(model.chat_session.specialization.is_none());
        assert_eq!(model.chat_session.system, "");
        assert!(!model.chat_is_running());
    }
}
