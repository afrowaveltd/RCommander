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
//! * **Understandable status.** [`status`] reports progress and the reason work stopped, and
//!   [`reason`] keeps a deliberate cancellation and an automatic capacity suspension distinct:
//!   they are different events in the owner's day and must not be reported as one.
//!
//! Nothing here decides authority. The caller still supplies the destination-bound permission for
//! every exact candidate, through the same closure `resume_on_route` already takes, so a grant for
//! one endpoint can never authorize another.

use rc_core::executor::StopReason;
use rc_core::model_catalog::ModelCatalog;
use rc_core::provider_capacity::Pause;
use rc_core::providers::{ProviderConnection, ResolvedModel};
use rc_core::quota::QuotaLedger;
use rc_core::routing;
use rc_core::workload::{Session, StepState, WorkloadError};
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

/// What happened to a capacity-paused workload when the application tried to continue it.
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
            Handover::NotPaused | Handover::Resumed { .. } => None,
        }
    }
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
/// A cancellation and a capacity suspension are separate variants on purpose: the owner stopped
/// one, and the application stopped the other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Every step finished.
    Finished,
    /// The owner cancelled this run.
    Cancelled,
    /// The provider reported no remaining capacity and no replacement was authorized.
    CapacitySuspended { provider: String },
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
}

impl Reason {
    /// True when the application, not the owner, paused the work for capacity.
    pub fn is_capacity_suspension(&self) -> bool {
        matches!(self, Reason::CapacitySuspended { .. })
    }

    /// True when the run may continue by asking once more.
    pub fn resumable(&self) -> bool {
        matches!(
            self,
            Reason::StepLimit(_) | Reason::AwaitingHuman { .. } | Reason::CapacitySuspended { .. }
        )
    }
}

/// Translate the executor's stop reason without losing the distinction between them.
pub fn reason(stop: &StopReason) -> Reason {
    match stop {
        StopReason::Finished => Reason::Finished,
        StopReason::Cancelled => Reason::Cancelled,
        StopReason::ProviderCapacity(pause) => Reason::CapacitySuspended {
            provider: pause.provider.clone(),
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
    /// Why work is paused for capacity, when it is.
    pub pause: Option<Pause>,
    /// The step the record says is ready next.
    pub next: Option<String>,
    /// Steps that cannot proceed, with the recorded reason where there is one.
    pub blocked: Vec<(String, Option<String>)>,
}

impl Status {
    /// True when the provider, not the owner, is why nothing is running.
    pub fn suspended_for_capacity(&self) -> bool {
        self.pause.is_some()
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
        record.capacity_pause = Some(Pause {
            provider: "exhausted".into(),
            snapshot: Snapshot::new(0, Some(9_000)).unwrap(),
        });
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
        record.capacity_pause = Some(Pause {
            provider: "replacement".into(),
            snapshot: Snapshot::new(500, None).unwrap(),
        });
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
        let suspended = reason(&StopReason::ProviderCapacity(Pause {
            provider: "account-a".into(),
            snapshot: Snapshot::new(0, None).unwrap(),
        }));
        assert_eq!(cancelled, Reason::Cancelled);
        assert_eq!(
            suspended,
            Reason::CapacitySuspended {
                provider: "account-a".into()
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
}
