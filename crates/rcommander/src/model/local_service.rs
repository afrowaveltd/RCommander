//! The reviewed local-service start (LIS.4): the application's side of the lifecycle.
//!
//! [`rc_runtime::local_service`] decides *what* is running, *how* to start it and *whether* it became
//! ready. This module is where an owner is asked. Three rules it keeps:
//!
//! * **No process without a reviewed command.** The plan is built and shown first — program, arguments,
//!   run configuration, endpoint — and only the owner's answer starts it. There is no path from a
//!   failed request to a launched process that skips the dialog.
//! * **One lifecycle job at a time.** Two starts on one endpoint would fight each other, so a job in
//!   flight refuses a second one with a sentence rather than queueing silently.
//! * **The application stops what it started.** The supervised handle lives here and is stopped when
//!   the application exits or the owner asks; a service the owner started is never touched.
//!
//! Everything runs on a worker thread: a cold start can take minutes and a listing can block, and a
//! window that freezes while it waits is the defect this feature is meant to remove, not repeat.

use super::ai_wizard::{TaskFault, WizardTask};
use super::dialogs::ConfirmAction;
use super::{CommandOutcome, Dialog, Model};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_core::system_info::SystemHost;
use rc_runtime::local_service::{
    self, CliProfiles, HttpProbe, LaunchRequest, PlanError, ServiceState, StartError, StartPlan,
    Supervised,
};
use std::collections::BTreeMap;
use std::time::Duration;

/// The longest a start plan may take to build: it may run the engine's own read-only listing.
const PLAN_BUDGET: Duration = Duration::from_secs(30);

/// The longest an identification job may take before the surface says it could not tell.
///
/// One identification is a two-second request; this bound covers the worker starting, not the engine.
const INSPECT_BUDGET: Duration = Duration::from_secs(20);

/// Builds the identity probe for one endpoint.
///
/// A trait object rather than a closure so the seam is `Send + Sync` like every other injection point
/// in this application, and so a fixture can answer differently on the second read — which is what a
/// service that becomes ready during the wait actually does.
pub trait ProbeFactory {
    fn for_target(
        &self,
        target: rc_llm::http::Target,
    ) -> Box<dyn local_service::Probe + Send + Sync>;
}

/// What one lifecycle job is doing, so the surface can say it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServicePhase {
    /// Reading whether the endpoint answers.
    Inspecting,
    /// Building the exact command, which may ask the engine for its own listing.
    Planning,
    /// The command is running and the endpoint is being watched for readiness.
    Starting,
}

impl ServicePhase {
    pub fn key(self) -> &'static str {
        match self {
            ServicePhase::Inspecting => "service.phase.inspecting",
            ServicePhase::Planning => "service.phase.planning",
            ServicePhase::Starting => "service.phase.starting",
        }
    }
}

/// Why the surface could not do what was asked.
///
/// The plan and start vocabularies stay separate on purpose: "this engine has no run configuration" and
/// "the engine stopped during startup" need different sentences and different next steps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceFailure {
    /// No start plan exists, and this is the stated reason.
    Plan(PlanError),
    /// The plan existed and the start produced no ready service.
    Start(StartError),
    /// The job itself ran out of time before the worker answered.
    TimedOut,
    /// The worker ended without answering.
    Interrupted,
}

impl From<TaskFault> for ServiceFailure {
    fn from(fault: TaskFault) -> Self {
        match fault {
            TaskFault::TimedOut => ServiceFailure::TimedOut,
            TaskFault::Interrupted => ServiceFailure::Interrupted,
        }
    }
}

impl ServiceFailure {
    /// Localisation key naming the failure.
    pub fn key(&self) -> &'static str {
        match self {
            ServiceFailure::Plan(error) => plan_error_key(error),
            ServiceFailure::Start(error) => start_error_key(error),
            ServiceFailure::TimedOut => "service.failure.timeout",
            ServiceFailure::Interrupted => "service.failure.interrupted",
        }
    }

    /// The technical detail, as application-owned text, for the message body.
    pub fn detail(&self) -> String {
        match self {
            ServiceFailure::Plan(error) => error.to_string(),
            ServiceFailure::Start(error) => error.to_string(),
            ServiceFailure::TimedOut => String::new(),
            ServiceFailure::Interrupted => String::new(),
        }
    }
}

/// Localisation key for a plan refusal.
pub fn plan_error_key(error: &PlanError) -> &'static str {
    match error {
        PlanError::NotLocal => "service.plan.not_local",
        PlanError::Remote => "service.plan.remote",
        PlanError::TlsEndpoint => "service.plan.tls",
        PlanError::NotInstalled { .. } => "service.plan.not_installed",
        PlanError::NoRunConfiguration { .. } => "service.plan.no_configuration",
        PlanError::AmbiguousRunConfiguration { .. } => "service.plan.ambiguous",
        PlanError::Refused { .. } => "service.plan.refused",
    }
}

/// Localisation key for a failed start.
pub fn start_error_key(error: &StartError) -> &'static str {
    match error {
        StartError::NotStarted { .. } => "service.start.not_started",
        StartError::Exited { .. } => "service.start.exited",
        StartError::TimedOut { .. } => "service.start.timeout",
        StartError::Foreign { .. } => "service.start.foreign",
        StartError::AlreadyRunning { .. } => "service.start.already_running",
        StartError::Cancelled => "service.start.cancelled",
    }
}

/// The turn that was waiting when a local engine had to start, frozen at the moment it failed.
///
/// The owner should not have to submit the same prompt twice, and — the other half of the same rule —
/// must not have a *different* prompt sent by accident. So the text is copied out of the turn that
/// actually failed rather than read from the draft later: the owner may type something else while a
/// Strata profile loads, and what runs afterwards is still the question they asked.
///
/// What is kept is what re-running the turn needs. Everything else is decided again: admission,
/// reservation and any disclosure review run for the retry exactly as they would for a new question,
/// because a recovery is a second attempt, never a resumption of a half-finished one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRestart {
    /// The connection whose engine has to be running.
    pub connection: String,
    /// The text the owner asked, exactly as it was when the turn began.
    pub input: String,
    /// True when the withheld turn carried local evidence, so the resumed turn is held to the same rule.
    pub local_context: bool,
    /// Where the question was asked, so a retry lands in the same surface.
    pub placement: Option<super::Side>,
    /// How the conversation chose its model, so a strict choice is not silently widened.
    pub selection: super::chat_recovery::ModelSelection,
    /// Keep a private local task on-device during startup and fallback.
    pub local_only: bool,
    /// Binding first attempted by the frozen turn.
    pub binding: Option<rc_core::generation::GenerationBinding>,
    /// Models this turn has already been sent to, so no provider is tried twice for one question.
    pub tried: Vec<String>,
    /// The prompt size the request was routed with, so the fallback is admitted against the same need.
    pub prompt_tokens: u64,
    /// The output allowance it asked for, for the same reason.
    pub max_output_tokens: u64,
    /// True when this frozen request continues an already streamed partial answer rather than a
    /// question that produced nothing. Such a request is never auto-resumed from the queue.
    pub continuation: bool,
    /// True when a write/side effect from the previous attempt has an unknown outcome and must be
    /// verified before any handover.
    pub write_unknown: bool,
    /// The frozen participant identity and turn number for this request.
    pub participant: String,
    pub turn_id: u64,
    /// The owner's requested language, reasoning setting and tools for this turn.
    pub language: String,
    pub reasoning: bool,
    pub required_tools: Vec<String>,
}

impl PendingRestart {
    /// The frozen request for a turn that failed, described by its own connection and text.
    pub fn new(connection: impl Into<String>, input: impl Into<String>) -> Self {
        PendingRestart {
            connection: connection.into(),
            input: input.into(),
            local_context: false,
            placement: None,
            selection: super::chat_recovery::ModelSelection::Automatic,
            local_only: false,
            binding: None,
            tried: Vec::new(),
            prompt_tokens: 0,
            max_output_tokens: 0,
            continuation: false,
            write_unknown: false,
            participant: "owner".into(),
            turn_id: 0,
            language: String::new(),
            reasoning: false,
            required_tools: Vec::new(),
        }
    }
}

/// What a finished start plan should be used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanIntent {
    /// Show the command and wait for the owner.
    Ask,
    /// Start it if it is what the owner already approved, otherwise ask.
    StartIfApproved,
}

/// One lifecycle job.
///
/// [`ServiceJob::Review`] deliberately holds a plan and no task: the reviewed command is waiting for the
/// owner's answer, and a second job must not begin while it does.
pub enum ServiceJob {
    Inspect {
        task: WizardTask<ServiceState, ServiceFailure>,
        connection: String,
    },
    Plan {
        task: WizardTask<StartPlan, ServiceFailure>,
        connection: String,
        /// What to do once the exact command exists.
        ///
        /// `Ask` is the owner's own start. `StartIfApproved` is a request that is already waiting: the
        /// plan is derived on the worker, compared with what the owner approved, and started without a
        /// second dialog **only** when the two agree. Either way the plan never blocks the window.
        intent: PlanIntent,
    },
    Review {
        connection: String,
        plan: StartPlan,
    },
    Start {
        task: WizardTask<Supervised, ServiceFailure>,
        connection: String,
    },
}

impl ServiceJob {
    fn phase(&self) -> ServicePhase {
        match self {
            ServiceJob::Inspect { .. } => ServicePhase::Inspecting,
            ServiceJob::Review { .. } | ServiceJob::Plan { .. } => ServicePhase::Planning,
            ServiceJob::Start { .. } => ServicePhase::Starting,
        }
    }

    fn connection(&self) -> &str {
        match self {
            ServiceJob::Inspect { connection, .. }
            | ServiceJob::Plan { connection, .. }
            | ServiceJob::Review { connection, .. }
            | ServiceJob::Start { connection, .. } => connection,
        }
    }
}

impl Model {
    /// The model identifiers the owner configured on one connection, in their own order.
    fn connection_models(&self, connection: &str) -> Vec<String> {
        self.settings
            .agent
            .model_catalog
            .models
            .iter()
            .filter(|model| model.connection_id == connection)
            .map(|model| model.model_id.clone())
            .collect()
    }

    /// The lifecycle states this session observed, by connection id.
    pub fn service_states(&self) -> &BTreeMap<String, ServiceState> {
        &self.service_states
    }

    /// What is known about one connection's local engine, when anything is.
    pub fn service_state(&self, connection: &str) -> Option<&ServiceState> {
        self.service_states.get(connection)
    }

    /// The lifecycle job in flight, if any.
    pub fn service_phase(&self) -> Option<ServicePhase> {
        self.service_job.as_ref().map(ServiceJob::phase)
    }

    /// True while the reviewed command is on screen waiting for the owner.
    ///
    /// The view uses this instead of the phase, because "preparing the start command" would be a lie
    /// once the command exists: the only thing missing at that point is the owner's answer.
    pub fn service_awaiting_review(&self) -> bool {
        matches!(self.service_job, Some(ServiceJob::Review { .. }))
    }

    /// The connection the job in flight belongs to.
    pub fn service_job_connection(&self) -> Option<&str> {
        self.service_job.as_ref().map(ServiceJob::connection)
    }

    /// True when a service this application started is still held.
    pub fn service_is_running(&self) -> bool {
        self.service_running.is_some()
    }

    /// The endpoint of the service this application started, when it holds one.
    pub fn service_running_endpoint(&self) -> Option<&str> {
        self.service_running.as_ref().map(Supervised::endpoint)
    }

    /// The connection whose service this application started, when it holds one.
    ///
    /// This is what makes "started here" answerable in the view: a service the owner started is not in
    /// this set at all, so no control is offered for it.
    pub fn service_owned_by(&self, connection: &str) -> bool {
        self.service_owned.as_deref() == Some(connection)
    }

    /// Ask what one connection's endpoint is doing.
    ///
    /// This is a read: one short request, on a worker thread, and the answer is remembered so the view
    /// can show it without probing again on every frame.
    pub fn inspect_service(&mut self, connection: &str) -> CommandOutcome {
        if let Some(phase) = self.service_phase() {
            let text = self.t(phase.key());
            self.report(text.clone());
            return CommandOutcome::Failed(text);
        }
        let Some(engine) = self
            .configured_connection(connection)
            .and_then(|configured| local_service::LocalEngine::for_kind(configured.kind))
        else {
            let text = self.t("service.plan.not_local");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        };
        let base_url = self
            .configured_connection(connection)
            .map(|configured| configured.base_url.clone())
            .unwrap_or_default();
        let Ok(target) = rc_llm::http::Target::parse(&base_url) else {
            let text = self.t("service.failure.unreachable");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        };
        let probe = self.service_probe(target, engine.probe_budget());
        let task = WizardTask::start(INSPECT_BUDGET, move |_control| {
            Ok::<ServiceState, ServiceFailure>(local_service::identify(engine, probe.as_ref()))
        });
        self.service_job = Some(ServiceJob::Inspect {
            task,
            connection: connection.to_string(),
        });
        let text = self.t(ServicePhase::Inspecting.key());
        self.report(text);
        CommandOutcome::Ok
    }

    /// Offer the reviewed start for a connection, at most once per session.
    ///
    /// This is the path a failed request takes: the owner asked for an answer, the engine was not
    /// running, and the one thing this application can do about that is offer to start it — with the
    /// exact command, and only once. A repeated offer on every failed message would be a window that
    /// keeps asking a question the owner already answered.
    ///
    /// Returns true when an offer was made (the plan job started).
    pub fn offer_local_service_once(&mut self, connection: &str) -> bool {
        if !self.service_offer_done.insert(connection.to_string()) {
            return false;
        }
        matches!(self.offer_service_start(connection), CommandOutcome::Ok)
    }

    /// Build the exact start command and ask the owner to review it.
    ///
    /// Nothing is started here. The plan may run the engine's own read-only listing on the worker
    /// thread, and the resulting command is what the dialog shows. The plan is derived from the
    /// connection's stored startup configuration, so the review shows — and approval then stores — the
    /// command the owner configured rather than one made of defaults.
    pub fn offer_service_start(&mut self, connection: &str) -> CommandOutcome {
        if let Some(phase) = self.service_phase() {
            let text = self.t(phase.key());
            self.report(text.clone());
            return CommandOutcome::Failed(text);
        }
        let Some(configured) = self.configured_connection(connection).cloned() else {
            let text = self.t("service.plan.not_local");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        };
        if local_service::LocalEngine::for_kind(configured.kind).is_none() {
            let text = self.t("service.plan.not_local");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        }
        // An endpoint that answers must not be given a second server: the offer is refused here, in
        // the sentence the owner needs, instead of at the port.
        if let Some(state) = self.service_states.get(connection)
            && !state.may_be_started()
        {
            let text = format!(
                "{} {}",
                self.t(state.label_key()),
                state.evidence().unwrap_or_default()
            )
            .trim()
            .to_string();
            self.report(text.clone());
            return CommandOutcome::Failed(text);
        }
        let models = self.connection_models(connection);
        let connection = connection.to_string();
        // The plan comes from this connection's own startup configuration. A default plan would offer a
        // command the owner did not configure — and, because approving stores what was reviewed, would
        // replace the configuration with the defaults of the engine that happened to be installed.
        let worker_connection = configured;
        let task = WizardTask::start(PLAN_BUDGET, move |_control| {
            let host = SystemHost;
            let profiles = CliProfiles::default();
            local_service::start_plan(&worker_connection, &models, &host, &profiles)
                .map_err(ServiceFailure::Plan)
        });
        self.service_job = Some(ServiceJob::Plan {
            task,
            connection,
            intent: PlanIntent::Ask,
        });
        let text = self.t(ServicePhase::Planning.key());
        self.report(text);
        CommandOutcome::Ok
    }

    /// Start the plan the owner reviewed. Called by the dialog's answer, never directly.
    ///
    /// Approving is also where the configuration is *stored*: the exact command that was reviewed becomes
    /// the connection's startup configuration, so a later automatic start runs what was approved or asks
    /// again. This is the only place a connection's startup configuration is written.
    pub fn approve_service_start(&mut self) -> CommandOutcome {
        let Some(ServiceJob::Review { plan, .. }) = &self.service_job else {
            // The review the owner answered no longer exists, so nothing is started: an answer to a
            // question that has gone stale must not launch a process.
            let text = self.t("service.start.stale");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        };
        let plan = plan.clone();
        self.service_job = None;
        // The dialog the owner answered is this one, so it closes here rather than waiting for a
        // second dismiss: an answer that leaves its question on screen is a confusing window.
        self.close_service_review();
        self.remember_startup(
            &plan,
            self.service_review_automatic,
            chrono::Local::now().timestamp(),
        );
        self.launch_service(plan)
    }

    /// Run one reviewed plan on a worker thread and watch the endpoint become ready.
    fn launch_service(&mut self, plan: StartPlan) -> CommandOutcome {
        let Ok(target) = rc_llm::http::Target::parse(&plan.endpoint) else {
            let text = self.t("service.failure.unreachable");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        };
        let connection = plan.connection.clone();
        let engine = plan.engine;
        let probe = self.service_probe(target, engine.probe_budget());
        let wait = engine.start_budget();
        // The audit trail is the one the application already keeps: a process that was started is a
        // fact worth the same chain as a file operation.
        let audit = self.audit.clone();
        let audit_outcome = self.audit.clone();
        let audited = plan.clone();
        let worker_plan = plan.clone();
        let worker_endpoint = plan.endpoint.clone();
        let task = WizardTask::start(wait + Duration::from_secs(30), move |control| {
            if let Ok(mut log) = audit.lock() {
                log.record(
                    "ui",
                    "service.start",
                    &audited.endpoint,
                    "",
                    rc_core::audit::Verdict::Approved,
                    &audited.command_line(),
                );
            }
            let outcome = local_service::launch(LaunchRequest {
                plan: &worker_plan,
                control,
                wait,
                probe: probe.as_ref(),
            });
            // The decision and what came of it belong in one chain: an approved command that then
            // failed is a different record from one the application never ran.
            if let Ok(mut log) = audit_outcome.lock() {
                match &outcome {
                    Ok(service) => log.record(
                        "ui",
                        "service.started",
                        service.endpoint(),
                        "",
                        rc_core::audit::Verdict::Allowed,
                        &format!(
                            "{} (pid {})",
                            service.evidence(),
                            service.process_id().unwrap_or(0)
                        ),
                    ),
                    Err(error) => log.record(
                        "ui",
                        "service.start_failed",
                        &worker_endpoint,
                        "",
                        rc_core::audit::Verdict::Refused,
                        &error.to_string(),
                    ),
                };
            }
            outcome.map_err(ServiceFailure::Start)
        });
        self.service_job = Some(ServiceJob::Start {
            task,
            connection: connection.clone(),
        });
        self.service_starting_connection = Some(connection);
        let text = self.t(ServicePhase::Starting.key());
        self.report(text);
        CommandOutcome::Ok
    }

    /// Collect one finished lifecycle job. Returns true while a job is still in flight.
    pub fn poll_local_service(&mut self) -> bool {
        let Some(job) = &self.service_job else {
            return false;
        };
        match job {
            ServiceJob::Inspect { task, connection } => {
                let Some(result) = task.poll() else {
                    return true;
                };
                let connection = connection.clone();
                self.service_job = None;
                match result {
                    Ok(state) => {
                        let text = service_state_text(self, &state);
                        self.service_states.insert(connection, state);
                        self.report(text);
                    }
                    Err(failure) => self.report_service_failure(failure),
                }
                // A finished step can hand over to the next one (a plan becomes a start, a start
                // becomes a resume). "In flight" describes the work that is still running, not the
                // step that just ended — a caller that stops when this returns false would stop
                // mid-recovery. A review is not work: it waits for the owner.
                self.service_job_is_pending()
            }
            ServiceJob::Plan {
                task,
                connection,
                intent,
            } => {
                let Some(result) = task.poll() else {
                    return true;
                };
                let connection = connection.clone();
                let intent = *intent;
                match result {
                    Ok(plan) => {
                        self.service_job = None;
                        // A waiting request starts what the owner already approved, without asking a
                        // second time; anything else — a first start, or a command that changed since it
                        // was approved — is reviewed. The decision is made here rather than on the
                        // caller's thread, which is what keeps the window responsive while the engine's
                        // own configuration listing runs.
                        if intent == PlanIntent::StartIfApproved
                            && self.service_may_start_automatically(&connection, &plan)
                        {
                            let _ = self.launch_service(plan);
                        } else {
                            self.open_service_review(&plan);
                            self.mark_recovery_awaiting_approval(&connection);
                            self.service_job = Some(ServiceJob::Review { connection, plan });
                        }
                    }
                    Err(failure) => {
                        self.service_job = None;
                        self.report_service_failure_for(&connection, failure);
                    }
                }
                // A finished step can hand over to the next one (a plan becomes a start, a start
                // becomes a resume). "In flight" describes the work that is still running, not the
                // step that just ended — a caller that stops when this returns false would stop
                // mid-recovery. A review is not work: it waits for the owner.
                self.service_job_is_pending()
            }
            ServiceJob::Review { connection, .. } => {
                // The review lives on the dialog stack. If it is gone, the owner answered it — and a
                // "no" is an answer: nothing is started, and the turn that was waiting is offered to
                // an authorized local provider instead of being abandoned with the question.
                if !self.has_service_review() {
                    let connection = connection.clone();
                    self.service_job = None;
                    if self
                        .chat_recovery
                        .as_ref()
                        .is_some_and(|recovery| recovery.current.connection == connection)
                    {
                        let _ = self.recovery_declined();
                    }
                }
                // A finished step can hand over to the next one (a plan becomes a start, a start
                // becomes a resume). "In flight" describes the work that is still running, not the
                // step that just ended — a caller that stops when this returns false would stop
                // mid-recovery. A review is not work: it waits for the owner.
                self.service_job_is_pending()
            }
            ServiceJob::Start { task, connection } => {
                let Some(result) = task.poll() else {
                    return true;
                };
                let connection = connection.clone();
                self.service_job = None;
                match result {
                    Ok(service) => {
                        let text = self.tf(
                            "service.started",
                            &[
                                ("engine", service.engine().label()),
                                ("endpoint", service.endpoint()),
                            ],
                        );
                        self.service_owned = Some(connection.clone());
                        self.service_states.insert(
                            connection.clone(),
                            ServiceState::Ready {
                                evidence: service.evidence().to_string(),
                            },
                        );
                        self.service_running = Some(service);
                        self.service_starting_connection = None;
                        self.report(text);
                        // The turn that was waiting when the engine was not running runs now — once. The
                        // owner asked one question, so one question is answered.
                        self.service_starting_connection = None;
                        self.recovery_service_ready(&connection);
                    }
                    Err(failure) => {
                        // A failed start leaves the endpoint as it was found, so the last known state
                        // is not overwritten with a guess; the failure itself is the report. The waiting
                        // turn is *not* dropped with it: an engine that will not start is exactly the
                        // case an authorized local fallback exists for.
                        self.service_starting_connection = None;
                        self.report_service_failure_for(&connection, failure);
                    }
                }
                // A finished step can hand over to the next one (a plan becomes a start, a start
                // becomes a resume). "In flight" describes the work that is still running, not the
                // step that just ended — a caller that stops when this returns false would stop
                // mid-recovery. A review is not work: it waits for the owner.
                self.service_job_is_pending()
            }
        }
    }

    /// True while a lifecycle task is running (as opposed to a review waiting for an answer).
    pub fn service_job_is_pending(&self) -> bool {
        matches!(
            self.service_job,
            Some(ServiceJob::Inspect { .. } | ServiceJob::Plan { .. } | ServiceJob::Start { .. })
        )
    }

    /// Show the reviewed command and wait for the owner's answer.
    fn open_service_review(&mut self, plan: &StartPlan) {
        // A review is a fresh decision: an earlier "start automatically" answer does not carry over to a
        // command that has changed.
        self.service_review_automatic = false;
        let command = plan.command_line();
        let note = plan.note.clone().unwrap_or_default();
        let message = self.tf(
            "service.confirm.body",
            &[
                ("engine", plan.engine.label()),
                ("endpoint", &plan.endpoint),
                ("command", &command),
                ("note", &note),
            ],
        );
        self.open_dialog(Dialog::Confirm {
            title_key: "service.confirm.title".to_string(),
            message,
            action: ConfirmAction::StartLocalService,
        });
    }

    /// Say whether the review being answered should also authorize automatic startup.
    ///
    /// The dialog has a second, explicit choice beside Yes: approving a command is one decision, and
    /// letting RCommander start it again without asking is another. It resets with every review, so an
    /// approval never silently inherits an earlier one.
    pub fn set_service_review_automatic(&mut self, automatic: bool) {
        self.service_review_automatic = automatic;
    }

    /// True when this review would also authorize automatic startup.
    pub fn service_review_asks_automatic(&self) -> bool {
        self.service_review_automatic
    }

    /// True when the reviewed command is still on screen.
    fn has_service_review(&self) -> bool {
        self.dialogs.iter().any(|dialog| {
            matches!(
                dialog,
                Dialog::Confirm {
                    action: ConfirmAction::StartLocalService,
                    ..
                }
            )
        })
    }

    /// Close the review dialog this plan belonged to, when it is the one on top.
    fn close_service_review(&mut self) {
        if matches!(
            self.dialogs.last(),
            Some(Dialog::Confirm {
                action: ConfirmAction::StartLocalService,
                ..
            })
        ) {
            self.dialogs.pop();
        }
    }

    /// Store this plan as the connection's startup configuration.
    ///
    /// The approved command is kept verbatim: it is what the owner saw, and a later start compares the
    /// plan it derives with it. Storing succeeds quietly — a profile that cannot be saved changes nothing
    /// about the start that is already authorized.
    fn remember_startup(&mut self, plan: &StartPlan, automatic: bool, now: i64) {
        let Some(connection) = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter_mut()
            .find(|connection| connection.id == plan.connection)
        else {
            return;
        };
        // The extra arguments the owner configured are part of the configuration, not of the plan: the
        // plan appends them after the engine's own, so storing them again here records the same options
        // the plan was derived from. Blanking them would both drop the owner's choice and make every
        // later derivation differ from the approved command, which would ask forever.
        let arguments = connection
            .startup
            .as_ref()
            .map(|startup| startup.arguments.clone())
            .unwrap_or_default();
        connection.startup = Some(rc_core::providers::StartupConfig {
            program: Some(plan.program.to_string_lossy().into_owned()),
            run_configuration: plan
                .run_configuration
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            arguments,
            automatic,
            approved_command: plan.command_line(),
            approved_at: now,
        });
        self.settings_dirty = true;
    }

    /// True when this connection may be started without asking again.
    ///
    /// Three things have to hold: the owner approved this connection, the approval said automatic, and the
    /// plan derived now is the plan that was approved. A changed program, run configuration, argument or
    /// endpoint needs a fresh review — the point is to run what was approved, not to run something
    /// approved-shaped.
    pub fn service_may_start_automatically(&self, connection: &str, plan: &StartPlan) -> bool {
        self.configured_connection(connection)
            .is_some_and(|configured| local_service::may_start_automatically(configured, plan))
    }

    /// Start the configured engine because a request needs it, without blocking the window.
    ///
    /// Deriving the plan can run the engine's own configuration listing, which is why it happens on the
    /// worker like every other lifecycle job: the answer to "why did the window freeze while my message
    /// waited" must not be "because it derived a command line".
    ///
    /// The decision between starting and asking is taken when the plan comes back
    /// ([`PlanIntent::StartIfApproved`]), against the command the owner actually approved: unchanged, it
    /// starts; changed, it asks. The waiting request is recorded first, so an answer of either kind
    /// resumes it instead of the owner re-typing it.
    pub fn start_configured_service(
        &mut self,
        attempt: &super::chat_recovery::Attempt,
        resume: PendingRestart,
    ) -> CommandOutcome {
        let connection = attempt.connection.as_str();
        if let Some(phase) = self.service_phase() {
            // Single flight: one lifecycle job at a time. The request that is waiting is recorded, so
            // the answer resumes it rather than the owner re-typing it, and the surface says why the
            // start did not begin immediately.
            self.remember_waiting(attempt, resume);
            let text = self.t(phase.key());
            self.report(text);
            return CommandOutcome::None;
        }
        let Some(configured) = self.configured_connection(connection).cloned() else {
            let text = self.t("service.plan.not_local");
            self.report_service_failure_for(connection, ServiceFailure::Plan(PlanError::NotLocal));
            return CommandOutcome::Failed(text);
        };
        if local_service::LocalEngine::for_kind(configured.kind).is_none() {
            self.report_service_failure_for(connection, ServiceFailure::Plan(PlanError::NotLocal));
            let text = self.t("service.plan.not_local");
            return CommandOutcome::Failed(text);
        }
        self.remember_waiting(attempt, resume);
        let models = self.connection_models(connection);
        let connection = connection.to_string();
        let worker_connection = configured;
        let task = WizardTask::start(PLAN_BUDGET, move |_control| {
            let host = SystemHost;
            let profiles = CliProfiles::default();
            local_service::start_plan(&worker_connection, &models, &host, &profiles)
                .map_err(ServiceFailure::Plan)
        });
        self.service_job = Some(ServiceJob::Plan {
            task,
            connection,
            intent: PlanIntent::StartIfApproved,
        });
        let text = self.t(ServicePhase::Planning.key());
        self.report(text);
        CommandOutcome::Ok
    }

    /// Keep the request that is waiting for this start, so an answer of any kind resumes it.
    fn remember_waiting(
        &mut self,
        attempt: &super::chat_recovery::Attempt,
        resume: PendingRestart,
    ) {
        let mut resume = resume;
        if !resume.tried.iter().any(|id| id == &attempt.model) {
            resume.tried.push(attempt.model.clone());
        }
        if let Some(recovery) = &mut self.chat_recovery {
            recovery.request = resume;
            return;
        }
        // A start asked for outside a recovery still has one turn waiting for it; recording it as a
        // recovery means the answer is handled by the same code path rather than by a second one.
        self.chat_recovery = Some(super::chat_recovery::ChatRecovery {
            request: resume,
            preferred: attempt.clone(),
            current: attempt.clone(),
            stage: super::chat_recovery::RecoveryStage::Planning,
            evidence: None,
            steps: Vec::new(),
            alternatives: Vec::new(),
            resumed_once: false,
        });
    }

    /// Stop the service this application started, if it holds one.
    ///
    /// A service the owner started is not reachable from here at all: this method only ever touches the
    /// handle [`Self::launch_service`] created.
    pub fn stop_local_service(&mut self) -> CommandOutcome {
        let Some(mut service) = self.service_running.take() else {
            return CommandOutcome::None;
        };
        let endpoint = service.endpoint().to_string();
        // `stop` kills and waits for the child, so by the time it returns the process is gone: the
        // endpoint is not answering and saying so is a fact, not a guess.
        service.stop();
        if let Some(connection) = self.service_owned.take() {
            self.service_states
                .insert(connection, ServiceState::Stopped);
        }
        let text = self.tf("service.stopped", &[("endpoint", &endpoint)]);
        self.report(text);
        CommandOutcome::Ok
    }

    /// Drop the service handle without a report. Used by the shutdown path, which reports its own way.
    pub fn release_local_service(&mut self) {
        self.service_running = None;
        self.service_job = None;
        self.service_owned = None;
        self.service_starting_connection = None;
        self.chat_recovery = None;
    }

    /// The probe every lifecycle read uses.
    ///
    /// The real one is [`HttpProbe`], over the application's scoped transport. A fixture may supply a
    /// transcript instead — the same seam `ai_provider` and `ai_backend` already provide — because
    /// "the engine became ready and the request ran again" has to be provable without a GPU.
    fn service_probe(
        &self,
        target: rc_llm::http::Target,
        budget: Duration,
    ) -> Box<dyn local_service::Probe + Send + Sync> {
        match &self.service_probe_override {
            Some(probe) => probe.for_target(target),
            None => Box::new(HttpProbe::new(target, budget))
                as Box<dyn local_service::Probe + Send + Sync>,
        }
    }

    /// One configured connection, as the catalogue holds it.
    pub(super) fn configured_connection(&self, id: &str) -> Option<&ProviderConnection> {
        self.settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|candidate| candidate.id == id)
    }

    /// Report a lifecycle failure in the owner's words, with the technical detail appended.
    fn report_service_failure(&mut self, failure: ServiceFailure) {
        let detail = failure.detail();
        let text = self.tf(failure.key(), &[("detail", &detail)]);
        self.report_error(text);
    }
}

/// One state, as words, with its evidence.
fn service_state_text(model: &Model, state: &ServiceState) -> String {
    let label = model.t(state.label_key());
    match state.evidence() {
        Some(evidence) if !evidence.is_empty() => format!("{label} ({evidence})"),
        _ => label,
    }
}

/// Whether one connection kind can be started by this build at all.
///
/// The view uses this to decide whether a start control exists, so it never offers one for a hosted
/// provider — the same rule [`rc_runtime::provider_view`] applies to every other capability.
pub fn startable_kind(kind: ProviderKind) -> bool {
    local_service::LocalEngine::for_kind(kind).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
    use rc_core::providers::ProviderConnection;

    /// A model whose catalogue holds one connection of `kind` at `base_url`.
    fn fixture_model(fixture: &std::path::Path, kind: ProviderKind, base_url: &str) -> Model {
        let mut settings = Settings::default();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![ProviderConnection {
                id: "engine".into(),
                kind,
                base_url: base_url.into(),
                ..ProviderConnection::default()
            }],
            models: vec![ModelProfile {
                id: "chosen".into(),
                connection_id: "engine".into(),
                model_id: "some-model".into(),
                enabled: true,
                local: true,
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            }],
            ..ModelCatalog::default()
        };
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        let mut model = Model::boot(
            settings,
            Box::new(strings),
            Location::local(fixture),
            Location::local(fixture),
        );
        model.config_dir_override = Some(fixture.to_path_buf());
        model
    }

    /// Poll the lifecycle until no job is in flight, so a worker's answer is collected deterministically.
    ///
    /// A review waiting for the owner is not a job in flight.
    fn settle(model: &mut Model) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while model.service_phase().is_some()
            && !model.service_awaiting_review()
            && std::time::Instant::now() < deadline
        {
            model.poll_local_service();
            std::thread::sleep(Duration::from_millis(5));
        }
        model.poll_local_service();
    }

    #[test]
    fn a_hosted_connection_is_never_offered_a_local_start() {
        // The whole point of the provider-neutral mechanism: a hosting provider is not a local engine,
        // and the surface says so instead of offering to run something.
        let fixture = tempfile::tempdir().unwrap();
        let mut model = fixture_model(
            fixture.path(),
            ProviderKind::OllamaCloud,
            "https://ollama.com",
        );
        assert!(matches!(
            model.offer_service_start("engine"),
            CommandOutcome::Failed(_)
        ));
        assert!(model.service_phase().is_none(), "no job was started");
        assert!(!model.service_is_running());
        assert!(model.last_error.is_some(), "the refusal is reported");
        assert!(matches!(
            model.inspect_service("engine"),
            CommandOutcome::Failed(_)
        ));
    }

    #[test]
    fn a_remote_endpoint_produces_a_stated_refusal_rather_than_a_command() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = fixture_model(
            fixture.path(),
            ProviderKind::Ollama,
            "http://192.0.2.5:11434",
        );
        assert!(matches!(
            model.offer_service_start("engine"),
            CommandOutcome::Ok
        ));
        settle(&mut model);
        // The worker refused because the endpoint is not on this machine, and no dialog was opened for a
        // command that cannot be built.
        assert!(model.service_phase().is_none(), "the job ended");
        assert!(
            !matches!(model.dialogs.last(), Some(Dialog::Confirm { .. })),
            "nothing is put in front of the owner when there is no plan"
        );
        assert!(model.last_error.is_some(), "the refusal is reported");
        assert!(!model.service_is_running());
    }

    #[test]
    fn an_answer_to_a_review_that_is_gone_starts_nothing() {
        // A stale approval must never launch a process: this is the path a second dialog answer would
        // take, and it is a refusal.
        let fixture = tempfile::tempdir().unwrap();
        let mut model = fixture_model(
            fixture.path(),
            ProviderKind::Strata,
            "http://127.0.0.1:8080",
        );
        assert!(matches!(
            model.approve_service_start(),
            CommandOutcome::Failed(_)
        ));
        assert!(!model.service_is_running());
        assert!(model.service_phase().is_none());
    }

    #[test]
    fn the_application_stops_only_what_it_started() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = fixture_model(
            fixture.path(),
            ProviderKind::Ollama,
            "http://127.0.0.1:11434",
        );
        // Nothing was started here, so there is nothing to stop and no control is offered.
        assert!(!model.service_owned_by("engine"));
        assert_eq!(model.stop_local_service(), CommandOutcome::None);
        assert!(model.service_running_endpoint().is_none());
        // A state observed for a connection is remembered for the view, and clearing the session drops
        // it without touching any service.
        model
            .service_states
            .insert("engine".into(), ServiceState::Stopped);
        model.release_local_service();
        assert!(!model.service_is_running());
        assert!(!model.service_owned_by("engine"));
    }

    #[test]
    fn one_lifecycle_job_at_a_time() {
        // Two starts on one endpoint would fight each other, so a second request while a job is in
        // flight is refused in words.
        let fixture = tempfile::tempdir().unwrap();
        let mut model = fixture_model(
            fixture.path(),
            ProviderKind::Ollama,
            "http://192.0.2.5:11434",
        );
        assert!(matches!(
            model.offer_service_start("engine"),
            CommandOutcome::Ok
        ));
        assert!(matches!(
            model.offer_service_start("engine"),
            CommandOutcome::Failed(_)
        ));
        assert!(matches!(
            model.inspect_service("engine"),
            CommandOutcome::Failed(_)
        ));
        settle(&mut model);
    }

    #[test]
    fn a_failed_request_offers_the_start_once_and_only_through_the_review() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = fixture_model(
            fixture.path(),
            ProviderKind::Ollama,
            "http://192.0.2.5:11434",
        );
        // The first offer builds a plan; the second is answered with silence, not another dialog.
        assert!(model.offer_local_service_once("engine"));
        assert!(!model.offer_local_service_once("engine"));
        settle(&mut model);
        // A hosted connection is never offered, whatever asked.
        let mut hosted = fixture_model(
            fixture.path(),
            ProviderKind::DeepSeek,
            "https://api.deepseek.com",
        );
        assert!(!hosted.offer_local_service_once("engine"));
        assert!(hosted.service_phase().is_none());
    }

    #[test]
    fn a_dismissed_review_ends_its_job_instead_of_hiding_every_control() {
        // The regression this test exists for: a review is a job with no worker, so if dismissing the
        // dialog did not end it, every lifecycle control would stay hidden behind "preparing the start
        // command" for the rest of the session.
        let fixture = tempfile::tempdir().unwrap();
        let mut model = fixture_model(
            fixture.path(),
            ProviderKind::Strata,
            "http://127.0.0.1:8080",
        );
        let plan = rc_runtime::local_service::StartPlan {
            connection: "engine".into(),
            engine: local_service::LocalEngine::Strata,
            endpoint: "http://127.0.0.1:8080".into(),
            program: "/fixture/bin/strata".into(),
            args: vec!["serve".into()],
            environment: Vec::new(),
            run_configuration: None,
            note: None,
        };
        model.open_service_review(&plan);
        model.service_job = Some(ServiceJob::Review {
            connection: "engine".into(),
            plan,
        });
        assert!(matches!(
            model.service_phase(),
            Some(ServicePhase::Planning)
        ));
        assert!(model.has_service_review());
        // The question is still on screen: the job is still in flight.
        model.poll_local_service();
        assert!(model.service_phase().is_some());
        // The owner dismisses it. The next frame notices and ends the job.
        model.dialogs.clear();
        model.poll_local_service();
        assert!(model.service_phase().is_none(), "the controls come back");
        assert!(!model.service_is_running(), "and nothing was started");
    }

    #[test]
    fn every_failure_names_itself_for_the_owner() {
        // A failure key is not a fallback: each one is a sentence, and the plan and start vocabularies
        // stay separate because their next steps differ.
        let plans = [
            PlanError::NotLocal,
            PlanError::Remote,
            PlanError::TlsEndpoint,
            PlanError::NotInstalled {
                engine: local_service::LocalEngine::Strata,
                programs: vec!["strata".into()],
            },
            PlanError::NoRunConfiguration {
                engine: local_service::LocalEngine::Strata,
                detail: "none".into(),
            },
            PlanError::AmbiguousRunConfiguration {
                engine: local_service::LocalEngine::Strata,
                candidates: vec!["a".into()],
            },
            PlanError::Refused {
                reason: "why".into(),
            },
        ];
        for plan in plans {
            let failure = ServiceFailure::Plan(plan);
            assert!(
                failure.key().starts_with("service.plan."),
                "{}",
                failure.key()
            );
            assert!(!failure.detail().is_empty());
        }
        let starts = [
            StartError::NotStarted {
                reason: "why".into(),
            },
            StartError::Exited {
                status: "exit status: 1".into(),
                evidence: "boom".into(),
            },
            StartError::TimedOut {
                last: ServiceState::Stopped,
            },
            StartError::Foreign {
                evidence: "other".into(),
            },
            StartError::AlreadyRunning {
                evidence: "ready".into(),
            },
            StartError::Cancelled,
        ];
        for start in starts {
            let failure = ServiceFailure::Start(start);
            assert!(
                failure.key().starts_with("service.start."),
                "{}",
                failure.key()
            );
            assert!(!failure.detail().is_empty());
        }
        assert_eq!(
            ServiceFailure::from(TaskFault::TimedOut).key(),
            "service.failure.timeout"
        );
        assert_eq!(
            ServiceFailure::from(TaskFault::Interrupted).key(),
            "service.failure.interrupted"
        );
    }

    #[test]
    fn the_state_a_view_draws_is_the_observation_and_not_a_guess() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = fixture_model(
            fixture.path(),
            ProviderKind::Ollama,
            "http://127.0.0.1:11434",
        );
        // Nothing has been asked, so nothing is claimed: absent, not "stopped".
        assert!(model.service_state("engine").is_none());
        let rows = model.provider_rows();
        assert_eq!(rows[0].service, None);
        model
            .service_states
            .insert("engine".into(), ServiceState::Stopped);
        let rows = model.provider_rows();
        assert_eq!(rows[0].service, Some(ServiceState::Stopped));
        // A hosted connection never carries a lifecycle state, even if one were recorded against it.
        let hosted = fixture_model(
            fixture.path(),
            ProviderKind::DeepSeek,
            "https://api.deepseek.com",
        );
        assert_eq!(hosted.provider_rows()[0].service, None);
    }
}

#[cfg(all(test, unix))]
mod automatic_tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
    use rc_core::providers::ProviderConnection;
    use std::path::Path;

    /// A model with one on-device connection whose startup program is a fixture script.
    fn model(dir: &Path, startup: Option<rc_core::providers::StartupConfig>) -> Model {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("fixture-engine");
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'fixture engine refused' >&2\nexit 3\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut settings = Settings::default();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![ProviderConnection {
                id: "engine".into(),
                kind: rc_core::providers::ProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".into(),
                startup,
                ..ProviderConnection::default()
            }],
            models: vec![ModelProfile {
                id: "chosen".into(),
                connection_id: "engine".into(),
                model_id: "some-model".into(),
                enabled: true,
                local: true,
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            }],
            ..ModelCatalog::default()
        };
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        let mut model = Model::boot(
            settings,
            Box::new(strings),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
    }

    fn configured(
        dir: &Path,
        automatic: bool,
        approved: &str,
    ) -> rc_core::providers::StartupConfig {
        rc_core::providers::StartupConfig {
            program: Some(dir.join("fixture-engine").to_string_lossy().into_owned()),
            run_configuration: None,
            arguments: Vec::new(),
            automatic,
            approved_command: approved.to_string(),
            approved_at: 1_000,
        }
    }

    /// Wait until no lifecycle *work* is in flight.
    ///
    /// A review waiting for the owner is not work in progress: it ends when the owner answers, so waiting
    /// for it here would just burn the deadline.
    fn settle(model: &mut Model) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while model.service_phase().is_some()
            && !model.service_awaiting_review()
            && std::time::Instant::now() < deadline
        {
            model.poll_local_service();
            std::thread::sleep(Duration::from_millis(5));
        }
        model.poll_local_service();
    }

    /// The exact command a configuration produces, without running anything.
    ///
    /// The fixture program is what the plan must use. A fixture that left the program unset would ask
    /// the *real* search path for `ollama`, so the test would pass on a machine that happens to have the
    /// engine installed and fail on a clean one — which is exactly what the hosted gate caught.
    fn command_for(dir: &Path, startup: rc_core::providers::StartupConfig) -> String {
        let model = model(dir, Some(startup.clone()));
        let configured = model.configured_connection("engine").unwrap().clone();
        assert_eq!(
            configured.startup.as_ref(),
            Some(&startup),
            "the fixture's own configuration is what is planned"
        );
        let plan = local_service::start_plan(
            &configured,
            &model.connection_models("engine"),
            &SystemHost,
            &CliProfiles::default(),
        )
        .expect("the fixture plan");
        plan.command_line()
    }

    /// The message of the reviewed start dialog, when one is on screen.
    fn service_review_message(model: &Model) -> Option<String> {
        match model.dialogs.last() {
            Some(Dialog::Confirm {
                message,
                action: ConfirmAction::StartLocalService,
                ..
            }) => Some(message.clone()),
            _ => None,
        }
    }

    #[test]
    fn the_review_offers_the_configured_program_rather_than_the_engine_default() {
        // The review is the only path to a process, so it must show the plan the owner's configuration
        // actually produces. Offering a default plan would misdescribe what is about to run and, on
        // approval, overwrite the configuration the owner reviewed with the defaults.
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(
            dir.path(),
            Some(configured(dir.path(), false, "/old/program serve")),
        );
        assert!(matches!(
            model.offer_service_start("engine"),
            CommandOutcome::Ok
        ));
        settle(&mut model);
        let message = service_review_message(&model).expect("a reviewed command is offered");
        let program = dir.path().join("fixture-engine");
        assert!(
            message.contains(&program.to_string_lossy().into_owned()),
            "the offered command is the configured one: {message}"
        );
    }

    #[test]
    fn a_configured_program_is_planned_even_when_the_engine_is_not_on_the_search_path() {
        // The same fact from the other side, and the one the gate actually hit: a connection whose
        // program the owner configured needs no engine on the ambient search path.
        let dir = tempfile::tempdir().unwrap();
        let command = command_for(dir.path(), configured(dir.path(), true, ""));
        assert!(
            command.contains(
                &dir.path()
                    .join("fixture-engine")
                    .to_string_lossy()
                    .into_owned()
            ),
            "{command}"
        );
    }

    /// A provider as a recovery names it, for the tests that start one on demand.
    fn engine_attempt() -> crate::model::chat_recovery::Attempt {
        crate::model::chat_recovery::Attempt {
            model: "chosen".into(),
            connection: "engine".into(),
            engine: "Ollama",
            local: true,
            binding: None,
        }
    }

    #[test]
    fn an_approved_unchanged_configuration_starts_without_asking_again() {
        let dir = tempfile::tempdir().unwrap();
        let approved = {
            // Approve what the fixture would actually run, then store it.
            let mut probe = model(dir.path(), None);
            probe.settings.agent.model_catalog.connections[0].startup =
                Some(configured(dir.path(), true, ""));
            let connection = probe.configured_connection("engine").unwrap().clone();
            local_service::start_plan(
                &connection,
                &probe.connection_models("engine"),
                &SystemHost,
                &CliProfiles::default(),
            )
            .unwrap()
            .command_line()
        };
        let mut model = model(dir.path(), Some(configured(dir.path(), true, &approved)));
        model.chat_session.set_turn_input_for_test("hello");
        let waiting = PendingRestart::new("engine", "hello");
        assert!(matches!(
            model.start_configured_service(&engine_attempt(), waiting),
            CommandOutcome::Ok
        ));
        // No review dialog: the owner already answered this exact command.
        assert!(
            !matches!(
                model.dialogs.last(),
                Some(Dialog::Confirm {
                    action: ConfirmAction::StartLocalService,
                    ..
                })
            ),
            "an approved, unchanged configuration needs no second approval"
        );
        settle(&mut model);
        // The fixture engine refuses to run, so the honest outcome is a reported failure. What the
        // waiting request becomes is the point of this slice: it is not dropped, it moves on — and
        // with no second provider in this catalogue it ends as an explanation that keeps the text.
        assert!(!model.service_is_running());
        let recovery = model.chat_recovery().expect("the request is still there");
        assert_eq!(
            recovery.stage,
            crate::model::chat_recovery::RecoveryStage::Unavailable,
            "the start failed and there was nothing else to try"
        );
        assert_eq!(
            recovery.request.input, "hello",
            "the owner's question is kept, not discarded with the failed start"
        );
        assert!(model.last_error.is_some(), "the failure is reported");
        assert_eq!(
            model.chat_session.input, "hello",
            "the exhausted recovery puts the frozen prompt back"
        );
    }

    #[test]
    fn a_changed_configuration_is_reviewed_again_instead_of_running_new_software() {
        let dir = tempfile::tempdir().unwrap();
        // The stored approval names a different command than the one this configuration produces.
        let mut model = model(
            dir.path(),
            Some(configured(dir.path(), true, "/old/program serve")),
        );
        let waiting = PendingRestart::new("engine", "hello");
        assert!(matches!(
            model.start_configured_service(&engine_attempt(), waiting),
            CommandOutcome::Ok
        ));
        settle(&mut model);
        assert!(
            matches!(
                model.dialogs.last(),
                Some(Dialog::Confirm {
                    action: ConfirmAction::StartLocalService,
                    ..
                })
            ),
            "a materially different command needs a fresh review"
        );
        assert!(!model.service_is_running());
        // And the owner's question is preserved for the resume after approval.
        let recovery = model.chat_recovery().expect("the request is kept");
        assert_eq!(
            recovery.stage,
            crate::model::chat_recovery::RecoveryStage::AwaitingApproval
        );
        assert_eq!(recovery.request.input, "hello");
    }

    #[test]
    fn an_approval_that_forbids_automatic_startup_still_asks() {
        let dir = tempfile::tempdir().unwrap();
        // The owner approved this exact command but not automatic startup.
        let wanted = configured(dir.path(), false, "");
        let approved = command_for(dir.path(), wanted.clone());
        let mut model = model(dir.path(), Some(configured(dir.path(), false, &approved)));
        assert!(!wanted.automatic, "this fixture is the not-automatic case");
        let waiting = PendingRestart::new("engine", "hello");
        assert!(matches!(
            model.start_configured_service(&engine_attempt(), waiting),
            CommandOutcome::Ok
        ));
        settle(&mut model);
        assert!(
            matches!(
                model.dialogs.last(),
                Some(Dialog::Confirm {
                    action: ConfirmAction::StartLocalService,
                    ..
                })
            ),
            "approving a command is not approving automatic startup"
        );
    }

    #[test]
    fn approving_a_review_stores_the_command_and_the_automatic_choice_together() {
        let dir = tempfile::tempdir().unwrap();
        // A configuration whose program is the fixture, so this test needs no engine on the search path.
        let mut model = model(dir.path(), Some(configured(dir.path(), false, "")));
        let connection = model.configured_connection("engine").unwrap().clone();
        let plan = local_service::start_plan(
            &connection,
            &model.connection_models("engine"),
            &SystemHost,
            &CliProfiles::default(),
        )
        .expect("a plan");
        model.open_service_review(&plan);
        // Both answers are explicit: the review opens with automatic startup off, and the owner may add
        // it. The stored configuration records exactly what was approved.
        assert!(!model.service_review_asks_automatic());
        model.set_service_review_automatic(true);
        model.service_job = Some(ServiceJob::Review {
            connection: "engine".into(),
            plan: plan.clone(),
        });
        assert!(matches!(model.approve_service_start(), CommandOutcome::Ok));
        let stored = model
            .configured_connection("engine")
            .and_then(|connection| connection.startup.clone())
            .expect("the reviewed configuration is stored");
        assert!(stored.automatic);
        assert_eq!(stored.approved_command, plan.command_line());
        assert_eq!(
            stored.program.as_deref(),
            Some(plan.program.to_string_lossy().as_ref())
        );
        assert!(stored.validate().is_ok());
        settle(&mut model);
    }

    #[test]
    fn approving_a_review_keeps_the_owner_arguments_and_authorises_the_same_command_later() {
        // Two facts about one approval. The owner's extra arguments are part of the configuration, so
        // approving must keep them rather than silently drop them; and once approved, deriving the same
        // plan again is the *same* command, which is the whole unattended-start guarantee. A review that
        // wiped the arguments would fail both: the configuration would change under the owner, and every
        // later start would look materially different and ask again forever.
        let dir = tempfile::tempdir().unwrap();
        let with_arguments = |approved: &str| {
            let mut startup = configured(dir.path(), true, approved);
            startup.arguments = vec!["--ctx-size".to_string(), "4096".to_string()];
            startup
        };
        let mut model = model(dir.path(), Some(with_arguments("")));
        assert!(matches!(
            model.offer_service_start("engine"),
            CommandOutcome::Ok
        ));
        settle(&mut model);
        let message = service_review_message(&model).expect("a reviewed command is offered");
        assert!(
            message.contains("--ctx-size"),
            "the review shows the arguments: {message}"
        );
        // Authorizing the repeat is its own answer, given in the same review.
        model.set_service_review_automatic(true);
        assert!(matches!(model.approve_service_start(), CommandOutcome::Ok));
        let stored = model
            .configured_connection("engine")
            .and_then(|connection| connection.startup.clone())
            .expect("the reviewed configuration is stored");
        assert_eq!(stored.arguments, vec!["--ctx-size", "4096"]);
        assert!(stored.automatic);
        // The same configuration, derived again, is the approved command and needs no second answer.
        let connection = model.configured_connection("engine").unwrap().clone();
        let plan = local_service::start_plan(
            &connection,
            &model.connection_models("engine"),
            &SystemHost,
            &CliProfiles::default(),
        )
        .expect("a plan");
        assert_eq!(plan.command_line(), stored.approved_command);
        assert!(model.service_may_start_automatically("engine", &plan));
        settle(&mut model);
    }

    #[test]
    fn nothing_starts_because_the_application_started() {
        // No boot path may spawn an engine: a connection with an approved automatic configuration is
        // still idle until a request needs it.
        let dir = tempfile::tempdir().unwrap();
        let model = model(dir.path(), Some(configured(dir.path(), true, "/whatever")));
        assert!(model.service_phase().is_none());
        assert!(!model.service_is_running());
        assert!(model.chat_recovery().is_none());
        // Opening a management view does not probe or start either.
        let rows = model.provider_rows();
        assert_eq!(rows.len(), 1);
        assert!(model.service_phase().is_none());
    }

    #[test]
    fn the_frozen_question_is_sent_again_once_and_never_twice() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path(), None);
        model.settings.agent.model_catalog = ModelCatalog::default();
        // No catalogue means no backend, so the resend has to report a failure rather than pretend an
        // answer arrived — what matters here is that the queue is emptied exactly once.
        let request = PendingRestart::new("engine", "the owner's question");
        model.chat_recovery = Some(crate::model::chat_recovery::ChatRecovery {
            request: request.clone(),
            preferred: engine_attempt(),
            current: engine_attempt(),
            stage: crate::model::chat_recovery::RecoveryStage::Resuming,
            evidence: None,
            steps: Vec::new(),
            alternatives: Vec::new(),
            resumed_once: false,
        });
        let outcome = model.recovery_resume("chosen");
        assert!(
            matches!(outcome, CommandOutcome::Ok | CommandOutcome::Failed(_)),
            "{outcome:?}"
        );
        assert!(
            model.chat_recovery().is_none(),
            "a resumed request is not queued again"
        );
    }
}
