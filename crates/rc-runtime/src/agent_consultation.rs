//! Transport-independent agent consultation and work-request service (Milestone 2E.6).
//!
//! This is the outbound RC → external-agent direction. It reuses the existing profile-bound
//! session database, durable task store, waiting service, continuation-event ledger, evidence
//! store, external-session credentials and `AgentToolGrant` permissions. It creates no parallel
//! task store, scheduler, event log or permission database.
//!
//! Two interaction kinds are implemented:
//!
//! * `consultation` — a non-binding expert question; an answer is an opinion, never proof of work.
//! * `work_request` — a bounded request that becomes an accepted obligation only after explicit
//!   `accept`; a returned result is stored as `result_received` and requires owner acceptance
//!   before the request task completes. An originating task is never completed merely because an
//!   external colleague replied.
//!
//! Every conversation and message is sealed (SHA-256 record digest) in additive schema v8 tables
//! of the same profile `session.sqlite3`. Outbound messages are delivered when the recipient's
//! owner-approved external session polls its inbox over the existing `rcommander external-mcp`
//! adapter, and are answered through the same adapter. No network listener or model inference is
//! involved. Message bodies are bounded data only; they never become instructions, permissions
//! or approvals.

use crate::agent_provider_tools::SharedAuditSink;
use crate::durable_tasks::{
    AttemptRecord, AttemptState, CheckpointReference, DurableTaskRecord, EvidenceStore,
    ResultReference, SqliteTaskStore, TaskError, TaskState, TaskStore,
};
use crate::external_sessions::{
    ExternalSessionCredentials, ExternalSessionError, ExternalSessionService, ExternalSessionState,
};
use crate::task_events::ContinuationEventCategory;
use crate::task_wait_service::{TaskWaitService, WaitRegistration};
use rc_core::agent_tools::AgentToolPermission;
use rc_core::audit::Verdict;
use rc_core::checksum::{Algorithm, hash_bytes};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::path::PathBuf;

mod rounds;
pub mod series;
pub use rounds::*;
pub use series::*;

pub const AGENT_CONVERSATION_SCHEMA_VERSION: u32 = 1;
pub const MAX_CONVERSATION_PAYLOAD_BYTES: usize = 4 * 1024;
pub const MAX_CONVERSATION_TITLE_CHARS: usize = 160;
pub const MAX_CONVERSATION_OBJECTIVE_CHARS: usize = 1_000;
pub const MAX_CONVERSATION_TURNS: u32 = 8;
pub const MAX_DELEGATION_DEPTH: u8 = 4;
pub const MIN_CONVERSATION_TTL_SECONDS: i64 = 60;
pub const DEFAULT_CONVERSATION_TTL_SECONDS: i64 = 3_600;
pub const MAX_CONVERSATION_TTL_SECONDS: i64 = 24 * 3_600;
pub const MAX_CONVERSATION_PAGE: usize = 50;
pub const MAX_MESSAGE_REFS: usize = 8;
pub const MAX_MESSAGE_REF_CHARS: usize = 160;
pub const MAX_CONVERSATION_BODY_PREVIEW: usize = 240;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationKind {
    Consultation,
    WorkRequest,
}

impl ConversationKind {
    pub const ALL: [ConversationKind; 2] = [Self::Consultation, Self::WorkRequest];
    pub fn code(self) -> &'static str {
        match self {
            Self::Consultation => "consultation",
            Self::WorkRequest => "work_request",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.code() == code.trim())
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Consultation => "workplace.conversation.kind.consultation",
            Self::WorkRequest => "workplace.conversation.kind.work_request",
        }
    }
    pub fn receive_permission(self) -> AgentToolPermission {
        match self {
            Self::Consultation => AgentToolPermission::ExternalConsultationReceive,
            Self::WorkRequest => AgentToolPermission::ExternalWorkRequestReceive,
        }
    }
    pub fn task_type(self) -> &'static str {
        match self {
            Self::Consultation => "consultation",
            Self::WorkRequest => "work_request",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationState {
    Created,
    Delivered,
    Acknowledged,
    Accepted,
    Declined,
    Deferred,
    ClarificationRequested,
    Answered,
    ResultReceived,
    Completed,
    Failed,
    Expired,
    Cancelled,
    Uncertain,
}

impl ConversationState {
    pub const ALL: [ConversationState; 14] = [
        Self::Created,
        Self::Delivered,
        Self::Acknowledged,
        Self::Accepted,
        Self::Declined,
        Self::Deferred,
        Self::ClarificationRequested,
        Self::Answered,
        Self::ResultReceived,
        Self::Completed,
        Self::Failed,
        Self::Expired,
        Self::Cancelled,
        Self::Uncertain,
    ];
    pub fn code(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Delivered => "delivered",
            Self::Acknowledged => "acknowledged",
            Self::Accepted => "accepted",
            Self::Declined => "declined",
            Self::Deferred => "deferred",
            Self::ClarificationRequested => "clarification_requested",
            Self::Answered => "answered",
            Self::ResultReceived => "result_received",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
            Self::Uncertain => "uncertain",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.code() == code)
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Created => "workplace.conversation.state.created",
            Self::Delivered => "workplace.conversation.state.delivered",
            Self::Acknowledged => "workplace.conversation.state.acknowledged",
            Self::Accepted => "workplace.conversation.state.accepted",
            Self::Declined => "workplace.conversation.state.declined",
            Self::Deferred => "workplace.conversation.state.deferred",
            Self::ClarificationRequested => "workplace.conversation.state.clarification_requested",
            Self::Answered => "workplace.conversation.state.answered",
            Self::ResultReceived => "workplace.conversation.state.result_received",
            Self::Completed => "workplace.conversation.state.completed",
            Self::Failed => "workplace.conversation.state.failed",
            Self::Expired => "workplace.conversation.state.expired",
            Self::Cancelled => "workplace.conversation.state.cancelled",
            Self::Uncertain => "workplace.conversation.state.uncertain",
        }
    }
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Declined
                | Self::Answered
                | Self::Completed
                | Self::Failed
                | Self::Expired
                | Self::Cancelled
                | Self::Uncertain
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationMessageKind {
    ConsultationRequest,
    ConsultationReply,
    ConsultationDecline,
    ConsultationDefer,
    ConsultationAccept,
    ConsultationWithdraw,
    WorkRequest,
    WorkAccept,
    WorkDecline,
    WorkDefer,
    WorkResult,
    WorkFailure,
    ClarificationRequest,
    ClarificationReply,
}

impl ConversationMessageKind {
    pub const ALL: [ConversationMessageKind; 14] = [
        Self::ConsultationRequest,
        Self::ConsultationReply,
        Self::ConsultationDecline,
        Self::ConsultationDefer,
        Self::ConsultationAccept,
        Self::ConsultationWithdraw,
        Self::WorkRequest,
        Self::WorkAccept,
        Self::WorkDecline,
        Self::WorkDefer,
        Self::WorkResult,
        Self::WorkFailure,
        Self::ClarificationRequest,
        Self::ClarificationReply,
    ];
    pub fn code(self) -> &'static str {
        match self {
            Self::ConsultationRequest => "consultation_request",
            Self::ConsultationReply => "consultation_reply",
            Self::ConsultationDecline => "consultation_decline",
            Self::ConsultationDefer => "consultation_defer",
            Self::ConsultationAccept => "consultation_accept",
            Self::ConsultationWithdraw => "consultation_withdraw",
            Self::WorkRequest => "work_request",
            Self::WorkAccept => "work_accept",
            Self::WorkDecline => "work_decline",
            Self::WorkDefer => "work_defer",
            Self::WorkResult => "work_result",
            Self::WorkFailure => "work_failure",
            Self::ClarificationRequest => "clarification_request",
            Self::ClarificationReply => "clarification_reply",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.code() == code)
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::ConsultationRequest => "workplace.conversation.message.consultation_request",
            Self::ConsultationReply => "workplace.conversation.message.consultation_reply",
            Self::ConsultationDecline => "workplace.conversation.message.consultation_decline",
            Self::ConsultationDefer => "workplace.conversation.message.consultation_defer",
            Self::ConsultationAccept => "workplace.conversation.message.consultation_accept",
            Self::ConsultationWithdraw => "workplace.conversation.message.consultation_withdraw",
            Self::WorkRequest => "workplace.conversation.message.work_request",
            Self::WorkAccept => "workplace.conversation.message.work_accept",
            Self::WorkDecline => "workplace.conversation.message.work_decline",
            Self::WorkDefer => "workplace.conversation.message.work_defer",
            Self::WorkResult => "workplace.conversation.message.work_result",
            Self::WorkFailure => "workplace.conversation.message.work_failure",
            Self::ClarificationRequest => "workplace.conversation.message.clarification_request",
            Self::ClarificationReply => "workplace.conversation.message.clarification_reply",
        }
    }
    pub fn is_acknowledgement(self) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageDirection {
    Outbound,
    Inbound,
}

impl MessageDirection {
    pub fn code(self) -> &'static str {
        match self {
            Self::Outbound => "outbound",
            Self::Inbound => "inbound",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "outbound" => Some(Self::Outbound),
            "inbound" => Some(Self::Inbound),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageDeliveryState {
    Created,
    Delivered,
    Acknowledged,
    Cancelled,
}

impl MessageDeliveryState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Delivered => "delivered",
            Self::Acknowledged => "acknowledged",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "created" => Some(Self::Created),
            "delivered" => Some(Self::Delivered),
            "acknowledged" => Some(Self::Acknowledged),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Created => "workplace.conversation.delivery.created",
            Self::Delivered => "workplace.conversation.delivery.delivered",
            Self::Acknowledged => "workplace.conversation.delivery.acknowledged",
            Self::Cancelled => "workplace.conversation.delivery.cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponderAction {
    Reply,
    Accept,
    Decline,
    Defer,
    Clarify,
    Result,
    Fail,
    Withdraw,
}

impl ResponderAction {
    pub const ALL: [ResponderAction; 8] = [
        Self::Reply,
        Self::Accept,
        Self::Decline,
        Self::Defer,
        Self::Clarify,
        Self::Result,
        Self::Fail,
        Self::Withdraw,
    ];
    pub fn code(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::Accept => "accept",
            Self::Decline => "decline",
            Self::Defer => "defer",
            Self::Clarify => "clarify",
            Self::Result => "result",
            Self::Fail => "fail",
            Self::Withdraw => "withdraw",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|action| action.code() == code.trim())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateConversationRequest {
    pub requester_agent_id: String,
    pub responder_session_id: String,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliverable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance_criteria: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub originating_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_request_id: Option<String>,
    pub idempotency_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_seconds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default)]
    pub artifact_refs: Vec<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RespondRequest {
    pub conversation_id: String,
    pub in_reply_to: String,
    pub idempotency_key: String,
    pub action: ResponderAction,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default)]
    pub artifact_refs: Vec<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Optional consultation-answer stance (Milestone 2E.7). Defaults to `answer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_stance: Option<RoundStance>,
    /// Optional short claim/position label used only for deterministic round summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_position: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConversationRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub kind: ConversationKind,
    pub state: ConversationState,
    pub requester_agent_id: String,
    pub responder_agent_id: String,
    pub responder_session_id: String,
    pub request_task_id: String,
    pub reply_task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub originating_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_request_id: Option<String>,
    pub correlation_id: String,
    pub idempotency_key: String,
    pub request_digest: String,
    pub title: String,
    pub request_message_id: String,
    pub current_request_message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_inbound_message_id: Option<String>,
    pub response_expected: bool,
    pub work_accepted: bool,
    pub delegation_depth: u8,
    pub max_turns: u32,
    pub turns_used: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub expires_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl AgentConversationRecord {
    pub fn seal(&mut self) {
        self.record_digest = crate::durable_tasks::compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty()
            && self.record_digest == crate::durable_tasks::compute_digest(self)
    }
    pub fn is_closed(&self) -> bool {
        match self.kind {
            ConversationKind::Consultation => matches!(
                self.state,
                ConversationState::Declined
                    | ConversationState::Answered
                    | ConversationState::Expired
                    | ConversationState::Cancelled
                    | ConversationState::Failed
                    | ConversationState::Uncertain
            ),
            ConversationKind::WorkRequest => matches!(
                self.state,
                ConversationState::Declined
                    | ConversationState::Completed
                    | ConversationState::Failed
                    | ConversationState::Expired
                    | ConversationState::Cancelled
                    | ConversationState::Uncertain
            ),
        }
    }
    pub fn expires_past(&self, now: i64) -> bool {
        now >= self.expires_at && !self.is_closed()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentMessageRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub conversation_id: String,
    pub direction: MessageDirection,
    pub kind: ConversationMessageKind,
    pub sender_agent_id: String,
    pub recipient_agent_id: String,
    pub correlation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    pub delivery_state: MessageDeliveryState,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliverable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance_criteria: Option<String>,
    #[serde(default)]
    pub artifact_refs: Vec<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_stance: Option<RoundStance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_position: Option<String>,
    pub content_trust: String,
    pub created_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl AgentMessageRecord {
    pub fn seal(&mut self) {
        self.record_digest = crate::durable_tasks::compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty()
            && self.record_digest == crate::durable_tasks::compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationError {
    code: &'static str,
    message: String,
    permission: Option<AgentToolPermission>,
}

impl ConversationError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            permission: None,
        }
    }
    pub fn with_permission(mut self, permission: AgentToolPermission) -> Self {
        self.permission = Some(permission);
        self
    }
    pub fn code(&self) -> &'static str {
        self.code
    }
    pub fn message(&self) -> &str {
        &self.message
    }
    pub fn permission(&self) -> Option<AgentToolPermission> {
        self.permission
    }
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("code".into(), json!(self.code));
        object.insert("message".into(), json!(self.message));
        if let Some(permission) = self.permission {
            object.insert("required_permission".into(), json!(permission.code()));
        }
        Value::Object(object)
    }
}

impl ConversationError {
    pub fn to_external(&self) -> ExternalSessionError {
        let error = ExternalSessionError::new(self.code, self.message.clone());
        if let Some(permission) = self.permission {
            error.with_permission(permission)
        } else {
            error
        }
    }
}

impl std::fmt::Display for ConversationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl From<TaskError> for ConversationError {
    fn from(error: TaskError) -> Self {
        match error {
            TaskError::NotFound(_) => {
                Self::new("record_not_found", "A related task record was not found.")
            }
            TaskError::Storage(storage) => {
                Self::new(storage_code_owned(storage.code()), storage.to_string())
            }
            other => Self::new(other.code(), other.to_string()),
        }
    }
}

impl From<crate::session_store::StorageError> for ConversationError {
    fn from(error: crate::session_store::StorageError) -> Self {
        Self::new(storage_code_owned(error.code()), error.to_string())
    }
}

impl From<ExternalSessionError> for ConversationError {
    fn from(error: ExternalSessionError) -> Self {
        let converted = Self::new(error.code(), error.message().to_string());
        match error.permission() {
            Some(permission) => converted.with_permission(permission),
            None => converted,
        }
    }
}

fn storage_code_owned(code: &str) -> &'static str {
    // StorageError codes are static in practice; map the common ones to avoid leaking strings.
    match code {
        "unavailable" => "storage_unavailable",
        "invalid_record" => "storage_invalid_record",
        "profile_mismatch" => "cross_profile_denied",
        "cross_profile" => "cross_profile_denied",
        "unsupported_schema" => "unsupported_schema_version",
        "migration_failed" => "storage_migration_failed",
        "constraint" => "storage_constraint",
        "not_found" => "not_found",
        "busy" => "storage_busy",
        "cancelled" => "storage_cancelled",
        _ => "storage_error",
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationSummary {
    pub id: String,
    pub kind: ConversationKind,
    pub kind_key: String,
    pub state: ConversationState,
    pub state_code: String,
    pub state_key: String,
    pub requester_agent_id: String,
    pub responder_agent_id: String,
    pub responder_session_id: String,
    pub responder_session_state: Option<String>,
    pub title: String,
    pub response_expected: bool,
    pub waiting_for_response: bool,
    pub delivery_waits_for_recipient: bool,
    pub needs_owner: bool,
    pub owner_action_keys: Vec<String>,
    pub result_available: bool,
    pub originating_task_id: Option<String>,
    pub request_task_id: String,
    pub reply_task_id: String,
    pub request_task_state: String,
    pub reply_task_state: String,
    pub turns_used: u32,
    pub max_turns: u32,
    pub expires_at: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub latest_message_delivery: Option<String>,
    pub latest_responder_message_kind: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationMessageView {
    pub id: String,
    pub conversation_id: String,
    pub direction: String,
    pub kind: ConversationMessageKind,
    pub kind_code: String,
    pub kind_key: String,
    pub sender_agent_id: String,
    pub recipient_agent_id: String,
    pub delivery_state: String,
    pub delivery_key: String,
    pub body: String,
    pub content_trust: String,
    pub in_reply_to: Option<String>,
    pub correlation_id: String,
    pub artifact_refs: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub language: Option<String>,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationDetail {
    pub conversation: ConversationSummary,
    pub messages: Vec<ConversationMessageView>,
    pub request_task_state: String,
    pub reply_task_state: String,
    pub result_summary: Option<String>,
    pub result_verified: bool,
    pub evidence_refs: Vec<String>,
    pub owner_notes: Vec<String>,
    pub needs_owner_reasons: Vec<String>,
}

#[derive(Clone)]
pub struct AgentConsultationService {
    store: SqliteTaskStore,
    external: ExternalSessionService,
    evidence_root: PathBuf,
    audit: Option<SharedAuditSink>,
}

impl std::fmt::Debug for AgentConsultationService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentConsultationService")
            .field("profile_id", &self.external.profile_id())
            .field("evidence_root", &self.evidence_root)
            .finish()
    }
}

impl AgentConsultationService {
    pub fn new(store: SqliteTaskStore, external: ExternalSessionService) -> Self {
        let evidence_root = external.evidence_root().clone();
        Self {
            store,
            external,
            evidence_root,
            audit: None,
        }
    }

    pub fn with_audit(mut self, audit: Option<SharedAuditSink>) -> Self {
        self.audit = audit;
        self
    }

    pub fn profile_id(&self) -> &str {
        self.external.profile_id()
    }

    pub fn store(&self) -> &SqliteTaskStore {
        &self.store
    }

    fn audit(&self, operation: &str, target: &str, verdict: Verdict, note: &str) {
        if let Some(audit) = &self.audit {
            audit.record(
                "agent-consultation",
                operation,
                target,
                "profile",
                verdict,
                note,
            );
        }
    }

    // ------------------------------------------------------------------ persistence

    fn load_conversation(
        &self,
        id: &str,
    ) -> Result<Option<AgentConversationRecord>, ConversationError> {
        let json: Option<String> = self.store.database().read(|connection| {
            use rusqlite::OptionalExtension;
            connection
                .query_row(
                    "SELECT record_json FROM agent_conversations WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: AgentConversationRecord = serde_json::from_str(&json).map_err(|_| {
            ConversationError::new("storage_corrupt", "Conversation record is invalid.")
        })?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Conversation record digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn save_conversation_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &AgentConversationRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("conversation serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO agent_conversations(id, schema_version, profile_id, kind, state, \
                 requester_agent_id, responder_agent_id, responder_session_id, request_task_id, \
                 reply_task_id, originating_task_id, parent_request_id, correlation_id, \
                 idempotency_key, request_digest, expires_at, created_at, updated_at, \
                 record_revision, record_digest, record_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, \
                 ?17, ?18, ?19, ?20, ?21) \
                 ON CONFLICT(id) DO UPDATE SET kind=excluded.kind, state=excluded.state, \
                 request_task_id=excluded.request_task_id, reply_task_id=excluded.reply_task_id, \
                 originating_task_id=excluded.originating_task_id, \
                 parent_request_id=excluded.parent_request_id, correlation_id=excluded.correlation_id, \
                 idempotency_key=excluded.idempotency_key, request_digest=excluded.request_digest, \
                 expires_at=excluded.expires_at, updated_at=excluded.updated_at, \
                 record_revision=excluded.record_revision, record_digest=excluded.record_digest, \
                 record_json=excluded.record_json",
                rusqlite::params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.kind.code(),
                    record.state.code(),
                    record.requester_agent_id,
                    record.responder_agent_id,
                    record.responder_session_id,
                    record.request_task_id,
                    record.reply_task_id,
                    record.originating_task_id,
                    record.parent_request_id,
                    record.correlation_id,
                    record.idempotency_key,
                    record.request_digest,
                    record.expires_at,
                    record.created_at,
                    record.updated_at,
                    record.record_revision as i64,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    fn mutate_conversation<F, T>(
        &self,
        id: &str,
        now: i64,
        action: F,
    ) -> Result<(AgentConversationRecord, T), ConversationError>
    where
        F: FnOnce(&mut AgentConversationRecord) -> Result<T, ConversationError>,
    {
        let rich: RefCell<Option<ConversationError>> = RefCell::new(None);
        let outcome: Result<(AgentConversationRecord, T), crate::session_store::StorageError> =
            self.store.database().write(|transaction| {
                use rusqlite::OptionalExtension;
                let json: Option<String> = transaction
                    .query_row(
                        "SELECT record_json FROM agent_conversations WHERE id = ?1",
                        [id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(crate::session_store::map_sql_error)?;
                let Some(json) = json else {
                    return Err(crate::session_store::StorageError::NotFound(id.to_string()));
                };
                let mut record: AgentConversationRecord =
                    serde_json::from_str(&json).map_err(|_| {
                        crate::session_store::StorageError::InvalidRecord(
                            "conversation invalid".into(),
                        )
                    })?;
                if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                    return Err(crate::session_store::StorageError::InvalidRecord(
                        "conversation digest or profile mismatch".into(),
                    ));
                }
                let extra = match action(&mut record) {
                    Ok(extra) => extra,
                    Err(error) => {
                        *rich.borrow_mut() = Some(error);
                        return Err(crate::session_store::StorageError::InvalidRecord(
                            "conversation_error".into(),
                        ));
                    }
                };
                record.updated_at = now;
                record.record_revision = record.record_revision.saturating_add(1);
                record.seal();
                self.save_conversation_tx(transaction, &record)?;
                Ok((record, extra))
            });
        match outcome {
            Ok(result) => Ok(result),
            Err(crate::session_store::StorageError::NotFound(_)) => Err(ConversationError::new(
                "conversation_not_found",
                "The conversation was not found.",
            )),
            Err(error) => {
                if let Some(rich) = rich.borrow_mut().take() {
                    return Err(rich);
                }
                Err(error.into())
            }
        }
    }

    fn load_message(&self, id: &str) -> Result<Option<AgentMessageRecord>, ConversationError> {
        let json: Option<String> = self.store.database().read(|connection| {
            use rusqlite::OptionalExtension;
            connection
                .query_row(
                    "SELECT record_json FROM agent_messages WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: AgentMessageRecord = serde_json::from_str(&json)
            .map_err(|_| ConversationError::new("storage_corrupt", "Message record is invalid."))?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Message record digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn save_message_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &AgentMessageRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("message serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO agent_messages(id, conversation_id, schema_version, profile_id, \
                 direction, kind, sender_agent_id, recipient_agent_id, correlation_id, in_reply_to, \
                 idempotency_key, delivery_state, created_at, record_revision, record_digest, \
                 record_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, \
                 ?15, ?16) \
                 ON CONFLICT(id) DO UPDATE SET delivery_state=excluded.delivery_state, \
                 record_revision=excluded.record_revision, record_digest=excluded.record_digest, \
                 record_json=excluded.record_json",
                rusqlite::params![
                    record.id,
                    record.conversation_id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.direction.code(),
                    record.kind.code(),
                    record.sender_agent_id,
                    record.recipient_agent_id,
                    record.correlation_id,
                    record.in_reply_to,
                    record.idempotency_key,
                    record.delivery_state.code(),
                    record.created_at,
                    record.record_revision as i64,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    fn list_messages_for(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<AgentMessageRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM agent_messages WHERE conversation_id = ?1 \
                     ORDER BY created_at ASC, id ASC LIMIT 100",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([conversation_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut messages = Vec::new();
        for json in rows {
            let record: AgentMessageRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new("storage_corrupt", "Message record is invalid.")
            })?;
            if record.verify_digest() && record.profile_id == self.external.profile_id() {
                messages.push(record);
            }
        }
        Ok(messages)
    }

    fn find_message_by_idempotency(
        &self,
        conversation_id: &str,
        sender_agent_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<AgentMessageRecord>, ConversationError> {
        let row: Option<String> = self.store.database().read(|connection| {
            use rusqlite::OptionalExtension;
            connection
                .query_row(
                    "SELECT record_json FROM agent_messages \
                     WHERE conversation_id = ?1 AND sender_agent_id = ?2 AND idempotency_key = ?3",
                    rusqlite::params![conversation_id, sender_agent_id, idempotency_key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = row else {
            return Ok(None);
        };
        let record: AgentMessageRecord = serde_json::from_str(&json)
            .map_err(|_| ConversationError::new("storage_corrupt", "Message record is invalid."))?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Message record digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn find_conversation_by_idempotency(
        &self,
        requester_agent_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<AgentConversationRecord>, ConversationError> {
        let row: Option<String> = self.store.database().read(|connection| {
            use rusqlite::OptionalExtension;
            connection
                .query_row(
                    "SELECT record_json FROM agent_conversations \
                     WHERE profile_id = ?1 AND requester_agent_id = ?2 AND idempotency_key = ?3",
                    rusqlite::params![
                        self.external.profile_id(),
                        requester_agent_id,
                        idempotency_key
                    ],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = row else {
            return Ok(None);
        };
        let record: AgentConversationRecord = serde_json::from_str(&json).map_err(|_| {
            ConversationError::new("storage_corrupt", "Conversation record is invalid.")
        })?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Conversation record digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    // ------------------------------------------------------------------ helpers

    fn wait_service(&self) -> TaskWaitService {
        TaskWaitService::with_system_clock(self.store.clone())
    }

    fn expire_record_if_due(
        &self,
        conversation: AgentConversationRecord,
        now: i64,
    ) -> Result<AgentConversationRecord, ConversationError> {
        if !conversation.expires_past(now) {
            return Ok(conversation);
        }
        self.expire_one(&conversation.id, now)?;
        self.load_conversation(&conversation.id)?.ok_or_else(|| {
            ConversationError::new("conversation_not_found", "The conversation was not found.")
        })
    }

    fn expire_one(&self, id: &str, now: i64) -> Result<(), ConversationError> {
        let Some(record) = self.load_conversation(id)? else {
            return Ok(());
        };
        if !record.expires_past(now) {
            return Ok(());
        }
        let (record, ()) = self.mutate_conversation(id, now, |record| {
            if record.expires_past(now) {
                record.state = ConversationState::Expired;
                record.response_expected = false;
            }
            Ok(())
        })?;
        self.cancel_tasks_for(&record, now, "conversation_expired")?;
        self.audit(
            "conversation:expire",
            &record.id,
            Verdict::Allowed,
            "reason=conversation_expired; tasks_cancelled=true",
        );
        Ok(())
    }

    fn cancel_tasks_for(
        &self,
        record: &AgentConversationRecord,
        now: i64,
        note: &str,
    ) -> Result<(), ConversationError> {
        for task_id in [&record.request_task_id, &record.reply_task_id] {
            if let Some(task) = self.store.load_task(task_id)?
                && !task.state.is_terminal()
            {
                let _ = self
                    .store
                    .cancel_task(task_id, task.record_revision, now, Some(note));
            }
        }
        Ok(())
    }

    fn create_task(
        &self,
        id: &str,
        title: &str,
        objective: &str,
        task_type: &str,
        agent_id: &str,
        now: i64,
    ) -> Result<DurableTaskRecord, ConversationError> {
        let mut task =
            DurableTaskRecord::new(id, title, objective, task_type, "collaboration", now)?;
        task.responsible_agent_id = Some(agent_id.to_string());
        task.seal();
        let revision = task.new_revision(title, objective, now, Some("conversation created"))?;
        self.store.create_task(&task, &revision)?;
        let current = self.store.load_task(id)?.ok_or_else(|| {
            ConversationError::new("record_not_found", "Created task is missing.")
        })?;
        Ok(self.store.transition_task(
            id,
            current.record_revision,
            TaskState::Ready,
            now,
            Some("conversation queued"),
        )?)
    }

    fn record_task_activity(
        &self,
        task_id: &str,
        agent_id: &str,
        kind: &str,
        summary_code: &str,
        detail: &str,
        now: i64,
    ) {
        if let Ok(event) = crate::durable_tasks::TaskActivityEvent::new(
            now,
            Some(task_id),
            None,
            Some(agent_id),
            kind,
            true,
            summary_code,
            detail,
        ) {
            let _ = self.store.append_activity(&event);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_event(
        &self,
        record: &AgentConversationRecord,
        message_id: Option<&str>,
        category: ContinuationEventCategory,
        outcome: &str,
        detail: &str,
        evidence_refs: &[String],
        now: i64,
    ) -> Result<(), ConversationError> {
        let key_suffix = message_id.unwrap_or(record.state.code());
        let event_key = format!("agent:{}:{}:{}", record.id, category.code(), key_suffix);
        self.store.publish_agent_conversation_event(
            &record.request_task_id,
            category,
            &event_key,
            outcome,
            detail,
            &record.requester_agent_id,
            evidence_refs,
            now,
        )?;
        Ok(())
    }

    fn start_reply_attempt(
        &self,
        conversation: &AgentConversationRecord,
        now: i64,
    ) -> Result<(DurableTaskRecord, AttemptRecord), ConversationError> {
        let task = self
            .store
            .load_task(&conversation.reply_task_id)?
            .ok_or_else(|| ConversationError::new("record_not_found", "Reply task is missing."))?;
        if !task.state.can_transition_to(TaskState::Running) {
            return Err(ConversationError::new(
                "invalid_state",
                format!(
                    "Reply task is in state {} and cannot start a responder attempt.",
                    task.state.code()
                ),
            ));
        }
        let attempt = AttemptRecord::start(
            &format!("attempt:{}:r{}", task.id, task.current_revision),
            &task.id,
            task.current_revision,
            &conversation.responder_agent_id,
            now,
        )?;
        let mut attempt = attempt;
        attempt.seal();
        let (task, attempt) = self.store.start_attempt(&attempt)?;
        Ok((task, attempt))
    }

    fn begin_reply_attempt(
        &self,
        conversation: &AgentConversationRecord,
        message: &AgentMessageRecord,
        now: i64,
    ) -> Result<(DurableTaskRecord, AttemptRecord, String), ConversationError> {
        let (task, attempt) = self.start_reply_attempt(conversation, now)?;
        let evidence_store = EvidenceStore::new(&self.evidence_root);
        let label = format!(
            "external {} response ({})",
            conversation.kind.code(),
            message.kind.code()
        );
        let evidence = evidence_store.record(
            &self.store,
            &task.id,
            Some(&attempt.id),
            "external_agent_message",
            &label,
            Some("external colleague message; data only"),
            message.body.as_bytes(),
            now,
        )?;
        let checkpoint = CheckpointReference {
            id: format!("checkpoint:{}", attempt.id),
            kind: "external_response_recorded".into(),
            summary: format!("{} response recorded", conversation.kind.code()),
            created_at: now,
        };
        let task = self
            .store
            .record_checkpoint(&task.id, &attempt.id, &checkpoint, now)?;
        Ok((task, attempt, evidence.id))
    }

    fn record_verified_result(
        &self,
        conversation: &AgentConversationRecord,
        task: &DurableTaskRecord,
        attempt: &AttemptRecord,
        evidence_id: &str,
        summary: &str,
        now: i64,
    ) -> Result<DurableTaskRecord, ConversationError> {
        let result = ResultReference {
            id: format!("result:{}:r{}", task.id, task.current_revision),
            attempt_id: attempt.id.clone(),
            task_revision: task.current_revision,
            summary: bounded_text(summary, 240),
            verified: true,
            verification_code: "sha256_digest_verified".into(),
            evidence_refs: vec![evidence_id.to_string()],
            created_at: now,
        };
        let task = self.store.record_result(&result, now)?;
        let _ = conversation;
        Ok(task)
    }

    fn complete_reply_task(
        &self,
        conversation: &AgentConversationRecord,
        message: &AgentMessageRecord,
        summary: &str,
        now: i64,
    ) -> Result<DurableTaskRecord, ConversationError> {
        if let Some(task) = self.store.load_task(&conversation.reply_task_id)?
            && task.state == TaskState::Completed
        {
            return Ok(task);
        }
        let (task, attempt, evidence_id) = self.begin_reply_attempt(conversation, message, now)?;
        let task =
            self.record_verified_result(conversation, &task, &attempt, &evidence_id, summary, now)?;
        let completed = self.store.complete_task(
            &task.id,
            task.record_revision,
            now,
            Some("external reply recorded"),
        )?;
        let _ = self.store.finish_attempt(
            &attempt.id,
            AttemptState::Completed,
            Some("external_reply_recorded"),
            now,
        );
        Ok(completed)
    }

    fn receive_work_result(
        &self,
        conversation: &AgentConversationRecord,
        message: &AgentMessageRecord,
        summary: &str,
        now: i64,
    ) -> Result<DurableTaskRecord, ConversationError> {
        let task = self
            .store
            .load_task(&conversation.reply_task_id)?
            .ok_or_else(|| ConversationError::new("record_not_found", "Reply task missing."))?;
        if task.state != TaskState::Running {
            return Err(ConversationError::new(
                "invalid_state",
                "The reply task is not running and cannot receive a result.",
            ));
        }
        let attempt_id = task.current_attempt_id.clone().ok_or_else(|| {
            ConversationError::new("invalid_state", "The accepted work has no active attempt.")
        })?;
        let attempt = self
            .store
            .list_attempts(&task.id)?
            .into_iter()
            .find(|attempt| attempt.id == attempt_id)
            .ok_or_else(|| ConversationError::new("record_not_found", "Attempt is missing."))?;
        let evidence_store = EvidenceStore::new(&self.evidence_root);
        let evidence = evidence_store.record(
            &self.store,
            &task.id,
            Some(&attempt.id),
            "external_agent_message",
            &format!("external {} result", conversation.kind.code()),
            Some("external colleague result; data only"),
            message.body.as_bytes(),
            now,
        )?;
        let checkpoint = CheckpointReference {
            id: format!("checkpoint:{}:result", attempt.id),
            kind: "external_work_result_recorded".into(),
            summary: "external work result recorded; owner acceptance pending".into(),
            created_at: now,
        };
        let task = self
            .store
            .record_checkpoint(&task.id, &attempt.id, &checkpoint, now)?;
        // Keep the attempt active and the task Running: the result is verified evidence, but the
        // request is not complete until the owner explicitly accepts it.
        self.record_verified_result(conversation, &task, &attempt, &evidence.id, summary, now)
    }

    fn fail_reply_task(
        &self,
        conversation: &AgentConversationRecord,
        note: &str,
        now: i64,
    ) -> Result<(), ConversationError> {
        let Some(mut task) = self.store.load_task(&conversation.reply_task_id)? else {
            return Ok(());
        };
        if task.state.is_terminal() {
            return Ok(());
        }
        if task.state == TaskState::Ready || task.state == TaskState::Waiting {
            task = self.store.transition_task(
                &task.id,
                task.record_revision,
                TaskState::Running,
                now,
                Some("external responder reporting failure"),
            )?;
        }
        let attempt_id = task.current_attempt_id.clone();
        self.store.transition_task(
            &task.id,
            task.record_revision,
            TaskState::Failed,
            now,
            Some(note),
        )?;
        if let Some(attempt_id) = attempt_id
            && let Ok(Some(attempt)) = self.store.list_attempts(&task.id).map(|attempts| {
                attempts
                    .into_iter()
                    .find(|attempt| attempt.id == attempt_id && !attempt.state.is_terminal())
            })
        {
            let _ = self
                .store
                .finish_attempt(&attempt.id, AttemptState::Failed, Some(note), now);
        }
        Ok(())
    }

    fn validate_refs(refs: &[String], field: &str) -> Result<Vec<String>, ConversationError> {
        if refs.len() > MAX_MESSAGE_REFS {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("At most {MAX_MESSAGE_REFS} {field} references are allowed."),
            ));
        }
        let mut output = Vec::new();
        for reference in refs {
            let trimmed = reference.trim();
            if trimmed.is_empty() || trimmed.chars().count() > MAX_MESSAGE_REF_CHARS {
                return Err(ConversationError::new(
                    "invalid_arguments",
                    format!(
                        "Each {field} reference must be 1..={MAX_MESSAGE_REF_CHARS} characters."
                    ),
                ));
            }
            if looks_secret_like(trimmed) {
                return Err(ConversationError::new(
                    "secret_material_rejected",
                    format!("{field} references must not contain credential-like material."),
                ));
            }
            if !output.contains(&trimmed.to_string()) {
                output.push(trimmed.to_string());
            }
        }
        Ok(output)
    }

    fn validate_body(text: &str, field: &str) -> Result<String, ConversationError> {
        if text.len() > MAX_CONVERSATION_PAYLOAD_BYTES {
            return Err(ConversationError::new(
                "payload_too_large",
                format!("{field} exceeds {MAX_CONVERSATION_PAYLOAD_BYTES} bytes."),
            ));
        }
        if looks_secret_like(text) {
            return Err(ConversationError::new(
                "secret_material_rejected",
                format!("{field} contains credential-like material and was refused."),
            ));
        }
        Ok(text.trim().to_string())
    }

    fn validate_optional_field(
        text: Option<&str>,
        field: &str,
    ) -> Result<Option<String>, ConversationError> {
        match text {
            None => Ok(None),
            Some(value) => {
                let value = Self::validate_body(value, field)?;
                if value.is_empty() {
                    Ok(None)
                } else if value.chars().count() > MAX_CONVERSATION_OBJECTIVE_CHARS {
                    Err(ConversationError::new(
                        "invalid_arguments",
                        format!("{field} exceeds {MAX_CONVERSATION_OBJECTIVE_CHARS} characters."),
                    ))
                } else {
                    Ok(Some(value))
                }
            }
        }
    }

    fn validate_identity_text(value: &str, field: &str) -> Result<String, ConversationError> {
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 120 {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("{field} must be 1..=120 characters."),
            ));
        }
        if trimmed.chars().any(|c| c.is_control()) {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("{field} contains control characters."),
            ));
        }
        Ok(trimmed.to_string())
    }

    // ------------------------------------------------------------------ create

    pub fn create_consultation(
        &self,
        request: CreateConversationRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        self.create_conversation(ConversationKind::Consultation, request, now)
    }

    pub fn create_work_request(
        &self,
        request: CreateConversationRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        self.create_conversation(ConversationKind::WorkRequest, request, now)
    }

    fn create_conversation(
        &self,
        kind: ConversationKind,
        request: CreateConversationRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let requester =
            Self::validate_identity_text(&request.requester_agent_id, "requester_agent_id")?;
        let responder_session_id =
            Self::validate_identity_text(&request.responder_session_id, "responder_session_id")?;
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let title = {
            let trimmed = request.title.trim();
            if trimmed.is_empty() || trimmed.chars().count() > MAX_CONVERSATION_TITLE_CHARS {
                return Err(ConversationError::new(
                    "invalid_arguments",
                    format!("title must be 1..={MAX_CONVERSATION_TITLE_CHARS} characters."),
                ));
            }
            if looks_secret_like(trimmed) {
                return Err(ConversationError::new(
                    "secret_material_rejected",
                    "title contains credential-like material and was refused.",
                ));
            }
            trimmed.to_string()
        };
        let body = Self::validate_body(&request.body, "body")?;
        if body.is_empty() {
            return Err(ConversationError::new(
                "invalid_arguments",
                "body must not be empty.",
            ));
        }
        let scope = Self::validate_optional_field(request.scope.as_deref(), "scope")?;
        let deliverable =
            Self::validate_optional_field(request.deliverable.as_deref(), "deliverable")?;
        let acceptance_criteria = Self::validate_optional_field(
            request.acceptance_criteria.as_deref(),
            "acceptance_criteria",
        )?;
        if kind == ConversationKind::Consultation
            && (scope.is_some() || deliverable.is_some() || acceptance_criteria.is_some())
        {
            return Err(ConversationError::new(
                "invalid_arguments",
                "consultation requests do not carry work scope, deliverable or acceptance criteria.",
            ));
        }
        if kind == ConversationKind::WorkRequest && deliverable.is_none() {
            return Err(ConversationError::new(
                "invalid_arguments",
                "work_request requires an explicit deliverable.",
            ));
        }
        let artifact_refs = Self::validate_refs(&request.artifact_refs, "artifact")?;
        let evidence_refs = Self::validate_refs(&request.evidence_refs, "evidence")?;
        let language = request
            .language
            .as_deref()
            .map(|value| Self::validate_identity_text(value, "language"))
            .transpose()?;
        let priority = request
            .priority
            .as_deref()
            .map(|value| Self::validate_identity_text(value, "priority"))
            .transpose()?;
        let ttl = request
            .expires_in_seconds
            .unwrap_or(DEFAULT_CONVERSATION_TTL_SECONDS);
        if !(MIN_CONVERSATION_TTL_SECONDS..=MAX_CONVERSATION_TTL_SECONDS).contains(&ttl) {
            return Err(ConversationError::new(
                "invalid_expiry",
                format!(
                    "expires_in_seconds must be {MIN_CONVERSATION_TTL_SECONDS}..={MAX_CONVERSATION_TTL_SECONDS}."
                ),
            ));
        }
        let expires_at = now.saturating_add(ttl);

        // Explicit validation of the originating task, if present: link only, never modify it.
        let originating_task_id = match request.originating_task_id.as_deref() {
            None => None,
            Some(id) => {
                let id = Self::validate_identity_text(id, "originating_task_id")?;
                if self.store.load_task(&id)?.is_none() {
                    return Err(ConversationError::new(
                        "originating_task_not_found",
                        "The originating task does not exist.",
                    ));
                }
                Some(id)
            }
        };

        let request_digest = request_digest(
            self.external.profile_id(),
            kind,
            &requester,
            &responder_session_id,
            &title,
            &body,
            scope.as_deref(),
            deliverable.as_deref(),
            acceptance_criteria.as_deref(),
            &request.artifact_refs,
            &request.evidence_refs,
            ttl,
        );
        if let Some(existing) =
            self.find_conversation_by_idempotency(&requester, &idempotency_key)?
        {
            if existing.request_digest == request_digest {
                return Ok(conversation_receipt(&existing, true));
            }
            return Err(ConversationError::new(
                "idempotency_conflict",
                "The idempotency key was already used for a different request.",
            ));
        }

        // Parent threading and bounded delegation depth.
        let (parent_request_id, delegation_depth, correlation_id) = match request
            .parent_request_id
            .as_deref()
        {
            None => (
                None,
                0,
                match request.correlation_id.as_deref() {
                    Some(id) => Self::validate_identity_text(id, "correlation_id")?,
                    None => format!(
                        "corr:{}",
                        short_hash(&format!("{requester}:{idempotency_key}"))
                    ),
                },
            ),
            Some(parent_id) => {
                let parent_id = Self::validate_identity_text(parent_id, "parent_request_id")?;
                let parent = self.load_conversation(&parent_id)?.ok_or_else(|| {
                    ConversationError::new(
                        "parent_not_found",
                        "The parent conversation does not exist.",
                    )
                })?;
                if parent.is_closed() {
                    return Err(ConversationError::new(
                        "parent_closed",
                        "A child request cannot be created from a closed conversation.",
                    ));
                }
                let depth = parent.delegation_depth.saturating_add(1);
                if depth > MAX_DELEGATION_DEPTH {
                    return Err(ConversationError::new(
                        "depth_exceeded",
                        format!("Delegation depth exceeds the maximum of {MAX_DELEGATION_DEPTH}."),
                    ));
                }
                if let Some(explicit) = request.correlation_id.as_deref()
                    && explicit.trim() != parent.correlation_id
                {
                    return Err(ConversationError::new(
                        "correlation_mismatch",
                        "A child request must keep its parent's correlation identity.",
                    ));
                }
                (Some(parent.id), depth, parent.correlation_id)
            }
        };

        // Recipient session binding and receive permission check; an unknown/revoked/expired
        // recipient is refused without revealing anything about the session's client data.
        let recipient = self
            .external
            .session_identity(&responder_session_id, now)?
            .ok_or_else(|| {
                ConversationError::new(
                    "recipient_not_found",
                    "The recipient session was not found.",
                )
            })?;
        if !matches!(
            recipient.state,
            ExternalSessionState::Active | ExternalSessionState::Disconnected
        ) {
            return Err(ConversationError::new(
                "recipient_unavailable",
                format!(
                    "The recipient session is not available (state {}).",
                    recipient.state.code()
                ),
            ));
        }
        let required_permission = kind.receive_permission();
        if !recipient.permissions.contains(&required_permission) {
            return Err(ConversationError::new(
                "permission_required",
                format!(
                    "The owner has not granted {} to the recipient session.",
                    required_permission.code()
                ),
            )
            .with_permission(required_permission));
        }

        let conversation_id = format!(
            "conv:{}",
            short_hash(&format!(
                "{}:{}:{}",
                self.external.profile_id(),
                requester,
                idempotency_key
            ))
        );
        let request_message_id = format!(
            "msg:{}",
            short_hash(&format!("{conversation_id}:request:{idempotency_key}"))
        );
        let request_task_id = format!("{conversation_id}:request");
        let reply_task_id = format!("{conversation_id}:reply");

        let mut request_message = AgentMessageRecord {
            id: request_message_id.clone(),
            schema_version: AGENT_CONVERSATION_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            conversation_id: conversation_id.clone(),
            direction: MessageDirection::Outbound,
            kind: match kind {
                ConversationKind::Consultation => ConversationMessageKind::ConsultationRequest,
                ConversationKind::WorkRequest => ConversationMessageKind::WorkRequest,
            },
            sender_agent_id: requester.clone(),
            recipient_agent_id: recipient.logical_agent_id.clone(),
            correlation_id: correlation_id.clone(),
            in_reply_to: None,
            idempotency_key: Some(idempotency_key.clone()),
            delivery_state: MessageDeliveryState::Created,
            body: body.clone(),
            scope,
            deliverable,
            acceptance_criteria,
            artifact_refs,
            evidence_refs,
            language: language.clone(),
            round_stance: None,
            round_position: None,
            content_trust: "data_only".into(),
            created_at: now,
            record_revision: 1,
            record_digest: String::new(),
        };
        request_message.seal();

        let mut conversation = AgentConversationRecord {
            id: conversation_id.clone(),
            schema_version: AGENT_CONVERSATION_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            kind,
            state: ConversationState::Created,
            requester_agent_id: requester.clone(),
            responder_agent_id: recipient.logical_agent_id.clone(),
            responder_session_id: responder_session_id.clone(),
            request_task_id: request_task_id.clone(),
            reply_task_id: reply_task_id.clone(),
            originating_task_id,
            parent_request_id,
            correlation_id: correlation_id.clone(),
            idempotency_key: idempotency_key.clone(),
            request_digest: request_digest.clone(),
            title: title.clone(),
            request_message_id: request_message_id.clone(),
            current_request_message_id: request_message_id.clone(),
            last_inbound_message_id: None,
            response_expected: true,
            work_accepted: false,
            delegation_depth,
            max_turns: MAX_CONVERSATION_TURNS,
            turns_used: 0,
            priority,
            language,
            created_at: now,
            updated_at: now,
            expires_at,
            record_revision: 1,
            record_digest: String::new(),
        };
        conversation.seal();

        // Durable tasks: a request task (waiting for the child reply task) and a reply task owned
        // by the responder. Both are independent of any originating task.
        let request_objective = format!(
            "{} request from {requester} to {}: {title}",
            kind.code(),
            recipient.logical_agent_id
        );
        let reply_objective = match kind {
            ConversationKind::Consultation => format!("Answer consultation: {title}"),
            ConversationKind::WorkRequest => format!("Respond to work request: {title}"),
        };
        let request_task = match self.create_task(
            &request_task_id,
            &format!("{} request: {title}", kind.code()),
            &request_objective,
            &format!("{}_request", kind.code()),
            &requester,
            now,
        ) {
            Ok(task) => task,
            Err(error) => {
                if let Some(existing) =
                    self.find_conversation_by_idempotency(&requester, &idempotency_key)?
                {
                    if existing.request_digest == request_digest {
                        return Ok(conversation_receipt(&existing, true));
                    }
                    return Err(ConversationError::new(
                        "idempotency_conflict",
                        "The idempotency key was already used for a different request.",
                    ));
                }
                return Err(error);
            }
        };
        let reply_task = match self.create_task(
            &reply_task_id,
            &reply_objective,
            &body,
            kind.task_type(),
            &recipient.logical_agent_id,
            now,
        ) {
            Ok(task) => task,
            Err(error) => {
                let _ = self.store.cancel_task(
                    &request_task.id,
                    request_task.record_revision,
                    now,
                    Some("conversation reply task creation failed"),
                );
                return Err(error);
            }
        };

        let registration = WaitRegistration::task_completion(
            &request_task_id,
            format!(
                "{} response from {}",
                kind.code(),
                recipient.logical_agent_id
            ),
            &reply_task_id,
        )
        .with_agent(&requester)
        .with_deadline(expires_at)
        .with_destination(&requester);
        self.wait_service().register(registration)?;

        // Save both records atomically in the conversation tables.
        self.store.database().write(|transaction| {
            self.save_message_tx(transaction, &request_message)?;
            self.save_conversation_tx(transaction, &conversation)?;
            Ok(())
        })?;

        let conversation = self.load_conversation(&conversation_id)?.ok_or_else(|| {
            ConversationError::new("record_not_found", "Created conversation is missing.")
        })?;
        self.record_task_activity(
            &request_task_id,
            &requester,
            "conversation_created",
            &format!("workplace.conversation.kind.{}", kind.code()),
            &format!(
                "conversation={}; responder={}",
                conversation.id, recipient.logical_agent_id
            ),
            now,
        );
        self.audit(
            "conversation:create",
            &conversation.id,
            Verdict::Allowed,
            &format!(
                "kind={}; requester={}; responder={}; session={}; turns_max={}",
                kind.code(),
                requester,
                recipient.logical_agent_id,
                responder_session_id,
                MAX_CONVERSATION_TURNS
            ),
        );
        let _ = reply_task;
        Ok(conversation_receipt(&conversation, false))
    }

    // ------------------------------------------------------------------ responder side

    pub fn inbox(
        &self,
        credentials: &ExternalSessionCredentials,
        limit: usize,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let identity = self
            .external
            .authenticate_active_identity(credentials, now)?;
        let limit = limit.clamp(1, MAX_CONVERSATION_PAGE);
        let conversation_ids: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT id FROM agent_conversations \
                     WHERE responder_session_id = ?1 AND responder_agent_id = ?2 \
                     ORDER BY updated_at DESC, id ASC LIMIT 200",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map(
                    rusqlite::params![identity.session_id, identity.logical_agent_id],
                    |row| row.get::<_, String>(0),
                )
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut messages = Vec::new();
        let mut omitted_unauthorized = 0usize;
        for conversation_id in conversation_ids {
            if messages.len() >= limit {
                break;
            }
            let Some(record) = self.load_conversation(&conversation_id)? else {
                continue;
            };
            if record.responder_session_id != identity.session_id
                || record.responder_agent_id != identity.logical_agent_id
            {
                continue;
            }
            if !identity
                .permissions
                .contains(&record.kind.receive_permission())
            {
                omitted_unauthorized += 1;
                continue;
            }
            let record = self.expire_record_if_due(record, now)?;
            if record.is_closed() {
                continue;
            }
            let all_messages = self.list_messages_for(&record.id)?;
            for message in all_messages {
                if messages.len() >= limit {
                    break;
                }
                if message.direction != MessageDirection::Outbound
                    || message.delivery_state == MessageDeliveryState::Acknowledged
                    || message.delivery_state == MessageDeliveryState::Cancelled
                {
                    continue;
                }
                // Mark delivery exactly once; polling again before acknowledgement returns the
                // same durable message (at-least-once delivery, idempotent identity).
                let mut delivered = message.clone();
                if delivered.delivery_state == MessageDeliveryState::Created {
                    delivered.delivery_state = MessageDeliveryState::Delivered;
                    delivered.record_revision = delivered.record_revision.saturating_add(1);
                    delivered.seal();
                    self.store
                        .database()
                        .write(|transaction| self.save_message_tx(transaction, &delivered))?;
                }
                if record.state == ConversationState::Created
                    || (record.state == ConversationState::ClarificationRequested
                        && delivered.kind == ConversationMessageKind::ClarificationReply)
                {
                    let _ = self.mutate_conversation(&record.id, now, |record| {
                        if record.state == ConversationState::Created {
                            record.state = ConversationState::Delivered;
                        }
                        Ok(())
                    });
                }
                messages.push(message_view(&delivered));
            }
        }
        Ok(json!({
            "schema_version": AGENT_CONVERSATION_SCHEMA_VERSION,
            "ok": true,
            "content_trust": "data_only",
            "recipient": {
                "session_id": identity.session_id,
                "logical_agent_id": identity.logical_agent_id,
                "client_id": identity.client_id,
            },
            "messages": messages,
            "omitted_unauthorized_conversations": omitted_unauthorized,
            "delivery_note": "Delivery is not acknowledgement; acknowledgement is not acceptance or approval.",
        }))
    }

    pub fn acknowledge_message(
        &self,
        credentials: &ExternalSessionCredentials,
        message_id: &str,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let identity = self
            .external
            .authenticate_active_identity(credentials, now)?;
        let message = self.load_message(message_id)?.ok_or_else(|| {
            ConversationError::new("message_not_found", "The message was not found.")
        })?;
        let mut conversation = self
            .load_conversation(&message.conversation_id)?
            .ok_or_else(|| {
                ConversationError::new("conversation_not_found", "The conversation was not found.")
            })?;
        if conversation.responder_session_id != identity.session_id
            || conversation.responder_agent_id != identity.logical_agent_id
            || message.recipient_agent_id != identity.logical_agent_id
        {
            return Err(ConversationError::new(
                "message_out_of_scope",
                "The message is not addressed to this session.",
            ));
        }
        if message.direction != MessageDirection::Outbound {
            return Err(ConversationError::new(
                "invalid_message",
                "Only an outbound request message can be acknowledged.",
            ));
        }
        if !identity
            .permissions
            .contains(&conversation.kind.receive_permission())
        {
            return Err(ConversationError::new(
                "permission_required",
                "The owner has not granted the receive permission for this conversation kind.",
            )
            .with_permission(conversation.kind.receive_permission()));
        }
        conversation = self.expire_record_if_due(conversation, now)?;
        if conversation.is_closed() {
            return Err(ConversationError::new(
                "conversation_closed",
                "The conversation is already closed.",
            ));
        }
        if message.delivery_state != MessageDeliveryState::Acknowledged {
            let mut updated = message.clone();
            updated.delivery_state = MessageDeliveryState::Acknowledged;
            updated.record_revision = updated.record_revision.saturating_add(1);
            updated.seal();
            self.store
                .database()
                .write(|transaction| self.save_message_tx(transaction, &updated))?;
            let _ = self.mutate_conversation(&conversation.id, now, |record| {
                if matches!(
                    record.state,
                    ConversationState::Created | ConversationState::Delivered
                ) {
                    record.state = ConversationState::Acknowledged;
                }
                Ok(())
            });
        }
        let conversation = self
            .load_conversation(&conversation.id)?
            .ok_or_else(|| ConversationError::new("record_not_found", "Conversation missing."))?;
        self.audit(
            "message:acknowledge",
            &conversation.id,
            Verdict::Allowed,
            &format!("message={}; ack_is_not_acceptance=true", message_id),
        );
        Ok(json!({
            "schema_version": AGENT_CONVERSATION_SCHEMA_VERSION,
            "ok": true,
            "conversation_id": conversation.id,
            "message_id": message_id,
            "delivery_state": "acknowledged",
            "acknowledgement_is_not_acceptance": true,
            "acknowledgement_is_not_execution_approval": true,
            "conversation": conversation_summary_value(&conversation, &self.external, now)?,
        }))
    }

    pub fn respond(
        &self,
        credentials: &ExternalSessionCredentials,
        request: RespondRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let identity = self
            .external
            .authenticate_active_identity(credentials, now)?;
        let conversation = self
            .load_conversation(&request.conversation_id)?
            .ok_or_else(|| {
                ConversationError::new("conversation_not_found", "The conversation was not found.")
            })?;
        if conversation.responder_session_id != identity.session_id
            || conversation.responder_agent_id != identity.logical_agent_id
        {
            return Err(ConversationError::new(
                "message_out_of_scope",
                "The conversation is not addressed to this session.",
            ));
        }
        let required = conversation.kind.receive_permission();
        if !identity.permissions.contains(&required) {
            return Err(ConversationError::new(
                "permission_required",
                "The owner has not granted the receive permission for this conversation kind.",
            )
            .with_permission(required));
        }
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let text = Self::validate_body(&request.text, "text")?;
        let artifact_refs = Self::validate_refs(&request.artifact_refs, "artifact")?;
        let evidence_refs = Self::validate_refs(&request.evidence_refs, "evidence")?;
        let language = request
            .language
            .as_deref()
            .map(|value| Self::validate_identity_text(value, "language"))
            .transpose()?;
        let requested_stance = match request.action {
            ResponderAction::Reply if conversation.kind == ConversationKind::Consultation => {
                Some(request.round_stance.unwrap_or(RoundStance::Answer))
            }
            _ => {
                if request.round_stance.is_some() || request.round_position.is_some() {
                    return Err(ConversationError::new(
                        "invalid_arguments",
                        "stance and position are only valid for a consultation reply.",
                    ));
                }
                None
            }
        };
        let requested_position = match requested_stance {
            Some(RoundStance::Answer) => {
                Self::validate_round_position(request.round_position.as_deref())?
            }
            Some(_) => {
                if request.round_position.is_some() {
                    return Err(ConversationError::new(
                        "invalid_arguments",
                        "A position label is only valid for a substantive answer stance.",
                    ));
                }
                None
            }
            None => None,
        };
        let digest = message_digest(
            conversation.kind,
            &request.action,
            &text,
            &artifact_refs,
            &evidence_refs,
            request.in_reply_to.as_str(),
            requested_stance,
            requested_position.as_deref(),
        );
        if let Some(existing) = self.find_message_by_idempotency(
            &conversation.id,
            &conversation.responder_agent_id,
            &idempotency_key,
        )? {
            if message_digest_for(
                existing.kind,
                &existing.body,
                &existing.artifact_refs,
                &existing.evidence_refs,
                existing.in_reply_to.as_deref().unwrap_or(""),
                existing.round_stance,
                existing.round_position.as_deref(),
            ) == digest
            {
                return Ok(json!({
                    "schema_version": AGENT_CONVERSATION_SCHEMA_VERSION,
                    "ok": true,
                    "duplicate_replay": true,
                    "message_id": existing.id,
                    "message_kind": existing.kind.code(),
                    "conversation_id": conversation.id,
                    "state": conversation.state.code(),
                    "content_trust": "data_only",
                }));
            }
            return Err(ConversationError::new(
                "idempotency_conflict",
                "The idempotency key was already used for a different responder message.",
            ));
        }
        self.round_guard_respond(&conversation, &request, now)?;
        let conversation = self.expire_record_if_due(conversation, now)?;
        let withdraw_after_answer = request.action == ResponderAction::Withdraw
            && conversation.kind == ConversationKind::Consultation
            && conversation.state == ConversationState::Answered;
        if conversation.is_closed() && !withdraw_after_answer {
            return Err(ConversationError::new(
                if conversation.state == ConversationState::Expired {
                    "conversation_expired"
                } else {
                    "conversation_closed"
                },
                "The conversation is closed and cannot accept another responder message.",
            ));
        }
        if let Some(correlation) = request.correlation_id.as_deref()
            && correlation.trim() != conversation.correlation_id
        {
            return Err(ConversationError::new(
                "correlation_mismatch",
                "The responder message does not carry the conversation's correlation identity.",
            ));
        }
        let in_reply_to = request.in_reply_to.trim();
        if in_reply_to != conversation.current_request_message_id {
            return Err(ConversationError::new(
                "stale_reference",
                "The response refers to an obsolete or unknown request message.",
            ));
        }
        if conversation.state == ConversationState::ClarificationRequested {
            return Err(ConversationError::new(
                "clarification_pending",
                "The requester has not answered the pending clarification request yet.",
            ));
        }
        if conversation.turns_used >= conversation.max_turns {
            return Err(ConversationError::new(
                "budget_exhausted",
                "This communication thread has reached its turn budget.",
            ));
        }

        // Validate action against kind, state, text requirements.
        let message_kind = match (conversation.kind, request.action) {
            (ConversationKind::Consultation, ResponderAction::Reply) => {
                if requested_stance == Some(RoundStance::Answer) && text.is_empty() {
                    return Err(ConversationError::new(
                        "invalid_arguments",
                        "A consultation reply needs answer text.",
                    ));
                }
                if matches!(
                    conversation.state,
                    ConversationState::Answered
                        | ConversationState::Completed
                        | ConversationState::Failed
                ) {
                    return Err(ConversationError::new(
                        "duplicate_response",
                        "This consultation was already answered.",
                    ));
                }
                if !matches!(
                    conversation.state,
                    ConversationState::Created
                        | ConversationState::Delivered
                        | ConversationState::Acknowledged
                        | ConversationState::Deferred
                        | ConversationState::Accepted
                ) {
                    return Err(ConversationError::new(
                        "invalid_state",
                        "This consultation state does not accept an answer.",
                    ));
                }
                ConversationMessageKind::ConsultationReply
            }
            (ConversationKind::Consultation, ResponderAction::Accept) => {
                if conversation.state == ConversationState::Accepted {
                    return Err(ConversationError::new(
                        "duplicate_response",
                        "This consultation invitation was already accepted.",
                    ));
                }
                if !matches!(
                    conversation.state,
                    ConversationState::Created
                        | ConversationState::Delivered
                        | ConversationState::Acknowledged
                        | ConversationState::Deferred
                ) {
                    return Err(ConversationError::new(
                        "invalid_state",
                        "This consultation state cannot be accepted.",
                    ));
                }
                ConversationMessageKind::ConsultationAccept
            }
            (ConversationKind::Consultation, ResponderAction::Withdraw) => {
                if !matches!(
                    conversation.state,
                    ConversationState::Created
                        | ConversationState::Delivered
                        | ConversationState::Acknowledged
                        | ConversationState::Deferred
                        | ConversationState::Accepted
                        | ConversationState::Answered
                        | ConversationState::ClarificationRequested
                ) {
                    return Err(ConversationError::new(
                        "invalid_state",
                        "This consultation state cannot be withdrawn.",
                    ));
                }
                ConversationMessageKind::ConsultationWithdraw
            }
            (ConversationKind::Consultation, ResponderAction::Decline) => {
                if !matches!(
                    conversation.state,
                    ConversationState::Created
                        | ConversationState::Delivered
                        | ConversationState::Acknowledged
                        | ConversationState::Deferred
                        | ConversationState::ClarificationRequested
                ) {
                    return Err(ConversationError::new(
                        "invalid_state",
                        "This consultation state cannot be declined.",
                    ));
                }
                ConversationMessageKind::ConsultationDecline
            }
            (ConversationKind::Consultation, ResponderAction::Defer) => {
                if !matches!(
                    conversation.state,
                    ConversationState::Created
                        | ConversationState::Delivered
                        | ConversationState::Acknowledged
                        | ConversationState::Deferred
                ) {
                    return Err(ConversationError::new(
                        "invalid_state",
                        "This consultation state cannot be deferred.",
                    ));
                }
                ConversationMessageKind::ConsultationDefer
            }
            (ConversationKind::WorkRequest, ResponderAction::Accept) => {
                if conversation.work_accepted {
                    return Err(ConversationError::new(
                        "duplicate_response",
                        "The work request was already accepted.",
                    ));
                }
                if !matches!(
                    conversation.state,
                    ConversationState::Created
                        | ConversationState::Delivered
                        | ConversationState::Acknowledged
                        | ConversationState::Deferred
                ) {
                    return Err(ConversationError::new(
                        "invalid_state",
                        "This work request state cannot be accepted.",
                    ));
                }
                ConversationMessageKind::WorkAccept
            }
            (ConversationKind::WorkRequest, ResponderAction::Decline) => {
                if !matches!(
                    conversation.state,
                    ConversationState::Created
                        | ConversationState::Delivered
                        | ConversationState::Acknowledged
                        | ConversationState::Deferred
                        | ConversationState::ClarificationRequested
                ) {
                    return Err(ConversationError::new(
                        "invalid_state",
                        "This work request state cannot be declined.",
                    ));
                }
                ConversationMessageKind::WorkDecline
            }
            (ConversationKind::WorkRequest, ResponderAction::Defer) => {
                if conversation.work_accepted
                    || !matches!(
                        conversation.state,
                        ConversationState::Created
                            | ConversationState::Delivered
                            | ConversationState::Acknowledged
                            | ConversationState::Deferred
                    )
                {
                    return Err(ConversationError::new(
                        "invalid_state",
                        "Only an open, not-yet-accepted work request can be deferred.",
                    ));
                }
                ConversationMessageKind::WorkDefer
            }
            (ConversationKind::WorkRequest, ResponderAction::Result) => {
                if !conversation.work_accepted {
                    return Err(ConversationError::new(
                        "work_not_accepted",
                        "Work must be explicitly accepted before a result can be returned.",
                    ));
                }
                if text.is_empty() {
                    return Err(ConversationError::new(
                        "invalid_arguments",
                        "A work result needs explicit result text.",
                    ));
                }
                if matches!(
                    conversation.state,
                    ConversationState::ResultReceived
                        | ConversationState::Completed
                        | ConversationState::Failed
                ) {
                    return Err(ConversationError::new(
                        "duplicate_response",
                        "A final result was already returned for this work request.",
                    ));
                }
                if !matches!(
                    conversation.state,
                    ConversationState::Accepted
                        | ConversationState::Acknowledged
                        | ConversationState::Delivered
                        | ConversationState::Created
                        | ConversationState::Deferred
                ) {
                    return Err(ConversationError::new(
                        "invalid_state",
                        "This work request state does not accept a result.",
                    ));
                }
                ConversationMessageKind::WorkResult
            }
            (ConversationKind::WorkRequest, ResponderAction::Fail) => {
                if !conversation.work_accepted {
                    return Err(ConversationError::new(
                        "work_not_accepted",
                        "Work must be explicitly accepted before a failure can be reported.",
                    ));
                }
                if !matches!(
                    conversation.state,
                    ConversationState::Accepted
                        | ConversationState::ClarificationRequested
                        | ConversationState::Acknowledged
                        | ConversationState::Delivered
                        | ConversationState::Created
                        | ConversationState::Deferred
                        | ConversationState::ResultReceived
                ) {
                    return Err(ConversationError::new(
                        "invalid_state",
                        "This work request state cannot report a failure.",
                    ));
                }
                ConversationMessageKind::WorkFailure
            }
            (_, ResponderAction::Clarify) => {
                if !matches!(
                    conversation.state,
                    ConversationState::Created
                        | ConversationState::Delivered
                        | ConversationState::Acknowledged
                        | ConversationState::Deferred
                        | ConversationState::Accepted
                ) {
                    return Err(ConversationError::new(
                        "invalid_state",
                        "This conversation state cannot ask for clarification.",
                    ));
                }
                if text.is_empty() {
                    return Err(ConversationError::new(
                        "invalid_arguments",
                        "A clarification request needs question text.",
                    ));
                }
                ConversationMessageKind::ClarificationRequest
            }
            (ConversationKind::Consultation, ResponderAction::Result | ResponderAction::Fail)
            | (ConversationKind::WorkRequest, ResponderAction::Reply | ResponderAction::Withdraw) =>
            {
                return Err(ConversationError::new(
                    "unsupported_action",
                    "This action is not valid for the conversation kind.",
                ));
            }
        };

        let message_id = format!(
            "msg:{}",
            short_hash(&format!(
                "{}:{}:{}",
                conversation.id, conversation.responder_agent_id, idempotency_key
            ))
        );
        let mut message = AgentMessageRecord {
            id: message_id.clone(),
            schema_version: AGENT_CONVERSATION_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            conversation_id: conversation.id.clone(),
            direction: MessageDirection::Inbound,
            kind: message_kind,
            sender_agent_id: conversation.responder_agent_id.clone(),
            recipient_agent_id: conversation.requester_agent_id.clone(),
            correlation_id: conversation.correlation_id.clone(),
            in_reply_to: Some(in_reply_to.to_string()),
            idempotency_key: Some(idempotency_key.clone()),
            delivery_state: MessageDeliveryState::Delivered,
            body: text.clone(),
            scope: None,
            deliverable: None,
            acceptance_criteria: None,
            artifact_refs,
            evidence_refs,
            language,
            round_stance: requested_stance,
            round_position: requested_position,
            content_trust: "data_only".into(),
            created_at: now,
            record_revision: 1,
            record_digest: String::new(),
        };
        message.seal();

        // Task/evidence effects first, then the atomic message+conversation record save.
        let next_state = match message_kind {
            ConversationMessageKind::ConsultationReply => {
                self.complete_reply_task(
                    &conversation,
                    &message,
                    &format!("Consultation answered: {}", conversation.title),
                    now,
                )?;
                ConversationState::Answered
            }
            ConversationMessageKind::ConsultationAccept => ConversationState::Accepted,
            ConversationMessageKind::ConsultationWithdraw => {
                if conversation.state == ConversationState::Answered {
                    ConversationState::Answered
                } else {
                    self.fail_reply_task(&conversation, "consultation_withdrawn", now)?;
                    self.cancel_tasks_for(&conversation, now, "consultation_withdrawn")?;
                    ConversationState::Declined
                }
            }
            ConversationMessageKind::ConsultationDecline => {
                self.fail_reply_task(&conversation, "consultation_declined", now)?;
                self.cancel_tasks_for(&conversation, now, "consultation_declined")?;
                ConversationState::Declined
            }
            ConversationMessageKind::ConsultationDefer => ConversationState::Deferred,
            ConversationMessageKind::WorkAccept => {
                let task = self
                    .store
                    .load_task(&conversation.reply_task_id)?
                    .ok_or_else(|| {
                        ConversationError::new("record_not_found", "Reply task missing.")
                    })?;
                if task.state == TaskState::Ready || task.state == TaskState::Waiting {
                    let _ = self.start_reply_attempt(&conversation, now)?;
                }
                ConversationState::Accepted
            }
            ConversationMessageKind::WorkDecline => {
                self.fail_reply_task(&conversation, "work_request_declined", now)?;
                self.cancel_tasks_for(&conversation, now, "work_request_declined")?;
                ConversationState::Declined
            }
            ConversationMessageKind::WorkDefer => ConversationState::Deferred,
            ConversationMessageKind::WorkResult => {
                self.receive_work_result(
                    &conversation,
                    &message,
                    &format!("Work result submitted: {}", conversation.title),
                    now,
                )?;
                ConversationState::ResultReceived
            }
            ConversationMessageKind::WorkFailure => {
                self.fail_reply_task(&conversation, "work_request_failed", now)?;
                self.cancel_tasks_for(&conversation, now, "work_request_failed")?;
                ConversationState::Failed
            }
            ConversationMessageKind::ClarificationRequest => {
                ConversationState::ClarificationRequested
            }
            ConversationMessageKind::ClarificationReply
            | ConversationMessageKind::ConsultationRequest
            | ConversationMessageKind::WorkRequest => {
                return Err(ConversationError::new(
                    "unsupported_action",
                    "Unexpected responder message kind.",
                ));
            }
        };

        let updated = self.mutate_conversation(&conversation.id, now, |record| {
            record.state = next_state;
            record.turns_used = record.turns_used.saturating_add(1);
            record.last_inbound_message_id = Some(message_id.clone());
            if message_kind == ConversationMessageKind::WorkAccept {
                record.work_accepted = true;
            }
            if matches!(
                next_state,
                ConversationState::Answered
                    | ConversationState::Declined
                    | ConversationState::ResultReceived
                    | ConversationState::Completed
                    | ConversationState::Failed
                    | ConversationState::Expired
                    | ConversationState::Cancelled
                    | ConversationState::Uncertain
            ) {
                record.response_expected = false;
            }
            Ok(())
        })?;
        let (conversation_record, ()) = updated;
        self.store
            .database()
            .write(|transaction| self.save_message_tx(transaction, &message))?;
        self.record_task_activity(
            &conversation.request_task_id,
            &conversation.responder_agent_id,
            match message_kind {
                ConversationMessageKind::WorkResult
                | ConversationMessageKind::ConsultationReply => "conversation_response_received",
                _ => "conversation_state_changed",
            },
            message_kind.label_key(),
            &format!(
                "conversation={}; message={}; state={}",
                conversation.id,
                message_id,
                conversation_record.state.code()
            ),
            now,
        );
        if matches!(message_kind, ConversationMessageKind::ConsultationReply) {
            let _ = self.wait_service().tick();
        }
        let event_category = match message_kind {
            ConversationMessageKind::ConsultationReply => {
                ContinuationEventCategory::AgentMessageReceived
            }
            _ => ContinuationEventCategory::AgentRequestUpdated,
        };
        self.publish_event(
            &conversation_record,
            Some(&message_id),
            event_category,
            message_kind.code(),
            &format!(
                "responder message state={}",
                conversation_record.state.code()
            ),
            &message.evidence_refs,
            now,
        )?;
        self.audit(
            "conversation:respond",
            &conversation_record.id,
            Verdict::Allowed,
            &format!(
                "action={}; message={}; state={}; turn={}/{}",
                message_kind.code(),
                message_id,
                conversation_record.state.code(),
                conversation_record.turns_used,
                conversation_record.max_turns
            ),
        );
        let summary = conversation_summary_value(&conversation_record, &self.external, now)?;
        Ok(json!({
            "schema_version": AGENT_CONVERSATION_SCHEMA_VERSION,
            "ok": true,
            "duplicate_replay": false,
            "conversation_id": conversation_record.id,
            "message_id": message_id,
            "message_kind": message_kind.code(),
            "state": conversation_record.state.code(),
            "content_trust": "data_only",
            "response_is_not_proof_of_work": true,
            "conversation": summary,
        }))
    }

    // ------------------------------------------------------------------ owner/requester actions

    /// Answer a responder's clarification request (local requester side). The reply is an
    /// outbound data-only message delivered on the next inbox poll.
    pub fn answer_clarification(
        &self,
        requester_agent_id: &str,
        conversation_id: &str,
        in_reply_to: &str,
        idempotency_key: &str,
        text: &str,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let requester = Self::validate_identity_text(requester_agent_id, "requester_agent_id")?;
        let idempotency_key = Self::validate_identity_text(idempotency_key, "idempotency_key")?;
        let text = Self::validate_body(text, "text")?;
        if text.is_empty() {
            return Err(ConversationError::new(
                "invalid_arguments",
                "A clarification reply needs text.",
            ));
        }
        let conversation = self.load_conversation(conversation_id)?.ok_or_else(|| {
            ConversationError::new("conversation_not_found", "Conversation not found.")
        })?;
        if conversation.requester_agent_id != requester {
            return Err(ConversationError::new(
                "message_out_of_scope",
                "Only the conversation requester can answer its clarification request.",
            ));
        }
        let conversation = self.expire_record_if_due(conversation, now)?;
        if conversation.is_closed() {
            return Err(ConversationError::new(
                "conversation_closed",
                "The conversation is closed.",
            ));
        }
        if conversation.state != ConversationState::ClarificationRequested {
            return Err(ConversationError::new(
                "invalid_state",
                "There is no pending clarification request.",
            ));
        }
        if in_reply_to.trim()
            != conversation
                .last_inbound_message_id
                .as_deref()
                .unwrap_or("")
        {
            return Err(ConversationError::new(
                "stale_reference",
                "The clarification reply does not reference the latest clarification request.",
            ));
        }
        if conversation.turns_used >= conversation.max_turns {
            return Err(ConversationError::new(
                "budget_exhausted",
                "This communication thread has reached its turn budget.",
            ));
        }
        if let Some(existing) =
            self.find_message_by_idempotency(&conversation.id, &requester, &idempotency_key)?
        {
            let digest = message_digest_for(
                existing.kind,
                &existing.body,
                &existing.artifact_refs,
                &existing.evidence_refs,
                existing.in_reply_to.as_deref().unwrap_or(""),
                existing.round_stance,
                existing.round_position.as_deref(),
            );
            let requested = message_digest_for(
                ConversationMessageKind::ClarificationReply,
                &text,
                &[],
                &[],
                in_reply_to,
                None,
                None,
            );
            if digest == requested {
                return Ok(json!({
                    "schema_version": AGENT_CONVERSATION_SCHEMA_VERSION,
                    "ok": true,
                    "duplicate_replay": true,
                    "message_id": existing.id,
                    "conversation_id": conversation.id,
                    "state": "delivered",
                }));
            }
            return Err(ConversationError::new(
                "idempotency_conflict",
                "The idempotency key was already used for a different clarification reply.",
            ));
        }
        let message_id = format!(
            "msg:{}",
            short_hash(&format!(
                "{}:{}:clarify:{}",
                conversation.id, requester, idempotency_key
            ))
        );
        let mut message = AgentMessageRecord {
            id: message_id.clone(),
            schema_version: AGENT_CONVERSATION_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            conversation_id: conversation.id.clone(),
            direction: MessageDirection::Outbound,
            kind: ConversationMessageKind::ClarificationReply,
            sender_agent_id: requester.clone(),
            recipient_agent_id: conversation.responder_agent_id.clone(),
            correlation_id: conversation.correlation_id.clone(),
            in_reply_to: Some(in_reply_to.trim().to_string()),
            idempotency_key: Some(idempotency_key.clone()),
            delivery_state: MessageDeliveryState::Created,
            body: text,
            scope: None,
            deliverable: None,
            acceptance_criteria: None,
            artifact_refs: Vec::new(),
            evidence_refs: Vec::new(),
            language: conversation.language.clone(),
            round_stance: None,
            round_position: None,
            content_trust: "data_only".into(),
            created_at: now,
            record_revision: 1,
            record_digest: String::new(),
        };
        message.seal();
        let (updated, ()) = self.mutate_conversation(&conversation.id, now, |record| {
            record.state = ConversationState::Delivered;
            record.current_request_message_id = message_id.clone();
            record.turns_used = record.turns_used.saturating_add(1);
            record.response_expected = true;
            Ok(())
        })?;
        self.store.database().write(|transaction| {
            self.save_message_tx(transaction, &message)?;
            Ok(())
        })?;
        self.publish_event(
            &updated,
            Some(&message_id),
            ContinuationEventCategory::AgentRequestUpdated,
            "clarification_reply_sent",
            "clarification reply queued for delivery",
            &[],
            now,
        )?;
        self.audit(
            "conversation:clarification_reply",
            &updated.id,
            Verdict::Allowed,
            &format!(
                "message={}; turns={}/{}",
                message_id, updated.turns_used, updated.max_turns
            ),
        );
        Ok(json!({
            "schema_version": AGENT_CONVERSATION_SCHEMA_VERSION,
            "ok": true,
            "duplicate_replay": false,
            "conversation_id": updated.id,
            "message_id": message_id,
            "state": updated.state.code(),
            "delivery_waits_for_recipient": true,
        }))
    }

    pub fn cancel_conversation(
        &self,
        conversation_id: &str,
        owner: &str,
        reason: Option<&str>,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let conversation = self.load_conversation(conversation_id)?.ok_or_else(|| {
            ConversationError::new("conversation_not_found", "Conversation not found.")
        })?;
        if conversation.is_closed() {
            return Err(ConversationError::new(
                "conversation_closed",
                "The conversation is already closed.",
            ));
        }
        let (updated, ()) = self.mutate_conversation(conversation_id, now, |record| {
            record.state = ConversationState::Cancelled;
            record.response_expected = false;
            Ok(())
        })?;
        self.cancel_tasks_for(&updated, now, "conversation_cancelled_by_owner")?;
        let messages = self.list_messages_for(&updated.id)?;
        for mut message in messages {
            if message.delivery_state != MessageDeliveryState::Acknowledged
                && message.direction == MessageDirection::Outbound
            {
                message.delivery_state = MessageDeliveryState::Cancelled;
                message.record_revision = message.record_revision.saturating_add(1);
                message.seal();
                self.store
                    .database()
                    .write(|transaction| self.save_message_tx(transaction, &message))?;
            }
        }
        self.publish_event(
            &updated,
            None,
            ContinuationEventCategory::AgentRequestUpdated,
            "cancelled_by_owner",
            reason.unwrap_or("cancelled"),
            &[],
            now,
        )?;
        self.record_task_activity(
            &updated.request_task_id,
            owner,
            "conversation_cancelled",
            "workplace.conversation.state.cancelled",
            &format!("conversation={}; by={}", updated.id, safe_actor(owner)),
            now,
        );
        self.audit(
            "conversation:cancel",
            &updated.id,
            Verdict::Allowed,
            &format!(
                "by={}; tasks_cancelled=true; external_agent_not_terminated=true",
                safe_actor(owner)
            ),
        );
        Ok(json!({
            "schema_version": AGENT_CONVERSATION_SCHEMA_VERSION,
            "ok": true,
            "conversation_id": updated.id,
            "state": updated.state.code(),
            "tasks_cancelled": true,
            "external_agent_process_terminated": false,
        }))
    }

    pub fn accept_work_result(
        &self,
        conversation_id: &str,
        owner: &str,
        note: Option<&str>,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let conversation = self.load_conversation(conversation_id)?.ok_or_else(|| {
            ConversationError::new("conversation_not_found", "Conversation not found.")
        })?;
        if conversation.kind != ConversationKind::WorkRequest {
            return Err(ConversationError::new(
                "unsupported_action",
                "Only a work request has an owner-acceptable result.",
            ));
        }
        if conversation.is_closed() {
            return Err(ConversationError::new(
                "conversation_closed",
                "The conversation is already closed.",
            ));
        }
        if conversation.state != ConversationState::ResultReceived {
            return Err(ConversationError::new(
                "invalid_state",
                "Only a received work result can be accepted by the owner.",
            ));
        }
        let reply_task = self
            .store
            .load_task(&conversation.reply_task_id)?
            .ok_or_else(|| ConversationError::new("record_not_found", "Reply task missing."))?;
        if reply_task.state != TaskState::Running {
            return Err(ConversationError::new(
                "invalid_state",
                "The reply task is not running an accepted work result.",
            ));
        }
        let result = reply_task.latest_result.clone().ok_or_else(|| {
            ConversationError::new("record_not_found", "The external work result is missing.")
        })?;
        if !result.verified || result.task_revision != reply_task.current_revision {
            return Err(ConversationError::new(
                "invalid_state",
                "The external work result is not verified for the current task revision.",
            ));
        }
        let completed = self.store.complete_task(
            &reply_task.id,
            reply_task.record_revision,
            now,
            note.or(Some("owner accepted external work result")),
        )?;
        if let Some(attempt) = self
            .store
            .list_attempts(&reply_task.id)?
            .into_iter()
            .find(|attempt| attempt.id == result.attempt_id && !attempt.state.is_terminal())
        {
            let _ = self.store.finish_attempt(
                &attempt.id,
                AttemptState::Completed,
                Some("owner_accepted_work_result"),
                now,
            );
        }
        let (updated, ()) = self.mutate_conversation(conversation_id, now, |record| {
            record.state = ConversationState::Completed;
            record.response_expected = false;
            Ok(())
        })?;
        let _ = self.wait_service().tick();
        self.publish_event(
            &updated,
            None,
            ContinuationEventCategory::AgentRequestUpdated,
            "result_accepted_by_owner",
            note.unwrap_or("owner accepted result"),
            &completed
                .latest_result
                .as_ref()
                .map(|result| result.evidence_refs.clone())
                .unwrap_or_default(),
            now,
        )?;
        self.record_task_activity(
            &updated.request_task_id,
            owner,
            "conversation_result_accepted",
            "workplace.conversation.state.completed",
            &format!("conversation={}; by={}", updated.id, safe_actor(owner)),
            now,
        );
        self.audit(
            "conversation:accept_result",
            &updated.id,
            Verdict::Allowed,
            &format!("by={}; state=completed", safe_actor(owner)),
        );
        Ok(json!({
            "schema_version": AGENT_CONVERSATION_SCHEMA_VERSION,
            "ok": true,
            "conversation_id": updated.id,
            "state": updated.state.code(),
            "result_task_completed": true,
            "originating_task_modified": false,
        }))
    }

    pub fn expire_due(&self, now: i64) -> Result<usize, ConversationError> {
        let ids: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT id FROM agent_conversations \
                     WHERE expires_at <= ?1 AND state NOT IN \
                     ('declined','answered','completed','failed','expired','cancelled','uncertain')",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([now], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut count = 0;
        for id in ids {
            self.expire_one(&id, now)?;
            count += 1;
        }
        Ok(count)
    }

    fn expire_all_due_best_effort(&self, now: i64) {
        let _ = self.expire_due(now);
    }

    // ------------------------------------------------------------------ owner views

    pub fn list_owner_views(
        &self,
        now: i64,
    ) -> Result<Vec<ConversationSummary>, ConversationError> {
        self.expire_all_due_best_effort(now);
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM agent_conversations \
                     ORDER BY CASE state WHEN 'result_received' THEN 0 WHEN 'delivered' THEN 1 \
                       WHEN 'acknowledged' THEN 2 WHEN 'created' THEN 3 WHEN 'accepted' THEN 4 \
                       ELSE 5 END, updated_at DESC, id ASC LIMIT 100",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut summaries = Vec::new();
        for json in rows {
            let record: AgentConversationRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new("storage_corrupt", "Conversation record is invalid.")
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                continue;
            }
            match conversation_summary(&record, &self.external, &self.store, now) {
                Ok(summary) => summaries.push(summary),
                Err(_) => continue,
            }
        }
        Ok(summaries)
    }

    pub fn owner_detail(
        &self,
        conversation_id: &str,
        now: i64,
    ) -> Result<Option<ConversationDetail>, ConversationError> {
        let Some(record) = self.load_conversation(conversation_id)? else {
            return Ok(None);
        };
        let record = self.expire_record_if_due(record, now)?;
        let summary = conversation_summary(&record, &self.external, &self.store, now)?;
        let messages = self
            .list_messages_for(&record.id)?
            .into_iter()
            .map(|message| message_view(&message))
            .collect::<Vec<_>>();
        let request_task = self.store.load_task(&record.request_task_id)?;
        let reply_task = self.store.load_task(&record.reply_task_id)?;
        let inbound_result =
            self.list_messages_for(&record.id)?
                .into_iter()
                .rev()
                .find(|message| {
                    message.direction == MessageDirection::Inbound
                        && message.kind == ConversationMessageKind::WorkResult
                });
        let task_result = reply_task
            .as_ref()
            .and_then(|task| task.latest_result.as_ref());
        let result_summary = inbound_result
            .as_ref()
            .map(|message| bounded_text(&message.body, MAX_CONVERSATION_BODY_PREVIEW))
            .or_else(|| task_result.map(|result| result.summary.clone()));
        let result_verified = task_result.is_some_and(|result| result.verified);
        let evidence_refs = task_result
            .map(|result| result.evidence_refs.clone())
            .filter(|refs| !refs.is_empty())
            .or_else(|| {
                inbound_result
                    .as_ref()
                    .map(|message| message.evidence_refs.clone())
            })
            .unwrap_or_default();
        let mut needs_owner_reasons = Vec::new();
        let mut owner_notes = Vec::new();
        match record.state {
            ConversationState::ResultReceived => {
                needs_owner_reasons.push("owner_review_external_result".into());
            }
            ConversationState::ClarificationRequested => {
                needs_owner_reasons.push("requester_answer_clarification".into());
            }
            ConversationState::Deferred => {
                owner_notes.push("recipient_deferred_response".into());
            }
            ConversationState::Expired => owner_notes.push("conversation_expired".into()),
            ConversationState::Cancelled => owner_notes.push("cancelled_by_owner".into()),
            ConversationState::Declined => {
                owner_notes.push("declined_is_a_legitimate_outcome".into())
            }
            ConversationState::Failed => owner_notes.push("external_work_failed".into()),
            ConversationState::Uncertain => {
                owner_notes.push("outcome_uncertain_no_automatic_replay".into())
            }
            _ => {}
        }
        if summary.delivery_waits_for_recipient {
            owner_notes.push("delivery_waits_for_recipient_session".into());
        }
        if summary.responder_session_state.as_deref() == Some("revoked") {
            needs_owner_reasons.push("recipient_session_revoked".into());
        }
        if summary.responder_session_state.as_deref() == Some("expired") {
            needs_owner_reasons.push("recipient_session_expired".into());
        }
        Ok(Some(ConversationDetail {
            conversation: summary,
            messages,
            request_task_state: request_task
                .map(|task| task.state.code().to_string())
                .unwrap_or_else(|| "missing".into()),
            reply_task_state: reply_task
                .map(|task| task.state.code().to_string())
                .unwrap_or_else(|| "missing".into()),
            result_summary,
            result_verified,
            evidence_refs,
            owner_notes,
            needs_owner_reasons,
        }))
    }
}

// ---------------------------------------------------------------------- free helpers

fn safe_actor(value: &str) -> String {
    let trimmed: String = value.chars().filter(|c| !c.is_control()).take(80).collect();
    if trimmed.trim().is_empty() {
        "owner".into()
    } else {
        trimmed
    }
}

fn short_hash(text: &str) -> String {
    hash_bytes(text.as_bytes(), Algorithm::Sha256)
        .chars()
        .take(16)
        .collect()
}

fn bounded_text(value: &str, limit: usize) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if out.chars().count() >= limit {
            break;
        }
        if ch.is_control() && ch != '\n' && ch != '\t' {
            continue;
        }
        out.push(ch);
    }
    out
}

fn looks_secret_like(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let patterns = [
        "password=",
        "password:",
        "passwd=",
        "api_key=",
        "api key",
        "apikey=",
        "secret=",
        "token=",
        "authorization: bearer",
        "-----begin private key-----",
        "-----begin rsa private key-----",
        "rcs_",
    ];
    if patterns.iter().any(|pattern| lower.contains(pattern)) {
        return true;
    }
    // Long opaque token-looking spans are refused conservatively.
    text.split_whitespace().any(|word| {
        word.len() >= 40
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            && word.chars().any(|c| c.is_ascii_digit())
            && word.chars().any(|c| c.is_ascii_alphabetic())
    })
}

#[allow(clippy::too_many_arguments)]
fn request_digest(
    profile_id: &str,
    kind: ConversationKind,
    requester: &str,
    responder_session: &str,
    title: &str,
    body: &str,
    scope: Option<&str>,
    deliverable: Option<&str>,
    acceptance: Option<&str>,
    artifact_refs: &[String],
    evidence_refs: &[String],
    ttl: i64,
) -> String {
    let canonical = json!({
        "profile": profile_id,
        "kind": kind.code(),
        "requester": requester,
        "responder_session": responder_session,
        "title": title,
        "body": body,
        "scope": scope,
        "deliverable": deliverable,
        "acceptance": acceptance,
        "artifact_refs": artifact_refs,
        "evidence_refs": evidence_refs,
        "ttl": ttl,
    });
    hash_bytes(canonical.to_string().as_bytes(), Algorithm::Sha256)
}

#[allow(clippy::too_many_arguments)]
fn message_digest(
    conversation_kind: ConversationKind,
    action: &ResponderAction,
    text: &str,
    artifact_refs: &[String],
    evidence_refs: &[String],
    in_reply_to: &str,
    round_stance: Option<RoundStance>,
    round_position: Option<&str>,
) -> String {
    let kind = match (conversation_kind, action) {
        (ConversationKind::Consultation, ResponderAction::Reply) => {
            ConversationMessageKind::ConsultationReply
        }
        (ConversationKind::Consultation, ResponderAction::Accept) => {
            ConversationMessageKind::ConsultationAccept
        }
        (ConversationKind::Consultation, ResponderAction::Withdraw) => {
            ConversationMessageKind::ConsultationWithdraw
        }
        (ConversationKind::Consultation, ResponderAction::Decline) => {
            ConversationMessageKind::ConsultationDecline
        }
        (ConversationKind::Consultation, ResponderAction::Defer) => {
            ConversationMessageKind::ConsultationDefer
        }
        (ConversationKind::WorkRequest, ResponderAction::Accept) => {
            ConversationMessageKind::WorkAccept
        }
        (ConversationKind::WorkRequest, ResponderAction::Decline) => {
            ConversationMessageKind::WorkDecline
        }
        (ConversationKind::WorkRequest, ResponderAction::Defer) => {
            ConversationMessageKind::WorkDefer
        }
        (ConversationKind::WorkRequest, ResponderAction::Result) => {
            ConversationMessageKind::WorkResult
        }
        (ConversationKind::WorkRequest, ResponderAction::Fail) => {
            ConversationMessageKind::WorkFailure
        }
        (_, ResponderAction::Clarify) => ConversationMessageKind::ClarificationRequest,
        (ConversationKind::Consultation, ResponderAction::Result)
        | (ConversationKind::Consultation, ResponderAction::Fail)
        | (ConversationKind::WorkRequest, ResponderAction::Reply)
        | (ConversationKind::WorkRequest, ResponderAction::Withdraw) => {
            ConversationMessageKind::ClarificationRequest
        }
    };
    message_digest_for(
        kind,
        text,
        artifact_refs,
        evidence_refs,
        in_reply_to,
        round_stance,
        round_position,
    )
}

#[allow(clippy::too_many_arguments)]
fn message_digest_for(
    kind: ConversationMessageKind,
    text: &str,
    artifact_refs: &[String],
    evidence_refs: &[String],
    in_reply_to: &str,
    round_stance: Option<RoundStance>,
    round_position: Option<&str>,
) -> String {
    let canonical = json!({
        "kind": kind.code(),
        "text": text,
        "artifact_refs": artifact_refs,
        "evidence_refs": evidence_refs,
        "in_reply_to": in_reply_to,
        "round_stance": round_stance.map(RoundStance::code),
        "round_position": round_position,
    });
    hash_bytes(canonical.to_string().as_bytes(), Algorithm::Sha256)
}

fn conversation_receipt(record: &AgentConversationRecord, replay: bool) -> Value {
    json!({
        "schema_version": AGENT_CONVERSATION_SCHEMA_VERSION,
        "ok": true,
        "conversation_id": record.id,
        "kind": record.kind.code(),
        "state": record.state.code(),
        "requester_agent_id": record.requester_agent_id,
        "responder_agent_id": record.responder_agent_id,
        "responder_session_id": record.responder_session_id,
        "request_message_id": record.request_message_id,
        "request_task_id": record.request_task_id,
        "reply_task_id": record.reply_task_id,
        "correlation_id": record.correlation_id,
        "delegation_depth": record.delegation_depth,
        "expires_at": record.expires_at,
        "duplicate_replay": replay,
        "delivery_waits_for_recipient": true,
        "automatic_execution": false,
        "automatic_response_required": false,
        "content_trust": "data_only",
        "turn_budget": {"used": record.turns_used, "max": record.max_turns},
    })
}

fn conversation_summary_value(
    record: &AgentConversationRecord,
    external: &ExternalSessionService,
    now: i64,
) -> Result<Value, ConversationError> {
    let summary = conversation_summary(record, external, &external.store().clone(), now)?;
    serde_json::to_value(summary)
        .map_err(|_| ConversationError::new("storage_corrupt", "Summary serialization failed."))
}

fn conversation_summary(
    record: &AgentConversationRecord,
    external: &ExternalSessionService,
    store: &SqliteTaskStore,
    now: i64,
) -> Result<ConversationSummary, ConversationError> {
    let responder_session = external.session_identity(&record.responder_session_id, now)?;
    let session_state = responder_session
        .as_ref()
        .map(|identity| identity.state.code().to_string());
    let request_task = store.load_task(&record.request_task_id)?;
    let reply_task = store.load_task(&record.reply_task_id)?;
    let request_task_state = request_task
        .as_ref()
        .map(|task| task.state.code().to_string())
        .unwrap_or_else(|| "missing".into());
    let reply_task_state = reply_task
        .as_ref()
        .map(|task| task.state.code().to_string())
        .unwrap_or_else(|| "missing".into());
    let result_available = reply_task
        .as_ref()
        .is_some_and(|task| task.latest_result.is_some())
        || record.state == ConversationState::ResultReceived;
    let waiting_for_response = record.response_expected && !record.is_closed();
    let delivery_waits_for_recipient = waiting_for_response
        && (!matches!(
            session_state.as_deref(),
            Some("active") | Some("disconnected")
        ) || record.state == ConversationState::Created);
    let mut owner_action_keys = Vec::new();
    if record.kind == ConversationKind::WorkRequest
        && record.state == ConversationState::ResultReceived
        && !record.is_closed()
    {
        owner_action_keys.push("workplace.conversation.action.accept_result".to_string());
    }
    if !record.is_closed() {
        owner_action_keys.push("workplace.conversation.action.cancel".to_string());
    }
    let needs_owner = matches!(
        record.state,
        ConversationState::ResultReceived | ConversationState::ClarificationRequested
    ) || (!record.is_closed()
        && matches!(
            session_state.as_deref(),
            Some("revoked") | Some("expired") | None
        ));
    let messages = store
        .database()
        .read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM agent_messages WHERE conversation_id = ?1 \
                     ORDER BY created_at DESC, id DESC LIMIT 1",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let mut rows = statement
                .query_map([&record.id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.next()
                .transpose()
                .map_err(crate::session_store::map_sql_error)
        })?
        .and_then(|json| serde_json::from_str::<AgentMessageRecord>(&json).ok());
    let latest_message_delivery = messages
        .as_ref()
        .map(|message| message.delivery_state.code().to_string());
    let latest_responder_message_kind = messages
        .as_ref()
        .filter(|message| message.direction == MessageDirection::Inbound)
        .map(|message| message.kind.code().to_string());
    Ok(ConversationSummary {
        id: record.id.clone(),
        kind: record.kind,
        kind_key: record.kind.label_key().to_string(),
        state: record.state,
        state_code: record.state.code().to_string(),
        state_key: record.state.label_key().to_string(),
        requester_agent_id: record.requester_agent_id.clone(),
        responder_agent_id: record.responder_agent_id.clone(),
        responder_session_id: record.responder_session_id.clone(),
        responder_session_state: session_state,
        title: record.title.clone(),
        response_expected: record.response_expected,
        waiting_for_response,
        delivery_waits_for_recipient,
        needs_owner,
        owner_action_keys,
        result_available,
        originating_task_id: record.originating_task_id.clone(),
        request_task_id: record.request_task_id.clone(),
        reply_task_id: record.reply_task_id.clone(),
        request_task_state,
        reply_task_state,
        turns_used: record.turns_used,
        max_turns: record.max_turns,
        expires_at: record.expires_at,
        created_at: record.created_at,
        updated_at: record.updated_at,
        latest_message_delivery,
        latest_responder_message_kind,
    })
}

fn message_view(message: &AgentMessageRecord) -> ConversationMessageView {
    ConversationMessageView {
        id: message.id.clone(),
        conversation_id: message.conversation_id.clone(),
        direction: message.direction.code().to_string(),
        kind: message.kind,
        kind_code: message.kind.code().to_string(),
        kind_key: message.kind.label_key().to_string(),
        sender_agent_id: message.sender_agent_id.clone(),
        recipient_agent_id: message.recipient_agent_id.clone(),
        delivery_state: message.delivery_state.code().to_string(),
        delivery_key: message.delivery_state.label_key().to_string(),
        body: message.body.clone(),
        content_trust: message.content_trust.clone(),
        in_reply_to: message.in_reply_to.clone(),
        correlation_id: message.correlation_id.clone(),
        artifact_refs: message.artifact_refs.clone(),
        evidence_refs: message.evidence_refs.clone(),
        language: message.language.clone(),
        created_at: message.created_at,
    }
}

#[cfg(test)]
mod tests;
