//! CORE.UX.1 — transparent agent activity and internal read-only terminals.
//!
//! This module owns the durable, bounded record of an agent process and its observable output.
//! It reuses the existing profile SQLite database (schema v19 tables), the existing broker and
//! policy authorization path, and the existing `RoutingAuthorization` identity contract. It never
//! runs arbitrary shell strings or exposes a terminal to the user or agent: only a fixed allowlist
//! of read-only local developer commands can be requested, and each one requires explicit owner
//! approval through the broker before a worker thread spawns the process.
//!
//! Output is honest: processes that stream a real local process record `streamed_output`; durable
//! tasks that only expose events are `events_only`; operations that only return a final result are
//! `final_result_only`. The UI labels the limitation instead of fabricating terminal output.

use crate::broker::{
    AuditSink, DeclaredEffect, ToolBroker, ToolCallRequest, ToolOutcome, ToolTransport,
};
use crate::capability_routing::RoutingAuthorization;
use crate::orders::{OrderActor, OrderService};
use crate::session_store::{StorageError, map_sql_error};
use rc_core::agent_tools::AgentToolPermission;
use rc_core::audit::Verdict;
use rc_core::mcptools::{Danger, ToolTrust};
use rc_core::policy::{Denial, DenialReason, Operation, Policy};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const ACTIVITY_SCHEMA_VERSION: u32 = 1;
pub const MAX_ACTIVITY_OBJECTIVE_CHARS: usize = 400;
pub const MAX_ACTIVITY_EVENT_CHARS: usize = 512;
pub const MAX_ACTIVITY_RESULTR_CHARS: usize = 300;
pub const MAX_ACTIVITY_EVENTS_PER_PROCESS: i64 = 400;
pub const MAX_ACTIVITY_LIST: usize = 100;
pub const MAX_STREAM_BYTES_PER_STREAM: usize = 64 * 1024;
pub const DEFAULT_OPERATION_TIMEOUT_MS: u64 = 15_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityState {
    Running,
    WaitingForDependency,
    WaitingForUserAnswer,
    WaitingForPermission,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl ActivityState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingForDependency => "waiting_for_dependency",
            Self::WaitingForUserAnswer => "waiting_for_user_answer",
            Self::WaitingForPermission => "waiting_for_permission",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Running => "activity.state.running",
            Self::WaitingForDependency => "activity.state.waiting_for_dependency",
            Self::WaitingForUserAnswer => "activity.state.waiting_for_user_answer",
            Self::WaitingForPermission => "activity.state.waiting_for_permission",
            Self::Paused => "activity.state.paused",
            Self::Completed => "activity.state.completed",
            Self::Failed => "activity.state.failed",
            Self::Cancelled => "activity.state.cancelled",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    pub fn parse(code: &str) -> Option<Self> {
        [
            Self::Running,
            Self::WaitingForDependency,
            Self::WaitingForUserAnswer,
            Self::WaitingForPermission,
            Self::Paused,
            Self::Completed,
            Self::Failed,
            Self::Cancelled,
        ]
        .into_iter()
        .find(|state| state.code() == code)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityOutputMode {
    StreamedOutput,
    EventsOnly,
    FinalResultOnly,
}

impl ActivityOutputMode {
    pub fn code(self) -> &'static str {
        match self {
            Self::StreamedOutput => "streamed_output",
            Self::EventsOnly => "events_only",
            Self::FinalResultOnly => "final_result_only",
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::StreamedOutput => "activity.output_mode.streamed_output",
            Self::EventsOnly => "activity.output_mode.events_only",
            Self::FinalResultOnly => "activity.output_mode.final_result_only",
        }
    }

    pub fn limitation_key(self) -> &'static str {
        match self {
            Self::StreamedOutput => "activity.output_mode.streamed_output_note",
            Self::EventsOnly => "activity.output_mode.events_only_note",
            Self::FinalResultOnly => "activity.output_mode.final_result_only_note",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityStream {
    Stdout,
    Stderr,
    Progress,
    Error,
    State,
    Result,
    Permission,
}

impl ActivityStream {
    pub fn code(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
            Self::Progress => "progress",
            Self::Error => "error",
            Self::State => "state",
            Self::Result => "result",
            Self::Permission => "permission",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityPermissionRequest {
    pub request_id: String,
    pub operation: String,
    pub workspace: String,
    pub command_preview: String,
    pub consequence: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentActivityProcess {
    pub schema_version: u32,
    pub id: String,
    pub profile_id: String,
    pub agent_id: String,
    pub objective: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub state: ActivityState,
    pub output_mode: ActivityOutputMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_permission: Option<ActivityPermissionRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    pub started_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
    pub revision: u64,
    pub record_digest: String,
}

impl AgentActivityProcess {
    fn seal(&mut self) {
        let material = json!({
            "id": self.id,
            "profile_id": self.profile_id,
            "agent_id": self.agent_id,
            "objective": self.objective,
            "order_id": self.order_id,
            "workspace": self.workspace,
            "state": self.state.code(),
            "output_mode": self.output_mode.code(),
            "pending_permission": self.pending_permission,
            "waiting_reason": self.waiting_reason,
            "pid": self.pid,
            "exit_code": self.exit_code,
            "error_code": self.error_code,
            "result_summary": self.result_summary,
            "started_at": self.started_at,
            "updated_at": self.updated_at,
            "finished_at": self.finished_at,
            "revision": self.revision,
        });
        self.record_digest = rc_core::transaction::hash_bytes(
            serde_json::to_string(&material)
                .unwrap_or_default()
                .as_bytes(),
        );
    }

    pub fn verify_digest(&self) -> bool {
        let mut clone = self.clone();
        let digest = clone.record_digest.clone();
        clone.seal();
        clone.record_digest == digest
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentActivityEvent {
    pub seq: i64,
    pub at: i64,
    pub stream: ActivityStream,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityError {
    code: String,
    message: String,
}

impl ActivityError {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
    pub fn code(&self) -> &str {
        &self.code
    }
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl From<StorageError> for ActivityError {
    fn from(error: StorageError) -> Self {
        Self::new(error.code(), error.detail())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalDeveloperOperationSpec {
    pub id: &'static str,
    pub program: &'static str,
    pub args: &'static [&'static str],
    pub description: &'static str,
}

/// Fixed, read-only local developer operations. No shell, no arbitrary arguments, no network.
pub const LOCAL_DEVELOPER_OPERATIONS: [LocalDeveloperOperationSpec; 4] = [
    LocalDeveloperOperationSpec {
        id: "rustc_version",
        program: "rustc",
        args: &["--version"],
        description: "Query the installed Rust compiler version",
    },
    LocalDeveloperOperationSpec {
        id: "cargo_version",
        program: "cargo",
        args: &["--version"],
        description: "Query the installed Cargo version",
    },
    LocalDeveloperOperationSpec {
        id: "git_version",
        program: "git",
        args: &["--version"],
        description: "Query the installed Git version",
    },
    LocalDeveloperOperationSpec {
        id: "workspace_git_status",
        program: "git",
        args: &["status", "--short", "--branch"],
        description: "Read the Git working tree status inside the authorized workspace",
    },
];

pub fn local_developer_operation(id: &str) -> Option<LocalDeveloperOperationSpec> {
    LOCAL_DEVELOPER_OPERATIONS
        .iter()
        .copied()
        .find(|spec| spec.id == id.trim())
}

#[derive(Clone, Debug)]
pub struct LocalDeveloperRequest {
    pub agent_id: String,
    pub objective: String,
    pub operation: String,
    pub workspace: PathBuf,
    pub order_id: Option<String>,
    pub assignment_revision: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct ObservedOperationRequest {
    pub agent_id: String,
    pub objective: String,
    pub output_mode: ActivityOutputMode,
    pub order_id: Option<String>,
    pub source: String,
}

/// Shared live cancellation handles for processes owned by this runtime.
#[derive(Clone, Default)]
pub struct ActivityCancellationRegistry {
    handles: Arc<Mutex<BTreeMap<String, Arc<AtomicBool>>>>,
}

impl ActivityCancellationRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn register(&self, id: &str) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        if let Ok(mut handles) = self.handles.lock() {
            handles.insert(id.to_string(), flag.clone());
        }
        flag
    }

    fn request_cancel(&self, id: &str) -> bool {
        if let Ok(handles) = self.handles.lock()
            && let Some(flag) = handles.get(id)
        {
            flag.store(true, Ordering::Release);
            return true;
        }
        false
    }

    fn remove(&self, id: &str) {
        if let Ok(mut handles) = self.handles.lock() {
            handles.remove(id);
        }
    }
}

#[derive(Clone)]
pub struct AgentActivityService {
    store: crate::durable_tasks::SqliteTaskStore,
    profile_id: String,
    orders_root: Option<PathBuf>,
    cancellation: ActivityCancellationRegistry,
    operation_timeout_ms: u64,
}

impl AgentActivityService {
    pub fn new(
        store: crate::durable_tasks::SqliteTaskStore,
        profile_id: impl Into<String>,
        orders_root: Option<PathBuf>,
    ) -> Self {
        Self {
            store,
            profile_id: profile_id.into(),
            orders_root,
            cancellation: ActivityCancellationRegistry::new(),
            operation_timeout_ms: DEFAULT_OPERATION_TIMEOUT_MS,
        }
    }

    pub fn with_cancellation_registry(
        mut self,
        cancellation: ActivityCancellationRegistry,
    ) -> Self {
        self.cancellation = cancellation;
        self
    }

    pub fn with_operation_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.operation_timeout_ms = timeout_ms.max(50);
        self
    }

    pub fn store(&self) -> &crate::durable_tasks::SqliteTaskStore {
        &self.store
    }

    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    /// Output capability of an activity source, so UI/agent surfaces can label limitations
    /// honestly instead of implying terminal output exists.
    pub fn output_mode_for_source(source: &str) -> ActivityOutputMode {
        match source.trim() {
            "local_process" | "developer_operation" => ActivityOutputMode::StreamedOutput,
            "durable_task_event" | "events" => ActivityOutputMode::EventsOnly,
            _ => ActivityOutputMode::FinalResultOnly,
        }
    }

    fn verify_order_scope(
        &self,
        auth: &RoutingAuthorization,
        order_id: Option<&str>,
        assignment_revision: Option<u32>,
    ) -> Result<Option<u32>, ActivityError> {
        let Some(order_id) = order_id.filter(|value| !value.trim().is_empty()) else {
            if assignment_revision.is_some() {
                return Err(ActivityError::new(
                    "activity_invalid_arguments",
                    "assignment_revision requires an authorized order_id.",
                ));
            }
            return Ok(None);
        };
        let Some(root) = &self.orders_root else {
            return Err(ActivityError::new(
                "order_scope_not_authorized",
                "Order scope cannot be verified in this activity context.",
            ));
        };
        let actor = if auth.is_owner {
            OrderActor::owner()
        } else {
            OrderActor::external(auth.principal_id.clone()).map_err(|_| {
                ActivityError::new(
                    "order_scope_not_authorized",
                    "The requested Order scope is not authorized for this principal.",
                )
            })?
        };
        let orders = OrderService::new(self.store.clone(), root);
        let detail = orders.get_order(&actor, order_id).map_err(|_| {
            ActivityError::new(
                "order_scope_not_authorized",
                "The requested Order scope is not authorized for this principal.",
            )
        })?;
        let current = detail.order.current_assignment_revision;
        if let Some(requested) = assignment_revision
            && requested != current
        {
            return Err(ActivityError::new(
                "order_assignment_revision_stale",
                "The requested assignment revision is no longer current.",
            ));
        }
        Ok(Some(current))
    }

    fn verify_actor(
        &self,
        auth: &RoutingAuthorization,
        agent_id: &str,
        require_active_permission: bool,
    ) -> Result<(), ActivityError> {
        if auth.revoked() {
            return Err(ActivityError::new(
                "authorization_revoked",
                "Authorization was revoked; the activity request was refused.",
            ));
        }
        if !auth.is_owner && auth.principal_id != agent_id {
            return Err(ActivityError::new(
                "activity_identity_mismatch",
                "The activity request does not match the authenticated identity.",
            ));
        }
        if require_active_permission
            && !auth.is_owner
            && !auth.has_permission(AgentToolPermission::ProviderActiveOperation)
        {
            return Err(ActivityError::new(
                "activity_permission_required",
                "The explicit active-operation permission is required to request a local developer operation.",
            ));
        }
        Ok(())
    }

    fn load_record_in(&self, id: &str) -> Result<Option<AgentActivityProcess>, ActivityError> {
        let json: Option<String> = self.store.database().read(|conn| {
            conn.query_row(
                "SELECT record_json FROM agent_activity_processes WHERE id = ?1 AND profile_id = ?2",
                rusqlite::params![id, self.profile_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)
        })?;
        match json {
            None => Ok(None),
            Some(json) => serde_json::from_str(&json).map(Some).map_err(|_| {
                ActivityError::new("activity_storage_corrupt", "Activity record is invalid.")
            }),
        }
    }

    pub fn load_process(&self, id: &str) -> Result<Option<AgentActivityProcess>, ActivityError> {
        self.load_record_in(id)
    }

    fn save_record_tx(
        tx: &rusqlite::Transaction<'_>,
        record: &mut AgentActivityProcess,
    ) -> Result<(), StorageError> {
        record.revision = record.revision.saturating_add(1);
        record.seal();
        let json = serde_json::to_string(record).unwrap_or_default();
        tx.execute(
            "INSERT INTO agent_activity_processes(id, profile_id, order_id, agent_id, state, updated_at, record_revision, record_digest, record_json) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9) \
             ON CONFLICT(id) DO UPDATE SET state = excluded.state, updated_at = excluded.updated_at, record_revision = excluded.record_revision, record_digest = excluded.record_digest, record_json = excluded.record_json",
            rusqlite::params![
                record.id,
                record.profile_id,
                record.order_id,
                record.agent_id,
                record.state.code(),
                record.updated_at,
                record.revision as i64,
                record.record_digest,
                json,
            ],
        )
        .map_err(map_sql_error)?;
        Ok(())
    }

    fn append_event_tx(
        tx: &rusqlite::Transaction<'_>,
        process_id: &str,
        at: i64,
        stream: ActivityStream,
        text: &str,
    ) -> Result<i64, StorageError> {
        let bounded = bounded_chars(text, MAX_ACTIVITY_EVENT_CHARS);
        tx.execute(
            "INSERT INTO agent_activity_events(process_id, at, stream, text) VALUES (?1,?2,?3,?4)",
            rusqlite::params![process_id, at, stream.code(), bounded],
        )
        .map_err(map_sql_error)?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "DELETE FROM agent_activity_events WHERE process_id = ?1 AND id NOT IN (SELECT id FROM agent_activity_events WHERE process_id = ?1 ORDER BY id DESC LIMIT ?2)",
            rusqlite::params![process_id, MAX_ACTIVITY_EVENTS_PER_PROCESS],
        )
        .map_err(map_sql_error)?;
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn new_record(
        &self,
        auth: &RoutingAuthorization,
        agent_id: &str,
        objective: &str,
        order_id: Option<String>,
        workspace: Option<String>,
        state: ActivityState,
        output_mode: ActivityOutputMode,
        now: i64,
    ) -> AgentActivityProcess {
        let mut record = AgentActivityProcess {
            schema_version: ACTIVITY_SCHEMA_VERSION,
            id: format!("act:{}", rc_core::random::random_hex(10)),
            profile_id: self.profile_id.clone(),
            agent_id: bounded_chars(agent_id.trim(), 120),
            objective: bounded_chars(objective.trim(), MAX_ACTIVITY_OBJECTIVE_CHARS),
            order_id,
            workspace,
            state,
            output_mode,
            pending_permission: None,
            waiting_reason: None,
            pid: None,
            exit_code: None,
            error_code: None,
            result_summary: None,
            started_at: now,
            updated_at: now,
            finished_at: None,
            revision: 0,
            record_digest: String::new(),
        };
        if auth.principal_id.trim().is_empty() {
            record.agent_id = "agent".into();
        }
        record
    }

    /// Request a broker-approved local developer operation. The call records a durable process in
    /// `waiting_for_permission` and returns without spawning anything; nothing runs until the
    /// owner explicitly approves. A request for an operation that is not in the allowlist is
    /// recorded honestly as a failed attempt (`operation_unavailable`) so the user and agent can
    /// see the missing optional dependency and choose an authorized alternative.
    pub fn request_local_developer_operation(
        &self,
        auth: &RoutingAuthorization,
        request: LocalDeveloperRequest,
        now: i64,
    ) -> Result<AgentActivityProcess, ActivityError> {
        self.verify_actor(auth, &request.agent_id, true)?;
        if request.objective.trim().is_empty() || request.agent_id.trim().is_empty() {
            return Err(ActivityError::new(
                "activity_invalid_arguments",
                "An activity requires a non-empty agent identity and objective.",
            ));
        }
        self.verify_order_scope(
            auth,
            request.order_id.as_deref(),
            request.assignment_revision,
        )?;
        let workspace = std::fs::canonicalize(&request.workspace).ok();
        let workspace_display = workspace
            .as_ref()
            .map(|path| path.to_string_lossy().to_string());
        let valid_workspace = workspace.as_ref().is_some_and(|path| path.is_dir());
        let spec = local_developer_operation(&request.operation);
        if spec.is_none() || !valid_workspace {
            let code = if spec.is_none() {
                format!("operation_unavailable:{}", request.operation.trim())
            } else {
                "workspace_unavailable".into()
            };
            let message = if spec.is_none() {
                format!(
                    "operation_unavailable: optional dependency '{}' is not available in the authorized local developer operation catalog",
                    request.operation.trim()
                )
            } else {
                "workspace_unavailable: the authorized workspace directory does not exist".into()
            };
            return self
                .store
                .database()
                .write(|tx| {
                    let mut record = self.new_record(
                        auth,
                        &request.agent_id,
                        &request.objective,
                        request.order_id.clone(),
                        workspace_display,
                        ActivityState::Failed,
                        ActivityOutputMode::EventsOnly,
                        now,
                    );
                    record.error_code = Some(code.clone());
                    record.finished_at = Some(now);
                    record.result_summary =
                        Some(bounded_chars(&message, MAX_ACTIVITY_RESULTR_CHARS));
                    Self::save_record_tx(tx, &mut record)?;
                    Self::append_event_tx(tx, &record.id, now, ActivityStream::Error, &message)?;
                    Self::append_event_tx(tx, &record.id, now, ActivityStream::State, "failed")?;
                    Ok(record)
                })
                .map_err(ActivityError::from);
        }
        let spec = spec.expect("checked above");
        let workspace = workspace.expect("checked above");
        self.store.database().write(|tx| {
            let mut record = self.new_record(
                auth,
                &request.agent_id,
                &request.objective,
                request.order_id.clone(),
                Some(workspace.to_string_lossy().to_string()),
                ActivityState::WaitingForPermission,
                ActivityOutputMode::StreamedOutput,
                now,
            );
            record.waiting_reason = Some("permission_required".into());
            record.pending_permission = Some(ActivityPermissionRequest {
                request_id: format!("perm:{}", rc_core::random::random_hex(8)),
                operation: spec.id.to_string(),
                workspace: workspace.to_string_lossy().to_string(),
                command_preview: format!("{} {}", spec.program, spec.args.join(" ")),
                consequence: format!(
                    "Runs the fixed read-only local developer command ({} in the authorized workspace). No shell, network, install or arbitrary arguments.",
                    spec.description
                ),
            });
            Self::save_record_tx(tx, &mut record)?;
            Self::append_event_tx(
                tx,
                &record.id,
                now,
                ActivityStream::Progress,
                &format!("{}: {}", spec.id, spec.description),
            )?;
            Self::append_event_tx(
                tx,
                &record.id,
                now,
                ActivityStream::Permission,
                &format!("permission_required: {}", record.pending_permission.as_ref().unwrap().command_preview),
            )?;
            Ok(record)
        })
        .map_err(ActivityError::from)
    }

    /// Record an observed operation that only exposes events or a final result (for example a
    /// durable Task attempt). No process is spawned and no terminal output is fabricated.
    pub fn record_observed_operation(
        &self,
        auth: &RoutingAuthorization,
        request: ObservedOperationRequest,
        now: i64,
    ) -> Result<AgentActivityProcess, ActivityError> {
        self.verify_actor(auth, &request.agent_id, false)?;
        if request.agent_id.trim().is_empty() || request.objective.trim().is_empty() {
            return Err(ActivityError::new(
                "activity_invalid_arguments",
                "An activity requires a non-empty agent identity and objective.",
            ));
        }
        self.verify_order_scope(auth, request.order_id.as_deref(), None)?;
        let mode = if request.output_mode == ActivityOutputMode::StreamedOutput {
            ActivityOutputMode::EventsOnly
        } else {
            request.output_mode
        };
        let source_note = format!(
            "source={} output_mode={} ({})",
            bounded_chars(request.source.trim(), 80),
            mode.code(),
            if mode == ActivityOutputMode::EventsOnly {
                "this operation exposes bounded events, not a process terminal"
            } else {
                "this operation exposes only a final result, not a process terminal"
            }
        );
        self.store
            .database()
            .write(|tx| {
                let mut record = self.new_record(
                    auth,
                    &request.agent_id,
                    &request.objective,
                    request.order_id.clone(),
                    None,
                    ActivityState::Running,
                    mode,
                    now,
                );
                Self::save_record_tx(tx, &mut record)?;
                Self::append_event_tx(tx, &record.id, now, ActivityStream::State, &source_note)?;
                Ok(record)
            })
            .map_err(ActivityError::from)
    }

    /// Owner decision for the pending permission dialog. Denial is respected immediately and
    /// leaves the process cancelled with `permission_denied` and no process spawned.
    pub fn resolve_permission(
        &self,
        auth: &RoutingAuthorization,
        process_id: &str,
        approve: bool,
        now: i64,
    ) -> Result<AgentActivityProcess, ActivityError> {
        if !auth.is_owner {
            return Err(ActivityError::new(
                "owner_approval_required",
                "Only the local owner can answer an agent permission request.",
            ));
        }
        if auth.revoked() {
            return Err(ActivityError::new(
                "authorization_revoked",
                "Authorization was revoked; the permission request cannot be answered.",
            ));
        }
        let record = self.load_record_in(process_id)?.ok_or_else(|| {
            ActivityError::new("activity_not_found", "Activity process was not found.")
        })?;
        if record.state != ActivityState::WaitingForPermission
            || record.pending_permission.is_none()
        {
            return Err(ActivityError::new(
                "process_not_waiting_for_permission",
                "This process is not waiting for a permission decision.",
            ));
        }
        let pending = record.pending_permission.clone().unwrap();
        if !approve {
            return self
                .store
                .database()
                .write(|tx| {
                    let mut record = self.load_record_tx(tx, process_id)?.ok_or_else(|| {
                        StorageError::Unavailable("activity process disappeared".into())
                    })?;
                    record.pending_permission = None;
                    record.waiting_reason = None;
                    record.state = ActivityState::Cancelled;
                    record.error_code = Some("permission_denied".into());
                    record.finished_at = Some(now);
                    record.updated_at = now;
                    record.result_summary =
                        Some("Permission denied by the owner; nothing was executed.".into());
                    Self::save_record_tx(tx, &mut record)?;
                    Self::append_event_tx(
                        tx,
                        &record.id,
                        now,
                        ActivityStream::Permission,
                        "permission_denied",
                    )?;
                    Self::append_event_tx(tx, &record.id, now, ActivityStream::State, "cancelled")?;
                    Ok(record)
                })
                .map_err(ActivityError::from);
        }
        let spec = local_developer_operation(&pending.operation).ok_or_else(|| {
            ActivityError::new(
                "operation_unavailable",
                "The approved operation is no longer in the allowlist.",
            )
        })?;
        let workspace = PathBuf::from(&pending.workspace);
        let mut record = self
            .store
            .database()
            .write(|tx| {
                let mut record = self.load_record_tx(tx, process_id)?.ok_or_else(|| {
                    StorageError::Unavailable("activity process disappeared".into())
                })?;
                record.pending_permission = None;
                record.waiting_reason = None;
                record.state = ActivityState::Running;
                record.updated_at = now;
                Self::save_record_tx(tx, &mut record)?;
                Self::append_event_tx(
                    tx,
                    &record.id,
                    now,
                    ActivityStream::Permission,
                    "permission_approved",
                )?;
                Self::append_event_tx(tx, &record.id, now, ActivityStream::State, "running")?;
                Ok(record)
            })
            .map_err(ActivityError::from)?;
        let cancel = self.cancellation.register(&record.id);
        let worker = ActivityWorker {
            store: self.store.clone(),
            profile_id: self.profile_id.clone(),
            process_id: record.id.clone(),
            agent_id: record.agent_id.clone(),
            workspace,
            spec,
            cancel,
            revoked: auth.revoked.clone(),
            timeout_ms: self.operation_timeout_ms,
            started_now: now,
        };
        let cancellation = self.cancellation.clone();
        let process_id = record.id.clone();
        std::thread::Builder::new()
            .name(format!("agent-activity-{}", record.id.replace(':', "_")))
            .spawn(move || {
                worker.run();
                cancellation.remove(&process_id);
            })
            .map_err(|_| {
                ActivityError::new(
                    "activity_worker_unavailable",
                    "Could not start the background activity worker.",
                )
            })?;
        // Return the persisted record as written before the worker thread runs; callers observe
        // completion by polling `load_process`.
        if let Some(persisted) = self.load_record_in(&record.id)? {
            record = persisted;
        }
        Ok(record)
    }

    fn load_record_tx(
        &self,
        tx: &rusqlite::Transaction<'_>,
        id: &str,
    ) -> Result<Option<AgentActivityProcess>, StorageError> {
        let json: Option<String> = tx
            .query_row(
                "SELECT record_json FROM agent_activity_processes WHERE id = ?1 AND profile_id = ?2",
                rusqlite::params![id, self.profile_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        match json {
            None => Ok(None),
            Some(json) => serde_json::from_str(&json)
                .map(Some)
                .map_err(|_| StorageError::Unavailable("activity record is invalid".into())),
        }
    }

    /// Pause/annotate a process for a dependency, user answer or explicit pause. Independent
    /// processes are untouched.
    pub fn set_waiting_state(
        &self,
        auth: &RoutingAuthorization,
        process_id: &str,
        state: ActivityState,
        reason: Option<&str>,
        now: i64,
    ) -> Result<AgentActivityProcess, ActivityError> {
        self.verify_actor(auth, auth.principal_id.as_str(), false)?;
        if !matches!(
            state,
            ActivityState::WaitingForDependency
                | ActivityState::WaitingForUserAnswer
                | ActivityState::Paused
        ) {
            return Err(ActivityError::new(
                "activity_invalid_state",
                "Only dependency/user-answer/paused states can be set explicitly.",
            ));
        }
        self.store
            .database()
            .write(|tx| {
                let mut record = self.load_record_tx(tx, process_id)?.ok_or_else(|| {
                    StorageError::Unavailable("activity process not found".into())
                })?;
                if !auth.is_owner && record.agent_id != auth.principal_id {
                    return Err(StorageError::Unavailable(
                        "activity identity mismatch".into(),
                    ));
                }
                if record.state.is_terminal() {
                    return Ok(record);
                }
                record.state = state;
                record.waiting_reason = reason.map(|value| bounded_chars(value, 120));
                record.updated_at = now;
                Self::save_record_tx(tx, &mut record)?;
                Self::append_event_tx(
                    tx,
                    &record.id,
                    now,
                    ActivityStream::State,
                    &format!(
                        "{}{}",
                        state.code(),
                        record
                            .waiting_reason
                            .as_deref()
                            .map(|value| format!(": {value}"))
                            .unwrap_or_default()
                    ),
                )?;
                Ok(record)
            })
            .map_err(ActivityError::from)
    }

    /// Resume a paused/waiting process (never resurrects a terminal process).
    pub fn resume_process(
        &self,
        auth: &RoutingAuthorization,
        process_id: &str,
        now: i64,
    ) -> Result<AgentActivityProcess, ActivityError> {
        self.verify_actor(auth, auth.principal_id.as_str(), false)?;
        self.store
            .database()
            .write(|tx| {
                let mut record = self.load_record_tx(tx, process_id)?.ok_or_else(|| {
                    StorageError::Unavailable("activity process not found".into())
                })?;
                if record.state.is_terminal() {
                    return Ok(record);
                }
                record.state = ActivityState::Running;
                record.waiting_reason = None;
                record.updated_at = now;
                Self::save_record_tx(tx, &mut record)?;
                Self::append_event_tx(tx, &record.id, now, ActivityStream::State, "running")?;
                Ok(record)
            })
            .map_err(ActivityError::from)
    }

    /// Answer a structured user question for a process waiting for a human answer. The answer is
    /// recorded as data (bounded) and the process resumes; no interaction happens through a
    /// terminal stream.
    pub fn answer_user_question(
        &self,
        auth: &RoutingAuthorization,
        process_id: &str,
        answer: &str,
        now: i64,
    ) -> Result<AgentActivityProcess, ActivityError> {
        self.verify_actor(auth, auth.principal_id.as_str(), false)?;
        let answer = answer.trim();
        if answer.is_empty() {
            return Err(ActivityError::new(
                "activity_invalid_arguments",
                "An answer is required.",
            ));
        }
        let bounded = bounded_chars(answer, 400);
        self.store
            .database()
            .write(|tx| {
                let mut record = self.load_record_tx(tx, process_id)?.ok_or_else(|| {
                    StorageError::Unavailable("activity process not found".into())
                })?;
                if !auth.is_owner && record.agent_id != auth.principal_id {
                    return Err(StorageError::Unavailable(
                        "activity identity mismatch".into(),
                    ));
                }
                if record.state != ActivityState::WaitingForUserAnswer {
                    return Err(StorageError::Unavailable(
                        "activity is not waiting for a user answer".into(),
                    ));
                }
                record.state = ActivityState::Running;
                record.waiting_reason = None;
                record.updated_at = now;
                Self::save_record_tx(tx, &mut record)?;
                Self::append_event_tx(
                    tx,
                    &record.id,
                    now,
                    ActivityStream::Progress,
                    &format!("user_answer: {bounded}"),
                )?;
                Self::append_event_tx(tx, &record.id, now, ActivityStream::State, "running")?;
                Ok(record)
            })
            .map_err(ActivityError::from)
    }

    /// Cancel a process. Closing its view never calls this; cancellation is an explicit action.
    pub fn cancel_process(
        &self,
        auth: &RoutingAuthorization,
        process_id: &str,
        now: i64,
    ) -> Result<AgentActivityProcess, ActivityError> {
        self.verify_actor(auth, auth.principal_id.as_str(), false)?;
        self.cancellation.request_cancel(process_id);
        self.store
            .database()
            .write(|tx| {
                let mut record = self.load_record_tx(tx, process_id)?.ok_or_else(|| {
                    StorageError::Unavailable("activity process not found".into())
                })?;
                if !auth.is_owner && record.agent_id != auth.principal_id {
                    return Err(StorageError::Unavailable(
                        "activity identity mismatch".into(),
                    ));
                }
                if record.state.is_terminal() {
                    return Ok(record);
                }
                record.state = ActivityState::Cancelled;
                record.pending_permission = None;
                record.waiting_reason = None;
                record.error_code = Some("cancelled".into());
                record.finished_at = Some(now);
                record.updated_at = now;
                Self::save_record_tx(tx, &mut record)?;
                Self::append_event_tx(tx, &record.id, now, ActivityStream::State, "cancelled")?;
                Ok(record)
            })
            .map_err(ActivityError::from)
    }

    /// Reconcile activities after a runtime restart: live workers do not survive the process, so
    /// previously running/waiting processes become paused (never presented as still running).
    pub fn reconcile_interrupted(&self, now: i64) -> Result<usize, ActivityError> {
        self.store
            .database()
            .write(|tx| {
                let mut statement = tx
                    .prepare(
                        "SELECT record_json FROM agent_activity_processes WHERE profile_id = ?1",
                    )
                    .map_err(map_sql_error)?;
                let rows: Vec<String> = statement
                    .query_map([&self.profile_id], |row| row.get::<_, String>(0))
                    .map_err(map_sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_error)?;
                drop(statement);
                let mut changed = 0usize;
                for row in rows {
                    let Ok(mut record) = serde_json::from_str::<AgentActivityProcess>(&row) else {
                        continue;
                    };
                    if record.state.is_terminal() || record.state == ActivityState::Paused {
                        continue;
                    }
                    record.state = ActivityState::Paused;
                    record.pending_permission = None;
                    record.waiting_reason = Some("runtime_restarted".into());
                    record.updated_at = now;
                    Self::save_record_tx(tx, &mut record)?;
                    Self::append_event_tx(
                        tx,
                        &record.id,
                        now,
                        ActivityStream::State,
                        "paused: runtime_restarted",
                    )?;
                    changed += 1;
                }
                Ok(changed)
            })
            .map_err(ActivityError::from)
    }

    pub fn list_processes(&self) -> Result<Vec<AgentActivityProcess>, ActivityError> {
        let rows: Vec<String> = self.store.database().read(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT record_json FROM agent_activity_processes WHERE profile_id = ?1 ORDER BY updated_at DESC, id ASC LIMIT ?2",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map(
                    rusqlite::params![self.profile_id, MAX_ACTIVITY_LIST as i64],
                    |row| row.get::<_, String>(0),
                )
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)
        })?;
        let mut records = Vec::new();
        for row in rows {
            if let Ok(record) = serde_json::from_str::<AgentActivityProcess>(&row) {
                records.push(record);
            }
        }
        Ok(records)
    }

    pub fn list_events(
        &self,
        process_id: &str,
        after_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<AgentActivityEvent>, ActivityError> {
        let limit = limit.clamp(1, 400) as i64;
        let after = after_seq.unwrap_or(0);
        let rows: Vec<(i64, i64, String, String)> = self.store.database().read(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT e.id, e.at, e.stream, e.text FROM agent_activity_events e \
                     JOIN agent_activity_processes p ON p.id = e.process_id \
                     WHERE e.process_id = ?1 AND p.profile_id = ?2 AND e.id > ?3 \
                     ORDER BY e.id ASC LIMIT ?4",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map(
                    rusqlite::params![process_id, self.profile_id, after, limit],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)
        })?;
        Ok(rows
            .into_iter()
            .map(|(seq, at, stream, text)| AgentActivityEvent {
                seq,
                at,
                stream: parse_stream(&stream),
                text,
            })
            .collect())
    }
}

fn parse_stream(code: &str) -> ActivityStream {
    match code {
        "stdout" => ActivityStream::Stdout,
        "stderr" => ActivityStream::Stderr,
        "progress" => ActivityStream::Progress,
        "error" => ActivityStream::Error,
        "state" => ActivityStream::State,
        "result" => ActivityStream::Result,
        "permission" => ActivityStream::Permission,
        _ => ActivityStream::Progress,
    }
}

fn bounded_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

struct ActivityAudit;
impl AuditSink for ActivityAudit {
    fn record(
        &mut self,
        _origin: &str,
        _operation: &str,
        _target: &str,
        _destination: &str,
        _verdict: Verdict,
        _note: &str,
    ) {
    }
}

struct ActivityWorker {
    store: crate::durable_tasks::SqliteTaskStore,
    profile_id: String,
    process_id: String,
    agent_id: String,
    workspace: PathBuf,
    spec: LocalDeveloperOperationSpec,
    cancel: Arc<AtomicBool>,
    revoked: Arc<AtomicBool>,
    timeout_ms: u64,
    started_now: i64,
}

impl ActivityWorker {
    fn run(self) {
        let transport = LocalProcessTransport {
            store: self.store.clone(),
            profile_id: self.profile_id.clone(),
            process_id: self.process_id.clone(),
            workspace: self.workspace.clone(),
            spec: self.spec,
            cancel: self.cancel.clone(),
            timeout_ms: self.timeout_ms,
            started_now: self.started_now,
        };
        let broker = ToolBroker::new(transport);
        let mut policy = Policy::for_user_profile(None);
        policy.approve_for_session(Operation::Execute);
        let mut audit = ActivityAudit;
        let request = ToolCallRequest {
            request_id: self.process_id.clone(),
            server: "agent_activity".into(),
            tool: "developer.local_command".into(),
            arguments: json!({
                "operation": self.spec.id,
                "workspace": self.workspace.to_string_lossy(),
            }),
            danger: Some(Danger::Mutating),
            reaches_network: false,
            trust: ToolTrust::Ask,
            approved_once: true,
            model: self.agent_id.clone(),
            connection_id: None,
            nested: None,
        };
        let revoked = self.revoked.clone();
        let now = self.started_now;
        let outcome = broker.call_with_clock(
            &policy,
            &mut audit,
            &request,
            || now,
            || {
                if revoked.load(Ordering::Acquire) {
                    return Err(Denial {
                        reason: DenialReason::Denied,
                        message: "authorization revoked before local operation call".into(),
                    });
                }
                Ok(())
            },
        );
        let at = now + 1;
        match outcome {
            ToolOutcome::Ran { result, .. } => {
                let exit_code = result.get("exit_code").and_then(Value::as_i64);
                let cancelled = result
                    .get("cancelled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let timed_out = result
                    .get("timed_out")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let stdout_tail = bounded_chars(
                    result
                        .get("stdout_tail")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    MAX_ACTIVITY_RESULTR_CHARS,
                );
                let stderr_tail = bounded_chars(
                    result
                        .get("stderr_tail")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    MAX_ACTIVITY_RESULTR_CHARS,
                );
                let summary = if !stdout_tail.trim().is_empty() {
                    stdout_tail
                } else if !stderr_tail.trim().is_empty() {
                    stderr_tail
                } else {
                    format!("exit_code={}", exit_code.unwrap_or(-1))
                };
                if timed_out {
                    self.finish(
                        ActivityState::Failed,
                        Some("operation_timeout"),
                        Some(summary),
                        exit_code,
                        "operation_timeout",
                        at,
                    );
                } else if cancelled || self.cancel.load(Ordering::Acquire) {
                    self.finish(
                        ActivityState::Cancelled,
                        Some("cancelled"),
                        Some(summary),
                        exit_code,
                        "cancelled",
                        at,
                    );
                } else if exit_code == Some(0) {
                    self.finish(
                        ActivityState::Completed,
                        None,
                        Some(summary),
                        exit_code,
                        "completed",
                        at,
                    );
                } else {
                    self.finish(
                        ActivityState::Failed,
                        Some("exit_nonzero"),
                        Some(summary),
                        exit_code,
                        "failed: exit_nonzero",
                        at,
                    );
                }
            }
            ToolOutcome::Denied { .. } => self.finish(
                ActivityState::Cancelled,
                Some("broker_denied"),
                Some("The broker refused to run the local developer operation.".into()),
                None,
                "cancelled: broker_denied",
                at,
            ),
            ToolOutcome::NeedsApproval { .. } => self.finish(
                ActivityState::WaitingForPermission,
                Some("approval_required"),
                Some("The broker requires explicit approval.".into()),
                None,
                "waiting_for_permission",
                at,
            ),
            ToolOutcome::Failed { error, .. } => {
                let code = if error.starts_with("operation_spawn_failed") {
                    "operation_spawn_failed"
                } else {
                    "operation_failed"
                };
                // Transport errors happen inside the already-approved attempt; report Unknown/
                // failed honestly, never as success.
                self.finish(
                    ActivityState::Failed,
                    Some(code),
                    Some(error),
                    None,
                    "failed",
                    at,
                );
            }
        }
    }

    fn finish(
        &self,
        state: ActivityState,
        error_code: Option<&str>,
        summary: Option<String>,
        exit_code: Option<i64>,
        event_text: &str,
        at: i64,
    ) {
        let _ = self.store.database().write(|tx| {
            let json: Option<String> = tx
                .query_row(
                    "SELECT record_json FROM agent_activity_processes WHERE id = ?1 AND profile_id = ?2",
                    rusqlite::params![self.process_id, self.profile_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            let Some(json) = json else {
                return Ok(());
            };
            let Ok(mut record) = serde_json::from_str::<AgentActivityProcess>(&json) else {
                return Ok(());
            };
            if record.state.is_terminal() {
                return Ok(());
            }
            record.state = state;
            record.pending_permission = None;
            record.waiting_reason = None;
            record.error_code = error_code.map(str::to_string);
            record.result_summary = summary;
            record.exit_code = exit_code.map(|value| value as i32);
            record.finished_at = Some(at);
            record.updated_at = at;
            AgentActivityService::save_record_tx(tx, &mut record)?;
            if let Some(summary) = &record.result_summary {
                AgentActivityService::append_event_tx(
                    tx,
                    &record.id,
                    at,
                    ActivityStream::Result,
                    summary,
                )?;
            }
            AgentActivityService::append_event_tx(
                tx,
                &record.id,
                at,
                ActivityStream::State,
                event_text,
            )?;
            Ok(())
        });
    }
}

struct LocalProcessTransport {
    store: crate::durable_tasks::SqliteTaskStore,
    profile_id: String,
    process_id: String,
    workspace: PathBuf,
    spec: LocalDeveloperOperationSpec,
    cancel: Arc<AtomicBool>,
    timeout_ms: u64,
    started_now: i64,
}

impl LocalProcessTransport {
    fn append(&self, stream: ActivityStream, text: &str) {
        let _ = self.store.database().write(|tx| {
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM agent_activity_processes WHERE id = ?1 AND profile_id = ?2",
                    rusqlite::params![self.process_id, self.profile_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            if exists.is_none() {
                return Ok(());
            }
            AgentActivityService::append_event_tx(
                tx,
                &self.process_id,
                self.started_now,
                stream,
                text,
            )?;
            Ok(())
        });
    }

    fn record_pid(&self, pid: u32) {
        let _ = self.store.database().write(|tx| {
            let json: Option<String> = tx
                .query_row(
                    "SELECT record_json FROM agent_activity_processes WHERE id = ?1 AND profile_id = ?2",
                    rusqlite::params![self.process_id, self.profile_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            let Some(json) = json else {
                return Ok(());
            };
            let Ok(mut record) = serde_json::from_str::<AgentActivityProcess>(&json) else {
                return Ok(());
            };
            if record.state.is_terminal() {
                return Ok(());
            }
            record.pid = Some(pid);
            AgentActivityService::save_record_tx(tx, &mut record)?;
            AgentActivityService::append_event_tx(
                tx,
                &record.id,
                self.started_now,
                ActivityStream::Progress,
                &format!("process_started pid={pid}"),
            )?;
            Ok(())
        });
    }
}

impl ToolTransport for LocalProcessTransport {
    fn call(&self, _server: &str, _tool: &str, _arguments: &Value) -> Result<Value, String> {
        let mut command = Command::new(self.spec.program);
        command
            .args(self.spec.args)
            .current_dir(&self.workspace)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Never forward credential-shaped environment variables to the child process.
        for key in [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "HERMES_API_KEY",
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_ACCESS_KEY_ID",
            "HF_TOKEN",
            "HUGGINGFACE_TOKEN",
        ] {
            command.env_remove(key);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("operation_spawn_failed: {error}"))?;
        let pid = child.id();
        self.record_pid(pid);
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (tx, rx) = mpsc::channel::<ReaderMessage>();
        if let Some(stdout) = stdout {
            spawn_reader(
                stdout,
                ActivityStream::Stdout,
                tx.clone(),
                MAX_STREAM_BYTES_PER_STREAM,
            );
        }
        if let Some(stderr) = stderr {
            spawn_reader(
                stderr,
                ActivityStream::Stderr,
                tx.clone(),
                MAX_STREAM_BYTES_PER_STREAM,
            );
        }
        drop(tx);
        let deadline = Instant::now() + Duration::from_millis(self.timeout_ms);
        let mut cancelled = false;
        let mut timed_out = false;
        let mut exit_code: Option<i32> = None;
        let mut stdout_tail: Vec<String> = Vec::new();
        let mut stderr_tail: Vec<String> = Vec::new();
        let mut stdout_bytes = 0usize;
        let mut stderr_bytes = 0usize;
        let mut stdout_truncated_note = false;
        let mut stderr_truncated_note = false;
        loop {
            loop {
                match rx.try_recv() {
                    Ok(ReaderMessage::Line { stream, text }) => {
                        let bytes = text.len();
                        let cap = match stream {
                            ActivityStream::Stdout => {
                                stdout_bytes = stdout_bytes.saturating_add(bytes);
                                stdout_bytes > MAX_STREAM_BYTES_PER_STREAM
                            }
                            _ => {
                                stderr_bytes = stderr_bytes.saturating_add(bytes);
                                stderr_bytes > MAX_STREAM_BYTES_PER_STREAM
                            }
                        };
                        if cap {
                            let already = match stream {
                                ActivityStream::Stdout => &mut stdout_truncated_note,
                                _ => &mut stderr_truncated_note,
                            };
                            if !*already {
                                *already = true;
                                self.append(
                                    stream,
                                    "[output truncated at the bounded retention limit]",
                                );
                            }
                            continue;
                        }
                        self.append(stream, &text);
                        let tail = match stream {
                            ActivityStream::Stdout => &mut stdout_tail,
                            _ => &mut stderr_tail,
                        };
                        tail.push(bounded_chars(&text, 160));
                        if tail.len() > 6 {
                            tail.remove(0);
                        }
                    }
                    Ok(ReaderMessage::Done) => {}
                    Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
                }
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_code = status.code();
                    break;
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    return Err(format!("operation_wait_failed: {error}"));
                }
            }
            if self.cancel.load(Ordering::Acquire) {
                cancelled = true;
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            if Instant::now() >= deadline {
                timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // Drain the remaining buffered lines after process exit.
        let drain_deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < drain_deadline {
            match rx.try_recv() {
                Ok(ReaderMessage::Line { stream, text }) => {
                    if stream == ActivityStream::Stdout {
                        if stdout_bytes <= MAX_STREAM_BYTES_PER_STREAM {
                            self.append(stream, &text);
                            stdout_tail.push(bounded_chars(&text, 160));
                            if stdout_tail.len() > 6 {
                                stdout_tail.remove(0);
                            }
                        }
                    } else if stderr_bytes <= MAX_STREAM_BYTES_PER_STREAM {
                        self.append(stream, &text);
                        stderr_tail.push(bounded_chars(&text, 160));
                        if stderr_tail.len() > 6 {
                            stderr_tail.remove(0);
                        }
                    }
                }
                Ok(ReaderMessage::Done) => {}
                Err(TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(TryRecvError::Disconnected) => break,
            }
        }
        Ok(json!({
            "operation": self.spec.id,
            "exit_code": exit_code,
            "cancelled": cancelled,
            "timed_out": timed_out,
            "stdout_tail": stdout_tail.join("\n"),
            "stderr_tail": stderr_tail.join("\n"),
        }))
    }

    fn declared_effect(
        &self,
        _server: &str,
        _tool: &str,
        _arguments: &Value,
    ) -> Option<DeclaredEffect> {
        Some(DeclaredEffect {
            operation: Operation::Execute,
            resource: self.workspace.clone(),
        })
    }
}

enum ReaderMessage {
    Line {
        stream: ActivityStream,
        text: String,
    },
    Done,
}

fn spawn_reader(
    reader: impl Read + Send + 'static,
    stream: ActivityStream,
    tx: mpsc::Sender<ReaderMessage>,
    _cap: usize,
) {
    let _ = std::thread::Builder::new()
        .name("agent-activity-reader".into())
        .spawn(move || {
            let mut buf = BufReader::new(reader);
            let mut line = String::new();
            loop {
                line.clear();
                match buf.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let text = line.trim_end_matches(['\r', '\n']).to_string();
                        if tx
                            .send(ReaderMessage::Line {
                                stream,
                                text: bounded_chars(&text, MAX_ACTIVITY_EVENT_CHARS),
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = tx.send(ReaderMessage::Done);
        });
}

#[cfg(test)]
mod tests;
