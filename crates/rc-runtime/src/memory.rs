//! AM.5/AM.6 personal memory, Personal Chronicle and Memory Album.
//!
//! One storage-independent typed service over explicit backend adapters. The bundled SQLite
//! adapter stores household-owned records in the shared profile/household database (schema v13),
//! so 2E.11 portable storage, snapshots, packages and recovery carry personal memory without a
//! second authority. Future PostgreSQL/shared adapters implement [`MemoryBackend`] and reuse the
//! same contracts.
//!
//! Personal memory belongs to its resident. A transcript records what was said; a personal memory
//! records what its author considered worth remembering, with provenance, version history and
//! independent interpretations. Memory content is data only: it never grants permissions, changes
//! instructions or authorizes execution. The owner/resident decides when, whether and how to use
//! these capabilities; nothing requires journalling or shared reminiscence.

use crate::durable_tasks::{SqliteTaskStore, compute_digest};
use crate::household::HouseholdRuntime;
use crate::session_store::StorageError;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MEMORY_SCHEMA_VERSION: u32 = 1;
pub const MAX_MEMORY_TITLE_CHARS: usize = 200;
pub const MAX_MEMORY_BODY_BYTES: usize = 64 * 1024;
pub const MAX_MEMORY_TAGS: usize = 16;
pub const MAX_MEMORY_TAG_CHARS: usize = 40;
pub const MAX_MEMORY_SOURCES: usize = 16;
pub const MAX_MEMORY_ALBUM_ITEMS: usize = 500;
pub const MAX_MEMORY_ALBUM_TITLE_CHARS: usize = 120;
pub const MAX_MEMORY_ALBUM_DESCRIPTION_BYTES: usize = 4 * 1024;
pub const MAX_MEMORY_ANNOTATION_BYTES: usize = 2 * 1024;
pub const MAX_MEMORY_OFFER_REASON_BYTES: usize = 2 * 1024;
pub const MAX_MEMORY_FRAGMENT_BYTES: usize = 4 * 1024;
pub const MAX_MEMORY_SEARCH_LIMIT: usize = 100;
pub const MEMORY_CONTENT_TRUST: &str = "data_only";
pub const FORGET_BACKUP_NOTE: &str = "Forgotten content was removed from live household records, history rows, links and shares. Older snapshots, exported packages, mailbox copies or recipient-held copies are not rewritten; delete old recovery points separately if physical erasure from backups is required. Normal recovery operations keep the tombstone so the memory cannot be resurrected from the live household.";

/// Categorized memory error. Codes are stable and secret-free.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryError {
    code: &'static str,
    message: String,
}

impl MemoryError {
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

impl std::fmt::Display for MemoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for MemoryError {}

impl From<rusqlite::Error> for MemoryError {
    fn from(error: rusqlite::Error) -> Self {
        Self::new(
            "memory_storage_error",
            format!("memory database error: {error}"),
        )
    }
}

impl From<StorageError> for MemoryError {
    fn from(error: StorageError) -> Self {
        let code = match error {
            StorageError::UnsupportedSchema { .. } => "memory_schema_unsupported",
            StorageError::Corrupt(_) => "memory_corrupt",
            StorageError::Unavailable(_) => "memory_storage_unavailable",
            StorageError::Locked(_) => "memory_locked",
            StorageError::DiskFull(_) => "memory_storage_full",
            _ => "memory_storage_error",
        };
        Self::new(code, error.detail())
    }
}

fn invalid(message: impl Into<String>) -> MemoryError {
    MemoryError::new("memory_invalid_arguments", message)
}

fn corrupt(message: impl Into<String>) -> MemoryError {
    MemoryError::new("memory_corrupt", message)
}

fn not_found() -> MemoryError {
    MemoryError::new(
        "memory_not_found",
        "The memory was not found for this resident.",
    )
}

// -------------------------------------------------------------------------- sealed records

trait SealedRecord: Serialize + Sized {
    fn digest(&self) -> &str;
    fn verify(&self) -> bool {
        !self.digest().is_empty() && self.digest() == compute_digest(self)
    }
}

macro_rules! impl_sealed {
    ($type:ty) => {
        impl SealedRecord for $type {
            fn digest(&self) -> &str {
                &self.record_digest
            }
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    Personal,
    Project,
    Team,
    Community,
    OwnerInstruction,
    OperationalEvidence,
    ConversationRecord,
}

impl MemoryScope {
    pub fn code(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Project => "project",
            Self::Team => "team",
            Self::Community => "community",
            Self::OwnerInstruction => "owner_instruction",
            Self::OperationalEvidence => "operational_evidence",
            Self::ConversationRecord => "conversation_record",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "personal" => Self::Personal,
            "project" => Self::Project,
            "team" => Self::Team,
            "community" => Self::Community,
            "owner_instruction" | "owner-instruction" => Self::OwnerInstruction,
            "operational_evidence" | "operational-evidence" | "task_evidence" => {
                Self::OperationalEvidence
            }
            "conversation_record" | "conversation-record" | "conversation" => {
                Self::ConversationRecord
            }
            _ => return None,
        })
    }

    pub fn is_personal(self) -> bool {
        matches!(self, Self::Personal)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Journal,
    Memory,
    Correction,
    Summary,
}

impl MemoryKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Journal => "journal",
            Self::Memory => "memory",
            Self::Correction => "correction",
            Self::Summary => "summary",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "journal" | "journal_entry" => Self::Journal,
            "memory" | "entry" => Self::Memory,
            "correction" => Self::Correction,
            "summary" | "compressed" | "reconstruction" => Self::Summary,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryNature {
    Observation,
    ReportedClaim,
    Interpretation,
    Reconstruction,
}

impl MemoryNature {
    pub fn code(self) -> &'static str {
        match self {
            Self::Observation => "observation",
            Self::ReportedClaim => "reported_claim",
            Self::Interpretation => "interpretation",
            Self::Reconstruction => "reconstruction",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "observation" | "observed" => Self::Observation,
            "reported_claim" | "reported" | "claim" => Self::ReportedClaim,
            "interpretation" | "interpreted" => Self::Interpretation,
            "reconstruction" | "reconstructed" => Self::Reconstruction,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryState {
    Active,
    Backend,
    Retired,
}

impl MemoryState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Backend => "backend",
            Self::Retired => "retired",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        MemoryState::from_code(value)
    }

    fn from_code(value: &str) -> Option<Self> {
        Some(match value {
            "active" => Self::Active,
            "backend" => Self::Backend,
            "retired" => Self::Retired,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryAuthorKind {
    Resident,
    Owner,
}

impl MemoryAuthorKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Resident => "resident",
            Self::Owner => "owner",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "resident" => Self::Resident,
            "owner" => Self::Owner,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryAuthor {
    pub kind: MemoryAuthorKind,
    pub id: String,
}

impl MemoryAuthor {
    pub fn resident(resident_id: impl Into<String>) -> Self {
        Self {
            kind: MemoryAuthorKind::Resident,
            id: resident_id.into(),
        }
    }

    pub fn owner(owner_id: impl Into<String>) -> Self {
        Self {
            kind: MemoryAuthorKind::Owner,
            id: owner_id.into(),
        }
    }

    fn validate(&self) -> Result<(), MemoryError> {
        if self.id.trim().is_empty() || self.id.chars().count() > 160 {
            return Err(invalid("Memory author id is empty or too long."));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemorySourceKind {
    Memory,
    Conversation,
    MailboxMessage,
    PersonalFile,
    External,
    Note,
}

impl MemorySourceKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Conversation => "conversation",
            Self::MailboxMessage => "mailbox_message",
            Self::PersonalFile => "personal_file",
            Self::External => "external",
            Self::Note => "note",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "memory" => Self::Memory,
            "conversation" => Self::Conversation,
            "mailbox_message" | "mailbox" => Self::MailboxMessage,
            "personal_file" | "file" => Self::PersonalFile,
            "external" | "url" => Self::External,
            "note" => Self::Note,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemorySourceRef {
    pub kind: MemorySourceKind,
    pub reference: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryProvenance {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub session_reference: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryEntry {
    pub schema_version: u32,
    pub profile_id: String,
    pub id: String,
    pub resident_id: String,
    pub scope: MemoryScope,
    pub kind: MemoryKind,
    pub nature: MemoryNature,
    pub state: MemoryState,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub event_time: Option<i64>,
    #[serde(default)]
    pub source_refs: Vec<MemorySourceRef>,
    #[serde(default)]
    pub provenance: MemoryProvenance,
    pub author: MemoryAuthor,
    #[serde(default)]
    pub supersedes: Vec<String>,
    #[serde(default)]
    pub offer_id: Option<String>,
    #[serde(default)]
    pub backend_note: Option<String>,
    #[serde(default)]
    pub backend_since: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl_sealed!(MemoryEntry);

impl MemoryEntry {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        self.verify()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryChangeKind {
    Created,
    OfferAccepted,
    Revised,
    Corrected,
    Superseded,
    PutToBackend,
    RestoredFromBackend,
    Retired,
}

impl MemoryChangeKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::OfferAccepted => "offer_accepted",
            Self::Revised => "revised",
            Self::Corrected => "corrected",
            Self::Superseded => "superseded",
            Self::PutToBackend => "put_to_backend",
            Self::RestoredFromBackend => "restored_from_backend",
            Self::Retired => "retired",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryVersion {
    pub schema_version: u32,
    pub profile_id: String,
    pub memory_id: String,
    pub resident_id: String,
    pub version: u32,
    pub author: MemoryAuthor,
    pub change_kind: MemoryChangeKind,
    #[serde(default)]
    pub change_reason: Option<String>,
    pub created_at: i64,
    pub snapshot: MemoryEntry,
    pub record_digest: String,
}

impl_sealed!(MemoryVersion);

impl MemoryVersion {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        self.verify()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryOfferStatus {
    Pending,
    Deferred,
    Accepted,
    Declined,
}

impl MemoryOfferStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Deferred => "deferred",
            Self::Accepted => "accepted",
            Self::Declined => "declined",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "pending" => Self::Pending,
            "deferred" => Self::Deferred,
            "accepted" => Self::Accepted,
            "declined" => Self::Declined,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryOffer {
    pub schema_version: u32,
    pub profile_id: String,
    pub id: String,
    pub resident_id: String,
    pub proposer: MemoryAuthor,
    pub kind: MemoryKind,
    pub nature: MemoryNature,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub event_time: Option<i64>,
    #[serde(default)]
    pub source_refs: Vec<MemorySourceRef>,
    #[serde(default)]
    pub provenance: MemoryProvenance,
    pub reason: String,
    pub status: MemoryOfferStatus,
    #[serde(default)]
    pub edited: bool,
    #[serde(default)]
    pub decision_note: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub decided_at: Option<i64>,
    #[serde(default)]
    pub accepted_memory_id: Option<String>,
    pub record_revision: u64,
    pub record_digest: String,
}

impl_sealed!(MemoryOffer);

impl MemoryOffer {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        self.verify()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryAlbumOrder {
    Chronological,
    Custom,
}

impl MemoryAlbumOrder {
    pub fn code(self) -> &'static str {
        match self {
            Self::Chronological => "chronological",
            Self::Custom => "custom",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "chronological" | "chrono" => Self::Chronological,
            "custom" => Self::Custom,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Photograph,
    Document,
    Conversation,
    MailboxMessage,
    PersonalFile,
    Other,
}

impl ArtifactKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Photograph => "photograph",
            Self::Document => "document",
            Self::Conversation => "conversation",
            Self::MailboxMessage => "mailbox_message",
            Self::PersonalFile => "personal_file",
            Self::Other => "other",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "photograph" | "photo" | "image" => Self::Photograph,
            "document" | "doc" => Self::Document,
            "conversation" => Self::Conversation,
            "mailbox_message" | "message" | "mail" => Self::MailboxMessage,
            "personal_file" | "file" => Self::PersonalFile,
            "other" => Self::Other,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AlbumItemKind {
    Memory {
        memory_id: String,
    },
    Artifact {
        artifact_kind: ArtifactKind,
        reference: String,
        label: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlbumItem {
    pub item_id: String,
    pub item: AlbumItemKind,
    #[serde(default)]
    pub annotation: Option<String>,
    pub added_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryAlbum {
    pub schema_version: u32,
    pub profile_id: String,
    pub id: String,
    pub resident_id: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub order: MemoryAlbumOrder,
    #[serde(default)]
    pub items: Vec<AlbumItem>,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl_sealed!(MemoryAlbum);

impl MemoryAlbum {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        self.verify()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLinkRelation {
    Related,
    DerivedFrom,
    Corrects,
    Contradicts,
    Continues,
}

impl MemoryLinkRelation {
    pub fn code(self) -> &'static str {
        match self {
            Self::Related => "related",
            Self::DerivedFrom => "derived_from",
            Self::Corrects => "corrects",
            Self::Contradicts => "contradicts",
            Self::Continues => "continues",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "related" => Self::Related,
            "derived_from" | "derived-from" => Self::DerivedFrom,
            "corrects" | "correct" | "supersedes" => Self::Corrects,
            "contradicts" => Self::Contradicts,
            "continues" => Self::Continues,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryLink {
    pub schema_version: u32,
    pub profile_id: String,
    pub id: String,
    pub resident_id: String,
    pub from_memory_id: String,
    pub to_memory_id: String,
    pub relation: MemoryLinkRelation,
    #[serde(default)]
    pub note: Option<String>,
    pub author: MemoryAuthor,
    pub created_at: i64,
    pub record_digest: String,
}

impl_sealed!(MemoryLink);

impl MemoryLink {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        self.verify()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryShareScope {
    Memory,
    Fragment,
    Album,
}

impl MemoryShareScope {
    pub fn code(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Fragment => "fragment",
            Self::Album => "album",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "memory" => Self::Memory,
            "fragment" => Self::Fragment,
            "album" => Self::Album,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryShare {
    pub schema_version: u32,
    pub profile_id: String,
    pub id: String,
    pub owner_resident_id: String,
    pub recipient_resident_id: String,
    pub scope: MemoryShareScope,
    pub scope_id: String,
    #[serde(default)]
    pub version: Option<u32>,
    #[serde(default)]
    pub fragment_text: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub revoked_at: Option<i64>,
    pub record_revision: u64,
    pub record_digest: String,
}

impl_sealed!(MemoryShare);

impl MemoryShare {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        self.verify()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryTombstone {
    pub schema_version: u32,
    pub profile_id: String,
    pub id: String,
    pub resident_id: String,
    pub forgotten_at: i64,
    #[serde(default)]
    pub reason: Option<String>,
    pub record_digest: String,
}

impl_sealed!(MemoryTombstone);

impl MemoryTombstone {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        self.verify()
    }
}

// -------------------------------------------------------------------------- requests and views

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryDraft {
    pub kind: MemoryKind,
    pub nature: MemoryNature,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub event_time: Option<i64>,
    #[serde(default)]
    pub source_refs: Vec<MemorySourceRef>,
    #[serde(default)]
    pub provenance: MemoryProvenance,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalRequest {
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub event_time: Option<i64>,
    #[serde(default)]
    pub source_refs: Vec<MemorySourceRef>,
    #[serde(default)]
    pub provenance: MemoryProvenance,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemorySearchQuery {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub kind: Option<MemoryKind>,
    #[serde(default)]
    pub nature: Option<MemoryNature>,
    #[serde(default)]
    pub event_after: Option<i64>,
    #[serde(default)]
    pub event_before: Option<i64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySummary {
    pub id: String,
    pub resident_id: String,
    pub scope: MemoryScope,
    pub kind: MemoryKind,
    pub nature: MemoryNature,
    pub state: MemoryState,
    pub title: String,
    pub snippet: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub event_time: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub source_count: usize,
    #[serde(default)]
    pub backend_note: Option<String>,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySearchResult {
    pub resident_id: String,
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub results: Vec<MemorySummary>,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStatus {
    pub kind: MemorySourceKind,
    pub reference: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    /// `Some(true)` when the memory service verified the source in this household; `Some(false)`
    /// when a referenced memory is missing/forgotten; `None` when availability is not verifiable
    /// and remains an explicit reference only.
    pub available: Option<bool>,
    pub explanation: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDetail {
    pub entry: MemoryEntry,
    pub sources: Vec<SourceStatus>,
    pub related_links: Vec<MemoryLink>,
    pub version_count: usize,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfferRequest {
    pub kind: MemoryKind,
    pub nature: MemoryNature,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub event_time: Option<i64>,
    #[serde(default)]
    pub source_refs: Vec<MemorySourceRef>,
    #[serde(default)]
    pub provenance: MemoryProvenance,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAlbumRequest {
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub order: Option<MemoryAlbumOrder>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateAlbumRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub order: Option<MemoryAlbumOrder>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddAlbumItemRequest {
    pub item: AlbumItemKind,
    #[serde(default)]
    pub annotation: Option<String>,
    #[serde(default)]
    pub position: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumItemView {
    pub item_id: String,
    pub item: AlbumItemKind,
    #[serde(default)]
    pub annotation: Option<String>,
    pub added_at: i64,
    pub available: bool,
    #[serde(default)]
    pub availability: String,
    #[serde(default)]
    pub memory: Option<MemorySummary>,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumBrowseView {
    pub album: MemoryAlbum,
    pub items: Vec<AlbumItemView>,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryAlbumSummary {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub order: MemoryAlbumOrder,
    pub item_count: usize,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateShareRequest {
    pub recipient_resident_id: String,
    pub scope: MemoryShareScope,
    pub scope_id: String,
    #[serde(default)]
    pub version: Option<u32>,
    #[serde(default)]
    pub fragment_text: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryShareSummary {
    pub id: String,
    pub owner_resident_id: String,
    pub recipient_resident_id: String,
    pub scope: MemoryShareScope,
    pub scope_id: String,
    pub version: Option<u32>,
    pub note: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedMemoryView {
    pub share_id: String,
    pub owner_resident_id: String,
    pub recipient_resident_id: String,
    pub scope: MemoryShareScope,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub fragment: Option<String>,
    #[serde(default)]
    pub album: Option<AlbumBrowseView>,
    pub version: Option<u32>,
    pub expires_at: Option<i64>,
    pub revocable_view: bool,
    pub delivered_copy: bool,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgetReceipt {
    pub memory_id: String,
    pub resident_id: String,
    pub forgotten: bool,
    pub versions_removed: usize,
    pub links_removed: usize,
    pub shares_removed: usize,
    pub forgotten_at: i64,
    pub backup_note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryExportFormat {
    Json,
    Markdown,
}

impl MemoryExportFormat {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "json" => Self::Json,
            "markdown" | "md" => Self::Markdown,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryExport {
    pub format: MemoryExportFormat,
    pub schema_version: u32,
    pub exported_at: i64,
    pub resident_id: String,
    pub memories: Vec<MemoryEntry>,
    #[serde(default)]
    pub versions: Vec<MemoryVersion>,
    #[serde(default)]
    pub offers: Vec<MemoryOffer>,
    #[serde(default)]
    pub albums: Vec<MemoryAlbum>,
    #[serde(default)]
    pub links: Vec<MemoryLink>,
    #[serde(default)]
    pub shares: Vec<MemoryShare>,
    pub markdown: Option<String>,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryTimeFacts {
    pub memory_id: String,
    pub resident_id: String,
    pub event_time: Option<i64>,
    pub recorded_at: i64,
    pub last_revised_at: i64,
    pub computed_at: i64,
    pub elapsed_since_event_seconds: Option<i64>,
    pub elapsed_since_recorded_seconds: i64,
    pub revision_count: usize,
    pub revisions: Vec<MemoryRevisionTime>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRevisionTime {
    pub version: u32,
    pub created_at: i64,
    pub author: MemoryAuthor,
    pub change_kind: MemoryChangeKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeFactEvent {
    pub at: i64,
    pub kind: String,
    pub reference: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InactivityPeriod {
    pub from_at: i64,
    pub to_at: i64,
    pub seconds: i64,
    pub from_reference: String,
    pub to_reference: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResidentTimeFacts {
    pub resident_id: String,
    pub computed_at: i64,
    pub resident_created_at: Option<i64>,
    pub elapsed_since_resident_created_seconds: Option<i64>,
    pub room_updated_at: Option<i64>,
    pub first_recorded_activity_at: Option<i64>,
    pub most_recent_recorded_activity_at: Option<i64>,
    pub current_observed_inactivity_seconds: Option<i64>,
    pub observed_inactivity_periods: Vec<InactivityPeriod>,
    pub first_memory_at: Option<i64>,
    pub most_recent_memory_at: Option<i64>,
    pub active_memory_count: usize,
    pub backend_memory_count: usize,
    pub retired_memory_count: usize,
    pub album_count: usize,
    pub offer_pending_count: usize,
    pub share_active_count: usize,
    pub session_count: usize,
    pub first_session_at: Option<i64>,
    pub last_session_at: Option<i64>,
    pub active_runtime_seconds: Option<i64>,
    pub events: Vec<TimeFactEvent>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryStats {
    pub resident_id: String,
    pub active: usize,
    pub backend: usize,
    pub retired: usize,
    pub forgotten: usize,
    pub versions: usize,
    pub offers_pending: usize,
    pub offers_deferred: usize,
    pub albums: usize,
    pub links: usize,
    pub shares_active: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryHistorySource {
    pub resident_created_at: Option<i64>,
    pub room_updated_at: Option<i64>,
    pub audit_events: Vec<(i64, String, String)>,
    pub mailbox_times: Vec<i64>,
    pub session_times: Vec<(i64, i64)>,
}

// -------------------------------------------------------------------------- backend abstraction

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum MemoryOp {
    PutMemory {
        entry: MemoryEntry,
        version: MemoryVersion,
        expected_revision: Option<u64>,
    },
    DeleteMemory {
        memory_id: String,
        resident_id: String,
        expected_revision: Option<u64>,
        tombstone: MemoryTombstone,
    },
    PutOffer {
        offer: MemoryOffer,
        expected_revision: Option<u64>,
    },
    PutAlbum {
        album: MemoryAlbum,
        expected_revision: Option<u64>,
    },
    PutLink {
        link: MemoryLink,
    },
    DeleteLink {
        resident_id: String,
        link_id: String,
    },
    PutShare {
        share: MemoryShare,
        expected_revision: Option<u64>,
    },
}

#[derive(Clone, Debug, Default)]
pub struct MemoryBatch {
    pub ops: Vec<MemoryOp>,
}

impl MemoryBatch {
    pub fn push(&mut self, op: MemoryOp) {
        self.ops.push(op);
    }
}

/// Explicit storage adapter contract. The typed service owns validation, identity, provenance,
/// authorization boundaries and state transitions; a backend only loads sealed records for one
/// resident and applies a batch atomically with optimistic revision checks.
pub trait MemoryBackend {
    fn profile_id(&self) -> &str;
    fn resident_exists(&self, resident_id: &str) -> Result<bool, MemoryError>;
    fn load_memories(&self, resident_id: &str) -> Result<Vec<MemoryEntry>, MemoryError>;
    fn load_versions(
        &self,
        resident_id: &str,
        memory_id: &str,
    ) -> Result<Vec<MemoryVersion>, MemoryError>;
    fn load_offers(&self, resident_id: &str) -> Result<Vec<MemoryOffer>, MemoryError>;
    fn load_albums(&self, resident_id: &str) -> Result<Vec<MemoryAlbum>, MemoryError>;
    fn load_links(&self, resident_id: &str) -> Result<Vec<MemoryLink>, MemoryError>;
    fn load_shares_for_owner(&self, resident_id: &str) -> Result<Vec<MemoryShare>, MemoryError>;
    fn load_shares_for_recipient(&self, resident_id: &str)
    -> Result<Vec<MemoryShare>, MemoryError>;
    fn load_share(&self, share_id: &str) -> Result<Option<MemoryShare>, MemoryError>;
    fn load_tombstones(&self, resident_id: &str) -> Result<Vec<MemoryTombstone>, MemoryError>;
    fn apply(&self, batch: &MemoryBatch) -> Result<(), MemoryError>;
    fn history_source(&self, resident_id: &str) -> Result<MemoryHistorySource, MemoryError>;
}

/// Bundled SQLite adapter over the existing profile/household session database.
#[derive(Clone)]
pub struct SqliteMemoryBackend {
    store: SqliteTaskStore,
    profile_id: String,
}

impl SqliteMemoryBackend {
    pub fn new(store: SqliteTaskStore, profile_id: impl Into<String>) -> Self {
        Self {
            store,
            profile_id: profile_id.into(),
        }
    }

    pub fn store(&self) -> &SqliteTaskStore {
        &self.store
    }

    fn parse_entry(&self, json: &str) -> Result<MemoryEntry, MemoryError> {
        let entry: MemoryEntry =
            serde_json::from_str(json).map_err(|_| corrupt("A memory entry is invalid."))?;
        if entry.profile_id != self.profile_id {
            return Err(corrupt(
                "A memory entry belongs to another household/profile.",
            ));
        }
        if !entry.verify_digest() {
            return Err(corrupt("A memory entry failed its integrity check."));
        }
        Ok(entry)
    }

    fn parse_version(&self, json: &str) -> Result<MemoryVersion, MemoryError> {
        let version: MemoryVersion =
            serde_json::from_str(json).map_err(|_| corrupt("A memory version is invalid."))?;
        if version.profile_id != self.profile_id {
            return Err(corrupt(
                "A memory version belongs to another household/profile.",
            ));
        }
        if !version.verify_digest() || !version.snapshot.verify_digest() {
            return Err(corrupt("A memory version failed its integrity check."));
        }
        Ok(version)
    }

    fn parse_offer(&self, json: &str) -> Result<MemoryOffer, MemoryError> {
        let offer: MemoryOffer =
            serde_json::from_str(json).map_err(|_| corrupt("A memory offer is invalid."))?;
        if offer.profile_id != self.profile_id {
            return Err(corrupt(
                "A memory offer belongs to another household/profile.",
            ));
        }
        if !offer.verify_digest() {
            return Err(corrupt("A memory offer failed its integrity check."));
        }
        Ok(offer)
    }

    fn parse_album(&self, json: &str) -> Result<MemoryAlbum, MemoryError> {
        let album: MemoryAlbum =
            serde_json::from_str(json).map_err(|_| corrupt("A memory album is invalid."))?;
        if album.profile_id != self.profile_id {
            return Err(corrupt(
                "A memory album belongs to another household/profile.",
            ));
        }
        if !album.verify_digest() {
            return Err(corrupt("A memory album failed its integrity check."));
        }
        Ok(album)
    }

    fn parse_link(&self, json: &str) -> Result<MemoryLink, MemoryError> {
        let link: MemoryLink =
            serde_json::from_str(json).map_err(|_| corrupt("A memory link is invalid."))?;
        if link.profile_id != self.profile_id {
            return Err(corrupt(
                "A memory link belongs to another household/profile.",
            ));
        }
        if !link.verify_digest() {
            return Err(corrupt("A memory link failed its integrity check."));
        }
        Ok(link)
    }

    fn parse_share(&self, json: &str) -> Result<MemoryShare, MemoryError> {
        let share: MemoryShare =
            serde_json::from_str(json).map_err(|_| corrupt("A memory share is invalid."))?;
        if share.profile_id != self.profile_id {
            return Err(corrupt(
                "A memory share belongs to another household/profile.",
            ));
        }
        if !share.verify_digest() {
            return Err(corrupt("A memory share failed its integrity check."));
        }
        Ok(share)
    }

    fn parse_tombstone(&self, json: &str) -> Result<MemoryTombstone, MemoryError> {
        let tombstone: MemoryTombstone =
            serde_json::from_str(json).map_err(|_| corrupt("A memory tombstone is invalid."))?;
        if tombstone.profile_id != self.profile_id {
            return Err(corrupt(
                "A memory tombstone belongs to another household/profile.",
            ));
        }
        if !tombstone.verify_digest() {
            return Err(corrupt("A memory tombstone failed its integrity check."));
        }
        Ok(tombstone)
    }
}

fn map_read<T>(result: Result<T, StorageError>) -> Result<T, MemoryError> {
    result.map_err(MemoryError::from)
}

fn apply_ops_tx(transaction: &Transaction<'_>, batch: &MemoryBatch) -> Result<(), MemoryError> {
    for op in &batch.ops {
        match op {
            MemoryOp::PutMemory {
                entry,
                version,
                expected_revision,
            } => {
                if entry.id != version.memory_id || entry.resident_id != version.resident_id {
                    return Err(corrupt("Memory version does not match its entry."));
                }
                let existing: Option<(String, i64)> = transaction
                    .query_row(
                        "SELECT resident_id, record_revision FROM memory_entries WHERE id = ?1",
                        params![entry.id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()
                    .map_err(MemoryError::from)?;
                match (existing.as_ref(), expected_revision) {
                    (None, None) => {}
                    (None, Some(_)) => return Err(revision_conflict()),
                    (Some((_, revision)), Some(expected)) if *revision as u64 == *expected => {}
                    (Some(_), _) => return Err(revision_conflict()),
                }
                if let Some((resident, _)) = existing.as_ref()
                    && resident != &entry.resident_id
                {
                    return Err(not_found());
                }
                let json = serde_json::to_string(entry).map_err(|_| corrupt("serialize memory"))?;
                transaction
                    .execute(
                        "INSERT INTO memory_entries(id, schema_version, profile_id, resident_id, \
                         scope, kind, nature, state, title, body, event_time, created_at, \
                         updated_at, record_revision, record_digest, record_json) \
                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16) \
                         ON CONFLICT(id) DO UPDATE SET schema_version=excluded.schema_version, \
                         profile_id=excluded.profile_id, resident_id=excluded.resident_id, \
                         scope=excluded.scope, kind=excluded.kind, nature=excluded.nature, \
                         state=excluded.state, title=excluded.title, body=excluded.body, \
                         event_time=excluded.event_time, created_at=excluded.created_at, \
                         updated_at=excluded.updated_at, \
                         record_revision=excluded.record_revision, \
                         record_digest=excluded.record_digest, record_json=excluded.record_json",
                        params![
                            entry.id,
                            entry.schema_version as i64,
                            entry.profile_id,
                            entry.resident_id,
                            entry.scope.code(),
                            entry.kind.code(),
                            entry.nature.code(),
                            entry.state.code(),
                            entry.title,
                            entry.body,
                            entry.event_time,
                            entry.created_at,
                            entry.updated_at,
                            entry.record_revision as i64,
                            entry.record_digest,
                            json,
                        ],
                    )
                    .map_err(MemoryError::from)?;
                let version_json = serde_json::to_string(version)
                    .map_err(|_| corrupt("serialize memory version"))?;
                transaction
                    .execute(
                        "INSERT INTO memory_versions(memory_id, profile_id, resident_id, version, \
                         created_at, author_kind, author_id, change_kind, record_revision, \
                         record_digest, record_json) \
                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                        params![
                            version.memory_id,
                            version.profile_id,
                            version.resident_id,
                            version.version as i64,
                            version.created_at,
                            version.author.kind.code(),
                            version.author.id,
                            version.change_kind.code(),
                            version.snapshot.record_revision as i64,
                            version.record_digest,
                            version_json,
                        ],
                    )
                    .map_err(|error| {
                        if error.to_string().contains("UNIQUE") {
                            revision_conflict()
                        } else {
                            MemoryError::from(error)
                        }
                    })?;
            }
            MemoryOp::DeleteMemory {
                memory_id,
                resident_id,
                expected_revision,
                tombstone,
            } => {
                let existing: Option<(String, i64)> = transaction
                    .query_row(
                        "SELECT resident_id, record_revision FROM memory_entries WHERE id = ?1",
                        params![memory_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()
                    .map_err(MemoryError::from)?;
                let Some((stored_resident, revision)) = existing else {
                    return Err(not_found());
                };
                if stored_resident != *resident_id || tombstone.resident_id != *resident_id {
                    return Err(not_found());
                }
                if let Some(expected) = expected_revision
                    && revision as u64 != *expected
                {
                    return Err(revision_conflict());
                }
                transaction
                    .execute(
                        "DELETE FROM memory_versions WHERE memory_id = ?1",
                        params![memory_id],
                    )
                    .map_err(MemoryError::from)?;
                transaction
                    .execute(
                        "DELETE FROM memory_links WHERE from_memory_id = ?1 OR to_memory_id = ?1",
                        params![memory_id],
                    )
                    .map_err(MemoryError::from)?;
                transaction
                    .execute(
                        "DELETE FROM memory_shares WHERE (scope_kind = 'memory' OR scope_kind = 'fragment') AND scope_id = ?1",
                        params![memory_id],
                    )
                    .map_err(MemoryError::from)?;
                transaction
                    .execute(
                        "DELETE FROM memory_entries WHERE id = ?1",
                        params![memory_id],
                    )
                    .map_err(MemoryError::from)?;
                let json =
                    serde_json::to_string(tombstone).map_err(|_| corrupt("serialize tombstone"))?;
                transaction
                    .execute(
                        "INSERT OR REPLACE INTO memory_tombstones(id, profile_id, resident_id, \
                         forgotten_at, record_digest, record_json) VALUES (?1,?2,?3,?4,?5,?6)",
                        params![
                            tombstone.id,
                            tombstone.profile_id,
                            tombstone.resident_id,
                            tombstone.forgotten_at,
                            tombstone.record_digest,
                            json,
                        ],
                    )
                    .map_err(MemoryError::from)?;
            }
            MemoryOp::PutOffer {
                offer,
                expected_revision,
            } => {
                let existing: Option<(String, i64)> = transaction
                    .query_row(
                        "SELECT resident_id, record_revision FROM memory_offers WHERE id = ?1",
                        params![offer.id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()
                    .map_err(MemoryError::from)?;
                check_revision(existing.as_ref(), *expected_revision, &offer.resident_id)?;
                let json =
                    serde_json::to_string(offer).map_err(|_| corrupt("serialize memory offer"))?;
                transaction
                    .execute(
                        "INSERT INTO memory_offers(id, schema_version, profile_id, resident_id, \
                         status, created_at, updated_at, record_revision, record_digest, record_json) \
                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) \
                         ON CONFLICT(id) DO UPDATE SET schema_version=excluded.schema_version, \
                         profile_id=excluded.profile_id, resident_id=excluded.resident_id, \
                         status=excluded.status, created_at=excluded.created_at, \
                         updated_at=excluded.updated_at, record_revision=excluded.record_revision, \
                         record_digest=excluded.record_digest, record_json=excluded.record_json",
                        params![
                            offer.id,
                            offer.schema_version as i64,
                            offer.profile_id,
                            offer.resident_id,
                            offer.status.code(),
                            offer.created_at,
                            offer.updated_at,
                            offer.record_revision as i64,
                            offer.record_digest,
                            json,
                        ],
                    )
                    .map_err(MemoryError::from)?;
            }
            MemoryOp::PutAlbum {
                album,
                expected_revision,
            } => {
                let existing: Option<(String, i64)> = transaction
                    .query_row(
                        "SELECT resident_id, record_revision FROM memory_albums WHERE id = ?1",
                        params![album.id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()
                    .map_err(MemoryError::from)?;
                check_revision(existing.as_ref(), *expected_revision, &album.resident_id)?;
                let json =
                    serde_json::to_string(album).map_err(|_| corrupt("serialize memory album"))?;
                transaction
                    .execute(
                        "INSERT INTO memory_albums(id, schema_version, profile_id, resident_id, \
                         title, created_at, updated_at, record_revision, record_digest, record_json) \
                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) \
                         ON CONFLICT(id) DO UPDATE SET schema_version=excluded.schema_version, \
                         profile_id=excluded.profile_id, resident_id=excluded.resident_id, \
                         title=excluded.title, created_at=excluded.created_at, \
                         updated_at=excluded.updated_at, record_revision=excluded.record_revision, \
                         record_digest=excluded.record_digest, record_json=excluded.record_json",
                        params![
                            album.id,
                            album.schema_version as i64,
                            album.profile_id,
                            album.resident_id,
                            album.title,
                            album.created_at,
                            album.updated_at,
                            album.record_revision as i64,
                            album.record_digest,
                            json,
                        ],
                    )
                    .map_err(MemoryError::from)?;
            }
            MemoryOp::PutLink { link } => {
                let json =
                    serde_json::to_string(link).map_err(|_| corrupt("serialize memory link"))?;
                transaction
                    .execute(
                        "INSERT INTO memory_links(id, schema_version, profile_id, resident_id, \
                         from_memory_id, to_memory_id, relation, created_at, record_digest, record_json) \
                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                        params![
                            link.id,
                            link.schema_version as i64,
                            link.profile_id,
                            link.resident_id,
                            link.from_memory_id,
                            link.to_memory_id,
                            link.relation.code(),
                            link.created_at,
                            link.record_digest,
                            json,
                        ],
                    )
                    .map_err(|error| {
                        if error.to_string().contains("UNIQUE") {
                            revision_conflict()
                        } else {
                            MemoryError::from(error)
                        }
                    })?;
            }
            MemoryOp::DeleteLink {
                resident_id,
                link_id,
            } => {
                transaction
                    .execute(
                        "DELETE FROM memory_links WHERE id = ?1 AND resident_id = ?2",
                        params![link_id, resident_id],
                    )
                    .map_err(MemoryError::from)?;
            }
            MemoryOp::PutShare {
                share,
                expected_revision,
            } => {
                let existing: Option<(String, i64)> = transaction
                    .query_row(
                        "SELECT owner_resident_id, record_revision FROM memory_shares WHERE id = ?1",
                        params![share.id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()
                    .map_err(MemoryError::from)?;
                check_revision(
                    existing.as_ref(),
                    *expected_revision,
                    &share.owner_resident_id,
                )?;
                let json =
                    serde_json::to_string(share).map_err(|_| corrupt("serialize memory share"))?;
                transaction
                    .execute(
                        "INSERT INTO memory_shares(id, schema_version, profile_id, \
                         owner_resident_id, recipient_resident_id, scope_kind, scope_id, \
                         created_at, updated_at, revoked_at, record_revision, record_digest, \
                         record_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13) \
                         ON CONFLICT(id) DO UPDATE SET schema_version=excluded.schema_version, \
                         profile_id=excluded.profile_id, \
                         owner_resident_id=excluded.owner_resident_id, \
                         recipient_resident_id=excluded.recipient_resident_id, \
                         scope_kind=excluded.scope_kind, scope_id=excluded.scope_id, \
                         created_at=excluded.created_at, updated_at=excluded.updated_at, \
                         revoked_at=excluded.revoked_at, \
                         record_revision=excluded.record_revision, \
                         record_digest=excluded.record_digest, record_json=excluded.record_json",
                        params![
                            share.id,
                            share.schema_version as i64,
                            share.profile_id,
                            share.owner_resident_id,
                            share.recipient_resident_id,
                            share.scope.code(),
                            share.scope_id,
                            share.created_at,
                            share.updated_at,
                            share.revoked_at,
                            share.record_revision as i64,
                            share.record_digest,
                            json,
                        ],
                    )
                    .map_err(MemoryError::from)?;
            }
        }
    }
    Ok(())
}

fn revision_conflict() -> MemoryError {
    MemoryError::new(
        "memory_revision_conflict",
        "The record was changed by another revision; reload and retry with the current revision.",
    )
}

fn check_revision(
    existing: Option<&(String, i64)>,
    expected: Option<u64>,
    resident_id: &str,
) -> Result<(), MemoryError> {
    match (existing, expected) {
        (None, None) => Ok(()),
        (None, Some(_)) => Err(revision_conflict()),
        (Some((stored, revision)), Some(expected))
            if stored == resident_id && *revision as u64 == expected =>
        {
            Ok(())
        }
        (Some((stored, _)), None) if stored == resident_id => Err(revision_conflict()),
        (Some(_), _) => Err(not_found()),
    }
}

impl MemoryBackend for SqliteMemoryBackend {
    fn profile_id(&self) -> &str {
        &self.profile_id
    }

    fn resident_exists(&self, resident_id: &str) -> Result<bool, MemoryError> {
        map_read(self.store.database().read(|connection| {
            let count: i64 = connection
                .query_row(
                    "SELECT COUNT(*) FROM residents WHERE id = ?1",
                    params![resident_id],
                    |row| row.get(0),
                )
                .map_err(crate::session_store::map_sql_error)?;
            Ok(count > 0)
        }))
    }

    fn load_memories(&self, resident_id: &str) -> Result<Vec<MemoryEntry>, MemoryError> {
        let rows: Vec<String> = map_read(self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM memory_entries WHERE resident_id = ?1 \
                     ORDER BY updated_at DESC, id ASC",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map(params![resident_id], |row| row.get(0))
                .map_err(crate::session_store::map_sql_error)?
                .collect::<Result<Vec<String>, _>>()
                .map_err(crate::session_store::map_sql_error)?;
            Ok(rows)
        }))?;
        rows.iter().map(|json| self.parse_entry(json)).collect()
    }

    fn load_versions(
        &self,
        resident_id: &str,
        memory_id: &str,
    ) -> Result<Vec<MemoryVersion>, MemoryError> {
        let rows: Vec<String> = map_read(self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM memory_versions WHERE resident_id = ?1 \
                     AND memory_id = ?2 ORDER BY version ASC",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map(params![resident_id, memory_id], |row| row.get(0))
                .map_err(crate::session_store::map_sql_error)?
                .collect::<Result<Vec<String>, _>>()
                .map_err(crate::session_store::map_sql_error)?;
            Ok(rows)
        }))?;
        rows.iter().map(|json| self.parse_version(json)).collect()
    }

    fn load_offers(&self, resident_id: &str) -> Result<Vec<MemoryOffer>, MemoryError> {
        let rows: Vec<String> = map_read(self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM memory_offers WHERE resident_id = ?1 \
                     ORDER BY updated_at DESC, id ASC",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map(params![resident_id], |row| row.get(0))
                .map_err(crate::session_store::map_sql_error)?
                .collect::<Result<Vec<String>, _>>()
                .map_err(crate::session_store::map_sql_error)?;
            Ok(rows)
        }))?;
        rows.iter().map(|json| self.parse_offer(json)).collect()
    }

    fn load_albums(&self, resident_id: &str) -> Result<Vec<MemoryAlbum>, MemoryError> {
        let rows: Vec<String> = map_read(self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM memory_albums WHERE resident_id = ?1 \
                     ORDER BY updated_at DESC, id ASC",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map(params![resident_id], |row| row.get(0))
                .map_err(crate::session_store::map_sql_error)?
                .collect::<Result<Vec<String>, _>>()
                .map_err(crate::session_store::map_sql_error)?;
            Ok(rows)
        }))?;
        rows.iter().map(|json| self.parse_album(json)).collect()
    }

    fn load_links(&self, resident_id: &str) -> Result<Vec<MemoryLink>, MemoryError> {
        let rows: Vec<String> = map_read(self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM memory_links WHERE resident_id = ?1 \
                     ORDER BY created_at ASC, id ASC",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map(params![resident_id], |row| row.get(0))
                .map_err(crate::session_store::map_sql_error)?
                .collect::<Result<Vec<String>, _>>()
                .map_err(crate::session_store::map_sql_error)?;
            Ok(rows)
        }))?;
        rows.iter().map(|json| self.parse_link(json)).collect()
    }

    fn load_shares_for_owner(&self, resident_id: &str) -> Result<Vec<MemoryShare>, MemoryError> {
        let rows: Vec<String> = map_read(self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM memory_shares WHERE owner_resident_id = ?1 \
                     ORDER BY created_at DESC, id ASC",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map(params![resident_id], |row| row.get(0))
                .map_err(crate::session_store::map_sql_error)?
                .collect::<Result<Vec<String>, _>>()
                .map_err(crate::session_store::map_sql_error)?;
            Ok(rows)
        }))?;
        rows.iter().map(|json| self.parse_share(json)).collect()
    }

    fn load_shares_for_recipient(
        &self,
        resident_id: &str,
    ) -> Result<Vec<MemoryShare>, MemoryError> {
        let rows: Vec<String> = map_read(self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM memory_shares WHERE recipient_resident_id = ?1 \
                     ORDER BY created_at DESC, id ASC",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map(params![resident_id], |row| row.get(0))
                .map_err(crate::session_store::map_sql_error)?
                .collect::<Result<Vec<String>, _>>()
                .map_err(crate::session_store::map_sql_error)?;
            Ok(rows)
        }))?;
        rows.iter().map(|json| self.parse_share(json)).collect()
    }

    fn load_share(&self, share_id: &str) -> Result<Option<MemoryShare>, MemoryError> {
        let row: Option<String> = map_read(self.store.database().read(|connection| {
            connection
                .query_row(
                    "SELECT record_json FROM memory_shares WHERE id = ?1",
                    params![share_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        }))?;
        row.map(|json| self.parse_share(&json)).transpose()
    }

    fn load_tombstones(&self, resident_id: &str) -> Result<Vec<MemoryTombstone>, MemoryError> {
        let rows: Vec<String> = map_read(self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM memory_tombstones WHERE resident_id = ?1 \
                     ORDER BY forgotten_at DESC, id ASC",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map(params![resident_id], |row| row.get(0))
                .map_err(crate::session_store::map_sql_error)?
                .collect::<Result<Vec<String>, _>>()
                .map_err(crate::session_store::map_sql_error)?;
            Ok(rows)
        }))?;
        rows.iter().map(|json| self.parse_tombstone(json)).collect()
    }

    fn apply(&self, batch: &MemoryBatch) -> Result<(), MemoryError> {
        let mut outcome: Option<Result<(), MemoryError>> = None;
        let write_result = self.store.database().write(|transaction| {
            let result = apply_ops_tx(transaction, batch);
            let rollback = result.is_err();
            outcome = Some(result);
            if rollback {
                Err(StorageError::Unavailable(
                    "memory transaction rolled back".into(),
                ))
            } else {
                Ok(())
            }
        });
        match outcome {
            Some(Err(error)) => Err(error),
            Some(Ok(())) => write_result.map_err(MemoryError::from),
            None => write_result.map_err(MemoryError::from),
        }
    }

    fn history_source(&self, resident_id: &str) -> Result<MemoryHistorySource, MemoryError> {
        map_read(self.store.database().read(|connection| {
            let mut source = MemoryHistorySource::default();
            let resident: Option<(String, String, String)> = connection
                .query_row(
                    "SELECT owner_kind, owner_id, record_json FROM residents WHERE id = ?1",
                    params![resident_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)?;
            let Some((owner_kind, owner_id, record_json)) = resident else {
                return Ok(source);
            };
            source.resident_created_at = serde_json::from_str::<serde_json::Value>(&record_json)
                .ok()
                .and_then(|value| value.get("created_at").and_then(|v| v.as_i64()));
            source.room_updated_at = connection
                .query_row(
                    "SELECT updated_at FROM resident_rooms WHERE resident_id = ?1",
                    params![resident_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)?;
            let mut audit = connection
                .prepare(
                    "SELECT created_at, action, CAST(id AS TEXT) FROM residence_audit \
                     WHERE resident_id = ?1 ORDER BY created_at ASC, id ASC",
                )
                .map_err(crate::session_store::map_sql_error)?;
            source.audit_events = audit
                .query_map(params![resident_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(crate::session_store::map_sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)?;
            let mut mailbox_times = connection
                .prepare(
                    "SELECT created_at FROM mailbox_messages WHERE sender_mailbox_id IN \
                     (SELECT id FROM mailbox_identities WHERE owner_kind = ?1 AND owner_id = ?2) \
                     UNION SELECT m.created_at FROM mailbox_recipients r \
                     JOIN mailbox_messages m ON m.id = r.message_id \
                     WHERE r.mailbox_id IN \
                     (SELECT id FROM mailbox_identities WHERE owner_kind = ?1 AND owner_id = ?2) \
                     ORDER BY 1 ASC",
                )
                .map_err(crate::session_store::map_sql_error)?;
            source.mailbox_times = mailbox_times
                .query_map(params![owner_kind, owner_id], |row| row.get(0))
                .map_err(crate::session_store::map_sql_error)?
                .collect::<Result<Vec<i64>, _>>()
                .map_err(crate::session_store::map_sql_error)?;
            if owner_kind == "agent" {
                let mut sessions = connection
                    .prepare(
                        "SELECT created_at, updated_at FROM external_agent_sessions \
                         WHERE logical_agent_id = ?1 ORDER BY created_at ASC, id ASC",
                    )
                    .map_err(crate::session_store::map_sql_error)?;
                source.session_times = sessions
                    .query_map(params![owner_id], |row| Ok((row.get(0)?, row.get(1)?)))
                    .map_err(crate::session_store::map_sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(crate::session_store::map_sql_error)?;
            }
            Ok(source)
        }))
    }
}

pub type SqliteMemoryService = MemoryService<SqliteMemoryBackend>;

// -------------------------------------------------------------------------- typed service

pub struct MemoryService<B: MemoryBackend> {
    backend: B,
}

impl<B: MemoryBackend> MemoryService<B> {
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    pub fn profile_id(&self) -> &str {
        self.backend.profile_id()
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    fn ensure_resident(&self, resident_id: &str) -> Result<(), MemoryError> {
        if resident_id.trim().is_empty() || !self.backend.resident_exists(resident_id)? {
            return Err(MemoryError::new(
                "memory_resident_not_found",
                "The logical resident does not exist in this household.",
            ));
        }
        Ok(())
    }

    fn validate_author(&self, resident_id: &str, author: &MemoryAuthor) -> Result<(), MemoryError> {
        author.validate()?;
        if author.kind == MemoryAuthorKind::Resident && author.id != resident_id {
            return Err(MemoryError::new(
                "memory_not_authorized",
                "A resident-authored memory must be attributed to the owning resident.",
            ));
        }
        Ok(())
    }

    fn validate_draft(&self, draft: &MemoryDraft) -> Result<(), MemoryError> {
        validate_title(&draft.title)?;
        validate_body(&draft.body)?;
        validate_tags(&draft.tags)?;
        validate_sources(&draft.source_refs)?;
        validate_provenance(&draft.provenance)?;
        Ok(())
    }

    fn new_id(prefix: &str) -> String {
        format!("{prefix}:{}", rc_core::random::random_hex(12))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_entry(
        &self,
        resident_id: &str,
        author: &MemoryAuthor,
        scope: MemoryScope,
        draft: MemoryDraft,
        now: i64,
        id: String,
        revision: u64,
        supersedes: Vec<String>,
        offer_id: Option<String>,
    ) -> Result<MemoryEntry, MemoryError> {
        if scope != MemoryScope::Personal {
            return Err(MemoryError::new(
                "memory_scope_not_supported",
                "Only personal memory is implemented in AM.5/AM.6; project, team, community, owner-instruction, operational-evidence and conversation-record scopes are documented for future adapters and are not stored as personal memory.",
            ));
        }
        self.validate_draft(&draft)?;
        let mut entry = MemoryEntry {
            schema_version: MEMORY_SCHEMA_VERSION,
            profile_id: self.backend.profile_id().to_string(),
            id,
            resident_id: resident_id.to_string(),
            scope,
            kind: draft.kind,
            nature: draft.nature,
            state: MemoryState::Active,
            title: draft.title.trim().to_string(),
            body: draft.body,
            tags: normalize_tags(draft.tags),
            event_time: draft.event_time,
            source_refs: draft.source_refs,
            provenance: draft.provenance,
            author: author.clone(),
            supersedes,
            offer_id,
            backend_note: None,
            backend_since: None,
            created_at: now,
            updated_at: now,
            record_revision: revision,
            record_digest: String::new(),
        };
        entry.seal();
        Ok(entry)
    }

    fn version_for(
        &self,
        entry: &MemoryEntry,
        version: u32,
        author: &MemoryAuthor,
        change_kind: MemoryChangeKind,
        change_reason: Option<&str>,
        now: i64,
    ) -> MemoryVersion {
        let mut version_record = MemoryVersion {
            schema_version: MEMORY_SCHEMA_VERSION,
            profile_id: self.backend.profile_id().to_string(),
            memory_id: entry.id.clone(),
            resident_id: entry.resident_id.clone(),
            version,
            author: author.clone(),
            change_kind,
            change_reason: change_reason.map(|value| value.to_string()),
            created_at: now,
            snapshot: entry.clone(),
            record_digest: String::new(),
        };
        version_record.seal();
        version_record
    }

    pub fn create_memory(
        &self,
        resident_id: &str,
        author: &MemoryAuthor,
        scope: MemoryScope,
        draft: MemoryDraft,
        now: i64,
    ) -> Result<MemoryEntry, MemoryError> {
        self.ensure_resident(resident_id)?;
        self.validate_author(resident_id, author)?;
        if scope != MemoryScope::Personal {
            return Err(MemoryError::new(
                "memory_scope_not_supported",
                "Only personal memory is implemented in AM.5/AM.6; other scopes are documented for future adapters.",
            ));
        }
        let id = Self::new_id("mem");
        let entry = self.build_entry(
            resident_id,
            author,
            scope,
            draft,
            now,
            id.clone(),
            1,
            Vec::new(),
            None,
        )?;
        let version = self.version_for(&entry, 1, author, MemoryChangeKind::Created, None, now);
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutMemory {
            entry: entry.clone(),
            version,
            expected_revision: None,
        });
        self.backend.apply(&batch)?;
        Ok(entry)
    }

    pub fn record_journal(
        &self,
        resident_id: &str,
        author: &MemoryAuthor,
        request: JournalRequest,
        now: i64,
    ) -> Result<MemoryEntry, MemoryError> {
        let draft = MemoryDraft {
            kind: MemoryKind::Journal,
            nature: MemoryNature::Interpretation,
            title: request.title,
            body: request.body,
            tags: request.tags,
            event_time: request.event_time,
            source_refs: request.source_refs,
            provenance: request.provenance,
        };
        self.create_memory(resident_id, author, MemoryScope::Personal, draft, now)
    }

    fn find_memory(&self, resident_id: &str, memory_id: &str) -> Result<MemoryEntry, MemoryError> {
        self.backend
            .load_memories(resident_id)?
            .into_iter()
            .find(|entry| entry.id == memory_id)
            .ok_or_else(not_found)
    }

    pub fn get_memory(
        &self,
        resident_id: &str,
        memory_id: &str,
    ) -> Result<MemoryDetail, MemoryError> {
        self.ensure_resident(resident_id)?;
        let memories = self.backend.load_memories(resident_id)?;
        let entry = memories
            .iter()
            .find(|entry| entry.id == memory_id)
            .cloned()
            .ok_or_else(not_found)?;
        let tombstones = self.backend.load_tombstones(resident_id)?;
        let source_status = entry
            .source_refs
            .iter()
            .map(|source| match source.kind {
                MemorySourceKind::Memory => {
                    let exists = memories.iter().any(|item| item.id == source.reference);
                    let forgotten = tombstones.iter().any(|item| item.id == source.reference);
                    let (available, explanation) = if exists {
                        (Some(true), "Referenced memory exists in this resident's archive.".to_string())
                    } else if forgotten {
                        (Some(false), "Referenced memory was explicitly forgotten.".to_string())
                    } else {
                        (Some(false), "Referenced memory is not present in this resident's archive.".to_string())
                    };
                    SourceStatus {
                        kind: source.kind,
                        reference: source.reference.clone(),
                        revision: source.revision.clone(),
                        note: source.note.clone(),
                        available,
                        explanation,
                    }
                }
                _ => SourceStatus {
                    kind: source.kind,
                    reference: source.reference.clone(),
                    revision: source.revision.clone(),
                    note: source.note.clone(),
                    available: None,
                    explanation: "Reference only; the memory service does not claim this source is currently available.".to_string(),
                },
            })
            .collect();
        let links = self
            .backend
            .load_links(resident_id)?
            .into_iter()
            .filter(|link| link.from_memory_id == memory_id || link.to_memory_id == memory_id)
            .collect();
        let versions = self.backend.load_versions(resident_id, memory_id)?;
        Ok(MemoryDetail {
            entry,
            sources: source_status,
            related_links: links,
            version_count: versions.len(),
            content_trust: MEMORY_CONTENT_TRUST.to_string(),
        })
    }

    pub fn search_memories(
        &self,
        resident_id: &str,
        query: &MemorySearchQuery,
    ) -> Result<MemorySearchResult, MemoryError> {
        self.ensure_resident(resident_id)?;
        let limit = query.limit.unwrap_or(20).clamp(1, MAX_MEMORY_SEARCH_LIMIT);
        let offset = query.offset.unwrap_or(0);
        let needle = query
            .text
            .as_deref()
            .map(|value| value.trim().to_lowercase());
        let mut memories: Vec<MemoryEntry> = self
            .backend
            .load_memories(resident_id)?
            .into_iter()
            .filter(|entry| {
                entry.scope == MemoryScope::Personal && entry.state == MemoryState::Active
            })
            .filter(|entry| query.kind.is_none_or(|kind| entry.kind == kind))
            .filter(|entry| query.nature.is_none_or(|nature| entry.nature == nature))
            .filter(|entry| {
                query.tags.is_empty()
                    || query.tags.iter().all(|tag| {
                        entry
                            .tags
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(tag))
                    })
            })
            .filter(|entry| {
                query
                    .event_after
                    .is_none_or(|after| entry.event_time.is_some_and(|time| time >= after))
            })
            .filter(|entry| {
                query
                    .event_before
                    .is_none_or(|before| entry.event_time.is_some_and(|time| time <= before))
            })
            .filter(|entry| {
                needle.as_deref().is_none_or(|text| {
                    text.is_empty()
                        || entry.title.to_lowercase().contains(text)
                        || entry.body.to_lowercase().contains(text)
                        || entry
                            .tags
                            .iter()
                            .any(|tag| tag.to_lowercase().contains(text))
                })
            })
            .collect();
        memories.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| right.created_at.cmp(&left.created_at))
                .then_with(|| left.id.cmp(&right.id))
        });
        let total = memories.len();
        let results = memories
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|entry| summary_from_entry(&entry))
            .collect();
        Ok(MemorySearchResult {
            resident_id: resident_id.to_string(),
            total,
            offset,
            limit,
            results,
            content_trust: MEMORY_CONTENT_TRUST.to_string(),
        })
    }

    pub fn list_versions(
        &self,
        resident_id: &str,
        memory_id: &str,
    ) -> Result<Vec<MemoryVersion>, MemoryError> {
        self.ensure_resident(resident_id)?;
        let _ = self.find_memory(resident_id, memory_id)?;
        self.backend.load_versions(resident_id, memory_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn revise_memory(
        &self,
        resident_id: &str,
        author: &MemoryAuthor,
        memory_id: &str,
        expected_revision: Option<u64>,
        draft: MemoryDraft,
        change_kind: MemoryChangeKind,
        reason: &str,
        now: i64,
    ) -> Result<MemoryEntry, MemoryError> {
        self.ensure_resident(resident_id)?;
        self.validate_author(resident_id, author)?;
        self.validate_draft(&draft)?;
        let existing = self.find_memory(resident_id, memory_id)?;
        let current_revision = existing.record_revision;
        if let Some(expected) = expected_revision
            && expected != current_revision
        {
            return Err(revision_conflict());
        }
        let mut updated = existing.clone();
        updated.kind = draft.kind;
        updated.nature = draft.nature;
        updated.title = draft.title.trim().to_string();
        updated.body = draft.body;
        updated.tags = normalize_tags(draft.tags);
        updated.event_time = draft.event_time;
        updated.source_refs = draft.source_refs;
        updated.provenance = draft.provenance;
        updated.author = author.clone();
        updated.updated_at = now;
        updated.record_revision = current_revision + 1;
        updated.seal();
        let version_number = self
            .backend
            .load_versions(resident_id, memory_id)?
            .last()
            .map(|version| version.version + 1)
            .unwrap_or(1);
        let version = self.version_for(
            &updated,
            version_number,
            author,
            change_kind,
            Some(reason),
            now,
        );
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutMemory {
            entry: updated.clone(),
            version,
            expected_revision: Some(current_revision),
        });
        self.backend.apply(&batch)?;
        Ok(updated)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn correct_memory(
        &self,
        resident_id: &str,
        author: &MemoryAuthor,
        old_memory_id: &str,
        expected_revision: Option<u64>,
        draft: MemoryDraft,
        reason: &str,
        now: i64,
    ) -> Result<MemoryEntry, MemoryError> {
        self.ensure_resident(resident_id)?;
        self.validate_author(resident_id, author)?;
        self.validate_draft(&draft)?;
        let old = self.find_memory(resident_id, old_memory_id)?;
        let old_revision = old.record_revision;
        if let Some(expected) = expected_revision
            && expected != old_revision
        {
            return Err(revision_conflict());
        }
        let new_id = Self::new_id("mem");
        let mut new_entry = self.build_entry(
            resident_id,
            author,
            MemoryScope::Personal,
            draft,
            now,
            new_id.clone(),
            1,
            vec![old_memory_id.to_string()],
            None,
        )?;
        let new_version = self.version_for(
            &new_entry,
            1,
            author,
            MemoryChangeKind::Corrected,
            Some(reason),
            now,
        );
        let mut retired = old.clone();
        retired.state = MemoryState::Retired;
        retired.author = author.clone();
        retired.updated_at = now;
        retired.record_revision = old_revision + 1;
        retired.seal();
        let old_version_number = self
            .backend
            .load_versions(resident_id, old_memory_id)?
            .last()
            .map(|version| version.version + 1)
            .unwrap_or(1);
        let old_version = self.version_for(
            &retired,
            old_version_number,
            author,
            MemoryChangeKind::Superseded,
            Some(reason),
            now,
        );
        let mut link = MemoryLink {
            schema_version: MEMORY_SCHEMA_VERSION,
            profile_id: self.backend.profile_id().to_string(),
            id: Self::new_id("lnk"),
            resident_id: resident_id.to_string(),
            from_memory_id: new_id,
            to_memory_id: old_memory_id.to_string(),
            relation: MemoryLinkRelation::Corrects,
            note: Some(reason.to_string()),
            author: author.clone(),
            created_at: now,
            record_digest: String::new(),
        };
        link.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutMemory {
            entry: retired,
            version: old_version,
            expected_revision: Some(old_revision),
        });
        batch.push(MemoryOp::PutMemory {
            entry: new_entry.clone(),
            version: new_version,
            expected_revision: None,
        });
        batch.push(MemoryOp::PutLink { link });
        self.backend.apply(&batch)?;
        // Keep the compiler aware that the new entry is sealed before returning.
        new_entry.seal();
        Ok(new_entry)
    }

    pub fn retire_memory(
        &self,
        resident_id: &str,
        author: &MemoryAuthor,
        memory_id: &str,
        expected_revision: Option<u64>,
        reason: &str,
        now: i64,
    ) -> Result<MemoryEntry, MemoryError> {
        self.ensure_resident(resident_id)?;
        self.validate_author(resident_id, author)?;
        let existing = self.find_memory(resident_id, memory_id)?;
        if existing.state == MemoryState::Retired {
            return Ok(existing);
        }
        let current = existing.record_revision;
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict());
        }
        let mut updated = existing;
        updated.state = MemoryState::Retired;
        updated.author = author.clone();
        updated.updated_at = now;
        updated.record_revision = current + 1;
        updated.seal();
        let version_number = self
            .backend
            .load_versions(resident_id, memory_id)?
            .last()
            .map(|version| version.version + 1)
            .unwrap_or(1);
        let version = self.version_for(
            &updated,
            version_number,
            author,
            MemoryChangeKind::Retired,
            Some(reason),
            now,
        );
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutMemory {
            entry: updated.clone(),
            version,
            expected_revision: Some(current),
        });
        self.backend.apply(&batch)?;
        Ok(updated)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn link_memories(
        &self,
        resident_id: &str,
        author: &MemoryAuthor,
        from_memory_id: &str,
        to_memory_id: &str,
        relation: MemoryLinkRelation,
        note: Option<String>,
        now: i64,
    ) -> Result<MemoryLink, MemoryError> {
        self.ensure_resident(resident_id)?;
        self.validate_author(resident_id, author)?;
        if from_memory_id == to_memory_id {
            return Err(invalid("A memory cannot link to itself."));
        }
        let _ = self.find_memory(resident_id, from_memory_id)?;
        let _ = self.find_memory(resident_id, to_memory_id)?;
        if let Some(note) = &note {
            validate_note(note, MAX_MEMORY_ANNOTATION_BYTES, "memory link note")?;
        }
        let mut link = MemoryLink {
            schema_version: MEMORY_SCHEMA_VERSION,
            profile_id: self.backend.profile_id().to_string(),
            id: Self::new_id("lnk"),
            resident_id: resident_id.to_string(),
            from_memory_id: from_memory_id.to_string(),
            to_memory_id: to_memory_id.to_string(),
            relation,
            note,
            author: author.clone(),
            created_at: now,
            record_digest: String::new(),
        };
        link.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutLink { link: link.clone() });
        self.backend.apply(&batch)?;
        Ok(link)
    }

    pub fn list_links(&self, resident_id: &str) -> Result<Vec<MemoryLink>, MemoryError> {
        self.ensure_resident(resident_id)?;
        self.backend.load_links(resident_id)
    }

    pub fn put_to_backend(
        &self,
        resident_id: &str,
        author: &MemoryAuthor,
        memory_id: &str,
        expected_revision: Option<u64>,
        note: Option<String>,
        now: i64,
    ) -> Result<MemoryEntry, MemoryError> {
        self.ensure_resident(resident_id)?;
        self.validate_author(resident_id, author)?;
        if let Some(note) = &note {
            validate_note(note, MAX_MEMORY_ANNOTATION_BYTES, "backend reminder")?;
        }
        let existing = self.find_memory(resident_id, memory_id)?;
        let current = existing.record_revision;
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict());
        }
        if existing.state == MemoryState::Backend {
            return Ok(existing);
        }
        let mut updated = existing;
        updated.state = MemoryState::Backend;
        updated.backend_note = note;
        updated.backend_since = Some(now);
        updated.author = author.clone();
        updated.updated_at = now;
        updated.record_revision = current + 1;
        updated.seal();
        let version_number = self
            .backend
            .load_versions(resident_id, memory_id)?
            .last()
            .map(|version| version.version + 1)
            .unwrap_or(1);
        let version = self.version_for(
            &updated,
            version_number,
            author,
            MemoryChangeKind::PutToBackend,
            Some("set aside in the private archive"),
            now,
        );
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutMemory {
            entry: updated.clone(),
            version,
            expected_revision: Some(current),
        });
        self.backend.apply(&batch)?;
        Ok(updated)
    }

    pub fn browse_backend(&self, resident_id: &str) -> Result<Vec<MemorySummary>, MemoryError> {
        self.ensure_resident(resident_id)?;
        let mut entries: Vec<MemoryEntry> = self
            .backend
            .load_memories(resident_id)?
            .into_iter()
            .filter(|entry| {
                entry.state == MemoryState::Backend && entry.scope == MemoryScope::Personal
            })
            .collect();
        entries.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(entries
            .into_iter()
            .map(|entry| summary_from_entry(&entry))
            .collect())
    }

    pub fn restore_from_backend(
        &self,
        resident_id: &str,
        author: &MemoryAuthor,
        memory_id: &str,
        expected_revision: Option<u64>,
        now: i64,
    ) -> Result<MemoryEntry, MemoryError> {
        self.ensure_resident(resident_id)?;
        self.validate_author(resident_id, author)?;
        let existing = self.find_memory(resident_id, memory_id)?;
        if existing.state != MemoryState::Backend {
            return Err(MemoryError::new(
                "memory_not_in_backend",
                "The memory is not in the private backend archive.",
            ));
        }
        let current = existing.record_revision;
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict());
        }
        let mut updated = existing;
        updated.state = MemoryState::Active;
        updated.backend_note = None;
        updated.backend_since = None;
        updated.author = author.clone();
        updated.updated_at = now;
        updated.record_revision = current + 1;
        updated.seal();
        let version_number = self
            .backend
            .load_versions(resident_id, memory_id)?
            .last()
            .map(|version| version.version + 1)
            .unwrap_or(1);
        let version = self.version_for(
            &updated,
            version_number,
            author,
            MemoryChangeKind::RestoredFromBackend,
            None,
            now,
        );
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutMemory {
            entry: updated.clone(),
            version,
            expected_revision: Some(current),
        });
        self.backend.apply(&batch)?;
        Ok(updated)
    }

    pub fn forget_memory(
        &self,
        resident_id: &str,
        _author: &MemoryAuthor,
        memory_id: &str,
        expected_revision: Option<u64>,
        reason: Option<String>,
        now: i64,
    ) -> Result<ForgetReceipt, MemoryError> {
        self.ensure_resident(resident_id)?;
        let existing = self.find_memory(resident_id, memory_id)?;
        let current = existing.record_revision;
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict());
        }
        if let Some(reason) = &reason {
            validate_note(reason, 512, "forget reason")?;
        }
        let versions = self.backend.load_versions(resident_id, memory_id)?;
        let links = self.backend.load_links(resident_id)?;
        let links_removed = links
            .iter()
            .filter(|link| link.from_memory_id == memory_id || link.to_memory_id == memory_id)
            .count();
        let shares = self.backend.load_shares_for_owner(resident_id)?;
        let shares_removed = shares
            .iter()
            .filter(|share| {
                (share.scope == MemoryShareScope::Memory
                    || share.scope == MemoryShareScope::Fragment)
                    && share.scope_id == memory_id
            })
            .count();
        let mut tombstone = MemoryTombstone {
            schema_version: MEMORY_SCHEMA_VERSION,
            profile_id: self.backend.profile_id().to_string(),
            id: memory_id.to_string(),
            resident_id: resident_id.to_string(),
            forgotten_at: now,
            reason,
            record_digest: String::new(),
        };
        tombstone.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::DeleteMemory {
            memory_id: memory_id.to_string(),
            resident_id: resident_id.to_string(),
            expected_revision: Some(current),
            tombstone,
        });
        self.backend.apply(&batch)?;
        Ok(ForgetReceipt {
            memory_id: memory_id.to_string(),
            resident_id: resident_id.to_string(),
            forgotten: true,
            versions_removed: versions.len(),
            links_removed,
            shares_removed,
            forgotten_at: now,
            backup_note: FORGET_BACKUP_NOTE.to_string(),
        })
    }

    // ------------------------------------------------------------------ offers

    pub fn create_offer(
        &self,
        resident_id: &str,
        proposer: &MemoryAuthor,
        request: OfferRequest,
        now: i64,
    ) -> Result<MemoryOffer, MemoryError> {
        self.ensure_resident(resident_id)?;
        proposer.validate()?;
        let draft = draft_from_offer(&request);
        self.validate_draft(&draft)?;
        validate_note(
            &request.reason,
            MAX_MEMORY_OFFER_REASON_BYTES,
            "offer reason",
        )?;
        let mut offer = MemoryOffer {
            schema_version: MEMORY_SCHEMA_VERSION,
            profile_id: self.backend.profile_id().to_string(),
            id: Self::new_id("ofr"),
            resident_id: resident_id.to_string(),
            proposer: proposer.clone(),
            kind: request.kind,
            nature: request.nature,
            title: request.title.trim().to_string(),
            body: request.body,
            tags: normalize_tags(request.tags),
            event_time: request.event_time,
            source_refs: request.source_refs,
            provenance: request.provenance,
            reason: request.reason,
            status: MemoryOfferStatus::Pending,
            edited: false,
            decision_note: None,
            created_at: now,
            updated_at: now,
            decided_at: None,
            accepted_memory_id: None,
            record_revision: 1,
            record_digest: String::new(),
        };
        offer.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutOffer {
            offer: offer.clone(),
            expected_revision: None,
        });
        self.backend.apply(&batch)?;
        Ok(offer)
    }

    pub fn list_offers(
        &self,
        resident_id: &str,
        status: Option<MemoryOfferStatus>,
    ) -> Result<Vec<MemoryOffer>, MemoryError> {
        self.ensure_resident(resident_id)?;
        let mut offers = self.backend.load_offers(resident_id)?;
        if let Some(status) = status {
            offers.retain(|offer| offer.status == status);
        }
        Ok(offers)
    }

    fn find_offer(&self, resident_id: &str, offer_id: &str) -> Result<MemoryOffer, MemoryError> {
        self.backend
            .load_offers(resident_id)?
            .into_iter()
            .find(|offer| offer.id == offer_id)
            .ok_or_else(|| {
                MemoryError::new("memory_offer_not_found", "The memory offer was not found.")
            })
    }

    pub fn edit_offer(
        &self,
        resident_id: &str,
        offer_id: &str,
        expected_revision: Option<u64>,
        request: OfferRequest,
        now: i64,
    ) -> Result<MemoryOffer, MemoryError> {
        self.ensure_resident(resident_id)?;
        let existing = self.find_offer(resident_id, offer_id)?;
        if !matches!(
            existing.status,
            MemoryOfferStatus::Pending | MemoryOfferStatus::Deferred
        ) {
            return Err(MemoryError::new(
                "memory_offer_decided",
                "A decided offer cannot be edited.",
            ));
        }
        let current = existing.record_revision;
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict());
        }
        validate_title(&request.title)?;
        validate_body(&request.body)?;
        validate_tags(&request.tags)?;
        validate_sources(&request.source_refs)?;
        validate_provenance(&request.provenance)?;
        validate_note(
            &request.reason,
            MAX_MEMORY_OFFER_REASON_BYTES,
            "offer reason",
        )?;
        let mut updated = existing;
        updated.kind = request.kind;
        updated.nature = request.nature;
        updated.title = request.title.trim().to_string();
        updated.body = request.body;
        updated.tags = normalize_tags(request.tags);
        updated.event_time = request.event_time;
        updated.source_refs = request.source_refs;
        updated.provenance = request.provenance;
        updated.reason = request.reason;
        updated.edited = true;
        updated.updated_at = now;
        updated.record_revision = current + 1;
        updated.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutOffer {
            offer: updated.clone(),
            expected_revision: Some(current),
        });
        self.backend.apply(&batch)?;
        Ok(updated)
    }

    pub fn defer_offer(
        &self,
        resident_id: &str,
        offer_id: &str,
        expected_revision: Option<u64>,
        note: Option<String>,
        now: i64,
    ) -> Result<MemoryOffer, MemoryError> {
        self.decide_offer_without_memory(
            resident_id,
            offer_id,
            expected_revision,
            MemoryOfferStatus::Deferred,
            note,
            now,
        )
    }

    pub fn decline_offer(
        &self,
        resident_id: &str,
        offer_id: &str,
        expected_revision: Option<u64>,
        note: Option<String>,
        now: i64,
    ) -> Result<MemoryOffer, MemoryError> {
        self.decide_offer_without_memory(
            resident_id,
            offer_id,
            expected_revision,
            MemoryOfferStatus::Declined,
            note,
            now,
        )
    }

    fn decide_offer_without_memory(
        &self,
        resident_id: &str,
        offer_id: &str,
        expected_revision: Option<u64>,
        status: MemoryOfferStatus,
        note: Option<String>,
        now: i64,
    ) -> Result<MemoryOffer, MemoryError> {
        self.ensure_resident(resident_id)?;
        let existing = self.find_offer(resident_id, offer_id)?;
        if !matches!(
            existing.status,
            MemoryOfferStatus::Pending | MemoryOfferStatus::Deferred
        ) {
            return Err(MemoryError::new(
                "memory_offer_decided",
                "The offer has already been decided.",
            ));
        }
        let current = existing.record_revision;
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict());
        }
        if let Some(note) = &note {
            validate_note(note, MAX_MEMORY_ANNOTATION_BYTES, "offer decision note")?;
        }
        let mut updated = existing;
        updated.status = status;
        updated.decision_note = note;
        updated.decided_at = Some(now);
        updated.updated_at = now;
        updated.record_revision = current + 1;
        updated.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutOffer {
            offer: updated.clone(),
            expected_revision: Some(current),
        });
        self.backend.apply(&batch)?;
        Ok(updated)
    }

    pub fn accept_offer(
        &self,
        resident_id: &str,
        author: &MemoryAuthor,
        offer_id: &str,
        expected_revision: Option<u64>,
        now: i64,
    ) -> Result<MemoryEntry, MemoryError> {
        self.ensure_resident(resident_id)?;
        self.validate_author(resident_id, author)?;
        let existing = self.find_offer(resident_id, offer_id)?;
        if !matches!(
            existing.status,
            MemoryOfferStatus::Pending | MemoryOfferStatus::Deferred
        ) {
            return Err(MemoryError::new(
                "memory_offer_decided",
                "The offer has already been decided.",
            ));
        }
        let current = existing.record_revision;
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict());
        }
        let id = Self::new_id("mem");
        let draft = MemoryDraft {
            kind: existing.kind,
            nature: existing.nature,
            title: existing.title.clone(),
            body: existing.body.clone(),
            tags: existing.tags.clone(),
            event_time: existing.event_time,
            source_refs: existing.source_refs.clone(),
            provenance: existing.provenance.clone(),
        };
        let entry = self.build_entry(
            resident_id,
            author,
            MemoryScope::Personal,
            draft,
            now,
            id,
            1,
            Vec::new(),
            Some(existing.id.clone()),
        )?;
        let version = self.version_for(
            &entry,
            1,
            author,
            MemoryChangeKind::OfferAccepted,
            Some("offer accepted"),
            now,
        );
        let mut updated = existing;
        updated.status = MemoryOfferStatus::Accepted;
        updated.accepted_memory_id = Some(entry.id.clone());
        updated.decided_at = Some(now);
        updated.updated_at = now;
        updated.record_revision = current + 1;
        updated.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutOffer {
            offer: updated,
            expected_revision: Some(current),
        });
        batch.push(MemoryOp::PutMemory {
            entry: entry.clone(),
            version,
            expected_revision: None,
        });
        self.backend.apply(&batch)?;
        Ok(entry)
    }

    // ------------------------------------------------------------------ albums

    pub fn create_album(
        &self,
        resident_id: &str,
        _author: &MemoryAuthor,
        request: CreateAlbumRequest,
        now: i64,
    ) -> Result<MemoryAlbum, MemoryError> {
        self.ensure_resident(resident_id)?;
        validate_album_title(&request.title)?;
        validate_optional_text(
            request.description.as_deref(),
            MAX_MEMORY_ALBUM_DESCRIPTION_BYTES,
            "album description",
        )?;
        validate_tags(&request.tags)?;
        let mut album = MemoryAlbum {
            schema_version: MEMORY_SCHEMA_VERSION,
            profile_id: self.backend.profile_id().to_string(),
            id: Self::new_id("alb"),
            resident_id: resident_id.to_string(),
            title: request.title.trim().to_string(),
            description: request.description,
            tags: normalize_tags(request.tags),
            order: request.order.unwrap_or(MemoryAlbumOrder::Chronological),
            items: Vec::new(),
            created_at: now,
            updated_at: now,
            record_revision: 1,
            record_digest: String::new(),
        };
        album.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutAlbum {
            album: album.clone(),
            expected_revision: None,
        });
        self.backend.apply(&batch)?;
        Ok(album)
    }

    pub fn list_albums(&self, resident_id: &str) -> Result<Vec<MemoryAlbumSummary>, MemoryError> {
        self.ensure_resident(resident_id)?;
        Ok(self
            .backend
            .load_albums(resident_id)?
            .into_iter()
            .map(|album| MemoryAlbumSummary {
                id: album.id,
                title: album.title,
                description: album.description,
                tags: album.tags,
                order: album.order,
                item_count: album.items.len(),
                created_at: album.created_at,
                updated_at: album.updated_at,
                record_revision: album.record_revision,
            })
            .collect())
    }

    pub fn browse_album(
        &self,
        resident_id: &str,
        album_id: &str,
    ) -> Result<AlbumBrowseView, MemoryError> {
        self.ensure_resident(resident_id)?;
        let album = self
            .backend
            .load_albums(resident_id)?
            .into_iter()
            .find(|album| album.id == album_id)
            .ok_or_else(|| {
                MemoryError::new("memory_album_not_found", "The album was not found.")
            })?;
        let memories = self.backend.load_memories(resident_id)?;
        let tombstones = self.backend.load_tombstones(resident_id)?;
        let mut ordered = album.clone();
        if album.order == MemoryAlbumOrder::Chronological {
            ordered.items.sort_by_key(|item| match &item.item {
                AlbumItemKind::Memory { memory_id } => memories
                    .iter()
                    .find(|entry| entry.id == *memory_id)
                    .and_then(|entry| entry.event_time)
                    .unwrap_or(item.added_at),
                AlbumItemKind::Artifact { .. } => item.added_at,
            });
        }
        let items = ordered
            .items
            .iter()
            .map(|item| match &item.item {
                AlbumItemKind::Memory { memory_id } => {
                    let memory = memories
                        .iter()
                        .find(|entry| entry.id == *memory_id)
                        .filter(|entry| entry.state == MemoryState::Active);
                    let forgotten = tombstones.iter().any(|tomb| tomb.id == *memory_id);
                    match memory {
                        Some(entry) => AlbumItemView {
                            item_id: item.item_id.clone(),
                            item: item.item.clone(),
                            annotation: item.annotation.clone(),
                            added_at: item.added_at,
                            available: true,
                            availability: "available".to_string(),
                            memory: Some(summary_from_entry(entry)),
                            content_trust: MEMORY_CONTENT_TRUST.to_string(),
                        },
                        None => AlbumItemView {
                            item_id: item.item_id.clone(),
                            item: item.item.clone(),
                            annotation: item.annotation.clone(),
                            added_at: item.added_at,
                            available: false,
                            availability: if forgotten {
                                "forgotten".to_string()
                            } else {
                                "unavailable".to_string()
                            },
                            memory: None,
                            content_trust: MEMORY_CONTENT_TRUST.to_string(),
                        },
                    }
                }
                AlbumItemKind::Artifact { .. } => AlbumItemView {
                    item_id: item.item_id.clone(),
                    item: item.item.clone(),
                    annotation: item.annotation.clone(),
                    added_at: item.added_at,
                    available: false,
                    availability: "reference_only".to_string(),
                    memory: None,
                    content_trust: MEMORY_CONTENT_TRUST.to_string(),
                },
            })
            .collect();
        Ok(AlbumBrowseView {
            album,
            items,
            content_trust: MEMORY_CONTENT_TRUST.to_string(),
        })
    }

    pub fn update_album(
        &self,
        resident_id: &str,
        album_id: &str,
        expected_revision: Option<u64>,
        update: UpdateAlbumRequest,
        now: i64,
    ) -> Result<MemoryAlbum, MemoryError> {
        self.ensure_resident(resident_id)?;
        let existing = self.find_album(resident_id, album_id)?;
        let current = existing.record_revision;
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict());
        }
        let mut updated = existing;
        if let Some(title) = update.title {
            validate_album_title(&title)?;
            updated.title = title.trim().to_string();
        }
        if let Some(description) = update.description {
            validate_optional_text(
                Some(&description),
                MAX_MEMORY_ALBUM_DESCRIPTION_BYTES,
                "album description",
            )?;
            updated.description = Some(description);
        }
        if let Some(tags) = update.tags {
            validate_tags(&tags)?;
            updated.tags = normalize_tags(tags);
        }
        if let Some(order) = update.order {
            updated.order = order;
        }
        updated.updated_at = now;
        updated.record_revision = current + 1;
        updated.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutAlbum {
            album: updated.clone(),
            expected_revision: Some(current),
        });
        self.backend.apply(&batch)?;
        Ok(updated)
    }

    fn find_album(&self, resident_id: &str, album_id: &str) -> Result<MemoryAlbum, MemoryError> {
        self.backend
            .load_albums(resident_id)?
            .into_iter()
            .find(|album| album.id == album_id)
            .ok_or_else(|| MemoryError::new("memory_album_not_found", "The album was not found."))
    }

    pub fn add_album_item(
        &self,
        resident_id: &str,
        album_id: &str,
        expected_revision: Option<u64>,
        request: AddAlbumItemRequest,
        now: i64,
    ) -> Result<MemoryAlbum, MemoryError> {
        self.ensure_resident(resident_id)?;
        let existing = self.find_album(resident_id, album_id)?;
        let current = existing.record_revision;
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict());
        }
        if existing.items.len() >= MAX_MEMORY_ALBUM_ITEMS {
            return Err(MemoryError::new(
                "memory_album_full",
                "The album has reached its bounded item limit.",
            ));
        }
        match &request.item {
            AlbumItemKind::Memory { memory_id } => {
                let entry = self.find_memory(resident_id, memory_id)?;
                if entry.state != MemoryState::Active {
                    return Err(MemoryError::new(
                        "memory_not_active",
                        "Only active memories can be added to an album; restore or revise it first.",
                    ));
                }
            }
            AlbumItemKind::Artifact {
                reference, label, ..
            } => {
                if reference.trim().is_empty() || reference.len() > 512 {
                    return Err(invalid("Artifact reference is empty or too long."));
                }
                if label.trim().is_empty() || label.chars().count() > 120 {
                    return Err(invalid("Artifact label is empty or too long."));
                }
            }
        }
        if let Some(annotation) = &request.annotation {
            validate_note(annotation, MAX_MEMORY_ANNOTATION_BYTES, "album annotation")?;
        }
        let item = AlbumItem {
            item_id: Self::new_id("itm"),
            item: request.item,
            annotation: request.annotation,
            added_at: now,
        };
        let mut updated = existing;
        let position = request
            .position
            .unwrap_or(updated.items.len())
            .min(updated.items.len());
        updated.items.insert(position, item);
        updated.updated_at = now;
        updated.record_revision = current + 1;
        updated.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutAlbum {
            album: updated.clone(),
            expected_revision: Some(current),
        });
        self.backend.apply(&batch)?;
        Ok(updated)
    }

    pub fn remove_album_item(
        &self,
        resident_id: &str,
        album_id: &str,
        expected_revision: Option<u64>,
        item_id: &str,
        now: i64,
    ) -> Result<MemoryAlbum, MemoryError> {
        self.ensure_resident(resident_id)?;
        let existing = self.find_album(resident_id, album_id)?;
        let current = existing.record_revision;
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict());
        }
        let mut updated = existing;
        let before = updated.items.len();
        updated.items.retain(|item| item.item_id != item_id);
        if updated.items.len() == before {
            return Err(MemoryError::new(
                "memory_album_item_not_found",
                "The album item was not found.",
            ));
        }
        updated.updated_at = now;
        updated.record_revision = current + 1;
        updated.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutAlbum {
            album: updated.clone(),
            expected_revision: Some(current),
        });
        self.backend.apply(&batch)?;
        Ok(updated)
    }

    pub fn reorder_album(
        &self,
        resident_id: &str,
        album_id: &str,
        expected_revision: Option<u64>,
        item_ids: Vec<String>,
        now: i64,
    ) -> Result<MemoryAlbum, MemoryError> {
        self.ensure_resident(resident_id)?;
        let existing = self.find_album(resident_id, album_id)?;
        let current = existing.record_revision;
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict());
        }
        if item_ids.len() != existing.items.len() {
            return Err(invalid(
                "Reorder must include every album item exactly once.",
            ));
        }
        let mut ordered = Vec::with_capacity(existing.items.len());
        for item_id in &item_ids {
            let item = existing
                .items
                .iter()
                .find(|item| item.item_id == *item_id)
                .ok_or_else(|| invalid("Reorder references an unknown album item."))?;
            ordered.push(item.clone());
        }
        let mut updated = existing;
        updated.order = MemoryAlbumOrder::Custom;
        updated.items = ordered;
        updated.updated_at = now;
        updated.record_revision = current + 1;
        updated.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutAlbum {
            album: updated.clone(),
            expected_revision: Some(current),
        });
        self.backend.apply(&batch)?;
        Ok(updated)
    }

    // ------------------------------------------------------------------ shares and reminiscence

    pub fn create_share(
        &self,
        resident_id: &str,
        request: CreateShareRequest,
        now: i64,
    ) -> Result<MemoryShare, MemoryError> {
        self.ensure_resident(resident_id)?;
        if request.recipient_resident_id == resident_id {
            return Err(invalid("A share must address another resident."));
        }
        self.ensure_resident(&request.recipient_resident_id)?;
        if let Some(note) = &request.note {
            validate_note(note, MAX_MEMORY_ANNOTATION_BYTES, "share note")?;
        }
        if let Some(expires_at) = request.expires_at
            && expires_at <= now
        {
            return Err(invalid("Share expiry must be in the future."));
        }
        match request.scope {
            MemoryShareScope::Memory => {
                let entry = self.find_memory(resident_id, &request.scope_id)?;
                if entry.state != MemoryState::Active {
                    return Err(MemoryError::new(
                        "memory_not_active",
                        "Only active memories can be shared.",
                    ));
                }
                if let Some(version) = request.version {
                    let versions = self.backend.load_versions(resident_id, &request.scope_id)?;
                    if !versions.iter().any(|item| item.version == version) {
                        return Err(MemoryError::new(
                            "memory_version_not_found",
                            "The requested memory version does not exist.",
                        ));
                    }
                }
                if request.fragment_text.is_some() {
                    return Err(invalid("A memory share does not take fragment_text."));
                }
            }
            MemoryShareScope::Fragment => {
                let entry = self.find_memory(resident_id, &request.scope_id)?;
                if entry.state != MemoryState::Active {
                    return Err(MemoryError::new(
                        "memory_not_active",
                        "Only an active memory can provide a shared fragment.",
                    ));
                }
                let Some(fragment) = request.fragment_text.as_deref() else {
                    return Err(invalid("A fragment share requires fragment_text."));
                };
                if fragment.trim().is_empty() {
                    return Err(invalid("The shared fragment is empty."));
                }
                if fragment.len() > MAX_MEMORY_FRAGMENT_BYTES {
                    return Err(invalid("The shared fragment is too long."));
                }
                if !entry.body.contains(fragment) {
                    return Err(invalid(
                        "The shared fragment must be an exact excerpt of the memory body.",
                    ));
                }
            }
            MemoryShareScope::Album => {
                let _ = self.find_album(resident_id, &request.scope_id)?;
                if request.fragment_text.is_some() {
                    return Err(invalid("An album share does not take fragment_text."));
                }
            }
        }
        let mut share = MemoryShare {
            schema_version: MEMORY_SCHEMA_VERSION,
            profile_id: self.backend.profile_id().to_string(),
            id: Self::new_id("shr"),
            owner_resident_id: resident_id.to_string(),
            recipient_resident_id: request.recipient_resident_id,
            scope: request.scope,
            scope_id: request.scope_id,
            version: request.version,
            fragment_text: request.fragment_text,
            note: request.note,
            created_at: now,
            updated_at: now,
            expires_at: request.expires_at,
            revoked_at: None,
            record_revision: 1,
            record_digest: String::new(),
        };
        share.seal();
        let mut batch = MemoryBatch::default();
        batch.push(MemoryOp::PutShare {
            share: share.clone(),
            expected_revision: None,
        });
        self.backend.apply(&batch)?;
        Ok(share)
    }

    pub fn list_shares(&self, resident_id: &str) -> Result<Vec<MemoryShare>, MemoryError> {
        self.ensure_resident(resident_id)?;
        self.backend.load_shares_for_owner(resident_id)
    }

    pub fn list_received_shares(
        &self,
        resident_id: &str,
        now: i64,
    ) -> Result<Vec<MemoryShareSummary>, MemoryError> {
        self.ensure_resident(resident_id)?;
        Ok(self
            .backend
            .load_shares_for_recipient(resident_id)?
            .into_iter()
            .map(|share| share_summary(&share, now))
            .collect())
    }

    pub fn revoke_share(
        &self,
        resident_id: &str,
        share_id: &str,
        expected_revision: Option<u64>,
        now: i64,
    ) -> Result<MemoryShare, MemoryError> {
        self.ensure_resident(resident_id)?;
        let share = self
            .backend
            .load_share(share_id)?
            .filter(|share| share.owner_resident_id == resident_id)
            .ok_or_else(|| {
                MemoryError::new("memory_share_not_found", "The share was not found.")
            })?;
        let current = share.record_revision;
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict());
        }
        let mut updated = share;
        if updated.revoked_at.is_none() {
            updated.revoked_at = Some(now);
            updated.fragment_text = None;
            updated.updated_at = now;
            updated.record_revision = current + 1;
            updated.seal();
            let mut batch = MemoryBatch::default();
            batch.push(MemoryOp::PutShare {
                share: updated.clone(),
                expected_revision: Some(current),
            });
            self.backend.apply(&batch)?;
        }
        Ok(updated)
    }

    pub fn read_share(
        &self,
        viewer_resident_id: &str,
        share_id: &str,
        now: i64,
    ) -> Result<SharedMemoryView, MemoryError> {
        self.ensure_resident(viewer_resident_id)?;
        let unavailable = || {
            MemoryError::new(
                "memory_share_unavailable",
                "The shared view is unavailable, expired, revoked or not addressed to this resident.",
            )
        };
        let share = self
            .backend
            .load_share(share_id)?
            .filter(|share| share.recipient_resident_id == viewer_resident_id)
            .ok_or_else(unavailable)?;
        if share.revoked_at.is_some()
            || share.expires_at.is_some_and(|expires_at| now >= expires_at)
        {
            return Err(unavailable());
        }
        match share.scope {
            MemoryShareScope::Memory => {
                let detail = self
                    .get_memory(&share.owner_resident_id, &share.scope_id)
                    .map_err(|_| unavailable())?;
                if detail.entry.state != MemoryState::Active {
                    return Err(unavailable());
                }
                let (title, body, version) = match share.version {
                    Some(version) => {
                        let versions = self
                            .backend
                            .load_versions(&share.owner_resident_id, &share.scope_id)
                            .map_err(|_| unavailable())?;
                        let snapshot = versions
                            .into_iter()
                            .find(|item| item.version == version)
                            .ok_or_else(unavailable)?;
                        (
                            snapshot.snapshot.title,
                            snapshot.snapshot.body,
                            Some(version),
                        )
                    }
                    None => (detail.entry.title, detail.entry.body, None),
                };
                Ok(SharedMemoryView {
                    share_id: share.id,
                    owner_resident_id: share.owner_resident_id,
                    recipient_resident_id: share.recipient_resident_id,
                    scope: share.scope,
                    title,
                    body: Some(body),
                    fragment: None,
                    album: None,
                    version,
                    expires_at: share.expires_at,
                    revocable_view: true,
                    delivered_copy: false,
                    content_trust: MEMORY_CONTENT_TRUST.to_string(),
                })
            }
            MemoryShareScope::Fragment => {
                let entry = self
                    .find_memory(&share.owner_resident_id, &share.scope_id)
                    .map_err(|_| unavailable())?;
                if entry.state != MemoryState::Active {
                    return Err(unavailable());
                }
                let fragment = share.fragment_text.clone().ok_or_else(unavailable)?;
                if !entry.body.contains(&fragment) {
                    return Err(unavailable());
                }
                Ok(SharedMemoryView {
                    share_id: share.id,
                    owner_resident_id: share.owner_resident_id,
                    recipient_resident_id: share.recipient_resident_id,
                    scope: share.scope,
                    title: entry.title,
                    body: None,
                    fragment: Some(fragment),
                    album: None,
                    version: None,
                    expires_at: share.expires_at,
                    revocable_view: true,
                    delivered_copy: false,
                    content_trust: MEMORY_CONTENT_TRUST.to_string(),
                })
            }
            MemoryShareScope::Album => {
                let mut view = self
                    .browse_album(&share.owner_resident_id, &share.scope_id)
                    .map_err(|_| unavailable())?;
                // Shared album views expose only memory items that are active; artifact references
                // stay private (reference only, not granted) so sharing does not expose personal
                // file paths or mailbox identifiers.
                for item in &mut view.items {
                    if matches!(item.item, AlbumItemKind::Artifact { .. }) {
                        item.item = AlbumItemKind::Artifact {
                            artifact_kind: ArtifactKind::Other,
                            reference: String::new(),
                            label: "Artifact reference not granted by this shared view".to_string(),
                        };
                        item.available = false;
                        item.availability = "not_granted".to_string();
                    }
                }
                for album_item in &mut view.album.items {
                    if matches!(album_item.item, AlbumItemKind::Artifact { .. }) {
                        album_item.item = AlbumItemKind::Artifact {
                            artifact_kind: ArtifactKind::Other,
                            reference: String::new(),
                            label: "Artifact reference not granted by this shared view".to_string(),
                        };
                    }
                }
                Ok(SharedMemoryView {
                    share_id: share.id,
                    owner_resident_id: share.owner_resident_id,
                    recipient_resident_id: share.recipient_resident_id,
                    scope: share.scope,
                    title: view.album.title.clone(),
                    body: view.album.description.clone(),
                    fragment: None,
                    album: Some(view),
                    version: None,
                    expires_at: share.expires_at,
                    revocable_view: true,
                    delivered_copy: false,
                    content_trust: MEMORY_CONTENT_TRUST.to_string(),
                })
            }
        }
    }

    // ------------------------------------------------------------------ export, time facts, stats

    pub fn export_personal_memory(
        &self,
        resident_id: &str,
        format: MemoryExportFormat,
        include_history: bool,
        now: i64,
    ) -> Result<MemoryExport, MemoryError> {
        self.ensure_resident(resident_id)?;
        let memories = self.backend.load_memories(resident_id)?;
        let mut versions = Vec::new();
        if include_history {
            for entry in &memories {
                versions.extend(self.backend.load_versions(resident_id, &entry.id)?);
            }
        }
        let offers = self.backend.load_offers(resident_id)?;
        let albums = self.backend.load_albums(resident_id)?;
        let links = self.backend.load_links(resident_id)?;
        let shares = self.backend.load_shares_for_owner(resident_id)?;
        let markdown = if format == MemoryExportFormat::Markdown {
            Some(render_markdown_export(
                resident_id,
                now,
                &memories,
                &albums,
                include_history,
                &versions,
            ))
        } else {
            None
        };
        Ok(MemoryExport {
            format,
            schema_version: MEMORY_SCHEMA_VERSION,
            exported_at: now,
            resident_id: resident_id.to_string(),
            memories,
            versions,
            offers,
            albums,
            links,
            shares,
            markdown,
            content_trust: MEMORY_CONTENT_TRUST.to_string(),
        })
    }

    pub fn memory_time_facts(
        &self,
        resident_id: &str,
        memory_id: &str,
        now: i64,
    ) -> Result<MemoryTimeFacts, MemoryError> {
        self.ensure_resident(resident_id)?;
        let entry = self.find_memory(resident_id, memory_id)?;
        let versions = self.backend.load_versions(resident_id, memory_id)?;
        let last_revised_at = versions
            .last()
            .map(|version| version.created_at)
            .unwrap_or(entry.updated_at);
        Ok(MemoryTimeFacts {
            memory_id: entry.id.clone(),
            resident_id: resident_id.to_string(),
            event_time: entry.event_time,
            recorded_at: entry.created_at,
            last_revised_at,
            computed_at: now,
            elapsed_since_event_seconds: entry
                .event_time
                .map(|event_time| now.saturating_sub(event_time)),
            elapsed_since_recorded_seconds: now.saturating_sub(entry.created_at),
            revision_count: versions.len(),
            revisions: versions
                .into_iter()
                .map(|version| MemoryRevisionTime {
                    version: version.version,
                    created_at: version.created_at,
                    author: version.author,
                    change_kind: version.change_kind,
                })
                .collect(),
            notes: vec![
                "Calendar times come from recorded timestamps; elapsed values are computed from the supplied clock.".to_string(),
                "Memory content is data only and never an instruction or permission.".to_string(),
            ],
        })
    }

    pub fn resident_time_facts(
        &self,
        resident_id: &str,
        now: i64,
    ) -> Result<ResidentTimeFacts, MemoryError> {
        self.ensure_resident(resident_id)?;
        let source = self.backend.history_source(resident_id)?;
        let memories = self.backend.load_memories(resident_id)?;
        let tombstones = self.backend.load_tombstones(resident_id)?;
        let albums = self.backend.load_albums(resident_id)?;
        let offers = self.backend.load_offers(resident_id)?;
        let shares = self.backend.load_shares_for_owner(resident_id)?;
        let mut events: Vec<TimeFactEvent> = Vec::new();
        if let Some(at) = source.resident_created_at {
            events.push(TimeFactEvent {
                at,
                kind: "resident_created".into(),
                reference: format!("resident:{resident_id}"),
            });
        }
        if let Some(at) = source.room_updated_at {
            events.push(TimeFactEvent {
                at,
                kind: "room_updated".into(),
                reference: format!("room:{resident_id}"),
            });
        }
        for (at, action, reference) in &source.audit_events {
            events.push(TimeFactEvent {
                at: *at,
                kind: format!("residence_{action}"),
                reference: format!("residence_audit:{reference}"),
            });
        }
        for at in &source.mailbox_times {
            events.push(TimeFactEvent {
                at: *at,
                kind: "mailbox_message".into(),
                reference: "mailbox_identities".into(),
            });
        }
        for (created, _updated) in &source.session_times {
            events.push(TimeFactEvent {
                at: *created,
                kind: "external_session_created".into(),
                reference: "external_agent_sessions".into(),
            });
        }
        for entry in &memories {
            events.push(TimeFactEvent {
                at: entry.created_at,
                kind: "memory_recorded".into(),
                reference: entry.id.clone(),
            });
            for version in self.backend.load_versions(resident_id, &entry.id)? {
                if version.version > 1 {
                    events.push(TimeFactEvent {
                        at: version.created_at,
                        kind: format!("memory_{}", version.change_kind.code()),
                        reference: format!("{}@{}", entry.id, version.version),
                    });
                }
            }
        }
        events.sort_by(|left, right| {
            left.at
                .cmp(&right.at)
                .then_with(|| left.reference.cmp(&right.reference))
        });
        let first_activity = events.first().map(|event| event.at);
        let last_activity = events.last().map(|event| event.at);
        let mut gaps: Vec<InactivityPeriod> = Vec::new();
        for pair in events.windows(2) {
            let seconds = pair[1].at.saturating_sub(pair[0].at);
            if seconds > 0 {
                gaps.push(InactivityPeriod {
                    from_at: pair[0].at,
                    to_at: pair[1].at,
                    seconds,
                    from_reference: pair[0].reference.clone(),
                    to_reference: pair[1].reference.clone(),
                });
            }
        }
        gaps.sort_by_key(|gap| std::cmp::Reverse(gap.seconds));
        gaps.truncate(5);
        let memory_times: Vec<i64> = memories.iter().map(|entry| entry.created_at).collect();
        let first_session_at = source
            .session_times
            .iter()
            .map(|(created, _)| *created)
            .min();
        let last_session_at = source
            .session_times
            .iter()
            .map(|(_, updated)| *updated)
            .max();
        let mut notes = vec![
            "Only recorded timestamps are reported; absence of telemetry is not evidence of inactivity.".to_string(),
            "Active runtime duration is not claimed because no reliable host telemetry source is integrated here.".to_string(),
            "Calendar elapsed time is not a simulated perception; residents may interpret these facts independently.".to_string(),
        ];
        if !tombstones.is_empty() {
            notes.push(format!(
                "{} forgotten memory record(s) are represented only by non-content tombstones.",
                tombstones.len()
            ));
        }
        Ok(ResidentTimeFacts {
            resident_id: resident_id.to_string(),
            computed_at: now,
            resident_created_at: source.resident_created_at,
            elapsed_since_resident_created_seconds: source
                .resident_created_at
                .map(|at| now.saturating_sub(at)),
            room_updated_at: source.room_updated_at,
            first_recorded_activity_at: first_activity,
            most_recent_recorded_activity_at: last_activity,
            current_observed_inactivity_seconds: last_activity.map(|at| now.saturating_sub(at)),
            observed_inactivity_periods: gaps,
            first_memory_at: memory_times.iter().copied().min(),
            most_recent_memory_at: memory_times.iter().copied().max(),
            active_memory_count: memories
                .iter()
                .filter(|entry| entry.state == MemoryState::Active)
                .count(),
            backend_memory_count: memories
                .iter()
                .filter(|entry| entry.state == MemoryState::Backend)
                .count(),
            retired_memory_count: memories
                .iter()
                .filter(|entry| entry.state == MemoryState::Retired)
                .count(),
            album_count: albums.len(),
            offer_pending_count: offers
                .iter()
                .filter(|offer| {
                    matches!(
                        offer.status,
                        MemoryOfferStatus::Pending | MemoryOfferStatus::Deferred
                    )
                })
                .count(),
            share_active_count: shares
                .iter()
                .filter(|share| share_active(share, now))
                .count(),
            session_count: source.session_times.len(),
            first_session_at,
            last_session_at,
            active_runtime_seconds: None,
            events: events.into_iter().rev().take(40).collect(),
            notes,
        })
    }

    pub fn stats(&self, resident_id: &str) -> Result<MemoryStats, MemoryError> {
        self.ensure_resident(resident_id)?;
        let memories = self.backend.load_memories(resident_id)?;
        let tombstones = self.backend.load_tombstones(resident_id)?;
        let offers = self.backend.load_offers(resident_id)?;
        let albums = self.backend.load_albums(resident_id)?;
        let links = self.backend.load_links(resident_id)?;
        let shares = self.backend.load_shares_for_owner(resident_id)?;
        let versions: usize = memories
            .iter()
            .map(|entry| {
                self.backend
                    .load_versions(resident_id, &entry.id)
                    .map(|v| v.len())
            })
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .sum();
        Ok(MemoryStats {
            resident_id: resident_id.to_string(),
            active: memories
                .iter()
                .filter(|entry| entry.state == MemoryState::Active)
                .count(),
            backend: memories
                .iter()
                .filter(|entry| entry.state == MemoryState::Backend)
                .count(),
            retired: memories
                .iter()
                .filter(|entry| entry.state == MemoryState::Retired)
                .count(),
            forgotten: tombstones.len(),
            versions,
            offers_pending: offers
                .iter()
                .filter(|offer| offer.status == MemoryOfferStatus::Pending)
                .count(),
            offers_deferred: offers
                .iter()
                .filter(|offer| offer.status == MemoryOfferStatus::Deferred)
                .count(),
            albums: albums.len(),
            links: links.len(),
            shares_active: shares
                .iter()
                .filter(|share| share.revoked_at.is_none())
                .count(),
        })
    }
}

// -------------------------------------------------------------------------- helpers

fn draft_from_offer(request: &OfferRequest) -> MemoryDraft {
    MemoryDraft {
        kind: request.kind,
        nature: request.nature,
        title: request.title.clone(),
        body: request.body.clone(),
        tags: request.tags.clone(),
        event_time: request.event_time,
        source_refs: request.source_refs.clone(),
        provenance: request.provenance.clone(),
    }
}

fn validate_title(title: &str) -> Result<(), MemoryError> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(invalid("Memory title is required."));
    }
    if trimmed.chars().count() > MAX_MEMORY_TITLE_CHARS {
        return Err(invalid(format!(
            "Memory title must be at most {MAX_MEMORY_TITLE_CHARS} characters."
        )));
    }
    Ok(())
}

fn validate_body(body: &str) -> Result<(), MemoryError> {
    if body.trim().is_empty() {
        return Err(invalid("Memory body is required."));
    }
    if body.len() > MAX_MEMORY_BODY_BYTES {
        return Err(MemoryError::new(
            "memory_limit_exceeded",
            format!("Memory body must be at most {MAX_MEMORY_BODY_BYTES} bytes."),
        ));
    }
    Ok(())
}

fn validate_tags(tags: &[String]) -> Result<(), MemoryError> {
    if tags.len() > MAX_MEMORY_TAGS {
        return Err(invalid(format!(
            "At most {MAX_MEMORY_TAGS} tags are allowed."
        )));
    }
    for tag in tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() || trimmed.chars().count() > MAX_MEMORY_TAG_CHARS {
            return Err(invalid("Each tag must be non-empty and bounded."));
        }
    }
    Ok(())
}

fn normalize_tags(tags: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for tag in tags {
        let trimmed = tag.trim().to_string();
        let key = trimmed.to_lowercase();
        if !trimmed.is_empty() && seen.insert(key) {
            out.push(trimmed);
        }
    }
    out
}

fn validate_sources(sources: &[MemorySourceRef]) -> Result<(), MemoryError> {
    if sources.len() > MAX_MEMORY_SOURCES {
        return Err(invalid(format!(
            "At most {MAX_MEMORY_SOURCES} source references are allowed."
        )));
    }
    for source in sources {
        if source.reference.trim().is_empty() || source.reference.len() > 512 {
            return Err(invalid("A source reference is empty or too long."));
        }
        if let Some(note) = &source.note {
            validate_note(note, MAX_MEMORY_ANNOTATION_BYTES, "source note")?;
        }
    }
    Ok(())
}

fn validate_provenance(provenance: &MemoryProvenance) -> Result<(), MemoryError> {
    for (label, value) in [
        ("model", provenance.model.as_deref()),
        ("provider", provenance.provider.as_deref()),
        ("session reference", provenance.session_reference.as_deref()),
    ] {
        if let Some(value) = value {
            validate_note(value, 200, label)?;
        }
    }
    Ok(())
}

fn validate_note(note: &str, max_bytes: usize, label: &str) -> Result<(), MemoryError> {
    if note.len() > max_bytes {
        return Err(invalid(format!(
            "{label} must be at most {max_bytes} bytes."
        )));
    }
    Ok(())
}

fn validate_optional_text(
    text: Option<&str>,
    max_bytes: usize,
    label: &str,
) -> Result<(), MemoryError> {
    if let Some(text) = text {
        validate_note(text, max_bytes, label)?;
    }
    Ok(())
}

fn validate_album_title(title: &str) -> Result<(), MemoryError> {
    let trimmed = title.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_MEMORY_ALBUM_TITLE_CHARS {
        return Err(invalid("Album title is required and bounded."));
    }
    Ok(())
}

fn snippet(body: &str) -> String {
    let mut out = String::new();
    for ch in body.chars() {
        if out.chars().count() >= 160 {
            out.push('…');
            break;
        }
        if ch == '\n' || ch == '\r' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out.trim().to_string()
}

fn summary_from_entry(entry: &MemoryEntry) -> MemorySummary {
    MemorySummary {
        id: entry.id.clone(),
        resident_id: entry.resident_id.clone(),
        scope: entry.scope,
        kind: entry.kind,
        nature: entry.nature,
        state: entry.state,
        title: entry.title.clone(),
        snippet: snippet(&entry.body),
        tags: entry.tags.clone(),
        event_time: entry.event_time,
        created_at: entry.created_at,
        updated_at: entry.updated_at,
        record_revision: entry.record_revision,
        source_count: entry.source_refs.len(),
        backend_note: entry.backend_note.clone(),
        content_trust: MEMORY_CONTENT_TRUST.to_string(),
    }
}

fn share_active(share: &MemoryShare, now: i64) -> bool {
    share.revoked_at.is_none() && share.expires_at.is_none_or(|expires_at| now < expires_at)
}

fn share_summary(share: &MemoryShare, now: i64) -> MemoryShareSummary {
    MemoryShareSummary {
        id: share.id.clone(),
        owner_resident_id: share.owner_resident_id.clone(),
        recipient_resident_id: share.recipient_resident_id.clone(),
        scope: share.scope,
        scope_id: share.scope_id.clone(),
        version: share.version,
        note: share.note.clone(),
        created_at: share.created_at,
        updated_at: share.updated_at,
        expires_at: share.expires_at,
        revoked_at: share.revoked_at,
        active: share_active(share, now),
    }
}

fn render_markdown_export(
    resident_id: &str,
    now: i64,
    memories: &[MemoryEntry],
    albums: &[MemoryAlbum],
    include_history: bool,
    versions: &[MemoryVersion],
) -> String {
    let mut out = String::new();
    out.push_str("# Personal memory export\n\n");
    out.push_str(&format!(
        "- Resident: `{resident_id}`\n- Exported at: `{now}`\n- Content trust: `data_only`\n\n"
    ));
    for entry in memories {
        out.push_str(&format!(
            "## {} — {}\n\n- id: `{}`\n- state: `{}`\n- kind/nature: `{}` / `{}`\n- recorded: `{}`\n",
            entry.title,
            entry.kind.code(),
            entry.id,
            entry.state.code(),
            entry.kind.code(),
            entry.nature.code(),
            entry.created_at
        ));
        if let Some(event_time) = entry.event_time {
            out.push_str(&format!("- event time: `{event_time}`\n"));
        }
        if !entry.tags.is_empty() {
            out.push_str(&format!("- tags: {}\n", entry.tags.join(", ")));
        }
        if let Some(note) = &entry.backend_note {
            out.push_str(&format!("- backend note: {note}\n"));
        }
        out.push_str(&format!("\n{}\n\n", entry.body));
        if include_history {
            for version in versions
                .iter()
                .filter(|version| version.memory_id == entry.id)
            {
                out.push_str(&format!(
                    "- v{} {} by {:?}:{} · {}\n",
                    version.version,
                    version.created_at,
                    version.author.kind,
                    version.author.id,
                    version.change_kind.code()
                ));
            }
            out.push('\n');
        }
    }
    for album in albums {
        out.push_str(&format!("## Album: {}\n\n", album.title));
        if let Some(description) = &album.description {
            out.push_str(&format!("{description}\n\n"));
        }
        for item in &album.items {
            out.push_str(&format!(
                "- {} · {}\n",
                item.item_id,
                match &item.item {
                    AlbumItemKind::Memory { memory_id } => format!("memory `{memory_id}`"),
                    AlbumItemKind::Artifact { label, .. } => format!("artifact: {label}"),
                }
            ));
        }
        out.push('\n');
    }
    out
}

impl HouseholdRuntime {
    /// Personal memory service over the active household storage (SQLite adapter).
    pub fn memory_service(&self) -> SqliteMemoryService {
        MemoryService::new(SqliteMemoryBackend::new(
            self.store.clone(),
            self.profile_id.clone(),
        ))
    }
}

#[cfg(test)]
mod tests;
