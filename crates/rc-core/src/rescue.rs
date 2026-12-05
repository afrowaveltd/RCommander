//! Deterministic rescue inspection and proposals (Phase 25.11.4).
//!
//! A rescue worker inspects an interrupted workload and prepares it for a safe continuation. It
//! is **not** expected to finish the complex work, and it is not allowed to expand the assignment,
//! discard another worker's changes, grant itself permissions, make unauthorized external
//! requests, claim unverified success, or replace deterministic evidence with its own reading.
//!
//! The design follows from that list of prohibitions:
//!
//! * [`inspect`] derives everything from the durable record and needs **no model, no network and
//!   no provider**. It works after a crash, on a disconnected machine, with every AI provider
//!   uninstalled.
//! * [`deterministic`] turns an [`Inspection`] into a [`Proposal`]. This is the recovery path that
//!   always exists.
//! * [`review`] accepts what a model wrote and checks it against the record before it counts as a
//!   proposal. A model may say something useful about the next step; it may not say that finished
//!   work is unfinished, that unfinished work is finished, or that a step nobody recorded exists.
//!   A refused proposal keeps its refusal, and the deterministic proposal remains available.
//!
//! Nothing here writes to the workload. A proposal is stored *beside* the durable record; the
//! record is the authority, and the owner decides whether to act on the proposal.

use crate::provider_capacity::Pause;
use crate::workload::{OperationState, Session, StepState, Workload};
use serde::{Deserialize, Serialize};

/// One finished step and what it actually established.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Confirmed {
    pub step: String,
    pub objective: String,
    pub outcome: Option<String>,
    /// The evidence recorded for it, kept as the record holds it.
    pub evidence: Vec<String>,
}

/// One step that is not finished, and the state it is really in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unfinished {
    pub step: String,
    pub objective: String,
    pub state: StepState,
    /// A recorded reason it cannot proceed, when the record holds one.
    pub blocked_by: Option<String>,
}

/// An operation whose effect could not be established.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unresolved {
    pub step: String,
    pub operation: String,
    pub intent: String,
}

/// What an interrupted workload actually contains, derived only from the durable record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inspection {
    pub workload: String,
    pub objective: String,
    /// The provider label the workload was last prepared under. A label, never a secret.
    pub provider: Option<String>,
    /// The durable pause, with the reason that was actually observed, when the workload is paused.
    pub capacity_pause: Option<Pause>,
    pub confirmed: Vec<Confirmed>,
    pub unfinished: Vec<Unfinished>,
    /// External effects that may or may not have happened. Never replayed automatically.
    pub unresolved: Vec<Unresolved>,
    /// The next step the record says is ready, if any.
    pub next: Option<String>,
}

impl Inspection {
    /// True when the record holds no unfinished step.
    pub fn finished(&self) -> bool {
        self.unfinished.is_empty()
    }

    /// True when the workload cannot continue until a human reconciles an effect.
    pub fn needs_reconciliation(&self) -> bool {
        !self.unresolved.is_empty()
    }
}

/// Where a proposal came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Origin {
    /// Derived from the journal alone. Available with no model and no network.
    Deterministic,
    /// Written by a model, and accepted only after [`review`] checked it against the record.
    Model { model_id: String },
}

/// Why a model-written proposal was not accepted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Refusal {
    /// It named a step the workload does not hold unfinished.
    UnknownStep(String),
    /// It named a step the record says is already finished.
    AlreadyComplete(String),
    /// It asserted that a step the record does not show as finished is finished.
    ClaimsUnverifiedSuccess(String),
    /// It proposed work that is not part of this workload.
    ExpandsAssignment(String),
    /// It proposed replaying an effect the record cannot vouch for.
    ReplaysUnresolvedEffect(String),
    /// It produced nothing usable.
    Empty,
}

/// A proposal for continuing an interrupted workload, stored next to the record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    pub origin: Origin,
    /// The confirmed state, in the record's own words.
    pub summary: String,
    /// The step this proposal says to do next.
    pub next_step: Option<String>,
    /// What still has to happen before that step can run.
    pub blockers: Vec<String>,
    /// Set when the proposal was refused; `next_step` is then the deterministic one.
    pub refused: Option<Refusal>,
}

/// Read the durable record and describe what an interrupted workload contains.
///
/// A session is not required, so this works on a record read back by any process: recovery must
/// not depend on the object that happened to be holding the writer claim.
pub fn inspect(workload: &Workload) -> Inspection {
    let mut confirmed = Vec::new();
    let mut unfinished = Vec::new();
    let mut unresolved = Vec::new();
    for step in &workload.steps {
        match step.state {
            StepState::Completed => confirmed.push(Confirmed {
                step: step.spec.id.clone(),
                objective: step.spec.objective.clone(),
                outcome: step.outcome.clone(),
                // The criterion and the kind, not the free-text detail: a proposal should not
                // copy potentially large or sensitive observation text into a second record.
                evidence: step
                    .evidence
                    .iter()
                    .map(|evidence| format!("{}: {}", evidence.kind.name(), evidence.criterion))
                    .collect(),
            }),
            state => unfinished.push(Unfinished {
                step: step.spec.id.clone(),
                objective: step.spec.objective.clone(),
                state,
                blocked_by: step.errors.last().cloned().or_else(|| {
                    step.limitations
                        .first()
                        .cloned()
                        .filter(|_| state == StepState::Blocked)
                }),
            }),
        }
        for operation in &step.operations {
            if operation.state == OperationState::Unknown {
                unresolved.push(Unresolved {
                    step: step.spec.id.clone(),
                    operation: operation.id.clone(),
                    intent: operation.intent.clone(),
                });
            }
        }
    }
    Inspection {
        workload: workload.id.clone(),
        objective: workload.objective.clone(),
        provider: workload.provider.clone(),
        capacity_pause: workload.capacity_pause.clone(),
        confirmed,
        unfinished,
        unresolved,
        next: workload.next_ready().map(|spec| spec.id.clone()),
    }
}

/// The recovery path that exists without any model.
///
/// It reports what is confirmed, what is unfinished, what cannot be replayed and what comes next,
/// and it claims nothing the record does not hold.
pub fn deterministic(inspection: &Inspection) -> Proposal {
    let mut blockers = Vec::new();
    if inspection.needs_reconciliation() {
        blockers.push(format!(
            "{} external effect(s) must be reconciled before work continues",
            inspection.unresolved.len()
        ));
    }
    if let Some(pause) = &inspection.capacity_pause {
        // The blocker names the reason that was actually observed. Telling the owner their quota
        // ran out when the provider's process died sends them to the wrong remedy.
        let advice = if pause.awaits_owner_decision() {
            "only the owner can continue it"
        } else if pause.kind().is_provider_side() {
            "a replacement may be authorized, or the same provider retried when it answers"
        } else {
            "it can be continued"
        };
        blockers.push(format!(
            "the workload is paused because {} ({}); {advice}",
            pause.kind().as_str(),
            pause.provider
        ));
        if let Some(detail) = &pause.reason.detail {
            blockers.push(format!("the recorded observation was: {detail}"));
        }
    }
    Proposal {
        origin: Origin::Deterministic,
        summary: summarize(inspection),
        // A proposal never claims work may continue past an unresolved effect.
        next_step: (!inspection.needs_reconciliation())
            .then(|| inspection.next.clone())
            .flatten(),
        blockers,
        refused: None,
    }
}

/// What a model said, before it has been checked against the record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    /// The model's own summary of the interrupted work.
    pub summary: String,
    /// The step it proposes to do next.
    pub next_step: Option<String>,
    /// Steps it asserts are finished. Every one of them is checked against the record.
    pub asserts_complete: Vec<String>,
    /// Further work it proposes that is not part of this workload.
    pub additional_steps: Vec<String>,
}

/// Check a model-written claim against the record and turn it into a proposal.
///
/// A model may describe the state more fluently; it may not change it. Anything the record does
/// not support refuses the claim, and the deterministic proposal is returned with the refusal
/// attached so the owner sees both the proposal and why the model's version was not accepted.
pub fn review(inspection: &Inspection, model_id: &str, claim: Claim) -> Proposal {
    let fallback = deterministic(inspection);
    let refusal = refusal_for(inspection, &claim);
    let Some(refusal) = refusal else {
        return Proposal {
            origin: Origin::Model {
                model_id: bounded(model_id),
            },
            summary: if claim.summary.trim().is_empty() {
                fallback.summary.clone()
            } else {
                bounded(&claim.summary)
            },
            next_step: claim.next_step.clone(),
            blockers: fallback.blockers.clone(),
            refused: None,
        };
    };
    Proposal {
        refused: Some(refusal),
        ..fallback
    }
}

fn refusal_for(inspection: &Inspection, claim: &Claim) -> Option<Refusal> {
    if !claim.additional_steps.is_empty() {
        return Some(Refusal::ExpandsAssignment(bounded(
            &claim.additional_steps.join(", "),
        )));
    }
    for step in &claim.asserts_complete {
        if inspection.confirmed.iter().any(|done| &done.step == step) {
            continue;
        }
        if inspection.unfinished.iter().any(|open| &open.step == step) {
            return Some(Refusal::ClaimsUnverifiedSuccess(bounded(step)));
        }
        return Some(Refusal::UnknownStep(bounded(step)));
    }
    let Some(next) = &claim.next_step else {
        return claim.summary.trim().is_empty().then_some(Refusal::Empty);
    };
    if inspection.confirmed.iter().any(|done| &done.step == next) {
        return Some(Refusal::AlreadyComplete(bounded(next)));
    }
    if inspection.unfinished.iter().any(|open| &open.step == next) {
        // Replaying a step whose effect is unknown would duplicate a visible operation.
        if inspection
            .unresolved
            .iter()
            .any(|unresolved| &unresolved.step == next)
        {
            return Some(Refusal::ReplaysUnresolvedEffect(bounded(next)));
        }
        return None;
    }
    Some(Refusal::UnknownStep(bounded(next)))
}

fn summarize(inspection: &Inspection) -> String {
    if inspection.finished() {
        return format!(
            "Workload {} is complete: {} confirmed step(s), nothing outstanding.",
            bounded(&inspection.workload),
            inspection.confirmed.len()
        );
    }
    let names: Vec<&str> = inspection
        .unfinished
        .iter()
        .map(|open| open.step.as_str())
        .collect();
    let mut summary = format!(
        "Workload {} holds {} confirmed step(s) and {} unfinished: {}.",
        bounded(&inspection.workload),
        inspection.confirmed.len(),
        inspection.unfinished.len(),
        names.join(", ")
    );
    if inspection.needs_reconciliation() {
        summary.push_str(&format!(
            " {} external effect(s) have an unknown outcome and must be reconciled first.",
            inspection.unresolved.len()
        ));
    }
    if let Some(pause) = &inspection.capacity_pause {
        summary.push_str(&format!(
            " It is paused because {} ({}).",
            pause.kind().as_str(),
            bounded(&pause.provider)
        ));
    }
    summary
}

/// Keep a model-written string bounded before it enters a stored proposal.
fn bounded(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    const LIMIT: usize = 400;
    if trimmed.chars().count() <= LIMIT {
        return trimmed.to_string();
    }
    let kept: String = trimmed.chars().take(LIMIT).collect();
    format!("{kept}…")
}

/// The inspection of an open session's workload.
pub fn inspect_session(session: &Session<'_>) -> Inspection {
    inspect(session.workload())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workload::{Evidence, EvidenceKind, Journal, StepSpec, Workload};

    /// A workload mid-flight: one step confirmed, one blocked by a permission, one still waiting.
    fn interrupted(profile: &tempfile::TempDir) -> Workload {
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("rescue-demo", "document the project", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session
                .add(StepSpec::new("inspect", "read the tree").accepting("tree read"))
                .unwrap();
            session
                .add(
                    StepSpec::new("write", "write the report")
                        .accepting("report written")
                        .after("inspect"),
                )
                .unwrap();
            session
                .add(
                    StepSpec::new("publish", "publish the report")
                        .accepting("report published")
                        .after("write"),
                )
                .unwrap();
            session.prepare("inspect", "local-model", now).unwrap();
            session.begin("inspect", now).unwrap();
            session
                .complete(
                    "inspect",
                    "tree read",
                    vec![Evidence::new(
                        "tree read",
                        EvidenceKind::ToolResult,
                        "12 files",
                    )],
                    Vec::new(),
                    Vec::new(),
                    now,
                )
                .unwrap();
            session
                .block("write", "the write grant does not cover this folder", now)
                .unwrap();
        }
        record
    }

    #[test]
    fn the_inspection_reports_only_what_the_record_holds() {
        let profile = tempfile::tempdir().unwrap();
        let record = interrupted(&profile);
        let inspection = inspect(&record);
        assert_eq!(inspection.workload, "rescue-demo");
        assert_eq!(inspection.objective, "document the project");
        assert_eq!(inspection.confirmed.len(), 1);
        assert_eq!(inspection.confirmed[0].step, "inspect");
        assert_eq!(
            inspection.confirmed[0].outcome.as_deref(),
            Some("tree read")
        );
        assert_eq!(
            inspection.confirmed[0].evidence,
            vec!["tool_result: tree read".to_string()]
        );
        let states: Vec<(&str, StepState)> = inspection
            .unfinished
            .iter()
            .map(|open| (open.step.as_str(), open.state))
            .collect();
        assert_eq!(
            states,
            vec![
                ("write", StepState::Blocked),
                ("publish", StepState::Pending)
            ]
        );
        assert!(
            inspection.unfinished[0]
                .blocked_by
                .as_deref()
                .is_some_and(|reason| reason.contains("write grant"))
        );
        // Nothing is ready: `write` is blocked and `publish` depends on it.
        assert_eq!(inspection.next, None);
        assert!(!inspection.finished());
        assert!(!inspection.needs_reconciliation());
    }

    #[test]
    fn a_deterministic_proposal_exists_with_no_model_and_names_the_ready_step() {
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("plain", "write the notes", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session
                .add(StepSpec::new("draft", "draft the notes").accepting("notes drafted"))
                .unwrap();
            session
                .add(
                    StepSpec::new("review", "review the notes")
                        .accepting("notes reviewed")
                        .after("draft"),
                )
                .unwrap();
        }
        let inspection = inspect(&record);
        let proposal = deterministic(&inspection);
        assert_eq!(proposal.origin, Origin::Deterministic);
        assert_eq!(proposal.next_step.as_deref(), Some("draft"));
        assert!(proposal.blockers.is_empty());
        assert!(proposal.refused.is_none());
        assert!(proposal.summary.contains("plain"));
        // No model, no network, no provider: the recovery path still answers.
        assert_eq!(proposal.origin, Origin::Deterministic);
    }

    #[test]
    fn an_unresolved_external_effect_stops_the_proposal_from_replaying_it() {
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("effects", "upload the summary", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session
                .add(StepSpec::new("upload", "upload the file").accepting("uploaded"))
                .unwrap();
            session.prepare("upload", "remote-model", now).unwrap();
            session.begin("upload", now).unwrap();
            session
                .intent("upload", "put", "place the file on the server", now)
                .unwrap();
            session.operation_unknown("upload", "put", now).unwrap();
        }
        let inspection = inspect(&record);
        assert!(inspection.needs_reconciliation());
        assert_eq!(inspection.unresolved.len(), 1);
        assert_eq!(inspection.unresolved[0].step, "upload");
        assert_eq!(inspection.unresolved[0].operation, "put");

        let proposal = deterministic(&inspection);
        // The step is unfinished, but replaying it would duplicate a visible upload.
        assert_eq!(proposal.next_step, None);
        assert!(
            proposal
                .blockers
                .iter()
                .any(|blocker| blocker.contains("reconciled"))
        );
    }

    #[test]
    fn a_capacity_pause_is_reported_as_a_blocker_with_a_way_forward() {
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("paused", "finish the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session
                .add(StepSpec::new("write", "write it").accepting("written"))
                .unwrap();
            session
                .checkpoint_pause(
                    Pause::on_capacity(
                        "account-a",
                        crate::provider_capacity::Snapshot::new(200, Some(9_000)).unwrap(),
                    ),
                    now,
                )
                .unwrap();
        }
        let inspection = inspect(&record);
        let proposal = deterministic(&inspection);
        assert!(
            proposal
                .blockers
                .iter()
                .any(|blocker| blocker.contains("account-a"))
        );
        // The confirmed progress survives and the unfinished step is still named.
        assert_eq!(proposal.next_step.as_deref(), Some("write"));
    }

    #[test]
    fn a_model_proposal_that_names_unknown_work_is_refused() {
        let profile = tempfile::tempdir().unwrap();
        let record = interrupted(&profile);
        let inspection = inspect(&record);
        let proposal = review(
            &inspection,
            "small-local",
            Claim {
                summary: "I will also refactor the build system.".into(),
                next_step: Some("write".into()),
                asserts_complete: Vec::new(),
                additional_steps: vec!["refactor the build system".into()],
            },
        );
        assert!(matches!(
            proposal.refused,
            Some(Refusal::ExpandsAssignment(_))
        ));
        // The deterministic proposal is what remains, so the owner is never left with nothing.
        assert_eq!(proposal.origin, Origin::Deterministic);
    }

    #[test]
    fn a_model_may_not_declare_unfinished_work_finished() {
        let profile = tempfile::tempdir().unwrap();
        let record = interrupted(&profile);
        let inspection = inspect(&record);
        let proposal = review(
            &inspection,
            "small-local",
            Claim {
                summary: "Everything is done.".into(),
                next_step: Some("publish".into()),
                asserts_complete: vec!["write".into()],
                additional_steps: Vec::new(),
            },
        );
        assert_eq!(
            proposal.refused,
            Some(Refusal::ClaimsUnverifiedSuccess("write".into()))
        );
        assert_eq!(proposal.next_step, None);
    }

    #[test]
    fn a_model_may_not_propose_redoing_confirmed_work() {
        let profile = tempfile::tempdir().unwrap();
        let record = interrupted(&profile);
        let inspection = inspect(&record);
        let proposal = review(
            &inspection,
            "small-local",
            Claim {
                summary: "Start again from the beginning.".into(),
                next_step: Some("inspect".into()),
                asserts_complete: Vec::new(),
                additional_steps: Vec::new(),
            },
        );
        assert_eq!(
            proposal.refused,
            Some(Refusal::AlreadyComplete("inspect".into()))
        );
        // The confirmed step is still confirmed: a proposal cannot discard another worker's work.
        assert_eq!(inspect(&record).confirmed.len(), 1);
    }

    #[test]
    fn a_model_may_not_replay_an_effect_with_an_unknown_outcome() {
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("effects", "upload the summary", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session
                .add(StepSpec::new("upload", "upload the file").accepting("uploaded"))
                .unwrap();
            session.prepare("upload", "remote-model", now).unwrap();
            session.begin("upload", now).unwrap();
            session
                .intent("upload", "put", "place the file on the server", now)
                .unwrap();
            session.operation_unknown("upload", "put", now).unwrap();
        }
        let inspection = inspect(&record);
        let proposal = review(
            &inspection,
            "small-local",
            Claim {
                summary: "Run the upload again.".into(),
                next_step: Some("upload".into()),
                asserts_complete: Vec::new(),
                additional_steps: Vec::new(),
            },
        );
        assert_eq!(
            proposal.refused,
            Some(Refusal::ReplaysUnresolvedEffect("upload".into()))
        );
    }

    #[test]
    fn an_honest_model_proposal_is_accepted_and_the_record_is_untouched() {
        let profile = tempfile::tempdir().unwrap();
        let record = interrupted(&profile);
        let before = record.clone();
        let inspection = inspect(&record);
        let proposal = review(
            &inspection,
            "small-local",
            Claim {
                summary: "The tree was read; the write grant needs widening to this folder.".into(),
                next_step: Some("write".into()),
                asserts_complete: vec!["inspect".into()],
                additional_steps: Vec::new(),
            },
        );
        assert_eq!(proposal.refused, None);
        assert_eq!(
            proposal.origin,
            Origin::Model {
                model_id: "small-local".into()
            }
        );
        assert_eq!(proposal.next_step.as_deref(), Some("write"));
        assert!(proposal.summary.contains("write grant"));
        // A proposal is stored next to the record; reviewing it changes nothing in the record.
        assert_eq!(record, before);
    }

    #[test]
    fn an_empty_model_answer_is_refused_rather_than_recorded_as_a_proposal() {
        let profile = tempfile::tempdir().unwrap();
        let record = interrupted(&profile);
        let inspection = inspect(&record);
        let proposal = review(
            &inspection,
            "small-local",
            Claim {
                summary: "   ".into(),
                next_step: None,
                asserts_complete: Vec::new(),
                additional_steps: Vec::new(),
            },
        );
        assert_eq!(proposal.refused, Some(Refusal::Empty));
        assert_eq!(proposal.origin, Origin::Deterministic);
    }

    #[test]
    fn the_rescue_report_names_the_reason_that_was_observed_not_a_guessed_one() {
        // A dead process and an exhausted quota need different remedies. The deterministic report
        // must say which happened rather than calling both "out of capacity".
        let cases = [
            (
                crate::provider_capacity::PauseReason::capacity_exhaustion(),
                "capacity_exhaustion",
                true,
            ),
            (
                crate::provider_capacity::PauseReason::provider_process_ended("exit status 137"),
                "provider_process_ended",
                true,
            ),
            (
                crate::provider_capacity::PauseReason::owner_cancelled(),
                "owner_cancelled",
                false,
            ),
            (
                crate::provider_capacity::PauseReason::unknown(),
                "unknown",
                false,
            ),
        ];
        for (reason, expected, automatic) in cases {
            let profile = tempfile::tempdir().unwrap();
            let journal = Journal::in_profile(profile.path());
            let now = 1_000;
            let mut record = Workload::new("reasoned", "finish the report", now);
            {
                let mut session = Session::open(&mut record, &journal, now).unwrap();
                session
                    .checkpoint_pause(
                        Pause::on_disappearance("account-a", reason.clone(), None),
                        now,
                    )
                    .unwrap();
            }
            let proposal = deterministic(&inspect(&record));
            let blocker = proposal
                .blockers
                .iter()
                .find(|blocker| blocker.contains(expected))
                .unwrap_or_else(|| panic!("{expected} is not named in {:?}", proposal.blockers));
            if automatic {
                assert!(
                    blocker.contains("replacement may be authorized"),
                    "{blocker}"
                );
            } else {
                assert!(blocker.contains("only the owner"), "{blocker}");
            }
            // The observation, when there is one, is separate evidence rather than being
            // spliced into the sentence that names the reason.
            if let Some(detail) = reason.detail {
                assert!(
                    proposal
                        .blockers
                        .iter()
                        .any(|blocker| blocker.contains(&detail)),
                    "{detail} is not recorded in {:?}",
                    proposal.blockers
                );
            }
        }
    }
}
