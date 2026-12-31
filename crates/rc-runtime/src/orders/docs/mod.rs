//! ORD.2 standard Order documents, templates, structured projections and reconciliation.
//!
//! Authoritative state contract:
//! - Structured Order state (order record, assignment revisions, participants, Task links/results,
//!   evidence metadata, decisions, checkpoints, events and structured questions/blockers) is
//!   authoritative for every fact projected into a managed block.
//! - Markdown outside `rcommander:managed` markers is participant-authored and authoritative as
//!   prose; synchronization preserves it byte-for-byte.
//! - Inside managed markers the Markdown is a generated projection. External edits there are
//!   detected by digest, preserved, and exposed as an explicit conflict requiring reconciliation;
//!   they are never silently overwritten. `keep_manual` freezes that block as a manual override;
//!   `accept_generated` moves the manual text into participant-owned `Reconciled manual notes`
//!   before refreshing the block.
//! - Document content is stored as ordinary shared-drawer artifacts (`<Name>.md`) so immutable
//!   revisions, SHA-256 objects, diffs, optimistic revision checks and interrupted-write repair
//!   are reused rather than duplicated. No inference is triggered by document operations.

mod markdown;
mod render;
mod templates;

#[cfg(test)]
mod tests;

use self::markdown::{
    append_reconciliation_note, extract_section, normalize_newlines, parse_managed_blocks,
    replace_managed_blocks,
};
use self::render::{ProjectionData, render_document_blocks, render_handover_brief};
pub(crate) use self::templates::definition_for_path;
use self::templates::{
    ORDER_DOCUMENT_DEFINITIONS, ORDER_DOCUMENT_TEMPLATE_VERSION, OrderDocumentDefinition,
    OrderDocumentRequirement, OrderDocumentTemplateVariant, block_title, build_document_template,
    definition_for_key, upgrade_document_content,
};
use super::*;
use crate::durable_tasks::TaskStore;
use std::collections::BTreeMap;

pub use self::templates::OrderDocumentTemplateVariant as DocumentTemplateVariant;
use super::issues::{OrderIssue, OrderIssueKind, OrderIssueStatus};

pub const ORDER_DOCUMENT_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_HANDOVER_BRIEF_BYTES: usize = 6_000;
pub const MAX_DOCUMENT_SECTION_BYTES: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderDocumentState {
    Active,
    Removed,
}

impl OrderDocumentState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Removed => "removed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentAvailability {
    Available,
    NotCreated,
    RemovedIntentionally,
    MissingUnexpectedly,
}

impl DocumentAvailability {
    pub fn code(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::NotCreated => "not_created",
            Self::RemovedIntentionally => "removed_intentionally",
            Self::MissingUnexpectedly => "missing_unexpectedly",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentBlockState {
    pub generated_sha256: String,
    #[serde(default)]
    pub overridden: bool,
    #[serde(default)]
    pub override_sha256: Option<String>,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderDocumentConflict {
    pub id: String,
    pub block_id: String,
    pub detected_at: i64,
    pub manual_sha256: String,
    pub manual_content: String,
    pub generated_content: String,
    pub resolved: bool,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub resolved_by: Option<String>,
    #[serde(default)]
    pub resolved_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderDocumentRecord {
    pub schema_version: u32,
    pub id: String,
    pub order_id: String,
    pub doc_key: String,
    pub path: String,
    pub template_version: u32,
    pub template_variant: OrderDocumentTemplateVariant,
    pub state: OrderDocumentState,
    #[serde(default)]
    pub artifact_id: Option<String>,
    pub last_synced_revision: u32,
    pub last_synced_sha256: String,
    #[serde(default)]
    pub blocks: BTreeMap<String, DocumentBlockState>,
    #[serde(default)]
    pub conflicts: Vec<OrderDocumentConflict>,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub removed_by: Option<String>,
    #[serde(default)]
    pub removed_at: Option<i64>,
    #[serde(default)]
    pub remove_reason: Option<String>,
    pub record_revision: u64,
    pub record_digest: String,
}

impl OrderDocumentRecord {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
    pub fn open_conflicts(&self) -> impl Iterator<Item = &OrderDocumentConflict> {
        self.conflicts.iter().filter(|conflict| !conflict.resolved)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderDocumentSummary {
    pub doc_key: String,
    pub path: String,
    pub title: String,
    pub purpose: String,
    pub requirement: OrderDocumentRequirement,
    pub essential_for_variant: bool,
    pub mapped_names: Vec<String>,
    pub availability: DocumentAvailability,
    pub template_version: Option<u32>,
    pub latest_template_version: u32,
    pub template_variant: Option<OrderDocumentTemplateVariant>,
    pub artifact_revision: Option<u32>,
    pub updated_at: Option<i64>,
    pub stale_blocks: Vec<String>,
    pub overridden_blocks: Vec<String>,
    pub open_conflicts: usize,
    pub template_update_available: bool,
    pub editable: bool,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderDocumentBlockView {
    pub id: String,
    pub title: String,
    pub stale: bool,
    pub overridden: bool,
    pub conflicted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderDocumentView {
    pub summary: OrderDocumentSummary,
    /// Full document content, or the requested section when `section` was supplied.
    pub content: String,
    #[serde(default)]
    pub section: Option<String>,
    #[serde(default)]
    pub markers_error: Option<String>,
    pub blocks: Vec<OrderDocumentBlockView>,
    pub conflicts: Vec<OrderDocumentConflict>,
    pub content_trust: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentConflictResolution {
    AcceptGenerated,
    KeepManual,
}

impl DocumentConflictResolution {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "accept_generated" | "accept-generated" | "accept" => Self::AcceptGenerated,
            "keep_manual" | "keep-manual" | "keep" => Self::KeepManual,
            _ => return None,
        })
    }
    pub fn code(self) -> &'static str {
        match self {
            Self::AcceptGenerated => "accept_generated",
            Self::KeepManual => "keep_manual",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderDocumentSyncOutcome {
    pub order_id: String,
    pub doc_key: String,
    pub changed: bool,
    pub synced_blocks: Vec<String>,
    pub preserved_blocks: Vec<String>,
    pub open_conflicts: usize,
    pub artifact_revision: Option<u32>,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderDocumentsSyncReport {
    pub order_id: String,
    pub outcomes: Vec<OrderDocumentSyncOutcome>,
    pub changed_documents: usize,
    pub total_open_conflicts: usize,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentHandoverBrief {
    pub order_id: String,
    pub assignment_revision: u32,
    pub document_path: String,
    #[serde(default)]
    pub artifact_revision: Option<u32>,
    pub content: String,
    pub generated_at: i64,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderDocumentExport {
    pub summary: OrderDocumentSummary,
    #[serde(default)]
    pub content: Option<String>,
    pub content_trust: String,
}

fn parse_document(json: &str) -> Result<OrderDocumentRecord, OrderError> {
    let record: OrderDocumentRecord =
        serde_json::from_str(json).map_err(|_| corrupt("Order document JSON is invalid."))?;
    if record.schema_version > ORDER_DOCUMENT_SCHEMA_VERSION || !record.verify_digest() {
        return Err(corrupt("Order document record failed its integrity check."));
    }
    Ok(record)
}

fn load_document_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
    doc_key: &str,
) -> Result<Option<OrderDocumentRecord>, OrderError> {
    let json: Option<String> = conn
        .query_row(
            "SELECT record_json FROM order_documents WHERE order_id = ?1 AND doc_key = ?2",
            params![order_id, doc_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| OrderError::from(map_sql_error(error)))?;
    json.map(|json| parse_document(&json)).transpose()
}

fn load_document_tx(
    tx: &Transaction<'_>,
    order_id: &str,
    doc_key: &str,
) -> Result<Option<OrderDocumentRecord>, OrderError> {
    let json: Option<String> = tx
        .query_row(
            "SELECT record_json FROM order_documents WHERE order_id = ?1 AND doc_key = ?2",
            params![order_id, doc_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| OrderError::from(map_sql_error(error)))?;
    json.map(|json| parse_document(&json)).transpose()
}

pub(crate) fn load_documents_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderDocumentRecord>, OrderError> {
    let mut statement = conn
        .prepare("SELECT record_json FROM order_documents WHERE order_id = ?1 ORDER BY doc_key ASC")
        .map_err(|error| OrderError::from(map_sql_error(error)))?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(|error| OrderError::from(map_sql_error(error)))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| OrderError::from(map_sql_error(error)))?;
    rows.iter().map(|json| parse_document(json)).collect()
}

fn insert_document_tx(
    tx: &Transaction<'_>,
    record: &OrderDocumentRecord,
) -> Result<(), OrderError> {
    let json = serde_json::to_string(record).map_err(|_| corrupt("serialize order document"))?;
    tx.execute(
        "INSERT INTO order_documents(order_id, doc_key, doc_id, path, template_version, \
         template_variant, state, artifact_id, updated_at, record_revision, record_digest, record_json) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            record.order_id,
            record.doc_key,
            record.id,
            record.path,
            record.template_version as i64,
            record.template_variant.code(),
            record.state.code(),
            record.artifact_id,
            record.updated_at,
            record.record_revision as i64,
            record.record_digest,
            json,
        ],
    )
    .map_err(|error| OrderError::from(map_sql_error(error)))?;
    Ok(())
}

fn update_document_tx_checked(
    tx: &Transaction<'_>,
    record: &OrderDocumentRecord,
    expected_record_revision: u64,
) -> Result<(), OrderError> {
    let json = serde_json::to_string(record).map_err(|_| corrupt("serialize order document"))?;
    let updated = tx
        .execute(
            "UPDATE order_documents SET path = ?1, template_version = ?2, template_variant = ?3, \
             state = ?4, artifact_id = ?5, updated_at = ?6, record_revision = ?7, \
             record_digest = ?8, record_json = ?9 \
             WHERE order_id = ?10 AND doc_key = ?11 AND record_revision = ?12",
            params![
                record.path,
                record.template_version as i64,
                record.template_variant.code(),
                record.state.code(),
                record.artifact_id,
                record.updated_at,
                record.record_revision as i64,
                record.record_digest,
                json,
                record.order_id,
                record.doc_key,
                expected_record_revision as i64,
            ],
        )
        .map_err(|error| OrderError::from(map_sql_error(error)))?;
    if updated == 0 {
        return Err(OrderError::new(
            "order_document_conflict",
            "Document metadata changed concurrently; reload and retry.",
        ));
    }
    Ok(())
}

fn header_template_version(content: &str) -> Option<u32> {
    let line = content
        .lines()
        .find(|line| line.starts_with("<!-- rcommander:document "))?;
    let rest = line.split("template=\"").nth(1)?;
    let value = rest.split('"').next()?;
    value.parse().ok()
}

impl OrderService {
    fn order_variant(
        &self,
        data: &ProjectionData,
        explicit: Option<OrderDocumentTemplateVariant>,
    ) -> OrderDocumentTemplateVariant {
        if let Some(record) = data
            .documents
            .iter()
            .find(|record| record.state == OrderDocumentState::Active)
        {
            return record.template_variant;
        }
        explicit.unwrap_or_else(|| {
            OrderDocumentTemplateVariant::infer(
                &data.detail.order.title,
                &data.detail.order.description,
                &data.detail.assignment.assignment,
            )
        })
    }

    fn projection_data(
        &self,
        actor: &OrderActor,
        order_id: &str,
    ) -> Result<ProjectionData, OrderError> {
        let detail = self.get_order(actor, order_id)?;
        let issues = self.list_issues(actor, order_id)?.issues;
        let mut evidence_by_task = BTreeMap::new();
        for link in &detail.task_links {
            let evidence = self
                .store
                .list_evidence(&link.task_id, 64)
                .map_err(OrderError::from)?;
            evidence_by_task.insert(link.task_id.clone(), evidence);
        }
        let (documents, all_artifacts) = self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
            Ok((
                load_documents_conn(conn, order_id)?,
                load_artifacts_conn(conn, order_id)?,
            ))
        })?;
        Ok(ProjectionData {
            detail,
            issues,
            evidence_by_task,
            documents,
            all_artifacts,
        })
    }

    fn document_editable(
        &self,
        data: &ProjectionData,
        actor: &OrderActor,
        _order_id: &str,
    ) -> bool {
        if data.detail.order.state == OrderState::Cancelled {
            return false;
        }
        if actor.is_owner() {
            return true;
        }
        data.detail
            .participants
            .iter()
            .find(|participant| participant.principal_id == actor.principal_id())
            .is_some_and(|participant| {
                participant.state == ParticipantState::Active
                    && participant
                        .capabilities
                        .contains(&OrderCapability::EditFiles)
            })
    }

    fn build_summary(
        &self,
        data: &ProjectionData,
        actor: &OrderActor,
        definition: &OrderDocumentDefinition,
        record: Option<&OrderDocumentRecord>,
        variant: Option<OrderDocumentTemplateVariant>,
    ) -> OrderDocumentSummary {
        let effective_variant = variant
            .or_else(|| record.map(|record| record.template_variant))
            .unwrap_or_else(|| self.order_variant(data, None));
        let editable = self.document_editable(data, actor, &data.detail.order.id);
        let mut availability = DocumentAvailability::NotCreated;
        let mut artifact_revision = None;
        let mut stale_blocks = Vec::new();
        let mut overridden_blocks = Vec::new();
        let mut open_conflicts = 0usize;
        let mut template_update_available = false;
        let mut template_version = None;
        let mut updated_at = None;
        if let Some(record) = record {
            template_version = Some(record.template_version);
            updated_at = Some(record.updated_at);
            match record.state {
                OrderDocumentState::Removed => {
                    availability = DocumentAvailability::RemovedIntentionally;
                }
                OrderDocumentState::Active => {
                    template_update_available =
                        record.template_version < ORDER_DOCUMENT_TEMPLATE_VERSION;
                    open_conflicts = record.open_conflicts().count();
                    let artifact = data.all_artifacts.iter().find(|artifact| {
                        record
                            .artifact_id
                            .as_deref()
                            .map(|id| artifact.id == id)
                            .unwrap_or(false)
                            || artifact.path == record.path
                    });
                    if let Some(artifact) = artifact {
                        availability = DocumentAvailability::Available;
                        artifact_revision = Some(artifact.current_revision);
                    } else {
                        availability = DocumentAvailability::MissingUnexpectedly;
                    }
                    let generated = render_document_blocks(data, definition.key, effective_variant);
                    for block_id in definition.blocks {
                        let block_state = record.blocks.get(*block_id);
                        let current_generated = generated
                            .get(*block_id)
                            .map(|text| sha256_hex(text.as_bytes()))
                            .unwrap_or_default();
                        if block_state.is_some_and(|state| state.overridden) {
                            overridden_blocks.push((*block_id).to_string());
                        } else if block_state.map(|state| state.generated_sha256.as_str())
                            != Some(current_generated.as_str())
                        {
                            stale_blocks.push((*block_id).to_string());
                        }
                    }
                }
            }
        }
        OrderDocumentSummary {
            doc_key: definition.key.to_string(),
            path: definition.path.to_string(),
            title: definition.title.to_string(),
            purpose: definition.purpose.to_string(),
            requirement: definition.requirement,
            essential_for_variant: definition.requirement.is_essential(effective_variant),
            mapped_names: definition
                .mapped_names
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            availability,
            template_version,
            latest_template_version: ORDER_DOCUMENT_TEMPLATE_VERSION,
            template_variant: record.map(|record| record.template_variant).or(variant),
            artifact_revision,
            updated_at,
            stale_blocks,
            overridden_blocks,
            open_conflicts,
            template_update_available,
            editable,
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        }
    }

    pub fn list_documents(
        &self,
        actor: &OrderActor,
        order_id: &str,
    ) -> Result<Vec<OrderDocumentSummary>, OrderError> {
        let data = self.projection_data(actor, order_id)?;
        let variant = self.order_variant(&data, None);
        let mut out = Vec::new();
        for definition in ORDER_DOCUMENT_DEFINITIONS {
            let record = data
                .documents
                .iter()
                .find(|record| record.doc_key == definition.key);
            out.push(self.build_summary(&data, actor, definition, record, Some(variant)));
        }
        Ok(out)
    }

    fn load_active_record(
        &self,
        actor: &OrderActor,
        order_id: &str,
        doc_key: &str,
        capability: OrderCapability,
    ) -> Result<OrderDocumentRecord, OrderError> {
        let record = self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, capability)?;
            load_document_conn(conn, order_id, doc_key)
        })?;
        let Some(record) = record else {
            return Err(OrderError::new(
                "order_document_not_created",
                "This standard document has not been created for the order.",
            ));
        };
        if record.state == OrderDocumentState::Removed {
            return Err(OrderError::new(
                "order_document_removed",
                "This optional document was intentionally removed; restore it explicitly to recreate it.",
            ));
        }
        Ok(record)
    }

    pub fn read_document(
        &self,
        actor: &OrderActor,
        order_id: &str,
        doc_key: &str,
        section: Option<&str>,
        now: i64,
    ) -> Result<OrderDocumentView, OrderError> {
        let definition = definition_for_key(doc_key)
            .ok_or_else(|| invalid(format!("unknown standard document `{doc_key}`")))?;
        let record = self.load_active_record(actor, order_id, doc_key, OrderCapability::View)?;
        let artifact = self.read_artifact(actor, order_id, &record.path, None, now)?;
        let content = normalize_newlines(&artifact.content);
        let parsed = parse_managed_blocks(&content);
        let markers_error = parsed.as_ref().err().cloned();
        let data = self.projection_data(actor, order_id)?;
        let record_latest = data
            .documents
            .iter()
            .find(|item| item.doc_key == doc_key)
            .cloned()
            .unwrap_or(record);
        let summary = self.build_summary(&data, actor, definition, Some(&record_latest), None);
        let generated = render_document_blocks(&data, doc_key, record_latest.template_variant);
        let mut blocks = Vec::new();
        let mut current_blocks: BTreeMap<String, String> = BTreeMap::new();
        if let Ok(parsed) = &parsed {
            for block in parsed {
                current_blocks.insert(block.id.clone(), block.inner.clone());
            }
        }
        for block_id in definition.blocks {
            let generated_digest = generated
                .get(*block_id)
                .map(|text| sha256_hex(text.as_bytes()))
                .unwrap_or_default();
            let current_digest = current_blocks
                .get(*block_id)
                .map(|text| sha256_hex(text.as_bytes()));
            let state = record_latest.blocks.get(*block_id);
            let stale = !state.is_some_and(|state| state.overridden)
                && state.map(|state| state.generated_sha256.as_str())
                    != Some(generated_digest.as_str());
            blocks.push(OrderDocumentBlockView {
                id: (*block_id).to_string(),
                title: block_title(doc_key, block_id).to_string(),
                stale: stale || current_digest.as_deref() != Some(generated_digest.as_str()),
                overridden: state.is_some_and(|state| state.overridden),
                conflicted: record_latest
                    .conflicts
                    .iter()
                    .any(|conflict| !conflict.resolved && conflict.block_id == *block_id),
            });
        }
        let (returned_content, returned_section) = match section {
            Some(requested) => {
                let extracted = extract_section(&content, requested, MAX_DOCUMENT_SECTION_BYTES)
                    .ok_or_else(|| {
                        OrderError::new(
                            "order_document_section_not_found",
                            "The requested managed block or heading was not found in this document.",
                        )
                    })?;
                (extracted, Some(requested.to_string()))
            }
            None => (content, None),
        };
        Ok(OrderDocumentView {
            summary,
            content: returned_content,
            section: returned_section,
            markers_error,
            blocks,
            conflicts: record_latest.conflicts.clone(),
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        })
    }

    fn record_block_states_from_content(
        content: &str,
        timestamp: i64,
    ) -> Result<BTreeMap<String, DocumentBlockState>, OrderError> {
        let parsed = parse_managed_blocks(content).map_err(|error| {
            OrderError::new(
                "order_document_markers_invalid",
                format!("Managed block markers are invalid: {error}"),
            )
        })?;
        let mut blocks = BTreeMap::new();
        for block in parsed {
            blocks.insert(
                block.id.clone(),
                DocumentBlockState {
                    generated_sha256: sha256_hex(block.inner.as_bytes()),
                    overridden: false,
                    override_sha256: None,
                    updated_at: timestamp,
                },
            );
        }
        Ok(blocks)
    }

    fn initialize_one(
        &self,
        actor: &OrderActor,
        order_id: &str,
        definition: &OrderDocumentDefinition,
        explicit_variant: Option<OrderDocumentTemplateVariant>,
        now: i64,
    ) -> Result<(), OrderError> {
        let data = self.projection_data(actor, order_id)?;
        let variant = self.order_variant(&data, explicit_variant);
        let existing = data
            .documents
            .iter()
            .find(|record| record.doc_key == definition.key)
            .cloned();
        if let Some(record) = &existing {
            if record.state == OrderDocumentState::Removed {
                return Ok(());
            }
            // Active record: repair an unexpectedly missing artifact/working copy if possible.
            if self
                .read_artifact(actor, order_id, &record.path, None, now)
                .is_ok()
            {
                return Ok(());
            }
            let artifact_row_exists = self.with_read(|conn| {
                self.authorize_conn(conn, actor, order_id, OrderCapability::EditFiles)?;
                Ok(self
                    .load_artifact_by_path_conn(conn, order_id, &record.path)?
                    .is_some())
            })?;
            if artifact_row_exists {
                // Artifact metadata exists but its committed object is unavailable; fail closed
                // instead of silently replacing possible participant content.
                return Err(OrderError::new(
                    "order_document_unrecoverable",
                    format!(
                        "Document `{}` metadata exists but its committed content is unavailable.",
                        record.path
                    ),
                ));
            }
            let drawer_file = self.drawer_root(order_id)?.join(&record.path);
            let content = match std::fs::read_to_string(&drawer_file) {
                Ok(text) => normalize_newlines(&text),
                Err(_) => {
                    let generated = render_document_blocks(&data, definition.key, variant);
                    build_document_template(definition, variant, &generated)
                }
            };
            let blocks = Self::record_block_states_from_content(&content, now).unwrap_or_default();
            let receipt = match self.write_artifact_inner(
                actor,
                order_id,
                WriteArtifactRequest {
                    path: record.path.clone(),
                    content: content.clone(),
                    expected_revision: 0,
                    summary: Some("Recover missing standard Order document".into()),
                },
                now,
                false,
                false,
            ) {
                Ok(receipt) => receipt,
                Err(error) if error.code() == "order_artifact_conflict" => return Ok(()),
                Err(error) => return Err(error),
            };
            let mut updated = record.clone();
            updated.artifact_id = Some(receipt.artifact.id.clone());
            updated.last_synced_revision = receipt.revision.revision;
            updated.last_synced_sha256 = receipt.artifact.current_sha256.clone();
            updated.blocks = blocks;
            updated.template_version = ORDER_DOCUMENT_TEMPLATE_VERSION;
            updated.template_variant = variant;
            updated.updated_at = now;
            updated.record_revision = updated.record_revision.saturating_add(1);
            updated.seal();
            let expected = record.record_revision;
            self.with_write(|tx| {
                let (order, _) =
                    self.authorize_tx(tx, actor, order_id, OrderCapability::EditFiles)?;
                update_document_tx_checked(tx, &updated, expected)?;
                append_event_tx(
                    tx,
                    &order,
                    actor,
                    "document_recovered",
                    &format!("Recovered missing document {}", record.path),
                    serde_json::json!({
                        "doc_key": definition.key,
                        "path": record.path,
                        "artifact_revision": receipt.revision.revision,
                    }),
                    None,
                    Some(&receipt.artifact.id),
                    Some(receipt.revision.revision),
                    now,
                )?;
                Ok(())
            })?;
            return Ok(());
        }
        // No metadata record: adopt an existing shared-drawer artifact at the standard path
        // without overwriting participant-authored content, or create the starter template.
        let existing_artifact = data
            .all_artifacts
            .iter()
            .find(|artifact| artifact.path == definition.path)
            .cloned();
        if let Some(artifact) = existing_artifact {
            let content = self
                .read_artifact(actor, order_id, &artifact.path, None, now)
                .map(|read| normalize_newlines(&read.content))?;
            let blocks = Self::record_block_states_from_content(&content, now).unwrap_or_default();
            let template_version = header_template_version(&content).unwrap_or(0);
            let mut record = OrderDocumentRecord {
                schema_version: ORDER_DOCUMENT_SCHEMA_VERSION,
                id: new_id("odoc"),
                order_id: order_id.to_string(),
                doc_key: definition.key.to_string(),
                path: definition.path.to_string(),
                template_version,
                template_variant: variant,
                state: OrderDocumentState::Active,
                artifact_id: Some(artifact.id.clone()),
                last_synced_revision: artifact.current_revision,
                last_synced_sha256: artifact.current_sha256.clone(),
                blocks,
                conflicts: Vec::new(),
                created_by: actor.principal_id().to_string(),
                created_at: now,
                updated_at: now,
                removed_by: None,
                removed_at: None,
                remove_reason: None,
                record_revision: 1,
                record_digest: String::new(),
            };
            record.seal();
            let inserted = self.with_write(|tx| {
                let (order, _) =
                    self.authorize_tx(tx, actor, order_id, OrderCapability::EditFiles)?;
                if load_document_tx(tx, order_id, definition.key)?.is_some() {
                    return Ok(false);
                }
                insert_document_tx(tx, &record)?;
                append_event_tx(
                    tx,
                    &order,
                    actor,
                    "document_adopted",
                    &format!(
                        "Adopted existing shared-drawer document {}",
                        definition.path
                    ),
                    serde_json::json!({
                        "doc_key": definition.key,
                        "path": definition.path,
                        "artifact_id": artifact.id,
                        "artifact_revision": artifact.current_revision,
                    }),
                    None,
                    Some(&artifact.id),
                    Some(artifact.current_revision),
                    now,
                )?;
                Ok(true)
            });
            match inserted {
                Ok(_) => return Ok(()),
                Err(error) => {
                    if self
                        .with_read(|conn| {
                            self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
                            load_document_conn(conn, order_id, definition.key)
                        })?
                        .is_some()
                    {
                        return Ok(());
                    }
                    return Err(error);
                }
            }
        }
        let generated = render_document_blocks(&data, definition.key, variant);
        let content = build_document_template(definition, variant, &generated);
        let blocks = Self::record_block_states_from_content(&content, now)?;
        let receipt = match self.write_artifact_inner(
            actor,
            order_id,
            WriteArtifactRequest {
                path: definition.path.to_string(),
                content,
                expected_revision: 0,
                summary: Some(format!("Initialize standard document {}", definition.path)),
            },
            now,
            false,
            false,
        ) {
            Ok(receipt) => receipt,
            Err(error) if error.code() == "order_artifact_conflict" => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut record = OrderDocumentRecord {
            schema_version: ORDER_DOCUMENT_SCHEMA_VERSION,
            id: new_id("odoc"),
            order_id: order_id.to_string(),
            doc_key: definition.key.to_string(),
            path: definition.path.to_string(),
            template_version: ORDER_DOCUMENT_TEMPLATE_VERSION,
            template_variant: variant,
            state: OrderDocumentState::Active,
            artifact_id: Some(receipt.artifact.id.clone()),
            last_synced_revision: receipt.revision.revision,
            last_synced_sha256: receipt.artifact.current_sha256.clone(),
            blocks,
            conflicts: Vec::new(),
            created_by: actor.principal_id().to_string(),
            created_at: now,
            updated_at: now,
            removed_by: None,
            removed_at: None,
            remove_reason: None,
            record_revision: 1,
            record_digest: String::new(),
        };
        record.seal();
        let inserted = self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::EditFiles)?;
            if load_document_tx(tx, order_id, definition.key)?.is_some() {
                return Ok(false);
            }
            insert_document_tx(tx, &record)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "document_initialized",
                &format!(
                    "Document {} initialized (template v{}, variant {})",
                    definition.path,
                    ORDER_DOCUMENT_TEMPLATE_VERSION,
                    variant.code()
                ),
                serde_json::json!({
                    "doc_key": definition.key,
                    "path": definition.path,
                    "artifact_id": receipt.artifact.id,
                    "artifact_revision": receipt.revision.revision,
                    "template_version": ORDER_DOCUMENT_TEMPLATE_VERSION,
                    "template_variant": variant.code(),
                }),
                None,
                Some(&receipt.artifact.id),
                Some(receipt.revision.revision),
                now,
            )?;
            Ok(true)
        });
        match inserted {
            Ok(_) => Ok(()),
            Err(error) => {
                if self
                    .with_read(|conn| {
                        self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
                        load_document_conn(conn, order_id, definition.key)
                    })?
                    .is_some()
                {
                    Ok(())
                } else {
                    Err(error)
                }
            }
        }
    }

    fn initialize_documents_internal(
        &self,
        actor: &OrderActor,
        order_id: &str,
        explicit_variant: Option<OrderDocumentTemplateVariant>,
        now: i64,
        limit: Option<usize>,
    ) -> Result<Vec<OrderDocumentSummary>, OrderError> {
        let data = self.projection_data(actor, order_id)?;
        self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::EditFiles)?;
            Ok(())
        })?;
        if data.detail.order.state == OrderState::Cancelled {
            return Err(OrderError::new(
                "order_not_active",
                "Documents cannot be initialized on a cancelled order.",
            ));
        }
        let variant = self.order_variant(&data, explicit_variant);
        let mut processed = 0usize;
        for definition in ORDER_DOCUMENT_DEFINITIONS {
            if !definition.requirement.is_essential(variant) {
                continue;
            }
            if limit.is_some_and(|max| processed >= max) {
                break;
            }
            self.initialize_one(actor, order_id, definition, Some(variant), now)?;
            processed += 1;
        }
        self.list_documents(actor, order_id)
    }

    pub fn initialize_documents(
        &self,
        actor: &OrderActor,
        order_id: &str,
        explicit_variant: Option<OrderDocumentTemplateVariant>,
        now: i64,
    ) -> Result<Vec<OrderDocumentSummary>, OrderError> {
        self.initialize_documents_internal(actor, order_id, explicit_variant, now, None)
    }

    /// Idempotent internal call used by `create_order`; failures are recorded by the caller rather
    /// than turning an already-committed order creation into an ambiguous error.
    pub(crate) fn initialize_documents_after_create(
        &self,
        actor: &OrderActor,
        order_id: &str,
        now: i64,
    ) -> Result<Vec<OrderDocumentSummary>, OrderError> {
        self.initialize_documents_internal(actor, order_id, None, now, None)
    }

    pub fn create_document(
        &self,
        actor: &OrderActor,
        order_id: &str,
        doc_key: &str,
        explicit_variant: Option<OrderDocumentTemplateVariant>,
        now: i64,
    ) -> Result<OrderDocumentView, OrderError> {
        let definition = definition_for_key(doc_key)
            .ok_or_else(|| invalid(format!("unknown standard document `{doc_key}`")))?;
        let data = self.projection_data(actor, order_id)?;
        let variant = self.order_variant(&data, explicit_variant);
        let existing = data
            .documents
            .iter()
            .find(|record| record.doc_key == doc_key)
            .cloned();
        if let Some(record) = &existing
            && record.state == OrderDocumentState::Active
        {
            return Err(OrderError::new(
                "order_document_exists",
                "This document already exists; use version-checked editing instead of overwriting it.",
            ));
        }
        let generated = render_document_blocks(&data, doc_key, variant);
        let content = build_document_template(definition, variant, &generated);
        let blocks = Self::record_block_states_from_content(&content, now)?;
        let artifact = data
            .all_artifacts
            .iter()
            .find(|artifact| artifact.path == definition.path)
            .cloned();
        let expected_revision = artifact
            .as_ref()
            .map(|artifact| artifact.current_revision as u64)
            .unwrap_or(0);
        let receipt = match self.write_artifact_inner(
            actor,
            order_id,
            WriteArtifactRequest {
                path: definition.path.to_string(),
                content,
                expected_revision,
                summary: Some(if existing.is_some() {
                    format!("Restore standard document {}", definition.path)
                } else {
                    format!("Create standard document {}", definition.path)
                }),
            },
            now,
            false,
            false,
        ) {
            Ok(receipt) => receipt,
            Err(error) if error.code() == "order_artifact_conflict" => {
                return Err(OrderError::new(
                    "order_document_conflict",
                    "The document file changed concurrently; reload before creating or restoring it.",
                ));
            }
            Err(error) => return Err(error),
        };
        let restored = existing.is_some();
        let record_result = self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::EditFiles)?;
            let current = load_document_tx(tx, order_id, doc_key)?;
            if let Some(record) = current {
                if record.state == OrderDocumentState::Active {
                    return Err(OrderError::new(
                        "order_document_exists",
                        "This document already exists.",
                    ));
                }
                let expected = record.record_revision;
                let mut updated = record;
                updated.state = OrderDocumentState::Active;
                updated.template_version = ORDER_DOCUMENT_TEMPLATE_VERSION;
                updated.template_variant = variant;
                updated.artifact_id = Some(receipt.artifact.id.clone());
                updated.last_synced_revision = receipt.revision.revision;
                updated.last_synced_sha256 = receipt.artifact.current_sha256.clone();
                updated.blocks = blocks;
                updated.conflicts.clear();
                updated.updated_at = now;
                updated.removed_by = None;
                updated.removed_at = None;
                updated.remove_reason = None;
                updated.record_revision = updated.record_revision.saturating_add(1);
                updated.seal();
                update_document_tx_checked(tx, &updated, expected)?;
            } else {
                let mut record = OrderDocumentRecord {
                    schema_version: ORDER_DOCUMENT_SCHEMA_VERSION,
                    id: new_id("odoc"),
                    order_id: order_id.to_string(),
                    doc_key: doc_key.to_string(),
                    path: definition.path.to_string(),
                    template_version: ORDER_DOCUMENT_TEMPLATE_VERSION,
                    template_variant: variant,
                    state: OrderDocumentState::Active,
                    artifact_id: Some(receipt.artifact.id.clone()),
                    last_synced_revision: receipt.revision.revision,
                    last_synced_sha256: receipt.artifact.current_sha256.clone(),
                    blocks,
                    conflicts: Vec::new(),
                    created_by: actor.principal_id().to_string(),
                    created_at: now,
                    updated_at: now,
                    removed_by: None,
                    removed_at: None,
                    remove_reason: None,
                    record_revision: 1,
                    record_digest: String::new(),
                };
                record.seal();
                insert_document_tx(tx, &record)?;
            }
            append_event_tx(
                tx,
                &order,
                actor,
                if restored {
                    "document_restored"
                } else {
                    "document_created"
                },
                &format!(
                    "{} standard document {}",
                    if restored { "Restored" } else { "Created" },
                    definition.path
                ),
                serde_json::json!({
                    "doc_key": doc_key,
                    "path": definition.path,
                    "artifact_id": receipt.artifact.id,
                    "artifact_revision": receipt.revision.revision,
                    "template_version": ORDER_DOCUMENT_TEMPLATE_VERSION,
                    "template_variant": variant.code(),
                }),
                None,
                Some(&receipt.artifact.id),
                Some(receipt.revision.revision),
                now,
            )?;
            Ok(())
        });
        record_result?;
        self.read_document(actor, order_id, doc_key, None, now)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn write_document(
        &self,
        actor: &OrderActor,
        order_id: &str,
        doc_key: &str,
        content: &str,
        expected_revision: u64,
        summary: Option<String>,
        now: i64,
    ) -> Result<OrderDocumentView, OrderError> {
        let definition = definition_for_key(doc_key)
            .ok_or_else(|| invalid(format!("unknown standard document `{doc_key}`")))?;
        let record =
            self.load_active_record(actor, order_id, doc_key, OrderCapability::EditFiles)?;
        let current = self.read_artifact(actor, order_id, &record.path, None, now)?;
        if current.revision as u64 != expected_revision {
            return Err(OrderError::new(
                "order_artifact_conflict",
                format!(
                    "Document `{}` is at revision {}, not {expected_revision}; reload before saving.",
                    record.path, current.revision
                ),
            ));
        }
        let normalized = normalize_newlines(content);
        validate_text("document content", &normalized, MAX_ORDER_ARTIFACT_BYTES)?;
        let existing_blocks = parse_managed_blocks(&current.content).map_err(|error| {
            OrderError::new(
                "order_document_markers_invalid",
                format!("Existing document markers are invalid: {error}"),
            )
        })?;
        let new_blocks = parse_managed_blocks(&normalized).map_err(|error| {
            OrderError::new(
                "order_document_markers_invalid",
                format!("Managed block markers in the submitted content are invalid: {error}"),
            )
        })?;
        let new_map: BTreeMap<String, String> = new_blocks
            .into_iter()
            .map(|block| (block.id, block.inner))
            .collect();
        let existing_map: BTreeMap<String, String> = existing_blocks
            .into_iter()
            .map(|block| (block.id, block.inner))
            .collect();
        for block_id in definition.blocks {
            let Some(expected_inner) = existing_map.get(*block_id) else {
                return Err(OrderError::new(
                    "order_document_markers_invalid",
                    format!("Existing document is missing managed block `{block_id}`."),
                ));
            };
            let Some(submitted_inner) = new_map.get(*block_id) else {
                return Err(OrderError::new(
                    "order_document_markers_invalid",
                    format!("Submitted document is missing managed block `{block_id}`."),
                ));
            };
            if normalize_newlines(submitted_inner) != normalize_newlines(expected_inner) {
                return Err(OrderError::new(
                    "order_document_managed_section_protected",
                    format!(
                        "Managed block `{block_id}` is generated from structured Order state and cannot be edited directly. Use reconciliation after an external edit."
                    ),
                ));
            }
        }
        for block_id in new_map.keys() {
            if !definition.blocks.contains(&block_id.as_str()) {
                return Err(OrderError::new(
                    "order_document_markers_invalid",
                    format!("Unknown managed block `{block_id}` for `{doc_key}`."),
                ));
            }
        }
        let receipt = self.write_artifact_inner(
            actor,
            order_id,
            WriteArtifactRequest {
                path: record.path.clone(),
                content: normalized,
                expected_revision,
                summary: summary.or_else(|| Some(format!("Edit document {}", record.path))),
            },
            now,
            false,
            false,
        )?;
        let mut updated = record.clone();
        updated.last_synced_revision = receipt.revision.revision;
        updated.last_synced_sha256 = receipt.artifact.current_sha256.clone();
        updated.updated_at = now;
        updated.record_revision = updated.record_revision.saturating_add(1);
        updated.seal();
        let expected = record.record_revision;
        self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::EditFiles)?;
            update_document_tx_checked(tx, &updated, expected)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "document_updated",
                &format!(
                    "Document {} edited (rev {})",
                    record.path, receipt.revision.revision
                ),
                serde_json::json!({
                    "doc_key": doc_key,
                    "path": record.path,
                    "artifact_id": receipt.artifact.id,
                    "artifact_revision": receipt.revision.revision,
                    "summary": receipt.revision.summary,
                }),
                None,
                Some(&receipt.artifact.id),
                Some(receipt.revision.revision),
                now,
            )?;
            Ok(())
        })?;
        self.read_document(actor, order_id, doc_key, None, now)
    }

    fn sync_document_internal(
        &self,
        actor: &OrderActor,
        order_id: &str,
        doc_key: &str,
        now: i64,
    ) -> Result<OrderDocumentSyncOutcome, OrderError> {
        let definition = definition_for_key(doc_key)
            .ok_or_else(|| invalid(format!("unknown standard document `{doc_key}`")))?;
        let record =
            self.load_active_record(actor, order_id, doc_key, OrderCapability::EditFiles)?;
        let current = self.read_artifact(actor, order_id, &record.path, None, now)?;
        let content = normalize_newlines(&current.content);
        let parsed = parse_managed_blocks(&content).map_err(|error| {
            OrderError::new(
                "order_document_markers_invalid",
                format!(
                    "Document `{}` has invalid managed markers; no content was changed: {error}",
                    record.path
                ),
            )
        })?;
        let current_blocks: BTreeMap<String, String> = parsed
            .into_iter()
            .map(|block| (block.id, block.inner))
            .collect();
        for block_id in definition.blocks {
            if !current_blocks.contains_key(*block_id) {
                return Err(OrderError::new(
                    "order_document_markers_invalid",
                    format!(
                        "Document `{}` is missing managed block `{block_id}`; no content was changed.",
                        record.path
                    ),
                ));
            }
        }
        let data = self.projection_data(actor, order_id)?;
        let generated = render_document_blocks(&data, doc_key, record.template_variant);
        let blocks_before = record.blocks.clone();
        let mut blocks = record.blocks.clone();
        let mut conflicts = record.conflicts.clone();
        let mut replacements = BTreeMap::new();
        let mut synced_blocks = Vec::new();
        let mut preserved_blocks = Vec::new();
        let mut new_conflict = false;
        let mut conflict_changed = false;
        for block_id in definition.blocks {
            let existing_inner = current_blocks.get(*block_id).cloned().unwrap_or_default();
            let generated_inner = generated
                .get(*block_id)
                .cloned()
                .unwrap_or_else(|| "_No structured data recorded yet._\n".into());
            let current_sha = sha256_hex(existing_inner.as_bytes());
            let generated_sha = sha256_hex(generated_inner.as_bytes());
            let state = blocks.get(*block_id).cloned();
            let overridden = state.as_ref().is_some_and(|state| state.overridden);
            let baseline = state
                .as_ref()
                .map(|state| {
                    if state.overridden {
                        state
                            .override_sha256
                            .clone()
                            .unwrap_or_else(|| state.generated_sha256.clone())
                    } else {
                        state.generated_sha256.clone()
                    }
                })
                .unwrap_or_default();
            let open_index = conflicts
                .iter()
                .position(|conflict| !conflict.resolved && conflict.block_id == *block_id);
            if overridden {
                if current_sha != baseline {
                    // An overridden block was edited again: preserve and record a conflict.
                    if let Some(index) = open_index {
                        if conflicts[index].manual_sha256 != current_sha
                            || conflicts[index].generated_content != generated_inner
                        {
                            conflicts[index].manual_sha256 = current_sha.clone();
                            conflicts[index].manual_content = existing_inner.clone();
                            conflicts[index].generated_content = generated_inner.clone();
                            conflicts[index].detected_at = now;
                            conflict_changed = true;
                        }
                    } else {
                        conflicts.push(OrderDocumentConflict {
                            id: new_id("odconf"),
                            block_id: (*block_id).to_string(),
                            detected_at: now,
                            manual_sha256: current_sha.clone(),
                            manual_content: existing_inner.clone(),
                            generated_content: generated_inner.clone(),
                            resolved: false,
                            resolution: None,
                            resolved_by: None,
                            resolved_at: None,
                        });
                        new_conflict = true;
                        conflict_changed = true;
                    }
                    preserved_blocks.push((*block_id).to_string());
                    continue;
                }
                preserved_blocks.push((*block_id).to_string());
                continue;
            }
            // If an external/manual edit matches neither the stored baseline nor the freshly
            // generated projection, it is a participant edit inside a managed block.
            if current_sha != baseline && current_sha != generated_sha {
                if let Some(index) = open_index {
                    if conflicts[index].manual_sha256 != current_sha
                        || conflicts[index].generated_content != generated_inner
                    {
                        conflicts[index].manual_sha256 = current_sha.clone();
                        conflicts[index].manual_content = existing_inner.clone();
                        conflicts[index].generated_content = generated_inner.clone();
                        conflicts[index].detected_at = now;
                        conflict_changed = true;
                    }
                } else {
                    conflicts.push(OrderDocumentConflict {
                        id: new_id("odconf"),
                        block_id: (*block_id).to_string(),
                        detected_at: now,
                        manual_sha256: current_sha.clone(),
                        manual_content: existing_inner.clone(),
                        generated_content: generated_inner.clone(),
                        resolved: false,
                        resolution: None,
                        resolved_by: None,
                        resolved_at: None,
                    });
                    new_conflict = true;
                    conflict_changed = true;
                }
                preserved_blocks.push((*block_id).to_string());
                continue;
            }
            if current_sha == generated_sha {
                // Already matches the projection (including recovery after a crash between the
                // artifact commit and metadata update): heal state without a conflict.
                if let Some(index) = open_index {
                    conflicts.remove(index);
                    conflict_changed = true;
                }
                let next_state = DocumentBlockState {
                    generated_sha256: generated_sha.clone(),
                    overridden: false,
                    override_sha256: None,
                    updated_at: now,
                };
                if blocks.get(*block_id) != Some(&next_state) {
                    blocks.insert((*block_id).to_string(), next_state);
                }
                continue;
            }
            if current_sha == baseline {
                // Clean baseline: refresh the generated projection while preserving outside text.
                if open_index.is_none() {
                    replacements.insert((*block_id).to_string(), generated_inner.clone());
                }
                blocks.insert(
                    (*block_id).to_string(),
                    DocumentBlockState {
                        generated_sha256: generated_sha.clone(),
                        overridden: false,
                        override_sha256: None,
                        updated_at: now,
                    },
                );
                synced_blocks.push((*block_id).to_string());
            }
        }
        let mut changed = false;
        let mut artifact_revision = current.revision;
        let new_content = if replacements.is_empty() {
            None
        } else {
            Some(
                replace_managed_blocks(&content, &replacements).map_err(|error| {
                    OrderError::new(
                        "order_document_markers_invalid",
                        format!("Managed block replacement failed: {error}"),
                    )
                })?,
            )
        };
        if let Some(new_content) = &new_content
            && normalize_newlines(new_content) != content
        {
            let receipt = self
                    .write_artifact_inner(
                        actor,
                        order_id,
                        WriteArtifactRequest {
                            path: record.path.clone(),
                            content: new_content.clone(),
                            expected_revision: current.revision as u64,
                            summary: Some(format!("Synchronize managed sections of {}", record.path)),
                        },
                        now,
                        false,
                        false,
                    )
                    .map_err(|error| {
                        if error.code() == "order_artifact_conflict" {
                            OrderError::new(
                                "order_artifact_conflict",
                                "The document changed while synchronization was in progress; reload and sync again.",
                            )
                        } else {
                            error
                        }
                    })?;
            artifact_revision = receipt.revision.revision;
            changed = true;
        }
        let blocks_changed = blocks != blocks_before;
        let mut updated = record.clone();
        updated.blocks = blocks;
        updated.conflicts = conflicts;
        updated.last_synced_revision = artifact_revision;
        updated.last_synced_sha256 = if changed {
            sha256_hex(normalize_newlines(new_content.as_deref().unwrap_or(&content)).as_bytes())
        } else {
            current.sha256.clone()
        };
        updated.updated_at = now;
        if changed || conflict_changed || blocks_changed {
            updated.record_revision = updated.record_revision.saturating_add(1);
        }
        updated.seal();
        let expected = record.record_revision;
        let open_conflicts = updated.open_conflicts().count();
        if changed || conflict_changed || blocks_changed {
            self.with_write(|tx| {
                let (order, _) =
                    self.authorize_tx(tx, actor, order_id, OrderCapability::EditFiles)?;
                update_document_tx_checked(tx, &updated, expected)?;
                if changed {
                    append_event_tx(
                        tx,
                        &order,
                        actor,
                        "document_synced",
                        &format!(
                            "Document {} synchronized (rev {artifact_revision})",
                            record.path
                        ),
                        serde_json::json!({
                            "doc_key": doc_key,
                            "path": record.path,
                            "synced_blocks": synced_blocks,
                            "preserved_blocks": preserved_blocks,
                            "artifact_revision": artifact_revision,
                            "open_conflicts": open_conflicts,
                        }),
                        None,
                        record.artifact_id.as_deref(),
                        Some(artifact_revision),
                        now,
                    )?;
                }
                if new_conflict || (conflict_changed && open_conflicts > 0) {
                    append_event_tx(
                        tx,
                        &order,
                        actor,
                        "document_sync_conflict",
                        &format!(
                            "Document {} has {} managed-section conflict(s); manual edits preserved",
                            record.path, open_conflicts
                        ),
                        serde_json::json!({
                            "doc_key": doc_key,
                            "path": record.path,
                            "open_conflicts": open_conflicts,
                            "conflict_blocks": updated.open_conflicts().map(|c| c.block_id.clone()).collect::<Vec<_>>(),
                        }),
                        None,
                        record.artifact_id.as_deref(),
                        Some(artifact_revision),
                        now,
                    )?;
                }
                Ok(())
            })?;
        }
        Ok(OrderDocumentSyncOutcome {
            order_id: order_id.to_string(),
            doc_key: doc_key.to_string(),
            changed,
            synced_blocks,
            preserved_blocks,
            open_conflicts,
            artifact_revision: Some(artifact_revision),
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        })
    }

    pub fn sync_document(
        &self,
        actor: &OrderActor,
        order_id: &str,
        doc_key: &str,
        now: i64,
    ) -> Result<OrderDocumentSyncOutcome, OrderError> {
        self.sync_document_internal(actor, order_id, doc_key, now)
    }

    pub fn sync_documents(
        &self,
        actor: &OrderActor,
        order_id: &str,
        now: i64,
    ) -> Result<OrderDocumentsSyncReport, OrderError> {
        let data = self.projection_data(actor, order_id)?;
        self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::EditFiles)?;
            Ok(())
        })?;
        let mut outcomes = Vec::new();
        let mut changed_documents = 0usize;
        let mut total_open_conflicts = 0usize;
        for record in data
            .documents
            .iter()
            .filter(|record| record.state == OrderDocumentState::Active)
        {
            let outcome = self.sync_document_internal(actor, order_id, &record.doc_key, now)?;
            if outcome.changed {
                changed_documents += 1;
            }
            total_open_conflicts += outcome.open_conflicts;
            outcomes.push(outcome);
        }
        Ok(OrderDocumentsSyncReport {
            order_id: order_id.to_string(),
            outcomes,
            changed_documents,
            total_open_conflicts,
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        })
    }

    pub fn remove_document(
        &self,
        actor: &OrderActor,
        order_id: &str,
        doc_key: &str,
        reason: Option<String>,
        now: i64,
    ) -> Result<OrderDocumentSummary, OrderError> {
        let definition = definition_for_key(doc_key)
            .ok_or_else(|| invalid(format!("unknown standard document `{doc_key}`")))?;
        if let Some(reason) = &reason {
            validate_text("removal reason", reason, MAX_ORDER_SHORT_TEXT_BYTES)?;
        }
        let record =
            self.load_active_record(actor, order_id, doc_key, OrderCapability::EditFiles)?;
        if definition.requirement.is_essential(record.template_variant) {
            return Err(OrderError::new(
                "order_document_required",
                "Essential standard documents cannot be removed; edit or reconcile them instead.",
            ));
        }
        let mut updated = record.clone();
        updated.state = OrderDocumentState::Removed;
        updated.removed_by = Some(actor.principal_id().to_string());
        updated.removed_at = Some(now);
        updated.remove_reason = reason.clone();
        updated.updated_at = now;
        updated.record_revision = updated.record_revision.saturating_add(1);
        updated.seal();
        let expected = record.record_revision;
        self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::EditFiles)?;
            update_document_tx_checked(tx, &updated, expected)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "document_removed",
                &format!("Optional document {} removed intentionally", record.path),
                serde_json::json!({
                    "doc_key": doc_key,
                    "path": record.path,
                    "reason": reason,
                }),
                None,
                record.artifact_id.as_deref(),
                Some(record.last_synced_revision),
                now,
            )?;
            Ok(())
        })?;
        // Remove the materialized working copy; committed objects and revision history remain.
        let working = self.drawer_root(order_id)?.join(&record.path);
        if working.exists()
            && let Err(error) = std::fs::remove_file(&working)
        {
            return Err(OrderError::new(
                "order_document_io_error",
                format!(
                    "Document metadata was updated but the working file could not be removed: {error}"
                ),
            ));
        }
        let data = self.projection_data(actor, order_id)?;
        let record_now = data
            .documents
            .iter()
            .find(|item| item.doc_key == doc_key)
            .cloned()
            .unwrap_or(updated);
        Ok(self.build_summary(&data, actor, definition, Some(&record_now), None))
    }

    pub fn resolve_document_conflict(
        &self,
        actor: &OrderActor,
        order_id: &str,
        doc_key: &str,
        conflict_id: &str,
        resolution: DocumentConflictResolution,
        now: i64,
    ) -> Result<OrderDocumentView, OrderError> {
        let definition = definition_for_key(doc_key)
            .ok_or_else(|| invalid(format!("unknown standard document `{doc_key}`")))?;
        let record =
            self.load_active_record(actor, order_id, doc_key, OrderCapability::EditFiles)?;
        let conflict = record
            .conflicts
            .iter()
            .find(|conflict| conflict.id == conflict_id && !conflict.resolved)
            .cloned()
            .ok_or_else(|| {
                OrderError::new(
                    "order_document_conflict_not_found",
                    "The open document conflict was not found.",
                )
            })?;
        let current = self.read_artifact(actor, order_id, &record.path, None, now)?;
        let content = normalize_newlines(&current.content);
        let parsed = parse_managed_blocks(&content).map_err(|error| {
            OrderError::new(
                "order_document_markers_invalid",
                format!("Document markers are invalid: {error}"),
            )
        })?;
        let block = parsed
            .into_iter()
            .find(|block| block.id == conflict.block_id)
            .ok_or_else(|| {
                OrderError::new(
                    "order_document_markers_invalid",
                    format!("Managed block `{}` is missing.", conflict.block_id),
                )
            })?;
        let current_sha = sha256_hex(block.inner.as_bytes());
        if current_sha != conflict.manual_sha256 {
            return Err(OrderError::new(
                "order_document_conflict_stale",
                "The conflicting managed block changed after the conflict was detected; synchronize again to refresh the conflict.",
            ));
        }
        let data = self.projection_data(actor, order_id)?;
        let generated = render_document_blocks(&data, doc_key, record.template_variant);
        let generated_inner = generated
            .get(&conflict.block_id)
            .cloned()
            .unwrap_or_else(|| "_No structured data recorded yet._\n".into());
        let generated_sha = sha256_hex(generated_inner.as_bytes());
        let mut updated = record.clone();
        let conflict_slot = updated
            .conflicts
            .iter_mut()
            .find(|item| item.id == conflict_id)
            .ok_or_else(|| {
                OrderError::new(
                    "order_document_conflict_not_found",
                    "The open document conflict was not found.",
                )
            })?;
        conflict_slot.resolved = true;
        conflict_slot.resolution = Some(resolution.code().to_string());
        conflict_slot.resolved_by = Some(actor.principal_id().to_string());
        conflict_slot.resolved_at = Some(now);
        let mut artifact_revision = current.revision;
        let mut new_content = None;
        match resolution {
            DocumentConflictResolution::AcceptGenerated => {
                let mut replacements = BTreeMap::new();
                replacements.insert(conflict.block_id.clone(), generated_inner.clone());
                let replaced =
                    replace_managed_blocks(&content, &replacements).map_err(|error| {
                        OrderError::new(
                            "order_document_markers_invalid",
                            format!("Managed block replacement failed: {error}"),
                        )
                    })?;
                let reconciled = append_reconciliation_note(
                    &replaced,
                    &conflict.block_id,
                    actor.principal_id(),
                    now,
                    &conflict.manual_content,
                );
                new_content = Some(reconciled);
            }
            DocumentConflictResolution::KeepManual => {
                // Freeze the manually edited content as an explicit override.
            }
        }
        if let Some(new_content) = &new_content {
            let receipt = self
                .write_artifact_inner(
                    actor,
                    order_id,
                    WriteArtifactRequest {
                        path: record.path.clone(),
                        content: new_content.clone(),
                        expected_revision: current.revision as u64,
                        summary: Some(format!(
                            "Reconcile managed block `{}` in {}",
                            conflict.block_id, record.path
                        )),
                    },
                    now,
                    false,
                    false,
                )
                .map_err(|error| {
                    if error.code() == "order_artifact_conflict" {
                        OrderError::new(
                            "order_artifact_conflict",
                            "The document changed during reconciliation; reload and retry.",
                        )
                    } else {
                        error
                    }
                })?;
            artifact_revision = receipt.revision.revision;
            updated.last_synced_revision = receipt.revision.revision;
            updated.last_synced_sha256 = receipt.artifact.current_sha256.clone();
        }
        updated.blocks.insert(
            conflict.block_id.clone(),
            match resolution {
                DocumentConflictResolution::AcceptGenerated => DocumentBlockState {
                    generated_sha256: generated_sha,
                    overridden: false,
                    override_sha256: None,
                    updated_at: now,
                },
                DocumentConflictResolution::KeepManual => DocumentBlockState {
                    generated_sha256: generated_sha,
                    overridden: true,
                    override_sha256: Some(conflict.manual_sha256.clone()),
                    updated_at: now,
                },
            },
        );
        updated.updated_at = now;
        updated.record_revision = updated.record_revision.saturating_add(1);
        updated.seal();
        let expected = record.record_revision;
        self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::EditFiles)?;
            update_document_tx_checked(tx, &updated, expected)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "document_conflict_resolved",
                &format!(
                    "Document {} conflict on block `{}` resolved: {}",
                    record.path,
                    conflict.block_id,
                    resolution.code()
                ),
                serde_json::json!({
                    "doc_key": doc_key,
                    "path": record.path,
                    "conflict_id": conflict_id,
                    "block_id": conflict.block_id,
                    "resolution": resolution.code(),
                    "artifact_revision": artifact_revision,
                }),
                None,
                record.artifact_id.as_deref(),
                Some(artifact_revision),
                now,
            )?;
            Ok(())
        })?;
        let _ = definition;
        self.read_document(actor, order_id, doc_key, None, now)
    }

    pub fn reset_document_block(
        &self,
        actor: &OrderActor,
        order_id: &str,
        doc_key: &str,
        block_id: &str,
        expected_revision: u64,
        now: i64,
    ) -> Result<OrderDocumentView, OrderError> {
        let definition = definition_for_key(doc_key)
            .ok_or_else(|| invalid(format!("unknown standard document `{doc_key}`")))?;
        if !definition.blocks.contains(&block_id) {
            return Err(invalid(format!("unknown managed block `{block_id}`")));
        }
        let record =
            self.load_active_record(actor, order_id, doc_key, OrderCapability::EditFiles)?;
        let current = self.read_artifact(actor, order_id, &record.path, None, now)?;
        if current.revision as u64 != expected_revision {
            return Err(OrderError::new(
                "order_artifact_conflict",
                format!(
                    "Document `{}` is at revision {}, not {expected_revision}.",
                    record.path, current.revision
                ),
            ));
        }
        let data = self.projection_data(actor, order_id)?;
        let generated = render_document_blocks(&data, doc_key, record.template_variant);
        let generated_inner = generated
            .get(block_id)
            .cloned()
            .unwrap_or_else(|| "_No structured data recorded yet._\n".into());
        let mut replacements = BTreeMap::new();
        replacements.insert(block_id.to_string(), generated_inner.clone());
        let new_content =
            replace_managed_blocks(&current.content, &replacements).map_err(|error| {
                OrderError::new(
                    "order_document_markers_invalid",
                    format!("Managed block replacement failed: {error}"),
                )
            })?;
        let receipt = self.write_artifact_inner(
            actor,
            order_id,
            WriteArtifactRequest {
                path: record.path.clone(),
                content: new_content,
                expected_revision,
                summary: Some(format!(
                    "Reset managed block `{block_id}` in {}",
                    record.path
                )),
            },
            now,
            false,
            false,
        )?;
        let mut updated = record.clone();
        updated.blocks.insert(
            block_id.to_string(),
            DocumentBlockState {
                generated_sha256: sha256_hex(generated_inner.as_bytes()),
                overridden: false,
                override_sha256: None,
                updated_at: now,
            },
        );
        updated.last_synced_revision = receipt.revision.revision;
        updated.last_synced_sha256 = receipt.artifact.current_sha256.clone();
        updated.updated_at = now;
        updated.record_revision = updated.record_revision.saturating_add(1);
        updated.seal();
        let expected = record.record_revision;
        self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::EditFiles)?;
            update_document_tx_checked(tx, &updated, expected)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "document_block_reset",
                &format!(
                    "Document {} managed block `{block_id}` reset to structured projection",
                    record.path
                ),
                serde_json::json!({
                    "doc_key": doc_key,
                    "path": record.path,
                    "block_id": block_id,
                    "artifact_revision": receipt.revision.revision,
                }),
                None,
                record.artifact_id.as_deref(),
                Some(receipt.revision.revision),
                now,
            )?;
            Ok(())
        })?;
        self.read_document(actor, order_id, doc_key, None, now)
    }

    pub fn upgrade_document_template(
        &self,
        actor: &OrderActor,
        order_id: &str,
        doc_key: &str,
        expected_revision: u64,
        now: i64,
    ) -> Result<OrderDocumentView, OrderError> {
        let definition = definition_for_key(doc_key)
            .ok_or_else(|| invalid(format!("unknown standard document `{doc_key}`")))?;
        let record =
            self.load_active_record(actor, order_id, doc_key, OrderCapability::EditFiles)?;
        let current = self.read_artifact(actor, order_id, &record.path, None, now)?;
        if current.revision as u64 != expected_revision {
            return Err(OrderError::new(
                "order_artifact_conflict",
                format!(
                    "Document `{}` is at revision {}, not {expected_revision}.",
                    record.path, current.revision
                ),
            ));
        }
        if record.template_version >= ORDER_DOCUMENT_TEMPLATE_VERSION {
            return self.read_document(actor, order_id, doc_key, None, now);
        }
        let data = self.projection_data(actor, order_id)?;
        let generated = render_document_blocks(&data, doc_key, record.template_variant);
        let upgraded = upgrade_document_content(
            definition,
            &normalize_newlines(&current.content),
            ORDER_DOCUMENT_TEMPLATE_VERSION,
            &generated,
        );
        let blocks = Self::record_block_states_from_content(&upgraded, now).unwrap_or_default();
        let receipt = self.write_artifact_inner(
            actor,
            order_id,
            WriteArtifactRequest {
                path: record.path.clone(),
                content: upgraded,
                expected_revision,
                summary: Some(format!(
                    "Upgrade standard template of {} to v{} without replacing content",
                    record.path, ORDER_DOCUMENT_TEMPLATE_VERSION
                )),
            },
            now,
            false,
            false,
        )?;
        let mut updated = record.clone();
        updated.template_version = ORDER_DOCUMENT_TEMPLATE_VERSION;
        updated.blocks = blocks;
        updated.last_synced_revision = receipt.revision.revision;
        updated.last_synced_sha256 = receipt.artifact.current_sha256.clone();
        updated.updated_at = now;
        updated.record_revision = updated.record_revision.saturating_add(1);
        updated.seal();
        let expected = record.record_revision;
        self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::EditFiles)?;
            update_document_tx_checked(tx, &updated, expected)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "document_template_upgraded",
                &format!(
                    "Document {} template upgraded to v{} (existing content preserved)",
                    record.path, ORDER_DOCUMENT_TEMPLATE_VERSION
                ),
                serde_json::json!({
                    "doc_key": doc_key,
                    "path": record.path,
                    "from_template_version": record.template_version,
                    "to_template_version": ORDER_DOCUMENT_TEMPLATE_VERSION,
                    "artifact_revision": receipt.revision.revision,
                }),
                None,
                record.artifact_id.as_deref(),
                Some(receipt.revision.revision),
                now,
            )?;
            Ok(())
        })?;
        self.read_document(actor, order_id, doc_key, None, now)
    }

    pub fn document_handover_brief(
        &self,
        actor: &OrderActor,
        order_id: &str,
        max_bytes: Option<usize>,
        now: i64,
    ) -> Result<DocumentHandoverBrief, OrderError> {
        let data = self.projection_data(actor, order_id)?;
        self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
            Ok(())
        })?;
        let max_bytes = max_bytes
            .unwrap_or(DEFAULT_HANDOVER_BRIEF_BYTES)
            .clamp(512, 32 * 1024);
        let content = render_handover_brief(&data, max_bytes);
        let record = data
            .documents
            .iter()
            .find(|record| record.doc_key == "development_handoff");
        let artifact_revision = data
            .all_artifacts
            .iter()
            .find(|artifact| artifact.path == "DevelopmentHandoff.md")
            .map(|artifact| artifact.current_revision)
            .or_else(|| record.map(|record| record.last_synced_revision));
        Ok(DocumentHandoverBrief {
            order_id: order_id.to_string(),
            assignment_revision: data.detail.order.current_assignment_revision,
            document_path: "DevelopmentHandoff.md".into(),
            artifact_revision,
            content,
            generated_at: now,
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        })
    }

    pub(crate) fn sync_documents_best_effort(&self, actor: &OrderActor, order_id: &str, now: i64) {
        let documents = match self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::EditFiles)?;
            load_documents_conn(conn, order_id)
        }) {
            Ok(documents) => documents,
            Err(_) => return,
        };
        for record in documents
            .into_iter()
            .filter(|record| record.state == OrderDocumentState::Active)
        {
            let _ = self.sync_document_internal(actor, order_id, &record.doc_key, now);
        }
    }

    #[cfg(test)]
    pub(crate) fn document_record_for_test(
        &self,
        order_id: &str,
        doc_key: &str,
    ) -> Result<Option<OrderDocumentRecord>, OrderError> {
        self.with_read(|conn| {
            self.authorize_conn(conn, &OrderActor::owner(), order_id, OrderCapability::View)?;
            load_document_conn(conn, order_id, doc_key)
        })
    }

    #[cfg(test)]
    pub(crate) fn force_template_version_for_test(
        &self,
        order_id: &str,
        doc_key: &str,
        version: u32,
    ) -> Result<(), OrderError> {
        let record = self
            .document_record_for_test(order_id, doc_key)?
            .ok_or_else(not_found)?;
        let expected = record.record_revision;
        let mut updated = record;
        updated.template_version = version;
        updated.record_revision = updated.record_revision.saturating_add(1);
        updated.seal();
        self.with_write(|tx| {
            self.authorize_tx(
                tx,
                &OrderActor::owner(),
                order_id,
                OrderCapability::EditFiles,
            )?;
            update_document_tx_checked(tx, &updated, expected)?;
            Ok(())
        })
    }

    #[cfg(test)]
    pub(crate) fn overwrite_document_record_for_test(
        &self,
        record: OrderDocumentRecord,
    ) -> Result<(), OrderError> {
        let order_id = record.order_id.clone();
        let doc_key = record.doc_key.clone();
        let current = self
            .document_record_for_test(&order_id, &doc_key)?
            .ok_or_else(not_found)?;
        let expected = current.record_revision;
        let mut updated = record;
        updated.record_revision = expected.saturating_add(1);
        updated.seal();
        self.with_write(|tx| {
            self.authorize_tx(
                tx,
                &OrderActor::owner(),
                &order_id,
                OrderCapability::EditFiles,
            )?;
            update_document_tx_checked(tx, &updated, expected)?;
            Ok(())
        })
    }

    pub(crate) fn export_documents(
        &self,
        actor: &OrderActor,
        order_id: &str,
        now: i64,
    ) -> Result<Vec<OrderDocumentExport>, OrderError> {
        let data = self.projection_data(actor, order_id)?;
        let variant = self.order_variant(&data, None);
        let mut out = Vec::new();
        for definition in ORDER_DOCUMENT_DEFINITIONS {
            let record = data
                .documents
                .iter()
                .find(|record| record.doc_key == definition.key);
            let summary = self.build_summary(&data, actor, definition, record, Some(variant));
            let content = match (record, summary.availability) {
                (Some(record), DocumentAvailability::Available) => self
                    .read_artifact(actor, order_id, &record.path, None, now)
                    .ok()
                    .map(|artifact| artifact.content),
                _ => None,
            };
            out.push(OrderDocumentExport {
                summary,
                content,
                content_trust: ORDER_CONTENT_TRUST.to_string(),
            });
        }
        Ok(out)
    }
}
