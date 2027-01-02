//! First bounded slice of the planned shared persistence foundation (Milestone 2E.1).
//!
//! This module owns the SQLite connection, explicit schema versioning/migrations and the
//! database-independent error taxonomy. Typed storage contracts live in
//! [`crate::durable_proposals`] and [`crate::workplace_view`]; SQL text and `rusqlite` types never
//! leave this module or the SQLite implementation behind those contracts.
//!
//! Durability contract: writes use `BEGIN IMMEDIATE`, `PRAGMA synchronous = FULL` and WAL mode,
//! so a committed transition survives process termination and power loss to the extent the local
//! filesystem honours SQLite's fsync contract. SQLite durability is a **different boundary** from
//! the configuration file publication in `rc_core::config_history`; the proposal journal in
//! `durable_proposals` records intent across both boundaries and reconciles uncertain outcomes.
//!
//! The database is local and offline; no external database server is required. Existing
//! databases are never silently deleted or recreated. A newer unsupported schema, a corrupt file
//! or a failed migration leaves the file untouched and returns a categorized error.

use rc_core::checksum::{Algorithm, hash_bytes};
use rusqlite::{
    Connection, Error as SqlError, ErrorCode, OptionalExtension, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// File name of the shared local database inside one RCommander profile directory.
pub const SESSION_DATABASE_FILE: &str = "session.sqlite3";

/// Schema version written and understood by this build.
pub const SESSION_SCHEMA_VERSION: u32 = 22;

/// Maximum number of records returned by one bounded page query.
pub const MAX_PAGE_LIMIT: usize = 200;
/// Default bounded page size.
pub const DEFAULT_PAGE_LIMIT: usize = 50;
/// Default SQLite busy timeout. Long enough for ordinary concurrent readers, short enough not to
/// block a UI interaction noticeably when another process holds the write lock.
pub const DEFAULT_BUSY_TIMEOUT_MS: u64 = 1000;

/// Stable non-secret identity for one profile directory. It is stored in the session database
/// metadata so a database copied into another profile is refused instead of exposing records.
pub fn profile_identity(profile: &Path) -> String {
    let canonical = std::fs::canonicalize(profile).unwrap_or_else(|_| profile.to_path_buf());
    hash_bytes(canonical.to_string_lossy().as_bytes(), Algorithm::Sha256)
}

/// Stable error categories for storage failures. Database-specific error text is kept in the
/// detail string only and is never used for control flow or localization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageError {
    Unavailable(String),
    Locked(String),
    DiskFull(String),
    Corrupt(String),
    UnsupportedSchema { found: u32, supported: u32 },
    MigrationFailed { from: u32, to: u32, reason: String },
    ProfileMismatch(String),
    ReadOnly(String),
    Io(String),
    Constraint(String),
    InvalidRecord(String),
    Conflict { expected: u64, found: u64 },
    NotFound(String),
}

impl StorageError {
    /// Stable machine-readable code suitable for audit, UI and tests.
    pub fn code(&self) -> &'static str {
        match self {
            StorageError::Unavailable(_) => "storage_unavailable",
            StorageError::Locked(_) => "storage_locked",
            StorageError::DiskFull(_) => "disk_full",
            StorageError::Corrupt(_) => "storage_corrupt",
            StorageError::UnsupportedSchema { .. } => "schema_unsupported",
            StorageError::MigrationFailed { .. } => "migration_failed",
            StorageError::ProfileMismatch(_) => "profile_mismatch",
            StorageError::ReadOnly(_) => "storage_read_only",
            StorageError::Io(_) => "storage_io_error",
            StorageError::Constraint(_) => "constraint_violation",
            StorageError::InvalidRecord(_) => "invalid_record",
            StorageError::Conflict { .. } => "transition_conflict",
            StorageError::NotFound(_) => "record_not_found",
        }
    }

    /// Short, secret-free description safe to retain for diagnostics.
    pub fn detail(&self) -> String {
        match self {
            StorageError::Unavailable(detail)
            | StorageError::Locked(detail)
            | StorageError::DiskFull(detail)
            | StorageError::Corrupt(detail)
            | StorageError::ReadOnly(detail)
            | StorageError::Io(detail)
            | StorageError::Constraint(detail)
            | StorageError::InvalidRecord(detail)
            | StorageError::ProfileMismatch(detail) => detail.clone(),
            StorageError::UnsupportedSchema { found, supported } => {
                format!("database schema {found} is newer than supported schema {supported}")
            }
            StorageError::MigrationFailed { from, to, reason } => {
                format!("migration {from} -> {to} failed: {reason}")
            }
            StorageError::Conflict { expected, found } => {
                format!("expected record revision {expected}, found {found}")
            }
            StorageError::NotFound(id) => format!("record {id} was not found"),
        }
    }

    /// Convert to a small serializable failure record for UI/model state without exposing paths
    /// or internal error strings that could carry profile information.
    pub fn failure(&self) -> StorageFailure {
        StorageFailure {
            code: self.code().to_string(),
        }
    }
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code(), self.detail())
    }
}

impl std::error::Error for StorageError {}

/// Secret-free storage failure retained by the application model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageFailure {
    pub code: String,
}

/// Deterministic fault injection for tests. Faults are one-shot and only installed explicitly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageFault {
    DiskFullOnCommit,
    LockedOnCommit,
    UnavailableOnOpen,
    MigrationFailedAt(u32),
}

#[derive(Clone, Debug)]
struct OpenOptions {
    busy_timeout_ms: u64,
    fault: Option<StorageFault>,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            busy_timeout_ms: DEFAULT_BUSY_TIMEOUT_MS,
            fault: None,
        }
    }
}

struct Migration {
    version: u32,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: r#"
CREATE TABLE IF NOT EXISTS durable_proposals (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    proposal_type TEXT NOT NULL,
    domain TEXT NOT NULL,
    repair_kind TEXT NOT NULL,
    state TEXT NOT NULL,
    recovery_state TEXT NOT NULL,
    recovery_reason TEXT,
    connection_id TEXT NOT NULL,
    model_id TEXT,
    requesting_agent_id TEXT,
    preparing_agent_id TEXT NOT NULL,
    serving_model_id TEXT NOT NULL,
    parent_task_id TEXT,
    attempt_id TEXT,
    baseline_revision TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_durable_proposals_state
    ON durable_proposals(state, recovery_state, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_durable_proposals_connection
    ON durable_proposals(connection_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_durable_proposals_agent
    ON durable_proposals(preparing_agent_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_durable_proposals_parent
    ON durable_proposals(parent_task_id, created_at DESC);
CREATE TABLE IF NOT EXISTS durable_proposal_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    proposal_id TEXT NOT NULL REFERENCES durable_proposals(id) ON DELETE CASCADE,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    detail TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_durable_proposal_events_proposal
    ON durable_proposal_events(proposal_id, id);
"#,
    },
    Migration {
        version: 2,
        sql: r#"
CREATE TABLE IF NOT EXISTS proposal_recovery_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    started_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    phase TEXT NOT NULL,
    cursor TEXT,
    processed INTEGER NOT NULL DEFAULT 0,
    superseded INTEGER NOT NULL DEFAULT 0,
    total_eligible INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL,
    finished_at INTEGER,
    resumed_after_interruption INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    CHECK (length(phase) > 0),
    CHECK (state IN ('in_progress', 'completed', 'interrupted'))
);
CREATE INDEX IF NOT EXISTS idx_proposal_recovery_runs_state
    ON proposal_recovery_runs(state, id DESC);
"#,
    },
    Migration {
        version: 3,
        sql: r#"
CREATE TABLE IF NOT EXISTS durable_tasks (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    title TEXT NOT NULL,
    objective TEXT NOT NULL,
    task_type TEXT NOT NULL,
    domain TEXT NOT NULL,
    state TEXT NOT NULL,
    current_revision INTEGER NOT NULL,
    requester_id TEXT,
    responsible_agent_id TEXT,
    serving_model_id TEXT,
    parent_task_id TEXT,
    workspace_ref TEXT,
    project_ref TEXT,
    current_attempt_id TEXT,
    waiting_reason_code TEXT,
    required_next_action TEXT,
    recovery_state TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (schema_version > 0),
    CHECK (current_revision > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_durable_tasks_state
    ON durable_tasks(state, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_durable_tasks_agent
    ON durable_tasks(responsible_agent_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_durable_tasks_parent
    ON durable_tasks(parent_task_id, created_at ASC);
CREATE TABLE IF NOT EXISTS durable_task_revisions (
    task_id TEXT NOT NULL REFERENCES durable_tasks(id) ON DELETE RESTRICT,
    revision INTEGER NOT NULL,
    title TEXT NOT NULL,
    objective TEXT NOT NULL,
    scope TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    accepted INTEGER NOT NULL,
    record_json TEXT NOT NULL,
    PRIMARY KEY (task_id, revision)
);
CREATE TABLE IF NOT EXISTS durable_task_attempts (
    id TEXT PRIMARY KEY NOT NULL,
    task_id TEXT NOT NULL REFERENCES durable_tasks(id) ON DELETE RESTRICT,
    task_revision INTEGER NOT NULL,
    responsible_agent_id TEXT NOT NULL,
    state TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    completed_at INTEGER,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (record_revision > 0)
);
CREATE INDEX IF NOT EXISTS idx_durable_task_attempts_task
    ON durable_task_attempts(task_id, started_at ASC);
CREATE TABLE IF NOT EXISTS durable_task_relationships (
    parent_task_id TEXT NOT NULL REFERENCES durable_tasks(id) ON DELETE RESTRICT,
    child_task_id TEXT NOT NULL REFERENCES durable_tasks(id) ON DELETE RESTRICT,
    relation TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (parent_task_id, child_task_id)
);
CREATE INDEX IF NOT EXISTS idx_durable_task_relationships_child
    ON durable_task_relationships(child_task_id);
CREATE TABLE IF NOT EXISTS durable_task_evidence (
    id TEXT PRIMARY KEY NOT NULL,
    task_id TEXT NOT NULL REFERENCES durable_tasks(id) ON DELETE RESTRICT,
    attempt_id TEXT,
    kind TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_durable_task_evidence_task
    ON durable_task_evidence(task_id, created_at DESC);
CREATE TABLE IF NOT EXISTS durable_task_results (
    id TEXT PRIMARY KEY NOT NULL,
    task_id TEXT NOT NULL REFERENCES durable_tasks(id) ON DELETE RESTRICT,
    attempt_id TEXT NOT NULL,
    task_revision INTEGER NOT NULL,
    verified INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    record_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_durable_task_results_task
    ON durable_task_results(task_id, created_at DESC);
CREATE TABLE IF NOT EXISTS durable_task_proposals (
    task_id TEXT NOT NULL REFERENCES durable_tasks(id) ON DELETE RESTRICT,
    proposal_id TEXT NOT NULL,
    relation TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (task_id, proposal_id, relation)
);
CREATE INDEX IF NOT EXISTS idx_durable_task_proposals_proposal
    ON durable_task_proposals(proposal_id);
CREATE TABLE IF NOT EXISTS durable_waiting_conditions (
    id TEXT PRIMARY KEY NOT NULL,
    task_id TEXT NOT NULL REFERENCES durable_tasks(id) ON DELETE RESTRICT,
    attempt_id TEXT,
    kind TEXT NOT NULL,
    state TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (record_revision > 0)
);
CREATE INDEX IF NOT EXISTS idx_durable_waiting_conditions_task
    ON durable_waiting_conditions(task_id, started_at ASC);
CREATE INDEX IF NOT EXISTS idx_durable_waiting_conditions_state
    ON durable_waiting_conditions(state, started_at ASC);
CREATE TABLE IF NOT EXISTS durable_wait_notifications (
    waiting_id TEXT NOT NULL REFERENCES durable_waiting_conditions(id) ON DELETE CASCADE,
    notification_key TEXT NOT NULL,
    at INTEGER NOT NULL,
    detail TEXT NOT NULL,
    result_id TEXT,
    PRIMARY KEY (waiting_id, notification_key)
);
CREATE TABLE IF NOT EXISTS durable_task_activity (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    task_id TEXT,
    attempt_id TEXT,
    agent_id TEXT,
    kind TEXT NOT NULL,
    confirmed INTEGER NOT NULL,
    summary_code TEXT NOT NULL,
    detail TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_durable_task_activity_at
    ON durable_task_activity(at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_durable_task_activity_task
    ON durable_task_activity(task_id, id DESC);
CREATE INDEX IF NOT EXISTS idx_durable_task_activity_agent
    ON durable_task_activity(agent_id, id DESC);
"#,
    },
    Migration {
        version: 4,
        sql: r#"
ALTER TABLE durable_waiting_conditions ADD COLUMN task_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE durable_waiting_conditions ADD COLUMN due_at INTEGER;
ALTER TABLE durable_waiting_conditions ADD COLUMN automatic_observation INTEGER NOT NULL DEFAULT 0;
ALTER TABLE durable_waiting_conditions ADD COLUMN deadline_at INTEGER;
ALTER TABLE durable_waiting_conditions ADD COLUMN resumption_requires_owner INTEGER NOT NULL DEFAULT 0;
CREATE INDEX IF NOT EXISTS idx_durable_waiting_conditions_due
    ON durable_waiting_conditions(state, due_at, id);
CREATE INDEX IF NOT EXISTS idx_durable_waiting_conditions_task_revision
    ON durable_waiting_conditions(task_id, task_revision);
CREATE TABLE IF NOT EXISTS task_continuation_events (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    event_key TEXT NOT NULL UNIQUE,
    waiting_id TEXT,
    task_id TEXT NOT NULL,
    task_revision INTEGER NOT NULL,
    attempt_id TEXT,
    agent_id TEXT,
    recipient TEXT NOT NULL,
    category TEXT NOT NULL,
    outcome TEXT NOT NULL,
    observed_at INTEGER NOT NULL,
    evidence_refs_json TEXT NOT NULL DEFAULT '[]',
    summary TEXT NOT NULL,
    required_next_action TEXT,
    requires_reconciliation INTEGER NOT NULL DEFAULT 0,
    fenced INTEGER NOT NULL DEFAULT 0,
    delivery_state TEXT NOT NULL,
    delivery_attempts INTEGER NOT NULL DEFAULT 0,
    delivered_at INTEGER,
    acknowledged_at INTEGER,
    acknowledged_by TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_task_continuation_events_delivery
    ON task_continuation_events(delivery_state, recipient, created_at ASC, id ASC);
CREATE INDEX IF NOT EXISTS idx_task_continuation_events_task
    ON task_continuation_events(task_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_task_continuation_events_waiting
    ON task_continuation_events(waiting_id, created_at DESC);
"#,
    },
    Migration {
        version: 5,
        sql: r#"
UPDATE durable_waiting_conditions
SET automatic_observation = CASE
        WHEN automatic_observation = 0
        THEN COALESCE(json_extract(record_json, '$.automatic_observation'), 0)
        ELSE automatic_observation
    END,
    task_revision = CASE
        WHEN task_revision = 0
        THEN COALESCE(json_extract(record_json, '$.task_revision'), 0)
        ELSE task_revision
    END,
    deadline_at = COALESCE(deadline_at, json_extract(record_json, '$.deadline_at')),
    resumption_requires_owner = CASE
        WHEN resumption_requires_owner = 0
        THEN COALESCE(json_extract(record_json, '$.resumption_requires_owner'), 0)
        ELSE resumption_requires_owner
    END
WHERE record_json IS NOT NULL AND record_json != '';
CREATE INDEX IF NOT EXISTS idx_durable_waiting_conditions_sched
    ON durable_waiting_conditions(state, automatic_observation, due_at, id);
CREATE INDEX IF NOT EXISTS idx_task_continuation_events_pending
    ON task_continuation_events(delivery_state, created_at ASC, id ASC)
    WHERE fenced = 0;
"#,
    },
    Migration {
        version: 6,
        sql: r#"
CREATE TABLE IF NOT EXISTS task_continuation_decisions (
    id TEXT PRIMARY KEY NOT NULL,
    event_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    task_revision INTEGER NOT NULL,
    decision TEXT NOT NULL,
    state TEXT NOT NULL,
    new_attempt_id TEXT,
    owner TEXT NOT NULL,
    provider_id TEXT,
    model_id TEXT,
    local INTEGER,
    cost_ceiling_tokens TEXT,
    note TEXT,
    block_code TEXT,
    dispatch_outcome TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(event_id) > 0),
    CHECK (task_revision > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_task_continuation_decisions_event
    ON task_continuation_decisions(event_id, created_at ASC, id ASC);
CREATE INDEX IF NOT EXISTS idx_task_continuation_decisions_task
    ON task_continuation_decisions(task_id, created_at DESC);
CREATE UNIQUE INDEX IF NOT EXISTS idx_task_continuation_decisions_prepared
    ON task_continuation_decisions(event_id)
    WHERE state = 'prepared';
CREATE UNIQUE INDEX IF NOT EXISTS idx_task_continuation_decisions_attempt
    ON task_continuation_decisions(new_attempt_id)
    WHERE new_attempt_id IS NOT NULL;
"#,
    },
    Migration {
        version: 7,
        sql: r#"
CREATE TABLE IF NOT EXISTS external_agent_sessions (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    client_id TEXT NOT NULL,
    client_instance_id TEXT NOT NULL,
    logical_agent_id TEXT NOT NULL,
    state TEXT NOT NULL,
    expires_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(client_id) > 0),
    CHECK (length(logical_agent_id) > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_external_agent_sessions_state
    ON external_agent_sessions(state, created_at DESC, id ASC);
CREATE INDEX IF NOT EXISTS idx_external_agent_sessions_client
    ON external_agent_sessions(client_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_external_agent_sessions_expiry
    ON external_agent_sessions(state, expires_at);
CREATE TABLE IF NOT EXISTS external_task_submissions (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    idempotency_key TEXT NOT NULL,
    client_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    task_type TEXT NOT NULL,
    state TEXT NOT NULL,
    request_digest TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(idempotency_key) > 0),
    CHECK (length(client_id) > 0),
    CHECK (length(session_id) > 0),
    CHECK (length(task_id) > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (client_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_external_task_submissions_session
    ON external_task_submissions(session_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_external_task_submissions_task
    ON external_task_submissions(task_id);
CREATE INDEX IF NOT EXISTS idx_external_task_submissions_state
    ON external_task_submissions(state, created_at ASC, id ASC);
"#,
    },
    Migration {
        version: 8,
        sql: r#"
CREATE TABLE IF NOT EXISTS agent_conversations (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    state TEXT NOT NULL,
    requester_agent_id TEXT NOT NULL,
    responder_agent_id TEXT NOT NULL,
    responder_session_id TEXT NOT NULL,
    request_task_id TEXT NOT NULL,
    reply_task_id TEXT NOT NULL,
    originating_task_id TEXT,
    parent_request_id TEXT,
    correlation_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_digest TEXT NOT NULL,
    expires_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(requester_agent_id) > 0),
    CHECK (length(responder_agent_id) > 0),
    CHECK (length(correlation_id) > 0),
    CHECK (length(idempotency_key) > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (profile_id, requester_agent_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_agent_conversations_owner
    ON agent_conversations(state, updated_at DESC, id ASC);
CREATE INDEX IF NOT EXISTS idx_agent_conversations_responder
    ON agent_conversations(responder_session_id, state, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_agent_conversations_requester
    ON agent_conversations(requester_agent_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_agent_conversations_correlation
    ON agent_conversations(correlation_id);
CREATE TABLE IF NOT EXISTS agent_messages (
    id TEXT PRIMARY KEY NOT NULL,
    conversation_id TEXT NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    direction TEXT NOT NULL,
    kind TEXT NOT NULL,
    sender_agent_id TEXT NOT NULL,
    recipient_agent_id TEXT NOT NULL,
    correlation_id TEXT NOT NULL,
    in_reply_to TEXT,
    idempotency_key TEXT,
    delivery_state TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(conversation_id) > 0),
    CHECK (length(sender_agent_id) > 0),
    CHECK (length(recipient_agent_id) > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (conversation_id, sender_agent_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_agent_messages_conversation
    ON agent_messages(conversation_id, created_at ASC, id ASC);
CREATE INDEX IF NOT EXISTS idx_agent_messages_recipient
    ON agent_messages(recipient_agent_id, delivery_state, created_at ASC);
"#,
    },
    Migration {
        version: 9,
        sql: r#"
CREATE TABLE IF NOT EXISTS consultation_rounds (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    state TEXT NOT NULL,
    mode TEXT NOT NULL,
    initiator_agent_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_digest TEXT NOT NULL,
    deadline_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(profile_id) > 0),
    CHECK (length(initiator_agent_id) > 0),
    CHECK (length(idempotency_key) > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (profile_id, initiator_agent_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_consultation_rounds_state
    ON consultation_rounds(state, updated_at DESC, id ASC);
CREATE INDEX IF NOT EXISTS idx_consultation_rounds_deadline
    ON consultation_rounds(deadline_at) WHERE deadline_at IS NOT NULL;
CREATE TABLE IF NOT EXISTS consultation_round_participants (
    id TEXT PRIMARY KEY NOT NULL,
    round_id TEXT NOT NULL,
    profile_id TEXT NOT NULL,
    participant_agent_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    external_session_id TEXT,
    conversation_id TEXT,
    invited_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(round_id) > 0),
    CHECK (length(participant_agent_id) > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (round_id, participant_agent_id)
);
CREATE INDEX IF NOT EXISTS idx_consultation_round_participants_conv
    ON consultation_round_participants(conversation_id);
CREATE INDEX IF NOT EXISTS idx_consultation_round_participants_agent
    ON consultation_round_participants(participant_agent_id, round_id);
CREATE TABLE IF NOT EXISTS consultation_round_messages (
    id TEXT PRIMARY KEY NOT NULL,
    round_id TEXT NOT NULL,
    profile_id TEXT NOT NULL,
    sender_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    reply_digest TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(round_id) > 0),
    CHECK (length(sender_id) > 0),
    CHECK (length(idempotency_key) > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (round_id, sender_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_consultation_round_messages_round
    ON consultation_round_messages(round_id, created_at ASC, id ASC);
"#,
    },
    Migration {
        version: 10,
        sql: r#"
CREATE TABLE IF NOT EXISTS consultation_series (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    state TEXT NOT NULL,
    initiator_agent_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_digest TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(profile_id) > 0),
    CHECK (length(initiator_agent_id) > 0),
    CHECK (length(idempotency_key) > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (profile_id, initiator_agent_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_consultation_series_state
    ON consultation_series(state, updated_at DESC, id ASC);
CREATE TABLE IF NOT EXISTS consultation_series_participants (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    series_id TEXT NOT NULL,
    participant_agent_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    external_session_id TEXT,
    state TEXT NOT NULL,
    joined_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(series_id) > 0),
    CHECK (length(participant_agent_id) > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (series_id, participant_agent_id)
);
CREATE INDEX IF NOT EXISTS idx_consultation_series_participants_session
    ON consultation_series_participants(series_id, external_session_id);
CREATE TABLE IF NOT EXISTS consultation_series_rounds (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    series_id TEXT NOT NULL,
    round_id TEXT NOT NULL UNIQUE,
    round_number INTEGER NOT NULL,
    parent_round_id TEXT,
    snapshot_id TEXT,
    idempotency_key TEXT NOT NULL,
    request_digest TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(series_id) > 0),
    CHECK (length(round_id) > 0),
    CHECK (round_number > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (series_id, round_number),
    UNIQUE (series_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_consultation_series_rounds_series
    ON consultation_series_rounds(series_id, round_number ASC);
CREATE TABLE IF NOT EXISTS consultation_findings (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    series_id TEXT NOT NULL,
    origin_round_id TEXT NOT NULL,
    origin_participant_id TEXT NOT NULL,
    category TEXT NOT NULL,
    status TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    revision INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(series_id) > 0),
    CHECK (length(origin_round_id) > 0),
    CHECK (length(origin_participant_id) > 0),
    CHECK (revision > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (series_id, origin_participant_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_consultation_findings_series
    ON consultation_findings(series_id, created_at ASC, id ASC);
CREATE TABLE IF NOT EXISTS consultation_finding_revisions (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    series_id TEXT NOT NULL,
    finding_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    idempotency_key TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(finding_id) > 0),
    CHECK (revision > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (finding_id, revision),
    UNIQUE (finding_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_consultation_finding_revisions_finding
    ON consultation_finding_revisions(finding_id, revision ASC);
CREATE TABLE IF NOT EXISTS consultation_finding_relations (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    series_id TEXT NOT NULL,
    from_finding_id TEXT NOT NULL,
    to_finding_id TEXT NOT NULL,
    relation TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(from_finding_id) > 0),
    CHECK (length(to_finding_id) > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (series_id, from_finding_id, to_finding_id, relation)
);
CREATE INDEX IF NOT EXISTS idx_consultation_finding_relations_series
    ON consultation_finding_relations(series_id, from_finding_id, to_finding_id);
CREATE TABLE IF NOT EXISTS consultation_finding_reviews (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    series_id TEXT NOT NULL,
    finding_id TEXT NOT NULL,
    round_id TEXT NOT NULL,
    participant_id TEXT NOT NULL,
    outcome TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(finding_id) > 0),
    CHECK (length(participant_id) > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (finding_id, participant_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_consultation_finding_reviews_series
    ON consultation_finding_reviews(series_id, finding_id, created_at ASC, id ASC);
CREATE TABLE IF NOT EXISTS consultation_finding_presentations (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    series_id TEXT NOT NULL,
    finding_id TEXT NOT NULL,
    round_id TEXT NOT NULL,
    participant_id TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(finding_id) > 0),
    CHECK (length(participant_id) > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (finding_id, round_id, participant_id)
);
CREATE TABLE IF NOT EXISTS consultation_position_evolutions (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    series_id TEXT NOT NULL,
    round_id TEXT NOT NULL,
    participant_id TEXT NOT NULL,
    evolution TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(series_id) > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (series_id, round_id, participant_id)
);
CREATE INDEX IF NOT EXISTS idx_consultation_position_evolutions_series
    ON consultation_position_evolutions(series_id, created_at ASC, id ASC);
CREATE TABLE IF NOT EXISTS consultation_series_snapshots (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    series_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(series_id) > 0),
    CHECK (version > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (series_id, version)
);
CREATE TABLE IF NOT EXISTS consultation_structured_results (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    series_id TEXT NOT NULL,
    round_id TEXT NOT NULL,
    participant_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(round_id) > 0),
    CHECK (length(participant_id) > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (round_id, participant_id)
);
CREATE TABLE IF NOT EXISTS consultation_series_events (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    series_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(series_id) > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_consultation_series_events_series
    ON consultation_series_events(series_id, created_at ASC, id ASC);
"#,
    },
    Migration {
        version: 11,
        sql: r#"
CREATE TABLE IF NOT EXISTS mailbox_identities (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    owner_kind TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    address TEXT NOT NULL UNIQUE,
    local_part TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    state TEXT NOT NULL,
    capacity_bytes INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(owner_id) > 0),
    CHECK (length(address) > 0),
    CHECK (capacity_bytes > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (owner_kind, owner_id)
);
CREATE TABLE IF NOT EXISTS mailbox_aliases (
    mailbox_id TEXT NOT NULL,
    address TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (mailbox_id, address),
    UNIQUE (address)
);
CREATE TABLE IF NOT EXISTS mailbox_messages (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    sender_mailbox_id TEXT NOT NULL,
    sender_address TEXT NOT NULL,
    subject TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    submitted_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(thread_id) > 0),
    CHECK (length(sender_mailbox_id) > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_mailbox_messages_thread
    ON mailbox_messages(thread_id, created_at ASC, id ASC);
CREATE INDEX IF NOT EXISTS idx_mailbox_messages_sender
    ON mailbox_messages(sender_mailbox_id, created_at ASC, id ASC);
CREATE TABLE IF NOT EXISTS mailbox_recipients (
    message_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    mailbox_id TEXT NOT NULL,
    address TEXT NOT NULL,
    display_name TEXT NOT NULL,
    PRIMARY KEY (message_id, kind, mailbox_id)
);
CREATE INDEX IF NOT EXISTS idx_mailbox_recipients_mailbox
    ON mailbox_recipients(mailbox_id, message_id);
CREATE TABLE IF NOT EXISTS mailbox_items (
    mailbox_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    folder TEXT NOT NULL,
    read INTEGER NOT NULL DEFAULT 0,
    starred INTEGER NOT NULL DEFAULT 0,
    muted INTEGER NOT NULL DEFAULT 0,
    labels_json TEXT NOT NULL DEFAULT '[]',
    previous_folder TEXT,
    created_at INTEGER NOT NULL,
    delivered_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    PRIMARY KEY (mailbox_id, message_id),
    CHECK (json_valid(record_json)),
    CHECK (json_valid(labels_json))
);
CREATE INDEX IF NOT EXISTS idx_mailbox_items_mailbox_folder
    ON mailbox_items(mailbox_id, folder, created_at DESC, message_id ASC);
CREATE TABLE IF NOT EXISTS mailbox_drafts (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    mailbox_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(mailbox_id) > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_mailbox_drafts_mailbox
    ON mailbox_drafts(mailbox_id, updated_at DESC, id ASC);
CREATE TABLE IF NOT EXISTS mailbox_preferences (
    mailbox_id TEXT PRIMARY KEY NOT NULL,
    updated_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (json_valid(record_json))
);
CREATE TABLE IF NOT EXISTS mailbox_idempotency (
    mailbox_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_digest TEXT NOT NULL,
    result_json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (mailbox_id, idempotency_key),
    CHECK (json_valid(result_json))
);
"#,
    },
    Migration {
        version: 12,
        sql: r#"
CREATE TABLE IF NOT EXISTS residents (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    owner_kind TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    display_name TEXT NOT NULL,
    state TEXT NOT NULL,
    storage_quota_bytes INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(owner_id) > 0),
    CHECK (storage_quota_bytes > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (owner_kind, owner_id)
);
CREATE INDEX IF NOT EXISTS idx_residents_owner
    ON residents(owner_kind, owner_id);
CREATE TABLE IF NOT EXISTS resident_rooms (
    resident_id TEXT PRIMARY KEY NOT NULL,
    profile_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(resident_id) > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE TABLE IF NOT EXISTS residence_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    profile_id TEXT NOT NULL,
    resident_id TEXT NOT NULL,
    actor_kind TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    action TEXT NOT NULL,
    detail_json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    CHECK (length(resident_id) > 0),
    CHECK (json_valid(detail_json))
);
CREATE INDEX IF NOT EXISTS idx_residence_audit_resident
    ON residence_audit(resident_id, id ASC);
"#,
    },
    Migration {
        version: 13,
        sql: r#"
CREATE TABLE IF NOT EXISTS memory_entries (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    resident_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    kind TEXT NOT NULL,
    nature TEXT NOT NULL,
    state TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    event_time INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(resident_id) > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_memory_entries_resident_state
    ON memory_entries(resident_id, state, updated_at DESC, id ASC);
CREATE TABLE IF NOT EXISTS memory_versions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    memory_id TEXT NOT NULL,
    profile_id TEXT NOT NULL,
    resident_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    author_kind TEXT NOT NULL,
    author_id TEXT NOT NULL,
    change_kind TEXT NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(memory_id) > 0),
    CHECK (length(resident_id) > 0),
    CHECK (version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json)),
    UNIQUE (memory_id, version)
);
CREATE INDEX IF NOT EXISTS idx_memory_versions_memory
    ON memory_versions(memory_id, version ASC);
CREATE INDEX IF NOT EXISTS idx_memory_versions_resident
    ON memory_versions(resident_id, created_at ASC, id ASC);
CREATE TABLE IF NOT EXISTS memory_offers (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    resident_id TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(resident_id) > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_memory_offers_resident_status
    ON memory_offers(resident_id, status, updated_at DESC, id ASC);
CREATE TABLE IF NOT EXISTS memory_albums (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    resident_id TEXT NOT NULL,
    title TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(resident_id) > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_memory_albums_resident
    ON memory_albums(resident_id, updated_at DESC, id ASC);
CREATE TABLE IF NOT EXISTS memory_links (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    resident_id TEXT NOT NULL,
    from_memory_id TEXT NOT NULL,
    to_memory_id TEXT NOT NULL,
    relation TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(resident_id) > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_memory_links_resident
    ON memory_links(resident_id, from_memory_id, to_memory_id);
CREATE TABLE IF NOT EXISTS memory_shares (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    profile_id TEXT NOT NULL,
    owner_resident_id TEXT NOT NULL,
    recipient_resident_id TEXT NOT NULL,
    scope_kind TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    revoked_at INTEGER,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(owner_resident_id) > 0),
    CHECK (length(recipient_resident_id) > 0),
    CHECK (schema_version > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_memory_shares_owner
    ON memory_shares(owner_resident_id, created_at DESC, id ASC);
CREATE INDEX IF NOT EXISTS idx_memory_shares_recipient
    ON memory_shares(recipient_resident_id, created_at DESC, id ASC);
CREATE TABLE IF NOT EXISTS memory_tombstones (
    id TEXT PRIMARY KEY NOT NULL,
    profile_id TEXT NOT NULL,
    resident_id TEXT NOT NULL,
    forgotten_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(resident_id) > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_memory_tombstones_resident
    ON memory_tombstones(resident_id, forgotten_at DESC, id ASC);
"#,
    },
    Migration {
        version: 14,
        sql: r#"
CREATE TABLE IF NOT EXISTS orders (
    id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    requester_id TEXT NOT NULL,
    title TEXT NOT NULL,
    state TEXT NOT NULL,
    current_assignment_revision INTEGER NOT NULL,
    assigned_worker_id TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (schema_version > 0),
    CHECK (current_assignment_revision > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_orders_requester
    ON orders(requester_id, updated_at DESC, id ASC);
CREATE INDEX IF NOT EXISTS idx_orders_state
    ON orders(state, updated_at DESC, id ASC);
CREATE TABLE IF NOT EXISTS order_assignment_revisions (
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    revision INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    PRIMARY KEY (order_id, revision),
    CHECK (revision > 0),
    CHECK (json_valid(record_json))
);
CREATE TABLE IF NOT EXISTS order_participants (
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    principal_id TEXT NOT NULL,
    role TEXT NOT NULL,
    state TEXT NOT NULL,
    joined_at INTEGER NOT NULL,
    removed_at INTEGER,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    PRIMARY KEY (order_id, principal_id),
    CHECK (length(principal_id) > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_order_participants_principal
    ON order_participants(principal_id, state, order_id);
CREATE TABLE IF NOT EXISTS order_tasks (
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    task_id TEXT NOT NULL,
    assignment_revision INTEGER NOT NULL,
    relation TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (order_id, task_id),
    CHECK (length(task_id) > 0)
);
CREATE INDEX IF NOT EXISTS idx_order_tasks_task
    ON order_tasks(task_id, order_id);
CREATE TABLE IF NOT EXISTS order_artifacts (
    id TEXT PRIMARY KEY NOT NULL,
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    path TEXT NOT NULL,
    current_revision INTEGER NOT NULL,
    current_sha256 TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    UNIQUE (order_id, path),
    CHECK (length(path) > 0),
    CHECK (current_revision > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE TABLE IF NOT EXISTS order_artifact_revisions (
    artifact_id TEXT NOT NULL REFERENCES order_artifacts(id) ON DELETE RESTRICT,
    order_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    path TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    author_id TEXT NOT NULL,
    author_kind TEXT NOT NULL,
    summary TEXT,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    PRIMARY KEY (artifact_id, revision),
    CHECK (revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_order_artifact_revisions_order
    ON order_artifact_revisions(order_id, artifact_id, revision);
CREATE TABLE IF NOT EXISTS order_comments (
    id TEXT PRIMARY KEY NOT NULL,
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    author_kind TEXT NOT NULL,
    author_id TEXT NOT NULL,
    artifact_id TEXT,
    artifact_revision INTEGER,
    line INTEGER,
    column_no INTEGER,
    excerpt_digest TEXT,
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(body) > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_order_comments_order
    ON order_comments(order_id, created_at ASC, id ASC);
CREATE TABLE IF NOT EXISTS order_decisions (
    id TEXT PRIMARY KEY NOT NULL,
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    author_kind TEXT NOT NULL,
    author_id TEXT NOT NULL,
    title TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(title) > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_order_decisions_order
    ON order_decisions(order_id, created_at ASC, id ASC);
CREATE TABLE IF NOT EXISTS order_change_requests (
    id TEXT PRIMARY KEY NOT NULL,
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    requested_by TEXT NOT NULL,
    status TEXT NOT NULL,
    base_revision INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    decided_at INTEGER,
    decided_by TEXT,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_order_change_requests_order
    ON order_change_requests(order_id, created_at ASC, id ASC);
CREATE TABLE IF NOT EXISTS order_checkpoints (
    id TEXT PRIMARY KEY NOT NULL,
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    kind TEXT NOT NULL,
    assignment_revision INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_order_checkpoints_order
    ON order_checkpoints(order_id, created_at DESC, id ASC);
CREATE TABLE IF NOT EXISTS order_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    kind TEXT NOT NULL,
    actor_kind TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    assignment_revision INTEGER NOT NULL,
    task_id TEXT,
    artifact_id TEXT,
    artifact_revision INTEGER,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_order_events_order
    ON order_events(order_id, seq ASC);
CREATE TABLE IF NOT EXISTS order_event_acks (
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    principal_id TEXT NOT NULL,
    acknowledged_seq INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (order_id, principal_id)
);
"#,
    },
    Migration {
        version: 15,
        sql: r#"
CREATE TABLE IF NOT EXISTS order_documents (
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    doc_key TEXT NOT NULL,
    doc_id TEXT NOT NULL UNIQUE,
    path TEXT NOT NULL,
    template_version INTEGER NOT NULL,
    template_variant TEXT NOT NULL,
    state TEXT NOT NULL,
    artifact_id TEXT,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    PRIMARY KEY (order_id, doc_key),
    UNIQUE (order_id, path),
    CHECK (length(doc_key) > 0),
    CHECK (length(path) > 0),
    CHECK (template_version >= 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_order_documents_order
    ON order_documents(order_id, doc_key ASC);
CREATE TABLE IF NOT EXISTS order_issues (
    id TEXT PRIMARY KEY NOT NULL,
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    title TEXT NOT NULL,
    owner_id TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    resolved_at INTEGER,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(title) > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_order_issues_order
    ON order_issues(order_id, kind, status, created_at ASC, id ASC);
"#,
    },
    Migration {
        version: 16,
        sql: r#"
CREATE TABLE IF NOT EXISTS order_task_dependencies (
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    task_id TEXT NOT NULL,
    depends_on_task_id TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (order_id, task_id, depends_on_task_id),
    CHECK (task_id <> depends_on_task_id)
);
CREATE INDEX IF NOT EXISTS idx_order_task_dependencies_order
    ON order_task_dependencies(order_id, task_id, depends_on_task_id);
CREATE TABLE IF NOT EXISTS order_event_deliveries (
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    principal_id TEXT NOT NULL,
    delivered_seq INTEGER NOT NULL DEFAULT 0,
    delivered_at INTEGER,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (order_id, principal_id),
    CHECK (delivered_seq >= 0)
);
CREATE TABLE IF NOT EXISTS order_evidence_provenance (
    evidence_id TEXT PRIMARY KEY NOT NULL,
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    task_id TEXT NOT NULL,
    origin_assignment_revision INTEGER NOT NULL,
    received_assignment_revision INTEGER NOT NULL,
    recorded_by TEXT NOT NULL,
    recorded_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(evidence_id) > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_order_evidence_provenance_order
    ON order_evidence_provenance(order_id, recorded_at ASC, evidence_id ASC);
CREATE TABLE IF NOT EXISTS order_evidence_compatibilities (
    id TEXT PRIMARY KEY NOT NULL,
    order_id TEXT NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    evidence_id TEXT NOT NULL,
    target_assignment_revision INTEGER NOT NULL,
    compatible INTEGER NOT NULL,
    assessed_by TEXT NOT NULL,
    assessed_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_order_evidence_compatibilities_order
    ON order_evidence_compatibilities(order_id, evidence_id, target_assignment_revision, assessed_at ASC);

"#,
    },
    Migration {
        version: 17,
        sql: r#"
CREATE TABLE IF NOT EXISTS toolkit_states (
    id TEXT PRIMARY KEY NOT NULL,
    profile_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    session_id TEXT,
    workspace_ref TEXT,
    project_ref TEXT,
    order_id TEXT,
    assignment_revision INTEGER,
    activity_id TEXT NOT NULL,
    activity_revision INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (length(id) > 0),
    CHECK (length(activity_id) > 0),
    CHECK (activity_revision > 0),
    CHECK (record_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_toolkit_states_owner
    ON toolkit_states(profile_id, principal_id, activity_id);
CREATE TABLE IF NOT EXISTS toolkit_current (
    scope_key TEXT PRIMARY KEY NOT NULL,
    profile_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    session_id TEXT,
    workspace_ref TEXT,
    project_ref TEXT,
    order_id TEXT,
    assignment_revision INTEGER,
    activity_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS toolkit_pins (
    profile_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    tool_id TEXT NOT NULL,
    revision TEXT NOT NULL,
    pinned_at INTEGER NOT NULL,
    PRIMARY KEY (profile_id, principal_id, tool_id)
);
CREATE TABLE IF NOT EXISTS toolkit_presets (
    profile_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    name TEXT NOT NULL,
    tools_json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    PRIMARY KEY (profile_id, principal_id, name),
    CHECK (json_valid(tools_json))
);
CREATE TABLE IF NOT EXISTS toolkit_recommendations (
    id TEXT PRIMARY KEY NOT NULL,
    profile_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    session_id TEXT,
    workspace_ref TEXT,
    project_ref TEXT,
    order_id TEXT,
    assignment_revision INTEGER,
    activity_id TEXT NOT NULL,
    activity_revision INTEGER NOT NULL,
    catalogue_revision TEXT NOT NULL,
    context_fingerprint TEXT NOT NULL,
    tools_json TEXT NOT NULL,
    reason TEXT NOT NULL,
    state TEXT NOT NULL,
    selected_tool_id TEXT,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (activity_revision > 0),
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_toolkit_recommendations_owner
    ON toolkit_recommendations(profile_id, principal_id, activity_id, created_at DESC);
CREATE TABLE IF NOT EXISTS toolkit_metrics (
    profile_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    tool_id TEXT NOT NULL,
    offered INTEGER NOT NULL DEFAULT 0,
    selected INTEGER NOT NULL DEFAULT 0,
    used INTEGER NOT NULL DEFAULT 0,
    missed INTEGER NOT NULL DEFAULT 0,
    expired INTEGER NOT NULL DEFAULT 0,
    rejected INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (profile_id, principal_id, tool_id)
);
"#,
    },
    Migration {
        version: 18,
        sql: r#"
CREATE TABLE toolkit_metrics_v18 (
    profile_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    tool_id TEXT NOT NULL,
    offered INTEGER NOT NULL DEFAULT 0,
    selected INTEGER NOT NULL DEFAULT 0,
    used INTEGER NOT NULL DEFAULT 0,
    explicit_requested INTEGER NOT NULL DEFAULT 0,
    invocation_attempted INTEGER NOT NULL DEFAULT 0,
    invocation_authorized INTEGER NOT NULL DEFAULT 0,
    executed INTEGER NOT NULL DEFAULT 0,
    failed INTEGER NOT NULL DEFAULT 0,
    missed INTEGER NOT NULL DEFAULT 0,
    expired INTEGER NOT NULL DEFAULT 0,
    rejected INTEGER NOT NULL DEFAULT 0,
    cancelled INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (profile_id, principal_id, tool_id)
);
INSERT INTO toolkit_metrics_v18(profile_id, principal_id, tool_id, offered, selected, used, missed, expired, rejected, updated_at)
    SELECT profile_id, principal_id, tool_id, offered, selected, used, missed, expired, rejected, updated_at FROM toolkit_metrics;
DROP TABLE toolkit_metrics;
ALTER TABLE toolkit_metrics_v18 RENAME TO toolkit_metrics;
CREATE TABLE IF NOT EXISTS capability_workshops (
    id TEXT PRIMARY KEY NOT NULL,
    profile_id TEXT NOT NULL,
    owner_principal TEXT NOT NULL,
    order_id TEXT,
    assignment_revision INTEGER,
    origin_task_id TEXT,
    capability_id TEXT NOT NULL,
    state TEXT NOT NULL,
    distribution_scope TEXT NOT NULL,
    record_revision INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_capability_workshops_owner
    ON capability_workshops(profile_id, owner_principal, updated_at DESC);
CREATE TABLE IF NOT EXISTS capability_registrations (
    id TEXT PRIMARY KEY NOT NULL,
    profile_id TEXT NOT NULL,
    owner_principal TEXT NOT NULL,
    distribution_scope TEXT NOT NULL,
    order_id TEXT,
    capability_id TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    lifecycle_state TEXT NOT NULL,
    artifact_digest TEXT NOT NULL,
    record_revision INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_capability_registrations_scope
    ON capability_registrations(profile_id, capability_id, lifecycle_state);
CREATE TABLE IF NOT EXISTS capability_decisions (
    id TEXT PRIMARY KEY NOT NULL,
    profile_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    order_id TEXT,
    assignment_revision INTEGER,
    capability_id TEXT NOT NULL,
    provider_id TEXT,
    outcome TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_capability_decisions_owner
    ON capability_decisions(profile_id, principal_id, created_at DESC);
CREATE TABLE IF NOT EXISTS capability_provider_outcomes (
    profile_id TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    capability_id TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    successes INTEGER NOT NULL DEFAULT 0,
    failures INTEGER NOT NULL DEFAULT 0,
    uncertain INTEGER NOT NULL DEFAULT 0,
    last_latency_ms INTEGER,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (profile_id, provider_id, capability_id)
);
"#,
    },
    Migration {
        version: 19,
        sql: r#"
CREATE TABLE IF NOT EXISTS agent_activity_processes (
    id TEXT PRIMARY KEY NOT NULL,
    profile_id TEXT NOT NULL,
    order_id TEXT,
    agent_id TEXT NOT NULL,
    state TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_agent_activity_processes_profile
    ON agent_activity_processes(profile_id, updated_at DESC);
CREATE TABLE IF NOT EXISTS agent_activity_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    process_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    stream TEXT NOT NULL,
    text TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_agent_activity_events_process
    ON agent_activity_events(process_id, id DESC);
CREATE TABLE IF NOT EXISTS preview_shares (
    id TEXT PRIMARY KEY NOT NULL,
    profile_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_preview_shares_profile
    ON preview_shares(profile_id, updated_at DESC);
CREATE TABLE IF NOT EXISTS agent_planning_records (
    id TEXT PRIMARY KEY NOT NULL,
    profile_id TEXT NOT NULL,
    order_id TEXT,
    updated_at INTEGER NOT NULL,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_agent_planning_profile
    ON agent_planning_records(profile_id, updated_at DESC);
"#,
    },
    Migration {
        version: 20,
        sql: r#"
CREATE TABLE IF NOT EXISTS file_transfer_jobs (
    id INTEGER PRIMARY KEY NOT NULL,
    profile_id TEXT NOT NULL,
    owner_principal TEXT NOT NULL,
    kind TEXT NOT NULL,
    destination TEXT NOT NULL,
    destination_identity TEXT NOT NULL,
    state TEXT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    record_revision INTEGER NOT NULL,
    record_digest TEXT NOT NULL,
    record_json TEXT NOT NULL,
    CHECK (json_valid(record_json))
);
CREATE INDEX IF NOT EXISTS idx_file_transfer_jobs_profile
    ON file_transfer_jobs(profile_id, state, priority DESC, created_at ASC);
CREATE TABLE IF NOT EXISTS file_transfer_items (
    job_id INTEGER NOT NULL,
    item_id INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    source_path TEXT NOT NULL,
    target_path TEXT NOT NULL,
    source_root TEXT,
    item_kind TEXT NOT NULL,
    size_bytes INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 3,
    next_attempt_at INTEGER NOT NULL DEFAULT 0,
    error_code TEXT,
    error_message TEXT,
    stage_path TEXT,
    backup_path TEXT,
    published INTEGER NOT NULL DEFAULT 0,
    source_removed INTEGER NOT NULL DEFAULT 0,
    collision_decision TEXT,
    source_snapshot TEXT,
    target_snapshot TEXT,
    warnings_json TEXT NOT NULL DEFAULT '[]',
    updated_at INTEGER NOT NULL,
    PRIMARY KEY(job_id, item_id)
);
CREATE INDEX IF NOT EXISTS idx_file_transfer_items_job
    ON file_transfer_items(job_id, state, seq);
"#,
    },
    Migration {
        version: 21,
        sql: r#"
ALTER TABLE file_transfer_items ADD COLUMN recovery_phase TEXT NOT NULL DEFAULT 'none';
ALTER TABLE file_transfer_items ADD COLUMN stage_identity TEXT;
ALTER TABLE file_transfer_items ADD COLUMN published_snapshot TEXT;
"#,
    },
    Migration {
        version: 22,
        sql: r#"
ALTER TABLE file_transfer_items ADD COLUMN cleanup_claim_path TEXT;
"#,
    },
];

/// Optional, doc-hidden operational counters used by disposable transfer benchmarks and focused
/// tests. The fields are plain relaxed atomics; no paths or user data are recorded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DbOperationMetrics {
    pub reads: u64,
    pub writes: u64,
    pub commits: u64,
    pub read_lock_wait_ns: u64,
    pub write_lock_wait_ns: u64,
}

#[derive(Default)]
struct DbMetricCounters {
    reads: AtomicU64,
    writes: AtomicU64,
    commits: AtomicU64,
    read_lock_wait_ns: AtomicU64,
    write_lock_wait_ns: AtomicU64,
}

/// SQLite connection wrapper for the shared local session database.
///
/// All methods are synchronous, quick and bounded; callers that have a long UI turn should call
/// them outside hot paint loops. One connection is serialized with a mutex and each transaction
/// uses `BEGIN IMMEDIATE`, which also makes competing threads/processes conflict cleanly rather
/// than silently interleaving.
pub struct SessionDatabase {
    path: PathBuf,
    connection: Mutex<Connection>,
    fault: Mutex<Option<StorageFault>>,
    metrics: DbMetricCounters,
}

impl SessionDatabase {
    /// Open an existing database or initialize a new one in `path`.
    ///
    /// Existing files are opened read-write without truncation. If the file is corrupt, belongs
    /// to another schema or has a newer schema version, the error is returned and the file is
    /// left intact for manual recovery.
    pub fn open_or_create(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Self::open_with_options(path.as_ref(), OpenOptions::default())
    }

    /// Open a database for a specific profile and bind fresh databases to that profile's
    /// non-secret identity digest. A database copied from another profile is refused untouched.
    pub fn open_for_profile(
        path: impl AsRef<Path>,
        profile_id: &str,
    ) -> Result<Self, StorageError> {
        let database = Self::open_or_create(path)?;
        database.verify_or_bind_profile(profile_id)?;
        Ok(database)
    }

    fn verify_or_bind_profile(&self, profile_id: &str) -> Result<(), StorageError> {
        if profile_id.is_empty() {
            return Err(StorageError::ProfileMismatch(
                "profile identity is empty".into(),
            ));
        }
        self.write(|transaction| {
            let existing: Option<String> = transaction
                .query_row(
                    "SELECT value FROM session_meta WHERE key = 'profile_id'",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            match existing {
                Some(stored) if stored != profile_id => Err(StorageError::ProfileMismatch(
                    "database belongs to another profile".into(),
                )),
                Some(_) => Ok(()),
                None => {
                    transaction
                        .execute(
                            "INSERT INTO session_meta(key, value) VALUES ('profile_id', ?1)",
                            [profile_id],
                        )
                        .map_err(map_sql_error)?;
                    Ok(())
                }
            }
        })
    }

    /// Test seam: open with a short lock timeout and/or one deterministic fault.
    #[doc(hidden)]
    pub fn open_with_fault_for_test(
        path: impl AsRef<Path>,
        fault: StorageFault,
    ) -> Result<Self, StorageError> {
        Self::open_with_options(
            path.as_ref(),
            OpenOptions {
                busy_timeout_ms: 100,
                fault: Some(fault),
            },
        )
    }

    /// Test seam: open with a custom busy timeout. Used to prove lock contention is categorized
    /// without waiting for the production timeout.
    #[doc(hidden)]
    pub fn open_with_timeout_for_test(
        path: impl AsRef<Path>,
        busy_timeout_ms: u64,
    ) -> Result<Self, StorageError> {
        Self::open_with_options(
            path.as_ref(),
            OpenOptions {
                busy_timeout_ms,
                fault: None,
            },
        )
    }

    fn open_with_options(path: &Path, options: OpenOptions) -> Result<Self, StorageError> {
        if options.fault == Some(StorageFault::UnavailableOnOpen) {
            return Err(StorageError::Unavailable(
                "simulated database unavailability".into(),
            ));
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|error| StorageError::Unavailable(error.to_string()))?;
        }
        let connection = Connection::open(path).map_err(map_sql_error)?;
        connection
            .busy_timeout(Duration::from_millis(options.busy_timeout_ms))
            .map_err(map_sql_error)?;
        // Refuse a newer schema before any pragma that could modify the file or journal mode, so
        // an unsupported future database is left byte-for-byte untouched for a newer build.
        if table_exists(&connection, "session_meta")? {
            let version = read_schema_version(&connection)?;
            if version > SESSION_SCHEMA_VERSION {
                return Err(StorageError::UnsupportedSchema {
                    found: version,
                    supported: SESSION_SCHEMA_VERSION,
                });
            }
        }
        // WAL improves crash consistency and reader/writer concurrency; synchronous=FULL makes
        // durable commits fsync the WAL. Both pragmas are best-effort for existing read-only or
        // special files, whose subsequent write will still produce the categorized error.
        let _: String = connection
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(map_sql_error)?;
        connection
            .execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")
            .map_err(map_sql_error)?;
        let database = Self {
            path: path.to_path_buf(),
            connection: Mutex::new(connection),
            fault: Mutex::new(options.fault.clone()),
            metrics: DbMetricCounters::default(),
        };
        database.initialize_or_migrate(options.fault.as_ref())?;
        Ok(database)
    }

    /// Path of the database file, for diagnostics and tests.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Current explicit schema version stored in the database.
    pub fn schema_version(&self) -> Result<u32, StorageError> {
        self.read(read_schema_version)
    }

    /// Install a one-shot fault for the next write transaction.
    #[doc(hidden)]
    pub fn inject_fault_once(&self, fault: StorageFault) {
        if let Ok(mut slot) = self.fault.lock() {
            *slot = Some(fault);
        }
    }

    fn initialize_or_migrate(&self, open_fault: Option<&StorageFault>) -> Result<(), StorageError> {
        let mut connection = self
            .connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let has_meta = table_exists(&connection, "session_meta")?;
        if !has_meta {
            let user_tables: i64 = connection
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'table' \
                     AND name NOT LIKE 'sqlite_%'",
                    [],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            if user_tables > 0 {
                return Err(StorageError::Corrupt(
                    "database has unrecognized tables and no session schema metadata".into(),
                ));
            }
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sql_error)?;
            transaction
                .execute_batch(
                    "CREATE TABLE session_meta (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);\
                     INSERT INTO session_meta(key, value) VALUES ('schema_version', '0');",
                )
                .map_err(map_sql_error)?;
            transaction.commit().map_err(map_sql_error)?;
        }
        let current = read_schema_version(&connection)?;
        if current > SESSION_SCHEMA_VERSION {
            return Err(StorageError::UnsupportedSchema {
                found: current,
                supported: SESSION_SCHEMA_VERSION,
            });
        }
        let mut version = current;
        for migration in MIGRATIONS.iter().filter(|m| m.version > current) {
            if matches!(open_fault, Some(StorageFault::MigrationFailedAt(v)) if *v == migration.version)
            {
                return Err(StorageError::MigrationFailed {
                    from: version,
                    to: migration.version,
                    reason: "simulated migration failure".into(),
                });
            }
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|error| StorageError::MigrationFailed {
                    from: version,
                    to: migration.version,
                    reason: error.to_string(),
                })?;
            transaction.execute_batch(migration.sql).map_err(|error| {
                StorageError::MigrationFailed {
                    from: version,
                    to: migration.version,
                    reason: error.to_string(),
                }
            })?;
            transaction
                .execute(
                    "UPDATE session_meta SET value = ?1 WHERE key = 'schema_version'",
                    [migration.version.to_string()],
                )
                .map_err(|error| StorageError::MigrationFailed {
                    from: version,
                    to: migration.version,
                    reason: error.to_string(),
                })?;
            transaction
                .commit()
                .map_err(|error| StorageError::MigrationFailed {
                    from: version,
                    to: migration.version,
                    reason: error.to_string(),
                })?;
            version = migration.version;
        }
        Ok(())
    }

    /// Run a read-only closure while holding the connection mutex.
    pub(crate) fn read<T>(
        &self,
        action: impl FnOnce(&Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let started = Instant::now();
        let connection = self
            .connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.metrics
            .read_lock_wait_ns
            .fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        self.metrics.reads.fetch_add(1, Ordering::Relaxed);
        action(&connection)
    }

    /// Run one write transaction (`BEGIN IMMEDIATE`) with optional one-shot fault injection.
    pub(crate) fn write<T>(
        &self,
        action: impl FnOnce(&Transaction<'_>) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let fault = self
            .fault
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if matches!(fault, Some(StorageFault::UnavailableOnOpen)) {
            return Err(StorageError::Unavailable(
                "simulated database unavailability".into(),
            ));
        }
        let mut connection = self
            .connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let started = Instant::now();
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_error)?;
        self.metrics
            .write_lock_wait_ns
            .fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        self.metrics.writes.fetch_add(1, Ordering::Relaxed);
        let result = action(&transaction)?;
        match fault {
            Some(StorageFault::DiskFullOnCommit) => {
                drop(transaction);
                Err(StorageError::DiskFull(
                    "simulated disk full before commit".into(),
                ))
            }
            Some(StorageFault::LockedOnCommit) => {
                drop(transaction);
                Err(StorageError::Locked(
                    "simulated lock contention before commit".into(),
                ))
            }
            _ => transaction.commit().map_err(map_sql_error).map(|()| {
                self.metrics.commits.fetch_add(1, Ordering::Relaxed);
                result
            }),
        }
    }

    /// Reset the doc-hidden operational counters.
    #[doc(hidden)]
    pub fn reset_metrics_for_test(&self) {
        self.metrics.reads.store(0, Ordering::Relaxed);
        self.metrics.writes.store(0, Ordering::Relaxed);
        self.metrics.commits.store(0, Ordering::Relaxed);
        self.metrics.read_lock_wait_ns.store(0, Ordering::Relaxed);
        self.metrics.write_lock_wait_ns.store(0, Ordering::Relaxed);
    }

    /// Snapshot the doc-hidden operational counters.
    #[doc(hidden)]
    pub fn metrics_for_test(&self) -> DbOperationMetrics {
        DbOperationMetrics {
            reads: self.metrics.reads.load(Ordering::Relaxed),
            writes: self.metrics.writes.load(Ordering::Relaxed),
            commits: self.metrics.commits.load(Ordering::Relaxed),
            read_lock_wait_ns: self.metrics.read_lock_wait_ns.load(Ordering::Relaxed),
            write_lock_wait_ns: self.metrics.write_lock_wait_ns.load(Ordering::Relaxed),
        }
    }
}

/// Test seam: rewrite the stored schema version or proposal payload without going through the
/// typed contract, to simulate an externally modified or newer database file.
#[doc(hidden)]
pub fn test_only_replace_proposal_json(
    path: impl AsRef<Path>,
    id: &str,
    new_json: &str,
) -> Result<(), StorageError> {
    let connection = Connection::open(path).map_err(map_sql_error)?;
    connection
        .execute(
            "UPDATE durable_proposals SET record_json = ?1 WHERE id = ?2",
            rusqlite::params![new_json, id],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

#[doc(hidden)]
/// Test-only: turn a current-schema session database into a faithful schema version 3 (2E.2)
/// database: remove the 2E.3 continuation event table, restore the original
/// durable_waiting_conditions table shape (keeping existing wait rows) and reset the recorded
/// version. A subsequent open proves the real v4 migration adds the 2E.3 schema without losing
/// task or wait records.
pub fn test_only_strip_version_four(path: impl AsRef<Path>) -> Result<(), StorageError> {
    let connection = Connection::open(path).map_err(map_sql_error)?;
    connection
        .execute_batch(
            "DROP TABLE IF EXISTS task_continuation_events;\
             DROP TABLE IF EXISTS file_transfer_items;\
             DROP TABLE IF EXISTS file_transfer_jobs;\
             CREATE TABLE durable_waiting_conditions_v3 (\
                 id TEXT PRIMARY KEY NOT NULL,\
                 task_id TEXT NOT NULL REFERENCES durable_tasks(id) ON DELETE RESTRICT,\
                 attempt_id TEXT,\
                 kind TEXT NOT NULL,\
                 state TEXT NOT NULL,\
                 started_at INTEGER NOT NULL,\
                 updated_at INTEGER NOT NULL,\
                 record_revision INTEGER NOT NULL,\
                 record_digest TEXT NOT NULL,\
                 record_json TEXT NOT NULL,\
                 CHECK (length(id) > 0),\
                 CHECK (record_revision > 0)\
             );\
             INSERT INTO durable_waiting_conditions_v3 \
                 (id, task_id, attempt_id, kind, state, started_at, updated_at, \
                  record_revision, record_digest, record_json) \
                 SELECT id, task_id, attempt_id, kind, state, started_at, updated_at, \
                        record_revision, record_digest, record_json \
                 FROM durable_waiting_conditions;\
             DROP TABLE durable_waiting_conditions;\
             ALTER TABLE durable_waiting_conditions_v3 RENAME TO durable_waiting_conditions;\
             CREATE INDEX IF NOT EXISTS idx_durable_waiting_conditions_task \
                 ON durable_waiting_conditions(task_id, started_at ASC);\
             CREATE INDEX IF NOT EXISTS idx_durable_waiting_conditions_state \
                 ON durable_waiting_conditions(state, started_at ASC);\
             UPDATE session_meta SET value = '3' WHERE key = 'schema_version';",
        )
        .map_err(map_sql_error)?;
    Ok(())
}

#[doc(hidden)]
pub fn test_only_read_schema_version(path: impl AsRef<Path>) -> Result<u32, StorageError> {
    let connection = Connection::open(path).map_err(map_sql_error)?;
    read_schema_version(&connection)
}

#[doc(hidden)]
/// Test-only: turn a current-schema session database into a faithful schema version 2 (2E.1)
/// database by removing only the 2E.2 durable task tables and resetting the recorded version.
/// Existing proposal rows, events and recovery runs are left untouched so a subsequent open
/// proves the real migration adds the new schema without losing records.
pub fn test_only_strip_version_three(path: impl AsRef<Path>) -> Result<(), StorageError> {
    let connection = Connection::open(path).map_err(map_sql_error)?;
    let tables = [
        "task_continuation_events",
        "file_transfer_items",
        "file_transfer_jobs",
        "durable_task_activity",
        "durable_wait_notifications",
        "durable_waiting_conditions",
        "durable_task_results",
        "durable_task_evidence",
        "durable_task_relationships",
        "durable_task_proposals",
        "durable_task_attempts",
        "durable_task_revisions",
        "durable_tasks",
    ];
    for table in tables {
        connection
            .execute_batch(&format!("DROP TABLE IF EXISTS {table};"))
            .map_err(map_sql_error)?;
    }
    connection
        .execute(
            "UPDATE session_meta SET value = ?1 WHERE key = 'schema_version'",
            ["2".to_string()],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

#[doc(hidden)]
pub fn test_only_set_schema_version(
    path: impl AsRef<Path>,
    version: u32,
) -> Result<(), StorageError> {
    let connection = Connection::open(path).map_err(map_sql_error)?;
    connection
        .execute(
            "UPDATE session_meta SET value = ?1 WHERE key = 'schema_version'",
            [version.to_string()],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

#[doc(hidden)]
pub fn test_only_read_proposal_json(
    path: impl AsRef<Path>,
    id: &str,
) -> Result<Option<String>, StorageError> {
    let connection = Connection::open(path).map_err(map_sql_error)?;
    use rusqlite::OptionalExtension;
    connection
        .query_row(
            "SELECT record_json FROM durable_proposals WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sql_error)
}

fn table_exists(connection: &Connection, name: &str) -> Result<bool, StorageError> {
    let count: i64 = connection
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |row| row.get(0),
        )
        .map_err(map_sql_error)?;
    Ok(count > 0)
}

fn read_schema_version(connection: &Connection) -> Result<u32, StorageError> {
    let value: String = connection
        .query_row(
            "SELECT value FROM session_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .map_err(|error| match error {
            SqlError::QueryReturnedNoRows => {
                StorageError::Corrupt("session schema version metadata is missing".into())
            }
            other => map_sql_error(other),
        })?;
    value.parse::<u32>().map_err(|_| {
        StorageError::Corrupt("session schema version metadata is not a number".into())
    })
}

/// Map SQLite errors to the stable, backend-independent categories.
pub(crate) fn map_sql_error(error: SqlError) -> StorageError {
    let detail = error.to_string();
    let code = match &error {
        SqlError::SqliteFailure(failure, _) => Some(failure.code),
        _ => None,
    };
    match code {
        Some(ErrorCode::DatabaseBusy) | Some(ErrorCode::DatabaseLocked) => {
            StorageError::Locked(detail)
        }
        Some(ErrorCode::DiskFull) => StorageError::DiskFull(detail),
        Some(ErrorCode::NotADatabase) | Some(ErrorCode::DatabaseCorrupt) => {
            StorageError::Corrupt(detail)
        }
        Some(ErrorCode::ReadOnly) => StorageError::ReadOnly(detail),
        Some(ErrorCode::ConstraintViolation) => StorageError::Constraint(detail),
        Some(ErrorCode::CannotOpen) => StorageError::Unavailable(detail),
        _ => StorageError::Io(detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_database_initializes_the_current_schema_version_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_DATABASE_FILE);
        let database = SessionDatabase::open_or_create(&path).unwrap();
        assert_eq!(database.schema_version().unwrap(), SESSION_SCHEMA_VERSION);
        assert_eq!(database.path(), path);
        drop(database);
        let reopened = SessionDatabase::open_or_create(&path).unwrap();
        assert_eq!(reopened.schema_version().unwrap(), SESSION_SCHEMA_VERSION);
    }

    #[test]
    fn version_one_database_migrates_to_the_current_schema_without_losing_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_DATABASE_FILE);
        // Simulate a genuine 2E.1 database: version 1 metadata plus only the v1 tables.
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE session_meta (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);\
                 INSERT INTO session_meta(key, value) VALUES ('schema_version', '1');",
            )
            .unwrap();
        connection.execute_batch(MIGRATIONS[0].sql).unwrap();
        connection
            .execute(
                "INSERT INTO durable_proposals(id, schema_version, proposal_type, domain, \
                 repair_kind, state, recovery_state, connection_id, preparing_agent_id, \
                 serving_model_id, baseline_revision, created_at, updated_at, record_revision, \
                 record_digest, record_json) VALUES ('legacy', 1, 'provider.repair', 'provider', \
                 'fix_endpoint', 'pending', 'valid', 'c', 'a', 'm', '0', 1, 1, 1, 'd', \
                 '{\"legacy\":true}')",
                [],
            )
            .unwrap();
        drop(connection);
        let database = SessionDatabase::open_or_create(&path).unwrap();
        assert_eq!(database.schema_version().unwrap(), SESSION_SCHEMA_VERSION);
        let migrated = database
            .read(|connection| {
                let count: i64 = connection
                    .query_row(
                        "SELECT count(*) FROM durable_proposals WHERE id = 'legacy'",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)?;
                let has_runs = table_exists(connection, "proposal_recovery_runs")?;
                Ok((count, has_runs))
            })
            .unwrap();
        assert_eq!(migrated, (1, true));
    }

    #[test]
    fn newer_schema_is_refused_without_modifying_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_DATABASE_FILE);
        let database = SessionDatabase::open_or_create(&path).unwrap();
        drop(database);
        let connection = Connection::open(&path).unwrap();
        connection
            .execute(
                "UPDATE session_meta SET value = '99' WHERE key = 'schema_version'",
                [],
            )
            .unwrap();
        drop(connection);
        let error = SessionDatabase::open_or_create(&path).err().unwrap();
        assert_eq!(
            error,
            StorageError::UnsupportedSchema {
                found: 99,
                supported: SESSION_SCHEMA_VERSION
            }
        );
        let connection = Connection::open(&path).unwrap();
        let version: String = connection
            .query_row(
                "SELECT value FROM session_meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(version, "99");
    }

    #[test]
    fn failed_migration_rolls_back_and_leaves_a_clear_recovery_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_DATABASE_FILE);
        let error =
            SessionDatabase::open_with_fault_for_test(&path, StorageFault::MigrationFailedAt(1))
                .err()
                .unwrap();
        assert_eq!(error.code(), "migration_failed");
        // The metadata bootstrap may exist at version 0, but the v1 schema must not be partially
        // present and the next open migrates cleanly.
        let connection = Connection::open(&path).unwrap();
        let version: String = connection
            .query_row(
                "SELECT value FROM session_meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(version, "0");
        assert!(!table_exists(&connection, "durable_proposals").unwrap());
        drop(connection);
        let recovered = SessionDatabase::open_or_create(&path).unwrap();
        assert_eq!(recovered.schema_version().unwrap(), SESSION_SCHEMA_VERSION);
    }

    #[test]
    fn corrupt_file_is_reported_and_left_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_DATABASE_FILE);
        let bytes = b"this is not a sqlite database";
        std::fs::write(&path, bytes).unwrap();
        let error = SessionDatabase::open_or_create(&path).err().unwrap();
        assert_eq!(error.code(), "storage_corrupt");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn real_concurrent_writer_lock_is_categorized_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_DATABASE_FILE);
        let database = SessionDatabase::open_or_create(&path).unwrap();
        let contender = SessionDatabase::open_with_timeout_for_test(&path, 50).unwrap();
        let blocker = Connection::open(&path).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let error = contender
            .write(|transaction| {
                transaction
                    .execute(
                        "INSERT INTO session_meta(key, value) VALUES ('locked', 'x')",
                        [],
                    )
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.code(), "storage_locked");
        blocker.execute_batch("ROLLBACK;").unwrap();
        drop(blocker);
        // After the lock is released the same transaction proceeds normally.
        contender
            .write(|transaction| {
                transaction
                    .execute(
                        "INSERT INTO session_meta(key, value) VALUES ('locked', 'x')",
                        [],
                    )
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .unwrap();
        let count: i64 = database
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT count(*) FROM session_meta WHERE key = 'locked'",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)
            })
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn fault_injection_rolls_back_a_committed_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_DATABASE_FILE);
        let database = SessionDatabase::open_or_create(&path).unwrap();
        database
            .write(|transaction| {
                transaction
                    .execute(
                        "INSERT INTO session_meta(key, value) VALUES ('probe', 'v')",
                        [],
                    )
                    .map_err(map_sql_error)?;
                database.inject_fault_once(StorageFault::DiskFullOnCommit);
                // Install the fault inside this transaction; the next write uses it.
                Ok(())
            })
            .unwrap();
        // The probe write in the first transaction committed normally because the fault applies
        // to the *next* transaction.
        let count: i64 = database
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT count(*) FROM session_meta WHERE key = 'probe'",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)
            })
            .unwrap();
        assert_eq!(count, 1);
        let error = database
            .write(|transaction| {
                transaction
                    .execute(
                        "UPDATE session_meta SET value = 'x' WHERE key = 'probe'",
                        [],
                    )
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.code(), "disk_full");
        let value: String = database
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT value FROM session_meta WHERE key = 'probe'",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(map_sql_error)
            })
            .unwrap();
        assert_eq!(value, "v");
    }
}
