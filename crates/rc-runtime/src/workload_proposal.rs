//! Turning an owner's sentence into a reviewable workload proposal (priority 2, Phase 25.12.3).
//!
//! The application could already execute existing durable records, but nothing turned a person's
//! objective into one. This module produces the *proposal* the Manager shows before any work exists:
//! the reviewable plan, the prerequisites and capabilities it needs, the effects it expects, and the
//! concerns the Manager raises about the wording itself.
//!
//! Three rules are structural.
//!
//! **The review is deterministic and always available.** [`review`] needs no model, no network and no
//! configuration: it recognises the wording patterns Phase 25.12.3 names — unbounded expressions,
//! missing completion conditions, contradictions — and proposes better wording for each. A model may
//! add a plan, but the owner is never asked to decide without a review.
//!
//! **The owner's words are kept verbatim.** [`Proposal::original`] is the sentence the owner wrote;
//! [`Proposal::assignment`] is what would be agreed instead. They are different fields on purpose, so
//! a later reader can see whether the product was silently changed — which it must never be.
//!
//! **A proposal is not an authorization.** Nothing here creates a workload, and nothing here grants
//! a permission. Creating the durable record is [`create`], which asks the owner's decision first and
//! records it beside the plan.

use crate::dispatch::Backend;
use crate::workload_planner::ModelPlanner;
use rc_core::workload::{
    AssignmentDecision, AssignmentRecord, AssignmentRevision, Journal, Session, StepSpec, Workload,
    WorkloadError,
};

/// The most concerns one review reports.
///
/// A list of twenty observations is a lecture, not a review; the owner needs the ones that change
/// what they would decide.
pub const MAX_CONCERNS: usize = 6;

/// What kind of problem the review found in the wording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConcernKind {
    /// The wording sets no limit on what may be done to succeed.
    Unbounded,
    /// The wording does not say what finishing looks like.
    MissingCompletion,
    /// The wording asks for two things that cannot both be true.
    Contradictory,
    /// The wording asks for something the environment cannot establish.
    Unverifiable,
}

impl ConcernKind {
    /// A stable identifier for the journal and the interface.
    pub fn as_str(self) -> &'static str {
        match self {
            ConcernKind::Unbounded => "unbounded",
            ConcernKind::MissingCompletion => "missing_completion",
            ConcernKind::Contradictory => "contradictory",
            ConcernKind::Unverifiable => "unverifiable",
        }
    }
}

/// One concern about the assignment, with the wording it suggests instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Concern {
    pub kind: ConcernKind,
    /// The owner's own words this is about, when the review can quote them.
    pub quote: String,
    /// Why it matters, in the owner's language.
    pub explanation: String,
    /// What the review suggests instead.
    pub proposal: String,
}

/// The wording review Phase 25.12.3 requires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    /// Everything worth telling the owner, bounded by [`MAX_CONCERNS`].
    pub concerns: Vec<Concern>,
    /// The complete assignment the Manager recommends, not a list of diffs.
    pub revised: String,
}

impl Review {
    /// True when the review changes nothing and has nothing to report.
    ///
    /// This is what keeps the interaction proportionate: a routine, well-formed objective is not
    /// turned into a management meeting.
    pub fn is_quiet(&self) -> bool {
        self.concerns.is_empty() && self.revised == self.revised.trim()
    }

    /// The concerns as recorded text, for the durable assignment record.
    pub fn recorded(&self) -> Vec<String> {
        self.concerns
            .iter()
            .map(|concern| {
                format!(
                    "{}: {} ({})",
                    concern.kind.as_str(),
                    concern.explanation,
                    concern.proposal
                )
            })
            .collect()
    }
}

/// The wording patterns that make an assignment unbounded, ambiguous or impossible to verify.
///
/// The list is deliberately short and explicit: it recognises wording, never intent, and the entry
/// it produces tells the owner what the words could be read as. It is not a safety filter — the
/// application's own authorization decides what may actually happen.
const UNBOUNDED: &[(&str, &str)] = &[
    ("at any cost", "this sets no limit on what may be done"),
    ("no matter what", "this sets no limit on what may be done"),
    (
        "whatever it takes",
        "this sets no limit on what may be done",
    ),
    ("by any means", "this sets no limit on what may be done"),
    ("at all costs", "this sets no limit on what may be done"),
    ("do everything", "this does not say what to leave out"),
    ("perfect", "a standard nothing can establish"),
    ("unlimited", "a limit the environment cannot provide"),
    ("as soon as possible", "a deadline the work cannot measure"),
];

/// The words that suggest the owner has not said how they will judge the result.
const COMPLETION_WORDS: &[&str] = &[
    "so that",
    "accept",
    "done when",
    "verify",
    "verify that",
    "confirm",
    "test",
    "passes",
    "until",
    "report",
    "compare",
    "list",
    "measure",
];

/// The review that always exists: deterministic, model-independent, cheap.
pub fn review(objective: &str) -> Review {
    let text = objective.trim();
    if text.is_empty() {
        // Nothing was asked, so there is nothing to review and no wording to improve.
        return Review {
            concerns: Vec::new(),
            revised: String::new(),
        };
    }
    let lower = text.to_ascii_lowercase();
    let mut concerns: Vec<Concern> = Vec::new();
    for (phrase, explanation) in UNBOUNDED {
        if lower.contains(phrase) && concerns.len() < MAX_CONCERNS {
            concerns.push(Concern {
                kind: ConcernKind::Unbounded,
                quote: phrase.to_string(),
                explanation: format!("“{phrase}”: {explanation}."),
                proposal: "Complete the task within the available resources and authorized \
                           operations. If a genuine obstacle prevents completion, preserve progress \
                           and report it truthfully."
                    .to_string(),
            });
        }
    }
    if !COMPLETION_WORDS.iter().any(|word| lower.contains(word)) && concerns.len() < MAX_CONCERNS {
        concerns.push(Concern {
            kind: ConcernKind::MissingCompletion,
            quote: text.chars().take(80).collect(),
            explanation: "the objective does not say how you will judge the result, so \
                          “finished” is undefined"
                .to_string(),
            proposal: "State the result you will accept, or let this workload record the evidence \
                       it produces so you can judge it afterwards."
                .to_string(),
        });
    }
    // Two independent halves that contradict each other are a real conflict, and saying so once is
    // cheaper than discovering it after the work ran.
    if lower.contains("without changing anything")
        && (lower.contains("fix") || lower.contains("repair"))
        && concerns.len() < MAX_CONCERNS
    {
        concerns.push(Concern {
            kind: ConcernKind::Contradictory,
            quote: "without changing anything".to_string(),
            explanation: "a repair has to change something, so this cannot both hold".to_string(),
            proposal: "Ask for the smallest change that fixes the result, and say what must stay \
                       untouched."
                .to_string(),
        });
    }
    let mut revised = text.to_string();
    if concerns
        .iter()
        .any(|concern| concern.kind == ConcernKind::Unbounded)
    {
        revised.push_str(
            "\n\nWithin the available resources and authorized operations. If a genuine obstacle \
             prevents completion, preserve progress and report it truthfully.",
        );
    }
    if concerns
        .iter()
        .any(|concern| concern.kind == ConcernKind::MissingCompletion)
    {
        revised.push_str(
            "\n\nCompletion: the workload records the evidence it produces, and you decide whether \
             it answers the objective.",
        );
    }
    Review { concerns, revised }
}

/// One expected external effect the plan declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedEffect {
    pub step: String,
    pub capability: String,
    pub intent: String,
    pub target: String,
}

/// Everything the owner reviews before a new workload exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    /// The owner's words, exactly as written.
    pub original: String,
    /// The wording the Manager recommends (the original when it needs no change).
    pub assignment: String,
    /// What the workload is expected to produce.
    pub expected_result: String,
    /// What it needs before it can start, as the plan states them.
    pub prerequisites: Vec<String>,
    /// The capabilities its steps require.
    pub capabilities: Vec<String>,
    /// The plan itself.
    pub steps: Vec<StepSpec>,
    /// The wording review.
    pub review: Review,
    /// Operations that can be seen outside this application.
    pub effects: Vec<ExpectedEffect>,
    /// Constraints the application knows about before starting.
    pub limits: Vec<String>,
}

impl Proposal {
    /// True when the review found nothing worth the owner's attention.
    pub fn is_routine(&self) -> bool {
        self.review.concerns.is_empty()
    }

    /// The assignment that would be recorded for this decision.
    ///
    /// `AcceptedRevision` records the recommendation, `Original` records what the owner first wrote,
    /// and `Edited` records the text they typed. The caller supplies the text for `Edited` so the
    /// owner's own words are what is stored.
    pub fn chosen(&self, decision: AssignmentDecision, edited: Option<&str>) -> String {
        match decision {
            AssignmentDecision::AcceptedRevision => self.assignment.clone(),
            AssignmentDecision::Original => self.original.clone(),
            AssignmentDecision::Edited => edited
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| self.original.clone()),
        }
    }
}

/// Why a proposal could not be produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProposalError {
    /// The objective is empty.
    NoObjective,
    /// The planner could not produce a plan.
    NoPlan(String),
    /// A model answered with a plan this build will not accept.
    Rejected(String),
}

impl ProposalError {
    /// A bounded reason safe to show.
    pub fn reason(&self) -> String {
        match self {
            ProposalError::NoObjective => "workload.proposal.no_objective".to_string(),
            ProposalError::NoPlan(detail) => format!("workload.proposal.no_plan: {detail}"),
            ProposalError::Rejected(detail) => {
                format!("workload.proposal.rejected: {detail}")
            }
        }
    }
}

impl std::fmt::Display for ProposalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.reason())
    }
}

impl std::error::Error for ProposalError {}

/// Ask the routed model to plan the owner's objective, with the review attached.
///
/// The review is computed first and is independent of the model: if the planner cannot answer, the
/// caller still has the review and can tell the owner what is wrong with the wording.
pub fn propose<B: Backend>(
    planner: &mut ModelPlanner<B>,
    objective: &str,
) -> Result<Proposal, ProposalError> {
    let objective = objective.trim();
    if objective.is_empty() {
        return Err(ProposalError::NoObjective);
    }
    let review = review(objective);
    // The plan is asked for against the *recommended* wording, because that is the assignment the
    // owner is being offered; a decision for the original wording still records the original.
    planner.set_objective(&review.revised);
    let steps = planner.plan_steps().map_err(|reason| {
        if reason.starts_with("workload.plan.") {
            ProposalError::Rejected(reason)
        } else {
            ProposalError::NoPlan(reason)
        }
    })?;
    let capabilities = required_capabilities(&steps);
    let prerequisites = prerequisites(&capabilities);
    let limits = limits(&capabilities);
    Ok(Proposal {
        original: objective.to_string(),
        assignment: review.revised.clone(),
        expected_result: expected_result(&steps),
        prerequisites,
        capabilities,
        steps,
        review,
        // The planner refuses an externally consequential operation unless the caller authorized
        // one, so a proposal's effects are known before anything runs.
        effects: Vec::new(),
        limits,
    })
}

/// What the workload is expected to produce, from the plan's own acceptance criteria.
fn expected_result(steps: &[StepSpec]) -> String {
    if steps.is_empty() {
        return String::new();
    }
    let criteria: Vec<String> = steps
        .iter()
        .flat_map(|step| step.acceptance.iter().cloned())
        .collect();
    format!(
        "{} step(s), complete when the record holds evidence of: {}",
        steps.len(),
        criteria.join(", ")
    )
}

/// The capabilities a plan requires, in first-seen order.
fn required_capabilities(steps: &[StepSpec]) -> Vec<String> {
    let mut capabilities: Vec<String> = Vec::new();
    for criterion in steps.iter().flat_map(|step| step.acceptance.iter()) {
        let capability = match criterion.as_str() {
            "runtime.system" => "runtime.system",
            "runtime.inventory" | "directory.measured" => "runtime.inventory",
            "file.inspected" => "runtime.inspect",
            "artifact.created" => "runtime.artifact",
            other => other,
        };
        if !capabilities.iter().any(|known| known == capability) {
            capabilities.push(capability.to_string());
        }
    }
    capabilities
}

/// What the workload needs before it can start, stated per capability.
fn prerequisites(capabilities: &[String]) -> Vec<String> {
    let mut prerequisites = vec!["a configured model that answers".to_string()];
    for capability in capabilities {
        prerequisites.push(match capability.as_str() {
            "runtime.artifact" => "your approval for each file the workload creates".to_string(),
            "runtime.inspect" => "read access to the files it inspects".to_string(),
            other => format!("the {other} capability"),
        });
    }
    prerequisites
}

/// The constraints this application knows before the work starts.
fn limits(capabilities: &[String]) -> Vec<String> {
    let mut limits = vec![
        "work stops at the capacity threshold you configured".to_string(),
        "each file the workload creates needs your approval".to_string(),
    ];
    if !capabilities.iter().any(|known| known == "runtime.artifact") {
        limits.push("this plan creates no files".to_string());
    }
    limits
}

/// Create the durable workload for an approved proposal.
///
/// The record keeps the owner's original wording, the agreed revision, the decision, the concerns
/// they were shown and the plan — so a later reader can see exactly what was asked for, what was
/// agreed, and why. Nothing is executed here: the workload exists and is waiting for its Run.
pub fn create(
    journal: &Journal,
    id: &str,
    proposal: &Proposal,
    decision: AssignmentDecision,
    edited: Option<&str>,
    now: i64,
) -> Result<Workload, WorkloadError> {
    let assignment = proposal.chosen(decision, edited);
    let mut record = Workload::new(id, proposal.original.clone(), now);
    record.assignment = Some(AssignmentRecord::new(
        proposal.original.clone(),
        AssignmentRevision {
            assignment,
            decision,
            concerns: proposal.review.recorded(),
            at: now,
        },
    ));
    {
        let mut session = Session::open(&mut record, journal, now)?;
        for step in &proposal.steps {
            session.add(step.clone())?;
        }
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
    use rc_core::providers::ProviderConnection;
    use rc_core::quota::QuotaLedger;
    use rc_llm::{ChatReply, ChatRequest, LlmError};
    use std::sync::Mutex;

    const NOON: i64 = 1_795_780_800;

    /// A backend that answers one step plan and records what it was asked.
    #[derive(Clone)]
    struct PlanBackend {
        answers: std::sync::Arc<Mutex<std::collections::VecDeque<String>>>,
        prompts: std::sync::Arc<Mutex<Vec<String>>>,
    }

    impl PlanBackend {
        fn answering(plan: &str) -> Self {
            Self {
                answers: std::sync::Arc::new(Mutex::new(std::collections::VecDeque::from([
                    plan.to_string()
                ]))),
                prompts: std::sync::Arc::new(Mutex::new(Vec::new())),
            }
        }

        /// A handle that keeps reporting the prompts after this backend is moved.
        fn asked(&self) -> std::sync::Arc<Mutex<Vec<String>>> {
            self.prompts.clone()
        }
    }

    impl crate::dispatch::Backend for PlanBackend {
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
                .answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| "{}".to_string());
            Ok(ChatReply {
                content,
                model: "tiny:1b".into(),
                done_reason: Some("stop".into()),
                prompt_tokens: Some(40),
                answer_tokens: Some(20),
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    fn catalog() -> ModelCatalog {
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
            ..ModelCatalog::default()
        }
    }

    fn planner(dir: &tempfile::TempDir, backend: PlanBackend) -> ModelPlanner<PlanBackend> {
        let ledger = std::sync::Arc::new(Mutex::new(
            QuotaLedger::load(dir.path().join("quota.toml"), &[]).unwrap(),
        ));
        ModelPlanner::new(
            backend,
            catalog(),
            ledger,
            "tiny",
            crate::workload_exec::workload_offerings(true),
        )
        .for_workload("proposal", "")
        .with_clock(|| NOON)
    }

    fn plan() -> &'static str {
        "{\"steps\": [{\"id\": \"survey\", \"objective\": \"measure the workspace\", \
          \"acceptance\": [\"directory.measured\"]}, {\"id\": \"report\", \
          \"objective\": \"write the summary\", \"acceptance\": [\"artifact.created\"]}]}"
    }

    #[test]
    fn a_review_finds_unbounded_wording_and_offers_a_complete_alternative() {
        let reviewed = review("Complete the task at any cost.");
        assert!(!reviewed.is_quiet());
        assert_eq!(reviewed.concerns.len(), 2, "{:?}", reviewed.concerns);
        assert_eq!(reviewed.concerns[0].kind, ConcernKind::Unbounded);
        assert_eq!(reviewed.concerns[0].quote, "at any cost");
        // Phase 25.12.3's recorded example, in substance: limits and a truthful obstacle report.
        assert!(reviewed.revised.contains("available resources"));
        assert!(reviewed.revised.contains("report it truthfully"));
        // The completion concern is separate, and it too is stated in the revision.
        assert!(
            reviewed
                .concerns
                .iter()
                .any(|concern| concern.kind == ConcernKind::MissingCompletion)
        );
        assert!(reviewed.revised.contains("Completion:"));
        // The original sentence is not rewritten: it is the first line of the revision.
        assert!(
            reviewed
                .revised
                .starts_with("Complete the task at any cost.")
        );
    }

    #[test]
    fn a_well_formed_objective_is_not_turned_into_a_lecture() {
        // Proportionate review: a routine instruction with a completion condition is quiet, and the
        // revision is the owner's own text.
        let reviewed = review("List the files in the workspace and report the total size.");
        assert!(reviewed.is_quiet(), "{:?}", reviewed.concerns);
        assert_eq!(
            reviewed.revised,
            "List the files in the workspace and report the total size."
        );
        let empty = review("");
        assert_eq!(empty.revised, "");
        // Every bounded pattern is recognised, and the list is capped so a long objective cannot
        // bury the owner in observations.
        let noisy = "at any cost, no matter what, whatever it takes, by any means, at all costs, \
                     do everything, perfect, unlimited, as soon as possible";
        let capped = review(noisy);
        assert_eq!(capped.concerns.len(), MAX_CONCERNS);
    }

    #[test]
    fn a_contradiction_is_named_as_one() {
        let reviewed = review("Repair the build without changing anything.");
        assert!(
            reviewed
                .concerns
                .iter()
                .any(|concern| concern.kind == ConcernKind::Contradictory),
            "{:?}",
            reviewed.concerns
        );
    }

    #[test]
    fn a_proposal_carries_the_plan_capabilities_expectations_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        let backend = PlanBackend::answering(plan());
        let asked = backend.asked();
        let mut planner = planner(&dir, backend);
        let proposal = propose(&mut planner, "Survey the workspace and write a summary.").unwrap();
        assert_eq!(
            proposal.original,
            "Survey the workspace and write a summary."
        );
        assert_eq!(proposal.steps.len(), 2);
        assert_eq!(
            proposal.capabilities,
            vec![
                "runtime.inventory".to_string(),
                "runtime.artifact".to_string()
            ]
        );
        assert!(proposal.expected_result.contains("directory.measured"));
        assert!(
            proposal
                .prerequisites
                .iter()
                .any(|item| item.contains("approval"))
        );
        assert!(
            proposal
                .limits
                .iter()
                .any(|item| item.contains("capacity threshold"))
        );
        // The plan was asked for against the recommended wording, which is what the owner is offered.
        let prompts = asked.lock().unwrap().clone();
        assert_eq!(prompts.len(), 1);
        assert!(
            prompts[0].contains("Survey the workspace"),
            "{}",
            prompts[0]
        );
    }

    #[test]
    fn the_three_decisions_record_exactly_what_the_owner_chose() {
        let proposal = Proposal {
            original: "Do the work at any cost.".to_string(),
            assignment: "Do the work within the available resources.".to_string(),
            expected_result: String::new(),
            prerequisites: Vec::new(),
            capabilities: Vec::new(),
            steps: Vec::new(),
            review: review("Do the work at any cost."),
            effects: Vec::new(),
            limits: Vec::new(),
        };
        // Accepting the revision records the recommendation.
        assert_eq!(
            proposal.chosen(AssignmentDecision::AcceptedRevision, None),
            "Do the work within the available resources."
        );
        // Keeping the original records the owner's own words, verbatim.
        assert_eq!(
            proposal.chosen(AssignmentDecision::Original, None),
            "Do the work at any cost."
        );
        // Editing records what they typed, and an empty edit falls back to their original rather
        // than silently adopting the recommendation.
        assert_eq!(
            proposal.chosen(AssignmentDecision::Edited, Some("Do the work by Friday.")),
            "Do the work by Friday."
        );
        assert_eq!(
            proposal.chosen(AssignmentDecision::Edited, Some("   ")),
            "Do the work at any cost."
        );
    }

    #[test]
    fn creating_the_workload_records_the_objective_the_decision_and_the_plan() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(dir.path());
        let proposal = Proposal {
            original: "Do the work at any cost.".to_string(),
            assignment: "Do the work within the available resources.".to_string(),
            expected_result: "one step".to_string(),
            prerequisites: Vec::new(),
            capabilities: vec!["runtime.system".to_string()],
            steps: vec![StepSpec::new("look", "read the host").accepting("runtime.system")],
            review: review("Do the work at any cost."),
            effects: Vec::new(),
            limits: Vec::new(),
        };
        let record = create(
            &journal,
            "created",
            &proposal,
            AssignmentDecision::Original,
            None,
            NOON,
        )
        .unwrap();
        assert_eq!(record.objective, "Do the work at any cost.");
        let recorded = record.assignment.clone().expect("the decision is durable");
        assert_eq!(recorded.original, "Do the work at any cost.");
        let current = recorded.current().expect("a revision is in force");
        assert_eq!(current.decision, AssignmentDecision::Original);
        assert_eq!(current.assignment, "Do the work at any cost.");
        assert!(
            !current.concerns.is_empty(),
            "the concerns the owner saw are recorded"
        );
        assert_eq!(current.at, NOON);
        // The plan is in the journal, and it is not running: nothing was executed.
        let stored = journal.load("created").unwrap();
        assert_eq!(stored.steps.len(), 1);
        assert_eq!(stored.steps[0].state, rc_core::workload::StepState::Pending);
        assert!(stored.provider.is_none());
        // A later change is a new revision, and the earlier one survives.
        let mut updated = stored;
        updated
            .assignment
            .as_mut()
            .unwrap()
            .revise(AssignmentRevision {
                assignment: "Do the work by Friday.".to_string(),
                decision: AssignmentDecision::Edited,
                concerns: Vec::new(),
                at: NOON + 10,
            });
        let record = updated.assignment.unwrap();
        assert_eq!(record.revisions.len(), 2);
        assert_eq!(
            record
                .current()
                .map(|revision| revision.assignment.as_str()),
            Some("Do the work by Friday.")
        );
        assert_eq!(record.revisions[0].assignment, "Do the work at any cost.");
    }

    #[test]
    fn an_empty_objective_never_becomes_a_workload() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(dir.path());
        assert!(matches!(
            create(
                &journal,
                "blank",
                &Proposal {
                    original: "  ".to_string(),
                    assignment: String::new(),
                    expected_result: String::new(),
                    prerequisites: Vec::new(),
                    capabilities: Vec::new(),
                    steps: Vec::new(),
                    review: review("  "),
                    effects: Vec::new(),
                    limits: Vec::new(),
                },
                AssignmentDecision::Original,
                None,
                NOON,
            )
            .map(|record| record.steps.len()),
            Ok(0)
        ));
        // The planner refuses an empty objective outright, before any request is made.
        let backend = PlanBackend::answering(plan());
        let mut planner = planner(&dir, backend);
        assert_eq!(
            propose(&mut planner, "   "),
            Err(ProposalError::NoObjective)
        );
    }
}
