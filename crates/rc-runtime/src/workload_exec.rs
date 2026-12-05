//! The application-facing workload run loop (Phase 25.11.3, priorities A1–A2).
//!
//! `rc_core::executor` runs steps, and `rc_runtime::workload_run` decides which provider could
//! continue paused work. What neither does is what an *application* must do: hold exactly one
//! execution session per workload, keep the window responsive while the work runs, publish progress
//! the owner can trust, stop at a safe point on request, and never let closing or moving a view
//! restart, duplicate or abandon the work.
//!
//! This module is that application-facing half and nothing more:
//!
//! * **One owner per workload.** [`RunRegistry::start`] refuses a workload a live run already owns,
//!   and the worker takes the durable single-writer claim through [`rc_core::workload::Session`],
//!   so a second process cannot work the same record either. A run whose claim cannot be taken
//!   changes nothing.
//! * **A worker thread, not a second engine.** The work happens on a thread that drives the
//!   existing executor in bounded slices; the GUI only sends flags and reads events.
//! * **Progress from the executor.** Every published count comes from
//!   [`rc_core::executor::progress`], so the numbers on screen and the numbers in the journal are
//!   the same numbers.
//! * **A safe point, never a half step.** Pause, cancellation and shutdown are honoured between
//!   slices, so an interruption cannot leave an operation whose effect nobody recorded.
//! * **Reconciliation before continuation.** Resumed work reconciles first, and a step whose
//!   external effect is unknown stays blocked instead of being replayed.
//! * **Capacity, from the provider or the ledger.** [`CapacitySource`] installs the existing
//!   [`crate::capacity::CapacityPlanner`] seam, so the executor's threshold acts on a real reading
//!   and an automatic handover happens only inside the run's durable allowance.
//!
//! Nothing here decides authority. The tools are the existing read-only runtime capabilities, the
//! authorizer is the application's own policy engine, and a handover still needs the caller's
//! per-destination permission.

use crate::capacity::{CachedReader, CapacityPlanner};
use crate::dispatch::Backend;
use crate::workload_planner::{ModelPlanner, Offering};
use crate::workload_run::{self, Handover, HandoverLedger, Reason};
use rc_core::executor::{self, AcceptObservations, Approval, Mode, Resources, StopReason, Tool};
use rc_core::knowledge::Privacy;
use rc_core::model_catalog::ModelCatalog;
use rc_core::policy::Policy;
use rc_core::provider_capacity::{
    PauseKind, PauseReason, Reader, Report, Snapshot, WarningThreshold,
};
use rc_core::quota::QuotaLedger;
use rc_core::routing;
use rc_core::runtime_tools::{
    CAPABILITY_INSPECT, CAPABILITY_INVENTORY, CAPABILITY_SYSTEM, InspectTool, InventoryTool,
    PolicyAuthorizer, SystemTool,
};
use rc_core::workload::{Journal, Session, StepSpec, Workload};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};

/// How many steps one slice of the executor runs before the run re-checks its own controls.
///
/// One is deliberate: it is the smallest safe point that still makes progress, so a pause request is
/// honoured after the current step rather than after the whole workload, and the status surface is
/// updated at the same granularity the journal records.
pub const DEFAULT_STEPS_PER_SLICE: u32 = 1;

/// The capabilities a run may use, and what each one proves.
///
/// The vocabulary is built from the tools the worker registers, so a plan can only ask for something
/// that exists and a step's acceptance criterion is the evidence name that tool really records.
pub fn read_only_offerings() -> Vec<Offering> {
    vec![
        Offering::new(
            CAPABILITY_SYSTEM,
            "runtime.system",
            "reports the host operating system, architecture and which tooling is present; \
             input: no keys",
        ),
        Offering::proving(
            CAPABILITY_INVENTORY,
            &["runtime.inventory", "directory.measured"],
            "measures one directory within bounds; input: path=<directory>, optional depth=<1-8>, \
             entries=<1-5000>, extensions=<comma separated>",
        ),
        Offering::new(
            CAPABILITY_INSPECT,
            "file.inspected",
            "reads one file through the guarded reader; input: path=<file>",
        ),
    ]
}

/// Where a run's capacity reading comes from.
///
/// The variant names *how* a reading is obtained, never what it says. A provider whose capacity
/// nothing can read stays [`CapacitySource::None`], and the executor then has no capacity evidence
/// at all — which is the honest state and never permission.
pub enum CapacitySource {
    /// Nothing can read this provider's capacity, so it stays unknown.
    None,
    /// A read-only adapter, built on the worker thread from data that is safe to move.
    ///
    /// A factory rather than an adapter value because an adapter may own a process handle or a
    /// connection that has to be created where it is used.
    Adapter(Box<dyn Fn() -> (String, Box<dyn Reader>) + Send>),
}

impl std::fmt::Debug for CapacitySource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CapacitySource::None => formatter.write_str("CapacitySource::None"),
            CapacitySource::Adapter(_) => formatter.write_str("CapacitySource::Adapter(..)"),
        }
    }
}

/// Everything one run needs to work, owned and safe to move to its worker thread.
pub struct RunSpec {
    /// The profile whose journal holds the workload.
    pub profile: PathBuf,
    /// The durable workload identifier.
    pub workload: String,
    /// The catalogue model the work starts on.
    pub model_id: String,
    /// The owner's catalogue, so a handover can find an eligible replacement.
    pub catalogue: ModelCatalog,
    /// The durable token ledger, shared with the application so there is one budget.
    pub ledger: Arc<Mutex<QuotaLedger>>,
    /// The quota groups the starting model draws on, for the ledger's own capacity reading.
    pub quota_ids: Vec<String>,
    /// The application's capability policy: the authorizer is this, never a permissive stub.
    pub policy: Policy,
    /// What an inspection may disclose.
    pub privacy: Privacy,
    /// Whether the owner permits a request's data to leave this machine.
    pub allow_remote: bool,
    /// Whether a plan may declare externally consequential operations.
    pub allow_external_effects: bool,
    /// The owner's capacity threshold, in percent remaining.
    pub capacity_warning: WarningThreshold,
    /// The routing task the catalogue's preferences are keyed by.
    pub task: String,
    /// Steps per executor slice.
    pub max_steps_per_slice: u32,
    /// Output reserve for one planning request, and the reserve the router is asked about.
    pub max_output_tokens: u64,
    /// Ask the model for the workload's steps when the record holds none.
    pub plan_steps: bool,
    /// Automatic handovers this run may perform.
    pub handover_allowance: u8,
    /// Where the capacity reading comes from.
    pub capacity: CapacitySource,
    /// Wall-clock seconds, injected so a test can place the run in time.
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl RunSpec {
    /// A run of `workload` starting on `model_id`.
    pub fn new(
        profile: impl Into<PathBuf>,
        workload: impl Into<String>,
        model_id: impl Into<String>,
        catalogue: ModelCatalog,
        ledger: Arc<Mutex<QuotaLedger>>,
        policy: Policy,
    ) -> Self {
        Self {
            profile: profile.into(),
            workload: workload.into(),
            model_id: model_id.into(),
            catalogue,
            ledger,
            quota_ids: Vec::new(),
            policy,
            privacy: Privacy::Private,
            allow_remote: false,
            allow_external_effects: false,
            capacity_warning: WarningThreshold::default(),
            task: "chat".into(),
            max_steps_per_slice: DEFAULT_STEPS_PER_SLICE,
            max_output_tokens: crate::dispatch::DEFAULT_MAX_OUTPUT_TOKENS,
            plan_steps: true,
            handover_allowance: 1,
            capacity: CapacitySource::None,
            clock: Arc::new(wall_clock),
        }
    }

    /// The quota groups of the model this run starts on.
    pub fn with_quota_ids(mut self, quota_ids: Vec<String>) -> Self {
        self.quota_ids = quota_ids;
        self
    }

    /// Whether the owner permits a request's data to leave this machine.
    pub fn allowing_remote(mut self, allow: bool) -> Self {
        self.allow_remote = allow;
        self
    }

    /// Whether a plan may declare externally consequential operations.
    ///
    /// Off unless the caller says otherwise, and the approval that would make such an operation
    /// safe is not something this run can obtain: a plan that declares one is refused.
    pub fn allowing_external_effects(mut self, allow: bool) -> Self {
        self.allow_external_effects = allow;
        self
    }

    /// Where the capacity reading comes from.
    pub fn reading_capacity(mut self, source: CapacitySource) -> Self {
        self.capacity = source;
        self
    }

    /// The clock the run records transitions against.
    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }
}

/// Wall-clock seconds, the unit the durable journal records.
fn wall_clock() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// The capacity the run actually read, for the status surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CapacityNote {
    /// The provider answered a read-only probe, with its own windows and reset times.
    Provider(Report),
    /// The owner's configured token allowance, read from the durable ledger.
    ///
    /// This is a token allowance, not a provider percentage: [`Snapshot::remaining_basis_points`]
    /// is empty for it, so nothing on screen can pass it off as one.
    Ledger { quota: String, snapshot: Snapshot },
}

/// What a run tells the application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunEvent {
    /// The run holds the workload and is working on this provider.
    Started {
        provider: String,
        /// True when this run planned the steps the record did not have.
        planned: bool,
        total: usize,
    },
    /// Progress after a slice, counted by the executor.
    Progress {
        completed: usize,
        total: usize,
        current: Option<String>,
        operation: Option<String>,
        charged_tokens: u64,
    },
    /// A real capacity reading, for the status surface.
    Capacity(CapacityNote),
    /// A durable pause was recorded, with the reason that was observed.
    Paused {
        provider: String,
        kind: PauseKind,
        detail: Option<String>,
    },
    /// The work moved to another eligible destination.
    Handed {
        from: String,
        to: String,
        reason: PauseKind,
    },
    /// The run ended. Every run ends with exactly one of these.
    Ended(Reason),
}

/// What the application can draw without replaying the event stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunStatus {
    /// The provider currently responsible, as the run last recorded it.
    pub provider: Option<String>,
    pub completed: usize,
    pub total: usize,
    /// The step being worked on, when one is.
    pub current: Option<String>,
    /// The last recorded operation of that step.
    pub operation: Option<String>,
    /// Tokens the durable ledger booked for this run's planning requests.
    pub charged_tokens: u64,
    /// The capacity reading, when one was taken.
    pub capacity: Option<CapacityNote>,
    /// The durable pause, when the run recorded one.
    pub pause: Option<(PauseKind, Option<String>)>,
    /// Every handover this run performed, in order.
    pub handovers: Vec<(String, String, PauseKind)>,
    /// Why the run ended, once it has.
    pub stop: Option<Reason>,
}

impl RunStatus {
    /// True when the run has ended, however it ended.
    pub fn ended(&self) -> bool {
        self.stop.is_some()
    }
}

/// The owner's control over one run.
#[derive(Debug, Default)]
struct Control {
    cancel: AtomicBool,
    pause: AtomicBool,
    shutdown: AtomicBool,
}

impl Control {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn pausing(&self) -> bool {
        self.pause.load(Ordering::Relaxed)
    }

    fn shutting_down(&self) -> bool {
        self.shutdown.load(Ordering::Relaxed)
    }
}

/// A live run of one workload.
///
/// Dropping the handle does **not** stop the work: the worker owns the record and its lease, so
/// closing or moving a view leaves the workload running exactly as the plan requires. Only
/// [`RunHandle::cancel`], [`RunHandle::pause`] and [`RunHandle::shutdown`] ask it to stop, and each
/// of those stops it at a recorded safe point.
pub struct RunHandle {
    workload: String,
    control: Arc<Control>,
    events: Receiver<RunEvent>,
    join: Option<std::thread::JoinHandle<()>>,
    finished: bool,
    status: RunStatus,
}

impl RunHandle {
    /// The durable workload this run owns.
    pub fn workload(&self) -> &str {
        &self.workload
    }

    /// What the run has reported so far.
    pub fn status(&self) -> &RunStatus {
        &self.status
    }

    /// True once the worker has ended, whether it finished or stopped.
    pub fn finished(&self) -> bool {
        self.finished
    }

    /// Ask the run to stop at its next safe point and record the owner's cancellation.
    pub fn cancel(&self) {
        self.control.cancel.store(true, Ordering::Relaxed);
    }

    /// Ask the run to stop at its next safe point and record a pause the owner may resume.
    pub fn pause(&self) {
        self.control.pause.store(true, Ordering::Relaxed);
    }

    /// Ask the run to stop at its next safe point because the application is closing.
    pub fn shutdown(&self) {
        self.control.shutdown.store(true, Ordering::Relaxed);
    }

    /// True when a pause has been requested and not yet honoured.
    pub fn pause_requested(&self) -> bool {
        self.control.pausing()
    }

    /// True when a cancellation has been requested and not yet honoured.
    pub fn cancel_requested(&self) -> bool {
        self.control.cancelled()
    }

    /// Read everything the worker reported since the last call.
    ///
    /// The status is updated from the same events, so a caller that only draws the status does not
    /// have to keep them.
    pub fn poll(&mut self) -> Vec<RunEvent> {
        let mut events = Vec::new();
        loop {
            match self.events.try_recv() {
                Ok(event) => {
                    self.apply(&event);
                    events.push(event);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.finished = true;
                    break;
                }
            }
        }
        if self.finished
            && let Some(join) = self.join.take()
        {
            let _ = join.join();
        }
        events
    }

    /// Update the drawable status from one event.
    fn apply(&mut self, event: &RunEvent) {
        match event {
            RunEvent::Started {
                provider, total, ..
            } => {
                self.status.provider = Some(provider.clone());
                self.status.total = *total;
            }
            RunEvent::Progress {
                completed,
                total,
                current,
                operation,
                charged_tokens,
            } => {
                self.status.completed = *completed;
                self.status.total = *total;
                self.status.current.clone_from(current);
                self.status.operation.clone_from(operation);
                self.status.charged_tokens = *charged_tokens;
            }
            RunEvent::Capacity(note) => {
                self.status.capacity = Some(note.clone());
            }
            RunEvent::Paused {
                provider,
                kind,
                detail,
            } => {
                self.status.provider = Some(provider.clone());
                self.status.pause = Some((*kind, detail.clone()));
            }
            RunEvent::Handed { from, to, reason } => {
                self.status
                    .handovers
                    .push((from.clone(), to.clone(), *reason));
                self.status.provider = Some(to.clone());
                self.status.pause = None;
            }
            RunEvent::Ended(reason) => {
                self.status.stop = Some(reason.clone());
                self.finished = true;
            }
        }
    }

    /// Wait for the run to end, with a bound so a caller cannot hang.
    ///
    /// The GUI never calls this; it polls. It exists for tests and for an orderly shutdown that has
    /// already signalled every run.
    pub fn wait(&mut self, timeout: std::time::Duration) -> Option<Reason> {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            self.poll();
            if let Some(stop) = &self.status.stop {
                return Some(stop.clone());
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        self.poll();
        self.status.stop.clone()
    }
}

/// Why a run could not start at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunRefused {
    /// The workload identifier is empty.
    NoWorkload,
    /// No catalogue model was named, so there is nothing to dispatch to.
    NoModel,
    /// A live run already owns this workload.
    AlreadyRunning(String),
    /// The worker thread could not be started.
    NotStarted(String),
}

impl RunRefused {
    /// A bounded reason safe to show.
    pub fn reason(&self) -> String {
        match self {
            RunRefused::NoWorkload => "workload.run.no_workload".into(),
            RunRefused::NoModel => "workload.run.no_model".into(),
            RunRefused::AlreadyRunning(id) => format!("workload.run.already_running: {id}"),
            RunRefused::NotStarted(_) => "workload.run.not_started".into(),
        }
    }
}

/// The runs this application owns, one per workload.
///
/// The registry is the one place that answers "may this workload run now": it refuses a second run
/// of a workload a live run already owns, so a double click, a second panel or a detached window
/// cannot start the same work twice.
#[derive(Default)]
pub struct RunRegistry {
    runs: BTreeMap<String, RunHandle>,
}

impl RunRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a run of one workload, unless a live run already owns it.
    pub fn start<B: Backend + 'static>(
        &mut self,
        spec: RunSpec,
        backend: B,
    ) -> Result<&RunHandle, RunRefused> {
        if spec.workload.trim().is_empty() {
            return Err(RunRefused::NoWorkload);
        }
        if spec.model_id.trim().is_empty() {
            return Err(RunRefused::NoModel);
        }
        if self.is_running(&spec.workload) {
            return Err(RunRefused::AlreadyRunning(spec.workload));
        }
        let handle = spawn(spec, backend)?;
        Ok(self.runs.entry(handle.workload.clone()).or_insert(handle))
    }

    /// True when a run of this workload is live in this process.
    ///
    /// A finished run is not live: its status is kept so the outcome can be shown, but the workload
    /// may be started again.
    pub fn is_running(&mut self, workload: &str) -> bool {
        match self.runs.get_mut(workload) {
            Some(handle) => {
                handle.poll();
                !handle.finished()
            }
            None => false,
        }
    }

    /// One run's handle, refreshing what it has reported.
    pub fn handle_mut(&mut self, workload: &str) -> Option<&mut RunHandle> {
        let handle = self.runs.get_mut(workload)?;
        handle.poll();
        Some(handle)
    }

    /// One run's status, refreshing it first.
    pub fn status(&mut self, workload: &str) -> Option<&RunStatus> {
        self.handle_mut(workload).map(|handle| &handle.status)
    }

    /// Read every event from every live run.
    pub fn poll_all(&mut self) -> Vec<(String, RunEvent)> {
        let mut all = Vec::new();
        for (id, handle) in &mut self.runs {
            for event in handle.poll() {
                all.push((id.clone(), event));
            }
        }
        all
    }

    /// Ask every run to stop at its next safe point because the application is closing.
    pub fn shutdown_all(&self) {
        for handle in self.runs.values() {
            if !handle.finished() {
                handle.shutdown();
            }
        }
    }

    /// Ask one run to pause at its next safe point.
    pub fn pause(&self, workload: &str) -> bool {
        match self.runs.get(workload) {
            Some(handle) if !handle.finished() => {
                handle.pause();
                true
            }
            _ => false,
        }
    }

    /// Ask one run to stop, recording the owner's cancellation.
    pub fn cancel(&self, workload: &str) -> bool {
        match self.runs.get(workload) {
            Some(handle) if !handle.finished() => {
                handle.cancel();
                true
            }
            _ => false,
        }
    }

    /// Drop every finished run's handle, keeping the durable record it left behind.
    pub fn forget_finished(&mut self) {
        self.runs.retain(|_, handle| {
            handle.poll();
            !handle.finished()
        });
    }

    /// How many runs are live.
    pub fn live(&mut self) -> usize {
        let ids: Vec<String> = self.runs.keys().cloned().collect();
        ids.into_iter().filter(|id| self.is_running(id)).count()
    }
}

/// Start a run on its own worker thread. Only [`RunRegistry`] calls this.
fn spawn<B: Backend + 'static>(spec: RunSpec, backend: B) -> Result<RunHandle, RunRefused> {
    let workload = spec.workload.clone();
    let control = Arc::new(Control::default());
    let (sender, events) = channel();
    let worker_control = control.clone();
    let join = std::thread::Builder::new()
        .name(format!("workload-{workload}"))
        .spawn(move || {
            let reason = drive(&spec, backend, &worker_control, &sender);
            let _ = sender.send(RunEvent::Ended(reason));
        })
        .map_err(|error| RunRefused::NotStarted(error.to_string()))?;
    Ok(RunHandle {
        workload,
        control,
        events,
        join: Some(join),
        finished: false,
        status: RunStatus::default(),
    })
}

/// The whole run, on the worker thread. Returns why it ended.
fn drive<B: Backend>(
    spec: &RunSpec,
    backend: B,
    control: &Control,
    events: &Sender<RunEvent>,
) -> Reason {
    let journal = Journal::in_profile(&spec.profile);
    let mut workload = match journal.load(&spec.workload) {
        Ok(workload) => workload,
        Err(error) => return Reason::NotOwned(format!("workload.load: {error}")),
    };
    let now = (spec.clock)();
    let mut session = match Session::open(&mut workload, &journal, now) {
        Ok(session) => session,
        // A refused claim changes nothing: another writer owns the record, and this run must not
        // pretend it could have worked it.
        Err(error) => return Reason::NotOwned(format!("workload.claim: {error}")),
    };
    // A publication whose durability an earlier process could not confirm is read back before
    // anything is built on it.
    if session.unreconciled().is_some() && session.reconcile(now).is_err() {
        return Reason::Journal("workload.unreconciled".into());
    }
    let mut model = ModelPlanner::new(
        backend,
        spec.catalogue.clone(),
        spec.ledger.clone(),
        spec.model_id.clone(),
        read_only_offerings(),
    )
    .for_workload(
        session.workload().id.clone(),
        session.workload().objective.clone(),
    )
    .allowing_remote(spec.allow_remote)
    .allowing_external_effects(spec.allow_external_effects)
    .with_output_reserve(spec.max_output_tokens)
    .with_clock({
        let clock = spec.clock.clone();
        move || clock()
    });
    // The steps: plan them only when the record holds none, so a resumed workload keeps the plan the
    // owner already approved instead of being re-planned underneath them.
    let mut planned = false;
    if spec.plan_steps && session.workload().steps.is_empty() {
        match model.plan_steps() {
            Ok(steps) if !steps.is_empty() => {
                for step in steps {
                    if let Err(error) = session.add(step) {
                        return Reason::Journal(format!("workload.plan: {error}"));
                    }
                }
                planned = true;
            }
            Ok(_) => {
                return Reason::Refused {
                    step: String::new(),
                    reason: "workload.plan.empty".into(),
                };
            }
            Err(reason) => {
                return Reason::Refused {
                    step: String::new(),
                    reason,
                };
            }
        }
    }
    if session.workload().steps.is_empty() {
        return Reason::Refused {
            step: String::new(),
            reason: "workload.empty".into(),
        };
    }
    // Resuming paused work is the owner's decision — they pressed the button — but the executor's
    // reconciliation still runs first, so an effect whose outcome is unknown is never replayed.
    if session.workload().capacity_pause.is_some()
        && let Err(error) = executor::reconcile_after_interruption(&mut session, "workload run")
    {
        return Reason::Journal(format!("workload.reconcile: {error}"));
    }
    let now = (spec.clock)();
    if let Err(error) = session.resume_with(&spec.model_id, now) {
        return Reason::Journal(format!("workload.assign: {error}"));
    }
    let total = session.workload().steps.len();
    let _ = events.send(RunEvent::Started {
        provider: spec.model_id.clone(),
        planned,
        total,
    });

    let readings: Arc<Mutex<Option<Report>>> = Arc::new(Mutex::new(None));
    let mut planner = RunPlanner::new(model, spec, readings);
    let mut handovers =
        HandoverLedger::from_history(&session.workload().handovers, spec.handover_allowance);
    let mut phase = spec.model_id.clone();
    let mut capacity_reported = false;

    loop {
        // Owner controls are honoured between slices, never inside a step: an interruption here can
        // only leave a step whose outcome the journal already recorded.
        let now = (spec.clock)();
        if control.cancelled() {
            let _ = workload_run::record_pause(
                &mut session,
                &phase,
                PauseReason::owner_cancelled(),
                None,
                now,
            );
            let _ = events.send(paused_event(&phase, PauseKind::OwnerCancelled, None));
            return Reason::Cancelled;
        }
        if control.shutting_down() || control.pausing() {
            let (pause, kind, detail) = if control.shutting_down() {
                (
                    PauseReason::application_shutdown(),
                    PauseKind::ApplicationShutdown,
                    None,
                )
            } else {
                // A pause the owner asked for is not a cancellation: the work may continue, and the
                // record says who stopped it and why.
                let detail = "paused by the owner at a safe point".to_string();
                (
                    PauseReason::other_verified(detail.clone()),
                    PauseKind::OtherVerified,
                    Some(detail),
                )
            };
            let _ = workload_run::record_pause(&mut session, &phase, pause, None, now);
            let _ = events.send(paused_event(&phase, kind, detail));
            return Reason::Suspended {
                provider: phase.clone(),
                kind,
            };
        }

        publish_progress(&session, &mut planner, events);

        let mut authorizer = PolicyAuthorizer::new(&spec.policy, (spec.clock)());
        let mut verifier = AcceptObservations;
        let stop = run_slice(
            &mut session,
            &mut planner,
            &mut authorizer,
            &mut verifier,
            spec,
            &phase,
            control,
        );
        if let Some(note) = planner.take_capacity_note() {
            capacity_reported = true;
            let _ = events.send(RunEvent::Capacity(note));
        } else if !capacity_reported {
            capacity_reported = true;
            if let Some(note) = planner.ledger_note() {
                let _ = events.send(RunEvent::Capacity(note));
            }
        }
        match stop {
            StopReason::Finished => return Reason::Finished,
            StopReason::StepLimit(_) => continue,
            StopReason::Cancelled => {
                // The executor was interrupted mid-step or between steps; the owner asked for it.
                let now = (spec.clock)();
                let _ = workload_run::record_pause(
                    &mut session,
                    &phase,
                    PauseReason::owner_cancelled(),
                    None,
                    now,
                );
                let _ = events.send(paused_event(&phase, PauseKind::OwnerCancelled, None));
                return Reason::Cancelled;
            }
            StopReason::ProviderCapacity(pause) => {
                let kind = pause.kind();
                let detail = pause.reason.detail.clone();
                let _ = events.send(paused_event(&pause.provider, kind, detail));
                match try_hand_over(&mut session, spec, &mut handovers, &mut planner) {
                    HandoverAttempt::Resumed { from, to, reason } => {
                        let _ = events.send(RunEvent::Handed {
                            from,
                            to: to.clone(),
                            reason,
                        });
                        phase = to;
                        continue;
                    }
                    HandoverAttempt::Refused { from, kind, detail } => {
                        // The workload stays paused with the reason the record already holds; the
                        // owner is told why no automatic continuation happened.
                        let _ = events.send(paused_event(&from, kind, detail));
                        return Reason::Suspended {
                            provider: pause.provider,
                            kind,
                        };
                    }
                    HandoverAttempt::Failed(reason) => {
                        // The attempt itself failed, so nothing moved and the pause stands. The
                        // reason is reported rather than swallowed.
                        let _ = events.send(paused_event(&pause.provider, kind, Some(reason)));
                        return Reason::Suspended {
                            provider: pause.provider,
                            kind,
                        };
                    }
                }
            }
            StopReason::AwaitingHuman { step } => {
                // A person has to decide, so the record says so durably and no automatic
                // continuation is offered while it does.
                let detail = format!("waiting for the owner to decide about {step}");
                let now = (spec.clock)();
                let _ = workload_run::record_pause(
                    &mut session,
                    &phase,
                    PauseReason::other_verified(detail.clone()),
                    None,
                    now,
                );
                let _ = events.send(paused_event(&phase, PauseKind::OtherVerified, Some(detail)));
                return Reason::AwaitingHuman { step };
            }
            other => return workload_run::reason(&other),
        }
    }
}

/// Run one bounded slice of the workload through the real executor.
fn run_slice<B: Backend>(
    session: &mut Session<'_>,
    planner: &mut RunPlanner<B>,
    authorizer: &mut PolicyAuthorizer<'_>,
    verifier: &mut AcceptObservations,
    spec: &RunSpec,
    phase: &str,
    control: &Control,
) -> StopReason {
    let mut system = SystemTool;
    let mut inventory = InventoryTool;
    let mut inspect = InspectTool::new(&spec.policy, spec.privacy);
    let mut tools: Vec<&mut dyn Tool> = vec![&mut system, &mut inventory, &mut inspect];
    let resources = Resources {
        remaining_tokens: None,
        free_disk_bytes: None,
        capacity_warning: spec.capacity_warning,
    };
    let (_, stop) = executor::run(
        session,
        &mut tools,
        planner,
        authorizer,
        verifier,
        // Automatic means "within granted authority", and the authority here is the policy
        // authorizer plus a plan that may not declare an external effect: nothing this run does is
        // outside what the owner already allowed.
        Mode::Automatic,
        resources,
        phase,
        spec.max_steps_per_slice,
        &|| control.cancelled(),
        // Unreachable in `Mode::Automatic`, and refused rather than allowed if it ever is: an
        // approval this run cannot ask for is not an approval.
        |_, _| Approval::Refuse,
    );
    stop
}

/// Publish the executor's own progress count and the step being worked on.
fn publish_progress<B: Backend>(
    session: &Session<'_>,
    planner: &mut RunPlanner<B>,
    events: &Sender<RunEvent>,
) {
    let (completed, total) = executor::progress(session);
    let workload: &Workload = session.workload();
    let current = workload
        .steps
        .iter()
        .find(|step| step.state.name() == "running")
        .map(|step| step.spec.id.clone());
    let operation = current.as_ref().and_then(|id| {
        workload
            .step(id)
            .and_then(|step| step.operations.last().map(|op| op.intent.clone()))
    });
    let _ = events.send(RunEvent::Progress {
        completed,
        total,
        current,
        operation,
        charged_tokens: planner.charged_tokens(),
    });
}

/// What an automatic handover attempt produced.
enum HandoverAttempt {
    /// The work continues on another eligible destination.
    Resumed {
        from: String,
        to: String,
        reason: PauseKind,
    },
    /// The work stays paused, with the reason the handover or the record gave.
    Refused {
        from: String,
        kind: PauseKind,
        detail: Option<String>,
    },
    /// The attempt itself could not be completed, so nothing moved.
    Failed(String),
}

/// Continue a capacity-paused workload on an eligible replacement, inside the run's allowance.
///
/// Nothing moves unless the run's durable allowance still permits it, the destination is eligible,
/// and the owner's standing disclosure decision covers it: anything else is the owner's explicit,
/// destination-bound decision and is not taken here.
fn try_hand_over<B: Backend>(
    session: &mut Session<'_>,
    spec: &RunSpec,
    handovers: &mut HandoverLedger,
    planner: &mut RunPlanner<B>,
) -> HandoverAttempt {
    let Some(pause) = session.workload().capacity_pause.clone() else {
        return HandoverAttempt::Failed("workload.hand_over: not paused".into());
    };
    let kind = pause.kind();
    let mut requirement = routing::Workload::text(spec.task.clone(), 128, spec.max_output_tokens);
    requirement.allow_remote = spec.allow_remote;
    let quota = match spec.ledger.lock() {
        Ok(ledger) => ledger.clone(),
        // Without the ledger there is no honest answer to "is there allowance elsewhere", so
        // nothing is examined and the work stays where it is.
        Err(_) => {
            return HandoverAttempt::Failed("workload.hand_over: quota ledger poisoned".into());
        }
    };
    let outcome = workload_run::hand_over(
        session,
        &spec.catalogue,
        &quota,
        &requirement,
        (spec.clock)(),
        // The standing disclosure decision, asked per exact destination: a model the owner marked
        // local discloses nothing new, and anything else needs the owner's remote permission.
        |_connection, binding| binding.local || spec.allow_remote,
        handovers,
    );
    match outcome {
        Ok(Handover::Resumed { from, to }) => {
            planner.set_model(to.clone());
            HandoverAttempt::Resumed {
                from,
                to,
                reason: kind,
            }
        }
        Ok(other) => HandoverAttempt::Refused {
            from: pause.provider,
            kind,
            detail: other
                .suspension_reason()
                .map(str::to_string)
                .or_else(|| Some(format!("{other:?}"))),
        },
        Err(error) => HandoverAttempt::Failed(format!("workload.hand_over: {error}")),
    }
}

/// Build a `Paused` event from its parts.
fn paused_event(provider: &str, kind: PauseKind, detail: Option<String>) -> RunEvent {
    RunEvent::Paused {
        provider: provider.to_string(),
        kind,
        detail,
    }
}

/// The planner this run drives: a model planner plus every capacity reading that applies.
///
/// Two readings can exist and neither outranks the other in general. A provider's own window is a
/// percentage of its allowance; the ledger's is a token balance of an allowance the owner
/// configured. [`strictest`] keeps both honest instead of comparing the incomparable.
struct RunPlanner<B: Backend> {
    /// The model planner, wrapped in the existing capacity seam when an adapter applies.
    model: ModelSide<B>,
    /// The cell the adapter publishes its readings into, when one applies.
    readings: Option<Arc<Mutex<Option<Report>>>>,
    ledger: Arc<Mutex<QuotaLedger>>,
    quota_ids: Vec<String>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    note: Option<CapacityNote>,
}

/// The model planner with, or without, the capacity decorator.
enum ModelSide<B: Backend> {
    /// No adapter applies to this connection, so the executor gets no capacity evidence.
    Unmeasured(ModelPlanner<B>),
    /// A real adapter answers the executor's capacity question.
    Measured(CapacityPlanner<ModelPlanner<B>>),
}

impl<B: Backend> RunPlanner<B> {
    fn new(model: ModelPlanner<B>, spec: &RunSpec, readings: Arc<Mutex<Option<Report>>>) -> Self {
        let (model, readings) = match &spec.capacity {
            // Nothing can read this provider, so the executor is given no reading rather than an
            // invented one: no capacity evidence is the honest state and never permission.
            CapacitySource::None => (ModelSide::Unmeasured(model), None),
            CapacitySource::Adapter(factory) => {
                let (_label, adapter) = factory();
                let clock = spec.clock.clone();
                let measured = CapacityPlanner::new(
                    model,
                    // The wrapper keeps the report where the status surface can read it, so the
                    // executor and the owner are answered from one probe rather than two.
                    Box::new(CachedReader::new(adapter, readings.clone())),
                    move || clock(),
                );
                (ModelSide::Measured(measured), Some(readings))
            }
        };
        Self {
            model,
            readings,
            ledger: spec.ledger.clone(),
            quota_ids: spec.quota_ids.clone(),
            clock: spec.clock.clone(),
            note: None,
        }
    }

    fn set_model(&mut self, model_id: impl Into<String>) {
        let model_id = model_id.into();
        match &mut self.model {
            ModelSide::Unmeasured(planner) => planner.set_model(model_id),
            ModelSide::Measured(decorated) => decorated.inner_mut().set_model(model_id),
        }
    }

    /// What the ledger has booked for this run's planning requests.
    fn charged_tokens(&mut self) -> u64 {
        match &mut self.model {
            ModelSide::Unmeasured(planner) => planner.usage().charged_tokens,
            ModelSide::Measured(decorated) => decorated.inner_mut().usage().charged_tokens,
        }
    }

    /// The reading taken since the last call, when one was.
    fn take_capacity_note(&mut self) -> Option<CapacityNote> {
        self.note.take()
    }

    /// The owner-configured token allowance, when one applies.
    fn ledger_note(&self) -> Option<CapacityNote> {
        let now = (self.clock)();
        let ledger = self.ledger.lock().ok()?;
        let mut best: Option<(String, Snapshot)> = None;
        for id in &self.quota_ids {
            let Some(snapshot) = ledger.capacity(id, now) else {
                continue;
            };
            let replace = match &best {
                None => true,
                Some((_, current)) => lower(*current, snapshot),
            };
            if replace {
                best = Some((id.clone(), snapshot));
            }
        }
        best.map(|(quota, snapshot)| CapacityNote::Ledger { quota, snapshot })
    }
}

impl<B: Backend> rc_core::executor::Planner for RunPlanner<B> {
    fn plan(&mut self, spec: &StepSpec) -> Result<Vec<executor::PlannedOperation>, String> {
        match &mut self.model {
            ModelSide::Unmeasured(planner) => planner.plan(spec),
            ModelSide::Measured(decorated) => decorated.plan(spec),
        }
    }

    fn capacity(&mut self, provider: &str) -> Option<Snapshot> {
        let from_provider = match &mut self.model {
            ModelSide::Unmeasured(_) => None,
            ModelSide::Measured(decorated) => decorated.capacity(provider),
        };
        if from_provider.is_some()
            && let Some(readings) = &self.readings
        {
            let slot = readings.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(report) = slot.clone() {
                self.note = Some(CapacityNote::Provider(report));
            }
        }
        let from_ledger = self.ledger_note().and_then(|note| match note {
            CapacityNote::Ledger { snapshot, .. } => Some(snapshot),
            CapacityNote::Provider(_) => None,
        });
        strictest(from_provider, from_ledger)
    }
}

/// The stricter of two readings, without pretending they are the same kind of number.
///
/// Two provider percentages are comparable. A provider percentage and a token balance are not, so a
/// stated exhaustion wins outright and otherwise the provider's own reading is preferred: a token
/// balance never becomes a percentage, and a percentage never becomes a token count.
fn strictest(provider: Option<Snapshot>, ledger: Option<Snapshot>) -> Option<Snapshot> {
    match (provider, ledger) {
        (Some(provider), Some(ledger)) => {
            if ledger.is_exhausted() && !provider.is_exhausted() {
                Some(ledger)
            } else if provider.is_exhausted() {
                Some(provider)
            } else {
                match (
                    provider.remaining_basis_points(),
                    ledger.remaining_basis_points(),
                ) {
                    (Some(left), Some(right)) if right < left => Some(ledger),
                    _ => Some(provider),
                }
            }
        }
        (Some(provider), None) => Some(provider),
        (None, Some(ledger)) => Some(ledger),
        (None, None) => None,
    }
}

/// True when `candidate` is the lower of two ledger readings.
fn lower(current: Snapshot, candidate: Snapshot) -> bool {
    if candidate.is_exhausted() && !current.is_exhausted() {
        return true;
    }
    if current.is_exhausted() {
        return false;
    }
    match (
        current.remaining_basis_points(),
        candidate.remaining_basis_points(),
    ) {
        (Some(current), Some(candidate)) => candidate < current,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::model_catalog::{
        Capability, ModelProfile, QuotaPeriod, QuotaWindow, RoutingPreference, TokenQuota,
    };
    use rc_core::provider_capacity::{Availability, Exhaustion, Window};
    use rc_core::providers::{ProviderConnection, ResolvedModel};
    use rc_core::workload::{EvidenceKind, StepState, Workload};
    use rc_llm::{ChatReply, ChatRequest, LlmError};
    use std::collections::VecDeque;
    use std::time::Duration;

    /// 2026-11-27T12:00:00Z, so nothing depends on the wall clock.
    const NOON: i64 = 1_795_780_800;

    /// A backend that answers from a script and records every prompt it was sent.
    ///
    /// `delay` exists for the tests that must observe a *live* run: without it a tiny workload
    /// finishes before the test can ask whether a second run of the same record is refused.
    #[derive(Clone)]
    struct ScriptedBackend {
        answers: Arc<Mutex<VecDeque<Result<ChatReply, LlmError>>>>,
        prompts: Arc<Mutex<Vec<String>>>,
        delay: Duration,
    }

    impl ScriptedBackend {
        fn answering(answers: &[&str]) -> Self {
            Self::with(answers.iter().map(|content| Ok(answer(content))).collect())
        }

        fn with(answers: VecDeque<Result<ChatReply, LlmError>>) -> Self {
            Self {
                answers: Arc::new(Mutex::new(answers)),
                prompts: Arc::new(Mutex::new(Vec::new())),
                delay: Duration::ZERO,
            }
        }

        fn slowed(mut self, delay: Duration) -> Self {
            self.delay = delay;
            self
        }

        fn prompts(&self) -> Arc<Mutex<Vec<String>>> {
            self.prompts.clone()
        }

        fn asked(&self) -> usize {
            self.prompts.lock().unwrap().len()
        }
    }

    /// A reply that is exactly `content`.
    fn answer(content: &str) -> ChatReply {
        ChatReply {
            content: content.to_string(),
            model: "tiny:1b".into(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(100),
            answer_tokens: Some(20),
            tool_calls: Vec::new(),
            reasoning: None,
        }
    }

    impl Backend for ScriptedBackend {
        fn chat(
            &self,
            _resolved: &ResolvedModel,
            request: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            if !self.delay.is_zero() {
                std::thread::sleep(self.delay);
            }
            self.prompts
                .lock()
                .unwrap()
                .push(request.messages.iter().map(|m| m.content.clone()).collect());
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(LlmError::new("the script has no answer left")))
        }
    }

    /// A step plan naming one host-inventory step, which needs no grant and no file.
    fn plan_one_step() -> String {
        "{\"steps\": [{\"id\": \"look\", \"objective\": \"read the host\", \
          \"acceptance\": [\"runtime.system\"]}]}"
            .to_string()
    }

    /// An operation plan for the step above.
    fn operations_for_look() -> String {
        "{\"operations\": [{\"id\": \"host\", \"capability\": \"runtime.system\", \
          \"intent\": \"read the host inventory\", \"input\": \"\"}]}"
            .to_string()
    }

    fn catalogue() -> ModelCatalog {
        let model = |id: &str, connection: &str| ModelProfile {
            id: id.into(),
            connection_id: connection.into(),
            model_id: format!("{id}:1b"),
            enabled: true,
            local: true,
            context_tokens: Some(8_192),
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        };
        ModelCatalog {
            connections: vec![
                ProviderConnection::new("primary-connection", "http://127.0.0.1:11434"),
                ProviderConnection::new("backup-connection", "http://127.0.0.1:11435"),
            ],
            models: vec![
                model("primary", "primary-connection"),
                model("backup", "backup-connection"),
            ],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: vec!["primary".to_owned(), "backup".to_owned()],
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        }
    }

    fn ledger(dir: &tempfile::TempDir) -> Arc<Mutex<QuotaLedger>> {
        Arc::new(Mutex::new(
            QuotaLedger::load(dir.path().join("quota.toml"), &catalogue().quotas).unwrap(),
        ))
    }

    /// The application's own policy, built the way the application builds it.
    fn policy(workspace: &std::path::Path) -> Policy {
        Policy::from_settings(&Settings::default().agent, &[workspace.to_path_buf()])
    }

    /// Write one durable workload with the given steps and no pause.
    fn record(dir: &std::path::Path, id: &str, steps: &[(&str, &str)]) {
        let journal = Journal::in_profile(dir);
        let now = NOON;
        let mut workload = Workload::new(id, "survey the workspace", now);
        {
            let mut session = Session::open(&mut workload, &journal, now).unwrap();
            for (step_id, criterion) in steps {
                session
                    .add(
                        rc_core::workload::StepSpec::new(*step_id, "read the host")
                            .accepting(*criterion),
                    )
                    .unwrap();
            }
        }
        // A record with no steps at all is written directly: `Session::add` is the only other way,
        // and this fixture must be able to hold an empty plan.
        let guard = journal.acquire(id, now).unwrap();
        journal.save(&guard, &mut workload, now).unwrap();
    }

    fn spec(dir: &std::path::Path, workload: &str, model: &str) -> RunSpec {
        RunSpec::new(
            dir,
            workload,
            model,
            catalogue(),
            ledger(&tempfile::tempdir().unwrap()),
            policy(dir),
        )
        .with_clock(Arc::new(|| NOON))
    }

    /// A finite reader: it answers with `report` until it runs out, then reports nothing readable.
    struct FiniteReader {
        reports: VecDeque<Report>,
    }

    impl FiniteReader {
        fn new(reports: Vec<Report>) -> Self {
            Self {
                reports: reports.into(),
            }
        }

        /// A provider reading with `remaining_percent` left.
        fn reading(provider: &str, remaining_percent: u16) -> Report {
            Report {
                provider: provider.into(),
                availability: Availability::Answered,
                windows: vec![Window {
                    label: Some("hourly".into()),
                    remaining_basis_points: remaining_percent * 100,
                    duration_minutes: Some(60),
                    resets_at: Some(NOON + 3_600),
                }],
                credit: None,
                exhaustion: Exhaustion::NotReported,
                ordinary_usage: Some(true),
                observed_at: NOON,
                stale_at: None,
            }
        }

        /// A provider that reported no readable capacity at all.
        fn unknown(provider: &str) -> Report {
            Report::unanswered(provider, "the probe did not answer", NOON)
        }
    }

    impl Reader for FiniteReader {
        fn read(&mut self, _now: i64) -> Report {
            self.reports.pop_front().unwrap_or_else(|| {
                Report::unanswered("exhausted-reader", "the fixture has no reading left", NOON)
            })
        }
    }

    fn adapter(reports: Vec<Report>) -> CapacitySource {
        CapacitySource::Adapter(Box::new(move || {
            (
                "fixture".to_string(),
                Box::new(FiniteReader::new(reports.clone())) as Box<dyn Reader>,
            )
        }))
    }

    /// The durable workflow, read back from disk as another process would.
    fn stored(dir: &std::path::Path, id: &str) -> Workload {
        Journal::in_profile(dir).load(id).unwrap()
    }

    #[test]
    fn an_approved_workload_runs_its_steps_and_finishes() {
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), "survey", &[]);
        let backend = ScriptedBackend::answering(&[&plan_one_step(), &operations_for_look()]);
        let mut registry = RunRegistry::new();
        registry
            .start(spec(dir.path(), "survey", "primary"), backend.clone())
            .unwrap();
        let stop = registry
            .handle_mut("survey")
            .unwrap()
            .wait(Duration::from_secs(10))
            .expect("the run ends");
        assert_eq!(stop, Reason::Finished);
        // The record really moved: the step is planned, prepared, executed and completed durably.
        let stored = stored(dir.path(), "survey");
        assert_eq!(stored.steps.len(), 1);
        assert_eq!(stored.steps[0].state, StepState::Completed);
        assert_eq!(stored.provider.as_deref(), Some("primary"));
        // The evidence is the tool's own observation, not a model claim.
        assert!(
            stored.steps[0]
                .evidence
                .iter()
                .any(|evidence| evidence.kind == EvidenceKind::ToolResult),
            "{:?}",
            stored.steps[0].evidence
        );
        // Two planning requests: the steps, then that step's operations.
        assert_eq!(backend.asked(), 2);
        let status = registry.status("survey").unwrap();
        assert_eq!((status.completed, status.total), (1, 1));
        assert!(status.charged_tokens > 0, "the ledger booked the planning");
    }

    #[test]
    fn a_second_run_of_the_same_workload_is_refused_while_one_is_live() {
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), "survey", &[("look", "runtime.system")]);
        let backend = ScriptedBackend::answering(&[&operations_for_look(), &operations_for_look()])
            .slowed(Duration::from_millis(80));
        let mut registry = RunRegistry::new();
        registry
            .start(spec(dir.path(), "survey", "primary"), backend.clone())
            .unwrap();
        let refusal = registry
            .start(spec(dir.path(), "survey", "backup"), backend.clone())
            .err();
        assert_eq!(
            refusal,
            Some(RunRefused::AlreadyRunning("survey".into())),
            "one active execution session per workload"
        );
        assert_eq!(
            refusal.as_ref().map(RunRefused::reason),
            Some("workload.run.already_running: survey".into())
        );
        // When the first run ends, the workload may be started again.
        let stop = registry
            .handle_mut("survey")
            .and_then(|handle| handle.wait(Duration::from_secs(10)));
        assert_eq!(stop, Some(Reason::Finished));
        let second = registry.start(spec(dir.path(), "survey", "primary"), backend);
        assert!(second.is_ok(), "a finished run does not block the next one");
        assert!(registry.live() <= 1);
    }

    #[test]
    fn a_run_refuses_a_workload_another_writer_holds_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), "survey", &[("look", "runtime.system")]);
        let journal = Journal::in_profile(dir.path());
        // Another writer — in this process, which is the same refusal a live foreign process
        // produces — holds the single-writer claim.
        let held = journal.acquire("survey", NOON).unwrap();
        let backend = ScriptedBackend::answering(&[&operations_for_look()]);
        let prompts = backend.prompts();
        let mut registry = RunRegistry::new();
        registry
            .start(spec(dir.path(), "survey", "primary"), backend)
            .unwrap();
        let stop = registry
            .handle_mut("survey")
            .unwrap()
            .wait(Duration::from_secs(10))
            .expect("the run ends");
        assert!(
            matches!(stop, Reason::NotOwned(_)),
            "a refused claim is its own outcome: {stop:?}"
        );
        // Nothing was sent to a model and nothing was written.
        assert!(prompts.lock().unwrap().is_empty());
        assert_eq!(
            stored(dir.path(), "survey").steps[0].state,
            StepState::Pending
        );
        drop(held);
    }

    #[test]
    fn the_whole_run_survives_the_view_that_started_it_being_dropped() {
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), "survey", &[("look", "runtime.system")]);
        let backend = ScriptedBackend::answering(&[&operations_for_look()]);
        {
            let mut registry = RunRegistry::new();
            registry
                .start(spec(dir.path(), "survey", "primary"), backend)
                .unwrap();
            // The registry — and with it every handle — is dropped here, exactly as closing a panel
            // or a detached window would drop one.
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut done = false;
        while std::time::Instant::now() < deadline {
            if stored(dir.path(), "survey").steps[0].state == StepState::Completed {
                done = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(done, "the work continued without the view that started it");
    }

    #[test]
    fn cancelling_at_a_safe_point_records_the_owners_own_reason() {
        let dir = tempfile::tempdir().unwrap();
        record(
            dir.path(),
            "survey",
            &[
                ("one", "runtime.system"),
                ("two", "runtime.system"),
                ("three", "runtime.system"),
            ],
        );
        let backend = ScriptedBackend::answering(&[
            &operations_for_look(),
            &operations_for_look(),
            &operations_for_look(),
        ])
        .slowed(Duration::from_millis(40));
        let mut registry = RunRegistry::new();
        registry
            .start(spec(dir.path(), "survey", "primary"), backend)
            .unwrap();
        // Let one step finish so "nothing confirmed is lost" is a real assertion rather than a
        // statement about an empty workload.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while registry
            .status("survey")
            .is_none_or(|status| status.completed == 0)
        {
            assert!(std::time::Instant::now() < deadline, "no step completed");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(registry.cancel("survey"));
        let stop = registry
            .handle_mut("survey")
            .unwrap()
            .wait(Duration::from_secs(10))
            .expect("the run ends");
        assert_eq!(stop, Reason::Cancelled);
        // The durable record says the owner stopped it, which nothing restarts automatically.
        let stored = stored(dir.path(), "survey");
        let pause = stored.capacity_pause.expect("a pause is recorded");
        assert_eq!(pause.kind(), PauseKind::OwnerCancelled);
        assert!(pause.awaits_owner_decision());
        assert!(
            pause.snapshot.is_none(),
            "a cancellation is not a capacity reading"
        );
        // Nothing was lost: the step that finished stays finished.
        assert_eq!(stored.steps[0].state, StepState::Completed);
    }

    #[test]
    fn pausing_records_a_pause_the_owner_can_resume_and_a_shutdown_is_a_different_fact() {
        let dir = tempfile::tempdir().unwrap();
        record(
            dir.path(),
            "survey",
            &[("one", "runtime.system"), ("two", "runtime.system")],
        );
        let backend = ScriptedBackend::answering(&[&operations_for_look(), &operations_for_look()])
            .slowed(Duration::from_millis(40));
        let mut registry = RunRegistry::new();
        registry
            .start(spec(dir.path(), "survey", "primary"), backend)
            .unwrap();
        assert!(registry.pause("survey"));
        let stop = registry
            .handle_mut("survey")
            .unwrap()
            .wait(Duration::from_secs(10))
            .expect("the run ends");
        assert!(
            matches!(
                stop,
                Reason::Suspended {
                    kind: PauseKind::OtherVerified,
                    ..
                }
            ),
            "{stop:?}"
        );
        let stored_after_pause = stored(dir.path(), "survey");
        let pause = stored_after_pause.capacity_pause.clone().expect("paused");
        assert_eq!(pause.kind(), PauseKind::OtherVerified);
        // The owner's pause is not a cancellation: it is theirs to continue, and no automatic
        // handover restarts it.
        assert!(pause.awaits_owner_decision());
        assert_eq!(
            pause.reason.detail.as_deref(),
            Some("paused by the owner at a safe point")
        );

        // A shutdown is recorded as its own reason on a different workload, so the two conclusions
        // cannot overwrite each other.
        record(dir.path(), "second", &[("one", "runtime.system")]);
        let second_backend =
            ScriptedBackend::answering(&[&operations_for_look()]).slowed(Duration::from_millis(40));
        registry
            .start(spec(dir.path(), "second", "primary"), second_backend)
            .unwrap();
        registry.shutdown_all();
        let stop = registry
            .handle_mut("second")
            .unwrap()
            .wait(Duration::from_secs(10))
            .expect("the run ends");
        assert!(
            matches!(
                stop,
                Reason::Suspended {
                    kind: PauseKind::ApplicationShutdown,
                    ..
                }
            ),
            "{stop:?}"
        );
        assert_eq!(
            stored(dir.path(), "second")
                .capacity_pause
                .expect("shutdown recorded")
                .kind(),
            PauseKind::ApplicationShutdown
        );
    }

    #[test]
    fn a_capacity_reading_at_the_threshold_pauses_the_work_and_is_shown_as_it_was_read() {
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), "survey", &[("look", "runtime.system")]);
        let backend = ScriptedBackend::answering(&[&operations_for_look()]);
        let source = adapter(vec![FiniteReader::reading("primary", 4)]);
        let mut spec = spec(dir.path(), "survey", "primary").reading_capacity(source);
        // No automatic handover in this test: the point here is the pause itself, and the catalogue
        // does hold an eligible replacement, which a default allowance would legitimately use.
        spec.handover_allowance = 0;
        let mut registry = RunRegistry::new();
        registry.start(spec, backend.clone()).unwrap();
        let stop = registry
            .handle_mut("survey")
            .unwrap()
            .wait(Duration::from_secs(10))
            .expect("the run ends");
        assert!(
            matches!(
                stop,
                Reason::Suspended {
                    kind: PauseKind::CapacityExhaustion,
                    ..
                }
            ),
            "{stop:?}"
        );
        // The provider's own reading is what the record holds, and the work never started.
        let stored = stored(dir.path(), "survey");
        let pause = stored.capacity_pause.expect("the pause is durable");
        assert_eq!(
            pause.snapshot.and_then(Snapshot::remaining_basis_points),
            Some(400),
            "4 percent left is recorded as the provider stated it"
        );
        assert_eq!(stored.steps[0].state, StepState::Pending);
        // No planning request was made: the threshold was reached before any new unit of work.
        assert_eq!(backend.asked(), 0);
        let status = registry.status("survey").unwrap();
        assert!(matches!(status.capacity, Some(CapacityNote::Provider(_))));
        assert_eq!(
            status.pause.as_ref().map(|(kind, _)| *kind),
            Some(PauseKind::CapacityExhaustion)
        );
    }

    #[test]
    fn a_capacity_pause_hands_over_once_inside_the_runs_allowance_and_the_work_continues() {
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), "survey", &[("look", "runtime.system")]);
        let backend = ScriptedBackend::answering(&[&operations_for_look()]);
        let source = adapter(vec![
            FiniteReader::reading("primary", 4),
            // After the move the replacement answers comfortably, so the work can finish.
            FiniteReader::reading("backup", 90),
        ]);
        let mut registry = RunRegistry::new();
        registry
            .start(
                spec(dir.path(), "survey", "primary").reading_capacity(source),
                backend,
            )
            .unwrap();
        let stop = registry
            .handle_mut("survey")
            .unwrap()
            .wait(Duration::from_secs(10))
            .expect("the run ends");
        assert_eq!(
            stop,
            Reason::Finished,
            "the work continued on the replacement"
        );
        let stored = stored(dir.path(), "survey");
        // The move is durable, with the reason it happened and the destination it went to.
        assert_eq!(stored.handovers.len(), 1);
        assert_eq!(stored.handovers[0].from, "primary");
        assert_eq!(stored.handovers[0].to, "backup");
        assert_eq!(stored.handovers[0].reason, PauseKind::CapacityExhaustion);
        assert_eq!(stored.provider.as_deref(), Some("backup"));
        assert!(stored.capacity_pause.is_none());
        assert_eq!(stored.steps[0].state, StepState::Completed);
        // The event stream says the same thing the record does.
        let status = registry.status("survey").unwrap();
        assert_eq!(
            status.handovers,
            vec![(
                "primary".to_string(),
                "backup".to_string(),
                PauseKind::CapacityExhaustion
            )]
        );
    }

    #[test]
    fn a_second_capacity_pause_in_the_same_run_is_not_handed_over_again() {
        let dir = tempfile::tempdir().unwrap();
        record(
            dir.path(),
            "survey",
            &[("one", "runtime.system"), ("two", "runtime.system")],
        );
        let backend = ScriptedBackend::answering(&[&operations_for_look(), &operations_for_look()]);
        let source = adapter(vec![
            FiniteReader::reading("primary", 2),
            FiniteReader::reading("backup", 3),
            FiniteReader::reading("backup", 3),
        ]);
        let mut registry = RunRegistry::new();
        registry
            .start(
                spec(dir.path(), "survey", "primary").reading_capacity(source),
                backend,
            )
            .unwrap();
        let stop = registry
            .handle_mut("survey")
            .unwrap()
            .wait(Duration::from_secs(10))
            .expect("the run ends");
        // The default allowance is one move, so the second threshold pauses the work for the owner
        // instead of walking it through the catalogue.
        assert!(
            matches!(
                stop,
                Reason::Suspended {
                    kind: PauseKind::CapacityExhaustion,
                    ..
                }
            ),
            "{stop:?}"
        );
        let stored = stored(dir.path(), "survey");
        assert_eq!(stored.handovers.len(), 1, "no second move was recorded");
        assert_eq!(stored.provider.as_deref(), Some("backup"));
    }

    #[test]
    fn a_token_balance_from_the_ledger_pauses_the_work_without_becoming_a_percentage() {
        let dir = tempfile::tempdir().unwrap();
        record(
            dir.path(),
            "survey",
            &[("one", "runtime.system"), ("two", "runtime.system")],
        );
        // The owner configured a 1 000 token allowance and 990 of it is already spent, which is
        // inside the default 10 percent warning threshold.
        let catalogue = ModelCatalog {
            quotas: vec![TokenQuota {
                id: "pool".into(),
                tokens: 1_000,
                period: QuotaPeriod::Hour,
                window: QuotaWindow::Rolling,
            }],
            ..catalogue()
        };
        let ledger = Arc::new(Mutex::new(
            QuotaLedger::load(dir.path().join("quota.toml"), &catalogue.quotas).unwrap(),
        ));
        ledger
            .lock()
            .unwrap()
            .record_external_usage("pool", 990, NOON)
            .unwrap();
        let backend = ScriptedBackend::answering(&[&operations_for_look(), &operations_for_look()]);
        let mut registry = RunRegistry::new();
        let mut spec = RunSpec::new(
            dir.path(),
            "survey",
            "primary",
            catalogue,
            ledger.clone(),
            policy(dir.path()),
        )
        .with_quota_ids(vec!["pool".into()])
        .with_clock(Arc::new(|| NOON));
        spec.handover_allowance = 0;
        registry.start(spec, backend.clone()).unwrap();
        let stop = registry
            .handle_mut("survey")
            .unwrap()
            .wait(Duration::from_secs(10))
            .expect("the run ends");
        assert!(
            matches!(
                stop,
                Reason::Suspended {
                    kind: PauseKind::CapacityExhaustion,
                    ..
                }
            ),
            "{stop:?}"
        );
        assert_eq!(
            backend.asked(),
            0,
            "the threshold stopped work before a step began"
        );
        let status = registry.status("survey").unwrap();
        let Some(CapacityNote::Ledger { quota, snapshot }) = &status.capacity else {
            panic!("the ledger's own reading is reported");
        };
        assert_eq!(quota, "pool");
        assert_eq!(
            snapshot.remaining_basis_points(),
            None,
            "a token balance is never shown as a provider percentage"
        );
        assert!(snapshot.remaining_basis_points().is_none());
        // And the durable record holds the reading the executor's threshold acted on.
        let stored = stored(dir.path(), "survey");
        assert!(stored.capacity_pause.is_some());
        assert_eq!(stored.steps[0].state, StepState::Pending);
    }

    #[test]
    fn a_resumed_workload_reconciles_before_it_continues_and_never_replays_an_unknown_effect() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(dir.path());
        let now = NOON;
        let mut workload = Workload::new("resume", "survey the workspace", now);
        {
            let mut session = Session::open(&mut workload, &journal, now).unwrap();
            session
                .add(
                    rc_core::workload::StepSpec::new("upload", "publish the survey")
                        .accepting("runtime.system"),
                )
                .unwrap();
            session.prepare("upload", "primary", now).unwrap();
            session.begin("upload", now).unwrap();
            // The process disappeared mid-step, which the fixture records as the same durable
            // pause the application would.
            workload_run::record_pause(
                &mut session,
                "primary",
                PauseReason::provider_process_ended("exit status 137"),
                None,
                now,
            )
            .unwrap();
        }
        let guard = journal.acquire("resume", now).unwrap();
        journal.save(&guard, &mut workload, now).unwrap();
        drop(guard);
        let backend = ScriptedBackend::answering(&[&operations_for_look()]);
        let mut registry = RunRegistry::new();
        registry
            .start(spec(dir.path(), "resume", "primary"), backend.clone())
            .unwrap();
        let stop = registry
            .handle_mut("resume")
            .and_then(|handle| handle.wait(Duration::from_secs(10)))
            .expect("the run ends");
        let stored = stored(dir.path(), "resume");
        // The step that had started is blocked for a human, and it was never planned again.
        assert_eq!(
            stored.steps[0].state,
            StepState::Blocked,
            "{stop:?} leaves the interrupted step blocked"
        );
        assert!(
            stored.steps[0]
                .errors
                .iter()
                .any(|reason| reason.contains("workload run")),
            "the reconciliation note is what blocks it: {:?}",
            stored.steps[0].errors
        );
        assert_eq!(backend.asked(), 0, "nothing was replayed automatically");
        assert_eq!(stop, Reason::Deadlocked);
    }

    /// A ledger reading for an allowance of `limit` tokens with `spent` already booked.
    fn token_snapshot(limit: u64, spent: u64) -> Snapshot {
        let dir = tempfile::tempdir().unwrap();
        let quotas = [TokenQuota {
            id: "pool".into(),
            tokens: limit,
            period: QuotaPeriod::Hour,
            window: QuotaWindow::Rolling,
        }];
        let mut ledger = QuotaLedger::load(dir.path().join("quota.toml"), &quotas).unwrap();
        if spent > 0 {
            ledger.record_external_usage("pool", spent, NOON).unwrap();
        }
        ledger.capacity("pool", NOON).expect("a known allowance")
    }

    #[test]
    fn the_stricter_reading_wins_without_mixing_two_kinds_of_number() {
        let provider = Snapshot::new(8_000, None).unwrap();
        let tokens = token_snapshot(1_000, 990);
        // A provider's own percentage is preferred when nothing is exhausted: a token balance is
        // not a percentage and never replaces one.
        assert_eq!(strictest(Some(provider), Some(tokens)), Some(provider));
        // Exhaustion wins outright, whichever side stated it.
        let exhausted_tokens = token_snapshot(1_000, 1_000);
        assert_eq!(
            strictest(Some(provider), Some(exhausted_tokens)),
            Some(exhausted_tokens)
        );
        let exhausted_provider = Snapshot::new(0, None).unwrap();
        assert_eq!(
            strictest(Some(exhausted_provider), Some(tokens)),
            Some(exhausted_provider)
        );
        // One side known is better than nothing, and nothing stays nothing.
        assert_eq!(strictest(None, Some(tokens)), Some(tokens));
        assert_eq!(strictest(Some(provider), None), Some(provider));
        assert_eq!(strictest(None, None), None);
    }

    #[test]
    fn a_provider_that_cannot_be_read_leaves_the_executor_with_no_capacity_evidence() {
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), "survey", &[]);
        let backend = ScriptedBackend::answering(&[&plan_one_step(), &operations_for_look()]);
        let source = adapter(vec![FiniteReader::unknown("primary")]);
        let mut registry = RunRegistry::new();
        registry
            .start(
                spec(dir.path(), "survey", "primary").reading_capacity(source),
                backend,
            )
            .unwrap();
        let stop = registry
            .handle_mut("survey")
            .unwrap()
            .wait(Duration::from_secs(10))
            .expect("the run ends");
        // An unanswered probe is not exhaustion and not permission: the work simply ran.
        assert_eq!(stop, Reason::Finished);
        let status = registry.status("survey").unwrap();
        assert!(
            status.capacity.is_none(),
            "an unanswered reading is not shown as a reading"
        );
    }

    #[test]
    fn a_plan_that_the_model_cannot_supply_stops_the_run_with_a_readable_reason() {
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), "survey", &[]);
        let backend = ScriptedBackend::with(VecDeque::from([Err(LlmError {
            message: "the connection was reset".into(),
            notice: None,
            transport: Some(rc_llm::http::HttpErrorKind::Connection),
        })]));
        let mut registry = RunRegistry::new();
        registry
            .start(spec(dir.path(), "survey", "primary"), backend)
            .unwrap();
        let stop = registry
            .handle_mut("survey")
            .unwrap()
            .wait(Duration::from_secs(10))
            .expect("the run ends");
        let Reason::Refused { reason, .. } = stop else {
            panic!("a failed plan is a refusal: {stop:?}");
        };
        assert!(reason.starts_with("workload.plan.unavailable"), "{reason}");
        // Nothing was recorded as work, because nothing was planned.
        assert!(stored(dir.path(), "survey").steps.is_empty());
    }

    #[test]
    fn an_empty_identifier_and_a_missing_model_are_refused_before_a_thread_starts() {
        let dir = tempfile::tempdir().unwrap();
        let backend = ScriptedBackend::answering(&[]);
        let mut registry = RunRegistry::new();
        assert_eq!(
            registry
                .start(spec(dir.path(), "", "primary"), backend.clone())
                .err(),
            Some(RunRefused::NoWorkload)
        );
        assert_eq!(
            registry
                .start(spec(dir.path(), "survey", ""), backend)
                .err(),
            Some(RunRefused::NoModel)
        );
        assert_eq!(registry.live(), 0);
    }
}
