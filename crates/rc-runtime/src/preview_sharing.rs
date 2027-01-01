//! CORE.UX.1 — bidirectional shared previews integrated with the F3 viewer.
//!
//! A user can invite an agent to the current preview, and an agent can offer a preview to the
//! user. Only the exact authorized content is ever extracted and transmitted: explicitly selected
//! code lines or an explicitly selected image crop. Surrounding lines, the complete image behind
//! a crop and unrelated metadata never leave this module.
//!
//! Sharing is bound to identity, profile, Order scope (and current assignment revision), the
//! source revision (full-file digest) and the selection. Sharing grants no execution or
//! modification rights. Every disclosure rechecks revocation, Order participation, source
//! revision and payload digest immediately before calling the disclosure sink; a denied
//! disclosure never calls the sink. Revocation stops future access but cannot recall content
//! already delivered.

use crate::capability_routing::RoutingAuthorization;
use crate::orders::{OrderActor, OrderService};
use crate::session_store::{StorageError, map_sql_error};
use rc_core::transaction::hash_bytes;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use std::path::{Path, PathBuf};

pub const PREVIEW_SHARE_SCHEMA_VERSION: u32 = 1;
pub const MAX_PREVIEW_CODE_LINES: u32 = 200;
pub const MAX_PREVIEW_CODE_BYTES: usize = 64 * 1024;
pub const MAX_PREVIEW_IMAGE_PIXELS: u64 = 4_000_000;
pub const MAX_PREVIEW_SOURCE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_PREVIEW_ENDPOINT_CHARS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewShareDirection {
    UserToAgent,
    AgentToUser,
}

impl PreviewShareDirection {
    pub fn code(self) -> &'static str {
        match self {
            Self::UserToAgent => "user_to_agent",
            Self::AgentToUser => "agent_to_user",
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::UserToAgent => "preview_share.direction.user_to_agent",
            Self::AgentToUser => "preview_share.direction.agent_to_user",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewSelection {
    ImageCrop {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    CodeLines {
        start_line: u32,
        end_line: u32,
    },
}

impl PreviewSelection {
    pub fn kind_code(&self) -> &'static str {
        match self {
            Self::ImageCrop { .. } => "image_crop",
            Self::CodeLines { .. } => "code_lines",
        }
    }

    /// User-facing description of the exact content being shared.
    pub fn content_label(&self) -> String {
        match self {
            Self::ImageCrop {
                x,
                y,
                width,
                height,
            } => format!("image crop x={x} y={y} {width}x{height} px"),
            Self::CodeLines {
                start_line,
                end_line,
            } => format!("source lines {start_line}-{end_line}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewDestination {
    LocalProfile,
    RemoteEndpoint { endpoint: String },
}

impl PreviewDestination {
    pub fn code(&self) -> String {
        match self {
            Self::LocalProfile => "local".into(),
            Self::RemoteEndpoint { endpoint } => format!("remote:{endpoint}"),
        }
    }
    pub fn is_remote(&self) -> bool {
        matches!(self, Self::RemoteEndpoint { .. })
    }
    pub fn label_key(&self) -> &'static str {
        match self {
            Self::LocalProfile => "preview_share.destination.local",
            Self::RemoteEndpoint { .. } => "preview_share.destination.remote",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewShareState {
    Offered,
    Accepted,
    Delivered,
    Revoked,
    Expired,
}

impl PreviewShareState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Offered => "offered",
            Self::Accepted => "accepted",
            Self::Delivered => "delivered",
            Self::Revoked => "revoked",
            Self::Expired => "expired",
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Offered => "preview_share.state.offered",
            Self::Accepted => "preview_share.state.accepted",
            Self::Delivered => "preview_share.state.delivered",
            Self::Revoked => "preview_share.state.revoked",
            Self::Expired => "preview_share.state.expired",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewOpenTarget {
    ViewerWindow,
    LeftPanel,
    RightPanel,
}

impl PreviewOpenTarget {
    pub fn code(self) -> &'static str {
        match self {
            Self::ViewerWindow => "viewer_window",
            Self::LeftPanel => "left_panel",
            Self::RightPanel => "right_panel",
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::ViewerWindow => "preview_share.target.viewer_window",
            Self::LeftPanel => "preview_share.target.left_panel",
            Self::RightPanel => "preview_share.target.right_panel",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewShareRecord {
    pub schema_version: u32,
    pub id: String,
    pub profile_id: String,
    pub direction: PreviewShareDirection,
    /// Authenticated identity that created the share (owner for user→agent, agent for agent→user).
    pub shared_by_principal: String,
    /// Recipient identity shown to the user before any disclosure.
    pub recipient_principal: String,
    pub agent_id: String,
    pub order_id: Option<String>,
    pub assignment_revision: Option<u32>,
    /// Canonical workspace root binding the source path; never transmitted as content.
    pub workspace: String,
    /// Canonical source path; kept local, never part of the transmitted payload.
    pub source_path: String,
    /// Full-file digest binding the selection to the exact source revision.
    pub source_revision: String,
    pub selection: PreviewSelection,
    pub destination: PreviewDestination,
    pub allow_remote_disclosure: bool,
    pub state: PreviewShareState,
    /// Where the user chose to open an accepted preview (agent→user direction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_target: Option<PreviewOpenTarget>,
    /// Digest of the exact authorized payload bytes (selected lines or cropped pixels).
    pub payload_digest: String,
    /// Bounded human-readable content summary shown before disclosure.
    pub content_summary: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<i64>,
    pub revision: u64,
    pub record_digest: String,
}

impl PreviewShareRecord {
    fn seal(&mut self) {
        let material = serde_json::json!({
            "id": self.id,
            "profile_id": self.profile_id,
            "direction": self.direction.code(),
            "shared_by_principal": self.shared_by_principal,
            "recipient_principal": self.recipient_principal,
            "agent_id": self.agent_id,
            "order_id": self.order_id,
            "assignment_revision": self.assignment_revision,
            "workspace": self.workspace,
            "source_path": self.source_path,
            "source_revision": self.source_revision,
            "selection": self.selection,
            "destination": self.destination,
            "allow_remote_disclosure": self.allow_remote_disclosure,
            "state": self.state.code(),
            "open_target": self.open_target,
            "payload_digest": self.payload_digest,
            "content_summary": self.content_summary,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
            "delivered_at": self.delivered_at,
            "revoked_at": self.revoked_at,
            "revision": self.revision,
        });
        self.record_digest = hash_bytes(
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewShareError {
    code: String,
    message: String,
}

impl PreviewShareError {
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

impl From<StorageError> for PreviewShareError {
    fn from(error: StorageError) -> Self {
        Self::new(error.code(), error.detail())
    }
}

#[derive(Clone, Debug)]
pub struct PreviewShareRequest {
    pub direction: PreviewShareDirection,
    pub agent_id: String,
    pub order_id: Option<String>,
    pub assignment_revision: Option<u32>,
    pub workspace: PathBuf,
    pub source_path: PathBuf,
    pub selection: PreviewSelection,
    pub destination: PreviewDestination,
    pub allow_remote_disclosure: bool,
}

/// One bounded disclosure delivered to an authorized recipient. `payload_bytes` contains ONLY
/// the authorized content (selected lines or cropped PNG); it never contains the complete source
/// file, surrounding lines, full image or unrelated metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewTransmission {
    pub share_id: String,
    pub direction: PreviewShareDirection,
    pub recipient_principal: String,
    pub destination: PreviewDestination,
    pub selection: PreviewSelection,
    pub content_kind: String,
    pub content_summary: String,
    pub payload_digest: String,
    pub payload_bytes: Vec<u8>,
    pub content_trust: String,
}

/// Recording fixture seam for local/remote disclosure tests.
pub trait PreviewDisclosureSink {
    fn transmit(&mut self, transmission: &PreviewTransmission);
}

/// A sink that refuses every disclosure; used when no authorized transport is configured.
pub struct DeniedPreviewSink;
impl PreviewDisclosureSink for DeniedPreviewSink {
    fn transmit(&mut self, _transmission: &PreviewTransmission) {}
}

#[derive(Clone)]
pub struct PreviewSharingService {
    store: crate::durable_tasks::SqliteTaskStore,
    profile_id: String,
    orders_root: Option<PathBuf>,
}

impl PreviewSharingService {
    pub fn new(
        store: crate::durable_tasks::SqliteTaskStore,
        profile_id: impl Into<String>,
        orders_root: Option<PathBuf>,
    ) -> Self {
        Self {
            store,
            profile_id: profile_id.into(),
            orders_root,
        }
    }

    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    fn verify_order_for(
        &self,
        principal_id: &str,
        is_owner: bool,
        order_id: Option<&str>,
        assignment_revision: Option<u32>,
    ) -> Result<Option<u32>, PreviewShareError> {
        let Some(order_id) = order_id.filter(|value| !value.trim().is_empty()) else {
            if assignment_revision.is_some() {
                return Err(PreviewShareError::new(
                    "preview_share_invalid_arguments",
                    "assignment_revision requires an authorized order_id.",
                ));
            }
            return Ok(None);
        };
        let Some(root) = &self.orders_root else {
            return Err(PreviewShareError::new(
                "order_scope_not_authorized",
                "Order scope cannot be verified for preview sharing.",
            ));
        };
        let actor = if is_owner {
            OrderActor::owner()
        } else {
            OrderActor::external(principal_id.to_string()).map_err(|_| {
                PreviewShareError::new(
                    "order_scope_not_authorized",
                    "The requested Order scope is not authorized.",
                )
            })?
        };
        let orders = OrderService::new(self.store.clone(), root);
        let detail = orders.get_order(&actor, order_id).map_err(|_| {
            PreviewShareError::new(
                "order_scope_not_authorized",
                "The requested Order scope is not authorized.",
            )
        })?;
        let current = detail.order.current_assignment_revision;
        if let Some(requested) = assignment_revision
            && requested != current
        {
            return Err(PreviewShareError::new(
                "order_assignment_revision_stale",
                "The requested assignment revision is no longer current.",
            ));
        }
        Ok(Some(current))
    }

    fn load_record(&self, id: &str) -> Result<Option<PreviewShareRecord>, PreviewShareError> {
        let json: Option<String> = self.store.database().read(|conn| {
            conn.query_row(
                "SELECT record_json FROM preview_shares WHERE id = ?1 AND profile_id = ?2",
                rusqlite::params![id, self.profile_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)
        })?;
        match json {
            None => Ok(None),
            Some(json) => serde_json::from_str(&json).map(Some).map_err(|_| {
                PreviewShareError::new(
                    "preview_share_storage_corrupt",
                    "Preview share record is invalid.",
                )
            }),
        }
    }

    pub fn load_share(&self, id: &str) -> Result<Option<PreviewShareRecord>, PreviewShareError> {
        self.load_record(id)
    }

    fn save_record(&self, record: &mut PreviewShareRecord) -> Result<(), PreviewShareError> {
        record.revision = record.revision.saturating_add(1);
        record.seal();
        let json = serde_json::to_string(record).map_err(|_| {
            PreviewShareError::new(
                "preview_share_storage_error",
                "Preview share serialization failed.",
            )
        })?;
        self.store.database().write(|tx| {
            tx.execute(
                "INSERT INTO preview_shares(id, profile_id, updated_at, record_revision, record_digest, record_json) \
                 VALUES (?1,?2,?3,?4,?5,?6) \
                 ON CONFLICT(id) DO UPDATE SET updated_at = excluded.updated_at, record_revision = excluded.record_revision, record_digest = excluded.record_digest, record_json = excluded.record_json",
                rusqlite::params![
                    record.id,
                    record.profile_id,
                    record.updated_at,
                    record.revision as i64,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(map_sql_error)?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn list_shares(&self) -> Result<Vec<PreviewShareRecord>, PreviewShareError> {
        let rows: Vec<String> = self.store.database().read(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT record_json FROM preview_shares WHERE profile_id = ?1 ORDER BY updated_at DESC, id ASC LIMIT 100",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([&self.profile_id], |row| row.get::<_, String>(0))
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)
        })?;
        let mut shares = Vec::new();
        for row in rows {
            if let Ok(record) = serde_json::from_str::<PreviewShareRecord>(&row) {
                shares.push(record);
            }
        }
        Ok(shares)
    }

    /// Validate the selection against the actual source and compute the exact authorized payload
    /// digest. Surrounding lines / full image bytes are never returned.
    fn extract_payload(
        workspace: &str,
        source: &str,
        selection: &PreviewSelection,
    ) -> Result<(Vec<u8>, String, String, String), PreviewShareError> {
        let workspace_path = std::fs::canonicalize(workspace).map_err(|_| {
            PreviewShareError::new(
                "source_unavailable",
                "The authorized workspace is unavailable.",
            )
        })?;
        let source_path = std::fs::canonicalize(source).map_err(|_| {
            PreviewShareError::new("source_unavailable", "The preview source is unavailable.")
        })?;
        if !source_path.is_file() || !source_path.starts_with(&workspace_path) {
            return Err(PreviewShareError::new(
                "source_outside_workspace",
                "The preview source is outside the authorized workspace.",
            ));
        }
        let metadata = std::fs::metadata(&source_path).map_err(|_| {
            PreviewShareError::new("source_unavailable", "The preview source is unavailable.")
        })?;
        if metadata.len() > MAX_PREVIEW_SOURCE_BYTES {
            return Err(PreviewShareError::new(
                "source_too_large",
                "The preview source exceeds the bounded size limit.",
            ));
        }
        let bytes = std::fs::read(&source_path).map_err(|_| {
            PreviewShareError::new("source_unavailable", "The preview source is unavailable.")
        })?;
        let source_revision = hash_bytes(&bytes);
        match selection {
            PreviewSelection::CodeLines {
                start_line,
                end_line,
            } => {
                if *start_line == 0 || end_line < start_line {
                    return Err(PreviewShareError::new(
                        "selection_invalid",
                        "Selected line range is invalid.",
                    ));
                }
                let count = end_line
                    .checked_sub(*start_line)
                    .and_then(|value| value.checked_add(1))
                    .unwrap_or(0);
                if count > MAX_PREVIEW_CODE_LINES {
                    return Err(PreviewShareError::new(
                        "selection_too_large",
                        "Selected line range exceeds the bounded preview limit.",
                    ));
                }
                let Ok(text) = std::str::from_utf8(&bytes) else {
                    return Err(PreviewShareError::new(
                        "selection_not_text",
                        "Selected code preview must be a UTF-8 text file.",
                    ));
                };
                let lines: Vec<&str> = text.lines().collect();
                let total = lines.len() as u32;
                if *end_line > total {
                    return Err(PreviewShareError::new(
                        "selection_invalid",
                        "Selected line range is outside the file.",
                    ));
                }
                let start = (*start_line - 1) as usize;
                let end = *end_line as usize;
                let selected = lines[start..end].join("\n");
                if selected.len() > MAX_PREVIEW_CODE_BYTES {
                    return Err(PreviewShareError::new(
                        "selection_too_large",
                        "Selected code fragment exceeds the bounded preview limit.",
                    ));
                }
                let payload = selected.into_bytes();
                let payload_digest = hash_bytes(&payload);
                let summary = format!(
                    "{} of {} ({} bytes, lines {}-{} of {})",
                    selection.content_label(),
                    source_path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("source"),
                    payload.len(),
                    start_line,
                    end_line,
                    total
                );
                Ok((payload, payload_digest, source_revision, summary))
            }
            PreviewSelection::ImageCrop {
                x,
                y,
                width,
                height,
            } => {
                if *width == 0 || *height == 0 {
                    return Err(PreviewShareError::new(
                        "selection_invalid",
                        "Image crop must have a positive size.",
                    ));
                }
                let pixels = u64::from(*width).saturating_mul(u64::from(*height));
                if pixels > MAX_PREVIEW_IMAGE_PIXELS {
                    return Err(PreviewShareError::new(
                        "selection_too_large",
                        "Image crop exceeds the bounded preview limit.",
                    ));
                }
                let image = image::open(&source_path).map_err(|_| {
                    PreviewShareError::new(
                        "selection_not_image",
                        "Selected image preview could not be decoded.",
                    )
                })?;
                let (image_width, image_height) = (image.width(), image.height());
                if x.checked_add(*width)
                    .is_none_or(|value| value > image_width)
                    || y.checked_add(*height)
                        .is_none_or(|value| value > image_height)
                {
                    return Err(PreviewShareError::new(
                        "selection_invalid",
                        "Image crop is outside the source image bounds.",
                    ));
                }
                let cropped = image.crop_imm(*x, *y, *width, *height);
                let rgba = cropped.to_rgba8();
                let raw = rgba.as_raw();
                let payload_digest =
                    hash_bytes(format!("{width}x{height}|{}", hash_bytes(raw)).as_bytes());
                let mut png = Vec::new();
                let mut cursor = Cursor::new(&mut png);
                cropped
                    .write_to(&mut cursor, image::ImageFormat::Png)
                    .map_err(|_| {
                        PreviewShareError::new(
                            "selection_not_image",
                            "Selected image crop could not be encoded.",
                        )
                    })?;
                let summary = format!(
                    "{} of {} ({}x{} source, {} bytes cropped)",
                    selection.content_label(),
                    source_path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("image"),
                    image_width,
                    image_height,
                    png.len()
                );
                Ok((png, payload_digest, source_revision, summary))
            }
        }
    }

    fn validate_workspace_source(
        workspace: &Path,
        source: &Path,
    ) -> Result<(String, String), PreviewShareError> {
        let workspace_canonical = std::fs::canonicalize(workspace).map_err(|_| {
            PreviewShareError::new(
                "source_unavailable",
                "The authorized workspace is unavailable.",
            )
        })?;
        if !workspace_canonical.is_dir() {
            return Err(PreviewShareError::new(
                "source_unavailable",
                "The authorized workspace is not a directory.",
            ));
        }
        let source_canonical = std::fs::canonicalize(source).map_err(|_| {
            PreviewShareError::new("source_unavailable", "The preview source is unavailable.")
        })?;
        if !source_canonical.is_file() || !source_canonical.starts_with(&workspace_canonical) {
            return Err(PreviewShareError::new(
                "source_outside_workspace",
                "The preview source is outside the authorized workspace.",
            ));
        }
        Ok((
            workspace_canonical.to_string_lossy().to_string(),
            source_canonical.to_string_lossy().to_string(),
        ))
    }

    /// Create a visible, revocable share offer. Nothing is disclosed until the recipient accepts
    /// and `transmit_share` rechecks every binding immediately before calling the sink.
    pub fn create_share(
        &self,
        auth: &RoutingAuthorization,
        request: PreviewShareRequest,
        now: i64,
    ) -> Result<PreviewShareRecord, PreviewShareError> {
        if auth.revoked() {
            return Err(PreviewShareError::new(
                "authorization_revoked",
                "Authorization was revoked; no preview share was created.",
            ));
        }
        let agent_id = request.agent_id.trim();
        if agent_id.is_empty() {
            return Err(PreviewShareError::new(
                "preview_share_invalid_arguments",
                "A preview recipient agent is required.",
            ));
        }
        match request.direction {
            PreviewShareDirection::UserToAgent => {
                if !auth.is_owner {
                    return Err(PreviewShareError::new(
                        "owner_required",
                        "Only the local user can invite an agent to a preview.",
                    ));
                }
            }
            PreviewShareDirection::AgentToUser => {
                if auth.is_owner || auth.principal_id != agent_id {
                    return Err(PreviewShareError::new(
                        "agent_identity_mismatch",
                        "An agent preview offer must come from that authenticated agent.",
                    ));
                }
            }
        }
        if let PreviewDestination::RemoteEndpoint { endpoint } = &request.destination
            && (endpoint.trim().is_empty() || endpoint.chars().count() > MAX_PREVIEW_ENDPOINT_CHARS)
        {
            return Err(PreviewShareError::new(
                "preview_destination_invalid",
                "The remote preview destination is invalid.",
            ));
        }
        // The recipient agent must be authorized for the Order scope when one is named.
        let assignment_revision = self.verify_order_for(
            agent_id,
            false,
            request.order_id.as_deref(),
            request.assignment_revision,
        )?;
        let (workspace, source_path) =
            Self::validate_workspace_source(&request.workspace, &request.source_path)?;
        let (_, payload_digest, source_revision, content_summary) =
            Self::extract_payload(&workspace, &source_path, &request.selection)?;
        let (shared_by_principal, recipient_principal) = match request.direction {
            PreviewShareDirection::UserToAgent => (auth.principal_id.clone(), agent_id.to_string()),
            PreviewShareDirection::AgentToUser => (agent_id.to_string(), "owner".to_string()),
        };
        let mut record = PreviewShareRecord {
            schema_version: PREVIEW_SHARE_SCHEMA_VERSION,
            id: format!("psh:{}", rc_core::random::random_hex(10)),
            profile_id: self.profile_id.clone(),
            direction: request.direction,
            shared_by_principal,
            recipient_principal,
            agent_id: agent_id.to_string(),
            order_id: request.order_id.clone(),
            assignment_revision,
            workspace,
            source_path,
            source_revision,
            selection: request.selection,
            destination: request.destination,
            allow_remote_disclosure: request.allow_remote_disclosure,
            state: PreviewShareState::Offered,
            open_target: None,
            payload_digest,
            content_summary,
            created_at: now,
            updated_at: now,
            delivered_at: None,
            revoked_at: None,
            revision: 0,
            record_digest: String::new(),
        };
        self.save_record(&mut record)?;
        Ok(record)
    }

    /// Recipient accepts the offered preview. For agent→user the user chooses where the preview
    /// opens; for user→agent the invited agent accepts.
    pub fn accept_share(
        &self,
        auth: &RoutingAuthorization,
        share_id: &str,
        open_target: Option<PreviewOpenTarget>,
        now: i64,
    ) -> Result<PreviewShareRecord, PreviewShareError> {
        if auth.revoked() {
            return Err(PreviewShareError::new(
                "authorization_revoked",
                "Authorization was revoked; the share cannot be accepted.",
            ));
        }
        let mut record = self.load_record(share_id)?.ok_or_else(|| {
            PreviewShareError::new("preview_share_not_found", "Preview share was not found.")
        })?;
        if record.state == PreviewShareState::Revoked {
            return Err(PreviewShareError::new(
                "share_revoked",
                "The preview share was revoked.",
            ));
        }
        if record.state != PreviewShareState::Offered {
            return Err(PreviewShareError::new(
                "preview_share_invalid_state",
                "Only an offered preview can be accepted.",
            ));
        }
        match record.direction {
            PreviewShareDirection::UserToAgent => {
                if auth.is_owner || auth.principal_id != record.agent_id {
                    return Err(PreviewShareError::new(
                        "agent_identity_mismatch",
                        "Only the invited agent can accept this preview.",
                    ));
                }
                record.open_target = open_target;
            }
            PreviewShareDirection::AgentToUser => {
                if !auth.is_owner {
                    return Err(PreviewShareError::new(
                        "owner_required",
                        "The local user accepts an agent preview offer.",
                    ));
                }
                let target = open_target.ok_or_else(|| {
                    PreviewShareError::new(
                        "preview_open_target_required",
                        "Choose where the preview opens before accepting.",
                    )
                })?;
                record.open_target = Some(target);
            }
        }
        // Recheck Order scope at acceptance as well.
        let revision = self.verify_order_for(
            &record.agent_id,
            false,
            record.order_id.as_deref(),
            record.assignment_revision,
        )?;
        if let Some(revision) = revision {
            record.assignment_revision = Some(revision);
        }
        record.state = PreviewShareState::Accepted;
        record.updated_at = now;
        self.save_record(&mut record)?;
        Ok(record)
    }

    /// Deliver the exact authorized payload. Every authorization and integrity binding is
    /// rechecked immediately before disclosure; any failure returns before the sink is called.
    pub fn transmit_share(
        &self,
        auth: &RoutingAuthorization,
        share_id: &str,
        sink: &mut dyn PreviewDisclosureSink,
        now: i64,
    ) -> Result<PreviewTransmission, PreviewShareError> {
        if auth.revoked() {
            return Err(PreviewShareError::new(
                "authorization_revoked",
                "Authorization was revoked; nothing was transmitted.",
            ));
        }
        let mut record = self.load_record(share_id)?.ok_or_else(|| {
            PreviewShareError::new("preview_share_not_found", "Preview share was not found.")
        })?;
        if record.state == PreviewShareState::Revoked {
            return Err(PreviewShareError::new(
                "share_revoked",
                "The preview share was revoked; nothing was transmitted.",
            ));
        }
        if record.state == PreviewShareState::Delivered {
            return Err(PreviewShareError::new(
                "share_already_delivered",
                "This preview share was already delivered.",
            ));
        }
        if record.state != PreviewShareState::Accepted {
            return Err(PreviewShareError::new(
                "share_not_accepted",
                "The preview share was not accepted by its recipient.",
            ));
        }
        match record.direction {
            PreviewShareDirection::UserToAgent => {
                if auth.is_owner || auth.principal_id != record.agent_id {
                    return Err(PreviewShareError::new(
                        "recipient_identity_mismatch",
                        "Only the invited agent identity may receive this preview.",
                    ));
                }
            }
            PreviewShareDirection::AgentToUser => {
                if !auth.is_owner {
                    return Err(PreviewShareError::new(
                        "recipient_identity_mismatch",
                        "Only the local user may receive an agent preview offer.",
                    ));
                }
            }
        }
        if record.destination.is_remote() && !record.allow_remote_disclosure {
            return Err(PreviewShareError::new(
                "remote_disclosure_not_authorized",
                "Remote disclosure was not explicitly authorized; nothing was transmitted.",
            ));
        }
        // Recheck Order scope/participation/current assignment revision immediately before sending.
        let current_revision = self.verify_order_for(
            &record.agent_id,
            false,
            record.order_id.as_deref(),
            record.assignment_revision,
        )?;
        if let Some(revision) = current_revision {
            if record
                .assignment_revision
                .is_some_and(|stored| stored != revision)
            {
                return Err(PreviewShareError::new(
                    "order_assignment_revision_stale",
                    "The Order assignment changed; the preview share is stale.",
                ));
            }
            record.assignment_revision = Some(revision);
        }
        // Recheck source revision and exact selection digest immediately before transmission.
        let (payload_bytes, payload_digest, source_revision, content_summary) =
            Self::extract_payload(&record.workspace, &record.source_path, &record.selection)
                .map_err(|error| {
                    if error.code() == "source_unavailable" {
                        PreviewShareError::new(
                            "stale_selection",
                            "The preview source changed or disappeared; the share is stale.",
                        )
                    } else {
                        error
                    }
                })?;
        if source_revision != record.source_revision {
            return Err(PreviewShareError::new(
                "stale_selection",
                "The preview source changed; the share is stale and nothing was transmitted.",
            ));
        }
        if payload_digest != record.payload_digest {
            return Err(PreviewShareError::new(
                "selection_mismatch",
                "The authorized selection no longer matches; nothing was transmitted.",
            ));
        }
        let transmission = PreviewTransmission {
            share_id: record.id.clone(),
            direction: record.direction,
            recipient_principal: record.recipient_principal.clone(),
            destination: record.destination.clone(),
            selection: record.selection.clone(),
            content_kind: record.selection.kind_code().to_string(),
            content_summary,
            payload_digest: payload_digest.clone(),
            payload_bytes,
            content_trust: "data_only".into(),
        };
        sink.transmit(&transmission);
        record.state = PreviewShareState::Delivered;
        record.delivered_at = Some(now);
        record.updated_at = now;
        self.save_record(&mut record)?;
        Ok(transmission)
    }

    /// Revoke future access. Content already delivered is not recalled; the state preserves the
    /// delivered timestamp so the UI can say so honestly.
    pub fn revoke_share(
        &self,
        auth: &RoutingAuthorization,
        share_id: &str,
        now: i64,
    ) -> Result<PreviewShareRecord, PreviewShareError> {
        let mut record = self.load_record(share_id)?.ok_or_else(|| {
            PreviewShareError::new("preview_share_not_found", "Preview share was not found.")
        })?;
        if !auth.is_owner
            && auth.principal_id != record.shared_by_principal
            && auth.principal_id != record.agent_id
        {
            return Err(PreviewShareError::new(
                "preview_share_not_authorized",
                "This identity cannot revoke the preview share.",
            ));
        }
        if record.state == PreviewShareState::Revoked {
            return Ok(record);
        }
        record.state = PreviewShareState::Revoked;
        record.revoked_at = Some(now);
        record.updated_at = now;
        self.save_record(&mut record)?;
        Ok(record)
    }

    /// User-visible disclosure summary: recipient, exact content and local/remote destination.
    pub fn disclosure_summary(record: &PreviewShareRecord) -> String {
        format!(
            "{} → {} | {} | {} | destination: {}",
            record.shared_by_principal,
            record.recipient_principal,
            record.selection.content_label(),
            record.content_summary,
            record.destination.code()
        )
    }
}

#[cfg(test)]
mod tests;
