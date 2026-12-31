//! ORD.1 shared drawer artifacts, revision-aware access, comments and decisions.

use super::*;
use rc_core::diff::{DiffLine, diff_lines};
use std::io::Write as _;

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderArtifactRecord {
    pub schema_version: u32,
    pub id: String,
    pub order_id: String,
    pub path: String,
    pub current_revision: u32,
    pub current_sha256: String,
    pub size_bytes: u64,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub last_assignment_revision: u32,
}

impl OrderArtifactRecord {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderArtifactRevision {
    pub schema_version: u32,
    pub artifact_id: String,
    pub order_id: String,
    pub path: String,
    pub revision: u32,
    pub sha256: String,
    pub size_bytes: u64,
    pub author_id: String,
    pub author_kind: String,
    #[serde(default)]
    pub summary: Option<String>,
    pub created_at: i64,
    pub record_digest: String,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub assignment_revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub origin_assignment_revision: u32,
}

impl OrderArtifactRevision {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteArtifactRequest {
    pub path: String,
    pub content: String,
    /// Current artifact revision the writer observed; `0` means create a new artifact. A stale
    /// value is refused without touching the working file (no silent overwrite).
    pub expected_revision: u64,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderArtifactWriteReceipt {
    pub artifact: OrderArtifactRecord,
    pub revision: OrderArtifactRevision,
    pub diff_summary: String,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderArtifactContent {
    pub artifact_id: String,
    pub order_id: String,
    pub path: String,
    pub revision: u32,
    pub is_current: bool,
    pub content: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub author_id: String,
    pub created_at: i64,
    pub summary: Option<String>,
    #[serde(default)]
    pub assignment_revision: u32,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderArtifactDiff {
    pub artifact_id: String,
    pub path: String,
    pub from_revision: u32,
    pub to_revision: u32,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub approximate: bool,
    pub diff: String,
    pub summary: String,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderComment {
    pub schema_version: u32,
    pub id: String,
    pub order_id: String,
    pub author_kind: String,
    pub author_id: String,
    #[serde(default)]
    pub artifact_id: Option<String>,
    #[serde(default)]
    pub artifact_revision: Option<u32>,
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default)]
    pub column: Option<u32>,
    #[serde(default)]
    pub excerpt_digest: Option<String>,
    pub body: String,
    pub created_at: i64,
    pub record_digest: String,
}

impl OrderComment {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentLocationStatus {
    /// Attached to the current artifact revision and the anchored line text is unchanged.
    Current,
    /// The artifact gained newer revisions; attribution is preserved and the location is stale.
    ArtifactChanged,
    /// The anchored line no longer matches (or moved/vanished).
    LineChanged,
    /// The referenced artifact or its committed object is unavailable.
    ArtifactMissing,
    /// Order-level comment without a file location.
    Unanchored,
}

impl CommentLocationStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::ArtifactChanged => "artifact_changed",
            Self::LineChanged => "line_changed",
            Self::ArtifactMissing => "artifact_missing",
            Self::Unanchored => "unanchored",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderCommentView {
    pub comment: OrderComment,
    pub location_status: CommentLocationStatus,
    pub stale: bool,
    #[serde(default)]
    pub current_artifact_revision: Option<u32>,
    #[serde(default)]
    pub current_line_text: Option<String>,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddCommentRequest {
    #[serde(default)]
    pub artifact_id: Option<String>,
    #[serde(default)]
    pub artifact_path: Option<String>,
    #[serde(default)]
    pub artifact_revision: Option<u32>,
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default)]
    pub column: Option<u32>,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderDecision {
    pub schema_version: u32,
    pub id: String,
    pub order_id: String,
    pub author_kind: String,
    pub author_id: String,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub alternatives: Option<String>,
    #[serde(default)]
    pub unresolved: Option<String>,
    pub created_at: i64,
    pub record_digest: String,
}

impl OrderDecision {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

pub(crate) fn parse_artifact(json: &str) -> Result<OrderArtifactRecord, OrderError> {
    let record: OrderArtifactRecord =
        serde_json::from_str(json).map_err(|_| corrupt("Artifact JSON is invalid."))?;
    if !record.verify_digest() {
        return Err(corrupt("Artifact record failed its integrity check."));
    }
    Ok(record)
}

pub(crate) fn parse_artifact_revision(json: &str) -> Result<OrderArtifactRevision, OrderError> {
    let record: OrderArtifactRevision =
        serde_json::from_str(json).map_err(|_| corrupt("Artifact revision JSON is invalid."))?;
    if !record.verify_digest() {
        return Err(corrupt("Artifact revision failed its integrity check."));
    }
    Ok(record)
}

pub(crate) fn parse_comment(json: &str) -> Result<OrderComment, OrderError> {
    let comment: OrderComment =
        serde_json::from_str(json).map_err(|_| corrupt("Comment JSON is invalid."))?;
    if !comment.verify_digest() {
        return Err(corrupt("Comment failed its integrity check."));
    }
    Ok(comment)
}

pub(crate) fn parse_decision(json: &str) -> Result<OrderDecision, OrderError> {
    let decision: OrderDecision =
        serde_json::from_str(json).map_err(|_| corrupt("Decision JSON is invalid."))?;
    if !decision.verify_digest() {
        return Err(corrupt("Decision failed its integrity check."));
    }
    Ok(decision)
}

fn validate_relative_path(path: &str) -> Result<String, OrderError> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_ORDER_PATH_CHARS {
        return Err(invalid("Artifact path is empty or too long."));
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || trimmed.contains('\\') {
        return Err(invalid(
            "Artifact path must use relative forward-slash components.",
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c == ':' || c == '\0')
    {
        return Err(invalid("Artifact path contains forbidden characters."));
    }
    let mut parts = Vec::new();
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(invalid(
                "Artifact path contains an empty or traversal component.",
            ));
        }
        if part.chars().count() > 120
            || part.ends_with('.')
            || part.ends_with(' ')
            || part
                .chars()
                .any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        {
            return Err(invalid(
                "Artifact path component is not a safe portable file name.",
            ));
        }
        let upper = part.to_ascii_uppercase();
        let stem = upper.split('.').next().unwrap_or("");
        let reserved = matches!(stem, "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit());
        if reserved {
            return Err(invalid("Artifact path uses a reserved device name."));
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

fn ensure_no_symlink_components(root: &Path, relative: &str) -> Result<(), OrderError> {
    let mut current = root.to_path_buf();
    for part in relative.split('/') {
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(OrderError::new(
                        "order_artifact_unsafe",
                        "Artifact path traverses a symbolic link.",
                    ));
                }
                if metadata.is_dir() && current != root.join(relative) {
                    // Directory components are allowed only as parents.
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(OrderError::new(
                    "order_artifact_io_error",
                    format!("Artifact path could not be inspected: {error}"),
                ));
            }
        }
    }
    Ok(())
}

fn sync_file(file: &std::fs::File) {
    let _ = file.sync_all();
}

impl OrderService {
    fn drawer_file_path(&self, order_id: &str, relative: &str) -> Result<PathBuf, OrderError> {
        let relative = validate_relative_path(relative)?;
        let root = self.drawer_root(order_id)?;
        std::fs::create_dir_all(&root).map_err(|error| {
            OrderError::new(
                "order_artifact_io_error",
                format!("Order drawer is unavailable: {error}"),
            )
        })?;
        ensure_no_symlink_components(&root, &relative)?;
        Ok(root.join(relative))
    }

    fn object_path(&self, order_id: &str, sha256: &str) -> Result<PathBuf, OrderError> {
        if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(corrupt("Artifact object digest is invalid."));
        }
        Ok(self.objects_root(order_id)?.join(sha256))
    }

    fn store_object(&self, order_id: &str, bytes: &[u8], sha256: &str) -> Result<(), OrderError> {
        let objects = self.objects_root(order_id)?;
        std::fs::create_dir_all(&objects).map_err(|error| {
            OrderError::new(
                "order_artifact_io_error",
                format!("Order object store is unavailable: {error}"),
            )
        })?;
        let path = self.object_path(order_id, sha256)?;
        if path.exists() {
            let existing = std::fs::read(&path).map_err(|error| {
                OrderError::new(
                    "order_artifact_io_error",
                    format!("Stored object could not be read: {error}"),
                )
            })?;
            if sha256_hex(&existing) == sha256 {
                return Ok(());
            }
            return Err(OrderError::new(
                "order_artifact_object_corrupt",
                "Stored object content does not match its digest.",
            ));
        }
        let temp = objects.join(format!(".tmp-{}", rc_core::random::random_hex(8)));
        {
            let mut file = std::fs::File::create(&temp).map_err(|error| {
                OrderError::new(
                    "order_artifact_io_error",
                    format!("Temporary artifact object could not be created: {error}"),
                )
            })?;
            file.write_all(bytes).map_err(|error| {
                OrderError::new(
                    "order_artifact_io_error",
                    format!("Artifact object could not be written: {error}"),
                )
            })?;
            sync_file(&file);
        }
        std::fs::rename(&temp, &path).map_err(|error| {
            let _ = std::fs::remove_file(&temp);
            OrderError::new(
                "order_artifact_io_error",
                format!("Artifact object could not be committed: {error}"),
            )
        })?;
        Ok(())
    }

    fn read_object(
        &self,
        order_id: &str,
        sha256: &str,
        expected_size: u64,
    ) -> Result<Vec<u8>, OrderError> {
        let path = self.object_path(order_id, sha256)?;
        let bytes = std::fs::read(&path).map_err(|_| {
            OrderError::new(
                "order_artifact_object_missing",
                "The committed artifact object is unavailable; the shared drawer may need recovery.",
            )
        })?;
        if bytes.len() as u64 != expected_size || sha256_hex(&bytes) != sha256 {
            return Err(OrderError::new(
                "order_artifact_object_corrupt",
                "Artifact object failed digest or size verification.",
            ));
        }
        Ok(bytes)
    }

    fn materialize_latest(&self, artifact: &OrderArtifactRecord) -> Result<(), OrderError> {
        let bytes = self.read_object(
            &artifact.order_id,
            &artifact.current_sha256,
            artifact.size_bytes,
        )?;
        let target = self.drawer_file_path(&artifact.order_id, &artifact.path)?;
        if let Ok(existing) = std::fs::read(&target)
            && sha256_hex(&existing) == artifact.current_sha256
        {
            return Ok(());
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                OrderError::new(
                    "order_artifact_io_error",
                    format!("Artifact directory could not be created: {error}"),
                )
            })?;
            if let Some(name) = target.file_name().and_then(|name| name.to_str()) {
                let temp = parent.join(format!(".{name}.tmp-{}", rc_core::random::random_hex(6)));
                {
                    let mut file = std::fs::File::create(&temp).map_err(|error| {
                        OrderError::new(
                            "order_artifact_io_error",
                            format!("Temporary drawer file could not be created: {error}"),
                        )
                    })?;
                    file.write_all(&bytes).map_err(|error| {
                        OrderError::new(
                            "order_artifact_io_error",
                            format!("Drawer file could not be written: {error}"),
                        )
                    })?;
                    sync_file(&file);
                }
                std::fs::rename(&temp, &target).map_err(|error| {
                    let _ = std::fs::remove_file(&temp);
                    OrderError::new(
                        "order_artifact_io_error",
                        format!("Drawer file could not be committed atomically: {error}"),
                    )
                })?;
                return Ok(());
            }
        }
        Err(OrderError::new(
            "order_artifact_io_error",
            "Artifact path has no file name.",
        ))
    }

    fn load_artifact_by_id_conn(
        &self,
        conn: &rusqlite::Connection,
        order_id: &str,
        artifact_id: &str,
    ) -> Result<Option<OrderArtifactRecord>, OrderError> {
        let json: Option<String> = conn
            .query_row(
                "SELECT record_json FROM order_artifacts WHERE order_id = ?1 AND id = ?2",
                params![order_id, artifact_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        json.map(|json| parse_artifact(&json)).transpose()
    }

    pub(crate) fn load_artifact_by_path_conn(
        &self,
        conn: &rusqlite::Connection,
        order_id: &str,
        path: &str,
    ) -> Result<Option<OrderArtifactRecord>, OrderError> {
        let json: Option<String> = conn
            .query_row(
                "SELECT record_json FROM order_artifacts WHERE order_id = ?1 AND path = ?2",
                params![order_id, path],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        json.map(|json| parse_artifact(&json)).transpose()
    }

    fn load_artifact_tx(
        &self,
        tx: &Transaction<'_>,
        order_id: &str,
        path: &str,
    ) -> Result<Option<OrderArtifactRecord>, OrderError> {
        let json: Option<String> = tx
            .query_row(
                "SELECT record_json FROM order_artifacts WHERE order_id = ?1 AND path = ?2",
                params![order_id, path],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        json.map(|json| parse_artifact(&json)).transpose()
    }

    fn load_artifact_revision_conn(
        &self,
        conn: &rusqlite::Connection,
        order_id: &str,
        artifact_id: &str,
        revision: u32,
    ) -> Result<Option<OrderArtifactRevision>, OrderError> {
        let json: Option<String> = conn
            .query_row(
                "SELECT record_json FROM order_artifact_revisions \
                 WHERE order_id = ?1 AND artifact_id = ?2 AND revision = ?3",
                params![order_id, artifact_id, revision as i64],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        json.map(|json| parse_artifact_revision(&json)).transpose()
    }

    pub fn list_artifacts(
        &self,
        actor: &OrderActor,
        order_id: &str,
    ) -> Result<Vec<OrderArtifactRecord>, OrderError> {
        self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
            Ok(load_artifacts_conn(conn, order_id)?
                .into_iter()
                .filter(|artifact| super::docs::definition_for_path(&artifact.path).is_none())
                .collect())
        })
    }

    pub fn read_artifact(
        &self,
        actor: &OrderActor,
        order_id: &str,
        artifact_reference: &str,
        revision: Option<u32>,
        now: i64,
    ) -> Result<OrderArtifactContent, OrderError> {
        let _ = now;
        let (artifact, revision_record) = self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
            let artifact = if artifact_reference.starts_with("art:") {
                self.load_artifact_by_id_conn(conn, order_id, artifact_reference)?
            } else {
                let path = validate_relative_path(artifact_reference)?;
                self.load_artifact_by_path_conn(conn, order_id, &path)?
            }
            .ok_or_else(|| {
                OrderError::new("order_artifact_not_found", "The artifact was not found.")
            })?;
            let revision = revision.unwrap_or(artifact.current_revision);
            if revision == 0 {
                return Err(invalid("Artifact revision must be at least 1."));
            }
            let record = self
                .load_artifact_revision_conn(conn, order_id, &artifact.id, revision)?
                .ok_or_else(|| {
                    OrderError::new(
                        "order_artifact_revision_not_found",
                        "The requested artifact revision was not found.",
                    )
                })?;
            Ok((artifact, record))
        })?;
        if revision_record.revision == artifact.current_revision {
            // Repair a missing or interrupted working copy from the committed object; reading
            // never changes the artifact revision.
            self.materialize_latest(&artifact)?;
        }
        let bytes = self.read_object(
            order_id,
            &revision_record.sha256,
            revision_record.size_bytes,
        )?;
        let content = String::from_utf8(bytes).map_err(|_| {
            OrderError::new(
                "order_artifact_encoding_unsupported",
                "This artifact revision is not valid UTF-8 text.",
            )
        })?;
        Ok(OrderArtifactContent {
            artifact_id: artifact.id,
            order_id: artifact.order_id,
            path: artifact.path,
            revision: revision_record.revision,
            is_current: revision_record.revision == artifact.current_revision,
            content,
            sha256: revision_record.sha256,
            size_bytes: revision_record.size_bytes,
            author_id: revision_record.author_id,
            created_at: revision_record.created_at,
            summary: revision_record.summary.clone(),
            assignment_revision: revision_record.assignment_revision,
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        })
    }

    pub fn write_artifact(
        &self,
        actor: &OrderActor,
        order_id: &str,
        request: WriteArtifactRequest,
        now: i64,
    ) -> Result<OrderArtifactWriteReceipt, OrderError> {
        self.write_artifact_inner(actor, order_id, request, now, true, true)
    }

    /// Shared drawer write used by both ordinary artifacts (active orders only) and standard
    /// Order documents, which may be initialized while the order is still being created and edited
    /// while paused. Capability checks, optimistic revisions, object storage and events are identical.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_artifact_inner(
        &self,
        actor: &OrderActor,
        order_id: &str,
        request: WriteArtifactRequest,
        now: i64,
        require_active: bool,
        emit_artifact_event: bool,
    ) -> Result<OrderArtifactWriteReceipt, OrderError> {
        self.write_artifact_inner_with_provenance(
            actor,
            order_id,
            request,
            now,
            require_active,
            emit_artifact_event,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_artifact_inner_with_provenance(
        &self,
        actor: &OrderActor,
        order_id: &str,
        request: WriteArtifactRequest,
        now: i64,
        require_active: bool,
        emit_artifact_event: bool,
        task_provenance: Option<(&str, u32)>,
    ) -> Result<OrderArtifactWriteReceipt, OrderError> {
        let path = validate_relative_path(&request.path)?;
        validate_text(
            "artifact content",
            &request.content,
            MAX_ORDER_ARTIFACT_BYTES,
        )?;
        if let Some(summary) = &request.summary {
            validate_text("change summary", summary, MAX_ORDER_SHORT_TEXT_BYTES)?;
        }
        let bytes = request.content.as_bytes();
        let sha = sha256_hex(bytes);
        let size = bytes.len() as u64;
        // Inspect the current artifact for diffing and event detail without mutating anything.
        let (previous, order_state, _) = self.with_read(|conn| {
            let (order, _) =
                self.authorize_conn(conn, actor, order_id, OrderCapability::EditFiles)?;
            let artifact = self.load_artifact_by_path_conn(conn, order_id, &path)?;
            Ok((artifact, order.state, ()))
        })?;
        let state_allowed = if require_active {
            order_state == OrderState::Active
        } else {
            matches!(
                order_state,
                OrderState::Created
                    | OrderState::Active
                    | OrderState::Paused
                    | OrderState::Completed
            )
        };
        if !state_allowed {
            return Err(OrderError::new(
                "order_not_active",
                if require_active {
                    "Files can be written only while the order is active."
                } else {
                    "Documents can be written only while the order is created, active or paused."
                },
            ));
        }
        let current_revision = previous.as_ref().map(|a| a.current_revision).unwrap_or(0);
        if current_revision as u64 != request.expected_revision {
            return Err(OrderError::new(
                "order_artifact_conflict",
                format!(
                    "Artifact `{path}` is at revision {current_revision}, not {}; reload before writing.",
                    request.expected_revision
                ),
            ));
        }
        let previous_text = if let Some(previous) = &previous {
            let revision = self
                .with_read(|conn| {
                    self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
                    self.load_artifact_revision_conn(
                        conn,
                        order_id,
                        &previous.id,
                        previous.current_revision,
                    )
                })?
                .ok_or_else(|| corrupt("Current artifact revision metadata is missing."))?;
            let old_bytes = self.read_object(order_id, &revision.sha256, revision.size_bytes)?;
            Some(String::from_utf8_lossy(&old_bytes).to_string())
        } else {
            None
        };
        let diff = diff_lines(previous_text.as_deref().unwrap_or(""), &request.content);
        let diff_summary = diff.summary();
        let mut preview = String::new();
        for line in diff.lines.iter().take(24) {
            let rendered = match line {
                DiffLine::Same(text) => format!("  {text}\n"),
                DiffLine::Added(text) => format!("+ {text}\n"),
                DiffLine::Removed(text) => format!("- {text}\n"),
                DiffLine::Skipped(count) => format!("… {count} lines unchanged\n"),
            };
            if preview.len() + rendered.len() > 2000 {
                break;
            }
            preview.push_str(&rendered);
        }
        // Store the immutable object before the metadata transaction. On a revision conflict or
        // interrupted transaction the working file is untouched; an unreferenced object is
        // harmless and content-addressed.
        self.store_object(order_id, bytes, &sha)?;
        let (artifact, revision_record) = self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::EditFiles)?;
            let state_allowed = if require_active {
                order.state == OrderState::Active
            } else {
                matches!(
                    order.state,
                    OrderState::Created
                        | OrderState::Active
                        | OrderState::Paused
                        | OrderState::Completed
                )
            };
            if !state_allowed {
                return Err(OrderError::new(
                    "order_not_active",
                    if require_active {
                        "Files can be written only while the order is active."
                    } else {
                        "Documents can be written only while the order is created, active or paused."
                    },
                ));
            }
            let existing = self.load_artifact_tx(tx, order_id, &path)?;
            let current = existing.as_ref().map(|a| a.current_revision).unwrap_or(0);
            if current as u64 != request.expected_revision {
                return Err(OrderError::new(
                    "order_artifact_conflict",
                    format!(
                        "Artifact `{path}` changed to revision {current}; reload before writing."
                    ),
                ));
            }
            let now_artifact = match existing {
                Some(mut artifact) => {
                    artifact.current_revision = artifact.current_revision.saturating_add(1);
                    artifact.current_sha256 = sha.clone();
                    artifact.size_bytes = size;
                    artifact.updated_at = now;
                    artifact.last_assignment_revision = order.current_assignment_revision;
                    artifact.record_revision = artifact.record_revision.saturating_add(1);
                    artifact.seal();
                    update_artifact_tx(tx, &artifact)?;
                    artifact
                }
                None => {
                    let mut artifact = OrderArtifactRecord {
                        schema_version: ORDER_SCHEMA_VERSION,
                        id: new_id("art"),
                        order_id: order_id.to_string(),
                        path: path.clone(),
                        current_revision: 1,
                        current_sha256: sha.clone(),
                        size_bytes: size,
                        created_by: actor.principal_id().to_string(),
                        created_at: now,
                        updated_at: now,
                        record_revision: 1,
                        record_digest: String::new(),
                        last_assignment_revision: order.current_assignment_revision,
                    };
                    artifact.seal();
                    insert_artifact_tx(tx, &artifact)?;
                    artifact
                }
            };
            let mut revision = OrderArtifactRevision {
                schema_version: ORDER_SCHEMA_VERSION,
                artifact_id: now_artifact.id.clone(),
                order_id: order_id.to_string(),
                path: path.clone(),
                revision: now_artifact.current_revision,
                sha256: sha.clone(),
                size_bytes: size,
                author_id: actor.principal_id().to_string(),
                author_kind: actor.kind_code().to_string(),
                summary: request.summary.clone(),
                created_at: now,
                record_digest: String::new(),
                assignment_revision: order.current_assignment_revision,
                origin_task_id: task_provenance.map(|(task_id, _)| task_id.to_string()),
                origin_assignment_revision: task_provenance
                    .map(|(_, revision)| revision)
                    .unwrap_or(order.current_assignment_revision),
            };
            revision.seal();
            insert_artifact_revision_tx(tx, &revision)?;
            let kind = if now_artifact.current_revision == 1 {
                "artifact_created"
            } else {
                "artifact_updated"
            };
            if emit_artifact_event {
                append_event_refs_tx(
                    tx,
                    &order,
                    actor,
                    kind,
                    &bounded(
                        &format!("{} {} (rev {})", kind, path, revision.revision),
                        200,
                    ),
                    serde_json::json!({
                        "artifact_id": now_artifact.id,
                        "path": path,
                        "revision": revision.revision,
                        "sha256": sha,
                        "size_bytes": size,
                        "summary": request.summary,
                        "diff_summary": diff_summary,
                        "added_lines": diff.added,
                        "removed_lines": diff.removed,
                        "diff_preview": preview,
                        "assignment_revision": revision.assignment_revision,
                        "origin_task_id": revision.origin_task_id,
                        "origin_assignment_revision": revision.origin_assignment_revision,
                    }),
                    OrderEventRefs {
                        task_id: revision.origin_task_id.as_deref(),
                        artifact_id: Some(&now_artifact.id),
                        artifact_revision: Some(revision.revision),
                        scope: Some("artifact"),
                        assignment_revision: Some(revision.origin_assignment_revision),
                        ..OrderEventRefs::default()
                    },
                    now,
                )?;
            }
            Ok((now_artifact, revision))
        })?;
        // Materialize the latest revision into the shared drawer only after the metadata commit.
        // A failure here leaves the committed object readable and repairable via read_artifact.
        self.materialize_latest(&artifact)?;
        Ok(OrderArtifactWriteReceipt {
            artifact,
            revision: revision_record,
            diff_summary,
            added_lines: diff.added,
            removed_lines: diff.removed,
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        })
    }

    pub fn diff_artifact(
        &self,
        actor: &OrderActor,
        order_id: &str,
        artifact_reference: &str,
        from_revision: Option<u32>,
        to_revision: Option<u32>,
    ) -> Result<OrderArtifactDiff, OrderError> {
        let to = self.read_artifact(actor, order_id, artifact_reference, to_revision, 0)?;
        let from_rev = match from_revision {
            Some(revision) => revision,
            None if to.revision > 1 => to.revision - 1,
            None => 0,
        };
        let from_text = if from_rev == 0 {
            String::new()
        } else {
            self.read_artifact(actor, order_id, artifact_reference, Some(from_rev), 0)?
                .content
        };
        let diff = diff_lines(&from_text, &to.content);
        let mut out = String::new();
        for line in &diff.raw {
            match line {
                DiffLine::Same(text) => out.push_str(&format!("  {text}\n")),
                DiffLine::Added(text) => out.push_str(&format!("+ {text}\n")),
                DiffLine::Removed(text) => out.push_str(&format!("- {text}\n")),
                DiffLine::Skipped(count) => out.push_str(&format!("… {count} lines\n")),
            }
            if out.len() > 32 * 1024 {
                out.truncate(32 * 1024);
                break;
            }
        }
        Ok(OrderArtifactDiff {
            artifact_id: to.artifact_id,
            path: to.path,
            from_revision: from_rev,
            to_revision: to.revision,
            added_lines: diff.added,
            removed_lines: diff.removed,
            approximate: diff.approximate,
            diff: out,
            summary: diff.summary(),
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        })
    }

    pub(crate) fn comment_view_conn(
        &self,
        conn: &rusqlite::Connection,
        order: &OrderRecord,
        comment: OrderComment,
    ) -> Result<OrderCommentView, OrderError> {
        let Some(artifact_id) = comment.artifact_id.as_deref() else {
            return Ok(OrderCommentView {
                comment,
                location_status: CommentLocationStatus::Unanchored,
                stale: false,
                current_artifact_revision: None,
                current_line_text: None,
                content_trust: ORDER_CONTENT_TRUST.to_string(),
            });
        };
        let Some(artifact) = self.load_artifact_by_id_conn(conn, &order.id, artifact_id)? else {
            return Ok(OrderCommentView {
                comment,
                location_status: CommentLocationStatus::ArtifactMissing,
                stale: true,
                current_artifact_revision: None,
                current_line_text: None,
                content_trust: ORDER_CONTENT_TRUST.to_string(),
            });
        };
        let current_rev = artifact.current_revision;
        let Some(revision_record) =
            self.load_artifact_revision_conn(conn, &order.id, artifact_id, current_rev)?
        else {
            return Ok(OrderCommentView {
                comment,
                location_status: CommentLocationStatus::ArtifactMissing,
                stale: true,
                current_artifact_revision: Some(current_rev),
                current_line_text: None,
                content_trust: ORDER_CONTENT_TRUST.to_string(),
            });
        };
        let text = self
            .read_object(
                &order.id,
                &revision_record.sha256,
                revision_record.size_bytes,
            )
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        let current_line_text = match (text.as_deref(), comment.line) {
            (Some(text), Some(line)) if line >= 1 => {
                text.lines().nth((line - 1) as usize).map(str::to_string)
            }
            _ => None,
        };
        let line_matches = match (&comment.excerpt_digest, &current_line_text) {
            (Some(expected), Some(line)) => sha256_hex(line.as_bytes()) == *expected,
            (None, _) => true,
            _ => false,
        };
        let revision_changed = comment.artifact_revision != Some(current_rev);
        let (status, stale) = if comment.line.is_none() {
            if revision_changed {
                (CommentLocationStatus::ArtifactChanged, true)
            } else {
                (CommentLocationStatus::Current, false)
            }
        } else if !line_matches {
            (CommentLocationStatus::LineChanged, true)
        } else if revision_changed {
            (CommentLocationStatus::ArtifactChanged, true)
        } else {
            (CommentLocationStatus::Current, false)
        };
        Ok(OrderCommentView {
            comment,
            location_status: status,
            stale,
            current_artifact_revision: Some(current_rev),
            current_line_text,
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        })
    }

    pub fn add_comment(
        &self,
        actor: &OrderActor,
        order_id: &str,
        request: AddCommentRequest,
        now: i64,
    ) -> Result<OrderCommentView, OrderError> {
        validate_required("comment body", &request.body, MAX_ORDER_COMMENT_BYTES)?;
        if request.artifact_path.is_some() && request.artifact_id.is_some() {
            return Err(invalid(
                "Specify either artifact_id or artifact_path, not both.",
            ));
        }
        if request.line.is_some()
            && request.artifact_id.is_none()
            && request.artifact_path.is_none()
        {
            return Err(invalid("A line comment must reference an artifact."));
        }
        if let Some(column) = request.column
            && column == 0
        {
            return Err(invalid("Comment column is 1-based."));
        }
        let mut created = None;
        self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::Comment)?;
            if order.state == OrderState::Cancelled {
                return Err(OrderError::new(
                    "order_not_active",
                    "Comments are not accepted on a cancelled order.",
                ));
            }
            let mut artifact_ref: Option<(String, String, u32, Option<String>)> = None;
            if request.artifact_id.is_some() || request.artifact_path.is_some() {
                let artifact = if let Some(id) = &request.artifact_id {
                    self.load_artifact_by_id_conn(tx, order_id, id)?
                } else {
                    let path = validate_relative_path(
                        request.artifact_path.as_deref().unwrap_or_default(),
                    )?;
                    self.load_artifact_by_path_conn(tx, order_id, &path)?
                }
                .ok_or_else(|| {
                    OrderError::new("order_artifact_not_found", "Referenced artifact was not found.")
                })?;
                if let Some(expected) = request.artifact_revision
                    && expected != artifact.current_revision
                {
                    return Err(OrderError::new(
                        "order_artifact_conflict",
                        format!(
                            "Comment targets artifact revision {expected}, but the current revision is {}.",
                            artifact.current_revision
                        ),
                    ));
                }
                let revision = self
                    .load_artifact_revision_conn(tx, order_id, &artifact.id, artifact.current_revision)?
                    .ok_or_else(|| corrupt("Current artifact revision metadata is missing."))?;
                let bytes = self.read_object(order_id, &revision.sha256, revision.size_bytes)?;
                let text = String::from_utf8(bytes).map_err(|_| {
                    OrderError::new(
                        "order_artifact_encoding_unsupported",
                        "Line comments require a UTF-8 text artifact.",
                    )
                })?;
                let mut excerpt_digest = None;
                if let Some(line) = request.line {
                    if line == 0 {
                        return Err(invalid("Comment line is 1-based."));
                    }
                    let lines: Vec<&str> = text.lines().collect();
                    let Some(line_text) = lines.get((line - 1) as usize) else {
                        return Err(invalid(format!(
                            "Line {line} is outside artifact `{}` ({} lines).",
                            artifact.path,
                            lines.len()
                        )));
                    };
                    if let Some(column) = request.column
                        && column as usize > line_text.chars().count() + 1
                    {
                        return Err(invalid("Comment column is outside the selected line."));
                    }
                    excerpt_digest = Some(sha256_hex(line_text.as_bytes()));
                }
                artifact_ref = Some((artifact.id.clone(), artifact.path.clone(), artifact.current_revision, excerpt_digest));
            } else if request.artifact_revision.is_some() || request.column.is_some() {
                return Err(invalid("Artifact revision/column requires an artifact reference."));
            }
            let mut comment = OrderComment {
                schema_version: ORDER_SCHEMA_VERSION,
                id: new_id("ocmt"),
                order_id: order_id.to_string(),
                author_kind: actor.kind_code().to_string(),
                author_id: actor.principal_id().to_string(),
                artifact_id: artifact_ref.as_ref().map(|r| r.0.clone()),
                artifact_revision: artifact_ref.as_ref().map(|r| r.2),
                line: request.line,
                column: request.column,
                excerpt_digest: artifact_ref.as_ref().and_then(|r| r.3.clone()),
                body: request.body.trim().to_string(),
                created_at: now,
                record_digest: String::new(),
            };
            comment.seal();
            let json = serde_json::to_string(&comment).map_err(|_| corrupt("serialize comment"))?;
            tx.execute(
                "INSERT INTO order_comments(id, order_id, author_kind, author_id, artifact_id, \
                 artifact_revision, line, column_no, excerpt_digest, body, created_at, \
                 record_digest, record_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                params![
                    comment.id,
                    comment.order_id,
                    comment.author_kind,
                    comment.author_id,
                    comment.artifact_id,
                    comment.artifact_revision.map(|value| value as i64),
                    comment.line.map(|value| value as i64),
                    comment.column.map(|value| value as i64),
                    comment.excerpt_digest,
                    comment.body,
                    comment.created_at,
                    comment.record_digest,
                    json,
                ],
            )
            .map_err(map_sql_error)?;
            append_event_refs_tx(
                tx,
                &order,
                actor,
                "comment_added",
                &bounded(&comment.body, 160),
                serde_json::json!({
                    "comment_id": comment.id,
                    "artifact_id": comment.artifact_id,
                    "artifact_revision": comment.artifact_revision,
                    "path": artifact_ref.as_ref().map(|r| r.1.clone()),
                    "line": comment.line,
                    "column": comment.column,
                    "replans_order": false,
                    "automatic_inference": false,
                }),
                OrderEventRefs {
                    artifact_id: comment.artifact_id.as_deref(),
                    artifact_revision: comment.artifact_revision,
                    scope: Some("comment"),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            created = Some((order, comment));
            Ok(())
        })?;
        let (order, comment) = created.expect("comment created");
        self.with_read(|conn| self.comment_view_conn(conn, &order, comment))
    }

    pub fn list_comments(
        &self,
        actor: &OrderActor,
        order_id: &str,
    ) -> Result<Vec<OrderCommentView>, OrderError> {
        self.with_read(|conn| {
            let (order, _) = self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
            let comments = load_comments_conn(conn, order_id)?;
            let mut views = Vec::new();
            for comment in comments {
                views.push(self.comment_view_conn(conn, &order, comment)?);
            }
            Ok(views)
        })
    }

    pub fn add_decision(
        &self,
        actor: &OrderActor,
        order_id: &str,
        request: AddDecisionRequest,
        now: i64,
    ) -> Result<OrderDecision, OrderError> {
        validate_required("decision title", &request.title, MAX_ORDER_TITLE_CHARS * 4)?;
        if request.title.chars().count() > MAX_ORDER_TITLE_CHARS {
            return Err(invalid("Decision title is too long."));
        }
        validate_required("decision body", &request.body, MAX_ORDER_COMMENT_BYTES)?;
        if let Some(alternatives) = &request.alternatives {
            validate_text("alternatives", alternatives, MAX_ORDER_SHORT_TEXT_BYTES)?;
        }
        if let Some(unresolved) = &request.unresolved {
            validate_text(
                "unresolved objections",
                unresolved,
                MAX_ORDER_SHORT_TEXT_BYTES,
            )?;
        }
        let mut created = None;
        self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::Comment)?;
            if order.state == OrderState::Cancelled {
                return Err(OrderError::new(
                    "order_not_active",
                    "Decisions are not accepted on a cancelled order.",
                ));
            }
            let mut decision = OrderDecision {
                schema_version: ORDER_SCHEMA_VERSION,
                id: new_id("odec"),
                order_id: order_id.to_string(),
                author_kind: actor.kind_code().to_string(),
                author_id: actor.principal_id().to_string(),
                title: request.title.trim().to_string(),
                body: request.body.trim().to_string(),
                alternatives: request.alternatives.clone(),
                unresolved: request.unresolved.clone(),
                created_at: now,
                record_digest: String::new(),
            };
            decision.seal();
            let json =
                serde_json::to_string(&decision).map_err(|_| corrupt("serialize decision"))?;
            tx.execute(
                "INSERT INTO order_decisions(id, order_id, author_kind, author_id, title, \
                 created_at, record_digest, record_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    decision.id,
                    decision.order_id,
                    decision.author_kind,
                    decision.author_id,
                    decision.title,
                    decision.created_at,
                    decision.record_digest,
                    json,
                ],
            )
            .map_err(map_sql_error)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "decision_recorded",
                &bounded(&decision.title, 160),
                serde_json::json!({
                    "decision_id": decision.id,
                    "title": decision.title,
                    "unresolved": decision.unresolved,
                }),
                None,
                None,
                None,
                now,
            )?;
            created = Some(decision);
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(created.expect("decision created"))
    }
}

pub(crate) fn load_artifact_revisions_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderArtifactRevision>, OrderError> {
    let mut statement = conn
        .prepare(
            "SELECT record_json FROM order_artifact_revisions WHERE order_id = ?1 \
             ORDER BY path ASC, revision ASC",
        )
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    rows.into_iter()
        .map(|json| {
            serde_json::from_str::<OrderArtifactRevision>(&json)
                .map_err(|_| corrupt("parse artifact revision"))
        })
        .collect()
}

fn insert_artifact_tx(
    tx: &Transaction<'_>,
    artifact: &OrderArtifactRecord,
) -> Result<(), OrderError> {
    let json = serde_json::to_string(artifact).map_err(|_| corrupt("serialize artifact"))?;
    tx.execute(
        "INSERT INTO order_artifacts(id, order_id, path, current_revision, current_sha256, \
         size_bytes, created_by, created_at, updated_at, record_revision, record_digest, record_json) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            artifact.id,
            artifact.order_id,
            artifact.path,
            artifact.current_revision as i64,
            artifact.current_sha256,
            artifact.size_bytes as i64,
            artifact.created_by,
            artifact.created_at,
            artifact.updated_at,
            artifact.record_revision as i64,
            artifact.record_digest,
            json,
        ],
    )
    .map_err(map_sql_error)?;
    Ok(())
}

fn update_artifact_tx(
    tx: &Transaction<'_>,
    artifact: &OrderArtifactRecord,
) -> Result<(), OrderError> {
    let json = serde_json::to_string(artifact).map_err(|_| corrupt("serialize artifact"))?;
    tx.execute(
        "UPDATE order_artifacts SET path = ?1, current_revision = ?2, current_sha256 = ?3, \
         size_bytes = ?4, updated_at = ?5, record_revision = ?6, record_digest = ?7, \
         record_json = ?8 WHERE id = ?9 AND order_id = ?10",
        params![
            artifact.path,
            artifact.current_revision as i64,
            artifact.current_sha256,
            artifact.size_bytes as i64,
            artifact.updated_at,
            artifact.record_revision as i64,
            artifact.record_digest,
            json,
            artifact.id,
            artifact.order_id,
        ],
    )
    .map_err(map_sql_error)?;
    Ok(())
}

fn insert_artifact_revision_tx(
    tx: &Transaction<'_>,
    revision: &OrderArtifactRevision,
) -> Result<(), OrderError> {
    let json =
        serde_json::to_string(revision).map_err(|_| corrupt("serialize artifact revision"))?;
    tx.execute(
        "INSERT INTO order_artifact_revisions(artifact_id, order_id, revision, path, sha256, \
         size_bytes, author_id, author_kind, summary, created_at, record_digest, record_json) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            revision.artifact_id,
            revision.order_id,
            revision.revision as i64,
            revision.path,
            revision.sha256,
            revision.size_bytes as i64,
            revision.author_id,
            revision.author_kind,
            revision.summary,
            revision.created_at,
            revision.record_digest,
            json,
        ],
    )
    .map_err(map_sql_error)?;
    Ok(())
}
