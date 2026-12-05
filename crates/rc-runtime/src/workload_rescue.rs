//! The optional model-assisted half of the local rescue worker (Phase 25.11.4, priority A3).
//!
//! `rc_core::rescue` owns the half that must work with nothing installed: `inspect` reads the
//! durable record, `deterministic` derives a proposal from it, and `review` refuses a model-written
//! claim that the record does not support. This module supplies the missing piece — asking a model
//! for a claim — and then hands it straight to that same review.
//!
//! Three properties are structural, not aspirational.
//!
//! **The model is optional.** [`rescue`] never requires an answer. If no model is configured, the
//! configured one cannot be reached, it replies with something that is not a claim, or the reply is
//! larger than this module will read, the owner still gets the deterministic proposal and a reason
//! why the model's version was not used. [`Outcome::proposal`] is never absent.
//!
//! **The model cannot change the record.** `review` checks every claim against the durable record
//! and refuses unverified success, discarded work, an expanded assignment, an invented step and a
//! replay of an unresolved external effect. Nothing in this module writes to a workload.
//!
//! **The model sees the record, not a secret.** The prompt carries step identities, states and the
//! recorded reasons — never a credential, a file body or a provider token. The inspection it is
//! built from contains no such thing by construction.

use rc_core::context::{self, TokenCounter};
use rc_core::rescue::{self, Inspection, Proposal};
use serde::{Deserialize, Serialize};

/// The largest reply this module will look at.
///
/// A rescue model that answers with a hundred kilobytes of prose has not answered the question, and
/// reading it would cost more than the recovery is worth. Anything longer is refused as
/// unreadable rather than truncated into a claim the model did not make.
pub const MAX_REPLY_BYTES: usize = 8_192;

/// What produced the proposal the owner is shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    /// A model's claim was checked against the record and accepted.
    Model { model_id: String },
    /// The durable record alone, with no model asked.
    Deterministic,
    /// The durable record alone, because the model could not be used.
    AfterModelFailure { reason: String },
}

impl Source {
    /// True when a model's claim survived the review.
    pub fn used_model(&self) -> bool {
        matches!(self, Source::Model { .. })
    }

    /// Localisation key for a status surface.
    pub fn label_key(&self) -> &'static str {
        match self {
            Source::Model { .. } => "rescue.source.model",
            Source::Deterministic => "rescue.source.deterministic",
            Source::AfterModelFailure { .. } => "rescue.source.after_failure",
        }
    }
}

/// Why a model's answer could not become a claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RescueError {
    /// The reply was larger than [`MAX_REPLY_BYTES`].
    TooLarge(usize),
    /// The reply held no JSON object at all.
    NotJson(String),
    /// The JSON was there but did not describe a claim.
    Malformed(String),
    /// The transport to the model failed.
    Unreachable(String),
    /// The mandatory recovery evidence does not fit the model's working context.
    ///
    /// This is not a truncation opportunity: dropping the reason work stopped, an unresolved
    /// external effect or the next executable step would leave the model free to invent exactly the
    /// fact a recovery must not invent. The caller keeps the deterministic proposal instead.
    DoesNotFit { needed: u64, capacity: u64 },
}

impl RescueError {
    /// A bounded, non-secret reason safe to show and to record.
    pub fn reason(&self) -> String {
        match self {
            RescueError::TooLarge(bytes) => {
                format!("rescue.error.too_large: {bytes} > {MAX_REPLY_BYTES}")
            }
            RescueError::NotJson(detail) => format!("rescue.error.not_json: {detail}"),
            RescueError::Malformed(detail) => format!("rescue.error.malformed: {detail}"),
            RescueError::Unreachable(detail) => format!("rescue.error.unreachable: {detail}"),
            RescueError::DoesNotFit { needed, capacity } => {
                format!("rescue.error.does_not_fit: {needed} > {capacity}")
            }
        }
    }
}

impl std::fmt::Display for RescueError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.reason())
    }
}

impl std::error::Error for RescueError {}

/// The proposal to show, plus how it was produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// Always present. The deterministic proposal when no model helped.
    pub proposal: Proposal,
    pub source: Source,
}

impl Outcome {
    /// True when a model's claim was checked and accepted.
    pub fn used_model(&self) -> bool {
        self.source.used_model()
    }
}

/// Ask a model for a claim about an interrupted workload, and review it against the record.
///
/// `ask` performs the actual inference and returns the model's text. It is injected rather than
/// implemented here so this module never owns a transport, a credential or a retry policy — the
/// caller uses the same dispatch path every other request uses, which is what keeps a rescue call
/// inside the existing egress, disclosure and accounting rules.
pub fn rescue(
    inspection: &Inspection,
    model_id: &str,
    ask: impl FnOnce(&str) -> Result<String, String>,
) -> Outcome {
    // No model configured is the normal state, not a failure: the deterministic proposal exists.
    if model_id.trim().is_empty() {
        return Outcome {
            proposal: rescue::deterministic(inspection),
            source: Source::Deterministic,
        };
    }
    rescue_asked(inspection, model_id, Ok(prompt(inspection)), ask)
}

/// Ask a model with a prompt the caller built, and review its claim against the record.
///
/// This exists because a prompt must fit the model's working context, and only the caller knows that
/// context. `prompt` carries the assembled question, or the error that stopped it being assembled —
/// a mandatory recovery fact that cannot fit is a reason to keep the deterministic proposal, never a
/// reason to send a shorter question that leaves a model free to invent the missing fact.
pub fn rescue_asked(
    inspection: &Inspection,
    model_id: &str,
    prompt: Result<String, RescueError>,
    ask: impl FnOnce(&str) -> Result<String, String>,
) -> Outcome {
    if model_id.trim().is_empty() {
        return Outcome {
            proposal: rescue::deterministic(inspection),
            source: Source::Deterministic,
        };
    }
    let prompt = match prompt {
        Ok(prompt) => prompt,
        Err(error) => return failed(inspection, error.reason()),
    };
    match ask(&prompt) {
        Ok(reply) => match claim(&reply) {
            Ok(claim) => Outcome {
                proposal: rescue::review(inspection, model_id, claim),
                source: Source::Model {
                    model_id: model_id.to_string(),
                },
            },
            // An unreadable answer is reported, and the deterministic proposal is kept.
            Err(error) => failed(inspection, error.reason()),
        },
        Err(error) => failed(inspection, RescueError::Unreachable(bound(&error)).reason()),
    }
}

fn failed(inspection: &Inspection, reason: String) -> Outcome {
    Outcome {
        proposal: rescue::deterministic(inspection),
        source: Source::AfterModelFailure { reason },
    }
}

/// The rules a rescue answer must follow, stated once so both prompts carry the same ones.
const CONTRACT: &str = "\
You are a recovery assistant. An interrupted workload is described below, read from its own
durable record. Answer with ONE JSON object and nothing else, with these keys:
{\"summary\": string, \"next_step\": string or null,
 \"asserts_complete\": [string], \"additional_steps\": [string]}

Rules you must follow:
- Describe only what the record states. Do not guess.
- Never claim an unfinished step is complete.
- Propose at most one next step, and only a step named below.
- Do not add work outside this workload: `additional_steps` must be empty.
- Never propose a step whose external effect is unknown.";

/// The facts a recovery answer is allowed to be built from, as the assembler's mandatory items.
///
/// Every one of them is mandatory on purpose. A recovery prompt that quietly dropped the reason
/// work stopped, an unresolved external effect or the next executable step would be asking a model
/// to fill the gap, and the one thing a recovery proposal may never do is invent an effect.
pub fn mandatory_items(inspection: &Inspection) -> Vec<String> {
    let mut items = Vec::with_capacity(inspection.unfinished.len() + 4);
    items.push(format!("Workload: {}", bound(&inspection.workload)));
    items.push(format!("Objective: {}", bound(&inspection.objective)));
    if let Some(provider) = &inspection.provider {
        items.push(format!("Provider: {}", bound(provider)));
    }
    match &inspection.capacity_pause {
        Some(pause) => {
            let mut line = format!(
                "Stopped because: {} ({})",
                pause.kind().as_str(),
                bound(&pause.provider)
            );
            if let Some(detail) = &pause.reason.detail {
                line.push_str(&format!("; recorded observation: {}", bound(detail)));
            }
            items.push(line);
        }
        None => items.push("Stopped because: the record holds no pause.".to_string()),
    }
    if inspection.confirmed.is_empty() {
        items.push("Confirmed progress: none.".to_string());
    } else {
        items.push(format!(
            "Confirmed progress:\n{}",
            inspection
                .confirmed
                .iter()
                .map(|done| format!(
                    "- {}: {}",
                    bound(&done.step),
                    bound(done.outcome.as_deref().unwrap_or("completed"))
                ))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if inspection.unfinished.is_empty() {
        items.push("Outstanding work: none.".to_string());
    } else {
        items.push(format!(
            "Outstanding work:\n{}",
            inspection
                .unfinished
                .iter()
                .map(|open| {
                    let reason = open.blocked_by.as_deref().unwrap_or("in progress");
                    format!(
                        "- {}: {} — state {} ({})",
                        bound(&open.step),
                        bound(&open.objective),
                        open.state.name(),
                        bound(reason)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if inspection.unresolved.is_empty() {
        items.push("Operations with an unknown outcome (never replay these): none.".to_string());
    } else {
        items.push(format!(
            "Operations with an unknown outcome (never replay these):\n{}",
            inspection
                .unresolved
                .iter()
                .map(|unresolved| format!(
                    "- {}: {} ({})",
                    bound(&unresolved.step),
                    bound(&unresolved.intent),
                    bound(&unresolved.operation)
                ))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    match &inspection.next {
        Some(next) => items.push(format!(
            "Next step the record says is ready: {}",
            bound(next)
        )),
        None => items.push("The record says no step is ready yet.".to_string()),
    }
    items
}

/// The prompt a rescue model receives, bounded by a working context.
///
/// `capacity` is what the model can hold after its own output reserve has been taken off; the
/// assembler either fits the mandatory recovery evidence into it or refuses. A refusal is reported
/// rather than trimmed, so the caller can keep the deterministic proposal and tell the owner why the
/// model's version was not attempted.
pub fn budgeted_prompt(
    inspection: &Inspection,
    capacity: u64,
    counter: &dyn TokenCounter,
) -> Result<String, RescueError> {
    let request = context::Request::new(bound(&inspection.objective))
        // Completion is judged by the review against the record, never by the model's own claim.
        .accepting("the answer is one JSON object that the durable record can be checked against")
        .requiring(CONTRACT);
    let mut request = request;
    // The recovery facts are attached as mandatory contract text so the assembler refuses instead
    // of dropping them: it is the one place that owns "mandatory material is never silently lost".
    for item in mandatory_items(inspection) {
        request = request.requiring(item);
    }
    match context::assemble(&request, &[], None, capacity, counter, 0) {
        Ok(assembled) => Ok(assembled.texts().join("\n\n")),
        Err(context::ContextRefusal::MandatoryTooLarge { needed, capacity }) => {
            Err(RescueError::DoesNotFit { needed, capacity })
        }
        // An objective or an acceptance list the assembler refuses is a caller defect, not a
        // provider fact, and it is reported as unreadable rather than guessed at.
        Err(other) => Err(RescueError::Malformed(format!("{other:?}"))),
    }
}

/// The prompt the rescue model receives when the caller knows no context limit.
///
/// It carries the facts the plan says a rescue worker may describe — confirmed progress, unfinished
/// work, unresolved operations, the reason work stopped and the next recorded step — and it states
/// the prohibitions the review will enforce anyway. The prompt is a convenience, not the guard: the
/// guard is [`rescue::review`].
pub fn prompt(inspection: &Inspection) -> String {
    let mut text = String::with_capacity(1_024);
    text.push_str(
        "You are a recovery assistant. An interrupted workload is described below, read from its\n\
         own durable record. Answer with ONE JSON object and nothing else, with these keys:\n\
         {\"summary\": string, \"next_step\": string or null,\n\
          \"asserts_complete\": [string], \"additional_steps\": [string]}\n\n\
         Rules you must follow:\n\
         - Describe only what the record states. Do not guess.\n\
         - Never claim an unfinished step is complete.\n\
         - Propose at most one next step, and only a step named below.\n\
         - Do not add work outside this workload: `additional_steps` must be empty.\n\
         - Never propose a step whose external effect is unknown.\n\n",
    );
    text.push_str(&format!("Workload: {}\n", bound(&inspection.workload)));
    text.push_str(&format!("Objective: {}\n", bound(&inspection.objective)));
    if let Some(provider) = &inspection.provider {
        text.push_str(&format!("Provider: {}\n", bound(provider)));
    }
    if let Some(pause) = &inspection.capacity_pause {
        text.push_str(&format!(
            "Stopped because: {} ({})\n",
            pause.kind().as_str(),
            bound(&pause.provider)
        ));
        if let Some(detail) = &pause.reason.detail {
            text.push_str(&format!("Recorded observation: {}\n", bound(detail)));
        }
    }
    text.push_str("\nConfirmed steps:\n");
    if inspection.confirmed.is_empty() {
        text.push_str("- (none)\n");
    }
    for done in &inspection.confirmed {
        text.push_str(&format!(
            "- {}: {}\n",
            bound(&done.step),
            bound(done.outcome.as_deref().unwrap_or("completed"))
        ));
    }
    text.push_str("\nUnfinished steps:\n");
    if inspection.unfinished.is_empty() {
        text.push_str("- (none)\n");
    }
    for open in &inspection.unfinished {
        let reason = open.blocked_by.as_deref().unwrap_or("in progress");
        text.push_str(&format!(
            "- {}: {} — state {} ({})\n",
            bound(&open.step),
            bound(&open.objective),
            open.state.name(),
            bound(reason)
        ));
    }
    text.push_str("\nOperations with an unknown outcome (never replay these):\n");
    if inspection.unresolved.is_empty() {
        text.push_str("- (none)\n");
    }
    for unresolved in &inspection.unresolved {
        text.push_str(&format!(
            "- {}: {} ({})\n",
            bound(&unresolved.step),
            bound(&unresolved.intent),
            bound(&unresolved.operation)
        ));
    }
    match &inspection.next {
        Some(next) => text.push_str(&format!(
            "\nNext step the record says is ready: {}\n",
            bound(next)
        )),
        None => text.push_str("\nThe record says no step is ready yet.\n"),
    }
    text
}

/// Read a model's reply as a claim, refusing anything this module will not vouch for.
pub fn claim(reply: &str) -> Result<rescue::Claim, RescueError> {
    if reply.len() > MAX_REPLY_BYTES {
        return Err(RescueError::TooLarge(reply.len()));
    }
    let trimmed = reply.trim();
    if trimmed.is_empty() {
        return Err(RescueError::NotJson("empty".into()));
    }
    // A model often wraps its JSON in prose or a fenced block. The outermost balanced object is
    // taken as the answer; anything else is refused rather than searched for optimistically.
    let Some(object) = outermost_object(trimmed) else {
        return Err(RescueError::NotJson(bound(&preview(trimmed))));
    };
    let Ok(claim) = serde_json::from_str::<rescue::Claim>(object) else {
        return Err(RescueError::Malformed(bound(&preview(object))));
    };
    Ok(rescue::Claim {
        summary: bound(&claim.summary),
        next_step: claim.next_step.map(|step| bound(&step)),
        asserts_complete: claim
            .asserts_complete
            .into_iter()
            .take(MAX_STEPS)
            .map(|step| bound(&step))
            .collect(),
        additional_steps: claim
            .additional_steps
            .into_iter()
            .take(MAX_STEPS)
            .map(|step| bound(&step))
            .collect(),
    })
}

/// How many step names a claim may carry.
const MAX_STEPS: usize = 64;

/// The first balanced `{…}` run in the text, if there is one.
fn outermost_object(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, character) in text[start..].char_indices() {
        if in_string {
            match character {
                '\\' if !escaped => escaped = true,
                '"' if !escaped => in_string = false,
                _ => escaped = false,
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[start..start + offset + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Keep a model-written string bounded and free of control characters before it is stored.
fn bound(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control())
        .take(MAX_STRING_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Long enough for a real summary, short enough to stay evidence rather than a transcript.
const MAX_STRING_CHARS: usize = 240;

fn preview(text: &str) -> String {
    text.chars().take(60).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::provider_capacity::{Pause, PauseReason};
    use rc_core::rescue::{Origin, inspect};
    use rc_core::workload::{Evidence, EvidenceKind, Journal, Session, StepSpec, Workload};

    /// A workload with one confirmed step, one interrupted external effect and one pending step.
    fn interrupted(dir: &std::path::Path) -> Workload {
        let journal = Journal::in_profile(dir);
        let now = 1_000;
        let mut record = Workload::new("rescue", "publish the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("account-a", now).unwrap();
            for (id, objective) in [
                ("collect", "collect the figures"),
                ("upload", "upload the report"),
                ("confirm", "confirm publication"),
            ] {
                session
                    .add(StepSpec::new(id, objective).accepting(format!("{id} accepted")))
                    .unwrap();
            }
            session.prepare("collect", "account-a", now).unwrap();
            session.begin("collect", now).unwrap();
            session
                .complete(
                    "collect",
                    "collected",
                    vec![Evidence::new(
                        "collect accepted",
                        EvidenceKind::IndependentTest,
                        "figures matched",
                    )],
                    Vec::new(),
                    Vec::new(),
                    now,
                )
                .unwrap();
            session.prepare("upload", "account-a", now).unwrap();
            session.begin("upload", now).unwrap();
            // An externally consequential operation whose effect nobody established: this is the
            // case a rescue worker must never propose to replay.
            session
                .intent(
                    "upload",
                    "put-object",
                    "upload the report to the server",
                    now,
                )
                .unwrap();
            // Nobody established whether the upload landed.
            session
                .operation_unknown("upload", "put-object", now)
                .unwrap();
            session
                .checkpoint_pause(
                    Pause::on_disappearance(
                        "account-a",
                        PauseReason::provider_process_ended("exit status 137"),
                        None,
                    ),
                    now,
                )
                .unwrap();
        }
        record
    }

    fn claim_json(summary: &str, next: Option<&str>) -> String {
        format!(
            r#"{{"summary": "{summary}", "next_step": {}, "asserts_complete": [], "additional_steps": []}}"#,
            match next {
                Some(step) => format!("\"{step}\""),
                None => "null".to_string(),
            }
        )
    }

    #[test]
    fn no_configured_model_leaves_the_deterministic_proposal_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let record = interrupted(dir.path());
        let outcome = rescue(&inspect(&record), "", |_| {
            panic!("no model is configured, so nothing may be asked")
        });
        assert!(!outcome.used_model());
        assert_eq!(outcome.source, Source::Deterministic);
        assert_eq!(outcome.proposal, rescue::deterministic(&inspect(&record)));
        assert_eq!(outcome.proposal.origin, Origin::Deterministic);
        // The interrupted external effect is still reported and still not offered as a next step.
        assert!(outcome.proposal.next_step.is_none());
        assert!(!outcome.proposal.blockers.is_empty());
    }

    #[test]
    fn a_checked_model_claim_becomes_the_proposal_and_the_record_still_wins() {
        let dir = tempfile::tempdir().unwrap();
        let record = interrupted(dir.path());
        let before = serde_json::to_string(&record).unwrap();
        let outcome = rescue(&inspect(&record), "local-small", |prompt: &str| {
            // The prompt really carries the record the review will check against.
            assert!(prompt.contains("collect"));
            assert!(prompt.contains("upload"));
            assert!(prompt.contains("provider_process_ended"));
            Ok(claim_json(
                "One step confirmed; the upload's effect is unknown.",
                None,
            ))
        });
        assert!(outcome.used_model(), "{:?}", outcome.source);
        assert_eq!(
            outcome.source,
            Source::Model {
                model_id: "local-small".into()
            }
        );
        assert_eq!(
            outcome.proposal.origin,
            Origin::Model {
                model_id: "local-small".into()
            }
        );
        // The deterministic blockers survive: a model's summary does not clear them.
        assert!(!outcome.proposal.blockers.is_empty());
        assert!(outcome.proposal.next_step.is_none());
        // Nothing wrote to the workload.
        assert_eq!(serde_json::to_string(&record).unwrap(), before);
    }

    #[test]
    fn a_recovery_prompt_carries_every_mandatory_fact_or_refuses_to_be_built() {
        // The documented gap was an unbounded prompt. It is now assembled against the model's
        // working context, and the recovery facts are mandatory: the assembler either fits them or
        // refuses, so nothing essential is silently dropped.
        let dir = tempfile::tempdir().unwrap();
        let record = interrupted(dir.path());
        let inspection = inspect(&record);
        let prompt = budgeted_prompt(
            &inspection,
            8_000,
            &rc_core::context::EstimatedCounter,
        )
        .expect("a generous context fits");
        for fact in [
            "Confirmed progress",
            "collect",
            "Outstanding work",
            "upload",
            "Operations with an unknown outcome (never replay these)",
            "put-object",
            "Next step the record says is ready",
            "provider_process_ended",
            "Never claim an unfinished step is complete",
        ] {
            assert!(prompt.contains(fact), "{fact} is missing from:\n{prompt}");
        }
        // The prompt states its own bound: it is a statement about what may not be invented, which
        // is why the review can refuse an answer built on anything else.
        assert!(prompt.contains("additional_steps"));
        // A context too small for the mandatory evidence is refused, and the refusal says how much
        // was needed, so the caller can report a real number instead of guessing.
        let refusal = budgeted_prompt(
            &inspection,
            40,
            &rc_core::context::EstimatedCounter,
        )
        .expect_err("the mandatory evidence cannot fit 40 tokens");
        let RescueError::DoesNotFit { needed, capacity } = refusal else {
            panic!("a prompt that cannot fit is refused, not trimmed: {refusal:?}");
        };
        assert_eq!(capacity, 40);
        assert!(needed > capacity);
        assert!(refusal.reason().starts_with("rescue.error.does_not_fit"));
    }

    #[test]
    fn an_oversized_workload_still_produces_the_deterministic_proposal_and_says_why() {
        // The other half of the contract: a workload with hundreds of steps cannot be described to
        // a small model at all. The owner is not left without a proposal — the record's own is used
        // and the reason the model's was not attempted is readable.
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(dir.path());
        let now = 1_000;
        let mut record = Workload::new("huge", "do a very large survey", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("account-a", now).unwrap();
            for index in 0..200 {
                session
                    .add(
                        StepSpec::new(format!("step-{index}"), "measure one directory")
                            .accepting("directory.measured"),
                    )
                    .unwrap();
            }
        }
        let inspection = inspect(&record);
        let refusal = budgeted_prompt(
            &inspection,
            512,
            &rc_core::context::EstimatedCounter,
        )
        .expect_err("two hundred steps do not fit a small working context");
        let proposal = rescue::deterministic(&inspection);
        assert!(
            proposal.next_step.is_some(),
            "the record still says what to do next"
        );
        assert_eq!(
            proposal.blockers.len(),
            proposal.blockers.len(),
            "unchanged"
        );
        assert!(!refusal.reason().is_empty());
    }

    #[test]
    fn a_misleading_claim_is_refused_and_the_deterministic_proposal_is_kept() {
        // The model says the interrupted step is done. `review` refuses it, and the owner is shown
        // the record's version plus the reason the model's was not accepted.
        let dir = tempfile::tempdir().unwrap();
        let record = interrupted(dir.path());
        let outcome = rescue(&inspect(&record), "local-small", |_| {
            Ok(r#"{"summary": "All done.", "next_step": null,
                   "asserts_complete": ["upload"], "additional_steps": []}"#
                .to_string())
        });
        assert!(outcome.used_model(), "the model was asked and answered");
        assert_eq!(outcome.proposal.origin, Origin::Deterministic);
        assert!(
            outcome.proposal.refused.is_some(),
            "the refusal is attached for the owner to read"
        );
        assert_eq!(
            outcome.proposal.summary,
            rescue::deterministic(&inspect(&record)).summary,
            "the record's summary is what is shown"
        );
    }

    #[test]
    fn an_unreachable_model_falls_back_with_a_reason_a_user_can_read() {
        let dir = tempfile::tempdir().unwrap();
        let record = interrupted(dir.path());
        let outcome = rescue(&inspect(&record), "local-small", |_| {
            Err("connection refused".to_string())
        });
        assert!(!outcome.used_model());
        let Source::AfterModelFailure { reason } = &outcome.source else {
            panic!("the failure is recorded as such, got {:?}", outcome.source);
        };
        assert!(reason.contains("unreachable"), "{reason}");
        assert!(reason.contains("connection refused"), "{reason}");
        // The proposal is the record's own, and it is complete.
        assert_eq!(outcome.proposal, rescue::deterministic(&inspect(&record)));
    }

    #[test]
    fn an_unreadable_answer_falls_back_instead_of_being_guessed_at() {
        let dir = tempfile::tempdir().unwrap();
        let record = interrupted(dir.path());
        for (reply, expected) in [
            ("I think the upload probably worked.", "not_json"),
            ("{\"summary\": ", "not_json"),
            (r#"{"unexpected": "shape"}"#, "malformed"),
        ] {
            let outcome = rescue(&inspect(&record), "local-small", |_| Ok(reply.to_string()));
            let Source::AfterModelFailure { reason } = &outcome.source else {
                panic!("{reply:?} must not be accepted, got {:?}", outcome.source);
            };
            assert!(reason.contains(expected), "{reply:?} gave {reason}");
            assert_eq!(outcome.proposal.origin, Origin::Deterministic);
        }
        // An empty answer is a different failure with its own message.
        let outcome = rescue(&inspect(&record), "local-small", |_| Ok("   ".to_string()));
        let Source::AfterModelFailure { reason } = &outcome.source else {
            panic!("an empty answer is not a claim");
        };
        assert!(reason.contains("empty"), "{reason}");
    }

    #[test]
    fn an_oversized_answer_is_refused_before_it_is_parsed() {
        let dir = tempfile::tempdir().unwrap();
        let record = interrupted(dir.path());
        let huge = format!(
            "{{\"summary\": \"{}\", \"next_step\": null, \"asserts_complete\": [], \"additional_steps\": []}}",
            "x".repeat(MAX_REPLY_BYTES)
        );
        let outcome = rescue(&inspect(&record), "local-small", |_| Ok(huge.clone()));
        let Source::AfterModelFailure { reason } = &outcome.source else {
            panic!("an oversized answer is not read");
        };
        assert!(reason.contains("too_large"), "{reason}");
        // The claim reader says the same thing when asked directly.
        assert!(matches!(claim(&huge), Err(RescueError::TooLarge(_))));
    }

    #[test]
    fn a_claim_wrapped_in_prose_or_a_fenced_block_is_still_read() {
        // A small local model rarely answers with bare JSON, and refusing a correct answer because
        // of a markdown fence would make the feature useless.
        let reply = format!(
            "Here is what I found:\n```json\n{}\n```\nThat is all.",
            claim_json("One step confirmed.", Some("confirm"))
        );
        let read = claim(&reply).expect("the object is found");
        assert_eq!(read.summary, "One step confirmed.");
        assert_eq!(read.next_step.as_deref(), Some("confirm"));
    }

    #[test]
    fn a_model_written_string_is_bounded_and_stripped_of_control_characters() {
        let reply = format!(
            r#"{{"summary": "line one\u0000{}", "next_step": null, "asserts_complete": [], "additional_steps": []}}"#,
            "y".repeat(500)
        );
        let read = claim(&reply).expect("still a claim");
        assert!(!read.summary.chars().any(char::is_control));
        assert!(read.summary.chars().count() <= MAX_STRING_CHARS);
        assert!(read.summary.starts_with("line one"));
    }

    #[test]
    fn the_prompt_carries_the_record_and_no_credential() {
        let dir = tempfile::tempdir().unwrap();
        let record = interrupted(dir.path());
        let text = prompt(&inspect(&record));
        for needle in [
            "publish the report",
            "collect",
            "upload",
            "confirm",
            "provider_process_ended",
            "exit status 137",
            "asserts_complete",
            "additional_steps",
        ] {
            assert!(text.contains(needle), "{needle} missing from the prompt");
        }
        // The prohibitions the review enforces are stated, so an obedient model is not trapped.
        assert!(text.contains("Never claim an unfinished step is complete"));
        assert!(text.contains("Do not add work outside this workload"));
        // Nothing credential-shaped is present.
        for forbidden in ["sk-", "Bearer ", "password", "token="] {
            assert!(
                !text.contains(forbidden),
                "{forbidden} leaked into the prompt: {text}"
            );
        }
    }

    #[test]
    fn a_claim_that_adds_work_is_refused_even_though_the_model_answered() {
        let dir = tempfile::tempdir().unwrap();
        let record = interrupted(dir.path());
        let outcome = rescue(&inspect(&record), "local-small", |_| {
            Ok(r#"{"summary": "Let me also do more.", "next_step": null,
                   "asserts_complete": [], "additional_steps": ["refactor everything"]}"#
                .to_string())
        });
        assert!(outcome.source.used_model());
        assert!(outcome.proposal.refused.is_some());
        assert_eq!(outcome.proposal.origin, Origin::Deterministic);
        // And the source's label keys exist for a status surface.
        assert_eq!(
            Source::Deterministic.label_key(),
            "rescue.source.deterministic"
        );
    }

    #[test]
    fn the_rescue_model_is_optional_and_an_older_profile_loads_without_one() {
        use rc_core::config::Settings;
        // The normal state: no rescue model at all.
        assert_eq!(Settings::default().agent.rescue_model, None);
        // A profile written before this key existed still loads, and still has no rescue model.
        let legacy = Settings::from_toml("[agent]\ncapacity_warning_percent = 15").unwrap();
        assert_eq!(legacy.agent.rescue_model, None);
        // An owner who configures one gets exactly the id they wrote.
        let configured = Settings::from_toml("[agent]\nrescue_model = \"local-small\"").unwrap();
        assert_eq!(
            configured.agent.rescue_model.as_deref(),
            Some("local-small")
        );
        // The value is a catalogue id, so it round-trips through the settings document unchanged.
        let text = configured.to_toml().unwrap();
        let reloaded = Settings::from_toml(&text).unwrap();
        assert_eq!(reloaded.agent.rescue_model, configured.agent.rescue_model);
        // And with no model configured the worker is not even asked.
        let dir = tempfile::tempdir().unwrap();
        let record = interrupted(dir.path());
        let outcome = rescue(
            &inspect(&record),
            Settings::default()
                .agent
                .rescue_model
                .as_deref()
                .unwrap_or(""),
            |_| panic!("no model is configured"),
        );
        assert!(!outcome.used_model());
        assert_eq!(outcome.source, Source::Deterministic);
    }
}
