//! Starting and steering a workload run from the application (Phase 25.11.3, priority A1).
//!
//! The workload board could already *show* durable work and *control* a record somebody else had
//! made. This module is what makes it an execution surface: it turns "run this workload" into a
//! [`rc_runtime::workload_exec::RunSpec`] built from the owner's own configuration, hands it to the
//! one registry that owns execution sessions, and drains what the run reports back into the model.
//!
//! Three boundaries are worth stating because they are easy to cross by accident.
//!
//! **The GUI thread never runs work.** It builds a specification, sends flags and reads events. That
//! is why the window stays responsive while a workload runs, and why closing a panel or a detached
//! window can neither terminate, duplicate nor restart anything.
//!
//! **The specification is a snapshot of decisions, not a handle on the model.** The catalogue, the
//! policy, the ledger, the disclosure decision and the threshold are copied when the run starts, so
//! an edit made while the work runs cannot silently widen what it is allowed to do.
//!
//! **Nothing here decides authority.** The authorizer is the same policy engine that decides every
//! file operation, the disclosure decision is the owner's own setting, and a handover asks for the
//! permission of the exact destination it would disclose to.

use super::{CommandOutcome, Model};
use crate::model::workloadpane::WorkloadActionResult;
use rc_core::model_catalog::ModelCatalog;
use rc_core::providers::ProviderConnection;
use rc_core::quota::QuotaLedger;
use rc_core::routing;
use rc_runtime::workload_approval::{ApprovalDecision, ApprovalRequest};
use rc_runtime::workload_exec::{self, CapacitySource, RunSpec, RunStatus};
use rc_runtime::workload_run::Reason;
use std::sync::{Arc, Mutex};

/// The routing task a workload's routing and handover decisions are keyed by.
///
/// The same key the board's manual review uses, so a run and a review cannot disagree about which
/// alternatives exist.
const WORKLOAD_TASK: &str = "chat";

/// An estimated prompt size, in tokens, for the router's reservation arithmetic.
///
/// An estimate is all a client can honestly claim: the real prompt is built from the step and the
/// capability vocabulary, and the reservation is completed by the output reserve.
const PROMPT_ESTIMATE: u64 = 128;

impl Model {
    /// Start a workload: durably resume it and execute it on a worker thread.
    ///
    /// A paused workload is continued by the same action, because "run this" is what the owner means
    /// in both cases. One run per workload: a second request while the first is live is refused
    /// rather than queued, so nothing can work the same record twice.
    pub fn start_workload(&mut self, id: &str) -> Result<WorkloadActionResult, String> {
        if self.workload_runs.is_running(id) {
            return Err(self.t("workload.run.already_running"));
        }
        let entry = self
            .workload_entry(id)
            .ok_or_else(|| self.t("workload.run.no_record"))?;
        if entry.finished() {
            return Err(self.t("workload.run.finished"));
        }
        let catalogue = self.settings.agent.model_catalog.clone();
        let ledger = self.load_quota_ledger()?;
        let model_id = self.workload_model(&catalogue, &ledger, entry.provider())?;
        let binding = rc_core::providers::resolve(&catalogue, &model_id)
            .map_err(|error| self.tf("workload.error", &[("reason", &format!("{error:?}"))]))?;
        let connection = catalogue
            .connections
            .iter()
            .find(|connection| connection.id == binding.connection_id)
            .cloned();
        let allow_remote = self.remote_inference_allowed();
        // A remote destination is a disclosure, and the owner's own setting is what decides it. It
        // is checked here as well as in admission so the owner is told why nothing started rather
        // than meeting a refusal deep inside a worker thread.
        if !binding.local && !allow_remote {
            return Err(self.t("workload.run.remote_not_allowed"));
        }
        let local = binding.local;
        let quota_ids = binding.quota_ids.clone();
        let mut spec = RunSpec::new(
            self.config_dir(),
            id,
            model_id.clone(),
            catalogue.clone(),
            ledger,
            self.policy.clone(),
        )
        .with_quota_ids(quota_ids)
        .allowing_remote(allow_remote);
        spec.task = WORKLOAD_TASK.to_owned();
        spec.capacity_warning = self.settings.agent.capacity_warning_percent;
        // A workload may propose a consequential operation: what it may actually touch is decided by
        // the policy snapshot above, and every consequential operation is then put to the owner as a
        // question before it runs. Neither of those is relaxed by this flag.
        spec.allow_external_effects = true;
        // The wait is the owner's, not the application's: long enough to read a question, bounded so
        // a window nobody is watching cannot hold an executor open.
        spec.approval_timeout = std::time::Duration::from_secs(
            self.settings.agent.response_wait_seconds.clamp(30, 3_600),
        );
        spec.privacy = rc_core::knowledge::Privacy::Private;
        // A local provider's capacity can be read as far as it can honestly be read; everything
        // else leaves the reading to the durable token ledger, and a provider nothing can read stays
        // unknown instead of being given an invented allowance.
        spec.capacity = match (&connection, local) {
            (Some(connection), true) => self.capacity_source(connection),
            _ => CapacitySource::None,
        };
        let backend = self.run_backend(&catalogue);
        let outcome = self
            .workload_runs
            .start(spec, backend)
            .map(|_| ())
            .map_err(|refusal| refusal.reason());
        match outcome {
            Ok(()) => Ok(WorkloadActionResult::Started { provider: model_id }),
            Err(reason) => Err(self.tf("workload.error", &[("reason", &reason)])),
        }
    }

    /// True when a run of this workload is executing in this process right now.
    pub fn workload_running(&mut self, id: &str) -> bool {
        self.workload_runs.is_running(id)
    }

    /// The live status of a workload's run, when this application owns one.
    pub fn workload_run_status(&mut self, id: &str) -> Option<&RunStatus> {
        self.workload_runs.status(id)
    }

    /// Ask a live run to stop at its next safe point and record a pause the owner may resume.
    pub fn pause_workload_run(&mut self, id: &str) -> Result<WorkloadActionResult, String> {
        if self.workload_runs.pause(id) {
            Ok(WorkloadActionResult::Pausing)
        } else {
            Err(self.t("workload.run.not_running"))
        }
    }

    /// Ask a live run to stop at its next safe point, recording the owner's cancellation.
    ///
    /// A workload that is not executing is cancelled durably straight away, which is the same
    /// distinction the board already made between a live stop and a recorded one.
    pub fn stop_workload(&mut self, id: &str) -> Result<WorkloadActionResult, String> {
        if self.workload_runs.cancel(id) {
            return Ok(WorkloadActionResult::Stopping);
        }
        self.cancel_workload(id)
    }

    /// Signal every live run to stop at a safe point because the application is closing.
    ///
    /// This is the orderly shutdown the plan requires: each run records an application-shutdown
    /// pause at a checkpoint, so a restart finds work that says what happened instead of work that
    /// looks abandoned.
    pub fn shutdown_workload_runs(&mut self) {
        self.workload_runs.shutdown_all();
    }

    /// Drain every event from every run.
    ///
    /// Returns true while work is still running, so the caller knows to ask for another repaint.
    pub fn poll_workload_runs(&mut self) -> bool {
        let events = self.workload_runs.poll_all();
        let mut messages: Vec<String> = Vec::new();
        for (id, event) in events {
            match event {
                workload_exec::RunEvent::Ended(reason) => {
                    // Nothing can answer a question whose run has ended, so none is left on screen
                    // pretending it still could.
                    self.workload_approvals.forget(&id);
                    messages.push(self.describe_run_stop(&id, &reason));
                }
                workload_exec::RunEvent::NeedsApproval {
                    id: question,
                    request,
                } => {
                    self.workload_approvals.open(question, &id, request);
                    self.dialogs.retain(|dialog| {
                        !matches!(dialog, crate::model::Dialog::WorkloadApproval(_))
                    });
                    self.open_next_workload_approval();
                }
                workload_exec::RunEvent::Handed { from, to, .. } => {
                    messages.push(self.tf("workload.run.handed", &[("from", &from), ("to", &to)]));
                }
                workload_exec::RunEvent::Paused { kind, detail, .. } => {
                    let reason = detail.unwrap_or_else(|| self.t(kind.label_key()));
                    messages.push(self.tf("workload.run.paused", &[("reason", &reason)]));
                }
                // Progress and capacity readings are drawn from the status the registry keeps; a
                // message per slice would make the status line unreadable.
                workload_exec::RunEvent::Started { .. }
                | workload_exec::RunEvent::Progress { .. }
                | workload_exec::RunEvent::Capacity(_) => {}
            }
        }
        for message in messages {
            self.report(message);
        }
        self.workload_runs.live() > 0
    }

    /// The sentence the owner reads when a run stops, naming what actually happened.
    fn describe_run_stop(&self, id: &str, reason: &Reason) -> String {
        match reason {
            Reason::Finished => self.tf("workload.run.finished", &[("id", id)]),
            Reason::Cancelled => self.tf("workload.run.cancelled", &[("id", id)]),
            Reason::Suspended { kind, .. } => {
                let pause = self.t(kind.label_key());
                self.tf("workload.run.suspended", &[("id", id), ("reason", &pause)])
            }
            Reason::AwaitingHuman { step } => {
                self.tf("workload.run.awaiting", &[("id", id), ("step", step)])
            }
            Reason::MissingCapability { step, capability } => self.tf(
                "workload.run.missing_capability",
                &[("id", id), ("step", step), ("capability", capability)],
            ),
            Reason::Refused { reason, .. } => {
                self.tf("workload.run.refused", &[("id", id), ("reason", reason)])
            }
            Reason::UnknownEffect { step, .. } | Reason::Uncertain { step, .. } => {
                self.tf("workload.run.uncertain", &[("id", id), ("step", step)])
            }
            Reason::Deadlocked => self.tf("workload.run.deadlocked", &[("id", id)]),
            Reason::StepLimit(_) => self.tf("workload.run.finished", &[("id", id)]),
            Reason::Journal(reason) => {
                self.tf("workload.run.journal", &[("id", id), ("reason", reason)])
            }
            Reason::NotOwned(reason) => {
                self.tf("workload.run.not_owned", &[("id", id), ("reason", reason)])
            }
        }
    }

    /// The catalogue model this workload runs on.
    ///
    /// A workload that already names one keeps it: that is the assignment the owner approved, and
    /// silently re-routing paused work would be a different decision. A workload that names none is
    /// routed through the same router the chat uses, so its first assignment is explainable.
    fn workload_model(
        &self,
        catalogue: &ModelCatalog,
        ledger: &Arc<Mutex<QuotaLedger>>,
        recorded: Option<&str>,
    ) -> Result<String, String> {
        if let Some(model_id) = recorded
            && rc_core::providers::resolve(catalogue, model_id).is_ok()
        {
            return Ok(model_id.to_string());
        }
        let quota = ledger
            .lock()
            .map_err(|_| self.t("workload.run.ledger_poisoned"))?
            .clone();
        let mut requirement =
            routing::Workload::text(WORKLOAD_TASK, PROMPT_ESTIMATE, PROMPT_ESTIMATE);
        requirement.allow_remote = self.remote_inference_allowed();
        let now = chrono::Local::now().timestamp();
        match routing::choose(catalogue, &quota, &requirement, now).model_id() {
            Some(model_id) => Ok(model_id.to_string()),
            None => Err(self.t("workload.run.no_model")),
        }
    }

    /// The transport the run dispatches through.
    ///
    /// The real one is the application's own backend, so a workload request crosses the same proxy,
    /// TLS and credential boundary every chat request does. A test can inject its own transport; it
    /// is shared behind an `Arc` because the run owns it on another thread.
    fn run_backend(&self, catalogue: &ModelCatalog) -> std::sync::Arc<dyn rc_runtime::Backend> {
        if let Some(backend) = &self.ai_backend {
            return backend.clone();
        }
        std::sync::Arc::new(rc_runtime::LlmBackend {
            timeout: Some(std::time::Duration::from_secs(
                self.settings.agent.response_wait_seconds.max(1),
            )),
            generation_timeout: None,
            proxy: self.settings.proxy.clone(),
            credentials: self.provider_credentials(catalogue.connections.iter()),
        })
    }

    /// The capacity reading a local connection can honestly provide.
    ///
    /// A local inference server meters nothing, so what can be read is whether it answers at all.
    /// The adapter is built on the worker thread through the same transport, proxy and credential
    /// store every other exchange uses, and it never turns what it finds into a percentage.
    fn capacity_source(&self, connection: &ProviderConnection) -> CapacitySource {
        if self.ai_provider.is_some() {
            // An injected test transport is not a server: reading capacity from it would prove
            // nothing about any provider.
            return CapacitySource::None;
        }
        let connection = connection.clone();
        let backend = rc_runtime::LlmBackend {
            timeout: Some(std::time::Duration::from_secs(5)),
            generation_timeout: None,
            proxy: self.settings.proxy.clone(),
            credentials: self.provider_credentials(std::iter::once(&connection)),
        };
        let id = connection.id.clone();
        CapacitySource::Adapter(Box::new(move || {
            let label = format!("{} ({})", connection.id, connection.base_url);
            let provider = backend.provider_for_connection(&connection);
            (
                label,
                Box::new(rc_runtime::capacity::AvailabilityReader::new(
                    provider,
                    id.clone(),
                )) as Box<dyn rc_core::provider_capacity::Reader>,
            )
        }))
    }

    /// The sentence for a started workload.
    pub(crate) fn describe_start(&self, result: &WorkloadActionResult) -> String {
        match result {
            WorkloadActionResult::Started { provider } => {
                self.tf("workload.run.started", &[("provider", provider)])
            }
            WorkloadActionResult::Pausing => self.t("workload.run.pausing"),
            WorkloadActionResult::Stopping => self.t("workload.run.stopping"),
            other => format!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::model::workloadpane::WorkloadActionResult;
    use crate::model::{Model, Side};
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
    use rc_core::providers::ProviderConnection;
    use rc_llm::{ChatReply, ChatRequest, LlmError};
    use rc_runtime::workload_run::Reason;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::time::Duration;

    /// A backend that answers a step plan and then an operation plan for every step.
    struct PlannerBackend {
        answers: Mutex<VecDeque<String>>,
        asked: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl PlannerBackend {
        /// `answers` operation plans, for a workload whose steps the record already holds.
        fn new(answers: usize) -> Self {
            let mut queue: VecDeque<String> = VecDeque::new();
            for _ in 0..answers {
                queue.push_back(
                    "{\"operations\": [{\"id\": \"host\", \"capability\": \"runtime.system\", \
                     \"intent\": \"read the host inventory\", \"input\": \"\"}]}"
                        .to_string(),
                );
            }
            Self {
                answers: Mutex::new(queue),
                asked: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }
        }

        /// A handle that keeps counting calls after the backend is moved into a run.
        fn counter(&self) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
            self.asked.clone()
        }
    }

    impl rc_runtime::Backend for PlannerBackend {
        fn chat(
            &self,
            _resolved: &rc_core::providers::ResolvedModel,
            _request: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            self.asked
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let content = self
                .answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| String::from("{\"operations\": []}"));
            Ok(ChatReply {
                content,
                model: "tiny:1b".into(),
                done_reason: Some("stop".into()),
                prompt_tokens: Some(100),
                answer_tokens: Some(20),
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    /// A model whose profile points at a temporary workspace, with one local catalogue model.
    fn model(fixture: &std::path::Path, profile: &std::path::Path) -> Model {
        let mut settings = Settings::default();
        settings.agent.model_catalog = catalogue();
        settings.agent.allow_remote_models = false;
        let home = tempfile::tempdir().unwrap();
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        let mut model = Model::boot(
            settings,
            Box::new(strings),
            Location::local(profile),
            Location::local(home.path()),
        );
        model.config_dir_override = Some(fixture.to_path_buf());
        model
    }

    fn catalogue() -> ModelCatalog {
        ModelCatalog {
            connections: vec![ProviderConnection::new("local", "http://127.0.0.1:11434")],
            models: vec![ModelProfile {
                id: "tiny".into(),
                connection_id: "local".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                context_tokens: Some(8_192),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            }],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: vec!["tiny".into()],
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        }
    }

    /// One durable workload in the profile, with no steps: the run plans them.
    fn workload(dir: &std::path::Path, id: &str) {
        use rc_core::workload::{Journal, Workload};
        let journal = Journal::in_profile(dir);
        let now = 1_000;
        let mut record = Workload::new(id, "survey the workspace", now);
        {
            let mut session = rc_core::workload::Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("tiny", now).unwrap();
            session
                .add(
                    rc_core::workload::StepSpec::new("look", "read the host")
                        .accepting("runtime.system"),
                )
                .unwrap();
        }
    }

    #[test]
    fn starting_a_workload_without_a_configured_model_starts_nothing() {
        // A profile with no catalogue has nothing to send to, and the owner is told so instead of
        // meeting a failure inside a worker thread.
        let profile = tempfile::tempdir().unwrap();
        let fixture = tempfile::tempdir().unwrap();
        workload(fixture.path(), "survey");
        let mut settings_only = Model::for_test(
            Settings::default(),
            Location::local(profile.path()),
            Location::local(profile.path()),
        );
        settings_only.config_dir_override = Some(fixture.path().to_path_buf());
        let refusal = settings_only
            .start_workload("survey")
            .expect_err("no model is configured");
        assert!(refusal.contains("model"), "{refusal}");
        assert!(!settings_only.workload_running("survey"));
        // The record is untouched.
        let entry = settings_only.workload_entry("survey").unwrap();
        assert_eq!(entry.status.total, 1);
        assert!(entry.status.pause.is_none());
    }

    #[test]
    fn a_started_workload_runs_through_the_injected_transport_and_the_view_sees_it() {
        let fixture = tempfile::tempdir().unwrap();
        workload(fixture.path(), "survey");
        let mut model = model(fixture.path(), fixture.path());
        let backend = PlannerBackend::new(1);
        let asked = backend.counter();
        model.ai_backend = Some(std::sync::Arc::new(backend));
        let started = model.start_workload("survey").unwrap();
        assert!(
            matches!(&started, WorkloadActionResult::Started { provider } if provider == "tiny"),
            "{started:?}"
        );
        // The work really runs while the model is only polling, as the GUI thread does.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            model.poll_workload_runs();
            if let Some(status) = model.workload_run_status("survey")
                && status.stop.is_some()
            {
                assert_eq!(status.stop, Some(Reason::Finished));
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the run never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        // The run asked the model for exactly one thing: the plan for the one step in the record.
        // The steps were never re-planned, because the record already held them.
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 1);
        // The durable record holds a completed step, written by the executor.
        let entry = model.workload_entry("survey").unwrap();
        assert_eq!(entry.status.completed, 1);
        assert_eq!(entry.status.total, 1);
        assert!(entry.finished());
        // And the board may no longer offer to start it.
        assert!(!entry.options.can_start);
    }

    #[test]
    fn a_second_start_while_the_first_runs_is_refused_and_a_stop_is_recorded() {
        let fixture = tempfile::tempdir().unwrap();
        workload(fixture.path(), "survey");
        let mut model = model(fixture.path(), fixture.path());
        // Many steps and a slow transport, so the run is demonstrably live while the test looks.
        let backend = PlannerBackend::new(50);
        model.ai_backend = Some(std::sync::Arc::new(backend));
        model.start_workload("survey").unwrap();
        assert!(model.workload_running("survey"));
        let refusal = model
            .start_workload("survey")
            .expect_err("one execution session per workload");
        assert!(refusal.to_lowercase().contains("running"), "{refusal}");
        // Stopping the live run asks it to stop; the run then records the owner's own reason.
        assert_eq!(
            model.stop_workload("survey").unwrap(),
            WorkloadActionResult::Stopping
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while model.workload_running("survey") {
            assert!(std::time::Instant::now() < deadline, "the run never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        // The record says the owner stopped it and nothing may continue it automatically.
        let entry = model.workload_entry("survey").unwrap();
        assert_eq!(
            entry.pause_kind(),
            Some(rc_core::provider_capacity::PauseKind::OwnerCancelled)
        );
        assert!(!entry.options.can_hand_over);
    }

    #[test]
    fn a_pause_request_is_refused_when_nothing_is_running() {
        let fixture = tempfile::tempdir().unwrap();
        workload(fixture.path(), "survey");
        let mut model = model(fixture.path(), fixture.path());
        let refusal = model
            .pause_workload_run("survey")
            .expect_err("nothing is running to pause");
        assert!(!refusal.is_empty());
        // And a workload that is not running is cancelled durably instead, which is the same
        // distinction the board already made between a live stop and a recorded one.
        assert_eq!(
            model.stop_workload("survey").unwrap(),
            WorkloadActionResult::Paused(rc_core::provider_capacity::PauseKind::OwnerCancelled)
        );
    }

    #[test]
    fn a_remote_model_is_refused_when_remote_inference_is_switched_off() {
        let fixture = tempfile::tempdir().unwrap();
        workload(fixture.path(), "survey");
        let mut model = model(fixture.path(), fixture.path());
        let mut catalogue = model.settings.agent.model_catalog.clone();
        catalogue.models[0].local = false;
        model.settings.agent.model_catalog = catalogue;
        model.settings.agent.allow_remote_models = false;
        let refusal = model
            .start_workload("survey")
            .expect_err("a remote destination needs the owner's permission");
        assert!(refusal.to_lowercase().contains("remote"), "{refusal}");
        assert!(!model.workload_running("survey"));
    }

    #[test]
    fn the_board_offers_a_start_and_withdraws_it_while_the_work_runs() {
        use crate::ui::workload_view;
        let fixture = tempfile::tempdir().unwrap();
        workload(fixture.path(), "survey");
        let mut model = model(fixture.path(), fixture.path());
        let (rows, _) = workload_view::rows(&mut model);
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].running);
        assert!(rows[0].can_start, "unfinished work may be started");
        assert!(!rows[0].can_pause, "nothing is running to pause");
        // With a live run the same record offers a pause and no second start.
        model.ai_backend = Some(std::sync::Arc::new(PlannerBackend::new(50)));
        model.start_workload("survey").unwrap();
        let (rows, _) = workload_view::rows(&mut model);
        assert!(rows[0].running);
        assert!(rows[0].can_pause);
        assert!(!rows[0].can_start);
        assert!(!rows[0].can_resume);
        model.stop_workload("survey").unwrap();
        let mut guard = model;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while guard.workload_running("survey") {
            assert!(std::time::Instant::now() < deadline, "the run never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_run_surface_is_the_same_in_both_panels_and_the_window() {
        // The status view is drawn by one function for three hosts, so a run reaches all three
        // without a second window framework: this is the property that makes that true.
        let fixture = tempfile::tempdir().unwrap();
        workload(fixture.path(), "survey");
        let mut model = model(fixture.path(), fixture.path());
        for side in [Side::Left, Side::Right] {
            assert_eq!(
                model.set_panel_workload(side, true),
                crate::model::CommandOutcome::Ok
            );
            let (rows, _) = crate::ui::workload_view::rows(&mut model);
            assert_eq!(rows.len(), 1);
            assert!(rows[0].can_start);
        }
        assert_eq!(
            model.open_workload_window(),
            crate::model::CommandOutcome::Ok
        );
        assert!(model.show_workload_window);
    }
}

/// The output reserve kept back from a rescue model's context.
///
/// A recovery answer is one small JSON object, so the reserve is small on purpose: what must never
/// be traded away for it is the *question*, which carries the facts the answer may not invent.
const RESCUE_OUTPUT_RESERVE: u64 = 512;

impl Model {
    /// Ask for a proposal about an interrupted workload.
    ///
    /// The record's own deterministic proposal always exists; a rescue model can only add a summary
    /// and a suggested next step, both checked against the record by
    /// [`rc_core::rescue::review`] before they are shown. Nothing here writes to the workload and
    /// nothing here grants anything: a proposal is read by a person, not executed by the
    /// application.
    pub fn rescue_workload(&mut self, id: &str) -> Result<WorkloadActionResult, String> {
        let (workload, _journal) = self.open_workload(id)?;
        let inspection = rc_core::rescue::inspect(&workload);
        let configured = self.settings.agent.rescue_model.clone().unwrap_or_default();
        let model_id = configured.trim().to_string();
        // The prompt is built against the model's real working context, or not at all. A context
        // the catalogue does not state is one this application cannot promise to fit, so the
        // record's proposal is used and the owner is told why.
        let prompt = if model_id.is_empty() {
            Ok(String::new())
        } else {
            self.rescue_prompt(&inspection, &model_id)
        };
        let ask = |prompt: &str| self.ask_rescue_model(&model_id, prompt);
        let outcome =
            rc_runtime::workload_rescue::rescue_asked(&inspection, &model_id, prompt, ask);
        Ok(WorkloadActionResult::Rescued(Box::new(outcome)))
    }

    /// The bounded prompt for one rescue model, or the reason it cannot be built.
    fn rescue_prompt(
        &self,
        inspection: &rc_core::rescue::Inspection,
        model_id: &str,
    ) -> Result<String, rc_runtime::workload_rescue::RescueError> {
        use rc_runtime::workload_rescue::RescueError;
        let Some(profile) = self
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .find(|profile| profile.id == model_id)
        else {
            return Err(RescueError::Unreachable(format!(
                "the rescue model {model_id} is not in the catalogue"
            )));
        };
        let Some(context) = profile.effective_context_tokens() else {
            return Err(RescueError::DoesNotFit {
                needed: 0,
                capacity: 0,
            });
        };
        let reserve = profile
            .max_output_tokens
            .filter(|limit| *limit > 0)
            .map_or(RESCUE_OUTPUT_RESERVE, |limit| {
                limit.min(RESCUE_OUTPUT_RESERVE)
            });
        rc_runtime::workload_rescue::budgeted_prompt(
            inspection,
            context.saturating_sub(reserve),
            &rc_core::context::EstimatedCounter,
        )
    }

    /// One rescue request, through the same admitted and ledger-backed path as any other request.
    ///
    /// A rescue request is not a special case: it is admitted against the same catalogue, reserved in
    /// the same durable ledger and sent through the same transport, so it cannot reach a destination
    /// the owner has not allowed or spend an allowance nobody booked.
    fn ask_rescue_model(&mut self, model_id: &str, prompt: &str) -> Result<String, String> {
        let catalogue = self.settings.agent.model_catalog.clone();
        let ledger = self
            .load_quota_ledger()
            .map_err(|_| self.t("workload.rescue.no_ledger"))?;
        let allow_remote = self.remote_inference_allowed();
        let request_id = format!("rescue-{model_id}-{}", chrono::Local::now().timestamp());
        let tokens = <rc_core::context::EstimatedCounter as rc_core::context::TokenCounter>::count(
            &rc_core::context::EstimatedCounter,
            prompt,
        );
        let mut request = rc_runtime::DispatchRequest::new(
            request_id,
            model_id,
            vec![rc_llm::Message::user(prompt)],
            tokens,
            RESCUE_OUTPUT_RESERVE,
        );
        request.allow_remote = allow_remote;
        let backend = self.run_backend(&catalogue);
        let dispatcher = rc_runtime::Dispatcher::new(backend);
        let mut ledger = match ledger.lock() {
            Ok(ledger) => ledger,
            Err(_) => return Err(self.t("workload.rescue.no_ledger")),
        };
        let outcome = dispatcher.dispatch(
            &catalogue,
            &mut ledger,
            &request,
            chrono::Local::now().timestamp(),
        );
        match outcome {
            rc_runtime::DispatchOutcome::Answered { reply, .. } => Ok(reply.content),
            other => Err(format!("{other:?}")),
        }
    }
}

#[cfg(test)]
mod rescue_tests {
    use crate::model::Model;
    use crate::model::workloadpane::WorkloadActionResult;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
    use rc_core::provider_capacity::{Pause, PauseReason};
    use rc_core::providers::ProviderConnection;
    use rc_core::workload::{Evidence, EvidenceKind, Journal, Session, StepSpec, Workload};
    use rc_llm::{ChatReply, ChatRequest, LlmError};
    use rc_runtime::workload_rescue::Source;
    use std::sync::Mutex;

    /// The catalogue a rescue model is chosen from.
    fn catalogue() -> ModelCatalog {
        ModelCatalog {
            connections: vec![ProviderConnection::new("local", "http://127.0.0.1:11434")],
            models: vec![ModelProfile {
                id: "small".into(),
                connection_id: "local".into(),
                model_id: "small:1b".into(),
                enabled: true,
                local: true,
                // A deliberately small working context, so the budget is exercised.
                context_tokens: Some(2_048),
                max_output_tokens: Some(256),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            }],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: vec!["small".into()],
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        }
    }

    fn model(fixture: &std::path::Path, settings: Settings) -> Model {
        let home = tempfile::tempdir().unwrap();
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        let mut model = Model::boot(
            settings,
            Box::new(strings),
            Location::local(fixture),
            Location::local(home.path()),
        );
        model.config_dir_override = Some(fixture.to_path_buf());
        model
    }

    /// One interrupted workload: a confirmed step and an upload whose effect nobody established.
    fn interrupted(dir: &std::path::Path) {
        let journal = Journal::in_profile(dir);
        let now = 1_000;
        let mut record = Workload::new("report", "publish the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("small", now).unwrap();
            session
                .add(StepSpec::new("collect", "collect the figures").accepting("collected"))
                .unwrap();
            session
                .add(StepSpec::new("upload", "upload the report").accepting("uploaded"))
                .unwrap();
            session.prepare("collect", "small", now).unwrap();
            session.begin("collect", now).unwrap();
            session
                .complete(
                    "collect",
                    "collected",
                    vec![Evidence::new(
                        "collected",
                        EvidenceKind::IndependentTest,
                        "figures matched",
                    )],
                    Vec::new(),
                    Vec::new(),
                    now,
                )
                .unwrap();
            session.prepare("upload", "small", now).unwrap();
            session.begin("upload", now).unwrap();
            session
                .intent("upload", "put", "upload the report", now)
                .unwrap();
            session.operation_unknown("upload", "put", now).unwrap();
            session
                .checkpoint_pause(
                    Pause::on_disappearance(
                        "small",
                        PauseReason::provider_process_ended("exit status 137"),
                        None,
                    ),
                    now,
                )
                .unwrap();
        }
    }

    /// A backend that answers with one rescue claim and records the prompt it was given.
    struct ClaimBackend {
        reply: Mutex<Option<String>>,
        prompts: Mutex<Vec<String>>,
    }

    impl rc_runtime::Backend for ClaimBackend {
        fn chat(
            &self,
            _resolved: &rc_core::providers::ResolvedModel,
            request: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            self.prompts
                .lock()
                .unwrap()
                .push(request.messages.iter().map(|m| m.content.clone()).collect());
            let content = self
                .reply
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| "{}".to_string());
            Ok(ChatReply {
                content,
                model: "small:1b".into(),
                done_reason: Some("stop".into()),
                prompt_tokens: Some(50),
                answer_tokens: Some(20),
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    #[test]
    fn an_interrupted_workload_gets_the_records_own_proposal_when_no_model_is_configured() {
        // The normal state: no rescue model, and recovery still works. This is the property the
        // plan makes mandatory, so it is asserted first.
        let fixture = tempfile::tempdir().unwrap();
        interrupted(fixture.path());
        let mut settings = Settings::default();
        settings.agent.model_catalog = catalogue();
        let mut model = model(fixture.path(), settings);
        let outcome = model.rescue_workload("report").unwrap();
        let WorkloadActionResult::Rescued(outcome) = outcome else {
            panic!("the rescue reports a proposal");
        };
        assert_eq!(outcome.source, Source::Deterministic);
        assert!(outcome.proposal.next_step.is_none(), "nothing is ready");
        assert!(!outcome.proposal.blockers.is_empty());
        // The unresolved external effect is named as a blocker, never replayed.
        assert!(
            outcome
                .proposal
                .blockers
                .iter()
                .any(|blocker| blocker.contains("external effect")),
            "the unresolved effect is named as a blocker: {:?}",
            outcome.proposal.blockers
        );
        // Nothing was written to the workload by asking for a proposal.
        let stored = Journal::in_profile(fixture.path()).load("report").unwrap();
        assert!(stored.capacity_pause.is_some());
    }

    #[test]
    fn a_configured_rescue_model_is_asked_with_a_prompt_that_fits_its_context() {
        let fixture = tempfile::tempdir().unwrap();
        interrupted(fixture.path());
        let mut settings = Settings::default();
        settings.agent.model_catalog = catalogue();
        settings.agent.rescue_model = Some("small".into());
        let mut model = model(fixture.path(), settings);
        let backend = std::sync::Arc::new(ClaimBackend {
            reply: Mutex::new(Some(
                "{\"summary\": \"The figures are in; the upload was never confirmed.\", \
                  \"next_step\": null, \"asserts_complete\": [], \"additional_steps\": []}"
                    .to_string(),
            )),
            prompts: Mutex::new(Vec::new()),
        });
        let prompts = &backend.prompts;
        model.ai_backend = Some(backend.clone());
        let outcome = model.rescue_workload("report").unwrap();
        let WorkloadActionResult::Rescued(outcome) = outcome else {
            panic!("the rescue reports a proposal");
        };
        // The prompt really was built from the record and bounded by the model's context.
        let sent = prompts.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("Confirmed progress"), "{}", sent[0]);
        assert!(
            sent[0].contains("Operations with an unknown outcome"),
            "{}",
            sent[0]
        );
        assert!(sent[0].contains("exit status 137"), "{}", sent[0]);
        // A claim that adds nothing and asserts nothing survives the review, and is labelled as a
        // proposal rather than as evidence.
        match &outcome.source {
            Source::Model { model_id } => assert_eq!(model_id, "small"),
            other => panic!("a checked model answer is the source: {other:?}"),
        }
        assert!(outcome.proposal.next_step.is_none());
    }

    #[test]
    fn a_misleading_rescue_claim_never_becomes_the_proposal() {
        let fixture = tempfile::tempdir().unwrap();
        interrupted(fixture.path());
        let mut settings = Settings::default();
        settings.agent.model_catalog = catalogue();
        settings.agent.rescue_model = Some("small".into());
        let mut model = model(fixture.path(), settings);
        model.ai_backend = Some(std::sync::Arc::new(ClaimBackend {
            // The model claims the interrupted step is done. It is not.
            reply: Mutex::new(Some(
                "{\"summary\": \"Everything is complete.\", \"next_step\": null, \
                  \"asserts_complete\": [\"upload\"], \"additional_steps\": []}"
                    .to_string(),
            )),
            prompts: Mutex::new(Vec::new()),
        }));
        let outcome = model.rescue_workload("report").unwrap();
        let WorkloadActionResult::Rescued(outcome) = outcome else {
            panic!("the rescue reports a proposal");
        };
        assert!(outcome.used_model(), "the model was asked and answered");
        assert_eq!(
            outcome.proposal.origin,
            rc_core::rescue::Origin::Deterministic
        );
        assert!(
            outcome.proposal.refused.is_some(),
            "the refusal is what the owner is shown"
        );
        assert!(!outcome.proposal.summary.contains("Everything is complete"));
    }

    #[test]
    fn a_working_context_that_cannot_hold_the_recovery_evidence_falls_back_and_says_so() {
        // A model whose catalogue entry states no context cannot be promised a prompt that fits, so
        // the record's proposal is used and the owner is told why. This is the bounded alternative
        // the assignment asks for instead of a silently truncated prompt.
        let fixture = tempfile::tempdir().unwrap();
        interrupted(fixture.path());
        let mut settings = Settings::default();
        let mut catalogue = catalogue();
        catalogue.models[0].context_tokens = None;
        settings.agent.model_catalog = catalogue;
        settings.agent.rescue_model = Some("small".into());
        let mut model = model(fixture.path(), settings);
        let outcome = model.rescue_workload("report").unwrap();
        let WorkloadActionResult::Rescued(outcome) = outcome else {
            panic!("the rescue reports a proposal");
        };
        let Source::AfterModelFailure { reason } = &outcome.source else {
            panic!("the model was not used: {:?}", outcome.source);
        };
        assert!(reason.contains("does_not_fit"), "{reason}");
        assert_eq!(
            outcome.proposal.origin,
            rc_core::rescue::Origin::Deterministic
        );
    }
}

/// The approval questions this application is showing, keyed by the runtime's question id.
///
/// Kept on the model rather than on a run handle so a question survives a view being closed, moved or
/// detached, and so the dialog can be reopened from the workload board while the worker waits.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkloadApprovals {
    /// Questions waiting for an answer, oldest first.
    open: std::collections::BTreeMap<u64, PendingWorkloadApproval>,
}

/// One question, with the workload it belongs to.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingWorkloadApproval {
    pub workload: String,
    pub request: Box<rc_runtime::workload_approval::ApprovalRequest>,
}

impl WorkloadApprovals {
    /// Record a new question.
    pub fn open(&mut self, id: u64, workload: &str, request: Box<ApprovalRequest>) {
        self.open.insert(
            id,
            PendingWorkloadApproval {
                workload: workload.to_string(),
                request,
            },
        );
    }

    /// Forget one question, whichever way it was settled.
    pub fn close(&mut self, id: u64) -> Option<PendingWorkloadApproval> {
        self.open.remove(&id)
    }

    /// The oldest question still waiting, if any.
    pub fn first(&self) -> Option<(u64, &PendingWorkloadApproval)> {
        self.open.iter().next().map(|(id, pending)| (*id, pending))
    }

    /// How many questions are waiting.
    pub fn len(&self) -> usize {
        self.open.len()
    }

    /// True when nothing is waiting.
    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// True when this workload has a question waiting.
    pub fn awaiting(&self, workload: &str) -> bool {
        self.open
            .values()
            .any(|pending| pending.workload == workload)
    }

    /// Drop the questions of a workload whose run has ended: nothing can answer them any more.
    pub fn forget(&mut self, workload: &str) {
        self.open.retain(|_, pending| pending.workload != workload);
    }
}

impl Model {
    /// Every question currently waiting for the owner.
    pub fn workload_approvals(&self) -> &WorkloadApprovals {
        &self.workload_approvals
    }

    /// Answer one question, and tell the run.
    ///
    /// The answer goes through the run that asked it, so a question that has already closed — because
    /// it timed out, the run ended, or another window answered it — cannot be "approved" late.
    pub fn answer_workload_approval(
        &mut self,
        id: u64,
        decision: ApprovalDecision,
    ) -> CommandOutcome {
        let Some(pending) = self.workload_approvals.open.get(&id).cloned() else {
            return CommandOutcome::None;
        };
        let delivered = self
            .workload_runs
            .handle_mut(&pending.workload)
            .map(|handle| handle.answer_approval(id, decision))
            .unwrap_or(false);
        self.workload_approvals.close(id);
        // The dialog is about to be closed by its caller, so the next waiting question can be shown.
        self.dialogs
            .retain(|dialog| !matches!(dialog, crate::model::Dialog::WorkloadApproval(_)));
        if !delivered {
            let text = self.t("workload.approval.gone");
            self.report(text);
            self.open_next_workload_approval();
            return CommandOutcome::None;
        }
        let text = match decision {
            ApprovalDecision::Approve(_) => self.t("workload.approval.approved"),
            ApprovalDecision::Deny => self.t("workload.approval.denied"),
            ApprovalDecision::Defer => self.t("workload.approval.deferred"),
        };
        self.report(text);
        self.open_next_workload_approval();
        CommandOutcome::Ok
    }

    /// Show the oldest waiting question, unless one is already on screen.
    ///
    /// A question is never lost by this: it stays in the map until it is answered or its run ends, so
    /// closing the dialog, switching panels or detaching the view leaves it inspectable and
    /// answerable from the board.
    pub fn open_next_workload_approval(&mut self) -> bool {
        if self
            .dialogs
            .iter()
            .any(|dialog| matches!(dialog, crate::model::Dialog::WorkloadApproval(_)))
        {
            return false;
        }
        let Some((id, pending)) = self.workload_approvals.first() else {
            return false;
        };
        let state = crate::model::dialogs::WorkloadApprovalState {
            workload: pending.workload.clone(),
            id,
            request: (*pending.request).clone(),
            status: String::new(),
        };
        self.dialogs
            .push(crate::model::Dialog::WorkloadApproval(state));
        true
    }

    /// Re-open the question of a workload the owner is looking at, if one is waiting.
    pub fn review_workload_approval(&mut self, workload: &str) -> CommandOutcome {
        if !self.workload_approvals.awaiting(workload) {
            return CommandOutcome::None;
        }
        // An older question of another workload may be on screen; closing it loses nothing, because
        // every question stays in the map until it is answered.
        self.dialogs
            .retain(|dialog| !matches!(dialog, crate::model::Dialog::WorkloadApproval(_)));
        let Some((id, pending)) = self
            .workload_approvals
            .open
            .iter()
            .find(|(_, pending)| pending.workload == workload)
            .map(|(id, pending)| (*id, pending.clone()))
        else {
            return CommandOutcome::None;
        };
        self.dialogs.push(crate::model::Dialog::WorkloadApproval(
            crate::model::dialogs::WorkloadApprovalState {
                workload: pending.workload,
                id,
                request: (*pending.request).clone(),
                status: String::new(),
            },
        ));
        CommandOutcome::Ok
    }
}

#[cfg(test)]
mod approval_tests {
    use crate::model::{CommandOutcome, Dialog, Model};
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
    use rc_core::providers::ProviderConnection;
    use rc_core::workload::{Journal, Session, StepSpec, Workload};
    use rc_llm::{ChatReply, ChatRequest, LlmError};
    use rc_runtime::workload_approval::{ApprovalDecision, ApprovalScope};
    use std::sync::Mutex;
    use std::time::Duration;

    /// A backend that answers one artifact plan.
    struct ArtifactBackend {
        answers: Mutex<std::collections::VecDeque<String>>,
    }

    impl ArtifactBackend {
        fn writing(directory: &std::path::Path, name: &str) -> Self {
            let plan = format!(
                "{{\"operations\": [{{\"id\": \"write\", \"intent\": \"write {name}\", \
                  \"capability\": \"runtime.artifact\", \"external_effect\": true, \
                  \"input\": \"directory={}\\nname={name}\\nbody=figures\"}}]}}",
                directory.display()
            );
            Self {
                answers: Mutex::new(std::collections::VecDeque::from([plan])),
            }
        }
    }

    impl rc_runtime::Backend for ArtifactBackend {
        fn chat(
            &self,
            _resolved: &rc_core::providers::ResolvedModel,
            _request: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            let content = self
                .answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| "{\"operations\": []}".to_string());
            Ok(ChatReply {
                content,
                model: "tiny:1b".into(),
                done_reason: Some("stop".into()),
                prompt_tokens: Some(20),
                answer_tokens: Some(10),
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    /// A model whose policy may write in `writable`, with one local catalogue model.
    fn model(fixture: &std::path::Path, writable: &std::path::Path) -> Model {
        let mut settings = Settings::default();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![ProviderConnection::new("local", "http://127.0.0.1:11434")],
            models: vec![ModelProfile {
                id: "tiny".into(),
                connection_id: "local".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                context_tokens: Some(8_192),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            }],
            ..ModelCatalog::default()
        };
        // The sandbox grant covers exactly one root, so the test states which one.
        settings.agent.sandbox_roots = vec![writable.display().to_string()];
        let home = tempfile::tempdir().unwrap();
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        let mut model = Model::boot(
            settings,
            Box::new(strings),
            Location::local(fixture),
            Location::local(home.path()),
        );
        model.config_dir_override = Some(fixture.to_path_buf());
        model
    }

    /// One durable workload with a step that accepts an artifact.
    fn workload(dir: &std::path::Path, id: &str) {
        let journal = Journal::in_profile(dir);
        let now = 1_000;
        let mut record = Workload::new(id, "write the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("tiny", now).unwrap();
            session
                .add(StepSpec::new("write", "write the report").accepting("artifact.created"))
                .unwrap();
        }
    }

    fn guarded_dir(path: &std::path::Path) -> std::path::PathBuf {
        std::fs::create_dir_all(path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path.to_path_buf()
    }

    /// Poll until the model shows an approval dialog, as the window does every frame.
    fn wait_for_question(model: &mut Model) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            model.poll_workload_runs();
            if model
                .dialogs
                .iter()
                .any(|dialog| matches!(dialog, Dialog::WorkloadApproval(_)))
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn question(model: &Model) -> crate::model::dialogs::WorkloadApprovalState {
        match model.dialogs.last() {
            Some(Dialog::WorkloadApproval(state)) => state.clone(),
            other => panic!("expected an approval question, got {other:?}"),
        }
    }

    fn wait_finished(model: &mut Model) -> Option<rc_runtime::workload_run::Reason> {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            model.poll_workload_runs();
            if let Some(status) = model.workload_run_status("report")
                && status.stop.is_some()
            {
                return status.stop.clone();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    #[test]
    fn an_approved_question_writes_the_artifact_and_closes_the_dialog() {
        let fixture = tempfile::tempdir().unwrap();
        let out = guarded_dir(&fixture.path().join("out"));
        workload(fixture.path(), "report");
        let mut model = model(fixture.path(), &out);
        model.ai_backend = Some(std::sync::Arc::new(ArtifactBackend::writing(
            &out,
            "report.md",
        )));
        model.start_workload("report").unwrap();
        assert!(wait_for_question(&mut model), "the question is shown");
        let state = question(&model);
        assert_eq!(state.workload, "report");
        assert_eq!(state.request.step, "write");
        assert_eq!(state.request.permission, "create");
        assert_eq!(
            state.request.target,
            out.join("report.md").display().to_string()
        );
        // The board says the workload is waiting, so the owner can find the question again.
        assert!(model.workload_approvals().awaiting("report"));
        let outcome = model
            .answer_workload_approval(state.id, ApprovalDecision::Approve(ApprovalScope::Once));
        assert_eq!(outcome, CommandOutcome::Ok);
        assert!(model.dialogs.is_empty(), "the dialog closed itself");
        let stop = wait_finished(&mut model);
        assert_eq!(stop, Some(rc_runtime::workload_run::Reason::Finished));
        assert!(out.join("report.md").exists());
        let entry = model.workload_entry("report").unwrap();
        assert!(
            entry.finished(),
            "the durable record says the step completed"
        );
    }

    #[test]
    fn a_denied_question_writes_nothing_and_leaves_the_work_paused() {
        let fixture = tempfile::tempdir().unwrap();
        let out = guarded_dir(&fixture.path().join("out"));
        workload(fixture.path(), "report");
        let mut model = model(fixture.path(), &out);
        model.ai_backend = Some(std::sync::Arc::new(ArtifactBackend::writing(
            &out,
            "report.md",
        )));
        model.start_workload("report").unwrap();
        assert!(wait_for_question(&mut model));
        let state = question(&model);
        model.answer_workload_approval(state.id, ApprovalDecision::Deny);
        let stop = wait_finished(&mut model);
        assert!(
            matches!(
                stop,
                Some(rc_runtime::workload_run::Reason::AwaitingHuman { .. })
            ),
            "{stop:?}"
        );
        assert!(!out.join("report.md").exists());
        // The step is still pending, so the owner can change their mind and run it again.
        let entry = model.workload_entry("report").unwrap();
        assert_eq!(
            entry.pause_kind().map(|kind| kind.as_str()),
            Some("other_verified")
        );
        assert!(!entry.finished());
    }

    #[test]
    fn a_question_belongs_to_one_workload_and_a_stale_answer_approves_nothing() {
        let fixture = tempfile::tempdir().unwrap();
        let out = guarded_dir(&fixture.path().join("out"));
        workload(fixture.path(), "report");
        let mut model = model(fixture.path(), &out);
        model.ai_backend = Some(std::sync::Arc::new(ArtifactBackend::writing(
            &out,
            "report.md",
        )));
        model.start_workload("report").unwrap();
        assert!(wait_for_question(&mut model));
        let state = question(&model);
        // Answering an identifier that is not open changes nothing and says so.
        let outcome = model.answer_workload_approval(
            state.id + 100,
            ApprovalDecision::Approve(ApprovalScope::Once),
        );
        assert_eq!(outcome, CommandOutcome::None);
        assert!(!out.join("report.md").exists());
        assert!(model.workload_approvals().awaiting("report"));
        // The open question is still answerable exactly once.
        assert_eq!(
            model.answer_workload_approval(state.id, ApprovalDecision::Deny),
            CommandOutcome::Ok
        );
        assert_eq!(
            model.answer_workload_approval(state.id, ApprovalDecision::Deny),
            CommandOutcome::None
        );
    }

    #[test]
    fn a_question_can_be_reopened_from_the_board_after_the_dialog_is_closed() {
        // Closing the window is not an answer: the question stays inspectable and answerable, which
        // is what makes a stray click harmless.
        let fixture = tempfile::tempdir().unwrap();
        let out = guarded_dir(&fixture.path().join("out"));
        workload(fixture.path(), "report");
        let mut model = model(fixture.path(), &out);
        model.ai_backend = Some(std::sync::Arc::new(ArtifactBackend::writing(
            &out,
            "report.md",
        )));
        model.start_workload("report").unwrap();
        assert!(wait_for_question(&mut model));
        let state = question(&model);
        model.dialogs.clear();
        assert!(model.workload_approvals().awaiting("report"));
        assert_eq!(
            model.review_workload_approval("report"),
            CommandOutcome::Ok,
            "the board can bring the question back"
        );
        let reopened = question(&model);
        assert_eq!(reopened.id, state.id);
        assert_eq!(reopened.request.fingerprint, state.request.fingerprint);
        model.answer_workload_approval(state.id, ApprovalDecision::Defer);
        assert!(!out.join("report.md").exists());
    }
}
