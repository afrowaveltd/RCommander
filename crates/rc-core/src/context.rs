//! Deterministic context assembly: what the model needs now, not everything that happened.
//!
//! The context window is temporary working memory. This module decides what occupies it,
//! using the durable state from [`crate::workload`] and [`crate::knowledge`], and it decides
//! it the same way every time for the same inputs — no randomness, no similarity search and
//! no hidden model call.
//!
//! Two rules are non-negotiable and are enforced rather than documented:
//!
//! * **mandatory material is never silently dropped.** Security rules, owner contracts, the
//!   current objective, its acceptance criteria, the authorization boundaries, the verified
//!   execution state and the unresolved risks are either present or the assembly is refused.
//!   Refusing is how a caller learns it must divide the work into smaller steps instead of
//!   asking for a lower-quality answer.
//! * **capacity is respected rather than assumed.** Selection is bounded by the caller's
//!   capacity, and the budget is stated in the result so a caller can see what was used.
//!
//! Everything optional that does not fit is reported as omitted, not deleted: the original
//! evidence stays in the knowledge store and can be retrieved by a reference.

use crate::knowledge::{KnowledgeKind, Privacy, Record, Verification};
use crate::workload::{StepState, Workload};

/// How a caller counts tokens.
///
/// A provider-reported count is always preferable. The fallback is deliberately conservative:
/// over-estimating wastes space, under-estimating overflows the window, and only one of
/// those fails safely.
pub trait TokenCounter {
    /// Tokens in `text`.
    fn count(&self, text: &str) -> u64;
}

/// Four characters per token, rounded up, with a small per-message overhead.
///
/// This is an estimate and is named as one: it is what the caller gets when no provider
/// counter is available.
#[derive(Clone, Copy, Debug, Default)]
pub struct EstimatedCounter;

impl TokenCounter for EstimatedCounter {
    fn count(&self, text: &str) -> u64 {
        let characters = text.chars().count() as u64;
        characters.div_ceil(4) + 4
    }
}

/// A provider-reported counter wrapped as a [`TokenCounter`].
pub struct ReportedCounter<F>(pub F);

impl<F: Fn(&str) -> u64> TokenCounter for ReportedCounter<F> {
    fn count(&self, text: &str) -> u64 {
        (self.0)(text)
    }
}

/// One assembled context item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// The message text.
    pub text: String,
    /// True when the assembler may not drop this item.
    pub mandatory: bool,
    /// Where it came from, for the provenance line.
    pub source: String,
    /// Tokens it costs.
    pub tokens: u64,
}

/// What the caller wants the model to have.
#[derive(Clone, Debug, Default)]
pub struct Request {
    /// The task objective, in the owner's words.
    pub objective: String,
    /// How completion is judged.
    pub acceptance: Vec<String>,
    /// Security and owner contracts that must always be present.
    pub mandatory: Vec<String>,
    /// Components, modules or tags the work touches, used to select knowledge.
    pub tags: Vec<String>,
    /// The privacy level this request may disclose.
    pub privacy: Privacy,
    /// The most optional material that may be added.
    pub optional_limit: Option<u64>,
}

impl Request {
    /// A request with only an objective.
    pub fn new(objective: impl Into<String>) -> Self {
        Self {
            objective: objective.into(),
            ..Self::default()
        }
    }

    /// Require `criterion` acceptance.
    pub fn accepting(mut self, criterion: impl Into<String>) -> Self {
        self.acceptance.push(criterion.into());
        self
    }

    /// Require `rule` to be present regardless of capacity.
    pub fn requiring(mut self, rule: impl Into<String>) -> Self {
        self.mandatory.push(rule.into());
        self
    }

    /// Restrict knowledge selection to these tags.
    pub fn about(mut self, tags: &[String]) -> Self {
        self.tags = tags.to_vec();
        self
    }

    /// The most disclosure this request may contain.
    pub fn disclosing(mut self, privacy: Privacy) -> Self {
        self.privacy = privacy;
        self
    }
}

/// The assembled context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assembled {
    /// Mandatory items first, then optional items in selection order.
    pub items: Vec<Item>,
    /// Tokens the mandatory material costs.
    pub mandatory_tokens: u64,
    /// Tokens the optional material costs.
    pub optional_tokens: u64,
    /// Capacity the caller allowed.
    pub capacity: u64,
    /// Knowledge that did not fit, or was excluded, with the reason.
    pub omitted: Vec<(String, &'static str)>,
}

impl Assembled {
    /// Total tokens.
    pub fn total_tokens(&self) -> u64 {
        self.mandatory_tokens + self.optional_tokens
    }

    /// The message texts, in order.
    pub fn texts(&self) -> Vec<&str> {
        self.items.iter().map(|item| item.text.as_str()).collect()
    }

    /// True when the mandatory material alone would not fit.
    pub fn within_capacity(&self) -> bool {
        self.total_tokens() <= self.capacity
    }
}

/// Why assembly was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextRefusal {
    /// The objective is empty, so there is nothing to ask for.
    NoObjective,
    /// The acceptance criteria are empty, so completion could not be judged.
    NoAcceptance,
    /// The mandatory material alone does not fit the capacity.
    ///
    /// The caller must divide the work into smaller steps. Dropping a security rule or an
    /// acceptance criterion to make room is not an option this function offers.
    MandatoryTooLarge { needed: u64, capacity: u64 },
}

/// Assemble a context from the request, the durable knowledge and the execution state.
pub fn assemble(
    request: &Request,
    knowledge: &[Record],
    workload: Option<&Workload>,
    capacity: u64,
    counter: &dyn TokenCounter,
    now: i64,
) -> Result<Assembled, ContextRefusal> {
    let objective = request.objective.trim();
    if objective.is_empty() {
        return Err(ContextRefusal::NoObjective);
    }
    if request.acceptance.is_empty() {
        return Err(ContextRefusal::NoAcceptance);
    }
    let mut items: Vec<Item> = Vec::new();
    // Mandatory material, in a fixed order so two runs are comparable.
    for rule in &request.mandatory {
        push(&mut items, rule, true, "contract", counter);
    }
    push(&mut items, objective, true, "objective", counter);
    for criterion in &request.acceptance {
        push(
            &mut items,
            &format!("Acceptance: {criterion}"),
            true,
            "acceptance",
            counter,
        );
    }
    if let Some(workload) = workload {
        push(
            &mut items,
            &execution_state(workload),
            true,
            "execution-state",
            counter,
        );
        let risks = unresolved_risks(workload);
        if !risks.is_empty() {
            push(&mut items, &risks, true, "risks", counter);
        }
    }
    let mandatory_tokens: u64 = items.iter().map(|item| item.tokens).sum();
    if mandatory_tokens > capacity {
        return Err(ContextRefusal::MandatoryTooLarge {
            needed: mandatory_tokens,
            capacity,
        });
    }

    // Optional material: only what is current, permitted and relevant.
    let mut omitted: Vec<(String, &'static str)> = Vec::new();
    let mut candidates: Vec<&Record> = knowledge
        .iter()
        .filter(|record| record.privacy <= request.privacy && !record.is_stale())
        .filter(|record| request.tags.is_empty() || record.applicability.matches_any(&request.tags))
        .collect();
    // Relevance is decided by kind and verification, then by recency: evidence of what was
    // actually done outranks a suggestion, and a verified fact outranks an unverified note.
    candidates.sort_by_key(|record| {
        (
            kind_rank(record.kind),
            verification_rank(record),
            std::cmp::Reverse(record.updated),
        )
    });
    let mut optional_tokens = 0u64;
    let limit = request.optional_limit.unwrap_or(u64::MAX);
    for record in candidates {
        let text = format!(
            "[{}, {}] {}\n{}",
            record.kind.name(),
            record.verification.name(),
            record.title,
            record.body
        );
        let tokens = counter.count(&text);
        if optional_tokens + tokens > limit {
            omitted.push((record.id.clone(), "context.optional_limit"));
            continue;
        }
        if mandatory_tokens + optional_tokens + tokens > capacity {
            omitted.push((record.id.clone(), "context.capacity"));
            continue;
        }
        optional_tokens += tokens;
        items.push(Item {
            text,
            mandatory: false,
            source: record.id.clone(),
            tokens,
        });
    }
    let _ = now;
    Ok(Assembled {
        items,
        mandatory_tokens,
        optional_tokens,
        capacity,
        omitted,
    })
}

fn push(
    items: &mut Vec<Item>,
    text: &str,
    mandatory: bool,
    source: &str,
    counter: &dyn TokenCounter,
) {
    items.push(Item {
        text: text.to_string(),
        mandatory,
        source: source.to_string(),
        tokens: counter.count(text),
    });
}

fn kind_rank(kind: KnowledgeKind) -> u8 {
    match kind {
        KnowledgeKind::OwnerDecision => 0,
        KnowledgeKind::Architecture => 1,
        KnowledgeKind::VerifiedKnowledge => 2,
        KnowledgeKind::ExecutionEvidence => 3,
        KnowledgeKind::FailedApproach => 4,
        KnowledgeKind::TechnicalDocumentation => 5,
        KnowledgeKind::ModelSuggestion => 6,
        KnowledgeKind::EventHistory => 7,
    }
}

fn verification_rank(record: &Record) -> u8 {
    match record.verification {
        Verification::Verified => 0,
        Verification::Unverified => 1,
        Verification::Suggested => 2,
    }
}

/// One line per step, so the model knows exactly where the workload stands.
fn execution_state(workload: &Workload) -> String {
    let mut text = format!("Workload: {}\n", workload.objective);
    for step in &workload.steps {
        text.push_str(&format!("- {}: {}", step.spec.id, step.state.name()));
        if !step.spec.dependencies.is_empty() {
            text.push_str(&format!(" (after {})", step.spec.dependencies.join(", ")));
        }
        if let Some(outcome) = &step.outcome {
            text.push_str(&format!(" — {outcome}"));
        }
        text.push('\n');
    }
    text
}

fn unresolved_risks(workload: &Workload) -> String {
    let mut risks = Vec::new();
    for step in &workload.steps {
        if matches!(step.state, StepState::Blocked | StepState::Failed) {
            let reason = step
                .errors
                .last()
                .cloned()
                .unwrap_or_else(|| step.state.name().to_string());
            risks.push(format!("- {}: {reason}", step.spec.id));
        }
    }
    if risks.is_empty() {
        return String::new();
    }
    format!("Unresolved risks:\n{}", risks.join("\n"))
}

/// Select the knowledge a request would see, so a caller can show it before sending.
pub fn relevant_records(request: &Request, records: &[Record]) -> Vec<Record> {
    let mut selected: Vec<Record> = records
        .iter()
        .filter(|record| {
            !record.is_stale()
                && record.privacy <= request.privacy
                && (request.tags.is_empty() || record.applicability.matches_any(&request.tags))
        })
        .cloned()
        .collect();
    selected.sort_by_key(|record| {
        (
            kind_rank(record.kind),
            verification_rank(record),
            std::cmp::Reverse(record.updated),
        )
    });
    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workload::{Evidence, EvidenceKind, StepSpec, Workload};

    fn record(kind: KnowledgeKind, title: &str, tag: &str, privacy: Privacy) -> Record {
        Record::new(kind, title, "body text", "test", 100)
            .verified(Verification::Verified)
            .privacy(privacy)
            .applying_to(crate::knowledge::Applicability::component(tag))
    }

    fn request() -> Request {
        Request::new("Make the executor resumable")
            .accepting("a resume does not replay a completed step")
            .requiring("Never transmit private content to a remote provider")
            .about(&["executor".to_string()])
            .disclosing(Privacy::Local)
    }

    fn workload() -> Workload {
        let mut workload = Workload::new("w1", "ship it", 1);
        workload.steps.push(crate::workload::StepRecord {
            spec: StepSpec::new("a", "first").accepting("a is done"),
            state: StepState::Completed,
            interrupted_from: None,
            provider: Some("provider:a".into()),
            prepared: Some(1),
            started: Some(2),
            finished: Some(3),
            outcome: Some("done".into()),
            evidence: vec![Evidence::new(
                "a is done",
                EvidenceKind::IndependentTest,
                "observed",
            )],
            limitations: Vec::new(),
            errors: Vec::new(),
            changed: Vec::new(),
            operations: Vec::new(),
            next: None,
        });
        workload.steps.push(crate::workload::StepRecord {
            spec: StepSpec::new("b", "second")
                .after("a")
                .accepting("b is done"),
            state: StepState::Blocked,
            interrupted_from: None,
            provider: None,
            prepared: None,
            started: None,
            finished: None,
            outcome: None,
            evidence: Vec::new(),
            limitations: Vec::new(),
            errors: vec!["the tool refused".into()],
            changed: Vec::new(),
            operations: Vec::new(),
            next: None,
        });
        workload
    }

    #[test]
    fn mandatory_material_is_present_and_optional_material_fits_after_it() {
        let knowledge = vec![
            record(
                KnowledgeKind::OwnerDecision,
                "Keep guards",
                "executor",
                Privacy::Public,
            ),
            record(
                KnowledgeKind::VerifiedKnowledge,
                "Resume works",
                "executor",
                Privacy::Local,
            ),
        ];
        let assembled = assemble(
            &request(),
            &knowledge,
            Some(&workload()),
            8_000,
            &EstimatedCounter,
            100,
        )
        .unwrap();
        let texts = assembled.texts().join("\n");
        assert!(texts.contains("Never transmit private content"));
        assert!(texts.contains("Make the executor resumable"));
        assert!(texts.contains("Acceptance: a resume does not replay a completed step"));
        assert!(texts.contains("a: completed"), "execution state: {texts}");
        assert!(texts.contains("Unresolved risks"), "risks: {texts}");
        assert!(texts.contains("Keep guards"));
        assert!(texts.contains("Resume works"));
        assert!(assembled.within_capacity());
        // Mandatory items come first.
        assert!(assembled.items[0].mandatory);
        assert!(assembled.items.last().is_some_and(|item| !item.mandatory));
    }

    #[test]
    fn a_capacity_that_cannot_hold_the_mandatory_material_is_refused_not_trimmed() {
        let assembled = assemble(
            &request(),
            &[],
            Some(&workload()),
            40,
            &EstimatedCounter,
            100,
        );
        assert!(
            matches!(assembled, Err(ContextRefusal::MandatoryTooLarge { .. })),
            "{assembled:?}"
        );
    }

    #[test]
    fn optional_material_is_reported_as_omitted_rather_than_forgotten() {
        let knowledge: Vec<Record> = (0..40)
            .map(|index| {
                record(
                    KnowledgeKind::TechnicalDocumentation,
                    &format!("doc {index}"),
                    "executor",
                    Privacy::Public,
                )
            })
            .collect();
        let mut mandatory_only = 0u64;
        let probe = assemble(&request(), &[], None, 8_000, &EstimatedCounter, 100).unwrap();
        mandatory_only += probe.mandatory_tokens;
        let assembled = assemble(
            &request(),
            &knowledge,
            None,
            mandatory_only + 40,
            &EstimatedCounter,
            100,
        )
        .unwrap();
        assert!(!assembled.omitted.is_empty(), "the omission is reported");
        assert!(
            assembled
                .omitted
                .iter()
                .all(|(_, reason)| *reason == "context.capacity")
        );
        assert!(assembled.within_capacity());
        // The mandatory items survived untouched.
        assert!(
            assembled
                .texts()
                .join("\n")
                .contains("Make the executor resumable")
        );
    }

    #[test]
    fn private_knowledge_is_excluded_from_a_more_open_request() {
        let knowledge = vec![
            record(
                KnowledgeKind::VerifiedKnowledge,
                "public fact",
                "executor",
                Privacy::Public,
            ),
            record(
                KnowledgeKind::VerifiedKnowledge,
                "private fact",
                "executor",
                Privacy::Private,
            ),
        ];
        let assembled = assemble(
            &request().disclosing(Privacy::Public),
            &knowledge,
            None,
            8_000,
            &EstimatedCounter,
            100,
        )
        .unwrap();
        let texts = assembled.texts().join("\n");
        assert!(texts.contains("public fact"));
        assert!(!texts.contains("private fact"));
    }

    #[test]
    fn stale_knowledge_is_never_selected() {
        let mut stale = record(
            KnowledgeKind::Architecture,
            "outdated design",
            "executor",
            Privacy::Public,
        );
        stale.stale = Some("the source moved".into());
        let assembled =
            assemble(&request(), &[stale], None, 8_000, &EstimatedCounter, 100).unwrap();
        assert!(!assembled.texts().join("\n").contains("outdated design"));
    }

    #[test]
    fn evidence_outranks_suggestion_and_verified_outranks_unverified() {
        let mut suggestion = record(
            KnowledgeKind::ModelSuggestion,
            "maybe a queue",
            "executor",
            Privacy::Public,
        );
        suggestion.verification = Verification::Suggested;
        let evidence = record(
            KnowledgeKind::ExecutionEvidence,
            "the run proved it",
            "executor",
            Privacy::Public,
        );
        let unverified = Record::new(
            KnowledgeKind::VerifiedKnowledge,
            "a note",
            "body",
            "test",
            100,
        )
        .applying_to(crate::knowledge::Applicability::component("executor"));
        let assembled = assemble(
            &request(),
            &[suggestion, unverified, evidence],
            None,
            8_000,
            &EstimatedCounter,
            100,
        )
        .unwrap();
        let optional: Vec<&str> = assembled
            .items
            .iter()
            .filter(|item| !item.mandatory)
            .map(|item| item.source.as_str())
            .collect();
        // Execution evidence outranks a suggestion, and a knowledge note outranks the
        // suggestion it competes with.
        assert_eq!(optional.len(), 3);
        let texts = assembled.texts().join("\n");
        let evidence_at = texts.find("the run proved it").unwrap();
        let note_at = texts.find("a note").unwrap();
        let suggestion_at = texts.find("maybe a queue").unwrap();
        assert!(evidence_at < suggestion_at, "evidence before a suggestion");
        assert!(
            note_at < suggestion_at,
            "a knowledge note before a suggestion"
        );
        // Within one kind, a verified record outranks an unverified one.
        let verified = record(
            KnowledgeKind::VerifiedKnowledge,
            "verified note",
            "executor",
            Privacy::Public,
        );
        let mut unverified = verified.clone();
        unverified.id = "unverified".into();
        unverified.title = "unverified note".into();
        unverified.verification = Verification::Unverified;
        let assembled = assemble(
            &request(),
            &[unverified, verified],
            None,
            8_000,
            &EstimatedCounter,
            100,
        )
        .unwrap();
        let texts = assembled.texts().join("\n");
        assert!(
            texts.find("verified note").unwrap() < texts.find("unverified note").unwrap(),
            "verified before unverified within the same kind"
        );
    }

    #[test]
    fn capacities_from_eight_to_two_hundred_and_fifty_six_thousand_keep_the_mandatory_material() {
        let knowledge: Vec<Record> = (0..60)
            .map(|index| {
                record(
                    KnowledgeKind::VerifiedKnowledge,
                    &format!("fact {index}"),
                    "executor",
                    Privacy::Public,
                )
            })
            .collect();
        let mut previous_selected = None;
        for capacity in [8_000u64, 16_000, 32_000, 64_000, 128_000, 256_000] {
            let assembled = assemble(
                &request(),
                &knowledge,
                Some(&workload()),
                capacity,
                &EstimatedCounter,
                100,
            )
            .unwrap();
            let texts = assembled.texts().join("\n");
            // The same mandatory material at every capacity.
            for required in [
                "Never transmit private content",
                "Make the executor resumable",
                "Acceptance: a resume does not replay a completed step",
                "a: completed",
                "Unresolved risks",
            ] {
                assert!(
                    texts.contains(required),
                    "capacity {capacity} lost {required}"
                );
            }
            assert!(
                assembled.within_capacity(),
                "capacity {capacity} overflowed"
            );
            // A larger window never selects less.
            let selected = assembled
                .items
                .iter()
                .filter(|item| !item.mandatory)
                .count();
            if let Some(previous) = previous_selected {
                assert!(
                    selected >= previous,
                    "capacity {capacity} selected {selected} after {previous}"
                );
            }
            previous_selected = Some(selected);
        }
    }

    #[test]
    fn a_provider_counter_is_used_when_the_caller_has_one() {
        // A counter that charges ten tokens per character shows the count is taken from it.
        let counter = ReportedCounter(|text: &str| text.chars().count() as u64 * 10);
        let assembled = assemble(
            &Request::new("objective").accepting("criterion"),
            &[],
            None,
            1_000,
            &counter,
            0,
        )
        .unwrap();
        // "objective" (9 characters) and "Acceptance: criterion" (21 characters).
        assert_eq!(assembled.mandatory_tokens, (9 + 21) * 10);
        assert!(assembled.total_tokens() > 100);
    }

    #[test]
    fn an_empty_objective_or_missing_acceptance_is_refused() {
        assert_eq!(
            assemble(&Request::new("  "), &[], None, 8_000, &EstimatedCounter, 0),
            Err(ContextRefusal::NoObjective)
        );
        assert_eq!(
            assemble(
                &Request::new("do it"),
                &[],
                None,
                8_000,
                &EstimatedCounter,
                0
            ),
            Err(ContextRefusal::NoAcceptance)
        );
    }
}
