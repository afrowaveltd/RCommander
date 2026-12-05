//! The application-facing half of the capacity handover (Phase 25.11.3, priority A2).
//!
//! `rc_core::provider_capacity::resume_on_route` decides *which* eligible binding could continue a
//! capacity-paused workload. This module is what an application calls around it, and it adds only
//! the things an application owns:
//!
//! * **One run's switching history.** [`HandoverLedger`] remembers every destination this run
//!   already tried, so an automatic handover cannot oscillate between two providers that are both
//!   unsuitable — the failure the plan names explicitly. A destination is tried at most once per
//!   run, whether it worked or not.
//! * **A bounded allowance.** A run may hand over only as many times as the caller allows, so a
//!   sequence of providers cannot be walked through automatically in one run.
//! * **One durable recorder for every interruption.** [`record_pause`] writes the verified reason a
//!   workload stopped — exhausted capacity, a provider that stopped answering, a dropped
//!   connection, a process that ended, an owner cancellation or an orderly shutdown — through the
//!   same journalled entry point, so all of them enter the same recovery path instead of one path
//!   per failure mode.
//! * **Understandable status.** [`status`] reports progress and the reason work stopped, and
//!   [`reason`] keeps a deliberate cancellation and an automatic suspension distinct: they are
//!   different events in the owner's day and must not be reported as one.
//!
//! Nothing here decides authority. The caller still supplies the destination-bound permission for
//! every exact candidate, through the same closure `resume_on_route` already takes, so a grant for
//! one endpoint can never authorize another.

use rc_core::executor::StopReason;
use rc_core::model_catalog::ModelCatalog;
use rc_core::provider_capacity::{Pause, PauseKind, PauseReason, Snapshot};
use rc_core::providers::{ProviderConnection, ResolvedModel};
use rc_core::quota::QuotaLedger;
use rc_core::routing;
use rc_core::workload::{HandoverRecord, Session, StepState, WorkloadError};
use std::collections::BTreeSet;

/// What one run's automatic switching is allowed to do.
///
/// The default is deliberately small: one automatic handover. A workload that has already moved
/// once is better paused for the owner than walked through a list of providers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoverLedger {
    allowance: u8,
    attempts: u8,
    tried: BTreeSet<String>,
}

impl Default for HandoverLedger {
    fn default() -> Self {
        Self::new(1)
    }
}

impl HandoverLedger {
    /// A ledger that permits `allowance` automatic handovers in this run.
    pub fn new(allowance: u8) -> Self {
        Self {
            allowance,
            attempts: 0,
            tried: BTreeSet::new(),
        }
    }

    /// A ledger rebuilt from a workload's durable handover history.
    ///
    /// The allowance belongs to the run, but a run outlives a process only when the *record* does.
    /// Seeding the in-memory ledger from the durable history is what stops a restart from handing
    /// the same workload a fresh list of providers: every destination the record says was tried is
    /// already in the ledger, and the attempts the record counts keep the bound where it was.
    pub fn from_history(history: &[HandoverRecord], allowance: u8) -> Self {
        let mut ledger = Self::new(allowance);
        for record in history {
            // Both ends of a move are tried destinations: returning to the provider the work was
            // moved *off* would oscillate, which is the failure this ledger exists to prevent.
            ledger.tried.insert(record.from.clone());
            ledger.tried.insert(record.to.clone());
            ledger.attempts = ledger.attempts.saturating_add(1);
        }
        ledger.attempts = ledger.attempts.min(ledger.allowance);
        ledger
    }

    /// How many handovers this run has performed.
    pub fn attempts(&self) -> u8 {
        self.attempts
    }

    /// The destinations this run already tried, whether or not they worked.
    pub fn tried(&self) -> impl Iterator<Item = &str> {
        self.tried.iter().map(String::as_str)
    }

    /// True when the run's allowance is used up.
    pub fn spent(&self) -> bool {
        self.attempts >= self.allowance
    }

    fn record(&mut self, connection: &str) {
        self.tried.insert(connection.to_string());
        self.attempts = self.attempts.saturating_add(1);
        // A handover that failed must also count as spent, so one bad decision is not repeated.
        if self.attempts >= self.allowance {
            self.attempts = self.allowance;
        }
    }
}

/// What happened to a paused workload when the application tried to continue it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Handover {
    /// Nothing was paused, so nothing was changed.
    NotPaused,
    /// The workload continues on an authorized replacement.
    Resumed { from: String, to: String },
    /// No destination both fitted and was authorized; the workload stays suspended and its
    /// confirmed progress is untouched.
    NoEligibleDestination { from: String, examined: usize },
    /// This run already used its automatic handovers; the owner must decide.
    AllowanceUsed { from: String, attempts: u8 },
    /// The recorded reason is not one this application may act on by itself.
    ///
    /// A cancellation and an unexplained pause land here, and nothing is examined, authorized or
    /// written: restarting work somebody stopped, or work nobody can explain, is the failure this
    /// variant exists to prevent.
    OwnerMustDecide { from: String, kind: PauseKind },
}

impl Handover {
    /// True when work continues without the owner having to decide anything.
    pub fn resumed(&self) -> bool {
        matches!(self, Handover::Resumed { .. })
    }

    /// Why the workload is still paused, when it is.
    pub fn suspension_reason(&self) -> Option<&str> {
        match self {
            Handover::NoEligibleDestination { .. } => {
                Some("no eligible destination was authorized for this workload")
            }
            Handover::AllowanceUsed { .. } => {
                Some("this run already used its automatic provider handovers")
            }
            Handover::OwnerMustDecide { .. } => {
                Some("the owner must decide before this workload continues")
            }
            Handover::NotPaused | Handover::Resumed { .. } => None,
        }
    }

    /// Localisation key for the stored pause reason, when the refusal came from one.
    pub fn pause_label_key(&self) -> Option<&'static str> {
        match self {
            Handover::OwnerMustDecide { kind, .. } => Some(kind.label_key()),
            _ => None,
        }
    }
}

/// Durably record why a workload stopped, through the one journalled entry point.
///
/// Every interruption is recorded here, whatever caused it, which is what makes "the provider
/// disappeared" and "the provider reported it was out of capacity" enter the *same* recovery path
/// rather than two paths that drift apart. `snapshot` is the provider's own reading when it made
/// one, and `None` when it did not: a process that died reported nothing, and a fabricated zero
/// would make a crash look like an exhausted quota.
///
/// The provider label and the observation are both refused when they are credential-shaped; a
/// pause is a record, not a place to leak a secret.
pub fn record_pause(
    session: &mut Session<'_>,
    provider: &str,
    reason: PauseReason,
    snapshot: Option<Snapshot>,
    now: i64,
) -> Result<Pause, WorkloadError> {
    let pause = Pause::on_disappearance(provider, reason, snapshot);
    session.checkpoint_pause(pause.clone(), now)?;
    Ok(pause)
}

/// Continue a capacity-paused workload on an eligible binding, or leave it suspended.
///
/// `permits` must answer for the **exact** connection and model it is given: local weights already
/// verified, or fresh disclosure approval for that destination. The ledger then removes every
/// destination this run already tried, so the same unsuitable provider cannot be chosen twice.
pub fn hand_over(
    session: &mut Session<'_>,
    catalogue: &ModelCatalog,
    quota: &QuotaLedger,
    requirement: &routing::Workload,
    now: i64,
    mut permits: impl FnMut(&ProviderConnection, &ResolvedModel) -> bool,
    ledger: &mut HandoverLedger,
) -> Result<Handover, WorkloadError> {
    let Some(pause) = session.workload().capacity_pause.clone() else {
        return Ok(Handover::NotPaused);
    };
    // A pause this application is not entitled to act on is refused *before* anything is
    // examined, so a cancellation cannot be turned into a provider switch by a later handover.
    if pause.awaits_owner_decision() {
        return Ok(Handover::OwnerMustDecide {
            from: pause.provider.clone(),
            kind: pause.kind(),
        });
    }
    if ledger.spent() {
        return Ok(Handover::AllowanceUsed {
            from: pause.provider,
            attempts: ledger.attempts(),
        });
    }
    let tried: BTreeSet<String> = ledger.tried.iter().cloned().collect();
    let mut examined = 0usize;
    let chosen = rc_core::provider_capacity::resume_on_route(
        session,
        catalogue,
        quota,
        requirement,
        now,
        |connection, model| {
            examined = examined.saturating_add(1);
            !tried.contains(&connection.id) && permits(connection, model)
        },
    )?;
    Ok(match chosen {
        Some(binding) => {
            ledger.record(&binding.connection_id);
            Handover::Resumed {
                from: pause.provider,
                to: binding.model_id,
            }
        }
        None => Handover::NoEligibleDestination {
            from: pause.provider,
            examined,
        },
    })
}

/// Why a run stopped, in terms an application can present without inventing anything.
///
/// A cancellation and a suspension are separate variants on purpose: the owner stopped one, and
/// the application stopped the other. Within a suspension the recorded [`PauseKind`] says whether
/// the provider ran out of capacity, stopped answering, was interrupted on the network or ended
/// its process — and those are not the same news for the owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Every step finished.
    Finished,
    /// The owner cancelled this run.
    Cancelled,
    /// The workload is durably paused, with the reason that was actually observed.
    Suspended { provider: String, kind: PauseKind },
    /// A person must decide about a step.
    AwaitingHuman { step: String },
    /// A step needed a capability no tool provides.
    MissingCapability { step: String, capability: String },
    /// A step could not be started, with the reason the executor recorded.
    Refused { step: String, reason: String },
    /// A step's effect could not be established.
    UnknownEffect { step: String, reason: String },
    /// The effect happened but no checkpoint could record it.
    Uncertain { step: String, reason: String },
    /// Nothing is ready and nothing is completed: the workload is stuck.
    Deadlocked,
    /// The caller's step bound was reached; the run may simply continue.
    StepLimit(u32),
    /// A checkpoint could not be written.
    Journal(String),
    /// The run could not take ownership of the workload.
    ///
    /// The record is unreadable, or another writer holds it. Nothing was changed and nothing was
    /// written, so this is reported as what it is rather than as a journal failure that sounds like
    /// the application damaged something.
    NotOwned(String),
}

impl Reason {
    /// True when the workload is durably paused rather than finished or refused.
    pub fn is_suspension(&self) -> bool {
        matches!(self, Reason::Suspended { .. })
    }

    /// True when the application, not the owner, paused the work for capacity.
    ///
    /// A provider that died is a suspension but not a capacity reading, and saying otherwise
    /// would tell the owner their quota ran out when the process simply stopped.
    pub fn is_capacity_suspension(&self) -> bool {
        matches!(
            self,
            Reason::Suspended {
                kind: PauseKind::CapacityExhaustion,
                ..
            }
        )
    }

    /// True when the run may continue by asking once more.
    pub fn resumable(&self) -> bool {
        match self {
            Reason::StepLimit(_) | Reason::AwaitingHuman { .. } => true,
            Reason::Suspended { kind, .. } => kind.continues_without_owner_decision(),
            _ => false,
        }
    }
}

/// Translate the executor's stop reason without losing the distinction between them.
pub fn reason(stop: &StopReason) -> Reason {
    match stop {
        StopReason::Finished => Reason::Finished,
        StopReason::Cancelled => Reason::Cancelled,
        StopReason::ProviderCapacity(pause) => Reason::Suspended {
            provider: pause.provider.clone(),
            kind: pause.kind(),
        },
        StopReason::AwaitingHuman { step } => Reason::AwaitingHuman { step: step.clone() },
        StopReason::MissingCapability(missing) => Reason::MissingCapability {
            step: missing.step.clone(),
            capability: missing.capability.clone(),
        },
        StopReason::Refused { step, reason } => Reason::Refused {
            step: step.clone(),
            reason: reason.clone(),
        },
        StopReason::UnknownEffect { step, reason } => Reason::UnknownEffect {
            step: step.clone(),
            reason: reason.clone(),
        },
        StopReason::Uncertain { step, reason } => Reason::Uncertain {
            step: step.clone(),
            reason: reason.clone(),
        },
        StopReason::Deadlocked => Reason::Deadlocked,
        StopReason::StepLimit(limit) => Reason::StepLimit(*limit),
        StopReason::Journal(reason) => Reason::Journal(reason.clone()),
    }
}

/// Understandable progress for a status surface, read from the durable record only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub workload: String,
    pub objective: String,
    /// Steps whose completion is recorded.
    pub completed: usize,
    /// Steps in the workload.
    pub total: usize,
    /// The provider label the workload was last prepared under.
    pub provider: Option<String>,
    /// Why work is paused, when it is.
    pub pause: Option<Pause>,
    /// The step the record says is ready next.
    pub next: Option<String>,
    /// Steps that cannot proceed, with the recorded reason where there is one.
    pub blocked: Vec<(String, Option<String>)>,
}

impl Status {
    /// True when a durable pause is why nothing is running.
    pub fn suspended_for_capacity(&self) -> bool {
        self.pause.is_some()
    }

    /// The verified kind of pause, when the workload is paused.
    pub fn pause_kind(&self) -> Option<PauseKind> {
        self.pause.as_ref().map(Pause::kind)
    }

    /// The provider's observation behind the pause, when it recorded one.
    pub fn pause_detail(&self) -> Option<&str> {
        self.pause
            .as_ref()
            .and_then(|pause| pause.reason.detail.as_deref())
    }

    /// True when only a person may continue this workload.
    pub fn awaits_owner_decision(&self) -> bool {
        self.pause
            .as_ref()
            .is_some_and(Pause::awaits_owner_decision)
    }

    /// True when the record holds no unfinished step.
    pub fn finished(&self) -> bool {
        self.completed == self.total && self.total > 0
    }
}

/// Read the status of one workload from its durable record.
///
/// The counts come from the executor's own progress function rather than a second tally, so a
/// status surface and the executor cannot disagree about what "three of five done" means.
pub fn status(session: &Session<'_>) -> Status {
    let workload = session.workload();
    let (completed, total) = rc_core::executor::progress(session);
    let blocked = workload
        .steps
        .iter()
        .filter(|step| step.state == StepState::Blocked)
        .map(|step| (step.spec.id.clone(), step.errors.last().cloned()))
        .collect();
    Status {
        workload: workload.id.clone(),
        objective: workload.objective.clone(),
        completed,
        total,
        provider: workload.provider.clone(),
        pause: workload.capacity_pause.clone(),
        next: workload.next_ready().map(|spec| spec.id.clone()),
        blocked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::model_catalog::{Capability, ModelProfile, RoutingPreference};
    use rc_core::provider_capacity::Snapshot;
    use rc_core::workload::{Journal, Workload};

    fn catalogue() -> ModelCatalog {
        let model = |id: &str, connection: &str, enabled: bool| ModelProfile {
            id: id.into(),
            connection_id: connection.into(),
            model_id: id.into(),
            enabled,
            context_tokens: Some(8_192),
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        };
        ModelCatalog {
            models: vec![
                model("exhausted", "account-a", true),
                model("same-account", "account-a", true),
                model("replacement", "account-b", true),
                model("refusing", "account-c", true),
            ],
            connections: vec![
                ProviderConnection::new("account-a", "https://a.example.test"),
                ProviderConnection::new("account-b", "https://b.example.test"),
                ProviderConnection::new("account-c", "https://c.example.test"),
            ],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: ["exhausted", "same-account", "replacement", "refusing"]
                    .map(str::to_owned)
                    .to_vec(),
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        }
    }

    /// A workload paused because `exhausted` reported no remaining capacity.
    ///
    /// In production the executor records this pause at its own safe point; the fixture writes the
    /// same durable field directly so the test does not have to run a whole workload first.
    fn paused(profile: &tempfile::TempDir) -> Workload {
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("handover", "finish the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("exhausted", now).unwrap();
        }
        record.capacity_pause = Some(Pause::on_capacity(
            "exhausted",
            Snapshot::new(0, Some(9_000)).unwrap(),
        ));
        record
    }

    fn requirement() -> routing::Workload {
        let mut requirement = routing::Workload::text("chat", 128, 128);
        requirement.allow_remote = true;
        requirement
    }

    #[test]
    fn a_workload_that_is_not_paused_is_left_alone() {
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("running", "do the work", now);
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        let quota = QuotaLedger::new(&[]).unwrap();
        let mut ledger = HandoverLedger::default();
        let outcome = hand_over(
            &mut session,
            &catalogue(),
            &quota,
            &requirement(),
            now,
            |_, _| true,
            &mut ledger,
        )
        .unwrap();
        assert_eq!(outcome, Handover::NotPaused);
        assert_eq!(ledger.attempts(), 0);
    }

    #[test]
    fn a_permitted_destination_continues_the_work_and_is_remembered() {
        let profile = tempfile::tempdir().unwrap();
        let mut record = paused(&profile);
        let journal = Journal::in_profile(profile.path());
        let now = 2_000;
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        let quota = QuotaLedger::new(&[]).unwrap();
        let mut ledger = HandoverLedger::default();
        let outcome = hand_over(
            &mut session,
            &catalogue(),
            &quota,
            &requirement(),
            now,
            // Only the second account is authorized for this destination.
            |connection, _| connection.id == "account-b",
            &mut ledger,
        )
        .unwrap();
        assert_eq!(
            outcome,
            Handover::Resumed {
                from: "exhausted".into(),
                to: "replacement".into()
            }
        );
        assert!(outcome.resumed());
        assert_eq!(ledger.attempts(), 1);
        assert_eq!(ledger.tried().collect::<Vec<_>>(), vec!["account-b"]);
        // The journal really moved: the pause is gone and the provider is the replacement.
        assert!(session.workload().capacity_pause.is_none());
        assert_eq!(session.workload().provider.as_deref(), Some("replacement"));
        // The move is in the durable history, with the reason it happened, so a status view can
        // answer "why does my work keep moving" after a restart.
        let history = &session.workload().handovers;
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].from, "exhausted");
        assert_eq!(history[0].to, "replacement");
        assert_eq!(history[0].reason, PauseKind::CapacityExhaustion);
        assert_eq!(history[0].at, now);
    }

    #[test]
    fn an_unauthorized_destination_leaves_the_confirmed_progress_alone() {
        let profile = tempfile::tempdir().unwrap();
        let mut record = paused(&profile);
        let journal = Journal::in_profile(profile.path());
        let now = 2_000;
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        let quota = QuotaLedger::new(&[]).unwrap();
        let mut ledger = HandoverLedger::default();
        let outcome = hand_over(
            &mut session,
            &catalogue(),
            &quota,
            &requirement(),
            now,
            // Nothing is authorized: the exhausted account is not, and the others were never agreed.
            |connection, _| connection.id == "account-a",
            &mut ledger,
        )
        .unwrap();
        assert!(outcome.suspension_reason().is_some());
        let Handover::NoEligibleDestination { from, examined } = outcome else {
            panic!("an unauthorized destination must not continue the work");
        };
        assert_eq!(from, "exhausted");
        // The other two accounts were examined, and neither was accepted. The exhausted account is
        // not examined at all: a destination that already failed is not a candidate.
        assert_eq!(examined, 2, "each alternative destination is examined once");
        assert_eq!(ledger.attempts(), 0);
        // The pause and the provider are untouched, so the owner can still decide.
        assert!(session.workload().capacity_pause.is_some());
        assert_eq!(session.workload().provider.as_deref(), Some("exhausted"));
    }

    #[test]
    fn the_same_run_never_switches_back_to_a_provider_it_already_tried() {
        let profile = tempfile::tempdir().unwrap();
        let mut record = paused(&profile);
        let journal = Journal::in_profile(profile.path());
        let quota = QuotaLedger::new(&[]).unwrap();
        let mut ledger = HandoverLedger::new(4);
        {
            let now = 2_000;
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            let first = hand_over(
                &mut session,
                &catalogue(),
                &quota,
                &requirement(),
                now,
                |connection, _| connection.id == "account-b",
                &mut ledger,
            )
            .unwrap();
            assert!(first.resumed());
        }
        // The replacement then runs out of capacity too, which the executor would record at its
        // next safe point; the fixture records the same durable state directly.
        record.capacity_pause = Some(Pause::on_capacity(
            "replacement",
            Snapshot::new(500, None).unwrap(),
        ));
        let now = 3_000;
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        // Even though account-b would be permitted again, it was already tried in this run.
        let second = hand_over(
            &mut session,
            &catalogue(),
            &quota,
            &requirement(),
            now,
            |connection, _| connection.id == "account-b",
            &mut ledger,
        )
        .unwrap();
        assert!(
            matches!(second, Handover::NoEligibleDestination { .. }),
            "{second:?}"
        );
        // A different, newly authorized destination is still allowed.
        let third = hand_over(
            &mut session,
            &catalogue(),
            &quota,
            &requirement(),
            now,
            |connection, _| connection.id == "account-c",
            &mut ledger,
        )
        .unwrap();
        assert_eq!(
            third,
            Handover::Resumed {
                from: "replacement".into(),
                to: "refusing".into()
            }
        );
        assert_eq!(ledger.attempts(), 2);
    }

    #[test]
    fn the_run_stops_switching_once_its_allowance_is_used() {
        let profile = tempfile::tempdir().unwrap();
        let mut record = paused(&profile);
        let journal = Journal::in_profile(profile.path());
        let now = 2_000;
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        let quota = QuotaLedger::new(&[]).unwrap();
        let mut ledger = HandoverLedger::default();
        ledger.record("account-b");
        let outcome = hand_over(
            &mut session,
            &catalogue(),
            &quota,
            &requirement(),
            now,
            |_, _| true,
            &mut ledger,
        )
        .unwrap();
        assert_eq!(
            outcome,
            Handover::AllowanceUsed {
                from: "exhausted".into(),
                attempts: 1
            }
        );
        assert!(outcome.suspension_reason().is_some());
        // The pause stands: an allowance that is spent does not silently resume anything.
        assert!(session.workload().capacity_pause.is_some());
    }

    #[test]
    fn a_cancellation_and_a_capacity_suspension_are_never_reported_as_the_same_event() {
        let cancelled = reason(&StopReason::Cancelled);
        let suspended = reason(&StopReason::ProviderCapacity(Pause::on_capacity(
            "account-a",
            Snapshot::new(0, None).unwrap(),
        )));
        assert_eq!(cancelled, Reason::Cancelled);
        assert_eq!(
            suspended,
            Reason::Suspended {
                provider: "account-a".into(),
                kind: PauseKind::CapacityExhaustion,
            }
        );
        assert_ne!(cancelled, suspended);
        assert!(!cancelled.is_capacity_suspension());
        assert!(suspended.is_capacity_suspension());
        assert!(!cancelled.resumable());
        assert!(suspended.resumable());
    }

    #[test]
    fn every_executor_stop_reason_keeps_its_own_meaning() {
        assert_eq!(reason(&StopReason::Finished), Reason::Finished);
        assert_eq!(reason(&StopReason::Deadlocked), Reason::Deadlocked);
        assert_eq!(
            reason(&StopReason::AwaitingHuman {
                step: "write".into()
            }),
            Reason::AwaitingHuman {
                step: "write".into()
            }
        );
        assert_eq!(
            reason(&StopReason::Refused {
                step: "write".into(),
                reason: "executor.not_authorized".into()
            }),
            Reason::Refused {
                step: "write".into(),
                reason: "executor.not_authorized".into()
            }
        );
        assert_eq!(reason(&StopReason::StepLimit(4)), Reason::StepLimit(4));
        assert_eq!(
            reason(&StopReason::Journal("disk".into())),
            Reason::Journal("disk".into())
        );
    }

    #[test]
    fn the_status_reports_progress_and_says_who_paused_the_work() {
        let profile = tempfile::tempdir().unwrap();
        let mut record = paused(&profile);
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        session
            .add(rc_core::workload::StepSpec::new("write", "write it").accepting("written"))
            .unwrap();
        let status = status(&session);
        assert_eq!(status.workload, "handover");
        assert_eq!(status.objective, "finish the report");
        assert_eq!(status.total, 1);
        assert_eq!(status.completed, 0);
        assert_eq!(status.provider.as_deref(), Some("exhausted"));
        assert!(status.suspended_for_capacity());
        assert!(!status.finished());
        assert_eq!(status.next.as_deref(), Some("write"));
        assert!(status.blocked.is_empty());
    }

    /// A workload on `account-a` whose provider disappeared for `reason`.
    ///
    /// The pause is written through the same durable entry point the application uses, so these
    /// tests exercise the real recording path rather than a field assignment.
    fn disappeared(profile: &tempfile::TempDir, reason: PauseReason) -> Workload {
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("interrupted", "finish the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("exhausted", now).unwrap();
            record_pause(&mut session, "exhausted", reason, None, now).unwrap();
        }
        record
    }

    #[test]
    fn a_provider_that_stopped_answering_enters_the_same_recovery_as_a_capacity_pause() {
        // The plan requires immediate disappearance to reuse the planned-handover path. Two
        // different reasons, one recovery mechanism: this test proves the second one is not a
        // separate code path with its own bugs.
        for reason in [
            PauseReason::capacity_exhaustion(),
            PauseReason::provider_unavailable("connection refused"),
            PauseReason::network_interruption("reset by peer"),
            PauseReason::provider_process_ended("exit status 137"),
            PauseReason::application_shutdown(),
        ] {
            let profile = tempfile::tempdir().unwrap();
            let mut record = disappeared(&profile, reason.clone());
            let journal = Journal::in_profile(profile.path());
            let now = 2_000;
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            let quota = QuotaLedger::new(&[]).unwrap();
            let mut ledger = HandoverLedger::default();
            let outcome = hand_over(
                &mut session,
                &catalogue(),
                &quota,
                &requirement(),
                now,
                |connection, _| connection.id == "account-b",
                &mut ledger,
            )
            .unwrap();
            assert_eq!(
                outcome,
                Handover::Resumed {
                    from: "exhausted".into(),
                    to: "replacement".into()
                },
                "{reason:?} must hand over like a capacity pause"
            );
            assert!(session.workload().capacity_pause.is_none());
        }
    }

    #[test]
    fn a_disappearance_is_recorded_without_inventing_a_capacity_reading() {
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("vanished", "finish the report", now);
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        record_pause(
            &mut session,
            "exhausted",
            PauseReason::provider_process_ended("exit status 137"),
            None,
            now,
        )
        .unwrap();
        let pause = session.workload().capacity_pause.clone().expect("recorded");
        assert_eq!(pause.kind(), PauseKind::ProviderProcessEnded);
        assert!(
            pause.snapshot.is_none(),
            "a provider that died reported nothing, so there is no percentage to show"
        );
        let status = status(&session);
        assert!(status.suspended_for_capacity());
        assert_eq!(status.pause_kind(), Some(PauseKind::ProviderProcessEnded));
        assert!(!status.awaits_owner_decision());
    }

    #[test]
    fn an_owner_cancellation_is_never_continued_automatically() {
        // Cancelling and running out of capacity are different events, and an automatic
        // handover must never restart work the owner stopped.
        for reason in [
            PauseReason::owner_cancelled(),
            PauseReason::unknown(),
            PauseReason::other_verified("operator pulled the plug"),
        ] {
            let profile = tempfile::tempdir().unwrap();
            let mut record = disappeared(&profile, reason.clone());
            let journal = Journal::in_profile(profile.path());
            let now = 2_000;
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            let quota = QuotaLedger::new(&[]).unwrap();
            let mut ledger = HandoverLedger::default();
            let outcome = hand_over(
                &mut session,
                &catalogue(),
                &quota,
                &requirement(),
                now,
                // Everything is authorized: the refusal must come from the reason, not from a
                // missing permission.
                |_, _| true,
                &mut ledger,
            )
            .unwrap();
            let Handover::OwnerMustDecide { from, kind } = outcome else {
                panic!("{reason:?} must not resume on its own, got another outcome");
            };
            assert_eq!(from, "exhausted");
            assert_eq!(kind, reason.kind());
            assert_eq!(ledger.attempts(), 0, "nothing was tried");
            // The pause and the confirmed progress are untouched.
            assert!(session.workload().capacity_pause.is_some());
            assert_eq!(session.workload().provider.as_deref(), Some("exhausted"));
        }
    }

    #[test]
    fn a_restarted_application_finds_the_same_pause_and_can_hand_over() {
        // "Verify recovery after application termination and restart": nothing may be needed
        // from the dead process's memory.
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("restart", "finish the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("exhausted", now).unwrap();
            session
                .add(rc_core::workload::StepSpec::new("write", "write it").accepting("written"))
                .unwrap();
            record_pause(
                &mut session,
                "exhausted",
                PauseReason::network_interruption("reset by peer"),
                None,
                now,
            )
            .unwrap();
        }
        // The process is gone: everything below reads the journal from disk.
        let mut reloaded = journal.load("restart").expect("the record is on disk");
        let later = 5_000;
        let mut session = Session::open(&mut reloaded, &journal, later).unwrap();
        let status = status(&session);
        assert_eq!(status.pause_kind(), Some(PauseKind::NetworkInterruption));
        assert_eq!(status.total, 1);
        assert_eq!(status.completed, 0);
        assert_eq!(status.next.as_deref(), Some("write"));
        // The same pause is enough for the replacement path to run in the new process.
        let quota = QuotaLedger::new(&[]).unwrap();
        let mut ledger = HandoverLedger::default();
        let outcome = hand_over(
            &mut session,
            &catalogue(),
            &quota,
            &requirement(),
            later,
            |connection, _| connection.id == "account-b",
            &mut ledger,
        )
        .unwrap();
        assert!(outcome.resumed(), "{outcome:?}");
    }

    #[test]
    fn a_step_that_had_already_started_is_not_replayed_after_a_disappearance() {
        // An externally consequential operation whose outcome is unknown must never be repeated
        // automatically; the existing reconciliation protocol turns it into a step a human must
        // resolve, and the handover must not quietly undo that.
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("mid-effect", "upload the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("exhausted", now).unwrap();
            session
                .add(rc_core::workload::StepSpec::new("upload", "upload it").accepting("uploaded"))
                .unwrap();
            session.prepare("upload", "exhausted", now).unwrap();
            session.begin("upload", now).unwrap();
            record_pause(
                &mut session,
                "exhausted",
                PauseReason::provider_process_ended("exit status 137"),
                None,
                now,
            )
            .unwrap();
        }
        let later = 2_000;
        let mut session = Session::open(&mut record, &journal, later).unwrap();
        let quota = QuotaLedger::new(&[]).unwrap();
        let mut ledger = HandoverLedger::default();
        let outcome = hand_over(
            &mut session,
            &catalogue(),
            &quota,
            &requirement(),
            later,
            |connection, _| connection.id == "account-b",
            &mut ledger,
        )
        .unwrap();
        assert!(outcome.resumed(), "{outcome:?}");
        // The step did not become pending again: it is blocked, with its recorded reason, and
        // nothing is ready to run.
        let status = status(&session);
        assert_eq!(status.completed, 0);
        assert_eq!(status.next, None, "an unknown effect must not be replayed");
        assert_eq!(status.blocked.len(), 1);
        assert_eq!(status.blocked[0].0, "upload");
        assert!(
            session
                .workload()
                .step("upload")
                .is_some_and(|step| step.state == StepState::Blocked),
            "the interrupted step stays blocked until a human resolves it"
        );
    }

    #[test]
    fn a_step_that_never_started_is_offered_again_after_a_disappearance() {
        // The other half of the rule: a step that certainly did not run is safe to prepare
        // again, so a disappearance costs no confirmed work.
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("not-started", "finish the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("exhausted", now).unwrap();
            session
                .add(rc_core::workload::StepSpec::new("write", "write it").accepting("written"))
                .unwrap();
            session.prepare("write", "exhausted", now).unwrap();
            record_pause(
                &mut session,
                "exhausted",
                PauseReason::provider_unavailable("connection refused"),
                None,
                now,
            )
            .unwrap();
        }
        let later = 2_000;
        let mut session = Session::open(&mut record, &journal, later).unwrap();
        let quota = QuotaLedger::new(&[]).unwrap();
        let mut ledger = HandoverLedger::default();
        hand_over(
            &mut session,
            &catalogue(),
            &quota,
            &requirement(),
            later,
            |connection, _| connection.id == "account-b",
            &mut ledger,
        )
        .unwrap();
        let status = status(&session);
        assert!(status.blocked.is_empty());
        assert_eq!(status.next.as_deref(), Some("write"));
    }

    #[test]
    fn a_pause_reason_may_not_carry_a_credential() {
        // The reason is evidence, not a place for a token, and the journal is not a secret store.
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("leak", "finish the report", now);
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        let attempt = record_pause(
            &mut session,
            "exhausted",
            PauseReason::other_verified(
                "authorization: Bearer sk-abcdef0123456789abcdef0123456789",
            ),
            None,
            now,
        );
        assert!(
            attempt.is_err(),
            "a credential-shaped observation is refused"
        );
        assert!(session.workload().capacity_pause.is_none());
        // A provider label is checked by the same rule that already owned it.
        let blank = record_pause(
            &mut session,
            "  ",
            PauseReason::provider_unavailable("gone"),
            None,
            now,
        );
        assert!(blank.is_err());
    }

    #[test]
    fn every_handover_is_kept_in_the_durable_history_with_its_own_reason() {
        // "Previous handovers" is a status field the owner reads, so it must survive a restart and
        // must say what caused each move rather than only that a move happened.
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("history", "finish the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("exhausted", now).unwrap();
            record_pause(
                &mut session,
                "exhausted",
                PauseReason::capacity_exhaustion(),
                None,
                now,
            )
            .unwrap();
            let mut ledger = HandoverLedger::new(2);
            let first = hand_over(
                &mut session,
                &catalogue(),
                &QuotaLedger::new(&[]).unwrap(),
                &requirement(),
                now,
                |connection, _| connection.id == "account-b",
                &mut ledger,
            )
            .unwrap();
            assert!(first.resumed(), "{first:?}");
            record_pause(
                &mut session,
                "replacement",
                PauseReason::network_interruption("reset by peer"),
                None,
                now + 10,
            )
            .unwrap();
            let second = hand_over(
                &mut session,
                &catalogue(),
                &QuotaLedger::new(&[]).unwrap(),
                &requirement(),
                now + 10,
                |connection, _| connection.id == "account-c",
                &mut ledger,
            )
            .unwrap();
            assert!(second.resumed(), "{second:?}");
        }
        // Read back from disk, as a restarted application would.
        let mut reloaded = journal.load("history").unwrap();
        let session = Session::open(&mut reloaded, &journal, now + 20).unwrap();
        let history = &session.workload().handovers;
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].from, "exhausted");
        assert_eq!(history[0].to, "replacement");
        assert_eq!(history[0].reason, PauseKind::CapacityExhaustion);
        assert_eq!(history[1].from, "replacement");
        assert_eq!(history[1].to, "refusing");
        assert_eq!(history[1].reason, PauseKind::NetworkInterruption);
        assert_eq!(history[1].at, now + 10);
    }

    #[test]
    fn a_restarted_application_cannot_walk_a_workload_through_a_fresh_list_of_providers() {
        // The allowance belongs to the run. A run that outlives a process only keeps it if the
        // durable record does, so a ledger rebuilt from the history must already be spent and must
        // still know every destination that was tried.
        let record = |from: &str, to: &str| HandoverRecord {
            from: from.into(),
            to: to.into(),
            reason: PauseKind::CapacityExhaustion,
            at: 1_000,
        };
        let fresh = HandoverLedger::from_history(&[], 1);
        assert_eq!(fresh.attempts(), 0);
        assert!(!fresh.spent());
        // One move already recorded: the default allowance of one is used up.
        let spent = HandoverLedger::from_history(&[record("exhausted", "replacement")], 1);
        assert_eq!(spent.attempts(), 1);
        assert!(spent.spent());
        let tried: Vec<&str> = spent.tried().collect();
        assert_eq!(tried, vec!["exhausted", "replacement"]);
        // A larger configured allowance is honoured, and the history is counted rather than
        // restarted: two moves in the record are two of the three permitted.
        let forgiving = HandoverLedger::from_history(&[record("a", "b"), record("b", "c")], 3);
        assert_eq!(forgiving.attempts(), 2);
        assert!(!forgiving.spent());
        // More history than the allowance cannot make the ledger claim more attempts than it may
        // perform, so "attempts" never exceeds "allowance".
        let clamped = HandoverLedger::from_history(&[record("a", "b"), record("b", "c")], 1);
        assert_eq!(clamped.attempts(), 1);
        assert!(clamped.spent());
    }

    #[test]
    fn a_restart_with_history_already_recorded_cannot_move_the_work_again() {
        // The same rule end to end: the record says the workload already moved once, so a new
        // process with the default allowance refuses a second automatic move even though every
        // candidate is authorized.
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let mut record = paused(&profile);
        record.handovers.push(HandoverRecord {
            from: "exhausted".into(),
            to: "replacement".into(),
            reason: PauseKind::CapacityExhaustion,
            at: 1_000,
        });
        // The workload is paused on the provider it moved to, as a restart would find it.
        record.capacity_pause = Some(Pause::on_capacity(
            "replacement",
            Snapshot::new(0, None).unwrap(),
        ));
        let now = 2_000;
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        let quota = QuotaLedger::new(&[]).unwrap();
        let mut ledger = HandoverLedger::from_history(&session.workload().handovers, 1);
        let outcome = hand_over(
            &mut session,
            &catalogue(),
            &quota,
            &requirement(),
            now,
            |_, _| true,
            &mut ledger,
        )
        .unwrap();
        assert!(
            matches!(outcome, Handover::AllowanceUsed { .. }),
            "a restart must not defeat the switching limit: {outcome:?}"
        );
    }

    #[test]
    fn a_handover_that_leaves_a_credential_in_the_history_is_refused() {
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("leaky", "finish the report", now);
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        session.resume_with("exhausted", now).unwrap();
        record_pause(
            &mut session,
            "exhausted",
            PauseReason::capacity_exhaustion(),
            None,
            now,
        )
        .unwrap();
        assert!(
            session
                .hand_over_to(
                    "authorization: Bearer sk-abcdef0123456789abcdef0123456789",
                    PauseKind::CapacityExhaustion,
                    now
                )
                .is_err()
        );
        assert!(session.workload().handovers.is_empty());
        // A workload that is not paused has nothing to hand over from and says so.
        session.resume_with("exhausted", now).unwrap();
        assert!(
            session
                .hand_over_to("account-b", PauseKind::CapacityExhaustion, now)
                .is_ok(),
            "an assigned workload may be re-pointed, but only with a reason to record"
        );
    }
}
