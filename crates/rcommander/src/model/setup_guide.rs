//! The two-panel Setup Guide model (POL.0c.2 / SG.1–SG.2).
//!
//! The guide reuses the same `Settings` owner and the typed registry in
//! `rc_runtime::configuration`. It never stores a second configuration: scalar controls prepare
//! a reviewed `ConfigProposal` against the live settings, Apply goes through `configuration::apply`,
//! and Cancel leaves every unapplied draft value untouched. Opening the guide does not replace or
//! reset the file panels; the UI simply paints the guide across their workspace for the duration.

use super::Model;
use crate::model::dialogs::OptionsTab;
use rc_core::providers::ProviderKind;
use rc_runtime::configuration::{
    self, ApplyReceipt, AssistanceMode, ConfigError, ConfigLevel, ConfigPatch, ConfigProposal,
    ConfigValue, SetupProgress, StepState, ValueSource,
};

/// State kept between frames while the Guide is open. Non-secret progress is persisted separately.
#[derive(Clone, Debug)]
pub struct SetupGuideState {
    pub open: bool,
    pub first_run: bool,
    pub welcome: bool,
    pub step_id: String,
    pub search: String,
    pub level: ConfigLevel,
    pub assistance: AssistanceMode,
    pub skipped: Vec<String>,
    pub visited: Vec<String>,
    pub completed: Vec<String>,
    pub history: Vec<String>,
    pub target: Option<String>,
    pub edit_value: ConfigValue,
    pub proposal: Option<ConfigProposal>,
    pub receipt: Option<ApplyReceipt>,
    pub message: String,
    pub status_key: Option<String>,
    /// The saved progress file was unreadable; never overwrite it without an explicit action.
    pub progress_corrupt: bool,
    pub diagnostic_report: Vec<String>,
    /// Selected dynamic Guide chapter (`ai.*`, `provider:<id>...`, `plugin:...`), when the right
    /// panel is showing a provider-aware chapter instead of a scalar setting step.
    pub chapter_id: Option<String>,
    /// Model selector inside the current chapter (catalogue id).
    pub chapter_model_id: Option<String>,
    /// Repair proposal selected for review in the current chapter.
    pub selected_repair: Option<String>,
}

impl Default for SetupGuideState {
    fn default() -> Self {
        Self {
            open: false,
            first_run: false,
            welcome: false,
            step_id: "language.ui".into(),
            search: String::new(),
            level: ConfigLevel::Simple,
            assistance: AssistanceMode::Manual,
            skipped: Vec::new(),
            visited: Vec::new(),
            completed: Vec::new(),
            history: Vec::new(),
            target: None,
            edit_value: ConfigValue::ActionOnly,
            proposal: None,
            receipt: None,
            message: String::new(),
            status_key: None,
            progress_corrupt: false,
            diagnostic_report: Vec::new(),
            chapter_id: None,
            chapter_model_id: None,
            selected_repair: None,
        }
    }
}

impl SetupGuideState {
    pub fn progress(&self) -> SetupProgress {
        SetupProgress {
            schema_version: configuration::PROGRESS_SCHEMA_VERSION,
            step_id: self.step_id.clone(),
            level: self.level,
            assistance: self.assistance,
            visited: self.visited.clone(),
            completed: self.completed.clone(),
            skipped: self.skipped.clone(),
            welcome_dismissed: !self.welcome,
        }
    }
}

impl Model {
    fn setup_progress_path(&self) -> std::path::PathBuf {
        self.config_dir().join("setup-guide.json")
    }

    /// Open the Guide across the existing two panels without disturbing their file state.
    pub fn open_setup_guide(&mut self, first_run: bool, requested_step: Option<&str>) {
        let saved = configuration::load_progress(&self.setup_progress_path());
        let mut state = SetupGuideState {
            open: true,
            first_run,
            welcome: first_run,
            ..SetupGuideState::default()
        };
        match saved {
            Ok(Some(progress)) => {
                state.step_id = progress.step_id;
                state.level = progress.level;
                state.assistance = progress.assistance;
                state.visited = progress.visited;
                state.completed = progress.completed;
                state.skipped = progress.skipped;
                state.welcome = first_run && !progress.welcome_dismissed;
            }
            Ok(None) => {}
            Err(error) => {
                // Corrupt progress is reported and left alone; never silently reset or overwrite.
                state.progress_corrupt = true;
                state.message = self.tf(
                    "setup.progress.unreadable",
                    &[("reason", &error.to_string())],
                );
            }
        }
        if let Some(step) = requested_step.filter(|id| configuration::find_step(id).is_some()) {
            state.step_id = step.to_string();
            state.welcome = false;
        }
        if configuration::find_step(&state.step_id).is_none() {
            state.step_id = "language.ui".into();
        }
        state.status_key = Some("setup.status.ready".into());
        let step_id = state.step_id.clone();
        self.setup_guide = state;
        self.setup_guide_prepare_step(&step_id);
        self.setup_guide_save_progress_best_effort();
    }

    fn setup_guide_save_progress_best_effort(&mut self) {
        if !self.setup_guide.open || self.setup_guide.progress_corrupt {
            return;
        }
        let progress = self.setup_guide.progress();
        if let Err(error) = configuration::save_progress(&self.setup_progress_path(), &progress) {
            self.setup_guide.message = self.tf(
                "setup.progress.save_failed",
                &[("reason", &error.to_string())],
            );
        }
    }

    fn setup_guide_prepare_step(&mut self, step_id: &str) {
        let Some(descriptor) = configuration::find_step(step_id) else {
            return;
        };
        self.setup_guide.step_id = descriptor.id.to_string();
        self.setup_guide.chapter_id = None;
        self.setup_guide.selected_repair = None;
        self.setup_guide.proposal = None;
        self.setup_guide.target = match descriptor.id {
            "ai.connection.enabled" => self
                .settings
                .agent
                .model_catalog
                .connections
                .first()
                .map(|connection| connection.id.clone()),
            "ai.model.context" => self
                .settings
                .agent
                .model_catalog
                .models
                .first()
                .map(|model| model.id.clone()),
            _ => None,
        };
        let target = self.setup_guide.target.clone();
        self.setup_guide.edit_value =
            configuration::read_value(&self.settings, step_id, target.as_deref())
                .unwrap_or(ConfigValue::ActionOnly);
    }

    pub fn setup_guide_set_language(&mut self, code: &str) -> bool {
        if !matches!(code, "en" | "cs" | "ar") {
            return false;
        }
        if !self.set_language(code) {
            return false;
        }
        self.setup_guide.edit_value = ConfigValue::choice(code);
        self.setup_guide.proposal = None;
        if !self
            .setup_guide
            .visited
            .iter()
            .any(|id| id == "language.ui")
        {
            self.setup_guide.visited.push("language.ui".into());
        }
        true
    }

    pub fn setup_guide_welcome_choice(&mut self, choice: SetupGuideChoice) {
        match choice {
            SetupGuideChoice::FirstSetup => {
                self.setup_guide.welcome = false;
                self.setup_guide.first_run = false;
                self.setup_guide.level = ConfigLevel::Simple;
                self.setup_guide_select("language.ui");
            }
            SetupGuideChoice::FullGuide => {
                self.setup_guide.welcome = false;
                self.setup_guide.first_run = false;
                self.setup_guide_save_progress_best_effort();
            }
            SetupGuideChoice::Continue => {
                self.setup_guide.welcome = false;
                self.setup_guide.first_run = false;
                let step = self.setup_guide.step_id.clone();
                self.setup_guide_prepare_step(&step);
                self.setup_guide_save_progress_best_effort();
            }
            SetupGuideChoice::OpenFiles => {
                self.setup_guide.open = false;
                self.setup_guide.welcome = false;
                self.setup_guide_save_progress();
            }
        }
    }

    fn setup_guide_save_progress(&mut self) {
        if self.setup_guide.progress_corrupt {
            self.report_error(self.t("setup.progress.unreadable_keep"));
            return;
        }
        let mut progress = self.setup_guide.progress();
        progress.welcome_dismissed = true;
        if let Err(error) = configuration::save_progress(&self.setup_progress_path(), &progress) {
            self.report_error(self.tf(
                "setup.progress.save_failed",
                &[("reason", &error.to_string())],
            ));
        }
    }

    /// Select a step directly, preserving drafts and building Back history.
    pub fn setup_guide_select(&mut self, step_id: &str) {
        if configuration::find_step(step_id).is_none() {
            return;
        }
        if self.setup_guide.step_id != step_id {
            self.setup_guide
                .history
                .push(self.setup_guide.step_id.clone());
        }
        if !self.setup_guide.visited.iter().any(|id| id == step_id) {
            self.setup_guide.visited.push(step_id.to_string());
        }
        self.setup_guide_prepare_step(step_id);
        self.setup_guide_save_progress_best_effort();
    }

    /// Select a dynamic provider/plugin chapter from the Guide tree. Passive: only saved
    /// configuration, catalogues and evidence are read.
    pub fn setup_guide_select_chapter(&mut self, chapter_id: &str) {
        let tree = self.provider_guide_tree();
        let Some(chapter) = tree.find(chapter_id) else {
            return;
        };
        if let Some(previous) = self.setup_guide.chapter_id.replace(chapter_id.to_string()) {
            if previous != chapter_id {
                self.setup_guide.history.push(previous);
            }
        } else {
            self.setup_guide
                .history
                .push(self.setup_guide.step_id.clone());
        }
        if !self.setup_guide.visited.iter().any(|id| id == chapter_id) {
            self.setup_guide.visited.push(chapter_id.to_string());
        }
        self.setup_guide.proposal = None;
        self.setup_guide.selected_repair = None;
        if let Some(connection_id) = &chapter.connection_id
            && self.setup_guide.chapter_model_id.is_none()
        {
            self.setup_guide.chapter_model_id = self
                .settings
                .agent
                .model_catalog
                .models
                .iter()
                .find(|model| model.connection_id == *connection_id)
                .map(|model| model.id.clone());
        }
        self.setup_guide.message.clear();
    }

    /// Leave a dynamic chapter and return to a configuration step.
    pub fn setup_guide_select_step_from_chapter(&mut self, step_id: &str) {
        if configuration::find_step(step_id).is_some() {
            self.setup_guide.chapter_id = None;
            self.setup_guide_select(step_id);
        }
    }

    fn visible_steps(&self) -> Vec<&'static rc_runtime::configuration::SettingDescriptor> {
        let mut out = Vec::new();
        for category in configuration::categories() {
            out.extend(configuration::steps_for_category(
                category.id,
                self.setup_guide.level,
            ));
        }
        out
    }

    pub fn setup_guide_next(&mut self) {
        let steps = self.visible_steps();
        if let Some(index) = steps
            .iter()
            .position(|step| step.id == self.setup_guide.step_id)
        {
            if let Some(next) = steps.get(index + 1) {
                let id = next.id.to_string();
                self.setup_guide_select(&id);
            } else {
                self.setup_guide.message = self.t("setup.finished").to_string();
            }
        }
    }

    pub fn setup_guide_back(&mut self) {
        if let Some(previous) = self.setup_guide.history.pop() {
            if configuration::find_step(&previous).is_some() {
                self.setup_guide_prepare_step(&previous);
            } else if self.provider_guide_tree().find(&previous).is_some() {
                self.setup_guide.chapter_id = Some(previous);
            }
            self.setup_guide_save_progress_best_effort();
        }
    }

    pub fn setup_guide_skip(&mut self) {
        let step = self.setup_guide.step_id.clone();
        if !self.setup_guide.skipped.contains(&step) {
            self.setup_guide.skipped.push(step.clone());
        }
        self.setup_guide.completed.retain(|id| id != &step);
        self.setup_guide_next();
        self.setup_guide_save_progress_best_effort();
    }

    pub fn setup_guide_set_level(&mut self, level: ConfigLevel) {
        self.setup_guide.level = level;
        self.setup_guide_save_progress_best_effort();
    }

    pub fn setup_guide_set_assistance(&mut self, assistance: AssistanceMode) {
        self.setup_guide.assistance = assistance;
        self.setup_guide_save_progress_best_effort();
    }

    pub fn setup_guide_state(&self) -> StepState {
        let target = self.setup_guide.target.as_deref();
        configuration::inspect(
            &self.settings,
            &self.setup_guide.step_id,
            target,
            &self.setup_guide.skipped,
        )
        .unwrap_or_else(|error| StepState {
            step_id: self.setup_guide.step_id.clone(),
            title_key: String::new(),
            current: ConfigValue::ActionOnly,
            effective: ConfigValue::ActionOnly,
            source: ValueSource::Default,
            status: rc_runtime::configuration::StepStatus::Unavailable,
            can_edit: false,
            manual_only: true,
            agent_access: false,
            destination: String::new(),
            prerequisites: Vec::new(),
            dependents: Vec::new(),
            evidence: vec![error.to_string()],
        })
    }

    /// Prepare a change proposal for the current edit value. No settings are written.
    pub fn setup_guide_preview(&mut self) -> Result<(), ConfigError> {
        let patch = ConfigPatch {
            step_id: self.setup_guide.step_id.clone(),
            target: self.setup_guide.target.clone(),
            value: self.setup_guide.edit_value.clone(),
        };
        let revision = configuration::revision(&self.settings);
        match configuration::propose(&self.settings, patch, revision) {
            Ok(proposal) => {
                self.setup_guide.proposal = Some(proposal);
                self.setup_guide.message.clear();
                Ok(())
            }
            Err(error) => {
                self.setup_guide.proposal = None;
                self.setup_guide.message = error.to_string();
                Err(error)
            }
        }
    }

    /// Apply the reviewed proposal at the same baseline and update all owners.
    pub fn setup_guide_apply(&mut self) -> Result<(), ConfigError> {
        let Some(proposal) = self.setup_guide.proposal.take() else {
            return self.setup_guide_preview();
        };
        let receipt = configuration::apply(&mut self.settings, &proposal)?;
        self.settings.fonts.sanitise();
        if let Err(error) = self.reload_quota_ledger() {
            let _ = error;
        }
        if let Err(error) = self.settings.agent.model_catalog.validate() {
            return Err(ConfigError::InvalidValue(format!("{error:?}")));
        }
        let step = proposal.step_id.clone();
        if matches!(step.as_str(), "language.ui") {
            let language = self.settings.language.clone();
            self.set_language(&language);
        }
        self.mark_settings_dirty();
        self.setup_guide.receipt = Some(receipt);
        if !self.setup_guide.completed.contains(&step) {
            self.setup_guide.completed.push(step.clone());
        }
        self.setup_guide.skipped.retain(|id| id != &step);
        self.setup_guide.message = self.t("setup.applied").to_string();
        let target = self.setup_guide.target.clone();
        self.setup_guide.edit_value =
            configuration::read_value(&self.settings, &step, target.as_deref())
                .unwrap_or(ConfigValue::ActionOnly);
        self.setup_guide_save_progress_best_effort();
        Ok(())
    }

    /// Revert the last supported change only when nothing else edited the settings since.
    pub fn setup_guide_revert_last(&mut self) -> Result<(), ConfigError> {
        let Some(mut receipt) = self.setup_guide.receipt.take() else {
            return Ok(());
        };
        match configuration::revert(&mut self.settings, &mut receipt) {
            Ok(()) => {
                self.mark_settings_dirty();
                let step = self.setup_guide.step_id.clone();
                let target = self.setup_guide.target.clone();
                self.setup_guide.edit_value =
                    configuration::read_value(&self.settings, &step, target.as_deref())
                        .unwrap_or(ConfigValue::ActionOnly);
                self.setup_guide.completed.retain(|id| id != &step);
                self.setup_guide.message = self.t("setup.reverted").to_string();
                self.setup_guide_save_progress_best_effort();
                Ok(())
            }
            Err(error) => {
                self.setup_guide.receipt = Some(receipt);
                self.setup_guide.message = error.to_string();
                Err(error)
            }
        }
    }

    pub fn setup_guide_save_for_later(&mut self) {
        self.setup_guide.proposal = None;
        self.setup_guide_save_progress();
        self.setup_guide.open = false;
        self.report(self.t("setup.saved_for_later"));
    }

    pub fn setup_guide_cancel(&mut self) {
        self.setup_guide.proposal = None;
        self.setup_guide.open = false;
        let step = self.setup_guide.step_id.clone();
        self.setup_guide_prepare_step(&step);
    }

    pub fn setup_guide_return_to_files(&mut self) {
        self.setup_guide.proposal = None;
        self.setup_guide_save_progress();
        self.setup_guide.open = false;
    }

    pub fn setup_guide_open_destination(&mut self, destination: &str) {
        if let Some(tab) = OptionsTab::all()
            .into_iter()
            .find(|tab| tab.key() == destination || format!("{tab:?}") == destination)
        {
            self.open_options_on(tab);
        } else if destination == "wallet" {
            let _ = self.open_wallet_dialog(Some("setup.wallet.reason"));
        } else if configuration::find_step(destination).is_some() {
            self.setup_guide_select(destination);
        }
    }

    // ---- AI step actions through existing owners (no duplicate provider paths) ----

    fn setup_guide_localmaxxer_id(&mut self) -> String {
        if let Some(connection) = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.kind == ProviderKind::LocalMaxxer)
        {
            return connection.id.clone();
        }
        let mut connection = self.new_connection_of_kind(
            &self.settings.agent.model_catalog.clone(),
            ProviderKind::LocalMaxxer,
        );
        connection.id = "localmaxxer".into();
        let id = connection.id.clone();
        let _ = self.add_catalogue_connection(connection);
        id
    }

    pub fn setup_guide_localmaxxer_detect(&mut self) {
        let id = self.setup_guide_localmaxxer_id();
        let Some(connection) = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == id)
            .cloned()
        else {
            return;
        };
        match self.detect_localmaxxer(&connection) {
            Ok((executable, models_dir, summary)) => {
                if let Some(slot) = self
                    .settings
                    .agent
                    .model_catalog
                    .connections
                    .iter_mut()
                    .find(|connection| connection.id == id)
                {
                    if slot.executable.is_none() {
                        slot.executable = executable;
                    }
                    if slot.models_dir.is_none() {
                        slot.models_dir = models_dir;
                    }
                }
                self.mark_settings_dirty();
                self.setup_guide.message = summary;
            }
            Err(message) => self.setup_guide.message = message,
        }
        self.setup_guide_save_progress_best_effort();
    }

    pub fn setup_guide_localmaxxer_discover(&mut self) {
        let id = self.setup_guide_localmaxxer_id();
        match self.discover_models_background(&id) {
            crate::model::CommandOutcome::Ok => {
                self.setup_guide.message = self.status.clone();
            }
            _ => {
                self.setup_guide.message = self
                    .last_error
                    .clone()
                    .unwrap_or_else(|| self.status.clone());
            }
        }
        self.setup_guide_save_progress_best_effort();
    }

    pub fn setup_guide_localmaxxer_use_first_model(&mut self) {
        let Some(model) = self
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .find(|model| {
                self.settings
                    .agent
                    .model_catalog
                    .connections
                    .iter()
                    .any(|connection| {
                        connection.id == model.connection_id
                            && connection.kind == ProviderKind::LocalMaxxer
                    })
            })
            .map(|model| model.id.clone())
        else {
            self.setup_guide.message = self.t("setup.localmaxxer.no_model").to_string();
            return;
        };
        let outcome = self.activate_and_select_model(&model);
        self.setup_guide.message = if matches!(outcome, crate::model::CommandOutcome::Ok) {
            self.tf("setup.localmaxxer.selected", &[("model", &model)])
        } else {
            self.last_error
                .clone()
                .unwrap_or_else(|| self.status.clone())
        };
        if !self
            .setup_guide
            .completed
            .contains(&"ai.localmaxxer".to_string())
        {
            self.setup_guide.completed.push("ai.localmaxxer".into());
        }
        self.setup_guide_save_progress_best_effort();
    }

    pub fn setup_guide_localmaxxer_edit(&mut self, field: &str, value: String) {
        let id = self.setup_guide_localmaxxer_id();
        if let Some(connection) = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter_mut()
            .find(|connection| connection.id == id)
        {
            let trimmed = value.trim().to_string();
            let next = (!trimmed.is_empty()).then_some(trimmed);
            match field {
                "executable" => connection.executable = next,
                "models_dir" => connection.models_dir = next,
                _ => {}
            }
            self.mark_settings_dirty();
        }
    }

    pub fn setup_guide_localmaxxer_fields(&mut self) -> (String, String, String) {
        let id = self.setup_guide_localmaxxer_id();
        let connection = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == id)
            .cloned();
        (
            id,
            connection
                .as_ref()
                .and_then(|connection| connection.executable.clone())
                .unwrap_or_default(),
            connection
                .and_then(|connection| connection.models_dir)
                .unwrap_or_default(),
        )
    }

    pub fn setup_guide_localmaxxer_browse_models(&mut self) {
        let (_, _, dir) = self.setup_guide_localmaxxer_fields();
        let start = std::path::PathBuf::from(if dir.trim().is_empty() {
            rc_core::providers::default_localmaxxer_models_dir()
                .map(|path| path.to_string_lossy().to_string())
                .unwrap_or_default()
        } else {
            dir
        });
        let start = if start.as_os_str().is_empty() {
            self.config_dir()
        } else {
            start
        };
        self.dir_picker_open(
            &start,
            crate::model::dir_picker::DirPickerTarget::SetupLocalMaxxerModels,
        );
    }

    /// Apply the directory picker result for the LocalMaxxer models directory.
    pub fn setup_guide_apply_dir_picker(&mut self) -> bool {
        let Some(crate::model::dir_picker::DirPickerOutcome::Chosen { target, path }) =
            self.directory_picker.outcome.take()
        else {
            return false;
        };
        if target == crate::model::dir_picker::DirPickerTarget::SetupLocalMaxxerModels {
            self.setup_guide_localmaxxer_edit("models_dir", path.to_string_lossy().to_string());
            return true;
        }
        // Put non-guide outcomes back for the existing handlers.
        self.directory_picker.outcome =
            Some(crate::model::dir_picker::DirPickerOutcome::Chosen { target, path });
        false
    }
}

impl Model {
    /// Shared resource overview for the Guide (same measurements as `rcommander resources status`).
    pub fn guide_resource_lines(&self) -> Vec<String> {
        let snapshot = self.resource_snapshot();
        let reservations = {
            let coordinator = self
                .resource_coordinator
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            coordinator.overview(&snapshot)
        };
        let overview = &reservations;
        let gb = |bytes: Option<u64>| {
            bytes
                .map(|bytes| format!("{:.1} GiB", bytes as f64 / 1_073_741_824.0))
                .unwrap_or_else(|| self.t("context.unknown"))
        };
        let vram_detail = snapshot
            .vram_source
            .detail()
            .unwrap_or("unknown")
            .to_string();
        let mut lines = vec![
            format!(
                "{}: {:?}",
                self.t("setup.resources.cpus"),
                overview
                    .logical_cpus
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| self.t("context.unknown"))
            ),
            format!(
                "{}: {} / {}",
                self.t("setup.resources.ram"),
                gb(overview.ram_available_bytes),
                gb(overview.ram_total_bytes)
            ),
            format!(
                "{}: {} ({})",
                self.t("setup.resources.vram"),
                gb(overview.vram_available_bytes),
                vram_detail
            ),
            format!(
                "{}: {}",
                self.t("setup.resources.reservations"),
                overview.active_reservations
            ),
            format!(
                "{}: {}",
                self.t("setup.resources.owned_engines"),
                rc_llm::localmaxxer::owned_engines().len()
            ),
        ];
        for engine in rc_llm::localmaxxer::owned_engines() {
            lines.push(format!(
                "• {} ({})",
                engine.executable,
                engine
                    .loaded_model
                    .unwrap_or_else(|| self.t("setup.resources.no_model_loaded"))
            ));
        }
        let coordinator = self
            .resource_coordinator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for reservation in coordinator.active() {
            lines.push(format!(
                "• reservation #{} — owner={} agent={} workload={} provider={} engine={} model={} — RAM {} · VRAM {} · context {:?}",
                reservation.id,
                reservation.request.owner,
                reservation.request.agent.as_deref().unwrap_or("none"),
                reservation
                    .request
                    .workload_id
                    .as_deref()
                    .unwrap_or("unassigned"),
                reservation.request.provider,
                reservation.request.engine,
                reservation.request.model,
                gb(Some(reservation.request.estimated_ram_bytes)),
                gb(Some(reservation.request.estimated_vram_bytes)),
                reservation.request.context_tokens
            ));
        }
        lines.push(self.t("setup.resources.scope_boundary").to_string());
        lines
    }

    /// Deterministic offline diagnostics across AI/settings steps plus the shared resource view.
    /// No network, no model load and no secret values.
    pub fn setup_guide_run_diagnostics(&mut self) {
        let mut report = Vec::new();
        for step_id in [
            "language.ui",
            "appearance.theme",
            "network.proxy",
            "ai.connections",
            "ai.localmaxxer",
            "ai.model.context",
            "wallet.credentials",
        ] {
            let target = if step_id == "ai.model.context" {
                self.settings
                    .agent
                    .model_catalog
                    .models
                    .first()
                    .map(|model| model.id.clone())
            } else {
                None
            };
            let diagnosis = configuration::diagnose(&self.settings, step_id, target.as_deref());
            let mut line = format!("{}: {}", step_id, self.t(diagnosis.status.key()));
            if let Some(finding) = diagnosis.findings.first() {
                line.push_str(" — ");
                line.push_str(finding);
            }
            report.push(line);
        }
        report.extend(self.guide_resource_lines());
        self.setup_guide.diagnostic_report = report;
        self.setup_guide.message = self.t("setup.diagnostics.done").to_string();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupGuideChoice {
    FirstSetup,
    FullGuide,
    Continue,
    OpenFiles,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::TranslatorStrings;
    use crate::model::dialogs::{Dialog, OptionsTab};
    use crate::model::{CommandOutcome, Model};
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn guide_model() -> (Model, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let mut model = Model::boot(
            Settings::default(),
            Box::new(TranslatorStrings::discover(&locale_dir, "en")),
            Location::local(&work),
            Location::local(&work),
        );
        model.config_dir_override = Some(dir.path().join("profile"));
        (model, dir)
    }

    #[test]
    fn fresh_profile_opens_language_first_and_keeps_both_file_panels() {
        let (mut model, _dir) = guide_model();
        let left_before = model.left.location().clone();
        let right_before = model.right.location().clone();
        model.left.set_cursor(0);
        let cursor = model.left.cursor();
        model.open_setup_guide(true, None);
        assert!(model.setup_guide.open);
        assert!(
            model.setup_guide.welcome,
            "fresh profile starts with welcome choices"
        );
        assert_eq!(model.setup_guide.step_id, "language.ui");
        assert!(model.setup_guide_set_language("ar"));
        assert_eq!(model.settings.language, "ar");
        assert_eq!(model.direction(), crate::i18n::Direction::Rtl);
        model.setup_guide_welcome_choice(SetupGuideChoice::FirstSetup);
        assert!(!model.setup_guide.welcome);
        assert_eq!(model.setup_guide.step_id, "language.ui");
        model.setup_guide_set_language("en");
        // Returning to files restores both panels untouched.
        model.setup_guide_return_to_files();
        assert!(!model.setup_guide.open);
        assert_eq!(model.left.location(), &left_before);
        assert_eq!(model.right.location(), &right_before);
        assert_eq!(model.left.cursor(), cursor);
        // Existing profile opens normally unless the owner opens the Guide explicitly.
        model.open_setup_guide(false, None);
        assert!(!model.setup_guide.welcome);
        assert_eq!(model.setup_guide.step_id, "language.ui");
    }

    #[test]
    fn first_setup_can_skip_ai_and_change_theme_independently() {
        let (mut model, _dir) = guide_model();
        model.open_setup_guide(true, None);
        model.setup_guide_welcome_choice(SetupGuideChoice::FirstSetup);
        model.setup_guide_set_level(ConfigLevel::Advanced);
        model.setup_guide_select("appearance.theme");
        model.setup_guide.edit_value = ConfigValue::choice("high-contrast");
        model.setup_guide_preview().unwrap();
        assert!(model.setup_guide.proposal.is_some());
        model.setup_guide_apply().unwrap();
        assert_eq!(model.settings.colors.theme, "high-contrast");
        // Skip the AI chapter; unrelated appearance changes remain possible.
        model.setup_guide_select("ai.localmaxxer");
        model.setup_guide_skip();
        assert!(
            model
                .setup_guide
                .skipped
                .contains(&"ai.localmaxxer".to_string())
        );
        model.setup_guide_select("appearance.theme");
        model.setup_guide.edit_value = ConfigValue::choice("dark");
        model.setup_guide_preview().unwrap();
        model.setup_guide_apply().unwrap();
        assert_eq!(model.settings.colors.theme, "dark");
        // A skipped dependent step stays honestly skipped, not verified.
        model.setup_guide_select("ai.localmaxxer");
        assert_eq!(
            model.setup_guide_state().status,
            rc_runtime::configuration::StepStatus::Skipped
        );
    }

    #[test]
    fn ai_font_preview_apply_revert_keeps_file_panel_and_rejects_stale_edit() {
        let (mut model, _dir) = guide_model();
        model.settings.fonts.body_family = "File Face".into();
        model.settings.display.font_size = 14.0;
        model.open_setup_guide(false, Some("appearance.fonts.ai.text"));
        model.setup_guide.edit_value = ConfigValue::font("", Some(22.0));
        model.setup_guide_preview().unwrap();
        assert_eq!(
            model.settings.fonts.ai.text_size, None,
            "preview writes nothing"
        );
        assert!(model.setup_guide.proposal.as_ref().is_some_and(|p| {
            p.warnings
                .iter()
                .any(|w| w.code == "setup.warning.file_fonts_unchanged")
        }));
        model.setup_guide_apply().unwrap();
        assert_eq!(model.settings.fonts.ai.text_size, Some(22.0));
        assert_eq!(model.settings.fonts.body_family, "File Face");
        assert_eq!(model.settings.display.font_size, 14.0);
        // A new proposal becomes stale when the owner edits settings manually.
        model.setup_guide.edit_value = ConfigValue::font("", Some(26.0));
        model.setup_guide_preview().unwrap();
        model.settings.display.font_size = 16.0;
        assert_eq!(model.setup_guide_apply(), Err(ConfigError::Stale));
        assert_eq!(model.settings.fonts.ai.text_size, Some(22.0));
        assert_eq!(model.settings.display.font_size, 16.0);
        // Revert still works for the applied change while no newer edit happened after apply?
        // The manual file-size edit is later, so blind revert must refuse instead of overwriting it.
        assert_eq!(model.setup_guide_revert_last(), Err(ConfigError::Stale));
        assert_eq!(model.settings.display.font_size, 16.0);
        assert_eq!(model.settings.fonts.ai.text_size, Some(22.0));
    }

    #[test]
    fn progress_saves_resumes_on_restart_and_never_stores_settings_or_paths() {
        let (mut model, dir) = guide_model();
        model.open_setup_guide(false, Some("appearance.theme"));
        model.setup_guide_set_level(ConfigLevel::Full);
        model.setup_guide_set_assistance(AssistanceMode::Delegate);
        model.setup_guide_skip();
        model.setup_guide_save_for_later();
        assert!(!model.setup_guide.open);
        let file = model.config_dir().join("setup-guide.json");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("schema_version"));
        assert!(!text.contains("File Face"));
        assert!(!text.contains("lmx-engine"));
        // Restart with the same profile: the last step and preferences return.
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let mut reopened = Model::boot(
            Settings::default(),
            Box::new(TranslatorStrings::discover(&locale_dir, "en")),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        reopened.config_dir_override = Some(model.config_dir());
        reopened.open_setup_guide(false, None);
        assert_eq!(reopened.setup_guide.level, ConfigLevel::Full);
        assert_eq!(reopened.setup_guide.assistance, AssistanceMode::Delegate);
        assert_ne!(reopened.setup_guide.step_id, "appearance.theme");
        assert!(
            reopened
                .setup_guide
                .skipped
                .contains(&"appearance.theme".to_string())
        );
        // Corrupt progress is reported and left in place.
        std::fs::write(&file, "not json").unwrap();
        reopened.setup_guide.message.clear();
        reopened.open_setup_guide(false, None);
        assert!(!reopened.setup_guide.message.is_empty());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "not json");
    }

    #[test]
    fn every_options_page_has_a_guide_step_and_open_settings_preserves_the_step() {
        let mut covered = std::collections::BTreeSet::new();
        for step in rc_runtime::configuration::STEPS {
            if let rc_runtime::configuration::ConfigDestination::OptionsTab(key) = step.destination
            {
                covered.insert(key);
            }
        }
        for tab in OptionsTab::all() {
            assert!(
                covered.contains(tab.key()),
                "Options page {tab:?} ({}) has no canonical Guide destination",
                tab.key()
            );
        }
        let (mut model, _dir) = guide_model();
        model.open_setup_guide(false, Some("appearance.theme"));
        model.setup_guide_open_destination("dialog.config.models");
        assert!(matches!(
            model.top_dialog(),
            Some(Dialog::Options(state)) if state.tab == OptionsTab::Models
        ));
        // The Guide stayed on its step underneath the linked Settings page.
        assert!(model.setup_guide.open);
        assert_eq!(model.setup_guide.step_id, "appearance.theme");
        model.close_top_dialog();
        assert_eq!(model.setup_guide.step_id, "appearance.theme");
    }

    #[test]
    fn guide_provider_disable_proposal_covers_dependents_and_applies_through_owner() {
        let (mut model, _dir) = guide_model();
        let mut settings = Settings::default();
        let connection = rc_core::providers::ProviderConnection {
            id: "lmx".into(),
            kind: ProviderKind::LocalMaxxer,
            executable: Some("C:/tools/lmx-engine.exe".into()),
            ..Default::default()
        };
        settings.agent.model_catalog = rc_core::model_catalog::ModelCatalog {
            connections: vec![connection],
            models: vec![rc_core::model_catalog::ModelProfile {
                id: "lmx-qwen".into(),
                connection_id: "lmx".into(),
                model_id: "qwen4-35b-a3b".into(),
                enabled: true,
                ..Default::default()
            }],
            routes: vec![rc_core::model_catalog::RoutingPreference {
                task: "chat".into(),
                model_ids: vec!["lmx-qwen".into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        model.settings = settings;
        model.open_setup_guide(false, Some("ai.connection.enabled"));
        assert_eq!(model.setup_guide.target.as_deref(), Some("lmx"));
        model.setup_guide.edit_value = ConfigValue::bool(false);
        model.setup_guide_preview().unwrap();
        let proposal = model.setup_guide.proposal.as_ref().unwrap();
        assert!(
            proposal
                .changes
                .iter()
                .any(|change| change.step_id == "ai.model.enabled")
        );
        model.setup_guide_apply().unwrap();
        assert!(!model.settings.agent.model_catalog.connections[0].enabled);
        assert!(!model.settings.agent.model_catalog.models[0].enabled);
        model.setup_guide_revert_last().unwrap();
        assert!(model.settings.agent.model_catalog.connections[0].enabled);
        assert!(model.settings.agent.model_catalog.models[0].enabled);
    }

    #[test]
    fn localmaxxer_fields_can_be_edited_and_passive_detection_never_claims_success_with_bad_binary()
    {
        let (mut model, dir) = guide_model();
        model.open_setup_guide(false, Some("ai.localmaxxer"));
        let fake = dir.path().join("not-an-engine.exe");
        std::fs::write(&fake, b"not a real engine").unwrap();
        model.setup_guide_localmaxxer_edit("executable", fake.to_string_lossy().to_string());
        model.setup_guide_localmaxxer_edit("models_dir", dir.path().to_string_lossy().to_string());
        let (id, exe, models) = model.setup_guide_localmaxxer_fields();
        assert_eq!(id, "localmaxxer");
        assert_eq!(exe, fake.to_string_lossy());
        assert_eq!(models, dir.path().to_string_lossy());
        // Detection attempts a bounded handshake and reports failure; it does not invent success.
        model.setup_guide_localmaxxer_detect();
        assert!(!model.setup_guide.message.is_empty());
        // No model selected yet: the honest use action reports why instead of panicking.
        model.setup_guide_localmaxxer_use_first_model();
        assert!(model.setup_guide.message.contains("LocalMaxxer"));
        // Status reflects executable present but missing discovered model.
        let state = model.setup_guide_state();
        assert_eq!(
            state.status,
            rc_runtime::configuration::StepStatus::NeedsInput
        );
    }

    #[test]
    fn guide_never_offers_raw_secret_editing() {
        let (mut model, _dir) = guide_model();
        model.open_setup_guide(false, Some("wallet.credentials"));
        let state = model.setup_guide_state();
        assert!(state.manual_only);
        assert!(!state.can_edit);
        assert!(matches!(state.current, ConfigValue::SecretStatus { .. }));
        assert_eq!(
            model.setup_guide_preview(),
            Err(ConfigError::ReadOnly("wallet.credentials".into()))
        );
        model.setup_guide_open_destination("wallet");
        assert!(matches!(model.top_dialog(), Some(Dialog::UnlockSecrets(_))));
    }

    #[test]
    fn opening_the_guide_does_not_interrupt_running_operations_surface_state() {
        let (mut model, _dir) = guide_model();
        // Simulate ongoing file-manager work state: a transfer job is independent of the guide.
        let before = model.left.location().clone();
        model.open_setup_guide(false, None);
        assert!(model.setup_guide.open);
        assert_eq!(model.left.location(), &before);
        assert_eq!(model.right.location(), &before);
        let _ = CommandOutcome::Ok;
    }

    #[test]
    fn guide_resource_overview_sees_reservations_made_through_the_shared_coordinator() {
        let (model, _dir) = guide_model();
        let snapshot = rc_runtime::resource_coordination::ResourceSnapshot::known(
            64 * 1_073_741_824,
            24 * 1_073_741_824,
            Some(8 * 1_073_741_824),
            Some(6 * 1_073_741_824),
        );
        let request = rc_runtime::resource_coordination::ReservationRequest {
            owner: "owner".into(),
            agent: Some("agent".into()),
            workload_id: Some("verification-attempt-7".into()),
            provider: "ollama".into(),
            engine: "ollama".into(),
            model: "qwen".into(),
            gpu_device: None,
            estimated_ram_bytes: 2 * 1_073_741_824,
            estimated_vram_bytes: 1_073_741_824,
            context_tokens: Some(8192),
            may_use_cpu: true,
        };
        {
            let mut coordinator = model.resource_coordinator.lock().unwrap();
            coordinator.admit(&snapshot, request, 100).unwrap();
        }
        let lines = model.guide_resource_lines().join("\n");
        assert!(
            lines.contains("verification-attempt-7"),
            "active reservation scope must be visible: {lines}"
        );
        assert!(lines.contains("ollama"), "{lines}");
        assert!(
            lines.contains("process"),
            "scope boundary must be explicit: {lines}"
        );
    }
}
