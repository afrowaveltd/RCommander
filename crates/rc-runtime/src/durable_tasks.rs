//! Durable tasks, execution attempts, evidence and waiting conditions (Milestone 2E.2).
//!
//! The SQLite-backed store is the persistent source of truth for a task's identity, revisions,
//! attempts, evidence references, results, relationships and waiting conditions. Existing
//! workload journals remain authoritative for their own execution state: a durable task can
//! reference a workload/checkpoint/proposal by stable id but never copies live execution
//! progress into a second competing store.
//!
//! Everything application-facing is plain typed data; SQL text and `rusqlite` types never leave
//! this module. Records are sealed with a SHA-256 digest over their body, bounded in size and
//! refuse obvious secret material at the persistence boundary, following the 2E.1 proposal
//! conventions in [`crate::durable_proposals`].

#![allow(clippy::too_many_arguments)]

use crate::durable_proposals::text_contains_secret_material;
use crate::session_store::{MAX_PAGE_LIMIT, SessionDatabase, StorageError, map_sql_error};
use crate::task_events::{
    CONTINUATION_EVENT_SCHEMA_VERSION, ContinuationDeliveryState, ContinuationEventCategory,
    ContinuationEventQuery, ContinuationEventRecord, MAX_CONTINUATION_EVENT_PAGE,
    MAX_EVENT_OUTCOME_CHARS, MAX_EVENT_SUMMARY_CHARS,
};
use rc_core::checksum::{Algorithm, hash_bytes};
use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;

pub const TASK_SCHEMA_VERSION: u32 = 1;
pub const MAX_TASK_TEXT_CHARS: usize = 2_000;
pub const MAX_RECORD_BYTES: usize = 256 * 1024;
pub const MAX_ACTIVITY_PAGE: usize = 200;
pub const DEFAULT_ACTIVITY_LIMIT: usize = 50;

/// Deterministic task lifecycle (milestone 2E.2 section 5). Terminal states never transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Created,
    Ready,
    Running,
    Waiting,
    Paused,
    Blocked,
    AwaitingOwner,
    Interrupted,
    Reconciling,
    Completed,
    Failed,
    Cancelled,
    Unknown,
}

impl TaskState {
    pub const ALL: [TaskState; 13] = [
        TaskState::Created,
        TaskState::Ready,
        TaskState::Running,
        TaskState::Waiting,
        TaskState::Paused,
        TaskState::Blocked,
        TaskState::AwaitingOwner,
        TaskState::Interrupted,
        TaskState::Reconciling,
        TaskState::Completed,
        TaskState::Failed,
        TaskState::Cancelled,
        TaskState::Unknown,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::AwaitingOwner => "awaiting_owner",
            Self::Interrupted => "interrupted",
            Self::Reconciling => "reconciling",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.code() == code)
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Created => "workplace.task.state.created",
            Self::Ready => "workplace.task.state.ready",
            Self::Running => "workplace.task.state.running",
            Self::Waiting => "workplace.task.state.waiting",
            Self::Paused => "workplace.task.state.paused",
            Self::Blocked => "workplace.task.state.blocked",
            Self::AwaitingOwner => "workplace.task.state.awaiting_owner",
            Self::Interrupted => "workplace.task.state.interrupted",
            Self::Reconciling => "workplace.task.state.reconciling",
            Self::Completed => "workplace.task.state.completed",
            Self::Failed => "workplace.task.state.failed",
            Self::Cancelled => "workplace.task.state.cancelled",
            Self::Unknown => "workplace.task.state.unknown",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    /// Legal next states. Anything not listed is refused with `invalid_transition`.
    pub fn allowed_transitions(self) -> &'static [TaskState] {
        use TaskState::*;
        match self {
            Created => &[Ready, Paused, Blocked, AwaitingOwner, Cancelled],
            Ready => &[Running, Waiting, Paused, Blocked, AwaitingOwner, Cancelled],
            Running => &[
                Waiting,
                Paused,
                Blocked,
                AwaitingOwner,
                Interrupted,
                Reconciling,
                Completed,
                Failed,
                Cancelled,
                Unknown,
            ],
            Waiting => &[
                Ready,
                Running,
                Paused,
                Blocked,
                AwaitingOwner,
                Interrupted,
                Reconciling,
                Cancelled,
                Unknown,
            ],
            Paused => &[Ready, Running, Blocked, AwaitingOwner, Cancelled],
            Blocked => &[Ready, Paused, AwaitingOwner, Failed, Cancelled],
            AwaitingOwner => &[Ready, Running, Paused, Blocked, Cancelled],
            Interrupted => &[
                Reconciling,
                Ready,
                Paused,
                AwaitingOwner,
                Failed,
                Cancelled,
                Unknown,
            ],
            Reconciling => &[
                Ready,
                Waiting,
                Paused,
                AwaitingOwner,
                Completed,
                Failed,
                Cancelled,
                Unknown,
            ],
            Unknown => &[Reconciling, AwaitingOwner, Failed, Cancelled],
            Completed | Failed | Cancelled => &[],
        }
    }

    pub fn can_transition_to(self, next: TaskState) -> bool {
        self.allowed_transitions().contains(&next)
    }
}

/// Recovery classification of a task or attempt. `Reconciled` means the interruption was
/// examined and the recorded outcome is trustworthy; `Uncertain` means the effect cannot be
/// established without owner reconciliation and must never be retried blindly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRecoveryState {
    NotRequired,
    ReconcileRequired,
    Reconciled,
    Uncertain,
}

impl TaskRecoveryState {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotRequired => "not_required",
            Self::ReconcileRequired => "reconcile_required",
            Self::Reconciled => "reconciled",
            Self::Uncertain => "uncertain",
        }
    }
}

/// One execution attempt. Prior attempts are never overwritten: a retry is a new attempt row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptState {
    Started,
    Active,
    Waiting,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
    Unknown,
}

impl AttemptState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Active => "active",
            Self::Waiting => "waiting",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "started" => Some(Self::Started),
            "active" => Some(Self::Active),
            "waiting" => Some(Self::Waiting),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "interrupted" => Some(Self::Interrupted),
            "cancelled" => Some(Self::Cancelled),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Interrupted | Self::Cancelled | Self::Unknown
        )
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Started => "workplace.attempt.state.started",
            Self::Active => "workplace.attempt.state.active",
            Self::Waiting => "workplace.attempt.state.waiting",
            Self::Completed => "workplace.attempt.state.completed",
            Self::Failed => "workplace.attempt.state.failed",
            Self::Interrupted => "workplace.attempt.state.interrupted",
            Self::Cancelled => "workplace.attempt.state.cancelled",
            Self::Unknown => "workplace.attempt.state.unknown",
        }
    }
}

/// Stable reference to an existing checkpoint authority (for example the work checkpoint or a
/// workload/executor safe point). The task store never copies checkpoint content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointReference {
    pub id: String,
    pub kind: String,
    pub summary: String,
    pub created_at: i64,
}

/// Evidence metadata. Large content stays outside the database (content-addressed file in the
/// profile evidence directory); the record carries digest and size so it can be verified on
/// retrieval and shown safely as a reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceReference {
    pub id: String,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    pub kind: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub created_at: i64,
}

/// Result reference bound to the exact task revision and attempt that produced it. A result from
/// an obsolete revision or attempt cannot be promoted as the task's latest verified result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultReference {
    pub id: String,
    pub attempt_id: String,
    pub task_revision: u32,
    pub summary: String,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub verification_code: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskRevisionRecord {
    pub task_id: String,
    pub revision: u32,
    pub title: String,
    pub objective: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub exclusions: Vec<String>,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub required_permissions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_revision: Option<String>,
    pub created_at: i64,
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_reason: Option<String>,
}

/// Durable task record. Stable identity survives attempts, retries, revisions, restarts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableTaskRecord {
    pub id: String,
    pub schema_version: u32,
    pub title: String,
    pub objective: String,
    pub task_type: String,
    pub domain: String,
    pub state: TaskState,
    pub current_revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responsible_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_checkpoint: Option<CheckpointReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_result: Option<ResultReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_reason_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_next_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_attempt_id: Option<String>,
    #[serde(default)]
    pub related_proposal_ids: Vec<String>,
    pub recovery_state: TaskRecoveryState,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl DurableTaskRecord {
    pub fn new(
        id: &str,
        title: &str,
        objective: &str,
        task_type: &str,
        domain: &str,
        now: i64,
    ) -> Result<Self, TaskError> {
        validate_identity(id)?;
        validate_text("title", title, 200)?;
        validate_text("objective", objective, MAX_TASK_TEXT_CHARS)?;
        validate_text("task_type", task_type, 64)?;
        validate_text("domain", domain, 64)?;
        let mut record = Self {
            id: id.to_string(),
            schema_version: TASK_SCHEMA_VERSION,
            title: bounded_text(title, 200),
            objective: bounded_text(objective, MAX_TASK_TEXT_CHARS),
            task_type: bounded_text(task_type, 64),
            domain: bounded_text(domain, 64),
            state: TaskState::Created,
            current_revision: 1,
            requester_id: None,
            responsible_agent_id: None,
            serving_model_id: None,
            parent_task_id: None,
            workspace_ref: None,
            project_ref: None,
            latest_checkpoint: None,
            latest_result: None,
            waiting_reason_code: None,
            required_next_action: None,
            current_attempt_id: None,
            related_proposal_ids: Vec::new(),
            recovery_state: TaskRecoveryState::NotRequired,
            created_at: now,
            updated_at: now,
            record_revision: 1,
            record_digest: String::new(),
        };
        record.seal();
        Ok(record)
    }

    pub fn new_revision(
        &self,
        title: &str,
        objective: &str,
        now: i64,
        change_reason: Option<&str>,
    ) -> Result<TaskRevisionRecord, TaskError> {
        Ok(TaskRevisionRecord {
            task_id: self.id.clone(),
            revision: 1,
            title: bounded_text(title, 200),
            objective: bounded_text(objective, MAX_TASK_TEXT_CHARS),
            scope: String::new(),
            exclusions: Vec::new(),
            acceptance_criteria: Vec::new(),
            required_permissions: Vec::new(),
            repository_revision: None,
            created_at: now,
            accepted: true,
            change_reason: change_reason.map(|text| bounded_text(text, 160)),
        })
    }

    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }

    pub fn label_key(&self) -> &'static str {
        self.state.label_key()
    }
}

/// Execution attempt record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptRecord {
    pub id: String,
    pub task_id: String,
    pub task_revision: u32,
    pub responsible_agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    pub state: AttemptState,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    pub last_activity_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<CheckpointReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ResultReference>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub termination_reason: Option<String>,
    pub recovery_state: TaskRecoveryState,
    pub record_revision: u64,
    pub record_digest: String,
}

impl AttemptRecord {
    pub fn start(
        id: &str,
        task_id: &str,
        task_revision: u32,
        responsible_agent_id: &str,
        now: i64,
    ) -> Result<Self, TaskError> {
        validate_identity(id)?;
        validate_identity(task_id)?;
        validate_text("responsible_agent_id", responsible_agent_id, 120)?;
        if task_revision == 0 {
            return Err(TaskError::InvalidInput(
                "attempt revision must be positive".into(),
            ));
        }
        let mut attempt = Self {
            id: id.to_string(),
            task_id: task_id.to_string(),
            task_revision,
            responsible_agent_id: responsible_agent_id.to_string(),
            provider_id: None,
            model_id: None,
            environment: None,
            state: AttemptState::Started,
            started_at: now,
            completed_at: None,
            last_activity_at: now,
            checkpoint: None,
            result: None,
            evidence_refs: Vec::new(),
            termination_reason: None,
            recovery_state: TaskRecoveryState::NotRequired,
            record_revision: 1,
            record_digest: String::new(),
        };
        attempt.seal();
        Ok(attempt)
    }

    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

/// Task-level error taxonomy. Storage failures keep their precise `StorageError` category.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskError {
    Storage(StorageError),
    InvalidInput(String),
    NotFound(String),
    InvalidTransition {
        from: TaskState,
        to: TaskState,
    },
    CompletionEvidenceRequired,
    ObsoleteRevision {
        attempt_revision: u32,
        task_revision: u32,
    },
    ObsoleteAttempt(String),
    CircularRelationship,
    CrossProfileReference(String),
    DeleteBlocked(String),
    Duplicate(String),
    EvidenceLimitExceeded {
        limit: usize,
    },
    EvidenceIntegrity(String),
}

impl TaskError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Storage(error) => error.code(),
            Self::InvalidInput(_) => "invalid_input",
            Self::NotFound(_) => "task_not_found",
            Self::InvalidTransition { .. } => "invalid_transition",
            Self::CompletionEvidenceRequired => "completion_evidence_required",
            Self::ObsoleteRevision { .. } => "obsolete_revision",
            Self::ObsoleteAttempt(_) => "obsolete_attempt",
            Self::CircularRelationship => "circular_relationship",
            Self::CrossProfileReference(_) => "cross_profile_reference",
            Self::DeleteBlocked(_) => "delete_blocked",
            Self::Duplicate(_) => "duplicate",
            Self::EvidenceLimitExceeded { .. } => "evidence_limit_exceeded",
            Self::EvidenceIntegrity(_) => "evidence_integrity_failed",
        }
    }
}

impl std::fmt::Display for TaskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Storage(error) => write!(f, "{error}"),
            Self::InvalidInput(detail) => write!(f, "invalid input: {detail}"),
            Self::NotFound(id) => write!(f, "not found: {id}"),
            Self::InvalidTransition { from, to } => {
                write!(
                    f,
                    "invalid transition from {} to {}",
                    from.code(),
                    to.code()
                )
            }
            Self::CompletionEvidenceRequired => {
                write!(f, "completion requires verified evidence")
            }
            Self::ObsoleteRevision {
                attempt_revision,
                task_revision,
            } => write!(
                f,
                "obsolete revision: attempt revision {attempt_revision}, task revision {task_revision}"
            ),
            Self::ObsoleteAttempt(id) => write!(f, "obsolete attempt: {id}"),
            Self::CircularRelationship => write!(f, "circular task relationship"),
            Self::CrossProfileReference(detail) => write!(f, "cross-profile reference: {detail}"),
            Self::DeleteBlocked(detail) => write!(f, "delete blocked: {detail}"),
            Self::Duplicate(detail) => write!(f, "duplicate: {detail}"),
            Self::EvidenceLimitExceeded { limit } => {
                write!(f, "evidence limit exceeded: {limit} bytes")
            }
            Self::EvidenceIntegrity(detail) => write!(f, "evidence integrity failed: {detail}"),
        }
    }
}

impl From<StorageError> for TaskError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

/// Bounded list query for the Workplace task views.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskQuery {
    pub state: Option<TaskState>,
    pub responsible_agent_id: Option<String>,
    pub parent_task_id: Option<String>,
    pub cursor: Option<String>,
    pub limit: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskPage {
    pub tasks: Vec<DurableTaskRecord>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// One confirmed or descriptive operational activity row for the shared Workplace feed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskActivityEvent {
    pub id: i64,
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub kind: String,
    /// True when the event is a confirmed state change recorded by the store, false for a
    /// descriptive status message supplied by a caller.
    pub confirmed: bool,
    pub summary_code: String,
    pub detail: String,
}

impl TaskActivityEvent {
    pub fn new(
        at: i64,
        task_id: Option<&str>,
        attempt_id: Option<&str>,
        agent_id: Option<&str>,
        kind: &str,
        confirmed: bool,
        summary_code: &str,
        detail: &str,
    ) -> Result<Self, TaskError> {
        validate_text("detail", detail, 240)?;
        Ok(Self {
            id: 0,
            at,
            task_id: task_id.map(str::to_string),
            attempt_id: attempt_id.map(str::to_string),
            agent_id: agent_id.map(str::to_string),
            kind: bounded_text(kind, 64),
            confirmed,
            summary_code: bounded_text(summary_code, 80),
            detail: bounded_text(detail, 240),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityFilter {
    pub task_id: Option<String>,
    pub agent_id: Option<String>,
    pub kind: Option<String>,
    pub before_id: Option<i64>,
    pub limit: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityPage {
    pub events: Vec<TaskActivityEvent>,
    pub next_before_id: Option<i64>,
    pub has_more: bool,
}

/// Startup reconciliation report: what was examined, never what was executed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReconciliationReport {
    pub tasks_interrupted: usize,
    pub attempts_interrupted: usize,
    pub waits_observation_unavailable: usize,
    pub tasks_marked_interrupted_for_waits: usize,
}

/// Counts used by the bounded task/attempt tests and Workplace headers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskStatistics {
    pub total: usize,
    pub active: usize,
    pub waiting: usize,
    pub needing_owner: usize,
    pub recovery_required: usize,
}

/// Backend-independent task persistence contract. Callers only see these typed records.
pub trait TaskStore: Send + Sync {
    fn create_task(
        &self,
        task: &DurableTaskRecord,
        revision: &TaskRevisionRecord,
    ) -> Result<(), TaskError>;
    fn load_task(&self, id: &str) -> Result<Option<DurableTaskRecord>, StorageError>;
    fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage, StorageError>;
    fn transition_task(
        &self,
        id: &str,
        expected_revision: u64,
        next: TaskState,
        now: i64,
        note: Option<&str>,
    ) -> Result<DurableTaskRecord, TaskError>;
    fn revise_task(
        &self,
        id: &str,
        expected_revision: u64,
        title: &str,
        objective: &str,
        reason: Option<&str>,
        now: i64,
    ) -> Result<DurableTaskRecord, TaskError>;
    fn start_attempt(
        &self,
        attempt: &AttemptRecord,
    ) -> Result<(DurableTaskRecord, AttemptRecord), TaskError>;
    fn finish_attempt(
        &self,
        attempt_id: &str,
        state: AttemptState,
        termination_reason: Option<&str>,
        now: i64,
    ) -> Result<AttemptRecord, TaskError>;
    fn record_checkpoint(
        &self,
        task_id: &str,
        attempt_id: &str,
        checkpoint: &CheckpointReference,
        now: i64,
    ) -> Result<DurableTaskRecord, TaskError>;
    fn record_result(
        &self,
        result: &ResultReference,
        now: i64,
    ) -> Result<DurableTaskRecord, TaskError>;
    fn complete_task(
        &self,
        id: &str,
        expected_revision: u64,
        now: i64,
        note: Option<&str>,
    ) -> Result<DurableTaskRecord, TaskError>;
    fn register_child(
        &self,
        parent_id: &str,
        child: &DurableTaskRecord,
        revision: &TaskRevisionRecord,
        relation: &str,
        now: i64,
    ) -> Result<DurableTaskRecord, TaskError>;
    fn list_children(&self, parent_id: &str) -> Result<Vec<DurableTaskRecord>, StorageError>;
    fn list_attempts(&self, task_id: &str) -> Result<Vec<AttemptRecord>, StorageError>;
    fn list_revisions(&self, task_id: &str) -> Result<Vec<TaskRevisionRecord>, StorageError>;
    fn link_proposal(
        &self,
        task_id: &str,
        proposal_id: &str,
        relation: &str,
        now: i64,
    ) -> Result<(), TaskError>;
    fn list_proposal_links(&self, task_id: &str) -> Result<Vec<(String, String)>, StorageError>;
    fn record_evidence(&self, evidence: &EvidenceReference) -> Result<(), TaskError>;
    fn load_evidence(&self, id: &str) -> Result<Option<EvidenceReference>, StorageError>;
    fn list_evidence(
        &self,
        task_id: &str,
        limit: usize,
    ) -> Result<Vec<EvidenceReference>, StorageError>;
    /// Exact number of recorded evidence metadata rows for the task (bounded SQL COUNT, used to
    /// report exact omitted counts without loading every row).
    fn count_evidence(&self, task_id: &str) -> Result<usize, StorageError>;
    fn append_activity(&self, event: &TaskActivityEvent) -> Result<i64, TaskError>;
    fn list_activity(&self, filter: &ActivityFilter) -> Result<ActivityPage, StorageError>;
    fn load_wait(&self, id: &str) -> Result<Option<WaitingConditionRecord>, StorageError>;
    fn list_waits(&self, task_id: &str) -> Result<Vec<WaitingConditionRecord>, StorageError>;
    fn active_waits(&self, limit: usize) -> Result<Vec<WaitingConditionRecord>, StorageError>;
    fn recent_waits(&self, limit: usize) -> Result<Vec<WaitingConditionRecord>, StorageError>;
    fn continuation(
        &self,
        task_id: &str,
    ) -> Result<Option<crate::task_continuation::ContinuationPackage>, TaskError>;
    fn list_continuation_events(
        &self,
        query: &ContinuationEventQuery,
    ) -> Result<Vec<ContinuationEventRecord>, StorageError>;
    fn load_continuation_event(
        &self,
        id: &str,
    ) -> Result<Option<ContinuationEventRecord>, StorageError>;
    fn acknowledge_continuation_event(
        &self,
        id: &str,
        acknowledged_by: &str,
        now: i64,
    ) -> Result<ContinuationEventRecord, TaskError>;
    fn continuation_decisions_for_event(
        &self,
        _event_id: &str,
        _limit: usize,
    ) -> Result<Vec<crate::task_continuation_flow::ContinuationDecisionRecord>, StorageError> {
        Ok(Vec::new())
    }
    fn delete_task(&self, id: &str) -> Result<(), TaskError>;
    fn statistics(&self) -> Result<TaskStatistics, StorageError>;
    fn reconcile_startup(&self, now: i64) -> Result<ReconciliationReport, TaskError>;
}

/// SQLite implementation of [`TaskStore`] (and the 2E.2 waiting-condition operations).
#[derive(Clone)]
pub struct SqliteTaskStore {
    database: Arc<SessionDatabase>,
}

impl SqliteTaskStore {
    pub fn open_or_create(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Ok(Self {
            database: Arc::new(SessionDatabase::open_or_create(path)?),
        })
    }

    pub fn open_for_profile(
        path: impl AsRef<Path>,
        profile_id: &str,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            database: Arc::new(SessionDatabase::open_for_profile(path, profile_id)?),
        })
    }

    /// Share one open session database (and its serialized connection) with another store.
    pub fn from_database(database: Arc<SessionDatabase>) -> Self {
        Self { database }
    }

    pub fn database(&self) -> &Arc<SessionDatabase> {
        &self.database
    }

    pub fn schema_version(&self) -> Result<u32, StorageError> {
        self.database.schema_version()
    }

    #[doc(hidden)]
    pub fn inject_fault_once(&self, fault: crate::session_store::StorageFault) {
        self.database.inject_fault_once(fault);
    }

    fn mutate_task<T>(
        &self,
        id: &str,
        expected_revision: u64,
        now: i64,
        action: impl FnOnce(&mut DurableTaskRecord, &Transaction<'_>) -> Result<T, TaskError>,
    ) -> Result<(DurableTaskRecord, T), TaskError> {
        let rich: std::cell::RefCell<Option<TaskError>> = std::cell::RefCell::new(None);
        let result = self.database.write(|transaction| {
            let Some(mut task) = fetch_task(transaction, id)? else {
                return Err(StorageError::NotFound(id.to_string()));
            };
            if task.record_revision != expected_revision {
                return Err(StorageError::Conflict {
                    expected: expected_revision,
                    found: task.record_revision,
                });
            }
            let extra = match action(&mut task, transaction) {
                Ok(extra) => extra,
                Err(TaskError::Storage(inner)) => return Err(inner),
                Err(other) => {
                    *rich.borrow_mut() = Some(other);
                    return Err(StorageError::InvalidRecord("task_rich_error".into()));
                }
            };
            task.updated_at = now;
            task.record_revision = task.record_revision.saturating_add(1);
            task.seal();
            update_task_row(transaction, &task)?;
            Ok((task, extra))
        });
        match result {
            Ok(pair) => Ok(pair),
            Err(StorageError::InvalidRecord(message)) if message == "task_rich_error" => {
                Err(rich.into_inner().expect("rich task error"))
            }
            Err(other) => Err(TaskError::Storage(other)),
        }
    }

    /// Create a waiting condition for a task or attempt (milestone 2E.2 section 8).
    pub fn create_wait(&self, wait: &WaitingConditionRecord) -> Result<(), TaskError> {
        if !wait.verify_digest() {
            return Err(TaskError::InvalidInput(
                "waiting record digest is invalid".into(),
            ));
        }
        validate_wait(wait)?;
        self.database
            .write(|transaction| {
                let task: Option<String> = transaction
                    .query_row(
                        "SELECT id FROM durable_tasks WHERE id = ?1",
                        [&wait.task_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if task.is_none() {
                    return Err(StorageError::NotFound(wait.task_id.clone()));
                }
                if let Some(attempt) = &wait.attempt_id {
                    let belongs: Option<i64> = transaction
                        .query_row(
                            "SELECT 1 FROM durable_task_attempts WHERE id = ?1 AND task_id = ?2",
                            params![attempt, wait.task_id],
                            |row| row.get(0),
                        )
                        .optional()
                        .map_err(map_sql_error)?;
                    if belongs.is_none() {
                        return Err(StorageError::Constraint(
                            "waiting condition attempt does not belong to the task".into(),
                        ));
                    }
                }
                insert_wait_row_tx(transaction, wait)?;
                append_activity(
                    transaction,
                    &TaskActivityEvent {
                        id: 0,
                        at: wait.started_at,
                        task_id: Some(wait.task_id.clone()),
                        attempt_id: wait.attempt_id.clone(),
                        agent_id: wait.attempt_agent_id.clone(),
                        kind: "wait_created".into(),
                        confirmed: true,
                        summary_code: wait.kind.activity_key().into(),
                        detail: bounded_text(&wait.awaited, 200),
                    },
                )?;
                Ok(())
            })
            .map_err(TaskError::Storage)
    }

    pub fn load_wait(&self, id: &str) -> Result<Option<WaitingConditionRecord>, StorageError> {
        self.database.read(|connection| {
            connection
                .query_row(
                    "SELECT record_json FROM durable_waiting_conditions WHERE id = ?1",
                    [id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(map_sql_error)?
                .map(|json| {
                    serde_json::from_str::<WaitingConditionRecord>(&json).map_err(|_| {
                        StorageError::InvalidRecord("waiting condition payload is invalid".into())
                    })
                })
                .transpose()
        })
    }

    pub fn list_waits(&self, task_id: &str) -> Result<Vec<WaitingConditionRecord>, StorageError> {
        self.database
            .read(|connection| load_waits_where(connection, "task_id = ?1", params![task_id]))
    }

    pub fn active_waits(&self, limit: usize) -> Result<Vec<WaitingConditionRecord>, StorageError> {
        let limit = limit.clamp(1, MAX_PAGE_LIMIT);
        self.database.read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json, due_at FROM durable_waiting_conditions \
                     WHERE state IN ('active', 'observation_unavailable') \
                     ORDER BY started_at ASC, id ASC LIMIT ?1",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([limit as i64], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
                })
                .map_err(map_sql_error)?;
            let mut waits = Vec::new();
            for row in rows {
                let (json, due_at) = row.map_err(map_sql_error)?;
                if let Ok(wait) = parse_wait(&json, due_at) {
                    waits.push(wait);
                }
            }
            Ok(waits)
        })
    }

    /// Bounded recent waits for Workplace background tabs: active and observation-unavailable
    /// waits first, then recently closed waits so results and acknowledgements stay visible.
    pub fn recent_waits(&self, limit: usize) -> Result<Vec<WaitingConditionRecord>, StorageError> {
        let limit = limit.clamp(1, MAX_PAGE_LIMIT);
        self.database.read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json, due_at FROM durable_waiting_conditions \
                     ORDER BY CASE WHEN state IN ('active', 'observation_unavailable') THEN 0 ELSE 1 END, \
                              updated_at DESC, started_at DESC, id ASC LIMIT ?1",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([limit as i64], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
                })
                .map_err(map_sql_error)?;
            let mut waits = Vec::new();
            for row in rows {
                let (json, due_at) = row.map_err(map_sql_error)?;
                if let Ok(wait) = parse_wait(&json, due_at) {
                    waits.push(wait);
                }
            }
            Ok(waits)
        })
    }

    /// Observe one waiting condition deterministically. No model inference happens here.
    ///
    /// * An unchanged pending observation performs no write and returns `Unchanged`.
    /// * A satisfied observation is idempotent per `notification_key`: duplicates never create
    ///   a second result reference.
    /// * A timeout is recorded as `TimedOut` and never as completion evidence.
    pub fn observe_wait(
        &self,
        wait_id: &str,
        notification_key: Option<&str>,
        observation: &WaitObservation,
        now: i64,
    ) -> Result<WaitObservationResult, TaskError> {
        let key = notification_key
            .map(|text| bounded_text(text, 120))
            .filter(|text| !text.is_empty());
        self.database
            .write(|transaction| {
                observe_wait_tx(transaction, wait_id, key.as_deref(), observation, now)
            })
            .map_err(TaskError::Storage)
    }

    /// Record that observation of an automatic wait became unavailable (permission revoked, lost
    /// process identity, missing root, ...). Unlike the legacy diagnostic-only `Unavailable`
    /// observation, this moves the wait to `ObservationUnavailable`, optionally stops automatic
    /// observation, and publishes a durable continuation event once per transition.
    pub fn record_wait_observation_unavailable(
        &self,
        wait_id: &str,
        detail: &str,
        stop_observation: bool,
        now: i64,
    ) -> Result<WaitingConditionRecord, TaskError> {
        let detail = bounded_text(detail, 200);
        self.database
            .write(|transaction| {
                let Some(mut wait) = fetch_wait(transaction, wait_id)? else {
                    return Err(StorageError::NotFound(wait_id.to_string()));
                };
                if let Some((reason, task)) = wait_binding_obsolete(transaction, &wait)? {
                    return fence_wait_tx(transaction, wait, reason, &task, now);
                }
                if wait.state != WaitingConditionState::Active {
                    return Ok(wait);
                }
                let Some(task) = fetch_task(transaction, &wait.task_id)? else {
                    return Err(StorageError::NotFound(wait.task_id.clone()));
                };
                wait.state = WaitingConditionState::ObservationUnavailable;
                wait.last_observation = Some(detail.clone());
                wait.last_observed_at = Some(now);
                wait.updated_at = now;
                if stop_observation {
                    wait.automatic_observation = false;
                }
                {
                    wait.record_revision = wait.record_revision.saturating_add(1);
                    wait.seal();
                    save_wait(transaction, &wait)?;
                    append_activity(
                        transaction,
                        &TaskActivityEvent {
                            id: 0,
                            at: now,
                            task_id: Some(wait.task_id.clone()),
                            attempt_id: wait.attempt_id.clone(),
                            agent_id: wait.attempt_agent_id.clone(),
                            kind: "wait_observation_unavailable".into(),
                            confirmed: true,
                            summary_code: wait.kind.activity_key().into(),
                            detail: detail.clone(),
                        },
                    )?;
                    record_wait_event_tx(
                        transaction,
                        &wait,
                        &task,
                        ContinuationEventCategory::WaitObservationUnavailable,
                        "observation_unavailable",
                        &detail,
                        None,
                        &format!("r{}", wait.record_revision),
                        None,
                        now,
                    )?;
                }
                Ok(wait)
            })
            .map_err(TaskError::Storage)
    }

    /// Reconsider an `ObservationUnavailable` wait after restart when the service can verify
    /// trustworthy evidence again (matching process identity still running, re-authorized file
    /// root, existing dependency task). The wait returns to `Active` with `automatic_observation`
    /// re-enabled when requested; it never resumes model inference or replays an operation.
    pub fn reactivate_wait_observation(
        &self,
        wait_id: &str,
        detail: &str,
        due_at: Option<i64>,
        now: i64,
    ) -> Result<WaitingConditionRecord, TaskError> {
        let detail = bounded_text(detail, 200);
        self.database
            .write(|transaction| {
                let Some(mut wait) = fetch_wait(transaction, wait_id)? else {
                    return Err(StorageError::NotFound(wait_id.to_string()));
                };
                if wait.state != WaitingConditionState::ObservationUnavailable {
                    return Ok(wait);
                }
                if let Some((reason, task)) = wait_binding_obsolete(transaction, &wait)? {
                    return fence_wait_tx(transaction, wait.clone(), reason, &task, now);
                }
                let Some(task) = fetch_task(transaction, &wait.task_id)? else {
                    return Err(StorageError::NotFound(wait.task_id.clone()));
                };
                wait.state = WaitingConditionState::Active;
                wait.automatic_observation = true;
                wait.last_observation = Some(detail.clone());
                wait.last_observed_at = Some(now);
                wait.updated_at = now;
                wait.record_revision = wait.record_revision.saturating_add(1);
                wait.seal();
                save_wait(transaction, &wait)?;
                if let Some(due) = due_at {
                    transaction
                        .execute(
                            "UPDATE durable_waiting_conditions SET due_at = ?1 WHERE id = ?2",
                            params![due, wait.id],
                        )
                        .map_err(map_sql_error)?;
                    wait.next_due_at = Some(due);
                }
                let _ = task;
                append_activity(
                    transaction,
                    &TaskActivityEvent {
                        id: 0,
                        at: now,
                        task_id: Some(wait.task_id.clone()),
                        attempt_id: wait.attempt_id.clone(),
                        agent_id: wait.attempt_agent_id.clone(),
                        kind: "wait_observation_reactivated".into(),
                        confirmed: true,
                        summary_code: wait.kind.activity_key().into(),
                        detail,
                    },
                )?;
                Ok(wait)
            })
            .map_err(TaskError::Storage)
    }

    /// Persist only the operational fallback schedule. This deliberately does not touch the
    /// sealed wait record, its revision or the activity feed: an unchanged pending observation
    /// must not cause repeated record writes.
    pub fn schedule_wait_due(
        &self,
        wait_id: &str,
        due_at: Option<i64>,
        _now: i64,
    ) -> Result<(), TaskError> {
        self.database
            .write(|transaction| {
                let updated = transaction
                    .execute(
                        "UPDATE durable_waiting_conditions SET due_at = ?1 WHERE id = ?2",
                        params![due_at, wait_id],
                    )
                    .map_err(map_sql_error)?;
                if updated == 0 {
                    return Err(StorageError::NotFound(wait_id.to_string()));
                }
                Ok(())
            })
            .map_err(TaskError::Storage)
    }

    /// Fence a wait whose outcome can no longer influence current execution (task revised, attempt
    /// superseded, task closed). It produces no result and never changes the task; a fenced
    /// informational event preserves the historical observation for the owner.
    pub fn fence_wait(
        &self,
        wait_id: &str,
        reason: &str,
        now: i64,
    ) -> Result<WaitingConditionRecord, TaskError> {
        let reason = bounded_text(reason, 120);
        self.database
            .write(|transaction| {
                let Some(wait) = fetch_wait(transaction, wait_id)? else {
                    return Err(StorageError::NotFound(wait_id.to_string()));
                };
                if wait.state.is_terminal() {
                    return Ok(wait);
                }
                let Some(task) = fetch_task(transaction, &wait.task_id)? else {
                    return Err(StorageError::NotFound(wait.task_id.clone()));
                };
                fence_wait_tx(transaction, wait, &reason, &task, now)
            })
            .map_err(TaskError::Storage)
    }

    /// Atomically register a durable wait: validate explicit task/revision/attempt binding, reject
    /// circular task-completion wait dependencies, insert the wait with its operational due slot
    /// and move the task into the waiting (or owner-approval) state. Registering the same active
    /// wait identity again is idempotent and returns the existing record.
    pub fn register_task_wait(
        &self,
        wait: &WaitingConditionRecord,
        transition_to: Option<TaskState>,
        waiting_reason_code: Option<&str>,
        required_next_action: Option<&str>,
        now: i64,
    ) -> Result<(WaitingConditionRecord, bool), TaskError> {
        if !wait.verify_digest() {
            return Err(TaskError::InvalidInput(
                "waiting record digest is invalid".into(),
            ));
        }
        validate_wait(wait)?;
        self.database
            .write(|transaction| {
                let existing = fetch_wait(transaction, &wait.id)?;
                if let Some(existing) = existing {
                    if existing.task_id == wait.task_id && existing.kind == wait.kind {
                        if !existing.state.is_terminal() {
                            return Ok((existing, false));
                        }
                        return Err(StorageError::Constraint(
                            "waiting condition identity is already closed".into(),
                        ));
                    }
                    return Err(StorageError::Constraint(
                        "waiting condition identity belongs to another task".into(),
                    ));
                }
                let Some(mut task) = fetch_task(transaction, &wait.task_id)? else {
                    return Err(StorageError::NotFound(wait.task_id.clone()));
                };
                if task.state.is_terminal() {
                    return Err(StorageError::Constraint(
                        "terminal task cannot register a waiting condition".into(),
                    ));
                }
                if wait.task_revision == 0 || wait.task_revision != task.current_revision {
                    return Err(StorageError::Constraint("wait_revision_mismatch".into()));
                }
                if let Some(attempt_id) = &wait.attempt_id {
                    let Some(attempt) = fetch_attempt(transaction, attempt_id)? else {
                        return Err(StorageError::NotFound(attempt_id.clone()));
                    };
                    if attempt.task_id != wait.task_id
                        || attempt.task_revision != wait.task_revision
                        || task.current_attempt_id.as_deref() != Some(attempt_id.as_str())
                    {
                        return Err(StorageError::Constraint("wait_attempt_not_current".into()));
                    }
                }
                if wait.kind == WaitKind::TaskCompletion {
                    let WaitEventSource::Task {
                        task_id: dependency,
                    } = &wait.event_source
                    else {
                        return Err(StorageError::Constraint(
                            "task_completion_wait_needs_task_source".into(),
                        ));
                    };
                    if dependency == &wait.task_id {
                        return Err(StorageError::Constraint("circular_wait_dependency".into()));
                    }
                    if task_completion_would_cycle(transaction, &wait.task_id, dependency)? {
                        return Err(StorageError::Constraint("circular_wait_dependency".into()));
                    }
                }
                insert_wait_row_tx(transaction, wait)?;
                append_activity(
                    transaction,
                    &TaskActivityEvent {
                        id: 0,
                        at: wait.started_at,
                        task_id: Some(wait.task_id.clone()),
                        attempt_id: wait.attempt_id.clone(),
                        agent_id: wait.attempt_agent_id.clone(),
                        kind: "wait_created".into(),
                        confirmed: true,
                        summary_code: wait.kind.activity_key().into(),
                        detail: bounded_text(&wait.awaited, 200),
                    },
                )?;
                if let Some(target) = transition_to
                    && task.state != target
                {
                    if !task.state.can_transition_to(target) {
                        return Err(StorageError::Constraint(format!(
                            "wait_task_state_transition_invalid:{}:{}",
                            task.state.code(),
                            target.code()
                        )));
                    }
                    task.state = target;
                    task.waiting_reason_code = waiting_reason_code.map(str::to_string);
                    task.required_next_action = required_next_action.map(str::to_string);
                    task.updated_at = now;
                    task.record_revision = task.record_revision.saturating_add(1);
                    task.seal();
                    update_task_row(transaction, &task)?;
                    append_activity(
                        transaction,
                        &TaskActivityEvent {
                            id: 0,
                            at: now,
                            task_id: Some(task.id.clone()),
                            attempt_id: task.current_attempt_id.clone(),
                            agent_id: task.responsible_agent_id.clone(),
                            kind: "task_state_changed".into(),
                            confirmed: true,
                            summary_code: format!("workplace.activity.{}", target.code()),
                            detail: waiting_reason_code
                                .unwrap_or("")
                                .chars()
                                .take(200)
                                .collect(),
                        },
                    )?;
                }
                Ok((wait.clone(), true))
            })
            .map_err(|error: StorageError| match error {
                StorageError::Constraint(message) if message == "circular_wait_dependency" => {
                    TaskError::CircularRelationship
                }
                StorageError::Constraint(message) if message == "wait_revision_mismatch" => {
                    TaskError::InvalidInput("wait is bound to a different task revision".into())
                }
                StorageError::Constraint(message) if message == "wait_attempt_not_current" => {
                    TaskError::InvalidInput("wait attempt is not the current task attempt".into())
                }
                StorageError::Constraint(message)
                    if message.starts_with("wait_task_state_transition_invalid:") =>
                {
                    TaskError::InvalidInput(message)
                }
                other => TaskError::Storage(other),
            })
    }

    /// Bounded due query for the waiter: only automatic, supported waits whose persisted due slot
    /// has arrived are returned, ordered fairly by due time then id using the state/due index.
    pub fn list_due_waits(
        &self,
        now: i64,
        limit: usize,
    ) -> Result<Vec<WaitingConditionRecord>, StorageError> {
        let limit = limit.clamp(1, MAX_PAGE_LIMIT);
        self.database.read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json, due_at FROM durable_waiting_conditions \
                     WHERE state IN ('active', 'observation_unavailable') \
                       AND automatic_observation = 1 \
                       AND (due_at IS NULL OR due_at <= ?1) \
                     ORDER BY COALESCE(due_at, started_at) ASC, id ASC LIMIT ?2",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map(params![now, limit as i64], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
                })
                .map_err(map_sql_error)?;
            let mut waits = Vec::new();
            for row in rows {
                let (json, due_at) = row.map_err(map_sql_error)?;
                if let Ok(wait) = parse_wait(&json, due_at) {
                    waits.push(wait);
                }
            }
            Ok(waits)
        })
    }

    /// Earliest persisted due slot among automatic active waits (for timer scheduling).
    pub fn next_wait_due_at(&self) -> Result<Option<i64>, StorageError> {
        self.database.read(|connection| {
            connection
                .query_row(
                    "SELECT min(COALESCE(due_at, started_at)) FROM durable_waiting_conditions \
                     WHERE state IN ('active', 'observation_unavailable') \
                       AND automatic_observation = 1",
                    [],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .map_err(map_sql_error)
        })
    }

    /// Stop observing a background wait without cancelling the owning task and without
    /// terminating the external operation.
    pub fn stop_wait_observation(
        &self,
        wait_id: &str,
        now: i64,
    ) -> Result<WaitingConditionRecord, TaskError> {
        self.database
            .write(|transaction| {
                let Some(mut wait) = fetch_wait(transaction, wait_id)? else {
                    return Err(StorageError::NotFound(wait_id.to_string()));
                };
                wait.automatic_observation = false;
                wait.last_observation = Some("observation_stopped_by_owner".into());
                wait.last_observed_at = Some(now);
                wait.updated_at = now;
                wait.record_revision = wait.record_revision.saturating_add(1);
                wait.seal();
                save_wait(transaction, &wait)?;
                append_activity(
                    transaction,
                    &TaskActivityEvent {
                        id: 0,
                        at: now,
                        task_id: Some(wait.task_id.clone()),
                        attempt_id: wait.attempt_id.clone(),
                        agent_id: wait.attempt_agent_id.clone(),
                        kind: "wait_observation_stopped".into(),
                        confirmed: true,
                        summary_code: wait.kind.activity_key().into(),
                        detail: "task_and_external_operation_unchanged".into(),
                    },
                )?;
                Ok(wait)
            })
            .map_err(TaskError::Storage)
    }

    /// Cancel the owning task: the task becomes Cancelled and its active waits are cancelled.
    /// This never claims that an external process was terminated.
    pub fn cancel_task(
        &self,
        task_id: &str,
        expected_revision: u64,
        now: i64,
        note: Option<&str>,
    ) -> Result<DurableTaskRecord, TaskError> {
        let task =
            self.transition_task(task_id, expected_revision, TaskState::Cancelled, now, note)?;
        self.database
            .write(|transaction| {
                let waits = load_active_waits_for_task(transaction, task_id)?;
                for mut wait in waits {
                    wait.state = WaitingConditionState::Cancelled;
                    wait.last_observation = Some("task_cancelled".into());
                    wait.last_observed_at = Some(now);
                    wait.updated_at = now;
                    wait.record_revision = wait.record_revision.saturating_add(1);
                    wait.seal();
                    save_wait(transaction, &wait)?;
                    append_activity(
                        transaction,
                        &TaskActivityEvent {
                            id: 0,
                            at: now,
                            task_id: Some(wait.task_id.clone()),
                            attempt_id: wait.attempt_id.clone(),
                            agent_id: wait.attempt_agent_id.clone(),
                            kind: "wait_cancelled_with_task".into(),
                            confirmed: true,
                            summary_code: wait.kind.activity_key().into(),
                            detail: if wait.cancellation.can_terminate_external_operation {
                                "external_operation_may_be_terminated".into()
                            } else {
                                "external_operation_not_terminated".into()
                            },
                        },
                    )?;
                }
                Ok(())
            })
            .map_err(TaskError::Storage)?;
        Ok(task)
    }

    /// Load a stored task result reference by its stable id.
    pub fn load_task_result(&self, id: &str) -> Result<Option<ResultReference>, TaskError> {
        self.database
            .read(|connection| load_result(connection, id))
            .map_err(TaskError::Storage)
    }

    /// Publish a durable outcome event for an external-session deterministic task (Milestone 2E.5).
    ///
    /// Reuses the existing sealed continuation-event ledger and idempotent event key; it never
    /// writes a second event log. The event is addressed to the external logical agent identity
    /// so the session event feed can deliver it without exposing owner-only records.
    pub fn publish_task_outcome_event(
        &self,
        task_id: &str,
        category: ContinuationEventCategory,
        outcome: &str,
        detail: &str,
        recipient: &str,
        evidence_refs: &[String],
        now: i64,
    ) -> Result<ContinuationEventRecord, TaskError> {
        if !matches!(
            category,
            ContinuationEventCategory::TaskCompleted | ContinuationEventCategory::TaskFailed
        ) {
            return Err(TaskError::InvalidInput(
                "external task outcome event category is not supported".into(),
            ));
        }
        let outcome = bounded_text(outcome, MAX_EVENT_OUTCOME_CHARS);
        let detail = bounded_text(detail, 120);
        self.database
            .write(|transaction| {
                let Some(task) = fetch_task(transaction, task_id)? else {
                    return Err(StorageError::NotFound(task_id.to_string()));
                };
                let requires_reconciliation = task_requires_reconciliation(&task);
                let summary = bounded_text(
                    &format!("{} — {}", task.title, detail),
                    MAX_EVENT_SUMMARY_CHARS,
                );
                let event_key = bounded_text(
                    &format!(
                        "task:{}:{}:r{}",
                        task.id,
                        category.code(),
                        task.current_revision
                    ),
                    240,
                );
                insert_continuation_event_tx(
                    transaction,
                    ContinuationEventDraft {
                        waiting_id: None,
                        task_id: task.id.clone(),
                        task_revision: task.current_revision,
                        attempt_id: task.current_attempt_id.clone(),
                        agent_id: task.responsible_agent_id.clone(),
                        recipient: bounded_text(recipient, 120),
                        category,
                        outcome,
                        observed_at: now,
                        evidence_refs: evidence_refs.iter().take(8).cloned().collect(),
                        summary,
                        required_next_action: wait_required_next_action(
                            category,
                            requires_reconciliation,
                        )
                        .map(str::to_string),
                        requires_reconciliation,
                        fenced: false,
                        event_key,
                    },
                    now,
                )
            })
            .map_err(TaskError::Storage)
    }

    /// Publish a durable event for an outbound/inbound agent conversation (Milestone 2E.6).
    /// Reuses the same sealed continuation-event ledger; `event_key` is stable per conversation
    /// message/state so redelivery is idempotent and never a second event log.
    pub fn publish_agent_conversation_event(
        &self,
        task_id: &str,
        category: ContinuationEventCategory,
        event_key: &str,
        outcome: &str,
        detail: &str,
        recipient: &str,
        evidence_refs: &[String],
        now: i64,
    ) -> Result<ContinuationEventRecord, TaskError> {
        if !matches!(
            category,
            ContinuationEventCategory::AgentMessageReceived
                | ContinuationEventCategory::AgentRequestUpdated
        ) {
            return Err(TaskError::InvalidInput(
                "agent conversation event category is not supported".into(),
            ));
        }
        let outcome = bounded_text(outcome, MAX_EVENT_OUTCOME_CHARS);
        let detail = bounded_text(detail, 120);
        self.database
            .write(|transaction| {
                let Some(task) = fetch_task(transaction, task_id)? else {
                    return Err(StorageError::NotFound(task_id.to_string()));
                };
                let requires_reconciliation = task_requires_reconciliation(&task);
                let summary = bounded_text(
                    &format!("{} — {}", task.title, detail),
                    MAX_EVENT_SUMMARY_CHARS,
                );
                let event_key = bounded_text(event_key, 240);
                insert_continuation_event_tx(
                    transaction,
                    ContinuationEventDraft {
                        waiting_id: None,
                        task_id: task.id.clone(),
                        task_revision: task.current_revision,
                        attempt_id: task.current_attempt_id.clone(),
                        agent_id: task.responsible_agent_id.clone(),
                        recipient: bounded_text(recipient, 120),
                        category,
                        outcome,
                        observed_at: now,
                        evidence_refs: evidence_refs.iter().take(8).cloned().collect(),
                        summary,
                        required_next_action: Some("owner_review_agent_communication".into()),
                        requires_reconciliation,
                        fenced: false,
                        event_key,
                    },
                    now,
                )
            })
            .map_err(TaskError::Storage)
    }

    /// Record that an already-unavailable observation must stop because evidence is permanently
    /// untrustworthy (identity replaced, revoked permission, exited without exit code). Preserves
    /// the wait record, task and external operation; writes once only.
    pub fn stop_unavailable_wait_observation(
        &self,
        wait_id: &str,
        detail: &str,
        now: i64,
    ) -> Result<WaitingConditionRecord, TaskError> {
        let detail = bounded_text(detail, 200);
        self.database
            .write(|transaction| {
                let Some(mut wait) = fetch_wait(transaction, wait_id)? else {
                    return Err(StorageError::NotFound(wait_id.to_string()));
                };
                if wait.state != WaitingConditionState::ObservationUnavailable
                    || !wait.automatic_observation
                {
                    return Ok(wait);
                }
                wait.automatic_observation = false;
                wait.last_observation = Some(detail.clone());
                wait.last_observed_at = Some(now);
                wait.updated_at = now;
                wait.record_revision = wait.record_revision.saturating_add(1);
                wait.seal();
                save_wait(transaction, &wait)?;
                append_activity(
                    transaction,
                    &TaskActivityEvent {
                        id: 0,
                        at: now,
                        task_id: Some(wait.task_id.clone()),
                        attempt_id: wait.attempt_id.clone(),
                        agent_id: wait.attempt_agent_id.clone(),
                        kind: "wait_observation_stopped".into(),
                        confirmed: true,
                        summary_code: wait.kind.activity_key().into(),
                        detail: detail.clone(),
                    },
                )?;
                Ok(wait)
            })
            .map_err(TaskError::Storage)
    }

    pub fn list_continuation_events(
        &self,
        query: &ContinuationEventQuery,
    ) -> Result<Vec<ContinuationEventRecord>, StorageError> {
        let limit = query.limit.clamp(1, MAX_CONTINUATION_EVENT_PAGE);
        self.database.read(|connection| {
            let mut sql =
                String::from("SELECT record_json FROM task_continuation_events WHERE 1 = 1");
            let mut values: Vec<SqlValue> = Vec::new();
            if let Some(recipient) = &query.recipient {
                sql.push_str(" AND recipient = ?");
                values.push(SqlValue::Text(recipient.clone()));
            }
            if let Some(task_id) = &query.task_id {
                sql.push_str(" AND task_id = ?");
                values.push(SqlValue::Text(task_id.clone()));
            }
            if let Some(waiting_id) = &query.waiting_id {
                sql.push_str(" AND waiting_id = ?");
                values.push(SqlValue::Text(waiting_id.clone()));
            }
            if let Some(state) = query.delivery_state {
                sql.push_str(" AND delivery_state = ?");
                values.push(SqlValue::Text(state.code().to_string()));
            }
            if !query.include_fenced {
                sql.push_str(" AND fenced = 0");
            }
            sql.push_str(" ORDER BY created_at DESC, id DESC LIMIT ?");
            values.push(SqlValue::Integer(limit as i64));
            let mut statement = connection.prepare(&sql).map_err(map_sql_error)?;
            let rows = statement
                .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                    row.get::<_, String>(0)
                })
                .map_err(map_sql_error)?;
            let mut events = Vec::new();
            for row in rows {
                let json = row.map_err(map_sql_error)?;
                events.push(parse_continuation_event(&json)?);
            }
            Ok(events)
        })
    }

    /// Load one continuation event by stable id.
    pub fn load_continuation_event(
        &self,
        id: &str,
    ) -> Result<Option<ContinuationEventRecord>, StorageError> {
        self.database
            .read(|connection| load_continuation_event_by_id(connection, id))
    }

    /// Claim up to `limit` deliverable events for a consumer. Pending events become `Delivered`;
    /// already-delivered events with a missing acknowledgement are returned again with an
    /// increased delivery attempt counter (the same event id, never a duplicate accepted effect).
    /// Fenced informational events are never handed to an action consumer.
    pub fn claim_continuation_events(
        &self,
        recipient: Option<&str>,
        limit: usize,
        now: i64,
    ) -> Result<Vec<ContinuationEventRecord>, TaskError> {
        let limit = limit.clamp(1, MAX_CONTINUATION_EVENT_PAGE);
        self.database
            .write(|transaction| {
                let mut sql = String::from(
                    "SELECT record_json FROM task_continuation_events \
                     WHERE delivery_state IN ('pending', 'delivered') AND fenced = 0",
                );
                let mut values: Vec<SqlValue> = Vec::new();
                if let Some(recipient) = recipient {
                    sql.push_str(" AND recipient = ?");
                    values.push(SqlValue::Text(recipient.to_string()));
                }
                sql.push_str(" ORDER BY created_at ASC, id ASC LIMIT ?");
                values.push(SqlValue::Integer(limit as i64));
                let mut statement = transaction.prepare(&sql).map_err(map_sql_error)?;
                let rows = statement
                    .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                        row.get::<_, String>(0)
                    })
                    .map_err(map_sql_error)?;
                let mut events = Vec::new();
                for row in rows {
                    let json = row.map_err(map_sql_error)?;
                    events.push(parse_continuation_event(&json)?);
                }
                let mut claimed = Vec::new();
                for mut event in events {
                    event.delivery_state = ContinuationDeliveryState::Delivered;
                    event.delivery_attempts = event.delivery_attempts.saturating_add(1);
                    event.delivered_at.get_or_insert(now);
                    event.updated_at = now;
                    event.record_revision = event.record_revision.saturating_add(1);
                    event.seal();
                    update_continuation_event_row(transaction, &event)?;
                    claimed.push(event);
                }
                Ok(claimed)
            })
            .map_err(TaskError::Storage)
    }

    /// Acknowledge one delivered event. Idempotent: a repeated acknowledgement changes nothing.
    /// A cancelled or fenced notification is never resurrected into an acknowledged effect.
    pub fn acknowledge_continuation_event(
        &self,
        id: &str,
        acknowledged_by: &str,
        now: i64,
    ) -> Result<ContinuationEventRecord, TaskError> {
        let acknowledged_by = bounded_text(acknowledged_by, 120);
        if acknowledged_by.trim().is_empty()
            || text_contains_secret_material(&acknowledged_by)
            || contains_credential_assignment(&acknowledged_by)
        {
            return Err(TaskError::InvalidInput(
                "acknowledging identity is empty or invalid".into(),
            ));
        }
        self.database
            .write(|transaction| {
                let Some(mut event) = load_continuation_event_by_id(transaction, id)? else {
                    return Err(StorageError::NotFound(id.to_string()));
                };
                if matches!(
                    event.delivery_state,
                    ContinuationDeliveryState::Acknowledged | ContinuationDeliveryState::Cancelled
                ) {
                    return Ok(event);
                }
                event.delivery_state = ContinuationDeliveryState::Acknowledged;
                event.acknowledged_at = Some(now);
                event.acknowledged_by = Some(acknowledged_by.clone());
                event.updated_at = now;
                event.record_revision = event.record_revision.saturating_add(1);
                event.seal();
                update_continuation_event_row(transaction, &event)?;
                Ok(event)
            })
            .map_err(TaskError::Storage)
    }

    /// Cancel delivery of a continuation notification without destroying the event record, its
    /// result or its evidence. An already acknowledged notification is left unchanged.
    pub fn cancel_continuation_event(
        &self,
        id: &str,
        now: i64,
    ) -> Result<ContinuationEventRecord, TaskError> {
        self.database
            .write(|transaction| {
                let Some(mut event) = load_continuation_event_by_id(transaction, id)? else {
                    return Err(StorageError::NotFound(id.to_string()));
                };
                if matches!(
                    event.delivery_state,
                    ContinuationDeliveryState::Acknowledged | ContinuationDeliveryState::Cancelled
                ) {
                    return Ok(event);
                }
                event.delivery_state = ContinuationDeliveryState::Cancelled;
                event.updated_at = now;
                event.record_revision = event.record_revision.saturating_add(1);
                event.seal();
                update_continuation_event_row(transaction, &event)?;
                Ok(event)
            })
            .map_err(TaskError::Storage)
    }

    /// Exact evidence count for one task. `COUNT(*)` is index-bounded and does not load rows or
    /// evidence content, so a continuation can report an exact omitted count without an unbounded
    /// content query.
    pub fn count_evidence(&self, task_id: &str) -> Result<usize, StorageError> {
        self.database.read(|connection| {
            connection
                .query_row(
                    "SELECT count(*) FROM durable_task_evidence WHERE task_id = ?1",
                    [task_id],
                    |row| row.get::<_, i64>(0),
                )
                .map(|count| count.max(0) as usize)
                .map_err(map_sql_error)
        })
    }

    /// Bounded continuation package for one task, built from authoritative records.
    pub fn continuation(
        &self,
        task_id: &str,
    ) -> Result<Option<crate::task_continuation::ContinuationPackage>, TaskError> {
        let Some(task) = self.load_task(task_id)? else {
            return Ok(None);
        };
        let revisions = self.list_revisions(task_id)?;
        let revision = revisions
            .into_iter()
            .find(|revision| revision.revision == task.current_revision)
            .unwrap_or_else(|| TaskRevisionRecord {
                task_id: task.id.clone(),
                revision: task.current_revision,
                title: task.title.clone(),
                objective: task.objective.clone(),
                scope: String::new(),
                exclusions: Vec::new(),
                acceptance_criteria: Vec::new(),
                required_permissions: Vec::new(),
                repository_revision: None,
                created_at: task.created_at,
                accepted: true,
                change_reason: None,
            });
        let attempts = self.list_attempts(task_id)?;
        let waits = self.list_waits(task_id)?;
        // Fetch up to a page of evidence metadata for the compact package and obtain the exact
        // authoritative total with a bounded COUNT query; if the count is unavailable the package
        // reports an unknown total rather than claiming the fetch bound is complete.
        let evidence = self.list_evidence(task_id, 64)?;
        let evidence_total = self.count_evidence(task_id).ok();
        let mut package = crate::task_continuation::build_continuation(
            &task,
            &revision,
            &attempts,
            &waits,
            &evidence,
            evidence_total,
            task.updated_at,
        );
        // Delegated children that have not completed remain explicit work of the parent, and a
        // child completing its own assignment never marks the parent complete.
        if task.state != TaskState::Completed {
            for child in self
                .list_children(task_id)?
                .into_iter()
                .filter(|child| child.state != TaskState::Completed)
                .take(6)
            {
                let title: String = child.title.chars().take(80).collect();
                package.remaining_work.push(format!(
                    "child {}: {} — {}",
                    child.id,
                    child.state.code(),
                    title
                ));
            }
            package.remaining_work.truncate(12);
            if package.remaining_work.is_empty() {
                package
                    .remaining_work
                    .push("complete the objective and record verified evidence".into());
            }
        }
        Ok(Some(package))
    }
}

impl SqliteTaskStore {
    /// Bounded retrieval for an omitted continuation category. `section` is one of `waits`,
    /// `evidence` (newest first metadata references) or `revisions`; `retrieval_ref` values in a
    /// package look like `task:<id>#waits|evidence|revisions` and map directly to this method.
    pub fn continuation_section(
        &self,
        task_id: &str,
        section: &str,
        offset: usize,
        limit: usize,
    ) -> Result<crate::task_continuation::ContinuationSectionPage, TaskError> {
        if self.load_task(task_id)?.is_none() {
            return Err(TaskError::NotFound(task_id.to_string()));
        }
        let limit = limit.clamp(1, crate::task_continuation::MAX_SECTION_PAGE);
        let normalized = section.trim().trim_start_matches('#').to_ascii_lowercase();
        let (total_items, values): (usize, Vec<serde_json::Value>) = match normalized.as_str() {
            "waits" => {
                let all = self.list_waits(task_id)?;
                let total = all.len();
                let values = all
                    .into_iter()
                    .skip(offset)
                    .take(limit)
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| TaskError::InvalidInput("wait serialization failed".into()))?;
                (total, values)
            }
            "evidence" => {
                let total: usize = self.database.read(|connection| {
                    connection
                        .query_row(
                            "SELECT count(*) FROM durable_task_evidence WHERE task_id = ?1",
                            [task_id],
                            |row| row.get::<_, i64>(0),
                        )
                        .map(|count| count.max(0) as usize)
                        .map_err(map_sql_error)
                })?;
                let needed = offset.saturating_add(limit);
                if needed > MAX_PAGE_LIMIT {
                    return Err(TaskError::InvalidInput(
                        "continuation section offset is out of range".into(),
                    ));
                }
                let rows = self.list_evidence(task_id, needed.max(1))?;
                let values = rows
                    .into_iter()
                    .skip(offset)
                    .take(limit)
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| TaskError::InvalidInput("evidence serialization failed".into()))?;
                (total, values)
            }
            "revisions" => {
                let all = self.list_revisions(task_id)?;
                let total = all.len();
                let values = all
                    .into_iter()
                    .skip(offset)
                    .take(limit)
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| TaskError::InvalidInput("revision serialization failed".into()))?;
                (total, values)
            }
            _ => {
                return Err(TaskError::InvalidInput(
                    "unknown continuation section; expected waits, evidence or revisions".into(),
                ));
            }
        };
        let taken = values.len();
        let has_more = offset.saturating_add(taken) < total_items;
        Ok(crate::task_continuation::ContinuationSectionPage {
            task_id: task_id.to_string(),
            section: normalized.clone(),
            total_items,
            offset,
            items: values,
            has_more,
            next_offset: has_more.then_some(offset + taken),
            retrieval_ref: format!("{task_id}#{normalized}"),
        })
    }
}

impl TaskStore for SqliteTaskStore {
    fn create_task(
        &self,
        task: &DurableTaskRecord,
        revision: &TaskRevisionRecord,
    ) -> Result<(), TaskError> {
        if !task.verify_digest() {
            return Err(TaskError::InvalidInput(
                "task record digest is invalid".into(),
            ));
        }
        validate_task_record(task)?;
        if revision.task_id != task.id || revision.revision != 1 {
            return Err(TaskError::InvalidInput(
                "initial revision must belong to the task and be revision 1".into(),
            ));
        }
        validate_revision(revision)?;
        self.database
            .write(|transaction| {
                insert_task_row(transaction, task)?;
                insert_revision_row(transaction, revision)?;
                append_activity(
                    transaction,
                    &TaskActivityEvent {
                        id: 0,
                        at: task.created_at,
                        task_id: Some(task.id.clone()),
                        attempt_id: None,
                        agent_id: task.responsible_agent_id.clone(),
                        kind: "task_created".into(),
                        confirmed: true,
                        summary_code: "workplace.activity.task_created".to_string(),
                        detail: bounded_text(&task.title, 200),
                    },
                )?;
                Ok(())
            })
            .map_err(|error: StorageError| match error {
                StorageError::Constraint(_) => TaskError::Duplicate(task.id.clone()),
                other => TaskError::Storage(other),
            })
    }

    fn load_task(&self, id: &str) -> Result<Option<DurableTaskRecord>, StorageError> {
        self.database.read(|connection| {
            connection
                .query_row(
                    "SELECT record_json FROM durable_tasks WHERE id = ?1",
                    [id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(map_sql_error)?
                .map(|json| parse_task(&json))
                .transpose()
        })
    }

    fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage, StorageError> {
        let limit = if query.limit == 0 {
            50
        } else {
            query.limit.min(MAX_PAGE_LIMIT)
        };
        let mut clauses: Vec<&'static str> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();
        if let Some(state) = query.state {
            clauses.push("state = ?");
            values.push(SqlValue::Text(state.code().into()));
        }
        if let Some(agent) = &query.responsible_agent_id {
            clauses.push("responsible_agent_id = ?");
            values.push(SqlValue::Text(agent.clone()));
        }
        if let Some(parent) = &query.parent_task_id {
            clauses.push("parent_task_id = ?");
            values.push(SqlValue::Text(parent.clone()));
        }
        if let Some(cursor) = &query.cursor
            && let Some((at, id)) = parse_task_cursor(cursor)
        {
            clauses.push("(updated_at < ? OR (updated_at = ? AND id > ?))");
            values.push(SqlValue::Integer(at));
            values.push(SqlValue::Integer(at));
            values.push(SqlValue::Text(id));
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT record_json, updated_at, id FROM durable_tasks {where_sql} \
             ORDER BY updated_at DESC, id ASC LIMIT ?"
        );
        values.push(SqlValue::Integer((limit as i64) + 1));
        self.database.read(|connection| {
            let mut statement = connection.prepare(&sql).map_err(map_sql_error)?;
            let rows = statement
                .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(map_sql_error)?;
            let mut entries = Vec::new();
            for row in rows {
                entries.push(row.map_err(map_sql_error)?);
            }
            let has_more = entries.len() > limit;
            if has_more {
                entries.truncate(limit);
            }
            let next_cursor = entries.last().map(|(_, at, id)| format!("{at}|{id}"));
            let mut tasks = Vec::new();
            for (json, _, _) in entries {
                tasks.push(parse_task(&json)?);
            }
            Ok(TaskPage {
                tasks,
                next_cursor,
                has_more,
            })
        })
    }

    fn transition_task(
        &self,
        id: &str,
        expected_revision: u64,
        next: TaskState,
        now: i64,
        note: Option<&str>,
    ) -> Result<DurableTaskRecord, TaskError> {
        let (task, _) = self.mutate_task(id, expected_revision, now, |task, transaction| {
            if !task.state.can_transition_to(next) {
                return Err(TaskError::InvalidTransition {
                    from: task.state,
                    to: next,
                });
            }
            if next == TaskState::Completed {
                require_completion_evidence(task)?;
            }
            task.state = next;
            match next {
                TaskState::Interrupted => {
                    task.recovery_state = TaskRecoveryState::ReconcileRequired;
                }
                TaskState::Reconciling => {
                    task.recovery_state = TaskRecoveryState::ReconcileRequired;
                }
                TaskState::Unknown => {
                    task.recovery_state = TaskRecoveryState::Uncertain;
                }
                TaskState::Completed => {
                    task.recovery_state = TaskRecoveryState::Reconciled;
                    task.waiting_reason_code = None;
                    task.required_next_action = None;
                }
                TaskState::Failed | TaskState::Cancelled => {
                    task.required_next_action = None;
                }
                _ => {}
            }
            append_activity(
                transaction,
                &TaskActivityEvent {
                    id: 0,
                    at: now,
                    task_id: Some(task.id.clone()),
                    attempt_id: task.current_attempt_id.clone(),
                    agent_id: task.responsible_agent_id.clone(),
                    kind: "task_state_changed".into(),
                    confirmed: true,
                    summary_code: format!("workplace.activity.{}", next.code()),
                    detail: note.unwrap_or("").chars().take(200).collect::<String>(),
                },
            )?;
            if next.is_terminal() {
                wake_dependent_task_waits_tx(transaction, &task.id, now)?;
            }
            Ok(())
        })?;
        Ok(task)
    }

    fn revise_task(
        &self,
        id: &str,
        expected_revision: u64,
        title: &str,
        objective: &str,
        reason: Option<&str>,
        now: i64,
    ) -> Result<DurableTaskRecord, TaskError> {
        validate_text("title", title, 200)?;
        validate_text("objective", objective, MAX_TASK_TEXT_CHARS)?;
        let (task, _) = self.mutate_task(id, expected_revision, now, |task, transaction| {
            if task.state.is_terminal() {
                return Err(TaskError::InvalidTransition {
                    from: task.state,
                    to: task.state,
                });
            }
            let previous = load_revisions(transaction, &task.id)?
                .into_iter()
                .find(|revision| revision.revision == task.current_revision)
                .ok_or_else(|| {
                    StorageError::NotFound(format!("revision {}", task.current_revision))
                })
                .map_err(TaskError::Storage)?;
            let next_revision = task.current_revision.saturating_add(1);
            let revision = TaskRevisionRecord {
                task_id: task.id.clone(),
                revision: next_revision,
                title: bounded_text(title, 200),
                objective: bounded_text(objective, MAX_TASK_TEXT_CHARS),
                scope: previous.scope,
                exclusions: previous.exclusions,
                acceptance_criteria: previous.acceptance_criteria,
                required_permissions: previous.required_permissions,
                repository_revision: previous.repository_revision,
                created_at: now,
                accepted: true,
                change_reason: reason.map(|text| bounded_text(text, 160)),
            };
            insert_revision_row(transaction, &revision)?;
            task.title = revision.title.clone();
            task.objective = revision.objective.clone();
            task.current_revision = next_revision;
            // An attempt bound to the previous revision is now obsolete and cannot contribute
            // results; the task returns to Ready when it was actively working.
            if task.current_attempt_id.is_some() {
                task.current_attempt_id = None;
                if matches!(task.state, TaskState::Running | TaskState::Waiting) {
                    task.state = TaskState::Ready;
                }
            }
            // Waits bound to the previous revision or attempt are fenced immediately; a late
            // notification can never influence the new revision.
            fence_active_waits_tx(transaction, task, "task_revision_changed", None, now)?;
            append_activity(
                transaction,
                &TaskActivityEvent {
                    id: 0,
                    at: now,
                    task_id: Some(task.id.clone()),
                    attempt_id: None,
                    agent_id: task.responsible_agent_id.clone(),
                    kind: "task_revised".into(),
                    confirmed: true,
                    summary_code: "workplace.activity.task_revised".into(),
                    detail: format!("revision={next_revision}"),
                },
            )?;
            Ok(())
        })?;
        Ok(task)
    }

    fn start_attempt(
        &self,
        attempt: &AttemptRecord,
    ) -> Result<(DurableTaskRecord, AttemptRecord), TaskError> {
        if !attempt.verify_digest() {
            return Err(TaskError::InvalidInput(
                "attempt record digest is invalid".into(),
            ));
        }
        validate_attempt(attempt)?;
        if attempt.state != AttemptState::Started {
            return Err(TaskError::InvalidInput(
                "a new attempt must start in the Started state".into(),
            ));
        }
        self.database
            .write(|transaction| {
                let Some(mut task) = fetch_task(transaction, &attempt.task_id)? else {
                    return Err(StorageError::NotFound(attempt.task_id.clone()));
                };
                if task.current_revision != attempt.task_revision {
                    return Err(StorageError::InvalidRecord(
                        "attempt_revision_mismatch".into(),
                    ));
                }
                if task.state.is_terminal() {
                    return Err(StorageError::Constraint(
                        "terminal task cannot start an attempt".into(),
                    ));
                }
                if !task.state.can_transition_to(TaskState::Running) {
                    return Err(StorageError::Constraint(format!(
                        "task state {} cannot start an attempt",
                        task.state.code()
                    )));
                }
                let exists: Option<i64> = transaction
                    .query_row(
                        "SELECT 1 FROM durable_task_attempts WHERE id = ?1",
                        [&attempt.id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if exists.is_some() {
                    return Err(StorageError::Constraint(
                        "attempt identity already exists".into(),
                    ));
                }
                transaction
                    .execute(
                        "INSERT INTO durable_task_attempts(id, task_id, task_revision, \
                            responsible_agent_id, state, started_at, completed_at, updated_at, \
                            record_revision, record_digest, record_json) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8, ?9, ?10)",
                        params![
                            attempt.id,
                            attempt.task_id,
                            attempt.task_revision as i64,
                            attempt.responsible_agent_id,
                            attempt.state.code(),
                            attempt.started_at,
                            attempt.last_activity_at,
                            attempt.record_revision as i64,
                            attempt.record_digest,
                            serde_json::to_string(attempt)
                                .map_err(|e| StorageError::InvalidRecord(e.to_string()))?,
                        ],
                    )
                    .map_err(map_sql_error)?;
                let previous_attempt = task.current_attempt_id.clone();
                task.state = TaskState::Running;
                task.current_attempt_id = Some(attempt.id.clone());
                task.waiting_reason_code = None;
                task.updated_at = attempt.started_at;
                task.record_revision = task.record_revision.saturating_add(1);
                task.seal();
                update_task_row(transaction, &task)?;
                if let Some(previous) = &previous_attempt
                    && previous != &attempt.id
                {
                    fence_active_waits_tx(
                        transaction,
                        &task,
                        "attempt_superseded",
                        Some(previous),
                        attempt.started_at,
                    )?;
                }
                append_activity(
                    transaction,
                    &TaskActivityEvent {
                        id: 0,
                        at: attempt.started_at,
                        task_id: Some(task.id.clone()),
                        attempt_id: Some(attempt.id.clone()),
                        agent_id: Some(attempt.responsible_agent_id.clone()),
                        kind: "attempt_started".into(),
                        confirmed: true,
                        summary_code: "workplace.activity.attempt_started".into(),
                        detail: format!(
                            "revision={}; previous_attempt={}",
                            attempt.task_revision,
                            previous_attempt.unwrap_or_default()
                        ),
                    },
                )?;
                Ok((task, attempt.clone()))
            })
            .map_err(|error: StorageError| match error {
                StorageError::InvalidRecord(message) if message == "attempt_revision_mismatch" => {
                    TaskError::ObsoleteRevision {
                        attempt_revision: attempt.task_revision,
                        task_revision: 0,
                    }
                }
                StorageError::NotFound(id) => TaskError::NotFound(id),
                other => TaskError::Storage(other),
            })
    }

    fn finish_attempt(
        &self,
        attempt_id: &str,
        state: AttemptState,
        termination_reason: Option<&str>,
        now: i64,
    ) -> Result<AttemptRecord, TaskError> {
        if !state.is_terminal() {
            return Err(TaskError::InvalidInput(
                "an attempt can only finish in a terminal attempt state".into(),
            ));
        }
        self.database
            .write(|transaction| {
                let Some(mut attempt) = fetch_attempt(transaction, attempt_id)? else {
                    return Err(StorageError::NotFound(attempt_id.to_string()));
                };
                if attempt.state.is_terminal() {
                    return Err(StorageError::Constraint(
                        "attempt history is immutable once terminal".into(),
                    ));
                }
                attempt.state = state;
                attempt.completed_at = Some(now);
                attempt.last_activity_at = now;
                attempt.termination_reason = termination_reason.map(|text| bounded_text(text, 160));
                if state == AttemptState::Interrupted {
                    attempt.recovery_state = TaskRecoveryState::ReconcileRequired;
                } else if state == AttemptState::Unknown {
                    attempt.recovery_state = TaskRecoveryState::Uncertain;
                }
                attempt.record_revision = attempt.record_revision.saturating_add(1);
                attempt.seal();
                save_attempt(transaction, &attempt)?;
                if let Some(mut task) = fetch_task(transaction, &attempt.task_id)? {
                    if task.current_attempt_id.as_deref() == Some(attempt_id) {
                        task.current_attempt_id = None;
                        match state {
                            AttemptState::Interrupted => {
                                if task.state == TaskState::Running {
                                    task.state = TaskState::Interrupted;
                                }
                                task.recovery_state = TaskRecoveryState::ReconcileRequired;
                            }
                            AttemptState::Unknown => {
                                if task.state == TaskState::Running {
                                    task.state = TaskState::Unknown;
                                }
                                task.recovery_state = TaskRecoveryState::Uncertain;
                            }
                            AttemptState::Completed
                            | AttemptState::Failed
                            | AttemptState::Cancelled => {
                                // Finishing an attempt is not task completion: the task becomes
                                // Ready for an explicit next decision or a new attempt.
                                if task.state == TaskState::Running {
                                    task.state = TaskState::Ready;
                                }
                                task.recovery_state = TaskRecoveryState::NotRequired;
                            }
                            _ => {}
                        }
                        task.updated_at = now;
                        task.record_revision = task.record_revision.saturating_add(1);
                        task.seal();
                        update_task_row(transaction, &task)?;
                    }
                    append_activity(
                        transaction,
                        &TaskActivityEvent {
                            id: 0,
                            at: now,
                            task_id: Some(attempt.task_id.clone()),
                            attempt_id: Some(attempt.id.clone()),
                            agent_id: Some(attempt.responsible_agent_id.clone()),
                            kind: "attempt_finished".into(),
                            confirmed: true,
                            summary_code: format!("workplace.attempt.state.{}", state.code()),
                            detail: attempt.termination_reason.clone().unwrap_or_default(),
                        },
                    )?;
                    if let Some(task_now) = fetch_task(transaction, &attempt.task_id)? {
                        fence_active_waits_tx(
                            transaction,
                            &task_now,
                            "attempt_finished",
                            Some(&attempt.id),
                            now,
                        )?;
                    }
                }
                Ok(attempt)
            })
            .map_err(TaskError::Storage)
    }

    fn record_checkpoint(
        &self,
        task_id: &str,
        attempt_id: &str,
        checkpoint: &CheckpointReference,
        now: i64,
    ) -> Result<DurableTaskRecord, TaskError> {
        validate_checkpoint(checkpoint)?;
        self.database
            .write(|transaction| {
                let Some(mut task) = fetch_task(transaction, task_id)? else {
                    return Err(StorageError::NotFound(task_id.to_string()));
                };
                let Some(mut attempt) = fetch_attempt(transaction, attempt_id)? else {
                    return Err(StorageError::NotFound(attempt_id.to_string()));
                };
                if attempt.task_id != task.id {
                    return Err(StorageError::Constraint(
                        "checkpoint attempt does not belong to task".into(),
                    ));
                }
                if attempt.task_revision != task.current_revision {
                    return Err(StorageError::InvalidRecord(
                        "obsolete_attempt_checkpoint".into(),
                    ));
                }
                attempt.checkpoint = Some(checkpoint.clone());
                attempt.last_activity_at = now;
                attempt.record_revision = attempt.record_revision.saturating_add(1);
                attempt.seal();
                save_attempt(transaction, &attempt)?;
                task.latest_checkpoint = Some(checkpoint.clone());
                task.updated_at = now;
                task.record_revision = task.record_revision.saturating_add(1);
                task.seal();
                update_task_row(transaction, &task)?;
                append_activity(
                    transaction,
                    &TaskActivityEvent {
                        id: 0,
                        at: now,
                        task_id: Some(task.id.clone()),
                        attempt_id: Some(attempt.id.clone()),
                        agent_id: Some(attempt.responsible_agent_id.clone()),
                        kind: "checkpoint_recorded".into(),
                        confirmed: true,
                        summary_code: "workplace.activity.checkpoint_recorded".into(),
                        detail: bounded_text(&checkpoint.summary, 200),
                    },
                )?;
                Ok(task)
            })
            .map_err(|error: StorageError| match error {
                StorageError::InvalidRecord(message)
                    if message == "obsolete_attempt_checkpoint" =>
                {
                    TaskError::ObsoleteAttempt(attempt_id.to_string())
                }
                StorageError::NotFound(id) => TaskError::NotFound(id),
                other => TaskError::Storage(other),
            })
    }

    fn record_result(
        &self,
        result: &ResultReference,
        now: i64,
    ) -> Result<DurableTaskRecord, TaskError> {
        validate_result(result)?;
        self.database
            .write(|transaction| {
                let Some(attempt) = fetch_attempt(transaction, &result.attempt_id)? else {
                    return Err(StorageError::NotFound(result.attempt_id.clone()));
                };
                let Some(mut task) = fetch_task(transaction, &attempt.task_id)? else {
                    return Err(StorageError::NotFound(attempt.task_id.clone()));
                };
                if attempt.task_revision != task.current_revision
                    || result.task_revision != task.current_revision
                {
                    return Err(StorageError::InvalidRecord(format!(
                        "obsolete_result:{}:{}",
                        attempt.task_revision, task.current_revision
                    )));
                }
                let duplicate: Option<i64> = transaction
                    .query_row(
                        "SELECT 1 FROM durable_task_results WHERE id = ?1",
                        [&result.id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if duplicate.is_some() {
                    return Err(StorageError::Constraint(
                        "result identity already exists".into(),
                    ));
                }
                save_result(transaction, &task.id, result)?;
                if let Some(mut attempt_mut) = fetch_attempt(transaction, &result.attempt_id)? {
                    attempt_mut.result = Some(result.clone());
                    attempt_mut.evidence_refs = result.evidence_refs.clone();
                    attempt_mut.last_activity_at = now;
                    attempt_mut.record_revision = attempt_mut.record_revision.saturating_add(1);
                    attempt_mut.seal();
                    save_attempt(transaction, &attempt_mut)?;
                }
                if result.verified {
                    task.latest_result = Some(result.clone());
                }
                task.updated_at = now;
                task.record_revision = task.record_revision.saturating_add(1);
                task.seal();
                update_task_row(transaction, &task)?;
                append_activity(
                    transaction,
                    &TaskActivityEvent {
                        id: 0,
                        at: now,
                        task_id: Some(task.id.clone()),
                        attempt_id: Some(result.attempt_id.clone()),
                        agent_id: Some(attempt.responsible_agent_id.clone()),
                        kind: "result_recorded".into(),
                        confirmed: true,
                        summary_code: if result.verified {
                            "workplace.activity.result_verified".into()
                        } else {
                            "workplace.activity.result_unverified".into()
                        },
                        detail: bounded_text(&result.summary, 200),
                    },
                )?;
                Ok(task)
            })
            .map_err(|error: StorageError| {
                if let StorageError::InvalidRecord(message) = &error
                    && let Some(rest) = message.strip_prefix("obsolete_result:")
                    && let Some((attempt_revision, task_revision)) = rest.split_once(':')
                {
                    return TaskError::ObsoleteRevision {
                        attempt_revision: attempt_revision.parse().unwrap_or(0),
                        task_revision: task_revision.parse().unwrap_or(0),
                    };
                }
                match error {
                    StorageError::Constraint(_) => TaskError::Duplicate(result.id.clone()),
                    StorageError::NotFound(id) => TaskError::NotFound(id),
                    other => TaskError::Storage(other),
                }
            })
    }

    fn complete_task(
        &self,
        id: &str,
        expected_revision: u64,
        now: i64,
        note: Option<&str>,
    ) -> Result<DurableTaskRecord, TaskError> {
        self.transition_task(id, expected_revision, TaskState::Completed, now, note)
    }

    fn register_child(
        &self,
        parent_id: &str,
        child: &DurableTaskRecord,
        revision: &TaskRevisionRecord,
        relation: &str,
        now: i64,
    ) -> Result<DurableTaskRecord, TaskError> {
        if !child.verify_digest() {
            return Err(TaskError::InvalidInput(
                "child record digest is invalid".into(),
            ));
        }
        validate_task_record(child)?;
        if revision.task_id != child.id || revision.revision != 1 {
            return Err(TaskError::InvalidInput(
                "child initial revision must belong to the child task".into(),
            ));
        }
        validate_revision(revision)?;
        if child.id == parent_id {
            return Err(TaskError::CircularRelationship);
        }
        if child.parent_task_id.is_some() {
            return Err(TaskError::InvalidInput(
                "child task already has a parent".into(),
            ));
        }
        self.database
            .write(|transaction| {
                let Some(mut parent) = fetch_task(transaction, parent_id)? else {
                    return Err(StorageError::NotFound(parent_id.to_string()));
                };
                // Walk up from the proposed parent; encountering the child closes a cycle.
                let mut cursor = Some(parent.id.clone());
                let mut hops = 0usize;
                while let Some(current) = cursor {
                    if current == child.id {
                        return Err(StorageError::Constraint("circular_relationship".into()));
                    }
                    hops += 1;
                    if hops > 64 {
                        return Err(StorageError::Constraint(
                            "relationship_depth_exceeded".into(),
                        ));
                    }
                    cursor =
                        fetch_task(transaction, &current)?.and_then(|task| task.parent_task_id);
                }
                let exists: Option<i64> = transaction
                    .query_row(
                        "SELECT 1 FROM durable_tasks WHERE id = ?1",
                        [&child.id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if exists.is_some() {
                    return Err(StorageError::Constraint(
                        "child task identity already exists".into(),
                    ));
                }
                let mut child = child.clone();
                child.parent_task_id = Some(parent_id.to_string());
                child.updated_at = now;
                child.record_revision = child.record_revision.saturating_add(1);
                child.seal();
                insert_task_row(transaction, &child)?;
                insert_revision_row(transaction, revision)?;
                transaction
                    .execute(
                        "INSERT INTO durable_task_relationships(parent_task_id, child_task_id, \
                            relation, created_at) VALUES (?1, ?2, ?3, ?4)",
                        params![parent_id, child.id, relation, now],
                    )
                    .map_err(map_sql_error)?;
                append_activity(
                    transaction,
                    &TaskActivityEvent {
                        id: 0,
                        at: now,
                        task_id: Some(parent_id.to_string()),
                        attempt_id: None,
                        agent_id: child.responsible_agent_id.clone(),
                        kind: "child_task_added".into(),
                        confirmed: true,
                        summary_code: "workplace.activity.child_task_added".into(),
                        detail: bounded_text(&format!("{} {}", child.id, child.title), 200),
                    },
                )?;
                parent.updated_at = now;
                parent.record_revision = parent.record_revision.saturating_add(1);
                parent.seal();
                update_task_row(transaction, &parent)?;
                Ok(parent)
            })
            .map_err(|error: StorageError| match error {
                StorageError::Constraint(message) if message == "circular_relationship" => {
                    TaskError::CircularRelationship
                }
                StorageError::Constraint(message)
                    if message.contains("already exists") || message.contains("already has") =>
                {
                    TaskError::Duplicate(child.id.clone())
                }
                StorageError::NotFound(id) => TaskError::NotFound(id),
                other => TaskError::Storage(other),
            })
    }

    fn list_children(&self, parent_id: &str) -> Result<Vec<DurableTaskRecord>, StorageError> {
        self.database.read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT t.record_json FROM durable_task_relationships r \
                     JOIN durable_tasks t ON t.id = r.child_task_id \
                     WHERE r.parent_task_id = ?1 ORDER BY r.created_at ASC, r.child_task_id ASC",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([parent_id], |row| row.get::<_, String>(0))
                .map_err(map_sql_error)?;
            let mut children = Vec::new();
            for row in rows {
                children.push(parse_task(&row.map_err(map_sql_error)?)?);
            }
            Ok(children)
        })
    }

    fn list_attempts(&self, task_id: &str) -> Result<Vec<AttemptRecord>, StorageError> {
        self.database.read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT id FROM durable_task_attempts WHERE task_id = ?1 \
                     ORDER BY started_at ASC, id ASC",
                )
                .map_err(map_sql_error)?;
            let ids = statement
                .query_map([task_id], |row| row.get::<_, String>(0))
                .map_err(map_sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_error)?;
            let mut attempts = Vec::new();
            for id in ids {
                if let Some(attempt) = fetch_attempt(connection, &id)? {
                    attempts.push(attempt);
                }
            }
            Ok(attempts)
        })
    }

    fn list_revisions(&self, task_id: &str) -> Result<Vec<TaskRevisionRecord>, StorageError> {
        self.database
            .read(|connection| load_revisions(connection, task_id))
    }

    fn link_proposal(
        &self,
        task_id: &str,
        proposal_id: &str,
        relation: &str,
        now: i64,
    ) -> Result<(), TaskError> {
        validate_identity(proposal_id)?;
        self.database
            .write(|transaction| {
                let task: Option<String> = transaction
                    .query_row(
                        "SELECT id FROM durable_tasks WHERE id = ?1",
                        [task_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if task.is_none() {
                    return Err(StorageError::NotFound(task_id.to_string()));
                }
                transaction
                    .execute(
                        "INSERT OR IGNORE INTO durable_task_proposals(task_id, proposal_id, \
                            relation, created_at) VALUES (?1, ?2, ?3, ?4)",
                        params![task_id, proposal_id, relation, now],
                    )
                    .map_err(map_sql_error)?;
                if let Some(mut task) = fetch_task(transaction, task_id)? {
                    if !task.related_proposal_ids.iter().any(|id| id == proposal_id) {
                        task.related_proposal_ids.push(proposal_id.to_string());
                        if task.related_proposal_ids.len() > 32 {
                            let excess = task.related_proposal_ids.len() - 32;
                            task.related_proposal_ids.drain(0..excess);
                        }
                    }
                    task.updated_at = now;
                    task.record_revision = task.record_revision.saturating_add(1);
                    task.seal();
                    update_task_row(transaction, &task)?;
                }
                append_activity(
                    transaction,
                    &TaskActivityEvent {
                        id: 0,
                        at: now,
                        task_id: Some(task_id.to_string()),
                        attempt_id: None,
                        agent_id: None,
                        kind: "proposal_linked".into(),
                        confirmed: true,
                        summary_code: "workplace.activity.proposal_linked".into(),
                        detail: bounded_text(proposal_id, 200),
                    },
                )?;
                Ok(())
            })
            .map_err(|error: StorageError| match error {
                StorageError::NotFound(id) => TaskError::NotFound(id),
                other => TaskError::Storage(other),
            })
    }

    fn list_proposal_links(&self, task_id: &str) -> Result<Vec<(String, String)>, StorageError> {
        self.database.read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT proposal_id, relation FROM durable_task_proposals \
                     WHERE task_id = ?1 ORDER BY created_at ASC, proposal_id ASC",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([task_id], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)
        })
    }

    fn record_evidence(&self, evidence: &EvidenceReference) -> Result<(), TaskError> {
        validate_evidence(evidence)?;
        self.database
            .write(|transaction| {
                let task: Option<String> = transaction
                    .query_row(
                        "SELECT id FROM durable_tasks WHERE id = ?1",
                        [&evidence.task_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if task.is_none() {
                    return Err(StorageError::NotFound(evidence.task_id.clone()));
                }
                transaction
                    .execute(
                        "INSERT OR IGNORE INTO durable_task_evidence(id, task_id, attempt_id, kind, \
                            created_at, record_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            evidence.id,
                            evidence.task_id,
                            evidence.attempt_id,
                            evidence.kind,
                            evidence.created_at,
                            serde_json::to_string(evidence)
                                .map_err(|e| StorageError::InvalidRecord(e.to_string()))?,
                        ],
                    )
                    .map_err(map_sql_error)?;
                append_activity(
                    transaction,
                    &TaskActivityEvent {
                        id: 0,
                        at: evidence.created_at,
                        task_id: Some(evidence.task_id.clone()),
                        attempt_id: evidence.attempt_id.clone(),
                        agent_id: None,
                        kind: "evidence_recorded".into(),
                        confirmed: true,
                        summary_code: "workplace.activity.evidence_recorded".into(),
                        detail: bounded_text(&evidence.label, 200),
                    },
                )?;
                Ok(())
            })
            .map_err(|error: StorageError| match error {
                StorageError::NotFound(id) => TaskError::NotFound(id),
                other => TaskError::Storage(other),
            })
    }

    fn load_evidence(&self, id: &str) -> Result<Option<EvidenceReference>, StorageError> {
        self.database.read(|connection| {
            connection
                .query_row(
                    "SELECT record_json FROM durable_task_evidence WHERE id = ?1",
                    [id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(map_sql_error)?
                .map(|json| {
                    serde_json::from_str::<EvidenceReference>(&json).map_err(|_| {
                        StorageError::InvalidRecord("evidence payload is invalid".into())
                    })
                })
                .transpose()
        })
    }

    fn list_evidence(
        &self,
        task_id: &str,
        limit: usize,
    ) -> Result<Vec<EvidenceReference>, StorageError> {
        let limit = limit.clamp(1, MAX_PAGE_LIMIT);
        self.database.read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM durable_task_evidence WHERE task_id = ?1 \
                     ORDER BY created_at DESC, id DESC LIMIT ?2",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map(params![task_id, limit as i64], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(map_sql_error)?;
            let mut evidence = Vec::new();
            for row in rows {
                let json = row.map_err(map_sql_error)?;
                if let Ok(item) = serde_json::from_str::<EvidenceReference>(&json) {
                    evidence.push(item);
                }
            }
            Ok(evidence)
        })
    }

    fn count_evidence(&self, task_id: &str) -> Result<usize, StorageError> {
        SqliteTaskStore::count_evidence(self, task_id)
    }

    fn append_activity(&self, event: &TaskActivityEvent) -> Result<i64, TaskError> {
        validate_text("detail", &event.detail, 240)?;
        self.database
            .write(|transaction| append_activity(transaction, event))
            .map_err(TaskError::Storage)
    }

    fn list_activity(&self, filter: &ActivityFilter) -> Result<ActivityPage, StorageError> {
        let limit = if filter.limit == 0 {
            DEFAULT_ACTIVITY_LIMIT
        } else {
            filter.limit.min(MAX_ACTIVITY_PAGE)
        };
        let mut clauses: Vec<&'static str> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();
        if let Some(task) = &filter.task_id {
            clauses.push("task_id = ?");
            values.push(SqlValue::Text(task.clone()));
        }
        if let Some(agent) = &filter.agent_id {
            clauses.push("agent_id = ?");
            values.push(SqlValue::Text(agent.clone()));
        }
        if let Some(kind) = &filter.kind {
            clauses.push("kind = ?");
            values.push(SqlValue::Text(kind.clone()));
        }
        if let Some(before) = filter.before_id {
            clauses.push("id < ?");
            values.push(SqlValue::Integer(before));
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT id, at, task_id, attempt_id, agent_id, kind, confirmed, summary_code, detail \
             FROM durable_task_activity {where_sql} ORDER BY id DESC LIMIT ?"
        );
        values.push(SqlValue::Integer((limit as i64) + 1));
        self.database.read(|connection| {
            let mut statement = connection.prepare(&sql).map_err(map_sql_error)?;
            let rows = statement
                .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                    let confirmed: i64 = row.get(6)?;
                    Ok(TaskActivityEvent {
                        id: row.get(0)?,
                        at: row.get(1)?,
                        task_id: row.get(2)?,
                        attempt_id: row.get(3)?,
                        agent_id: row.get(4)?,
                        kind: row.get(5)?,
                        confirmed: confirmed != 0,
                        summary_code: row.get(7)?,
                        detail: row.get(8)?,
                    })
                })
                .map_err(map_sql_error)?;
            let mut events = Vec::new();
            for row in rows {
                events.push(row.map_err(map_sql_error)?);
            }
            let has_more = events.len() > limit;
            if has_more {
                events.truncate(limit);
            }
            let next_before_id = if has_more {
                events.last().map(|event| event.id)
            } else {
                None
            };
            Ok(ActivityPage {
                events,
                next_before_id,
                has_more,
            })
        })
    }

    fn load_wait(&self, id: &str) -> Result<Option<WaitingConditionRecord>, StorageError> {
        SqliteTaskStore::load_wait(self, id)
    }

    fn list_waits(&self, task_id: &str) -> Result<Vec<WaitingConditionRecord>, StorageError> {
        SqliteTaskStore::list_waits(self, task_id)
    }

    fn active_waits(&self, limit: usize) -> Result<Vec<WaitingConditionRecord>, StorageError> {
        SqliteTaskStore::active_waits(self, limit)
    }

    fn recent_waits(&self, limit: usize) -> Result<Vec<WaitingConditionRecord>, StorageError> {
        SqliteTaskStore::recent_waits(self, limit)
    }

    fn continuation(
        &self,
        task_id: &str,
    ) -> Result<Option<crate::task_continuation::ContinuationPackage>, TaskError> {
        SqliteTaskStore::continuation(self, task_id)
    }

    fn list_continuation_events(
        &self,
        query: &ContinuationEventQuery,
    ) -> Result<Vec<ContinuationEventRecord>, StorageError> {
        SqliteTaskStore::list_continuation_events(self, query)
    }

    fn load_continuation_event(
        &self,
        id: &str,
    ) -> Result<Option<ContinuationEventRecord>, StorageError> {
        SqliteTaskStore::load_continuation_event(self, id)
    }

    fn acknowledge_continuation_event(
        &self,
        id: &str,
        acknowledged_by: &str,
        now: i64,
    ) -> Result<crate::task_events::ContinuationEventRecord, TaskError> {
        SqliteTaskStore::acknowledge_continuation_event(self, id, acknowledged_by, now)
    }

    fn continuation_decisions_for_event(
        &self,
        event_id: &str,
        limit: usize,
    ) -> Result<Vec<crate::task_continuation_flow::ContinuationDecisionRecord>, StorageError> {
        SqliteTaskStore::continuation_decisions_for_event(self, event_id, limit)
    }

    fn delete_task(&self, id: &str) -> Result<(), TaskError> {
        self.database
            .write(|transaction| {
                let Some(task) = fetch_task(transaction, id)? else {
                    return Err(StorageError::NotFound(id.to_string()));
                };
                if !task.state.is_terminal() {
                    return Err(StorageError::Constraint(
                        "delete_blocked_not_terminal".into(),
                    ));
                }
                let children: i64 = transaction
                    .query_row(
                        "SELECT count(*) FROM durable_task_relationships WHERE parent_task_id = ?1",
                        [id],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)?;
                if children > 0 {
                    return Err(StorageError::Constraint(
                        "delete_blocked_has_children".into(),
                    ));
                }
                let links: i64 = transaction
                    .query_row(
                        "SELECT count(*) FROM durable_task_proposals WHERE task_id = ?1",
                        [id],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)?;
                if links > 0 {
                    return Err(StorageError::Constraint(
                        "delete_blocked_has_proposals".into(),
                    ));
                }
                let parent_link: i64 = transaction
                    .query_row(
                        "SELECT count(*) FROM durable_task_relationships WHERE child_task_id = ?1",
                        [id],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)?;
                if parent_link > 0 {
                    return Err(StorageError::Constraint("delete_blocked_child_task".into()));
                }
                // Leaf terminal task only: dependent rows belonging only to this task are
                // removed together with it inside one transaction; relationships to a parent or
                // children were already refused above so no orphan is created.
                for statement in [
                    "DELETE FROM durable_wait_notifications WHERE waiting_id IN \
                     (SELECT id FROM durable_waiting_conditions WHERE task_id = ?1)",
                    "DELETE FROM durable_waiting_conditions WHERE task_id = ?1",
                    "DELETE FROM durable_task_results WHERE task_id = ?1",
                    "DELETE FROM durable_task_evidence WHERE task_id = ?1",
                    "DELETE FROM durable_task_attempts WHERE task_id = ?1",
                    "DELETE FROM durable_task_revisions WHERE task_id = ?1",
                    "DELETE FROM durable_task_activity WHERE task_id = ?1",
                ] {
                    transaction
                        .execute(statement, [id])
                        .map_err(map_sql_error)?;
                }
                transaction
                    .execute("DELETE FROM durable_tasks WHERE id = ?1", [id])
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .map_err(|error: StorageError| match error {
                StorageError::Constraint(message) if message.starts_with("delete_blocked_") => {
                    TaskError::DeleteBlocked(message.trim_start_matches("delete_blocked_").into())
                }
                StorageError::NotFound(id) => TaskError::NotFound(id),
                other => TaskError::Storage(other),
            })
    }

    fn statistics(&self) -> Result<TaskStatistics, StorageError> {
        self.database.read(|connection| {
            let mut stats = TaskStatistics::default();
            let mut statement = connection
                .prepare("SELECT state, recovery_state FROM durable_tasks")
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(map_sql_error)?;
            for row in rows {
                let (state, recovery) = row.map_err(map_sql_error)?;
                stats.total += 1;
                match TaskState::from_code(&state) {
                    Some(TaskState::Running) => stats.active += 1,
                    Some(TaskState::Waiting) => stats.waiting += 1,
                    Some(TaskState::AwaitingOwner) => stats.needing_owner += 1,
                    _ => {}
                }
                if matches!(recovery.as_str(), "reconcile_required" | "uncertain") {
                    stats.recovery_required += 1;
                }
            }
            Ok(stats)
        })
    }

    fn reconcile_startup(&self, now: i64) -> Result<ReconciliationReport, TaskError> {
        self.database
            .write(|transaction| {
                let mut report = ReconciliationReport::default();
                let mut statement = transaction
                    .prepare("SELECT id FROM durable_tasks")
                    .map_err(map_sql_error)?;
                let ids = statement
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(map_sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_error)?;
                for id in ids {
                    let Some(mut task) = fetch_task(transaction, &id)? else {
                        continue;
                    };
                    if task.state == TaskState::Running {
                        if let Some(attempt_id) = task.current_attempt_id.clone()
                            && let Some(mut attempt) = fetch_attempt(transaction, &attempt_id)?
                            && !attempt.state.is_terminal()
                        {
                            attempt.state = AttemptState::Interrupted;
                            attempt.completed_at = Some(now);
                            attempt.last_activity_at = now;
                            attempt.termination_reason = Some("application_restarted".into());
                            attempt.recovery_state = TaskRecoveryState::ReconcileRequired;
                            attempt.record_revision = attempt.record_revision.saturating_add(1);
                            attempt.seal();
                            save_attempt(transaction, &attempt)?;
                            report.attempts_interrupted += 1;
                        }
                        // Transient automatic observations (process, test, CI, network, VRAM)
                        // cannot be trusted across a restart: mark them observation-unavailable
                        // instead of claiming the external operation is still running. Owner
                        // approvals and other deterministic waits stay active as they are.
                        let waits = load_active_waits_for_task(transaction, &id)?;
                        for mut wait in waits {
                            if wait.kind.is_transient_observation() && wait.automatic_observation {
                                wait.state = WaitingConditionState::ObservationUnavailable;
                                wait.last_observation =
                                    Some("observation_unavailable_after_restart".into());
                                wait.last_observed_at = Some(now);
                                wait.updated_at = now;
                                wait.record_revision = wait.record_revision.saturating_add(1);
                                wait.seal();
                                save_wait(transaction, &wait)?;
                                append_activity(
                                    transaction,
                                    &TaskActivityEvent {
                                        id: 0,
                                        at: now,
                                        task_id: Some(wait.task_id.clone()),
                                        attempt_id: wait.attempt_id.clone(),
                                        agent_id: wait.attempt_agent_id.clone(),
                                        kind: "wait_observation_unavailable".into(),
                                        confirmed: true,
                                        summary_code: wait.kind.activity_key().into(),
                                        detail: "observation_unavailable_after_restart".into(),
                                    },
                                )?;
                                record_wait_event_tx(
                                    transaction,
                                    &wait,
                                    &task,
                                    ContinuationEventCategory::WaitObservationUnavailable,
                                    "observation_unavailable",
                                    "observation_unavailable_after_restart",
                                    None,
                                    &format!("restart:{}", wait.record_revision),
                                    Some("owner"),
                                    now,
                                )?;
                                report.waits_observation_unavailable += 1;
                            }
                        }
                        task.current_attempt_id = None;
                        task.state = TaskState::Interrupted;
                        task.recovery_state = TaskRecoveryState::ReconcileRequired;
                        task.updated_at = now;
                        task.record_revision = task.record_revision.saturating_add(1);
                        task.seal();
                        update_task_row(transaction, &task)?;
                        append_activity(
                            transaction,
                            &TaskActivityEvent {
                                id: 0,
                                at: now,
                                task_id: Some(task.id.clone()),
                                attempt_id: None,
                                agent_id: task.responsible_agent_id.clone(),
                                kind: "recovery_required".into(),
                                confirmed: true,
                                summary_code: "workplace.activity.task_interrupted".into(),
                                detail: "application_restarted; no automatic replay".into(),
                            },
                        )?;
                        let wait_count = report.waits_observation_unavailable;
                        record_task_event_tx(
                            transaction,
                            &task,
                            ContinuationEventCategory::TaskReconciliationRequired,
                            "interrupted",
                            "application_restarted_no_automatic_replay",
                            &format!("restart:{}:{wait_count}", task.record_revision),
                            now,
                        )?;
                        report.tasks_interrupted += 1;
                    } else if task.state == TaskState::Waiting {
                        // Waits on transient external observations cannot be trusted after a
                        // restart; deterministic/scheduled/owner waits survive as they are.
                        let waits = load_active_waits_for_task(transaction, &id)?;
                        let mut transient_hit = false;
                        for mut wait in waits {
                            if wait.kind.is_transient_observation() {
                                wait.state = WaitingConditionState::ObservationUnavailable;
                                wait.last_observation =
                                    Some("observation_unavailable_after_restart".into());
                                wait.last_observed_at = Some(now);
                                wait.updated_at = now;
                                wait.record_revision = wait.record_revision.saturating_add(1);
                                wait.seal();
                                save_wait(transaction, &wait)?;
                                append_activity(
                                    transaction,
                                    &TaskActivityEvent {
                                        id: 0,
                                        at: now,
                                        task_id: Some(wait.task_id.clone()),
                                        attempt_id: wait.attempt_id.clone(),
                                        agent_id: wait.attempt_agent_id.clone(),
                                        kind: "wait_observation_unavailable".into(),
                                        confirmed: true,
                                        summary_code: wait.kind.activity_key().into(),
                                        detail: "observation_unavailable_after_restart".into(),
                                    },
                                )?;
                                record_wait_event_tx(
                                    transaction,
                                    &wait,
                                    &task,
                                    ContinuationEventCategory::WaitObservationUnavailable,
                                    "observation_unavailable",
                                    "observation_unavailable_after_restart",
                                    None,
                                    &format!("restart:{}", wait.record_revision),
                                    Some("owner"),
                                    now,
                                )?;
                                report.waits_observation_unavailable += 1;
                                transient_hit = true;
                            }
                        }
                        if transient_hit {
                            task.state = TaskState::Interrupted;
                            task.recovery_state = TaskRecoveryState::ReconcileRequired;
                            task.waiting_reason_code = Some("wait_observation_unavailable".into());
                            task.updated_at = now;
                            task.record_revision = task.record_revision.saturating_add(1);
                            task.seal();
                            update_task_row(transaction, &task)?;
                            report.tasks_marked_interrupted_for_waits += 1;
                        }
                    }
                }
                Ok(report)
            })
            .map_err(TaskError::Storage)
    }
}

// ---------------------------------------------------------------------------
// Waiting condition types (milestone 2E.2 section 8)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitKind {
    Compilation,
    Tests,
    CiWorkflow,
    FileAvailability,
    NetworkAvailability,
    ProviderAvailability,
    MemoryOrVram,
    OwnerApproval,
    TaskCompletion,
    ExternalProcess,
    ScheduledTime,
    ManualIntervention,
}

impl WaitKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Compilation => "compilation",
            Self::Tests => "tests",
            Self::CiWorkflow => "ci_workflow",
            Self::FileAvailability => "file_availability",
            Self::NetworkAvailability => "network_availability",
            Self::ProviderAvailability => "provider_availability",
            Self::MemoryOrVram => "memory_or_vram",
            Self::OwnerApproval => "owner_approval",
            Self::TaskCompletion => "task_completion",
            Self::ExternalProcess => "external_process",
            Self::ScheduledTime => "scheduled_time",
            Self::ManualIntervention => "manual_intervention",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        [
            Self::Compilation,
            Self::Tests,
            Self::CiWorkflow,
            Self::FileAvailability,
            Self::NetworkAvailability,
            Self::ProviderAvailability,
            Self::MemoryOrVram,
            Self::OwnerApproval,
            Self::TaskCompletion,
            Self::ExternalProcess,
            Self::ScheduledTime,
            Self::ManualIntervention,
        ]
        .into_iter()
        .find(|kind| kind.code() == code)
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Compilation => "workplace.wait.kind.compilation",
            Self::Tests => "workplace.wait.kind.tests",
            Self::CiWorkflow => "workplace.wait.kind.ci_workflow",
            Self::FileAvailability => "workplace.wait.kind.file_availability",
            Self::NetworkAvailability => "workplace.wait.kind.network_availability",
            Self::ProviderAvailability => "workplace.wait.kind.provider_availability",
            Self::MemoryOrVram => "workplace.wait.kind.memory_or_vram",
            Self::OwnerApproval => "workplace.wait.kind.owner_approval",
            Self::TaskCompletion => "workplace.wait.kind.task_completion",
            Self::ExternalProcess => "workplace.wait.kind.external_process",
            Self::ScheduledTime => "workplace.wait.kind.scheduled_time",
            Self::ManualIntervention => "workplace.wait.kind.manual_intervention",
        }
    }

    pub fn activity_key(self) -> &'static str {
        match self {
            Self::OwnerApproval => "workplace.activity.wait_owner_decision",
            Self::Compilation | Self::Tests | Self::ExternalProcess => {
                "workplace.activity.wait_background_operation"
            }
            Self::CiWorkflow => "workplace.activity.wait_ci",
            _ => "workplace.activity.waiting",
        }
    }

    /// Kinds whose observation depends on live in-process state that is lost on restart.
    pub fn is_transient_observation(self) -> bool {
        matches!(
            self,
            Self::Compilation
                | Self::Tests
                | Self::CiWorkflow
                | Self::ExternalProcess
                | Self::NetworkAvailability
                | Self::ProviderAvailability
                | Self::MemoryOrVram
        )
    }
}

/// Event source describing how a wait can be observed without model inference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WaitEventSource {
    Process {
        pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started: Option<String>,
        label: String,
    },
    WorkflowRun {
        provider: String,
        run_id: String,
    },
    FilePath {
        reference: String,
    },
    OwnerDecision {
        decision_id: String,
    },
    Task {
        task_id: String,
    },
    Time {
        at: i64,
    },
    Provider {
        connection_id: String,
    },
    Resource {
        note: String,
    },
    Manual {
        instruction: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WakePolicy {
    OnEvent,
    Scheduled { interval_seconds: u32 },
    Manual,
}

impl WakePolicy {
    pub fn code(&self) -> &'static str {
        match self {
            Self::OnEvent => "on_event",
            Self::Scheduled { .. } => "scheduled",
            Self::Manual => "manual",
        }
    }
}

/// Independently selectable cancellation semantics. Cancelling inference, observation, the
/// owning task and an external operation are distinct actions and never automatic equivalents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitCancellation {
    pub can_stop_inference: bool,
    pub can_stop_observation: bool,
    pub can_cancel_task: bool,
    pub can_terminate_external_operation: bool,
}

impl Default for WaitCancellation {
    fn default() -> Self {
        Self {
            can_stop_inference: false,
            can_stop_observation: true,
            can_cancel_task: true,
            can_terminate_external_operation: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingConditionState {
    Active,
    Satisfied,
    TimedOut,
    Failed,
    Cancelled,
    ObservationUnavailable,
    Superseded,
}

impl WaitingConditionState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Satisfied => "satisfied",
            Self::TimedOut => "timed_out",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::ObservationUnavailable => "observation_unavailable",
            Self::Superseded => "superseded",
        }
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Active | Self::ObservationUnavailable)
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Active => "workplace.wait.state.active",
            Self::Satisfied => "workplace.wait.state.satisfied",
            Self::TimedOut => "workplace.wait.state.timed_out",
            Self::Failed => "workplace.wait.state.failed",
            Self::Cancelled => "workplace.wait.state.cancelled",
            Self::ObservationUnavailable => "workplace.wait.state.observation_unavailable",
            Self::Superseded => "workplace.wait.state.superseded",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitingConditionRecord {
    pub id: String,
    pub schema_version: u32,
    pub task_id: String,
    /// Task revision this wait is bound to. Zero marks a legacy/unbound record that is bound to
    /// the task's current revision on first observation (2E.3 investigation 1.1).
    #[serde(default, skip_serializing_if = "u32_is_zero")]
    pub task_revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_agent_id: Option<String>,
    pub kind: WaitKind,
    /// Short human-readable description of what is awaited.
    pub awaited: String,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_observed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_observation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<i64>,
    pub event_source: WaitEventSource,
    pub wake_policy: WakePolicy,
    pub automatic_observation: bool,
    pub resumption_requires_owner: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_destination: Option<String>,
    pub cancellation: WaitCancellation,
    pub state: WaitingConditionState,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
    /// Operational scheduler slot persisted in its own column (`due_at`) so fallback scheduling
    /// can advance without rewriting unchanged observations or the sealed record.
    #[serde(skip)]
    pub next_due_at: Option<i64>,
}

fn u32_is_zero(value: &u32) -> bool {
    *value == 0
}

impl WaitingConditionRecord {
    pub fn new(
        id: &str,
        task_id: &str,
        attempt_id: Option<&str>,
        kind: WaitKind,
        awaited: &str,
        started_at: i64,
    ) -> Result<Self, TaskError> {
        validate_identity(id)?;
        validate_identity(task_id)?;
        validate_text("awaited", awaited, 200)?;
        let mut wait = Self {
            id: id.to_string(),
            schema_version: TASK_SCHEMA_VERSION,
            task_id: task_id.to_string(),
            task_revision: 0,
            attempt_id: attempt_id.map(str::to_string),
            attempt_agent_id: None,
            kind,
            awaited: bounded_text(awaited, 200),
            started_at,
            last_observed_at: None,
            last_observation: None,
            next_check_at: None,
            deadline_at: None,
            event_source: WaitEventSource::Manual {
                instruction: "manual_observation".into(),
            },
            wake_policy: WakePolicy::OnEvent,
            automatic_observation: false,
            resumption_requires_owner: false,
            result_destination: None,
            cancellation: WaitCancellation::default(),
            state: WaitingConditionState::Active,
            updated_at: started_at,
            record_revision: 1,
            record_digest: String::new(),
            next_due_at: None,
        };
        wait.seal();
        Ok(wait)
    }

    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

/// Deterministic observation supplied to `observe_wait`. Producing an observation is a local,
/// inference-free operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitObservation {
    Pending { detail: String },
    Satisfied { detail: String },
    Failed { detail: String },
    Unavailable { detail: String },
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitObservationOutcome {
    Unchanged,
    Updated,
    Satisfied,
    AlreadySatisfied,
    Superseded,
    Failed,
    TimedOut,
    ObservationUnavailable,
    AlreadyClosed,
    Reconciled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitObservationResult {
    pub outcome: WaitObservationOutcome,
    pub condition: WaitingConditionRecord,
    pub result: Option<ResultReference>,
}

/// Evaluate an OS process observation for a process/compilation/test wait using the shared
/// `rc_core::process_identity` contract: permission denial and unknown states are never treated
/// as a confirmed exit.
pub fn evaluate_process_observation(
    kind: WaitKind,
    status: &rc_core::process_identity::ProcessStatus,
) -> WaitObservation {
    use rc_core::process_identity::ProcessStatus;
    match status {
        ProcessStatus::Running => WaitObservation::Pending {
            detail: "process_running".into(),
        },
        ProcessStatus::Exited { exit_code: Some(0) } => WaitObservation::Satisfied {
            detail: match kind {
                WaitKind::Compilation => "compilation_process_exited_zero".into(),
                WaitKind::Tests => "test_process_exited_zero".into(),
                _ => "process_exited_zero".into(),
            },
        },
        ProcessStatus::Exited {
            exit_code: Some(code),
        } => WaitObservation::Failed {
            detail: format!("process_exited_code_{code}"),
        },
        ProcessStatus::Exited { exit_code: None } => WaitObservation::Unavailable {
            detail: "process_exited_without_exit_code".into(),
        },
        ProcessStatus::Replaced => WaitObservation::Unavailable {
            detail: "process_identity_replaced".into(),
        },
        ProcessStatus::AccessDenied => WaitObservation::Unavailable {
            detail: "process_observation_access_denied".into(),
        },
        ProcessStatus::Unknown => WaitObservation::Unavailable {
            detail: "process_observation_unknown".into(),
        },
    }
}

/// Evaluate a scheduled/deadline wait deterministically (2E.3 investigation 1.3).
///
/// Rules, independent of when the observation happens (delayed observation, suspension or
/// restart see the same timestamps):
///
/// * scheduled time **before** the deadline (`scheduled_at < deadline_at`) or without a
///   deadline: once `now >= scheduled_at` the scheduled event is reached → `Satisfied`, even if
///   the observation is late and the deadline has also passed in the meantime (the event
///   happened before the waiting limit expired);
/// * scheduled time **after** the deadline (`scheduled_at > deadline_at`): at `now >= deadline_at`
///   the waiting period expired before the scheduled point → `TimedOut`, even if `now` is also
///   past the scheduled time;
/// * identical scheduled time and deadline: the scheduled instant wins at the exact boundary
///   (`now >= scheduled_at` → `Satisfied`), before that it is pending;
/// * no scheduled time: `now >= deadline_at` → `TimedOut`;
/// * before either timestamp: pending. A clock moving backwards simply yields pending again for
///   an active wait; terminal outcomes already recorded are never rewritten;
/// * `TimedOut` is never completion evidence for an external operation and never creates a
///   verified result.
pub fn evaluate_time_observation(
    now: i64,
    deadline_at: Option<i64>,
    scheduled_at: Option<i64>,
) -> WaitObservation {
    if let Some(at) = scheduled_at {
        let deadline_first = deadline_at.is_some_and(|deadline| deadline < at);
        if deadline_first {
            let deadline = deadline_at.expect("checked above");
            if now >= deadline {
                return WaitObservation::TimedOut;
            }
            return WaitObservation::Pending {
                detail: "scheduled_time_not_reached".into(),
            };
        }
        if now >= at {
            return WaitObservation::Satisfied {
                detail: "scheduled_time_reached".into(),
            };
        }
        return WaitObservation::Pending {
            detail: "scheduled_time_not_reached".into(),
        };
    }
    if deadline_at.is_some_and(|deadline| now >= deadline) {
        return WaitObservation::TimedOut;
    }
    WaitObservation::Pending {
        detail: "scheduled_time_not_reached".into(),
    }
}

// ---------------------------------------------------------------------------
// Evidence content storage (bounded retrieval by reference)
// ---------------------------------------------------------------------------

/// Content-addressed evidence files kept outside the database. The database only carries the
/// metadata reference (digest, size, location), so a large log never bloats continuation
/// packages or record rows.
#[derive(Clone, Debug)]
pub struct EvidenceStore {
    root: std::path::PathBuf,
}

impl EvidenceStore {
    pub fn new(root: impl Into<std::path::PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Persist content as evidence and return its metadata reference. The same content for the
    /// same task yields the same stable identity (content-addressed dedup).
    pub fn record(
        &self,
        store: &dyn TaskStore,
        task_id: &str,
        attempt_id: Option<&str>,
        kind: &str,
        label: &str,
        summary: Option<&str>,
        content: &[u8],
        now: i64,
    ) -> Result<EvidenceReference, TaskError> {
        validate_text("label", label, 160)?;
        let digest = hash_bytes(content, Algorithm::Sha256);
        let short: String = digest.chars().take(16).collect();
        let id = format!("evidence:{}:~{}", task_id, short);
        let file_name = format!(
            "{}.bin",
            id.chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect::<String>()
        );
        std::fs::create_dir_all(&self.root)
            .map_err(|error| TaskError::Storage(StorageError::Unavailable(error.to_string())))?;
        let path = self.root.join(&file_name);
        if !path.is_file() {
            let temp = self
                .root
                .join(format!("{file_name}.tmp-{}", std::process::id()));
            std::fs::write(&temp, content).map_err(|error| {
                TaskError::Storage(StorageError::Unavailable(error.to_string()))
            })?;
            std::fs::rename(&temp, &path).map_err(|error| {
                let _ = std::fs::remove_file(&temp);
                TaskError::Storage(StorageError::Unavailable(error.to_string()))
            })?;
        }
        let reference = EvidenceReference {
            id,
            task_id: task_id.to_string(),
            attempt_id: attempt_id.map(str::to_string),
            kind: bounded_text(kind, 48),
            label: bounded_text(label, 160),
            location_ref: Some(file_name),
            digest: Some(digest),
            size_bytes: Some(content.len() as u64),
            summary: summary.map(|text| bounded_text(text, 200)),
            created_at: now,
        };
        store.record_evidence(&reference)?;
        Ok(reference)
    }

    /// Retrieve evidence content through its reference with an explicit byte bound and digest
    /// verification. Refuses oversized content rather than loading it into the UI.
    pub fn read_bounded(
        &self,
        reference: &EvidenceReference,
        max_bytes: usize,
    ) -> Result<Vec<u8>, TaskError> {
        let Some(size) = reference.size_bytes else {
            return Err(TaskError::InvalidInput(
                "evidence reference carries no size".into(),
            ));
        };
        if size as usize > max_bytes {
            return Err(TaskError::EvidenceLimitExceeded { limit: max_bytes });
        }
        let Some(location) = &reference.location_ref else {
            return Err(TaskError::InvalidInput(
                "evidence has no stored location reference".into(),
            ));
        };
        let path = self.root.join(location);
        let bytes = std::fs::read(&path)
            .map_err(|error| TaskError::Storage(StorageError::Unavailable(error.to_string())))?;
        if bytes.len() as u64 != size {
            return Err(TaskError::EvidenceIntegrity("size_mismatch".into()));
        }
        if let Some(digest) = &reference.digest
            && hash_bytes(&bytes, Algorithm::Sha256) != *digest
        {
            return Err(TaskError::EvidenceIntegrity("digest_mismatch".into()));
        }
        Ok(bytes)
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn validate_identity(id: &str) -> Result<(), TaskError> {
    if id.is_empty()
        || id.chars().count() > 240
        || id.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(TaskError::InvalidInput(
            "identity is empty or contains invalid characters".into(),
        ));
    }
    Ok(())
}

fn validate_text(field: &str, value: &str, limit: usize) -> Result<(), TaskError> {
    if value.chars().count() > limit {
        return Err(TaskError::InvalidInput(format!(
            "{field} exceeds {limit} characters"
        )));
    }
    if text_contains_secret_material(value) || contains_credential_assignment(value) {
        return Err(TaskError::InvalidInput(format!(
            "{field} contains sensitive credential material and was not persisted"
        )));
    }
    Ok(())
}

/// Refuse token-like assignments (`api_key=...`, `password: ...`, ...) that do not appear inside
/// a URL query string and therefore slip past the shared URL-focused detector.
fn contains_credential_assignment(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    const MARKERS: [&str; 10] = [
        "api_key=",
        "api-key=",
        "apikey=",
        "access_token=",
        "token=",
        "secret=",
        "password=",
        "passwd=",
        "authorization:",
        "bearer ",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

fn bounded_text(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|character| !character.is_control() || *character == ' ')
        .take(limit)
        .collect()
}

fn validate_task_record(task: &DurableTaskRecord) -> Result<(), TaskError> {
    validate_identity(&task.id)?;
    validate_text("title", &task.title, 200)?;
    validate_text("objective", &task.objective, MAX_TASK_TEXT_CHARS)?;
    validate_text("task_type", &task.task_type, 64)?;
    validate_text("domain", &task.domain, 64)?;
    if task.schema_version != TASK_SCHEMA_VERSION {
        return Err(TaskError::InvalidInput(
            "unsupported task schema version".into(),
        ));
    }
    Ok(())
}

fn validate_revision(revision: &TaskRevisionRecord) -> Result<(), TaskError> {
    validate_text("title", &revision.title, 200)?;
    validate_text("objective", &revision.objective, MAX_TASK_TEXT_CHARS)?;
    validate_text("scope", &revision.scope, MAX_TASK_TEXT_CHARS)?;
    for exclusion in &revision.exclusions {
        validate_text("exclusion", exclusion, 300)?;
    }
    for criterion in &revision.acceptance_criteria {
        validate_text("acceptance_criterion", criterion, 300)?;
    }
    if revision.exclusions.len() > 16 || revision.acceptance_criteria.len() > 16 {
        return Err(TaskError::InvalidInput(
            "revision lists are bounded to 16".into(),
        ));
    }
    Ok(())
}

fn validate_attempt(attempt: &AttemptRecord) -> Result<(), TaskError> {
    validate_identity(&attempt.id)?;
    validate_identity(&attempt.task_id)?;
    validate_text("responsible_agent_id", &attempt.responsible_agent_id, 120)?;
    if let Some(environment) = &attempt.environment {
        validate_text("environment", environment, 160)?;
    }
    Ok(())
}

fn validate_checkpoint(checkpoint: &CheckpointReference) -> Result<(), TaskError> {
    validate_identity(&checkpoint.id)?;
    validate_text("checkpoint kind", &checkpoint.kind, 48)?;
    validate_text("checkpoint summary", &checkpoint.summary, 200)?;
    Ok(())
}

fn validate_result(result: &ResultReference) -> Result<(), TaskError> {
    validate_identity(&result.id)?;
    validate_identity(&result.attempt_id)?;
    validate_text("result summary", &result.summary, 300)?;
    validate_text("verification code", &result.verification_code, 80)?;
    if result.evidence_refs.len() > 32 {
        return Err(TaskError::InvalidInput(
            "result evidence references are bounded to 32".into(),
        ));
    }
    Ok(())
}

fn validate_evidence(evidence: &EvidenceReference) -> Result<(), TaskError> {
    validate_identity(&evidence.id)?;
    validate_identity(&evidence.task_id)?;
    validate_text("evidence kind", &evidence.kind, 48)?;
    validate_text("evidence label", &evidence.label, 160)?;
    if let Some(summary) = &evidence.summary {
        validate_text("evidence summary", summary, 200)?;
    }
    if let Some(location) = &evidence.location_ref {
        validate_text("evidence location", location, 200)?;
    }
    Ok(())
}

fn validate_wait(wait: &WaitingConditionRecord) -> Result<(), TaskError> {
    validate_identity(&wait.id)?;
    validate_identity(&wait.task_id)?;
    validate_text("awaited", &wait.awaited, 200)?;
    if let Some(destination) = &wait.result_destination {
        validate_text("result destination", destination, 120)?;
    }
    Ok(())
}

pub(crate) fn compute_digest<T: Serialize>(value: &T) -> String {
    let mut json = serde_json::to_value(value).unwrap_or(serde_json::Value::Null);
    if let Some(object) = json.as_object_mut() {
        object.remove("record_digest");
    }
    let bytes = serde_json::to_vec(&json).unwrap_or_default();
    hash_bytes(&bytes, Algorithm::Sha256)
}

fn parse_task(json: &str) -> Result<DurableTaskRecord, StorageError> {
    serde_json::from_str::<DurableTaskRecord>(json)
        .map_err(|_| StorageError::InvalidRecord("durable task payload is invalid".into()))
}

fn insert_revision_row(
    transaction: &Transaction<'_>,
    revision: &TaskRevisionRecord,
) -> Result<(), StorageError> {
    transaction
        .execute(
            "INSERT INTO durable_task_revisions(task_id, revision, title, objective, \
                scope, created_at, accepted, record_json) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                revision.task_id,
                revision.revision as i64,
                revision.title,
                revision.objective,
                revision.scope,
                revision.created_at,
                i64::from(revision.accepted),
                serde_json::to_string(revision)
                    .map_err(|e| StorageError::InvalidRecord(e.to_string()))?,
            ],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

fn insert_task_row(
    transaction: &Transaction<'_>,
    task: &DurableTaskRecord,
) -> Result<(), StorageError> {
    let json = serde_json::to_string(task)
        .map_err(|error| StorageError::InvalidRecord(error.to_string()))?;
    if json.len() > MAX_RECORD_BYTES {
        return Err(StorageError::InvalidRecord(
            "task record exceeds the bounded storage size".into(),
        ));
    }
    transaction
        .execute(
            "INSERT INTO durable_tasks(id, schema_version, title, objective, task_type, domain, \
                state, current_revision, requester_id, responsible_agent_id, serving_model_id, \
                parent_task_id, workspace_ref, project_ref, current_attempt_id, \
                waiting_reason_code, required_next_action, recovery_state, created_at, \
                updated_at, record_revision, record_digest, record_json) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, \
                ?17, ?18, ?19, ?20, ?21, ?22, ?23)",
            params![
                task.id,
                task.schema_version as i64,
                task.title,
                task.objective,
                task.task_type,
                task.domain,
                task.state.code(),
                task.current_revision as i64,
                task.requester_id,
                task.responsible_agent_id,
                task.serving_model_id,
                task.parent_task_id,
                task.workspace_ref,
                task.project_ref,
                task.current_attempt_id,
                task.waiting_reason_code,
                task.required_next_action,
                task.recovery_state.code(),
                task.created_at,
                task.updated_at,
                task.record_revision as i64,
                task.record_digest,
                json,
            ],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

fn update_task_row(
    transaction: &Transaction<'_>,
    task: &DurableTaskRecord,
) -> Result<usize, StorageError> {
    let json = serde_json::to_string(task)
        .map_err(|error| StorageError::InvalidRecord(error.to_string()))?;
    transaction
        .execute(
            "UPDATE durable_tasks SET title = ?1, objective = ?2, state = ?3, \
                current_revision = ?4, requester_id = ?5, responsible_agent_id = ?6, \
                serving_model_id = ?7, parent_task_id = ?8, workspace_ref = ?9, project_ref = ?10, \
                current_attempt_id = ?11, waiting_reason_code = ?12, required_next_action = ?13, \
                recovery_state = ?14, updated_at = ?15, record_revision = ?16, \
                record_digest = ?17, record_json = ?18 \
             WHERE id = ?19 AND record_revision = ?20",
            params![
                task.title,
                task.objective,
                task.state.code(),
                task.current_revision as i64,
                task.requester_id,
                task.responsible_agent_id,
                task.serving_model_id,
                task.parent_task_id,
                task.workspace_ref,
                task.project_ref,
                task.current_attempt_id,
                task.waiting_reason_code,
                task.required_next_action,
                task.recovery_state.code(),
                task.updated_at,
                task.record_revision as i64,
                task.record_digest,
                json,
                task.id,
                task.record_revision.saturating_sub(1) as i64,
            ],
        )
        .map_err(map_sql_error)
}

fn fence_active_waits_tx(
    transaction: &Transaction<'_>,
    task: &DurableTaskRecord,
    reason: &str,
    only_attempt: Option<&str>,
    now: i64,
) -> Result<usize, StorageError> {
    let waits = load_active_waits_for_task(transaction, &task.id)?;
    let mut fenced = 0usize;
    for wait in waits {
        let obsolete = match only_attempt {
            Some(attempt) => {
                wait.attempt_id.as_deref() == Some(attempt)
                    || (wait.task_revision != 0 && wait.task_revision != task.current_revision)
            }
            None => true,
        };
        if obsolete {
            fence_wait_tx(transaction, wait, reason, task, now)?;
            fenced += 1;
        }
    }
    Ok(fenced)
}

fn wait_binding_obsolete(
    transaction: &Transaction<'_>,
    wait: &WaitingConditionRecord,
) -> Result<Option<(&'static str, DurableTaskRecord)>, StorageError> {
    let Some(task) = fetch_task(transaction, &wait.task_id)? else {
        return Ok(None);
    };
    if task.state.is_terminal() {
        return Ok(Some(("task_closed", task)));
    }
    if wait.task_revision != 0 && task.current_revision != wait.task_revision {
        return Ok(Some(("task_revision_changed", task)));
    }
    if let Some(attempt) = &wait.attempt_id
        && task.current_attempt_id.as_deref() != Some(attempt.as_str())
    {
        return Ok(Some(("attempt_superseded", task)));
    }
    Ok(None)
}

/// Move an active wait to the terminal `Superseded` state without creating a result or touching
/// the task. A fenced informational event records what was observed for audit.
fn fence_wait_tx(
    transaction: &Transaction<'_>,
    mut wait: WaitingConditionRecord,
    reason: &str,
    task: &DurableTaskRecord,
    now: i64,
) -> Result<WaitingConditionRecord, StorageError> {
    if wait.task_revision == 0 {
        wait.task_revision = task.current_revision;
    }
    let reason = bounded_text(reason, 120);
    wait.state = WaitingConditionState::Superseded;
    wait.last_observation = Some(reason.clone());
    wait.last_observed_at = Some(now);
    wait.updated_at = now;
    wait.record_revision = wait.record_revision.saturating_add(1);
    wait.seal();
    save_wait(transaction, &wait)?;
    append_activity(
        transaction,
        &TaskActivityEvent {
            id: 0,
            at: now,
            task_id: Some(wait.task_id.clone()),
            attempt_id: wait.attempt_id.clone(),
            agent_id: wait.attempt_agent_id.clone(),
            kind: "wait_superseded".into(),
            confirmed: true,
            summary_code: wait.kind.activity_key().into(),
            detail: reason.clone(),
        },
    )?;
    record_wait_event_tx(
        transaction,
        &wait,
        task,
        ContinuationEventCategory::WaitSuperseded,
        "superseded",
        &reason,
        None,
        &format!("r{}", wait.record_revision),
        Some("owner"),
        now,
    )?;
    Ok(wait)
}

fn task_requires_reconciliation(task: &DurableTaskRecord) -> bool {
    matches!(
        task.recovery_state,
        TaskRecoveryState::ReconcileRequired | TaskRecoveryState::Uncertain
    ) || matches!(
        task.state,
        TaskState::Interrupted | TaskState::Reconciling | TaskState::Unknown
    )
}

fn wait_required_next_action(
    category: ContinuationEventCategory,
    requires_reconciliation: bool,
) -> Option<&'static str> {
    match category {
        ContinuationEventCategory::WaitSatisfied => {
            if requires_reconciliation {
                Some("reconcile_before_continuing")
            } else {
                Some("continue_task_without_automatic_replay")
            }
        }
        ContinuationEventCategory::WaitFailed => Some("owner_review_failed_condition"),
        ContinuationEventCategory::WaitTimedOut => Some("owner_decide_after_timeout"),
        ContinuationEventCategory::WaitSuperseded => None,
        ContinuationEventCategory::WaitObservationUnavailable => {
            Some("owner_review_lost_observation")
        }
        ContinuationEventCategory::WaitCancelled => None,
        ContinuationEventCategory::TaskReconciliationRequired => Some("reconcile_interrupted_task"),
        ContinuationEventCategory::TaskCompleted => None,
        ContinuationEventCategory::TaskFailed => Some("owner_review_failed_task"),
        ContinuationEventCategory::AgentMessageReceived => {
            Some("review_agent_message_as_data_only")
        }
        ContinuationEventCategory::AgentRequestUpdated => {
            Some("owner_review_agent_conversation_update")
        }
    }
}

fn record_wait_event_tx(
    transaction: &Transaction<'_>,
    wait: &WaitingConditionRecord,
    task: &DurableTaskRecord,
    category: ContinuationEventCategory,
    outcome: &str,
    detail: &str,
    result_id: Option<&str>,
    key_suffix: &str,
    recipient_override: Option<&str>,
    now: i64,
) -> Result<ContinuationEventRecord, StorageError> {
    let task_revision = if wait.task_revision != 0 {
        wait.task_revision
    } else {
        task.current_revision
    };
    let fenced = category.is_fenced();
    let requires_reconciliation = task_requires_reconciliation(task)
        || category == ContinuationEventCategory::WaitObservationUnavailable
        || category == ContinuationEventCategory::TaskReconciliationRequired;
    let recipient = if fenced {
        "owner".to_string()
    } else {
        recipient_override
            .map(str::to_string)
            .or_else(|| wait.result_destination.clone())
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| "owner".to_string())
    };
    let agent_id = wait
        .attempt_agent_id
        .clone()
        .or_else(|| task.responsible_agent_id.clone());
    let summary = bounded_text(
        &format!("{} — {}", wait.awaited, detail),
        MAX_EVENT_SUMMARY_CHARS,
    );
    let event_key = bounded_text(
        &format!("wait:{}:{}:{key_suffix}", wait.id, category.code()),
        240,
    );
    insert_continuation_event_tx(
        transaction,
        ContinuationEventDraft {
            waiting_id: Some(wait.id.clone()),
            task_id: wait.task_id.clone(),
            task_revision,
            attempt_id: wait.attempt_id.clone(),
            agent_id,
            recipient,
            category,
            outcome: outcome.to_string(),
            observed_at: now,
            evidence_refs: result_id.map(|id| vec![id.to_string()]).unwrap_or_default(),
            summary,
            required_next_action: wait_required_next_action(category, requires_reconciliation)
                .map(str::to_string),
            requires_reconciliation,
            fenced,
            event_key,
        },
        now,
    )
}

fn record_task_event_tx(
    transaction: &Transaction<'_>,
    task: &DurableTaskRecord,
    category: ContinuationEventCategory,
    outcome: &str,
    detail: &str,
    key_suffix: &str,
    now: i64,
) -> Result<ContinuationEventRecord, StorageError> {
    let summary = bounded_text(
        &format!("{} — {}", task.title, detail),
        MAX_EVENT_SUMMARY_CHARS,
    );
    let event_key = bounded_text(
        &format!("task:{}:{}:{key_suffix}", task.id, category.code()),
        240,
    );
    let requires_reconciliation = task_requires_reconciliation(task)
        || category == ContinuationEventCategory::TaskReconciliationRequired;
    insert_continuation_event_tx(
        transaction,
        ContinuationEventDraft {
            waiting_id: None,
            task_id: task.id.clone(),
            task_revision: task.current_revision,
            attempt_id: task.current_attempt_id.clone(),
            agent_id: task.responsible_agent_id.clone(),
            recipient: "owner".into(),
            category,
            outcome: outcome.to_string(),
            observed_at: now,
            evidence_refs: Vec::new(),
            summary,
            required_next_action: wait_required_next_action(category, requires_reconciliation)
                .map(str::to_string),
            requires_reconciliation,
            fenced: category.is_fenced(),
            event_key,
        },
        now,
    )
}

struct ContinuationEventDraft {
    waiting_id: Option<String>,
    task_id: String,
    task_revision: u32,
    attempt_id: Option<String>,
    agent_id: Option<String>,
    recipient: String,
    category: ContinuationEventCategory,
    outcome: String,
    observed_at: i64,
    evidence_refs: Vec<String>,
    summary: String,
    required_next_action: Option<String>,
    requires_reconciliation: bool,
    fenced: bool,
    event_key: String,
}

fn insert_continuation_event_tx(
    transaction: &Transaction<'_>,
    draft: ContinuationEventDraft,
    now: i64,
) -> Result<ContinuationEventRecord, StorageError> {
    if let Some(existing) = load_continuation_event_by_key(transaction, &draft.event_key)? {
        return Ok(existing);
    }
    validate_text("summary", &draft.summary, MAX_EVENT_SUMMARY_CHARS)
        .map_err(|_| StorageError::InvalidRecord("continuation event summary is invalid".into()))?;
    validate_text("outcome", &draft.outcome, MAX_EVENT_OUTCOME_CHARS)
        .map_err(|_| StorageError::InvalidRecord("continuation event outcome is invalid".into()))?;
    validate_text("recipient", &draft.recipient, 120).map_err(|_| {
        StorageError::InvalidRecord("continuation event recipient is invalid".into())
    })?;
    validate_identity(&draft.task_id)
        .map_err(|_| StorageError::InvalidRecord("continuation event task is invalid".into()))?;
    let digest = hash_bytes(draft.event_key.as_bytes(), Algorithm::Sha256);
    let id = format!("event:{}", digest.chars().take(16).collect::<String>());
    let mut event = ContinuationEventRecord {
        id,
        schema_version: CONTINUATION_EVENT_SCHEMA_VERSION,
        event_key: bounded_text(&draft.event_key, 240),
        waiting_id: draft.waiting_id,
        task_id: draft.task_id,
        task_revision: draft.task_revision,
        attempt_id: draft.attempt_id,
        agent_id: draft.agent_id,
        recipient: bounded_text(&draft.recipient, 120),
        category: draft.category,
        outcome: bounded_text(&draft.outcome, MAX_EVENT_OUTCOME_CHARS),
        observed_at: draft.observed_at,
        evidence_refs: draft.evidence_refs.into_iter().take(8).collect(),
        summary: bounded_text(&draft.summary, MAX_EVENT_SUMMARY_CHARS),
        required_next_action: draft
            .required_next_action
            .map(|text| bounded_text(&text, 120)),
        requires_reconciliation: draft.requires_reconciliation,
        fenced: draft.fenced,
        delivery_state: ContinuationDeliveryState::Pending,
        delivery_attempts: 0,
        delivered_at: None,
        acknowledged_at: None,
        acknowledged_by: None,
        created_at: now,
        updated_at: now,
        record_revision: 1,
        record_digest: String::new(),
    };
    event.seal();
    save_continuation_event(transaction, &event)?;
    let summary_key = if event.requires_reconciliation {
        "workplace.activity.reconciliation_required"
    } else if event.category == ContinuationEventCategory::WaitSatisfied
        || event.category == ContinuationEventCategory::TaskCompleted
    {
        "workplace.activity.continuation_result_available"
    } else {
        "workplace.activity.continuation_event"
    };
    append_activity(
        transaction,
        &TaskActivityEvent {
            id: 0,
            at: now,
            task_id: Some(event.task_id.clone()),
            attempt_id: event.attempt_id.clone(),
            agent_id: event.agent_id.clone(),
            kind: "continuation_event_published".into(),
            confirmed: true,
            summary_code: summary_key.into(),
            detail: bounded_text(&event.summary, 200),
        },
    )?;
    Ok(event)
}

fn save_continuation_event(
    transaction: &Transaction<'_>,
    event: &ContinuationEventRecord,
) -> Result<(), StorageError> {
    let record_json =
        serde_json::to_string(event).map_err(|e| StorageError::InvalidRecord(e.to_string()))?;
    let evidence_json = serde_json::to_string(&event.evidence_refs)
        .map_err(|e| StorageError::InvalidRecord(e.to_string()))?;
    transaction
        .execute(
            "INSERT INTO task_continuation_events(id, schema_version, event_key, waiting_id, \
                task_id, task_revision, attempt_id, agent_id, recipient, category, outcome, \
                observed_at, evidence_refs_json, summary, required_next_action, \
                requires_reconciliation, fenced, delivery_state, delivery_attempts, delivered_at, \
                acknowledged_at, acknowledged_by, created_at, updated_at, record_revision, \
                record_digest, record_json) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, \
                ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27) \
             ON CONFLICT(event_key) DO NOTHING",
            params![
                event.id,
                event.schema_version as i64,
                event.event_key,
                event.waiting_id,
                event.task_id,
                event.task_revision as i64,
                event.attempt_id,
                event.agent_id,
                event.recipient,
                event.category.code(),
                event.outcome,
                event.observed_at,
                evidence_json,
                event.summary,
                event.required_next_action,
                i64::from(event.requires_reconciliation),
                i64::from(event.fenced),
                event.delivery_state.code(),
                event.delivery_attempts as i64,
                event.delivered_at,
                event.acknowledged_at,
                event.acknowledged_by,
                event.created_at,
                event.updated_at,
                event.record_revision as i64,
                event.record_digest,
                record_json,
            ],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

fn update_continuation_event_row(
    transaction: &Transaction<'_>,
    event: &ContinuationEventRecord,
) -> Result<(), StorageError> {
    let record_json =
        serde_json::to_string(event).map_err(|e| StorageError::InvalidRecord(e.to_string()))?;
    transaction
        .execute(
            "UPDATE task_continuation_events SET delivery_state = ?1, delivery_attempts = ?2, \
                delivered_at = ?3, acknowledged_at = ?4, acknowledged_by = ?5, updated_at = ?6, \
                record_revision = ?7, record_digest = ?8, record_json = ?9 WHERE id = ?10",
            params![
                event.delivery_state.code(),
                event.delivery_attempts as i64,
                event.delivered_at,
                event.acknowledged_at,
                event.acknowledged_by,
                event.updated_at,
                event.record_revision as i64,
                event.record_digest,
                record_json,
                event.id,
            ],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

fn parse_continuation_event(json: &str) -> Result<ContinuationEventRecord, StorageError> {
    let event: ContinuationEventRecord = serde_json::from_str(json)
        .map_err(|_| StorageError::InvalidRecord("continuation event payload is invalid".into()))?;
    if !event.verify_digest() {
        return Err(StorageError::InvalidRecord(
            "continuation event digest is invalid".into(),
        ));
    }
    Ok(event)
}

fn load_continuation_event_by_key(
    connection: &rusqlite::Connection,
    key: &str,
) -> Result<Option<ContinuationEventRecord>, StorageError> {
    connection
        .query_row(
            "SELECT record_json FROM task_continuation_events WHERE event_key = ?1",
            [key],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(map_sql_error)?
        .map(|json| parse_continuation_event(&json))
        .transpose()
}

fn load_continuation_event_by_id(
    connection: &rusqlite::Connection,
    id: &str,
) -> Result<Option<ContinuationEventRecord>, StorageError> {
    connection
        .query_row(
            "SELECT record_json FROM task_continuation_events WHERE id = ?1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(map_sql_error)?
        .map(|json| parse_continuation_event(&json))
        .transpose()
}

fn observe_wait_tx(
    transaction: &Transaction<'_>,
    wait_id: &str,
    key: Option<&str>,
    observation: &WaitObservation,
    now: i64,
) -> Result<WaitObservationResult, StorageError> {
    let Some(mut wait) = fetch_wait(transaction, wait_id)? else {
        return Err(StorageError::NotFound(wait_id.to_string()));
    };
    match observation {
        WaitObservation::Pending { detail } => {
            let detail = bounded_text(detail, 200);
            // A delayed pending observation must never modify a closed wait or overwrite a
            // diagnostic recorded for an unavailable observation (investigation 1.2).
            if wait.state != WaitingConditionState::Active {
                return Ok(WaitObservationResult {
                    outcome: WaitObservationOutcome::AlreadyClosed,
                    condition: wait,
                    result: None,
                });
            }
            if let Some((reason, task)) = wait_binding_obsolete(transaction, &wait)? {
                let fenced = fence_wait_tx(transaction, wait, reason, &task, now)?;
                return Ok(WaitObservationResult {
                    outcome: WaitObservationOutcome::Superseded,
                    condition: fenced,
                    result: None,
                });
            }
            if wait.last_observation.as_deref() == Some(detail.as_str()) {
                return Ok(WaitObservationResult {
                    outcome: WaitObservationOutcome::Unchanged,
                    condition: wait,
                    result: None,
                });
            }
            if wait.task_revision == 0
                && let Some(task) = fetch_task(transaction, &wait.task_id)?
            {
                wait.task_revision = task.current_revision;
            }
            wait.last_observation = Some(detail);
            wait.last_observed_at = Some(now);
            wait.updated_at = now;
            wait.record_revision = wait.record_revision.saturating_add(1);
            wait.seal();
            save_wait(transaction, &wait)?;
            Ok(WaitObservationResult {
                outcome: WaitObservationOutcome::Updated,
                condition: wait,
                result: None,
            })
        }
        WaitObservation::Satisfied { detail } => {
            let detail = bounded_text(detail, 200);
            let key = key.unwrap_or("satisfied");
            let existing: Option<(Option<String>, String)> = transaction
                .query_row(
                    "SELECT result_id, detail FROM durable_wait_notifications \
                     WHERE waiting_id = ?1 AND notification_key = ?2",
                    params![wait_id, key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(map_sql_error)?;
            if let Some((result_id, _)) = existing {
                let result = result_id.and_then(|id| load_result(transaction, &id).ok().flatten());
                return Ok(WaitObservationResult {
                    outcome: WaitObservationOutcome::AlreadySatisfied,
                    condition: wait,
                    result,
                });
            }
            if wait.state != WaitingConditionState::Active {
                return Ok(WaitObservationResult {
                    outcome: WaitObservationOutcome::AlreadyClosed,
                    condition: wait,
                    result: None,
                });
            }
            if let Some((reason, task)) = wait_binding_obsolete(transaction, &wait)? {
                let fenced = fence_wait_tx(transaction, wait, reason, &task, now)?;
                return Ok(WaitObservationResult {
                    outcome: WaitObservationOutcome::Superseded,
                    condition: fenced,
                    result: None,
                });
            }
            let Some(task) = fetch_task(transaction, &wait.task_id)? else {
                return Err(StorageError::NotFound(wait.task_id.clone()));
            };
            let bound_revision = if wait.task_revision != 0 {
                wait.task_revision
            } else {
                wait.task_revision = task.current_revision;
                task.current_revision
            };
            let result_id = format!(
                "result:{}:{}",
                wait.id,
                hash_bytes(key.as_bytes(), Algorithm::Sha256)
                    .chars()
                    .take(16)
                    .collect::<String>()
            );
            let result = ResultReference {
                id: result_id.clone(),
                attempt_id: wait.attempt_id.clone().unwrap_or_default(),
                task_revision: bound_revision,
                summary: detail.clone(),
                verified: false,
                verification_code: "waiting_condition_satisfied".into(),
                evidence_refs: Vec::new(),
                created_at: now,
            };
            save_result(transaction, &wait.task_id, &result)?;
            transaction
                .execute(
                    "INSERT INTO durable_wait_notifications(waiting_id, notification_key, \
                        at, detail, result_id) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![wait_id, key, now, detail, result_id],
                )
                .map_err(map_sql_error)?;
            wait.state = WaitingConditionState::Satisfied;
            wait.last_observation = Some(detail.clone());
            wait.last_observed_at = Some(now);
            wait.updated_at = now;
            wait.record_revision = wait.record_revision.saturating_add(1);
            wait.seal();
            save_wait(transaction, &wait)?;
            append_activity(
                transaction,
                &TaskActivityEvent {
                    id: 0,
                    at: now,
                    task_id: Some(wait.task_id.clone()),
                    attempt_id: wait.attempt_id.clone(),
                    agent_id: wait.attempt_agent_id.clone(),
                    kind: "wait_satisfied".into(),
                    confirmed: true,
                    summary_code: wait.kind.activity_key().into(),
                    detail: detail.clone(),
                },
            )?;
            record_wait_event_tx(
                transaction,
                &wait,
                &task,
                ContinuationEventCategory::WaitSatisfied,
                "satisfied",
                &detail,
                Some(&result_id),
                key,
                None,
                now,
            )?;
            // When every active wait for a Waiting task is finished, the task is ready for a new
            // attempt; this never executes work by itself.
            maybe_release_waiting_task(transaction, &wait.task_id, now)?;
            Ok(WaitObservationResult {
                outcome: WaitObservationOutcome::Satisfied,
                condition: wait,
                result: Some(result),
            })
        }
        WaitObservation::Failed { detail } => {
            let detail = bounded_text(detail, 200);
            if wait.state != WaitingConditionState::Active {
                return Ok(WaitObservationResult {
                    outcome: WaitObservationOutcome::AlreadyClosed,
                    condition: wait,
                    result: None,
                });
            }
            if let Some((reason, task)) = wait_binding_obsolete(transaction, &wait)? {
                let fenced = fence_wait_tx(transaction, wait, reason, &task, now)?;
                return Ok(WaitObservationResult {
                    outcome: WaitObservationOutcome::Superseded,
                    condition: fenced,
                    result: None,
                });
            }
            if wait.task_revision == 0
                && let Some(task) = fetch_task(transaction, &wait.task_id)?
            {
                wait.task_revision = task.current_revision;
            }
            let Some(task) = fetch_task(transaction, &wait.task_id)? else {
                return Err(StorageError::NotFound(wait.task_id.clone()));
            };
            wait.state = WaitingConditionState::Failed;
            wait.last_observation = Some(detail.clone());
            wait.last_observed_at = Some(now);
            wait.updated_at = now;
            wait.record_revision = wait.record_revision.saturating_add(1);
            wait.seal();
            save_wait(transaction, &wait)?;
            append_activity(
                transaction,
                &TaskActivityEvent {
                    id: 0,
                    at: now,
                    task_id: Some(wait.task_id.clone()),
                    attempt_id: wait.attempt_id.clone(),
                    agent_id: wait.attempt_agent_id.clone(),
                    kind: "wait_failed".into(),
                    confirmed: true,
                    summary_code: wait.kind.activity_key().into(),
                    detail: detail.clone(),
                },
            )?;
            record_wait_event_tx(
                transaction,
                &wait,
                &task,
                ContinuationEventCategory::WaitFailed,
                "failed",
                &detail,
                None,
                "failure",
                None,
                now,
            )?;
            maybe_move_waiting_task_to_owner(
                transaction,
                &wait.task_id,
                "wait_failed",
                "owner_decide_after_wait_failure",
                now,
            )?;
            Ok(WaitObservationResult {
                outcome: WaitObservationOutcome::Failed,
                condition: wait,
                result: None,
            })
        }
        WaitObservation::Unavailable { detail } => {
            let detail = bounded_text(detail, 200);
            if wait.state != WaitingConditionState::Active {
                return Ok(WaitObservationResult {
                    outcome: WaitObservationOutcome::AlreadyClosed,
                    condition: wait,
                    result: None,
                });
            }
            if wait.last_observation.as_deref() == Some(detail.as_str()) {
                return Ok(WaitObservationResult {
                    outcome: WaitObservationOutcome::Unchanged,
                    condition: wait,
                    result: None,
                });
            }
            wait.last_observation = Some(detail);
            wait.last_observed_at = Some(now);
            wait.updated_at = now;
            wait.record_revision = wait.record_revision.saturating_add(1);
            wait.seal();
            save_wait(transaction, &wait)?;
            Ok(WaitObservationResult {
                outcome: WaitObservationOutcome::ObservationUnavailable,
                condition: wait,
                result: None,
            })
        }
        WaitObservation::TimedOut => {
            if wait.state != WaitingConditionState::Active {
                return Ok(WaitObservationResult {
                    outcome: WaitObservationOutcome::AlreadyClosed,
                    condition: wait,
                    result: None,
                });
            }
            if let Some((reason, task)) = wait_binding_obsolete(transaction, &wait)? {
                let fenced = fence_wait_tx(transaction, wait, reason, &task, now)?;
                return Ok(WaitObservationResult {
                    outcome: WaitObservationOutcome::Superseded,
                    condition: fenced,
                    result: None,
                });
            }
            if wait.task_revision == 0
                && let Some(task) = fetch_task(transaction, &wait.task_id)?
            {
                wait.task_revision = task.current_revision;
            }
            let Some(task) = fetch_task(transaction, &wait.task_id)? else {
                return Err(StorageError::NotFound(wait.task_id.clone()));
            };
            wait.state = WaitingConditionState::TimedOut;
            wait.last_observation = Some("deadline_elapsed".into());
            wait.last_observed_at = Some(now);
            wait.updated_at = now;
            wait.record_revision = wait.record_revision.saturating_add(1);
            wait.seal();
            save_wait(transaction, &wait)?;
            append_activity(
                transaction,
                &TaskActivityEvent {
                    id: 0,
                    at: now,
                    task_id: Some(wait.task_id.clone()),
                    attempt_id: wait.attempt_id.clone(),
                    agent_id: wait.attempt_agent_id.clone(),
                    kind: "wait_timed_out".into(),
                    confirmed: true,
                    summary_code: wait.kind.activity_key().into(),
                    detail: "timeout_is_not_completion_evidence".into(),
                },
            )?;
            record_wait_event_tx(
                transaction,
                &wait,
                &task,
                ContinuationEventCategory::WaitTimedOut,
                "timed_out",
                "deadline_elapsed_timeout_is_not_completion",
                None,
                "timeout",
                Some("owner"),
                now,
            )?;
            // A timeout is not completion evidence: surface it to the owner.
            if task.state == TaskState::Waiting
                && task.recovery_state != TaskRecoveryState::Uncertain
            {
                maybe_move_waiting_task_to_owner(
                    transaction,
                    &wait.task_id,
                    "wait_timed_out",
                    "owner_decide_after_timeout",
                    now,
                )?;
            }
            Ok(WaitObservationResult {
                outcome: WaitObservationOutcome::TimedOut,
                condition: wait,
                result: None,
            })
        }
    }
}

fn maybe_move_waiting_task_to_owner(
    transaction: &Transaction<'_>,
    task_id: &str,
    reason_code: &str,
    next_action: &str,
    now: i64,
) -> Result<(), StorageError> {
    let remaining: i64 = transaction
        .query_row(
            "SELECT count(*) FROM durable_waiting_conditions \
             WHERE task_id = ?1 AND state IN ('active', 'observation_unavailable')",
            [task_id],
            |row| row.get(0),
        )
        .map_err(map_sql_error)?;
    if remaining > 0 {
        return Ok(());
    }
    let Some(mut task) = fetch_task(transaction, task_id)? else {
        return Ok(());
    };
    if task.state == TaskState::Waiting && task.state.can_transition_to(TaskState::AwaitingOwner) {
        task.state = TaskState::AwaitingOwner;
        task.waiting_reason_code = Some(reason_code.to_string());
        task.required_next_action = Some(next_action.to_string());
        task.updated_at = now;
        task.record_revision = task.record_revision.saturating_add(1);
        task.seal();
        update_task_row(transaction, &task)?;
        append_activity(
            transaction,
            &TaskActivityEvent {
                id: 0,
                at: now,
                task_id: Some(task.id.clone()),
                attempt_id: task.current_attempt_id.clone(),
                agent_id: task.responsible_agent_id.clone(),
                kind: "task_state_changed".into(),
                confirmed: true,
                summary_code: "workplace.activity.awaiting_owner".into(),
                detail: reason_code.to_string(),
            },
        )?;
    }
    Ok(())
}

fn fetch_task(
    connection: &rusqlite::Connection,
    id: &str,
) -> Result<Option<DurableTaskRecord>, StorageError> {
    connection
        .query_row(
            "SELECT record_json FROM durable_tasks WHERE id = ?1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(map_sql_error)?
        .map(|json| parse_task(&json))
        .transpose()
}

fn fetch_attempt(
    connection: &rusqlite::Connection,
    id: &str,
) -> Result<Option<AttemptRecord>, StorageError> {
    connection
        .query_row(
            "SELECT record_json FROM durable_task_attempts WHERE id = ?1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(map_sql_error)?
        .map(|json| {
            serde_json::from_str::<AttemptRecord>(&json)
                .map_err(|_| StorageError::InvalidRecord("attempt payload is invalid".into()))
        })
        .transpose()
}

fn save_attempt(
    transaction: &Transaction<'_>,
    attempt: &AttemptRecord,
) -> Result<(), StorageError> {
    transaction
        .execute(
            "UPDATE durable_task_attempts SET state = ?1, completed_at = ?2, updated_at = ?3, \
                record_revision = ?4, record_digest = ?5, record_json = ?6 WHERE id = ?7",
            params![
                attempt.state.code(),
                attempt.completed_at,
                attempt.last_activity_at,
                attempt.record_revision as i64,
                attempt.record_digest,
                serde_json::to_string(attempt)
                    .map_err(|e| StorageError::InvalidRecord(e.to_string()))?,
                attempt.id,
            ],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

fn load_revisions(
    connection: &rusqlite::Connection,
    task_id: &str,
) -> Result<Vec<TaskRevisionRecord>, StorageError> {
    let mut statement = connection
        .prepare(
            "SELECT record_json FROM durable_task_revisions WHERE task_id = ?1 \
             ORDER BY revision ASC",
        )
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([task_id], |row| row.get::<_, String>(0))
        .map_err(map_sql_error)?;
    let mut revisions = Vec::new();
    for row in rows {
        let json = row.map_err(map_sql_error)?;
        revisions.push(
            serde_json::from_str::<TaskRevisionRecord>(&json).map_err(|_| {
                StorageError::InvalidRecord("task revision payload is invalid".into())
            })?,
        );
    }
    Ok(revisions)
}

fn save_result(
    transaction: &Transaction<'_>,
    task_id: &str,
    result: &ResultReference,
) -> Result<(), StorageError> {
    let existing: Option<String> = transaction
        .query_row(
            "SELECT record_json FROM durable_task_results WHERE id = ?1",
            [&result.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sql_error)?;
    if existing.is_some() {
        return Ok(());
    }
    transaction
        .execute(
            "INSERT INTO durable_task_results(id, task_id, attempt_id, task_revision, verified, \
                created_at, record_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                result.id,
                task_id,
                result.attempt_id,
                result.task_revision as i64,
                i64::from(result.verified),
                result.created_at,
                serde_json::to_string(result)
                    .map_err(|e| StorageError::InvalidRecord(e.to_string()))?,
            ],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

fn load_result(
    connection: &rusqlite::Connection,
    id: &str,
) -> Result<Option<ResultReference>, StorageError> {
    connection
        .query_row(
            "SELECT record_json FROM durable_task_results WHERE id = ?1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(map_sql_error)?
        .map(|json| {
            serde_json::from_str::<ResultReference>(&json)
                .map_err(|_| StorageError::InvalidRecord("result payload is invalid".into()))
        })
        .transpose()
}

fn append_activity(
    transaction: &Transaction<'_>,
    event: &TaskActivityEvent,
) -> Result<i64, StorageError> {
    transaction
        .execute(
            "INSERT INTO durable_task_activity(at, task_id, attempt_id, agent_id, kind, \
                confirmed, summary_code, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                event.at,
                event.task_id,
                event.attempt_id,
                event.agent_id,
                bounded_text(&event.kind, 64),
                i64::from(event.confirmed),
                bounded_text(&event.summary_code, 80),
                bounded_text(&event.detail, 240),
            ],
        )
        .map_err(map_sql_error)?;
    Ok(transaction.last_insert_rowid())
}

fn require_completion_evidence(task: &DurableTaskRecord) -> Result<(), TaskError> {
    let Some(result) = &task.latest_result else {
        return Err(TaskError::CompletionEvidenceRequired);
    };
    if !result.verified
        || result.task_revision != task.current_revision
        || result.evidence_refs.is_empty()
    {
        return Err(TaskError::CompletionEvidenceRequired);
    }
    Ok(())
}

fn insert_wait_row_tx(
    transaction: &Transaction<'_>,
    wait: &WaitingConditionRecord,
) -> Result<(), StorageError> {
    let json = serde_json::to_string(wait)
        .map_err(|error| StorageError::InvalidRecord(error.to_string()))?;
    transaction
        .execute(
            "INSERT INTO durable_waiting_conditions(id, task_id, task_revision, attempt_id, \
                kind, state, started_at, updated_at, record_revision, record_digest, \
                record_json, due_at, automatic_observation, deadline_at, \
                resumption_requires_owner) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                wait.id,
                wait.task_id,
                wait.task_revision as i64,
                wait.attempt_id,
                wait.kind.code(),
                wait.state.code(),
                wait.started_at,
                wait.record_revision as i64,
                wait.record_digest,
                json,
                wait.next_due_at.or(wait.next_check_at),
                i64::from(wait.automatic_observation),
                wait.deadline_at,
                i64::from(wait.resumption_requires_owner),
            ],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

/// True when adding the dependency edge `task_id -> dependency_id` would close a cycle in the
/// active task-completion wait graph (cycles need not follow parent/child relations).
fn task_completion_would_cycle(
    connection: &rusqlite::Connection,
    task_id: &str,
    dependency_id: &str,
) -> Result<bool, StorageError> {
    let mut stack = vec![dependency_id.to_string()];
    let mut visited: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut hops = 0usize;
    while let Some(current) = stack.pop() {
        if current == task_id {
            return Ok(true);
        }
        if !visited.insert(current.clone()) {
            continue;
        }
        hops += 1;
        if hops > 512 {
            return Err(StorageError::Constraint(
                "wait_dependency_depth_exceeded".into(),
            ));
        }
        let mut statement = connection
            .prepare(
                "SELECT record_json FROM durable_waiting_conditions \
                 WHERE task_id = ?1 AND kind = 'task_completion' \
                   AND state IN ('active', 'observation_unavailable')",
            )
            .map_err(map_sql_error)?;
        let rows = statement
            .query_map([&current], |row| row.get::<_, String>(0))
            .map_err(map_sql_error)?;
        for row in rows {
            let json = row.map_err(map_sql_error)?;
            if let Ok(wait) = serde_json::from_str::<WaitingConditionRecord>(&json)
                && let WaitEventSource::Task { task_id } = &wait.event_source
            {
                stack.push(task_id.clone());
            }
        }
    }
    Ok(false)
}

/// Bump due time of task-completion waits observing a task that just reached a terminal state.
fn wake_dependent_task_waits_tx(
    transaction: &Transaction<'_>,
    completed_task_id: &str,
    now: i64,
) -> Result<usize, StorageError> {
    transaction
        .execute(
            "UPDATE durable_waiting_conditions SET due_at = ?1 \
             WHERE state IN ('active', 'observation_unavailable') \
               AND kind = 'task_completion' \
               AND json_extract(record_json, '$.event_source.task_id') = ?2",
            params![now, completed_task_id],
        )
        .map_err(map_sql_error)
}

fn fetch_wait(
    connection: &rusqlite::Connection,
    id: &str,
) -> Result<Option<WaitingConditionRecord>, StorageError> {
    connection
        .query_row(
            "SELECT record_json, due_at FROM durable_waiting_conditions WHERE id = ?1",
            [id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)),
        )
        .optional()
        .map_err(map_sql_error)?
        .map(|(json, due_at)| parse_wait(&json, due_at))
        .transpose()
}

fn parse_wait(json: &str, due_at: Option<i64>) -> Result<WaitingConditionRecord, StorageError> {
    serde_json::from_str::<WaitingConditionRecord>(json)
        .map(|mut wait: WaitingConditionRecord| {
            wait.next_due_at = due_at;
            wait
        })
        .map_err(|_| StorageError::InvalidRecord("waiting condition payload is invalid".into()))
}

fn save_wait(
    transaction: &Transaction<'_>,
    wait: &WaitingConditionRecord,
) -> Result<(), StorageError> {
    transaction
        .execute(
            "UPDATE durable_waiting_conditions SET state = ?1, updated_at = ?2, \
                record_revision = ?3, record_digest = ?4, record_json = ?5, task_revision = ?6, \
                automatic_observation = ?7, deadline_at = ?8, resumption_requires_owner = ?9 \
             WHERE id = ?10",
            params![
                wait.state.code(),
                wait.updated_at,
                wait.record_revision as i64,
                wait.record_digest,
                serde_json::to_string(wait)
                    .map_err(|e| StorageError::InvalidRecord(e.to_string()))?,
                wait.task_revision as i64,
                i64::from(wait.automatic_observation),
                wait.deadline_at,
                i64::from(wait.resumption_requires_owner),
                wait.id,
            ],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

fn load_waits_where(
    connection: &rusqlite::Connection,
    clause: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<WaitingConditionRecord>, StorageError> {
    let sql = format!(
        "SELECT record_json, due_at FROM durable_waiting_conditions WHERE {clause} \
         ORDER BY started_at ASC, id ASC"
    );
    let mut statement = connection.prepare(&sql).map_err(map_sql_error)?;
    let rows = statement
        .query_map(params, |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
        })
        .map_err(map_sql_error)?;
    let mut waits = Vec::new();
    for row in rows {
        let (json, due_at) = row.map_err(map_sql_error)?;
        if let Ok(wait) = parse_wait(&json, due_at) {
            waits.push(wait);
        }
    }
    Ok(waits)
}

fn load_active_waits_for_task(
    connection: &rusqlite::Connection,
    task_id: &str,
) -> Result<Vec<WaitingConditionRecord>, StorageError> {
    load_waits_where(
        connection,
        "task_id = ?1 AND state IN ('active', 'observation_unavailable')",
        params![task_id],
    )
}

fn maybe_release_waiting_task(
    transaction: &Transaction<'_>,
    task_id: &str,
    now: i64,
) -> Result<(), StorageError> {
    let remaining: i64 = transaction
        .query_row(
            "SELECT count(*) FROM durable_waiting_conditions \
             WHERE task_id = ?1 AND state IN ('active', 'observation_unavailable')",
            [task_id],
            |row| row.get(0),
        )
        .map_err(map_sql_error)?;
    if remaining > 0 {
        return Ok(());
    }
    let Some(mut task) = fetch_task(transaction, task_id)? else {
        return Ok(());
    };
    if task.state == TaskState::Waiting && task.state.can_transition_to(TaskState::Ready) {
        // The waiting attempt ends with the wait; resuming work starts a new attempt so prior
        // attempt history stays immutable and a late observer from the old attempt is fenced.
        if let Some(attempt_id) = task.current_attempt_id.clone()
            && let Some(mut attempt) = fetch_attempt(transaction, &attempt_id)?
            && !attempt.state.is_terminal()
        {
            attempt.state = AttemptState::Completed;
            attempt.completed_at = Some(now);
            attempt.last_activity_at = now;
            attempt.termination_reason = Some("wait_satisfied".into());
            attempt.recovery_state = TaskRecoveryState::NotRequired;
            attempt.record_revision = attempt.record_revision.saturating_add(1);
            attempt.seal();
            save_attempt(transaction, &attempt)?;
            append_activity(
                transaction,
                &TaskActivityEvent {
                    id: 0,
                    at: now,
                    task_id: Some(task.id.clone()),
                    attempt_id: Some(attempt.id.clone()),
                    agent_id: Some(attempt.responsible_agent_id.clone()),
                    kind: "attempt_finished".into(),
                    confirmed: true,
                    summary_code: "workplace.attempt.state.completed".into(),
                    detail: "wait_satisfied".into(),
                },
            )?;
        }
        task.current_attempt_id = None;
        task.state = TaskState::Ready;
        task.waiting_reason_code = None;
        task.required_next_action = Some("continue_after_wait_satisfied".into());
        task.updated_at = now;
        task.record_revision = task.record_revision.saturating_add(1);
        task.seal();
        update_task_row(transaction, &task)?;
        append_activity(
            transaction,
            &TaskActivityEvent {
                id: 0,
                at: now,
                task_id: Some(task.id.clone()),
                attempt_id: None,
                agent_id: task.responsible_agent_id.clone(),
                kind: "task_ready_after_wait".into(),
                confirmed: true,
                summary_code: "workplace.activity.wait_satisfied".into(),
                detail: "waits_finished; no automatic execution".into(),
            },
        )?;
    }
    Ok(())
}

fn parse_task_cursor(cursor: &str) -> Option<(i64, String)> {
    let (at, id) = cursor.split_once('|')?;
    let at = at.parse::<i64>().ok()?;
    (!id.is_empty()).then(|| (at, id.to_string()))
}

// Silence an unused-import warning if the trait is used only through the concrete store.
#[allow(dead_code)]
fn _assert_object_safe(store: &dyn TaskStore) -> bool {
    store.statistics().is_ok()
}

#[cfg(test)]
mod tests;
