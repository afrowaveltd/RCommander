//! Iterative consultation series and collective knowledge refinement (Milestone 2E.8).
//!
//! A consultation series is a durable sequence of related independent consultation rounds built on
//! the existing 2E.7 round domain. It reuses the existing external sessions, permissions, 2E.6
//! consultation conversations, sealed round records and the same profile `session.sqlite3` with
//! additive schema v10 tables. It introduces no second scheduler, task store, permission database
//! or consultation engine.
//!
//! After a round is disclosed, participants and the owner can register findings with stable
//! provenance, relate findings non-destructively, review findings explicitly (presented, reviewed,
//! inconclusive, declined and delivery failure are distinct), record position evolution, and
//! build immutable shared knowledge snapshots. The next round is created explicitly from a
//! snapshot; every continuing participant is presented the same snapshot and every new finding is
//! explicitly requested for review. Current-round responses stay sealed in independent mode.
//!
//! All content is untrusted `data_only` data; no model inference is performed and no automatic
//! memory, task, ranking, reputation or consensus is created.

use super::*;
use rc_core::agent_tools::AgentToolPermission;
use rc_core::audit::Verdict;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

pub const CONSULTATION_SERIES_SCHEMA_VERSION: u32 = 1;
pub const MAX_SERIES_QUESTION_CHARS: usize = 1_500;
pub const MAX_SERIES_FOCUS_CHARS: usize = 300;
pub const MAX_SERIES_ROUNDS: u32 = 12;
pub const DEFAULT_SERIES_ROUNDS: u32 = 5;
pub const MAX_SERIES_FINDINGS: u32 = 256;
pub const DEFAULT_SERIES_FINDINGS: u32 = 64;
pub const MAX_SERIES_FINDINGS_PER_PARTICIPANT: u32 = 64;
pub const DEFAULT_SERIES_FINDINGS_PER_PARTICIPANT: u32 = 16;
pub const MAX_SERIES_FINDING_REVISIONS: u32 = 8;
pub const MAX_SERIES_FINDING_CHARS: usize = 2_000;
pub const MAX_SERIES_EXPLANATION_CHARS: usize = 2_000;
pub const MAX_SERIES_STRUCTURED_ITEMS: usize = 8;
pub const MAX_SERIES_STRUCTURED_ITEM_CHARS: usize = 500;
pub const MAX_SERIES_REFS: usize = 12;
pub const MAX_SERIES_SNAPSHOT_BYTES: usize = 128 * 1024;
pub const DEFAULT_SNAPSHOT_PAGE: usize = 20;
pub const MAX_SNAPSHOT_PAGE: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeriesState {
    Active,
    Completed,
    Cancelled,
}

impl SeriesState {
    pub const ALL: [SeriesState; 3] = [Self::Active, Self::Completed, Self::Cancelled];
    pub fn code(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|state| state.code() == code.trim())
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Active => "workplace.series.state.active",
            Self::Completed => "workplace.series.state.completed",
            Self::Cancelled => "workplace.series.state.cancelled",
        }
    }
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeriesParticipantState {
    Active,
    Withdrawn,
}

impl SeriesParticipantState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Withdrawn => "withdrawn",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        match code.trim() {
            "active" => Some(Self::Active),
            "withdrawn" => Some(Self::Withdrawn),
            _ => None,
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Active => "workplace.series.participant_state.active",
            Self::Withdrawn => "workplace.series.participant_state.withdrawn",
        }
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum FindingCategory {
    #[default]
    Observation,
    Hypothesis,
    Contradiction,
    MissingEvidence,
    ProceduralConcern,
    NewEvidence,
    AlternativeExplanation,
    OpenQuestion,
    Correction,
}

impl FindingCategory {
    pub const ALL: [FindingCategory; 9] = [
        Self::Observation,
        Self::Hypothesis,
        Self::Contradiction,
        Self::MissingEvidence,
        Self::ProceduralConcern,
        Self::NewEvidence,
        Self::AlternativeExplanation,
        Self::OpenQuestion,
        Self::Correction,
    ];
    pub fn code(self) -> &'static str {
        match self {
            Self::Observation => "observation",
            Self::Hypothesis => "hypothesis",
            Self::Contradiction => "contradiction",
            Self::MissingEvidence => "missing_evidence",
            Self::ProceduralConcern => "procedural_concern",
            Self::NewEvidence => "new_evidence",
            Self::AlternativeExplanation => "alternative_explanation",
            Self::OpenQuestion => "open_question",
            Self::Correction => "correction",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        let normalized = code.trim().replace('-', "_").to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|value| value.code() == normalized)
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Observation => "workplace.series.finding_category.observation",
            Self::Hypothesis => "workplace.series.finding_category.hypothesis",
            Self::Contradiction => "workplace.series.finding_category.contradiction",
            Self::MissingEvidence => "workplace.series.finding_category.missing_evidence",
            Self::ProceduralConcern => "workplace.series.finding_category.procedural_concern",
            Self::NewEvidence => "workplace.series.finding_category.new_evidence",
            Self::AlternativeExplanation => {
                "workplace.series.finding_category.alternative_explanation"
            }
            Self::OpenQuestion => "workplace.series.finding_category.open_question",
            Self::Correction => "workplace.series.finding_category.correction",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingStatus {
    Proposed,
    UnderReview,
    Withdrawn,
}

impl FindingStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::UnderReview => "under_review",
            Self::Withdrawn => "withdrawn",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        match code.trim() {
            "proposed" => Some(Self::Proposed),
            "under_review" => Some(Self::UnderReview),
            "withdrawn" => Some(Self::Withdrawn),
            _ => None,
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Proposed => "workplace.series.finding_status.proposed",
            Self::UnderReview => "workplace.series.finding_status.under_review",
            Self::Withdrawn => "workplace.series.finding_status.withdrawn",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingRelationKind {
    Supports,
    Contradicts,
    Extends,
    Corrects,
    Duplicates,
    DependsOn,
    RequiresVerification,
}

impl FindingRelationKind {
    pub const ALL: [FindingRelationKind; 7] = [
        Self::Supports,
        Self::Contradicts,
        Self::Extends,
        Self::Corrects,
        Self::Duplicates,
        Self::DependsOn,
        Self::RequiresVerification,
    ];
    pub fn code(self) -> &'static str {
        match self {
            Self::Supports => "supports",
            Self::Contradicts => "contradicts",
            Self::Extends => "extends",
            Self::Corrects => "corrects",
            Self::Duplicates => "duplicates",
            Self::DependsOn => "depends_on",
            Self::RequiresVerification => "requires_verification",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        let normalized = code.trim().replace('-', "_").to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|value| value.code() == normalized)
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Supports => "workplace.series.relation.supports",
            Self::Contradicts => "workplace.series.relation.contradicts",
            Self::Extends => "workplace.series.relation.extends",
            Self::Corrects => "workplace.series.relation.corrects",
            Self::Duplicates => "workplace.series.relation.duplicates",
            Self::DependsOn => "workplace.series.relation.depends_on",
            Self::RequiresVerification => "workplace.series.relation.requires_verification",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewOutcome {
    Supports,
    Disputes,
    PartiallySupports,
    RequiresAdditionalEvidence,
    UnableToVerify,
    Uncertain,
    Irrelevant,
    AlreadyAddressed,
    Withdrawn,
    DeclinedToReview,
    NotYetReviewed,
}

impl ReviewOutcome {
    pub const ALL: [ReviewOutcome; 11] = [
        Self::Supports,
        Self::Disputes,
        Self::PartiallySupports,
        Self::RequiresAdditionalEvidence,
        Self::UnableToVerify,
        Self::Uncertain,
        Self::Irrelevant,
        Self::AlreadyAddressed,
        Self::Withdrawn,
        Self::DeclinedToReview,
        Self::NotYetReviewed,
    ];
    pub const SUBMITTABLE: [ReviewOutcome; 10] = [
        Self::Supports,
        Self::Disputes,
        Self::PartiallySupports,
        Self::RequiresAdditionalEvidence,
        Self::UnableToVerify,
        Self::Uncertain,
        Self::Irrelevant,
        Self::AlreadyAddressed,
        Self::Withdrawn,
        Self::DeclinedToReview,
    ];
    pub fn code(self) -> &'static str {
        match self {
            Self::Supports => "supports",
            Self::Disputes => "disputes",
            Self::PartiallySupports => "partially_supports",
            Self::RequiresAdditionalEvidence => "requires_additional_evidence",
            Self::UnableToVerify => "unable_to_verify",
            Self::Uncertain => "uncertain",
            Self::Irrelevant => "irrelevant",
            Self::AlreadyAddressed => "already_addressed",
            Self::Withdrawn => "withdrawn",
            Self::DeclinedToReview => "declined_to_review",
            Self::NotYetReviewed => "not_yet_reviewed",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        let normalized = code.trim().replace('-', "_").to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|value| value.code() == normalized)
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Supports => "workplace.series.review_outcome.supports",
            Self::Disputes => "workplace.series.review_outcome.disputes",
            Self::PartiallySupports => "workplace.series.review_outcome.partially_supports",
            Self::RequiresAdditionalEvidence => {
                "workplace.series.review_outcome.requires_additional_evidence"
            }
            Self::UnableToVerify => "workplace.series.review_outcome.unable_to_verify",
            Self::Uncertain => "workplace.series.review_outcome.uncertain",
            Self::Irrelevant => "workplace.series.review_outcome.irrelevant",
            Self::AlreadyAddressed => "workplace.series.review_outcome.already_addressed",
            Self::Withdrawn => "workplace.series.review_outcome.withdrawn",
            Self::DeclinedToReview => "workplace.series.review_outcome.declined_to_review",
            Self::NotYetReviewed => "workplace.series.review_outcome.not_yet_reviewed",
        }
    }
    pub fn is_inconclusive(self) -> bool {
        matches!(
            self,
            Self::UnableToVerify | Self::Uncertain | Self::RequiresAdditionalEvidence
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionEvolution {
    Maintained,
    Strengthened,
    Weakened,
    Revised,
    Withdrawn,
    UncertainNowSupported,
    SupportedNowUncertain,
    NewAlternativeHypothesis,
}

impl PositionEvolution {
    pub const ALL: [PositionEvolution; 8] = [
        Self::Maintained,
        Self::Strengthened,
        Self::Weakened,
        Self::Revised,
        Self::Withdrawn,
        Self::UncertainNowSupported,
        Self::SupportedNowUncertain,
        Self::NewAlternativeHypothesis,
    ];
    pub fn code(self) -> &'static str {
        match self {
            Self::Maintained => "maintained",
            Self::Strengthened => "strengthened",
            Self::Weakened => "weakened",
            Self::Revised => "revised",
            Self::Withdrawn => "withdrawn",
            Self::UncertainNowSupported => "uncertain_now_supported",
            Self::SupportedNowUncertain => "supported_now_uncertain",
            Self::NewAlternativeHypothesis => "new_alternative_hypothesis",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        let normalized = code.trim().replace('-', "_").to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|value| value.code() == normalized)
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Maintained => "workplace.series.evolution.maintained",
            Self::Strengthened => "workplace.series.evolution.strengthened",
            Self::Weakened => "workplace.series.evolution.weakened",
            Self::Revised => "workplace.series.evolution.revised",
            Self::Withdrawn => "workplace.series.evolution.withdrawn",
            Self::UncertainNowSupported => "workplace.series.evolution.uncertain_now_supported",
            Self::SupportedNowUncertain => "workplace.series.evolution.supported_now_uncertain",
            Self::NewAlternativeHypothesis => {
                "workplace.series.evolution.new_alternative_hypothesis"
            }
        }
    }
    pub fn means_changed(self) -> bool {
        !matches!(self, Self::Maintained)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentationStatus {
    Presented,
    DeliveryFailed,
}

impl PresentationStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Presented => "presented",
            Self::DeliveryFailed => "delivery_failed",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        match code.trim() {
            "presented" => Some(Self::Presented),
            "delivery_failed" => Some(Self::DeliveryFailed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeriesEventKind {
    Created,
    RoundStarted,
    RoundDisclosed,
    FindingRegistered,
    FindingRevised,
    RelationAdded,
    FindingReviewed,
    PositionRecorded,
    StructuredResultSubmitted,
    ParticipantWithdrawn,
    SeriesCompleted,
    SeriesCancelled,
}

impl SeriesEventKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::RoundStarted => "round_started",
            Self::RoundDisclosed => "round_disclosed",
            Self::FindingRegistered => "finding_registered",
            Self::FindingRevised => "finding_revised",
            Self::RelationAdded => "relation_added",
            Self::FindingReviewed => "finding_reviewed",
            Self::PositionRecorded => "position_recorded",
            Self::StructuredResultSubmitted => "structured_result_submitted",
            Self::ParticipantWithdrawn => "participant_withdrawn",
            Self::SeriesCompleted => "series_completed",
            Self::SeriesCancelled => "series_cancelled",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        match code.trim().replace('-', "_").to_ascii_lowercase().as_str() {
            "created" => Some(Self::Created),
            "round_started" => Some(Self::RoundStarted),
            "round_disclosed" => Some(Self::RoundDisclosed),
            "finding_registered" => Some(Self::FindingRegistered),
            "finding_revised" => Some(Self::FindingRevised),
            "relation_added" => Some(Self::RelationAdded),
            "finding_reviewed" => Some(Self::FindingReviewed),
            "position_recorded" => Some(Self::PositionRecorded),
            "structured_result_submitted" => Some(Self::StructuredResultSubmitted),
            "participant_withdrawn" => Some(Self::ParticipantWithdrawn),
            "series_completed" => Some(Self::SeriesCompleted),
            "series_cancelled" => Some(Self::SeriesCancelled),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeriesLimits {
    pub max_rounds: u32,
    pub max_findings: u32,
    pub max_findings_per_participant: u32,
}

impl Default for SeriesLimits {
    fn default() -> Self {
        Self {
            max_rounds: DEFAULT_SERIES_ROUNDS,
            max_findings: DEFAULT_SERIES_FINDINGS,
            max_findings_per_participant: DEFAULT_SERIES_FINDINGS_PER_PARTICIPANT,
        }
    }
}

impl SeriesLimits {
    fn validate(&self) -> Result<(), ConversationError> {
        if !(1..=MAX_SERIES_ROUNDS).contains(&self.max_rounds) {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("limits.max_rounds must be 1..={MAX_SERIES_ROUNDS}."),
            ));
        }
        if !(1..=MAX_SERIES_FINDINGS).contains(&self.max_findings) {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("limits.max_findings must be 1..={MAX_SERIES_FINDINGS}."),
            ));
        }
        if !(1..=MAX_SERIES_FINDINGS_PER_PARTICIPANT).contains(&self.max_findings_per_participant) {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!(
                    "limits.max_findings_per_participant must be 1..={MAX_SERIES_FINDINGS_PER_PARTICIPANT}."
                ),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSeriesRequest {
    pub initiator_agent_id: String,
    pub title: String,
    pub question: String,
    #[serde(default)]
    pub participant_session_ids: Vec<String>,
    #[serde(default)]
    pub owner_participates: bool,
    #[serde(default)]
    pub mode: RoundMode,
    #[serde(default)]
    pub context_refs: Vec<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_in_seconds: Option<i64>,
    #[serde(default)]
    pub round_limits: RoundLimits,
    #[serde(default)]
    pub limits: SeriesLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartNextRoundRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_in_seconds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub participant_session_ids: Option<Vec<String>>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterFindingRequest {
    pub origin_round_id: String,
    pub category: FindingCategory,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub related_finding_ids: Vec<String>,
    #[serde(default)]
    pub related_contradictions: Vec<String>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviseFindingRequest {
    pub finding_id: String,
    pub category: FindingCategory,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelateFindingRequest {
    pub from_finding_id: String,
    pub to_finding_id: String,
    pub relation: FindingRelationKind,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewFindingRequest {
    pub finding_id: String,
    pub round_id: String,
    pub outcome: ReviewOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordPositionRequest {
    pub round_id: String,
    pub evolution: PositionEvolution,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    #[serde(default)]
    pub influencing_finding_ids: Vec<String>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructuredResultRequest {
    pub round_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supporting_explanation: Option<String>,
    #[serde(default)]
    pub findings: Vec<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub contradictions: Vec<String>,
    #[serde(default)]
    pub missing_information: Vec<String>,
    #[serde(default)]
    pub alternative_hypotheses: Vec<String>,
    #[serde(default)]
    pub questions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertainty: Option<String>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsultationSeriesRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub state: SeriesState,
    pub initiator_agent_id: String,
    pub initiator_kind: RoundActorKind,
    pub title: String,
    pub question: String,
    pub context_refs: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub owner_participates: bool,
    pub mode: RoundMode,
    pub round_limits: RoundLimits,
    pub limits: SeriesLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub idempotency_key: String,
    pub request_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_round_id: Option<String>,
    pub current_round_number: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_snapshot_id: Option<String>,
    pub latest_snapshot_version: u32,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<String>,
    pub record_revision: u64,
    pub record_digest: String,
}

impl ConsultationSeriesRecord {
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
pub struct SeriesParticipantRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub series_id: String,
    pub participant_agent_id: String,
    pub kind: RoundActorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_session_id: Option<String>,
    pub state: SeriesParticipantState,
    pub joined_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn_at: Option<i64>,
    pub record_digest: String,
}

impl SeriesParticipantRecord {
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
pub struct SeriesRoundLinkRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub series_id: String,
    pub round_id: String,
    pub round_number: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_round_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    pub idempotency_key: String,
    pub request_digest: String,
    pub created_at: i64,
    pub record_digest: String,
}

impl SeriesRoundLinkRecord {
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
pub struct FindingRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub series_id: String,
    pub origin_round_id: String,
    pub origin_participant_id: String,
    pub origin_kind: RoundActorKind,
    pub category: FindingCategory,
    pub status: FindingStatus,
    pub description: String,
    pub evidence_refs: Vec<String>,
    pub related_finding_ids: Vec<String>,
    pub related_contradictions: Vec<String>,
    pub revision: u32,
    pub idempotency_key: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl FindingRecord {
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
pub struct FindingRevisionRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub series_id: String,
    pub finding_id: String,
    pub revision: u32,
    pub category: FindingCategory,
    pub description: String,
    pub evidence_refs: Vec<String>,
    pub revised_by: String,
    pub idempotency_key: String,
    pub created_at: i64,
    pub record_digest: String,
}

impl FindingRevisionRecord {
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
pub struct FindingRelationRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub series_id: String,
    pub from_finding_id: String,
    pub to_finding_id: String,
    pub relation: FindingRelationKind,
    pub created_by: String,
    pub idempotency_key: String,
    pub created_at: i64,
    pub record_digest: String,
}

impl FindingRelationRecord {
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
pub struct FindingReviewRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub series_id: String,
    pub finding_id: String,
    pub round_id: String,
    pub participant_id: String,
    pub participant_kind: RoundActorKind,
    pub outcome: ReviewOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    pub idempotency_key: String,
    pub created_at: i64,
    pub record_digest: String,
}

impl FindingReviewRecord {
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
pub struct FindingPresentationRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub series_id: String,
    pub finding_id: String,
    pub round_id: String,
    pub participant_id: String,
    pub status: PresentationStatus,
    pub created_at: i64,
    pub record_digest: String,
}

impl FindingPresentationRecord {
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
pub struct PositionEvolutionRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub series_id: String,
    pub round_id: String,
    pub participant_id: String,
    pub participant_kind: RoundActorKind,
    pub evolution: PositionEvolution,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    #[serde(default)]
    pub influencing_finding_ids: Vec<String>,
    pub idempotency_key: String,
    pub created_at: i64,
    pub record_digest: String,
}

impl PositionEvolutionRecord {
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
pub struct StructuredResultRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub series_id: String,
    pub round_id: String,
    pub participant_id: String,
    pub participant_kind: RoundActorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supporting_explanation: Option<String>,
    #[serde(default)]
    pub findings: Vec<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub contradictions: Vec<String>,
    #[serde(default)]
    pub missing_information: Vec<String>,
    #[serde(default)]
    pub alternative_hypotheses: Vec<String>,
    #[serde(default)]
    pub questions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertainty: Option<String>,
    pub idempotency_key: String,
    pub request_digest: String,
    pub created_at: i64,
    pub record_digest: String,
}

impl StructuredResultRecord {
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
pub struct SeriesEventRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub series_id: String,
    pub kind: SeriesEventKind,
    pub actor_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding_id: Option<String>,
    pub summary: String,
    pub created_at: i64,
    pub record_digest: String,
}

impl SeriesEventRecord {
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
pub struct SeriesSnapshotRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub series_id: String,
    pub version: u32,
    pub source_round_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_snapshot_id: Option<String>,
    pub payload: SeriesSnapshotPayload,
    pub created_at: i64,
    pub record_digest: String,
}

impl SeriesSnapshotRecord {
    pub fn seal(&mut self) {
        self.record_digest = crate::durable_tasks::compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty()
            && self.record_digest == crate::durable_tasks::compute_digest(self)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesSnapshotPayload {
    pub title: String,
    pub question: String,
    pub context_refs: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub rounds: Vec<SnapshotRoundEntry>,
    pub findings: Vec<FindingView>,
    pub reviews: Vec<FindingReviewView>,
    pub review_matrix: Vec<ReviewMatrixRow>,
    pub position_evolutions: Vec<PositionEvolutionView>,
    pub unresolved_contradictions: Vec<SeriesOutstandingItem>,
    pub missing_evidence: Vec<SeriesOutstandingItem>,
    pub outstanding_questions: Vec<SeriesOutstandingItem>,
    pub changed_conclusions: Vec<PositionEvolutionView>,
    pub new_since_previous: Vec<SnapshotDeltaEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRoundEntry {
    pub round_id: String,
    pub round_number: u32,
    pub title: String,
    pub state_code: String,
    pub outcome_code: Option<String>,
    pub outcome_key: Option<String>,
    pub disclosed_at: Option<i64>,
    pub responses: Vec<RoundResponseView>,
    pub discussion: Vec<RoundMessageView>,
    pub structured_results: Vec<StructuredResultView>,
    pub analysis: Option<RoundAnalysis>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotDeltaEntry {
    pub kind: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_id: Option<String>,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredResultView {
    pub id: String,
    pub series_id: String,
    pub round_id: String,
    pub participant_id: String,
    pub participant_kind: RoundActorKind,
    pub conclusion: Option<String>,
    pub supporting_explanation: Option<String>,
    pub findings: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub contradictions: Vec<String>,
    pub missing_information: Vec<String>,
    pub alternative_hypotheses: Vec<String>,
    pub questions: Vec<String>,
    pub uncertainty: Option<String>,
    pub created_at: i64,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingRevisionView {
    pub revision: u32,
    pub category: FindingCategory,
    pub category_code: String,
    pub category_key: String,
    pub description: String,
    pub evidence_refs: Vec<String>,
    pub revised_by: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingRelationView {
    pub id: String,
    pub from_finding_id: String,
    pub to_finding_id: String,
    pub relation: FindingRelationKind,
    pub relation_code: String,
    pub relation_key: String,
    pub created_by: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingReviewView {
    pub id: String,
    pub finding_id: String,
    pub round_id: String,
    pub participant_id: String,
    pub participant_kind: RoundActorKind,
    pub outcome: ReviewOutcome,
    pub outcome_code: String,
    pub outcome_key: String,
    pub explanation: Option<String>,
    pub evidence_refs: Vec<String>,
    pub created_at: i64,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingView {
    pub id: String,
    pub series_id: String,
    pub origin_round_id: String,
    pub origin_participant_id: String,
    pub origin_kind: RoundActorKind,
    pub category: FindingCategory,
    pub category_code: String,
    pub category_key: String,
    pub status: FindingStatus,
    pub status_code: String,
    pub status_key: String,
    pub description: String,
    pub evidence_refs: Vec<String>,
    pub related_finding_ids: Vec<String>,
    pub related_contradictions: Vec<String>,
    pub revision: u32,
    pub revisions: Vec<FindingRevisionView>,
    pub relations: Vec<FindingRelationView>,
    pub reviews: Vec<FindingReviewView>,
    pub review_state: String,
    pub review_state_key: String,
    pub review_coverage: u32,
    pub continuing_participants: u32,
    pub created_at: i64,
    pub updated_at: i64,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewMatrixCell {
    pub participant_id: String,
    pub participant_kind: RoundActorKind,
    pub participant_state: String,
    pub presentation_status: Option<String>,
    pub outcome_code: String,
    pub outcome_key: String,
    pub review_id: Option<String>,
    pub reviewed: bool,
    pub inconclusive: bool,
    pub declined: bool,
    pub delivery_failed: bool,
    pub not_yet_reviewed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewMatrixRow {
    pub finding_id: String,
    pub cells: Vec<ReviewMatrixCell>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PositionEvolutionView {
    pub id: String,
    pub series_id: String,
    pub round_id: String,
    pub participant_id: String,
    pub participant_kind: RoundActorKind,
    pub evolution: PositionEvolution,
    pub evolution_code: String,
    pub evolution_key: String,
    pub previous_position: Option<String>,
    pub current_position: Option<String>,
    pub explanation: Option<String>,
    pub influencing_finding_ids: Vec<String>,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesOutstandingItem {
    pub id: String,
    pub round_id: Option<String>,
    pub participant_id: Option<String>,
    pub category: Option<String>,
    pub text: String,
    pub review_state: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundFindingCount {
    pub round_id: String,
    pub round_number: u32,
    pub findings: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesTechnicalFailure {
    pub participant_id: String,
    pub round_id: String,
    pub finding_id: Option<String>,
    pub status: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesSummaryFlags {
    pub no_new_findings: bool,
    pub positions_unchanged: bool,
    pub unresolved_contradiction_remains: bool,
    pub additional_evidence_required: bool,
    pub review_coverage_incomplete: bool,
    pub round_limit_reached: bool,
    pub stable_disagreement: bool,
    pub unanimous_without_support: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesSummaryView {
    pub series_id: String,
    pub title: String,
    pub state: SeriesState,
    pub state_code: String,
    pub state_key: String,
    pub mode: RoundMode,
    pub mode_code: String,
    pub mode_key: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub completed_at: Option<i64>,
    pub cancel_reason: Option<String>,
    pub participants_total: u32,
    pub active_participants: u32,
    pub withdrawn_participants: u32,
    pub rounds_total: u32,
    pub rounds_completed: u32,
    pub latest_round_id: Option<String>,
    pub latest_round_number: u32,
    pub latest_disclosed_round_id: Option<String>,
    pub latest_round_state_code: Option<String>,
    pub latest_round_outcome_code: Option<String>,
    pub latest_round_suggested_outcome_code: Option<String>,
    pub snapshots_total: u32,
    pub latest_snapshot_id: Option<String>,
    pub latest_snapshot_version: u32,
    pub findings_total: u32,
    pub findings_active: u32,
    pub findings_withdrawn: u32,
    pub findings_reviewed_by_all: u32,
    pub findings_incomplete_review: u32,
    pub findings_new_in_latest_round: u32,
    pub findings_by_category: BTreeMap<String, u32>,
    pub findings_per_round: Vec<RoundFindingCount>,
    pub supported_positions: Vec<RoundPositionGroup>,
    pub minority_positions: Vec<RoundPositionGroup>,
    pub explicit_disagreements: Vec<RoundObjectionView>,
    pub unresolved_contradictions: Vec<SeriesOutstandingItem>,
    pub missing_evidence: Vec<SeriesOutstandingItem>,
    pub changed_conclusions: Vec<PositionEvolutionView>,
    pub outstanding_questions: Vec<SeriesOutstandingItem>,
    pub technical_failures: Vec<SeriesTechnicalFailure>,
    pub flags: SeriesSummaryFlags,
    pub summary_text: String,
    pub deterministic: bool,
    pub model_inference: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesParticipantView {
    pub participant_agent_id: String,
    pub kind: RoundActorKind,
    pub session_id: Option<String>,
    pub session_state: Option<String>,
    pub state: SeriesParticipantState,
    pub state_code: String,
    pub state_key: String,
    pub joined_at: i64,
    pub unavailable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesRoundEntryView {
    pub link_id: String,
    pub round_id: String,
    pub round_number: u32,
    pub parent_round_id: Option<String>,
    pub snapshot_id: Option<String>,
    pub created_at: i64,
    pub summary: RoundSummary,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotSummaryView {
    pub id: String,
    pub series_id: String,
    pub version: u32,
    pub source_round_id: String,
    pub previous_snapshot_id: Option<String>,
    pub created_at: i64,
    pub new_since_previous_count: usize,
    pub immutable: bool,
    pub record_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesEventView {
    pub id: String,
    pub kind: String,
    pub actor_id: String,
    pub round_id: Option<String>,
    pub finding_id: Option<String>,
    pub summary: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesDetail {
    pub summary: SeriesSummaryView,
    pub question: String,
    pub context_refs: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub owner_participates: bool,
    pub round_limits: RoundLimits,
    pub limits: SeriesLimits,
    pub participants: Vec<SeriesParticipantView>,
    pub rounds: Vec<SeriesRoundEntryView>,
    pub findings: Vec<FindingView>,
    pub review_matrix: Vec<ReviewMatrixRow>,
    pub positions: Vec<PositionEvolutionView>,
    pub snapshots: Vec<SnapshotSummaryView>,
    pub events: Vec<SeriesEventView>,
}

impl AgentConsultationService {
    // ------------------------------------------------------------------ persistence helpers

    fn load_series(&self, id: &str) -> Result<Option<ConsultationSeriesRecord>, ConversationError> {
        use rusqlite::OptionalExtension;
        let json: Option<String> = self.store.database().read(|connection| {
            connection
                .query_row(
                    "SELECT record_json FROM consultation_series WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: ConsultationSeriesRecord = serde_json::from_str(&json).map_err(|_| {
            ConversationError::new("storage_corrupt", "Consultation series record is invalid.")
        })?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Consultation series digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn load_series_required(
        &self,
        id: &str,
    ) -> Result<ConsultationSeriesRecord, ConversationError> {
        self.load_series(id)?.ok_or_else(|| {
            ConversationError::new("series_not_found", "The consultation series was not found.")
        })
    }

    fn save_series_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &ConsultationSeriesRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("series serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO consultation_series(id, schema_version, profile_id, state, \
                 initiator_agent_id, idempotency_key, request_digest, created_at, updated_at, \
                 record_revision, record_digest, record_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
                 ON CONFLICT(id) DO UPDATE SET state=excluded.state, \
                 updated_at=excluded.updated_at, record_revision=excluded.record_revision, \
                 record_digest=excluded.record_digest, record_json=excluded.record_json",
                rusqlite::params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.state.code(),
                    record.initiator_agent_id,
                    record.idempotency_key,
                    record.request_digest,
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

    fn mutate_series<F, T>(
        &self,
        id: &str,
        now: i64,
        action: F,
    ) -> Result<(ConsultationSeriesRecord, T), ConversationError>
    where
        F: FnOnce(&mut ConsultationSeriesRecord) -> Result<T, ConversationError>,
    {
        let rich: RefCell<Option<ConversationError>> = RefCell::new(None);
        let outcome: Result<(ConsultationSeriesRecord, T), crate::session_store::StorageError> =
            self.store.database().write(|transaction| {
                use rusqlite::OptionalExtension;
                let json: Option<String> = transaction
                    .query_row(
                        "SELECT record_json FROM consultation_series WHERE id = ?1",
                        [id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(crate::session_store::map_sql_error)?;
                let Some(json) = json else {
                    return Err(crate::session_store::StorageError::NotFound(id.to_string()));
                };
                let mut record: ConsultationSeriesRecord =
                    serde_json::from_str(&json).map_err(|_| {
                        crate::session_store::StorageError::InvalidRecord("series invalid".into())
                    })?;
                if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                    return Err(crate::session_store::StorageError::InvalidRecord(
                        "series digest or profile mismatch".into(),
                    ));
                }
                let extra = match action(&mut record) {
                    Ok(extra) => extra,
                    Err(error) => {
                        *rich.borrow_mut() = Some(error);
                        return Err(crate::session_store::StorageError::InvalidRecord(
                            "series_error".into(),
                        ));
                    }
                };
                record.updated_at = now;
                record.record_revision = record.record_revision.saturating_add(1);
                record.seal();
                self.save_series_tx(transaction, &record)?;
                Ok((record, extra))
            });
        match outcome {
            Ok(result) => Ok(result),
            Err(crate::session_store::StorageError::NotFound(_)) => Err(ConversationError::new(
                "series_not_found",
                "The consultation series was not found.",
            )),
            Err(error) => {
                if let Some(rich) = rich.borrow_mut().take() {
                    return Err(rich);
                }
                Err(error.into())
            }
        }
    }

    fn find_series_by_idempotency(
        &self,
        initiator: &str,
        idempotency_key: &str,
    ) -> Result<Option<ConsultationSeriesRecord>, ConversationError> {
        use rusqlite::OptionalExtension;
        let json: Option<String> = self.store.database().read(|connection| {
            connection
                .query_row(
                    "SELECT record_json FROM consultation_series \
                     WHERE profile_id = ?1 AND initiator_agent_id = ?2 AND idempotency_key = ?3",
                    rusqlite::params![self.external.profile_id(), initiator, idempotency_key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: ConsultationSeriesRecord = serde_json::from_str(&json).map_err(|_| {
            ConversationError::new("storage_corrupt", "Consultation series record is invalid.")
        })?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Consultation series digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn list_series_records(&self) -> Result<Vec<ConsultationSeriesRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_series WHERE profile_id = ?1 \
                     ORDER BY updated_at DESC, id ASC LIMIT 200",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([self.external.profile_id()], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut records = Vec::new();
        for json in rows {
            let record: ConsultationSeriesRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new("storage_corrupt", "Consultation series record is invalid.")
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                continue;
            }
            records.push(record);
        }
        Ok(records)
    }

    fn load_series_participants(
        &self,
        series_id: &str,
    ) -> Result<Vec<SeriesParticipantRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_series_participants \
                     WHERE series_id = ?1 ORDER BY participant_agent_id ASC, id ASC LIMIT 64",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([series_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut participants = Vec::new();
        for json in rows {
            let record: SeriesParticipantRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new(
                    "storage_corrupt",
                    "Consultation series participant record is invalid.",
                )
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                return Err(ConversationError::new(
                    "storage_corrupt",
                    "Consultation series participant digest or profile mismatch.",
                ));
            }
            participants.push(record);
        }
        Ok(participants)
    }

    fn save_series_participant_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &SeriesParticipantRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("series participant serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO consultation_series_participants(id, schema_version, profile_id, \
                 series_id, participant_agent_id, kind, external_session_id, state, joined_at, \
                 record_digest, record_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
                 ON CONFLICT(id) DO UPDATE SET state=excluded.state, \
                 record_digest=excluded.record_digest, record_json=excluded.record_json",
                rusqlite::params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.series_id,
                    record.participant_agent_id,
                    record.kind.code(),
                    record.external_session_id,
                    record.state.code(),
                    record.joined_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    fn load_series_round_links(
        &self,
        series_id: &str,
    ) -> Result<Vec<SeriesRoundLinkRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_series_rounds \
                     WHERE series_id = ?1 ORDER BY round_number ASC, id ASC LIMIT 64",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([series_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut links = Vec::new();
        for json in rows {
            let record: SeriesRoundLinkRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new(
                    "storage_corrupt",
                    "Consultation series round link record is invalid.",
                )
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                return Err(ConversationError::new(
                    "storage_corrupt",
                    "Consultation series round link digest or profile mismatch.",
                ));
            }
            links.push(record);
        }
        Ok(links)
    }

    fn load_series_round_link_by_round(
        &self,
        round_id: &str,
    ) -> Result<Option<SeriesRoundLinkRecord>, ConversationError> {
        use rusqlite::OptionalExtension;
        let json: Option<String> = self.store.database().read(|connection| {
            connection
                .query_row(
                    "SELECT record_json FROM consultation_series_rounds WHERE round_id = ?1",
                    [round_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: SeriesRoundLinkRecord = serde_json::from_str(&json).map_err(|_| {
            ConversationError::new(
                "storage_corrupt",
                "Consultation series round link record is invalid.",
            )
        })?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Consultation series round link digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn save_series_round_link_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &SeriesRoundLinkRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("series round link serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO consultation_series_rounds(id, schema_version, profile_id, series_id, \
                 round_id, round_number, parent_round_id, snapshot_id, idempotency_key, \
                 request_digest, created_at, record_digest, record_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                rusqlite::params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.series_id,
                    record.round_id,
                    record.round_number as i64,
                    record.parent_round_id,
                    record.snapshot_id,
                    record.idempotency_key,
                    record.request_digest,
                    record.created_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    fn save_series_event_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        event: &SeriesEventRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(event).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("series event serialize".into())
        })?;
        transaction
            .execute(
                "INSERT OR IGNORE INTO consultation_series_events(id, schema_version, profile_id, \
                 series_id, kind, actor_id, created_at, record_digest, record_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                rusqlite::params![
                    event.id,
                    event.schema_version as i64,
                    event.profile_id,
                    event.series_id,
                    event.kind.code(),
                    event.actor_id,
                    event.created_at,
                    event.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn append_series_event(
        &self,
        series_id: &str,
        kind: SeriesEventKind,
        actor_id: &str,
        round_id: Option<&str>,
        finding_id: Option<&str>,
        summary: &str,
        now: i64,
    ) -> Result<(), ConversationError> {
        let mut event = SeriesEventRecord {
            id: format!(
                "sevent:{}",
                short_hash(&format!(
                    "{series_id}:{}:{}:{}:{}",
                    kind.code(),
                    round_id.unwrap_or(""),
                    finding_id.unwrap_or(""),
                    now
                ))
            ),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            series_id: series_id.to_string(),
            kind,
            actor_id: actor_id.to_string(),
            round_id: round_id.map(str::to_string),
            finding_id: finding_id.map(str::to_string),
            summary: summary.chars().take(240).collect(),
            created_at: now,
            record_digest: String::new(),
        };
        event.seal();
        self.store.database().write(|transaction| {
            self.save_series_event_tx(transaction, &event)?;
            Ok(())
        })?;
        Ok(())
    }

    fn load_series_events(
        &self,
        series_id: &str,
    ) -> Result<Vec<SeriesEventRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_series_events WHERE series_id = ?1 \
                     ORDER BY created_at ASC, id ASC LIMIT 500",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([series_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut events = Vec::new();
        for json in rows {
            let record: SeriesEventRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new("storage_corrupt", "Consultation series event is invalid.")
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                continue;
            }
            events.push(record);
        }
        Ok(events)
    }

    // ------------------------------------------------------------------ validation helpers

    fn require_series_owner(actor: &str) -> Result<String, ConversationError> {
        if actor == ROUND_OWNER_ID || actor == "owner" {
            Ok(ROUND_OWNER_ID.to_string())
        } else {
            Err(ConversationError::new(
                "owner_required",
                "This consultation series action requires the human owner.",
            ))
        }
    }

    fn authenticate_series_session(
        &self,
        credentials: &ExternalSessionCredentials,
        series_id: &str,
        now: i64,
        writable: bool,
    ) -> Result<(String, String, SeriesParticipantRecord), ConversationError> {
        let identity = self
            .external
            .authenticate_active_identity(credentials, now)?;
        let required = AgentToolPermission::ExternalConsultationReceive;
        if !identity.permissions.contains(&required) {
            return Err(ConversationError::new(
                "permission_required",
                "The owner has not granted the consultation receive permission.",
            )
            .with_permission(required));
        }
        let participants = self.load_series_participants(series_id)?;
        let participant = participants
            .into_iter()
            .find(|participant| {
                participant.kind == RoundActorKind::Agent
                    && participant.participant_agent_id == identity.logical_agent_id
                    && participant.external_session_id.as_deref()
                        == Some(identity.session_id.as_str())
            })
            .ok_or_else(|| {
                ConversationError::new(
                    "series_forbidden",
                    "This session is not an authorized participant in the consultation series.",
                )
            })?;
        if writable && participant.state != SeriesParticipantState::Active {
            return Err(ConversationError::new(
                "participant_withdrawn",
                "The participant has withdrawn from the consultation series.",
            ));
        }
        Ok((
            identity.session_id.to_string(),
            identity.logical_agent_id.to_string(),
            participant,
        ))
    }

    fn validate_series_title(title: &str) -> Result<String, ConversationError> {
        let trimmed = title.trim();
        if trimmed.is_empty() || trimmed.chars().count() > MAX_ROUND_TITLE_CHARS {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("title must be 1..={MAX_ROUND_TITLE_CHARS} characters."),
            ));
        }
        if looks_secret_like(trimmed) {
            return Err(ConversationError::new(
                "secret_material_rejected",
                "title contains credential-like material and was refused.",
            ));
        }
        Ok(trimmed.to_string())
    }

    fn validate_series_question(question: &str) -> Result<String, ConversationError> {
        let body = Self::validate_body(question, "question")?;
        if body.is_empty() {
            return Err(ConversationError::new(
                "invalid_arguments",
                "question must not be empty.",
            ));
        }
        if body.chars().count() > MAX_SERIES_QUESTION_CHARS {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("question exceeds {MAX_SERIES_QUESTION_CHARS} characters."),
            ));
        }
        Ok(body)
    }

    fn validate_series_finding_text(text: &str, field: &str) -> Result<String, ConversationError> {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.chars().count() > MAX_SERIES_FINDING_CHARS {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("{field} must be 1..={MAX_SERIES_FINDING_CHARS} characters."),
            ));
        }
        if looks_secret_like(trimmed) {
            return Err(ConversationError::new(
                "secret_material_rejected",
                format!("{field} contains credential-like material and was refused."),
            ));
        }
        Ok(trimmed.to_string())
    }

    fn validate_series_optional_text(
        text: Option<&str>,
        field: &str,
        max_chars: usize,
    ) -> Result<Option<String>, ConversationError> {
        let Some(text) = text else {
            return Ok(None);
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if trimmed.chars().count() > max_chars {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("{field} exceeds {max_chars} characters."),
            ));
        }
        if looks_secret_like(trimmed) {
            return Err(ConversationError::new(
                "secret_material_rejected",
                format!("{field} contains credential-like material and was refused."),
            ));
        }
        Ok(Some(trimmed.to_string()))
    }

    fn validate_series_refs(
        refs: &[String],
        field: &str,
    ) -> Result<Vec<String>, ConversationError> {
        let refs = Self::validate_refs(refs, field)?;
        if refs.len() > MAX_SERIES_REFS {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("At most {MAX_SERIES_REFS} {field} references are allowed."),
            ));
        }
        Ok(refs)
    }

    fn validate_series_items(
        items: &[String],
        field: &str,
        max_items: usize,
        max_chars: usize,
    ) -> Result<Vec<String>, ConversationError> {
        if items.len() > max_items {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("At most {max_items} {field} items are allowed."),
            ));
        }
        let mut validated = Vec::new();
        for item in items {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.chars().count() > max_chars {
                return Err(ConversationError::new(
                    "invalid_arguments",
                    format!("{field} item exceeds {max_chars} characters."),
                ));
            }
            if looks_secret_like(trimmed) {
                return Err(ConversationError::new(
                    "secret_material_rejected",
                    format!("{field} contains credential-like material and was refused."),
                ));
            }
            validated.push(trimmed.to_string());
        }
        Ok(validated)
    }

    #[allow(clippy::too_many_arguments)]
    fn series_question_fingerprint(
        &self,
        initiator: &str,
        title: &str,
        question: &str,
        sorted_sessions: &[String],
        owner_participates: bool,
        mode: RoundMode,
        context_refs: &[String],
        evidence_refs: &[String],
        deadline_in_seconds: Option<i64>,
        round_limits: &RoundLimits,
        limits: &SeriesLimits,
    ) -> String {
        let value = json!({
            "profile": self.external.profile_id(),
            "initiator": initiator,
            "title": title,
            "question": question,
            "sessions": sorted_sessions,
            "owner_participates": owner_participates,
            "mode": mode.code(),
            "context_refs": context_refs,
            "evidence_refs": evidence_refs,
            "deadline_in_seconds": deadline_in_seconds,
            "round_limits": round_limits,
            "limits": limits,
        });
        crate::durable_tasks::compute_digest(&value)
    }

    fn series_round_fingerprint(
        &self,
        series_id: &str,
        round_number: u32,
        focus: Option<&str>,
        deadline_in_seconds: Option<i64>,
        sorted_sessions: Option<&[String]>,
    ) -> String {
        let value = json!({
            "profile": self.external.profile_id(),
            "series_id": series_id,
            "round_number": round_number,
            "focus": focus,
            "deadline_in_seconds": deadline_in_seconds,
            "sessions": sorted_sessions,
        });
        crate::durable_tasks::compute_digest(&value)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_series_event(
        &self,
        series_id: &str,
        kind: SeriesEventKind,
        actor_id: &str,
        round_id: Option<&str>,
        finding_id: Option<&str>,
        summary: &str,
        now: i64,
    ) -> SeriesEventRecord {
        let mut event = SeriesEventRecord {
            id: format!(
                "sevent:{}",
                short_hash(&format!(
                    "{series_id}:{}:{}:{}:{}",
                    kind.code(),
                    round_id.unwrap_or(""),
                    finding_id.unwrap_or(""),
                    now
                ))
            ),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            series_id: series_id.to_string(),
            kind,
            actor_id: actor_id.to_string(),
            round_id: round_id.map(str::to_string),
            finding_id: finding_id.map(str::to_string),
            summary: summary.chars().take(240).collect(),
            created_at: now,
            record_digest: String::new(),
        };
        event.seal();
        event
    }

    // ------------------------------------------------------------------ series lifecycle

    pub fn create_series(
        &self,
        request: CreateSeriesRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let initiator =
            Self::validate_identity_text(&request.initiator_agent_id, "initiator_agent_id")?;
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let title = Self::validate_series_title(&request.title)?;
        let question = Self::validate_series_question(&request.question)?;
        request.limits.validate()?;
        let context_refs = Self::validate_series_refs(&request.context_refs, "context")?;
        let evidence_refs = Self::validate_series_refs(&request.evidence_refs, "evidence")?;
        if request.participant_session_ids.is_empty() {
            return Err(ConversationError::new(
                "invalid_arguments",
                "At least one authorized participant session is required.",
            ));
        }
        if request.participant_session_ids.len() + usize::from(request.owner_participates)
            > MAX_ROUND_PARTICIPANTS
        {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("At most {MAX_ROUND_PARTICIPANTS} participants are allowed."),
            ));
        }
        let language = request
            .language
            .as_deref()
            .map(|value| Self::validate_identity_text(value, "language"))
            .transpose()?;
        let initiator_kind = if initiator == ROUND_OWNER_ID || initiator == "owner" {
            RoundActorKind::Owner
        } else {
            RoundActorKind::Agent
        };
        let initiator_id = if initiator_kind == RoundActorKind::Owner {
            ROUND_OWNER_ID.to_string()
        } else {
            initiator.clone()
        };
        let mut sorted_sessions = request.participant_session_ids.clone();
        sorted_sessions.sort();
        let request_digest = self.series_question_fingerprint(
            &initiator_id,
            &title,
            &question,
            &sorted_sessions,
            request.owner_participates,
            request.mode,
            &context_refs,
            &evidence_refs,
            request.deadline_in_seconds,
            &request.round_limits,
            &request.limits,
        );
        if let Some(existing) = self.find_series_by_idempotency(&initiator_id, &idempotency_key)? {
            if existing.request_digest == request_digest {
                return self.series_receipt(&existing, true, now);
            }
            return Err(ConversationError::new(
                "idempotency_conflict",
                "The idempotency key was already used for a different consultation series.",
            ));
        }

        // Resolve participant identities up front so the durable records carry exact session
        // bindings; create_round still performs the authoritative validation.
        let mut participant_records: Vec<SeriesParticipantRecord> = Vec::new();
        let mut seen_sessions = BTreeSet::new();
        let mut seen_agents = BTreeSet::new();
        for session_id in &sorted_sessions {
            let session_id = Self::validate_identity_text(session_id, "participant_session_id")?;
            if !seen_sessions.insert(session_id.clone()) {
                return Err(ConversationError::new(
                    "duplicate_participant",
                    "A participant session was listed more than once.",
                ));
            }
            let identity = self
                .external
                .session_identity(&session_id, now)?
                .ok_or_else(|| {
                    ConversationError::new(
                        "recipient_not_found",
                        "A participant session was not found.",
                    )
                })?;
            if !matches!(
                identity.state,
                ExternalSessionState::Active | ExternalSessionState::Disconnected
            ) {
                return Err(ConversationError::new(
                    "recipient_unavailable",
                    format!(
                        "A participant session is not available (state {}).",
                        identity.state.code()
                    ),
                ));
            }
            let required = AgentToolPermission::ExternalConsultationReceive;
            if !identity.permissions.contains(&required) {
                return Err(ConversationError::new(
                    "permission_required",
                    format!(
                        "The owner has not granted {} to a participant session.",
                        required.code()
                    ),
                )
                .with_permission(required));
            }
            if identity.logical_agent_id == ROUND_OWNER_ID {
                return Err(ConversationError::new(
                    "invalid_arguments",
                    "The logical agent id `owner` is reserved for the human owner.",
                ));
            }
            if !seen_agents.insert(identity.logical_agent_id.clone()) {
                return Err(ConversationError::new(
                    "duplicate_participant",
                    "Two participant sessions declare the same logical agent id.",
                ));
            }
        }
        let series_id = format!(
            "series:{}",
            short_hash(&format!(
                "{}:{}:{}",
                self.external.profile_id(),
                initiator_id,
                idempotency_key
            ))
        );
        let round_key = format!("series:{series_id}:round:1");
        let round_question = format!(
            "{question}\n\n---\nConsultation series {series_id} — round 1 of up to {}.\nIndependent examination of the original question; no shared knowledge snapshot exists yet. Responses stay sealed until disclosure. Structured results and post-disclosure findings can be shared through the series interface.",
            request.limits.max_rounds
        );
        if round_question.chars().count() > MAX_ROUND_QUESTION_CHARS {
            return Err(ConversationError::new(
                "invalid_arguments",
                "question is too long to include the consultation series round metadata.",
            ));
        }
        let round_receipt = self.create_round(
            CreateRoundRequest {
                initiator_agent_id: initiator_id.clone(),
                title: title.clone(),
                question: round_question,
                participant_session_ids: sorted_sessions.clone(),
                owner_participates: request.owner_participates,
                mode: request.mode,
                context_refs: context_refs.clone(),
                evidence_refs: evidence_refs.clone(),
                deadline_in_seconds: request.deadline_in_seconds,
                limits: request.round_limits.clone(),
                language: language.clone(),
                idempotency_key: round_key.clone(),
            },
            now,
        )?;
        let round_id = round_receipt["round_id"]
            .as_str()
            .ok_or_else(|| {
                ConversationError::new("storage_corrupt", "Round receipt lacks a round id.")
            })?
            .to_string();

        if request.owner_participates {
            let mut record = SeriesParticipantRecord {
                id: format!(
                    "spart:{}",
                    short_hash(&format!("{series_id}:{ROUND_OWNER_ID}"))
                ),
                schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
                profile_id: self.external.profile_id().to_string(),
                series_id: series_id.clone(),
                participant_agent_id: ROUND_OWNER_ID.to_string(),
                kind: RoundActorKind::Owner,
                external_session_id: None,
                state: SeriesParticipantState::Active,
                joined_at: now,
                withdrawn_at: None,
                record_digest: String::new(),
            };
            record.seal();
            participant_records.push(record);
        }
        for session_id in &sorted_sessions {
            let identity = self
                .external
                .session_identity(session_id, now)?
                .ok_or_else(|| {
                    ConversationError::new(
                        "recipient_not_found",
                        "A participant session was not found.",
                    )
                })?;
            let mut record = SeriesParticipantRecord {
                id: format!(
                    "spart:{}",
                    short_hash(&format!("{series_id}:{}", identity.logical_agent_id))
                ),
                schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
                profile_id: self.external.profile_id().to_string(),
                series_id: series_id.clone(),
                participant_agent_id: identity.logical_agent_id,
                kind: RoundActorKind::Agent,
                external_session_id: Some(session_id.clone()),
                state: SeriesParticipantState::Active,
                joined_at: now,
                withdrawn_at: None,
                record_digest: String::new(),
            };
            record.seal();
            participant_records.push(record);
        }

        let mut series = ConsultationSeriesRecord {
            id: series_id.clone(),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            state: SeriesState::Active,
            initiator_agent_id: initiator_id.clone(),
            initiator_kind,
            title: title.clone(),
            question: question.clone(),
            context_refs: context_refs.clone(),
            evidence_refs: evidence_refs.clone(),
            owner_participates: request.owner_participates,
            mode: request.mode,
            round_limits: request.round_limits.clone(),
            limits: request.limits.clone(),
            language,
            idempotency_key,
            request_digest,
            current_round_id: Some(round_id.clone()),
            current_round_number: 1,
            latest_snapshot_id: None,
            latest_snapshot_version: 0,
            created_at: now,
            updated_at: now,
            completed_at: None,
            cancel_reason: None,
            record_revision: 1,
            record_digest: String::new(),
        };
        series.seal();
        let mut link = SeriesRoundLinkRecord {
            id: format!("srlink:{}", short_hash(&format!("{series_id}:1"))),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            series_id: series_id.clone(),
            round_id: round_id.clone(),
            round_number: 1,
            parent_round_id: None,
            snapshot_id: None,
            idempotency_key: round_key,
            request_digest: String::new(),
            created_at: now,
            record_digest: String::new(),
        };
        link.request_digest = self.series_round_fingerprint(
            &series_id,
            1,
            None,
            request.deadline_in_seconds,
            Some(&sorted_sessions),
        );
        link.seal();
        let created_event = self.make_series_event(
            &series_id,
            SeriesEventKind::Created,
            &initiator_id,
            Some(&round_id),
            None,
            "series created",
            now,
        );
        let started_event = self.make_series_event(
            &series_id,
            SeriesEventKind::RoundStarted,
            &initiator_id,
            Some(&round_id),
            None,
            "round 1 started",
            now,
        );
        let save = self.store.database().write(|transaction| {
            self.save_series_tx(transaction, &series)?;
            for participant in &participant_records {
                self.save_series_participant_tx(transaction, participant)?;
            }
            self.save_series_round_link_tx(transaction, &link)?;
            self.save_series_event_tx(transaction, &created_event)?;
            self.save_series_event_tx(transaction, &started_event)?;
            Ok(())
        });
        if let Err(error) = save {
            let _ = self.cancel_round(&round_id, "owner", Some("series_creation_failed"), now);
            return Err(error.into());
        }
        self.audit(
            "series:create",
            &series_id,
            Verdict::Allowed,
            &format!(
                "initiator={}; mode={}; rounds_limit={}; findings_limit={}; participants={}",
                safe_actor(&initiator_id),
                request.mode.code(),
                request.limits.max_rounds,
                request.limits.max_findings,
                participant_records.len()
            ),
        );
        self.series_receipt(&series, false, now)
    }

    fn series_receipt(
        &self,
        series: &ConsultationSeriesRecord,
        replay: bool,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let links = self.load_series_round_links(&series.id)?;
        let participants = self.load_series_participants(&series.id)?;
        let first_round_id = links.first().map(|link| link.round_id.clone());
        let round_receipt = match first_round_id.as_deref() {
            Some(round_id) => self
                .owner_round_detail(round_id, now)?
                .map(|detail| {
                    json!({
                        "round_id": detail.summary.id,
                        "state": detail.summary.state_code,
                        "participants": detail.participants,
                    })
                })
                .unwrap_or(Value::Null),
            None => Value::Null,
        };
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "duplicate_replay": replay,
            "series_id": series.id,
            "state": series.state.code(),
            "mode": series.mode.code(),
            "round_id": first_round_id,
            "round_number": links.first().map(|link| link.round_number),
            "snapshot_id": Value::Null,
            "limits": series.limits,
            "round_limits": series.round_limits,
            "participants": participants.iter().map(|participant| json!({
                "participant_agent_id": participant.participant_agent_id,
                "kind": participant.kind,
                "session_id": participant.external_session_id,
                "state": participant.state.code(),
            })).collect::<Vec<_>>(),
            "first_round": round_receipt,
            "automatic_inference": false,
        }))
    }

    pub fn start_next_round(
        &self,
        series_id: &str,
        actor: &str,
        request: StartNextRoundRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let actor = Self::require_series_owner(actor)?;
        let series = self.load_series_required(series_id)?;
        if series.state.is_terminal() {
            return Err(ConversationError::new(
                "series_not_active",
                "The consultation series is not active.",
            ));
        }
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let focus = Self::validate_series_optional_text(
            request.focus.as_deref(),
            "focus",
            MAX_SERIES_FOCUS_CHARS,
        )?;
        let links = self.load_series_round_links(series_id)?;
        let Some(latest_link) = links.last() else {
            return Err(ConversationError::new(
                "storage_corrupt",
                "The consultation series has no round link.",
            ));
        };
        let next_number = latest_link.round_number + 1;
        let mut sorted_sessions_override = request.participant_session_ids.clone();
        if let Some(list) = &mut sorted_sessions_override {
            list.sort();
            list.dedup();
        }
        let request_digest = self.series_round_fingerprint(
            series_id,
            next_number,
            focus.as_deref(),
            request.deadline_in_seconds,
            sorted_sessions_override.as_deref(),
        );
        if let Some(existing) = links
            .iter()
            .find(|link| link.idempotency_key == idempotency_key)
        {
            if existing.request_digest == request_digest {
                return self.series_start_round_receipt(&series, existing, true, now);
            }
            return Err(ConversationError::new(
                "idempotency_conflict",
                "The idempotency key was already used for a different round.",
            ));
        }
        if next_number > series.limits.max_rounds {
            return Err(ConversationError::new(
                "series_round_limit_reached",
                format!(
                    "The consultation series reached its limit of {} rounds.",
                    series.limits.max_rounds
                ),
            ));
        }
        let latest_detail = self
            .owner_round_detail(&latest_link.round_id, now)?
            .ok_or_else(|| {
                ConversationError::new("round_not_found", "The consultation round was not found.")
            })?;
        if latest_detail.summary.state == RoundState::Open {
            return Err(ConversationError::new(
                "round_still_open",
                "The current round must be disclosed or terminal before the next round starts.",
            ));
        }
        // Snapshot source: latest disclosed round, or the latest round when no round has been
        // disclosed yet (for example an expired first round that yielded no sealed answers).
        let latest_disclosed_round_id = links.iter().rev().find_map(|link| {
            self.owner_round_detail(&link.round_id, now)
                .ok()
                .flatten()
                .filter(|detail| detail.summary.disclosed)
                .map(|_| link.round_id.clone())
        });
        let source_round_id =
            latest_disclosed_round_id.unwrap_or_else(|| latest_link.round_id.clone());
        let previous_snapshot = match series.latest_snapshot_id.as_deref() {
            Some(id) => self.load_snapshot_record(id)?,
            None => None,
        };
        let snapshot_version = series.latest_snapshot_version + 1;
        let snapshot = self.build_series_snapshot_record(
            &series,
            &links,
            &source_round_id,
            snapshot_version,
            previous_snapshot.as_ref(),
            now,
        )?;

        let participants = self.load_series_participants(series_id)?;
        let mut available_sessions: Vec<String> = Vec::new();
        let mut delivery_failed: Vec<String> = Vec::new();
        let active_agent_participants: Vec<&SeriesParticipantRecord> = participants
            .iter()
            .filter(|participant| {
                participant.kind == RoundActorKind::Agent
                    && participant.state == SeriesParticipantState::Active
            })
            .collect();
        if let Some(override_sessions) = &sorted_sessions_override {
            for session_id in override_sessions {
                if !active_agent_participants.iter().any(|participant| {
                    participant.external_session_id.as_deref() == Some(session_id.as_str())
                }) {
                    return Err(ConversationError::new(
                        "invalid_arguments",
                        "participant_session_ids may only include active series participants.",
                    ));
                }
            }
        }
        for participant in &active_agent_participants {
            let Some(session_id) = participant.external_session_id.as_deref() else {
                continue;
            };
            if let Some(override_sessions) = &sorted_sessions_override
                && !override_sessions.iter().any(|value| value == session_id)
            {
                continue;
            }
            let available = match self.external.session_identity(session_id, now) {
                Ok(Some(identity)) => matches!(
                    identity.state,
                    ExternalSessionState::Active | ExternalSessionState::Disconnected
                ),
                _ => false,
            };
            if available {
                available_sessions.push(session_id.to_string());
            } else {
                delivery_failed.push(participant.participant_agent_id.clone());
            }
        }
        if available_sessions.is_empty() {
            return Err(ConversationError::new(
                "no_available_participants",
                "No continuing participant session is currently available for the next round.",
            ));
        }
        let new_finding_ids: Vec<String> = snapshot
            .payload
            .new_since_previous
            .iter()
            .filter(|entry| entry.kind == "finding")
            .map(|entry| entry.id.clone())
            .collect();
        let base_question = format!(
            "{}{}\n\n---\nConsultation series {series_id} — round {next_number} of up to {}.\nShared knowledge snapshot: {} (version {}). Review the disclosed previous rounds, every finding and every unresolved contradiction in that snapshot. Do not assume other participants' current-round responses are visible until disclosure.",
            series.question,
            focus
                .as_deref()
                .map(|value| format!("\n\nFocus for this round: {value}"))
                .unwrap_or_default(),
            series.limits.max_rounds,
            snapshot.id,
            snapshot.version
        );
        let new_findings_line = if new_finding_ids.is_empty() {
            "Explicit review request — new findings since the previous snapshot: none.".to_string()
        } else {
            let joined = new_finding_ids.join(", ");
            if base_question.chars().count() + joined.chars().count() + 120
                <= MAX_ROUND_QUESTION_CHARS
            {
                format!(
                    "Explicit review request — new findings since the previous snapshot ({}): {joined}. Review each one independently in this round.",
                    new_finding_ids.len()
                )
            } else {
                format!(
                    "Explicit review request — review all {} new findings listed in snapshot {} under new_since_previous; none may be skipped.",
                    new_finding_ids.len(),
                    snapshot.id
                )
            }
        };
        let round_question = format!("{base_question}\n{new_findings_line}");
        if round_question.chars().count() > MAX_ROUND_QUESTION_CHARS {
            return Err(ConversationError::new(
                "invalid_arguments",
                "question and focus are too long to include the consultation series snapshot metadata.",
            ));
        }
        self.save_snapshot_record(&snapshot)?;

        let suffix = format!(" — Round {next_number}");
        let title_budget = MAX_ROUND_TITLE_CHARS.saturating_sub(suffix.chars().count());
        let base_title: String = series.title.chars().take(title_budget).collect();
        let round_title = format!("{base_title}{suffix}");
        let mut context_refs = series.context_refs.clone();
        if context_refs.len() < MAX_ROUND_CONTEXT_REFS {
            context_refs.push(snapshot.id.clone());
        }
        let round_key = format!("series:{series_id}:round:{next_number}");
        let round_receipt = self.create_round(
            CreateRoundRequest {
                initiator_agent_id: ROUND_OWNER_ID.to_string(),
                title: round_title,
                question: round_question,
                participant_session_ids: available_sessions.clone(),
                owner_participates: series.owner_participates,
                mode: series.mode,
                context_refs,
                evidence_refs: series.evidence_refs.clone(),
                deadline_in_seconds: request.deadline_in_seconds,
                limits: series.round_limits.clone(),
                language: series.language.clone(),
                idempotency_key: round_key.clone(),
            },
            now,
        )?;
        let round_id = round_receipt["round_id"]
            .as_str()
            .ok_or_else(|| {
                ConversationError::new("storage_corrupt", "Round receipt lacks a round id.")
            })?
            .to_string();

        let mut link = SeriesRoundLinkRecord {
            id: format!(
                "srlink:{}",
                short_hash(&format!("{series_id}:{next_number}"))
            ),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            series_id: series_id.to_string(),
            round_id: round_id.clone(),
            round_number: next_number,
            parent_round_id: Some(latest_link.round_id.clone()),
            snapshot_id: Some(snapshot.id.clone()),
            idempotency_key,
            request_digest,
            created_at: now,
            record_digest: String::new(),
        };
        link.seal();

        // Record which findings were presented to which participant in this round, including a
        // technical delivery failure when a continuing participant was unavailable.
        let findings = self.load_findings(series_id)?;
        let mut presentations: Vec<FindingPresentationRecord> = Vec::new();
        let mut presented_participants: Vec<(String, RoundActorKind)> = Vec::new();
        if series.owner_participates {
            presented_participants.push((ROUND_OWNER_ID.to_string(), RoundActorKind::Owner));
        }
        for session_id in &available_sessions {
            if let Ok(Some(identity)) = self.external.session_identity(session_id, now) {
                presented_participants.push((identity.logical_agent_id, RoundActorKind::Agent));
            }
        }
        for finding in &findings {
            for (participant_id, _kind) in &presented_participants {
                let mut record = FindingPresentationRecord {
                    id: format!(
                        "fpres:{}",
                        short_hash(&format!("{round_id}:{}:{participant_id}", finding.id))
                    ),
                    schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
                    profile_id: self.external.profile_id().to_string(),
                    series_id: series_id.to_string(),
                    finding_id: finding.id.clone(),
                    round_id: round_id.clone(),
                    participant_id: participant_id.clone(),
                    status: PresentationStatus::Presented,
                    created_at: now,
                    record_digest: String::new(),
                };
                record.seal();
                presentations.push(record);
            }
            for participant_id in &delivery_failed {
                let mut record = FindingPresentationRecord {
                    id: format!(
                        "fpres:{}",
                        short_hash(&format!(
                            "{round_id}:{}:{participant_id}:failed",
                            finding.id
                        ))
                    ),
                    schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
                    profile_id: self.external.profile_id().to_string(),
                    series_id: series_id.to_string(),
                    finding_id: finding.id.clone(),
                    round_id: round_id.clone(),
                    participant_id: participant_id.clone(),
                    status: PresentationStatus::DeliveryFailed,
                    created_at: now,
                    record_digest: String::new(),
                };
                record.seal();
                presentations.push(record);
            }
        }

        let (updated_series, ()) = self.mutate_series(series_id, now, |current| {
            current.current_round_id = Some(round_id.clone());
            current.current_round_number = next_number;
            current.latest_snapshot_id = Some(snapshot.id.clone());
            current.latest_snapshot_version = snapshot.version;
            Ok(())
        })?;
        let save_link = self.store.database().write(|transaction| {
            self.save_series_round_link_tx(transaction, &link)?;
            for presentation in &presentations {
                self.save_finding_presentation_tx(transaction, presentation)?;
            }
            let started = self.make_series_event(
                series_id,
                SeriesEventKind::RoundStarted,
                &actor,
                Some(&round_id),
                None,
                &format!(
                    "round {next_number} started from snapshot {} (version {})",
                    snapshot.id, snapshot.version
                ),
                now,
            );
            self.save_series_event_tx(transaction, &started)?;
            Ok(())
        });
        if let Err(error) = save_link {
            let _ = self.cancel_round(&round_id, "owner", Some("series_link_failed"), now);
            return Err(error.into());
        }
        self.audit(
            "series:start_round",
            series_id,
            Verdict::Allowed,
            &format!(
                "round={next_number}; round_id={round_id}; snapshot={}; participants={}; delivery_failed={}",
                snapshot.id,
                available_sessions.len(),
                delivery_failed.len()
            ),
        );
        let _ = updated_series;
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "duplicate_replay": false,
            "series_id": series_id,
            "round_id": round_id,
            "round_number": next_number,
            "parent_round_id": latest_link.round_id,
            "snapshot_id": snapshot.id,
            "snapshot_version": snapshot.version,
            "new_finding_ids": new_finding_ids,
            "participants": round_receipt["participants"].clone(),
            "delivery_failed": delivery_failed,
            "automatic_inference": false,
        }))
    }

    fn series_start_round_receipt(
        &self,
        series: &ConsultationSeriesRecord,
        link: &SeriesRoundLinkRecord,
        replay: bool,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let snapshot = match link.snapshot_id.as_deref() {
            Some(id) => self.load_snapshot_record(id)?,
            None => None,
        };
        let round_receipt = self
            .owner_round_detail(&link.round_id, now)?
            .map(|detail| {
                json!({
                    "round_id": detail.summary.id,
                    "state": detail.summary.state_code,
                    "participants": detail.participants,
                })
            })
            .unwrap_or(Value::Null);
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "duplicate_replay": replay,
            "series_id": series.id,
            "round_id": link.round_id,
            "round_number": link.round_number,
            "parent_round_id": link.parent_round_id,
            "snapshot_id": link.snapshot_id,
            "snapshot_version": snapshot.as_ref().map(|record| record.version),
            "participants": round_receipt["participants"].clone(),
            "automatic_inference": false,
        }))
    }

    pub fn disclose_series_round(
        &self,
        series_id: &str,
        round_id: &str,
        actor: &str,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let actor = Self::require_series_owner(actor)?;
        let link = self
            .load_series_round_link_by_round(round_id)?
            .filter(|link| link.series_id == series_id)
            .ok_or_else(|| {
                ConversationError::new(
                    "round_not_in_series",
                    "The consultation round is not linked to this series.",
                )
            })?;
        let receipt = self.disclose_round(round_id, &actor, now)?;
        let _ = self.append_series_event(
            series_id,
            SeriesEventKind::RoundDisclosed,
            &actor,
            Some(&link.round_id),
            None,
            &format!("round {} disclosed", link.round_number),
            now,
        );
        let _ = self.mutate_series(series_id, now, |current| {
            if current.current_round_id.is_none() {
                current.current_round_id = Some(link.round_id.clone());
            }
            Ok(())
        });
        Ok(receipt)
    }

    pub fn complete_series(
        &self,
        series_id: &str,
        actor: &str,
        note: Option<&str>,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let actor = Self::require_series_owner(actor)?;
        let series = self.load_series_required(series_id)?;
        if series.state.is_terminal() {
            return Err(ConversationError::new(
                "series_closed",
                "The consultation series is already terminal.",
            ));
        }
        let links = self.load_series_round_links(series_id)?;
        if let Some(latest) = links.last()
            && let Some(detail) = self.owner_round_detail(&latest.round_id, now)?
            && detail.summary.state == RoundState::Open
        {
            return Err(ConversationError::new(
                "round_still_open",
                "The current round must be disclosed, closed, cancelled or expired before completing the series.",
            ));
        }
        let note = Self::validate_series_optional_text(note, "note", 500)?;
        let (updated, ()) = self.mutate_series(series_id, now, |current| {
            if current.state.is_terminal() {
                return Err(ConversationError::new(
                    "series_closed",
                    "The consultation series is already terminal.",
                ));
            }
            current.state = SeriesState::Completed;
            current.completed_at = Some(now);
            current.cancel_reason = None;
            Ok(())
        })?;
        let _ = self.append_series_event(
            series_id,
            SeriesEventKind::SeriesCompleted,
            &actor,
            None,
            None,
            note.as_deref().unwrap_or("series completed"),
            now,
        );
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "series_id": updated.id,
            "state": updated.state.code(),
            "completed_at": updated.completed_at,
            "note": note,
            "automatic_inference": false,
        }))
    }

    pub fn cancel_series(
        &self,
        series_id: &str,
        actor: &str,
        reason: Option<&str>,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let actor = Self::require_series_owner(actor)?;
        let series = self.load_series_required(series_id)?;
        if series.state.is_terminal() {
            return Err(ConversationError::new(
                "series_closed",
                "The consultation series is already terminal.",
            ));
        }
        let reason = Self::validate_series_optional_text(reason, "reason", 500)?;
        let links = self.load_series_round_links(series_id)?;
        for link in links.iter().rev() {
            if let Some(detail) = self.owner_round_detail(&link.round_id, now)?
                && detail.summary.state == RoundState::Open
            {
                let _ = self.cancel_round(&link.round_id, &actor, Some("series_cancelled"), now)?;
            }
        }
        let (updated, ()) = self.mutate_series(series_id, now, |current| {
            if current.state.is_terminal() {
                return Err(ConversationError::new(
                    "series_closed",
                    "The consultation series is already terminal.",
                ));
            }
            current.state = SeriesState::Cancelled;
            current.cancel_reason = reason.clone();
            Ok(())
        })?;
        let _ = self.append_series_event(
            series_id,
            SeriesEventKind::SeriesCancelled,
            &actor,
            None,
            None,
            reason.as_deref().unwrap_or("series cancelled"),
            now,
        );
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "series_id": updated.id,
            "state": updated.state.code(),
            "cancel_reason": updated.cancel_reason,
            "intellectual_outcome": Value::Null,
            "automatic_inference": false,
        }))
    }

    pub fn owner_withdraw_series_participant(
        &self,
        series_id: &str,
        participant_agent_id: &str,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let series = self.load_series_required(series_id)?;
        if series.state.is_terminal() {
            return Err(ConversationError::new(
                "series_closed",
                "The consultation series is already terminal.",
            ));
        }
        let participant_id =
            Self::validate_identity_text(participant_agent_id, "participant_agent_id")?;
        let participants = self.load_series_participants(series_id)?;
        let mut target = participants
            .into_iter()
            .find(|participant| participant.participant_agent_id == participant_id)
            .ok_or_else(|| {
                ConversationError::new(
                    "participant_not_found",
                    "The participant is not a member of this series.",
                )
            })?;
        if target.state == SeriesParticipantState::Withdrawn {
            return Ok(json!({
                "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
                "ok": true,
                "series_id": series_id,
                "participant_agent_id": target.participant_agent_id,
                "state": target.state.code(),
                "duplicate_replay": true,
            }));
        }
        target.state = SeriesParticipantState::Withdrawn;
        target.withdrawn_at = Some(now);
        target.seal();
        self.store.database().write(|transaction| {
            self.save_series_participant_tx(transaction, &target)?;
            Ok(())
        })?;
        let _ = self.append_series_event(
            series_id,
            SeriesEventKind::ParticipantWithdrawn,
            &target.participant_agent_id,
            None,
            None,
            "participant withdrawn from continuing rounds",
            now,
        );
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "series_id": series_id,
            "participant_agent_id": target.participant_agent_id,
            "state": target.state.code(),
            "withdrawn_at": target.withdrawn_at,
            "duplicate_replay": false,
            "automatic_inference": false,
        }))
    }
}

impl AgentConsultationService {
    // ------------------------------------------------------------------ finding persistence

    fn load_findings(&self, series_id: &str) -> Result<Vec<FindingRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_findings WHERE series_id = ?1 \
                     ORDER BY created_at ASC, id ASC LIMIT 512",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([series_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut findings = Vec::new();
        for json in rows {
            let record: FindingRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new("storage_corrupt", "Consultation finding record is invalid.")
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                return Err(ConversationError::new(
                    "storage_corrupt",
                    "Consultation finding digest or profile mismatch.",
                ));
            }
            findings.push(record);
        }
        Ok(findings)
    }

    fn load_finding(
        &self,
        series_id: &str,
        finding_id: &str,
    ) -> Result<Option<FindingRecord>, ConversationError> {
        let findings = self.load_findings(series_id)?;
        Ok(findings
            .into_iter()
            .find(|finding| finding.id == finding_id))
    }

    fn load_finding_by_idempotency(
        &self,
        series_id: &str,
        participant_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<FindingRecord>, ConversationError> {
        use rusqlite::OptionalExtension;
        let json: Option<String> = self.store.database().read(|connection| {
            connection
                .query_row(
                    "SELECT record_json FROM consultation_findings \
                     WHERE series_id = ?1 AND origin_participant_id = ?2 AND idempotency_key = ?3",
                    rusqlite::params![series_id, participant_id, idempotency_key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: FindingRecord = serde_json::from_str(&json).map_err(|_| {
            ConversationError::new("storage_corrupt", "Consultation finding record is invalid.")
        })?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Consultation finding digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn save_finding_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &FindingRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("finding serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO consultation_findings(id, schema_version, profile_id, series_id, \
                 origin_round_id, origin_participant_id, category, status, idempotency_key, \
                 revision, created_at, updated_at, record_revision, record_digest, record_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15) \
                 ON CONFLICT(id) DO UPDATE SET category=excluded.category, \
                 status=excluded.status, revision=excluded.revision, \
                 updated_at=excluded.updated_at, record_revision=excluded.record_revision, \
                 record_digest=excluded.record_digest, record_json=excluded.record_json",
                rusqlite::params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.series_id,
                    record.origin_round_id,
                    record.origin_participant_id,
                    record.category.code(),
                    record.status.code(),
                    record.idempotency_key,
                    record.revision as i64,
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

    fn load_finding_revisions(
        &self,
        finding_id: &str,
    ) -> Result<Vec<FindingRevisionRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_finding_revisions \
                     WHERE finding_id = ?1 ORDER BY revision ASC, id ASC LIMIT 32",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([finding_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut revisions = Vec::new();
        for json in rows {
            let record: FindingRevisionRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new(
                    "storage_corrupt",
                    "Consultation finding revision record is invalid.",
                )
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                return Err(ConversationError::new(
                    "storage_corrupt",
                    "Consultation finding revision digest or profile mismatch.",
                ));
            }
            revisions.push(record);
        }
        Ok(revisions)
    }

    fn save_finding_revision_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &FindingRevisionRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("finding revision serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO consultation_finding_revisions(id, schema_version, profile_id, \
                 series_id, finding_id, revision, idempotency_key, created_at, record_digest, \
                 record_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                rusqlite::params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.series_id,
                    record.finding_id,
                    record.revision as i64,
                    record.idempotency_key,
                    record.created_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    fn load_finding_relations(
        &self,
        series_id: &str,
    ) -> Result<Vec<FindingRelationRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_finding_relations WHERE series_id = ?1 \
                     ORDER BY created_at ASC, id ASC LIMIT 1024",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([series_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut relations = Vec::new();
        for json in rows {
            let record: FindingRelationRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new(
                    "storage_corrupt",
                    "Consultation finding relation record is invalid.",
                )
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                return Err(ConversationError::new(
                    "storage_corrupt",
                    "Consultation finding relation digest or profile mismatch.",
                ));
            }
            relations.push(record);
        }
        Ok(relations)
    }

    fn save_finding_relation_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &FindingRelationRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("finding relation serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO consultation_finding_relations(id, schema_version, profile_id, \
                 series_id, from_finding_id, to_finding_id, relation, idempotency_key, created_at, \
                 record_digest, record_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                rusqlite::params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.series_id,
                    record.from_finding_id,
                    record.to_finding_id,
                    record.relation.code(),
                    record.idempotency_key,
                    record.created_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    fn load_finding_reviews(
        &self,
        series_id: &str,
    ) -> Result<Vec<FindingReviewRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_finding_reviews WHERE series_id = ?1 \
                     ORDER BY created_at ASC, id ASC LIMIT 2048",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([series_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut reviews = Vec::new();
        for json in rows {
            let record: FindingReviewRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new(
                    "storage_corrupt",
                    "Consultation finding review record is invalid.",
                )
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                return Err(ConversationError::new(
                    "storage_corrupt",
                    "Consultation finding review digest or profile mismatch.",
                ));
            }
            reviews.push(record);
        }
        Ok(reviews)
    }

    fn save_finding_review_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &FindingReviewRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("finding review serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO consultation_finding_reviews(id, schema_version, profile_id, series_id, \
                 finding_id, round_id, participant_id, outcome, idempotency_key, created_at, \
                 record_digest, record_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                rusqlite::params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.series_id,
                    record.finding_id,
                    record.round_id,
                    record.participant_id,
                    record.outcome.code(),
                    record.idempotency_key,
                    record.created_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    fn load_finding_presentations(
        &self,
        series_id: &str,
    ) -> Result<Vec<FindingPresentationRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_finding_presentations \
                     WHERE series_id = ?1 ORDER BY created_at ASC, id ASC LIMIT 4096",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([series_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut presentations = Vec::new();
        for json in rows {
            let record: FindingPresentationRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new(
                    "storage_corrupt",
                    "Consultation finding presentation record is invalid.",
                )
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                return Err(ConversationError::new(
                    "storage_corrupt",
                    "Consultation finding presentation digest or profile mismatch.",
                ));
            }
            presentations.push(record);
        }
        Ok(presentations)
    }

    fn save_finding_presentation_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &FindingPresentationRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord(
                "finding presentation serialize".into(),
            )
        })?;
        transaction
            .execute(
                "INSERT OR IGNORE INTO consultation_finding_presentations(id, schema_version, \
                 profile_id, series_id, finding_id, round_id, participant_id, status, created_at, \
                 record_digest, record_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                rusqlite::params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.series_id,
                    record.finding_id,
                    record.round_id,
                    record.participant_id,
                    record.status.code(),
                    record.created_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    fn load_position_evolutions(
        &self,
        series_id: &str,
    ) -> Result<Vec<PositionEvolutionRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_position_evolutions \
                     WHERE series_id = ?1 ORDER BY created_at ASC, id ASC LIMIT 512",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([series_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut positions = Vec::new();
        for json in rows {
            let record: PositionEvolutionRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new(
                    "storage_corrupt",
                    "Consultation position evolution record is invalid.",
                )
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                return Err(ConversationError::new(
                    "storage_corrupt",
                    "Consultation position evolution digest or profile mismatch.",
                ));
            }
            positions.push(record);
        }
        Ok(positions)
    }

    fn save_position_evolution_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &PositionEvolutionRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("position evolution serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO consultation_position_evolutions(id, schema_version, profile_id, \
                 series_id, round_id, participant_id, evolution, idempotency_key, created_at, \
                 record_digest, record_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                rusqlite::params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.series_id,
                    record.round_id,
                    record.participant_id,
                    record.evolution.code(),
                    record.idempotency_key,
                    record.created_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    fn load_structured_results(
        &self,
        series_id: &str,
    ) -> Result<Vec<StructuredResultRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_structured_results \
                     WHERE series_id = ?1 ORDER BY created_at ASC, id ASC LIMIT 512",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([series_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut results = Vec::new();
        for json in rows {
            let record: StructuredResultRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new(
                    "storage_corrupt",
                    "Consultation structured result record is invalid.",
                )
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                return Err(ConversationError::new(
                    "storage_corrupt",
                    "Consultation structured result digest or profile mismatch.",
                ));
            }
            results.push(record);
        }
        Ok(results)
    }

    fn load_structured_result_for_round_participant(
        &self,
        round_id: &str,
        participant_id: &str,
    ) -> Result<Option<StructuredResultRecord>, ConversationError> {
        use rusqlite::OptionalExtension;
        let json: Option<String> = self.store.database().read(|connection| {
            connection
                .query_row(
                    "SELECT record_json FROM consultation_structured_results \
                     WHERE round_id = ?1 AND participant_id = ?2",
                    rusqlite::params![round_id, participant_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: StructuredResultRecord = serde_json::from_str(&json).map_err(|_| {
            ConversationError::new(
                "storage_corrupt",
                "Consultation structured result record is invalid.",
            )
        })?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Consultation structured result digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn save_structured_result_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &StructuredResultRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("structured result serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO consultation_structured_results(id, schema_version, profile_id, \
                 series_id, round_id, participant_id, idempotency_key, created_at, record_digest, \
                 record_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                rusqlite::params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.series_id,
                    record.round_id,
                    record.participant_id,
                    record.idempotency_key,
                    record.created_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    fn load_snapshot_record(
        &self,
        snapshot_id: &str,
    ) -> Result<Option<SeriesSnapshotRecord>, ConversationError> {
        use rusqlite::OptionalExtension;
        let json: Option<String> = self.store.database().read(|connection| {
            connection
                .query_row(
                    "SELECT record_json FROM consultation_series_snapshots WHERE id = ?1",
                    [snapshot_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: SeriesSnapshotRecord = serde_json::from_str(&json).map_err(|_| {
            ConversationError::new(
                "storage_corrupt",
                "Consultation snapshot record is invalid.",
            )
        })?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Consultation snapshot digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn load_snapshots(
        &self,
        series_id: &str,
    ) -> Result<Vec<SeriesSnapshotRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_series_snapshots WHERE series_id = ?1 \
                     ORDER BY version ASC, id ASC LIMIT 128",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([series_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut snapshots = Vec::new();
        for json in rows {
            let record: SeriesSnapshotRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new(
                    "storage_corrupt",
                    "Consultation snapshot record is invalid.",
                )
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                return Err(ConversationError::new(
                    "storage_corrupt",
                    "Consultation snapshot digest or profile mismatch.",
                ));
            }
            snapshots.push(record);
        }
        Ok(snapshots)
    }

    fn save_snapshot_record(&self, record: &SeriesSnapshotRecord) -> Result<(), ConversationError> {
        let json = serde_json::to_string(record).map_err(|_| {
            ConversationError::new("storage_corrupt", "Consultation snapshot serialize failed.")
        })?;
        if json.len() > MAX_SERIES_SNAPSHOT_BYTES {
            return Err(ConversationError::new(
                "snapshot_too_large",
                format!(
                    "The shared knowledge snapshot exceeds {MAX_SERIES_SNAPSHOT_BYTES} bytes; retrieve bounded pages instead of truncating minority findings."
                ),
            ));
        }
        self.store.database().write(|transaction| {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO consultation_series_snapshots(id, schema_version, \
                     profile_id, series_id, version, created_at, record_digest, record_json) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    rusqlite::params![
                        record.id,
                        record.schema_version as i64,
                        record.profile_id,
                        record.series_id,
                        record.version as i64,
                        record.created_at,
                        record.record_digest,
                        json,
                    ],
                )
                .map_err(crate::session_store::map_sql_error)?;
            Ok(())
        })?;
        Ok(())
    }

    // ------------------------------------------------------------------ view helpers

    fn finding_view(
        &self,
        record: &FindingRecord,
        revisions: &[FindingRevisionRecord],
        relations: &[FindingRelationRecord],
        reviews: &[FindingReviewRecord],
        participants: &[SeriesParticipantRecord],
    ) -> FindingView {
        let continuing: Vec<&SeriesParticipantRecord> = participants
            .iter()
            .filter(|participant| participant.state == SeriesParticipantState::Active)
            .collect();
        let finding_reviews: Vec<FindingReviewView> = reviews
            .iter()
            .filter(|review| review.finding_id == record.id)
            .map(Self::review_view)
            .collect();
        let latest_by_participant: BTreeMap<String, ReviewOutcome> = {
            let mut map = BTreeMap::new();
            for review in &finding_reviews {
                map.insert(review.participant_id.clone(), review.outcome);
            }
            map
        };
        let review_coverage = continuing
            .iter()
            .filter(|participant| {
                latest_by_participant
                    .get(&participant.participant_agent_id)
                    .is_some_and(|outcome| {
                        !matches!(
                            outcome,
                            ReviewOutcome::DeclinedToReview | ReviewOutcome::NotYetReviewed
                        )
                    })
            })
            .count() as u32;
        let continuing_count = continuing.len() as u32;
        let review_state = if record.status == FindingStatus::Withdrawn {
            "withdrawn"
        } else if latest_by_participant
            .values()
            .any(|outcome| *outcome == ReviewOutcome::Disputes)
        {
            "disputed"
        } else if latest_by_participant
            .values()
            .any(|outcome| *outcome == ReviewOutcome::RequiresAdditionalEvidence)
        {
            "needs_evidence"
        } else if review_coverage == 0 {
            "unreviewed"
        } else if review_coverage < continuing_count {
            "partially_reviewed"
        } else if latest_by_participant
            .values()
            .any(|outcome| outcome.is_inconclusive())
        {
            "inconclusive"
        } else {
            "reviewed_by_all"
        };
        let review_state_key = match review_state {
            "withdrawn" => "workplace.series.finding_review_state.withdrawn",
            "disputed" => "workplace.series.finding_review_state.disputed",
            "needs_evidence" => "workplace.series.finding_review_state.needs_evidence",
            "unreviewed" => "workplace.series.finding_review_state.unreviewed",
            "partially_reviewed" => "workplace.series.finding_review_state.partially_reviewed",
            "inconclusive" => "workplace.series.finding_review_state.inconclusive",
            _ => "workplace.series.finding_review_state.reviewed_by_all",
        };
        FindingView {
            id: record.id.clone(),
            series_id: record.series_id.clone(),
            origin_round_id: record.origin_round_id.clone(),
            origin_participant_id: record.origin_participant_id.clone(),
            origin_kind: record.origin_kind,
            category: record.category,
            category_code: record.category.code().to_string(),
            category_key: record.category.label_key().to_string(),
            status: record.status,
            status_code: record.status.code().to_string(),
            status_key: record.status.label_key().to_string(),
            description: record.description.clone(),
            evidence_refs: record.evidence_refs.clone(),
            related_finding_ids: record.related_finding_ids.clone(),
            related_contradictions: record.related_contradictions.clone(),
            revision: record.revision,
            revisions: revisions
                .iter()
                .map(|revision| FindingRevisionView {
                    revision: revision.revision,
                    category: revision.category,
                    category_code: revision.category.code().to_string(),
                    category_key: revision.category.label_key().to_string(),
                    description: revision.description.clone(),
                    evidence_refs: revision.evidence_refs.clone(),
                    revised_by: revision.revised_by.clone(),
                    created_at: revision.created_at,
                })
                .collect(),
            relations: relations
                .iter()
                .filter(|relation| {
                    relation.from_finding_id == record.id || relation.to_finding_id == record.id
                })
                .map(|relation| FindingRelationView {
                    id: relation.id.clone(),
                    from_finding_id: relation.from_finding_id.clone(),
                    to_finding_id: relation.to_finding_id.clone(),
                    relation: relation.relation,
                    relation_code: relation.relation.code().to_string(),
                    relation_key: relation.relation.label_key().to_string(),
                    created_by: relation.created_by.clone(),
                    created_at: relation.created_at,
                })
                .collect(),
            reviews: finding_reviews,
            review_state: review_state.to_string(),
            review_state_key: review_state_key.to_string(),
            review_coverage,
            continuing_participants: continuing_count,
            created_at: record.created_at,
            updated_at: record.updated_at,
            content_trust: "data_only".to_string(),
        }
    }

    fn review_view(record: &FindingReviewRecord) -> FindingReviewView {
        FindingReviewView {
            id: record.id.clone(),
            finding_id: record.finding_id.clone(),
            round_id: record.round_id.clone(),
            participant_id: record.participant_id.clone(),
            participant_kind: record.participant_kind,
            outcome: record.outcome,
            outcome_code: record.outcome.code().to_string(),
            outcome_key: record.outcome.label_key().to_string(),
            explanation: record.explanation.clone(),
            evidence_refs: record.evidence_refs.clone(),
            created_at: record.created_at,
            content_trust: "data_only".to_string(),
        }
    }

    fn position_view(record: &PositionEvolutionRecord) -> PositionEvolutionView {
        PositionEvolutionView {
            id: record.id.clone(),
            series_id: record.series_id.clone(),
            round_id: record.round_id.clone(),
            participant_id: record.participant_id.clone(),
            participant_kind: record.participant_kind,
            evolution: record.evolution,
            evolution_code: record.evolution.code().to_string(),
            evolution_key: record.evolution.label_key().to_string(),
            previous_position: record.previous_position.clone(),
            current_position: record.current_position.clone(),
            explanation: record.explanation.clone(),
            influencing_finding_ids: record.influencing_finding_ids.clone(),
            created_at: record.created_at,
        }
    }

    fn structured_view(record: &StructuredResultRecord) -> StructuredResultView {
        StructuredResultView {
            id: record.id.clone(),
            series_id: record.series_id.clone(),
            round_id: record.round_id.clone(),
            participant_id: record.participant_id.clone(),
            participant_kind: record.participant_kind,
            conclusion: record.conclusion.clone(),
            supporting_explanation: record.supporting_explanation.clone(),
            findings: record.findings.clone(),
            evidence_refs: record.evidence_refs.clone(),
            contradictions: record.contradictions.clone(),
            missing_information: record.missing_information.clone(),
            alternative_hypotheses: record.alternative_hypotheses.clone(),
            questions: record.questions.clone(),
            uncertainty: record.uncertainty.clone(),
            created_at: record.created_at,
            content_trust: "data_only".to_string(),
        }
    }

    fn review_matrix_rows(
        findings: &[FindingView],
        participants: &[SeriesParticipantRecord],
        presentations: &[FindingPresentationRecord],
    ) -> Vec<ReviewMatrixRow> {
        let mut participants_sorted: Vec<&SeriesParticipantRecord> = participants.iter().collect();
        participants_sorted.sort_by(|a, b| a.participant_agent_id.cmp(&b.participant_agent_id));
        let mut rows = Vec::new();
        for finding in findings {
            let mut cells = Vec::new();
            for participant in &participants_sorted {
                let review = finding
                    .reviews
                    .iter()
                    .filter(|review| review.participant_id == participant.participant_agent_id)
                    .max_by(|a, b| {
                        a.created_at
                            .cmp(&b.created_at)
                            .then_with(|| a.id.cmp(&b.id))
                    });
                let presentation = presentations
                    .iter()
                    .filter(|presentation| {
                        presentation.finding_id == finding.id
                            && presentation.participant_id == participant.participant_agent_id
                    })
                    .max_by(|a, b| {
                        a.created_at
                            .cmp(&b.created_at)
                            .then_with(|| a.id.cmp(&b.id))
                    });
                let presentation_status = presentation.map(|value| value.status.code().to_string());
                let (
                    outcome,
                    outcome_code,
                    outcome_key,
                    review_id,
                    reviewed,
                    inconclusive,
                    declined,
                ) = match review {
                    Some(review) => (
                        review.outcome,
                        review.outcome_code.clone(),
                        review.outcome_key.clone(),
                        Some(review.id.clone()),
                        !matches!(
                            review.outcome,
                            ReviewOutcome::DeclinedToReview | ReviewOutcome::Withdrawn
                        ),
                        review.outcome.is_inconclusive(),
                        review.outcome == ReviewOutcome::DeclinedToReview,
                    ),
                    None => (
                        ReviewOutcome::NotYetReviewed,
                        ReviewOutcome::NotYetReviewed.code().to_string(),
                        ReviewOutcome::NotYetReviewed.label_key().to_string(),
                        None,
                        false,
                        false,
                        false,
                    ),
                };
                let delivery_failed = presentation_status.as_deref() == Some("delivery_failed");
                let not_yet_reviewed = review.is_none();
                cells.push(ReviewMatrixCell {
                    participant_id: participant.participant_agent_id.clone(),
                    participant_kind: participant.kind,
                    participant_state: participant.state.code().to_string(),
                    presentation_status,
                    outcome_code,
                    outcome_key,
                    review_id,
                    reviewed,
                    inconclusive,
                    declined,
                    delivery_failed,
                    not_yet_reviewed,
                });
                let _ = outcome;
            }
            rows.push(ReviewMatrixRow {
                finding_id: finding.id.clone(),
                cells,
            });
        }
        rows
    }
}

impl AgentConsultationService {
    fn register_finding_inner(
        &self,
        series_id: &str,
        actor_id: &str,
        actor_kind: RoundActorKind,
        request: RegisterFindingRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let series = self.load_series_required(series_id)?;
        if series.state.is_terminal() {
            return Err(ConversationError::new(
                "series_closed",
                "The consultation series is not active.",
            ));
        }
        let origin_round_id =
            Self::validate_identity_text(&request.origin_round_id, "origin_round_id")?;
        let link = self
            .load_series_round_link_by_round(&origin_round_id)?
            .filter(|link| link.series_id == series_id)
            .ok_or_else(|| {
                ConversationError::new(
                    "round_not_in_series",
                    "The origin round is not linked to this series.",
                )
            })?;
        let detail = self
            .owner_round_detail(&link.round_id, now)?
            .ok_or_else(|| {
                ConversationError::new("round_not_found", "The consultation round was not found.")
            })?;
        if !detail.summary.disclosed {
            return Err(ConversationError::new(
                "round_not_disclosed",
                "Findings can only be registered after the originating round is disclosed.",
            ));
        }
        let description = Self::validate_series_finding_text(&request.description, "description")?;
        let evidence_refs = Self::validate_series_refs(&request.evidence_refs, "evidence")?;
        let related_finding_ids = Self::validate_series_items(
            &request.related_finding_ids,
            "related_finding_ids",
            MAX_SERIES_REFS,
            MAX_MESSAGE_REF_CHARS,
        )?;
        let related_contradictions = Self::validate_series_items(
            &request.related_contradictions,
            "related_contradictions",
            MAX_SERIES_REFS,
            MAX_MESSAGE_REF_CHARS,
        )?;
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let digest = crate::durable_tasks::compute_digest(&json!({
            "kind": "finding_register",
            "series_id": series_id,
            "origin_round_id": origin_round_id,
            "category": request.category.code(),
            "description": description,
            "evidence_refs": evidence_refs,
            "related_finding_ids": related_finding_ids,
            "related_contradictions": related_contradictions,
        }));
        if let Some(existing) =
            self.load_finding_by_idempotency(series_id, actor_id, &idempotency_key)?
        {
            let existing_digest = crate::durable_tasks::compute_digest(&json!({
                "kind": "finding_register",
                "series_id": series_id,
                "origin_round_id": existing.origin_round_id,
                "category": existing.category.code(),
                "description": existing.description,
                "evidence_refs": existing.evidence_refs,
                "related_finding_ids": existing.related_finding_ids,
                "related_contradictions": existing.related_contradictions,
            }));
            if existing_digest == digest {
                return Ok(json!({
                    "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
                    "ok": true,
                    "duplicate_replay": true,
                    "series_id": series_id,
                    "finding_id": existing.id,
                    "revision": existing.revision,
                    "category": existing.category.code(),
                    "status": existing.status.code(),
                    "automatic_inference": false,
                }));
            }
            return Err(ConversationError::new(
                "idempotency_conflict",
                "The idempotency key was already used for a different finding.",
            ));
        }
        let findings = self.load_findings(series_id)?;
        if findings.len() as u32 >= series.limits.max_findings {
            return Err(ConversationError::new(
                "series_finding_limit_reached",
                format!(
                    "The consultation series reached its limit of {} findings.",
                    series.limits.max_findings
                ),
            ));
        }
        let own_count = findings
            .iter()
            .filter(|finding| finding.origin_participant_id == actor_id)
            .count() as u32;
        if own_count >= series.limits.max_findings_per_participant {
            return Err(ConversationError::new(
                "participant_finding_limit_reached",
                "The participant reached the finding limit for this series.",
            ));
        }
        for related in &related_finding_ids {
            if !findings.iter().any(|finding| finding.id == *related) {
                return Err(ConversationError::new(
                    "related_finding_not_found",
                    "A related finding was not found in this series.",
                ));
            }
        }
        for contradiction in &related_contradictions {
            let Some(target) = findings.iter().find(|finding| finding.id == *contradiction) else {
                return Err(ConversationError::new(
                    "related_contradiction_not_found",
                    "A related contradiction was not found in this series.",
                ));
            };
            if target.category != FindingCategory::Contradiction {
                return Err(ConversationError::new(
                    "invalid_arguments",
                    "related_contradictions must reference findings of category contradiction.",
                ));
            }
        }
        let finding_id = format!(
            "finding:{}",
            short_hash(&format!("{series_id}:{actor_id}:{idempotency_key}"))
        );
        let mut finding = FindingRecord {
            id: finding_id.clone(),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            series_id: series_id.to_string(),
            origin_round_id,
            origin_participant_id: actor_id.to_string(),
            origin_kind: actor_kind,
            category: request.category,
            status: FindingStatus::Proposed,
            description: description.clone(),
            evidence_refs: evidence_refs.clone(),
            related_finding_ids,
            related_contradictions,
            revision: 1,
            idempotency_key: idempotency_key.clone(),
            created_at: now,
            updated_at: now,
            record_revision: 1,
            record_digest: String::new(),
        };
        finding.seal();
        let mut revision = FindingRevisionRecord {
            id: format!("frev:{}:1", finding_id),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            series_id: series_id.to_string(),
            finding_id: finding_id.clone(),
            revision: 1,
            category: request.category,
            description,
            evidence_refs,
            revised_by: actor_id.to_string(),
            idempotency_key: idempotency_key.clone(),
            created_at: now,
            record_digest: String::new(),
        };
        revision.seal();
        self.store.database().write(|transaction| {
            self.save_finding_tx(transaction, &finding)?;
            self.save_finding_revision_tx(transaction, &revision)?;
            let event = self.make_series_event(
                series_id,
                SeriesEventKind::FindingRegistered,
                actor_id,
                Some(&finding.origin_round_id),
                Some(&finding.id),
                &format!("finding registered ({})", finding.category.code()),
                now,
            );
            self.save_series_event_tx(transaction, &event)?;
            Ok(())
        })?;
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "duplicate_replay": false,
            "series_id": series_id,
            "finding_id": finding.id,
            "origin_round_id": finding.origin_round_id,
            "origin_participant_id": finding.origin_participant_id,
            "category": finding.category.code(),
            "status": finding.status.code(),
            "revision": finding.revision,
            "content_trust": "data_only",
            "automatic_inference": false,
        }))
    }

    fn revise_finding_inner(
        &self,
        series_id: &str,
        actor_id: &str,
        request: ReviseFindingRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let series = self.load_series_required(series_id)?;
        if series.state.is_terminal() {
            return Err(ConversationError::new(
                "series_closed",
                "The consultation series is not active.",
            ));
        }
        let finding_id = Self::validate_identity_text(&request.finding_id, "finding_id")?;
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let description = Self::validate_series_finding_text(&request.description, "description")?;
        let evidence_refs = Self::validate_series_refs(&request.evidence_refs, "evidence")?;
        let digest = crate::durable_tasks::compute_digest(&json!({
            "kind": "finding_revise",
            "series_id": series_id,
            "finding_id": finding_id,
            "category": request.category.code(),
            "description": description,
            "evidence_refs": evidence_refs,
        }));
        let Some(mut finding) = self.load_finding(series_id, &finding_id)? else {
            return Err(ConversationError::new(
                "finding_not_found",
                "The finding was not found in this series.",
            ));
        };
        if finding.origin_participant_id != actor_id {
            return Err(ConversationError::new(
                "finding_forbidden",
                "Only the originating participant may revise a finding; register a correction finding instead.",
            ));
        }
        let revisions = self.load_finding_revisions(&finding.id)?;
        if let Some(existing) = revisions
            .iter()
            .find(|revision| revision.idempotency_key == idempotency_key)
        {
            let existing_digest = crate::durable_tasks::compute_digest(&json!({
                "kind": "finding_revise",
                "series_id": series_id,
                "finding_id": finding_id,
                "category": existing.category.code(),
                "description": existing.description,
                "evidence_refs": existing.evidence_refs,
            }));
            if existing_digest == digest {
                return Ok(json!({
                    "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
                    "ok": true,
                    "duplicate_replay": true,
                    "series_id": series_id,
                    "finding_id": finding_id,
                    "revision": existing.revision,
                    "automatic_inference": false,
                }));
            }
            return Err(ConversationError::new(
                "idempotency_conflict",
                "The idempotency key was already used for a different finding revision.",
            ));
        }
        if finding.revision >= MAX_SERIES_FINDING_REVISIONS {
            return Err(ConversationError::new(
                "finding_revision_limit_reached",
                format!("A finding supports at most {MAX_SERIES_FINDING_REVISIONS} revisions."),
            ));
        }
        let next_revision = finding.revision + 1;
        finding.category = request.category;
        finding.description = description.clone();
        finding.evidence_refs = evidence_refs.clone();
        finding.revision = next_revision;
        finding.updated_at = now;
        finding.record_revision = finding.record_revision.saturating_add(1);
        finding.seal();
        let mut revision = FindingRevisionRecord {
            id: format!("frev:{finding_id}:{next_revision}"),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            series_id: series_id.to_string(),
            finding_id: finding_id.clone(),
            revision: next_revision,
            category: request.category,
            description,
            evidence_refs,
            revised_by: actor_id.to_string(),
            idempotency_key,
            created_at: now,
            record_digest: String::new(),
        };
        revision.seal();
        self.store.database().write(|transaction| {
            self.save_finding_tx(transaction, &finding)?;
            self.save_finding_revision_tx(transaction, &revision)?;
            let event = self.make_series_event(
                series_id,
                SeriesEventKind::FindingRevised,
                actor_id,
                Some(&finding.origin_round_id),
                Some(&finding.id),
                &format!("finding revised to revision {next_revision}"),
                now,
            );
            self.save_series_event_tx(transaction, &event)?;
            Ok(())
        })?;
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "duplicate_replay": false,
            "series_id": series_id,
            "finding_id": finding.id,
            "revision": next_revision,
            "category": finding.category.code(),
            "original_revision_preserved": true,
            "automatic_inference": false,
        }))
    }

    fn relate_finding_inner(
        &self,
        series_id: &str,
        actor_id: &str,
        request: RelateFindingRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let series = self.load_series_required(series_id)?;
        if series.state.is_terminal() {
            return Err(ConversationError::new(
                "series_closed",
                "The consultation series is not active.",
            ));
        }
        let from_id = Self::validate_identity_text(&request.from_finding_id, "from_finding_id")?;
        let to_id = Self::validate_identity_text(&request.to_finding_id, "to_finding_id")?;
        if from_id == to_id {
            return Err(ConversationError::new(
                "invalid_arguments",
                "A finding cannot be related to itself.",
            ));
        }
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let findings = self.load_findings(series_id)?;
        if !findings.iter().any(|finding| finding.id == from_id)
            || !findings.iter().any(|finding| finding.id == to_id)
        {
            return Err(ConversationError::new(
                "finding_not_found",
                "Both findings must belong to this series.",
            ));
        }
        let digest = crate::durable_tasks::compute_digest(&json!({
            "kind": "finding_relate",
            "series_id": series_id,
            "from": from_id,
            "to": to_id,
            "relation": request.relation.code(),
        }));
        let relations = self.load_finding_relations(series_id)?;
        if let Some(existing) = relations.iter().find(|relation| {
            relation.from_finding_id == from_id
                && relation.to_finding_id == to_id
                && relation.relation == request.relation
        }) {
            let existing_digest = crate::durable_tasks::compute_digest(&json!({
                "kind": "finding_relate",
                "series_id": series_id,
                "from": existing.from_finding_id,
                "to": existing.to_finding_id,
                "relation": existing.relation.code(),
            }));
            if existing_digest == digest {
                return Ok(json!({
                    "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
                    "ok": true,
                    "duplicate_replay": true,
                    "series_id": series_id,
                    "relation_id": existing.id,
                    "relation": existing.relation.code(),
                    "automatic_inference": false,
                }));
            }
            return Err(ConversationError::new(
                "relation_exists",
                "This finding relation already exists.",
            ));
        }
        let relation_id = format!(
            "frel:{}",
            short_hash(&format!(
                "{series_id}:{from_id}:{to_id}:{}",
                request.relation.code()
            ))
        );
        let mut relation = FindingRelationRecord {
            id: relation_id.clone(),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            series_id: series_id.to_string(),
            from_finding_id: from_id.clone(),
            to_finding_id: to_id.clone(),
            relation: request.relation,
            created_by: actor_id.to_string(),
            idempotency_key,
            created_at: now,
            record_digest: String::new(),
        };
        relation.seal();
        self.store.database().write(|transaction| {
            self.save_finding_relation_tx(transaction, &relation)?;
            let event = self.make_series_event(
                series_id,
                SeriesEventKind::RelationAdded,
                actor_id,
                None,
                Some(&from_id),
                &format!("relation {} added", request.relation.code()),
                now,
            );
            self.save_series_event_tx(transaction, &event)?;
            Ok(())
        })?;
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "duplicate_replay": false,
            "series_id": series_id,
            "relation_id": relation.id,
            "from_finding_id": from_id,
            "to_finding_id": to_id,
            "relation": request.relation.code(),
            "non_destructive": true,
            "automatic_inference": false,
        }))
    }

    fn review_finding_inner(
        &self,
        series_id: &str,
        actor_id: &str,
        actor_kind: RoundActorKind,
        request: ReviewFindingRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let series = self.load_series_required(series_id)?;
        if series.state.is_terminal() {
            return Err(ConversationError::new(
                "series_closed",
                "The consultation series is not active.",
            ));
        }
        if actor_kind == RoundActorKind::Owner && !series.owner_participates {
            return Err(ConversationError::new(
                "owner_not_participating",
                "The owner is not participating as a colleague in this series.",
            ));
        }
        let finding_id = Self::validate_identity_text(&request.finding_id, "finding_id")?;
        let round_id = Self::validate_identity_text(&request.round_id, "round_id")?;
        if request.outcome == ReviewOutcome::NotYetReviewed {
            return Err(ConversationError::new(
                "invalid_arguments",
                "not_yet_reviewed is derived state and cannot be submitted as a review outcome.",
            ));
        }
        if !ReviewOutcome::SUBMITTABLE.contains(&request.outcome) {
            return Err(ConversationError::new(
                "invalid_arguments",
                "The review outcome is not submittable.",
            ));
        }
        let link = self
            .load_series_round_link_by_round(&round_id)?
            .filter(|link| link.series_id == series_id)
            .ok_or_else(|| {
                ConversationError::new(
                    "round_not_in_series",
                    "The review round is not linked to this series.",
                )
            })?;
        let detail = self
            .owner_round_detail(&link.round_id, now)?
            .ok_or_else(|| {
                ConversationError::new("round_not_found", "The consultation round was not found.")
            })?;
        if matches!(
            detail.summary.state,
            RoundState::Cancelled | RoundState::Expired
        ) {
            return Err(ConversationError::new(
                "round_closed",
                "Findings cannot be reviewed using a cancelled or expired round.",
            ));
        }
        if self.load_finding(series_id, &finding_id)?.is_none() {
            return Err(ConversationError::new(
                "finding_not_found",
                "The finding was not found in this series.",
            ));
        }
        let explanation = Self::validate_series_optional_text(
            request.explanation.as_deref(),
            "explanation",
            1_000,
        )?;
        let evidence_refs = Self::validate_series_refs(&request.evidence_refs, "evidence")?;
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let digest = crate::durable_tasks::compute_digest(&json!({
            "kind": "finding_review",
            "series_id": series_id,
            "finding_id": finding_id,
            "round_id": round_id,
            "outcome": request.outcome.code(),
            "explanation": explanation,
            "evidence_refs": evidence_refs,
        }));
        let reviews = self.load_finding_reviews(series_id)?;
        if let Some(existing) = reviews.iter().find(|review| {
            review.finding_id == finding_id
                && review.participant_id == actor_id
                && review.idempotency_key == idempotency_key
        }) {
            let existing_digest = crate::durable_tasks::compute_digest(&json!({
                "kind": "finding_review",
                "series_id": series_id,
                "finding_id": existing.finding_id,
                "round_id": existing.round_id,
                "outcome": existing.outcome.code(),
                "explanation": existing.explanation,
                "evidence_refs": existing.evidence_refs,
            }));
            if existing_digest == digest {
                return Ok(json!({
                    "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
                    "ok": true,
                    "duplicate_replay": true,
                    "series_id": series_id,
                    "finding_id": finding_id,
                    "review_id": existing.id,
                    "outcome": existing.outcome.code(),
                    "automatic_inference": false,
                }));
            }
            return Err(ConversationError::new(
                "idempotency_conflict",
                "The idempotency key was already used for a different finding review.",
            ));
        }
        let review_id = format!(
            "frevw:{}",
            short_hash(&format!("{finding_id}:{actor_id}:{idempotency_key}"))
        );
        let mut review = FindingReviewRecord {
            id: review_id.clone(),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            series_id: series_id.to_string(),
            finding_id: finding_id.clone(),
            round_id,
            participant_id: actor_id.to_string(),
            participant_kind: actor_kind,
            outcome: request.outcome,
            explanation,
            evidence_refs,
            idempotency_key,
            created_at: now,
            record_digest: String::new(),
        };
        review.seal();
        self.store.database().write(|transaction| {
            self.save_finding_review_tx(transaction, &review)?;
            let event = self.make_series_event(
                series_id,
                SeriesEventKind::FindingReviewed,
                actor_id,
                Some(&review.round_id),
                Some(&finding_id),
                &format!("finding reviewed: {}", review.outcome.code()),
                now,
            );
            self.save_series_event_tx(transaction, &event)?;
            Ok(())
        })?;
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "duplicate_replay": false,
            "series_id": series_id,
            "finding_id": finding_id,
            "review_id": review.id,
            "participant_id": actor_id,
            "outcome": review.outcome.code(),
            "outcome_key": review.outcome.label_key(),
            "inconclusive": review.outcome.is_inconclusive(),
            "declined": review.outcome == ReviewOutcome::DeclinedToReview,
            "sealed_until_disclosure": !detail.summary.disclosed,
            "silence_is_not_agreement": true,
            "content_trust": "data_only",
            "automatic_inference": false,
        }))
    }

    fn record_position_inner(
        &self,
        series_id: &str,
        actor_id: &str,
        actor_kind: RoundActorKind,
        request: RecordPositionRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let series = self.load_series_required(series_id)?;
        if series.state.is_terminal() {
            return Err(ConversationError::new(
                "series_closed",
                "The consultation series is not active.",
            ));
        }
        if actor_kind == RoundActorKind::Owner && !series.owner_participates {
            return Err(ConversationError::new(
                "owner_not_participating",
                "The owner is not participating as a colleague in this series.",
            ));
        }
        let round_id = Self::validate_identity_text(&request.round_id, "round_id")?;
        let link = self
            .load_series_round_link_by_round(&round_id)?
            .filter(|link| link.series_id == series_id)
            .ok_or_else(|| {
                ConversationError::new(
                    "round_not_in_series",
                    "The position round is not linked to this series.",
                )
            })?;
        let detail = self
            .owner_round_detail(&link.round_id, now)?
            .ok_or_else(|| {
                ConversationError::new("round_not_found", "The consultation round was not found.")
            })?;
        if !detail.summary.disclosed {
            return Err(ConversationError::new(
                "round_not_disclosed",
                "Position evolution can only be recorded for a disclosed round.",
            ));
        }
        let explanation = Self::validate_series_optional_text(
            request.explanation.as_deref(),
            "explanation",
            1_000,
        )?;
        let previous_position = Self::validate_series_optional_text(
            request.previous_position.as_deref(),
            "previous_position",
            MAX_ROUND_POSITION_CHARS,
        )?;
        let current_position = Self::validate_series_optional_text(
            request.current_position.as_deref(),
            "current_position",
            MAX_ROUND_POSITION_CHARS,
        )?;
        let influencing_finding_ids = Self::validate_series_items(
            &request.influencing_finding_ids,
            "influencing_finding_ids",
            MAX_SERIES_REFS,
            MAX_MESSAGE_REF_CHARS,
        )?;
        let findings = self.load_findings(series_id)?;
        for finding_id in &influencing_finding_ids {
            if !findings.iter().any(|finding| finding.id == *finding_id) {
                return Err(ConversationError::new(
                    "related_finding_not_found",
                    "An influencing finding was not found in this series.",
                ));
            }
        }
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let existing_positions = self.load_position_evolutions(series_id)?;
        let previous_position = match previous_position {
            Some(value) => Some(value),
            None => self.latest_position_before_round(series_id, &link, actor_id, now)?,
        };
        let current_position = match current_position {
            Some(value) => Some(value),
            None => detail
                .responses
                .iter()
                .filter(|response| response.participant_agent_id == actor_id)
                .max_by(|a, b| {
                    a.created_at
                        .cmp(&b.created_at)
                        .then_with(|| a.id.cmp(&b.id))
                })
                .and_then(|response| response.position.clone()),
        };
        let digest = crate::durable_tasks::compute_digest(&json!({
            "kind": "position_record",
            "series_id": series_id,
            "round_id": round_id,
            "participant_id": actor_id,
            "evolution": request.evolution.code(),
            "previous_position": previous_position,
            "current_position": current_position,
            "explanation": explanation,
            "influencing_finding_ids": influencing_finding_ids,
        }));
        if let Some(existing) = existing_positions
            .iter()
            .find(|position| position.round_id == round_id && position.participant_id == actor_id)
        {
            let existing_digest = crate::durable_tasks::compute_digest(&json!({
                "kind": "position_record",
                "series_id": series_id,
                "round_id": existing.round_id,
                "participant_id": existing.participant_id,
                "evolution": existing.evolution.code(),
                "previous_position": existing.previous_position,
                "current_position": existing.current_position,
                "explanation": existing.explanation,
                "influencing_finding_ids": existing.influencing_finding_ids,
            }));
            if existing.idempotency_key == idempotency_key && existing_digest == digest {
                return Ok(json!({
                    "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
                    "ok": true,
                    "duplicate_replay": true,
                    "series_id": series_id,
                    "position_id": existing.id,
                    "evolution": existing.evolution.code(),
                    "history_preserved": true,
                    "automatic_inference": false,
                }));
            }
            return Err(ConversationError::new(
                "position_already_recorded",
                "This participant already recorded a position evolution for this round; historical positions are not overwritten.",
            ));
        }
        let position_id = format!(
            "pos:{}",
            short_hash(&format!("{series_id}:{round_id}:{actor_id}"))
        );
        let mut position = PositionEvolutionRecord {
            id: position_id.clone(),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            series_id: series_id.to_string(),
            round_id: round_id.clone(),
            participant_id: actor_id.to_string(),
            participant_kind: actor_kind,
            evolution: request.evolution,
            previous_position,
            current_position,
            explanation,
            influencing_finding_ids,
            idempotency_key,
            created_at: now,
            record_digest: String::new(),
        };
        position.seal();
        self.store.database().write(|transaction| {
            self.save_position_evolution_tx(transaction, &position)?;
            let event = self.make_series_event(
                series_id,
                SeriesEventKind::PositionRecorded,
                actor_id,
                Some(&round_id),
                None,
                &format!("position evolution recorded: {}", position.evolution.code()),
                now,
            );
            self.save_series_event_tx(transaction, &event)?;
            Ok(())
        })?;
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "duplicate_replay": false,
            "series_id": series_id,
            "position_id": position.id,
            "round_id": round_id,
            "participant_id": actor_id,
            "evolution": position.evolution.code(),
            "previous_position": position.previous_position,
            "current_position": position.current_position,
            "history_preserved": true,
            "rankings_introduced": false,
            "automatic_inference": false,
        }))
    }

    fn latest_position_before_round(
        &self,
        series_id: &str,
        current_link: &SeriesRoundLinkRecord,
        participant_id: &str,
        now: i64,
    ) -> Result<Option<String>, ConversationError> {
        let links = self.load_series_round_links(series_id)?;
        for link in links.iter().rev() {
            if link.round_number >= current_link.round_number {
                continue;
            }
            let Some(detail) = self.owner_round_detail(&link.round_id, now)? else {
                continue;
            };
            if !detail.summary.disclosed {
                continue;
            }
            if let Some(response) = detail
                .responses
                .iter()
                .filter(|response| {
                    response.participant_agent_id == participant_id && response.position.is_some()
                })
                .max_by(|a, b| {
                    a.created_at
                        .cmp(&b.created_at)
                        .then_with(|| a.id.cmp(&b.id))
                })
            {
                return Ok(response.position.clone());
            }
        }
        Ok(None)
    }

    fn submit_structured_result_inner(
        &self,
        series_id: &str,
        actor_id: &str,
        actor_kind: RoundActorKind,
        request: StructuredResultRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let series = self.load_series_required(series_id)?;
        if series.state.is_terminal() {
            return Err(ConversationError::new(
                "series_closed",
                "The consultation series is not active.",
            ));
        }
        if actor_kind == RoundActorKind::Owner && !series.owner_participates {
            return Err(ConversationError::new(
                "owner_not_participating",
                "The owner is not participating as a colleague in this series.",
            ));
        }
        let round_id = Self::validate_identity_text(&request.round_id, "round_id")?;
        let link = self
            .load_series_round_link_by_round(&round_id)?
            .filter(|link| link.series_id == series_id)
            .ok_or_else(|| {
                ConversationError::new(
                    "round_not_in_series",
                    "The structured result round is not linked to this series.",
                )
            })?;
        let detail = self
            .owner_round_detail(&link.round_id, now)?
            .ok_or_else(|| {
                ConversationError::new("round_not_found", "The consultation round was not found.")
            })?;
        if matches!(
            detail.summary.state,
            RoundState::Cancelled | RoundState::Expired
        ) {
            return Err(ConversationError::new(
                "round_closed",
                "Structured results cannot be submitted for a cancelled or expired round.",
            ));
        }
        if !detail
            .participants
            .iter()
            .any(|participant| participant.participant_agent_id == actor_id)
        {
            return Err(ConversationError::new(
                "round_forbidden",
                "The actor is not a participant in this round.",
            ));
        }
        let conclusion = Self::validate_series_optional_text(
            request.conclusion.as_deref(),
            "conclusion",
            1_000,
        )?;
        let supporting_explanation = Self::validate_series_optional_text(
            request.supporting_explanation.as_deref(),
            "supporting_explanation",
            1_000,
        )?;
        let uncertainty = Self::validate_series_optional_text(
            request.uncertainty.as_deref(),
            "uncertainty",
            500,
        )?;
        let findings = Self::validate_series_items(
            &request.findings,
            "findings",
            MAX_SERIES_STRUCTURED_ITEMS,
            MAX_SERIES_STRUCTURED_ITEM_CHARS,
        )?;
        let evidence_refs = Self::validate_series_refs(&request.evidence_refs, "evidence")?;
        let contradictions = Self::validate_series_items(
            &request.contradictions,
            "contradictions",
            MAX_SERIES_STRUCTURED_ITEMS,
            MAX_SERIES_STRUCTURED_ITEM_CHARS,
        )?;
        let missing_information = Self::validate_series_items(
            &request.missing_information,
            "missing_information",
            MAX_SERIES_STRUCTURED_ITEMS,
            MAX_SERIES_STRUCTURED_ITEM_CHARS,
        )?;
        let alternative_hypotheses = Self::validate_series_items(
            &request.alternative_hypotheses,
            "alternative_hypotheses",
            MAX_SERIES_STRUCTURED_ITEMS,
            MAX_SERIES_STRUCTURED_ITEM_CHARS,
        )?;
        let questions = Self::validate_series_items(
            &request.questions,
            "questions",
            MAX_SERIES_STRUCTURED_ITEMS,
            MAX_SERIES_STRUCTURED_ITEM_CHARS,
        )?;
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let request_digest = crate::durable_tasks::compute_digest(&json!({
            "kind": "structured_result",
            "series_id": series_id,
            "round_id": round_id,
            "participant_id": actor_id,
            "conclusion": conclusion,
            "supporting_explanation": supporting_explanation,
            "findings": findings,
            "evidence_refs": evidence_refs,
            "contradictions": contradictions,
            "missing_information": missing_information,
            "alternative_hypotheses": alternative_hypotheses,
            "questions": questions,
            "uncertainty": uncertainty,
        }));
        if let Some(existing) =
            self.load_structured_result_for_round_participant(&round_id, actor_id)?
        {
            if existing.request_digest == request_digest {
                return Ok(json!({
                    "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
                    "ok": true,
                    "duplicate_replay": true,
                    "series_id": series_id,
                    "structured_result_id": existing.id,
                    "round_id": round_id,
                    "participant_id": actor_id,
                    "sealed_until_disclosure": !detail.summary.disclosed,
                    "automatic_inference": false,
                }));
            }
            return Err(ConversationError::new(
                "structured_result_exists",
                "A different structured result was already recorded for this round; previous submissions are preserved.",
            ));
        }
        let result_id = format!("sres:{}", short_hash(&format!("{round_id}:{actor_id}")));
        let mut result = StructuredResultRecord {
            id: result_id.clone(),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            series_id: series_id.to_string(),
            round_id: round_id.clone(),
            participant_id: actor_id.to_string(),
            participant_kind: actor_kind,
            conclusion,
            supporting_explanation,
            findings,
            evidence_refs,
            contradictions,
            missing_information,
            alternative_hypotheses,
            questions,
            uncertainty,
            idempotency_key,
            request_digest,
            created_at: now,
            record_digest: String::new(),
        };
        result.seal();
        self.store.database().write(|transaction| {
            self.save_structured_result_tx(transaction, &result)?;
            let event = self.make_series_event(
                series_id,
                SeriesEventKind::StructuredResultSubmitted,
                actor_id,
                Some(&round_id),
                None,
                "structured result submitted",
                now,
            );
            self.save_series_event_tx(transaction, &event)?;
            Ok(())
        })?;
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "duplicate_replay": false,
            "series_id": series_id,
            "structured_result_id": result.id,
            "round_id": round_id,
            "participant_id": actor_id,
            "sealed_until_disclosure": !detail.summary.disclosed,
            "hidden_chain_of_thought_collected": false,
            "content_trust": "data_only",
            "automatic_inference": false,
        }))
    }

    // ------------------------------------------------------------------ owner finding/review/position APIs

    pub fn owner_register_finding(
        &self,
        series_id: &str,
        request: RegisterFindingRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        self.register_finding_inner(
            series_id,
            ROUND_OWNER_ID,
            RoundActorKind::Owner,
            request,
            now,
        )
    }

    pub fn owner_revise_finding(
        &self,
        series_id: &str,
        request: ReviseFindingRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        self.revise_finding_inner(series_id, ROUND_OWNER_ID, request, now)
    }

    pub fn owner_relate_finding(
        &self,
        series_id: &str,
        request: RelateFindingRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        self.relate_finding_inner(series_id, ROUND_OWNER_ID, request, now)
    }

    pub fn owner_review_finding(
        &self,
        series_id: &str,
        request: ReviewFindingRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        self.review_finding_inner(
            series_id,
            ROUND_OWNER_ID,
            RoundActorKind::Owner,
            request,
            now,
        )
    }

    pub fn owner_record_position(
        &self,
        series_id: &str,
        request: RecordPositionRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        self.record_position_inner(
            series_id,
            ROUND_OWNER_ID,
            RoundActorKind::Owner,
            request,
            now,
        )
    }

    pub fn owner_submit_structured_result(
        &self,
        series_id: &str,
        request: StructuredResultRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        self.submit_structured_result_inner(
            series_id,
            ROUND_OWNER_ID,
            RoundActorKind::Owner,
            request,
            now,
        )
    }
}

impl AgentConsultationService {
    fn build_series_snapshot_record(
        &self,
        series: &ConsultationSeriesRecord,
        links: &[SeriesRoundLinkRecord],
        source_round_id: &str,
        version: u32,
        previous: Option<&SeriesSnapshotRecord>,
        now: i64,
    ) -> Result<SeriesSnapshotRecord, ConversationError> {
        let participants = self.load_series_participants(&series.id)?;
        let finding_records = self.load_findings(&series.id)?;
        let relations = self.load_finding_relations(&series.id)?;
        let disclosed_snapshot_rounds = self.disclosed_series_round_ids(&series.id, now)?;
        let review_records: Vec<FindingReviewRecord> = self
            .load_finding_reviews(&series.id)?
            .into_iter()
            .filter(|review| disclosed_snapshot_rounds.contains(&review.round_id))
            .collect();
        let presentations = self.load_finding_presentations(&series.id)?;
        let position_records = self.load_position_evolutions(&series.id)?;
        let structured_records = self.load_structured_results(&series.id)?;

        let findings: Vec<FindingView> = finding_records
            .iter()
            .map(|record| {
                let revisions = self.load_finding_revisions(&record.id).unwrap_or_default();
                self.finding_view(
                    record,
                    &revisions,
                    &relations,
                    &review_records,
                    &participants,
                )
            })
            .collect();
        let review_matrix = Self::review_matrix_rows(&findings, &participants, &presentations);
        let reviews: Vec<FindingReviewView> =
            review_records.iter().map(Self::review_view).collect();
        let position_views: Vec<PositionEvolutionView> =
            position_records.iter().map(Self::position_view).collect();

        let mut rounds = Vec::new();
        let mut included_round_ids = BTreeSet::new();
        for link in links {
            let Some(detail) = self.owner_round_detail(&link.round_id, now)? else {
                continue;
            };
            if !detail.summary.disclosed {
                continue;
            }
            included_round_ids.insert(link.round_id.clone());
            let structured_results: Vec<StructuredResultView> = structured_records
                .iter()
                .filter(|record| record.round_id == link.round_id)
                .map(Self::structured_view)
                .collect();
            rounds.push(SnapshotRoundEntry {
                round_id: link.round_id.clone(),
                round_number: link.round_number,
                title: detail.summary.title.clone(),
                state_code: detail.summary.state_code.clone(),
                outcome_code: detail.summary.outcome_code.clone(),
                outcome_key: detail.summary.outcome_key.clone(),
                disclosed_at: detail.summary.disclosed_at,
                responses: detail.responses.clone(),
                discussion: detail.discussion.clone(),
                structured_results,
                analysis: detail.analysis.clone(),
            });
        }

        let mut unresolved_contradictions = Vec::new();
        let mut missing_evidence = Vec::new();
        let mut outstanding_questions = Vec::new();
        for finding in &findings {
            if finding.status == FindingStatus::Withdrawn {
                continue;
            }
            let item = SeriesOutstandingItem {
                id: finding.id.clone(),
                round_id: Some(finding.origin_round_id.clone()),
                participant_id: Some(finding.origin_participant_id.clone()),
                category: Some(finding.category_code.clone()),
                text: finding.description.clone(),
                review_state: Some(finding.review_state.clone()),
            };
            match finding.category {
                FindingCategory::Contradiction => unresolved_contradictions.push(item),
                FindingCategory::MissingEvidence => missing_evidence.push(item),
                FindingCategory::OpenQuestion => outstanding_questions.push(item),
                _ => {}
            }
        }
        for round in &rounds {
            for result in &round.structured_results {
                for (index, text) in result.missing_information.iter().enumerate() {
                    missing_evidence.push(SeriesOutstandingItem {
                        id: format!(
                            "structured:{}:{}:missing:{index}",
                            result.round_id, result.participant_id
                        ),
                        round_id: Some(result.round_id.clone()),
                        participant_id: Some(result.participant_id.clone()),
                        category: Some("missing_evidence".into()),
                        text: text.clone(),
                        review_state: None,
                    });
                }
                for (index, text) in result.questions.iter().enumerate() {
                    outstanding_questions.push(SeriesOutstandingItem {
                        id: format!(
                            "structured:{}:{}:question:{index}",
                            result.round_id, result.participant_id
                        ),
                        round_id: Some(result.round_id.clone()),
                        participant_id: Some(result.participant_id.clone()),
                        category: Some("open_question".into()),
                        text: text.clone(),
                        review_state: None,
                    });
                }
            }
        }
        let changed_conclusions: Vec<PositionEvolutionView> = position_views
            .iter()
            .filter(|position| position.evolution.means_changed())
            .cloned()
            .collect();

        let previous_payload = previous.map(|record| &record.payload);
        let prev_findings: BTreeSet<String> = previous_payload
            .map(|payload| {
                payload
                    .findings
                    .iter()
                    .map(|finding| finding.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let prev_responses: BTreeSet<String> = previous_payload
            .map(|payload| {
                payload
                    .rounds
                    .iter()
                    .flat_map(|round| round.responses.iter().map(|response| response.id.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let prev_structured: BTreeSet<String> = previous_payload
            .map(|payload| {
                payload
                    .rounds
                    .iter()
                    .flat_map(|round| {
                        round
                            .structured_results
                            .iter()
                            .map(|result| result.id.clone())
                    })
                    .collect()
            })
            .unwrap_or_default();
        let prev_reviews: BTreeSet<String> = previous_payload
            .map(|payload| {
                payload
                    .reviews
                    .iter()
                    .map(|review| review.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let prev_positions: BTreeSet<String> = previous_payload
            .map(|payload| {
                payload
                    .position_evolutions
                    .iter()
                    .map(|position| position.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let mut new_since_previous: Vec<SnapshotDeltaEntry> = Vec::new();
        for finding in &findings {
            if prev_findings.contains(&finding.id) {
                continue;
            }
            new_since_previous.push(SnapshotDeltaEntry {
                kind: "finding".into(),
                id: finding.id.clone(),
                round_id: Some(finding.origin_round_id.clone()),
                description: format!(
                    "{}: {}",
                    finding.category_code,
                    finding.description.chars().take(120).collect::<String>()
                ),
            });
        }
        for round in &rounds {
            for response in &round.responses {
                if prev_responses.contains(&response.id) {
                    continue;
                }
                new_since_previous.push(SnapshotDeltaEntry {
                    kind: "response".into(),
                    id: response.id.clone(),
                    round_id: Some(round.round_id.clone()),
                    description: format!(
                        "{} {} {}",
                        response.participant_agent_id,
                        response.stance_code,
                        response.position.as_deref().unwrap_or("")
                    ),
                });
            }
            for result in &round.structured_results {
                if prev_structured.contains(&result.id) {
                    continue;
                }
                new_since_previous.push(SnapshotDeltaEntry {
                    kind: "structured_result".into(),
                    id: result.id.clone(),
                    round_id: Some(round.round_id.clone()),
                    description: format!("structured result by {}", result.participant_id),
                });
            }
        }
        for review in &reviews {
            if prev_reviews.contains(&review.id) {
                continue;
            }
            new_since_previous.push(SnapshotDeltaEntry {
                kind: "review".into(),
                id: review.id.clone(),
                round_id: Some(review.round_id.clone()),
                description: format!("{}: {}", review.finding_id, review.outcome_code),
            });
        }
        for position in &position_views {
            if prev_positions.contains(&position.id) {
                continue;
            }
            new_since_previous.push(SnapshotDeltaEntry {
                kind: "position".into(),
                id: position.id.clone(),
                round_id: Some(position.round_id.clone()),
                description: format!("{}: {}", position.participant_id, position.evolution_code),
            });
        }
        let _ = included_round_ids;

        let payload = SeriesSnapshotPayload {
            title: series.title.clone(),
            question: series.question.clone(),
            context_refs: series.context_refs.clone(),
            evidence_refs: series.evidence_refs.clone(),
            rounds,
            findings,
            reviews,
            review_matrix,
            position_evolutions: position_views,
            unresolved_contradictions,
            missing_evidence,
            outstanding_questions,
            changed_conclusions,
            new_since_previous,
        };
        let mut record = SeriesSnapshotRecord {
            id: format!("snap:{}", short_hash(&format!("{}:{version}", series.id))),
            schema_version: CONSULTATION_SERIES_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            series_id: series.id.clone(),
            version,
            source_round_id: source_round_id.to_string(),
            previous_snapshot_id: previous.map(|record| record.id.clone()),
            payload,
            created_at: now,
            record_digest: String::new(),
        };
        record.seal();
        Ok(record)
    }
}

impl AgentConsultationService {
    fn build_series_summary_view(
        &self,
        series: &ConsultationSeriesRecord,
        now: i64,
        include_current_analysis: bool,
    ) -> Result<SeriesSummaryView, ConversationError> {
        let links = self.load_series_round_links(&series.id)?;
        let participants = self.load_series_participants(&series.id)?;
        let finding_records = self.load_findings(&series.id)?;
        let relations = self.load_finding_relations(&series.id)?;
        let disclosed_summary_rounds = self.disclosed_series_round_ids(&series.id, now)?;
        let review_records: Vec<FindingReviewRecord> = self
            .load_finding_reviews(&series.id)?
            .into_iter()
            .filter(|review| disclosed_summary_rounds.contains(&review.round_id))
            .collect();
        let presentations = self.load_finding_presentations(&series.id)?;
        let position_records = self.load_position_evolutions(&series.id)?;
        let structured_records = self.load_structured_results(&series.id)?;
        let snapshots = self.load_snapshots(&series.id)?;

        let findings: Vec<FindingView> = finding_records
            .iter()
            .map(|record| {
                let revisions = self.load_finding_revisions(&record.id).unwrap_or_default();
                self.finding_view(
                    record,
                    &revisions,
                    &relations,
                    &review_records,
                    &participants,
                )
            })
            .collect();
        let mut details: Vec<Option<RoundDetail>> = Vec::new();
        for link in &links {
            details.push(self.owner_round_detail(&link.round_id, now)?);
        }
        let latest_link = links.last();
        let latest_detail = details.last().and_then(|detail| detail.as_ref());
        let latest_disclosed_index = links.iter().enumerate().rev().find_map(|(index, _)| {
            details
                .get(index)
                .and_then(|detail| detail.as_ref())
                .filter(|detail| detail.summary.disclosed)
                .map(|_| index)
        });
        let latest_disclosed_link = latest_disclosed_index.and_then(|index| links.get(index));
        let latest_disclosed_detail =
            latest_disclosed_index.and_then(|index| details.get(index).and_then(|d| d.as_ref()));
        let analysis_detail = if include_current_analysis {
            latest_detail
        } else {
            latest_disclosed_detail
        };
        let latest_round_id = latest_link.map(|link| link.round_id.clone());
        let latest_round_number = latest_link.map(|link| link.round_number).unwrap_or(0);
        let latest_state_code = latest_detail.map(|detail| detail.summary.state_code.clone());
        let latest_outcome_code =
            latest_detail.and_then(|detail| detail.summary.outcome_code.clone());
        let latest_suggested_outcome_code = analysis_detail.and_then(|detail| {
            detail
                .analysis
                .as_ref()
                .and_then(|analysis| analysis.suggested_outcome_code.clone())
        });

        let active_participants = participants
            .iter()
            .filter(|participant| participant.state == SeriesParticipantState::Active)
            .count() as u32;
        let withdrawn_participants = participants.len() as u32 - active_participants;
        let rounds_completed = details
            .iter()
            .filter(|detail| {
                detail.as_ref().is_some_and(|detail| {
                    matches!(
                        detail.summary.state,
                        RoundState::Disclosed | RoundState::Closed
                    )
                })
            })
            .count() as u32;
        let findings_active = findings
            .iter()
            .filter(|finding| finding.status != FindingStatus::Withdrawn)
            .count() as u32;
        let findings_withdrawn = findings.len() as u32 - findings_active;
        let findings_reviewed_by_all = findings
            .iter()
            .filter(|finding| {
                finding.status != FindingStatus::Withdrawn
                    && finding.review_state == "reviewed_by_all"
            })
            .count() as u32;
        let findings_incomplete_review = findings
            .iter()
            .filter(|finding| {
                finding.status != FindingStatus::Withdrawn
                    && finding.review_coverage < finding.continuing_participants
            })
            .count() as u32;
        let findings_new_in_latest_round = findings
            .iter()
            .filter(|finding| Some(&finding.origin_round_id) == latest_round_id.as_ref())
            .count() as u32;
        let mut findings_by_category: BTreeMap<String, u32> = BTreeMap::new();
        for finding in &findings {
            if finding.status == FindingStatus::Withdrawn {
                continue;
            }
            *findings_by_category
                .entry(finding.category_code.clone())
                .or_insert(0) += 1;
        }
        let findings_per_round: Vec<RoundFindingCount> = links
            .iter()
            .map(|link| RoundFindingCount {
                round_id: link.round_id.clone(),
                round_number: link.round_number,
                findings: findings
                    .iter()
                    .filter(|finding| finding.origin_round_id == link.round_id)
                    .count() as u32,
            })
            .collect();
        let supported_positions = analysis_detail
            .and_then(|detail| detail.analysis.as_ref())
            .map(|analysis| analysis.positions.clone())
            .unwrap_or_default();
        let minority_positions = analysis_detail
            .and_then(|detail| detail.analysis.as_ref())
            .map(|analysis| analysis.minority_positions.clone())
            .unwrap_or_default();
        let explicit_disagreements = analysis_detail
            .and_then(|detail| detail.analysis.as_ref())
            .map(|analysis| analysis.unresolved_objections.clone())
            .unwrap_or_default();
        let mut unresolved_contradictions = Vec::new();
        let mut missing_evidence = Vec::new();
        let mut outstanding_questions = Vec::new();
        for finding in &findings {
            if finding.status == FindingStatus::Withdrawn {
                continue;
            }
            let item = SeriesOutstandingItem {
                id: finding.id.clone(),
                round_id: Some(finding.origin_round_id.clone()),
                participant_id: Some(finding.origin_participant_id.clone()),
                category: Some(finding.category_code.clone()),
                text: finding.description.clone(),
                review_state: Some(finding.review_state.clone()),
            };
            match finding.category {
                FindingCategory::Contradiction => unresolved_contradictions.push(item),
                FindingCategory::MissingEvidence => missing_evidence.push(item),
                FindingCategory::OpenQuestion => outstanding_questions.push(item),
                _ => {}
            }
        }
        let disclosed_round_ids: BTreeSet<String> = links
            .iter()
            .enumerate()
            .filter_map(|(index, link)| {
                details
                    .get(index)
                    .and_then(|detail| detail.as_ref())
                    .filter(|detail| detail.summary.disclosed)
                    .map(|_| link.round_id.clone())
            })
            .collect();
        for result in &structured_records {
            if !disclosed_round_ids.contains(&result.round_id) {
                continue;
            }
            for (index, text) in result.missing_information.iter().enumerate() {
                missing_evidence.push(SeriesOutstandingItem {
                    id: format!(
                        "structured:{}:{}:missing:{index}",
                        result.round_id, result.participant_id
                    ),
                    round_id: Some(result.round_id.clone()),
                    participant_id: Some(result.participant_id.clone()),
                    category: Some("missing_evidence".into()),
                    text: text.clone(),
                    review_state: None,
                });
            }
            for (index, text) in result.questions.iter().enumerate() {
                outstanding_questions.push(SeriesOutstandingItem {
                    id: format!(
                        "structured:{}:{}:question:{index}",
                        result.round_id, result.participant_id
                    ),
                    round_id: Some(result.round_id.clone()),
                    participant_id: Some(result.participant_id.clone()),
                    category: Some("open_question".into()),
                    text: text.clone(),
                    review_state: None,
                });
            }
        }
        for review in &review_records {
            if review.outcome != ReviewOutcome::RequiresAdditionalEvidence {
                continue;
            }
            missing_evidence.push(SeriesOutstandingItem {
                id: format!("review:{review_id}", review_id = review.id),
                round_id: Some(review.round_id.clone()),
                participant_id: Some(review.participant_id.clone()),
                category: Some("missing_evidence".into()),
                text: review
                    .explanation
                    .clone()
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| "Additional evidence required.".into()),
                review_state: Some(review.outcome.code().to_string()),
            });
        }
        let positions: Vec<PositionEvolutionView> =
            position_records.iter().map(Self::position_view).collect();
        let changed_conclusions: Vec<PositionEvolutionView> = positions
            .iter()
            .filter(|position| position.evolution.means_changed())
            .cloned()
            .collect();
        let technical_failures: Vec<SeriesTechnicalFailure> = presentations
            .iter()
            .filter(|presentation| presentation.status == PresentationStatus::DeliveryFailed)
            .map(|presentation| SeriesTechnicalFailure {
                participant_id: presentation.participant_id.clone(),
                round_id: presentation.round_id.clone(),
                finding_id: Some(presentation.finding_id.clone()),
                status: presentation.status.code().to_string(),
            })
            .collect();
        let latest_suggested = analysis_detail
            .and_then(|detail| detail.analysis.as_ref())
            .and_then(|analysis| analysis.suggested_outcome);
        let stable_disagreement = matches!(
            latest_suggested,
            Some(RoundOutcome::PartialDisagreement) | Some(RoundOutcome::Unresolved)
        );
        let review_coverage_incomplete = findings_incomplete_review > 0;
        let additional_evidence_required = !missing_evidence.is_empty()
            || findings
                .iter()
                .any(|finding| finding.review_state == "needs_evidence");
        let unresolved_contradiction_remains = findings.iter().any(|finding| {
            finding.status != FindingStatus::Withdrawn
                && finding.category == FindingCategory::Contradiction
                && finding.review_state != "reviewed_by_all"
        });
        let unanimous_without_support = if latest_suggested == Some(RoundOutcome::Converged) {
            let response_support = analysis_detail
                .map(|detail| detail.responses.iter().any(|r| !r.evidence_refs.is_empty()))
                .unwrap_or(false);
            let finding_support = findings
                .iter()
                .any(|finding| !finding.evidence_refs.is_empty());
            let structured_support = structured_records
                .iter()
                .filter(|record| disclosed_round_ids.contains(&record.round_id))
                .any(|record| !record.evidence_refs.is_empty());
            !(response_support || finding_support || structured_support)
        } else {
            false
        };
        let flags = SeriesSummaryFlags {
            no_new_findings: findings_new_in_latest_round == 0,
            positions_unchanged: changed_conclusions.is_empty(),
            unresolved_contradiction_remains,
            additional_evidence_required,
            review_coverage_incomplete,
            round_limit_reached: links.len() as u32 >= series.limits.max_rounds,
            stable_disagreement,
            unanimous_without_support,
        };
        let summary_text = format!(
            "rounds={}/{} rounds_completed={} active_participants={} withdrawn={} findings_active={} reviewed_by_all={} incomplete_review={} contradictions={} missing_evidence={} changed_conclusions={} technical_failures={} flags(no_new_findings={},positions_unchanged={},unresolved_contradiction_remains={},additional_evidence_required={},review_coverage_incomplete={},round_limit_reached={},stable_disagreement={},unanimous_without_support={})",
            links.len(),
            series.limits.max_rounds,
            rounds_completed,
            active_participants,
            withdrawn_participants,
            findings_active,
            findings_reviewed_by_all,
            findings_incomplete_review,
            unresolved_contradictions.len(),
            missing_evidence.len(),
            changed_conclusions.len(),
            technical_failures.len(),
            flags.no_new_findings,
            flags.positions_unchanged,
            flags.unresolved_contradiction_remains,
            flags.additional_evidence_required,
            flags.review_coverage_incomplete,
            flags.round_limit_reached,
            flags.stable_disagreement,
            flags.unanimous_without_support,
        );
        Ok(SeriesSummaryView {
            series_id: series.id.clone(),
            title: series.title.clone(),
            state: series.state,
            state_code: series.state.code().to_string(),
            state_key: series.state.label_key().to_string(),
            mode: series.mode,
            mode_code: series.mode.code().to_string(),
            mode_key: series.mode.label_key().to_string(),
            created_at: series.created_at,
            updated_at: series.updated_at,
            completed_at: series.completed_at,
            cancel_reason: series.cancel_reason.clone(),
            participants_total: participants.len() as u32,
            active_participants,
            withdrawn_participants,
            rounds_total: links.len() as u32,
            rounds_completed,
            latest_round_id,
            latest_round_number,
            latest_disclosed_round_id: latest_disclosed_link.map(|link| link.round_id.clone()),
            latest_round_state_code: latest_state_code,
            latest_round_outcome_code: latest_outcome_code,
            latest_round_suggested_outcome_code: latest_suggested_outcome_code,
            snapshots_total: snapshots.len() as u32,
            latest_snapshot_id: series.latest_snapshot_id.clone(),
            latest_snapshot_version: series.latest_snapshot_version,
            findings_total: findings.len() as u32,
            findings_active,
            findings_withdrawn,
            findings_reviewed_by_all,
            findings_incomplete_review,
            findings_new_in_latest_round,
            findings_by_category,
            findings_per_round,
            supported_positions,
            minority_positions,
            explicit_disagreements,
            unresolved_contradictions,
            missing_evidence,
            changed_conclusions,
            outstanding_questions,
            technical_failures,
            flags,
            summary_text,
            deterministic: true,
            model_inference: false,
        })
    }

    fn series_participant_views(
        &self,
        participants: &[SeriesParticipantRecord],
        now: i64,
        expose_session_ids: bool,
    ) -> Vec<SeriesParticipantView> {
        participants
            .iter()
            .map(|participant| {
                let (session_state, unavailable) = match participant.external_session_id.as_deref()
                {
                    Some(session_id) => match self.external.session_identity(session_id, now) {
                        Ok(Some(identity)) => (
                            Some(identity.state.code().to_string()),
                            matches!(
                                identity.state,
                                ExternalSessionState::Revoked
                                    | ExternalSessionState::Expired
                                    | ExternalSessionState::Rejected
                                    | ExternalSessionState::Closed
                            ),
                        ),
                        _ => (None, true),
                    },
                    None => (None, false),
                };
                SeriesParticipantView {
                    participant_agent_id: participant.participant_agent_id.clone(),
                    kind: participant.kind,
                    session_id: if expose_session_ids {
                        participant.external_session_id.clone()
                    } else {
                        None
                    },
                    session_state,
                    state: participant.state,
                    state_code: participant.state.code().to_string(),
                    state_key: participant.state.label_key().to_string(),
                    joined_at: participant.joined_at,
                    unavailable,
                }
            })
            .collect()
    }

    fn build_series_detail_owner(
        &self,
        series: &ConsultationSeriesRecord,
        now: i64,
    ) -> Result<SeriesDetail, ConversationError> {
        let summary = self.build_series_summary_view(series, now, true)?;
        let participants = self.load_series_participants(&series.id)?;
        let links = self.load_series_round_links(&series.id)?;
        let mut rounds = Vec::new();
        for link in &links {
            let Some(detail) = self.owner_round_detail(&link.round_id, now)? else {
                continue;
            };
            rounds.push(SeriesRoundEntryView {
                link_id: link.id.clone(),
                round_id: link.round_id.clone(),
                round_number: link.round_number,
                parent_round_id: link.parent_round_id.clone(),
                snapshot_id: link.snapshot_id.clone(),
                created_at: link.created_at,
                summary: detail.summary,
            });
        }
        let findings = self.finding_views_for_series(series, now)?;
        let presentations = self.load_finding_presentations(&series.id)?;
        let review_matrix = Self::review_matrix_rows(&findings, &participants, &presentations);
        let positions = self
            .load_position_evolutions(&series.id)?
            .iter()
            .map(Self::position_view)
            .collect();
        let snapshots = self
            .load_snapshots(&series.id)?
            .iter()
            .map(Self::snapshot_summary_view)
            .collect();
        let events = self
            .load_series_events(&series.id)?
            .iter()
            .map(Self::event_view)
            .collect();
        Ok(SeriesDetail {
            summary,
            question: series.question.clone(),
            context_refs: series.context_refs.clone(),
            evidence_refs: series.evidence_refs.clone(),
            owner_participates: series.owner_participates,
            round_limits: series.round_limits.clone(),
            limits: series.limits.clone(),
            participants: self.series_participant_views(&participants, now, true),
            rounds,
            findings,
            review_matrix,
            positions,
            snapshots,
            events,
        })
    }

    fn build_series_detail_session(
        &self,
        series: &ConsultationSeriesRecord,
        now: i64,
        credentials: &ExternalSessionCredentials,
    ) -> Result<SeriesDetail, ConversationError> {
        let summary = self.build_series_summary_view(series, now, false)?;
        let participants = self.load_series_participants(&series.id)?;
        let links = self.load_series_round_links(&series.id)?;
        let mut rounds = Vec::new();
        for link in &links {
            match self.round_view_for_session(credentials, &link.round_id, now) {
                Ok(value) => {
                    if let Some(round_value) = value.get("round")
                        && let Ok(detail) =
                            serde_json::from_value::<RoundDetail>(round_value.clone())
                    {
                        rounds.push(SeriesRoundEntryView {
                            link_id: link.id.clone(),
                            round_id: link.round_id.clone(),
                            round_number: link.round_number,
                            parent_round_id: link.parent_round_id.clone(),
                            snapshot_id: link.snapshot_id.clone(),
                            created_at: link.created_at,
                            summary: detail.summary,
                        });
                    }
                }
                Err(error) if error.code() == "round_forbidden" => {}
                Err(error) => return Err(error),
            }
        }
        let findings = self.finding_views_for_series(series, now)?;
        let presentations = self.load_finding_presentations(&series.id)?;
        let review_matrix = Self::review_matrix_rows(&findings, &participants, &presentations);
        let positions = self
            .load_position_evolutions(&series.id)?
            .iter()
            .map(Self::position_view)
            .collect();
        let snapshots = self
            .load_snapshots(&series.id)?
            .iter()
            .map(Self::snapshot_summary_view)
            .collect();
        let events = self
            .load_series_events(&series.id)?
            .iter()
            .map(Self::event_view)
            .collect();
        Ok(SeriesDetail {
            summary,
            question: series.question.clone(),
            context_refs: series.context_refs.clone(),
            evidence_refs: series.evidence_refs.clone(),
            owner_participates: series.owner_participates,
            round_limits: series.round_limits.clone(),
            limits: series.limits.clone(),
            participants: self.series_participant_views(&participants, now, false),
            rounds,
            findings,
            review_matrix,
            positions,
            snapshots,
            events,
        })
    }

    fn disclosed_series_round_ids(
        &self,
        series_id: &str,
        now: i64,
    ) -> Result<BTreeSet<String>, ConversationError> {
        let links = self.load_series_round_links(series_id)?;
        let mut disclosed = BTreeSet::new();
        for link in links {
            if let Some(detail) = self.owner_round_detail(&link.round_id, now)?
                && detail.summary.disclosed
            {
                disclosed.insert(link.round_id);
            }
        }
        Ok(disclosed)
    }

    fn finding_views_for_series(
        &self,
        series: &ConsultationSeriesRecord,
        now: i64,
    ) -> Result<Vec<FindingView>, ConversationError> {
        let participants = self.load_series_participants(&series.id)?;
        let records = self.load_findings(&series.id)?;
        let relations = self.load_finding_relations(&series.id)?;
        let disclosed = self.disclosed_series_round_ids(&series.id, now)?;
        let reviews: Vec<FindingReviewRecord> = self
            .load_finding_reviews(&series.id)?
            .into_iter()
            .filter(|review| disclosed.contains(&review.round_id))
            .collect();
        let mut views = Vec::new();
        for record in &records {
            let revisions = self.load_finding_revisions(&record.id)?;
            views.push(self.finding_view(record, &revisions, &relations, &reviews, &participants));
        }
        Ok(views)
    }

    fn snapshot_summary_view(record: &SeriesSnapshotRecord) -> SnapshotSummaryView {
        SnapshotSummaryView {
            id: record.id.clone(),
            series_id: record.series_id.clone(),
            version: record.version,
            source_round_id: record.source_round_id.clone(),
            previous_snapshot_id: record.previous_snapshot_id.clone(),
            created_at: record.created_at,
            new_since_previous_count: record.payload.new_since_previous.len(),
            immutable: true,
            record_digest: record.record_digest.clone(),
        }
    }

    fn event_view(record: &SeriesEventRecord) -> SeriesEventView {
        SeriesEventView {
            id: record.id.clone(),
            kind: record.kind.code().to_string(),
            actor_id: record.actor_id.clone(),
            round_id: record.round_id.clone(),
            finding_id: record.finding_id.clone(),
            summary: record.summary.clone(),
            created_at: record.created_at,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn read_snapshot_internal(
        &self,
        series: &ConsultationSeriesRecord,
        snapshot_id: Option<&str>,
        section: Option<&str>,
        finding_id: Option<&str>,
        round_id: Option<&str>,
        cursor: usize,
        limit: usize,
    ) -> Result<Value, ConversationError> {
        let record = if let Some(id) = snapshot_id {
            self.load_snapshot_record(id)?
                .filter(|record| record.series_id == series.id)
                .ok_or_else(|| {
                    ConversationError::new(
                        "snapshot_not_found",
                        "The shared knowledge snapshot was not found in this series.",
                    )
                })?
        } else {
            let id = series.latest_snapshot_id.as_deref().ok_or_else(|| {
                ConversationError::new(
                    "snapshot_not_found",
                    "No shared knowledge snapshot exists yet; disclose a round and start the next round.",
                )
            })?;
            self.load_snapshot_record(id)?.ok_or_else(|| {
                ConversationError::new(
                    "storage_corrupt",
                    "The series points to a missing shared knowledge snapshot.",
                )
            })?
        };
        let section = section
            .unwrap_or("overview")
            .trim()
            .replace('-', "_")
            .to_ascii_lowercase();
        let payload = &record.payload;
        let items: Vec<Value> = match section.as_str() {
            "overview" => {
                let overview = json!({
                    "snapshot_id": record.id,
                    "series_id": record.series_id,
                    "version": record.version,
                    "source_round_id": record.source_round_id,
                    "previous_snapshot_id": record.previous_snapshot_id,
                    "title": payload.title,
                    "question": payload.question,
                    "context_refs": payload.context_refs,
                    "evidence_refs": payload.evidence_refs,
                    "rounds_total": payload.rounds.len(),
                    "findings_total": payload.findings.len(),
                    "reviews_total": payload.reviews.len(),
                    "review_matrix_rows": payload.review_matrix.len(),
                    "positions_total": payload.position_evolutions.len(),
                    "unresolved_contradictions": payload.unresolved_contradictions.len(),
                    "missing_evidence": payload.missing_evidence.len(),
                    "outstanding_questions": payload.outstanding_questions.len(),
                    "changed_conclusions": payload.changed_conclusions.len(),
                    "new_since_previous": payload.new_since_previous.len(),
                    "immutable": true,
                });
                vec![overview]
            }
            "rounds" => {
                let mut values = Vec::new();
                for round in &payload.rounds {
                    if round_id.is_some_and(|filter| round.round_id != filter) {
                        continue;
                    }
                    values.push(serde_json::to_value(round).unwrap_or(Value::Null));
                }
                values
            }
            "findings" => {
                let mut values = Vec::new();
                for finding in &payload.findings {
                    if finding_id.is_some_and(|filter| finding.id != filter) {
                        continue;
                    }
                    if round_id.is_some_and(|filter| finding.origin_round_id != filter) {
                        continue;
                    }
                    values.push(serde_json::to_value(finding).unwrap_or(Value::Null));
                }
                values
            }
            "reviews" => {
                let mut values = Vec::new();
                for review in &payload.reviews {
                    if finding_id.is_some_and(|filter| review.finding_id != filter) {
                        continue;
                    }
                    if round_id.is_some_and(|filter| review.round_id != filter) {
                        continue;
                    }
                    values.push(serde_json::to_value(review).unwrap_or(Value::Null));
                }
                values
            }
            "review_matrix" => {
                let mut values = Vec::new();
                for row in &payload.review_matrix {
                    if finding_id.is_some_and(|filter| row.finding_id != filter) {
                        continue;
                    }
                    values.push(serde_json::to_value(row).unwrap_or(Value::Null));
                }
                values
            }
            "positions" => {
                let mut values = Vec::new();
                for position in &payload.position_evolutions {
                    if round_id.is_some_and(|filter| position.round_id != filter) {
                        continue;
                    }
                    if finding_id.is_some_and(|filter| {
                        !position
                            .influencing_finding_ids
                            .iter()
                            .any(|id| id == filter)
                    }) {
                        continue;
                    }
                    values.push(serde_json::to_value(position).unwrap_or(Value::Null));
                }
                values
            }
            "contradictions" | "missing_evidence" | "questions" => {
                let source = match section.as_str() {
                    "contradictions" => &payload.unresolved_contradictions,
                    "missing_evidence" => &payload.missing_evidence,
                    _ => &payload.outstanding_questions,
                };
                let mut values = Vec::new();
                for item in source {
                    if finding_id.is_some_and(|filter| item.id != filter) {
                        continue;
                    }
                    if round_id.is_some_and(|filter| item.round_id.as_deref() != Some(filter)) {
                        continue;
                    }
                    values.push(serde_json::to_value(item).unwrap_or(Value::Null));
                }
                values
            }
            "changed_conclusions" => {
                let mut values = Vec::new();
                for item in &payload.changed_conclusions {
                    if round_id.is_some_and(|filter| item.round_id != filter) {
                        continue;
                    }
                    values.push(serde_json::to_value(item).unwrap_or(Value::Null));
                }
                values
            }
            "delta" => {
                let mut values = Vec::new();
                for item in &payload.new_since_previous {
                    if round_id.is_some_and(|filter| item.round_id.as_deref() != Some(filter)) {
                        continue;
                    }
                    if finding_id.is_some_and(|filter| item.id != filter) {
                        continue;
                    }
                    values.push(serde_json::to_value(item).unwrap_or(Value::Null));
                }
                values
            }
            other => {
                return Err(ConversationError::new(
                    "invalid_arguments",
                    format!(
                        "unknown snapshot section `{other}`; expected overview, rounds, findings, reviews, review_matrix, positions, contradictions, missing_evidence, questions, changed_conclusions or delta."
                    ),
                ));
            }
        };
        let total = items.len();
        let offset = cursor.min(total);
        let limit = if limit == 0 {
            DEFAULT_SNAPSHOT_PAGE
        } else {
            limit.clamp(1, MAX_SNAPSHOT_PAGE)
        };
        let end = (offset + limit).min(total);
        let page: Vec<Value> = items[offset..end].to_vec();
        let next_cursor = if end < total { Some(end) } else { None };
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "content_trust": "data_only",
            "series_id": record.series_id,
            "snapshot_id": record.id,
            "version": record.version,
            "source_round_id": record.source_round_id,
            "previous_snapshot_id": record.previous_snapshot_id,
            "created_at": record.created_at,
            "immutable": true,
            "record_digest": record.record_digest,
            "section": section,
            "items": page,
            "total": total,
            "cursor": offset,
            "next_cursor": next_cursor,
            "full_snapshot_preserved": true,
            "automatic_inference": false,
        }))
    }
}

impl AgentConsultationService {
    // ------------------------------------------------------------------ owner read APIs

    pub fn list_owner_series(&self, now: i64) -> Result<Vec<SeriesSummaryView>, ConversationError> {
        let _ = self.expire_rounds_due(now);
        let records = self.list_series_records()?;
        let mut summaries = Vec::new();
        for record in &records {
            summaries.push(self.build_series_summary_view(record, now, true)?);
        }
        Ok(summaries)
    }

    pub fn owner_series_detail(
        &self,
        series_id: &str,
        now: i64,
    ) -> Result<Option<SeriesDetail>, ConversationError> {
        let _ = self.expire_rounds_due(now);
        let Some(series) = self.load_series(series_id)? else {
            return Ok(None);
        };
        Ok(Some(self.build_series_detail_owner(&series, now)?))
    }

    pub fn owner_series_summary(
        &self,
        series_id: &str,
        now: i64,
    ) -> Result<Option<SeriesSummaryView>, ConversationError> {
        let _ = self.expire_rounds_due(now);
        let Some(series) = self.load_series(series_id)? else {
            return Ok(None);
        };
        Ok(Some(self.build_series_summary_view(&series, now, true)?))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn owner_read_snapshot(
        &self,
        series_id: &str,
        snapshot_id: Option<&str>,
        section: Option<&str>,
        finding_id: Option<&str>,
        round_id: Option<&str>,
        cursor: usize,
        limit: usize,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let _ = self.expire_rounds_due(now);
        let series = self.load_series_required(series_id)?;
        self.read_snapshot_internal(
            &series,
            snapshot_id,
            section,
            finding_id,
            round_id,
            cursor,
            limit,
        )
    }

    // ------------------------------------------------------------------ session read/write APIs

    pub fn session_list_series(
        &self,
        credentials: &ExternalSessionCredentials,
        limit: usize,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let identity = self
            .external
            .authenticate_active_identity(credentials, now)?;
        let required = AgentToolPermission::ExternalConsultationReceive;
        if !identity.permissions.contains(&required) {
            return Err(ConversationError::new(
                "permission_required",
                "The owner has not granted the consultation receive permission.",
            )
            .with_permission(required));
        }
        let _ = self.expire_rounds_due(now);
        let limit = limit.clamp(1, MAX_CONVERSATION_PAGE);
        let series_ids: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT s.record_json FROM consultation_series_participants p \
                     JOIN consultation_series s ON s.id = p.series_id \
                     WHERE p.participant_agent_id = ?1 AND p.external_session_id = ?2 \
                     ORDER BY s.updated_at DESC, s.id ASC LIMIT 100",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map(
                    rusqlite::params![identity.logical_agent_id, identity.session_id],
                    |row| row.get::<_, String>(0),
                )
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut series = Vec::new();
        let mut seen = BTreeSet::new();
        for json in series_ids {
            if series.len() >= limit {
                break;
            }
            let record: ConsultationSeriesRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new("storage_corrupt", "Consultation series record is invalid.")
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                continue;
            }
            if !seen.insert(record.id.clone()) {
                continue;
            }
            series.push(self.build_series_summary_view(&record, now, false)?);
        }
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "content_trust": "data_only",
            "series": series,
            "automatic_inference": false,
        }))
    }

    pub fn session_series_view(
        &self,
        credentials: &ExternalSessionCredentials,
        series_id: &str,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let _ = self.authenticate_series_session(credentials, series_id, now, false)?;
        let series = self.load_series_required(series_id)?;
        let detail = self.build_series_detail_session(&series, now, credentials)?;
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "content_trust": "data_only",
            "series": detail,
            "automatic_inference": false,
        }))
    }

    pub fn session_series_summary(
        &self,
        credentials: &ExternalSessionCredentials,
        series_id: &str,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let _ = self.authenticate_series_session(credentials, series_id, now, false)?;
        let series = self.load_series_required(series_id)?;
        let summary = self.build_series_summary_view(&series, now, false)?;
        Ok(json!({
            "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
            "ok": true,
            "content_trust": "data_only",
            "summary": summary,
            "automatic_inference": false,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn session_read_snapshot(
        &self,
        credentials: &ExternalSessionCredentials,
        series_id: &str,
        snapshot_id: Option<&str>,
        section: Option<&str>,
        finding_id: Option<&str>,
        round_id: Option<&str>,
        cursor: usize,
        limit: usize,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let _ = self.authenticate_series_session(credentials, series_id, now, false)?;
        let series = self.load_series_required(series_id)?;
        self.read_snapshot_internal(
            &series,
            snapshot_id,
            section,
            finding_id,
            round_id,
            cursor,
            limit,
        )
    }

    pub fn session_submit_structured_result(
        &self,
        credentials: &ExternalSessionCredentials,
        series_id: &str,
        request: StructuredResultRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let (session_id, agent_id, _) =
            self.authenticate_series_session(credentials, series_id, now, true)?;
        let link = self
            .load_series_round_link_by_round(&request.round_id)?
            .filter(|link| link.series_id == series_id)
            .ok_or_else(|| {
                ConversationError::new(
                    "round_not_in_series",
                    "The structured result round is not linked to this series.",
                )
            })?;
        let detail = self
            .owner_round_detail(&link.round_id, now)?
            .ok_or_else(|| {
                ConversationError::new("round_not_found", "The consultation round was not found.")
            })?;
        let authorized = detail.participants.iter().any(|participant| {
            participant.kind == RoundActorKind::Agent
                && participant.participant_agent_id == agent_id
                && participant.session_id.as_deref() == Some(session_id.as_str())
        });
        if !authorized {
            return Err(ConversationError::new(
                "round_forbidden",
                "This session is not a participant in that round.",
            ));
        }
        self.submit_structured_result_inner(
            series_id,
            &agent_id,
            RoundActorKind::Agent,
            request,
            now,
        )
    }

    pub fn session_register_finding(
        &self,
        credentials: &ExternalSessionCredentials,
        series_id: &str,
        request: RegisterFindingRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let (_, agent_id, _) =
            self.authenticate_series_session(credentials, series_id, now, true)?;
        self.register_finding_inner(series_id, &agent_id, RoundActorKind::Agent, request, now)
    }

    pub fn session_revise_finding(
        &self,
        credentials: &ExternalSessionCredentials,
        series_id: &str,
        request: ReviseFindingRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let (_, agent_id, _) =
            self.authenticate_series_session(credentials, series_id, now, true)?;
        self.revise_finding_inner(series_id, &agent_id, request, now)
    }

    pub fn session_relate_finding(
        &self,
        credentials: &ExternalSessionCredentials,
        series_id: &str,
        request: RelateFindingRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let (_, agent_id, _) =
            self.authenticate_series_session(credentials, series_id, now, true)?;
        self.relate_finding_inner(series_id, &agent_id, request, now)
    }

    pub fn session_review_finding(
        &self,
        credentials: &ExternalSessionCredentials,
        series_id: &str,
        request: ReviewFindingRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let (_, agent_id, _) =
            self.authenticate_series_session(credentials, series_id, now, true)?;
        self.review_finding_inner(series_id, &agent_id, RoundActorKind::Agent, request, now)
    }

    pub fn session_record_position(
        &self,
        credentials: &ExternalSessionCredentials,
        series_id: &str,
        request: RecordPositionRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let (_, agent_id, _) =
            self.authenticate_series_session(credentials, series_id, now, true)?;
        self.record_position_inner(series_id, &agent_id, RoundActorKind::Agent, request, now)
    }

    pub fn session_withdraw_series(
        &self,
        credentials: &ExternalSessionCredentials,
        series_id: &str,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let (_, agent_id, participant) =
            self.authenticate_series_session(credentials, series_id, now, false)?;
        if participant.state == SeriesParticipantState::Withdrawn {
            return Ok(json!({
                "schema_version": CONSULTATION_SERIES_SCHEMA_VERSION,
                "ok": true,
                "series_id": series_id,
                "participant_agent_id": agent_id,
                "state": participant.state.code(),
                "duplicate_replay": true,
                "automatic_inference": false,
            }));
        }
        self.owner_withdraw_series_participant(series_id, &agent_id, now)
    }
}

#[cfg(test)]
mod tests;
