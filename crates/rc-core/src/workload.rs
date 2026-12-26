//! Recoverable workload state: a step is journaled before it runs and after it is verified.
//!
//! This is not a second checkpoint engine. It extends the contract the application already
//! keeps in `model::checkpoint` — a versioned record published atomically and proven
//! readable before it is trusted — to the state a *workload* needs when the process, the
//! provider or the inference quota disappears mid-step.
//!
//! The rules are deliberately severe, because a model may stop at any moment and nothing
//! here may depend on it producing a final summary:
//!
//! * a step may not begin unless its pre-execution record is durably readable;
//! * a step may not become [`StepState::Completed`] without typed evidence that satisfies
//!   every acceptance criterion, and a model's own claim never satisfies one;
//! * a step that started and has no recorded end is never replayed blindly — it is
//!   classified, and an unknown outcome asks the human;
//! * a transition that could not be recorded does not happen, and one whose *durability*
//!   could not be confirmed blocks further transitions until the disk is reconciled.
//!
//! Records never hold credentials: free-form text is scrubbed before it is serialized, and
//! a provider is named by a label that is refused if it looks like a secret.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Schema version of the on-disk workload record.
///
/// Version 2 added typed evidence and recorded operations. A version 1 record still loads;
/// its plain-string evidence becomes [`EvidenceKind::ModelClaim`], which cannot satisfy an
/// acceptance criterion, so an old record cannot claim a completion its evidence never
/// supported.
pub const SCHEMA_VERSION: u32 = 2;

/// How long a writer lock is trusted before another writer may take it over.
///
/// A crashed process must not block its workload for ever, and a live one must not be
/// silently displaced. Ninety seconds is longer than any transition here takes and shorter
/// than a person's patience.
pub const LOCK_TTL_SECONDS: i64 = 90;

/// Where one step stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    /// Known, not yet prepared.
    Pending,
    /// Its pre-execution record was persisted; it has not started.
    Prepared,
    /// It started. The process may die here, which is why this state exists at all.
    Running,
    /// The effect happened and its evidence is being checked.
    Verifying,
    /// Verified, with its post-execution record persisted.
    Completed,
    /// It started and no end was recorded.
    Interrupted,
    /// It ended in a failure that is recorded.
    Failed,
    /// It cannot proceed: a dependency, an authorization or a resource is missing.
    Blocked,
}

impl StepState {
    /// The stable name used in records and tests.
    pub fn name(self) -> &'static str {
        match self {
            StepState::Pending => "pending",
            StepState::Prepared => "prepared",
            StepState::Running => "running",
            StepState::Verifying => "verifying",
            StepState::Completed => "completed",
            StepState::Interrupted => "interrupted",
            StepState::Failed => "failed",
            StepState::Blocked => "blocked",
        }
    }

    /// True when the step is over, whatever the outcome.
    pub fn is_terminal(self) -> bool {
        matches!(self, StepState::Completed | StepState::Failed)
    }

    /// True when the step was started and has no recorded end.
    pub fn is_unfinished(self) -> bool {
        matches!(self, StepState::Running | StepState::Verifying)
    }
}

/// The kind of proof behind one piece of evidence.
///
/// This is what stops a model from marking its own assertion as a verified completion: only
/// the kinds other than [`EvidenceKind::ModelClaim`] can satisfy an acceptance criterion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    /// A deterministic tool or filesystem operation reported this.
    ToolResult,
    /// A test the application ran, independent of the model, observed this.
    IndependentTest,
    /// A person accepted it.
    HumanAcceptance,
    /// A recorded content fingerprint of an artifact.
    ArtifactFingerprint,
    /// The model said so. Evidence of what it said, never proof that it is true.
    ModelClaim,
}

impl EvidenceKind {
    pub fn name(self) -> &'static str {
        match self {
            EvidenceKind::ToolResult => "tool_result",
            EvidenceKind::IndependentTest => "independent_test",
            EvidenceKind::HumanAcceptance => "human_acceptance",
            EvidenceKind::ArtifactFingerprint => "artifact_fingerprint",
            EvidenceKind::ModelClaim => "model_claim",
        }
    }

    /// True when this kind may satisfy an acceptance criterion.
    pub fn satisfies(self) -> bool {
        !matches!(self, EvidenceKind::ModelClaim)
    }
}

/// One piece of verification evidence, tied to the criterion it answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Evidence {
    /// The acceptance criterion this answers, word for word.
    pub criterion: String,
    pub kind: EvidenceKind,
    /// What was observed. Scrubbed before it reaches the disk.
    pub detail: String,
}

impl Evidence {
    /// Evidence about one criterion.
    pub fn new(
        criterion: impl Into<String>,
        kind: EvidenceKind,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            criterion: criterion.into(),
            kind,
            detail: detail.into(),
        }
    }

    /// Evidence that something happened, without claiming a criterion.
    pub fn note(kind: EvidenceKind, detail: impl Into<String>) -> Self {
        Self {
            criterion: String::new(),
            kind,
            detail: detail.into(),
        }
    }

    fn satisfies(&self, criterion: &str) -> bool {
        self.kind.satisfies() && self.criterion == criterion
    }
}

impl<'de> Deserialize<'de> for Evidence {
    /// Accept the version 1 shape (a bare string) as a model claim.
    ///
    /// A string evidence cannot name a criterion and cannot claim a kind, so it is recorded
    /// as what it is — something the model said — and it satisfies nothing.
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Incoming {
            Legacy(String),
            Full {
                criterion: String,
                kind: EvidenceKind,
                detail: String,
            },
        }
        Ok(match Incoming::deserialize(deserializer)? {
            Incoming::Legacy(text) => Evidence {
                criterion: String::new(),
                kind: EvidenceKind::ModelClaim,
                detail: text,
            },
            Incoming::Full {
                criterion,
                kind,
                detail,
            } => Evidence {
                criterion,
                kind,
                detail,
            },
        })
    }
}

/// Where one operation inside a step stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationState {
    /// Intent recorded, effect not observed.
    Intent,
    /// The effect is observed and recorded.
    Done,
    /// The effect may or may not have happened.
    Unknown,
}

/// One consequential operation inside a step.
///
/// A step that changes several things is not allowed to become an opaque block: each
/// operation is named, so a resume can say exactly how far the step got.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationRecord {
    /// Stable identifier inside the step, so a retry can be recognised as the same work.
    pub id: String,
    /// What it is meant to do.
    pub intent: String,
    pub state: OperationState,
    pub recorded: i64,
}

impl OperationRecord {
    /// A fresh intent.
    pub fn new(id: impl Into<String>, intent: impl Into<String>, recorded: i64) -> Self {
        Self {
            id: id.into(),
            intent: intent.into(),
            state: OperationState::Intent,
            recorded,
        }
    }
}

/// A versioned specification of what a step is supposed to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepSpec {
    /// Stable step identifier, unique inside its workload.
    pub id: String,
    /// Version of the specification itself, so a resume can tell it changed.
    pub spec_version: u32,
    /// What the step is for, in the owner's words.
    pub objective: String,
    /// How completion is judged. An empty list means the step can never complete.
    pub acceptance: Vec<String>,
    /// Steps that must be [`StepState::Completed`] first.
    pub dependencies: Vec<String>,
    /// Source and artifact references the step consumes.
    pub inputs: Vec<String>,
    /// Authorization references that apply, by name — never the grant itself.
    pub authorization: Vec<String>,
    /// What the step is expected to change or publish.
    pub expected_effects: Vec<String>,
    /// How a human picks it up if the process dies, when there is a way.
    pub recovery: Option<String>,
}

impl StepSpec {
    /// A step with the minimum a caller must decide.
    pub fn new(id: impl Into<String>, objective: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            spec_version: 1,
            objective: objective.into(),
            acceptance: Vec::new(),
            dependencies: Vec::new(),
            inputs: Vec::new(),
            authorization: Vec::new(),
            expected_effects: Vec::new(),
            recovery: None,
        }
    }

    /// Record one acceptance criterion.
    pub fn accepting(mut self, criterion: impl Into<String>) -> Self {
        self.acceptance.push(criterion.into());
        self
    }

    /// Depend on another step.
    pub fn after(mut self, step: impl Into<String>) -> Self {
        self.dependencies.push(step.into());
        self
    }

    /// Record an authorization this step relies on.
    pub fn authorized_by(mut self, reference: impl Into<String>) -> Self {
        self.authorization.push(reference.into());
        self
    }

    /// Record an input reference.
    pub fn reading(mut self, reference: impl Into<String>) -> Self {
        self.inputs.push(reference.into());
        self
    }

    /// Record an expected effect.
    pub fn affecting(mut self, effect: impl Into<String>) -> Self {
        self.expected_effects.push(effect.into());
        self
    }

    /// Record how a human resumes this step.
    pub fn recovering(mut self, hint: impl Into<String>) -> Self {
        self.recovery = Some(hint.into());
        self
    }
}

/// One artifact a step changed, by reference rather than by copy.
///
/// A reference is not a backup: a fingerprint proves what was there, not that it can be
/// restored. Recovery material lives in the artifact store, and this only points at it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedArtifact {
    pub reference: String,
    /// Content fingerprint after the change, when it is known.
    pub fingerprint: Option<String>,
    /// Where the pre-change copy is kept, when one was taken.
    pub recovery: Option<String>,
}

/// What the owner decided when the Manager reviewed the assignment (25.12.4).
///
/// The four decisions are the owner's, and the fourth one - "use the original despite the
/// recommendations" - is recorded as a decision rather than as an absence of review: the
/// application must not repeatedly re-argue a question the owner has answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssignmentDecision {
    /// The owner accepted the Manager's revised wording.
    AcceptedRevision,
    /// The owner edited the wording themselves.
    Edited,
    /// The owner kept their own original wording, having read the recommendations.
    Original,
}

impl AssignmentDecision {
    /// A stable identifier for the journal and the status surface.
    pub fn as_str(self) -> &'static str {
        match self {
            AssignmentDecision::AcceptedRevision => "accepted_revision",
            AssignmentDecision::Edited => "edited",
            AssignmentDecision::Original => "original",
        }
    }
}

/// One approved version of the assignment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssignmentRevision {
    /// What was agreed, verbatim.
    pub assignment: String,
    /// How the owner arrived at it.
    pub decision: AssignmentDecision,
    /// The concerns the owner was shown when they decided, in the record's own words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub concerns: Vec<String>,
    /// When the owner decided.
    pub at: i64,
}

/// The owner's assignment decision and every revision it produced.
///
/// A change during execution creates a new revision rather than editing the old one, so completed
/// work is neither silently invalidated nor silently kept (25.12.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssignmentRecord {
    /// The owner's own words, exactly as they first described the result they want.
    pub original: String,
    /// Every approved revision, oldest first. The last one is in force.
    pub revisions: Vec<AssignmentRevision>,
}

impl AssignmentRecord {
    /// A record with the owner's first decision.
    pub fn new(original: impl Into<String>, revision: AssignmentRevision) -> Self {
        Self {
            original: original.into(),
            revisions: vec![revision],
        }
    }

    /// The assignment currently in force.
    pub fn current(&self) -> Option<&AssignmentRevision> {
        self.revisions.last()
    }

    /// Add a later revision, keeping every earlier one.
    pub fn revise(&mut self, revision: AssignmentRevision) {
        self.revisions.push(revision);
    }
}

/// The recorded state of one step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRecord {
    pub spec: StepSpec,
    pub state: StepState,
    /// The state this step was in when it was interrupted, so a resume can classify it.
    ///
    /// Without this an interrupted step is indistinguishable from one that never ran, and
    /// "interrupted" would quietly become "safe to replay".
    #[serde(default)]
    pub interrupted_from: Option<StepState>,
    /// The provider label this step was prepared under. Never a credential.
    pub provider: Option<String>,
    pub prepared: Option<i64>,
    pub started: Option<i64>,
    pub finished: Option<i64>,
    pub outcome: Option<String>,
    pub evidence: Vec<Evidence>,
    pub limitations: Vec<String>,
    pub errors: Vec<String>,
    pub changed: Vec<ChangedArtifact>,
    /// Consequential operations inside this step, in the order they were attempted.
    #[serde(default)]
    pub operations: Vec<OperationRecord>,
    /// The step that should run next once this one is done, when the caller knows.
    pub next: Option<String>,
}

impl StepRecord {
    fn new(spec: StepSpec) -> Self {
        Self {
            spec,
            state: StepState::Pending,
            interrupted_from: None,
            provider: None,
            prepared: None,
            started: None,
            finished: None,
            outcome: None,
            evidence: Vec::new(),
            limitations: Vec::new(),
            errors: Vec::new(),
            changed: Vec::new(),
            operations: Vec::new(),
            next: None,
        }
    }

    /// The acceptance criteria that no acceptable evidence answers yet.
    pub fn unmet(&self) -> Vec<&str> {
        self.spec
            .acceptance
            .iter()
            .filter(|criterion| {
                !self
                    .evidence
                    .iter()
                    .any(|evidence| evidence.satisfies(criterion))
            })
            .map(String::as_str)
            .collect()
    }

    /// True when every acceptance criterion has evidence that may satisfy it.
    pub fn satisfied(&self) -> bool {
        !self.spec.acceptance.is_empty() && self.unmet().is_empty()
    }

    /// Operations whose outcome is recorded.
    pub fn completed_operations(&self) -> usize {
        self.operations
            .iter()
            .filter(|operation| operation.state == OperationState::Done)
            .count()
    }
}

/// How a started-but-unfinished step is classified on resume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// It certainly did not execute, so it may be prepared again.
    NotExecuted { step: String },
    /// Some operations inside it are recorded as done. It must be reconciled, not replayed.
    PartiallyExecuted {
        step: String,
        done: usize,
        total: usize,
    },
    /// It ran, produced evidence, and no end was recorded.
    ExecutedUnverified { step: String, evidence: Vec<String> },
    /// Its acceptance criteria are all answered, but completion was never persisted.
    VerifiedNotRecorded { step: String },
    /// It started and nothing says what happened. Never replayed automatically.
    Unknown { step: String },
}

impl Recovery {
    /// The step this classification is about.
    pub fn step(&self) -> &str {
        match self {
            Recovery::NotExecuted { step }
            | Recovery::PartiallyExecuted { step, .. }
            | Recovery::ExecutedUnverified { step, .. }
            | Recovery::VerifiedNotRecorded { step }
            | Recovery::Unknown { step } => step,
        }
    }

    /// True when only a human or a reconciling read of the real world can decide.
    pub fn needs_human(&self) -> bool {
        matches!(
            self,
            Recovery::PartiallyExecuted { .. }
                | Recovery::ExecutedUnverified { .. }
                | Recovery::Unknown { .. }
        )
    }
}

/// What a human decided about an interrupted step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// It did not happen; prepare it again.
    NotExecuted,
    /// It happened and the caller supplies the evidence.
    Completed,
    /// It failed and will not be retried as it stands.
    Failed,
    /// Nobody can tell; stop and ask.
    NeedsHuman,
}

/// One recorded move of a workload from one provider to another.
///
/// Labels only, never credentials or endpoints with embedded secrets: this is the history an owner
/// reads to understand why their work keeps moving, and a history that leaks is worse than none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoverRecord {
    /// The provider the workload left.
    pub from: String,
    /// The provider the workload moved to.
    pub to: String,
    /// Why the move happened, when the reason was established.
    pub reason: crate::provider_capacity::PauseKind,
    /// Unix seconds.
    pub at: i64,
}

/// Typed durable wait the agent runtime is observing for one task.
///
/// Waiting is deterministic code with zero model requests. The record lives in the
/// existing workload ledger so it is published with the same single-writer lock,
/// atomic write, revision and crash-recovery owner as the rest of the task state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitKind {
    /// Complete after a monotonic duration relative to registration.
    Delay { due_at: i64 },
    /// Complete at an absolute clock second (controlled clocks in tests).
    WaitUntil { at: i64 },
    /// Complete when a local file reaches the requested presence state.
    File { path: String, present: bool },
    /// Complete when a captured local process identity is observed gone.
    /// `started` is the shared platform creation token; a changed token means the
    /// original process was replaced (PID reuse), not that it still runs.
    Process {
        pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started: Option<String>,
    },
    /// Complete when the target workload task records a terminal outcome.
    Agent {
        workload_id: String,
        task_id: String,
    },
    /// Complete when an authorized external event is delivered under `key`.
    Event { key: String },
    /// Composite: all referenced sibling waits in this workload reached a terminal
    /// outcome; succeeds only when every child succeeded.
    All { children: Vec<String> },
    /// Composite: succeeds on the first child terminal success; fails only when all
    /// children are terminal without a success.
    Any { children: Vec<String> },
    /// Composite: succeeds once `required` children succeeded; fails when the
    /// remaining children can no longer reach that count.
    Quorum {
        children: Vec<String>,
        required: u32,
    },
    /// Continue a named next task after a dependency wait reaches terminal success;
    /// the dependency itself is preserved independently.
    ContinueWith { wait_id: String, next_task: String },
}

impl WaitKind {
    pub fn name(&self) -> &'static str {
        match self {
            WaitKind::Delay { .. } => "delay",
            WaitKind::WaitUntil { .. } => "wait_until",
            WaitKind::File { .. } => "file",
            WaitKind::Process { .. } => "process",
            WaitKind::Agent { .. } => "agent",
            WaitKind::Event { .. } => "event",
            WaitKind::All { .. } => "wait_all",
            WaitKind::Any { .. } => "wait_any",
            WaitKind::Quorum { .. } => "wait_quorum",
            WaitKind::ContinueWith { .. } => "continue_with",
        }
    }
}

/// Lifecycle of one durable wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitStatus {
    Pending,
    Ready,
    /// A worker holds a durable lease to resume this wake; the event is retained
    /// until the work is acknowledged or the lease is safely recovered.
    Claimed,
    /// The worker recorded that context/provider resumption started.
    Resuming,
    /// Terminal acknowledged/consumed wake (never silently lost before ack).
    Consumed,
    Cancelled,
    TimedOut,
    /// A crashed resume may have sent an external/charged effect and its outcome is
    /// not known; it is never auto-retried without an explicit decision.
    OutcomeUnknown,
}

impl WaitStatus {
    pub fn name(self) -> &'static str {
        match self {
            WaitStatus::Pending => "pending",
            WaitStatus::Ready => "ready",
            WaitStatus::Claimed => "claimed",
            WaitStatus::Resuming => "resuming",
            WaitStatus::Consumed => "consumed",
            WaitStatus::Cancelled => "cancelled",
            WaitStatus::TimedOut => "timed_out",
            WaitStatus::OutcomeUnknown => "outcome_unknown",
        }
    }
}

/// Verified outcome carried by a completed wait or dependent task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitOutcome {
    Succeeded,
    Failed(String),
    Cancelled,
    TimedOut,
    Unknown,
}

/// One typed waiting observation attached to a task and logical agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitRecord {
    /// Stable wait identifier inside the workload.
    pub id: String,
    /// Stable task/step identifier whose work is paused.
    pub task_id: String,
    /// Logical agent identity, separate from any model process/attempt.
    pub agent_id: String,
    /// The expected event/condition.
    pub kind: WaitKind,
    pub status: WaitStatus,
    pub created_at: i64,
    /// Optional overall timeout for this wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<i64>,
    /// When the condition was verified, when it became ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_at: Option<i64>,
    /// Verified result once ready or terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<WaitOutcome>,
    /// Monotonic wake counter; duplicate events cannot increment it twice.
    #[serde(default)]
    pub wake_generation: u64,
    /// Worker that currently owns the claim/resume lease.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    /// Durable claim lease expiry (unix seconds); a crash lets another worker reclaim
    /// only after this time, with a new fencing attempt number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_until: Option<i64>,
    /// Fencing token incremented on every claim/reclaim.
    #[serde(default)]
    pub claim_attempt: u64,
    /// When the worker started resuming context for this wake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_started_at: Option<i64>,
    /// True once a potentially charged/external effect may have started.
    #[serde(default)]
    pub external_effect_started: bool,
    /// Authorized receipt/id of the external effect, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_receipt: Option<String>,
    /// Durable result recorded before acknowledgement; a reclaimed worker can finish
    /// acknowledgement without repeating the effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_result: Option<WaitOutcome>,
    /// When the wake was finally acknowledged/consumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_at: Option<i64>,
    /// Last verified event/detail code (never credentials or prompt content).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event: Option<String>,
}

/// Durable scheduler state of one logical agent task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentTaskState {
    Ready,
    Waiting,
    Paused,
    Completed,
    Failed,
    Cancelled,
    OutcomeUnknown,
}

impl AgentTaskState {
    pub fn name(self) -> &'static str {
        match self {
            AgentTaskState::Ready => "ready",
            AgentTaskState::Waiting => "waiting",
            AgentTaskState::Paused => "paused",
            AgentTaskState::Completed => "completed",
            AgentTaskState::Failed => "failed",
            AgentTaskState::Cancelled => "cancelled",
            AgentTaskState::OutcomeUnknown => "outcome_unknown",
        }
    }
}

/// One accepted assignment revision of an agent task, kept so context regeneration
/// preserves the original assignment and every valid owner amendment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssignmentChange {
    pub revision: u64,
    pub prompt: String,
    pub at: i64,
}

/// One task owned by a logical agent and a project, stored in the existing
/// workload record so scheduling state and waits share one lock and checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTaskRecord {
    pub task_id: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub task_revision: u64,
    #[serde(default)]
    pub scope_digest: String,
    /// Active user assignment/instruction for this task (scrubbed before persistence).
    #[serde(default)]
    pub task_prompt: String,
    /// Original assignment at submission; never overwritten by a revision.
    #[serde(default)]
    pub original_prompt: String,
    /// Original task revision at submission.
    #[serde(default)]
    pub original_revision: u64,
    /// Every accepted assignment revision in order, original first (scrubbed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignment_history: Vec<AssignmentChange>,
    pub agent_id: String,
    pub project_id: String,
    /// Logical provider binding name resolved by the scheduler, never a credential.
    pub provider_binding: String,
    pub priority: i64,
    pub state: AgentTaskState,
    /// Opaque task working-context checkpoint (scrubbed before persistence).
    #[serde(default)]
    pub context: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_id: Option<String>,
    /// Dependent agent tasks for a WaitAll-style delegation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wait_targets: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub attempts: u64,
    #[serde(default)]
    pub tokens: u64,
    /// Estimated non-billed input tokens (for example image-token estimates where the
    /// provider does not report image usage). Kept separate from measured provider tokens.
    #[serde(default)]
    pub estimated_tokens: u64,
    /// Owner-selected personality block for this task (data only; never authority).
    #[serde(default)]
    pub soul_prompt: String,
    /// Real durable telemetry: first provider step start, accumulated active and
    /// waiting milliseconds, and the last measured step speed in hundredths tok/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_since: Option<i64>,
    #[serde(default)]
    pub waiting_ms: u64,
    #[serde(default)]
    pub active_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_basis_points: Option<u32>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Kind of decision an agent asks its owner to make through the Agent Inbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxRequestKind {
    Question,
    Clarification,
    Choice,
    Approval,
    Access,
    RemoteTransfer,
    ProviderChange,
    Cost,
    SourceConflict,
    OutcomeUnknown,
}

impl InboxRequestKind {
    pub fn name(self) -> &'static str {
        match self {
            InboxRequestKind::Question => "question",
            InboxRequestKind::Clarification => "clarification",
            InboxRequestKind::Choice => "choice",
            InboxRequestKind::Approval => "approval",
            InboxRequestKind::Access => "access",
            InboxRequestKind::RemoteTransfer => "remote_transfer",
            InboxRequestKind::ProviderChange => "provider_change",
            InboxRequestKind::Cost => "cost",
            InboxRequestKind::SourceConflict => "source_conflict",
            InboxRequestKind::OutcomeUnknown => "outcome_unknown",
        }
    }

    /// Whether a reply is an authorization decision that must not carry conditions.
    pub fn is_authorization(self) -> bool {
        matches!(
            self,
            InboxRequestKind::Approval
                | InboxRequestKind::Access
                | InboxRequestKind::RemoteTransfer
                | InboxRequestKind::ProviderChange
                | InboxRequestKind::Cost
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxRequestStatus {
    Pending,
    Deferred,
    Answered,
    Expired,
    Invalidated,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_scope: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InboxExpected {
    Text,
    Confirmation,
    Choice { multiple: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxAnswerKind {
    Text,
    Approve,
    Reject,
    Choice,
    Defer,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxAnswer {
    pub kind: InboxAnswerKind,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default)]
    pub deferred: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Durable agent-to-owner request in the shared workload ledger.
///
/// The record stores identities, scope labels and revision bindings only; credentials and
/// approval tokens never belong here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxRequestRecord {
    pub id: String,
    pub owner: String,
    pub workload_id: String,
    pub agent_id: String,
    pub project_id: String,
    #[serde(default)]
    pub conversation_id: String,
    pub task_id: String,
    pub checkpoint: String,
    pub task_revision: u64,
    pub scope_digest: String,
    pub kind: InboxRequestKind,
    pub prompt: String,
    #[serde(default)]
    pub description: String,
    pub expected: InboxExpected,
    #[serde(default)]
    pub options: Vec<InboxOption>,
    #[serde(default)]
    pub permission_scope: Vec<String>,
    pub priority: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    pub status: InboxRequestStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<InboxAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalidated_reason: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// One workload: an ordered set of steps with a shared objective.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workload {
    pub version: u32,
    pub id: String,
    /// Monotonic revision of this record, used to refuse a lost update.
    #[serde(default)]
    pub revision: u64,
    pub objective: String,
    /// The provider label the workload was last prepared under. A label, never a secret.
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_pause: Option<crate::provider_capacity::Pause>,
    /// Every provider handover this workload has performed, in order.
    ///
    /// Recorded durably rather than kept in one run's memory, because "previous handovers" is what
    /// tells the owner whether a provider keeps failing them and is the evidence behind the rule
    /// that a failing destination is not returned to repeatedly. The field is additive: a record
    /// written before it existed loads with no history rather than failing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handovers: Vec<HandoverRecord>,
    /// The owner's assignment decision, when this workload was created from an objective (25.12.4).
    ///
    /// A workload that was not created through a review has none, and a record written before this
    /// field existed loads without it. The original assignment is kept verbatim beside the approved
    /// revision, so "what the owner asked for" and "what was agreed" can never be confused later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<AssignmentRecord>,
    #[serde(default)]
    pub steps: Vec<StepRecord>,
    /// Durable typed waits owned by this workload's agent tasks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<WaitRecord>,
    /// Headless scheduler tasks owned by this workload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_tasks: Vec<AgentTaskRecord>,
    /// Durable Agent Inbox requests owned by this workload/owner.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inbox_requests: Vec<InboxRequestRecord>,
    /// Terminal outcomes of tasks used for dependent-agent waits. Additive and
    /// protected by the same workload lock/revision writer.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub task_outcomes: BTreeMap<String, WaitOutcome>,
    /// Delivered external event results keyed by authorized event key. Keeps a
    /// duplicate/late event from waking work twice and lets event-before-registration
    /// be observed deterministically after the wait is registered.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub delivered_events: BTreeMap<String, WaitOutcome>,
    /// What the last publication actually proved about crash durability.
    ///
    /// Persisted so a *new process* does not assume the entry reached stable storage. It is
    /// cleared once a reconciliation has re-read the record and re-flushed the directory.
    #[serde(default)]
    pub last_durability: Option<String>,
    pub updated: i64,
}

impl Workload {
    /// A workload with no steps yet.
    pub fn new(id: impl Into<String>, objective: impl Into<String>, now: i64) -> Self {
        Self {
            version: SCHEMA_VERSION,
            id: id.into(),
            revision: 0,
            objective: objective.into(),
            provider: None,
            capacity_pause: None,
            handovers: Vec::new(),
            assignment: None,
            steps: Vec::new(),
            waits: Vec::new(),
            agent_tasks: Vec::new(),
            inbox_requests: Vec::new(),
            task_outcomes: BTreeMap::new(),
            delivered_events: BTreeMap::new(),
            last_durability: None,
            updated: now,
        }
    }

    /// The record for one step.
    pub fn step(&self, id: &str) -> Option<&StepRecord> {
        self.steps.iter().find(|step| step.spec.id == id)
    }

    /// The record for one step, mutably.
    pub fn step_mut(&mut self, id: &str) -> Option<&mut StepRecord> {
        self.steps.iter_mut().find(|step| step.spec.id == id)
    }

    /// The first step that is ready to run.
    ///
    /// A step is ready when it is `Pending`, every dependency is `Completed`, and it has an
    /// acceptance criterion — a step nobody can judge is not ready, it is unfinished work.
    pub fn next_ready(&self) -> Option<&StepSpec> {
        self.steps
            .iter()
            .find(|step| {
                step.state == StepState::Pending
                    && !step.spec.acceptance.is_empty()
                    && step.spec.dependencies.iter().all(|dependency| {
                        self.step(dependency)
                            .is_some_and(|step| step.state == StepState::Completed)
                    })
            })
            .map(|step| &step.spec)
    }

    /// Classify every step that is not over, without changing anything.
    ///
    /// A step that was interrupted stays in this list: the classification is derived from
    /// the state it was interrupted *from* plus the evidence and operations it recorded, so
    /// marking it interrupted does not make it disappear.
    pub fn recover(&self) -> Vec<Recovery> {
        self.steps
            .iter()
            .filter_map(|step| {
                let stage = match step.state {
                    StepState::Running | StepState::Verifying => step.state,
                    StepState::Interrupted => step.interrupted_from.unwrap_or(StepState::Running),
                    StepState::Pending | StepState::Prepared => StepState::Prepared,
                    StepState::Completed | StepState::Failed | StepState::Blocked => return None,
                };
                Some(classify(step, stage))
            })
            .collect()
    }

    /// True when every step finished successfully.
    pub fn complete(&self) -> bool {
        !self.steps.is_empty()
            && self
                .steps
                .iter()
                .all(|step| step.state == StepState::Completed)
    }
}

fn classify(step: &StepRecord, stage: StepState) -> Recovery {
    match stage {
        StepState::Prepared => Recovery::NotExecuted {
            step: step.spec.id.clone(),
        },
        StepState::Running => {
            if step.completed_operations() > 0 {
                Recovery::PartiallyExecuted {
                    step: step.spec.id.clone(),
                    done: step.completed_operations(),
                    total: step.operations.len(),
                }
            } else {
                Recovery::Unknown {
                    step: step.spec.id.clone(),
                }
            }
        }
        StepState::Verifying => {
            if step.satisfied() {
                Recovery::VerifiedNotRecorded {
                    step: step.spec.id.clone(),
                }
            } else {
                Recovery::ExecutedUnverified {
                    step: step.spec.id.clone(),
                    evidence: step.evidence.iter().map(|e| e.detail.clone()).collect(),
                }
            }
        }
        _ => Recovery::Unknown {
            step: step.spec.id.clone(),
        },
    }
}

/// How durable a published record is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Durability {
    /// The file content and the directory entry were flushed.
    EntryFlushed,
    /// The file content was flushed; this platform offers no stable way to flush a
    /// directory entry, so the rename's durability is not claimed.
    ContentOnly,
    /// A flush was attempted after publication and failed.
    Failed(String),
}

impl Durability {
    /// True when the written bytes reached stable storage.
    pub fn content_confirmed(&self) -> bool {
        !matches!(self, Durability::Failed(_))
    }

    /// True when the *directory entry* was flushed as well, which is what a crash needs to
    /// leave the record under its published name.
    ///
    /// [`Durability::ContentOnly`] is deliberately **not** confirmed: the bytes are durable
    /// but the rename is not, and treating the two as the same is exactly the mistake this
    /// distinction exists to prevent.
    pub fn entry_confirmed(&self) -> bool {
        matches!(self, Durability::EntryFlushed)
    }

    /// The value recorded in the workload so a later process knows what was proven.
    fn recorded(&self) -> Option<&'static str> {
        match self {
            Durability::EntryFlushed => None,
            Durability::ContentOnly => Some("content_only"),
            Durability::Failed(_) => Some("unconfirmed"),
        }
    }
}

/// The result of a successful publication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub durability: Durability,
}

/// Why a state change was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkloadError {
    /// The record could not be written, and the disk therefore did not change.
    NotPersisted(String),
    /// The record was published but its durability could not be confirmed.
    ///
    /// The in-memory state follows what is on disk; further transitions are refused until
    /// [`Session::reconcile`] has read the disk back.
    DurabilityUnconfirmed(String),
    /// A previous transition left durability unconfirmed.
    Unreconciled(String),
    /// The record on disk could not be read, or does not round-trip.
    Unreadable(String),
    /// No such step.
    UnknownStep(String),
    /// The step is not in a state from which that change makes sense.
    WrongState {
        step: String,
        state: &'static str,
        wanted: &'static str,
    },
    /// The step cannot complete while an acceptance criterion is unanswered.
    UnsatisfiedEvidence { step: String, unmet: Vec<String> },
    /// A dependency is not completed.
    Dependency(String),
    /// The step has no acceptance criterion, so completion cannot be judged.
    NoAcceptance(String),
    /// The record on disk is a newer schema than this build understands.
    NewerSchema(u32),
    /// Another live writer holds this workload.
    Locked(String),
    /// This writer no longer holds the workload's lease.
    LeaseLost(String),
    /// The record on disk is a different workload than the one requested.
    IdentityMismatch { requested: String, found: String },
    /// The in-memory revision is behind the record on disk.
    StaleRevision { expected: u64, found: u64 },
    /// A value that must be a plain label looks like a credential.
    SecretInLabel(String),
}

impl std::fmt::Display for WorkloadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WorkloadError::NotPersisted(reason) => {
                write!(formatter, "workload.not_persisted: {reason}")
            }
            WorkloadError::DurabilityUnconfirmed(reason) => {
                write!(formatter, "workload.durability_unconfirmed: {reason}")
            }
            WorkloadError::Unreconciled(reason) => {
                write!(formatter, "workload.unreconciled: {reason}")
            }
            WorkloadError::Unreadable(reason) => write!(formatter, "workload.unreadable: {reason}"),
            WorkloadError::UnknownStep(step) => write!(formatter, "workload.unknown_step: {step}"),
            WorkloadError::WrongState {
                step,
                state,
                wanted,
            } => write!(
                formatter,
                "workload.wrong_state: {step} is {state}, expected {wanted}"
            ),
            WorkloadError::UnsatisfiedEvidence { step, unmet } => write!(
                formatter,
                "workload.unsatisfied_evidence: {step} still needs {}",
                unmet.join(", ")
            ),
            WorkloadError::Dependency(dependency) => {
                write!(formatter, "workload.dependency: {dependency}")
            }
            WorkloadError::NoAcceptance(step) => {
                write!(formatter, "workload.no_acceptance: {step}")
            }
            WorkloadError::NewerSchema(version) => {
                write!(formatter, "workload.newer_schema: {version}")
            }
            WorkloadError::Locked(holder) => write!(formatter, "workload.locked: {holder}"),
            WorkloadError::LeaseLost(expected) => {
                write!(formatter, "workload.lease_lost: {expected}")
            }
            WorkloadError::IdentityMismatch { requested, found } => write!(
                formatter,
                "workload.identity_mismatch: asked for {requested}, found {found}"
            ),
            WorkloadError::StaleRevision { expected, found } => write!(
                formatter,
                "workload.stale_revision: in memory {expected}, on disk {found}"
            ),
            WorkloadError::SecretInLabel(field) => {
                write!(formatter, "workload.secret_in_label: {field}")
            }
        }
    }
}

impl std::error::Error for WorkloadError {}

/// The file name a workload id is stored under.
///
/// The name is a readable hint **and** a digest of the full identifier, so two different
/// identifiers cannot share a file. A transformation that only replaced unsafe characters
/// would map `a/b` and `a_b` together and silently overwrite one workload with another.
pub fn workload_key(id: &str) -> String {
    let digest = crate::checksum::hash_bytes(id.as_bytes(), crate::checksum::Algorithm::Sha256);
    let hint: String = id
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .take(24)
        .collect();
    let hint = if hint.is_empty() {
        "workload".to_string()
    } else {
        hint
    };
    format!("{hint}-{}", &digest[..16])
}

/// A writer's claim on one workload.
///
/// The claim is a file whose content names the owner and the moment it was taken or last
/// renewed. Ownership is therefore checkable from the content alone, at every save and
/// before the claim is released.
pub struct LockGuard {
    path: PathBuf,
    holder: String,
    /// The writer whose stale claim this one displaced, when there was one.
    displaced: Option<String>,
}

impl std::fmt::Debug for LockGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LockGuard")
            .field("holder", &self.holder)
            .finish_non_exhaustive()
    }
}

impl LockGuard {
    /// This writer's own claim, as it appears on disk.
    pub fn holder(&self) -> &str {
        &self.holder
    }

    /// The stale claim this writer displaced, when it displaced one.
    pub fn displaced(&self) -> Option<&str> {
        self.displaced.as_deref()
    }

    /// True when the file on disk still names this writer.
    pub fn still_held(&self) -> bool {
        std::fs::read_to_string(&self.path).is_ok_and(|content| content == self.holder)
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        // Only remove the claim if it is still ours. A displaced writer removing the file
        // unconditionally would delete the new owner's lease.
        if self.still_held() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The pid a holder string was taken by, when it names one.
///
/// `pid-1234@…` is our own convention and gives a real liveness signal on platforms that
/// expose processes. A holder that does not name a pid yields `None`, and the caller falls
/// back to lease age alone.
fn holder_pid(holder: &str) -> Option<u32> {
    let name = holder.split('@').next()?;
    name.strip_prefix("pid-")?.parse().ok()
}

/// Creation token carried by a holder string written by this build.
fn holder_process_started(holder: &str) -> Option<&str> {
    holder
        .split_once(":id=")
        .map(|(_, started)| started.trim())
        .filter(|started| !started.is_empty())
}

/// When a holder string claims the lease was taken or last renewed.
fn lock_taken_at(holder: &str) -> Option<i64> {
    holder.split('@').nth(1)?.split(':').next()?.parse().ok()
}

/// Format the durable holder claim with this process's creation identity.
fn claim_holder(owner: &str, now: i64, nonce: &str) -> String {
    let identity = crate::process_identity::ProcessIdentity::current();
    match identity.started {
        Some(started) => format!("{owner}@{now}:{nonce}:id={started}"),
        None => format!("{owner}@{now}:{nonce}"),
    }
}

/// True only when the claim names a PID and the shared process identity verifies
/// that the original process is gone or replaced by a different one. A permission
/// error or an unobservable platform keeps the claim live (fail closed).
fn holder_process_confirmed_gone(holder: &str) -> bool {
    let Some(pid) = holder_pid(holder) else {
        return false;
    };
    crate::process_identity::process_status(pid, holder_process_started(holder)).is_confirmed_gone()
}

/// A unique, un-guessable suffix so two writers taking over at the same instant differ.
fn nonce() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or_default();
    format!("{:x}", nanos ^ (u128::from(std::process::id()) << 32))
}

/// The directory that holds workload records.
///
/// One file per workload, written to a unique temporary file, flushed, renamed atomically,
/// then read back. The pattern is the one `model::checkpoint` already uses for the same
/// reason: a half-written record that looks valid is worse than no record.
#[derive(Clone, Debug)]
pub struct Journal {
    directory: PathBuf,
    owner: String,
    /// A synthesized write failure, for tests. See [`Journal::failing_writes`].
    fail_writes: bool,
    /// Fail only from the (n+1)-th write onward, so a test can break the journal *after* a
    /// pre-checkpoint but before a post-checkpoint.
    fail_writes_after: Option<u32>,
    /// How many writes this journal has served.
    writes: std::cell::Cell<u32>,
    /// A synthesized unconfirmed durability, for tests.
    fail_durability: bool,
}

impl Journal {
    /// Use `<profile>/workloads`.
    pub fn in_profile(config_directory: &Path) -> Self {
        Self {
            directory: config_directory.join("workloads"),
            owner: format!("pid-{}", std::process::id()),
            fail_writes: false,
            fail_writes_after: None,
            writes: std::cell::Cell::new(0),
            fail_durability: false,
        }
    }

    /// Use an exact directory, which the caller already authorized.
    pub fn at(directory: PathBuf) -> Self {
        Self {
            directory,
            owner: format!("pid-{}", std::process::id()),
            fail_writes: false,
            fail_writes_after: None,
            writes: std::cell::Cell::new(0),
            fail_durability: false,
        }
    }

    /// Name this writer differently, so a test can act as two processes.
    pub fn named(mut self, owner: impl Into<String>) -> Self {
        self.owner = owner.into();
        self
    }

    /// Make every subsequent write fail as if the disk refused it.
    ///
    /// This is a test seam, and it exists because the real failure cannot be produced
    /// deterministically: a privileged process can write into a directory with no
    /// permission bits, and a full volume cannot be arranged portably. The failure is
    /// synthesized *before* anything is written, so the "the disk did not change" contract
    /// is still exercised genuinely.
    #[doc(hidden)]
    pub fn failing_writes(mut self) -> Self {
        self.fail_writes = true;
        self
    }

    /// Publish normally but report that durability could not be confirmed.
    ///
    /// The write really happens; only the verdict is synthesized, which is exactly the
    /// ambiguous case a caller must handle by reconciling against the disk.
    /// Fail every write after the first `n`, so a test can place the failure between a
    /// pre-checkpoint and the post-checkpoint that follows a real effect.
    #[doc(hidden)]
    pub fn failing_writes_after(mut self, n: u32) -> Self {
        self.fail_writes_after = Some(n);
        self
    }

    #[doc(hidden)]
    pub fn failing_durability(mut self) -> Self {
        self.fail_durability = true;
        self
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The record path for one workload id.
    pub fn path_for(&self, id: &str) -> PathBuf {
        self.directory.join(format!("{}.json", workload_key(id)))
    }

    /// Take the single-writer claim for one workload.
    ///
    /// A claim is never displaced on the strength of elapsed time alone. It is taken over
    /// only when the process it names is provably gone *and* its lease has expired; a live
    /// writer keeps its claim however long it runs, which is why [`Session::renew`] exists.
    ///
    /// Two writers racing a takeover cannot both win: the takeover begins with a rename of
    /// the stale file, which exactly one of them can perform, and the claim is then created
    /// fresh with `create_new`, which exactly one of them can perform.
    pub fn acquire(&self, id: &str, now: i64) -> Result<LockGuard, WorkloadError> {
        std::fs::create_dir_all(&self.directory)
            .map_err(|error| WorkloadError::NotPersisted(error.to_string()))?;
        let path = self.directory.join(format!("{}.lock", workload_key(id)));
        let holder = claim_holder(&self.owner, now, &nonce());
        match self.create_claim(&path, &holder) {
            Ok(()) => {
                return Ok(LockGuard {
                    path,
                    holder,
                    displaced: None,
                });
            }
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(WorkloadError::NotPersisted(error.to_string()));
            }
            Err(_) => {}
        }
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        if holder_pid(&existing).is_some() && !holder_process_confirmed_gone(&existing) {
            // The original process is alive, or its identity cannot be verified (for
            // example access denied). Both mean "do not displace". A claim held by
            // *this* process is refused too: one writer per workload.
            return Err(WorkloadError::Locked(existing));
        }
        // The claim states when it was taken; that is the lease clock. The file's own
        // modification time is only a fallback for a claim that names no time, because a
        // freshly written claim must never look old just because the caller's clock is
        // ahead of the filesystem's.
        let age = lock_taken_at(&existing).map(|taken| now.saturating_sub(taken));
        let age = age.or_else(|| lock_age(&path, now));
        if age.is_some_and(|age| age < LOCK_TTL_SECONDS) {
            return Err(WorkloadError::Locked(existing));
        }
        // Take the stale claim out of the way. A rename is not conditional on the content,
        // so the moved file is read back: if it is not the stale claim we observed, another
        // racer had already taken it over and we have just moved *its* live claim. Put that
        // claim back and give up, so exactly one writer proceeds.
        let aside = self
            .directory
            .join(format!("{}.lock.stale-{}", workload_key(id), nonce()));
        if let Err(error) = std::fs::rename(&path, &aside) {
            let _ = std::fs::remove_file(&aside);
            if error.kind() == std::io::ErrorKind::NotFound {
                // Someone else won the takeover; report the state as it now is.
                let current = std::fs::read_to_string(&path).unwrap_or_default();
                return Err(WorkloadError::Locked(current));
            }
            return Err(WorkloadError::NotPersisted(error.to_string()));
        }
        let moved = std::fs::read_to_string(&aside).unwrap_or_default();
        if moved != existing {
            // Restore the live claim we accidentally moved, then refuse.
            let _ = std::fs::rename(&aside, &path);
            return Err(WorkloadError::Locked(moved));
        }
        let claimed = self.create_claim(&path, &holder);
        let _ = std::fs::remove_file(&aside);
        match claimed {
            Ok(()) => Ok(LockGuard {
                path,
                holder,
                displaced: Some(existing),
            }),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // Another racer created the claim first: it owns the workload.
                Err(WorkloadError::Locked(
                    std::fs::read_to_string(&path).unwrap_or_default(),
                ))
            }
            Err(error) => Err(WorkloadError::NotPersisted(error.to_string())),
        }
    }

    /// Create the claim file with no-replace semantics.
    fn create_claim(&self, path: &Path, holder: &str) -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(holder.as_bytes())?;
        // The claim must be readable by the next writer, so it is flushed like a record.
        file.sync_all()
    }

    /// Extend this writer's lease, refusing if it no longer holds it.
    ///
    /// Renewal is what lets a long-running workload keep its claim without relying on the
    /// age of the file: the writer says "still here" before the lease would look stale.
    pub fn renew(&self, guard: &mut LockGuard, now: i64) -> Result<(), WorkloadError> {
        if !guard.still_held() {
            return Err(WorkloadError::LeaseLost(guard.holder.clone()));
        }
        let holder = claim_holder(&self.owner, now, &nonce());
        let temporary = guard.path.with_extension(format!("lock.renew-{}", nonce()));
        let written = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&temporary)?;
            file.write_all(holder.as_bytes())?;
            file.sync_all()
        })();
        if let Err(error) = written {
            let _ = std::fs::remove_file(&temporary);
            return Err(WorkloadError::NotPersisted(error.to_string()));
        }
        // Only replace the claim if it is still ours, checked immediately before the write.
        if !guard.still_held() {
            let _ = std::fs::remove_file(&temporary);
            return Err(WorkloadError::LeaseLost(guard.holder.clone()));
        }
        if let Err(error) = std::fs::rename(&temporary, &guard.path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(WorkloadError::NotPersisted(error.to_string()));
        }
        guard.holder = holder;
        Ok(())
    }

    /// Re-attempt the directory flush and report what it proves.
    ///
    /// Reconciliation uses this: a publication whose entry durability was never confirmed
    /// is only resolved when the flush now succeeds.
    pub fn flush(&self, guard: &LockGuard) -> Result<Durability, WorkloadError> {
        if !guard.still_held() {
            return Err(WorkloadError::LeaseLost(guard.holder.clone()));
        }
        Ok(self.directory_durability())
    }

    /// The verdict a directory flush reaches on this platform.
    fn directory_durability(&self) -> Durability {
        if self.fail_durability {
            return Durability::Failed("workload.simulated_durability_failure".into());
        }
        if crate::staged_output::sync_directory(&self.directory) {
            Durability::EntryFlushed
        } else if cfg!(unix) {
            Durability::Failed("workload.directory_not_flushed".into())
        } else {
            Durability::ContentOnly
        }
    }

    /// Persist the record and report how durable the result is.
    ///
    /// The order matters: the temporary file is flushed **before** the rename, so a crash
    /// cannot publish a name whose content was never written. An `Err` means the disk did
    /// not change; a `Failed` durability means it did change and that could not be
    /// confirmed.
    pub fn save(
        &self,
        guard: &LockGuard,
        workload: &mut Workload,
        now: i64,
    ) -> Result<Saved, WorkloadError> {
        // Ownership is checked on every publication. A writer whose lease was taken over
        // must not be able to land a record on top of the new owner's.
        if !guard.still_held() {
            return Err(WorkloadError::LeaseLost(guard.holder.clone()));
        }
        let path = self.path_for(&workload.id);
        std::fs::create_dir_all(&self.directory)
            .map_err(|error| WorkloadError::NotPersisted(error.to_string()))?;
        // Refuse to build on a stale or foreign record before touching anything.
        match std::fs::read_to_string(&path) {
            Ok(existing) => {
                let current: Workload = serde_json::from_str(&existing)
                    .map_err(|error| WorkloadError::Unreadable(error.to_string()))?;
                if current.id != workload.id {
                    return Err(WorkloadError::IdentityMismatch {
                        requested: workload.id.clone(),
                        found: current.id,
                    });
                }
                if current.revision != workload.revision {
                    return Err(WorkloadError::StaleRevision {
                        expected: workload.revision,
                        found: current.revision,
                    });
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if workload.revision != 0 {
                    return Err(WorkloadError::StaleRevision {
                        expected: workload.revision,
                        found: 0,
                    });
                }
            }
            Err(error) => return Err(WorkloadError::Unreadable(error.to_string())),
        }
        let writes = self.writes.get() + 1;
        self.writes.set(writes);
        if self.fail_writes || self.fail_writes_after.is_some_and(|limit| writes > limit) {
            return Err(WorkloadError::NotPersisted(
                "workload.simulated_write_failure".into(),
            ));
        }
        let mut record = workload.clone();
        record.revision = workload.revision + 1;
        record.updated = now;
        record.version = SCHEMA_VERSION;
        scrub_workload(&mut record);
        let text = serde_json::to_string_pretty(&record)
            .map_err(|error| WorkloadError::NotPersisted(error.to_string()))?;
        // A unique temporary name: a fixed one lets two writers corrupt each other.
        let temporary = self.directory.join(format!(
            ".{}.{}.{}.tmp",
            workload_key(&workload.id),
            self.owner,
            now
        ));
        let write = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&temporary)?;
            file.write_all(text.as_bytes())?;
            // The content must be on stable storage before the name appears.
            file.sync_all()?;
            Ok(())
        })();
        if let Err(error) = write {
            let _ = std::fs::remove_file(&temporary);
            return Err(WorkloadError::NotPersisted(error.to_string()));
        }
        // The lease could have been taken over while the bytes were being written.
        if !guard.still_held() {
            let _ = std::fs::remove_file(&temporary);
            return Err(WorkloadError::LeaseLost(guard.holder.clone()));
        }
        if let Err(error) = std::fs::rename(&temporary, &path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(WorkloadError::NotPersisted(error.to_string()));
        }
        // Published. Adopt the revision we just wrote.
        *workload = record;
        // No stable std way to flush a directory entry on every platform. The content is
        // durable; the rename's durability is reported, not claimed.
        let durability = self.directory_durability();
        // Record what this publication actually proved, so a later process does not assume
        // the entry reached stable storage. The verdict is only known *after* publishing, so
        // an unconfirmed one costs one small re-publication that carries it. That write's
        // own outcome does not change the verdict being reported.
        workload.last_durability = durability.recorded().map(str::to_string);
        if durability.recorded().is_some()
            && let Ok(flagged) = serde_json::to_string_pretty(workload)
        {
            let marker = self.directory.join(format!(
                ".{}.{}.{}.tmp",
                workload_key(&workload.id),
                self.owner,
                now
            ));
            if std::fs::write(&marker, flagged.as_bytes()).is_ok()
                && std::fs::rename(&marker, &path).is_err()
            {
                let _ = std::fs::remove_file(&marker);
            }
        }
        match std::fs::read_to_string(&path) {
            Ok(read_back)
                if read_back == text || read_back.contains(workload_flag(&durability)) =>
            {
                Ok(Saved { durability })
            }
            Ok(_) => Ok(Saved {
                durability: Durability::Failed("workload.record_did_not_round_trip".into()),
            }),
            Err(error) => Ok(Saved {
                durability: Durability::Failed(format!(
                    "workload.record_unreadable_after_write: {error}"
                )),
            }),
        }
    }

    /// Read one workload, refusing a record that belongs to a different identifier.
    pub fn load(&self, id: &str) -> Result<Workload, WorkloadError> {
        let path = self.path_for(id);
        let text = std::fs::read_to_string(&path)
            .map_err(|error| WorkloadError::Unreadable(error.to_string()))?;
        let workload: Workload = serde_json::from_str(&text)
            .map_err(|error| WorkloadError::Unreadable(error.to_string()))?;
        if workload.version > SCHEMA_VERSION {
            return Err(WorkloadError::NewerSchema(workload.version));
        }
        if workload.id != id {
            return Err(WorkloadError::IdentityMismatch {
                requested: id.to_string(),
                found: workload.id,
            });
        }
        Ok(workload)
    }

    /// Every record in the journal, including the ones this build cannot read.
    ///
    /// [`Journal::ids`] deliberately lists only records that parse, which is right for a caller
    /// that wants to act on them. A *status view* needs the opposite: a record that cannot be read
    /// is still the owner's work, so it is reported beside the readable ones instead of vanishing
    /// from the list. Reusing the same directory walk keeps one definition of "a journal record".
    pub fn scan(&self) -> (Vec<Workload>, Vec<(String, String)>) {
        let mut readable = Vec::new();
        let mut unreadable = Vec::new();
        let Ok(read) = std::fs::read_dir(&self.directory) else {
            return (readable, unreadable);
        };
        for path in read
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
        {
            let name = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_string())
                .unwrap_or_default();
            match std::fs::read_to_string(&path) {
                Ok(text) => match serde_json::from_str::<Workload>(&text) {
                    Ok(workload) if workload.version > SCHEMA_VERSION => unreadable.push((
                        name,
                        WorkloadError::NewerSchema(workload.version).to_string(),
                    )),
                    Ok(workload) => readable.push(workload),
                    Err(error) => unreadable.push((name, error.to_string())),
                },
                Err(error) => unreadable.push((name, error.to_string())),
            }
        }
        readable.sort_by(|left, right| left.id.cmp(&right.id));
        unreadable.sort_by(|left, right| left.0.cmp(&right.0));
        (readable, unreadable)
    }

    /// Every workload id the journal holds, read from the records themselves so a
    /// normalised file name can never be mistaken for the identifier.
    pub fn ids(&self) -> Vec<String> {
        let Ok(read) = std::fs::read_dir(&self.directory) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = read
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .filter_map(|text| serde_json::from_str::<Workload>(&text).ok())
            .map(|workload| workload.id)
            .collect();
        ids.sort();
        ids
    }
}

/// The value a record carries for one verdict, so the round-trip check can accept the
/// re-publication that only adds it.
fn workload_flag(durability: &Durability) -> &'static str {
    durability.recorded().unwrap_or("")
}

/// How old a lock file is, in seconds, according to its modification time.
fn lock_age(path: &Path, now: i64) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let seconds = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    Some(now.saturating_sub(seconds))
}

/// A workload plus the journal that must record every transition before it happens.
pub struct Session<'a> {
    workload: &'a mut Workload,
    journal: &'a Journal,
    lock: LockGuard,
    now: i64,
    pending: Option<String>,
    redactions: usize,
}

impl<'a> Session<'a> {
    /// Start working on a workload that is already in memory, taking the writer claim.
    pub fn open(
        workload: &'a mut Workload,
        journal: &'a Journal,
        now: i64,
    ) -> Result<Self, WorkloadError> {
        let lock = journal.acquire(&workload.id, now)?;
        // A record published by an earlier process whose entry durability was never proven
        // must not be built on silently: the restart starts unreconciled.
        let pending = workload
            .last_durability
            .as_deref()
            .filter(|verdict| *verdict == "unconfirmed")
            .map(|_| "workload.unconfirmed_publish".to_string());
        Ok(Self {
            workload,
            journal,
            lock,
            now,
            pending,
            redactions: 0,
        })
    }

    /// Why a previous transition left durability unconfirmed.
    pub fn unreconciled(&self) -> Option<&str> {
        self.pending.as_deref()
    }

    /// Who held the writer claim, including a previous writer this session displaced.
    pub fn lock_holder(&self) -> &str {
        self.lock.holder()
    }

    /// How many values were scrubbed of credential-shaped text before being recorded.
    pub fn redactions(&self) -> usize {
        self.redactions
    }

    /// Add a step the caller has decided on.
    pub fn add(&mut self, spec: StepSpec) -> Result<(), WorkloadError> {
        if self.workload.step(&spec.id).is_some() {
            return Err(WorkloadError::WrongState {
                step: spec.id,
                state: "already present",
                wanted: "a new step",
            });
        }
        self.transact(|workload| {
            workload.steps.push(StepRecord::new(spec));
            Ok(())
        })
    }

    /// Apply a change and persist it, or leave the workload exactly as it was.
    ///
    /// Two failure shapes are kept apart:
    ///
    /// * the disk did not change — the memory is restored and `NotPersisted` returned;
    /// * the disk *did* change but its durability is unconfirmed — the memory keeps what is
    ///   on disk, `DurabilityUnconfirmed` is returned, and further transitions are refused
    ///   until [`Self::reconcile`] has read the record back.
    fn transact<T>(
        &mut self,
        change: impl FnOnce(&mut Workload) -> Result<T, WorkloadError>,
    ) -> Result<T, WorkloadError> {
        if let Some(reason) = &self.pending {
            return Err(WorkloadError::Unreconciled(reason.clone()));
        }
        self.renew_if_due(self.now)?;
        let snapshot = self.workload.clone();
        let value = match change(self.workload) {
            Ok(value) => value,
            Err(error) => {
                *self.workload = snapshot;
                return Err(error);
            }
        };
        match self.journal.save(&self.lock, self.workload, self.now) {
            Ok(Saved { durability }) => {
                self.redactions += scrub_workload(self.workload);
                match durability {
                    Durability::EntryFlushed | Durability::ContentOnly => Ok(value),
                    Durability::Failed(reason) => {
                        self.pending = Some(reason.clone());
                        Err(WorkloadError::DurabilityUnconfirmed(reason))
                    }
                }
            }
            Err(error) => {
                *self.workload = snapshot;
                Err(error)
            }
        }
    }

    /// Renew the lease when it is old enough that a takeover would become possible.
    fn renew_if_due(&mut self, now: i64) -> Result<(), WorkloadError> {
        if let Some(held) = lock_taken_at(&self.lock.holder)
            && now.saturating_sub(held) < LOCK_TTL_SECONDS / 2
        {
            return Ok(());
        }
        self.journal.renew(&mut self.lock, now)
    }

    /// Extend this writer's lease explicitly.
    pub fn renew(&mut self, now: i64) -> Result<(), WorkloadError> {
        self.now = now;
        self.journal.renew(&mut self.lock, now)
    }

    /// Read the record back after a publication whose durability was unconfirmed.
    ///
    /// The doubt is only cleared when the record can be read *and* the directory flush now
    /// succeeds. A journal that still cannot flush has not answered the question, so the
    /// refusal stands rather than being papered over.
    pub fn reconcile(&mut self, now: i64) -> Result<Durability, WorkloadError> {
        let Some(reason) = self.pending.clone() else {
            return Ok(Durability::EntryFlushed);
        };
        let on_disk = match self.journal.load(&self.workload.id) {
            Ok(workload) => workload,
            Err(error) => {
                // Nothing could be established, so the refusal stands.
                self.pending = Some(reason);
                return Err(error);
            }
        };
        let durability = self.journal.flush(&self.lock)?;
        if !durability.content_confirmed() {
            self.pending = Some(reason.clone());
            return Err(WorkloadError::DurabilityUnconfirmed(reason));
        }
        *self.workload = on_disk;
        self.workload.last_durability = durability.recorded().map(str::to_string);
        self.now = now;
        self.pending = None;
        Ok(durability)
    }

    /// Record the intent to run a step. Returns only when the record is durably readable.
    pub fn prepare(&mut self, id: &str, provider: &str, now: i64) -> Result<(), WorkloadError> {
        self.now = now;
        if contains_secret(provider) {
            return Err(WorkloadError::SecretInLabel("provider".into()));
        }
        let provider = provider.to_string();
        self.transact(|workload| {
            let record = workload
                .step(id)
                .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
            if record.state != StepState::Pending {
                return Err(WorkloadError::WrongState {
                    step: id.to_string(),
                    state: record.state.name(),
                    wanted: "pending",
                });
            }
            if record.spec.acceptance.is_empty() {
                return Err(WorkloadError::NoAcceptance(id.to_string()));
            }
            for dependency in record.spec.dependencies.clone() {
                let met = workload
                    .step(&dependency)
                    .is_some_and(|step| step.state == StepState::Completed);
                if !met {
                    return Err(WorkloadError::Dependency(dependency));
                }
            }
            let record = workload
                .step_mut(id)
                .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
            record.state = StepState::Prepared;
            record.interrupted_from = None;
            record.provider = Some(provider.clone());
            record.prepared = Some(now);
            workload.provider = Some(provider);
            Ok(())
        })
    }

    /// Mark a prepared step as started.
    pub fn begin(&mut self, id: &str, now: i64) -> Result<(), WorkloadError> {
        self.now = now;
        self.transact(|workload| {
            let record = workload
                .step_mut(id)
                .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
            if record.state != StepState::Prepared {
                return Err(WorkloadError::WrongState {
                    step: id.to_string(),
                    state: record.state.name(),
                    wanted: "prepared",
                });
            }
            record.state = StepState::Running;
            record.started = Some(now);
            Ok(())
        })
    }

    /// Record one consequential operation's intent, before it is attempted.
    ///
    /// A step with an externally visible effect records each one, so a resume can say
    /// exactly how far it got instead of replaying a block it cannot see inside.
    pub fn intent(
        &mut self,
        id: &str,
        operation: impl Into<String>,
        intent: impl Into<String>,
        now: i64,
    ) -> Result<(), WorkloadError> {
        self.now = now;
        let operation = operation.into();
        let intent = intent.into();
        self.transact(|workload| {
            let record = workload
                .step_mut(id)
                .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
            if record.state != StepState::Running {
                return Err(WorkloadError::WrongState {
                    step: id.to_string(),
                    state: record.state.name(),
                    wanted: "running",
                });
            }
            if record
                .operations
                .iter()
                .any(|existing| existing.id == operation)
            {
                return Err(WorkloadError::WrongState {
                    step: id.to_string(),
                    state: "operation already recorded",
                    wanted: "a new operation",
                });
            }
            record
                .operations
                .push(OperationRecord::new(operation, intent, now));
            Ok(())
        })
    }

    /// Record that one operation's effect was observed.
    pub fn operation_done(
        &mut self,
        id: &str,
        operation: &str,
        score: Option<&str>,
        now: i64,
    ) -> Result<(), WorkloadError> {
        self.now = now;
        let score = score.map(str::to_string);
        self.transact(|workload| {
            let record = workload
                .step_mut(id)
                .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
            let entry = record
                .operations
                .iter_mut()
                .find(|existing| existing.id == operation)
                .ok_or_else(|| WorkloadError::UnknownStep(format!("{id}/{operation}")))?;
            entry.state = OperationState::Done;
            entry.recorded = now;
            if let Some(score) = score.clone() {
                record.outcome = Some(score);
            }
            Ok(())
        })
    }

    /// Record that one operation's outcome could not be established.
    pub fn operation_unknown(
        &mut self,
        id: &str,
        operation: &str,
        now: i64,
    ) -> Result<(), WorkloadError> {
        self.now = now;
        self.transact(|workload| {
            let record = workload
                .step_mut(id)
                .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
            let entry = record
                .operations
                .iter_mut()
                .find(|existing| existing.id == operation)
                .ok_or_else(|| WorkloadError::UnknownStep(format!("{id}/{operation}")))?;
            entry.state = OperationState::Unknown;
            entry.recorded = now;
            Ok(())
        })
    }

    /// Record that the effect happened and its evidence is being checked.
    pub fn verifying(
        &mut self,
        id: &str,
        evidence: Vec<Evidence>,
        now: i64,
    ) -> Result<(), WorkloadError> {
        self.now = now;
        self.transact(|workload| {
            let record = workload
                .step_mut(id)
                .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
            if record.state != StepState::Running {
                return Err(WorkloadError::WrongState {
                    step: id.to_string(),
                    state: record.state.name(),
                    wanted: "running",
                });
            }
            record.state = StepState::Verifying;
            record.evidence.extend(evidence);
            Ok(())
        })
    }

    /// Record a verified completion.
    ///
    /// Refused unless every acceptance criterion is answered by evidence that may satisfy
    /// it. A model's claim of success answers nothing.
    pub fn complete(
        &mut self,
        id: &str,
        outcome: &str,
        evidence: Vec<Evidence>,
        changed: Vec<ChangedArtifact>,
        limitations: Vec<String>,
        now: i64,
    ) -> Result<(), WorkloadError> {
        self.now = now;
        let outcome = outcome.to_string();
        self.transact(|workload| {
            let record = workload
                .step_mut(id)
                .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
            if record.state != StepState::Verifying && record.state != StepState::Running {
                return Err(WorkloadError::WrongState {
                    step: id.to_string(),
                    state: record.state.name(),
                    wanted: "verifying",
                });
            }
            record.evidence.extend(evidence);
            let unmet = record.unmet();
            if !unmet.is_empty() {
                return Err(WorkloadError::UnsatisfiedEvidence {
                    step: id.to_string(),
                    unmet: unmet.into_iter().map(str::to_string).collect(),
                });
            }
            record.state = StepState::Completed;
            record.interrupted_from = None;
            record.outcome = Some(outcome);
            record.changed.extend(changed);
            record.limitations.extend(limitations);
            record.finished = Some(now);
            Ok(())
        })
    }

    /// Record a failure.
    pub fn fail(&mut self, id: &str, error: &str, now: i64) -> Result<(), WorkloadError> {
        self.now = now;
        let error = error.to_string();
        self.transact(|workload| {
            let record = workload
                .step_mut(id)
                .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
            if record.state.is_terminal() {
                return Err(WorkloadError::WrongState {
                    step: id.to_string(),
                    state: record.state.name(),
                    wanted: "unfinished",
                });
            }
            record.state = StepState::Failed;
            record.interrupted_from = None;
            record.errors.push(error);
            record.finished = Some(now);
            Ok(())
        })
    }

    /// Record that a step cannot proceed.
    pub fn block(&mut self, id: &str, reason: &str, now: i64) -> Result<(), WorkloadError> {
        self.now = now;
        let reason = reason.to_string();
        self.transact(|workload| {
            let record = workload
                .step_mut(id)
                .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
            if record.state.is_terminal() {
                return Err(WorkloadError::WrongState {
                    step: id.to_string(),
                    state: record.state.name(),
                    wanted: "unfinished",
                });
            }
            record.state = StepState::Blocked;
            record.interrupted_from = None;
            record.errors.push(reason);
            Ok(())
        })
    }

    /// Mark every started-but-unfinished step as interrupted, remembering where it was.
    pub fn interrupt(&mut self, now: i64) -> Result<Vec<String>, WorkloadError> {
        self.now = now;
        if !self
            .workload
            .steps
            .iter()
            .any(|step| step.state.is_unfinished())
        {
            // Nothing to record: a no-op must not consume a revision, but the steps that
            // were interrupted earlier stay listed so they remain discoverable.
            return Ok(self
                .workload
                .steps
                .iter()
                .filter(|step| step.state == StepState::Interrupted)
                .map(|step| step.spec.id.clone())
                .collect());
        }
        // The mutation itself belongs inside the transaction: changing the steps first and
        // persisting afterwards would leave a failed write with the new state in memory.
        self.transact(|workload| {
            let mut interrupted = Vec::new();
            for record in &mut workload.steps {
                if record.state.is_unfinished() {
                    record.interrupted_from = Some(record.state);
                    record.state = StepState::Interrupted;
                    interrupted.push(record.spec.id.clone());
                }
            }
            Ok(interrupted)
        })
    }

    /// Resolve one interrupted step after the caller established what actually happened.
    ///
    /// `Completed` requires evidence for every acceptance criterion that is not answered
    /// yet: a human saying "it worked" is recorded as a human decision, not as proof that
    /// the model was right.
    pub fn reconcile_step(
        &mut self,
        id: &str,
        resolution: Resolution,
        evidence: Vec<Evidence>,
        note: &str,
        now: i64,
    ) -> Result<(), WorkloadError> {
        self.now = now;
        let note = note.to_string();
        self.transact(|workload| {
            let record = workload
                .step_mut(id)
                .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
            if !matches!(
                record.state,
                StepState::Interrupted
                    | StepState::Running
                    | StepState::Verifying
                    | StepState::Prepared
                    // A blocked step is exactly one whose outcome a human must resolve:
                    // an unknown effect, a missing capability or a resource shortage.
                    | StepState::Blocked
            ) {
                return Err(WorkloadError::WrongState {
                    step: id.to_string(),
                    state: record.state.name(),
                    wanted: "interrupted",
                });
            }
            match resolution {
                Resolution::NotExecuted => {
                    record.state = StepState::Pending;
                    record.interrupted_from = None;
                    record.started = None;
                    record.operations.clear();
                }
                Resolution::Completed => {
                    record.evidence.extend(evidence);
                    let unmet = record.unmet();
                    if !unmet.is_empty() {
                        return Err(WorkloadError::UnsatisfiedEvidence {
                            step: id.to_string(),
                            unmet: unmet.into_iter().map(str::to_string).collect(),
                        });
                    }
                    record.state = StepState::Completed;
                    record.interrupted_from = None;
                    record.outcome = Some(note);
                    record.finished = Some(now);
                }
                Resolution::Failed => {
                    record.state = StepState::Failed;
                    record.interrupted_from = None;
                    record.errors.push(note);
                    record.finished = Some(now);
                }
                Resolution::NeedsHuman => {
                    record.state = StepState::Blocked;
                    record.interrupted_from = None;
                    record.errors.push(note);
                }
            }
            Ok(())
        })
    }

    /// Durably record why work is paused, at a safe point, before anything else happens.
    ///
    /// One entry point for every verified reason. A capacity reading, a provider that stopped
    /// answering, a dropped connection, a process that ended, an owner cancellation and an
    /// orderly application shutdown all leave the *same* durable state through this method, which
    /// is what makes them enter the same recovery path instead of five different ones.
    ///
    /// The provider label is refused when it is empty or credential-shaped; a pause is a record,
    /// not a place to leak a secret.
    pub fn checkpoint_pause(
        &mut self,
        pause: crate::provider_capacity::Pause,
        now: i64,
    ) -> Result<(), WorkloadError> {
        if pause.provider.trim().is_empty() || contains_secret(&pause.provider) {
            return Err(WorkloadError::SecretInLabel("provider".into()));
        }
        if let Some(detail) = &pause.reason.detail
            && contains_secret(detail)
        {
            return Err(WorkloadError::SecretInLabel("reason".into()));
        }
        self.now = now;
        self.transact(|workload| {
            workload.capacity_pause = Some(pause);
            Ok(())
        })
    }

    /// Re-point a workload at another provider *and* record why, in one journalled transition.
    ///
    /// A handover is history the owner reads later, so the move and its reason are committed
    /// together: a record that says the workload is on provider B but does not say it left
    /// provider A cannot answer "why does my work keep moving". The `from` label comes from the
    /// durable pause, which is the only thing that knows where the work actually stopped.
    pub fn hand_over_to(
        &mut self,
        provider: &str,
        reason: crate::provider_capacity::PauseKind,
        now: i64,
    ) -> Result<HandoverRecord, WorkloadError> {
        if provider.trim().is_empty() {
            return Err(WorkloadError::NotPersisted(
                "workload.provider_required".into(),
            ));
        }
        if contains_secret(provider) {
            return Err(WorkloadError::SecretInLabel("provider".into()));
        }
        let Some(from) = self
            .workload
            .capacity_pause
            .as_ref()
            .map(|pause| pause.provider.clone())
            .or_else(|| self.workload.provider.clone())
        else {
            return Err(WorkloadError::WrongState {
                step: String::new(),
                state: "not_paused",
                wanted: "paused",
            });
        };
        let record = HandoverRecord {
            from: from.clone(),
            to: provider.to_string(),
            reason,
            at: now,
        };
        self.now = now;
        let stored = record.clone();
        self.transact(move |workload| {
            for step in &mut workload.steps {
                if matches!(
                    step.state,
                    StepState::Prepared | StepState::Interrupted | StepState::Pending
                ) {
                    step.provider = Some(stored.to.clone());
                }
            }
            workload.provider = Some(stored.to.clone());
            workload.capacity_pause = None;
            workload.handovers.push(stored);
            Ok(())
        })?;
        Ok(record)
    }

    /// Re-point a workload at another provider without carrying the old one's credentials.
    ///
    /// The caller is responsible for re-checking privacy, capabilities and authorization;
    /// this only records the new label and refuses to invent one.
    pub fn resume_with(&mut self, provider: &str, now: i64) -> Result<(), WorkloadError> {
        self.now = now;
        if provider.trim().is_empty() {
            return Err(WorkloadError::NotPersisted(
                "workload.provider_required".into(),
            ));
        }
        if contains_secret(provider) {
            return Err(WorkloadError::SecretInLabel("provider".into()));
        }
        let provider = provider.to_string();
        self.transact(|workload| {
            for record in &mut workload.steps {
                if matches!(
                    record.state,
                    StepState::Prepared | StepState::Interrupted | StepState::Pending
                ) {
                    record.provider = Some(provider.clone());
                }
            }
            workload.provider = Some(provider);
            workload.capacity_pause = None;
            Ok(())
        })
    }

    /// The workload as it stands now.
    pub fn workload(&self) -> &Workload {
        self.workload
    }
}

/// Counts per state, for a status surface.
pub fn state_counts(workload: &Workload) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    for step in &workload.steps {
        *counts.entry(step.state.name()).or_insert(0) += 1;
    }
    counts
}

// ----------------------------------------------------------------- secret scrubbing

/// Keywords that mark the value after them as a credential.
const SECRET_KEYS: &[&str] = &[
    "api_key",
    "apikey",
    "api-key",
    "authorization",
    "bearer",
    "password",
    "passwd",
    "secret",
    "token",
    "private_key",
];

/// Token prefixes that are credentials wherever they appear.
const SECRET_PREFIXES: &[&str] = &["sk-", "ghp_", "gho_", "xoxb-", "xoxp-"];

/// True when `text` looks like it carries a credential.
pub fn contains_secret(text: &str) -> bool {
    scrub(text).1 > 0
}

/// Replace credential-shaped values in `text`, returning the scrubbed text and a count.
pub fn scrub(text: &str) -> (String, usize) {
    let mut count = 0usize;
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(position) = find_marker(rest) {
        let (before, at) = rest.split_at(position);
        out.push_str(before);
        let (replacement, consumed, redacted) = redact_at(at);
        out.push_str(&replacement);
        if redacted {
            count += 1;
        }
        if consumed == 0 || consumed > at.len() {
            // Defensive: never loop on a zero-length advance.
            out.push_str(at);
            rest = "";
            break;
        }
        rest = &at[consumed..];
    }
    out.push_str(rest);
    (out, count)
}

/// Index of the earliest credential marker in `text`.
fn find_marker(text: &str) -> Option<usize> {
    let lower = text.to_ascii_lowercase();
    let mut earliest: Option<usize> = None;
    for key in SECRET_KEYS {
        if let Some(position) = lower.find(key) {
            earliest = Some(earliest.map_or(position, |current| current.min(position)));
        }
    }
    for prefix in SECRET_PREFIXES {
        if let Some(position) = text.find(prefix) {
            earliest = Some(earliest.map_or(position, |current| current.min(position)));
        }
    }
    earliest
}

/// Replace the value that starts at `at`, returning the text, how much input it consumed and
/// whether anything was actually redacted.
fn redact_at(at: &str) -> (String, usize, bool) {
    let lower = at.to_ascii_lowercase();
    for prefix in SECRET_PREFIXES {
        if at.starts_with(prefix) {
            let end = at
                .char_indices()
                .take_while(|(_, character)| {
                    character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
                })
                .map(|(index, character)| index + character.len_utf8())
                .last()
                .unwrap_or(prefix.len());
            // A short match such as "sk-" alone is not a credential.
            if end <= prefix.len() + 4 {
                return (at[..prefix.len()].to_string(), prefix.len(), false);
            }
            return (format!("{prefix}***"), end, true);
        }
    }
    for key in SECRET_KEYS {
        if !lower.starts_with(key) {
            continue;
        }
        let after = &at[key.len()..];
        let trimmed = after.trim_start();
        let separator = after.len() - trimmed.len();
        let Some(rest) = trimmed.strip_prefix([':', '=']) else {
            // The word appears without an assignment: keep it and scan past it.
            return (at[..key.len()].to_string(), key.len(), false);
        };
        let value = rest.trim_start();
        let leading = rest.len() - value.len();
        // A quoted value starts one character later than the quote itself.
        let quote = value
            .chars()
            .next()
            .filter(|character| matches!(character, '"' | '\''))
            .map(char::len_utf8)
            .unwrap_or(0);
        let body = &value[quote..];
        let end = body
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '"' | '\'' | ',' | ';')
            })
            .unwrap_or(body.len());
        if end == 0 {
            return (at[..key.len()].to_string(), key.len(), false);
        }
        let end = end + quote;
        let consumed = key.len() + separator + 1 + leading + end;
        let mut replacement = String::from(&at[..key.len()]);
        replacement.push_str(&at[key.len()..key.len() + separator + 1 + leading]);
        replacement.push_str("***");
        return (replacement, consumed, true);
    }
    // No marker after all: copy one character so the caller always advances.
    let first = at.chars().next().map(char::len_utf8).unwrap_or(1);
    (at[..first].to_string(), first, false)
}

/// Scrub every free-form field of a workload. Returns how many values were redacted.
fn scrub_workload(workload: &mut Workload) -> usize {
    let mut count = 0;
    let mut apply = |text: &mut String| {
        let (scrubbed, redactions) = scrub(text);
        if redactions > 0 {
            *text = scrubbed;
            count += redactions;
        }
    };
    apply(&mut workload.objective);
    if let Some(provider) = &mut workload.provider {
        apply(provider);
    }
    for wait in &mut workload.waits {
        if let WaitKind::File { path, .. } = &mut wait.kind {
            apply(path);
        }
        if let WaitKind::Event { key } = &mut wait.kind {
            apply(key);
        }
        if let Some(event) = &mut wait.last_event {
            apply(event);
        }
        if let Some(claimed) = &mut wait.claimed_by {
            apply(claimed);
        }
        if let Some(receipt) = &mut wait.resume_receipt {
            apply(receipt);
        }
        if let Some(WaitOutcome::Failed(detail)) = &mut wait.outcome {
            apply(detail);
        }
    }
    for request in &mut workload.inbox_requests {
        apply(&mut request.prompt);
        apply(&mut request.description);
        if let Some(answer) = &mut request.answer {
            apply(&mut answer.text);
            if let Some(note) = &mut answer.note {
                apply(note);
            }
        }
        if let Some(reason) = &mut request.invalidated_reason {
            apply(reason);
        }
    }
    for task in &mut workload.agent_tasks {
        apply(&mut task.task_prompt);
        apply(&mut task.original_prompt);
        for change in &mut task.assignment_history {
            apply(&mut change.prompt);
        }
        apply(&mut task.context);
        if let Some(result) = &mut task.result {
            apply(result);
        }
        if let Some(error) = &mut task.error {
            apply(error);
        }
    }
    for outcome in workload.task_outcomes.values_mut() {
        if let WaitOutcome::Failed(detail) = outcome {
            apply(detail);
        }
    }
    for outcome in workload.delivered_events.values_mut() {
        if let WaitOutcome::Failed(detail) = outcome {
            apply(detail);
        }
    }
    for step in &mut workload.steps {
        apply(&mut step.spec.objective);
        if let Some(recovery) = &mut step.spec.recovery {
            apply(recovery);
        }
        for criterion in &mut step.spec.acceptance {
            apply(criterion);
        }
        for input in &mut step.spec.inputs {
            apply(input);
        }
        for effect in &mut step.spec.expected_effects {
            apply(effect);
        }
        if let Some(provider) = &mut step.provider {
            apply(provider);
        }
        if let Some(outcome) = &mut step.outcome {
            apply(outcome);
        }
        for detail in &mut step.evidence {
            apply(&mut detail.detail);
        }
        for limitation in &mut step.limitations {
            apply(limitation);
        }
        for error in &mut step.errors {
            apply(error);
        }
        for changed in &mut step.changed {
            apply(&mut changed.reference);
        }
        for operation in &mut step.operations {
            apply(&mut operation.intent);
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---------------------------------------------------------------- fixtures

    fn journal() -> (tempfile::TempDir, Journal) {
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        (profile, journal)
    }

    fn spec(id: &str) -> StepSpec {
        StepSpec::new(id, "do the thing").accepting("the thing is observable")
    }

    /// Evidence that actually satisfies `spec("…")`.
    fn proof() -> Evidence {
        Evidence::new(
            "the thing is observable",
            EvidenceKind::ToolResult,
            "the file exists",
        )
    }

    fn open<'a>(workload: &'a mut Workload, journal: &'a Journal, now: i64) -> Session<'a> {
        Session::open(workload, journal, now).unwrap()
    }

    /// The same journal, but every write is refused.
    fn blocked(journal: &Journal) -> Journal {
        Journal::at(journal.directory().to_path_buf())
            .named("pid-blocked")
            .failing_writes()
    }

    // ------------------------------------------------- A1 transactional transitions

    #[test]
    fn a_failed_pre_checkpoint_prevents_execution() {
        let (profile, good) = journal();
        let _ = &profile;
        let blocked = blocked(&good);
        let mut workload = Workload::new("w1", "objective", 100);
        let mut session = open(&mut workload, &good, 100);
        session.add(spec("a")).unwrap();
        drop(session);

        // A session that cannot write must not prepare, and must not leave the step
        // prepared in memory either.
        let mut reloaded = good.load("w1").unwrap();
        let mut writer = Session::open(&mut reloaded, &blocked, 110).unwrap();
        let error = writer.prepare("a", "provider:one", 110).unwrap_err();
        assert!(matches!(error, WorkloadError::NotPersisted(_)), "{error:?}");
        assert_eq!(
            writer.workload().step("a").unwrap().state,
            StepState::Pending,
            "a refused pre-checkpoint must not look prepared in memory"
        );
        // And the record on disk still says pending.
        assert_eq!(
            good.load("w1").unwrap().step("a").unwrap().state,
            StepState::Pending
        );
        // Beginning from the untouched record is impossible: nothing is prepared.
        drop(writer);
        let mut fresh = good.load("w1").unwrap();
        let mut session = open(&mut fresh, &good, 120);
        assert_eq!(
            session.begin("a", 120).unwrap_err(),
            WorkloadError::WrongState {
                step: "a".into(),
                state: "pending",
                wanted: "prepared",
            }
        );
    }

    #[test]
    fn a_failed_post_checkpoint_leaves_the_step_unfinished_and_blocks_dependents() {
        let (profile, good) = journal();
        let _ = &profile;
        let blocked = blocked(&good);
        let mut workload = Workload::new("w1", "objective", 100);
        let mut session = open(&mut workload, &good, 100);
        session.add(spec("a")).unwrap();
        session.add(spec("b").after("a")).unwrap();
        session.prepare("a", "p", 110).unwrap();
        session.begin("a", 120).unwrap();
        drop(session);

        let mut reloaded = good.load("w1").unwrap();
        let mut writer = Session::open(&mut reloaded, &blocked, 130).unwrap();
        let error = writer
            .complete("a", "done", vec![proof()], Vec::new(), Vec::new(), 130)
            .unwrap_err();
        assert!(matches!(error, WorkloadError::NotPersisted(_)), "{error:?}");
        assert_eq!(
            writer.workload().step("a").unwrap().state,
            StepState::Running,
            "a refused post-checkpoint must not complete the step in memory"
        );
        drop(writer);
        let on_disk = good.load("w1").unwrap();
        assert_eq!(on_disk.step("a").unwrap().state, StepState::Running);
        assert_eq!(
            on_disk.step("b").unwrap().state,
            StepState::Pending,
            "a dependent step must not become ready"
        );
        assert!(
            on_disk.next_ready().is_none(),
            "nothing is ready to depend on a"
        );
    }

    #[test]
    fn a_failed_begin_verifying_fail_interrupt_and_resume_all_roll_back() {
        let (profile, good) = journal();
        let _ = &profile;
        let blocked = blocked(&good);

        // begin
        {
            let mut workload = Workload::new("w-begin", "o", 1);
            let mut session = open(&mut workload, &good, 1);
            session.add(spec("a")).unwrap();
            session.prepare("a", "p", 2).unwrap();
            drop(session);
            let mut reloaded = good.load("w-begin").unwrap();
            let mut writer = Session::open(&mut reloaded, &blocked, 3).unwrap();
            assert!(matches!(
                writer.begin("a", 3).unwrap_err(),
                WorkloadError::NotPersisted(_)
            ));
            assert_eq!(
                writer.workload().step("a").unwrap().state,
                StepState::Prepared
            );
            assert_eq!(writer.workload().step("a").unwrap().started, None);
        }

        // verifying
        {
            let mut workload = Workload::new("w-verify", "o", 1);
            let mut session = open(&mut workload, &good, 1);
            session.add(spec("a")).unwrap();
            session.prepare("a", "p", 2).unwrap();
            session.begin("a", 3).unwrap();
            drop(session);
            let mut reloaded = good.load("w-verify").unwrap();
            let mut writer = Session::open(&mut reloaded, &blocked, 4).unwrap();
            assert!(matches!(
                writer.verifying("a", vec![proof()], 4).unwrap_err(),
                WorkloadError::NotPersisted(_)
            ));
            assert_eq!(
                writer.workload().step("a").unwrap().state,
                StepState::Running
            );
            assert!(writer.workload().step("a").unwrap().evidence.is_empty());
        }

        // fail
        {
            let mut workload = Workload::new("w-fail", "o", 1);
            let mut session = open(&mut workload, &good, 1);
            session.add(spec("a")).unwrap();
            session.prepare("a", "p", 2).unwrap();
            session.begin("a", 3).unwrap();
            drop(session);
            let mut reloaded = good.load("w-fail").unwrap();
            let mut writer = Session::open(&mut reloaded, &blocked, 4).unwrap();
            assert!(matches!(
                writer.fail("a", "boom", 4).unwrap_err(),
                WorkloadError::NotPersisted(_)
            ));
            assert_eq!(
                writer.workload().step("a").unwrap().state,
                StepState::Running
            );
            assert!(writer.workload().step("a").unwrap().errors.is_empty());
        }

        // interrupt
        {
            let mut workload = Workload::new("w-interrupt", "o", 1);
            let mut session = open(&mut workload, &good, 1);
            session.add(spec("a")).unwrap();
            session.prepare("a", "p", 2).unwrap();
            session.begin("a", 3).unwrap();
            drop(session);
            let mut reloaded = good.load("w-interrupt").unwrap();
            let mut writer = Session::open(&mut reloaded, &blocked, 4).unwrap();
            assert!(matches!(
                writer.interrupt(4).unwrap_err(),
                WorkloadError::NotPersisted(_)
            ));
            // The steps were mutated before the failed save; the rollback must undo it.
            assert_eq!(
                writer.workload().step("a").unwrap().state,
                StepState::Running
            );
            assert_eq!(writer.workload().step("a").unwrap().interrupted_from, None);
        }

        // resume_with
        {
            let mut workload = Workload::new("w-resume", "o", 1);
            let mut session = open(&mut workload, &good, 1);
            session.add(spec("a")).unwrap();
            session.prepare("a", "p-one", 2).unwrap();
            drop(session);
            let mut reloaded = good.load("w-resume").unwrap();
            let mut writer = Session::open(&mut reloaded, &blocked, 3).unwrap();
            assert!(matches!(
                writer.resume_with("p-two", 3).unwrap_err(),
                WorkloadError::NotPersisted(_)
            ));
            assert_eq!(writer.workload().provider.as_deref(), Some("p-one"));
            assert_eq!(
                writer.workload().step("a").unwrap().provider.as_deref(),
                Some("p-one")
            );
        }
    }

    // ------------------------------------------- Priority 1: lease and durability edges

    /// A pid that provably has no live process, so "the writer is dead" is a real fact.
    fn dead_pid() -> u32 {
        for candidate in (4_000_000u32..4_190_000).rev() {
            if !Path::new(&format!("/proc/{candidate}")).exists() {
                return candidate;
            }
        }
        panic!("no unused pid found");
    }

    /// Write a lock file as if `owner@created:nonce` had left it behind.
    fn stale_lock(journal: &Journal, id: &str, owner: &str, created: i64) {
        std::fs::create_dir_all(journal.directory()).unwrap();
        let path = journal
            .directory()
            .join(format!("{}.lock", workload_key(id)));
        std::fs::write(&path, format!("{owner}@{created}:leftover")).unwrap();
    }

    fn lock_path(journal: &Journal, id: &str) -> PathBuf {
        journal
            .directory()
            .join(format!("{}.lock", workload_key(id)))
    }

    #[test]
    fn a_live_writer_is_never_displaced_even_after_the_lease_age_passes() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let held = Session::open(&mut workload, &journal, 1).unwrap();
        // Time passes: the lease is old, but the writer is alive and still owns it.
        let later = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + LOCK_TTL_SECONDS * 10;
        let mut other = Workload::new("w1", "objective", 1);
        match Session::open(&mut other, &journal, later) {
            Err(WorkloadError::Locked(holder)) => {
                assert!(holder.contains("pid-"), "holder: {holder}");
            }
            Err(other) => panic!("expected a lock refusal, got {other:?}"),
            Ok(_) => panic!("a live writer must not be displaced by elapsed time alone"),
        }
        drop(held);
    }

    #[test]
    fn a_claim_with_a_replaced_process_identity_is_taken_over_even_with_a_live_pid() {
        let (_profile, journal) = journal();
        // The PID is this live process, but the creation token is different: the
        // original holder process is gone and the PID was reused. PID alone must not
        // keep the stale claim alive.
        let path = lock_path(&journal, "w1");
        std::fs::create_dir_all(journal.directory()).unwrap();
        std::fs::write(
            &path,
            format!(
                "pid-{}@0:leftover:id=forged-creation-token",
                std::process::id()
            ),
        )
        .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + LOCK_TTL_SECONDS * 2;
        let guard = journal.acquire("w1", now).unwrap();
        assert!(
            guard.displaced().is_some(),
            "the replaced holder is displaced"
        );
    }

    #[test]
    fn a_lease_left_by_a_dead_writer_is_taken_over() {
        let (_profile, journal) = journal();
        let dead = dead_pid();
        stale_lock(&journal, "w1", &format!("pid-{dead}"), 0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + LOCK_TTL_SECONDS * 2;
        let guard = journal.acquire("w1", now).unwrap();
        assert!(
            guard
                .displaced()
                .is_some_and(|who| who.contains(&format!("pid-{dead}"))),
            "displaced: {:?}",
            guard.displaced()
        );
        assert!(journal.acquire("w1", now).is_err(), "exactly one owner");
    }

    #[test]
    fn two_writers_racing_a_stale_lease_produce_exactly_one_owner() {
        let (_profile, journal) = journal();
        let dead = dead_pid();
        stale_lock(&journal, "w1", &format!("pid-{dead}"), 0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + LOCK_TTL_SECONDS * 2;
        let first = Journal::at(journal.directory().to_path_buf()).named("pid-a");
        let second = Journal::at(journal.directory().to_path_buf()).named("pid-b");
        let left = first.acquire("w1", now);
        let right = second.acquire("w1", now);
        let owners = [&left, &right]
            .iter()
            .filter(|result| result.is_ok())
            .count();
        assert_eq!(
            owners, 1,
            "a takeover race must have exactly one winner: {left:?} {right:?}"
        );
        // The loser holds nothing, so nothing has to be released for it.
    }

    #[test]
    fn a_save_is_refused_when_the_writer_no_longer_holds_the_lease() {
        let (_profile, journal) = journal();
        let dead = dead_pid();
        stale_lock(&journal, "w1", &format!("pid-{dead}"), 0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + LOCK_TTL_SECONDS * 2;
        let displaced = journal.acquire("w1", now).unwrap();
        // Another writer takes the lease over from the *displaced* one.
        std::fs::write(
            lock_path(&journal, "w1"),
            format!("pid-{dead}@{}:other", now + 1),
        )
        .unwrap();
        let mut workload = Workload::new("w1", "objective", 1);
        let error = journal.save(&displaced, &mut workload, now).unwrap_err();
        assert!(
            matches!(error, WorkloadError::LeaseLost(_)),
            "a displaced writer must not write: {error:?}"
        );
        assert!(
            !journal.path_for("w1").exists(),
            "nothing may be published without the lease"
        );
    }

    #[test]
    fn releasing_a_lease_we_no_longer_hold_leaves_the_new_owners_lock() {
        let (_profile, journal) = journal();
        let dead = dead_pid();
        stale_lock(&journal, "w1", &format!("pid-{dead}"), 0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + LOCK_TTL_SECONDS * 2;
        let displaced = journal.acquire("w1", now).unwrap();
        std::fs::write(
            lock_path(&journal, "w1"),
            format!("pid-{dead}@{}:newowner", now + 1),
        )
        .unwrap();
        drop(displaced);
        let content = std::fs::read_to_string(lock_path(&journal, "w1")).unwrap();
        assert!(
            content.contains("newowner"),
            "a writer must not delete a lease it no longer holds: {content}"
        );
    }

    #[test]
    fn a_long_running_writer_renews_its_lease_and_keeps_it() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = Session::open(&mut workload, &journal, 1).unwrap();
        session.add(spec("a")).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        // Renewing keeps the lease, and it is still ours afterwards.
        session.renew(now).unwrap();
        let content = std::fs::read_to_string(lock_path(&journal, "w1")).unwrap();
        assert!(
            content.contains(&format!("@{now}")),
            "renewal updates the lease: {content}"
        );
        // A writer that lost the lease cannot renew it back.
        std::fs::write(
            lock_path(&journal, "w1"),
            format!("pid-{}@{}:other", dead_pid(), now + 1),
        )
        .unwrap();
        assert!(matches!(
            session.renew(now + 2).unwrap_err(),
            WorkloadError::LeaseLost(_)
        ));
    }

    #[test]
    fn a_transition_renews_the_lease_before_it_goes_stale() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = Session::open(&mut workload, &journal, 1).unwrap();
        // A transition well past the renewal threshold must still succeed for its owner.
        let late = 1 + LOCK_TTL_SECONDS * 3;
        session.add(spec("a")).unwrap();
        session.prepare("a", "p", late).unwrap();
        let content = std::fs::read_to_string(lock_path(&journal, "w1")).unwrap();
        assert!(content.contains(&format!("@{late}")), "{content}");
    }

    #[test]
    fn content_only_durability_is_not_confirmed_crash_durability() {
        assert!(Durability::EntryFlushed.entry_confirmed());
        assert!(Durability::EntryFlushed.content_confirmed());
        assert!(
            !Durability::ContentOnly.entry_confirmed(),
            "a content-only flush does not prove the directory entry survived a crash"
        );
        assert!(Durability::ContentOnly.content_confirmed());
        let failed = Durability::Failed("workload.directory_not_flushed".into());
        assert!(!failed.entry_confirmed() && !failed.content_confirmed());
    }

    #[test]
    fn reconcile_retries_the_directory_flush_and_keeps_the_doubt_when_it_fails() {
        let (_profile, good) = journal();
        let uncertain = Journal::at(good.directory().to_path_buf())
            .named("pid-uncertain")
            .failing_durability();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = Session::open(&mut workload, &uncertain, 1).unwrap();
        assert!(matches!(
            session.add(spec("a")).unwrap_err(),
            WorkloadError::DurabilityUnconfirmed(_)
        ));
        assert!(session.unreconciled().is_some());
        // The doubt cannot be cleared by a journal that still cannot flush.
        assert!(session.reconcile(2).is_err());
        assert!(session.unreconciled().is_some());
        // A writer whose journal can flush clears it, having re-read the record.
        let reconciled = session.workload().clone();
        drop(session);
        let mut fresh = reconciled;
        let mut healthy = Session::open(&mut fresh, &good, 3).unwrap();
        healthy.reconcile(3).unwrap();
        assert!(healthy.unreconciled().is_none());
    }

    #[test]
    fn a_restart_after_unconfirmed_publication_starts_unreconciled() {
        let (_profile, good) = journal();
        let uncertain = Journal::at(good.directory().to_path_buf())
            .named("pid-uncertain")
            .failing_durability();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = Session::open(&mut workload, &uncertain, 1).unwrap();
        assert!(
            session
                .add(spec("a"))
                .unwrap_err()
                .to_string()
                .contains("durability")
        );
        drop(session);
        // A new process loads the record: the publication is real, but its entry durability
        // was never proven, so it must not build on it silently.
        let mut reloaded = good.load("w1").unwrap();
        let mut restarted = Session::open(&mut reloaded, &good, 2).unwrap();
        assert!(
            restarted.unreconciled().is_some(),
            "a restart must not assume the entry reached stable storage"
        );
        assert!(matches!(
            restarted.prepare("a", "p", 2).unwrap_err(),
            WorkloadError::Unreconciled(_)
        ));
        restarted.reconcile(3).unwrap();
        assert!(restarted.prepare("a", "p", 3).is_ok());
    }

    // ------------------------------------------------------------- A2 durability

    #[test]
    fn the_record_is_flushed_before_it_is_published() {
        // The temporary file must be gone and the record present; a leftover temporary
        // means the flush order is wrong or a failed write was not cleaned up.
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        drop(session);
        let leftovers: Vec<_> = std::fs::read_dir(journal.directory())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|e| e == "tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "a published record leaves no temporary"
        );
        let guard = journal.acquire("w1", 1).unwrap();
        let saved = journal.save(&guard, &mut workload, 2).unwrap();
        assert!(
            saved.durability.content_confirmed(),
            "durability: {:?}",
            saved.durability
        );
    }

    #[test]
    fn the_durability_verdict_is_reported_rather_than_assumed() {
        // This build cannot synthesize a failing fsync, but it must at least report which
        // verdict it reached, and a `Failed` verdict must never be treated as confirmed.
        assert!(Durability::EntryFlushed.entry_confirmed());
        assert!(Durability::ContentOnly.content_confirmed());
        assert!(!Durability::ContentOnly.entry_confirmed());
        assert!(!Durability::Failed("workload.directory_not_flushed".into()).content_confirmed());
    }

    #[test]
    fn an_unconfirmed_publication_blocks_further_transitions_until_reconciled() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        // Simulate the shape of an unconfirmed publication: the record is on disk and the
        // session knows it could not prove durability.
        session.pending = Some("workload.directory_not_flushed".into());
        let before = session.workload().clone();
        assert!(matches!(
            session.begin("a", 5).unwrap_err(),
            WorkloadError::Unreconciled(_)
        ));
        assert_eq!(
            session.workload(),
            &before,
            "no transition while unreconciled"
        );
        // Reconciling adopts what is actually on disk and clears the doubt.
        session.reconcile(6).unwrap();
        assert!(session.unreconciled().is_none());
        assert_eq!(
            session.workload().revision,
            journal.load("w1").unwrap().revision
        );
    }

    #[test]
    fn reconcile_reports_when_the_disk_cannot_be_read() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        session.pending = Some("unconfirmed".into());
        // The record disappears: nothing can be established, so the doubt must stand.
        std::fs::remove_file(journal.path_for("w1")).unwrap();
        assert!(session.reconcile(2).is_err());
        assert_eq!(session.unreconciled(), Some("unconfirmed"));
    }

    #[test]
    fn an_unconfirmed_durability_is_surfaced_by_the_transition_that_caused_it() {
        let (_profile, good) = journal();
        let uncertain = Journal::at(good.directory().to_path_buf())
            .named("pid-uncertain")
            .failing_durability();
        let mut workload = Workload::new("w1", "objective", 1);
        // The first write publishes the step; its durability cannot be confirmed.
        let mut session = Session::open(&mut workload, &uncertain, 1).unwrap();
        let error = session.add(spec("a")).unwrap_err();
        assert!(
            matches!(error, WorkloadError::DurabilityUnconfirmed(_)),
            "{error:?}"
        );
        // The record *is* on disk, so memory must follow it rather than roll back.
        let on_disk = good.load("w1").unwrap();
        assert_eq!(on_disk.steps.len(), 1, "the publication really happened");
        assert_eq!(session.workload(), &on_disk);
        assert!(session.unreconciled().is_some());
        // And nothing may execute on top of an unconfirmed record.
        assert!(matches!(
            session.prepare("a", "p", 2).unwrap_err(),
            WorkloadError::Unreconciled(_)
        ));
        // The journal that could not confirm durability still cannot, so the doubt stands.
        assert!(session.reconcile(3).is_err());
        assert!(session.unreconciled().is_some());
        // A writer whose journal can flush clears it, having re-read the record.
        let reconciled = session.workload().clone();
        drop(session);
        let mut fresh = reconciled;
        let mut healthy = Session::open(&mut fresh, &good, 4).unwrap();
        healthy.reconcile(4).unwrap();
        assert!(healthy.prepare("a", "p", 4).is_ok());
        assert_eq!(
            good.load("w1").unwrap().step("a").unwrap().state,
            StepState::Prepared
        );
    }

    // ------------------------------------------------------------- A3 identity

    #[test]
    fn two_different_identifiers_never_share_a_record() {
        let (_profile, journal) = journal();
        for (left, right) in [
            ("a/b", "a_b"),
            ("a b", "a_b"),
            ("Task", "task"),
            (
                "a-very-long-identifier-that-exceeds-the-readable-prefix-1",
                "a-very-long-identifier-that-exceeds-the-readable-prefix-2",
            ),
        ] {
            assert_ne!(
                workload_key(left),
                workload_key(right),
                "{left:?} and {right:?} must not collide"
            );
        }
        // And the two workloads survive side by side.
        let mut first = Workload::new("a/b", "first", 1);
        let mut session = open(&mut first, &journal, 1);
        session.add(spec("x")).unwrap();
        drop(session);
        let mut second = Workload::new("a_b", "second", 1);
        let mut session = open(&mut second, &journal, 1);
        session.add(spec("y")).unwrap();
        drop(session);
        assert_eq!(journal.ids(), ["a/b", "a_b"]);
        assert_eq!(journal.load("a/b").unwrap().objective, "first");
        assert_eq!(journal.load("a_b").unwrap().objective, "second");
    }

    #[test]
    fn a_record_that_belongs_to_another_identifier_is_refused() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("one", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        drop(session);
        // Move the record to the name the *other* identifier would use.
        let from = journal.path_for("one");
        let to = journal.path_for("two");
        std::fs::rename(&from, &to).unwrap();
        assert_eq!(
            journal.load("two").unwrap_err(),
            WorkloadError::IdentityMismatch {
                requested: "two".into(),
                found: "one".into(),
            }
        );
    }

    #[test]
    fn saving_never_overwrites_a_record_with_a_different_identity() {
        let (_profile, journal) = journal();
        let mut existing = Workload::new("one", "objective", 1);
        let mut session = open(&mut existing, &journal, 1);
        session.add(spec("a")).unwrap();
        drop(session);
        // Same key, different identifier in the payload: the save must refuse.
        let mut intruder = Workload::new("two", "other objective", 1);
        let key = workload_key("two");
        std::fs::copy(
            journal.path_for("one"),
            journal.directory().join(format!("{key}.json")),
        )
        .unwrap();
        let guard = journal.acquire("one", 1).unwrap();
        let error = journal.save(&guard, &mut intruder, 2).unwrap_err();
        assert!(
            matches!(
                error,
                WorkloadError::IdentityMismatch { .. } | WorkloadError::Unreadable(_)
            ),
            "{error:?}"
        );
        assert_eq!(journal.load("one").unwrap().objective, "objective");
    }

    // ----------------------------------------------------------- A4 concurrency

    #[test]
    fn a_second_live_writer_is_refused_and_a_stale_one_is_taken_over() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let first = Session::open(&mut workload, &journal, 1_000).unwrap();
        // The lock file's age is a filesystem fact, so drive it from the real time base.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        drop(first);
        let _ = now;
        // A fresh claim now exists only while a session lives; take one and check.
        let mut workload = Workload::new("w1", "objective", 1);
        let held = Session::open(&mut workload, &journal, now).unwrap();
        let mut other = Workload::new("w1", "objective", 1);
        match Session::open(&mut other, &journal, now) {
            Err(WorkloadError::Locked(holder)) => {
                assert!(holder.contains("pid-"), "holder: {holder}");
            }
            Err(other) => panic!("expected a lock refusal, got {other:?}"),
            Ok(_) => panic!("a second live writer must be refused"),
        }
        drop(held);
        // Once released, the claim can be taken again.
        let mut again = Workload::new("w1", "objective", 1);
        assert!(Session::open(&mut again, &journal, now).is_ok());
    }

    #[test]
    fn a_stale_claim_is_taken_over_and_reported() {
        let (_profile, journal) = journal();
        std::fs::create_dir_all(journal.directory()).unwrap();
        let path = journal
            .directory()
            .join(format!("{}.lock", workload_key("w1")));
        let dead = dead_pid();
        std::fs::write(&path, format!("pid-{dead}@0:old")).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + LOCK_TTL_SECONDS;
        let guard = journal.acquire("w1", now).unwrap();
        assert_eq!(
            guard.displaced(),
            Some(format!("pid-{dead}@0:old").as_str()),
            "the displaced writer is named"
        );
    }

    #[test]
    fn two_writers_with_separate_temporary_names_never_corrupt_each_other() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        drop(session);
        // A second journal object acting as another process, writing the same revision.
        let other = Journal::at(journal.directory().to_path_buf()).named("pid-other");
        let mut stale = journal.load("w1").unwrap();
        stale.objective = "the other writer".into();
        // It has the same revision, so it wins the race legitimately...
        let other_guard = other.acquire("w1", 2).unwrap();
        other.save(&other_guard, &mut stale, 2).unwrap();
        drop(other_guard);
        // ...and a writer that loaded the older revision is refused rather than silently
        // overwriting it.
        let mut behind = workload.clone();
        behind.revision = 0;
        let first = journal.acquire("w1", 3).unwrap();
        assert!(matches!(
            journal.save(&first, &mut behind, 3).unwrap_err(),
            WorkloadError::StaleRevision { .. }
        ));
        assert_eq!(journal.load("w1").unwrap().objective, "the other writer");
    }

    #[test]
    fn a_stale_in_memory_revision_cannot_overwrite_a_newer_record() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        drop(session);
        let mut older = journal.load("w1").unwrap();
        // Advance the record on disk behind the older copy's back.
        let mut newer = older.clone();
        newer.objective = "newer".into();
        let guard = journal.acquire("w1", 2).unwrap();
        journal.save(&guard, &mut newer, 2).unwrap();
        drop(guard);
        older.objective = "older".into();
        let stale_guard = journal.acquire("w1", 3).unwrap();
        assert!(matches!(
            journal.save(&stale_guard, &mut older, 3).unwrap_err(),
            WorkloadError::StaleRevision { .. }
        ));
        assert_eq!(journal.load("w1").unwrap().objective, "newer");
    }

    #[test]
    fn a_truncated_record_is_unreadable_and_never_silently_replaced() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        drop(session);
        let path = journal.path_for("w1");
        std::fs::write(&path, b"{\"version\":2,").unwrap();
        assert!(matches!(
            journal.load("w1"),
            Err(WorkloadError::Unreadable(_))
        ));
        // A save over a corrupt record must refuse, so the damage stays visible.
        let mut replacement = Workload::new("w1", "objective", 1);
        let guard = journal.acquire("w1", 2).unwrap();
        assert!(matches!(
            journal.save(&guard, &mut replacement, 2).unwrap_err(),
            WorkloadError::Unreadable(_)
        ));
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"version\":2,");
    }

    #[test]
    fn a_newer_record_is_refused_instead_of_misread() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        workload.version = SCHEMA_VERSION + 1;
        std::fs::create_dir_all(journal.directory()).unwrap();
        std::fs::write(
            journal.path_for("w1"),
            serde_json::to_string(&workload).unwrap(),
        )
        .unwrap();
        assert_eq!(
            journal.load("w1").unwrap_err(),
            WorkloadError::NewerSchema(SCHEMA_VERSION + 1)
        );
    }

    // -------------------------------------------------- A5 recovery classification

    fn progressed(journal: &Journal, id: &str, now: i64) -> Workload {
        let mut workload = Workload::new(id, "objective", now);
        let mut session = open(&mut workload, journal, now);
        session.add(spec("a")).unwrap();
        session.add(spec("b")).unwrap();
        session.prepare("a", "p", now).unwrap();
        session.begin("a", now).unwrap();
        session.intent("a", "op-1", "create the file", now).unwrap();
        session
            .operation_done("a", "op-1", Some("created"), now)
            .unwrap();
        session.prepare("b", "p", now).unwrap();
        drop(session);
        journal.load(id).unwrap()
    }

    #[test]
    fn interrupted_steps_stay_discoverable_and_keep_their_classification() {
        let (_profile, journal) = journal();
        let mut workload = progressed(&journal, "w1", 1);
        let mut session = open(&mut workload, &journal, 2);
        let interrupted = session.interrupt(2).unwrap();
        assert_eq!(interrupted, ["a"]);
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(
            on_disk.step("a").unwrap().state,
            StepState::Interrupted,
            "the step is recorded as interrupted"
        );
        assert_eq!(
            on_disk.step("a").unwrap().interrupted_from,
            Some(StepState::Running),
            "and where it was interrupted from"
        );
        // The crucial property: it is still reported by a recovery scan.
        let recoveries = on_disk.recover();
        assert!(
            recoveries.iter().any(|recovery| recovery.step() == "a"),
            "an interrupted step must remain discoverable: {recoveries:?}"
        );
        assert!(
            recoveries
                .iter()
                .any(|recovery| matches!(recovery, Recovery::PartiallyExecuted { done: 1, .. })),
            "a recorded operation makes it partially executed: {recoveries:?}"
        );
        assert!(
            recoveries
                .iter()
                .any(|recovery| matches!(recovery, Recovery::NotExecuted { step } if step == "b")),
            "a prepared-but-unstarted step certainly did not execute"
        );
        assert!(recoveries.iter().any(Recovery::needs_human));
    }

    #[test]
    fn a_step_interrupted_while_verifying_is_reported_as_unrecorded_not_replayed() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        session.prepare("a", "p", 2).unwrap();
        session.begin("a", 3).unwrap();
        session.verifying("a", vec![proof()], 4).unwrap();
        drop(session);
        let mut reloaded = journal.load("w1").unwrap();
        let mut session = open(&mut reloaded, &journal, 5);
        session.interrupt(5).unwrap();
        let on_disk = journal.load("w1").unwrap();
        let recoveries = on_disk.recover();
        assert!(
            recoveries.iter().any(|recovery| matches!(
                recovery,
                Recovery::VerifiedNotRecorded { step } if step == "a"
            )),
            "answered criteria with no recorded completion: {recoveries:?}"
        );
    }

    #[test]
    fn recovery_transitions_are_explicit_and_typed() {
        let (_profile, journal) = journal();
        let mut workload = progressed(&journal, "w1", 1);
        let mut session = open(&mut workload, &journal, 2);
        session.interrupt(2).unwrap();
        // "It happened, and here is the evidence" — a human or a reconciling read.
        session
            .reconcile_step(
                "a",
                Resolution::Completed,
                vec![proof()],
                "the file was there",
                3,
            )
            .unwrap();
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(on_disk.step("a").unwrap().state, StepState::Completed);
        assert!(on_disk.step("a").unwrap().satisfied());

        // "It did not happen" returns it to Pending with its operations cleared.
        session
            .reconcile_step("b", Resolution::NotExecuted, Vec::new(), "never ran", 4)
            .unwrap();
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(on_disk.step("b").unwrap().state, StepState::Pending);
        assert!(on_disk.step("b").unwrap().operations.is_empty());

        // "Nobody can tell" blocks it instead of replaying it.
        let mut workload = progressed(&journal, "w2", 1);
        let mut session = open(&mut workload, &journal, 2);
        session.interrupt(2).unwrap();
        session
            .reconcile_step("a", Resolution::NeedsHuman, Vec::new(), "unknown", 3)
            .unwrap();
        assert_eq!(
            journal.load("w2").unwrap().step("a").unwrap().state,
            StepState::Blocked
        );
    }

    #[test]
    fn reconciling_a_step_as_completed_without_evidence_is_refused() {
        let (_profile, journal) = journal();
        let mut workload = progressed(&journal, "w1", 1);
        let mut session = open(&mut workload, &journal, 2);
        session.interrupt(2).unwrap();
        assert!(matches!(
            session
                .reconcile_step("a", Resolution::Completed, Vec::new(), "trust me", 3)
                .unwrap_err(),
            WorkloadError::UnsatisfiedEvidence { .. }
        ));
        assert_eq!(
            journal.load("w1").unwrap().step("a").unwrap().state,
            StepState::Interrupted
        );
    }

    #[test]
    fn a_model_claim_never_completes_a_step() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        session.prepare("a", "p", 2).unwrap();
        session.begin("a", 3).unwrap();
        session
            .verifying(
                "a",
                vec![Evidence::new(
                    "the thing is observable",
                    EvidenceKind::ModelClaim,
                    "I did it",
                )],
                4,
            )
            .unwrap();
        let error = session
            .complete("a", "done", Vec::new(), Vec::new(), Vec::new(), 5)
            .unwrap_err();
        assert!(
            matches!(error, WorkloadError::UnsatisfiedEvidence { ref unmet, .. } if unmet == &["the thing is observable".to_string()]),
            "{error:?}"
        );
        assert_eq!(
            journal.load("w1").unwrap().step("a").unwrap().state,
            StepState::Verifying
        );
    }

    // ------------------------------------------------------ A6 acceptance evidence

    #[test]
    fn a_completion_needs_evidence_for_every_criterion() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session
            .add(
                StepSpec::new("a", "do two things")
                    .accepting("first criterion")
                    .accepting("second criterion"),
            )
            .unwrap();
        session.prepare("a", "p", 2).unwrap();
        session.begin("a", 3).unwrap();
        session
            .verifying(
                "a",
                vec![Evidence::new(
                    "first criterion",
                    EvidenceKind::IndependentTest,
                    "the test passed",
                )],
                4,
            )
            .unwrap();
        assert!(matches!(
            session
                .complete("a", "done", Vec::new(), Vec::new(), Vec::new(), 5)
                .unwrap_err(),
            WorkloadError::UnsatisfiedEvidence { ref unmet, .. } if unmet == &["second criterion".to_string()]
        ));
        // Evidence for the remaining criterion completes it.
        session
            .complete(
                "a",
                "done",
                vec![Evidence::new(
                    "second criterion",
                    EvidenceKind::HumanAcceptance,
                    "the owner looked",
                )],
                Vec::new(),
                Vec::new(),
                6,
            )
            .unwrap();
        assert_eq!(
            journal.load("w1").unwrap().step("a").unwrap().state,
            StepState::Completed
        );
    }

    #[test]
    fn evidence_is_typed_and_a_claim_is_marked_as_one() {
        assert!(!EvidenceKind::ModelClaim.satisfies());
        for kind in [
            EvidenceKind::ToolResult,
            EvidenceKind::IndependentTest,
            EvidenceKind::HumanAcceptance,
            EvidenceKind::ArtifactFingerprint,
        ] {
            assert!(kind.satisfies(), "{} must be able to satisfy", kind.name());
        }
        // A version 1 bare string loads as a claim, and therefore proves nothing.
        let legacy: Evidence = serde_json::from_str("\"the model says it worked\"").unwrap();
        assert_eq!(legacy.kind, EvidenceKind::ModelClaim);
        assert!(legacy.criterion.is_empty());
        assert!(!legacy.kind.satisfies());
    }

    #[test]
    fn a_version_one_record_still_loads_but_cannot_claim_completion() {
        let (_profile, journal) = journal();
        std::fs::create_dir_all(journal.directory()).unwrap();
        let legacy = serde_json::json!({
            "version": 1,
            "id": "w1",
            "objective": "objective",
            "provider": null,
            "updated": 1,
            "steps": [{
                "spec": {
                    "id": "a",
                    "spec_version": 1,
                    "objective": "do the thing",
                    "acceptance": ["the thing is observable"],
                    "dependencies": [],
                    "inputs": [],
                    "authorization": [],
                    "expected_effects": [],
                    "recovery": null
                },
                "state": "verifying",
                "provider": null,
                "prepared": 1,
                "started": 2,
                "finished": null,
                "outcome": null,
                "evidence": ["I am sure it worked"],
                "limitations": [],
                "errors": [],
                "changed": [],
                "next": null
            }]
        });
        std::fs::write(
            journal.path_for("w1"),
            serde_json::to_string(&legacy).unwrap(),
        )
        .unwrap();
        let workload = journal.load("w1").unwrap();
        let step = workload.step("a").unwrap();
        assert_eq!(step.evidence.len(), 1);
        assert_eq!(step.evidence[0].kind, EvidenceKind::ModelClaim);
        assert!(!step.satisfied(), "a legacy claim satisfies nothing");
        assert!(matches!(
            workload.recover().as_slice(),
            [Recovery::ExecutedUnverified { .. }]
        ));
    }

    // ------------------------------------------------------------- A7 secrets

    #[test]
    fn credential_shaped_text_is_scrubbed_before_it_is_recorded() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        session.prepare("a", "p", 2).unwrap();
        session.begin("a", 3).unwrap();
        session
            .fail(
                "a",
                "the provider rejected api_key=sk-live-abcdef1234567890 for this request",
                4,
            )
            .unwrap();
        let text = std::fs::read_to_string(journal.path_for("w1")).unwrap();
        assert!(!text.contains("sk-live-abcdef1234567890"), "{text}");
        assert!(!text.contains("abcdef1234567890"), "{text}");
        assert!(text.contains("***"), "{text}");
        assert!(session.redactions() > 0);
        // The scrubbed record is still readable and still says what happened.
        let loaded = journal.load("w1").unwrap();
        let error = &loaded.step("a").unwrap().errors[0];
        assert!(error.contains("api_key"), "{error}");
        assert!(error.contains("***"), "{error}");
    }

    #[test]
    fn a_provider_label_that_looks_like_a_credential_is_refused() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        assert_eq!(
            session
                .prepare("a", "token=sk-abcdefghijklmnop", 2)
                .unwrap_err(),
            WorkloadError::SecretInLabel("provider".into())
        );
        assert_eq!(
            journal.load("w1").unwrap().step("a").unwrap().state,
            StepState::Pending
        );
    }

    #[test]
    fn the_scrubber_finds_the_shapes_it_claims_to_and_leaves_words_alone() {
        for (input, expected) in [
            ("key sk-abcdefghijklmnop rest", true),
            ("Authorization: Bearer abcdefgh", true),
            ("password=hunter2 and more", true),
            ("api_key = \"abcdef\"", true),
            ("the token was rejected", false),
            ("a normal sentence about secrets in general", false),
            ("sk-", false),
        ] {
            let (out, count) = scrub(input);
            assert_eq!(count > 0, expected, "input {input:?} gave {out:?}");
            if expected {
                assert!(out.contains("***"), "input {input:?} gave {out:?}");
            } else {
                assert_eq!(out, input);
            }
        }
    }

    // --------------------------------------------------------------- lifecycle

    #[test]
    fn the_lifecycle_is_recorded_at_every_transition() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 100);
        let mut session = open(&mut workload, &journal, 100);
        session.add(spec("a")).unwrap();
        assert_eq!(
            journal.load("w1").unwrap().step("a").unwrap().state,
            StepState::Pending
        );
        session.prepare("a", "provider:one", 110).unwrap();
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(on_disk.step("a").unwrap().state, StepState::Prepared);
        assert_eq!(
            on_disk.step("a").unwrap().provider.as_deref(),
            Some("provider:one")
        );
        session.begin("a", 120).unwrap();
        assert_eq!(
            journal.load("w1").unwrap().step("a").unwrap().state,
            StepState::Running
        );
        session.verifying("a", vec![proof()], 125).unwrap();
        session
            .complete("a", "done", Vec::new(), Vec::new(), Vec::new(), 130)
            .unwrap();
        let on_disk = journal.load("w1").unwrap();
        let step = on_disk.step("a").unwrap();
        assert_eq!(step.state, StepState::Completed);
        assert_eq!(step.outcome.as_deref(), Some("done"));
        assert_eq!(step.finished, Some(130));
        assert!(on_disk.complete());
        // Every transition advanced the revision exactly once.
        assert!(on_disk.revision >= 5, "revision: {}", on_disk.revision);
    }

    #[test]
    fn a_dependency_must_be_completed_first() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        session.add(spec("b").after("a")).unwrap();
        assert_eq!(
            session.prepare("b", "p", 2).unwrap_err(),
            WorkloadError::Dependency("a".into())
        );
        assert_eq!(
            session.workload().next_ready().map(|s| s.id.as_str()),
            Some("a")
        );
        session.prepare("a", "p", 3).unwrap();
        session.begin("a", 4).unwrap();
        session
            .complete("a", "done", vec![proof()], Vec::new(), Vec::new(), 5)
            .unwrap();
        assert_eq!(
            session.workload().next_ready().map(|s| s.id.as_str()),
            Some("b")
        );
        assert!(session.prepare("b", "p", 6).is_ok());
    }

    #[test]
    fn a_step_without_acceptance_can_never_be_prepared() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        let mut unjudgeable = StepSpec::new("a", "do the thing");
        unjudgeable.acceptance.clear();
        session.add(unjudgeable).unwrap();
        assert_eq!(
            session.prepare("a", "p", 2).unwrap_err(),
            WorkloadError::NoAcceptance("a".into())
        );
    }

    #[test]
    fn a_workload_resumes_under_another_provider_without_its_credentials() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        session.prepare("a", "local:small", 2).unwrap();
        session.begin("a", 3).unwrap();
        drop(session);
        let mut resumed = journal.load("w1").unwrap();
        let mut session = open(&mut resumed, &journal, 4);
        session.interrupt(4).unwrap();
        session.resume_with("remote:large", 5).unwrap();
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(on_disk.provider.as_deref(), Some("remote:large"));
        assert_eq!(
            on_disk.step("a").unwrap().provider.as_deref(),
            Some("remote:large")
        );
        let text = std::fs::read_to_string(journal.path_for("w1")).unwrap();
        for forbidden in ["api_key", "apikey", "password", "bearer ", "secret\""] {
            assert!(
                !text.to_ascii_lowercase().contains(forbidden),
                "a workload record must not carry {forbidden}: {text}"
            );
        }
        assert!(session.resume_with("  ", 6).is_err());
    }

    #[test]
    fn state_counts_describe_the_workload() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        session.add(spec("b")).unwrap();
        session.prepare("a", "p", 2).unwrap();
        let counts = state_counts(session.workload());
        assert_eq!(counts.get("prepared"), Some(&1));
        assert_eq!(counts.get("pending"), Some(&1));
    }
}
