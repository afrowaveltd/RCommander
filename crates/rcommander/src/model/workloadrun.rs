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
        // The other half of the removal race: while a removal is being submitted for a model, no run may
        // start on it. Refusing here is better than starting work against an artifact that is disappearing.
        if self
            .workload_entry(id)
            .and_then(|entry| entry.status.provider.clone())
            .is_some_and(|model| self.removal_in_flight(&model))
        {
            return Err(self.t("workload.run.removal_in_flight"));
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
    pub(crate) fn run_backend(
        &self,
        catalogue: &ModelCatalog,
    ) -> std::sync::Arc<dyn rc_runtime::Backend> {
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
            ..rc_runtime::LlmBackend::default()
        })
    }

    /// Read one hosted provider's own monetary balance.
    ///
    /// This is read-only evidence in the provider's currency. It is never converted into a token
    /// allowance and never used to infer a remaining percentage: a balance and a quota are different
    /// facts, and a provider that states one has not stated the other.
    pub fn read_provider_balance(&mut self, connection_id: &str) -> Result<String, String> {
        let catalogue = self.settings.agent.model_catalog.clone();
        let connection = catalogue
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .cloned()
            .ok_or_else(|| self.tf("ai.route.unknown_connection", &[("id", connection_id)]))?;
        if connection.kind != rc_core::providers::ProviderKind::DeepSeek {
            return Err(self.t("ai.deepseek.balance_unsupported"));
        }
        let backend = rc_runtime::LlmBackend {
            timeout: Some(std::time::Duration::from_secs(5)),
            generation_timeout: None,
            proxy: self.settings.proxy.clone(),
            credentials: self.provider_credentials([&connection]),
            ..rc_runtime::LlmBackend::default()
        };
        let balance = backend
            .deepseek_balance(&connection, &rc_llm::StreamControl::default())
            .map_err(|error| self.tf("workload.error", &[("reason", &error.to_string())]))?;
        // The provider's own words are reported as its own words.
        let text = self.tf(
            "ai.deepseek.balance_report",
            &[("id", connection_id), ("balance", &balance.describe())],
        );
        self.report(text.clone());
        Ok(text)
    }

    /// The capacity reading a local connection can honestly provide.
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
            ..rc_runtime::LlmBackend::default()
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
        // Locality is derived now, so "remote" is an explicit statement rather than a cleared flag
        // beside a loopback endpoint.
        catalogue.models[0].locality_override = Some(rc_core::locality::OwnerLocality::Remote);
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
        // The review surface is the proposal in full; the status line keeps one sentence so the
        // owner is not asked to read a panel out of a status bar.
        let outcome = Box::new(outcome);
        self.dialogs
            .retain(|dialog| !matches!(dialog, crate::model::Dialog::WorkloadRescue(_)));
        self.dialogs.push(crate::model::Dialog::WorkloadRescue(
            crate::model::dialogs::WorkloadRescueState {
                workload: id.to_string(),
                inspection: Box::new(inspection),
                outcome: outcome.clone(),
            },
        ));
        Ok(WorkloadActionResult::Rescued(outcome))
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
        // The rescue call can take as long as any other inference, so the ledger is taken twice and
        // briefly rather than held across it: the configuration window reads the same one.
        let now = chrono::Local::now().timestamp();
        let admitted = match ledger.lock() {
            Ok(mut guard) => dispatcher.admit(&catalogue, &mut guard, &request, now),
            Err(_) => return Err(self.t("workload.rescue.no_ledger")),
        };
        let outcome = match admitted {
            Ok(admitted) => {
                let executed = dispatcher.execute(&admitted, &mut |resolved, chat| {
                    dispatcher.backend().chat(resolved, chat)
                });
                match ledger.lock() {
                    Ok(mut guard) => dispatcher.settle(&mut guard, admitted, executed),
                    Err(_) => return Err(self.t("workload.rescue.no_ledger")),
                }
            }
            Err(refused) => *refused,
        };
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
        // The review surface is opened with the record's own inspection and the proposal.
        let state = match model.dialogs.last() {
            Some(crate::model::Dialog::WorkloadRescue(state)) => state.clone(),
            other => panic!("expected the rescue review, got {other:?}"),
        };
        assert_eq!(state.workload, "report");
        assert_eq!(state.inspection.confirmed.len(), 1);
        assert_eq!(state.inspection.unresolved.len(), 1);
        assert!(
            state.inspection.provider.is_some(),
            "the last provider is part of the review"
        );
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
            // Built with a JSON encoder rather than by hand: a Windows path contains backslashes,
            // and a hand-written string would carry them into the JSON as invalid escapes.
            let plan = serde_json::json!({
                "operations": [{
                    "id": "write",
                    "intent": format!("write {name}"),
                    "capability": "runtime.artifact",
                    "external_effect": true,
                    "input": format!("directory={}\nname={name}\nbody=figures", directory.display()),
                }]
            })
            .to_string();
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

/// One proposal request, running on a worker thread.
///
/// The review asks a model for a plan, and a model call must never block the window: the owner's
/// sentence is turned into a proposal off the GUI thread and collected by a poll, exactly like every
/// other long operation in this application.
pub struct ProposalJob {
    receiver:
        std::sync::mpsc::Receiver<Result<Box<rc_runtime::workload_proposal::Proposal>, String>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl ProposalJob {
    /// True once the worker has answered.
    pub fn finished(
        &mut self,
    ) -> Option<Result<Box<rc_runtime::workload_proposal::Proposal>, String>> {
        match self.receiver.try_recv() {
            Ok(result) => {
                if let Some(join) = self.join.take() {
                    let _ = join.join();
                }
                Some(result)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Some(Err("workload.proposal.thread_ended".to_string()))
            }
        }
    }
}

impl Model {
    /// The New Workload dialog's state, when that dialog is open.
    pub fn new_workload_state(&self) -> Option<&crate::model::dialogs::NewWorkloadState> {
        self.dialogs.iter().find_map(|dialog| match dialog {
            crate::model::Dialog::NewWorkload(state) => Some(state),
            _ => None,
        })
    }

    /// The same, mutably.
    pub fn new_workload_state_mut(
        &mut self,
    ) -> Option<&mut crate::model::dialogs::NewWorkloadState> {
        self.dialogs.iter_mut().find_map(|dialog| match dialog {
            crate::model::Dialog::NewWorkload(state) => Some(state),
            _ => None,
        })
    }

    /// Open the New Workload dialog.
    pub fn open_new_workload(&mut self) -> CommandOutcome {
        if self.new_workload_state().is_some() {
            return CommandOutcome::None;
        }
        self.dialogs.push(crate::model::Dialog::NewWorkload(
            crate::model::dialogs::NewWorkloadState::default(),
        ));
        CommandOutcome::Ok
    }

    /// Ask the routed model what this objective would take, without creating anything.
    ///
    /// The review of the wording is deterministic and always present; the plan is the model's. Nothing
    /// is written to the journal here, and nothing is executed: a proposal is advisory data the owner
    /// accepts, edits, overrides or cancels.
    pub fn propose_workload(&mut self, objective: &str) -> Result<(), String> {
        let objective = objective.trim();
        if objective.is_empty() {
            return Err(self.t("workload.proposal.no_objective"));
        }
        if self.proposal_job.is_some() {
            return Err(self.t("workload.proposal.busy"));
        }
        let catalogue = self.settings.agent.model_catalog.clone();
        let ledger = self.load_quota_ledger()?;
        let model_id = self.workload_model(&catalogue, &ledger, None)?;
        let allow_remote = self.remote_inference_allowed();
        let backend = self.run_backend(&catalogue);
        let offerings = rc_runtime::workload_exec::workload_offerings(true);
        let objective = objective.to_string();
        let (sender, receiver) = std::sync::mpsc::channel();
        let join = std::thread::Builder::new()
            .name("workload-proposal".into())
            .spawn(move || {
                let mut planner = rc_runtime::workload_planner::ModelPlanner::new(
                    backend, catalogue, ledger, model_id, offerings,
                )
                .for_workload("proposal", &objective)
                .allowing_remote(allow_remote)
                .allowing_external_effects(true);
                let outcome = rc_runtime::workload_proposal::propose(&mut planner, &objective)
                    .map(Box::new)
                    .map_err(|error| error.reason());
                let _ = sender.send(outcome);
            })
            .map_err(|_| self.t("workload.proposal.thread_ended"))?;
        self.proposal_job = Some(ProposalJob {
            receiver,
            join: Some(join),
        });
        Ok(())
    }

    /// Collect a finished proposal, if one is ready.
    ///
    /// Returns true when something arrived, so the caller knows to redraw and to report it.
    pub fn poll_workload_proposal(&mut self) -> bool {
        let Some(job) = &mut self.proposal_job else {
            return false;
        };
        let Some(result) = job.finished() else {
            return false;
        };
        self.proposal_job = None;
        match result {
            Ok(proposal) => {
                let review = proposal.review.concerns.len();
                if let Some(state) = self.new_workload_state_mut() {
                    state.proposal = Some(proposal);
                    state.status = String::new();
                    let _ = review;
                }
            }
            Err(reason) => {
                let text = self.tf("workload.error", &[("reason", &reason)]);
                if let Some(state) = self.new_workload_state_mut() {
                    state.status = text.clone();
                }
                self.report(text);
            }
        }
        true
    }

    /// True when a proposal request is running.
    pub fn proposing_workload(&self) -> bool {
        self.proposal_job.is_some()
    }

    /// Create the durable workload from the proposal the dialog is showing.
    ///
    /// The owner's decision is recorded beside the plan, so "what was asked for" and "what was
    /// agreed" stay separate facts. Nothing runs: the workload exists and waits for its Run.
    pub fn create_workload(
        &mut self,
        decision: rc_core::workload::AssignmentDecision,
        edited: Option<&str>,
    ) -> Result<String, String> {
        let Some(state) = self.new_workload_state() else {
            return Err(self.t("workload.proposal.none"));
        };
        let Some(proposal) = state.proposal.clone() else {
            return Err(self.t("workload.proposal.none"));
        };
        let edited = edited.map(str::to_string);
        let id = create_workload_id(&proposal.original, self.workload_journal());
        let journal = self.workload_journal();
        rc_runtime::workload_proposal::create(
            &journal,
            &id,
            &proposal,
            decision,
            edited.as_deref(),
            chrono::Local::now().timestamp(),
        )
        .map_err(|error| error.to_string())?;
        let steps = proposal.steps.len();
        let text = self.tf(
            "workload.proposal.created",
            &[("id", &id), ("count", &steps.to_string())],
        );
        self.report(text);
        Ok(id)
    }
}

/// A durable, readable identifier for a workload created from `objective`.
///
/// The identifier is derived from the objective so the journal stays navigable, and made unique so two
/// creations of the same sentence do not overwrite each other.
fn create_workload_id(objective: &str, journal: rc_core::workload::Journal) -> String {
    let mut slug: String = objective
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .take(24)
        .collect::<String>()
        .to_ascii_lowercase();
    if slug.is_empty() {
        slug = "workload".to_string();
    }
    let base = format!("{slug}-{}", id_suffix());
    if journal.load(&base).is_err() {
        return base;
    }
    format!("{base}-2")
}

/// A short unique suffix for a created workload identifier.
fn id_suffix() -> u64 {
    chrono::Local::now().timestamp_millis().unsigned_abs() % 1_000_000
}

#[cfg(test)]
mod creation_tests {
    use crate::model::{CommandOutcome, Dialog, Model};
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
    use rc_core::providers::ProviderConnection;
    use rc_core::workload::AssignmentDecision;
    use rc_llm::{ChatReply, ChatRequest, LlmError};
    use std::time::Duration;

    /// A backend that answers one step plan.
    struct PlanBackend {
        plan: String,
    }

    impl rc_runtime::Backend for PlanBackend {
        fn chat(
            &self,
            _resolved: &rc_core::providers::ResolvedModel,
            _request: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            Ok(ChatReply {
                content: self.plan.clone(),
                model: "tiny:1b".into(),
                done_reason: Some("stop".into()),
                prompt_tokens: Some(40),
                answer_tokens: Some(20),
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    fn model(fixture: &std::path::Path, backend: std::sync::Arc<PlanBackend>) -> Model {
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
            // A route is what lets the router name a model for a new objective: no route means
            // nothing may be sent implicitly, which the failure path covers separately.
            routes: vec![rc_core::model_catalog::RoutingPreference {
                task: "chat".into(),
                model_ids: vec!["tiny".into()],
                ..rc_core::model_catalog::RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        };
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
        model.ai_backend = Some(backend);
        model
    }

    fn backend(plan: &str) -> std::sync::Arc<PlanBackend> {
        std::sync::Arc::new(PlanBackend {
            plan: plan.to_string(),
        })
    }

    fn plan() -> &'static str {
        "{\"steps\": [{\"id\": \"survey\", \"objective\": \"measure the workspace\", \
          \"acceptance\": [\"directory.measured\"]}]}"
    }

    /// Wait for the proposal the worker thread is preparing.
    fn wait_for_proposal(model: &mut Model) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if model.poll_workload_proposal() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn a_routine_objective_becomes_a_durable_workload_without_a_review() {
        // Proportionate review: a clear objective with a completion condition is not turned into a
        // management meeting, and accepting keeps the owner's own wording.
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path(), backend(plan()));
        assert_eq!(model.open_new_workload(), CommandOutcome::Ok);
        let objective = "List the files in the workspace and report the total size.";
        model.new_workload_state_mut().unwrap().objective = objective.to_string();
        model.propose_workload(objective).unwrap();
        assert!(
            model.proposing_workload(),
            "the request runs off the GUI thread"
        );
        assert!(wait_for_proposal(&mut model), "the proposal arrived");
        let state = model.new_workload_state().unwrap();
        let proposal = state.proposal.clone().expect("a proposal");
        assert!(proposal.is_routine(), "{:?}", proposal.review.concerns);
        let id = model
            .create_workload(AssignmentDecision::Original, None)
            .unwrap();
        // The durable record keeps the owner's sentence and the plan; nothing ran.
        let record = model.workload_journal().load(&id).unwrap();
        assert_eq!(record.objective, objective);
        assert_eq!(record.steps.len(), 1);
        assert!(
            record.steps[0].state == rc_core::workload::StepState::Pending,
            "creating a workload does not start it"
        );
        let assignment = record.assignment.expect("the decision is recorded");
        assert_eq!(assignment.original, objective);
        assert_eq!(
            assignment.current().unwrap().decision,
            AssignmentDecision::Original
        );
        // The board can see it, and it may be run.
        let entry = model.workload_entry(&id).unwrap();
        assert!(entry.options.can_start);
        assert!(!entry.finished());
    }

    #[test]
    fn a_reviewed_assignment_records_the_decision_the_owner_actually_made() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path(), backend(plan()));
        model.open_new_workload();
        // A deliberately unbounded objective: the review must say so before anything exists.
        let objective = "Complete the migration at any cost.";
        model.new_workload_state_mut().unwrap().objective = objective.to_string();
        model.propose_workload(objective).unwrap();
        assert!(wait_for_proposal(&mut model));
        let proposal = model
            .new_workload_state()
            .unwrap()
            .proposal
            .clone()
            .expect("a proposal");
        assert!(!proposal.is_routine());
        assert!(
            proposal.review.concerns.iter().any(
                |concern| concern.kind == rc_runtime::workload_proposal::ConcernKind::Unbounded
            )
        );
        // Choosing "my original wording" records exactly that, with the concerns the owner saw.
        let id = model
            .create_workload(AssignmentDecision::Original, None)
            .unwrap();
        let record = model.workload_journal().load(&id).unwrap();
        assert_eq!(record.objective, objective);
        let assignment = record.assignment.expect("recorded");
        let revision = assignment.current().unwrap();
        assert_eq!(revision.decision, AssignmentDecision::Original);
        assert_eq!(revision.assignment, objective);
        assert!(
            !revision.concerns.is_empty(),
            "the concerns the owner read are recorded with the decision"
        );
    }

    #[test]
    fn accepting_the_revision_records_the_agreed_wording_and_keeps_the_original() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path(), backend(plan()));
        model.open_new_workload();
        let objective = "Whatever it takes, migrate the data.";
        model.new_workload_state_mut().unwrap().objective = objective.to_string();
        model.propose_workload(objective).unwrap();
        assert!(wait_for_proposal(&mut model));
        let id = model
            .create_workload(AssignmentDecision::AcceptedRevision, None)
            .unwrap();
        let record = model.workload_journal().load(&id).unwrap();
        let assignment = record.assignment.expect("recorded");
        // The original sentence is kept verbatim beside the agreed wording, so a later reader can
        // see that the product was not silently substituted.
        assert_eq!(assignment.original, objective);
        assert_eq!(record.objective, objective);
        let revision = assignment.current().unwrap();
        assert_eq!(revision.decision, AssignmentDecision::AcceptedRevision);
        assert!(revision.assignment.starts_with(objective));
        assert!(revision.assignment.contains("available resources"));
    }

    #[test]
    fn an_edited_assignment_records_the_owners_own_words() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path(), backend(plan()));
        model.open_new_workload();
        let objective = "Do everything, perfectly.";
        model.new_workload_state_mut().unwrap().objective = objective.to_string();
        model.propose_workload(objective).unwrap();
        assert!(wait_for_proposal(&mut model));
        model.new_workload_state_mut().unwrap().edited = "Survey the workspace by Friday.".into();
        let id = model
            .create_workload(
                AssignmentDecision::Edited,
                Some("Survey the workspace by Friday."),
            )
            .unwrap();
        let record = model.workload_journal().load(&id).unwrap();
        let assignment = record.assignment.expect("recorded");
        assert_eq!(assignment.original, objective);
        assert_eq!(
            assignment.current().unwrap().assignment,
            "Survey the workspace by Friday."
        );
        assert_eq!(
            assignment.current().unwrap().decision,
            AssignmentDecision::Edited
        );
    }

    #[test]
    fn an_empty_objective_or_a_missing_proposal_creates_nothing() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path(), backend(plan()));
        // No dialog at all.
        assert!(
            model
                .create_workload(AssignmentDecision::Original, None)
                .is_err()
        );
        model.open_new_workload();
        // An empty objective is refused before any request is made.
        assert!(model.propose_workload("   ").is_err());
        assert!(!model.proposing_workload());
        // A dialog with no proposal cannot create a workload.
        assert!(
            model
                .create_workload(AssignmentDecision::Original, None)
                .is_err()
        );
        let (entries, _) = model.workload_entries();
        assert!(entries.is_empty());
    }

    #[test]
    fn the_creation_entry_point_is_reachable_and_opens_once() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path(), backend(plan()));
        assert_eq!(model.execute("cm_NewWorkload"), CommandOutcome::Ok);
        assert!(matches!(model.dialogs.last(), Some(Dialog::NewWorkload(_))));
        // Asking again while it is already open does nothing rather than stacking dialogs.
        assert_eq!(model.execute("cm_NewWorkload"), CommandOutcome::None);
        assert_eq!(model.dialogs.len(), 1);
    }
}

#[cfg(test)]
mod provider_tests {
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
    use rc_core::providers::{ProviderConnection, ProviderKind};

    fn boot(fixture: &std::path::Path, kind: ProviderKind, url: &str) -> Model {
        let mut settings = Settings::default();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![ProviderConnection {
                id: "hosted".into(),
                kind,
                base_url: url.into(),
                ..ProviderConnection::default()
            }],
            models: vec![ModelProfile {
                id: "hosted-chat".into(),
                connection_id: "hosted".into(),
                model_id: "deepseek-flash".into(),
                enabled: true,
                context_tokens: Some(131_072),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            }],
            ..ModelCatalog::default()
        };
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

    #[test]
    fn a_balance_reading_is_only_offered_by_a_connection_that_documents_one() {
        // The refusal is the honest half of the capability contract: a local inference server has no
        // balance, and asking it for one would invent a reading.
        let fixture = tempfile::tempdir().unwrap();
        let mut model = boot(
            fixture.path(),
            ProviderKind::Ollama,
            "http://127.0.0.1:11434",
        );
        let refusal = model.read_provider_balance("hosted").unwrap_err();
        assert!(refusal.contains("balance"), "{refusal}");
        // A connection that does not exist is reported as such, not invented.
        let mut hosted = boot(
            fixture.path(),
            ProviderKind::DeepSeek,
            "https://api.deepseek.com",
        );
        assert!(hosted.read_provider_balance("absent").is_err());
    }

    #[test]
    fn a_hosted_connection_is_never_local_however_its_address_is_written() {
        // A loopback address that forwards inference elsewhere is a local *address*, not local
        // inference, and the connection kind is what says so.
        let connection = ProviderConnection {
            id: "forwarded".into(),
            kind: ProviderKind::DeepSeek,
            base_url: "http://127.0.0.1:8080".into(),
            ..ProviderConnection::default()
        };
        assert!(connection.looks_local(), "the address is loopback");
        assert!(connection.is_hosted_kind(), "but the provider is hosted");
        let hosted = ProviderConnection {
            id: "api".into(),
            kind: ProviderKind::DeepSeek,
            base_url: "https://api.deepseek.com".into(),
            ..ProviderConnection::default()
        };
        assert!(!hosted.looks_local());
        assert!(hosted.is_hosted_kind());
        // The documented default endpoint is the one the kind names.
        assert_eq!(
            ProviderKind::DeepSeek.default_url(),
            "https://api.deepseek.com"
        );
        assert_eq!(
            ProviderKind::parse("DeepSeek"),
            Some(ProviderKind::DeepSeek)
        );
    }

    #[test]
    fn a_hosted_key_is_stored_only_for_a_transport_the_adapter_will_use() {
        // A plaintext remote endpoint can never carry the bearer token, so a key saved for one would
        // be a credential the application could not use.
        let fixture = tempfile::tempdir().unwrap();
        let mut model = boot(
            fixture.path(),
            ProviderKind::DeepSeek,
            "https://api.deepseek.com",
        );
        let mut plaintext = ProviderConnection {
            id: "plain".into(),
            kind: ProviderKind::DeepSeek,
            base_url: "http://api.deepseek.example".into(),
            ..ProviderConnection::default()
        };
        assert!(model.remember_provider_key(&plaintext, "sk-test").is_err());
        plaintext.base_url = "https://api.deepseek.example".into();
        assert!(model.remember_provider_key(&plaintext, "sk-test").is_ok());
    }
}

/// One balance line read from a hosted provider, in the provider's own unit.
///
/// A named shape rather than a tuple: the fields are what a status surface shows, and a caller that
/// swapped `granted` for `topped_up` would be misreporting the provider.
type BalanceLine = (String, String, Option<String>, Option<String>);

/// One provider balance reading the application obtained, with when it was taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BalanceReadingRow {
    pub connection: String,
    pub currency: String,
    pub total: String,
    pub granted: Option<String>,
    pub topped_up: Option<String>,
    pub available: bool,
    pub at: i64,
    pub source: String,
}

/// A balance read running on a worker thread (priority 1).
///
/// A provider request must never block the window, and the view must not poll a provider on its own
/// initiative: the owner asks, one bounded read runs off the GUI thread, and the result is kept until
/// the next request or the end of the process.
pub struct BalanceJob {
    receiver: std::sync::mpsc::Receiver<Result<Vec<BalanceReadingRow>, String>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl BalanceJob {
    fn finished(&mut self) -> Option<Result<Vec<BalanceReadingRow>, String>> {
        match self.receiver.try_recv() {
            Ok(result) => {
                if let Some(join) = self.join.take() {
                    let _ = join.join();
                }
                Some(result)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Some(Err("billing.read_thread_ended".to_string()))
            }
        }
    }
}

impl Model {
    /// True while a balance read is running.
    pub fn balance_read_running(&self) -> bool {
        self.balance_job.is_some()
    }

    /// When the most recent balance reading was taken, if one was.
    pub fn last_balance_read(&self) -> Option<i64> {
        self.balance_readings.iter().map(|reading| reading.at).max()
    }

    /// The balances the application has read, as the view reports them.
    pub fn balance_readings(&self) -> &[BalanceReadingRow] {
        &self.balance_readings
    }

    /// Start a bounded balance read for every connection that documents one.
    ///
    /// This is the view's only action. It runs on a worker thread, reads nothing but the documented
    /// balance endpoint, and keeps what it read so the view can show its age: a reading is never
    /// refreshed behind the owner's back.
    pub fn start_balance_refresh(&mut self) -> Result<(), String> {
        if self.balance_job.is_some() {
            return Err(self.t("billing.reading_running"));
        }
        let catalogue = self.settings.agent.model_catalog.clone();
        let hosted: Vec<rc_core::providers::ProviderConnection> = catalogue
            .connections
            .iter()
            .filter(|connection| rc_runtime::billing_view::documents_balance(connection.kind))
            .cloned()
            .collect();
        if hosted.is_empty() {
            return Err(self.t("billing.no_hosted_connection"));
        }
        let backend = rc_runtime::LlmBackend {
            timeout: Some(std::time::Duration::from_secs(8)),
            generation_timeout: None,
            proxy: self.settings.proxy.clone(),
            credentials: self.provider_credentials(hosted.iter()),
            ..rc_runtime::LlmBackend::default()
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        let join = std::thread::Builder::new()
            .name("balance-read".into())
            .spawn(move || {
                let control = rc_llm::StreamControl::default();
                let at = chrono::Local::now().timestamp();
                let mut readings = Vec::new();
                let mut failure: Option<String> = None;
                for connection in &hosted {
                    // Each hosted kind is read through its own documented endpoint: DeepSeek's
                    // /user/balance and Ollama Cloud's /api/balance state different shapes.
                    let read: Result<(bool, Vec<BalanceLine>, bool), String> = match connection.kind
                    {
                        rc_core::providers::ProviderKind::OllamaCloud => {
                            backend.hosted_balance(connection, &control).map(|balance| {
                                let mut lines = Vec::new();
                                if let Some(included) = &balance.included {
                                    lines.push((
                                        included.currency.to_string(),
                                        included.amount.clone(),
                                        balance.allowance.as_ref().map(|a| a.amount.clone()),
                                        balance.purchased.as_ref().map(|p| p.amount.clone()),
                                    ));
                                } else if let Some(purchased) = &balance.purchased {
                                    lines.push((
                                        purchased.currency.to_string(),
                                        purchased.amount.clone(),
                                        None,
                                        Some(purchased.amount.clone()),
                                    ));
                                }
                                (true, lines, balance.is_empty())
                            })
                        }
                        _ => backend
                            .deepseek_balance(connection, &control)
                            .map_err(|error| error.to_string())
                            .map(|balance| {
                                let lines = balance
                                    .lines
                                    .iter()
                                    .map(|line| {
                                        (
                                            line.currency.clone(),
                                            line.total.clone(),
                                            line.granted.clone(),
                                            line.topped_up.clone(),
                                        )
                                    })
                                    .collect::<Vec<_>>();
                                let empty = lines.is_empty();
                                (balance.available, lines, empty)
                            }),
                    };
                    match read {
                        Ok((available, lines, empty)) => {
                            for (currency, total, granted, topped_up) in lines {
                                readings.push(BalanceReadingRow {
                                    connection: connection.id.clone(),
                                    currency,
                                    total,
                                    granted,
                                    topped_up,
                                    available,
                                    at,
                                    source: format!("{}/api/balance", connection.base_url),
                                });
                            }
                            if empty {
                                // An account with no stated balance still states its availability.
                                readings.push(BalanceReadingRow {
                                    connection: connection.id.clone(),
                                    currency: String::new(),
                                    total: String::new(),
                                    granted: None,
                                    topped_up: None,
                                    available,
                                    at,
                                    source: format!("{}/api/balance", connection.base_url),
                                });
                            }
                        }
                        Err(error) => {
                            failure = Some(format!("{}: {error}", connection.id));
                        }
                    }
                }
                let outcome = match failure {
                    Some(reason) => Err(reason),
                    None => Ok(readings),
                };
                let _ = sender.send(outcome);
            })
            .map_err(|_| self.t("billing.read_thread_ended"))?;
        self.balance_job = Some(BalanceJob {
            receiver,
            join: Some(join),
        });
        Ok(())
    }

    /// Collect a finished read, if one is ready.
    pub fn poll_balance_read(&mut self) -> bool {
        let Some(job) = &mut self.balance_job else {
            return false;
        };
        let Some(result) = job.finished() else {
            return false;
        };
        self.balance_job = None;
        match result {
            Ok(readings) => {
                let count = readings.len();
                self.balance_readings = readings;
                let text = self.tf("billing.read_ok", &[("count", &count.to_string())]);
                self.report(text);
            }
            Err(reason) => {
                let text = self.tf("billing.read_failed", &[("reason", &reason)]);
                self.report(text);
            }
        }
        true
    }

    /// The rows the Capacity & Billing view draws.
    pub fn billing_rows(&self) -> Vec<rc_runtime::billing_view::BillingRow> {
        let catalogue = &self.settings.agent.model_catalog;
        let ledger = match &self.quota_ledger {
            Some(ledger) => match ledger.lock() {
                Ok(ledger) => ledger.clone(),
                Err(error) => error.into_inner().clone(),
            },
            // Without a readable ledger the view still shows the catalogue: an unreadable ledger is
            // reported as an empty one, and the balances are unaffected.
            None => match rc_core::quota::QuotaLedger::new(&catalogue.quotas) {
                Ok(ledger) => ledger,
                Err(_) => return Vec::new(),
            },
        };
        let balances: Vec<rc_runtime::billing_view::BalanceReading> = self
            .balance_readings
            .iter()
            .map(|reading| rc_runtime::billing_view::BalanceReading {
                connection: reading.connection.clone(),
                currency: reading.currency.clone(),
                total: reading.total.clone(),
                granted: reading.granted.clone(),
                topped_up: reading.topped_up.clone(),
                available: reading.available,
                at: reading.at,
                source: reading.source.clone(),
            })
            .collect();
        rc_runtime::billing_view::rows(&rc_runtime::billing_view::Inputs {
            catalogue,
            ledger: &ledger,
            balances: &balances,
            now: chrono::Local::now().timestamp(),
        })
    }
}

/// A wall-clock instant as a short local label, for a status surface.
///
/// The exact format is a presentation detail; what matters is that a reading shows *when* it was
/// taken, so an owner can tell a current figure from an old one.
pub fn clock_label(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0)
        .map(|instant| {
            instant
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| at.to_string())
}

#[cfg(test)]
mod billing_tests {
    use crate::model::{CommandOutcome, Model};
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{
        Capability, ModelCatalog, ModelProfile, QuotaPeriod, QuotaWindow, TokenPrices, TokenQuota,
    };
    use rc_core::providers::{ProviderConnection, ProviderKind};

    fn model(fixture: &std::path::Path) -> Model {
        let mut settings = Settings::default();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![
                ProviderConnection::new("local", "http://127.0.0.1:11434"),
                ProviderConnection {
                    id: "hosted".into(),
                    kind: ProviderKind::DeepSeek,
                    base_url: "https://api.deepseek.com".into(),
                    ..ProviderConnection::default()
                },
            ],
            models: vec![ModelProfile {
                id: "hosted-chat".into(),
                connection_id: "hosted".into(),
                model_id: "deepseek-flash".into(),
                enabled: true,
                context_tokens: Some(8_192),
                capabilities: [Capability::Text].into_iter().collect(),
                quota_ids: vec!["pool".into()],
                prices: TokenPrices {
                    input: Some(2_000_000),
                    cached_input: None,
                    output: Some(8_000_000),
                },
                ..ModelProfile::default()
            }],
            quotas: vec![TokenQuota {
                id: "pool".into(),
                tokens: 100_000,
                period: QuotaPeriod::Hour,
                window: QuotaWindow::Rolling,
            }],
            ..ModelCatalog::default()
        };
        let home = tempfile::tempdir().unwrap();
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        let mut model = Model::boot(
            settings,
            Box::new(strings),
            Location::local(fixture),
            Location::local(fixture),
        );
        let _ = home;
        model.config_dir_override = Some(fixture.to_path_buf());
        model
    }

    #[test]
    fn the_view_shows_either_panel_and_its_own_window_without_disturbing_the_listing() {
        let fixture = tempfile::tempdir().unwrap();
        std::fs::write(fixture.path().join("kept.txt"), b"kept").unwrap();
        let mut model = model(fixture.path());
        let before = model.panel(crate::model::Side::Left).location().clone();
        for side in [crate::model::Side::Left, crate::model::Side::Right] {
            assert_eq!(model.set_panel_billing(side, true), CommandOutcome::Ok);
            assert!(model.panel_shows_billing(side));
            assert_eq!(model.focus, side);
            assert_eq!(model.panel(side).location(), &before);
            assert!(
                model
                    .panel(side)
                    .listing
                    .entries()
                    .iter()
                    .any(|entry| entry.name == "kept.txt")
            );
            assert_eq!(model.set_panel_billing(side, false), CommandOutcome::Ok);
        }
        assert_eq!(model.open_billing_window(), CommandOutcome::Ok);
        assert!(model.show_billing_window);
        assert_eq!(model.open_billing_window(), CommandOutcome::None);
    }

    #[test]
    fn the_billing_surface_is_mutually_exclusive_with_the_other_panel_surfaces() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path());
        let side = crate::model::Side::Left;
        model.set_panel_providers(side, true);
        model.set_panel_billing(side, true);
        assert!(model.panel_shows_billing(side));
        assert!(!model.panel_shows_providers(side), "one pane, one surface");
        model.set_panel_workload(side, true);
        assert!(model.panel_shows_workload(side));
        assert!(!model.panel_shows_billing(side));
        model.set_panel_billing(side, true);
        assert!(model.panel_shows_billing(side));
        assert!(!model.panel_shows_workload(side));
        model.set_panel_chat(side, true);
        assert!(model.panel_shows_chat(side));
        assert!(!model.panel_shows_billing(side));
    }

    #[test]
    fn the_rows_separate_measured_usage_from_the_estimate_and_omit_absent_balances() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path());
        // One booked request with a reported split, through the durable ledger.
        let ledger = model.load_quota_ledger().unwrap();
        {
            // Booked inside the current rolling window, as a real dispatch would be.
            let now = chrono::Local::now().timestamp();
            let mut ledger = ledger.lock().unwrap();
            ledger
                .reserve("r1", &["pool".to_string()], 2_000, now)
                .unwrap();
            ledger.mark_dispatched("r1").unwrap();
            ledger
                .settle_with(
                    "r1",
                    Some(1_500),
                    Some(rc_core::quota::UsageSplit {
                        input: 1_000,
                        output: 500,
                    }),
                )
                .unwrap();
        }
        let rows = model.billing_rows();
        let budget = rows
            .iter()
            .find(|row| row.key() == "budget:pool")
            .expect("the allowance row");
        let rc_runtime::billing_view::BillingRow::Budget(budget) = budget else {
            panic!("expected the allowance row");
        };
        assert_eq!(budget.used_tokens, 1_500, "measured");
        assert_eq!(budget.input_tokens, 1_000);
        assert_eq!(budget.output_tokens, 500);
        assert_eq!(budget.estimate_micros, Some(6_000), "an estimate, priced");
        assert_eq!(
            budget.estimate_state,
            rc_runtime::billing_view::Reading::Current
        );
        // A local connection documents no balance, so it contributes no balance row.
        assert!(
            rows.iter()
                .all(|row| !row.key().starts_with("balance:local")),
        );
        // The hosted connection has nothing read yet, so its balance row says so.
        let hosted = rows
            .iter()
            .find(|row| row.key() == "balance:hosted:")
            .expect("the hosted connection has a balance row");
        let rc_runtime::billing_view::BillingRow::Balance(hosted) = hosted else {
            panic!("expected a balance row");
        };
        assert!(matches!(
            hosted.state,
            rc_runtime::billing_view::Reading::Unconfigured { .. }
        ));
    }

    #[test]
    fn a_balance_read_without_a_hosted_connection_is_refused_before_any_thread() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(fixture.path()),
            Location::local(fixture.path()),
        );
        model.config_dir_override = Some(fixture.path().to_path_buf());
        // A default catalogue has no connection at all, so there is nothing to read and no thread is
        // started: the refusal is immediate and the view stays usable.
        let refusal = model.start_balance_refresh().unwrap_err();
        assert!(!refusal.is_empty());
        assert!(!model.balance_read_running());
    }
}
