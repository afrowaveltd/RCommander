//! Durable personal mailboxes for human and AI participants (Milestone 2E.9).
//!
//! A mailbox belongs to a durable owner identity, never to a running process, model session or
//! provider. Delivery is purely local and durable: it requires no live model, starts no
//! inference and creates no tasks or consultations. Submitted message content is immutable;
//! read/unread, folders, labels, flags and preferences are per-mailbox mutable organization.
//! Privacy is enforced by mailbox-scoped queries over the shared profile session database
//! (additive schema v11); no cross-profile or cross-mailbox listing, search or ID lookup exists.

use crate::durable_proposals::text_contains_secret_material;
use crate::durable_tasks::SqliteTaskStore;
use crate::external_sessions::{
    ExternalSessionCredentials, ExternalSessionError, ExternalSessionService,
};
use crate::session_store::{StorageError, map_sql_error};
use rc_core::agent_tools::AgentToolPermission;
use rc_core::checksum::{Algorithm, hash_bytes};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAILBOX_SCHEMA_VERSION: u32 = 1;
pub const MAILBOX_ADDRESS_DOMAIN: &str = "tokenhouse.local";
pub const MAX_MAILBOX_ADDRESS_LOCAL_CHARS: usize = 64;
pub const MAX_MAILBOX_DISPLAY_NAME_CHARS: usize = 120;
pub const MAX_MAILBOX_OWNER_ID_CHARS: usize = 120;
pub const MAX_MAILBOX_ALIASES: usize = 16;
pub const MIN_MAILBOX_CAPACITY_BYTES: u64 = 256;
pub const DEFAULT_MAILBOX_CAPACITY_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_MAILBOX_CAPACITY_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_MESSAGE_SUBJECT_CHARS: usize = 300;
pub const MAX_MESSAGE_BODY_BYTES: usize = 64 * 1024;
pub const MAX_MESSAGE_RECIPIENTS: usize = 32;
pub const MAX_MESSAGE_LABELS: usize = 16;
pub const MAX_MESSAGE_LABEL_CHARS: usize = 48;
pub const MAX_MESSAGE_REFERENCES: usize = 16;
pub const MAX_MESSAGE_REFERENCE_ID_CHARS: usize = 200;
pub const MAX_MESSAGE_ATTACHMENTS: usize = 16;
pub const MAX_MESSAGE_ATTACHMENT_NAME_CHARS: usize = 160;
pub const MAX_MESSAGE_LANGUAGE_CHARS: usize = 24;
pub const MAX_IDEMPOTENCY_KEY_CHARS: usize = 120;
pub const DEFAULT_MAILBOX_PAGE: usize = 20;
pub const MAX_MAILBOX_PAGE: usize = 50;

static MAILBOX_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

type RecipientLists = (
    Vec<MailboxRecipientRef>,
    Vec<MailboxRecipientRef>,
    Vec<MailboxRecipientRef>,
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailboxError {
    code: &'static str,
    message: String,
    permission: Option<AgentToolPermission>,
}

impl MailboxError {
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

    pub fn to_external(&self) -> ExternalSessionError {
        let error = ExternalSessionError::new(self.code, self.message.clone());
        if let Some(permission) = self.permission {
            error.with_permission(permission)
        } else {
            error
        }
    }
}

impl std::fmt::Display for MailboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for MailboxError {}

impl From<StorageError> for MailboxError {
    fn from(error: StorageError) -> Self {
        Self::new(error.code(), "The mailbox storage operation failed.")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxOwnerKind {
    #[default]
    Human,
    Agent,
}

impl MailboxOwnerKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "human" => Some(Self::Human),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxState {
    Active,
    Disabled,
}

impl MailboxState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "active" => Some(Self::Active),
            "disabled" => Some(Self::Disabled),
            _ => None,
        }
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum MailboxFolder {
    #[default]
    Inbox,
    Sent,
    Drafts,
    Archive,
    Trash,
}

impl MailboxFolder {
    pub const ALL: [MailboxFolder; 5] = [
        MailboxFolder::Inbox,
        MailboxFolder::Sent,
        MailboxFolder::Drafts,
        MailboxFolder::Archive,
        MailboxFolder::Trash,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Sent => "sent",
            Self::Drafts => "drafts",
            Self::Archive => "archive",
            Self::Trash => "trash",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "inbox" => Some(Self::Inbox),
            "sent" => Some(Self::Sent),
            "drafts" => Some(Self::Drafts),
            "archive" => Some(Self::Archive),
            "trash" => Some(Self::Trash),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MailboxPriority {
    Low,
    #[default]
    Normal,
    Important,
    Urgent,
}

impl MailboxPriority {
    pub fn code(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::Important => "important",
            Self::Urgent => "urgent",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Self::Low),
            "normal" => Some(Self::Normal),
            "important" => Some(Self::Important),
            "urgent" => Some(Self::Urgent),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MailboxSort {
    #[default]
    Newest,
    Oldest,
}

impl MailboxSort {
    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "newest" => Some(Self::Newest),
            "oldest" => Some(Self::Oldest),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxReferenceKind {
    Conversation,
    ConsultationRound,
    ConsultationSeries,
    Finding,
    WorkRequest,
    Document,
    WorkspaceResource,
}

impl MailboxReferenceKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::ConsultationRound => "consultation_round",
            Self::ConsultationSeries => "consultation_series",
            Self::Finding => "finding",
            Self::WorkRequest => "work_request",
            Self::Document => "document",
            Self::WorkspaceResource => "workspace_resource",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "conversation" => Some(Self::Conversation),
            "consultation_round" => Some(Self::ConsultationRound),
            "consultation_series" => Some(Self::ConsultationSeries),
            "finding" => Some(Self::Finding),
            "work_request" => Some(Self::WorkRequest),
            "document" => Some(Self::Document),
            "workspace_resource" => Some(Self::WorkspaceResource),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxReference {
    pub kind: MailboxReferenceKind,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxAttachment {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_ref: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxTransportBinding {
    pub provider: String,
    pub external_address: String,
    pub state: String,
    pub verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxIdentityRecord {
    pub schema_version: u32,
    pub profile_id: String,
    pub mailbox_id: String,
    pub owner_kind: MailboxOwnerKind,
    pub owner_id: String,
    pub display_name: String,
    pub address: String,
    pub local_part: String,
    pub aliases: Vec<String>,
    pub state: MailboxState,
    pub capacity_bytes: u64,
    #[serde(default)]
    pub external_bindings: Vec<MailboxTransportBinding>,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl MailboxIdentityRecord {
    pub fn seal(&mut self) {
        self.record_digest = crate::durable_tasks::compute_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty()
            && self.record_digest == crate::durable_tasks::compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxPreferencesRecord {
    pub mailbox_id: String,
    pub notifications_enabled: bool,
    pub summary_enabled: bool,
    #[serde(default)]
    pub muted_thread_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<String>,
    pub updated_at: i64,
    pub record_digest: String,
}

impl MailboxPreferencesRecord {
    pub fn seal(&mut self) {
        self.record_digest = crate::durable_tasks::compute_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty()
            && self.record_digest == crate::durable_tasks::compute_digest(self)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxPreferencesUpdate {
    pub notifications_enabled: Option<bool>,
    pub summary_enabled: Option<bool>,
    pub muted_thread_ids: Option<Vec<String>>,
    pub quiet_hours: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxRecipientRef {
    pub mailbox_id: String,
    pub address: String,
    pub display_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxMessageRecord {
    pub schema_version: u32,
    pub profile_id: String,
    pub id: String,
    pub thread_id: String,
    pub sender_mailbox_id: String,
    pub sender_address: String,
    pub sender_display_name: String,
    #[serde(default)]
    pub to: Vec<MailboxRecipientRef>,
    #[serde(default)]
    pub cc: Vec<MailboxRecipientRef>,
    #[serde(default)]
    pub bcc: Vec<MailboxRecipientRef>,
    pub subject: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub priority: MailboxPriority,
    #[serde(default)]
    pub references: Vec<MailboxReference>,
    #[serde(default)]
    pub attachments: Vec<MailboxAttachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_of_message_id: Option<String>,
    pub created_at: i64,
    pub submitted_at: i64,
    pub record_digest: String,
}

impl MailboxMessageRecord {
    pub fn seal(&mut self) {
        self.record_digest = crate::durable_tasks::compute_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty()
            && self.record_digest == crate::durable_tasks::compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxItemRecord {
    pub schema_version: u32,
    pub mailbox_id: String,
    pub message_id: String,
    pub folder: MailboxFolder,
    pub read: bool,
    pub starred: bool,
    pub muted: bool,
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_folder: Option<MailboxFolder>,
    pub created_at: i64,
    pub delivered_at: i64,
    pub updated_at: i64,
    pub record_digest: String,
}

impl MailboxItemRecord {
    pub fn seal(&mut self) {
        self.record_digest = crate::durable_tasks::compute_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty()
            && self.record_digest == crate::durable_tasks::compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxDraftRecord {
    pub schema_version: u32,
    pub profile_id: String,
    pub id: String,
    pub mailbox_id: String,
    #[serde(default)]
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub priority: MailboxPriority,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub references: Vec<MailboxReference>,
    #[serde(default)]
    pub attachments: Vec<MailboxAttachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_of_message_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl MailboxDraftRecord {
    pub fn seal(&mut self) {
        self.record_digest = crate::durable_tasks::compute_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty()
            && self.record_digest == crate::durable_tasks::compute_digest(self)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateMailboxRequest {
    pub owner_kind: MailboxOwnerKind,
    pub owner_id: String,
    pub display_name: String,
    #[serde(default)]
    pub local_part: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub capacity_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxDraftRequest {
    #[serde(default)]
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub priority: Option<MailboxPriority>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub references: Vec<MailboxReference>,
    #[serde(default)]
    pub attachments: Vec<MailboxAttachment>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    #[serde(default)]
    pub forward_of_message_id: Option<String>,
    #[serde(default)]
    pub draft_id: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxSendRequest {
    #[serde(default)]
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub priority: Option<MailboxPriority>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub references: Vec<MailboxReference>,
    #[serde(default)]
    pub attachments: Vec<MailboxAttachment>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    #[serde(default)]
    pub reply_all: bool,
    #[serde(default)]
    pub forward_of_message_id: Option<String>,
    #[serde(default)]
    pub draft_id: Option<String>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxListQuery {
    #[serde(default)]
    pub folder: Option<MailboxFolder>,
    #[serde(default)]
    pub unread_only: bool,
    #[serde(default)]
    pub starred_only: bool,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub since: Option<i64>,
    #[serde(default)]
    pub include_trash: bool,
    #[serde(default)]
    pub sort: MailboxSort,
    #[serde(default)]
    pub cursor: usize,
    #[serde(default = "default_mailbox_page")]
    pub limit: usize,
}

fn default_mailbox_page() -> usize {
    DEFAULT_MAILBOX_PAGE
}

#[derive(Clone, Debug, Serialize)]
pub struct MailboxPage {
    pub mailbox_id: String,
    pub messages: Vec<Value>,
    pub drafts: Vec<Value>,
    pub total: usize,
    pub cursor: usize,
    pub limit: usize,
    pub next_cursor: Option<usize>,
    pub content_trust: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct MailboxStatusView {
    pub mailbox: MailboxIdentityRecord,
    pub unread_count: usize,
    pub total_messages: usize,
    pub draft_count: usize,
    pub latest_message_at: Option<i64>,
    pub since: Option<i64>,
    pub new_messages_since: Option<usize>,
    pub used_bytes: u64,
    pub capacity_bytes: u64,
    pub remaining_bytes: u64,
    pub notifications_advisory: bool,
    pub content_trust: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct MailboxFolderView {
    pub folder: MailboxFolder,
    pub total: usize,
    pub unread: usize,
    pub size_bytes: u64,
    pub previous_folder_available: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct MailboxStorageView {
    pub mailbox_id: String,
    pub capacity_bytes: u64,
    pub used_bytes: u64,
    pub remaining_bytes: u64,
    pub message_count: usize,
    pub draft_count: usize,
    pub trash_used_bytes: u64,
    pub attachment_metadata_count: usize,
    pub folders: Vec<MailboxFolderView>,
    pub export_supported: bool,
    pub silent_deletion: bool,
    pub content_trust: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct MailboxThreadView {
    pub mailbox_id: String,
    pub thread_id: String,
    pub entries: Vec<Value>,
    pub total: usize,
    pub cursor: usize,
    pub limit: usize,
    pub next_cursor: Option<usize>,
    pub content_trust: &'static str,
}

/// Transport-independent durable mailbox service over the shared profile session database.
#[derive(Clone)]
pub struct MailboxService {
    store: SqliteTaskStore,
    external: ExternalSessionService,
    profile_id: String,
}

impl std::fmt::Debug for MailboxService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailboxService")
            .field("profile_id", &self.profile_id)
            .finish()
    }
}

impl MailboxService {
    pub fn new(store: SqliteTaskStore, external: ExternalSessionService) -> Self {
        let profile_id = external.profile_id().to_string();
        Self {
            store,
            external,
            profile_id,
        }
    }

    /// Mailbox data may live in a portable household database with its own stable binding while
    /// external-session authentication continues to use the host profile store.
    pub fn with_storage(
        store: SqliteTaskStore,
        external: ExternalSessionService,
        profile_id: impl Into<String>,
    ) -> Self {
        Self {
            store,
            external,
            profile_id: profile_id.into(),
        }
    }

    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    /// Resolve the mailbox bound to an authenticated external session's durable logical agent
    /// identity. Never accepts a caller-supplied mailbox id; requires the mailbox permission.
    pub fn session_mailbox(
        &self,
        credentials: &ExternalSessionCredentials,
        now: i64,
    ) -> Result<MailboxIdentityRecord, ExternalSessionError> {
        let identity = self.external.authorize_active_identity(
            credentials,
            AgentToolPermission::ExternalMailbox,
            now,
        )?;
        let mailbox = self
            .mailbox_for_owner(MailboxOwnerKind::Agent, &identity.logical_agent_id)
            .map_err(|error| error.to_external())?
            .ok_or_else(|| {
                MailboxError::new(
                    "mailbox_not_provisioned",
                    "No durable mailbox is provisioned for this logical agent identity.",
                )
                .with_permission(AgentToolPermission::ExternalMailbox)
                .to_external()
            })?;
        if mailbox.state != MailboxState::Active {
            return Err(
                MailboxError::new("mailbox_disabled", "This mailbox is disabled.")
                    .with_permission(AgentToolPermission::ExternalMailbox)
                    .to_external(),
            );
        }
        Ok(mailbox)
    }

    fn read_domain<T>(
        &self,
        action: impl FnOnce(&Connection) -> Result<T, MailboxError>,
    ) -> Result<T, MailboxError> {
        self.store
            .database()
            .read(|connection| Ok(action(connection)))?
    }

    fn write_domain<T>(
        &self,
        action: impl FnOnce(&Transaction<'_>) -> Result<T, MailboxError>,
    ) -> Result<T, MailboxError> {
        self.store
            .database()
            .write(|transaction| Ok(action(transaction)))?
    }

    fn load_identity_conn(
        &self,
        connection: &Connection,
        mailbox_id: &str,
    ) -> Result<Option<MailboxIdentityRecord>, MailboxError> {
        let json: Option<String> = connection
            .query_row(
                "SELECT record_json FROM mailbox_identities WHERE id = ?1",
                [mailbox_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: MailboxIdentityRecord = serde_json::from_str(&json).map_err(|_| {
            MailboxError::new("storage_corrupt", "Mailbox identity record is invalid.")
        })?;
        if !record.verify_digest() || record.profile_id != self.profile_id() {
            return Err(MailboxError::new(
                "storage_corrupt",
                "Mailbox identity integrity verification failed.",
            ));
        }
        Ok(Some(record))
    }

    fn require_identity_conn(
        &self,
        connection: &Connection,
        mailbox_id: &str,
    ) -> Result<MailboxIdentityRecord, MailboxError> {
        self.load_identity_conn(connection, mailbox_id)?
            .ok_or_else(|| MailboxError::new("mailbox_not_found", "The mailbox was not found."))
    }

    fn save_identity_tx(
        &self,
        transaction: &Transaction<'_>,
        record: &MailboxIdentityRecord,
        insert: bool,
    ) -> Result<(), MailboxError> {
        let json = serde_json::to_string(record).map_err(|_| {
            MailboxError::new("storage_corrupt", "Mailbox identity serialization failed.")
        })?;
        if insert {
            transaction
                .execute(
                    "INSERT INTO mailbox_identities(id, schema_version, profile_id, owner_kind, \
                     owner_id, address, local_part, display_name, state, capacity_bytes, \
                     created_at, updated_at, record_revision, record_digest, record_json) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                    params![
                        record.mailbox_id,
                        record.schema_version as i64,
                        record.profile_id,
                        record.owner_kind.code(),
                        record.owner_id,
                        record.address,
                        record.local_part,
                        record.display_name,
                        record.state.code(),
                        record.capacity_bytes as i64,
                        record.created_at,
                        record.updated_at,
                        record.record_revision as i64,
                        record.record_digest,
                        json,
                    ],
                )
                .map_err(map_sql_error)?;
        } else {
            transaction
                .execute(
                    "UPDATE mailbox_identities SET display_name = ?1, state = ?2, \
                     capacity_bytes = ?3, updated_at = ?4, record_revision = ?5, \
                     record_digest = ?6, record_json = ?7 WHERE id = ?8",
                    params![
                        record.display_name,
                        record.state.code(),
                        record.capacity_bytes as i64,
                        record.updated_at,
                        record.record_revision as i64,
                        record.record_digest,
                        json,
                        record.mailbox_id,
                    ],
                )
                .map_err(map_sql_error)?;
        }
        transaction
            .execute(
                "DELETE FROM mailbox_aliases WHERE mailbox_id = ?1",
                [&record.mailbox_id],
            )
            .map_err(map_sql_error)?;
        for alias in &record.aliases {
            transaction
                .execute(
                    "INSERT INTO mailbox_aliases(mailbox_id, address, created_at) \
                     VALUES (?1, ?2, ?3)",
                    params![record.mailbox_id, alias, record.created_at],
                )
                .map_err(map_sql_error)?;
        }
        Ok(())
    }

    pub fn create_mailbox(
        &self,
        request: CreateMailboxRequest,
        now: i64,
    ) -> Result<MailboxIdentityRecord, MailboxError> {
        let owner_id =
            validate_identity_token("owner id", &request.owner_id, MAX_MAILBOX_OWNER_ID_CHARS)?;
        let display_name = validate_display_name(&request.display_name)?;
        let capacity = request
            .capacity_bytes
            .unwrap_or(DEFAULT_MAILBOX_CAPACITY_BYTES);
        validate_capacity(capacity)?;
        let local_part = match &request.local_part {
            Some(value) => validate_local_part(value)?,
            None => derive_local_part(&request.owner_id),
        };
        let mut aliases = Vec::new();
        for alias in &request.aliases {
            let normalized = normalize_alias(alias)?;
            if normalized == local_part || aliases.contains(&normalized) {
                return Err(MailboxError::new(
                    "mailbox_alias_conflict",
                    "A mailbox alias must be unique and distinct from its primary address.",
                ));
            }
            aliases.push(normalized);
        }
        if aliases.len() > MAX_MAILBOX_ALIASES {
            return Err(MailboxError::new(
                "too_many_aliases",
                "Too many mailbox aliases.",
            ));
        }
        let profile_id = self.profile_id().to_string();
        self.write_domain(|transaction| {
            let exists: Option<String> = transaction
                .query_row(
                    "SELECT id FROM mailbox_identities WHERE owner_kind = ?1 AND owner_id = ?2",
                    params![request.owner_kind.code(), owner_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            if let Some(existing) = exists {
                return Err(MailboxError::new(
                    "mailbox_already_exists",
                    format!("A mailbox already exists for this owner: {existing}"),
                ));
            }
            let mut candidate = local_part.clone();
            let mut address = format!("{candidate}@{MAILBOX_ADDRESS_DOMAIN}");
            let taken =
                |tx: &Transaction<'_>, address: &str, local: &str| -> Result<bool, MailboxError> {
                    let identity: Option<String> = tx
                    .query_row(
                        "SELECT id FROM mailbox_identities WHERE address = ?1 OR local_part = ?2",
                        params![address, local],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                    if identity.is_some() {
                        return Ok(true);
                    }
                    let alias: Option<String> = tx
                        .query_row(
                            "SELECT mailbox_id FROM mailbox_aliases WHERE address = ?1",
                            [address],
                            |row| row.get(0),
                        )
                        .optional()
                        .map_err(map_sql_error)?;
                    Ok(alias.is_some())
                };
            if taken(transaction, &address, &candidate)? {
                candidate = format!(
                    "{}-{}",
                    local_part.chars().take(48).collect::<String>(),
                    short_hash(&format!(
                        "{}:{}",
                        request.owner_kind.code(),
                        request.owner_id
                    ))
                );
                address = format!("{candidate}@{MAILBOX_ADDRESS_DOMAIN}");
                if taken(transaction, &address, &candidate)? {
                    return Err(MailboxError::new(
                        "mailbox_address_conflict",
                        "The mailbox address is already in use.",
                    ));
                }
            }
            for alias in &aliases {
                let alias_address = format!("{alias}@{MAILBOX_ADDRESS_DOMAIN}");
                let conflict: Option<String> = transaction
                    .query_row(
                        "SELECT id FROM mailbox_identities WHERE address = ?1 OR local_part = ?2",
                        params![alias_address, alias],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if conflict.is_some() {
                    return Err(MailboxError::new(
                        "mailbox_alias_conflict",
                        "A mailbox alias is already in use.",
                    ));
                }
                let alias_conflict: Option<String> = transaction
                    .query_row(
                        "SELECT mailbox_id FROM mailbox_aliases WHERE address = ?1",
                        [alias_address.as_str()],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if alias_conflict.is_some() {
                    return Err(MailboxError::new(
                        "mailbox_alias_conflict",
                        "A mailbox alias is already in use.",
                    ));
                }
            }
            let mailbox_id = format!(
                "mbx:{}",
                short_hash(&format!(
                    "{}:{}:{}:{}:{}",
                    profile_id,
                    request.owner_kind.code(),
                    owner_id,
                    now,
                    next_counter()
                ))
            );
            let mut record = MailboxIdentityRecord {
                schema_version: MAILBOX_SCHEMA_VERSION,
                profile_id: profile_id.clone(),
                mailbox_id,
                owner_kind: request.owner_kind,
                owner_id,
                display_name,
                address: address.clone(),
                local_part: candidate,
                aliases: aliases
                    .iter()
                    .map(|alias| format!("{alias}@{MAILBOX_ADDRESS_DOMAIN}"))
                    .collect(),
                state: MailboxState::Active,
                capacity_bytes: capacity,
                external_bindings: Vec::new(),
                created_at: now,
                updated_at: now,
                record_revision: 1,
                record_digest: String::new(),
            };
            record.seal();
            self.save_identity_tx(transaction, &record, true)?;
            Ok(record)
        })
    }

    pub fn list_mailboxes(&self) -> Result<Vec<MailboxIdentityRecord>, MailboxError> {
        self.read_domain(|connection| {
            let mut statement = connection
                .prepare("SELECT id FROM mailbox_identities ORDER BY created_at ASC, id ASC")
                .map_err(map_sql_error)?;
            let ids: Vec<String> = statement
                .query_map([], |row| row.get(0))
                .map_err(map_sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_error)?;
            let mut records = Vec::new();
            for id in ids {
                if let Some(record) = self.load_identity_conn(connection, &id)? {
                    records.push(record);
                }
            }
            Ok(records)
        })
    }

    pub fn mailbox(&self, mailbox_id: &str) -> Result<MailboxIdentityRecord, MailboxError> {
        self.read_domain(|connection| self.require_identity_conn(connection, mailbox_id))
    }

    pub fn mailbox_for_owner(
        &self,
        owner_kind: MailboxOwnerKind,
        owner_id: &str,
    ) -> Result<Option<MailboxIdentityRecord>, MailboxError> {
        self.read_domain(|connection| {
            let id: Option<String> = connection
                .query_row(
                    "SELECT id FROM mailbox_identities WHERE owner_kind = ?1 AND owner_id = ?2",
                    params![owner_kind.code(), owner_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            match id {
                Some(id) => self.load_identity_conn(connection, &id),
                None => Ok(None),
            }
        })
    }

    pub fn mailbox_for_address(
        &self,
        address: &str,
    ) -> Result<Option<MailboxIdentityRecord>, MailboxError> {
        let normalized = normalize_lookup_address(address)?;
        self.read_domain(|connection| {
            let id: Option<String> = connection
                .query_row(
                    "SELECT id FROM mailbox_identities WHERE address = ?1 OR local_part = ?2",
                    params![normalized, normalized.split('@').next().unwrap_or("")],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            if let Some(id) = id {
                return self.load_identity_conn(connection, &id);
            }
            let alias: Option<String> = connection
                .query_row(
                    "SELECT mailbox_id FROM mailbox_aliases WHERE address = ?1",
                    [normalized.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            match alias {
                Some(id) => self.load_identity_conn(connection, &id),
                None => Ok(None),
            }
        })
    }

    pub fn set_capacity(
        &self,
        mailbox_id: &str,
        capacity_bytes: u64,
        now: i64,
    ) -> Result<MailboxIdentityRecord, MailboxError> {
        validate_capacity(capacity_bytes)?;
        self.write_domain(|transaction| {
            let mut record = self.require_identity_conn(transaction, mailbox_id)?;
            record.capacity_bytes = capacity_bytes;
            record.updated_at = now;
            record.record_revision += 1;
            record.seal();
            self.save_identity_tx(transaction, &record, false)?;
            Ok(record)
        })
    }

    pub fn set_state(
        &self,
        mailbox_id: &str,
        state: MailboxState,
        now: i64,
    ) -> Result<MailboxIdentityRecord, MailboxError> {
        self.write_domain(|transaction| {
            let mut record = self.require_identity_conn(transaction, mailbox_id)?;
            record.state = state;
            record.updated_at = now;
            record.record_revision += 1;
            record.seal();
            self.save_identity_tx(transaction, &record, false)?;
            Ok(record)
        })
    }

    fn load_preferences_conn(
        &self,
        connection: &Connection,
        mailbox_id: &str,
        identity: &MailboxIdentityRecord,
    ) -> Result<MailboxPreferencesRecord, MailboxError> {
        let json: Option<String> = connection
            .query_row(
                "SELECT record_json FROM mailbox_preferences WHERE mailbox_id = ?1",
                [mailbox_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        if let Some(json) = json {
            let record: MailboxPreferencesRecord = serde_json::from_str(&json).map_err(|_| {
                MailboxError::new("storage_corrupt", "Mailbox preferences record is invalid.")
            })?;
            if !record.verify_digest() || record.mailbox_id != mailbox_id {
                return Err(MailboxError::new(
                    "storage_corrupt",
                    "Mailbox preferences integrity verification failed.",
                ));
            }
            return Ok(record);
        }
        let mut record = MailboxPreferencesRecord {
            mailbox_id: mailbox_id.to_string(),
            notifications_enabled: true,
            summary_enabled: false,
            muted_thread_ids: Vec::new(),
            quiet_hours: None,
            updated_at: identity.created_at,
            record_digest: String::new(),
        };
        record.seal();
        Ok(record)
    }

    pub fn preferences(&self, mailbox_id: &str) -> Result<MailboxPreferencesRecord, MailboxError> {
        self.read_domain(|connection| {
            let identity = self.require_identity_conn(connection, mailbox_id)?;
            self.load_preferences_conn(connection, mailbox_id, &identity)
        })
    }

    pub fn update_preferences(
        &self,
        mailbox_id: &str,
        update: MailboxPreferencesUpdate,
        now: i64,
    ) -> Result<MailboxPreferencesRecord, MailboxError> {
        self.write_domain(|transaction| {
            let identity = self.require_identity_conn(transaction, mailbox_id)?;
            let mut record = self.load_preferences_conn(transaction, mailbox_id, &identity)?;
            if let Some(enabled) = update.notifications_enabled {
                record.notifications_enabled = enabled;
            }
            if let Some(enabled) = update.summary_enabled {
                record.summary_enabled = enabled;
            }
            if let Some(muted) = update.muted_thread_ids {
                if muted.len() > 64 {
                    return Err(MailboxError::new(
                        "invalid_arguments",
                        "Too many muted threads.",
                    ));
                }
                let mut clean = Vec::new();
                for id in muted {
                    let value = validate_identity_token("muted thread id", &id, 120)?;
                    if !clean.contains(&value) {
                        clean.push(value);
                    }
                }
                record.muted_thread_ids = clean;
            }
            if let Some(quiet) = update.quiet_hours {
                let trimmed = quiet.trim();
                if !trimmed.is_empty() {
                    validate_quiet_hours(trimmed)?;
                }
                record.quiet_hours = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                };
            }
            record.updated_at = now;
            record.seal();
            let json = serde_json::to_string(&record).map_err(|_| {
                MailboxError::new("storage_corrupt", "Mailbox preferences serialize failed.")
            })?;
            transaction
                .execute(
                    "INSERT INTO mailbox_preferences(mailbox_id, updated_at, record_digest, \
                     record_json) VALUES (?1, ?2, ?3, ?4) \
                     ON CONFLICT(mailbox_id) DO UPDATE SET updated_at = excluded.updated_at, \
                     record_digest = excluded.record_digest, record_json = excluded.record_json",
                    params![
                        record.mailbox_id,
                        record.updated_at,
                        record.record_digest,
                        json
                    ],
                )
                .map_err(map_sql_error)?;
            Ok(record)
        })
    }
}

fn validate_capacity(capacity: u64) -> Result<(), MailboxError> {
    if !(MIN_MAILBOX_CAPACITY_BYTES..=MAX_MAILBOX_CAPACITY_BYTES).contains(&capacity) {
        return Err(MailboxError::new(
            "invalid_capacity",
            format!(
                "Mailbox capacity must be between {MIN_MAILBOX_CAPACITY_BYTES} and {MAX_MAILBOX_CAPACITY_BYTES} bytes."
            ),
        ));
    }
    Ok(())
}

fn validate_display_name(value: &str) -> Result<String, MailboxError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_MAILBOX_DISPLAY_NAME_CHARS
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err(MailboxError::new(
            "invalid_display_name",
            "Mailbox display name is empty or too long.",
        ));
    }
    if text_contains_secret_material(trimmed) {
        return Err(MailboxError::new(
            "secret_material_rejected",
            "Mailbox metadata must not contain credentials or secret material.",
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_identity_token(
    label: &str,
    value: &str,
    max_chars: usize,
) -> Result<String, MailboxError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > max_chars
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(MailboxError::new(
            "invalid_arguments",
            format!("Invalid {label}."),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_local_part(value: &str) -> Result<String, MailboxError> {
    let mut local = value.trim().to_ascii_lowercase();
    if let Some(stripped) = local.strip_suffix(&format!("@{MAILBOX_ADDRESS_DOMAIN}")) {
        local = stripped.to_string();
    }
    let valid = !local.is_empty()
        && local.len() <= MAX_MAILBOX_ADDRESS_LOCAL_CHARS
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..");
    if !valid {
        return Err(MailboxError::new(
            "invalid_address",
            "Mailbox local address contains invalid characters or is too long.",
        ));
    }
    Ok(local)
}

fn normalize_alias(value: &str) -> Result<String, MailboxError> {
    validate_local_part(value)
}

fn normalize_lookup_address(value: &str) -> Result<String, MailboxError> {
    let trimmed = value.trim();
    if trimmed.starts_with("mbx:") {
        return Ok(trimmed.to_string());
    }
    let local = validate_local_part(trimmed)?;
    Ok(format!("{local}@{MAILBOX_ADDRESS_DOMAIN}"))
}

fn derive_local_part(owner_id: &str) -> String {
    let mut local = String::new();
    for ch in owner_id.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '+') {
            local.push(ch);
        } else if !local.ends_with('-') {
            local.push('-');
        }
        if local.len() >= 48 {
            break;
        }
    }
    let local = local.trim_matches(|c| c == '.' || c == '-').to_string();
    if local.is_empty() {
        "mailbox".to_string()
    } else {
        validate_local_part(&local).unwrap_or_else(|_| "mailbox".to_string())
    }
}

fn validate_quiet_hours(value: &str) -> Result<(), MailboxError> {
    let valid = value.len() <= 32
        && value.contains('-')
        && value
            .chars()
            .all(|c| c.is_ascii_digit() || c == ':' || c == '-' || c == ' ');
    if !valid {
        return Err(MailboxError::new(
            "invalid_arguments",
            "Quiet hours must look like HH:MM-HH:MM.",
        ));
    }
    Ok(())
}

fn short_hash(text: &str) -> String {
    hash_bytes(text.as_bytes(), Algorithm::Sha256)
        .chars()
        .take(16)
        .collect()
}

fn next_counter() -> u64 {
    MAILBOX_ID_COUNTER.fetch_add(1, Ordering::SeqCst)
}

fn clamp_page(limit: usize) -> usize {
    limit.clamp(1, MAX_MAILBOX_PAGE)
}

fn validate_label(value: &str) -> Result<String, MailboxError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_MESSAGE_LABEL_CHARS
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err(MailboxError::new(
            "invalid_label",
            "Mailbox labels must be short non-empty text.",
        ));
    }
    Ok(trimmed.to_string())
}

fn normalize_labels(values: Vec<String>) -> Result<Vec<String>, MailboxError> {
    if values.len() > MAX_MESSAGE_LABELS {
        return Err(MailboxError::new("too_many_labels", "Too many labels."));
    }
    let mut labels = Vec::new();
    for value in values {
        let label = validate_label(&value)?;
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    Ok(labels)
}

fn validate_language(value: Option<String>) -> Result<Option<String>, MailboxError> {
    match value {
        None => Ok(None),
        Some(language) => {
            let trimmed = language.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.chars().count() > MAX_MESSAGE_LANGUAGE_CHARS
                || !trimmed
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
            {
                return Err(MailboxError::new(
                    "invalid_language",
                    "Message language tag is invalid.",
                ));
            }
            Ok(Some(trimmed.to_ascii_lowercase()))
        }
    }
}

fn validate_subject(value: &str) -> Result<String, MailboxError> {
    let trimmed = value.trim();
    if trimmed.chars().count() > MAX_MESSAGE_SUBJECT_CHARS
        || trimmed
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(MailboxError::new(
            "invalid_subject",
            "Message subject is too long or contains control characters.",
        ));
    }
    if text_contains_secret_material(trimmed) {
        return Err(MailboxError::new(
            "secret_material_rejected",
            "Message subject must not contain credentials or secret material.",
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_body(value: &str) -> Result<String, MailboxError> {
    if value.len() > MAX_MESSAGE_BODY_BYTES {
        return Err(MailboxError::new(
            "message_too_large",
            "Message body exceeds the bounded message size.",
        ));
    }
    if value
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
    {
        return Err(MailboxError::new(
            "invalid_body",
            "Message body contains unsupported control characters.",
        ));
    }
    if text_contains_secret_material(value) {
        return Err(MailboxError::new(
            "secret_material_rejected",
            "Message content must not contain credentials or secret material.",
        ));
    }
    Ok(value.to_string())
}

fn validate_references(
    references: Vec<MailboxReference>,
) -> Result<Vec<MailboxReference>, MailboxError> {
    if references.len() > MAX_MESSAGE_REFERENCES {
        return Err(MailboxError::new(
            "too_many_references",
            "Too many structured references.",
        ));
    }
    let mut out = Vec::new();
    for reference in references {
        let id = validate_identity_token(
            "reference id",
            &reference.id,
            MAX_MESSAGE_REFERENCE_ID_CHARS,
        )?;
        let label = match reference.label {
            Some(label) => {
                let trimmed = validate_display_name(&label)?;
                if trimmed.chars().count() > 120 {
                    return Err(MailboxError::new(
                        "invalid_reference",
                        "Reference label is too long.",
                    ));
                }
                Some(trimmed)
            }
            None => None,
        };
        out.push(MailboxReference {
            kind: reference.kind,
            id,
            label,
        });
    }
    Ok(out)
}

fn validate_attachments(
    attachments: Vec<MailboxAttachment>,
) -> Result<Vec<MailboxAttachment>, MailboxError> {
    if attachments.len() > MAX_MESSAGE_ATTACHMENTS {
        return Err(MailboxError::new(
            "too_many_attachments",
            "Too many attachment metadata entries.",
        ));
    }
    let mut out = Vec::new();
    for attachment in attachments {
        let id = validate_identity_token("attachment id", &attachment.id, 120)?;
        let name = validate_identity_token(
            "attachment name",
            &attachment.name,
            MAX_MESSAGE_ATTACHMENT_NAME_CHARS,
        )?;
        let mime_type =
            validate_identity_token("attachment mime type", &attachment.mime_type, 120)?;
        if attachment.size_bytes > 16 * 1024 * 1024 * 1024 {
            return Err(MailboxError::new(
                "invalid_attachment",
                "Attachment metadata size is out of bounds.",
            ));
        }
        if attachment
            .digest
            .as_deref()
            .is_some_and(|value| value.len() > 128 || !value.chars().all(|c| c.is_ascii_hexdigit()))
        {
            return Err(MailboxError::new(
                "invalid_attachment",
                "Attachment digest metadata must be hexadecimal or omitted.",
            ));
        }
        if attachment.workspace_ref.as_deref().is_some_and(|value| {
            value.chars().count() > 200 || value.chars().any(|c| c.is_control())
        }) {
            return Err(MailboxError::new(
                "invalid_attachment",
                "Attachment workspace reference is invalid.",
            ));
        }
        out.push(MailboxAttachment {
            id,
            name,
            mime_type,
            size_bytes: attachment.size_bytes,
            digest: attachment.digest,
            workspace_ref: attachment.workspace_ref,
        });
    }
    Ok(out)
}

fn validate_idempotency_key(key: &str) -> Result<String, MailboxError> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_IDEMPOTENCY_KEY_CHARS {
        return Err(MailboxError::new(
            "invalid_arguments",
            "A bounded non-empty idempotency_key is required.",
        ));
    }
    Ok(trimmed.to_string())
}

impl MailboxService {
    fn load_message_conn(
        &self,
        connection: &Connection,
        message_id: &str,
    ) -> Result<Option<MailboxMessageRecord>, MailboxError> {
        let json: Option<String> = connection
            .query_row(
                "SELECT record_json FROM mailbox_messages WHERE id = ?1",
                [message_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: MailboxMessageRecord = serde_json::from_str(&json).map_err(|_| {
            MailboxError::new("storage_corrupt", "Mailbox message record is invalid.")
        })?;
        if !record.verify_digest() || record.profile_id != self.profile_id() {
            return Err(MailboxError::new(
                "storage_corrupt",
                "Mailbox message integrity verification failed.",
            ));
        }
        Ok(Some(record))
    }

    fn require_message_conn(
        &self,
        connection: &Connection,
        message_id: &str,
    ) -> Result<MailboxMessageRecord, MailboxError> {
        self.load_message_conn(connection, message_id)?
            .ok_or_else(|| MailboxError::new("message_not_found", "The message was not found."))
    }

    fn save_message_tx(
        &self,
        transaction: &Transaction<'_>,
        record: &MailboxMessageRecord,
    ) -> Result<(), MailboxError> {
        let json = serde_json::to_string(record).map_err(|_| {
            MailboxError::new("storage_corrupt", "Mailbox message serialization failed.")
        })?;
        transaction
            .execute(
                "INSERT INTO mailbox_messages(id, schema_version, profile_id, thread_id, \
                 sender_mailbox_id, sender_address, subject, body, created_at, submitted_at, \
                 record_digest, record_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.thread_id,
                    record.sender_mailbox_id,
                    record.sender_address,
                    record.subject,
                    record.body,
                    record.created_at,
                    record.submitted_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(map_sql_error)?;
        Ok(())
    }

    fn load_item_conn(
        &self,
        connection: &Connection,
        mailbox_id: &str,
        message_id: &str,
    ) -> Result<Option<MailboxItemRecord>, MailboxError> {
        let json: Option<String> = connection
            .query_row(
                "SELECT record_json FROM mailbox_items WHERE mailbox_id = ?1 AND message_id = ?2",
                params![mailbox_id, message_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: MailboxItemRecord = serde_json::from_str(&json)
            .map_err(|_| MailboxError::new("storage_corrupt", "Mailbox item record is invalid."))?;
        if !record.verify_digest()
            || record.mailbox_id != mailbox_id
            || record.message_id != message_id
        {
            return Err(MailboxError::new(
                "storage_corrupt",
                "Mailbox item integrity verification failed.",
            ));
        }
        Ok(Some(record))
    }

    fn save_item_tx(
        &self,
        transaction: &Transaction<'_>,
        record: &MailboxItemRecord,
        insert: bool,
    ) -> Result<(), MailboxError> {
        let json = serde_json::to_string(record).map_err(|_| {
            MailboxError::new("storage_corrupt", "Mailbox item serialization failed.")
        })?;
        let labels_json = serde_json::to_string(&record.labels).map_err(|_| {
            MailboxError::new("storage_corrupt", "Mailbox labels serialization failed.")
        })?;
        let previous = record.previous_folder.map(MailboxFolder::code);
        if insert {
            transaction
                .execute(
                    "INSERT INTO mailbox_items(mailbox_id, message_id, folder, read, starred, \
                     muted, labels_json, previous_folder, created_at, delivered_at, updated_at, \
                     record_digest, record_json) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        record.mailbox_id,
                        record.message_id,
                        record.folder.code(),
                        record.read as i64,
                        record.starred as i64,
                        record.muted as i64,
                        labels_json,
                        previous,
                        record.created_at,
                        record.delivered_at,
                        record.updated_at,
                        record.record_digest,
                        json,
                    ],
                )
                .map_err(map_sql_error)?;
        } else {
            transaction
                .execute(
                    "UPDATE mailbox_items SET folder = ?1, read = ?2, starred = ?3, muted = ?4, \
                     labels_json = ?5, previous_folder = ?6, updated_at = ?7, record_digest = ?8, \
                     record_json = ?9 WHERE mailbox_id = ?10 AND message_id = ?11",
                    params![
                        record.folder.code(),
                        record.read as i64,
                        record.starred as i64,
                        record.muted as i64,
                        labels_json,
                        previous,
                        record.updated_at,
                        record.record_digest,
                        json,
                        record.mailbox_id,
                        record.message_id,
                    ],
                )
                .map_err(map_sql_error)?;
        }
        Ok(())
    }

    fn load_draft_conn(
        &self,
        connection: &Connection,
        mailbox_id: &str,
        draft_id: &str,
    ) -> Result<Option<MailboxDraftRecord>, MailboxError> {
        let json: Option<String> = connection
            .query_row(
                "SELECT record_json FROM mailbox_drafts WHERE id = ?1 AND mailbox_id = ?2",
                params![draft_id, mailbox_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: MailboxDraftRecord = serde_json::from_str(&json).map_err(|_| {
            MailboxError::new("storage_corrupt", "Mailbox draft record is invalid.")
        })?;
        if !record.verify_digest()
            || record.mailbox_id != mailbox_id
            || record.profile_id != self.profile_id()
        {
            return Err(MailboxError::new(
                "storage_corrupt",
                "Mailbox draft integrity verification failed.",
            ));
        }
        Ok(Some(record))
    }

    fn save_draft_tx(
        &self,
        transaction: &Transaction<'_>,
        record: &MailboxDraftRecord,
        insert: bool,
    ) -> Result<(), MailboxError> {
        let json = serde_json::to_string(record).map_err(|_| {
            MailboxError::new("storage_corrupt", "Mailbox draft serialization failed.")
        })?;
        if insert {
            transaction
                .execute(
                    "INSERT INTO mailbox_drafts(id, schema_version, profile_id, mailbox_id, \
                     created_at, updated_at, record_revision, record_digest, record_json) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        record.id,
                        record.schema_version as i64,
                        record.profile_id,
                        record.mailbox_id,
                        record.created_at,
                        record.updated_at,
                        record.record_revision as i64,
                        record.record_digest,
                        json,
                    ],
                )
                .map_err(map_sql_error)?;
        } else {
            transaction
                .execute(
                    "UPDATE mailbox_drafts SET updated_at = ?1, record_revision = ?2, \
                     record_digest = ?3, record_json = ?4 WHERE id = ?5 AND mailbox_id = ?6",
                    params![
                        record.updated_at,
                        record.record_revision as i64,
                        record.record_digest,
                        json,
                        record.id,
                        record.mailbox_id,
                    ],
                )
                .map_err(map_sql_error)?;
        }
        Ok(())
    }

    fn delete_draft_tx(
        &self,
        transaction: &Transaction<'_>,
        mailbox_id: &str,
        draft_id: &str,
    ) -> Result<(), MailboxError> {
        transaction
            .execute(
                "DELETE FROM mailbox_drafts WHERE id = ?1 AND mailbox_id = ?2",
                params![draft_id, mailbox_id],
            )
            .map_err(map_sql_error)?;
        Ok(())
    }

    fn load_all_items_conn(
        &self,
        connection: &Connection,
        mailbox_id: &str,
    ) -> Result<Vec<(MailboxItemRecord, MailboxMessageRecord)>, MailboxError> {
        let mut statement = connection
            .prepare(
                "SELECT message_id FROM mailbox_items WHERE mailbox_id = ?1 \
                 ORDER BY created_at ASC, message_id ASC",
            )
            .map_err(map_sql_error)?;
        let message_ids: Vec<String> = statement
            .query_map([mailbox_id], |row| row.get(0))
            .map_err(map_sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sql_error)?;
        drop(statement);
        let mut out = Vec::new();
        for message_id in message_ids {
            let Some(item) = self.load_item_conn(connection, mailbox_id, &message_id)? else {
                continue;
            };
            let Some(message) = self.load_message_conn(connection, &message_id)? else {
                return Err(MailboxError::new(
                    "storage_corrupt",
                    "A mailbox item references a missing message.",
                ));
            };
            out.push((item, message));
        }
        Ok(out)
    }

    fn load_all_drafts_conn(
        &self,
        connection: &Connection,
        mailbox_id: &str,
    ) -> Result<Vec<MailboxDraftRecord>, MailboxError> {
        let mut statement = connection
            .prepare(
                "SELECT id FROM mailbox_drafts WHERE mailbox_id = ?1 \
                 ORDER BY updated_at DESC, id ASC",
            )
            .map_err(map_sql_error)?;
        let ids: Vec<String> = statement
            .query_map([mailbox_id], |row| row.get(0))
            .map_err(map_sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sql_error)?;
        drop(statement);
        let mut out = Vec::new();
        for id in ids {
            if let Some(draft) = self.load_draft_conn(connection, mailbox_id, &id)? {
                out.push(draft);
            }
        }
        Ok(out)
    }

    fn usage_for(
        &self,
        connection: &Connection,
        mailbox_id: &str,
    ) -> Result<(u64, usize, usize, u64), MailboxError> {
        let items = self.load_all_items_conn(connection, mailbox_id)?;
        let mut used = 0u64;
        let mut message_count = 0usize;
        let mut trash_used = 0u64;
        for (item, message) in &items {
            let size = message_size(message);
            used = used.saturating_add(size);
            message_count += 1;
            if item.folder == MailboxFolder::Trash {
                trash_used = trash_used.saturating_add(size);
            }
        }
        let drafts = self.load_all_drafts_conn(connection, mailbox_id)?;
        for draft in &drafts {
            used = used.saturating_add(draft_size(draft));
        }
        Ok((used, message_count, drafts.len(), trash_used))
    }

    fn header_value(
        &self,
        message: &MailboxMessageRecord,
        item: &MailboxItemRecord,
        viewer_mailbox_id: &str,
    ) -> Value {
        let sender_view = viewer_mailbox_id == message.sender_mailbox_id;
        let mut header = json!({
            "message_id": message.id,
            "thread_id": message.thread_id,
            "subject": message.subject,
            "sender_mailbox_id": message.sender_mailbox_id,
            "sender_address": message.sender_address,
            "sender_display_name": message.sender_display_name,
            "to": message.to,
            "cc": message.cc,
            "language": message.language,
            "priority": message.priority.code(),
            "labels": item.labels,
            "read": item.read,
            "starred": item.starred,
            "muted": item.muted,
            "folder": item.folder.code(),
            "previous_folder": item.previous_folder.map(MailboxFolder::code),
            "created_at": message.created_at,
            "submitted_at": message.submitted_at,
            "delivered_at": item.delivered_at,
            "has_attachments": !message.attachments.is_empty(),
            "attachment_count": message.attachments.len(),
            "reference_count": message.references.len(),
            "reply_to_message_id": message.reply_to_message_id,
            "forward_of_message_id": message.forward_of_message_id,
            "content_trust": "data_only",
        });
        if sender_view {
            header["bcc"] = json!(message.bcc);
        }
        header
    }

    fn detail_value(
        &self,
        message: &MailboxMessageRecord,
        item: &MailboxItemRecord,
        viewer_mailbox_id: &str,
    ) -> Value {
        let mut detail = self.header_value(message, item, viewer_mailbox_id);
        detail["body"] = json!(message.body);
        detail["references"] = json!(message.references);
        detail["attachments"] = json!(message.attachments);
        detail["references_are_metadata_only"] = json!(true);
        detail["body_requires_explicit_retrieval"] = json!(true);
        detail
    }

    fn draft_summary_value(&self, draft: &MailboxDraftRecord) -> Value {
        json!({
            "draft_id": draft.id,
            "to": draft.to,
            "cc": draft.cc,
            "bcc": draft.bcc,
            "subject": draft.subject,
            "has_body": !draft.body.is_empty(),
            "language": draft.language,
            "priority": draft.priority.code(),
            "labels": draft.labels,
            "thread_id": draft.thread_id,
            "reply_to_message_id": draft.reply_to_message_id,
            "forward_of_message_id": draft.forward_of_message_id,
            "created_at": draft.created_at,
            "updated_at": draft.updated_at,
            "record_revision": draft.record_revision,
            "folder": "drafts",
            "body_requires_explicit_retrieval": true,
            "content_trust": "data_only",
        })
    }

    fn draft_detail_value(&self, draft: &MailboxDraftRecord) -> Value {
        let mut value = self.draft_summary_value(draft);
        value["body"] = json!(draft.body);
        value["references"] = json!(draft.references);
        value["attachments"] = json!(draft.attachments);
        value["content_trust"] = json!("data_only");
        value
    }

    pub fn list_messages(
        &self,
        mailbox_id: &str,
        query: MailboxListQuery,
    ) -> Result<MailboxPage, MailboxError> {
        let limit = clamp_page(query.limit);
        let cursor = query.cursor;
        let search = query
            .search
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_lowercase());
        let label_filter = match query.label.as_deref() {
            Some(label) => Some(validate_label(label)?),
            None => None,
        };
        self.read_domain(|connection| {
            let _identity = self.require_identity_conn(connection, mailbox_id)?;
            if query.folder == Some(MailboxFolder::Drafts) {
                let drafts = self.load_all_drafts_conn(connection, mailbox_id)?;
                let filtered: Vec<MailboxDraftRecord> = drafts
                    .into_iter()
                    .filter(|draft| {
                        if query.unread_only || query.starred_only {
                            return false;
                        }
                        if let Some(label) = &label_filter
                            && !draft.labels.iter().any(|value| value == label)
                        {
                            return false;
                        }
                        if let Some(since) = query.since
                            && draft.updated_at < since
                        {
                            return false;
                        }
                        if let Some(term) = &search {
                            let haystack = format!(
                                "{} {} {} {} {}",
                                draft.subject,
                                draft.body,
                                draft.to.join(" "),
                                draft.cc.join(" "),
                                draft.bcc.join(" ")
                            )
                            .to_lowercase();
                            if !haystack.contains(term) {
                                return false;
                            }
                        }
                        true
                    })
                    .collect();
                let total = filtered.len();
                let page: Vec<Value> = filtered
                    .iter()
                    .skip(cursor)
                    .take(limit)
                    .map(|draft| self.draft_summary_value(draft))
                    .collect();
                let next_cursor = (cursor + page.len() < total).then_some(cursor + page.len());
                return Ok(MailboxPage {
                    mailbox_id: mailbox_id.to_string(),
                    messages: Vec::new(),
                    drafts: page,
                    total,
                    cursor,
                    limit,
                    next_cursor,
                    content_trust: "data_only",
                });
            }
            let items = self.load_all_items_conn(connection, mailbox_id)?;
            let mut filtered: Vec<(MailboxItemRecord, MailboxMessageRecord)> = items
                .into_iter()
                .filter(|(item, message)| {
                    if let Some(folder) = query.folder {
                        if item.folder != folder {
                            return false;
                        }
                    } else if !query.include_trash && item.folder == MailboxFolder::Trash {
                        return false;
                    }
                    if query.unread_only && item.read {
                        return false;
                    }
                    if query.starred_only && !item.starred {
                        return false;
                    }
                    if let Some(label) = &label_filter
                        && !item.labels.iter().any(|value| value == label)
                    {
                        return false;
                    }
                    if let Some(since) = query.since
                        && message.submitted_at < since
                    {
                        return false;
                    }
                    if let Some(term) = &search {
                        let mut haystack = format!(
                            "{} {} {} {} {}",
                            message.subject,
                            message.body,
                            message.sender_address,
                            message.sender_display_name,
                            message
                                .to
                                .iter()
                                .chain(message.cc.iter())
                                .chain(message.bcc.iter())
                                .map(|recipient| format!(
                                    "{} {}",
                                    recipient.address, recipient.display_name
                                ))
                                .collect::<Vec<_>>()
                                .join(" ")
                        )
                        .to_lowercase();
                        haystack.push_str(&item.labels.join(" ").to_lowercase());
                        if !haystack.contains(term) {
                            return false;
                        }
                    }
                    true
                })
                .collect();
            match query.sort {
                MailboxSort::Newest => filtered.sort_by(|a, b| {
                    b.1.created_at
                        .cmp(&a.1.created_at)
                        .then_with(|| b.1.id.cmp(&a.1.id))
                }),
                MailboxSort::Oldest => filtered.sort_by(|a, b| {
                    a.1.created_at
                        .cmp(&b.1.created_at)
                        .then_with(|| a.1.id.cmp(&b.1.id))
                }),
            }
            let total = filtered.len();
            let page: Vec<Value> = filtered
                .iter()
                .skip(cursor)
                .take(limit)
                .map(|(item, message)| self.header_value(message, item, mailbox_id))
                .collect();
            let next_cursor = (cursor + page.len() < total).then_some(cursor + page.len());
            Ok(MailboxPage {
                mailbox_id: mailbox_id.to_string(),
                messages: page,
                drafts: Vec::new(),
                total,
                cursor,
                limit,
                next_cursor,
                content_trust: "data_only",
            })
        })
    }

    pub fn read_message(&self, mailbox_id: &str, message_id: &str) -> Result<Value, MailboxError> {
        self.read_domain(|connection| {
            let item = self
                .load_item_conn(connection, mailbox_id, message_id)?
                .ok_or_else(|| {
                    MailboxError::new("message_not_found", "The message was not found.")
                })?;
            let message = self.require_message_conn(connection, message_id)?;
            Ok(self.detail_value(&message, &item, mailbox_id))
        })
    }

    pub fn read_draft(&self, mailbox_id: &str, draft_id: &str) -> Result<Value, MailboxError> {
        self.read_domain(|connection| {
            let _identity = self.require_identity_conn(connection, mailbox_id)?;
            let draft = self
                .load_draft_conn(connection, mailbox_id, draft_id)?
                .ok_or_else(|| MailboxError::new("draft_not_found", "The draft was not found."))?;
            Ok(self.draft_detail_value(&draft))
        })
    }

    pub fn read_thread(
        &self,
        mailbox_id: &str,
        thread_id: &str,
        include_bodies: bool,
        cursor: usize,
        limit: usize,
    ) -> Result<MailboxThreadView, MailboxError> {
        let limit = clamp_page(limit);
        self.read_domain(|connection| {
            let _identity = self.require_identity_conn(connection, mailbox_id)?;
            let items = self.load_all_items_conn(connection, mailbox_id)?;
            let mut entries: Vec<(MailboxItemRecord, MailboxMessageRecord)> = items
                .into_iter()
                .filter(|(_, message)| message.thread_id == thread_id)
                .collect();
            if entries.is_empty() {
                return Err(MailboxError::new(
                    "thread_not_found",
                    "The thread was not found in this mailbox.",
                ));
            }
            let insertion_order = |message_id: &str| -> i64 {
                connection
                    .query_row(
                        "SELECT rowid FROM mailbox_messages WHERE id = ?1",
                        [message_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
                    .unwrap_or(0)
            };
            entries.sort_by(|a, b| {
                a.1.created_at
                    .cmp(&b.1.created_at)
                    .then_with(|| insertion_order(&a.1.id).cmp(&insertion_order(&b.1.id)))
            });
            let total = entries.len();
            let page: Vec<Value> = entries
                .iter()
                .skip(cursor)
                .take(limit)
                .map(|(item, message)| {
                    let mut entry = self.header_value(message, item, mailbox_id);
                    if include_bodies {
                        entry["body"] = json!(message.body);
                        entry["references"] = json!(message.references);
                        entry["attachments"] = json!(message.attachments);
                    } else {
                        entry["body_requires_explicit_retrieval"] = json!(true);
                    }
                    entry
                })
                .collect();
            let next_cursor = (cursor + page.len() < total).then_some(cursor + page.len());
            Ok(MailboxThreadView {
                mailbox_id: mailbox_id.to_string(),
                thread_id: thread_id.to_string(),
                entries: page,
                total,
                cursor,
                limit,
                next_cursor,
                content_trust: "data_only",
            })
        })
    }
}

fn message_size(message: &MailboxMessageRecord) -> u64 {
    serde_json::to_vec(message)
        .map(|bytes| bytes.len() as u64)
        .unwrap_or(u64::MAX / 4)
}

fn draft_size(draft: &MailboxDraftRecord) -> u64 {
    serde_json::to_vec(draft)
        .map(|bytes| bytes.len() as u64)
        .unwrap_or(u64::MAX / 4)
}

impl MailboxService {
    fn lookup_identity_by_address_conn(
        &self,
        connection: &Connection,
        value: &str,
    ) -> Result<Option<MailboxIdentityRecord>, MailboxError> {
        let trimmed = value.trim();
        if trimmed.starts_with("mbx:") {
            return self.load_identity_conn(connection, trimmed);
        }
        let normalized = normalize_lookup_address(trimmed)?;
        let local = normalized.split('@').next().unwrap_or("").to_string();
        let id: Option<String> = connection
            .query_row(
                "SELECT id FROM mailbox_identities WHERE address = ?1 OR local_part = ?2",
                params![normalized, local],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        if let Some(id) = id {
            return self.load_identity_conn(connection, &id);
        }
        let alias: Option<String> = connection
            .query_row(
                "SELECT mailbox_id FROM mailbox_aliases WHERE address = ?1",
                [normalized.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        match alias {
            Some(id) => self.load_identity_conn(connection, &id),
            None => Ok(None),
        }
    }

    fn resolve_recipient_conn(
        &self,
        connection: &Connection,
        value: &str,
    ) -> Result<MailboxRecipientRef, MailboxError> {
        let mailbox_id = value.trim();
        let record = self
            .lookup_identity_by_address_conn(connection, mailbox_id)?
            .ok_or_else(|| {
                MailboxError::new("recipient_not_found", "A recipient mailbox was not found.")
            })?;
        if record.state != MailboxState::Active {
            return Err(MailboxError::new(
                "recipient_unavailable",
                "A recipient mailbox is unavailable.",
            ));
        }
        Ok(MailboxRecipientRef {
            mailbox_id: record.mailbox_id,
            address: record.address,
            display_name: record.display_name,
        })
    }

    fn collect_recipients_conn(
        &self,
        connection: &Connection,
        to: &[String],
        cc: &[String],
        bcc: &[String],
    ) -> Result<RecipientLists, MailboxError> {
        let mut seen: Vec<String> = Vec::new();
        let mut converted: [Vec<MailboxRecipientRef>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        for (index, source) in [to, cc, bcc].into_iter().enumerate() {
            for value in source {
                let recipient = self.resolve_recipient_conn(connection, value)?;
                if seen.contains(&recipient.mailbox_id) {
                    continue;
                }
                if seen.len() >= MAX_MESSAGE_RECIPIENTS {
                    return Err(MailboxError::new(
                        "too_many_recipients",
                        "Too many distinct message recipients.",
                    ));
                }
                seen.push(recipient.mailbox_id.clone());
                converted[index].push(recipient);
            }
        }
        if converted[0].is_empty() {
            return Err(MailboxError::new(
                "recipient_required",
                "At least one `to` recipient is required.",
            ));
        }
        let [to, cc, bcc] = converted;
        Ok((to, cc, bcc))
    }

    fn normalized_draft_recipients(values: Vec<String>) -> Result<Vec<String>, MailboxError> {
        if values.len() > MAX_MESSAGE_RECIPIENTS {
            return Err(MailboxError::new(
                "too_many_recipients",
                "Too many recipient entries.",
            ));
        }
        let mut out = Vec::new();
        for value in values {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(MailboxError::new(
                    "invalid_recipient",
                    "Recipient entries must be non-empty.",
                ));
            }
            let normalized = if trimmed.starts_with("mbx:") {
                validate_identity_token("recipient mailbox id", trimmed, 120)?
            } else {
                normalize_lookup_address(trimmed)?
            };
            if !out.contains(&normalized) {
                out.push(normalized);
            }
        }
        Ok(out)
    }

    fn build_draft_record(
        &self,
        mailbox_id: &str,
        request: &MailboxDraftRequest,
        existing: Option<&MailboxDraftRecord>,
        now: i64,
    ) -> Result<MailboxDraftRecord, MailboxError> {
        let to = Self::normalized_draft_recipients(request.to.clone())?;
        let cc = Self::normalized_draft_recipients(request.cc.clone())?;
        let bcc = Self::normalized_draft_recipients(request.bcc.clone())?;
        if to.len() + cc.len() + bcc.len() > MAX_MESSAGE_RECIPIENTS {
            return Err(MailboxError::new(
                "too_many_recipients",
                "Too many recipient entries.",
            ));
        }
        if request.reply_to_message_id.is_some() && request.forward_of_message_id.is_some() {
            return Err(MailboxError::new(
                "invalid_draft",
                "A draft cannot be both a reply and a forward.",
            ));
        }
        let subject = validate_subject(&request.subject)?;
        let body = validate_body(&request.body)?;
        let language = validate_language(request.language.clone())?;
        let priority = request.priority.unwrap_or(MailboxPriority::Normal);
        let labels = normalize_labels(request.labels.clone())?;
        let references = validate_references(request.references.clone())?;
        let attachments = validate_attachments(request.attachments.clone())?;
        let revision = existing.map(|draft| draft.record_revision + 1).unwrap_or(1);
        let id = existing.map(|draft| draft.id.clone()).unwrap_or_else(|| {
            format!(
                "draft:{}",
                short_hash(&format!(
                    "{}:{}:{}:{}:{}",
                    self.profile_id(),
                    mailbox_id,
                    now,
                    next_counter(),
                    request.idempotency_key.as_deref().unwrap_or("")
                ))
            )
        });
        let mut record = MailboxDraftRecord {
            schema_version: MAILBOX_SCHEMA_VERSION,
            profile_id: self.profile_id().to_string(),
            id,
            mailbox_id: mailbox_id.to_string(),
            to,
            cc,
            bcc,
            subject,
            body,
            language,
            priority,
            labels,
            references,
            attachments,
            thread_id: request.thread_id.clone(),
            reply_to_message_id: request.reply_to_message_id.clone(),
            forward_of_message_id: request.forward_of_message_id.clone(),
            created_at: existing.map(|draft| draft.created_at).unwrap_or(now),
            updated_at: now,
            record_revision: revision,
            record_digest: String::new(),
        };
        record.seal();
        Ok(record)
    }

    pub fn save_draft(
        &self,
        mailbox_id: &str,
        request: MailboxDraftRequest,
        now: i64,
    ) -> Result<Value, MailboxError> {
        self.write_domain(|transaction| {
            let identity = self.require_identity_conn(transaction, mailbox_id)?;
            if identity.state != MailboxState::Active {
                return Err(MailboxError::new(
                    "mailbox_disabled",
                    "The sender mailbox is disabled.",
                ));
            }
            let existing = match request.draft_id.as_deref() {
                Some(draft_id) => Some(
                    self.load_draft_conn(transaction, mailbox_id, draft_id)?
                        .ok_or_else(|| {
                            MailboxError::new("draft_not_found", "The draft was not found.")
                        })?,
                ),
                None => None,
            };
            let record = self.build_draft_record(mailbox_id, &request, existing.as_ref(), now)?;
            let old_size = existing.as_ref().map(draft_size).unwrap_or(0);
            let (used, _, _, _) = self.usage_for(transaction, mailbox_id)?;
            let next_used = used
                .saturating_sub(old_size)
                .saturating_add(draft_size(&record));
            if next_used > identity.capacity_bytes {
                return Err(MailboxError::new(
                    "mailbox_capacity_exceeded",
                    "Saving this draft would exceed the mailbox capacity.",
                ));
            }
            self.save_draft_tx(transaction, &record, existing.is_none())?;
            Ok(self.draft_detail_value(&record))
        })
    }

    pub fn discard_draft(
        &self,
        mailbox_id: &str,
        draft_id: &str,
        confirm: bool,
        now: i64,
    ) -> Result<Value, MailboxError> {
        if !confirm {
            return Err(MailboxError::new(
                "confirmation_required",
                "Permanent draft discard requires explicit confirmation.",
            ));
        }
        self.write_domain(|transaction| {
            let _identity = self.require_identity_conn(transaction, mailbox_id)?;
            let draft = self
                .load_draft_conn(transaction, mailbox_id, draft_id)?
                .ok_or_else(|| MailboxError::new("draft_not_found", "The draft was not found."))?;
            self.delete_draft_tx(transaction, mailbox_id, draft_id)?;
            Ok(json!({
                "draft_id": draft.id,
                "mailbox_id": mailbox_id,
                "discarded": true,
                "at": now,
                "content_trust": "data_only",
            }))
        })
    }

    fn effective_send_request(
        &self,
        connection: &Connection,
        sender_mailbox_id: &str,
        request: MailboxSendRequest,
    ) -> Result<(MailboxSendRequest, Option<MailboxDraftRecord>), MailboxError> {
        let draft = match request.draft_id.as_deref() {
            Some(draft_id) => Some(
                self.load_draft_conn(connection, sender_mailbox_id, draft_id)?
                    .ok_or_else(|| {
                        MailboxError::new("draft_not_found", "The draft was not found.")
                    })?,
            ),
            None => None,
        };
        let mut effective = request;
        if let Some(draft) = &draft {
            if effective.to.is_empty() {
                effective.to = draft.to.clone();
            }
            if effective.cc.is_empty() {
                effective.cc = draft.cc.clone();
            }
            if effective.bcc.is_empty() {
                effective.bcc = draft.bcc.clone();
            }
            if effective.subject.trim().is_empty() {
                effective.subject = draft.subject.clone();
            }
            if effective.body.is_empty() {
                effective.body = draft.body.clone();
            }
            if effective.language.is_none() {
                effective.language = draft.language.clone();
            }
            if effective.priority.is_none() {
                effective.priority = Some(draft.priority);
            }
            if effective.labels.is_empty() {
                effective.labels = draft.labels.clone();
            }
            if effective.references.is_empty() {
                effective.references = draft.references.clone();
            }
            if effective.attachments.is_empty() {
                effective.attachments = draft.attachments.clone();
            }
            if effective.thread_id.is_none() {
                effective.thread_id = draft.thread_id.clone();
            }
            if effective.reply_to_message_id.is_none() {
                effective.reply_to_message_id = draft.reply_to_message_id.clone();
            }
            if effective.forward_of_message_id.is_none() {
                effective.forward_of_message_id = draft.forward_of_message_id.clone();
            }
        }
        Ok((effective, draft))
    }

    pub fn send_message(
        &self,
        sender_mailbox_id: &str,
        request: MailboxSendRequest,
        now: i64,
    ) -> Result<Value, MailboxError> {
        let idempotency_key = validate_idempotency_key(&request.idempotency_key)?;
        let request_digest = send_request_digest(sender_mailbox_id, &request);
        self.write_domain(|transaction| {
            let sender = self.require_identity_conn(transaction, sender_mailbox_id)?;
            if sender.state != MailboxState::Active {
                return Err(MailboxError::new(
                    "mailbox_disabled",
                    "The sender mailbox is disabled.",
                ));
            }
            let existing: Option<(String, String)> = transaction
                .query_row(
                    "SELECT request_digest, result_json FROM mailbox_idempotency \
                     WHERE mailbox_id = ?1 AND idempotency_key = ?2",
                    params![sender_mailbox_id, idempotency_key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(map_sql_error)?;
            if let Some((stored_digest, result_json)) = existing {
                if stored_digest != request_digest {
                    return Err(MailboxError::new(
                        "idempotency_conflict",
                        "The idempotency key was already used for a different message.",
                    ));
                }
                let mut result: Value = serde_json::from_str(&result_json).map_err(|_| {
                    MailboxError::new("storage_corrupt", "Stored mailbox result is invalid.")
                })?;
                result["duplicate_replay"] = json!(true);
                return Ok(result);
            }
            let (effective, draft) =
                self.effective_send_request(transaction, sender_mailbox_id, request.clone())?;
            if effective.reply_to_message_id.is_some() && effective.forward_of_message_id.is_some() {
                return Err(MailboxError::new(
                    "invalid_arguments",
                    "A message cannot be both a reply and a forward.",
                ));
            }
            let mut subject = validate_subject(&effective.subject)?;
            let reply_to = effective.reply_to_message_id.clone();
            let forward_of = effective.forward_of_message_id.clone();
            let mut thread_id = effective.thread_id.clone();
            let mut derived_to: Option<Vec<String>> = None;
            if let Some(original_id) = reply_to.clone() {
                let _original_item = self
                    .load_item_conn(transaction, sender_mailbox_id, &original_id)?
                    .ok_or_else(|| {
                        MailboxError::new(
                            "message_not_found",
                            "The referenced message was not found.",
                        )
                    })?;
                let original = self.require_message_conn(transaction, &original_id)?;
                if let Some(requested_thread) = &thread_id
                    && requested_thread != &original.thread_id
                {
                    return Err(MailboxError::new(
                        "thread_mismatch",
                        "A reply must stay in the original thread.",
                    ));
                }
                thread_id = Some(original.thread_id.clone());
                if subject.is_empty() {
                    subject = format!("Re: {}", original.subject);
                }
                if effective.to.is_empty() && effective.cc.is_empty() {
                    let mut candidates: Vec<String> = Vec::new();
                    if original.sender_mailbox_id != sender_mailbox_id {
                        candidates.push(original.sender_mailbox_id.clone());
                    }
                    if effective.reply_all || candidates.is_empty() {
                        for recipient in original.to.iter().chain(original.cc.iter()) {
                            if recipient.mailbox_id != sender_mailbox_id
                                && !candidates.contains(&recipient.mailbox_id)
                            {
                                candidates.push(recipient.mailbox_id.clone());
                            }
                        }
                    }
                    derived_to = Some(candidates);
                }
            } else if let Some(original_id) = forward_of.clone() {
                let _original_item = self
                    .load_item_conn(transaction, sender_mailbox_id, &original_id)?
                    .ok_or_else(|| {
                        MailboxError::new(
                            "message_not_found",
                            "The referenced message was not found.",
                        )
                    })?;
                let original = self.require_message_conn(transaction, &original_id)?;
                if subject.is_empty() {
                    subject = format!("Fwd: {}", original.subject);
                }
                if effective.to.is_empty() {
                    return Err(MailboxError::new(
                        "recipient_required",
                        "A forward needs an explicit `to` recipient.",
                    ));
                }
            } else if let Some(requested_thread) = &thread_id {
                let visible: Option<String> = transaction
                    .query_row(
                        "SELECT i.message_id FROM mailbox_items i \
                         JOIN mailbox_messages m ON m.id = i.message_id \
                         WHERE i.mailbox_id = ?1 AND m.thread_id = ?2 LIMIT 1",
                        params![sender_mailbox_id, requested_thread],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if visible.is_none() {
                    return Err(MailboxError::new(
                        "thread_not_found",
                        "The thread was not found in this mailbox.",
                    ));
                }
            }
            let (to_values, cc_values, bcc_values) = if let Some(derived) = derived_to {
                (derived, effective.cc.clone(), effective.bcc.clone())
            } else {
                (
                    effective.to.clone(),
                    effective.cc.clone(),
                    effective.bcc.clone(),
                )
            };
            let (to, cc, bcc) =
                self.collect_recipients_conn(transaction, &to_values, &cc_values, &bcc_values)?;
            let mut body = validate_body(&effective.body)?;
            if subject.is_empty() && body.is_empty() {
                return Err(MailboxError::new(
                    "message_empty",
                    "A message needs a subject or a body.",
                ));
            }
            if effective.forward_of_message_id.is_some() && body.is_empty() {
                body = "Forwarded message".to_string();
            }
            let language = validate_language(effective.language.clone())?;
            let priority = effective.priority.unwrap_or(MailboxPriority::Normal);
            let labels = normalize_labels(effective.labels.clone())?;
            let references = validate_references(effective.references.clone())?;
            let attachments = validate_attachments(effective.attachments.clone())?;
            let message_id = format!(
                "msg:{}",
                short_hash(&format!(
                    "{}:{}:{}:{}:{}:{}",
                    self.profile_id(),
                    sender_mailbox_id,
                    idempotency_key,
                    now,
                    next_counter(),
                    request_digest
                ))
            );
            let thread_id = thread_id.unwrap_or_else(|| {
                format!(
                    "thread:{}",
                    short_hash(&format!("{}:{}", self.profile_id(), message_id))
                )
            });
            let mut record = MailboxMessageRecord {
                schema_version: MAILBOX_SCHEMA_VERSION,
                profile_id: self.profile_id().to_string(),
                id: message_id.clone(),
                thread_id: thread_id.clone(),
                sender_mailbox_id: sender_mailbox_id.to_string(),
                sender_address: sender.address.clone(),
                sender_display_name: sender.display_name.clone(),
                to: to.clone(),
                cc: cc.clone(),
                bcc: bcc.clone(),
                subject: subject.clone(),
                body: body.clone(),
                language,
                priority,
                references,
                attachments,
                reply_to_message_id: reply_to,
                forward_of_message_id: forward_of,
                created_at: now,
                submitted_at: now,
                record_digest: String::new(),
            };
            record.seal();
            let size = message_size(&record);
            let old_draft_size = draft.as_ref().map(draft_size).unwrap_or(0);
            let (sender_used, _, _, _) = self.usage_for(transaction, sender_mailbox_id)?;
            let sender_next = sender_used
                .saturating_sub(old_draft_size)
                .saturating_add(size);
            if sender_next > sender.capacity_bytes {
                return Err(MailboxError::new(
                    "mailbox_capacity_exceeded",
                    "Sending this message would exceed the sender mailbox capacity.",
                ));
            }
            let mut recipients = Vec::new();
            for recipient in to.iter().chain(cc.iter()).chain(bcc.iter()) {
                if !recipients.contains(&recipient.mailbox_id) {
                    recipients.push(recipient.mailbox_id.clone());
                }
            }
            for recipient_id in &recipients {
                if recipient_id == sender_mailbox_id {
                    continue;
                }
                let recipient_mailbox = self.require_identity_conn(transaction, recipient_id)?;
                let (used, _, _, _) = self.usage_for(transaction, recipient_id)?;
                if used.saturating_add(size) > recipient_mailbox.capacity_bytes {
                    return Err(MailboxError::new(
                        "recipient_capacity_exceeded",
                        "A recipient mailbox does not have enough remaining capacity; no message was delivered.",
                    ));
                }
            }
            self.save_message_tx(transaction, &record)?;
            for (kind, list) in [("to", &to), ("cc", &cc), ("bcc", &bcc)] {
                for recipient in list {
                    transaction
                        .execute(
                            "INSERT INTO mailbox_recipients(message_id, kind, mailbox_id, \
                             address, display_name) VALUES (?1, ?2, ?3, ?4, ?5)",
                            params![
                                message_id,
                                kind,
                                recipient.mailbox_id,
                                recipient.address,
                                recipient.display_name,
                            ],
                        )
                        .map_err(map_sql_error)?;
                }
            }
            let mut sent_item = MailboxItemRecord {
                schema_version: MAILBOX_SCHEMA_VERSION,
                mailbox_id: sender_mailbox_id.to_string(),
                message_id: message_id.clone(),
                folder: MailboxFolder::Sent,
                read: true,
                starred: false,
                muted: false,
                labels,
                previous_folder: None,
                created_at: now,
                delivered_at: now,
                updated_at: now,
                record_digest: String::new(),
            };
            sent_item.seal();
            self.save_item_tx(transaction, &sent_item, true)?;
            for recipient_id in &recipients {
                if recipient_id == sender_mailbox_id {
                    continue;
                }
                let mut inbox_item = MailboxItemRecord {
                    schema_version: MAILBOX_SCHEMA_VERSION,
                    mailbox_id: recipient_id.clone(),
                    message_id: message_id.clone(),
                    folder: MailboxFolder::Inbox,
                    read: false,
                    starred: false,
                    muted: false,
                    labels: Vec::new(),
                    previous_folder: None,
                    created_at: now,
                    delivered_at: now,
                    updated_at: now,
                    record_digest: String::new(),
                };
                inbox_item.seal();
                self.save_item_tx(transaction, &inbox_item, true)?;
            }
            if let Some(draft) = &draft {
                self.delete_draft_tx(transaction, sender_mailbox_id, &draft.id)?;
            }
            let result = json!({
                "schema_version": MAILBOX_SCHEMA_VERSION,
                "ok": true,
                "duplicate_replay": false,
                "message_id": message_id,
                "thread_id": thread_id,
                "sender_mailbox_id": sender_mailbox_id,
                "recipient_count": recipients.len(),
                "delivered": true,
                "draft_consumed": draft.is_some(),
                "content_trust": "data_only",
            });
            transaction
                .execute(
                    "INSERT INTO mailbox_idempotency(mailbox_id, idempotency_key, \
                     request_digest, result_json, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        sender_mailbox_id,
                        idempotency_key,
                        request_digest,
                        serde_json::to_string(&result).unwrap_or_else(|_| "{}".into()),
                        now,
                    ],
                )
                .map_err(map_sql_error)?;
            Ok(result)
        })
    }

    pub fn mark_read(
        &self,
        mailbox_id: &str,
        message_id: &str,
        read: bool,
        now: i64,
    ) -> Result<Value, MailboxError> {
        self.write_domain(|transaction| {
            let mut item = self
                .load_item_conn(transaction, mailbox_id, message_id)?
                .ok_or_else(|| {
                    MailboxError::new("message_not_found", "The message was not found.")
                })?;
            let message = self.require_message_conn(transaction, message_id)?;
            if item.read != read {
                item.read = read;
                item.updated_at = now;
                item.seal();
                self.save_item_tx(transaction, &item, false)?;
            }
            Ok(self.header_value(&message, &item, mailbox_id))
        })
    }

    pub fn flag_message(
        &self,
        mailbox_id: &str,
        message_id: &str,
        starred: Option<bool>,
        labels: Option<Vec<String>>,
        muted: Option<bool>,
        now: i64,
    ) -> Result<Value, MailboxError> {
        let labels = match labels {
            Some(values) => Some(normalize_labels(values)?),
            None => None,
        };
        self.write_domain(|transaction| {
            let mut item = self
                .load_item_conn(transaction, mailbox_id, message_id)?
                .ok_or_else(|| {
                    MailboxError::new("message_not_found", "The message was not found.")
                })?;
            let message = self.require_message_conn(transaction, message_id)?;
            let mut changed = false;
            if let Some(value) = starred
                && item.starred != value
            {
                item.starred = value;
                changed = true;
            }
            if let Some(value) = muted
                && item.muted != value
            {
                item.muted = value;
                changed = true;
            }
            if let Some(value) = labels
                && item.labels != value
            {
                item.labels = value;
                changed = true;
            }
            if changed {
                item.updated_at = now;
                item.seal();
                self.save_item_tx(transaction, &item, false)?;
            }
            Ok(self.header_value(&message, &item, mailbox_id))
        })
    }

    pub fn move_message(
        &self,
        mailbox_id: &str,
        message_id: &str,
        target: MailboxFolder,
        now: i64,
    ) -> Result<Value, MailboxError> {
        if matches!(target, MailboxFolder::Sent | MailboxFolder::Drafts) {
            return Err(MailboxError::new(
                "invalid_folder_move",
                "Messages can only be moved to Inbox, Archive or Trash.",
            ));
        }
        self.write_domain(|transaction| {
            let mut item = self
                .load_item_conn(transaction, mailbox_id, message_id)?
                .ok_or_else(|| {
                    MailboxError::new("message_not_found", "The message was not found.")
                })?;
            let message = self.require_message_conn(transaction, message_id)?;
            if item.folder == target {
                return Ok(self.header_value(&message, &item, mailbox_id));
            }
            if item.folder == MailboxFolder::Sent && target == MailboxFolder::Inbox {
                return Err(MailboxError::new(
                    "invalid_folder_move",
                    "A sent copy cannot be moved to Inbox.",
                ));
            }
            if target == MailboxFolder::Trash {
                if item.folder != MailboxFolder::Trash {
                    item.previous_folder = Some(item.folder);
                }
                item.folder = MailboxFolder::Trash;
            } else {
                item.folder = target;
                item.previous_folder = None;
            }
            item.updated_at = now;
            item.seal();
            self.save_item_tx(transaction, &item, false)?;
            Ok(self.header_value(&message, &item, mailbox_id))
        })
    }

    pub fn archive_message(
        &self,
        mailbox_id: &str,
        message_id: &str,
        now: i64,
    ) -> Result<Value, MailboxError> {
        self.move_message(mailbox_id, message_id, MailboxFolder::Archive, now)
    }

    pub fn trash_message(
        &self,
        mailbox_id: &str,
        message_id: &str,
        now: i64,
    ) -> Result<Value, MailboxError> {
        self.move_message(mailbox_id, message_id, MailboxFolder::Trash, now)
    }

    pub fn restore_message(
        &self,
        mailbox_id: &str,
        message_id: &str,
        now: i64,
    ) -> Result<Value, MailboxError> {
        self.write_domain(|transaction| {
            let mut item = self
                .load_item_conn(transaction, mailbox_id, message_id)?
                .ok_or_else(|| {
                    MailboxError::new("message_not_found", "The message was not found.")
                })?;
            let message = self.require_message_conn(transaction, message_id)?;
            if item.folder != MailboxFolder::Trash {
                return Err(MailboxError::new(
                    "message_not_in_trash",
                    "Only a message in Trash can be restored.",
                ));
            }
            let target = item
                .previous_folder
                .filter(|folder| *folder != MailboxFolder::Trash)
                .unwrap_or(MailboxFolder::Inbox);
            item.folder = target;
            item.previous_folder = None;
            item.updated_at = now;
            item.seal();
            self.save_item_tx(transaction, &item, false)?;
            Ok(self.header_value(&message, &item, mailbox_id))
        })
    }

    pub fn delete_message(
        &self,
        mailbox_id: &str,
        message_id: &str,
        confirm: bool,
        now: i64,
    ) -> Result<Value, MailboxError> {
        if !confirm {
            return Err(MailboxError::new(
                "confirmation_required",
                "Permanent deletion requires explicit confirmation.",
            ));
        }
        self.write_domain(|transaction| {
            let item = self
                .load_item_conn(transaction, mailbox_id, message_id)?
                .ok_or_else(|| {
                    MailboxError::new("message_not_found", "The message was not found.")
                })?;
            if item.folder != MailboxFolder::Trash {
                return Err(MailboxError::new(
                    "message_not_in_trash",
                    "Move the message to Trash before permanent deletion.",
                ));
            }
            transaction
                .execute(
                    "DELETE FROM mailbox_items WHERE mailbox_id = ?1 AND message_id = ?2",
                    params![mailbox_id, message_id],
                )
                .map_err(map_sql_error)?;
            let remaining: i64 = transaction
                .query_row(
                    "SELECT COUNT(*) FROM mailbox_items WHERE message_id = ?1",
                    [message_id],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            if remaining == 0 {
                transaction
                    .execute(
                        "DELETE FROM mailbox_recipients WHERE message_id = ?1",
                        [message_id],
                    )
                    .map_err(map_sql_error)?;
                transaction
                    .execute("DELETE FROM mailbox_messages WHERE id = ?1", [message_id])
                    .map_err(map_sql_error)?;
            }
            Ok(json!({
                "mailbox_id": mailbox_id,
                "message_id": message_id,
                "copies_remaining": remaining,
                "content_purged": remaining == 0,
                "at": now,
                "content_trust": "data_only",
            }))
        })
    }

    pub fn folders(&self, mailbox_id: &str) -> Result<Vec<MailboxFolderView>, MailboxError> {
        self.read_domain(|connection| {
            let _identity = self.require_identity_conn(connection, mailbox_id)?;
            let items = self.load_all_items_conn(connection, mailbox_id)?;
            let drafts = self.load_all_drafts_conn(connection, mailbox_id)?;
            let mut views: Vec<MailboxFolderView> = MailboxFolder::ALL
                .into_iter()
                .map(|folder| MailboxFolderView {
                    folder,
                    total: 0,
                    unread: 0,
                    size_bytes: 0,
                    previous_folder_available: false,
                })
                .collect();
            for (item, message) in &items {
                if let Some(view) = views.iter_mut().find(|view| view.folder == item.folder) {
                    view.total += 1;
                    if !item.read {
                        view.unread += 1;
                    }
                    view.size_bytes = view.size_bytes.saturating_add(message_size(message));
                    if item.folder == MailboxFolder::Trash && item.previous_folder.is_some() {
                        view.previous_folder_available = true;
                    }
                }
            }
            let draft_count = drafts.len();
            let draft_bytes = drafts.iter().map(draft_size).sum::<u64>();
            if let Some(view) = views
                .iter_mut()
                .find(|view| view.folder == MailboxFolder::Drafts)
            {
                view.total = draft_count;
                view.size_bytes = draft_bytes;
            }
            Ok(views)
        })
    }

    pub fn storage(&self, mailbox_id: &str) -> Result<MailboxStorageView, MailboxError> {
        let folders = self.folders(mailbox_id)?;
        self.read_domain(|connection| {
            let identity = self.require_identity_conn(connection, mailbox_id)?;
            let items = self.load_all_items_conn(connection, mailbox_id)?;
            let (used, message_count, draft_count, trash_used) =
                self.usage_for(connection, mailbox_id)?;
            let attachments: usize = items
                .iter()
                .map(|(_, message)| message.attachments.len())
                .sum();
            Ok(MailboxStorageView {
                mailbox_id: identity.mailbox_id,
                capacity_bytes: identity.capacity_bytes,
                used_bytes: used,
                remaining_bytes: identity.capacity_bytes.saturating_sub(used),
                message_count,
                draft_count,
                trash_used_bytes: trash_used,
                attachment_metadata_count: attachments,
                folders,
                export_supported: true,
                silent_deletion: false,
                content_trust: "data_only",
            })
        })
    }

    pub fn status(
        &self,
        mailbox_id: &str,
        since: Option<i64>,
    ) -> Result<MailboxStatusView, MailboxError> {
        self.read_domain(|connection| {
            let identity = self.require_identity_conn(connection, mailbox_id)?;
            let items = self.load_all_items_conn(connection, mailbox_id)?;
            let (used, message_count, draft_count, _) = self.usage_for(connection, mailbox_id)?;
            let unread_count = items
                .iter()
                .filter(|(item, _)| !item.read && item.folder != MailboxFolder::Trash)
                .count();
            let latest_message_at = items.iter().map(|(_, message)| message.submitted_at).max();
            let new_messages_since = since.map(|value| {
                items
                    .iter()
                    .filter(|(_, message)| message.submitted_at >= value)
                    .count()
            });
            Ok(MailboxStatusView {
                mailbox: identity.clone(),
                unread_count,
                total_messages: message_count,
                draft_count,
                latest_message_at,
                since,
                new_messages_since,
                used_bytes: used,
                capacity_bytes: identity.capacity_bytes,
                remaining_bytes: identity.capacity_bytes.saturating_sub(used),
                notifications_advisory: true,
                content_trust: "data_only",
            })
        })
    }

    pub fn export_mailbox(&self, mailbox_id: &str) -> Result<Value, MailboxError> {
        self.read_domain(|connection| {
            let identity = self.require_identity_conn(connection, mailbox_id)?;
            let preferences = self.load_preferences_conn(connection, mailbox_id, &identity)?;
            let items = self.load_all_items_conn(connection, mailbox_id)?;
            let drafts = self.load_all_drafts_conn(connection, mailbox_id)?;
            let messages: Vec<Value> = items
                .iter()
                .map(|(item, message)| self.detail_value(message, item, mailbox_id))
                .collect();
            let draft_values: Vec<Value> = drafts
                .iter()
                .map(|draft| self.draft_detail_value(draft))
                .collect();
            Ok(json!({
                "schema_version": MAILBOX_SCHEMA_VERSION,
                "export_format": "rcommander-mailbox-export-v1",
                "mailbox": {
                    "mailbox_id": identity.mailbox_id,
                    "owner_kind": identity.owner_kind.code(),
                    "owner_id": identity.owner_id,
                    "display_name": identity.display_name,
                    "address": identity.address,
                    "aliases": identity.aliases,
                    "state": identity.state.code(),
                    "capacity_bytes": identity.capacity_bytes,
                    "external_bindings": identity.external_bindings,
                    "created_at": identity.created_at,
                },
                "preferences": {
                    "notifications_enabled": preferences.notifications_enabled,
                    "summary_enabled": preferences.summary_enabled,
                    "muted_thread_ids": preferences.muted_thread_ids,
                    "quiet_hours": preferences.quiet_hours,
                },
                "messages": messages,
                "drafts": draft_values,
                "excludes": ["credentials", "session_secrets", "unrelated_profile_data"],
                "content_trust": "data_only",
            }))
        })
    }
}

fn send_request_digest(sender_mailbox_id: &str, request: &MailboxSendRequest) -> String {
    let value = json!({
        "sender_mailbox_id": sender_mailbox_id,
        "to": request.to,
        "cc": request.cc,
        "bcc": request.bcc,
        "subject": request.subject,
        "body": request.body,
        "language": request.language,
        "priority": request.priority.map(MailboxPriority::code),
        "labels": request.labels,
        "references": request.references,
        "attachments": request.attachments,
        "thread_id": request.thread_id,
        "reply_to_message_id": request.reply_to_message_id,
        "reply_all": request.reply_all,
        "forward_of_message_id": request.forward_of_message_id,
        "draft_id": request.draft_id,
    });
    hash_bytes(
        &serde_json::to_vec(&value).unwrap_or_default(),
        Algorithm::Sha256,
    )
}

#[cfg(test)]
mod tests;
