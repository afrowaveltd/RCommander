//! ORD.1 — transparent shared Order workspace.
//!
//! Orders are a coordination and visibility layer over the existing durable Task store, external
//! session identity/permissions and profile storage. They introduce no scheduler, execution
//! engine, permission authority, messaging system or second task database. Each order owns its
//! shared drawer (files + content-addressed revision objects) under the host profile's `orders/`
//! directory; personal residence, memory, mail and other customers' orders remain outside it.
//!
//! Visibility is scoped per order and evaluated from authenticated actors and stored participant
//! capabilities at every read/write boundary before any serialization. Owner CLI is the trusted
//! local administrator; external agents only ever act as their authenticated logical identity.

mod artifacts;
mod docs;
mod issues;
mod tasks;

use crate::durable_tasks::{SqliteTaskStore, TaskError, TaskStore, compute_digest};
use crate::session_store::{StorageError, map_sql_error};
use rc_core::checksum::{Algorithm, hash_bytes};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub use artifacts::{
    AddCommentRequest, CommentLocationStatus, OrderArtifactContent, OrderArtifactDiff,
    OrderArtifactRecord, OrderArtifactRevision, OrderArtifactWriteReceipt, OrderComment,
    OrderCommentView, OrderDecision, WriteArtifactRequest,
};
pub use docs::{
    DEFAULT_HANDOVER_BRIEF_BYTES, DocumentAvailability, DocumentBlockState,
    DocumentConflictResolution, DocumentHandoverBrief, DocumentTemplateVariant,
    MAX_DOCUMENT_SECTION_BYTES, ORDER_DOCUMENT_SCHEMA_VERSION, OrderDocumentBlockView,
    OrderDocumentConflict, OrderDocumentExport, OrderDocumentRecord, OrderDocumentState,
    OrderDocumentSummary, OrderDocumentSyncOutcome, OrderDocumentView, OrderDocumentsSyncReport,
};
pub use issues::{
    AddIssueRequest, OrderIssue, OrderIssueKind, OrderIssueList, OrderIssueStatus,
    UpdateIssueRequest,
};
pub use tasks::{
    OrderEvidenceReceipt, OrderTaskView, RecordTaskEvidenceRequest, SubmitTaskRequest,
};

pub const ORDER_SCHEMA_VERSION: u32 = 1;
pub const ORDER_ID_PREFIX: &str = "ord";
pub const MAX_ORDER_TITLE_CHARS: usize = 160;
pub const MAX_ORDER_TEXT_BYTES: usize = 16 * 1024;
pub const MAX_ORDER_SHORT_TEXT_BYTES: usize = 2 * 1024;
pub const MAX_ORDER_COMMENT_BYTES: usize = 8 * 1024;
pub const MAX_ORDER_ARTIFACT_BYTES: usize = 512 * 1024;
pub const MAX_ORDER_PATH_CHARS: usize = 240;
pub const MAX_ORDER_PARTICIPANTS: usize = 64;
pub const MAX_ORDER_EVENT_PAGE: usize = 200;
pub const DEFAULT_ORDER_EVENT_PAGE: usize = 50;
pub const ORDER_CONTENT_TRUST: &str = "data_only";

/// Categorized, secret-free order error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderError {
    code: &'static str,
    message: String,
}

impl OrderError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    pub fn code(&self) -> &'static str {
        self.code
    }
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for OrderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for OrderError {}

impl From<StorageError> for OrderError {
    fn from(error: StorageError) -> Self {
        let code = match error {
            StorageError::UnsupportedSchema { .. } => "order_schema_unsupported",
            StorageError::Corrupt(_) => "order_corrupt",
            StorageError::Locked(_) => "order_locked",
            StorageError::DiskFull(_) => "order_storage_full",
            StorageError::NotFound(_) => "order_not_found",
            StorageError::Conflict { .. } => "order_conflict",
            _ => "order_storage_error",
        };
        Self::new(code, error.detail())
    }
}

impl From<TaskError> for OrderError {
    fn from(error: TaskError) -> Self {
        match error {
            TaskError::InvalidTransition { from, to } => Self::new(
                "order_task_invalid_transition",
                format!(
                    "Task cannot transition from {} to {}.",
                    from.code(),
                    to.code()
                ),
            ),
            TaskError::Duplicate(id) => {
                Self::new("order_task_exists", format!("Task `{id}` already exists."))
            }
            TaskError::Storage(inner) => Self::from(inner),
            other => Self::new("order_task_error", other.to_string()),
        }
    }
}

fn invalid(message: impl Into<String>) -> OrderError {
    OrderError::new("order_invalid_arguments", message)
}
fn corrupt(message: impl Into<String>) -> OrderError {
    OrderError::new("order_corrupt", message)
}
fn not_found() -> OrderError {
    OrderError::new("order_not_found", "The order was not found.")
}

fn now_checked(now: i64) -> i64 {
    now
}

/// Authenticated actor. External identities come only from the active external session; the
/// local owner CLI is the trusted owner/administrator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OrderActor {
    Owner,
    External { principal_id: String },
}

impl OrderActor {
    pub fn owner() -> Self {
        Self::Owner
    }
    pub fn external(principal_id: impl Into<String>) -> Result<Self, OrderError> {
        let principal_id = principal_id.into();
        validate_principal(&principal_id)?;
        if principal_id == "owner" {
            return Err(invalid("`owner` is reserved for the local owner actor."));
        }
        Ok(Self::External { principal_id })
    }
    pub fn principal_id(&self) -> &str {
        match self {
            Self::Owner => "owner",
            Self::External { principal_id } => principal_id,
        }
    }
    pub fn kind_code(&self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::External { .. } => "external",
        }
    }
    pub fn is_owner(&self) -> bool {
        matches!(self, Self::Owner)
    }
}

fn validate_principal(principal: &str) -> Result<(), OrderError> {
    let trimmed = principal.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 160 {
        return Err(invalid("Principal id is empty or too long."));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid(
            "Principal id contains whitespace or control characters.",
        ));
    }
    Ok(())
}

fn validate_text(label: &str, value: &str, max_bytes: usize) -> Result<(), OrderError> {
    if value.len() > max_bytes {
        return Err(invalid(format!("{label} exceeds {max_bytes} bytes.")));
    }
    Ok(())
}

fn validate_required(label: &str, value: &str, max_bytes: usize) -> Result<(), OrderError> {
    if value.trim().is_empty() {
        return Err(invalid(format!("{label} is required.")));
    }
    validate_text(label, value, max_bytes)
}

fn bounded(value: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in value.chars().take(max_chars) {
        out.push(if ch == '\n' || ch == '\r' { ' ' } else { ch });
    }
    out.trim().to_string()
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}:{}", rc_core::random::random_hex(12))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderState {
    Created,
    Active,
    Paused,
    Completed,
    Cancelled,
}

impl OrderState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "created" => Self::Created,
            "active" => Self::Active,
            "paused" => Self::Paused,
            "completed" => Self::Completed,
            "cancelled" | "canceled" => Self::Cancelled,
            _ => return None,
        })
    }
    fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
}

/// Intellectual/business order outcome, distinct from technical execution failures (which are
/// recorded as events/technical_failure without turning the order into a cancellation).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderOutcome {
    Delivered,
    AcceptedWithNotes,
    Rejected,
    Inconclusive,
    NoChangeRequired,
}

impl OrderOutcome {
    pub fn code(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::AcceptedWithNotes => "accepted_with_notes",
            Self::Rejected => "rejected",
            Self::Inconclusive => "inconclusive",
            Self::NoChangeRequired => "no_change_required",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "delivered" => Self::Delivered,
            "accepted_with_notes" | "accepted-with-notes" => Self::AcceptedWithNotes,
            "rejected" => Self::Rejected,
            "inconclusive" => Self::Inconclusive,
            "no_change_required" | "no-change-required" | "no_change" => Self::NoChangeRequired,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderRole {
    Requester,
    Worker,
    Observer,
}

impl OrderRole {
    pub fn code(self) -> &'static str {
        match self {
            Self::Requester => "requester",
            Self::Worker => "worker",
            Self::Observer => "observer",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "requester" => Self::Requester,
            "worker" => Self::Worker,
            "observer" => Self::Observer,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderCapability {
    View,
    Comment,
    EditFiles,
    ManageTasks,
    ManageParticipants,
    Lifecycle,
    AssignmentChange,
    RequestChange,
    Handoff,
    Export,
}

impl OrderCapability {
    pub fn code(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Comment => "comment",
            Self::EditFiles => "edit_files",
            Self::ManageTasks => "manage_tasks",
            Self::ManageParticipants => "manage_participants",
            Self::Lifecycle => "lifecycle",
            Self::AssignmentChange => "assignment_change",
            Self::RequestChange => "request_change",
            Self::Handoff => "handoff",
            Self::Export => "export",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "view" | "observe" => Self::View,
            "comment" => Self::Comment,
            "edit_files" | "edit-files" => Self::EditFiles,
            "manage_tasks" | "manage-tasks" => Self::ManageTasks,
            "manage_participants" | "manage-participants" => Self::ManageParticipants,
            "lifecycle" => Self::Lifecycle,
            "assignment_change" | "assignment-change" => Self::AssignmentChange,
            "request_change" | "request-change" => Self::RequestChange,
            "handoff" => Self::Handoff,
            "export" => Self::Export,
            _ => return None,
        })
    }
}

pub fn default_capabilities(role: OrderRole) -> Vec<OrderCapability> {
    match role {
        OrderRole::Requester => vec![
            OrderCapability::View,
            OrderCapability::Comment,
            OrderCapability::EditFiles,
            OrderCapability::ManageTasks,
            OrderCapability::ManageParticipants,
            OrderCapability::Lifecycle,
            OrderCapability::AssignmentChange,
            OrderCapability::RequestChange,
            OrderCapability::Handoff,
            OrderCapability::Export,
        ],
        OrderRole::Worker => vec![
            OrderCapability::View,
            OrderCapability::Comment,
            OrderCapability::EditFiles,
            OrderCapability::ManageTasks,
            OrderCapability::RequestChange,
            OrderCapability::Handoff,
            OrderCapability::Export,
        ],
        OrderRole::Observer => vec![OrderCapability::View, OrderCapability::Export],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantState {
    Active,
    Removed,
}

impl ParticipantState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Removed => "removed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderRecord {
    pub schema_version: u32,
    pub id: String,
    pub requester_id: String,
    pub title: String,
    pub description: String,
    pub original_assignment: String,
    pub current_assignment_revision: u32,
    pub state: OrderState,
    #[serde(default)]
    pub outcome: Option<OrderOutcome>,
    #[serde(default)]
    pub outcome_note: Option<String>,
    #[serde(default)]
    pub cancellation_reason: Option<String>,
    /// Most recent technical execution failure summary; never a lifecycle cancellation.
    #[serde(default)]
    pub technical_failure: Option<String>,
    #[serde(default)]
    pub assigned_worker_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl OrderRecord {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderAssignmentRevision {
    pub schema_version: u32,
    pub order_id: String,
    pub revision: u32,
    pub title: String,
    pub description: String,
    pub assignment: String,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    pub created_by: String,
    #[serde(default)]
    pub change_request_id: Option<String>,
    pub created_at: i64,
    pub record_digest: String,
}

impl OrderAssignmentRevision {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderParticipant {
    pub schema_version: u32,
    pub order_id: String,
    pub principal_id: String,
    pub role: OrderRole,
    pub capabilities: Vec<OrderCapability>,
    pub state: ParticipantState,
    pub added_by: String,
    pub joined_at: i64,
    #[serde(default)]
    pub removed_at: Option<i64>,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl OrderParticipant {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
    pub fn has(&self, capability: OrderCapability) -> bool {
        self.state == ParticipantState::Active && self.capabilities.contains(&capability)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderTaskLink {
    pub order_id: String,
    pub task_id: String,
    pub assignment_revision: u32,
    pub relation: String,
    pub created_by: String,
    pub created_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeRequestStatus {
    Requested,
    Accepted,
    Rejected,
}

impl ChangeRequestStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderChangeRequest {
    pub schema_version: u32,
    pub id: String,
    pub order_id: String,
    pub requested_by: String,
    pub title: String,
    pub description: String,
    pub assignment: String,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    pub reason: String,
    pub base_revision: u32,
    pub status: ChangeRequestStatus,
    #[serde(default)]
    pub decided_by: Option<String>,
    #[serde(default)]
    pub decided_at: Option<i64>,
    #[serde(default)]
    pub decision_note: Option<String>,
    #[serde(default)]
    pub assignment_revision: Option<u32>,
    pub created_at: i64,
    pub record_digest: String,
}

impl OrderChangeRequest {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderCheckpointKind {
    Checkpoint,
    Handoff,
    Takeover,
}

impl OrderCheckpointKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Checkpoint => "checkpoint",
            Self::Handoff => "handoff",
            Self::Takeover => "takeover",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderArtifactSnapshot {
    pub artifact_id: String,
    pub path: String,
    pub revision: u32,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderCheckpoint {
    pub schema_version: u32,
    pub id: String,
    pub order_id: String,
    pub kind: OrderCheckpointKind,
    pub assignment_revision: u32,
    pub note: String,
    #[serde(default)]
    pub pending_next_step: Option<String>,
    pub created_by: String,
    pub task_ids: Vec<String>,
    pub artifact_revisions: Vec<OrderArtifactSnapshot>,
    pub created_at: i64,
    pub record_digest: String,
}

impl OrderCheckpoint {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderEventRecord {
    /// Monotonic per-database sequence; used as the durable replay cursor. Stored JSON carries 0
    /// so records remain immutable; loaders restore the column value.
    #[serde(default)]
    pub seq: i64,
    pub schema_version: u32,
    pub id: String,
    pub order_id: String,
    pub kind: String,
    pub actor_kind: String,
    pub actor_id: String,
    pub assignment_revision: u32,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub artifact_id: Option<String>,
    #[serde(default)]
    pub artifact_revision: Option<u32>,
    pub summary: String,
    pub detail: serde_json::Value,
    pub created_at: i64,
    pub record_digest: String,
}

impl OrderEventRecord {
    fn digest_with_zero_seq(&self) -> String {
        let mut copy = self.clone();
        copy.seq = 0;
        compute_digest(&copy)
    }
    pub fn seal(&mut self) {
        self.record_digest = self.digest_with_zero_seq();
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == self.digest_with_zero_seq()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderEventQuery {
    #[serde(default)]
    pub after_seq: i64,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderEventPage {
    pub order_id: String,
    pub events: Vec<OrderEventRecord>,
    pub next_cursor: i64,
    pub has_more: bool,
    pub acknowledged_seq: i64,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderSummary {
    pub id: String,
    pub requester_id: String,
    pub title: String,
    pub state: OrderState,
    pub current_assignment_revision: u32,
    pub assigned_worker_id: Option<String>,
    pub outcome: Option<OrderOutcome>,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderDetail {
    pub order: OrderRecord,
    pub assignment: OrderAssignmentRevision,
    pub revisions: Vec<OrderAssignmentRevision>,
    pub participants: Vec<OrderParticipant>,
    pub task_links: Vec<OrderTaskLink>,
    pub tasks: Vec<OrderTaskView>,
    pub artifacts: Vec<OrderArtifactRecord>,
    pub comments: Vec<OrderCommentView>,
    pub decisions: Vec<OrderDecision>,
    pub change_requests: Vec<OrderChangeRequest>,
    pub checkpoints: Vec<OrderCheckpoint>,
    pub event_count: usize,
    pub latest_event_seq: i64,
    pub my_capabilities: Vec<OrderCapability>,
    pub owner_admin: bool,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderExport {
    pub schema_version: u32,
    pub scope: String,
    pub exported_at: i64,
    pub exported_by: String,
    pub order: OrderRecord,
    pub assignment: OrderAssignmentRevision,
    pub revisions: Vec<OrderAssignmentRevision>,
    pub participants: Vec<OrderParticipant>,
    pub task_links: Vec<OrderTaskLink>,
    pub tasks: Vec<OrderTaskView>,
    pub artifacts: Vec<OrderArtifactRecord>,
    pub comments: Vec<OrderCommentView>,
    pub decisions: Vec<OrderDecision>,
    pub change_requests: Vec<OrderChangeRequest>,
    pub checkpoints: Vec<OrderCheckpoint>,
    pub events: Vec<OrderEventRecord>,
    #[serde(default)]
    pub documents: Vec<OrderDocumentExport>,
    #[serde(default)]
    pub issues: Vec<OrderIssue>,
    pub content_trust: String,
    pub excludes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateOrderRequest {
    /// Owner administrator only; external actors always become their own requester.
    #[serde(default)]
    pub requester_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub assignment: String,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InviteParticipantRequest {
    pub principal_id: String,
    pub role: OrderRole,
    #[serde(default)]
    pub capabilities: Option<Vec<OrderCapability>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssignmentChangeRequest {
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub assignment: String,
    pub reason: String,
    #[serde(default)]
    pub acceptance_criteria: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddDecisionRequest {
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub alternatives: Option<String>,
    #[serde(default)]
    pub unresolved: Option<String>,
}

#[derive(Clone)]
pub struct OrderService {
    store: SqliteTaskStore,
    root: PathBuf,
}

impl OrderService {
    pub fn new(store: SqliteTaskStore, root: impl AsRef<Path>) -> Self {
        Self {
            store,
            root: root.as_ref().to_path_buf(),
        }
    }
    pub fn store(&self) -> &SqliteTaskStore {
        &self.store
    }
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn with_write<T>(
        &self,
        action: impl FnOnce(&Transaction<'_>) -> Result<T, OrderError>,
    ) -> Result<T, OrderError> {
        let rich: RefCell<Option<OrderError>> = RefCell::new(None);
        let result = self.store.database().write(|tx| match action(tx) {
            Ok(value) => Ok(value),
            Err(error) => {
                *rich.borrow_mut() = Some(error);
                Err(StorageError::InvalidRecord("order_operation".into()))
            }
        });
        match result {
            Ok(value) => Ok(value),
            Err(error) => match rich.into_inner() {
                Some(order_error) => Err(order_error),
                None => Err(OrderError::from(error)),
            },
        }
    }

    fn with_read<T>(
        &self,
        action: impl FnOnce(&rusqlite::Connection) -> Result<T, OrderError>,
    ) -> Result<T, OrderError> {
        let rich: RefCell<Option<OrderError>> = RefCell::new(None);
        let result = self
            .store
            .database()
            .read(|connection| match action(connection) {
                Ok(value) => Ok(value),
                Err(error) => {
                    *rich.borrow_mut() = Some(error);
                    Err(StorageError::InvalidRecord("order_operation".into()))
                }
            });
        match result {
            Ok(value) => Ok(value),
            Err(error) => match rich.into_inner() {
                Some(order_error) => Err(order_error),
                None => Err(OrderError::from(error)),
            },
        }
    }

    fn order_dir_name(order_id: &str) -> Result<String, OrderError> {
        let Some(hex) = order_id.strip_prefix("ord:") else {
            return Err(corrupt("Order id has an unsupported prefix."));
        };
        if hex.len() != 24 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(corrupt("Order id has an invalid identity."));
        }
        Ok(format!("ord_{hex}"))
    }

    pub fn order_root(&self, order_id: &str) -> Result<PathBuf, OrderError> {
        Ok(self.root.join(Self::order_dir_name(order_id)?))
    }

    pub fn drawer_root(&self, order_id: &str) -> Result<PathBuf, OrderError> {
        Ok(self.order_root(order_id)?.join("drawer"))
    }

    fn objects_root(&self, order_id: &str) -> Result<PathBuf, OrderError> {
        Ok(self.order_root(order_id)?.join("objects"))
    }

    // ------------------------------------------------------------------ authorization

    fn authorize_conn(
        &self,
        conn: &rusqlite::Connection,
        actor: &OrderActor,
        order_id: &str,
        capability: OrderCapability,
    ) -> Result<(OrderRecord, Option<OrderParticipant>), OrderError> {
        let order = load_order_conn(conn, order_id)?;
        if actor.is_owner() {
            return Ok((order, None));
        }
        let participant = load_participant_conn(conn, order_id, actor.principal_id())?;
        let Some(participant) = participant else {
            return Err(not_found());
        };
        if participant.state != ParticipantState::Active {
            return Err(not_found());
        }
        if !participant.has(capability) {
            return Err(OrderError::new(
                "order_capability_denied",
                format!(
                    "This participant lacks the `{}` capability for the order.",
                    capability.code()
                ),
            ));
        }
        Ok((order, Some(participant)))
    }

    fn authorize_tx(
        &self,
        tx: &Transaction<'_>,
        actor: &OrderActor,
        order_id: &str,
        capability: OrderCapability,
    ) -> Result<(OrderRecord, Option<OrderParticipant>), OrderError> {
        let order = load_order_tx(tx, order_id)?;
        if actor.is_owner() {
            return Ok((order, None));
        }
        let participant = load_participant_tx(tx, order_id, actor.principal_id())?;
        let Some(participant) = participant else {
            return Err(not_found());
        };
        if participant.state != ParticipantState::Active {
            return Err(not_found());
        }
        if !participant.has(capability) {
            return Err(OrderError::new(
                "order_capability_denied",
                format!(
                    "This participant lacks the `{}` capability for the order.",
                    capability.code()
                ),
            ));
        }
        Ok((order, Some(participant)))
    }

    // ------------------------------------------------------------------ order creation and queries

    pub fn create_order(
        &self,
        actor: &OrderActor,
        request: CreateOrderRequest,
        now: i64,
    ) -> Result<OrderDetail, OrderError> {
        let now = now_checked(now);
        validate_required("title", &request.title, MAX_ORDER_TITLE_CHARS * 4)?;
        if request.title.chars().count() > MAX_ORDER_TITLE_CHARS {
            return Err(invalid(format!(
                "title exceeds {MAX_ORDER_TITLE_CHARS} characters."
            )));
        }
        validate_text("description", &request.description, MAX_ORDER_TEXT_BYTES)?;
        validate_required("assignment", &request.assignment, MAX_ORDER_TEXT_BYTES)?;
        if request.acceptance_criteria.len() > 32 {
            return Err(invalid("At most 32 acceptance criteria are allowed."));
        }
        for criterion in &request.acceptance_criteria {
            validate_required(
                "acceptance criterion",
                criterion,
                MAX_ORDER_SHORT_TEXT_BYTES,
            )?;
        }
        let requester_id = match (&request.requester_id, actor) {
            (Some(requested), actor) if actor.is_owner() => {
                validate_principal(requested)?;
                if requested != "owner" && requested.starts_with("owner") {
                    return Err(invalid("`owner` is reserved for the local owner actor."));
                }
                requested.clone()
            }
            (Some(_), _) => {
                return Err(OrderError::new(
                    "order_identity_not_allowed",
                    "Only the local owner administrator may set a different requester identity.",
                ));
            }
            (None, actor) => actor.principal_id().to_string(),
        };
        let order_id = new_id(ORDER_ID_PREFIX);
        // Create the separated shared-drawer directories first; an orphaned empty directory is
        // harmless if the database transaction below fails.
        std::fs::create_dir_all(self.drawer_root(&order_id)?).map_err(|error| {
            OrderError::new(
                "order_drawer_io_error",
                format!("Order drawer directory could not be created: {error}"),
            )
        })?;
        std::fs::create_dir_all(self.objects_root(&order_id)?).map_err(|error| {
            OrderError::new(
                "order_drawer_io_error",
                format!("Order object directory could not be created: {error}"),
            )
        })?;
        let sealed = self.with_write(|tx| {
            let mut order = OrderRecord {
                schema_version: ORDER_SCHEMA_VERSION,
                id: order_id.clone(),
                requester_id: requester_id.clone(),
                title: request.title.trim().to_string(),
                description: request.description.trim().to_string(),
                original_assignment: request.assignment.clone(),
                current_assignment_revision: 1,
                state: OrderState::Created,
                outcome: None,
                outcome_note: None,
                cancellation_reason: None,
                technical_failure: None,
                assigned_worker_id: None,
                created_at: now,
                updated_at: now,
                record_revision: 1,
                record_digest: String::new(),
            };
            order.seal();
            insert_order_tx(tx, &order)?;
            let mut revision = OrderAssignmentRevision {
                schema_version: ORDER_SCHEMA_VERSION,
                order_id: order_id.clone(),
                revision: 1,
                title: order.title.clone(),
                description: order.description.clone(),
                assignment: request.assignment.clone(),
                acceptance_criteria: request.acceptance_criteria.clone(),
                created_by: actor.principal_id().to_string(),
                change_request_id: None,
                created_at: now,
                record_digest: String::new(),
            };
            revision.seal();
            insert_revision_tx(tx, &revision)?;
            let mut requester = OrderParticipant {
                schema_version: ORDER_SCHEMA_VERSION,
                order_id: order_id.clone(),
                principal_id: requester_id.clone(),
                role: OrderRole::Requester,
                capabilities: default_capabilities(OrderRole::Requester),
                state: ParticipantState::Active,
                added_by: actor.principal_id().to_string(),
                joined_at: now,
                removed_at: None,
                updated_at: now,
                record_revision: 1,
                record_digest: String::new(),
            };
            requester.seal();
            insert_participant_tx(tx, &requester)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "order_created",
                &bounded(&order.title, 120),
                serde_json::json!({
                    "requester_id": requester_id,
                    "assignment_revision": 1,
                    "title": order.title,
                }),
                None,
                None,
                None,
                now,
            )?;
            Ok(order_id.clone())
        })?;
        if let Err(error) = self.initialize_documents_after_create(actor, &sealed, now) {
            let _ = self.with_write(|tx| {
                let order = load_order_tx(tx, &sealed)?;
                append_event_tx(
                    tx,
                    &order,
                    actor,
                    "document_initialization_failed",
                    "Standard Order document initialization failed and can be retried",
                    serde_json::json!({
                        "error_code": error.code(),
                        "recoverable": true,
                    }),
                    None,
                    None,
                    None,
                    now,
                )?;
                Ok(())
            });
        }
        self.get_order(actor, &sealed)
    }

    pub fn list_orders(&self, actor: &OrderActor) -> Result<Vec<OrderSummary>, OrderError> {
        self.with_read(|conn| {
            let mut statement = if actor.is_owner() {
                conn.prepare(
                    "SELECT record_json, \
                     COALESCE((SELECT MAX(created_at) FROM order_events e WHERE e.order_id = orders.id), updated_at) \
                     AS latest FROM orders ORDER BY latest DESC, id ASC LIMIT 500",
                )
                .map_err(map_sql_error)?
            } else {
                conn.prepare(
                    "SELECT o.record_json, \
                     COALESCE((SELECT MAX(created_at) FROM order_events e WHERE e.order_id = o.id), o.updated_at) \
                     AS latest FROM orders o JOIN order_participants p ON p.order_id = o.id \
                     WHERE p.principal_id = ?1 AND p.state = 'active' \
                     ORDER BY latest DESC, o.id ASC LIMIT 500",
                )
                .map_err(map_sql_error)?
            };
            let rows: Vec<(String, i64)> = if actor.is_owner() {
                statement
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                    .map_err(map_sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_error)?
            } else {
                statement
                    .query_map([actor.principal_id()], |row| Ok((row.get(0)?, row.get(1)?)))
                    .map_err(map_sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_error)?
            };
            let mut out = Vec::new();
            for (json, latest) in rows {
                let order = parse_order(&json)?;
                out.push(OrderSummary {
                    id: order.id,
                    requester_id: order.requester_id,
                    title: order.title,
                    state: order.state,
                    current_assignment_revision: order.current_assignment_revision,
                    assigned_worker_id: order.assigned_worker_id,
                    outcome: order.outcome,
                    created_at: order.created_at,
                    updated_at: latest.max(order.updated_at),
                    record_revision: order.record_revision,
                    content_trust: ORDER_CONTENT_TRUST.to_string(),
                });
            }
            Ok(out)
        })
    }

    pub fn get_order(&self, actor: &OrderActor, order_id: &str) -> Result<OrderDetail, OrderError> {
        let (
            order,
            my_capabilities,
            owner_admin,
            assignment,
            revisions,
            participants,
            task_links,
            artifacts,
            comments,
            decisions,
            change_requests,
            checkpoints,
            event_count,
            latest_event_seq,
        ) = self.with_read(|conn| {
            let (order, participant) =
                self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
            let assignment = load_revision_conn(conn, order_id, order.current_assignment_revision)?;
            let revisions = load_revisions_conn(conn, order_id)?;
            let participants = load_participants_conn(conn, order_id)?;
            let task_links = load_task_links_conn(conn, order_id)?;
            let artifacts = load_artifacts_conn(conn, order_id)?
                .into_iter()
                .filter(|artifact| docs::definition_for_path(&artifact.path).is_none())
                .collect();
            let comments_raw = load_comments_conn(conn, order_id)?;
            let mut comments = Vec::new();
            for comment in comments_raw {
                comments.push(self.comment_view_conn(conn, &order, comment)?);
            }
            let decisions = load_decisions_conn(conn, order_id)?;
            let change_requests = load_change_requests_conn(conn, order_id)?;
            let checkpoints = load_checkpoints_conn(conn, order_id)?;
            let event_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM order_events WHERE order_id = ?1",
                    [order_id],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            let latest_event_seq: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM order_events WHERE order_id = ?1",
                    [order_id],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            Ok((
                order,
                if actor.is_owner() {
                    default_capabilities(OrderRole::Requester)
                } else {
                    participant.map(|p| p.capabilities).unwrap_or_default()
                },
                actor.is_owner(),
                assignment,
                revisions,
                participants,
                task_links,
                artifacts,
                comments,
                decisions,
                change_requests,
                checkpoints,
                event_count.max(0) as usize,
                latest_event_seq,
            ))
        })?;
        // Task rows are read through the TaskStore outside the order read connection so the
        // serialized SQLite connection is never re-locked.
        let mut tasks = Vec::new();
        for link in &task_links {
            let task = self
                .store
                .load_task(&link.task_id)
                .map_err(OrderError::from)?;
            tasks.push(OrderTaskView {
                link: link.clone(),
                task,
                content_trust: ORDER_CONTENT_TRUST.to_string(),
            });
        }
        Ok(OrderDetail {
            my_capabilities,
            owner_admin,
            order,
            assignment,
            revisions,
            participants,
            task_links,
            tasks,
            artifacts,
            comments,
            decisions,
            change_requests,
            checkpoints,
            event_count,
            latest_event_seq,
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        })
    }

    // ------------------------------------------------------------------ events and replay

    pub fn events(
        &self,
        actor: &OrderActor,
        order_id: &str,
        query: &OrderEventQuery,
    ) -> Result<OrderEventPage, OrderError> {
        let limit = query
            .limit
            .unwrap_or(DEFAULT_ORDER_EVENT_PAGE)
            .clamp(1, MAX_ORDER_EVENT_PAGE);
        let after = query.after_seq.max(0);
        self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
            let mut statement = conn
                .prepare(
                    "SELECT seq, record_json FROM order_events \
                     WHERE order_id = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map(params![order_id, after, (limit + 1) as i64], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(map_sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_error)?;
            let mut events = Vec::new();
            for (seq, json) in rows {
                let mut event = parse_event(&json)?;
                event.seq = seq;
                events.push(event);
            }
            let has_more = events.len() > limit;
            if has_more {
                events.truncate(limit);
            }
            let next_cursor = events.last().map(|event| event.seq).unwrap_or(after);
            let acknowledged_seq: i64 = conn
                .query_row(
                    "SELECT acknowledged_seq FROM order_event_acks WHERE order_id = ?1 AND principal_id = ?2",
                    params![order_id, actor.principal_id()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?
                .unwrap_or(0);
            Ok(OrderEventPage {
                order_id: order_id.to_string(),
                events,
                next_cursor,
                has_more,
                acknowledged_seq,
                content_trust: ORDER_CONTENT_TRUST.to_string(),
            })
        })
    }

    pub fn acknowledge_events(
        &self,
        actor: &OrderActor,
        order_id: &str,
        seq: i64,
        now: i64,
    ) -> Result<i64, OrderError> {
        if seq < 0 {
            return Err(invalid("Acknowledgement cursor must not be negative."));
        }
        self.with_write(|tx| {
            self.authorize_tx(tx, actor, order_id, OrderCapability::View)?;
            let max_seq: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM order_events WHERE order_id = ?1",
                    [order_id],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            let target = seq.min(max_seq);
            let previous: Option<i64> = tx
                .query_row(
                    "SELECT acknowledged_seq FROM order_event_acks WHERE order_id = ?1 AND principal_id = ?2",
                    params![order_id, actor.principal_id()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            let next = previous.unwrap_or(0).max(target);
            tx.execute(
                "INSERT INTO order_event_acks(order_id, principal_id, acknowledged_seq, updated_at) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(order_id, principal_id) DO UPDATE SET \
                 acknowledged_seq = excluded.acknowledged_seq, updated_at = excluded.updated_at",
                params![order_id, actor.principal_id(), next, now],
            )
            .map_err(map_sql_error)?;
            Ok(next)
        })
    }

    // ------------------------------------------------------------------ lifecycle

    fn transition_order(
        &self,
        actor: &OrderActor,
        order_id: &str,
        capability: OrderCapability,
        now: i64,
        mutate: impl FnOnce(&mut OrderRecord) -> Result<(String, String, serde_json::Value), OrderError>,
    ) -> Result<OrderDetail, OrderError> {
        self.with_write(|tx| {
            let (mut order, _) = self.authorize_tx(tx, actor, order_id, capability)?;
            let previous = order.state;
            let (kind, summary, detail) = mutate(&mut order)?;
            if order.state == previous {
                return Err(OrderError::new(
                    "order_invalid_transition",
                    format!("Order is already in state `{}`.", previous.code()),
                ));
            }
            order.updated_at = now;
            order.record_revision = order.record_revision.saturating_add(1);
            order.seal();
            update_order_tx(tx, &order)?;
            append_event_tx(
                tx,
                &order,
                actor,
                &kind,
                &bounded(&summary, 200),
                detail,
                None,
                None,
                None,
                now,
            )?;
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        self.get_order(actor, order_id)
    }

    pub fn activate_order(
        &self,
        actor: &OrderActor,
        order_id: &str,
        now: i64,
    ) -> Result<OrderDetail, OrderError> {
        self.transition_order(actor, order_id, OrderCapability::Lifecycle, now, |order| {
            if order.state != OrderState::Created {
                return Err(OrderError::new(
                    "order_invalid_transition",
                    "Only a created order can be activated.",
                ));
            }
            order.state = OrderState::Active;
            Ok((
                "order_activated".into(),
                "Order activated".into(),
                serde_json::json!({"state": "active", "assignment_revision": order.current_assignment_revision}),
            ))
        })
    }

    pub fn pause_order(
        &self,
        actor: &OrderActor,
        order_id: &str,
        note: Option<String>,
        now: i64,
    ) -> Result<OrderDetail, OrderError> {
        if let Some(note) = &note {
            validate_text("pause note", note, MAX_ORDER_SHORT_TEXT_BYTES)?;
        }
        self.transition_order(actor, order_id, OrderCapability::Lifecycle, now, |order| {
            if !matches!(order.state, OrderState::Created | OrderState::Active) {
                return Err(OrderError::new(
                    "order_invalid_transition",
                    "Only a created or active order can be paused.",
                ));
            }
            order.state = OrderState::Paused;
            Ok((
                "order_paused".into(),
                "Order paused".into(),
                serde_json::json!({"state": "paused", "note": note}),
            ))
        })
    }

    pub fn resume_order(
        &self,
        actor: &OrderActor,
        order_id: &str,
        note: Option<String>,
        now: i64,
    ) -> Result<OrderDetail, OrderError> {
        if let Some(note) = &note {
            validate_text("resume note", note, MAX_ORDER_SHORT_TEXT_BYTES)?;
        }
        self.transition_order(actor, order_id, OrderCapability::Lifecycle, now, |order| {
            if order.state != OrderState::Paused {
                return Err(OrderError::new(
                    "order_invalid_transition",
                    "Only a paused order can be resumed.",
                ));
            }
            order.state = OrderState::Active;
            Ok((
                "order_resumed".into(),
                "Order resumed".into(),
                serde_json::json!({"state": "active", "note": note}),
            ))
        })
    }

    pub fn complete_order(
        &self,
        actor: &OrderActor,
        order_id: &str,
        outcome: OrderOutcome,
        outcome_note: Option<String>,
        now: i64,
    ) -> Result<OrderDetail, OrderError> {
        if let Some(note) = &outcome_note {
            validate_text("outcome note", note, MAX_ORDER_SHORT_TEXT_BYTES)?;
        }
        self.transition_order(actor, order_id, OrderCapability::Lifecycle, now, |order| {
            if !matches!(order.state, OrderState::Active | OrderState::Paused) {
                return Err(OrderError::new(
                    "order_invalid_transition",
                    "Only an active or paused order can be completed.",
                ));
            }
            order.state = OrderState::Completed;
            order.outcome = Some(outcome);
            order.outcome_note = outcome_note.clone();
            Ok((
                "order_completed".into(),
                format!("Order completed ({})", outcome.code()),
                serde_json::json!({
                    "state": "completed",
                    "outcome": outcome.code(),
                    "outcome_note": outcome_note,
                    "assignment_revision": order.current_assignment_revision,
                }),
            ))
        })
    }

    pub fn cancel_order(
        &self,
        actor: &OrderActor,
        order_id: &str,
        reason: String,
        now: i64,
    ) -> Result<OrderDetail, OrderError> {
        validate_required("cancellation reason", &reason, MAX_ORDER_SHORT_TEXT_BYTES)?;
        self.transition_order(actor, order_id, OrderCapability::Lifecycle, now, |order| {
            if order.state.is_terminal() {
                return Err(OrderError::new(
                    "order_invalid_transition",
                    "A terminal order cannot be cancelled.",
                ));
            }
            order.state = OrderState::Cancelled;
            order.cancellation_reason = Some(reason.clone());
            Ok((
                "order_cancelled".into(),
                "Order cancelled".into(),
                serde_json::json!({
                    "state": "cancelled",
                    "reason": reason,
                    "technical_failure_preserved": order.technical_failure,
                }),
            ))
        })
    }

    /// Record a technical execution failure without cancelling the order or inventing a business
    /// outcome. Visible to all authorized participants as an order event.
    pub fn record_technical_failure(
        &self,
        actor: &OrderActor,
        order_id: &str,
        summary: String,
        task_id: Option<String>,
        now: i64,
    ) -> Result<OrderDetail, OrderError> {
        validate_required(
            "technical failure summary",
            &summary,
            MAX_ORDER_SHORT_TEXT_BYTES,
        )?;
        self.with_write(|tx| {
            let (mut order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::ManageTasks)?;
            if order.state.is_terminal() {
                return Err(OrderError::new(
                    "order_invalid_transition",
                    "A terminal order cannot record new work failures.",
                ));
            }
            if let Some(task_id) = &task_id
                && load_task_link_tx(tx, order_id, task_id)?.is_none()
            {
                return Err(OrderError::new(
                    "order_task_not_found",
                    "The task does not belong to this order.",
                ));
            }
            order.technical_failure = Some(summary.clone());
            order.updated_at = now;
            order.record_revision = order.record_revision.saturating_add(1);
            order.seal();
            update_order_tx(tx, &order)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "technical_failure",
                &bounded(&summary, 200),
                serde_json::json!({
                    "summary": summary,
                    "task_id": task_id,
                    "state_unchanged": order.state.code(),
                    "outcome_unchanged": order.outcome.map(OrderOutcome::code),
                }),
                task_id.as_deref(),
                None,
                None,
                now,
            )?;
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        self.get_order(actor, order_id)
    }

    // ------------------------------------------------------------------ participants

    pub fn invite_participant(
        &self,
        actor: &OrderActor,
        order_id: &str,
        request: InviteParticipantRequest,
        now: i64,
    ) -> Result<OrderDetail, OrderError> {
        validate_principal(&request.principal_id)?;
        if request.principal_id == "owner" && !actor.is_owner() {
            return Err(invalid("`owner` is reserved for the local owner actor."));
        }
        let capabilities = match request.capabilities {
            Some(list) => {
                if list.is_empty() || list.len() > 16 {
                    return Err(invalid(
                        "Capabilities must contain between 1 and 16 entries.",
                    ));
                }
                let mut seen = BTreeSet::new();
                let mut out = Vec::new();
                for capability in list {
                    if seen.insert(capability) {
                        out.push(capability);
                    }
                }
                if !out.contains(&OrderCapability::View) {
                    out.insert(0, OrderCapability::View);
                }
                out
            }
            None => default_capabilities(request.role),
        };
        self.with_write(|tx| {
            let (mut order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::ManageParticipants)?;
            if order.state.is_terminal() {
                return Err(OrderError::new(
                    "order_invalid_transition",
                    "Participants cannot be changed on a terminal order.",
                ));
            }
            let count: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM order_participants WHERE order_id = ?1 AND state = 'active'",
                    [order_id],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            let existing = load_participant_tx(tx, order_id, &request.principal_id)?;
            if let Some(existing) = existing {
                if existing.state == ParticipantState::Active {
                    return Err(OrderError::new(
                        "order_participant_exists",
                        "The principal is already an active participant.",
                    ));
                }
                if count as usize >= MAX_ORDER_PARTICIPANTS {
                    return Err(OrderError::new(
                        "order_participant_limit",
                        "The order has reached its bounded participant limit.",
                    ));
                }
                let mut updated = existing;
                updated.role = request.role;
                updated.capabilities = capabilities;
                updated.state = ParticipantState::Active;
                updated.removed_at = None;
                updated.added_by = actor.principal_id().to_string();
                updated.joined_at = now;
                updated.updated_at = now;
                updated.record_revision = updated.record_revision.saturating_add(1);
                updated.seal();
                update_participant_tx(tx, &updated)?;
                append_event_tx(
                    tx,
                    &order,
                    actor,
                    "participant_joined",
                    &format!("Participant {} joined as {}", updated.principal_id, updated.role.code()),
                    serde_json::json!({
                        "principal_id": updated.principal_id,
                        "role": updated.role.code(),
                        "capabilities": updated.capabilities.iter().map(|c| c.code()).collect::<Vec<_>>(),
                        "rejoined": true,
                    }),
                    None,
                    None,
                    None,
                    now,
                )?;
            } else {
                if count as usize >= MAX_ORDER_PARTICIPANTS {
                    return Err(OrderError::new(
                        "order_participant_limit",
                        "The order has reached its bounded participant limit.",
                    ));
                }
                let mut participant = OrderParticipant {
                    schema_version: ORDER_SCHEMA_VERSION,
                    order_id: order_id.to_string(),
                    principal_id: request.principal_id.clone(),
                    role: request.role,
                    capabilities,
                    state: ParticipantState::Active,
                    added_by: actor.principal_id().to_string(),
                    joined_at: now,
                    removed_at: None,
                    updated_at: now,
                    record_revision: 1,
                    record_digest: String::new(),
                };
                participant.seal();
                insert_participant_tx(tx, &participant)?;
                append_event_tx(
                    tx,
                    &order,
                    actor,
                    "participant_joined",
                    &format!(
                        "Participant {} joined as {}",
                        participant.principal_id,
                        participant.role.code()
                    ),
                    serde_json::json!({
                        "principal_id": participant.principal_id,
                        "role": participant.role.code(),
                        "capabilities": participant.capabilities.iter().map(|c| c.code()).collect::<Vec<_>>(),
                        "rejoined": false,
                    }),
                    None,
                    None,
                    None,
                    now,
                )?;
            }
            order.updated_at = now;
            order.seal();
            update_order_tx(tx, &order)?;
            Ok(())
        })?;
        self.get_order(actor, order_id)
    }

    pub fn remove_participant(
        &self,
        actor: &OrderActor,
        order_id: &str,
        principal_id: &str,
        now: i64,
    ) -> Result<OrderDetail, OrderError> {
        validate_principal(principal_id)?;
        self.with_write(|tx| {
            let (mut order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::ManageParticipants)?;
            if actor.principal_id() == principal_id && !actor.is_owner() {
                return Err(OrderError::new(
                    "order_capability_denied",
                    "A participant cannot remove themselves; ask the requester or owner.",
                ));
            }
            if order.requester_id == principal_id {
                return Err(OrderError::new(
                    "order_requester_protected",
                    "The requester cannot be removed from their own order.",
                ));
            }
            let Some(mut participant) = load_participant_tx(tx, order_id, principal_id)? else {
                return Err(OrderError::new(
                    "order_participant_not_found",
                    "The participant was not found on this order.",
                ));
            };
            if participant.state == ParticipantState::Removed {
                return Err(OrderError::new(
                    "order_participant_not_found",
                    "The participant is already removed from this order.",
                ));
            }
            participant.state = ParticipantState::Removed;
            participant.removed_at = Some(now);
            participant.updated_at = now;
            participant.record_revision = participant.record_revision.saturating_add(1);
            participant.seal();
            update_participant_tx(tx, &participant)?;
            if order.assigned_worker_id.as_deref() == Some(principal_id) {
                order.assigned_worker_id = None;
            }
            order.updated_at = now;
            order.record_revision = order.record_revision.saturating_add(1);
            order.seal();
            update_order_tx(tx, &order)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "participant_removed",
                &format!("Participant {principal_id} removed from the order"),
                serde_json::json!({
                    "principal_id": principal_id,
                    "workspace_preserved": true,
                }),
                None,
                None,
                None,
                now,
            )?;
            Ok(())
        })?;
        self.get_order(actor, order_id)
    }

    // ------------------------------------------------------------------ assignment revisions

    pub fn request_assignment_change(
        &self,
        actor: &OrderActor,
        order_id: &str,
        request: AssignmentChangeRequest,
        now: i64,
    ) -> Result<OrderChangeRequest, OrderError> {
        validate_required("title", &request.title, MAX_ORDER_TITLE_CHARS * 4)?;
        if request.title.chars().count() > MAX_ORDER_TITLE_CHARS {
            return Err(invalid("Assignment title is too long."));
        }
        validate_text("description", &request.description, MAX_ORDER_TEXT_BYTES)?;
        validate_required("assignment", &request.assignment, MAX_ORDER_TEXT_BYTES)?;
        validate_required("reason", &request.reason, MAX_ORDER_SHORT_TEXT_BYTES)?;
        if let Some(criteria) = &request.acceptance_criteria {
            if criteria.len() > 32 {
                return Err(invalid("At most 32 acceptance criteria are allowed."));
            }
            for criterion in criteria {
                validate_required(
                    "acceptance criterion",
                    criterion,
                    MAX_ORDER_SHORT_TEXT_BYTES,
                )?;
            }
        }
        let mut created = None;
        self.with_write(|tx| {
            let (order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::RequestChange)?;
            if order.state.is_terminal() {
                return Err(OrderError::new(
                    "order_invalid_transition",
                    "A terminal order cannot accept a change request.",
                ));
            }
            let mut change = OrderChangeRequest {
                schema_version: ORDER_SCHEMA_VERSION,
                id: new_id("ocreq"),
                order_id: order_id.to_string(),
                requested_by: actor.principal_id().to_string(),
                title: request.title.trim().to_string(),
                description: request.description.trim().to_string(),
                assignment: request.assignment.clone(),
                acceptance_criteria: request.acceptance_criteria.clone().unwrap_or_default(),
                reason: request.reason.clone(),
                base_revision: order.current_assignment_revision,
                status: ChangeRequestStatus::Requested,
                decided_by: None,
                decided_at: None,
                decision_note: None,
                assignment_revision: None,
                created_at: now,
                record_digest: String::new(),
            };
            change.seal();
            insert_change_request_tx(tx, &change)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "change_requested",
                &bounded(
                    &format!("Assignment change requested: {}", change.title),
                    200,
                ),
                serde_json::json!({
                    "change_request_id": change.id,
                    "base_revision": change.base_revision,
                    "title": change.title,
                    "reason": change.reason,
                }),
                None,
                None,
                None,
                now,
            )?;
            created = Some(change);
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(created.expect("change request created"))
    }

    pub fn accept_assignment_change(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        expected_revision: Option<u64>,
        now: i64,
    ) -> Result<OrderDetail, OrderError> {
        self.with_write(|tx| {
            let (mut order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::AssignmentChange)?;
            if let Some(expected) = expected_revision
                && expected != order.record_revision
            {
                return Err(order_conflict());
            }
            let Some(mut change) = load_change_request_tx(tx, order_id, change_id)? else {
                return Err(OrderError::new(
                    "order_change_request_not_found",
                    "The assignment change request was not found.",
                ));
            };
            if change.status != ChangeRequestStatus::Requested {
                return Err(OrderError::new(
                    "order_change_request_decided",
                    "The assignment change request has already been decided.",
                ));
            }
            if change.base_revision != order.current_assignment_revision {
                return Err(OrderError::new(
                    "order_change_request_stale",
                    "The change request targets an older assignment revision.",
                ));
            }
            let next_revision = order.current_assignment_revision.saturating_add(1);
            let criteria = if change.acceptance_criteria.is_empty() {
                load_revision_conn(tx, order_id, order.current_assignment_revision)?
                    .acceptance_criteria
            } else {
                change.acceptance_criteria.clone()
            };
            let mut revision = OrderAssignmentRevision {
                schema_version: ORDER_SCHEMA_VERSION,
                order_id: order_id.to_string(),
                revision: next_revision,
                title: change.title.clone(),
                description: change.description.clone(),
                assignment: change.assignment.clone(),
                acceptance_criteria: criteria,
                created_by: change.requested_by.clone(),
                change_request_id: Some(change.id.clone()),
                created_at: now,
                record_digest: String::new(),
            };
            revision.seal();
            insert_revision_tx(tx, &revision)?;
            change.status = ChangeRequestStatus::Accepted;
            change.decided_by = Some(actor.principal_id().to_string());
            change.decided_at = Some(now);
            change.assignment_revision = Some(next_revision);
            change.seal();
            update_change_request_tx(tx, &change)?;
            order.title = change.title.clone();
            order.description = change.description.clone();
            order.current_assignment_revision = next_revision;
            order.updated_at = now;
            order.record_revision = order.record_revision.saturating_add(1);
            order.seal();
            update_order_tx(tx, &order)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "assignment_revision",
                &bounded(
                    &format!("Assignment revision {next_revision}: {}", order.title),
                    200,
                ),
                serde_json::json!({
                    "assignment_revision": next_revision,
                    "change_request_id": change.id,
                    "title": order.title,
                    "description": order.description,
                    "assignment": change.assignment,
                    "created_by": change.requested_by,
                }),
                None,
                None,
                None,
                now,
            )?;
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        self.get_order(actor, order_id)
    }

    pub fn reject_assignment_change(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        note: Option<String>,
        now: i64,
    ) -> Result<OrderChangeRequest, OrderError> {
        if let Some(note) = &note {
            validate_text("rejection note", note, MAX_ORDER_SHORT_TEXT_BYTES)?;
        }
        let mut decided = None;
        self.with_write(|tx| {
            let (order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::AssignmentChange)?;
            let Some(mut change) = load_change_request_tx(tx, order_id, change_id)? else {
                return Err(OrderError::new(
                    "order_change_request_not_found",
                    "The assignment change request was not found.",
                ));
            };
            if change.status != ChangeRequestStatus::Requested {
                return Err(OrderError::new(
                    "order_change_request_decided",
                    "The assignment change request has already been decided.",
                ));
            }
            change.status = ChangeRequestStatus::Rejected;
            change.decided_by = Some(actor.principal_id().to_string());
            change.decided_at = Some(now);
            change.decision_note = note.clone();
            change.seal();
            update_change_request_tx(tx, &change)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "change_rejected",
                &bounded(
                    &format!("Assignment change rejected: {}", change.title),
                    200,
                ),
                serde_json::json!({
                    "change_request_id": change.id,
                    "note": note,
                }),
                None,
                None,
                None,
                now,
            )?;
            decided = Some(change);
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(decided.expect("change request decided"))
    }

    // ------------------------------------------------------------------ checkpoints, handoff, takeover

    #[allow(clippy::too_many_arguments)]
    fn snapshot_checkpoint(
        &self,
        actor: &OrderActor,
        order_id: &str,
        kind: OrderCheckpointKind,
        target_worker: Option<String>,
        note: String,
        pending_next_step: Option<String>,
        now: i64,
    ) -> Result<OrderCheckpoint, OrderError> {
        validate_required("checkpoint note", &note, MAX_ORDER_TEXT_BYTES)?;
        if let Some(step) = &pending_next_step {
            validate_text("pending next step", step, MAX_ORDER_SHORT_TEXT_BYTES)?;
        }
        let mut created = None;
        self.with_write(|tx| {
            let (mut order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::Handoff)?;
            if order.state.is_terminal() {
                return Err(OrderError::new(
                    "order_invalid_transition",
                    "A terminal order cannot create checkpoints.",
                ));
            }
            if let Some(target) = &target_worker {
                let Some(participant) = load_participant_tx(tx, order_id, target)? else {
                    return Err(OrderError::new(
                        "order_participant_not_found",
                        "The handoff target is not a participant.",
                    ));
                };
                if participant.state != ParticipantState::Active
                    || participant.role == OrderRole::Observer
                {
                    return Err(OrderError::new(
                        "order_participant_not_available",
                        "The handoff target must be an active worker or requester.",
                    ));
                }
                if target == actor.principal_id() && !actor.is_owner() {
                    return Err(invalid("Handoff target must be another participant."));
                }
            }
            let task_links = load_task_links_tx(tx, order_id)?;
            let artifacts = load_artifacts_tx(tx, order_id)?;
            let mut checkpoint = OrderCheckpoint {
                schema_version: ORDER_SCHEMA_VERSION,
                id: new_id("ockpt"),
                order_id: order_id.to_string(),
                kind,
                assignment_revision: order.current_assignment_revision,
                note: note.clone(),
                pending_next_step: pending_next_step.clone(),
                created_by: actor.principal_id().to_string(),
                task_ids: task_links.iter().map(|link| link.task_id.clone()).collect(),
                artifact_revisions: artifacts
                    .iter()
                    .map(|artifact| OrderArtifactSnapshot {
                        artifact_id: artifact.id.clone(),
                        path: artifact.path.clone(),
                        revision: artifact.current_revision,
                        sha256: artifact.current_sha256.clone(),
                    })
                    .collect(),
                created_at: now,
                record_digest: String::new(),
            };
            checkpoint.seal();
            insert_checkpoint_tx(tx, &checkpoint)?;
            let previous_worker = order.assigned_worker_id.clone();
            if kind == OrderCheckpointKind::Handoff {
                order.assigned_worker_id = target_worker.clone();
            } else if kind == OrderCheckpointKind::Takeover {
                order.assigned_worker_id = Some(actor.principal_id().to_string());
            }
            order.updated_at = now;
            order.record_revision = order.record_revision.saturating_add(1);
            order.seal();
            update_order_tx(tx, &order)?;
            let event_kind = match kind {
                OrderCheckpointKind::Checkpoint => "checkpoint_created",
                OrderCheckpointKind::Handoff => "handoff",
                OrderCheckpointKind::Takeover => "takeover",
            };
            append_event_tx(
                tx,
                &order,
                actor,
                event_kind,
                &bounded(&format!("{}: {}", kind.code(), checkpoint.note), 200),
                serde_json::json!({
                    "checkpoint_id": checkpoint.id,
                    "kind": kind.code(),
                    "from_worker": previous_worker,
                    "to_worker": order.assigned_worker_id,
                    "note": checkpoint.note,
                    "pending_next_step": pending_next_step,
                    "assignment_revision": order.current_assignment_revision,
                    "artifact_count": checkpoint.artifact_revisions.len(),
                    "task_count": checkpoint.task_ids.len(),
                }),
                None,
                None,
                None,
                now,
            )?;
            created = Some(checkpoint);
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(created.expect("checkpoint created"))
    }

    pub fn checkpoint(
        &self,
        actor: &OrderActor,
        order_id: &str,
        note: String,
        pending_next_step: Option<String>,
        now: i64,
    ) -> Result<OrderCheckpoint, OrderError> {
        self.snapshot_checkpoint(
            actor,
            order_id,
            OrderCheckpointKind::Checkpoint,
            None,
            note,
            pending_next_step,
            now,
        )
    }

    pub fn handoff(
        &self,
        actor: &OrderActor,
        order_id: &str,
        to_principal_id: &str,
        note: String,
        pending_next_step: Option<String>,
        now: i64,
    ) -> Result<OrderCheckpoint, OrderError> {
        validate_principal(to_principal_id)?;
        self.snapshot_checkpoint(
            actor,
            order_id,
            OrderCheckpointKind::Handoff,
            Some(to_principal_id.to_string()),
            note,
            pending_next_step,
            now,
        )
    }

    pub fn takeover(
        &self,
        actor: &OrderActor,
        order_id: &str,
        note: String,
        pending_next_step: Option<String>,
        now: i64,
    ) -> Result<OrderCheckpoint, OrderError> {
        self.snapshot_checkpoint(
            actor,
            order_id,
            OrderCheckpointKind::Takeover,
            None,
            note,
            pending_next_step,
            now,
        )
    }

    // ------------------------------------------------------------------ export

    pub fn export_order(
        &self,
        actor: &OrderActor,
        order_id: &str,
        now: i64,
    ) -> Result<OrderExport, OrderError> {
        let detail = self.get_order(actor, order_id)?;
        let events = self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
            let mut statement = conn
                .prepare(
                    "SELECT seq, record_json FROM order_events WHERE order_id = ?1 ORDER BY seq ASC LIMIT 1000",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([order_id], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(map_sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_error)?;
            let mut out = Vec::new();
            for (seq, json) in rows {
                let mut event = parse_event(&json)?;
                event.seq = seq;
                out.push(event);
            }
            Ok(out)
        })?;
        let documents = self.export_documents(actor, order_id, now)?;
        let issues = self.list_issues(actor, order_id)?.issues;
        let order = detail.order;
        Ok(OrderExport {
            schema_version: ORDER_SCHEMA_VERSION,
            scope: format!("order:{}", order.id),
            exported_at: now,
            exported_by: actor.principal_id().to_string(),
            order,
            assignment: detail.assignment,
            revisions: detail.revisions,
            participants: detail.participants,
            task_links: detail.task_links,
            tasks: detail.tasks,
            artifacts: detail.artifacts,
            comments: detail.comments,
            decisions: detail.decisions,
            change_requests: detail.change_requests,
            checkpoints: detail.checkpoints,
            events,
            documents,
            issues,
            content_trust: ORDER_CONTENT_TRUST.to_string(),
            excludes: vec![
                "personal residence, rooms and personal files".into(),
                "personal memory and albums".into(),
                "private mailboxes and correspondence".into(),
                "other customers' orders and other order drawers".into(),
                "credentials, secrets and private model internals".into(),
            ],
        })
    }
}

fn order_conflict() -> OrderError {
    OrderError::new(
        "order_revision_conflict",
        "The order changed since the supplied revision; reload and retry.",
    )
}

// ---------------------------------------------------------------------- persistence helpers

fn parse_order(json: &str) -> Result<OrderRecord, OrderError> {
    let order: OrderRecord =
        serde_json::from_str(json).map_err(|_| corrupt("Order record JSON is invalid."))?;
    if order.schema_version > ORDER_SCHEMA_VERSION {
        return Err(OrderError::new(
            "order_schema_unsupported",
            "Order record was written by a newer schema version.",
        ));
    }
    if !order.verify_digest() {
        return Err(corrupt("Order record failed its integrity check."));
    }
    Ok(order)
}

fn parse_revision(json: &str) -> Result<OrderAssignmentRevision, OrderError> {
    let revision: OrderAssignmentRevision =
        serde_json::from_str(json).map_err(|_| corrupt("Assignment revision JSON is invalid."))?;
    if !revision.verify_digest() {
        return Err(corrupt("Assignment revision failed its integrity check."));
    }
    Ok(revision)
}

fn parse_participant(json: &str) -> Result<OrderParticipant, OrderError> {
    let participant: OrderParticipant =
        serde_json::from_str(json).map_err(|_| corrupt("Participant JSON is invalid."))?;
    if !participant.verify_digest() {
        return Err(corrupt("Participant record failed its integrity check."));
    }
    Ok(participant)
}

fn parse_event(json: &str) -> Result<OrderEventRecord, OrderError> {
    let event: OrderEventRecord =
        serde_json::from_str(json).map_err(|_| corrupt("Order event JSON is invalid."))?;
    if !event.verify_digest() {
        return Err(corrupt("Order event failed its integrity check."));
    }
    Ok(event)
}

fn load_order_conn(conn: &rusqlite::Connection, order_id: &str) -> Result<OrderRecord, OrderError> {
    let json: Option<String> = conn
        .query_row(
            "SELECT record_json FROM orders WHERE id = ?1",
            [order_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sql_error)?;
    let Some(json) = json else {
        return Err(not_found());
    };
    parse_order(&json)
}

fn load_order_tx(tx: &Transaction<'_>, order_id: &str) -> Result<OrderRecord, OrderError> {
    let json: Option<String> = tx
        .query_row(
            "SELECT record_json FROM orders WHERE id = ?1",
            [order_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sql_error)?;
    let Some(json) = json else {
        return Err(not_found());
    };
    parse_order(&json)
}

fn insert_order_tx(tx: &Transaction<'_>, order: &OrderRecord) -> Result<(), OrderError> {
    let json = serde_json::to_string(order).map_err(|_| corrupt("serialize order"))?;
    tx.execute(
        "INSERT INTO orders(id, schema_version, requester_id, title, state, \
         current_assignment_revision, assigned_worker_id, created_at, updated_at, \
         record_revision, record_digest, record_json) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            order.id,
            order.schema_version as i64,
            order.requester_id,
            order.title,
            order.state.code(),
            order.current_assignment_revision as i64,
            order.assigned_worker_id,
            order.created_at,
            order.updated_at,
            order.record_revision as i64,
            order.record_digest,
            json,
        ],
    )
    .map_err(map_sql_error)?;
    Ok(())
}

fn update_order_tx(tx: &Transaction<'_>, order: &OrderRecord) -> Result<(), OrderError> {
    let json = serde_json::to_string(order).map_err(|_| corrupt("serialize order"))?;
    let updated = tx
        .execute(
            "UPDATE orders SET requester_id = ?1, title = ?2, state = ?3, \
             current_assignment_revision = ?4, assigned_worker_id = ?5, updated_at = ?6, \
             record_revision = ?7, record_digest = ?8, record_json = ?9 WHERE id = ?10",
            params![
                order.requester_id,
                order.title,
                order.state.code(),
                order.current_assignment_revision as i64,
                order.assigned_worker_id,
                order.updated_at,
                order.record_revision as i64,
                order.record_digest,
                json,
                order.id,
            ],
        )
        .map_err(map_sql_error)?;
    if updated == 0 {
        return Err(not_found());
    }
    Ok(())
}

fn insert_revision_tx(
    tx: &Transaction<'_>,
    revision: &OrderAssignmentRevision,
) -> Result<(), OrderError> {
    let json = serde_json::to_string(revision).map_err(|_| corrupt("serialize revision"))?;
    tx.execute(
        "INSERT INTO order_assignment_revisions(order_id, revision, created_by, created_at, \
         record_digest, record_json) VALUES (?1,?2,?3,?4,?5,?6)",
        params![
            revision.order_id,
            revision.revision as i64,
            revision.created_by,
            revision.created_at,
            revision.record_digest,
            json,
        ],
    )
    .map_err(map_sql_error)?;
    Ok(())
}

fn load_revision_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
    revision: u32,
) -> Result<OrderAssignmentRevision, OrderError> {
    let json: Option<String> = conn
        .query_row(
            "SELECT record_json FROM order_assignment_revisions WHERE order_id = ?1 AND revision = ?2",
            params![order_id, revision as i64],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sql_error)?;
    json.map(|json| parse_revision(&json))
        .transpose()?
        .ok_or_else(|| corrupt("Order assignment revision is missing."))
}

fn load_revisions_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderAssignmentRevision>, OrderError> {
    let mut statement = conn
        .prepare(
            "SELECT record_json FROM order_assignment_revisions WHERE order_id = ?1 ORDER BY revision ASC",
        )
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    rows.iter().map(|json| parse_revision(json)).collect()
}

fn load_participant_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
    principal_id: &str,
) -> Result<Option<OrderParticipant>, OrderError> {
    let json: Option<String> = conn
        .query_row(
            "SELECT record_json FROM order_participants WHERE order_id = ?1 AND principal_id = ?2",
            params![order_id, principal_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sql_error)?;
    json.map(|json| parse_participant(&json)).transpose()
}

fn load_participant_tx(
    tx: &Transaction<'_>,
    order_id: &str,
    principal_id: &str,
) -> Result<Option<OrderParticipant>, OrderError> {
    let json: Option<String> = tx
        .query_row(
            "SELECT record_json FROM order_participants WHERE order_id = ?1 AND principal_id = ?2",
            params![order_id, principal_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sql_error)?;
    json.map(|json| parse_participant(&json)).transpose()
}

fn load_participants_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderParticipant>, OrderError> {
    let mut statement = conn
        .prepare(
            "SELECT record_json FROM order_participants WHERE order_id = ?1 ORDER BY \
             CASE role WHEN 'requester' THEN 0 WHEN 'worker' THEN 1 ELSE 2 END, principal_id ASC",
        )
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    rows.iter().map(|json| parse_participant(json)).collect()
}

fn insert_participant_tx(
    tx: &Transaction<'_>,
    participant: &OrderParticipant,
) -> Result<(), OrderError> {
    let json = serde_json::to_string(participant).map_err(|_| corrupt("serialize participant"))?;
    tx.execute(
        "INSERT INTO order_participants(order_id, principal_id, role, state, joined_at, \
         removed_at, updated_at, record_revision, record_digest, record_json) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            participant.order_id,
            participant.principal_id,
            participant.role.code(),
            participant.state.code(),
            participant.joined_at,
            participant.removed_at,
            participant.updated_at,
            participant.record_revision as i64,
            participant.record_digest,
            json,
        ],
    )
    .map_err(map_sql_error)?;
    Ok(())
}

fn update_participant_tx(
    tx: &Transaction<'_>,
    participant: &OrderParticipant,
) -> Result<(), OrderError> {
    let json = serde_json::to_string(participant).map_err(|_| corrupt("serialize participant"))?;
    tx.execute(
        "UPDATE order_participants SET role = ?1, state = ?2, joined_at = ?3, removed_at = ?4, \
         updated_at = ?5, record_revision = ?6, record_digest = ?7, record_json = ?8 \
         WHERE order_id = ?9 AND principal_id = ?10",
        params![
            participant.role.code(),
            participant.state.code(),
            participant.joined_at,
            participant.removed_at,
            participant.updated_at,
            participant.record_revision as i64,
            participant.record_digest,
            json,
            participant.order_id,
            participant.principal_id,
        ],
    )
    .map_err(map_sql_error)?;
    Ok(())
}

fn load_task_links_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderTaskLink>, OrderError> {
    let mut statement = conn
        .prepare(
            "SELECT order_id, task_id, assignment_revision, relation, created_by, created_at \
             FROM order_tasks WHERE order_id = ?1 ORDER BY created_at ASC, task_id ASC",
        )
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| {
            Ok(OrderTaskLink {
                order_id: row.get(0)?,
                task_id: row.get(1)?,
                assignment_revision: row.get::<_, i64>(2)? as u32,
                relation: row.get(3)?,
                created_by: row.get(4)?,
                created_at: row.get(5)?,
            })
        })
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    Ok(rows)
}

fn load_task_links_tx(
    tx: &Transaction<'_>,
    order_id: &str,
) -> Result<Vec<OrderTaskLink>, OrderError> {
    let mut statement = tx
        .prepare(
            "SELECT order_id, task_id, assignment_revision, relation, created_by, created_at \
             FROM order_tasks WHERE order_id = ?1 ORDER BY created_at ASC, task_id ASC",
        )
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| {
            Ok(OrderTaskLink {
                order_id: row.get(0)?,
                task_id: row.get(1)?,
                assignment_revision: row.get::<_, i64>(2)? as u32,
                relation: row.get(3)?,
                created_by: row.get(4)?,
                created_at: row.get(5)?,
            })
        })
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    Ok(rows)
}

fn load_task_link_tx(
    tx: &Transaction<'_>,
    order_id: &str,
    task_id: &str,
) -> Result<Option<OrderTaskLink>, OrderError> {
    tx.query_row(
        "SELECT order_id, task_id, assignment_revision, relation, created_by, created_at \
         FROM order_tasks WHERE order_id = ?1 AND task_id = ?2",
        params![order_id, task_id],
        |row| {
            Ok(OrderTaskLink {
                order_id: row.get(0)?,
                task_id: row.get(1)?,
                assignment_revision: row.get::<_, i64>(2)? as u32,
                relation: row.get(3)?,
                created_by: row.get(4)?,
                created_at: row.get(5)?,
            })
        },
    )
    .optional()
    .map_err(|error| OrderError::from(map_sql_error(error)))
}

fn load_artifacts_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderArtifactRecord>, OrderError> {
    let mut statement = conn
        .prepare("SELECT record_json FROM order_artifacts WHERE order_id = ?1 ORDER BY path ASC")
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    rows.iter().map(|json| parse_artifact(json)).collect()
}

fn load_artifacts_tx(
    tx: &Transaction<'_>,
    order_id: &str,
) -> Result<Vec<OrderArtifactRecord>, OrderError> {
    let mut statement = tx
        .prepare("SELECT record_json FROM order_artifacts WHERE order_id = ?1 ORDER BY path ASC")
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    rows.iter().map(|json| parse_artifact(json)).collect()
}

fn load_comments_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderComment>, OrderError> {
    let mut statement = conn
        .prepare(
            "SELECT record_json FROM order_comments WHERE order_id = ?1 ORDER BY created_at ASC, id ASC",
        )
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    rows.iter().map(|json| parse_comment(json)).collect()
}

fn load_decisions_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderDecision>, OrderError> {
    let mut statement = conn
        .prepare("SELECT record_json FROM order_decisions WHERE order_id = ?1 ORDER BY created_at ASC, id ASC")
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    rows.iter().map(|json| parse_decision(json)).collect()
}

fn load_change_requests_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderChangeRequest>, OrderError> {
    let mut statement = conn
        .prepare("SELECT record_json FROM order_change_requests WHERE order_id = ?1 ORDER BY created_at ASC, id ASC")
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    rows.iter().map(|json| parse_change_request(json)).collect()
}

fn load_checkpoints_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderCheckpoint>, OrderError> {
    let mut statement = conn
        .prepare("SELECT record_json FROM order_checkpoints WHERE order_id = ?1 ORDER BY created_at DESC, id ASC")
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    rows.iter().map(|json| parse_checkpoint(json)).collect()
}

fn parse_artifact(json: &str) -> Result<OrderArtifactRecord, OrderError> {
    artifacts::parse_artifact(json)
}
fn parse_comment(json: &str) -> Result<OrderComment, OrderError> {
    artifacts::parse_comment(json)
}
fn parse_decision(json: &str) -> Result<OrderDecision, OrderError> {
    artifacts::parse_decision(json)
}
fn parse_change_request(json: &str) -> Result<OrderChangeRequest, OrderError> {
    let change: OrderChangeRequest =
        serde_json::from_str(json).map_err(|_| corrupt("Change request JSON is invalid."))?;
    if !change.verify_digest() {
        return Err(corrupt("Change request failed its integrity check."));
    }
    Ok(change)
}
fn parse_checkpoint(json: &str) -> Result<OrderCheckpoint, OrderError> {
    let checkpoint: OrderCheckpoint =
        serde_json::from_str(json).map_err(|_| corrupt("Checkpoint JSON is invalid."))?;
    if !checkpoint.verify_digest() {
        return Err(corrupt("Checkpoint failed its integrity check."));
    }
    Ok(checkpoint)
}

fn insert_change_request_tx(
    tx: &Transaction<'_>,
    change: &OrderChangeRequest,
) -> Result<(), OrderError> {
    let json = serde_json::to_string(change).map_err(|_| corrupt("serialize change request"))?;
    tx.execute(
        "INSERT INTO order_change_requests(id, order_id, requested_by, status, base_revision, \
         created_at, decided_at, decided_by, record_digest, record_json) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            change.id,
            change.order_id,
            change.requested_by,
            change.status.code(),
            change.base_revision as i64,
            change.created_at,
            change.decided_at,
            change.decided_by,
            change.record_digest,
            json,
        ],
    )
    .map_err(map_sql_error)?;
    Ok(())
}

fn update_change_request_tx(
    tx: &Transaction<'_>,
    change: &OrderChangeRequest,
) -> Result<(), OrderError> {
    let json = serde_json::to_string(change).map_err(|_| corrupt("serialize change request"))?;
    tx.execute(
        "UPDATE order_change_requests SET status = ?1, decided_at = ?2, decided_by = ?3, \
         record_digest = ?4, record_json = ?5 WHERE id = ?6 AND order_id = ?7",
        params![
            change.status.code(),
            change.decided_at,
            change.decided_by,
            change.record_digest,
            json,
            change.id,
            change.order_id,
        ],
    )
    .map_err(map_sql_error)?;
    Ok(())
}

fn load_change_request_tx(
    tx: &Transaction<'_>,
    order_id: &str,
    change_id: &str,
) -> Result<Option<OrderChangeRequest>, OrderError> {
    let json: Option<String> = tx
        .query_row(
            "SELECT record_json FROM order_change_requests WHERE order_id = ?1 AND id = ?2",
            params![order_id, change_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sql_error)?;
    json.map(|json| parse_change_request(&json)).transpose()
}

fn insert_checkpoint_tx(
    tx: &Transaction<'_>,
    checkpoint: &OrderCheckpoint,
) -> Result<(), OrderError> {
    let json = serde_json::to_string(checkpoint).map_err(|_| corrupt("serialize checkpoint"))?;
    tx.execute(
        "INSERT INTO order_checkpoints(id, order_id, kind, assignment_revision, created_by, \
         created_at, record_digest, record_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            checkpoint.id,
            checkpoint.order_id,
            checkpoint.kind.code(),
            checkpoint.assignment_revision as i64,
            checkpoint.created_by,
            checkpoint.created_at,
            checkpoint.record_digest,
            json,
        ],
    )
    .map_err(map_sql_error)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn append_event_tx(
    tx: &Transaction<'_>,
    order: &OrderRecord,
    actor: &OrderActor,
    kind: &str,
    summary: &str,
    detail: serde_json::Value,
    task_id: Option<&str>,
    artifact_id: Option<&str>,
    artifact_revision: Option<u32>,
    now: i64,
) -> Result<OrderEventRecord, OrderError> {
    let mut event = OrderEventRecord {
        seq: 0,
        schema_version: ORDER_SCHEMA_VERSION,
        id: new_id("oev"),
        order_id: order.id.clone(),
        kind: kind.to_string(),
        actor_kind: actor.kind_code().to_string(),
        actor_id: actor.principal_id().to_string(),
        assignment_revision: order.current_assignment_revision,
        task_id: task_id.map(str::to_string),
        artifact_id: artifact_id.map(str::to_string),
        artifact_revision,
        summary: bounded(summary, 240),
        detail,
        created_at: now,
        record_digest: String::new(),
    };
    event.seal();
    let json = serde_json::to_string(&event).map_err(|_| corrupt("serialize order event"))?;
    tx.execute(
        "INSERT INTO order_events(id, order_id, kind, actor_kind, actor_id, \
         assignment_revision, task_id, artifact_id, artifact_revision, created_at, \
         record_digest, record_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            event.id,
            event.order_id,
            event.kind,
            event.actor_kind,
            event.actor_id,
            event.assignment_revision as i64,
            event.task_id,
            event.artifact_id,
            event.artifact_revision.map(|value| value as i64),
            event.created_at,
            event.record_digest,
            json,
        ],
    )
    .map_err(map_sql_error)?;
    event.seq = tx.last_insert_rowid();
    Ok(event)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hash_bytes(bytes, Algorithm::Sha256)
}

#[cfg(test)]
mod tests;
