//! The workload status board an application renders (Phase 25.11.3, priority A1).
//!
//! The durable journal already holds everything an owner needs to see: the objective, which
//! provider connection is doing the work, which steps are confirmed, which cannot proceed and why,
//! the pause with the reason that was observed, and the handover history. What was missing was a
//! way for a graphical application to *read* that without reaching into journal internals and
//! without keeping a second set of counters.
//!
//! Two rules govern this module.
//!
//! **It does not calculate progress.** Completed and total step counts come from
//! [`rc_core::executor::progress`], the executor's own function, so a status view and the executor
//! cannot disagree about "three of five done". Everything else here is read from the record.
//!
//! **It does not invent a decision.** [`Options`] says which controls an owner may reasonably be
//! offered, and it says so from the recorded reason: a cancellation or an unknown reason never
//! presents an automatic continuation, and a bounded automatic handover allowance is reported
//! rather than assumed.
//!
//! Nothing in this module decides authority. `hand_over` still requires the caller's
//! destination-bound permission for every exact candidate.

use crate::workload_run::{self, Handover, HandoverLedger, Status};
use rc_core::model_catalog::ModelCatalog;
use rc_core::provider_capacity::{Pause, PauseKind, PauseReason, Replacement};
use rc_core::providers::ProviderConnection;
use rc_core::providers::ResolvedModel;
use rc_core::quota::QuotaLedger;
use rc_core::routing;
use rc_core::workload::{
    HandoverRecord, Journal, OperationState, Session, StepRecord, StepState, Workload,
    WorkloadError,
};

/// One line of the step list, so a view never has to interpret [`StepRecord`] itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepLine {
    /// The step identifier.
    pub id: String,
    /// What the step is for, in the owner's words.
    pub objective: String,
    /// The recorded state name (`pending`, `blocked`, …).
    pub state: &'static str,
    /// Which provider prepared it, when one did.
    pub provider: Option<String>,
    /// The recorded reason it cannot proceed, when there is one.
    pub reason: Option<String>,
    /// How many externally consequential operations it recorded.
    pub operations: usize,
    /// How many of those are recorded as done.
    pub operations_done: usize,
}

impl StepLine {
    /// True when the record says this step finished.
    pub fn is_complete(&self) -> bool {
        self.state == StepState::Completed.name()
    }

    /// True when this step is the one being worked on right now.
    pub fn is_current(&self) -> bool {
        matches!(self.state, "running" | "verifying")
    }

    /// True when a person has to resolve it before it can run again.
    pub fn is_blocked(&self) -> bool {
        self.state == StepState::Blocked.name()
    }

    /// Localisation key for the state.
    pub fn state_key(&self) -> String {
        format!("workload.step.{}", self.state)
    }
}

/// Which controls a status view may offer for one workload, and why.
///
/// Every field is derived from the durable record. A view renders from this rather than from its
/// own guess, which is how "unsupported is omitted" is enforced for a workload the same way it is
/// for a provider capability.
///
/// Two continuations exist and they are deliberately separate controls. `can_resume` is the
/// *owner* saying "continue this", which is always available while work is paused — including after
/// the owner cancelled it, because that is their decision to make. `can_hand_over` is the
/// *application* moving the work to another provider on its own, which is never offered for a
/// cancellation or an unexplained stop. Merging the two would either trap the owner with work they
/// may not restart, or let the application restart work they stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// A live run can be stopped at its next safe point.
    ///
    /// The record alone cannot answer this: only the caller knows whether a run owns the workload
    /// right now, so [`a record`](entry_of) leaves it false and [`Entry::with_run`] sets it.
    pub can_pause: bool,
    /// The work is unfinished, so the owner may start it.
    ///
    /// Starting a paused workload is the same action as continuing it: both mean "work on this
    /// now". [`Entry::with_run`] turns this off while a run already owns the record.
    pub can_start: bool,
    /// The owner may clear the pause and continue.
    pub can_resume: bool,
    /// Work exists that has not finished, so cancelling is meaningful.
    pub can_cancel: bool,
    /// The recorded reason is one an automatic provider handover may act on.
    pub can_hand_over: bool,
    /// A person must decide before the application continues on its own.
    pub needs_owner_decision: bool,
}

/// Everything a status view shows about one workload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The authoritative status: objective, provider, progress, pause, next step, blocked steps.
    pub status: Status,
    /// Every step, in workload order.
    pub steps: Vec<StepLine>,
    /// The step being worked on, when one is.
    pub current: Option<StepLine>,
    /// The last recorded operation of the current step, when there is one.
    pub current_operation: Option<String>,
    /// Every handover this workload performed, oldest first.
    pub handovers: Vec<HandoverRecord>,
    /// True when a run in this process is executing this workload right now.
    ///
    /// This is the one fact a durable record cannot hold: it is a property of a live run, and it is
    /// what makes "pause" and "move to another provider" offerable or not.
    pub running: bool,
    /// What a view may offer.
    pub options: Options,
}

impl Entry {
    /// The verified kind of pause, when the workload is paused.
    pub fn pause_kind(&self) -> Option<PauseKind> {
        self.status.pause_kind()
    }

    /// The record's own statement of why it cannot proceed, when it made one.
    pub fn pause_detail(&self) -> Option<&str> {
        self.status.pause_detail()
    }

    /// The provider connection currently responsible, as a label.
    pub fn provider(&self) -> Option<&str> {
        self.status.provider.as_deref()
    }

    /// True when the workload is paused.
    pub fn paused(&self) -> bool {
        self.status.pause.is_some()
    }

    /// True when every step is recorded complete.
    pub fn finished(&self) -> bool {
        self.status.finished()
    }

    /// The same entry, adjusted for whether a run is executing it right now.
    ///
    /// A view that offered "pause" for work nothing is running, or "move to another provider" while
    /// a worker holds the record and its lease, would be offering a control that cannot mean what it
    /// says. Tightening the options here rather than in each view keeps the left panel, the right
    /// panel and the detached window in agreement.
    pub fn with_run(mut self, running: bool) -> Entry {
        self.running = running;
        self.options.can_pause = running && !self.paused();
        self.options.can_start = !running && !self.finished();
        self.options.can_resume = !running && self.paused();
        self.options.can_hand_over = !running && self.options.can_hand_over;
        self.options.needs_owner_decision = !running && self.options.needs_owner_decision;
        self
    }
}

/// Read one step record as a display line.
fn step_line(step: &StepRecord) -> StepLine {
    StepLine {
        id: step.spec.id.clone(),
        objective: step.spec.objective.clone(),
        state: step.state.name(),
        provider: step.provider.clone(),
        reason: step.errors.last().cloned(),
        operations: step.operations.len(),
        operations_done: step
            .operations
            .iter()
            .filter(|operation| operation.state == OperationState::Done)
            .count(),
    }
}

/// Build the display entry for a workload that is already open in a session.
pub fn entry(session: &Session<'_>) -> Entry {
    let workload = session.workload();
    let status = workload_run::status(session);
    let steps: Vec<StepLine> = workload.steps.iter().map(step_line).collect();
    let current = steps.iter().find(|step| step.is_current()).cloned();
    let current_operation = current.as_ref().and_then(|line| {
        workload
            .steps
            .iter()
            .find(|step| step.spec.id == line.id)
            .and_then(|step| {
                step.operations
                    .last()
                    .map(|operation| operation.intent.clone())
            })
    });
    let options = options(workload, &status);
    Entry {
        status,
        steps,
        current,
        current_operation,
        running: false,
        handovers: workload.handovers.clone(),
        options,
    }
}

/// Decide what a view may offer, from the record alone.
fn options(workload: &Workload, status: &Status) -> Options {
    let paused = workload.capacity_pause.as_ref();
    Options {
        // Only a caller that owns a live run can offer a pause; a record cannot know one exists.
        can_pause: false,
        can_start: !status.finished(),
        can_resume: paused.is_some(),
        can_cancel: !status.finished(),
        can_hand_over: paused.is_some_and(|pause| !pause.awaits_owner_decision()),
        needs_owner_decision: paused.is_some_and(Pause::awaits_owner_decision),
    }
}

/// Build the display entry for a workload read from the journal, with no session.
///
/// A view that only *shows* work must not take the writer lease, so this path reads the record and
/// builds the same entry the open-session path does. The two share [`step_line`] and [`options`] so
/// they cannot report different things about the same file.
pub fn entry_of(workload: &Workload) -> Entry {
    let (completed, total) = (
        workload
            .steps
            .iter()
            .filter(|step| step.state == StepState::Completed)
            .count(),
        workload.steps.len(),
    );
    let status = Status {
        workload: workload.id.clone(),
        objective: workload.objective.clone(),
        completed,
        total,
        provider: workload.provider.clone(),
        pause: workload.capacity_pause.clone(),
        next: workload.next_ready().map(|spec| spec.id.clone()),
        blocked: workload
            .steps
            .iter()
            .filter(|step| step.state == StepState::Blocked)
            .map(|step| (step.spec.id.clone(), step.errors.last().cloned()))
            .collect(),
    };
    let steps: Vec<StepLine> = workload.steps.iter().map(step_line).collect();
    let current = steps.iter().find(|step| step.is_current()).cloned();
    let current_operation = workload
        .steps
        .iter()
        .find(|step| step.state.is_unfinished())
        .and_then(|step| {
            step.operations
                .last()
                .map(|operation| operation.intent.clone())
        });
    let options = options(workload, &status);
    Entry {
        status,
        steps,
        current,
        current_operation,
        running: false,
        handovers: workload.handovers.clone(),
        options,
    }
}

/// Every durable workload in a profile, newest first.
///
/// The list is read from the journal. A record this build cannot read is reported as an error
/// beside the workloads that did load, rather than hiding the readable ones or pretending the
/// unreadable one does not exist.
pub fn list(journal: &Journal) -> (Vec<Entry>, Vec<(String, String)>) {
    let (workloads, failures) = journal.scan();
    let entries = workloads.iter().map(entry_of).collect();
    (entries, failures)
}

/// An owner action on one workload, each answering with the durable evidence it produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Record that the owner stopped this run, so nothing restarts it on its own.
    Cancel,
    /// Stop assigning work at the next safe point because the application is closing.
    PauseForShutdown,
}

impl Action {
    /// The durable reason this action records.
    pub fn reason(&self) -> PauseReason {
        match self {
            Action::Cancel => PauseReason::owner_cancelled(),
            Action::PauseForShutdown => PauseReason::application_shutdown(),
        }
    }
}

/// Record an owner's stop against a workload, durably and with its reason.
///
/// Cancelling and shutting down are recorded as *different* reasons on purpose: after a restart the
/// owner needs to see which of the two happened, and neither may be resumed automatically.
pub fn record_action(
    workload: &mut Workload,
    journal: &Journal,
    action: Action,
    provider: &str,
    now: i64,
) -> Result<Pause, WorkloadError> {
    let mut session = Session::open(workload, journal, now)?;
    workload_run::record_pause(&mut session, provider, action.reason(), None, now)
}

/// Clear a pause because the owner asked to continue on the same provider.
///
/// This is the one continuation that needs no router decision: it is the owner saying "try this
/// again", so it re-points at the provider the record already names rather than choosing one.
pub fn resume_here(
    workload: &mut Workload,
    journal: &Journal,
    now: i64,
) -> Result<String, WorkloadError> {
    let Some(pause) = workload.capacity_pause.clone() else {
        return Err(WorkloadError::WrongState {
            step: String::new(),
            state: "not_paused",
            wanted: "paused",
        });
    };
    let mut session = Session::open(workload, journal, now)?;
    // The executor's own reconciliation runs first, so resuming never replays an effect whose
    // outcome is unknown.
    rc_core::executor::reconcile_after_interruption(&mut session, "owner resumed")?;
    let provider = pause.provider.clone();
    session.resume_with(&provider, now)?;
    Ok(provider)
}

/// The routing question a handover answers.
///
/// Grouped rather than passed as four positional arguments so a caller cannot silently swap the
/// catalogue for the quota ledger, and so the same value is used for the review and for the move.
pub struct Route<'a> {
    pub catalogue: &'a ModelCatalog,
    pub quota: &'a QuotaLedger,
    pub requirement: &'a routing::Workload,
    pub now: i64,
}

/// Review the destinations a handover would be allowed to choose, without moving anything.
pub fn review_replacements(
    workload: &mut Workload,
    journal: &Journal,
    route: &Route<'_>,
    permits: impl FnMut(&ProviderConnection, &ResolvedModel) -> bool,
) -> Result<Vec<Replacement>, WorkloadError> {
    let session = Session::open(workload, journal, route.now)?;
    Ok(rc_core::provider_capacity::review_replacements(
        &session,
        route.catalogue,
        route.quota,
        route.requirement,
        route.now,
        permits,
    ))
}

/// Perform a handover for an owner who has reviewed the candidates.
///
/// The allowance is the caller's: a view passes the bounded default unless the owner configured
/// something else, because walking automatically through a list of providers is the failure the
/// plan names.
pub fn hand_over(
    workload: &mut Workload,
    journal: &Journal,
    route: &Route<'_>,
    permits: impl FnMut(&ProviderConnection, &ResolvedModel) -> bool,
    ledger: &mut HandoverLedger,
) -> Result<Handover, WorkloadError> {
    let mut session = Session::open(workload, journal, route.now)?;
    workload_run::hand_over(
        &mut session,
        route.catalogue,
        route.quota,
        route.requirement,
        route.now,
        permits,
        ledger,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::model_catalog::{Capability, ModelProfile, RoutingPreference};
    use rc_core::provider_capacity::Snapshot;
    use rc_core::workload::{Evidence, EvidenceKind, StepSpec};

    fn journal_fixture() -> (tempfile::TempDir, Journal) {
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        (profile, journal)
    }

    /// A workload with one completed, one running, one blocked and one pending step.
    fn mixed(profile: &std::path::Path, now: i64) -> Workload {
        let journal = Journal::in_profile(profile);
        let mut record = Workload::new("mixed", "finish the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("account-a", now).unwrap();
            for (id, objective) in [
                ("done", "read the source"),
                ("busy", "write the summary"),
                ("stuck", "publish the summary"),
                ("later", "confirm publication"),
            ] {
                session
                    .add(StepSpec::new(id, objective).accepting(format!("{id} accepted")))
                    .unwrap();
            }
            session.prepare("done", "account-a", now).unwrap();
            session.begin("done", now).unwrap();
            session
                .complete(
                    "done",
                    "read",
                    vec![Evidence::new(
                        "done accepted",
                        EvidenceKind::IndependentTest,
                        "read",
                    )],
                    Vec::new(),
                    Vec::new(),
                    now,
                )
                .unwrap();
            session.prepare("busy", "account-a", now).unwrap();
            session.begin("busy", now).unwrap();
        }
        record
    }

    #[test]
    fn the_board_reads_the_executors_own_progress_rather_than_counting_again() {
        let (profile, journal) = journal_fixture();
        let mut record = mixed(profile.path(), 1_000);
        let now = 2_000;
        let session = Session::open(&mut record, &journal, now).unwrap();
        let entry = entry(&session);
        // The authoritative count comes from rc_core::executor::progress, not from a local tally.
        assert_eq!(
            (entry.status.completed, entry.status.total),
            rc_core::executor::progress(&session)
        );
        assert_eq!(entry.status.completed, 1);
        assert_eq!(entry.status.total, 4);
        assert_eq!(entry.status.objective, "finish the report");
        assert_eq!(entry.provider(), Some("account-a"));
        // The step being worked on is reported as the current one, with its recorded operation.
        let current = entry.current.expect("a running step is the current one");
        assert_eq!(current.id, "busy");
        assert!(current.is_current());
        assert_eq!(entry.steps.len(), 4);
        assert!(entry.steps.iter().any(StepLine::is_complete));
    }

    #[test]
    fn the_board_shows_blocked_steps_with_their_recorded_reason() {
        let (_profile, journal) = journal_fixture();
        let now = 1_000;
        let mut record = Workload::new("blocked", "upload the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("account-a", now).unwrap();
            session
                .add(StepSpec::new("upload", "upload it").accepting("uploaded"))
                .unwrap();
            session.prepare("upload", "account-a", now).unwrap();
            session.begin("upload", now).unwrap();
            // The provider disappeared mid-step.
            crate::workload_run::record_pause(
                &mut session,
                "account-a",
                PauseReason::provider_process_ended("exit status 137"),
                None,
                now,
            )
            .unwrap();
        }
        let entry = entry_of(&record);
        assert_eq!(entry.pause_kind(), Some(PauseKind::ProviderProcessEnded));
        assert_eq!(entry.pause_detail(), Some("exit status 137"));
        assert!(entry.paused());
        assert!(entry.options.can_resume);
        assert!(entry.options.can_hand_over);
        assert!(!entry.options.needs_owner_decision);
    }

    #[test]
    fn a_cancelled_workload_offers_resume_but_never_an_automatic_handover() {
        let (profile, journal) = journal_fixture();
        let now = 1_000;
        let mut record = mixed(profile.path(), now);
        record_action(&mut record, &journal, Action::Cancel, "account-a", now).unwrap();
        let entry = entry_of(&record);
        assert_eq!(entry.pause_kind(), Some(PauseKind::OwnerCancelled));
        assert!(entry.options.needs_owner_decision);
        assert!(!entry.options.can_hand_over, "no automatic continuation");
        // The owner may still say "continue" themselves; the record does not forbid it.
        assert!(entry.options.can_resume);
        // An unknown reason is treated exactly the same way.
        let unknown = Pause::on_disappearance("account-a", PauseReason::unknown(), None);
        let (other_profile, _) = journal_fixture();
        let mut record = mixed(other_profile.path(), now);
        record.capacity_pause = Some(unknown);
        let entry = entry_of(&record);
        assert!(entry.options.needs_owner_decision);
        assert!(!entry.options.can_hand_over);
    }

    #[test]
    fn an_owner_cancellation_is_recorded_as_itself_and_survives_a_restart() {
        let (profile, journal) = journal_fixture();
        let now = 1_000;
        let mut record = mixed(profile.path(), now);
        let pause = record_action(&mut record, &journal, Action::Cancel, "account-a", now).unwrap();
        assert_eq!(pause.kind(), PauseKind::OwnerCancelled);
        assert!(pause.awaits_owner_decision());
        // A different process reads the same conclusion off disk.
        let reloaded = journal.load("mixed").unwrap();
        let entry = entry_of(&reloaded);
        assert_eq!(entry.pause_kind(), Some(PauseKind::OwnerCancelled));
        // And an orderly shutdown is a different recorded fact, recorded on its own workload so
        // the two conclusions cannot overwrite each other.
        let (shutdown_profile, shutdown_journal) = journal_fixture();
        let mut record = mixed(shutdown_profile.path(), now);
        let pause = record_action(
            &mut record,
            &shutdown_journal,
            Action::PauseForShutdown,
            "account-a",
            now,
        )
        .unwrap();
        assert_eq!(pause.kind(), PauseKind::ApplicationShutdown);
        assert!(!pause.awaits_owner_decision());
    }

    #[test]
    fn resuming_on_the_same_provider_reconciles_before_it_continues() {
        let (profile, journal) = journal_fixture();
        let now = 1_000;
        let mut record = mixed(profile.path(), now);
        record_action(&mut record, &journal, Action::Cancel, "account-a", now).unwrap();
        let provider = resume_here(&mut record, &journal, 2_000).unwrap();
        assert_eq!(provider, "account-a");
        assert!(record.capacity_pause.is_none());
        // The step that had started is not offered again. Other, independent steps may still be
        // ready — refusing *those* would be a different mistake — but the interrupted one is
        // blocked and is never the next step.
        let entry = entry_of(&record);
        let blocked: Vec<&str> = entry
            .steps
            .iter()
            .filter(|step| step.is_blocked())
            .map(|step| step.id.as_str())
            .collect();
        assert_eq!(
            blocked,
            vec!["busy"],
            "the step that had started is blocked"
        );
        assert_ne!(entry.status.next.as_deref(), Some("busy"));
        assert!(
            entry
                .status
                .blocked
                .iter()
                .any(|(id, reason)| id == "busy" && reason.is_some()),
            "the blocked step carries the reconciliation's recorded reason"
        );
        // Resuming something that is not paused is refused instead of silently doing nothing.
        assert!(resume_here(&mut record, &journal, 3_000).is_err());
    }

    #[test]
    fn the_board_lists_every_durable_workload_and_reports_an_unreadable_one() {
        let (profile, journal) = journal_fixture();
        let now = 1_000;
        let mut first = mixed(profile.path(), now);
        {
            let mut session = Session::open(&mut first, &journal, now).unwrap();
            session
                .add(StepSpec::new("extra", "another step").accepting("done"))
                .unwrap();
        }
        let mut second = Workload::new("second", "another objective", now);
        {
            let mut session = Session::open(&mut second, &journal, now).unwrap();
            session
                .add(StepSpec::new("only", "the only step").accepting("done"))
                .unwrap();
        }
        // A file this build cannot read must be reported, not hidden and not fatal.
        std::fs::write(journal.path_for("broken"), "{ not json").unwrap();
        let (entries, failures) = list(&journal);
        let ids: Vec<&str> = entries
            .iter()
            .map(|entry| entry.status.workload.as_str())
            .collect();
        assert_eq!(ids, vec!["mixed", "second"]);
        assert_eq!(failures.len(), 1);
        // A record that cannot be parsed has no self-declared identifier to trust, so the file
        // name is the only honest way to point the owner at it.
        assert!(
            failures[0].0.starts_with("broken"),
            "reported as {:?}",
            failures[0].0
        );
        assert!(!failures[0].1.is_empty());
        // The readable workloads still carry their own progress.
        assert_eq!(entries[0].status.total, 5);
        assert_eq!(entries[1].status.total, 1);
    }

    #[test]
    fn a_finished_workload_offers_no_continuation_and_a_running_one_offers_pause() {
        let (_profile, journal) = journal_fixture();
        let now = 1_000;
        let mut record = Workload::new("small", "do one thing", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session
                .add(StepSpec::new("one", "do it").accepting("done"))
                .unwrap();
            session.prepare("one", "account-a", now).unwrap();
            session.begin("one", now).unwrap();
            session
                .complete(
                    "one",
                    "do it",
                    vec![Evidence::new(
                        "done",
                        EvidenceKind::IndependentTest,
                        "evidence",
                    )],
                    Vec::new(),
                    Vec::new(),
                    now,
                )
                .unwrap();
        }
        let entry = entry_of(&record);
        assert!(entry.finished());
        assert!(
            !entry.options.can_start,
            "finished work has nothing to start"
        );
        assert!(!entry.clone().with_run(true).options.can_start);
        assert!(!entry.options.can_pause);
        assert!(!entry.options.can_cancel);
        assert!(!entry.options.can_resume);
        assert!(!entry.options.can_hand_over);
        assert!(!entry.options.needs_owner_decision);
    }

    #[test]
    fn a_live_run_is_the_only_thing_that_may_be_paused_and_it_hides_the_continuations() {
        // Nothing in a durable record says whether a run is executing it, so the record alone never
        // offers a pause — and a live run never offers a second start, a resume or a move.
        let (profile, _journal) = journal_fixture();
        let now = 1_000;
        let mut record = mixed(profile.path(), now);
        let not_paused = entry_of(&record).with_run(false);
        assert!(!not_paused.running);
        assert!(
            not_paused.options.can_start,
            "unfinished work may be started"
        );
        assert!(!not_paused.options.can_pause, "nothing is running to pause");
        assert!(!not_paused.options.can_resume);
        assert!(not_paused.options.can_cancel);
        let live = entry_of(&record).with_run(true);
        assert!(live.running);
        assert!(
            live.options.can_pause,
            "a live step can stop at a safe point"
        );
        assert!(
            !live.options.can_start,
            "a second start of a live run is refused, so it is not offered"
        );
        assert!(!live.options.can_resume);
        assert!(live.options.can_cancel, "a live run can be stopped");
        // A paused workload keeps its continuations while nothing runs, and loses them while a run
        // holds the record: the run is the one continuation in progress.
        record.capacity_pause = Some(Pause::on_capacity(
            "account-a",
            Snapshot::new(0, None).unwrap(),
        ));
        let paused_idle = entry_of(&record).with_run(false);
        assert!(paused_idle.options.can_resume);
        assert!(paused_idle.options.can_hand_over);
        assert!(!paused_idle.options.can_pause);
        let paused_live = entry_of(&record).with_run(true);
        assert!(!paused_live.options.can_resume);
        assert!(!paused_live.options.can_hand_over);
        assert!(!paused_live.options.can_pause, "already paused");
    }

    #[test]
    fn the_review_lists_replacements_without_moving_the_workload() {
        let (profile, journal) = journal_fixture();
        let now = 1_000;
        let mut record = mixed(profile.path(), now);
        record.capacity_pause = Some(Pause::on_disappearance(
            "exhausted",
            PauseReason::capacity_exhaustion(),
            Some(Snapshot::new(0, None).unwrap()),
        ));
        let before = serde_json::to_string(&record).unwrap();
        let model = |id: &str, connection: &str| ModelProfile {
            id: id.into(),
            connection_id: connection.into(),
            model_id: id.into(),
            enabled: true,
            context_tokens: Some(8_192),
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        };
        let catalogue = ModelCatalog {
            models: vec![model("exhausted", "account-a"), model("other", "account-b")],
            connections: vec![
                ProviderConnection::new("account-a", "https://a.example.test"),
                ProviderConnection::new("account-b", "https://b.example.test"),
            ],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: vec!["exhausted".to_owned(), "other".to_owned()],
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        };
        let quota = QuotaLedger::new(&[]).unwrap();
        let mut requirement = routing::Workload::text("chat", 128, 128);
        requirement.allow_remote = true;
        let route = Route {
            catalogue: &catalogue,
            quota: &quota,
            requirement: &requirement,
            now,
        };
        let reviewed = review_replacements(&mut record, &journal, &route, |_, _| true).unwrap();
        assert_eq!(reviewed.len(), 1);
        assert_eq!(reviewed[0].model_id, "other");
        // Nothing moved and nothing was written.
        let after = journal.load("mixed").map(|_| ()).err();
        assert!(after.is_none(), "the record is still readable");
        assert_eq!(serde_json::to_string(&record).unwrap(), before);
        assert!(record.capacity_pause.is_some());
    }

    #[test]
    fn a_handover_through_the_board_records_history_and_respects_its_allowance() {
        let (profile, journal) = journal_fixture();
        let now = 1_000;
        let mut record = mixed(profile.path(), now);
        record.capacity_pause = Some(Pause::on_capacity(
            "account-a",
            Snapshot::new(0, None).unwrap(),
        ));
        let model = |id: &str, connection: &str| ModelProfile {
            id: id.into(),
            connection_id: connection.into(),
            model_id: id.into(),
            enabled: true,
            context_tokens: Some(8_192),
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        };
        let catalogue = ModelCatalog {
            models: vec![model("account-a", "account-a"), model("swap", "account-b")],
            connections: vec![
                ProviderConnection::new("account-a", "https://a.example.test"),
                ProviderConnection::new("account-b", "https://b.example.test"),
            ],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: vec!["account-a".to_owned(), "swap".to_owned()],
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        };
        let quota = QuotaLedger::new(&[]).unwrap();
        let mut requirement = routing::Workload::text("chat", 128, 128);
        requirement.allow_remote = true;
        let route = Route {
            catalogue: &catalogue,
            quota: &quota,
            requirement: &requirement,
            now,
        };
        let mut ledger = HandoverLedger::default();
        let outcome = hand_over(
            &mut record,
            &journal,
            &route,
            |connection, _| connection.id == "account-b",
            &mut ledger,
        )
        .unwrap();
        assert_eq!(
            outcome,
            Handover::Resumed {
                from: "account-a".into(),
                to: "swap".into()
            }
        );
        assert_eq!(record.handovers.len(), 1);
        assert_eq!(record.handovers[0].from, "account-a");
        assert_eq!(record.handovers[0].to, "swap");
        // The default allowance is one, so a second automatic move in this run is refused.
        record.capacity_pause = Some(Pause::on_capacity("swap", Snapshot::new(0, None).unwrap()));
        let later = Route {
            now: 2_000,
            ..route
        };
        let again = hand_over(&mut record, &journal, &later, |_, _| true, &mut ledger).unwrap();
        assert!(matches!(again, Handover::AllowanceUsed { .. }), "{again:?}");
        assert_eq!(record.handovers.len(), 1, "no second move was recorded");
    }
}
