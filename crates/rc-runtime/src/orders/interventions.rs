//! ORD.3 collaborative interventions, delivery cursors, impact analysis, adaptation gates and
//! revision-aware evidence/task attribution.
//!
//! Everything here reuses the ORD.1/ORD.2 OrderService, durable TaskStore, shared drawer artifacts,
//! permission checks, sealed records and event timeline. There is no scheduler, model invocation,
//! second task engine or external network listener. Impact classification is deterministic and
//! inference-free; it records its matching terms and never turns accepted historical evidence into
//! an original defect merely because requirements changed later.

use super::*;
use crate::durable_tasks::{AttemptRecord, ResultReference, TaskState};
use std::collections::{BTreeMap, BTreeSet};

pub const ORDER_INTERVENTION_SCHEMA_VERSION: u32 = 1;
pub const MAX_IMPACT_ITEMS: usize = 512;
pub const MAX_ADAPTATION_REFS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ChangeLifecycleStage {
    #[default]
    Requested,
    ImpactReady,
    Approved,
    Adapting,
    Verifying,
    Completed,
    Rejected,
    Withdrawn,
}

impl ChangeLifecycleStage {
    pub fn code(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::ImpactReady => "impact_ready",
            Self::Approved => "approved",
            Self::Adapting => "adapting",
            Self::Verifying => "verifying",
            Self::Completed => "completed",
            Self::Rejected => "rejected",
            Self::Withdrawn => "withdrawn",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "requested" => Self::Requested,
            "impact_ready" => Self::ImpactReady,
            "approved" => Self::Approved,
            "adapting" => Self::Adapting,
            "verifying" => Self::Verifying,
            "completed" => Self::Completed,
            "rejected" => Self::Rejected,
            "withdrawn" => Self::Withdrawn,
            _ => return None,
        })
    }

    pub fn is_requested_default(&self) -> bool {
        *self == Self::Requested
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImpactClassification {
    StillValid,
    RequiresCompatibilityReview,
    RequiresModification,
    RequiresReplacement,
    RequiresRemoval,
    RequiresAdditionalVerification,
    NewRequirement,
    Unknown,
}

impl ImpactClassification {
    pub fn code(self) -> &'static str {
        match self {
            Self::StillValid => "still_valid",
            Self::RequiresCompatibilityReview => "requires_compatibility_review",
            Self::RequiresModification => "requires_modification",
            Self::RequiresReplacement => "requires_replacement",
            Self::RequiresRemoval => "requires_removal",
            Self::RequiresAdditionalVerification => "requires_additional_verification",
            Self::NewRequirement => "new_requirement",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "still_valid" | "still valid" => Self::StillValid,
            "requires_compatibility_review" | "requires compatibility review" => {
                Self::RequiresCompatibilityReview
            }
            "requires_modification" | "requires modification" => Self::RequiresModification,
            "requires_replacement" | "requires replacement" => Self::RequiresReplacement,
            "requires_removal" | "requires removal" => Self::RequiresRemoval,
            "requires_additional_verification" | "requires additional verification" => {
                Self::RequiresAdditionalVerification
            }
            "new_requirement" | "new requirement" => Self::NewRequirement,
            "unknown" => Self::Unknown,
            _ => return None,
        })
    }

    pub fn needs_adaptation(self) -> bool {
        matches!(
            self,
            Self::RequiresModification
                | Self::RequiresReplacement
                | Self::RequiresRemoval
                | Self::RequiresCompatibilityReview
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImpactArea {
    Artifact,
    ImplementationStep,
    InterfaceContract,
    AssumptionOrDecision,
    TestOrEvidence,
    ExistingUserData,
    Migration,
    Rollback,
    Dependency,
    FutureWork,
    NewWork,
}

impl ImpactArea {
    pub fn code(self) -> &'static str {
        match self {
            Self::Artifact => "artifact",
            Self::ImplementationStep => "implementation_step",
            Self::InterfaceContract => "interface_contract",
            Self::AssumptionOrDecision => "assumption_or_decision",
            Self::TestOrEvidence => "test_or_evidence",
            Self::ExistingUserData => "existing_user_data",
            Self::Migration => "migration",
            Self::Rollback => "rollback",
            Self::Dependency => "dependency",
            Self::FutureWork => "future_work",
            Self::NewWork => "new_work",
        }
    }
}

/// Distinguishes previously accepted historical work (possibly requiring adaptation), new
/// requirements, verification obligations and independent work. Historical accepted results are
/// never recorded as defects merely because requirements changed later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImpactNature {
    AcceptedHistorical,
    Adaptation,
    NewRequirement,
    Verification,
    CompatibilityReview,
    Independent,
}

impl ImpactNature {
    pub fn code(self) -> &'static str {
        match self {
            Self::AcceptedHistorical => "accepted_historical",
            Self::Adaptation => "adaptation",
            Self::NewRequirement => "new_requirement",
            Self::Verification => "verification",
            Self::CompatibilityReview => "compatibility_review",
            Self::Independent => "independent",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderImpactItem {
    pub id: String,
    pub area: ImpactArea,
    pub nature: ImpactNature,
    pub title: String,
    pub classification: ImpactClassification,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_assignment_revision: Option<u32>,
    pub historical_evidence_preserved: bool,
    pub requires_adaptation: bool,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_terms: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderImpactDependency {
    pub task_id: String,
    pub depends_on_task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depends_on_title: Option<String>,
    pub affected: bool,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderImpactEstimate {
    pub item_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_note: Option<String>,
    pub supplied_by: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderImpactAnalysis {
    pub schema_version: u32,
    pub id: String,
    pub order_id: String,
    pub change_request_id: String,
    pub base_revision: u32,
    pub proposed_revision: u32,
    pub generated_by: String,
    pub generated_at: i64,
    /// Deterministic, inference-free method and matching terms are recorded for auditability.
    pub method: String,
    #[serde(default)]
    pub change_terms: Vec<String>,
    #[serde(default)]
    pub completed_work: Vec<OrderImpactItem>,
    #[serde(default)]
    pub future_work: Vec<OrderImpactItem>,
    #[serde(default)]
    pub new_work: Vec<OrderImpactItem>,
    #[serde(default)]
    pub dependencies: Vec<OrderImpactDependency>,
    #[serde(default)]
    pub estimates: Vec<OrderImpactEstimate>,
    #[serde(default)]
    pub risks: Vec<String>,
    #[serde(default)]
    pub alternatives: Vec<String>,
    #[serde(default)]
    pub unresolved_questions: Vec<String>,
    #[serde(default)]
    pub affected_completed_task_ids: Vec<String>,
    #[serde(default)]
    pub affected_future_task_ids: Vec<String>,
    #[serde(default)]
    pub affected_artifact_paths: Vec<String>,
    #[serde(default)]
    pub blocked_task_ids: Vec<String>,
    pub empty_adaptation_set: bool,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderTaskDependency {
    pub order_id: String,
    pub task_id: String,
    pub depends_on_task_id: String,
    pub created_by: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddTaskDependencyRequest {
    pub task_id: String,
    pub depends_on_task_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderBlockedTask {
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub previous_state: String,
    pub reason: String,
    pub blocked_at: i64,
    pub blocked_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_note: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdaptationStatus {
    Required,
    TestsUpdated,
    Adapted,
    CompatibilityValidated,
    Completed,
    Failed,
    Empty,
}

impl AdaptationStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::TestsUpdated => "tests_updated",
            Self::Adapted => "adapted",
            Self::CompatibilityValidated => "compatibility_validated",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Empty => "empty",
        }
    }

    pub fn is_complete(self) -> bool {
        matches!(self, Self::Completed | Self::Empty)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderAdaptationTests {
    pub summary: String,
    #[serde(default)]
    pub test_refs: Vec<String>,
    pub recorded_by: String,
    pub recorded_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderAdaptationImplementation {
    pub summary: String,
    #[serde(default)]
    pub artifact_paths: Vec<String>,
    pub recorded_by: String,
    pub recorded_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderAdaptationCompatibility {
    pub summary: String,
    #[serde(default)]
    pub verification_refs: Vec<String>,
    pub recorded_by: String,
    pub recorded_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderRevisionEvidence {
    pub schema_version: u32,
    pub id: String,
    pub order_id: String,
    pub change_request_id: String,
    pub assignment_revision: u32,
    pub kind: String,
    pub summary: String,
    #[serde(default)]
    pub tests_passed: Vec<String>,
    #[serde(default)]
    pub verification_refs: Vec<String>,
    pub recorded_by: String,
    pub recorded_at: i64,
    pub content_trust: String,
}

pub type OrderAdaptationEvidence = OrderRevisionEvidence;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderAdaptationFailure {
    pub summary: String,
    pub next_repair: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    pub recorded_by: String,
    pub recorded_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderAdaptationTransition {
    pub status: AdaptationStatus,
    pub summary: String,
    pub recorded_by: String,
    pub recorded_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_repair: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderAdaptation {
    pub schema_version: u32,
    pub id: String,
    pub order_id: String,
    pub change_request_id: String,
    pub assignment_revision: u32,
    pub status: AdaptationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub justification: Option<String>,
    #[serde(default)]
    pub items: Vec<OrderImpactItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<OrderAdaptationTests>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implementation: Option<OrderAdaptationImplementation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<OrderAdaptationCompatibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<OrderRevisionEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<OrderAdaptationFailure>,
    #[serde(default)]
    pub history: Vec<OrderAdaptationTransition>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderEvidenceProvenance {
    pub schema_version: u32,
    pub evidence_id: String,
    pub order_id: String,
    pub task_id: String,
    /// Assignment revision of the task that produced the evidence.
    pub origin_assignment_revision: u32,
    /// Assignment revision active when the evidence was actually recorded.
    pub received_assignment_revision: u32,
    pub recorded_by: String,
    pub recorded_at: i64,
    pub kind: String,
    pub label: String,
    pub record_digest: String,
}

impl OrderEvidenceProvenance {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderEvidenceCompatibility {
    pub schema_version: u32,
    pub id: String,
    pub order_id: String,
    pub evidence_id: String,
    pub target_assignment_revision: u32,
    pub compatible: bool,
    pub rationale: String,
    pub change_request_id: Option<String>,
    pub assessed_by: String,
    pub assessed_at: i64,
    pub record_digest: String,
}

impl OrderEvidenceCompatibility {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewEvidenceCompatibilityRequest {
    pub evidence_id: String,
    #[serde(default)]
    pub target_assignment_revision: Option<u32>,
    pub compatible: bool,
    pub rationale: String,
    #[serde(default)]
    pub change_request_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordAdaptationTestsRequest {
    pub summary: String,
    #[serde(default)]
    pub test_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordAdaptationImplementationRequest {
    pub summary: String,
    #[serde(default)]
    pub artifact_paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordAdaptationCompatibilityRequest {
    pub summary: String,
    #[serde(default)]
    pub verification_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordAdaptationVerificationRequest {
    pub summary: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub tests_passed: Vec<String>,
    #[serde(default)]
    pub verification_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordAdaptationFailureRequest {
    pub summary: String,
    pub next_repair: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteTaskRequest {
    pub summary: String,
    #[serde(default)]
    pub verification_code: String,
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderParticipantDelivery {
    pub principal_id: String,
    pub delivered_seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<i64>,
    pub acknowledged_seq: i64,
    pub pending_seq: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderEventDeliveryStatus {
    pub order_id: String,
    pub latest_event_seq: i64,
    pub order_revision: u64,
    pub my_delivered_seq: i64,
    pub my_acknowledged_seq: i64,
    pub participants: Vec<OrderParticipantDelivery>,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderEventDeliveryPage {
    pub order_id: String,
    pub events: Vec<OrderEventRecord>,
    pub next_cursor: i64,
    pub has_more: bool,
    pub delivered_seq: i64,
    pub acknowledged_seq: i64,
    pub latest_event_seq: i64,
    pub order_revision: u64,
    pub snapshot_cursor: i64,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderImpactReport {
    pub order_id: String,
    pub change_request_id: String,
    pub base_revision: u32,
    pub proposed_revision: u32,
    pub summary: String,
    pub content: String,
    pub content_trust: String,
}

// ---------------------------------------------------------------------- DB helpers

pub(crate) fn load_task_dependencies_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderTaskDependency>, OrderError> {
    let mut statement = conn
        .prepare(
            "SELECT order_id, task_id, depends_on_task_id, created_by, created_at \
             FROM order_task_dependencies WHERE order_id = ?1 \
             ORDER BY task_id ASC, depends_on_task_id ASC",
        )
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| {
            Ok(OrderTaskDependency {
                order_id: row.get(0)?,
                task_id: row.get(1)?,
                depends_on_task_id: row.get(2)?,
                created_by: row.get(3)?,
                created_at: row.get(4)?,
            })
        })
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    Ok(rows)
}

pub(crate) fn load_evidence_provenance_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderEvidenceProvenance>, OrderError> {
    let mut statement = conn
        .prepare(
            "SELECT record_json FROM order_evidence_provenance WHERE order_id = ?1 \
             ORDER BY recorded_at ASC, evidence_id ASC",
        )
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    rows.into_iter()
        .map(|json| {
            let record: OrderEvidenceProvenance =
                serde_json::from_str(&json).map_err(|_| corrupt("parse evidence provenance"))?;
            if !record.verify_digest() {
                return Err(corrupt("evidence provenance digest mismatch"));
            }
            Ok(record)
        })
        .collect()
}

pub(crate) fn insert_evidence_provenance_tx(
    tx: &Transaction<'_>,
    record: &OrderEvidenceProvenance,
) -> Result<(), OrderError> {
    let json =
        serde_json::to_string(record).map_err(|_| corrupt("serialize evidence provenance"))?;
    tx.execute(
        "INSERT INTO order_evidence_provenance(evidence_id, order_id, task_id, \
         origin_assignment_revision, received_assignment_revision, recorded_by, recorded_at, \
         record_digest, record_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            record.evidence_id,
            record.order_id,
            record.task_id,
            record.origin_assignment_revision as i64,
            record.received_assignment_revision as i64,
            record.recorded_by,
            record.recorded_at,
            record.record_digest,
            json,
        ],
    )
    .map_err(map_sql_error)?;
    Ok(())
}

pub(crate) fn load_evidence_compatibilities_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderEvidenceCompatibility>, OrderError> {
    let mut statement = conn
        .prepare(
            "SELECT record_json FROM order_evidence_compatibilities WHERE order_id = ?1 \
             ORDER BY assessed_at ASC, id ASC",
        )
        .map_err(map_sql_error)?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(map_sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_error)?;
    rows.into_iter()
        .map(|json| {
            let record: OrderEvidenceCompatibility =
                serde_json::from_str(&json).map_err(|_| corrupt("parse evidence compatibility"))?;
            if !record.verify_digest() {
                return Err(corrupt("evidence compatibility digest mismatch"));
            }
            Ok(record)
        })
        .collect()
}

pub(crate) fn load_artifact_revisions_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderArtifactRevision>, OrderError> {
    artifacts::load_artifact_revisions_conn(conn, order_id)
}

/// Returns the change request id that currently fences this task (if any).
pub(crate) fn task_blocked_by_change_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
    task_id: &str,
) -> Result<Option<String>, OrderError> {
    let changes = load_change_requests_conn(conn, order_id)?;
    for change in changes {
        if matches!(
            change.status,
            ChangeRequestStatus::Rejected | ChangeRequestStatus::Withdrawn
        ) {
            continue;
        }
        if change
            .blocked_tasks
            .iter()
            .any(|blocked| blocked.task_id == task_id && blocked.resumed_at.is_none())
        {
            return Ok(Some(change.id));
        }
    }
    Ok(None)
}

pub(crate) fn task_blocked_by_change_tx(
    tx: &Transaction<'_>,
    order_id: &str,
    task_id: &str,
) -> Result<Option<String>, OrderError> {
    task_blocked_by_change_conn(tx, order_id, task_id)
}

// ---------------------------------------------------------------------- impact engine

const IMPACT_STOPWORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "into",
    "from",
    "that",
    "this",
    "these",
    "those",
    "add",
    "adds",
    "added",
    "implement",
    "implements",
    "implemented",
    "implementation",
    "update",
    "updates",
    "updated",
    "support",
    "supports",
    "supported",
    "alongside",
    "also",
    "new",
    "needs",
    "need",
    "ensure",
    "keep",
    "existing",
    "current",
    "should",
    "must",
    "can",
    "will",
    "not",
    "use",
    "using",
    "via",
    "all",
    "any",
    "per",
    "order",
    "orders",
    "task",
    "tasks",
    "work",
    "working",
    "code",
    "test",
    "tests",
    "data",
    "layer",
    "provide",
    "provides",
    "make",
    "allow",
    "allows",
    "when",
    "then",
    "than",
    "more",
    "less",
    "have",
    "has",
    "been",
    "are",
    "was",
    "were",
    "its",
    "their",
    "there",
    "while",
    "which",
    "what",
    "who",
    "how",
    "why",
    "feature",
    "features",
    "system",
    "file",
    "files",
    "project",
    "user",
    "users",
    "please",
    "pro",
    "pro",
    "podpor",
    "podpora",
    "přidat",
    "pridat",
    "nový",
    "novy",
    "nové",
    "nove",
    "stávající",
    "stavajici",
    "aktuální",
    "aktualni",
    "všech",
    "vsech",
    "pro",
    "jako",
    "také",
    "take",
    "musí",
    "musi",
    "bude",
    "jsou",
    "není",
    "neni",
    "tento",
    "tato",
    "toto",
];

fn impact_terms(text: &str) -> BTreeSet<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| word.chars().count() >= 3)
        .map(str::to_lowercase)
        .filter(|word| !IMPACT_STOPWORDS.contains(&word.as_str()))
        .collect()
}

fn matched_terms(change: &BTreeSet<String>, subject: &BTreeSet<String>) -> Vec<String> {
    change.intersection(subject).cloned().collect()
}

fn dependency_closure(dependencies: &[OrderTaskDependency], task_id: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut stack = vec![task_id.to_string()];
    while let Some(current) = stack.pop() {
        for dependency in dependencies.iter().filter(|dep| dep.task_id == current) {
            if out.insert(dependency.depends_on_task_id.clone()) {
                stack.push(dependency.depends_on_task_id.clone());
            }
        }
    }
    out
}

fn latest_compatible_for_revision(
    compatibilities: &[OrderEvidenceCompatibility],
    evidence_id: &str,
    revision: u32,
) -> Option<bool> {
    compatibilities
        .iter()
        .rev()
        .find(|item| item.evidence_id == evidence_id && item.target_assignment_revision == revision)
        .map(|item| item.compatible)
}

/// Deterministic impact analysis for an assignment change. No inference, no paid calls: it matches
/// recorded keywords and the explicit task dependency graph, records the matched terms/reasons and
/// preserves every historical result's provenance.
#[allow(clippy::too_many_arguments)]
pub fn run_impact_analysis_for_change(
    service: &OrderService,
    actor: &OrderActor,
    order_id: &str,
    change_id: &str,
    title: &str,
    description: &str,
    assignment: &str,
    reason: &str,
    criteria: &[String],
    base_revision: u32,
    proposed_revision: u32,
    generated_by: &str,
    now: i64,
) -> Result<OrderImpactAnalysis, OrderError> {
    let detail = service.get_order(actor, order_id)?;
    let issues = service.list_issues(actor, order_id)?.issues;
    let change_text = format!(
        "{title}\n{description}\n{assignment}\n{reason}\n{}",
        criteria.join("\n")
    );
    let change_terms_set = impact_terms(&change_text);
    let change_terms: Vec<String> = change_terms_set.iter().cloned().collect();
    let mut evidence_by_task: BTreeMap<String, Vec<crate::durable_tasks::EvidenceReference>> =
        BTreeMap::new();
    for link in &detail.task_links {
        let evidence = service
            .store
            .list_evidence(&link.task_id, 100)
            .map_err(OrderError::from)?;
        evidence_by_task.insert(link.task_id.clone(), evidence);
    }
    let provenance_by_evidence: BTreeMap<&str, &OrderEvidenceProvenance> = detail
        .evidence_provenance
        .iter()
        .map(|item| (item.evidence_id.as_str(), item))
        .collect();
    let mut task_title_map: BTreeMap<String, String> = BTreeMap::new();
    for view in &detail.tasks {
        if let Some(task) = &view.task {
            task_title_map.insert(task.id.clone(), task.title.clone());
        }
    }
    let mut completed_tasks: Vec<(String, String, u32, String, Vec<String>)> = Vec::new();
    let mut future_tasks: Vec<(String, String, u32, String)> = Vec::new();
    for view in &detail.tasks {
        let Some(task) = &view.task else { continue };
        let origin = view.link.assignment_revision;
        let mut tokens = impact_terms(&format!("{}\n{}", task.title, task.objective));
        for evidence in evidence_by_task.get(&task.id).into_iter().flatten() {
            tokens.extend(impact_terms(&evidence.label));
            if let Some(summary) = &evidence.summary {
                tokens.extend(impact_terms(summary));
            }
            if let Some(location) = &evidence.location_ref {
                tokens.extend(impact_terms(location.trim_start_matches("artifact:")));
            }
        }
        if let Some(result) = &task.latest_result {
            tokens.extend(impact_terms(&result.summary));
        }
        if matches!(task.state, TaskState::Completed | TaskState::Failed) {
            completed_tasks.push((
                task.id.clone(),
                task.title.clone(),
                origin,
                task.state.code().to_string(),
                tokens.into_iter().collect(),
            ));
        } else if matches!(task.state, TaskState::Cancelled) {
            // Cancelled work is preserved historical context, not an active future dependency.
        } else {
            future_tasks.push((
                task.id.clone(),
                task.title.clone(),
                origin,
                tokens.into_iter().collect::<Vec<_>>().join(" "),
            ));
        }
    }
    // Rebuild future task tokens properly as sets.
    let mut future_token_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for view in &detail.tasks {
        let Some(task) = &view.task else { continue };
        if matches!(
            task.state,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled
        ) {
            continue;
        }
        let mut tokens = impact_terms(&format!("{}\n{}", task.title, task.objective));
        for evidence in evidence_by_task.get(&task.id).into_iter().flatten() {
            tokens.extend(impact_terms(&evidence.label));
            if let Some(summary) = &evidence.summary {
                tokens.extend(impact_terms(summary));
            }
        }
        future_token_map.insert(task.id.clone(), tokens);
    }

    let mut completed_work = Vec::new();
    let mut affected_completed_task_ids = Vec::new();
    let mut matched_completed_tasks: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (task_id, title, origin, state, tokens) in &completed_tasks {
        let token_set: BTreeSet<String> = tokens.iter().cloned().collect();
        let matched = matched_terms(&change_terms_set, &token_set);
        let is_completed = state == "completed";
        if !matched.is_empty() && is_completed {
            affected_completed_task_ids.push(task_id.clone());
            matched_completed_tasks.insert(task_id.clone(), matched.clone());
        }
        let (classification, nature, requires_adaptation, reason_text) = if !matched.is_empty() {
            if is_completed {
                (
                    ImpactClassification::RequiresModification,
                    ImpactNature::Adaptation,
                    true,
                    format!(
                        "Accepted completed work matches changed requirement term(s): {}. Adapt it under the new revision; its historical evidence remains preserved and is not reclassified as an original defect.",
                        matched.join(", ")
                    ),
                )
            } else {
                (
                    ImpactClassification::RequiresCompatibilityReview,
                    ImpactNature::CompatibilityReview,
                    false,
                    format!(
                        "Historical failed experiment matches changed term(s): {}. Preserve the experiment/discovery and review its relevance; do not discard prior results.",
                        matched.join(", ")
                    ),
                )
            }
        } else if is_completed {
            (
                ImpactClassification::StillValid,
                ImpactNature::AcceptedHistorical,
                false,
                "No changed requirement term matches this completed work; it remains valid for its originating revision with its evidence preserved.".to_string(),
            )
        } else {
            (
                ImpactClassification::StillValid,
                ImpactNature::AcceptedHistorical,
                false,
                "Historical failed experiment/discovery remains preserved and is not affected by changed terms.".to_string(),
            )
        };
        completed_work.push(OrderImpactItem {
            id: new_id("oimp"),
            area: if is_completed {
                ImpactArea::ImplementationStep
            } else {
                ImpactArea::TestOrEvidence
            },
            nature,
            title: format!("{title} (task {task_id}, state `{state}`)"),
            classification,
            subject_id: Some(task_id.clone()),
            origin_assignment_revision: Some(*origin),
            historical_evidence_preserved: true,
            requires_adaptation,
            reason: reason_text,
            matched_terms: matched,
        });
    }

    // Artifacts, their interface/data contracts, and tests/evidence from completed tasks.
    let mut affected_artifact_paths = Vec::new();
    for artifact in &detail.artifacts {
        let mut tokens = impact_terms(&artifact.path);
        let mut linked_affected_terms = BTreeSet::new();
        let mut linked_task_ids = BTreeSet::new();
        for (task_id, terms) in &matched_completed_tasks {
            if let Some(evidence) = evidence_by_task.get(task_id) {
                for item in evidence {
                    if let Some(location) = &item.location_ref
                        && location.contains(&artifact.path)
                    {
                        linked_task_ids.insert(task_id.clone());
                        tokens.extend(terms.iter().cloned());
                        linked_affected_terms.extend(terms.iter().cloned());
                    }
                }
            }
        }
        let matched = matched_terms(&change_terms_set, &tokens);
        let matched_vec: Vec<String> = if matched.is_empty() {
            linked_affected_terms.into_iter().collect()
        } else {
            matched
        };
        let affected = !matched_vec.is_empty() || !linked_task_ids.is_empty();
        if affected {
            affected_artifact_paths.push(artifact.path.clone());
        }
        completed_work.push(OrderImpactItem {
            id: new_id("oimp"),
            area: ImpactArea::Artifact,
            nature: if affected {
                ImpactNature::Adaptation
            } else {
                ImpactNature::AcceptedHistorical
            },
            title: format!("Drawer artifact `{}`", artifact.path),
            classification: if affected {
                ImpactClassification::RequiresModification
            } else {
                ImpactClassification::StillValid
            },
            subject_id: Some(artifact.path.clone()),
            origin_assignment_revision: Some(artifact.last_assignment_revision),
            historical_evidence_preserved: true,
            requires_adaptation: affected,
            reason: if affected {
                format!(
                    "Artifact/interface `{}` is connected to the changed requirement terms [{}]{}; adapt it and verify compatibility. Its prior revision remains in the immutable drawer history.",
                    artifact.path,
                    matched_vec.join(", "),
                    if linked_task_ids.is_empty() {
                        String::new()
                    } else {
                        format!(" (evidence from tasks {})", linked_task_ids.iter().cloned().collect::<Vec<_>>().join(", "))
                    }
                )
            } else {
                "No changed requirement term connects to this artifact; prior revision remains valid for its originating revision.".to_string()
            },
            matched_terms: matched_vec,
        });
        if affected {
            completed_work.push(OrderImpactItem {
                id: new_id("oimp"),
                area: ImpactArea::InterfaceContract,
                nature: ImpactNature::CompatibilityReview,
                title: format!("Interface/data contract in `{}`", artifact.path),
                classification: ImpactClassification::RequiresCompatibilityReview,
                subject_id: Some(artifact.path.clone()),
                origin_assignment_revision: Some(artifact.last_assignment_revision),
                historical_evidence_preserved: true,
                requires_adaptation: true,
                reason: format!(
                    "Changed requirements affect the interface/data contract represented by `{}`; review existing user data, compatibility, migration and rollback before continuing dependent work.",
                    artifact.path
                ),
                matched_terms: Vec::new(),
            });
        }
    }

    for decision in &detail.decisions {
        let tokens = impact_terms(&format!(
            "{}\n{}\n{}",
            decision.title,
            decision.body,
            decision.alternatives.as_deref().unwrap_or("")
        ));
        let matched = matched_terms(&change_terms_set, &tokens);
        let affected = !matched.is_empty();
        completed_work.push(OrderImpactItem {
            id: new_id("oimp"),
            area: ImpactArea::AssumptionOrDecision,
            nature: if affected {
                ImpactNature::CompatibilityReview
            } else {
                ImpactNature::AcceptedHistorical
            },
            title: format!("Decision `{}` — {}", decision.id, decision.title),
            classification: if affected {
                ImpactClassification::RequiresCompatibilityReview
            } else {
                ImpactClassification::StillValid
            },
            subject_id: Some(decision.id.clone()),
            origin_assignment_revision: None,
            historical_evidence_preserved: true,
            requires_adaptation: affected,
            reason: if affected {
                format!(
                    "Earlier assumption/decision matches changed requirement term(s): {}. Review whether it still holds without erasing the historical rationale.",
                    matched.join(", ")
                )
            } else {
                "Decision does not match the changed requirement terms; historical rationale remains intact.".to_string()
            },
            matched_terms: matched,
        });
    }

    for view in &detail.tasks {
        let Some(task) = &view.task else { continue };
        if matches!(task.state, TaskState::Cancelled) {
            continue;
        }
        let origin = view.link.assignment_revision;
        let evidence = evidence_by_task.get(&task.id).cloned().unwrap_or_default();
        if evidence.is_empty() {
            continue;
        }
        let task_title_lower = task.title.to_lowercase();
        let affected_task = matched_completed_tasks.keys().any(|id| id == &task.id);
        let evidence_matches = matched_completed_tasks
            .values()
            .flatten()
            .any(|term| task_title_lower.contains(term.as_str()));
        for item in evidence {
            let provenance = provenance_by_evidence.get(item.id.as_str());
            let origin_revision = provenance
                .map(|value| value.origin_assignment_revision)
                .unwrap_or(origin);
            let received_revision = provenance
                .map(|value| value.received_assignment_revision)
                .unwrap_or(origin);
            let compatible = latest_compatible_for_revision(
                &detail.evidence_compatibilities,
                &item.id,
                proposed_revision,
            );
            let needs_verification =
                affected_task || evidence_matches || origin_revision != proposed_revision;
            let classification = if affected_task || evidence_matches {
                ImpactClassification::RequiresAdditionalVerification
            } else if origin_revision != proposed_revision && compatible != Some(true) {
                ImpactClassification::RequiresCompatibilityReview
            } else {
                ImpactClassification::StillValid
            };
            completed_work.push(OrderImpactItem {
                id: new_id("oimp"),
                area: ImpactArea::TestOrEvidence,
                nature: if needs_verification {
                    ImpactNature::Verification
                } else {
                    ImpactNature::AcceptedHistorical
                },
                title: format!("Evidence `{}` — {}", item.id, item.label),
                classification,
                subject_id: Some(item.id.clone()),
                origin_assignment_revision: Some(origin_revision),
                historical_evidence_preserved: true,
                requires_adaptation: false,
                reason: format!(
                    "Evidence originated in assignment r{origin_revision} and was received while r{received_revision} was active{}. {}",
                    match compatible {
                        Some(true) => "; explicitly assessed compatible for the proposed revision",
                        Some(false) => "; explicitly assessed incompatible for the proposed revision",
                        None => "; no compatibility assessment for the proposed revision exists yet",
                    },
                    if needs_verification {
                        "It is preserved and cannot silently satisfy the new revision's acceptance requirements without revision-specific verification or explicit compatibility review."
                    } else {
                        "It remains valid for its originating revision."
                    }
                ),
                matched_terms: Vec::new(),
            });
        }
    }

    let any_affected_completed = !affected_completed_task_ids.is_empty()
        || !affected_artifact_paths.is_empty()
        || completed_work.iter().any(|item| item.requires_adaptation);
    if any_affected_completed {
        completed_work.push(OrderImpactItem {
            id: new_id("oimp"),
            area: ImpactArea::ExistingUserData,
            nature: ImpactNature::CompatibilityReview,
            title: "Existing user data and compatibility".into(),
            classification: ImpactClassification::RequiresCompatibilityReview,
            subject_id: None,
            origin_assignment_revision: None,
            historical_evidence_preserved: true,
            requires_adaptation: false,
            reason: "Completed contracts affected by the change may have stored user data; review compatibility explicitly before migration or rollout. No data loss is assumed.".into(),
            matched_terms: Vec::new(),
        });
        completed_work.push(OrderImpactItem {
            id: new_id("oimp"),
            area: ImpactArea::Migration,
            nature: ImpactNature::CompatibilityReview,
            title: "Migration requirements".into(),
            classification: ImpactClassification::RequiresCompatibilityReview,
            subject_id: None,
            origin_assignment_revision: None,
            historical_evidence_preserved: true,
            requires_adaptation: false,
            reason: "Migration steps must be recorded and validated during adaptation compatibility validation; none are fabricated by analysis.".into(),
            matched_terms: Vec::new(),
        });
        completed_work.push(OrderImpactItem {
            id: new_id("oimp"),
            area: ImpactArea::Rollback,
            nature: ImpactNature::CompatibilityReview,
            title: "Rollback requirements".into(),
            classification: ImpactClassification::RequiresCompatibilityReview,
            subject_id: None,
            origin_assignment_revision: None,
            historical_evidence_preserved: true,
            requires_adaptation: false,
            reason: "Rollback/restore behavior for affected artifacts must be checked before dependent work resumes.".into(),
            matched_terms: Vec::new(),
        });
    } else {
        for area in [
            ImpactArea::ExistingUserData,
            ImpactArea::Migration,
            ImpactArea::Rollback,
        ] {
            completed_work.push(OrderImpactItem {
                id: new_id("oimp"),
                area,
                nature: ImpactNature::AcceptedHistorical,
                title: match area {
                    ImpactArea::ExistingUserData => "Existing user data and compatibility",
                    ImpactArea::Migration => "Migration requirements",
                    _ => "Rollback requirements",
                }
                .into(),
                classification: ImpactClassification::StillValid,
                subject_id: None,
                origin_assignment_revision: None,
                historical_evidence_preserved: true,
                requires_adaptation: false,
                reason: "No completed item matched the changed requirements; no new migration or rollback obligation was identified deterministically.".into(),
                matched_terms: Vec::new(),
            });
        }
    }

    // Future work and blocking decisions.
    let mut future_work = Vec::new();
    let mut affected_future_task_ids = Vec::new();
    let mut blocked_task_ids = Vec::new();
    let affected_completed_set: BTreeSet<String> =
        affected_completed_task_ids.iter().cloned().collect();
    for (task_id, title, origin, tokens) in &future_tasks {
        let token_set: BTreeSet<String> = tokens.split_whitespace().map(str::to_string).collect();
        let direct = matched_terms(&change_terms_set, &token_set);
        let closure = dependency_closure(&detail.task_dependencies, task_id);
        let affected_prerequisites: Vec<String> = closure
            .intersection(&affected_completed_set)
            .cloned()
            .collect();
        let linked_to_affected = !affected_prerequisites.is_empty();
        let affected = !direct.is_empty() || linked_to_affected;
        if affected {
            affected_future_task_ids.push(task_id.clone());
            blocked_task_ids.push(task_id.clone());
        }
        future_work.push(OrderImpactItem {
            id: new_id("oimp"),
            area: ImpactArea::FutureWork,
            nature: if affected {
                ImpactNature::Adaptation
            } else {
                ImpactNature::Independent
            },
            title: format!("Planned/active task `{task_id}` — {title}"),
            classification: if affected {
                ImpactClassification::RequiresModification
            } else {
                ImpactClassification::StillValid
            },
            subject_id: Some(task_id.clone()),
            origin_assignment_revision: Some(*origin),
            historical_evidence_preserved: true,
            requires_adaptation: false,
            reason: if affected {
                format!(
                    "{}{} This task pauses at a safe point and may resume only after affected completed work is adapted and verified.",
                    if direct.is_empty() {
                        String::new()
                    } else {
                        format!("Task matches changed term(s) {}. ", direct.join(", "))
                    },
                    if linked_to_affected {
                        format!(
                            "It depends on affected completed task(s) {}.",
                            affected_prerequisites.join(", ")
                        )
                    } else {
                        String::new()
                    }
                )
            } else {
                "No changed requirement term or dependency path reaches this task; independent work may continue.".to_string()
            },
            matched_terms: direct,
        });
    }

    let new_work = vec![OrderImpactItem {
        id: new_id("oimp"),
        area: ImpactArea::NewWork,
        nature: ImpactNature::NewRequirement,
        title: format!("New requirement: {title}"),
        classification: ImpactClassification::NewRequirement,
        subject_id: Some(change_id.to_string()),
        origin_assignment_revision: Some(proposed_revision),
        historical_evidence_preserved: true,
        requires_adaptation: false,
        reason: "Requested new/changed requirement. It is new work (or an adaptation after approval), not evidence that previously accepted work was an original defect.".into(),
        matched_terms: Vec::new(),
    }];

    let dependencies: Vec<OrderImpactDependency> = detail
        .task_dependencies
        .iter()
        .map(|dependency| {
            let closure = dependency_closure(&detail.task_dependencies, &dependency.task_id);
            let affected = blocked_task_ids.contains(&dependency.task_id)
                || affected_completed_set.contains(&dependency.depends_on_task_id)
                || closure.iter().any(|id| affected_completed_set.contains(id));
            OrderImpactDependency {
                task_id: dependency.task_id.clone(),
                depends_on_task_id: dependency.depends_on_task_id.clone(),
                task_title: task_title_map.get(&dependency.task_id).cloned(),
                depends_on_title: task_title_map
                    .get(&dependency.depends_on_task_id)
                    .cloned(),
                affected,
                reason: if affected {
                    "Dependency path reaches completed work affected by the assignment change; dependent execution is fenced until adaptation verification.".into()
                } else {
                    "Dependency path does not reach affected completed work.".into()
                },
            }
        })
        .collect();

    let unresolved_questions: Vec<String> = issues
        .iter()
        .filter(|issue| issue.status.is_open())
        .filter(|issue| {
            let tokens = impact_terms(&format!("{}\n{}", issue.title, issue.body));
            !matched_terms(&change_terms_set, &tokens).is_empty()
        })
        .map(|issue| format!("{}: {}", issue.id, issue.title))
        .collect();
    let mut risks = Vec::new();
    if any_affected_completed {
        risks.push(
            "Dependent unfinished tasks are paused at safe points until affected completed work is adapted and regression-verified."
                .to_string(),
        );
        risks.push(
            "Existing verified evidence from earlier revisions is preserved but requires explicit compatibility review before reuse."
                .to_string(),
        );
    }
    for dependency in &dependencies {
        if dependency.affected {
            risks.push(format!(
                "Task `{}` depends on affected `{}`; it must not publish results as current until the adaptation gate passes.",
                dependency.task_id, dependency.depends_on_task_id
            ));
        }
    }
    let empty_adaptation_set = !completed_work.iter().any(|item| item.requires_adaptation);
    let adaptation_count = completed_work
        .iter()
        .filter(|item| item.requires_adaptation)
        .count();
    let valid_count = completed_work
        .iter()
        .filter(|item| item.classification == ImpactClassification::StillValid)
        .count();
    let future_independent = future_work
        .iter()
        .filter(|item| item.classification == ImpactClassification::StillValid)
        .count();
    let summary = if empty_adaptation_set {
        format!(
            "Impact analysis for change `{change_id}` (r{base_revision} -> r{proposed_revision}): no completed work requires adaptation (empty adaptation set justified); {valid_count} completed/historical item(s) remain valid; {future_independent} future task(s) independent; {} future task(s) affected and paused.",
            affected_future_task_ids.len()
        )
    } else {
        format!(
            "Impact analysis for change `{change_id}` (r{base_revision} -> r{proposed_revision}): {adaptation_count} affected completed/interface item(s) require adaptation; {valid_count} item(s) remain valid; {} completed task(s) affected; {} future task(s) fenced/blocked; {future_independent} independent future task(s) may continue; historical evidence preserved.",
            affected_completed_task_ids.len(),
            blocked_task_ids.len()
        )
    };
    let analysis = OrderImpactAnalysis {
        schema_version: ORDER_INTERVENTION_SCHEMA_VERSION,
        id: new_id("oimp"),
        order_id: order_id.to_string(),
        change_request_id: change_id.to_string(),
        base_revision,
        proposed_revision,
        generated_by: generated_by.to_string(),
        generated_at: now,
        method: "deterministic-keyword-and-dependency-graph; no inference or paid provider calls"
            .into(),
        change_terms,
        completed_work,
        future_work,
        new_work,
        dependencies,
        estimates: Vec::new(),
        risks,
        alternatives: Vec::new(),
        unresolved_questions,
        affected_completed_task_ids,
        affected_future_task_ids,
        affected_artifact_paths,
        blocked_task_ids,
        empty_adaptation_set,
        summary,
    };
    // Keep the analysis bounded.
    if analysis.completed_work.len() + analysis.future_work.len() > MAX_IMPACT_ITEMS {
        return Err(OrderError::new(
            "order_impact_too_large",
            "Impact analysis exceeds the bounded item limit; split the order or archive old work first.",
        ));
    }
    Ok(analysis)
}

pub fn render_impact_report(analysis: &OrderImpactAnalysis) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# Impact analysis — change `{}`\n\n- **Order:** `{}`\n- **Revisions:** r{} → r{}\n- **Generated:** {} by `{}`\n- **Method:** {}\n- **Empty adaptation set:** {}\n\n{}\n",
        analysis.change_request_id,
        analysis.order_id,
        analysis.base_revision,
        analysis.proposed_revision,
        analysis.generated_at,
        analysis.generated_by,
        analysis.method,
        if analysis.empty_adaptation_set { "yes (justified)" } else { "no" },
        analysis.summary
    ));
    if !analysis.change_terms.is_empty() {
        out.push_str(&format!(
            "Matched requirement terms: {}\n\n",
            analysis.change_terms.join(", ")
        ));
    }
    out.push_str("## Completed work (examined first)\n\n");
    for item in &analysis.completed_work {
        out.push_str(&format!(
            "- **{}** `{}` — `{}` · nature `{}` · subject {}{} · historical evidence preserved: {}\n  - {}\n",
            item.area.code(),
            item.title.replace('\n', " "),
            item.classification.code(),
            item.nature.code(),
            item.subject_id.as_deref().unwrap_or("—"),
            item.origin_assignment_revision
                .map(|rev| format!(" · origin r{rev}"))
                .unwrap_or_default(),
            if item.historical_evidence_preserved { "yes" } else { "no" },
            item.reason.replace('\n', " ")
        ));
    }
    out.push_str("\n## Future work\n\n");
    if analysis.future_work.is_empty() {
        out.push_str("_No unfinished tasks recorded._\n");
    } else {
        for item in &analysis.future_work {
            out.push_str(&format!(
                "- **{}** `{}` — `{}` · nature `{}`\n  - {}\n",
                item.area.code(),
                item.title.replace('\n', " "),
                item.classification.code(),
                item.nature.code(),
                item.reason.replace('\n', " ")
            ));
        }
    }
    out.push_str("\n## New work\n\n");
    for item in &analysis.new_work {
        out.push_str(&format!(
            "- `{}` — `{}`: {}\n",
            item.title.replace('\n', " "),
            item.classification.code(),
            item.reason.replace('\n', " ")
        ));
    }
    out.push_str("\n## Dependencies\n\n");
    if analysis.dependencies.is_empty() {
        out.push_str("_No explicit task dependencies recorded._\n");
    } else {
        for dep in &analysis.dependencies {
            out.push_str(&format!(
                "- `{}` → depends on `{}` · affected: {} · {}\n",
                dep.task_id, dep.depends_on_task_id, dep.affected, dep.reason
            ));
        }
    }
    out.push_str("\n## Blocking and independent work\n\n");
    if analysis.blocked_task_ids.is_empty() {
        out.push_str("- Tasks paused for the adaptation gate: none\n");
    } else {
        out.push_str(&format!(
            "- Tasks paused for the adaptation gate: {}\n",
            analysis.blocked_task_ids.join(", ")
        ));
    }
    let independent: Vec<&str> = analysis
        .future_work
        .iter()
        .filter(|item| item.classification == ImpactClassification::StillValid)
        .filter_map(|item| item.subject_id.as_deref())
        .collect();
    out.push_str(&format!(
        "- Independent future tasks allowed to continue: {}\n",
        if independent.is_empty() {
            "none recorded".into()
        } else {
            independent.join(", ")
        }
    ));
    out.push_str("\n## Estimates, risks, alternatives and unresolved questions\n\n");
    if analysis.estimates.is_empty() {
        out.push_str("- Effort/resource estimates: not estimated (no provider supplied an estimate; none fabricated)\n");
    } else {
        for estimate in &analysis.estimates {
            out.push_str(&format!(
                "- Estimate for `{}`: effort {:?}, resources {:?} (supplied by `{}`)\n",
                estimate.item_id,
                estimate.effort_note,
                estimate.resource_note,
                estimate.supplied_by
            ));
        }
    }
    for risk in &analysis.risks {
        out.push_str(&format!("- Risk: {risk}\n"));
    }
    if analysis.alternatives.is_empty() {
        out.push_str("- Alternatives: none recorded\n");
    } else {
        for alternative in &analysis.alternatives {
            out.push_str(&format!("- Alternative: {alternative}\n"));
        }
    }
    if analysis.unresolved_questions.is_empty() {
        out.push_str("- Unresolved questions: none identified\n");
    } else {
        for question in &analysis.unresolved_questions {
            out.push_str(&format!("- Unresolved question: {question}\n"));
        }
    }
    out.push_str("\n## Relevant evidence\n\n");
    let evidence_items: Vec<&OrderImpactItem> = analysis
        .completed_work
        .iter()
        .filter(|item| item.area == ImpactArea::TestOrEvidence)
        .collect();
    if evidence_items.is_empty() {
        out.push_str("_No task evidence recorded yet._\n");
    } else {
        for item in evidence_items {
            out.push_str(&format!(
                "- `{}` — `{}` · origin r{}\n",
                item.subject_id.as_deref().unwrap_or("—"),
                item.classification.code(),
                item.origin_assignment_revision.unwrap_or(0)
            ));
        }
    }
    out
}

// ---------------------------------------------------------------------- delivery and evidence

impl OrderService {
    pub fn deliver_events(
        &self,
        actor: &OrderActor,
        order_id: &str,
        after_seq: i64,
        limit: Option<usize>,
        now: i64,
    ) -> Result<OrderEventDeliveryPage, OrderError> {
        let limit = limit
            .unwrap_or(DEFAULT_ORDER_EVENT_PAGE)
            .clamp(1, MAX_ORDER_EVENT_PAGE);
        let after = after_seq.max(0);
        self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::View)?;
            let mut statement = tx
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
            let latest_event_seq: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM order_events WHERE order_id = ?1",
                    [order_id],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            let previous: i64 = tx
                .query_row(
                    "SELECT delivered_seq FROM order_event_deliveries \
                     WHERE order_id = ?1 AND principal_id = ?2",
                    params![order_id, actor.principal_id()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?
                .unwrap_or(0);
            let delivered = previous.max(next_cursor).min(latest_event_seq);
            tx.execute(
                "INSERT INTO order_event_deliveries(order_id, principal_id, delivered_seq, \
                 delivered_at, updated_at) VALUES (?1,?2,?3,?4,?4) \
                 ON CONFLICT(order_id, principal_id) DO UPDATE SET \
                 delivered_seq = excluded.delivered_seq, delivered_at = excluded.delivered_at, \
                 updated_at = excluded.updated_at",
                params![order_id, actor.principal_id(), delivered, now],
            )
            .map_err(map_sql_error)?;
            let acknowledged_seq: i64 = tx
                .query_row(
                    "SELECT acknowledged_seq FROM order_event_acks \
                     WHERE order_id = ?1 AND principal_id = ?2",
                    params![order_id, actor.principal_id()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?
                .unwrap_or(0);
            Ok(OrderEventDeliveryPage {
                order_id: order_id.to_string(),
                events,
                next_cursor,
                has_more,
                delivered_seq: delivered,
                acknowledged_seq,
                latest_event_seq,
                order_revision: order.record_revision,
                snapshot_cursor: latest_event_seq,
                content_trust: ORDER_CONTENT_TRUST.to_string(),
            })
        })
    }

    pub fn mark_events_delivered(
        &self,
        actor: &OrderActor,
        order_id: &str,
        seq: i64,
        now: i64,
    ) -> Result<i64, OrderError> {
        if seq < 0 {
            return Err(invalid("Delivery cursor must not be negative."));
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
            let previous: i64 = tx
                .query_row(
                    "SELECT delivered_seq FROM order_event_deliveries \
                     WHERE order_id = ?1 AND principal_id = ?2",
                    params![order_id, actor.principal_id()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?
                .unwrap_or(0);
            let next = previous.max(target);
            tx.execute(
                "INSERT INTO order_event_deliveries(order_id, principal_id, delivered_seq, \
                 delivered_at, updated_at) VALUES (?1,?2,?3,?4,?4) \
                 ON CONFLICT(order_id, principal_id) DO UPDATE SET \
                 delivered_seq = excluded.delivered_seq, delivered_at = excluded.delivered_at, \
                 updated_at = excluded.updated_at",
                params![order_id, actor.principal_id(), next, now],
            )
            .map_err(map_sql_error)?;
            Ok(next)
        })
    }

    pub fn event_delivery_status(
        &self,
        actor: &OrderActor,
        order_id: &str,
    ) -> Result<OrderEventDeliveryStatus, OrderError> {
        self.with_read(|conn| {
            let (order, _) = self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
            let latest_event_seq: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM order_events WHERE order_id = ?1",
                    [order_id],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            let participants = load_participants_conn(conn, order_id)?;
            let mut active_ids: BTreeSet<String> = participants
                .iter()
                .filter(|participant| participant.state == ParticipantState::Active)
                .map(|participant| participant.principal_id.clone())
                .collect();
            if actor.is_owner() {
                active_ids.insert(actor.principal_id().to_string());
            }
            // Only active/current principals are listed; removed participants are never exposed.
            let mut rows = Vec::new();
            for principal_id in active_ids {
                let delivered: (i64, Option<i64>) = conn
                    .query_row(
                        "SELECT delivered_seq, delivered_at FROM order_event_deliveries \
                         WHERE order_id = ?1 AND principal_id = ?2",
                        params![order_id, principal_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()
                    .map_err(map_sql_error)?
                    .unwrap_or((0, None));
                let acknowledged: i64 = conn
                    .query_row(
                        "SELECT acknowledged_seq FROM order_event_acks \
                         WHERE order_id = ?1 AND principal_id = ?2",
                        params![order_id, principal_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?
                    .unwrap_or(0);
                rows.push(OrderParticipantDelivery {
                    principal_id,
                    delivered_seq: delivered.0,
                    delivered_at: delivered.1,
                    acknowledged_seq: acknowledged,
                    pending_seq: (latest_event_seq - delivered.0).max(0),
                });
            }
            rows.sort_by(|left, right| left.principal_id.cmp(&right.principal_id));
            let mine = rows
                .iter()
                .find(|row| row.principal_id == actor.principal_id())
                .cloned();
            Ok(OrderEventDeliveryStatus {
                order_id: order_id.to_string(),
                latest_event_seq,
                order_revision: order.record_revision,
                my_delivered_seq: mine.as_ref().map(|row| row.delivered_seq).unwrap_or(0),
                my_acknowledged_seq: mine.as_ref().map(|row| row.acknowledged_seq).unwrap_or(0),
                participants: rows,
                content_trust: ORDER_CONTENT_TRUST.to_string(),
            })
        })
    }

    pub fn review_evidence_compatibility(
        &self,
        actor: &OrderActor,
        order_id: &str,
        request: ReviewEvidenceCompatibilityRequest,
        now: i64,
    ) -> Result<OrderEvidenceCompatibility, OrderError> {
        validate_required(
            "compatibility rationale",
            &request.rationale,
            MAX_ORDER_SHORT_TEXT_BYTES,
        )?;
        let mut created = None;
        self.with_write(|tx| {
            let (order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::EditFiles)?;
            let target = request
                .target_assignment_revision
                .unwrap_or(order.current_assignment_revision);
            if target == 0 || target > order.current_assignment_revision {
                return Err(invalid(
                    "Compatibility target revision must exist and not exceed the current accepted revision.",
                ));
            }
            let provenance: Option<String> = tx
                .query_row(
                    "SELECT record_json FROM order_evidence_provenance \
                     WHERE evidence_id = ?1 AND order_id = ?2",
                    params![request.evidence_id, order_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            let Some(provenance_json) = provenance else {
                return Err(OrderError::new(
                    "order_evidence_not_found",
                    "The evidence does not belong to this order.",
                ));
            };
            let provenance: OrderEvidenceProvenance = serde_json::from_str(&provenance_json)
                .map_err(|_| corrupt("parse evidence provenance"))?;
            if !provenance.verify_digest() {
                return Err(corrupt("evidence provenance digest mismatch"));
            }
            if let Some(change_id) = &request.change_request_id {
                let exists: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM order_change_requests WHERE order_id = ?1 AND id = ?2",
                        params![order_id, change_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if exists.is_none() {
                    return Err(OrderError::new(
                        "order_change_request_not_found",
                        "The referenced change request was not found.",
                    ));
                }
            }
            let mut record = OrderEvidenceCompatibility {
                schema_version: ORDER_INTERVENTION_SCHEMA_VERSION,
                id: new_id("oec"),
                order_id: order_id.to_string(),
                evidence_id: request.evidence_id.clone(),
                target_assignment_revision: target,
                compatible: request.compatible,
                rationale: request.rationale.trim().to_string(),
                change_request_id: request.change_request_id.clone(),
                assessed_by: actor.principal_id().to_string(),
                assessed_at: now,
                record_digest: String::new(),
            };
            record.seal();
            let json = serde_json::to_string(&record).map_err(|_| corrupt("serialize compatibility"))?;
            tx.execute(
                "INSERT INTO order_evidence_compatibilities(id, order_id, evidence_id, \
                 target_assignment_revision, compatible, assessed_by, assessed_at, record_digest, \
                 record_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    record.id,
                    record.order_id,
                    record.evidence_id,
                    record.target_assignment_revision as i64,
                    i64::from(record.compatible),
                    record.assessed_by,
                    record.assessed_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(map_sql_error)?;
            append_event_refs_tx(
                tx,
                &order,
                actor,
                "evidence_compatibility_reviewed",
                &bounded(
                    &format!(
                        "Evidence {} compatibility for r{}: {}",
                        record.evidence_id,
                        record.target_assignment_revision,
                        if record.compatible { "compatible" } else { "not compatible" }
                    ),
                    200,
                ),
                serde_json::json!({
                    "evidence_id": record.evidence_id,
                    "target_assignment_revision": record.target_assignment_revision,
                    "origin_assignment_revision": provenance.origin_assignment_revision,
                    "compatible": record.compatible,
                    "rationale": record.rationale,
                    "change_request_id": record.change_request_id,
                }),
                OrderEventRefs {
                    scope: Some("evidence"),
                    change_request_id: record.change_request_id.as_deref(),
                    assignment_revision: Some(record.target_assignment_revision),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            created = Some(record);
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(created.expect("compatibility assessment committed"))
    }

    // ------------------------------------------------------------------ task dependencies and artifacts

    pub fn add_task_dependency(
        &self,
        actor: &OrderActor,
        order_id: &str,
        request: AddTaskDependencyRequest,
        now: i64,
    ) -> Result<OrderTaskDependency, OrderError> {
        let dependency = self.with_write(|tx| {
            let (order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::ManageTasks)?;
            if request.task_id == request.depends_on_task_id {
                return Err(invalid("A task cannot depend on itself."));
            }
            let Some(task_link) = load_task_link_tx(tx, order_id, &request.task_id)? else {
                return Err(OrderError::new(
                    "order_task_not_found",
                    "The dependent task does not belong to this order.",
                ));
            };
            if load_task_link_tx(tx, order_id, &request.depends_on_task_id)?.is_none() {
                return Err(OrderError::new(
                    "order_task_not_found",
                    "The prerequisite task does not belong to this order.",
                ));
            }
            let existing = load_task_dependencies_conn(tx, order_id)?;
            if existing.iter().any(|item| {
                item.task_id == request.task_id
                    && item.depends_on_task_id == request.depends_on_task_id
            }) {
                return Err(OrderError::new(
                    "order_task_dependency_exists",
                    "This task dependency already exists.",
                ));
            }
            // Reject cycles (including indirect ones).
            let mut probe = existing.clone();
            probe.push(OrderTaskDependency {
                order_id: order_id.to_string(),
                task_id: request.task_id.clone(),
                depends_on_task_id: request.depends_on_task_id.clone(),
                created_by: actor.principal_id().to_string(),
                created_at: now,
            });
            if dependency_closure(&probe, &request.task_id).contains(&request.task_id) {
                return Err(invalid(
                    "Task dependency would create a cycle; reject the dependency.",
                ));
            }
            let dependency = OrderTaskDependency {
                order_id: order_id.to_string(),
                task_id: request.task_id.clone(),
                depends_on_task_id: request.depends_on_task_id.clone(),
                created_by: actor.principal_id().to_string(),
                created_at: now,
            };
            tx.execute(
                "INSERT INTO order_task_dependencies(order_id, task_id, depends_on_task_id, \
                 created_by, created_at) VALUES (?1,?2,?3,?4,?5)",
                params![
                    dependency.order_id,
                    dependency.task_id,
                    dependency.depends_on_task_id,
                    dependency.created_by,
                    dependency.created_at,
                ],
            )
            .map_err(map_sql_error)?;
            append_event_refs_tx(
                tx,
                &order,
                actor,
                "task_dependency_added",
                &bounded(
                    &format!(
                        "Task {} now depends on {}",
                        request.task_id, request.depends_on_task_id
                    ),
                    200,
                ),
                serde_json::json!({
                    "task_id": request.task_id,
                    "depends_on_task_id": request.depends_on_task_id,
                    "task_origin_assignment_revision": task_link.assignment_revision,
                }),
                OrderEventRefs {
                    task_id: Some(&request.task_id),
                    scope: Some("dependency"),
                    assignment_revision: Some(task_link.assignment_revision),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            Ok(dependency)
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(dependency)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn complete_task_with_verified_result(
        &self,
        actor: &OrderActor,
        order_id: &str,
        task_id: &str,
        expected_revision: u64,
        request: CompleteTaskRequest,
        now: i64,
    ) -> Result<OrderTaskView, OrderError> {
        validate_required("result summary", &request.summary, 300)?;
        if request.summary.chars().count() > 300 {
            return Err(invalid("Result summary must be at most 300 characters."));
        }
        if request.evidence_refs.is_empty() {
            return Err(invalid(
                "Verified completion requires at least one recorded evidence reference.",
            ));
        }
        if request.evidence_refs.len() > 32 {
            return Err(invalid("At most 32 evidence references are allowed."));
        }
        let verification_code = if request.verification_code.trim().is_empty() {
            "participant_verified".to_string()
        } else {
            request.verification_code.trim().to_string()
        };
        validate_text("verification code", &verification_code, 80)?;
        if let Some(note) = &request.note {
            validate_text("completion note", note, MAX_ORDER_SHORT_TEXT_BYTES)?;
        }
        let link = self.with_read(|conn| {
            let (order, _) =
                self.authorize_conn(conn, actor, order_id, OrderCapability::ManageTasks)?;
            if order.state != OrderState::Active {
                return Err(OrderError::new(
                    "order_not_active",
                    "Task completion requires an active order.",
                ));
            }
            let Some(link) = tasks::load_task_link_conn(conn, order_id, task_id)? else {
                return Err(OrderError::new(
                    "order_task_not_found",
                    "The task does not belong to this order.",
                ));
            };
            if let Some(change_id) = task_blocked_by_change_conn(conn, order_id, task_id)? {
                return Err(OrderError::new(
                    "order_task_blocked_pending_adaptation",
                    format!(
                        "Task `{task_id}` is paused pending adaptation/verification of change `{change_id}` and cannot publish a completed result."
                    ),
                ));
            }
            Ok(link)
        })?;
        for evidence_id in &request.evidence_refs {
            let evidence = self
                .store
                .load_evidence(evidence_id)
                .map_err(OrderError::from)?
                .ok_or_else(|| {
                    OrderError::new(
                        "order_evidence_not_found",
                        "A referenced evidence record was not found.",
                    )
                })?;
            if evidence.task_id != task_id {
                return Err(OrderError::new(
                    "order_evidence_not_found",
                    "A referenced evidence record belongs to another task.",
                ));
            }
        }
        let mut task = self
            .store
            .load_task(task_id)
            .map_err(OrderError::from)?
            .ok_or_else(|| {
                OrderError::new("order_task_not_found", "The task record is unavailable.")
            })?;
        if task.record_revision != expected_revision {
            return Err(OrderError::new(
                "order_task_conflict",
                "The task changed since the expected revision; reload before completing it.",
            ));
        }
        if task.state.is_terminal() {
            return Err(OrderError::new(
                "order_task_invalid_transition",
                "A terminal task cannot be completed again.",
            ));
        }
        if task.current_attempt_id.is_none() {
            // start_attempt requires a state that can transition to Running; a manually Running
            // task without an attempt is first parked at a safe point, then started normally.
            if task.state == TaskState::Running {
                let rev = task.record_revision;
                task = self
                    .store
                    .transition_task(
                        task_id,
                        rev,
                        TaskState::Paused,
                        now,
                        Some("prepare attempt"),
                    )
                    .map_err(OrderError::from)?;
            }
            let responsible = task
                .responsible_agent_id
                .clone()
                .unwrap_or_else(|| actor.principal_id().to_string());
            let attempt = AttemptRecord::start(
                &format!("att:{}", rc_core::random::random_hex(12)),
                task_id,
                task.current_revision,
                &responsible,
                now,
            )
            .map_err(OrderError::from)?;
            let (_, attempt) = self
                .store
                .start_attempt(&attempt)
                .map_err(OrderError::from)?;
            task = self
                .store
                .load_task(task_id)
                .map_err(OrderError::from)?
                .ok_or_else(|| corrupt("task missing after attempt start"))?;
            let _ = attempt;
        }
        let attempt_id = task.current_attempt_id.clone().ok_or_else(|| {
            OrderError::new("order_task_error", "Task attempt identity is missing.")
        })?;
        let mut result = ResultReference {
            id: format!("res:{}", rc_core::random::random_hex(12)),
            attempt_id,
            task_revision: task.current_revision,
            summary: request.summary.trim().to_string(),
            verified: true,
            verification_code,
            evidence_refs: request.evidence_refs.clone(),
            created_at: now,
        };
        let _ = &mut result;
        let with_result = self
            .store
            .record_result(&result, now)
            .map_err(OrderError::from)?;
        let completed = self
            .store
            .complete_task(
                task_id,
                with_result.record_revision,
                now,
                request.note.as_deref(),
            )
            .map_err(OrderError::from)?;
        self.with_write(|tx| {
            let (latest_order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::ManageTasks)?;
            append_event_refs_tx(
                tx,
                &latest_order,
                actor,
                "task_completed",
                &bounded(&format!("Task `{}` completed with verified result", completed.title), 200),
                serde_json::json!({
                    "task_id": task_id,
                    "result_id": result.id,
                    "verified": true,
                    "verification_code": result.verification_code,
                    "evidence_refs": result.evidence_refs,
                    "task_revision": completed.current_revision,
                    "origin_assignment_revision": link.assignment_revision,
                    "active_assignment_revision": latest_order.current_assignment_revision,
                    "requires_compatibility_review": link.assignment_revision != latest_order.current_assignment_revision,
                }),
                OrderEventRefs {
                    task_id: Some(task_id),
                    scope: Some("task"),
                    assignment_revision: Some(link.assignment_revision),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        self.load_order_task_view(actor, order_id, task_id)
    }

    pub fn write_task_artifact(
        &self,
        actor: &OrderActor,
        order_id: &str,
        task_id: &str,
        request: WriteArtifactRequest,
        now: i64,
    ) -> Result<OrderArtifactWriteReceipt, OrderError> {
        let link = self.with_read(|conn| {
            let (order, _) =
                self.authorize_conn(conn, actor, order_id, OrderCapability::ManageTasks)?;
            if order.state != OrderState::Active {
                return Err(OrderError::new(
                    "order_not_active",
                    "Files can be written only while the order is active.",
                ));
            }
            let Some(link) = tasks::load_task_link_conn(conn, order_id, task_id)? else {
                return Err(OrderError::new(
                    "order_task_not_found",
                    "The task does not belong to this order.",
                ));
            };
            if let Some(change_id) =
                task_blocked_by_change_conn(conn, order_id, task_id)?
            {
                return Err(OrderError::new(
                    "order_task_blocked_pending_adaptation",
                    format!(
                        "Task `{task_id}` is paused pending adaptation/verification of change `{change_id}` and cannot publish artifacts as current results."
                    ),
                ));
            }
            Ok(link)
        })?;
        let receipt = self.write_artifact_inner_with_provenance(
            actor,
            order_id,
            request,
            now,
            true,
            true,
            Some((task_id, link.assignment_revision)),
        )?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(receipt)
    }

    pub fn impact_report(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
    ) -> Result<OrderImpactReport, OrderError> {
        let detail = self.get_order(actor, order_id)?;
        let change = detail
            .change_requests
            .iter()
            .find(|change| change.id == change_id)
            .ok_or_else(|| {
                OrderError::new(
                    "order_change_request_not_found",
                    "The assignment change request was not found.",
                )
            })?;
        let impact = change.impact.as_ref().ok_or_else(|| {
            OrderError::new(
                "order_impact_missing",
                "Impact analysis has not been recorded for this change request yet.",
            )
        })?;
        Ok(OrderImpactReport {
            order_id: order_id.to_string(),
            change_request_id: change_id.to_string(),
            base_revision: impact.base_revision,
            proposed_revision: impact.proposed_revision,
            summary: impact.summary.clone(),
            content: render_impact_report(impact),
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        })
    }

    // ------------------------------------------------------------------ assignment change workflow

    pub(crate) fn intervention_request_assignment_change(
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
        let detail = self.get_order(actor, order_id)?;
        if detail.order.state.is_terminal() {
            return Err(OrderError::new(
                "order_invalid_transition",
                "A terminal order cannot accept a change request.",
            ));
        }
        // Confirm the actor actually holds RequestChange (get_order only needs View).
        self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::RequestChange)?;
            Ok(())
        })?;
        let base_revision = detail.order.current_assignment_revision;
        let proposed_revision = base_revision.saturating_add(1);
        let change_id = new_id("ocreq");
        let impact = run_impact_analysis_for_change(
            self,
            actor,
            order_id,
            &change_id,
            request.title.trim(),
            &request.description,
            &request.assignment,
            &request.reason,
            request.acceptance_criteria.as_deref().unwrap_or(&[]),
            base_revision,
            proposed_revision,
            actor.principal_id(),
            now,
        )?;
        let mutation_reason = format!(
            "Blocked pending assignment change `{change_id}` (base r{base_revision}): affected completed work must be adapted and verified before dependent work resumes."
        );
        let mut planned_blocks = Vec::new();
        for task_id in &impact.blocked_task_ids {
            let Some(task) = self.store.load_task(task_id).map_err(OrderError::from)? else {
                continue;
            };
            if matches!(
                task.state,
                TaskState::Completed | TaskState::Failed | TaskState::Cancelled
            ) {
                continue;
            }
            planned_blocks.push(OrderBlockedTask {
                task_id: task.id.clone(),
                title: Some(task.title.clone()),
                previous_state: task.state.code().to_string(),
                reason: mutation_reason.clone(),
                blocked_at: now,
                blocked_by: actor.principal_id().to_string(),
                resumed_at: None,
                resumed_by: None,
                resume_note: None,
            });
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
            if order.current_assignment_revision != base_revision {
                return Err(order_conflict());
            }
            // Persist a checkpoint of the state the proposed change will affect.
            let task_links = load_task_links_tx(tx, order_id)?;
            let artifacts = load_artifacts_tx(tx, order_id)?;
            let mut checkpoint = OrderCheckpoint {
                schema_version: ORDER_SCHEMA_VERSION,
                id: new_id("ockpt"),
                order_id: order_id.to_string(),
                kind: OrderCheckpointKind::Checkpoint,
                assignment_revision: base_revision,
                note: format!(
                    "Checkpoint before assignment change `{change_id}`: {}",
                    request.title.trim()
                ),
                // The change record itself owns the next action; leaving a stale review step on
                // an immutable checkpoint would mislead status/handoff after a decision.
                pending_next_step: None,
                created_by: actor.principal_id().to_string(),
                task_ids: task_links.iter().map(|link| link.task_id.clone()).collect(),
                artifact_revisions: artifacts
                    .iter()
                    .map(|artifact| OrderArtifactSnapshot {
                        artifact_id: artifact.id.clone(),
                        revision: artifact.current_revision,
                        path: artifact.path.clone(),
                        sha256: artifact.current_sha256.clone(),
                    })
                    .collect(),
                created_at: now,
                record_digest: String::new(),
            };
            checkpoint.seal();
            insert_checkpoint_tx(tx, &checkpoint)?;
            let mut change = OrderChangeRequest {
                schema_version: ORDER_SCHEMA_VERSION,
                id: change_id.clone(),
                order_id: order_id.to_string(),
                requested_by: actor.principal_id().to_string(),
                title: request.title.trim().to_string(),
                description: request.description.trim().to_string(),
                assignment: request.assignment.clone(),
                acceptance_criteria: request.acceptance_criteria.clone().unwrap_or_default(),
                reason: request.reason.clone(),
                base_revision,
                status: ChangeRequestStatus::Requested,
                decided_by: None,
                decided_at: None,
                decision_note: None,
                assignment_revision: None,
                created_at: now,
                record_digest: String::new(),
                stage: ChangeLifecycleStage::ImpactReady,
                checkpoint_id: Some(checkpoint.id.clone()),
                impact: Some(impact.clone()),
                adaptation: None,
                blocked_tasks: planned_blocks.clone(),
                withdrawn_by: None,
                withdrawn_at: None,
                withdrawal_note: None,
            };
            change.seal();
            insert_change_request_tx(tx, &change)?;
            append_event_refs_tx(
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
                    "proposed_revision": proposed_revision,
                    "title": change.title,
                    "reason": change.reason,
                    "checkpoint_id": checkpoint.id,
                    "stage": change.stage.code(),
                    "blocked_task_ids": impact.blocked_task_ids,
                    "notification_scope": "all_authorized_participants",
                }),
                OrderEventRefs {
                    scope: Some("change_request"),
                    change_request_id: Some(&change.id),
                    assignment_revision: Some(base_revision),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            append_event_refs_tx(
                tx,
                &order,
                actor,
                "change_impact_ready",
                &bounded(&format!("Impact analysis ready: {}", impact.summary), 200),
                serde_json::json!({
                    "change_request_id": change.id,
                    "impact_id": impact.id,
                    "summary": impact.summary,
                    "empty_adaptation_set": impact.empty_adaptation_set,
                    "affected_completed_task_ids": impact.affected_completed_task_ids,
                    "affected_artifact_paths": impact.affected_artifact_paths,
                    "blocked_task_ids": impact.blocked_task_ids,
                    "method": impact.method,
                }),
                OrderEventRefs {
                    scope: Some("change_request"),
                    change_request_id: Some(&change.id),
                    assignment_revision: Some(proposed_revision),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            created = Some(change);
            Ok(())
        })?;
        let change = created.expect("change request created");
        // Pause affected tasks at safe points outside the metadata transaction.
        let mut blocked_events = Vec::new();
        for blocked in &planned_blocks {
            let Some(task) = self
                .store
                .load_task(&blocked.task_id)
                .map_err(OrderError::from)?
            else {
                continue;
            };
            if task.state == TaskState::Blocked {
                continue;
            }
            let next_revision = task.record_revision;
            match self.store.transition_task(
                &blocked.task_id,
                next_revision,
                TaskState::Blocked,
                now,
                Some(&blocked.reason),
            ) {
                Ok(updated) => blocked_events.push((blocked.task_id.clone(), updated.state.code())),
                Err(_) => continue,
            }
        }
        if !blocked_events.is_empty() {
            self.with_write(|tx| {
                let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::View)?;
                for (task_id, state) in &blocked_events {
                    append_event_refs_tx(
                        tx,
                        &order,
                        actor,
                        "task_blocked_for_intervention",
                        &bounded(
                            &format!(
                                "Task {task_id} paused at a safe point pending change {}",
                                change.id
                            ),
                            200,
                        ),
                        serde_json::json!({
                            "change_request_id": change.id,
                            "task_id": task_id,
                            "to_state": state,
                            "reason": mutation_reason,
                            "safe_point": "blocked_before_obsolete_publication",
                        }),
                        OrderEventRefs {
                            task_id: Some(task_id),
                            scope: Some("task"),
                            change_request_id: Some(&change.id),
                            assignment_revision: Some(base_revision),
                            ..OrderEventRefs::default()
                        },
                        now,
                    )?;
                }
                Ok(())
            })?;
        }
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(change)
    }

    pub(crate) fn intervention_accept_assignment_change(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        expected_revision: Option<u64>,
        now: i64,
    ) -> Result<OrderDetail, OrderError> {
        // Read + recompute impact outside the write transaction, then revalidate at commit.
        let detail = self.get_order(actor, order_id)?;
        if let Some(expected) = expected_revision
            && expected != detail.order.record_revision
        {
            return Err(order_conflict());
        }
        let change_snapshot = detail
            .change_requests
            .iter()
            .find(|change| change.id == change_id)
            .cloned()
            .ok_or_else(|| {
                OrderError::new(
                    "order_change_request_not_found",
                    "The assignment change request was not found.",
                )
            })?;
        if change_snapshot.status != ChangeRequestStatus::Requested {
            return Err(OrderError::new(
                "order_change_request_decided",
                "The assignment change request has already been decided.",
            ));
        }
        if change_snapshot.base_revision != detail.order.current_assignment_revision {
            return Err(OrderError::new(
                "order_change_request_stale",
                "The change request targets an older assignment revision.",
            ));
        }
        let base_revision = detail.order.current_assignment_revision;
        let next_revision = base_revision.saturating_add(1);
        let impact = run_impact_analysis_for_change(
            self,
            actor,
            order_id,
            change_id,
            &change_snapshot.title,
            &change_snapshot.description,
            &change_snapshot.assignment,
            &change_snapshot.reason,
            &change_snapshot.acceptance_criteria,
            base_revision,
            next_revision,
            actor.principal_id(),
            now,
        )?;
        let adaptation_items: Vec<OrderImpactItem> = impact
            .completed_work
            .iter()
            .filter(|item| item.requires_adaptation)
            .cloned()
            .collect();
        let empty_adaptation = adaptation_items.is_empty();
        let mut accepted_change = None;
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
            let adaptation = if empty_adaptation {
                let mut adaptation = OrderAdaptation {
                    schema_version: ORDER_INTERVENTION_SCHEMA_VERSION,
                    id: new_id("oadapt"),
                    order_id: order_id.to_string(),
                    change_request_id: change.id.clone(),
                    assignment_revision: next_revision,
                    status: AdaptationStatus::Empty,
                    justification: Some(
                        "No completed work requires adaptation: deterministic impact analysis found no affected completed items, so the first active implementation block is justified empty and dependent work is not blocked."
                            .into(),
                    ),
                    items: Vec::new(),
                    tests: None,
                    implementation: None,
                    compatibility: None,
                    verification: None,
                    failures: Vec::new(),
                    history: vec![OrderAdaptationTransition {
                        status: AdaptationStatus::Empty,
                        summary: "Empty adaptation set recorded with justification.".into(),
                        recorded_by: actor.principal_id().to_string(),
                        recorded_at: now,
                        next_repair: None,
                    }],
                    created_at: now,
                    updated_at: now,
                };
                adaptation.status = AdaptationStatus::Empty;
                adaptation
            } else {
                let mut adaptation = OrderAdaptation {
                    schema_version: ORDER_INTERVENTION_SCHEMA_VERSION,
                    id: new_id("oadapt"),
                    order_id: order_id.to_string(),
                    change_request_id: change.id.clone(),
                    assignment_revision: next_revision,
                    status: AdaptationStatus::Required,
                    justification: None,
                    items: adaptation_items.clone(),
                    tests: None,
                    implementation: None,
                    compatibility: None,
                    verification: None,
                    failures: Vec::new(),
                    history: vec![OrderAdaptationTransition {
                        status: AdaptationStatus::Required,
                        summary: "Adaptation block opened: update/write tests first, then adapt affected completed work, validate compatibility, run regressions, record revision-specific evidence, and only then resume dependent work.".into(),
                        recorded_by: actor.principal_id().to_string(),
                        recorded_at: now,
                        next_repair: None,
                    }],
                    created_at: now,
                    updated_at: now,
                };
                adaptation.updated_at = now;
                adaptation
            };
            change.status = ChangeRequestStatus::Accepted;
            change.decided_by = Some(actor.principal_id().to_string());
            change.decided_at = Some(now);
            change.assignment_revision = Some(next_revision);
            change.impact = Some(impact.clone());
            change.adaptation = Some(adaptation.clone());
            change.stage = if empty_adaptation {
                ChangeLifecycleStage::Completed
            } else {
                ChangeLifecycleStage::Approved
            };
            change.seal();
            update_change_request_tx(tx, &change)?;
            order.title = change.title.clone();
            order.description = change.description.clone();
            order.current_assignment_revision = next_revision;
            order.updated_at = now;
            order.record_revision = order.record_revision.saturating_add(1);
            order.seal();
            update_order_tx(tx, &order)?;
            append_event_refs_tx(
                tx,
                &order,
                actor,
                "change_approved",
                &bounded(
                    &format!("Assignment change approved: {} (r{next_revision})", change.title),
                    200,
                ),
                serde_json::json!({
                    "change_request_id": change.id,
                    "assignment_revision": next_revision,
                    "approved_by": actor.principal_id(),
                    "stage": change.stage.code(),
                    "adaptation_id": adaptation.id,
                    "empty_adaptation_set": empty_adaptation,
                    "affected_completed_task_ids": impact.affected_completed_task_ids,
                    "affected_artifact_paths": impact.affected_artifact_paths,
                    "blocked_task_ids": impact.blocked_task_ids,
                }),
                OrderEventRefs {
                    scope: Some("change_request"),
                    change_request_id: Some(&change.id),
                    assignment_revision: Some(next_revision),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            append_event_refs_tx(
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
                    "impact_id": impact.id,
                }),
                OrderEventRefs {
                    scope: Some("change_request"),
                    change_request_id: Some(&change.id),
                    assignment_revision: Some(next_revision),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            if empty_adaptation {
                append_event_refs_tx(
                    tx,
                    &order,
                    actor,
                    "adaptation_empty",
                    &format!("Empty adaptation set recorded for change {}", change.id),
                    serde_json::json!({
                        "change_request_id": change.id,
                        "adaptation_id": adaptation.id,
                        "justification": adaptation.justification,
                        "assignment_revision": next_revision,
                    }),
                    OrderEventRefs {
                        scope: Some("adaptation"),
                        change_request_id: Some(&change.id),
                        assignment_revision: Some(next_revision),
                        ..OrderEventRefs::default()
                    },
                    now,
                )?;
            } else {
                append_event_refs_tx(
                    tx,
                    &order,
                    actor,
                    "adaptation_required",
                    &bounded(
                        &format!(
                            "Adaptation gate opened for change {}: {} affected completed item(s)",
                            change.id,
                            adaptation.items.len()
                        ),
                        200,
                    ),
                    serde_json::json!({
                        "change_request_id": change.id,
                        "adaptation_id": adaptation.id,
                        "adaptation_status": adaptation.status.code(),
                        "assignment_revision": next_revision,
                        "affected_items": adaptation.items.iter().map(|item| serde_json::json!({
                            "id": item.id,
                            "area": item.area.code(),
                            "title": item.title,
                            "classification": item.classification.code(),
                            "subject_id": item.subject_id,
                        })).collect::<Vec<_>>(),
                        "first_active_block": [
                            "update_or_write_tests",
                            "adapt_affected_existing_work",
                            "validate_compatibility_and_migrations",
                            "run_relevant_regression_tests",
                            "record_revision_specific_evidence",
                            "resume_dependent_unfinished_work"
                        ],
                        "blocked_task_ids": impact.blocked_task_ids,
                    }),
                    OrderEventRefs {
                        scope: Some("adaptation"),
                        change_request_id: Some(&change.id),
                        assignment_revision: Some(next_revision),
                        ..OrderEventRefs::default()
                    },
                    now,
                )?;
            }
            accepted_change = Some(change);
            Ok(())
        })?;
        let change = accepted_change.expect("accepted change committed");
        if empty_adaptation {
            let _ = self.resume_blocked_tasks_for_change(
                actor,
                order_id,
                &change.id,
                "Empty adaptation set; revision published and no completed work requires adaptation.",
                now,
            )?;
        }
        self.sync_documents_best_effort(actor, order_id, now);
        self.get_order(actor, order_id)
    }

    pub(crate) fn intervention_reject_assignment_change(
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
            change.stage = ChangeLifecycleStage::Rejected;
            change.decided_by = Some(actor.principal_id().to_string());
            change.decided_at = Some(now);
            change.decision_note = note.clone();
            change.seal();
            update_change_request_tx(tx, &change)?;
            append_event_refs_tx(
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
                    "stage": change.stage.code(),
                    "blocked_task_ids": change.blocked_tasks.iter().map(|task| task.task_id.clone()).collect::<Vec<_>>(),
                }),
                OrderEventRefs {
                    scope: Some("change_request"),
                    change_request_id: Some(&change.id),
                    assignment_revision: Some(change.base_revision),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            decided = Some(change);
            Ok(())
        })?;
        let change = decided.expect("rejected change committed");
        let _ = self.resume_blocked_tasks_for_change(
            actor,
            order_id,
            &change.id,
            "Proposal rejected; restoring dependent work paused for the proposal.",
            now,
        )?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(change)
    }

    pub fn withdraw_assignment_change(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        note: Option<String>,
        now: i64,
    ) -> Result<OrderChangeRequest, OrderError> {
        if let Some(note) = &note {
            validate_text("withdrawal note", note, MAX_ORDER_SHORT_TEXT_BYTES)?;
        }
        let mut withdrawn = None;
        self.with_write(|tx| {
            let (order, participant) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::View)?;
            let Some(mut change) = load_change_request_tx(tx, order_id, change_id)? else {
                return Err(OrderError::new(
                    "order_change_request_not_found",
                    "The assignment change request was not found.",
                ));
            };
            let is_author = change.requested_by == actor.principal_id();
            let can_manage = actor.is_owner()
                || participant
                    .as_ref()
                    .is_some_and(|p| p.has(OrderCapability::AssignmentChange));
            if !is_author && !can_manage {
                return Err(OrderError::new(
                    "order_capability_denied",
                    "Only the requester or a participant with assignment-change authority can withdraw this proposal.",
                ));
            }
            if change.status != ChangeRequestStatus::Requested {
                return Err(OrderError::new(
                    "order_change_request_decided",
                    "Only an undecided assignment change request can be withdrawn.",
                ));
            }
            change.status = ChangeRequestStatus::Withdrawn;
            change.stage = ChangeLifecycleStage::Withdrawn;
            change.decided_by = Some(actor.principal_id().to_string());
            change.decided_at = Some(now);
            change.decision_note = note.clone();
            change.withdrawn_by = Some(actor.principal_id().to_string());
            change.withdrawn_at = Some(now);
            change.withdrawal_note = note.clone();
            change.seal();
            update_change_request_tx(tx, &change)?;
            append_event_refs_tx(
                tx,
                &order,
                actor,
                "change_withdrawn",
                &bounded(
                    &format!("Assignment change withdrawn: {}", change.title),
                    200,
                ),
                serde_json::json!({
                    "change_request_id": change.id,
                    "note": note,
                    "stage": change.stage.code(),
                }),
                OrderEventRefs {
                    scope: Some("change_request"),
                    change_request_id: Some(&change.id),
                    assignment_revision: Some(change.base_revision),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            withdrawn = Some(change);
            Ok(())
        })?;
        let change = withdrawn.expect("withdrawn change committed");
        let _ = self.resume_blocked_tasks_for_change(
            actor,
            order_id,
            &change.id,
            "Proposal withdrawn; restoring dependent work paused for the proposal.",
            now,
        )?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(change)
    }

    pub fn assess_assignment_change(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        now: i64,
    ) -> Result<OrderChangeRequest, OrderError> {
        let detail = self.get_order(actor, order_id)?;
        self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::RequestChange)?;
            Ok(())
        })?;
        let change_snapshot = detail
            .change_requests
            .iter()
            .find(|change| change.id == change_id)
            .cloned()
            .ok_or_else(|| {
                OrderError::new(
                    "order_change_request_not_found",
                    "The assignment change request was not found.",
                )
            })?;
        if change_snapshot.status != ChangeRequestStatus::Requested {
            return Err(OrderError::new(
                "order_change_request_decided",
                "Impact can only be reassessed before the change request is decided.",
            ));
        }
        if change_snapshot.base_revision != detail.order.current_assignment_revision {
            return Err(OrderError::new(
                "order_change_request_stale",
                "The change request targets an older assignment revision.",
            ));
        }
        let proposed = change_snapshot.base_revision.saturating_add(1);
        let impact = run_impact_analysis_for_change(
            self,
            actor,
            order_id,
            change_id,
            &change_snapshot.title,
            &change_snapshot.description,
            &change_snapshot.assignment,
            &change_snapshot.reason,
            &change_snapshot.acceptance_criteria,
            change_snapshot.base_revision,
            proposed,
            actor.principal_id(),
            now,
        )?;
        let mut updated = None;
        self.with_write(|tx| {
            let (order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::RequestChange)?;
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
            change.impact = Some(impact.clone());
            change.stage = ChangeLifecycleStage::ImpactReady;
            change.seal();
            update_change_request_tx(tx, &change)?;
            append_event_refs_tx(
                tx,
                &order,
                actor,
                "change_impact_ready",
                &bounded(&format!("Impact analysis ready: {}", impact.summary), 200),
                serde_json::json!({
                    "change_request_id": change.id,
                    "impact_id": impact.id,
                    "summary": impact.summary,
                    "reassessed": true,
                    "empty_adaptation_set": impact.empty_adaptation_set,
                    "blocked_task_ids": impact.blocked_task_ids,
                    "method": impact.method,
                }),
                OrderEventRefs {
                    scope: Some("change_request"),
                    change_request_id: Some(&change.id),
                    assignment_revision: Some(proposed),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            updated = Some(change);
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(updated.expect("impact reassessment committed"))
    }

    // ------------------------------------------------------------------ adaptation gate

    fn load_accepted_change_for_adaptation_tx(
        tx: &Transaction<'_>,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        capability: OrderCapability,
    ) -> Result<(OrderRecord, OrderChangeRequest), OrderError> {
        let (order, _) = service_authorize_change_tx(tx, actor, order_id, capability)?;
        let change = load_change_request_tx(tx, order_id, change_id)?.ok_or_else(|| {
            OrderError::new(
                "order_change_request_not_found",
                "The assignment change request was not found.",
            )
        })?;
        if change.status != ChangeRequestStatus::Accepted {
            return Err(OrderError::new(
                "order_change_not_accepted",
                "Adaptation requires an accepted assignment change.",
            ));
        }
        Ok((order, change))
    }

    #[allow(clippy::too_many_arguments)]
    fn record_adaptation_transition(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        expected_statuses: &[AdaptationStatus],
        new_status: AdaptationStatus,
        summary: &str,
        event_kind: &str,
        detail: serde_json::Value,
        now: i64,
        mutate: impl FnOnce(&mut OrderAdaptation) -> Result<(), OrderError>,
    ) -> Result<OrderChangeRequest, OrderError> {
        let mut updated = None;
        self.with_write(|tx| {
            let (order, mut change) = Self::load_accepted_change_for_adaptation_tx(
                tx,
                actor,
                order_id,
                change_id,
                OrderCapability::ManageTasks,
            )?;
            let adaptation = change.adaptation.as_mut().ok_or_else(|| {
                OrderError::new(
                    "order_adaptation_missing",
                    "This accepted change has no adaptation record.",
                )
            })?;
            if !expected_statuses.contains(&adaptation.status) {
                return Err(OrderError::new(
                    "order_adaptation_invalid_transition",
                    format!(
                        "Adaptation is in `{}`; expected one of {}.",
                        adaptation.status.code(),
                        expected_statuses
                            .iter()
                            .map(|status| status.code())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ));
            }
            mutate(adaptation)?;
            adaptation.status = new_status;
            adaptation.updated_at = now;
            adaptation.history.push(OrderAdaptationTransition {
                status: new_status,
                summary: summary.to_string(),
                recorded_by: actor.principal_id().to_string(),
                recorded_at: now,
                next_repair: None,
            });
            change.stage = if new_status == AdaptationStatus::Completed {
                ChangeLifecycleStage::Completed
            } else if matches!(
                new_status,
                AdaptationStatus::TestsUpdated | AdaptationStatus::Failed
            ) {
                ChangeLifecycleStage::Adapting
            } else {
                ChangeLifecycleStage::Verifying
            };
            change.seal();
            update_change_request_tx(tx, &change)?;
            append_event_refs_tx(
                tx,
                &order,
                actor,
                event_kind,
                &bounded(summary, 200),
                detail,
                OrderEventRefs {
                    scope: Some("adaptation"),
                    change_request_id: Some(&change.id),
                    assignment_revision: Some(
                        change
                            .adaptation
                            .as_ref()
                            .map(|item| item.assignment_revision)
                            .unwrap_or(change.base_revision + 1),
                    ),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            updated = Some(change);
            Ok(())
        })?;
        Ok(updated.expect("adaptation transition committed"))
    }

    fn validate_adaptation_refs(label: &str, refs: &[String]) -> Result<(), OrderError> {
        if refs.len() > MAX_ADAPTATION_REFS {
            return Err(invalid(format!(
                "At most {MAX_ADAPTATION_REFS} {label} references are allowed."
            )));
        }
        for value in refs {
            validate_text(label, value, 512)?;
        }
        Ok(())
    }

    pub fn record_adaptation_tests(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        request: RecordAdaptationTestsRequest,
        now: i64,
    ) -> Result<OrderChangeRequest, OrderError> {
        validate_required(
            "adaptation test summary",
            &request.summary,
            MAX_ORDER_SHORT_TEXT_BYTES,
        )?;
        Self::validate_adaptation_refs("test", &request.test_refs)?;
        if request.test_refs.is_empty() {
            return Err(invalid(
                "Adaptation tests must reference at least one test/criterion updated or written before adapting implementation.",
            ));
        }
        let updated = self.record_adaptation_transition(
            actor,
            order_id,
            change_id,
            &[AdaptationStatus::Required, AdaptationStatus::Failed],
            AdaptationStatus::TestsUpdated,
            &format!("Adaptation tests updated: {}", request.summary.trim()),
            "adaptation_tests_updated",
            serde_json::json!({
                "summary": request.summary,
                "test_refs": request.test_refs,
                "sequence_step": "tests_written_or_updated_first",
            }),
            now,
            |adaptation| {
                adaptation.tests = Some(OrderAdaptationTests {
                    summary: request.summary.trim().to_string(),
                    test_refs: request.test_refs.clone(),
                    recorded_by: actor.principal_id().to_string(),
                    recorded_at: now,
                });
                adaptation.implementation = None;
                adaptation.compatibility = None;
                adaptation.verification = None;
                Ok(())
            },
        )?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(updated)
    }

    pub fn record_adaptation_implementation(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        request: RecordAdaptationImplementationRequest,
        now: i64,
    ) -> Result<OrderChangeRequest, OrderError> {
        validate_required(
            "adaptation implementation summary",
            &request.summary,
            MAX_ORDER_SHORT_TEXT_BYTES,
        )?;
        Self::validate_adaptation_refs("artifact", &request.artifact_paths)?;
        let updated = self.record_adaptation_transition(
            actor,
            order_id,
            change_id,
            &[AdaptationStatus::TestsUpdated],
            AdaptationStatus::Adapted,
            &format!(
                "Affected completed work adapted: {}",
                request.summary.trim()
            ),
            "adaptation_implemented",
            serde_json::json!({
                "summary": request.summary,
                "artifact_paths": request.artifact_paths,
            }),
            now,
            |adaptation| {
                adaptation.implementation = Some(OrderAdaptationImplementation {
                    summary: request.summary.trim().to_string(),
                    artifact_paths: request.artifact_paths.clone(),
                    recorded_by: actor.principal_id().to_string(),
                    recorded_at: now,
                });
                Ok(())
            },
        )?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(updated)
    }

    pub fn record_adaptation_compatibility(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        request: RecordAdaptationCompatibilityRequest,
        now: i64,
    ) -> Result<OrderChangeRequest, OrderError> {
        validate_required(
            "compatibility summary",
            &request.summary,
            MAX_ORDER_SHORT_TEXT_BYTES,
        )?;
        Self::validate_adaptation_refs("compatibility", &request.verification_refs)?;
        let updated = self.record_adaptation_transition(
            actor,
            order_id,
            change_id,
            &[AdaptationStatus::Adapted],
            AdaptationStatus::CompatibilityValidated,
            &format!(
                "Compatibility/migrations validated: {}",
                request.summary.trim()
            ),
            "adaptation_compatibility_validated",
            serde_json::json!({
                "summary": request.summary,
                "verification_refs": request.verification_refs,
            }),
            now,
            |adaptation| {
                adaptation.compatibility = Some(OrderAdaptationCompatibility {
                    summary: request.summary.trim().to_string(),
                    verification_refs: request.verification_refs.clone(),
                    recorded_by: actor.principal_id().to_string(),
                    recorded_at: now,
                });
                Ok(())
            },
        )?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(updated)
    }

    pub fn record_adaptation_verification(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        request: RecordAdaptationVerificationRequest,
        now: i64,
    ) -> Result<OrderChangeRequest, OrderError> {
        validate_required(
            "adaptation verification summary",
            &request.summary,
            MAX_ORDER_SHORT_TEXT_BYTES,
        )?;
        Self::validate_adaptation_refs("verification", &request.verification_refs)?;
        Self::validate_adaptation_refs("test", &request.tests_passed)?;
        if request.verification_refs.is_empty() && request.tests_passed.is_empty() {
            return Err(invalid(
                "Revision-specific adaptation verification requires at least one verification reference or passed regression test.",
            ));
        }
        let kind = if request.kind.trim().is_empty() {
            "participant_reported".to_string()
        } else {
            request.kind.trim().to_string()
        };
        validate_text("verification kind", &kind, 64)?;
        let detail = serde_json::json!({
            "summary": request.summary,
            "kind": kind,
            "tests_passed": request.tests_passed,
            "verification_refs": request.verification_refs,
            "sequence_step": "revision_specific_regression_verification",
        });
        let updated = self.record_adaptation_transition(
            actor,
            order_id,
            change_id,
            &[AdaptationStatus::CompatibilityValidated],
            AdaptationStatus::Completed,
            &format!("Adaptation verified: {}", request.summary.trim()),
            "adaptation_verified",
            detail,
            now,
            |adaptation| {
                let revision = adaptation.assignment_revision;
                adaptation.verification = Some(OrderRevisionEvidence {
                    schema_version: ORDER_INTERVENTION_SCHEMA_VERSION,
                    id: new_id("orev"),
                    order_id: order_id.to_string(),
                    change_request_id: change_id.to_string(),
                    assignment_revision: revision,
                    kind: kind.clone(),
                    summary: request.summary.trim().to_string(),
                    tests_passed: request.tests_passed.clone(),
                    verification_refs: request.verification_refs.clone(),
                    recorded_by: actor.principal_id().to_string(),
                    recorded_at: now,
                    content_trust: ORDER_CONTENT_TRUST.to_string(),
                });
                Ok(())
            },
        )?;
        // Ensure the adaptation belongs to the current accepted revision before resuming work.
        let detail_now = self.get_order(actor, order_id)?;
        let current_revision = detail_now.order.current_assignment_revision;
        let adaptation_revision = updated
            .adaptation
            .as_ref()
            .map(|adaptation| adaptation.assignment_revision)
            .unwrap_or(0);
        if adaptation_revision == current_revision {
            let _ = self.resume_blocked_tasks_for_change(
                actor,
                order_id,
                &updated.id,
                "Adaptation verified for the current revision; dependent work resumes at a safe point.",
                now,
            )?;
        }
        self.sync_documents_best_effort(actor, order_id, now);
        self.get_order(actor, order_id).map(|detail| {
            detail
                .change_requests
                .iter()
                .find(|change| change.id == change_id)
                .cloned()
                .unwrap_or(updated)
        })
    }

    pub fn record_adaptation_failure(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        request: RecordAdaptationFailureRequest,
        now: i64,
    ) -> Result<OrderChangeRequest, OrderError> {
        validate_required(
            "adaptation failure summary",
            &request.summary,
            MAX_ORDER_SHORT_TEXT_BYTES,
        )?;
        validate_required(
            "next repair action",
            &request.next_repair,
            MAX_ORDER_SHORT_TEXT_BYTES,
        )?;
        Self::validate_adaptation_refs("evidence", &request.evidence_refs)?;
        let detail = serde_json::json!({
            "summary": request.summary,
            "next_repair": request.next_repair,
            "evidence_refs": request.evidence_refs,
            "dependent_path_remains_blocked": true,
        });
        let updated = self.record_adaptation_transition(
            actor,
            order_id,
            change_id,
            &[
                AdaptationStatus::Required,
                AdaptationStatus::TestsUpdated,
                AdaptationStatus::Adapted,
                AdaptationStatus::CompatibilityValidated,
            ],
            AdaptationStatus::Failed,
            &format!("Adaptation regression failed: {}", request.summary.trim()),
            "adaptation_failed",
            detail,
            now,
            |adaptation| {
                adaptation.failures.push(OrderAdaptationFailure {
                    summary: request.summary.trim().to_string(),
                    next_repair: request.next_repair.trim().to_string(),
                    evidence_refs: request.evidence_refs.clone(),
                    recorded_by: actor.principal_id().to_string(),
                    recorded_at: now,
                });
                if let Some(last) = adaptation.history.last_mut() {
                    last.next_repair = Some(request.next_repair.trim().to_string());
                }
                Ok(())
            },
        )?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(updated)
    }

    fn resume_blocked_tasks_for_change(
        &self,
        actor: &OrderActor,
        order_id: &str,
        change_id: &str,
        note: &str,
        now: i64,
    ) -> Result<Vec<String>, OrderError> {
        let change = {
            let detail = self.get_order(actor, order_id)?;
            detail
                .change_requests
                .iter()
                .find(|change| change.id == change_id)
                .cloned()
                .ok_or_else(|| {
                    OrderError::new(
                        "order_change_request_not_found",
                        "The assignment change request was not found.",
                    )
                })?
        };
        let mut resumed = Vec::new();
        for blocked in change
            .blocked_tasks
            .iter()
            .filter(|blocked| blocked.resumed_at.is_none())
        {
            let Some(task) = self
                .store
                .load_task(&blocked.task_id)
                .map_err(OrderError::from)?
            else {
                resumed.push(blocked.task_id.clone());
                continue;
            };
            if task.state == TaskState::Blocked && blocked.previous_state != "blocked" {
                let rev = task.record_revision;
                if self
                    .store
                    .transition_task(&blocked.task_id, rev, TaskState::Ready, now, Some(note))
                    .is_ok()
                {
                    resumed.push(blocked.task_id.clone());
                }
            } else {
                // Already terminal, already blocked before the intervention, or cancelled:
                // release the gate without inventing a new execution state.
                resumed.push(blocked.task_id.clone());
            }
        }
        self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::View)?;
            let Some(mut change) = load_change_request_tx(tx, order_id, change_id)? else {
                return Ok(());
            };
            let mut changed = false;
            for blocked in &mut change.blocked_tasks {
                if blocked.resumed_at.is_none() && resumed.contains(&blocked.task_id) {
                    blocked.resumed_at = Some(now);
                    blocked.resumed_by = Some(actor.principal_id().to_string());
                    blocked.resume_note = Some(note.to_string());
                    changed = true;
                }
            }
            if changed {
                change.seal();
                update_change_request_tx(tx, &change)?;
                for task_id in &resumed {
                    append_event_refs_tx(
                        tx,
                        &order,
                        actor,
                        "task_resumed_after_intervention",
                        &bounded(&format!("Task {task_id} resumed safely: {note}"), 200),
                        serde_json::json!({
                            "change_request_id": change.id,
                            "task_id": task_id,
                            "resume_state": "ready",
                            "note": note,
                        }),
                        OrderEventRefs {
                            task_id: Some(task_id),
                            scope: Some("task"),
                            change_request_id: Some(&change.id),
                            assignment_revision: Some(order.current_assignment_revision),
                            ..OrderEventRefs::default()
                        },
                        now,
                    )?;
                }
            }
            Ok(())
        })?;
        Ok(resumed)
    }
}

fn service_authorize_change_tx(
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
