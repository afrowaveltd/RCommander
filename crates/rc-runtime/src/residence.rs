//! Token House residential foundations (Milestone 2E.10).
//!
//! A resident is a durable identity (`human`/`owner` or `agent`/`<logical_agent_id>`) that owns a
//! personal room, a door, a voluntary window, a two-dimensional door sign and a private personal
//! storage namespace. Nothing here belongs to a process, model, provider or session; a resident
//! can exist without any running model and its room survives restarts.
//!
//! Reuse boundaries: the profile session database (additive schema v12), the 2E.5 external
//! session authentication/permission primitive and the 2E.9 mailbox domain (mailbox metadata is
//! only summarised in the own-room view; no second messaging engine exists). Personal storage is a
//! plain filesystem namespace under `<profile>/token-house/residents/<key>/` with safe path
//! resolution, ownership checks, quota accounting and explicit deletion only — it never enters
//! model context, global search, work evidence or another resident's workspace by itself.
//!
//! Opening a door or a window is presentation and social signalling only. It never grants
//! filesystem, mailbox, task, credential or tool permissions; closing one carries no penalty,
//! counter or notification. All operations are deterministic and start no inference.

use crate::durable_tasks::SqliteTaskStore;
use crate::external_sessions::{
    ExternalSessionCredentials, ExternalSessionError, ExternalSessionService,
};
use crate::mailbox::{MailboxOwnerKind, MailboxService, MailboxState};
use crate::session_store::{StorageError, map_sql_error};
use rc_core::agent_tools::AgentToolPermission;
use rc_core::checksum::{Algorithm, hash_bytes};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const RESIDENCE_SCHEMA_VERSION: u32 = 1;
pub const RESIDENCE_ROOT_DIR: &str = "token-house";
pub const RESIDENTS_DIR: &str = "residents";
pub const SIGNS_DIR: &str = "signs";

pub const MAX_RESIDENT_OWNER_ID_CHARS: usize = 120;
pub const MAX_RESIDENT_DISPLAY_NAME_CHARS: usize = 120;
pub const MAX_ROOM_NAME_CHARS: usize = 120;
pub const MAX_ROOM_DESCRIPTION_CHARS: usize = 600;
pub const MAX_AVATAR_TEXT_CHARS: usize = 8;
pub const MAX_PREFERENCES: usize = 16;
pub const MAX_PREFERENCE_KEY_CHARS: usize = 40;
pub const MAX_PREFERENCE_VALUE_CHARS: usize = 200;
pub const MAX_DOOR_SELECTED_RESIDENTS: usize = 32;
pub const MAX_WINDOW_NOTE_CHARS: usize = 280;
pub const MAX_SIGN_TEXT_CHARS: usize = 600;
pub const MAX_SIGN_IMAGES: usize = 8;
pub const MAX_SIGN_IMAGE_FILE_BYTES: u64 = 1024 * 1024;
pub const MAX_SIGN_TOTAL_IMAGE_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_SIGN_IMAGE_PIXELS: u64 = 4_000_000;
pub const MAX_SIGN_IMAGE_DIMENSION: u32 = 4096;
pub const MAX_SIGN_IMAGE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_PERSONAL_WRITE_BYTES: usize = 64 * 1024;
pub const MAX_PERSONAL_BINARY_WRITE_BYTES: usize = MAX_SIGN_IMAGE_FILE_BYTES as usize;
pub const MAX_PERSONAL_READ_BYTES: usize = 64 * 1024;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageContentEncoding {
    #[default]
    Utf8,
    Base64,
}

impl StorageContentEncoding {
    pub fn code(self) -> &'static str {
        match self {
            Self::Utf8 => "utf8",
            Self::Base64 => "base64",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "utf8" | "utf-8" | "text" => Some(Self::Utf8),
            "base64" | "binary" => Some(Self::Base64),
            _ => None,
        }
    }
}

pub const MIN_STORAGE_QUOTA_BYTES: u64 = 1024;
pub const DEFAULT_STORAGE_QUOTA_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_STORAGE_QUOTA_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const MAX_STORAGE_SCAN_ENTRIES: usize = 10_000;
pub const MAX_STORAGE_PATH_CHARS: usize = 240;
pub const MAX_STORAGE_SEGMENT_CHARS: usize = 100;
pub const MAX_AUDIT_EVENTS: usize = 100;
pub const DEFAULT_SIGN_TEXT_COLOR: &str = "#222222";
pub const DEFAULT_SIGN_BACKGROUND_COLOR: &str = "#f4efe6";
pub const SIGN_DIMENSIONS: u8 = 2;

/// Optional sensible defaults for a new resident's personal storage; never a restriction.
pub const DEFAULT_PERSONAL_FOLDERS: [&str; 7] = [
    "Documents",
    "Pictures",
    "Audio",
    "Video",
    "Library",
    "Projects",
    "Personal",
];

static RESIDENT_ID_COUNTER: AtomicU64 = AtomicU64::new(1);
static SIGN_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// The residential identity vocabulary is the existing mailbox owner vocabulary: a resident is
/// either the human owner or a logical AI agent. No competing identity kind was introduced.
pub type ResidentKind = MailboxOwnerKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResidenceError {
    code: &'static str,
    message: String,
    permission: Option<AgentToolPermission>,
}

impl ResidenceError {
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

impl std::fmt::Display for ResidenceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ResidenceError {}

impl From<StorageError> for ResidenceError {
    fn from(error: StorageError) -> Self {
        Self::new(error.code(), "The residence storage operation failed.")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResidentState {
    #[default]
    Active,
    Disabled,
}

impl ResidentState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "active" | "enabled" => Some(Self::Active),
            "disabled" => Some(Self::Disabled),
            _ => None,
        }
    }
}

/// Door state governs social presentation only. It never grants access to files, mailboxes,
/// tasks, credentials or tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoorState {
    #[default]
    Closed,
    InvitationsWelcome,
    OpenToSelected,
    OpenToHousehold,
}

impl DoorState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::InvitationsWelcome => "invitations_welcome",
            Self::OpenToSelected => "open_to_selected",
            Self::OpenToHousehold => "open_to_household",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "closed" => Some(Self::Closed),
            "invitations_welcome" | "invitations" => Some(Self::InvitationsWelcome),
            "open_to_selected" | "selected" => Some(Self::OpenToSelected),
            "open_to_household" | "household" | "open" => Some(Self::OpenToHousehold),
            _ => None,
        }
    }
}

/// Window audience: closed (default), selected residents or the active household.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowAudience {
    #[default]
    Closed,
    Selected,
    Household,
}

impl WindowAudience {
    pub fn code(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Selected => "selected",
            Self::Household => "household",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "closed" | "none" => Some(Self::Closed),
            "selected" | "colleague" | "colleagues" => Some(Self::Selected),
            "household" | "house" => Some(Self::Household),
            _ => None,
        }
    }
}

/// Durable window preference vs. transient disclosure. A transient disclosure is valid only in
/// the process/boot that opened it; a restart conservatively restores the closed state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowDurability {
    #[default]
    Transient,
    Durable,
}

impl WindowDurability {
    pub fn code(self) -> &'static str {
        match self {
            Self::Transient => "transient",
            Self::Durable => "durable",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "transient" | "session" => Some(Self::Transient),
            "durable" | "persistent" | "persisted" => Some(Self::Durable),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignVisibility {
    /// Only the resident itself (and the local administrator through the CLI).
    #[default]
    Private,
    Selected,
    Household,
}

impl SignVisibility {
    pub fn code(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Selected => "selected",
            Self::Household => "household",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "private" | "self" | "none" => Some(Self::Private),
            "selected" | "colleague" | "colleagues" => Some(Self::Selected),
            "household" | "house" | "public" => Some(Self::Household),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignAlignment {
    Left,
    #[default]
    Center,
    Right,
}

impl SignAlignment {
    pub fn code(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "left" | "start" => Some(Self::Left),
            "center" | "centre" | "middle" => Some(Self::Center),
            "right" | "end" => Some(Self::Right),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResidentRecord {
    pub schema_version: u32,
    pub profile_id: String,
    pub resident_id: String,
    pub owner_kind: ResidentKind,
    pub owner_id: String,
    /// Display only. Never used to resolve, merge or authorise a resident.
    pub display_name: String,
    pub state: ResidentState,
    pub storage_quota_bytes: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl ResidentRecord {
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
pub struct DoorSettings {
    pub state: DoorState,
    #[serde(default)]
    pub selected_resident_ids: Vec<String>,
}

impl Default for DoorSettings {
    fn default() -> Self {
        Self {
            state: DoorState::Closed,
            selected_resident_ids: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowSettings {
    pub audience: WindowAudience,
    #[serde(default)]
    pub selected_resident_ids: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub durability: WindowDurability,
    /// The service boot that opened a transient disclosure; internal, non-secret.
    #[serde(default)]
    pub opened_boot_id: Option<String>,
}

impl Default for WindowSettings {
    fn default() -> Self {
        Self {
            audience: WindowAudience::Closed,
            selected_resident_ids: Vec::new(),
            note: None,
            expires_at: None,
            durability: WindowDurability::Transient,
            opened_boot_id: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignImageRef {
    /// File name relative to the resident's `signs/` directory only (no separators).
    pub file_name: String,
    pub original_name: String,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub size_bytes: u64,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignRecord {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub images: Vec<SignImageRef>,
    pub text_color: String,
    pub background_color: String,
    pub alignment: SignAlignment,
    pub visibility: SignVisibility,
    #[serde(default)]
    pub selected_resident_ids: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    pub updated_at: i64,
    /// The owner's two-dimensional decoration rule: always 2, never executable content.
    pub dimensions: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResidentRoomRecord {
    pub schema_version: u32,
    pub profile_id: String,
    pub resident_id: String,
    pub room_name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub avatar_text: Option<String>,
    #[serde(default)]
    pub preferences: BTreeMap<String, String>,
    #[serde(default)]
    pub door: DoorSettings,
    #[serde(default)]
    pub window: WindowSettings,
    #[serde(default)]
    pub sign: Option<SignRecord>,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl ResidentRoomRecord {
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
pub struct CreateResidentRequest {
    pub owner_kind: ResidentKind,
    pub owner_id: String,
    pub display_name: String,
    #[serde(default)]
    pub room_name: Option<String>,
    #[serde(default)]
    pub storage_quota_bytes: Option<u64>,
    /// Optional sensible default folders; defaults to true.
    #[serde(default = "default_true")]
    pub create_default_folders: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomUpdateRequest {
    #[serde(default)]
    pub room_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub avatar_text: Option<String>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowUpdate {
    pub audience: WindowAudience,
    #[serde(default)]
    pub selected_resident_ids: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub durability: WindowDurability,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetSignRequest {
    #[serde(default)]
    pub text: Option<String>,
    /// Relative paths (inside this resident's personal storage) of 2D images to place on the sign.
    #[serde(default)]
    pub images: Vec<String>,
    #[serde(default)]
    pub text_color: Option<String>,
    #[serde(default)]
    pub background_color: Option<String>,
    #[serde(default)]
    pub alignment: Option<SignAlignment>,
    #[serde(default)]
    pub visibility: SignVisibility,
    #[serde(default)]
    pub selected_resident_ids: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SignImageView {
    pub file_name: String,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub size_bytes: u64,
    pub digest: String,
    /// Relative to the resident's personal root (`signs/<file>`), for authorized renderers.
    pub relative_path: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SignPresentationView {
    pub text: Option<String>,
    pub images: Vec<SignImageView>,
    pub text_color: String,
    pub background_color: String,
    pub alignment: SignAlignment,
    pub expires_at: Option<i64>,
    pub dimensions: u8,
}

#[derive(Clone, Debug, Serialize)]
pub struct WindowPresentationView {
    pub note: Option<String>,
    pub expires_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResidentDoorView {
    pub resident_id: String,
    pub display_name: String,
    pub room_name: String,
    pub description: Option<String>,
    pub avatar_text: Option<String>,
    pub door_state: DoorState,
    pub door_open_to_you: bool,
    pub is_you: bool,
    /// Present only when the sign is visible to this viewer and not expired.
    pub sign: Option<SignPresentationView>,
    /// Present only when the window is voluntarily shared with this viewer and still open.
    pub window: Option<WindowPresentationView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct HouseholdView {
    pub viewer_resident_id: Option<String>,
    pub generic_household_viewer: bool,
    pub residents: Vec<ResidentDoorView>,
    pub content_trust: &'static str,
    pub inference_required: bool,
    pub hidden_categories: Vec<&'static str>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResidentMailboxSummary {
    pub provisioned: bool,
    pub mailbox_id: Option<String>,
    pub address: Option<String>,
    pub display_name: Option<String>,
    pub state: Option<String>,
    pub unread_count: Option<usize>,
    pub total_messages: Option<usize>,
    pub used_bytes: Option<u64>,
    pub capacity_bytes: Option<u64>,
    pub body_loaded: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct StorageStatusView {
    pub resident_id: String,
    pub quota_bytes: u64,
    pub used_bytes: u64,
    pub remaining_quota_bytes: u64,
    pub volume_available_bytes: Option<u64>,
    pub default_folders: Vec<String>,
    pub silent_cleanup: bool,
    pub scan_truncated: bool,
    pub entries_scanned: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct PersonalEntry {
    pub name: String,
    pub kind: &'static str,
    pub size_bytes: Option<u64>,
    pub modified_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PersonalListing {
    pub resident_id: String,
    pub path: String,
    pub entries: Vec<PersonalEntry>,
    pub content_trust: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct PersonalWriteReceipt {
    pub resident_id: String,
    pub path: String,
    pub size_bytes: u64,
    pub quota_bytes: u64,
    pub used_bytes_after: u64,
    pub overwritten: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PersonalDeleteReceipt {
    pub resident_id: String,
    pub path: String,
    pub kind: &'static str,
    pub freed_bytes: u64,
    pub recursive: bool,
    pub silent_deletion: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResidentRemovalReceipt {
    pub resident_id: String,
    pub removed_record: bool,
    pub removed_personal_files: bool,
    pub personal_storage_bytes_freed: u64,
    pub mailbox_preserved: bool,
    pub work_records_preserved: bool,
    pub consequences: Vec<&'static str>,
}

#[derive(Clone, Debug, Serialize)]
pub struct OwnRoomView {
    pub resident: ResidentRecord,
    pub room: ResidentRoomRecord,
    pub window_effective_open: bool,
    pub window_effective_reason: &'static str,
    pub sign_expired: bool,
    pub storage: StorageStatusView,
    pub mailbox: ResidentMailboxSummary,
    pub personal_files_in_model_context: bool,
    pub automatic_inference: bool,
    pub content_trust: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResidenceAuditEvent {
    pub resident_id: String,
    pub actor_kind: String,
    pub actor_id: String,
    pub action: String,
    pub detail: Value,
    pub created_at: i64,
}

/// Transport-independent residence service over the shared profile store and profile directory.
#[derive(Clone)]
pub struct ResidenceService {
    store: SqliteTaskStore,
    external: ExternalSessionService,
    mailbox: MailboxService,
    profile_dir: PathBuf,
    profile_id: String,
    boot_id: String,
}

impl std::fmt::Debug for ResidenceService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidenceService")
            .field("profile_id", &self.profile_id)
            .field("profile_dir", &self.profile_dir)
            .finish()
    }
}

impl ResidenceService {
    pub fn new(
        store: SqliteTaskStore,
        external: ExternalSessionService,
        profile_dir: impl Into<PathBuf>,
    ) -> Self {
        Self::with_boot_id(
            store,
            external,
            profile_dir,
            format!("boot-{}", rc_core::random::random_hex(12)),
        )
    }

    pub fn with_boot_id(
        store: SqliteTaskStore,
        external: ExternalSessionService,
        profile_dir: impl Into<PathBuf>,
        boot_id: impl Into<String>,
    ) -> Self {
        let profile_id = external.profile_id().to_string();
        Self::with_storage_boot_id(store, external, profile_dir, profile_id, boot_id)
    }

    /// Residence data may live in a portable household database with its own stable binding
    /// (`profile_id` = household id) while external-session authentication continues to use the
    /// host profile store.
    pub fn with_storage_boot_id(
        store: SqliteTaskStore,
        external: ExternalSessionService,
        profile_dir: impl Into<PathBuf>,
        profile_id: impl Into<String>,
        boot_id: impl Into<String>,
    ) -> Self {
        let profile_id = profile_id.into();
        let mailbox =
            MailboxService::with_storage(store.clone(), external.clone(), profile_id.clone());
        Self {
            store,
            external,
            mailbox,
            profile_dir: profile_dir.into(),
            profile_id,
            boot_id: boot_id.into(),
        }
    }

    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    pub fn boot_id(&self) -> &str {
        &self.boot_id
    }

    fn read_domain<T>(
        &self,
        action: impl FnOnce(&Connection) -> Result<T, ResidenceError>,
    ) -> Result<T, ResidenceError> {
        self.store
            .database()
            .read(|connection| Ok(action(connection)))?
    }

    fn write_domain<T>(
        &self,
        action: impl FnOnce(&Transaction<'_>) -> Result<T, ResidenceError>,
    ) -> Result<T, ResidenceError> {
        self.store
            .database()
            .write(|transaction| Ok(action(transaction)))?
    }

    // ------------------------------------------------------------------ persistence helpers

    fn load_resident_conn(
        &self,
        connection: &Connection,
        resident_id: &str,
    ) -> Result<Option<ResidentRecord>, ResidenceError> {
        let json: Option<String> = connection
            .query_row(
                "SELECT record_json FROM residents WHERE id = ?1",
                [resident_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: ResidentRecord = serde_json::from_str(&json)
            .map_err(|_| ResidenceError::new("storage_corrupt", "Resident record is invalid."))?;
        if !record.verify_digest() || record.profile_id != self.profile_id {
            return Err(ResidenceError::new(
                "storage_corrupt",
                "Resident record integrity verification failed.",
            ));
        }
        Ok(Some(record))
    }

    fn load_room_conn(
        &self,
        connection: &Connection,
        resident_id: &str,
    ) -> Result<Option<ResidentRoomRecord>, ResidenceError> {
        let json: Option<String> = connection
            .query_row(
                "SELECT record_json FROM resident_rooms WHERE resident_id = ?1",
                [resident_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: ResidentRoomRecord = serde_json::from_str(&json).map_err(|_| {
            ResidenceError::new("storage_corrupt", "Resident room record is invalid.")
        })?;
        if !record.verify_digest() || record.profile_id != self.profile_id {
            return Err(ResidenceError::new(
                "storage_corrupt",
                "Resident room record integrity verification failed.",
            ));
        }
        Ok(Some(record))
    }

    fn save_resident_tx(
        &self,
        transaction: &Transaction<'_>,
        record: &ResidentRecord,
        insert: bool,
    ) -> Result<(), ResidenceError> {
        let json = serde_json::to_string(record).map_err(|_| {
            ResidenceError::new("storage_corrupt", "Resident serialization failed.")
        })?;
        if insert {
            transaction
                .execute(
                    "INSERT INTO residents(id, schema_version, profile_id, owner_kind, owner_id, \
                     display_name, state, storage_quota_bytes, created_at, updated_at, \
                     record_revision, record_digest, record_json) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        record.resident_id,
                        record.schema_version as i64,
                        record.profile_id,
                        record.owner_kind.code(),
                        record.owner_id,
                        record.display_name,
                        record.state.code(),
                        record.storage_quota_bytes as i64,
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
                    "UPDATE residents SET display_name = ?1, state = ?2, storage_quota_bytes = ?3, \
                     updated_at = ?4, record_revision = ?5, record_digest = ?6, record_json = ?7 \
                     WHERE id = ?8",
                    params![
                        record.display_name,
                        record.state.code(),
                        record.storage_quota_bytes as i64,
                        record.updated_at,
                        record.record_revision as i64,
                        record.record_digest,
                        json,
                        record.resident_id,
                    ],
                )
                .map_err(map_sql_error)?;
        }
        Ok(())
    }

    fn save_room_tx(
        &self,
        transaction: &Transaction<'_>,
        record: &ResidentRoomRecord,
        insert: bool,
    ) -> Result<(), ResidenceError> {
        let json = serde_json::to_string(record)
            .map_err(|_| ResidenceError::new("storage_corrupt", "Room serialization failed."))?;
        if insert {
            transaction
                .execute(
                    "INSERT INTO resident_rooms(resident_id, profile_id, updated_at, \
                     record_revision, record_digest, record_json) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        record.resident_id,
                        record.profile_id,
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
                    "UPDATE resident_rooms SET updated_at = ?1, record_revision = ?2, \
                     record_digest = ?3, record_json = ?4 WHERE resident_id = ?5",
                    params![
                        record.updated_at,
                        record.record_revision as i64,
                        record.record_digest,
                        json,
                        record.resident_id,
                    ],
                )
                .map_err(map_sql_error)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn audit_tx(
        &self,
        transaction: &Transaction<'_>,
        resident_id: &str,
        actor_kind: &str,
        actor_id: &str,
        action: &str,
        detail: &Value,
        now: i64,
    ) -> Result<(), ResidenceError> {
        transaction
            .execute(
                "INSERT INTO residence_audit(profile_id, resident_id, actor_kind, actor_id, \
                 action, detail_json, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    self.profile_id,
                    resident_id,
                    actor_kind,
                    actor_id,
                    action,
                    detail.to_string(),
                    now,
                ],
            )
            .map_err(map_sql_error)?;
        Ok(())
    }

    // ------------------------------------------------------------------ resident identity

    pub fn create_resident(
        &self,
        request: CreateResidentRequest,
        now: i64,
    ) -> Result<ResidentRecord, ResidenceError> {
        let owner_id = validate_owner_id(&request.owner_id)?;
        let display_name = validate_display_name(&request.display_name)?;
        let quota = request
            .storage_quota_bytes
            .unwrap_or(DEFAULT_STORAGE_QUOTA_BYTES);
        validate_quota(quota)?;
        let room_name = match &request.room_name {
            Some(value) => validate_room_name(value)?,
            None => display_name.clone(),
        };
        let profile_id = self.profile_id.clone();
        let profile_dir = self.profile_dir.clone();
        let resident_id = self.write_domain(|transaction| {
            let exists: Option<String> = transaction
                .query_row(
                    "SELECT id FROM residents WHERE owner_kind = ?1 AND owner_id = ?2",
                    params![request.owner_kind.code(), owner_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            if let Some(existing) = exists {
                return Err(ResidenceError::new(
                    "resident_already_exists",
                    format!("A resident already exists for this owner: {existing}"),
                ));
            }
            let resident_id = format!(
                "res:{}",
                short_hash(&format!(
                    "{}:{}:{}:{}:{}",
                    profile_id,
                    request.owner_kind.code(),
                    owner_id,
                    now,
                    next_resident_counter()
                ))
            );
            let root = resident_root_path(&profile_dir, &resident_id);
            ensure_resident_storage_layout(&root, request.create_default_folders)?;
            let mut record = ResidentRecord {
                schema_version: RESIDENCE_SCHEMA_VERSION,
                profile_id: profile_id.clone(),
                resident_id: resident_id.clone(),
                owner_kind: request.owner_kind,
                owner_id,
                display_name,
                state: ResidentState::Active,
                storage_quota_bytes: quota,
                created_at: now,
                updated_at: now,
                record_revision: 1,
                record_digest: String::new(),
            };
            record.seal();
            self.save_resident_tx(transaction, &record, true)?;
            let mut room = ResidentRoomRecord {
                schema_version: RESIDENCE_SCHEMA_VERSION,
                profile_id: profile_id.clone(),
                resident_id: resident_id.clone(),
                room_name,
                description: None,
                avatar_text: None,
                preferences: BTreeMap::new(),
                door: DoorSettings::default(),
                window: WindowSettings::default(),
                sign: None,
                updated_at: now,
                record_revision: 1,
                record_digest: String::new(),
            };
            room.seal();
            self.save_room_tx(transaction, &room, true)?;
            self.audit_tx(
                transaction,
                &resident_id,
                "owner",
                "owner",
                "resident:create",
                &json!({"owner_kind": request.owner_kind.code(), "state": "active"}),
                now,
            )?;
            Ok(record)
        })?;
        Ok(resident_id)
    }

    pub fn list_residents(&self) -> Result<Vec<ResidentRecord>, ResidenceError> {
        self.read_domain(|connection| {
            let mut statement = connection
                .prepare("SELECT id FROM residents ORDER BY created_at ASC, id ASC")
                .map_err(map_sql_error)?;
            let ids: Vec<String> = statement
                .query_map([], |row| row.get(0))
                .map_err(map_sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_error)?;
            let mut records = Vec::new();
            for id in ids {
                if let Some(record) = self.load_resident_conn(connection, &id)? {
                    records.push(record);
                }
            }
            Ok(records)
        })
    }

    pub fn resident(&self, resident_id: &str) -> Result<ResidentRecord, ResidenceError> {
        validate_resident_id(resident_id)?;
        self.read_domain(|connection| {
            self.load_resident_conn(connection, resident_id)?
                .ok_or_else(|| {
                    ResidenceError::new("resident_not_found", "The resident was not found.")
                })
        })
    }

    pub fn resident_for_owner(
        &self,
        owner_kind: ResidentKind,
        owner_id: &str,
    ) -> Result<Option<ResidentRecord>, ResidenceError> {
        let owner_id = validate_owner_id(owner_id)?;
        self.read_domain(|connection| {
            let id: Option<String> = connection
                .query_row(
                    "SELECT id FROM residents WHERE owner_kind = ?1 AND owner_id = ?2",
                    params![owner_kind.code(), owner_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            let Some(id) = id else {
                return Ok(None);
            };
            self.load_resident_conn(connection, &id)
        })
    }

    pub fn room(&self, resident_id: &str) -> Result<ResidentRoomRecord, ResidenceError> {
        validate_resident_id(resident_id)?;
        self.read_domain(|connection| {
            self.load_room_conn(connection, resident_id)?
                .ok_or_else(|| {
                    ResidenceError::new("resident_not_found", "The resident was not found.")
                })
        })
    }

    pub fn rename_resident(
        &self,
        resident_id: &str,
        display_name: &str,
        now: i64,
    ) -> Result<ResidentRecord, ResidenceError> {
        validate_resident_id(resident_id)?;
        let display_name = validate_display_name(display_name)?;
        self.write_domain(|transaction| {
            let mut record = self
                .load_resident_conn(transaction, resident_id)?
                .ok_or_else(|| {
                    ResidenceError::new("resident_not_found", "The resident was not found.")
                })?;
            record.display_name = display_name;
            record.updated_at = now;
            record.record_revision += 1;
            record.seal();
            self.save_resident_tx(transaction, &record, false)?;
            self.audit_tx(
                transaction,
                resident_id,
                "owner",
                "owner",
                "resident:rename",
                &json!({"revision": record.record_revision}),
                now,
            )?;
            Ok(record)
        })
    }

    pub fn set_resident_state(
        &self,
        resident_id: &str,
        state: ResidentState,
        now: i64,
    ) -> Result<ResidentRecord, ResidenceError> {
        validate_resident_id(resident_id)?;
        self.write_domain(|transaction| {
            let mut record = self
                .load_resident_conn(transaction, resident_id)?
                .ok_or_else(|| {
                    ResidenceError::new("resident_not_found", "The resident was not found.")
                })?;
            record.state = state;
            record.updated_at = now;
            record.record_revision += 1;
            record.seal();
            self.save_resident_tx(transaction, &record, false)?;
            self.audit_tx(
                transaction,
                resident_id,
                "owner",
                "owner",
                if state == ResidentState::Active {
                    "resident:enable"
                } else {
                    "resident:disable"
                },
                &json!({"state": state.code(), "personal_data_preserved": true}),
                now,
            )?;
            Ok(record)
        })
    }

    pub fn set_storage_quota(
        &self,
        resident_id: &str,
        quota_bytes: u64,
        now: i64,
    ) -> Result<ResidentRecord, ResidenceError> {
        validate_resident_id(resident_id)?;
        validate_quota(quota_bytes)?;
        self.write_domain(|transaction| {
            let mut record = self
                .load_resident_conn(transaction, resident_id)?
                .ok_or_else(|| {
                    ResidenceError::new("resident_not_found", "The resident was not found.")
                })?;
            record.storage_quota_bytes = quota_bytes;
            record.updated_at = now;
            record.record_revision += 1;
            record.seal();
            self.save_resident_tx(transaction, &record, false)?;
            self.audit_tx(
                transaction,
                resident_id,
                "owner",
                "owner",
                "resident:set_quota",
                &json!({"quota_bytes": quota_bytes}),
                now,
            )?;
            Ok(record)
        })
    }

    /// Explicit, separately confirmed destructive removal. Disabling preserves everything;
    /// removal deletes the resident record, room, sign files and (only with the second explicit
    /// confirmation) the personal storage folder. The 2E.9 mailbox and work records are preserved.
    pub fn remove_resident(
        &self,
        resident_id: &str,
        confirm: bool,
        remove_personal_files: bool,
        now: i64,
    ) -> Result<ResidentRemovalReceipt, ResidenceError> {
        validate_resident_id(resident_id)?;
        if !confirm {
            return Err(ResidenceError::new(
                "confirmation_required",
                "Removing a resident requires explicit confirmation. It deletes the resident record, its room, door, window, sign files and, only with the separate personal-file confirmation, its personal files. Its 2E.9 mailbox and work records are preserved.",
            ));
        }
        if !remove_personal_files {
            return Err(ResidenceError::new(
                "personal_files_confirmation_required",
                "Removing a resident's personal files requires the separate explicit personal-file confirmation; the mailbox and work records stay preserved.",
            ));
        }
        let profile_dir = self.profile_dir.clone();
        let (removed_id, freed_bytes) = self.write_domain(|transaction| {
            let record = self
                .load_resident_conn(transaction, resident_id)?
                .ok_or_else(|| {
                    ResidenceError::new("resident_not_found", "The resident was not found.")
                })?;
            let room = self.load_room_conn(transaction, resident_id)?;
            let root = resident_root_path(&profile_dir, resident_id);
            let (freed, _, _) = scan_usage(&root);
            transaction
                .execute(
                    "DELETE FROM resident_rooms WHERE resident_id = ?1",
                    [resident_id],
                )
                .map_err(map_sql_error)?;
            transaction
                .execute("DELETE FROM residents WHERE id = ?1", [resident_id])
                .map_err(map_sql_error)?;
            self.audit_tx(
                transaction,
                resident_id,
                "owner",
                "owner",
                "resident:remove",
                &json!({
                    "removed_record": true,
                    "removed_personal_files": true,
                    "mailbox_preserved": true,
                    "work_records_preserved": true,
                    "had_sign": room.as_ref().is_some_and(|room| room.sign.is_some()),
                }),
                now,
            )?;
            Ok((record.resident_id, freed))
        })?;
        remove_resident_directory(&profile_dir, &removed_id)?;
        Ok(ResidentRemovalReceipt {
            resident_id: removed_id,
            removed_record: true,
            removed_personal_files: true,
            personal_storage_bytes_freed: freed_bytes,
            mailbox_preserved: true,
            work_records_preserved: true,
            consequences: vec![
                "resident record, room, door, window and door sign removed",
                "personal storage folder and its files removed",
                "2E.9 mailbox preserved",
                "durable work records and task evidence preserved",
            ],
        })
    }

    // ------------------------------------------------------------------ room and presentation

    pub fn update_room(
        &self,
        resident_id: &str,
        request: RoomUpdateRequest,
        now: i64,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        self.update_room_as(resident_id, request, "owner", "owner", now)
    }

    fn update_room_as(
        &self,
        resident_id: &str,
        request: RoomUpdateRequest,
        actor_kind: &str,
        actor_id: &str,
        now: i64,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        validate_resident_id(resident_id)?;
        let room_name = request
            .room_name
            .as_deref()
            .map(validate_room_name)
            .transpose()?;
        let description = request
            .description
            .as_deref()
            .map(|value| validate_optional_text("description", value, MAX_ROOM_DESCRIPTION_CHARS))
            .transpose()?;
        let avatar_text = request
            .avatar_text
            .as_deref()
            .map(|value| validate_optional_text("avatar_text", value, MAX_AVATAR_TEXT_CHARS))
            .transpose()?;
        self.write_domain(|transaction| {
            let mut room = self.require_room_tx(transaction, resident_id)?;
            check_revision(room.record_revision, request.expected_revision)?;
            if let Some(room_name) = room_name {
                room.room_name = room_name;
            }
            if let Some(description) = description {
                room.description = description;
            }
            if let Some(avatar_text) = avatar_text {
                room.avatar_text = avatar_text;
            }
            room.updated_at = now;
            room.record_revision += 1;
            room.seal();
            self.save_room_tx(transaction, &room, false)?;
            self.audit_tx(
                transaction,
                resident_id,
                actor_kind,
                actor_id,
                "room:update",
                &json!({"revision": room.record_revision}),
                now,
            )?;
            Ok(room)
        })
    }

    pub fn set_preferences(
        &self,
        resident_id: &str,
        preferences: BTreeMap<String, String>,
        expected_revision: Option<u64>,
        now: i64,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        self.set_preferences_as(
            resident_id,
            preferences,
            expected_revision,
            "owner",
            "owner",
            now,
        )
    }

    fn set_preferences_as(
        &self,
        resident_id: &str,
        preferences: BTreeMap<String, String>,
        expected_revision: Option<u64>,
        actor_kind: &str,
        actor_id: &str,
        now: i64,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        validate_resident_id(resident_id)?;
        let preferences = validate_preferences(preferences)?;
        self.write_domain(|transaction| {
            let mut room = self.require_room_tx(transaction, resident_id)?;
            check_revision(room.record_revision, expected_revision)?;
            room.preferences = preferences;
            room.updated_at = now;
            room.record_revision += 1;
            room.seal();
            self.save_room_tx(transaction, &room, false)?;
            self.audit_tx(
                transaction,
                resident_id,
                actor_kind,
                actor_id,
                "preferences:update",
                &json!({"revision": room.record_revision, "entries": room.preferences.len()}),
                now,
            )?;
            Ok(room)
        })
    }

    pub fn set_door(
        &self,
        resident_id: &str,
        door: DoorSettings,
        expected_revision: Option<u64>,
        now: i64,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        self.set_door_as(resident_id, door, expected_revision, "owner", "owner", now)
    }

    fn set_door_as(
        &self,
        resident_id: &str,
        door: DoorSettings,
        expected_revision: Option<u64>,
        actor_kind: &str,
        actor_id: &str,
        now: i64,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        validate_resident_id(resident_id)?;
        if door.selected_resident_ids.len() > MAX_DOOR_SELECTED_RESIDENTS {
            return Err(ResidenceError::new(
                "too_many_residents",
                "Too many selected residents for a door.",
            ));
        }
        self.write_domain(|transaction| {
            let mut room = self.require_room_tx(transaction, resident_id)?;
            check_revision(room.record_revision, expected_revision)?;
            let selected = normalize_selected_residents(
                transaction,
                resident_id,
                &door.selected_resident_ids,
                MAX_DOOR_SELECTED_RESIDENTS,
            )?;
            match door.state {
                DoorState::OpenToSelected => {
                    if selected.is_empty() {
                        return Err(ResidenceError::new(
                            "selected_residents_required",
                            "An open_to_selected door requires at least one selected resident.",
                        ));
                    }
                }
                _ => {
                    if !selected.is_empty() {
                        return Err(ResidenceError::new(
                            "selected_residents_not_allowed",
                            "Only an open_to_selected door may name selected residents.",
                        ));
                    }
                }
            }
            room.door = DoorSettings {
                state: door.state,
                selected_resident_ids: selected,
            };
            room.updated_at = now;
            room.record_revision += 1;
            room.seal();
            self.save_room_tx(transaction, &room, false)?;
            self.audit_tx(
                transaction,
                resident_id,
                actor_kind,
                actor_id,
                "door:set",
                &json!({"state": door.state.code(), "revision": room.record_revision}),
                now,
            )?;
            Ok(room)
        })
    }

    pub fn set_window(
        &self,
        resident_id: &str,
        update: WindowUpdate,
        now: i64,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        self.set_window_as(resident_id, update, "owner", "owner", now)
    }

    fn set_window_as(
        &self,
        resident_id: &str,
        update: WindowUpdate,
        actor_kind: &str,
        actor_id: &str,
        now: i64,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        validate_resident_id(resident_id)?;
        let note = match &update.note {
            Some(value) => validate_optional_text("note", value, MAX_WINDOW_NOTE_CHARS)?,
            None => None,
        };
        if let Some(expires_at) = update.expires_at
            && expires_at <= now
        {
            return Err(ResidenceError::new(
                "invalid_expiry",
                "A window expiry must be in the future.",
            ));
        }
        self.write_domain(|transaction| {
            let mut room = self.require_room_tx(transaction, resident_id)?;
            check_revision(room.record_revision, update.expected_revision)?;
            let selected = normalize_selected_residents(
                transaction,
                resident_id,
                &update.selected_resident_ids,
                MAX_DOOR_SELECTED_RESIDENTS,
            )?;
            let window = match update.audience {
                WindowAudience::Closed => WindowSettings::default(),
                WindowAudience::Selected => {
                    if selected.is_empty() {
                        return Err(ResidenceError::new(
                            "selected_residents_required",
                            "A selected window requires at least one selected resident.",
                        ));
                    }
                    WindowSettings {
                        audience: WindowAudience::Selected,
                        selected_resident_ids: selected,
                        note: note.clone(),
                        expires_at: update.expires_at,
                        durability: update.durability,
                        opened_boot_id: if update.durability == WindowDurability::Transient {
                            Some(self.boot_id.clone())
                        } else {
                            None
                        },
                    }
                }
                WindowAudience::Household => {
                    if !selected.is_empty() {
                        return Err(ResidenceError::new(
                            "selected_residents_not_allowed",
                            "Only a selected window may name selected residents.",
                        ));
                    }
                    WindowSettings {
                        audience: WindowAudience::Household,
                        selected_resident_ids: Vec::new(),
                        note: note.clone(),
                        expires_at: update.expires_at,
                        durability: update.durability,
                        opened_boot_id: if update.durability == WindowDurability::Transient {
                            Some(self.boot_id.clone())
                        } else {
                            None
                        },
                    }
                }
            };
            room.window = window;
            room.updated_at = now;
            room.record_revision += 1;
            room.seal();
            self.save_room_tx(transaction, &room, false)?;
            self.audit_tx(
                transaction,
                resident_id,
                actor_kind,
                actor_id,
                "window:set",
                &json!({
                    "audience": update.audience.code(),
                    "durability": update.durability.code(),
                    "has_expiry": update.expires_at.is_some(),
                    "revision": room.record_revision,
                }),
                now,
            )?;
            Ok(room)
        })
    }

    pub fn set_sign(
        &self,
        resident_id: &str,
        request: SetSignRequest,
        now: i64,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        self.set_sign_as(resident_id, request, "owner", "owner", now)
    }

    fn set_sign_as(
        &self,
        resident_id: &str,
        request: SetSignRequest,
        actor_kind: &str,
        actor_id: &str,
        now: i64,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        validate_resident_id(resident_id)?;
        let text = match &request.text {
            Some(value) => validate_optional_text("text", value, MAX_SIGN_TEXT_CHARS)?,
            None => None,
        };
        if request.images.len() > MAX_SIGN_IMAGES {
            return Err(ResidenceError::new(
                "too_many_sign_images",
                "A door sign may carry a bounded number of two-dimensional images.",
            ));
        }
        if text.is_none() && request.images.is_empty() {
            return Err(ResidenceError::new(
                "empty_sign",
                "A door sign needs text or at least one two-dimensional image; use clear_sign to remove it.",
            ));
        }
        let text_color = match &request.text_color {
            Some(value) => validate_color("text_color", value)?,
            None => DEFAULT_SIGN_TEXT_COLOR.to_string(),
        };
        let background_color = match &request.background_color {
            Some(value) => validate_color("background_color", value)?,
            None => DEFAULT_SIGN_BACKGROUND_COLOR.to_string(),
        };
        if let Some(expires_at) = request.expires_at
            && expires_at <= now
        {
            return Err(ResidenceError::new(
                "invalid_expiry",
                "A sign expiry must be in the future.",
            ));
        }
        let resident = self.resident(resident_id)?;
        if resident.state != ResidentState::Active && actor_kind != "owner" {
            return Err(ResidenceError::new(
                "resident_disabled",
                "This residence is disabled.",
            ));
        }

        // Validate and buffer every image before touching the database or the signs folder.
        let mut prepared: Vec<PreparedSignImage> = Vec::new();
        let mut total_bytes: u64 = 0;
        for (index, source) in request.images.iter().enumerate() {
            let path = resolve_personal_existing_file(&self.profile_dir, resident_id, source)?;
            let metadata = fs::metadata(&path).map_err(|_| {
                ResidenceError::new("sign_image_not_found", "The sign image was not found.")
            })?;
            if !metadata.is_file() {
                return Err(ResidenceError::new(
                    "sign_image_invalid",
                    "A sign image must be a regular file in personal storage.",
                ));
            }
            if metadata.len() > MAX_SIGN_IMAGE_FILE_BYTES {
                return Err(ResidenceError::new(
                    "sign_image_too_large",
                    "A sign image exceeds the per-image size limit.",
                ));
            }
            let bytes = fs::read(&path).map_err(|_| {
                ResidenceError::new("storage_unavailable", "Could not read the sign image.")
            })?;
            total_bytes = total_bytes.saturating_add(bytes.len() as u64);
            if total_bytes > MAX_SIGN_TOTAL_IMAGE_BYTES {
                return Err(ResidenceError::new(
                    "sign_image_too_large",
                    "The sign's images exceed the total size limit.",
                ));
            }
            let validated = validate_sign_image(&bytes)?;
            let original_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("image")
                .chars()
                .take(160)
                .collect::<String>();
            let file_name = format!(
                "sign-{}-{}-{}.{}",
                now,
                next_sign_counter(),
                index,
                validated.extension
            );
            let digest = hash_bytes(&bytes, Algorithm::Sha256);
            prepared.push(PreparedSignImage {
                file_name,
                original_name,
                mime_type: validated.mime_type.to_string(),
                extension: validated.extension.to_string(),
                width: validated.width,
                height: validated.height,
                size_bytes: bytes.len() as u64,
                digest,
                bytes,
            });
        }

        // Write the new image files first; roll them back if the database update fails.
        let signs_dir = resident_root_path(&self.profile_dir, resident_id).join(SIGNS_DIR);
        if !prepared.is_empty() {
            fs::create_dir_all(&signs_dir).map_err(|_| {
                ResidenceError::new("storage_unavailable", "Could not create the signs folder.")
            })?;
        }
        let mut written: Vec<PathBuf> = Vec::new();
        for image in &prepared {
            let target = signs_dir.join(&image.file_name);
            if fs::write(&target, &image.bytes).is_err() {
                for path in &written {
                    let _ = fs::remove_file(path);
                }
                return Err(ResidenceError::new(
                    "storage_unavailable",
                    "Could not store a sign image.",
                ));
            }
            written.push(target);
        }

        let save_result = self.write_domain(|transaction| {
            let mut room = self.require_room_tx(transaction, resident_id)?;
            check_revision(room.record_revision, request.expected_revision)?;
            let selected = normalize_selected_residents(
                transaction,
                resident_id,
                &request.selected_resident_ids,
                MAX_DOOR_SELECTED_RESIDENTS,
            )?;
            match request.visibility {
                SignVisibility::Selected => {
                    if selected.is_empty() {
                        return Err(ResidenceError::new(
                            "selected_residents_required",
                            "A selected sign requires at least one selected resident.",
                        ));
                    }
                }
                _ => {
                    if !selected.is_empty() {
                        return Err(ResidenceError::new(
                            "selected_residents_not_allowed",
                            "Only a selected sign may name selected residents.",
                        ));
                    }
                }
            }
            let old_files: Vec<String> = room
                .sign
                .as_ref()
                .map(|sign| {
                    sign.images
                        .iter()
                        .map(|image| image.file_name.clone())
                        .collect()
                })
                .unwrap_or_default();
            let sign = SignRecord {
                text: text.clone(),
                images: prepared
                    .iter()
                    .map(|image| SignImageRef {
                        file_name: image.file_name.clone(),
                        original_name: image.original_name.clone(),
                        mime_type: image.mime_type.clone(),
                        width: image.width,
                        height: image.height,
                        size_bytes: image.size_bytes,
                        digest: image.digest.clone(),
                    })
                    .collect(),
                text_color: text_color.clone(),
                background_color: background_color.clone(),
                alignment: request.alignment.unwrap_or_default(),
                visibility: request.visibility,
                selected_resident_ids: selected,
                expires_at: request.expires_at,
                updated_at: now,
                dimensions: SIGN_DIMENSIONS,
            };
            room.sign = Some(sign);
            room.updated_at = now;
            room.record_revision += 1;
            room.seal();
            self.save_room_tx(transaction, &room, false)?;
            self.audit_tx(
                transaction,
                resident_id,
                actor_kind,
                actor_id,
                "sign:set",
                &json!({
                    "visibility": request.visibility.code(),
                    "image_count": prepared.len(),
                    "has_text": text.is_some(),
                    "dimensions": SIGN_DIMENSIONS,
                    "revision": room.record_revision,
                }),
                now,
            )?;
            Ok((room, old_files))
        });

        match save_result {
            Ok((room, old_files)) => {
                let new_files: Vec<&str> = prepared
                    .iter()
                    .map(|image| image.file_name.as_str())
                    .collect();
                for old in old_files {
                    if !new_files.contains(&old.as_str()) {
                        let _ = fs::remove_file(signs_dir.join(old));
                    }
                }
                Ok(room)
            }
            Err(error) => {
                for path in &written {
                    let _ = fs::remove_file(path);
                }
                Err(error)
            }
        }
    }

    pub fn clear_sign(
        &self,
        resident_id: &str,
        expected_revision: Option<u64>,
        now: i64,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        self.clear_sign_as(resident_id, expected_revision, "owner", "owner", now)
    }

    fn clear_sign_as(
        &self,
        resident_id: &str,
        expected_revision: Option<u64>,
        actor_kind: &str,
        actor_id: &str,
        now: i64,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        validate_resident_id(resident_id)?;
        let profile_dir = self.profile_dir.clone();
        let (room, old_files) = self.write_domain(|transaction| {
            let mut room = self.require_room_tx(transaction, resident_id)?;
            check_revision(room.record_revision, expected_revision)?;
            let old_files: Vec<String> = room
                .sign
                .take()
                .map(|sign| {
                    sign.images
                        .iter()
                        .map(|image| image.file_name.clone())
                        .collect()
                })
                .unwrap_or_default();
            room.updated_at = now;
            room.record_revision += 1;
            room.seal();
            self.save_room_tx(transaction, &room, false)?;
            self.audit_tx(
                transaction,
                resident_id,
                actor_kind,
                actor_id,
                "sign:clear",
                &json!({"removed_images": old_files.len(), "revision": room.record_revision}),
                now,
            )?;
            Ok((room, old_files))
        })?;
        let signs_dir = resident_root_path(&profile_dir, resident_id).join(SIGNS_DIR);
        for file_name in old_files {
            if safe_sign_file_name(&file_name) {
                let _ = fs::remove_file(signs_dir.join(file_name));
            }
        }
        Ok(room)
    }

    // ------------------------------------------------------------------ views

    pub fn own_view(&self, resident_id: &str, now: i64) -> Result<OwnRoomView, ResidenceError> {
        let resident = self.resident(resident_id)?;
        let room = self.room(resident_id)?;
        let storage = self.storage_status(resident_id)?;
        let mailbox = self.mailbox_summary(&resident)?;
        let (reason, open) = effective_window_state(&room.window, &self.boot_id, now);
        let sign_expired = room
            .sign
            .as_ref()
            .is_some_and(|sign| sign.expires_at.is_some_and(|expiry| now >= expiry));
        Ok(OwnRoomView {
            resident,
            room,
            window_effective_open: open,
            window_effective_reason: reason,
            sign_expired,
            storage,
            mailbox,
            personal_files_in_model_context: false,
            automatic_inference: false,
            content_trust: "data_only",
        })
    }

    fn mailbox_summary(
        &self,
        resident: &ResidentRecord,
    ) -> Result<ResidentMailboxSummary, ResidenceError> {
        let mailbox = self
            .mailbox
            .mailbox_for_owner(resident.owner_kind, &resident.owner_id)
            .map_err(|error| {
                ResidenceError::new(
                    "storage_corrupt",
                    format!("Mailbox lookup failed: {}", error.code()),
                )
            })?;
        let Some(mailbox) = mailbox else {
            return Ok(ResidentMailboxSummary {
                provisioned: false,
                mailbox_id: None,
                address: None,
                display_name: None,
                state: None,
                unread_count: None,
                total_messages: None,
                used_bytes: None,
                capacity_bytes: None,
                body_loaded: false,
            });
        };
        let mut summary = ResidentMailboxSummary {
            provisioned: true,
            mailbox_id: Some(mailbox.mailbox_id.clone()),
            address: Some(mailbox.address.clone()),
            display_name: Some(mailbox.display_name.clone()),
            state: Some(mailbox.state.code().to_string()),
            unread_count: None,
            total_messages: None,
            used_bytes: None,
            capacity_bytes: Some(mailbox.capacity_bytes),
            body_loaded: false,
        };
        if mailbox.state == MailboxState::Active
            && let Ok(status) = self.mailbox.status(&mailbox.mailbox_id, None)
        {
            summary.unread_count = Some(status.unread_count);
            summary.total_messages = Some(status.total_messages);
            summary.used_bytes = Some(status.used_bytes);
        }
        Ok(summary)
    }

    pub fn household_view(
        &self,
        viewer_resident_id: Option<&str>,
        now: i64,
    ) -> Result<HouseholdView, ResidenceError> {
        if let Some(viewer_id) = viewer_resident_id {
            validate_resident_id(viewer_id)?;
        }
        let residents = self.list_residents()?;
        let viewer = match viewer_resident_id {
            Some(viewer_id) => {
                let found = residents
                    .iter()
                    .find(|resident| resident.resident_id == viewer_id);
                Some(found.cloned().ok_or_else(|| {
                    ResidenceError::new("resident_not_found", "The viewing resident was not found.")
                })?)
            }
            None => None,
        };
        let generic_household_viewer = viewer.is_none();
        let mut doors = Vec::new();
        for resident in residents
            .iter()
            .filter(|resident| resident.state == ResidentState::Active)
        {
            let room = self.room(&resident.resident_id)?;
            let is_you = viewer
                .as_ref()
                .is_some_and(|viewer| viewer.resident_id == resident.resident_id);
            doors.push(build_door_view(
                resident,
                &room,
                viewer.as_ref().map(|viewer| viewer.resident_id.as_str()),
                generic_household_viewer,
                is_you,
                &self.boot_id,
                now,
            ));
        }
        Ok(HouseholdView {
            viewer_resident_id: viewer.map(|viewer| viewer.resident_id),
            generic_household_viewer,
            residents: doors,
            content_trust: "data_only",
            inference_required: false,
            hidden_categories: vec![
                "private_storage",
                "mailbox",
                "preferences",
                "private_sign",
                "closed_window",
                "selected_resident_lists",
            ],
        })
    }

    pub fn view_resident_door(
        &self,
        viewer_resident_id: Option<&str>,
        target_resident_id: &str,
        now: i64,
    ) -> Result<ResidentDoorView, ResidenceError> {
        validate_resident_id(target_resident_id)?;
        if let Some(viewer_id) = viewer_resident_id {
            validate_resident_id(viewer_id)?;
        }
        let target = self.resident(target_resident_id)?;
        if target.state != ResidentState::Active {
            return Err(ResidenceError::new(
                "resident_not_found",
                "The resident was not found.",
            ));
        }
        let room = self.room(target_resident_id)?;
        let viewer_exists = match viewer_resident_id {
            Some(viewer_id) => Some(self.resident(viewer_id)?),
            None => None,
        };
        let is_you = viewer_exists
            .as_ref()
            .is_some_and(|viewer| viewer.resident_id == target.resident_id);
        Ok(build_door_view(
            &target,
            &room,
            viewer_exists
                .as_ref()
                .map(|viewer| viewer.resident_id.as_str()),
            viewer_exists.is_none(),
            is_you,
            &self.boot_id,
            now,
        ))
    }

    pub fn audit_events(
        &self,
        resident_id: &str,
        limit: usize,
    ) -> Result<Vec<ResidenceAuditEvent>, ResidenceError> {
        validate_resident_id(resident_id)?;
        let limit = limit.clamp(1, MAX_AUDIT_EVENTS);
        self.read_domain(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT resident_id, actor_kind, actor_id, action, detail_json, created_at \
                     FROM residence_audit WHERE resident_id = ?1 ORDER BY id DESC LIMIT ?2",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map(params![resident_id, limit as i64], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                })
                .map_err(map_sql_error)?;
            let mut events = Vec::new();
            for row in rows {
                let (resident_id, actor_kind, actor_id, action, detail, created_at) =
                    row.map_err(map_sql_error)?;
                events.push(ResidenceAuditEvent {
                    resident_id,
                    actor_kind,
                    actor_id,
                    action,
                    detail: serde_json::from_str(&detail).unwrap_or(Value::Null),
                    created_at,
                });
            }
            Ok(events)
        })
    }

    /// Record an owner/administrator read so administrative access stays visible and attributable.
    pub fn record_owner_access(
        &self,
        resident_id: &str,
        action: &str,
        now: i64,
    ) -> Result<(), ResidenceError> {
        validate_resident_id(resident_id)?;
        let action = match action {
            "show" | "household" | "audit" => action.to_string(),
            _ => "show".to_string(),
        };
        self.write_domain(|transaction| {
            self.audit_tx(
                transaction,
                resident_id,
                "owner",
                "owner",
                &format!("owner:{}", action),
                &json!({"administrative_access": true}),
                now,
            )?;
            Ok(())
        })
    }

    // ------------------------------------------------------------------ personal storage

    pub fn storage_status(&self, resident_id: &str) -> Result<StorageStatusView, ResidenceError> {
        let resident = self.resident(resident_id)?;
        let root = self.existing_resident_root(resident_id)?;
        let (used, entries, truncated) = scan_usage(&root);
        let available = rc_core::drive::free_space(&root).map(|space| space.available);
        Ok(StorageStatusView {
            resident_id: resident_id.to_string(),
            quota_bytes: resident.storage_quota_bytes,
            used_bytes: used,
            remaining_quota_bytes: resident.storage_quota_bytes.saturating_sub(used),
            volume_available_bytes: available,
            default_folders: DEFAULT_PERSONAL_FOLDERS
                .iter()
                .map(|name| name.to_string())
                .collect(),
            silent_cleanup: false,
            scan_truncated: truncated,
            entries_scanned: entries,
        })
    }

    pub fn storage_list(
        &self,
        resident_id: &str,
        relative: Option<&str>,
    ) -> Result<PersonalListing, ResidenceError> {
        self.resident(resident_id)?;
        let root = self.existing_resident_root(resident_id)?;
        let (normalized, path) = resolve_existing_path(&root, relative.unwrap_or(""))?;
        let metadata = fs::symlink_metadata(&path).map_err(|_| {
            ResidenceError::new("storage_not_found", "The personal folder was not found.")
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(ResidenceError::new(
                "storage_not_a_directory",
                "The personal path is not a directory.",
            ));
        }
        let mut entries = Vec::new();
        for entry in fs::read_dir(&path).map_err(|_| {
            ResidenceError::new("storage_unavailable", "Could not list the personal folder.")
        })? {
            let entry = entry.map_err(|_| {
                ResidenceError::new("storage_unavailable", "Could not read a personal entry.")
            })?;
            let name = entry.file_name().to_string_lossy().to_string();
            let metadata = fs::symlink_metadata(entry.path()).ok();
            let is_link = metadata
                .as_ref()
                .is_some_and(|meta| meta.file_type().is_symlink());
            if is_link {
                continue;
            }
            let is_dir = metadata.as_ref().is_some_and(fs::Metadata::is_dir);
            let modified_at = metadata
                .as_ref()
                .and_then(|meta| meta.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs() as i64);
            entries.push(PersonalEntry {
                name,
                kind: if is_dir { "directory" } else { "file" },
                size_bytes: if is_dir {
                    None
                } else {
                    metadata.as_ref().map(fs::Metadata::len)
                },
                modified_at,
            });
        }
        entries.sort_by_key(|entry| entry.name.to_lowercase());
        Ok(PersonalListing {
            resident_id: resident_id.to_string(),
            path: normalized,
            entries,
            content_trust: "data_only",
        })
    }

    pub fn storage_mkdir(
        &self,
        resident_id: &str,
        relative: &str,
        now: i64,
    ) -> Result<PersonalWriteReceipt, ResidenceError> {
        self.storage_mkdir_as(resident_id, relative, "owner", "owner", now)
    }

    fn storage_mkdir_as(
        &self,
        resident_id: &str,
        relative: &str,
        actor_kind: &str,
        actor_id: &str,
        now: i64,
    ) -> Result<PersonalWriteReceipt, ResidenceError> {
        let resident = self.resident(resident_id)?;
        let root = self.existing_resident_root(resident_id)?;
        let (normalized, path) = resolve_for_creation(&root, relative)?;
        if path.exists() {
            return Err(ResidenceError::new(
                "storage_already_exists",
                "A personal entry already exists at that path.",
            ));
        }
        fs::create_dir_all(&path).map_err(|_| {
            ResidenceError::new(
                "storage_unavailable",
                "Could not create the personal folder.",
            )
        })?;
        let (used, _, _) = scan_usage(&root);
        self.write_domain(|transaction| {
            self.audit_tx(
                transaction,
                resident_id,
                actor_kind,
                actor_id,
                "storage:mkdir",
                &json!({"depth": normalized.split('/').count()}),
                now,
            )?;
            Ok(())
        })?;
        Ok(PersonalWriteReceipt {
            resident_id: resident_id.to_string(),
            path: normalized,
            size_bytes: 0,
            quota_bytes: resident.storage_quota_bytes,
            used_bytes_after: used,
            overwritten: false,
        })
    }

    pub fn storage_read_text(
        &self,
        resident_id: &str,
        relative: &str,
    ) -> Result<Value, ResidenceError> {
        self.resident(resident_id)?;
        let root = self.existing_resident_root(resident_id)?;
        let (normalized, path) = resolve_existing_path(&root, relative)?;
        let metadata = fs::symlink_metadata(&path).map_err(|_| {
            ResidenceError::new("storage_not_found", "The personal file was not found.")
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(ResidenceError::new(
                "storage_not_a_file",
                "The personal path is not a regular file.",
            ));
        }
        if metadata.len() > MAX_PERSONAL_READ_BYTES as u64 {
            return Err(ResidenceError::new(
                "storage_too_large",
                "The personal file exceeds the bounded text read limit.",
            ));
        }
        let bytes = fs::read(&path).map_err(|_| {
            ResidenceError::new("storage_unavailable", "Could not read the personal file.")
        })?;
        let content = String::from_utf8(bytes).map_err(|_| {
            ResidenceError::new(
                "storage_not_utf8",
                "The personal file is binary or is not valid UTF-8 text.",
            )
        })?;
        Ok(json!({
            "resident_id": resident_id,
            "path": normalized,
            "size_bytes": content.len(),
            "content": content,
            "content_trust": "data_only",
            "enters_model_context_automatically": false,
        }))
    }

    pub fn storage_write_text(
        &self,
        resident_id: &str,
        relative: &str,
        content: &str,
        now: i64,
    ) -> Result<PersonalWriteReceipt, ResidenceError> {
        self.storage_write_encoded_as(
            resident_id,
            relative,
            content,
            StorageContentEncoding::Utf8,
            "owner",
            "owner",
            now,
        )
    }

    pub fn storage_write_encoded(
        &self,
        resident_id: &str,
        relative: &str,
        content: &str,
        encoding: StorageContentEncoding,
        now: i64,
    ) -> Result<PersonalWriteReceipt, ResidenceError> {
        self.storage_write_encoded_as(
            resident_id,
            relative,
            content,
            encoding,
            "owner",
            "owner",
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn storage_write_encoded_as(
        &self,
        resident_id: &str,
        relative: &str,
        content: &str,
        encoding: StorageContentEncoding,
        actor_kind: &str,
        actor_id: &str,
        now: i64,
    ) -> Result<PersonalWriteReceipt, ResidenceError> {
        let bytes = match encoding {
            StorageContentEncoding::Utf8 => {
                if content.len() > MAX_PERSONAL_WRITE_BYTES {
                    return Err(ResidenceError::new(
                        "storage_too_large",
                        "A single personal text write is bounded; split larger files or use smaller content.",
                    ));
                }
                content.as_bytes().to_vec()
            }
            StorageContentEncoding::Base64 => {
                use base64::Engine as _;
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(content.trim())
                    .map_err(|_| {
                        ResidenceError::new(
                            "invalid_arguments",
                            "The base64 content could not be decoded.",
                        )
                    })?;
                if decoded.len() > MAX_PERSONAL_BINARY_WRITE_BYTES {
                    return Err(ResidenceError::new(
                        "storage_too_large",
                        "A single personal binary write is bounded.",
                    ));
                }
                decoded
            }
        };
        self.storage_write_bytes_as(resident_id, relative, &bytes, actor_kind, actor_id, now)
    }

    fn storage_write_bytes_as(
        &self,
        resident_id: &str,
        relative: &str,
        bytes: &[u8],
        actor_kind: &str,
        actor_id: &str,
        now: i64,
    ) -> Result<PersonalWriteReceipt, ResidenceError> {
        let resident = self.resident(resident_id)?;
        let root = self.existing_resident_root(resident_id)?;
        let (normalized, path) = resolve_for_creation(&root, relative)?;
        let existing = fs::symlink_metadata(&path).ok();
        if existing
            .as_ref()
            .is_some_and(|meta| meta.file_type().is_symlink() || meta.is_dir())
        {
            return Err(ResidenceError::new(
                "storage_not_a_file",
                "The personal path is a directory or a symbolic link.",
            ));
        }
        let old_size = existing.as_ref().map(fs::Metadata::len).unwrap_or(0);
        let new_size = bytes.len() as u64;
        let (used, _, _) = scan_usage(&root);
        let used_without_old = used.saturating_sub(old_size);
        let projected = used_without_old.saturating_add(new_size);
        if projected > resident.storage_quota_bytes {
            return Err(ResidenceError::new(
                "storage_quota_exceeded",
                "The personal storage quota would be exceeded; existing files were preserved.",
            ));
        }
        let growth = new_size.saturating_sub(old_size);
        if growth > 0
            && let Some(space) = rc_core::drive::free_space(&root)
            && space.available < growth
        {
            return Err(ResidenceError::new(
                "storage_full",
                "The volume lacks free capacity for this personal write.",
            ));
        }
        if let Some(parent) = path.parent() {
            let canonical_root = fs::canonicalize(&root).map_err(|_| {
                ResidenceError::new("storage_unavailable", "Personal storage is unavailable.")
            })?;
            if !parent.exists() {
                fs::create_dir_all(parent).map_err(|_| {
                    ResidenceError::new(
                        "storage_unavailable",
                        "Could not create the personal folder.",
                    )
                })?;
            }
            let canonical_parent = fs::canonicalize(parent).map_err(|_| {
                ResidenceError::new("storage_unavailable", "Personal storage is unavailable.")
            })?;
            if !canonical_parent.starts_with(&canonical_root) {
                return Err(ResidenceError::new(
                    "storage_path_invalid",
                    "The personal path leaves the resident's storage namespace.",
                ));
            }
        }
        let temp_name = format!(".rcommander-tmp-{}-{}", now, rc_core::random::random_hex(6));
        let temp_path = path
            .parent()
            .map(|parent| parent.join(&temp_name))
            .ok_or_else(|| {
                ResidenceError::new("storage_path_invalid", "Invalid personal file path.")
            })?;
        fs::write(&temp_path, bytes).map_err(|_| {
            ResidenceError::new("storage_unavailable", "Could not write the personal file.")
        })?;
        if fs::rename(&temp_path, &path).is_err() {
            let _ = fs::remove_file(&temp_path);
            return Err(ResidenceError::new(
                "storage_unavailable",
                "Could not finalize the personal file write.",
            ));
        }
        let (used_after, _, _) = scan_usage(&root);
        self.write_domain(|transaction| {
            self.audit_tx(
                transaction,
                resident_id,
                actor_kind,
                actor_id,
                "storage:write",
                &json!({"bytes": new_size, "overwritten": existing.is_some()}),
                now,
            )?;
            Ok(())
        })?;
        Ok(PersonalWriteReceipt {
            resident_id: resident_id.to_string(),
            path: normalized,
            size_bytes: new_size,
            quota_bytes: resident.storage_quota_bytes,
            used_bytes_after: used_after,
            overwritten: existing.is_some(),
        })
    }

    pub fn storage_delete(
        &self,
        resident_id: &str,
        relative: &str,
        confirm: bool,
        now: i64,
    ) -> Result<PersonalDeleteReceipt, ResidenceError> {
        self.storage_delete_as(resident_id, relative, confirm, "owner", "owner", now)
    }

    fn storage_delete_as(
        &self,
        resident_id: &str,
        relative: &str,
        confirm: bool,
        actor_kind: &str,
        actor_id: &str,
        now: i64,
    ) -> Result<PersonalDeleteReceipt, ResidenceError> {
        self.resident(resident_id)?;
        if !confirm {
            return Err(ResidenceError::new(
                "confirmation_required",
                "Deleting a personal file or folder requires explicit confirmation; nothing was removed.",
            ));
        }
        let root = self.existing_resident_root(resident_id)?;
        let (normalized, path) = resolve_existing_path(&root, relative)?;
        if normalized.is_empty() {
            return Err(ResidenceError::new(
                "storage_path_invalid",
                "The personal storage root itself cannot be deleted.",
            ));
        }
        let metadata = fs::symlink_metadata(&path).map_err(|_| {
            ResidenceError::new("storage_not_found", "The personal entry was not found.")
        })?;
        if metadata.file_type().is_symlink() {
            return Err(ResidenceError::new(
                "storage_symlink_not_allowed",
                "Symbolic links are not managed inside personal storage.",
            ));
        }
        let (size, kind, recursive) = if metadata.is_dir() {
            if directory_contains_symlink(&path) {
                return Err(ResidenceError::new(
                    "storage_symlink_not_allowed",
                    "The folder contains a symbolic link and was left untouched.",
                ));
            }
            let (size, _, _) = scan_usage(&path);
            (size, "directory", true)
        } else {
            (metadata.len(), "file", false)
        };
        if metadata.is_dir() {
            fs::remove_dir_all(&path).map_err(|_| {
                ResidenceError::new(
                    "storage_unavailable",
                    "Could not delete the personal folder.",
                )
            })?;
        } else {
            fs::remove_file(&path).map_err(|_| {
                ResidenceError::new("storage_unavailable", "Could not delete the personal file.")
            })?;
        }
        self.write_domain(|transaction| {
            self.audit_tx(
                transaction,
                resident_id,
                actor_kind,
                actor_id,
                "storage:delete",
                &json!({"kind": kind, "recursive": recursive, "freed_bytes": size}),
                now,
            )?;
            Ok(())
        })?;
        Ok(PersonalDeleteReceipt {
            resident_id: resident_id.to_string(),
            path: normalized,
            kind,
            freed_bytes: size,
            recursive,
            silent_deletion: false,
        })
    }

    /// Safe absolute path to one sign image of a resident, for an authorized renderer.
    pub fn sign_image_path(
        &self,
        resident_id: &str,
        file_name: &str,
    ) -> Result<PathBuf, ResidenceError> {
        validate_resident_id(resident_id)?;
        if !safe_sign_file_name(file_name) {
            return Err(ResidenceError::new(
                "sign_image_not_found",
                "The sign image was not found.",
            ));
        }
        let root = self.existing_resident_root(resident_id)?;
        let signs = root.join(SIGNS_DIR);
        let path = signs.join(file_name);
        let metadata = fs::symlink_metadata(&path).map_err(|_| {
            ResidenceError::new("sign_image_not_found", "The sign image was not found.")
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(ResidenceError::new(
                "sign_image_not_found",
                "The sign image was not found.",
            ));
        }
        let canonical_root = fs::canonicalize(&root).map_err(|_| {
            ResidenceError::new("storage_unavailable", "Personal storage is unavailable.")
        })?;
        let canonical = fs::canonicalize(&path).map_err(|_| {
            ResidenceError::new("sign_image_not_found", "The sign image was not found.")
        })?;
        if !canonical.starts_with(&canonical_root) {
            return Err(ResidenceError::new(
                "storage_path_invalid",
                "The sign image leaves the resident's storage namespace.",
            ));
        }
        Ok(canonical)
    }

    fn existing_resident_root(&self, resident_id: &str) -> Result<PathBuf, ResidenceError> {
        let root = resident_root_path(&self.profile_dir, resident_id);
        if !root.exists() {
            return Err(ResidenceError::new(
                "storage_unavailable",
                "The personal storage namespace is unavailable.",
            ));
        }
        let metadata = fs::symlink_metadata(&root).map_err(|_| {
            ResidenceError::new(
                "storage_unavailable",
                "The personal storage namespace is unavailable.",
            )
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(ResidenceError::new(
                "storage_unavailable",
                "The personal storage namespace is unavailable.",
            ));
        }
        Ok(root)
    }

    fn require_room_tx(
        &self,
        transaction: &Transaction<'_>,
        resident_id: &str,
    ) -> Result<ResidentRoomRecord, ResidenceError> {
        if self.load_resident_conn(transaction, resident_id)?.is_none() {
            return Err(ResidenceError::new(
                "resident_not_found",
                "The resident was not found.",
            ));
        }
        self.load_room_conn(transaction, resident_id)?
            .ok_or_else(|| ResidenceError::new("resident_not_found", "The resident was not found."))
    }

    // ------------------------------------------------------------------ external session surface

    fn session_lookup(
        &self,
        credentials: &ExternalSessionCredentials,
        permission: AgentToolPermission,
        now: i64,
    ) -> Result<(String, ResidentRecord), ExternalSessionError> {
        let identity = self
            .external
            .authorize_active_identity(credentials, permission, now)?;
        let resident = self
            .resident_for_owner(ResidentKind::Agent, &identity.logical_agent_id)
            .map_err(|error| error.to_external())?
            .ok_or_else(|| {
                ResidenceError::new(
                    "resident_not_provisioned",
                    "No durable residence is provisioned for this logical agent identity.",
                )
                .with_permission(permission)
                .to_external()
            })?;
        if resident.state != ResidentState::Active {
            return Err(
                ResidenceError::new("resident_disabled", "This residence is disabled.")
                    .with_permission(permission)
                    .to_external(),
            );
        }
        Ok((identity.logical_agent_id, resident))
    }

    pub fn session_own_view(
        &self,
        credentials: &ExternalSessionCredentials,
        now: i64,
    ) -> Result<OwnRoomView, ExternalSessionError> {
        let (_, resident) = self.session_lookup(
            credentials,
            AgentToolPermission::ExternalResidenceInspect,
            now,
        )?;
        self.own_view(&resident.resident_id, now)
            .map_err(|error| error.to_external())
    }

    pub fn session_household_view(
        &self,
        credentials: &ExternalSessionCredentials,
        now: i64,
    ) -> Result<HouseholdView, ExternalSessionError> {
        let (_, resident) = self.session_lookup(
            credentials,
            AgentToolPermission::ExternalResidenceHousehold,
            now,
        )?;
        self.household_view(Some(&resident.resident_id), now)
            .map_err(|error| error.to_external())
    }

    pub fn session_view_room(
        &self,
        credentials: &ExternalSessionCredentials,
        target_resident_id: &str,
        now: i64,
    ) -> Result<ResidentDoorView, ExternalSessionError> {
        let (_, resident) = self.session_lookup(
            credentials,
            AgentToolPermission::ExternalResidenceHousehold,
            now,
        )?;
        self.view_resident_door(Some(&resident.resident_id), target_resident_id, now)
            .map_err(|error| error.to_external())
    }

    pub fn session_update_room(
        &self,
        credentials: &ExternalSessionCredentials,
        request: RoomUpdateRequest,
        now: i64,
    ) -> Result<ResidentRoomRecord, ExternalSessionError> {
        let (agent_id, resident) =
            self.session_lookup(credentials, AgentToolPermission::ExternalResidenceRoom, now)?;
        self.update_room_as(
            &resident.resident_id,
            request,
            "external_agent",
            &agent_id,
            now,
        )
        .map_err(|error| error.to_external())
    }

    pub fn session_set_preferences(
        &self,
        credentials: &ExternalSessionCredentials,
        preferences: BTreeMap<String, String>,
        expected_revision: Option<u64>,
        now: i64,
    ) -> Result<ResidentRoomRecord, ExternalSessionError> {
        let (agent_id, resident) =
            self.session_lookup(credentials, AgentToolPermission::ExternalResidenceRoom, now)?;
        self.set_preferences_as(
            &resident.resident_id,
            preferences,
            expected_revision,
            "external_agent",
            &agent_id,
            now,
        )
        .map_err(|error| error.to_external())
    }

    pub fn session_set_door(
        &self,
        credentials: &ExternalSessionCredentials,
        door: DoorSettings,
        expected_revision: Option<u64>,
        now: i64,
    ) -> Result<ResidentRoomRecord, ExternalSessionError> {
        let (agent_id, resident) =
            self.session_lookup(credentials, AgentToolPermission::ExternalResidenceRoom, now)?;
        self.set_door_as(
            &resident.resident_id,
            door,
            expected_revision,
            "external_agent",
            &agent_id,
            now,
        )
        .map_err(|error| error.to_external())
    }

    pub fn session_set_window(
        &self,
        credentials: &ExternalSessionCredentials,
        update: WindowUpdate,
        now: i64,
    ) -> Result<ResidentRoomRecord, ExternalSessionError> {
        let (agent_id, resident) =
            self.session_lookup(credentials, AgentToolPermission::ExternalResidenceRoom, now)?;
        self.set_window_as(
            &resident.resident_id,
            update,
            "external_agent",
            &agent_id,
            now,
        )
        .map_err(|error| error.to_external())
    }

    pub fn session_set_sign(
        &self,
        credentials: &ExternalSessionCredentials,
        request: SetSignRequest,
        now: i64,
    ) -> Result<ResidentRoomRecord, ExternalSessionError> {
        let (agent_id, resident) =
            self.session_lookup(credentials, AgentToolPermission::ExternalResidenceRoom, now)?;
        self.set_sign_as(
            &resident.resident_id,
            request,
            "external_agent",
            &agent_id,
            now,
        )
        .map_err(|error| error.to_external())
    }

    pub fn session_clear_sign(
        &self,
        credentials: &ExternalSessionCredentials,
        expected_revision: Option<u64>,
        now: i64,
    ) -> Result<ResidentRoomRecord, ExternalSessionError> {
        let (agent_id, resident) =
            self.session_lookup(credentials, AgentToolPermission::ExternalResidenceRoom, now)?;
        self.clear_sign_as(
            &resident.resident_id,
            expected_revision,
            "external_agent",
            &agent_id,
            now,
        )
        .map_err(|error| error.to_external())
    }

    pub fn session_storage_status(
        &self,
        credentials: &ExternalSessionCredentials,
        now: i64,
    ) -> Result<StorageStatusView, ExternalSessionError> {
        let (_, resident) = self.session_lookup(
            credentials,
            AgentToolPermission::ExternalResidenceStorage,
            now,
        )?;
        self.storage_status(&resident.resident_id)
            .map_err(|error| error.to_external())
    }

    pub fn session_storage_list(
        &self,
        credentials: &ExternalSessionCredentials,
        relative: Option<&str>,
        now: i64,
    ) -> Result<PersonalListing, ExternalSessionError> {
        let (_, resident) = self.session_lookup(
            credentials,
            AgentToolPermission::ExternalResidenceStorage,
            now,
        )?;
        self.storage_list(&resident.resident_id, relative)
            .map_err(|error| error.to_external())
    }

    pub fn session_storage_mkdir(
        &self,
        credentials: &ExternalSessionCredentials,
        relative: &str,
        now: i64,
    ) -> Result<PersonalWriteReceipt, ExternalSessionError> {
        let (agent_id, resident) = self.session_lookup(
            credentials,
            AgentToolPermission::ExternalResidenceStorage,
            now,
        )?;
        self.storage_mkdir_as(
            &resident.resident_id,
            relative,
            "external_agent",
            &agent_id,
            now,
        )
        .map_err(|error| error.to_external())
    }

    pub fn session_storage_read(
        &self,
        credentials: &ExternalSessionCredentials,
        relative: &str,
        now: i64,
    ) -> Result<Value, ExternalSessionError> {
        let (_, resident) = self.session_lookup(
            credentials,
            AgentToolPermission::ExternalResidenceStorage,
            now,
        )?;
        self.storage_read_text(&resident.resident_id, relative)
            .map_err(|error| error.to_external())
    }

    pub fn session_storage_write(
        &self,
        credentials: &ExternalSessionCredentials,
        relative: &str,
        content: &str,
        encoding: StorageContentEncoding,
        now: i64,
    ) -> Result<PersonalWriteReceipt, ExternalSessionError> {
        let (agent_id, resident) = self.session_lookup(
            credentials,
            AgentToolPermission::ExternalResidenceStorage,
            now,
        )?;
        self.storage_write_encoded_as(
            &resident.resident_id,
            relative,
            content,
            encoding,
            "external_agent",
            &agent_id,
            now,
        )
        .map_err(|error| error.to_external())
    }

    pub fn session_storage_delete(
        &self,
        credentials: &ExternalSessionCredentials,
        relative: &str,
        confirm: bool,
        now: i64,
    ) -> Result<PersonalDeleteReceipt, ExternalSessionError> {
        let (agent_id, resident) = self.session_lookup(
            credentials,
            AgentToolPermission::ExternalResidenceStorage,
            now,
        )?;
        self.storage_delete_as(
            &resident.resident_id,
            relative,
            confirm,
            "external_agent",
            &agent_id,
            now,
        )
        .map_err(|error| error.to_external())
    }
}

// ---------------------------------------------------------------------- view construction

fn build_door_view(
    resident: &ResidentRecord,
    room: &ResidentRoomRecord,
    viewer_id: Option<&str>,
    generic_household_viewer: bool,
    is_you: bool,
    boot_id: &str,
    now: i64,
) -> ResidentDoorView {
    let door_open_to_you = if is_you {
        true
    } else {
        match room.door.state {
            DoorState::Closed => false,
            DoorState::InvitationsWelcome => true,
            DoorState::OpenToHousehold => generic_household_viewer || viewer_id.is_some(),
            DoorState::OpenToSelected => viewer_id.is_some_and(|viewer| {
                room.door
                    .selected_resident_ids
                    .iter()
                    .any(|id| id == viewer)
            }),
        }
    };
    let sign = room
        .sign
        .as_ref()
        .filter(|sign| is_you || sign_visible_to(sign, viewer_id, generic_household_viewer, now))
        .map(|sign| SignPresentationView {
            text: sign.text.clone(),
            images: sign
                .images
                .iter()
                .map(|image| SignImageView {
                    file_name: image.file_name.clone(),
                    mime_type: image.mime_type.clone(),
                    width: image.width,
                    height: image.height,
                    size_bytes: image.size_bytes,
                    digest: image.digest.clone(),
                    relative_path: format!("{SIGNS_DIR}/{}", image.file_name),
                })
                .collect(),
            text_color: sign.text_color.clone(),
            background_color: sign.background_color.clone(),
            alignment: sign.alignment,
            expires_at: sign.expires_at,
            dimensions: sign.dimensions,
        });
    let window = if effective_window_state(&room.window, boot_id, now).1
        && (is_you || window_visible_to(&room.window, viewer_id, generic_household_viewer, now))
    {
        Some(WindowPresentationView {
            note: room.window.note.clone(),
            expires_at: room.window.expires_at,
        })
    } else {
        None
    };
    ResidentDoorView {
        resident_id: resident.resident_id.clone(),
        display_name: resident.display_name.clone(),
        room_name: room.room_name.clone(),
        description: room.description.clone(),
        avatar_text: room.avatar_text.clone(),
        door_state: room.door.state,
        door_open_to_you,
        is_you,
        sign,
        window,
    }
}

/// Returns `(reason, open)` for the resident's own window. A transient disclosure whose service
/// boot ended is effectively closed; expiration is evaluated on every access path.
pub fn effective_window_state(
    window: &WindowSettings,
    boot_id: &str,
    now: i64,
) -> (&'static str, bool) {
    if window.audience == WindowAudience::Closed {
        return ("closed", false);
    }
    if window.expires_at.is_some_and(|expiry| now >= expiry) {
        return ("expired", false);
    }
    if window.durability == WindowDurability::Transient
        && window.opened_boot_id.as_deref() != Some(boot_id)
    {
        return ("transient_session_ended", false);
    }
    ("open", true)
}

fn window_visible_to(
    window: &WindowSettings,
    viewer_id: Option<&str>,
    generic_household_viewer: bool,
    now: i64,
) -> bool {
    match window.audience {
        WindowAudience::Closed => false,
        WindowAudience::Selected => viewer_id
            .is_some_and(|viewer| window.selected_resident_ids.iter().any(|id| id == viewer)),
        WindowAudience::Household => generic_household_viewer || viewer_id.is_some(),
    }
    .then_some(())
    .filter(|_| window.expires_at.is_none_or(|expiry| now < expiry))
    .is_some()
}

fn sign_visible_to(
    sign: &SignRecord,
    viewer_id: Option<&str>,
    generic_household_viewer: bool,
    now: i64,
) -> bool {
    if sign.expires_at.is_some_and(|expiry| now >= expiry) {
        return false;
    }
    match sign.visibility {
        SignVisibility::Private => false,
        SignVisibility::Selected => {
            viewer_id.is_some_and(|viewer| sign.selected_resident_ids.iter().any(|id| id == viewer))
        }
        SignVisibility::Household => generic_household_viewer || viewer_id.is_some(),
    }
}

// ---------------------------------------------------------------------- validation helpers

fn next_resident_counter() -> u64 {
    RESIDENT_ID_COUNTER.fetch_add(1, Ordering::SeqCst)
}

fn next_sign_counter() -> u64 {
    SIGN_FILE_COUNTER.fetch_add(1, Ordering::SeqCst)
}

fn short_hash(text: &str) -> String {
    hash_bytes(text.as_bytes(), Algorithm::Sha256)
        .chars()
        .take(24)
        .collect()
}

fn validate_owner_id(value: &str) -> Result<String, ResidenceError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_RESIDENT_OWNER_ID_CHARS
        || trimmed
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(ResidenceError::new(
            "invalid_arguments",
            "Invalid resident owner id.",
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_display_name(value: &str) -> Result<String, ResidenceError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_RESIDENT_DISPLAY_NAME_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return Err(ResidenceError::new(
            "invalid_display_name",
            "A resident display name must be short non-empty text.",
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_room_name(value: &str) -> Result<String, ResidenceError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_ROOM_NAME_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return Err(ResidenceError::new(
            "invalid_room_name",
            "A room name must be short non-empty text.",
        ));
    }
    Ok(trimmed.to_string())
}

/// Optional resident-provided text: trims, rejects control characters other than ordinary
/// whitespace, bounds length and maps empty text to `None` (clears the field).
fn validate_optional_text(
    label: &str,
    value: &str,
    max_chars: usize,
) -> Result<Option<String>, ResidenceError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max_chars
        || trimmed
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(ResidenceError::new(
            "invalid_arguments",
            format!("{label} is too long or contains invalid characters."),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn validate_quota(quota: u64) -> Result<(), ResidenceError> {
    if !(MIN_STORAGE_QUOTA_BYTES..=MAX_STORAGE_QUOTA_BYTES).contains(&quota) {
        return Err(ResidenceError::new(
            "invalid_arguments",
            format!(
                "Storage quota must be between {MIN_STORAGE_QUOTA_BYTES} and {MAX_STORAGE_QUOTA_BYTES} bytes."
            ),
        ));
    }
    Ok(())
}

fn validate_preferences(
    preferences: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, ResidenceError> {
    if preferences.len() > MAX_PREFERENCES {
        return Err(ResidenceError::new(
            "too_many_preferences",
            "Too many personal room preferences.",
        ));
    }
    let mut normalized = BTreeMap::new();
    for (key, value) in preferences {
        let key = key.trim().to_string();
        let value = value.trim().to_string();
        if key.is_empty()
            || key.chars().count() > MAX_PREFERENCE_KEY_CHARS
            || key.chars().any(char::is_control)
            || value.chars().count() > MAX_PREFERENCE_VALUE_CHARS
            || value
                .chars()
                .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
        {
            return Err(ResidenceError::new(
                "invalid_arguments",
                "A personal preference is empty or exceeds its bounds.",
            ));
        }
        normalized.insert(key, value);
    }
    Ok(normalized)
}

fn validate_color(label: &str, value: &str) -> Result<String, ResidenceError> {
    let trimmed = value.trim();
    let valid = trimmed.len() == 7
        && trimmed.starts_with('#')
        && trimmed[1..]
            .chars()
            .all(|character| character.is_ascii_hexdigit());
    if !valid {
        return Err(ResidenceError::new(
            "invalid_color",
            format!("{label} must be a #RRGGBB colour."),
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn validate_resident_id(value: &str) -> Result<(), ResidenceError> {
    let Some(hex) = value.strip_prefix("res:") else {
        return Err(ResidenceError::new(
            "invalid_resident_id",
            "Invalid resident identifier.",
        ));
    };
    if hex.len() < 8
        || hex.len() > 64
        || !hex.chars().all(|character| character.is_ascii_hexdigit())
    {
        return Err(ResidenceError::new(
            "invalid_resident_id",
            "Invalid resident identifier.",
        ));
    }
    Ok(())
}

fn normalize_selected_residents(
    transaction: &Transaction<'_>,
    self_resident_id: &str,
    ids: &[String],
    max: usize,
) -> Result<Vec<String>, ResidenceError> {
    let mut unique: Vec<String> = Vec::new();
    for id in ids {
        validate_resident_id(id)?;
        if id == self_resident_id {
            continue;
        }
        if !unique.contains(id) {
            unique.push(id.clone());
        }
    }
    if unique.len() > max {
        return Err(ResidenceError::new(
            "too_many_residents",
            "Too many selected residents.",
        ));
    }
    for id in &unique {
        let state: Option<String> = transaction
            .query_row("SELECT state FROM residents WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(map_sql_error)?;
        match state.as_deref() {
            Some("active") => {}
            Some(_) => {
                return Err(ResidenceError::new(
                    "resident_unavailable",
                    "A selected resident is not active.",
                ));
            }
            None => {
                return Err(ResidenceError::new(
                    "resident_not_found",
                    "A selected resident was not found.",
                ));
            }
        }
    }
    Ok(unique)
}

fn check_revision(found: u64, expected: Option<u64>) -> Result<(), ResidenceError> {
    if let Some(expected) = expected
        && expected != found
    {
        return Err(ResidenceError::new(
            "transition_conflict",
            format!("Expected room revision {expected}, found {found}; reload before retrying."),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------- storage path safety

fn resident_storage_key(resident_id: &str) -> String {
    resident_id.replace(':', "-")
}

fn resident_root_path(profile_dir: &Path, resident_id: &str) -> PathBuf {
    profile_dir
        .join(RESIDENCE_ROOT_DIR)
        .join(RESIDENTS_DIR)
        .join(resident_storage_key(resident_id))
}

fn ensure_resident_storage_layout(
    root: &Path,
    create_default_folders: bool,
) -> Result<(), ResidenceError> {
    fs::create_dir_all(root).map_err(|_| {
        ResidenceError::new(
            "storage_unavailable",
            "Could not create the personal storage.",
        )
    })?;
    if create_default_folders {
        for folder in DEFAULT_PERSONAL_FOLDERS {
            fs::create_dir_all(root.join(folder)).map_err(|_| {
                ResidenceError::new(
                    "storage_unavailable",
                    "Could not create the default personal folders.",
                )
            })?;
        }
    }
    Ok(())
}

fn remove_resident_directory(profile_dir: &Path, resident_id: &str) -> Result<(), ResidenceError> {
    let root = resident_root_path(profile_dir, resident_id);
    if !root.exists() {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(&root).map_err(|_| {
        ResidenceError::new(
            "storage_unavailable",
            "Could not inspect the personal storage.",
        )
    })?;
    if metadata.file_type().is_symlink() {
        return Err(ResidenceError::new(
            "storage_symlink_not_allowed",
            "The personal storage root is a symbolic link and was not removed.",
        ));
    }
    fs::remove_dir_all(&root).map_err(|_| {
        ResidenceError::new(
            "storage_unavailable",
            "Could not remove the personal storage.",
        )
    })
}

fn scan_usage(root: &Path) -> (u64, usize, bool) {
    if !root.exists() {
        return (0, 0, false);
    }
    let mut total = 0u64;
    let mut entries = 0usize;
    let mut truncated = false;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            if entries >= MAX_STORAGE_SCAN_ENTRIES {
                truncated = true;
                return (total, entries, truncated);
            }
            entries += 1;
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                stack.push(entry.path());
            } else {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    (total, entries, truncated)
}

fn directory_contains_symlink(root: &Path) -> bool {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.file_type().is_symlink() {
                return true;
            }
            if metadata.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    false
}

fn safe_sign_file_name(file_name: &str) -> bool {
    !file_name.is_empty()
        && file_name.len() <= 120
        && file_name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
        && !file_name.starts_with('.')
        && !file_name.contains("..")
}

fn is_reserved_windows_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

/// Split a caller-provided relative path into safe components. Absolute paths, traversal,
/// drive/stream prefixes, reserved device names and odd control characters are refused.
fn parse_relative_segments(relative: &str) -> Result<Vec<String>, ResidenceError> {
    if relative.chars().count() > MAX_STORAGE_PATH_CHARS {
        return Err(ResidenceError::new(
            "storage_path_invalid",
            "The personal path is too long.",
        ));
    }
    if relative.contains('\0') {
        return Err(ResidenceError::new(
            "storage_path_invalid",
            "The personal path contains an invalid character.",
        ));
    }
    let normalized = relative.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(ResidenceError::new(
            "storage_path_invalid",
            "Absolute paths are not allowed inside personal storage.",
        ));
    }
    let mut segments = Vec::new();
    for raw in normalized.split('/') {
        let segment = raw.trim();
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".."
            || segment.contains(':')
            || segment.chars().count() > MAX_STORAGE_SEGMENT_CHARS
            || segment.chars().any(char::is_control)
            || is_reserved_windows_name(segment)
            || segment.ends_with('.')
            || segment.ends_with(' ')
        {
            return Err(ResidenceError::new(
                "storage_path_invalid",
                "The personal path contains a disallowed component.",
            ));
        }
        segments.push(segment.to_string());
    }
    Ok(segments)
}

fn verify_no_symlink_components(root: &Path, segments: &[String]) -> Result<(), ResidenceError> {
    let mut current = root.to_path_buf();
    for segment in segments {
        current.push(segment);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(ResidenceError::new(
                    "storage_symlink_not_allowed",
                    "Symbolic links are not followed inside personal storage.",
                ));
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Ok(())
}

fn verify_canonical_inside(root: &Path, path: &Path) -> Result<(), ResidenceError> {
    let canonical_root = fs::canonicalize(root).map_err(|_| {
        ResidenceError::new("storage_unavailable", "Personal storage is unavailable.")
    })?;
    let canonical = fs::canonicalize(path).map_err(|_| {
        ResidenceError::new("storage_not_found", "The personal entry was not found.")
    })?;
    if !canonical.starts_with(&canonical_root) {
        return Err(ResidenceError::new(
            "storage_path_invalid",
            "The personal path leaves the resident's storage namespace.",
        ));
    }
    Ok(())
}

fn resolve_existing_path(root: &Path, relative: &str) -> Result<(String, PathBuf), ResidenceError> {
    let segments = parse_relative_segments(relative)?;
    verify_no_symlink_components(root, &segments)?;
    let mut path = root.to_path_buf();
    for segment in &segments {
        path.push(segment);
    }
    if !path.exists() {
        return Err(ResidenceError::new(
            "storage_not_found",
            "The personal entry was not found.",
        ));
    }
    verify_canonical_inside(root, &path)?;
    Ok((segments.join("/"), path))
}

fn resolve_for_creation(root: &Path, relative: &str) -> Result<(String, PathBuf), ResidenceError> {
    let segments = parse_relative_segments(relative)?;
    if segments.is_empty() {
        return Err(ResidenceError::new(
            "storage_path_invalid",
            "A personal file or folder name is required.",
        ));
    }
    verify_no_symlink_components(root, &segments)?;
    let mut path = root.to_path_buf();
    for segment in &segments {
        path.push(segment);
    }
    // The deepest existing ancestor must still be inside the resident's root.
    let mut ancestor = path.clone();
    while !ancestor.exists() {
        if !ancestor.pop() {
            return Err(ResidenceError::new(
                "storage_path_invalid",
                "The personal path leaves the resident's storage namespace.",
            ));
        }
    }
    if ancestor != root {
        verify_canonical_inside(root, &ancestor)?;
    }
    Ok((segments.join("/"), path))
}

fn resolve_personal_existing_file(
    profile_dir: &Path,
    resident_id: &str,
    relative: &str,
) -> Result<PathBuf, ResidenceError> {
    let root = resident_root_path(profile_dir, resident_id);
    if !root.exists() {
        return Err(ResidenceError::new(
            "sign_image_not_found",
            "The sign image was not found.",
        ));
    }
    let (_, path) = resolve_existing_path(&root, relative).map_err(|error| {
        if error.code() == "storage_not_found" {
            ResidenceError::new("sign_image_not_found", "The sign image was not found.")
        } else {
            error
        }
    })?;
    Ok(path)
}

// ---------------------------------------------------------------------- sign image validation

struct ValidatedSignImage {
    mime_type: &'static str,
    extension: &'static str,
    width: u32,
    height: u32,
}

struct PreparedSignImage {
    file_name: String,
    original_name: String,
    mime_type: String,
    #[allow(dead_code)]
    extension: String,
    width: u32,
    height: u32,
    size_bytes: u64,
    digest: String,
    bytes: Vec<u8>,
}

fn validate_sign_image(bytes: &[u8]) -> Result<ValidatedSignImage, ResidenceError> {
    if bytes.is_empty() {
        return Err(ResidenceError::new(
            "sign_image_invalid",
            "A sign image is empty.",
        ));
    }
    if bytes.len() as u64 > MAX_SIGN_IMAGE_FILE_BYTES {
        return Err(ResidenceError::new(
            "sign_image_too_large",
            "A sign image exceeds the per-image size limit.",
        ));
    }
    let probe = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| {
            ResidenceError::new("sign_image_invalid", "A sign image could not be read.")
        })?;
    let format = probe.format().ok_or_else(|| {
        ResidenceError::new(
            "sign_image_unsupported",
            "Only decoded two-dimensional raster images are supported on a door sign.",
        )
    })?;
    let (mime_type, extension) = match format {
        image::ImageFormat::Png => ("image/png", "png"),
        image::ImageFormat::Jpeg => ("image/jpeg", "jpg"),
        image::ImageFormat::Gif => ("image/gif", "gif"),
        image::ImageFormat::WebP => ("image/webp", "webp"),
        image::ImageFormat::Bmp => ("image/bmp", "bmp"),
        _ => {
            return Err(ResidenceError::new(
                "sign_image_unsupported",
                "Only decoded two-dimensional raster images are supported on a door sign.",
            ));
        }
    };
    let (width, height) = probe.into_dimensions().map_err(|_| {
        ResidenceError::new(
            "sign_image_invalid",
            "A sign image has invalid or unreadable dimensions.",
        )
    })?;
    if width == 0
        || height == 0
        || width > MAX_SIGN_IMAGE_DIMENSION
        || height > MAX_SIGN_IMAGE_DIMENSION
        || u64::from(width).saturating_mul(u64::from(height)) > MAX_SIGN_IMAGE_PIXELS
    {
        return Err(ResidenceError::new(
            "sign_image_too_many_pixels",
            "A sign image exceeds the bounded pixel/dimension budget.",
        ));
    }
    // Verify the container really decodes within our memory budget (decompression-bomb guard).
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| {
            ResidenceError::new("sign_image_invalid", "A sign image could not be read.")
        })?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIGN_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_SIGN_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_SIGN_IMAGE_ALLOC_BYTES);
    reader.limits(limits);
    reader.decode().map_err(|_| {
        ResidenceError::new(
            "sign_image_invalid",
            "A sign image could not be decoded as a valid two-dimensional image.",
        )
    })?;
    Ok(ValidatedSignImage {
        mime_type,
        extension,
        width,
        height,
    })
}

#[cfg(test)]
mod tests;
