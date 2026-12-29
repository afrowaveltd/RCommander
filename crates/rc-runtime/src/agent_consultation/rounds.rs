//! Durable multi-agent consultation rounds with independent peer opinions (Milestone 2E.7).
//!
//! A consultation round is a policy and coordination layer over the existing 2E.6 consultation
//! conversations, durable tasks, waiting service, continuation-event ledger, external-session
//! credentials and permission registry. It introduces no parallel task engine, scheduler,
//! permission system, identity system or conversation database.
//!
//! Each external participant receives exactly one ordinary 2E.6 consultation conversation bound
//! to the round. Independent-phase participation (accept, decline, defer, answer, uncertainty,
//! insufficient information, withdraw) travels through the existing inbox/respond flow and is
//! recorded as `data_only` conversation messages whose provenance is already sealed with a
//! SHA-256 digest. The round record, participant bindings and post-disclosure follow-up entries
//! (owner opinion, revisions, bounded discussion) live in additive schema v9 tables of the same
//! profile `session.sqlite3`.
//!
//! Responses stay sealed from other participants until the designated disclosure point. The
//! deterministic summary and outcome are computed from recorded stances/positions without any
//! model inference. Agreement is never manufactured: closing a round as `converged` (or
//! `partial_disagreement`) is refused when the recorded responses contradict it.

use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub const CONSULTATION_ROUND_SCHEMA_VERSION: u32 = 1;
pub const MAX_ROUND_PARTICIPANTS: usize = 12;
pub const MAX_ROUND_TITLE_CHARS: usize = 120;
pub const MAX_ROUND_QUESTION_CHARS: usize = 2_000;
pub const MAX_ROUND_POSITION_CHARS: usize = 64;
pub const MAX_ROUND_CONTEXT_REFS: usize = 8;
pub const MAX_ROUND_DISCUSSION_MESSAGES: u32 = 32;
pub const DEFAULT_ROUND_DISCUSSION_MESSAGES: u32 = 12;
pub const MAX_ROUND_REVISIONS: u32 = 8;
pub const DEFAULT_ROUND_REVISIONS: u32 = 3;
pub const MIN_ROUND_TTL_SECONDS: i64 = 60;
pub const MAX_ROUND_TTL_SECONDS: i64 = 24 * 3_600;
pub const ROUND_OWNER_ID: &str = "owner";
pub const MAX_ROUND_MESSAGE_BYTES: usize = MAX_CONVERSATION_PAYLOAD_BYTES;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundMode {
    #[default]
    Independent,
    Open,
}

impl RoundMode {
    pub const ALL: [RoundMode; 2] = [Self::Independent, Self::Open];
    pub fn code(self) -> &'static str {
        match self {
            Self::Independent => "independent",
            Self::Open => "open",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|mode| mode.code() == code.trim())
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Independent => "workplace.round.mode.independent",
            Self::Open => "workplace.round.mode.open",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundState {
    Open,
    Disclosed,
    Closed,
    Cancelled,
    Expired,
}

impl RoundState {
    pub const ALL: [RoundState; 5] = [
        Self::Open,
        Self::Disclosed,
        Self::Closed,
        Self::Cancelled,
        Self::Expired,
    ];
    pub fn code(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Disclosed => "disclosed",
            Self::Closed => "closed",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|state| state.code() == code.trim())
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Open => "workplace.round.state.open",
            Self::Disclosed => "workplace.round.state.disclosed",
            Self::Closed => "workplace.round.state.closed",
            Self::Cancelled => "workplace.round.state.cancelled",
            Self::Expired => "workplace.round.state.expired",
        }
    }
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Closed | Self::Cancelled | Self::Expired)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundOutcome {
    Converged,
    PartialDisagreement,
    Unresolved,
    InsufficientEvidence,
}

impl RoundOutcome {
    pub const ALL: [RoundOutcome; 4] = [
        Self::Converged,
        Self::PartialDisagreement,
        Self::Unresolved,
        Self::InsufficientEvidence,
    ];
    pub fn code(self) -> &'static str {
        match self {
            Self::Converged => "converged",
            Self::PartialDisagreement => "partial_disagreement",
            Self::Unresolved => "unresolved",
            Self::InsufficientEvidence => "insufficient_evidence",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        let normalized = code.trim().replace('-', "_").to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|outcome| outcome.code() == normalized)
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Converged => "workplace.round.outcome.converged",
            Self::PartialDisagreement => "workplace.round.outcome.partial_disagreement",
            Self::Unresolved => "workplace.round.outcome.unresolved",
            Self::InsufficientEvidence => "workplace.round.outcome.insufficient_evidence",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundActorKind {
    Owner,
    Agent,
}

impl RoundActorKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Agent => "agent",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        match code.trim() {
            "owner" => Some(Self::Owner),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundStance {
    #[default]
    Answer,
    Uncertain,
    InsufficientInfo,
}

impl RoundStance {
    pub const ALL: [RoundStance; 3] = [Self::Answer, Self::Uncertain, Self::InsufficientInfo];
    pub fn code(self) -> &'static str {
        match self {
            Self::Answer => "answer",
            Self::Uncertain => "uncertain",
            Self::InsufficientInfo => "insufficient_info",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        let normalized = code.trim().replace('-', "_").to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|stance| stance.code() == normalized)
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Answer => "workplace.round.stance.answer",
            Self::Uncertain => "workplace.round.stance.uncertain",
            Self::InsufficientInfo => "workplace.round.stance.insufficient_info",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundParticipantState {
    Invited,
    Accepted,
    Declined,
    Deferred,
    Answered,
    Uncertain,
    InsufficientInfo,
    Withdrawn,
}

impl RoundParticipantState {
    pub const ALL: [RoundParticipantState; 8] = [
        Self::Invited,
        Self::Accepted,
        Self::Declined,
        Self::Deferred,
        Self::Answered,
        Self::Uncertain,
        Self::InsufficientInfo,
        Self::Withdrawn,
    ];
    pub fn code(self) -> &'static str {
        match self {
            Self::Invited => "invited",
            Self::Accepted => "accepted",
            Self::Declined => "declined",
            Self::Deferred => "deferred",
            Self::Answered => "answered",
            Self::Uncertain => "uncertain",
            Self::InsufficientInfo => "insufficient_info",
            Self::Withdrawn => "withdrawn",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|state| state.code() == code.trim())
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Invited => "workplace.round.participant_state.invited",
            Self::Accepted => "workplace.round.participant_state.accepted",
            Self::Declined => "workplace.round.participant_state.declined",
            Self::Deferred => "workplace.round.participant_state.deferred",
            Self::Answered => "workplace.round.participant_state.answered",
            Self::Uncertain => "workplace.round.participant_state.uncertain",
            Self::InsufficientInfo => "workplace.round.participant_state.insufficient_info",
            Self::Withdrawn => "workplace.round.participant_state.withdrawn",
        }
    }
    pub fn is_final_answer(self) -> bool {
        matches!(
            self,
            Self::Answered | Self::Uncertain | Self::InsufficientInfo
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundMessageKind {
    OwnerOpinion,
    Revision,
    Clarify,
    ClarifyReply,
    Challenge,
    Evidence,
    Agree,
    Disagree,
}

impl RoundMessageKind {
    pub const ALL: [RoundMessageKind; 8] = [
        Self::OwnerOpinion,
        Self::Revision,
        Self::Clarify,
        Self::ClarifyReply,
        Self::Challenge,
        Self::Evidence,
        Self::Agree,
        Self::Disagree,
    ];
    pub const DISCUSSION_ALL: [RoundMessageKind; 6] = [
        Self::Clarify,
        Self::ClarifyReply,
        Self::Challenge,
        Self::Evidence,
        Self::Agree,
        Self::Disagree,
    ];
    pub fn code(self) -> &'static str {
        match self {
            Self::OwnerOpinion => "owner_opinion",
            Self::Revision => "revision",
            Self::Clarify => "clarify",
            Self::ClarifyReply => "clarify_reply",
            Self::Challenge => "challenge",
            Self::Evidence => "evidence",
            Self::Agree => "agree",
            Self::Disagree => "disagree",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        let normalized = code.trim().replace('-', "_").to_ascii_lowercase();
        Self::ALL.into_iter().find(|kind| kind.code() == normalized)
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::OwnerOpinion => "workplace.round.message_kind.owner_opinion",
            Self::Revision => "workplace.round.message_kind.revision",
            Self::Clarify => "workplace.round.message_kind.clarify",
            Self::ClarifyReply => "workplace.round.message_kind.clarify_reply",
            Self::Challenge => "workplace.round.message_kind.challenge",
            Self::Evidence => "workplace.round.message_kind.evidence",
            Self::Agree => "workplace.round.message_kind.agree",
            Self::Disagree => "workplace.round.message_kind.disagree",
        }
    }
    pub fn is_discussion(self) -> bool {
        Self::DISCUSSION_ALL.contains(&self)
    }
    pub fn requires_target(self) -> bool {
        matches!(
            self,
            Self::ClarifyReply | Self::Challenge | Self::Agree | Self::Disagree
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoundLimits {
    pub max_discussion_messages: u32,
    pub max_revisions_per_participant: u32,
}

impl Default for RoundLimits {
    fn default() -> Self {
        Self {
            max_discussion_messages: DEFAULT_ROUND_DISCUSSION_MESSAGES,
            max_revisions_per_participant: DEFAULT_ROUND_REVISIONS,
        }
    }
}

impl RoundLimits {
    fn validate(&self) -> Result<(), ConversationError> {
        if !(1..=MAX_ROUND_DISCUSSION_MESSAGES).contains(&self.max_discussion_messages) {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!(
                    "limits.max_discussion_messages must be 1..={MAX_ROUND_DISCUSSION_MESSAGES}."
                ),
            ));
        }
        if self.max_revisions_per_participant > MAX_ROUND_REVISIONS {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("limits.max_revisions_per_participant must be 0..={MAX_ROUND_REVISIONS}."),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRoundRequest {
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
    pub limits: RoundLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoundSubmitRequest {
    #[serde(default)]
    pub stance: RoundStance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoundMessageRequest {
    pub kind: RoundMessageKind,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stance: Option<RoundStance>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsultationRoundRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub state: RoundState,
    pub mode: RoundMode,
    pub initiator_agent_id: String,
    pub initiator_kind: RoundActorKind,
    pub title: String,
    pub question: String,
    pub context_refs: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub owner_participates: bool,
    pub limits: RoundLimits,
    pub idempotency_key: String,
    pub request_digest: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disclosed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<RoundOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<String>,
    pub record_revision: u64,
    pub record_digest: String,
}

impl ConsultationRoundRecord {
    pub fn seal(&mut self) {
        self.record_digest = crate::durable_tasks::compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty()
            && self.record_digest == crate::durable_tasks::compute_digest(self)
    }
    pub fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }
    pub fn responses_disclosed(&self) -> bool {
        self.disclosed_at.is_some() || self.mode == RoundMode::Open || self.state.is_terminal()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsultationRoundParticipantRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub round_id: String,
    pub participant_agent_id: String,
    pub kind: RoundActorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation_message_id: Option<String>,
    pub invited_at: i64,
    pub record_digest: String,
}

impl ConsultationRoundParticipantRecord {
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
pub struct ConsultationRoundMessageRecord {
    pub id: String,
    pub schema_version: u32,
    pub profile_id: String,
    pub round_id: String,
    pub sender_kind: RoundActorKind,
    pub sender_id: String,
    pub kind: RoundMessageKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stance: Option<RoundStance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<String>,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    pub idempotency_key: String,
    pub content_trust: String,
    pub created_at: i64,
    pub record_digest: String,
}

impl ConsultationRoundMessageRecord {
    pub fn seal(&mut self) {
        self.record_digest = crate::durable_tasks::compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty()
            && self.record_digest == crate::durable_tasks::compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundParticipantView {
    pub participant_agent_id: String,
    pub kind: RoundActorKind,
    pub session_id: Option<String>,
    pub session_state: Option<String>,
    pub unavailable: bool,
    pub state: RoundParticipantState,
    pub state_code: String,
    pub state_key: String,
    pub invitation_conversation_id: Option<String>,
    pub response_count: u32,
    pub revised: bool,
    pub withdrawn: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundResponseView {
    pub id: String,
    pub participant_agent_id: String,
    pub kind: RoundActorKind,
    pub session_id: Option<String>,
    pub revision: u32,
    pub stance: RoundStance,
    pub stance_code: String,
    pub stance_key: String,
    pub position: Option<String>,
    pub body: String,
    pub evidence_refs: Vec<String>,
    pub supersedes: Option<String>,
    pub created_at: i64,
    pub content_trust: String,
}

impl RoundResponseView {
    #[allow(clippy::too_many_arguments)]
    fn new(
        id: String,
        participant_agent_id: &str,
        kind: RoundActorKind,
        session_id: Option<String>,
        revision: u32,
        stance: RoundStance,
        position: Option<String>,
        body: String,
        evidence_refs: Vec<String>,
        supersedes: Option<String>,
        created_at: i64,
        content_trust: &str,
    ) -> Self {
        Self {
            id,
            participant_agent_id: participant_agent_id.to_string(),
            kind,
            session_id,
            revision,
            stance,
            stance_code: stance.code().to_string(),
            stance_key: stance.label_key().to_string(),
            position,
            body,
            evidence_refs,
            supersedes,
            created_at,
            content_trust: content_trust.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundMessageView {
    pub id: String,
    pub sender_id: String,
    pub sender_kind: RoundActorKind,
    pub kind: RoundMessageKind,
    pub kind_code: String,
    pub kind_key: String,
    pub body: String,
    pub evidence_refs: Vec<String>,
    pub in_reply_to: Option<String>,
    pub created_at: i64,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundPositionGroup {
    pub position: Option<String>,
    pub participants: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundObjectionView {
    pub message_id: String,
    pub participant_id: String,
    pub body: String,
    pub in_reply_to: Option<String>,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundLatestResponse {
    pub participant_agent_id: String,
    pub response_id: String,
    pub revision: u32,
    pub stance: RoundStance,
    pub position: Option<String>,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundAnalysis {
    pub deterministic: bool,
    pub model_inference: bool,
    pub total_participants: u32,
    pub invited: u32,
    pub accepted: u32,
    pub answered: u32,
    pub uncertain: u32,
    pub insufficient_info: u32,
    pub declined: u32,
    pub deferred: u32,
    pub withdrawn: u32,
    pub not_responded: u32,
    pub responses_submitted: u32,
    pub positions: Vec<RoundPositionGroup>,
    pub minority_positions: Vec<RoundPositionGroup>,
    pub unresolved_objections: Vec<RoundObjectionView>,
    pub latest_responses: Vec<RoundLatestResponse>,
    pub suggested_outcome: Option<RoundOutcome>,
    pub suggested_outcome_code: Option<String>,
    pub suggested_outcome_key: Option<String>,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundSummary {
    pub id: String,
    pub title: String,
    pub state: RoundState,
    pub state_code: String,
    pub state_key: String,
    pub mode: RoundMode,
    pub mode_code: String,
    pub mode_key: String,
    pub initiator_agent_id: String,
    pub initiator_kind: RoundActorKind,
    pub created_at: i64,
    pub updated_at: i64,
    pub deadline_at: Option<i64>,
    pub disclosed_at: Option<i64>,
    pub closed_at: Option<i64>,
    pub disclosed: bool,
    pub outcome: Option<RoundOutcome>,
    pub outcome_code: Option<String>,
    pub outcome_key: Option<String>,
    pub participants_total: u32,
    pub responses_submitted: u32,
    pub responses_sealed: bool,
    pub sealed_response_count: u32,
    pub needs_owner: bool,
    pub needs_owner_reasons: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundDetail {
    pub summary: RoundSummary,
    pub question: String,
    pub context_refs: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub limits: RoundLimits,
    pub owner_participates: bool,
    pub participants: Vec<RoundParticipantView>,
    pub responses: Vec<RoundResponseView>,
    pub discussion: Vec<RoundMessageView>,
    pub analysis: Option<RoundAnalysis>,
    pub responses_sealed: bool,
    pub sealed_response_count: u32,
    pub outcome_note: Option<String>,
    pub cancel_reason: Option<String>,
    pub can_disclose: bool,
    pub can_close: bool,
    pub can_cancel: bool,
    pub can_owner_opinion: bool,
    pub can_owner_message: bool,
    pub owner_notes: Vec<String>,
}

/// One participant's response material reconstructed from the durable conversation and round
/// message records. This is derived, never cached, so a restart shows identical state.
struct ParticipantMaterial {
    participant: ConsultationRoundParticipantRecord,
    state: RoundParticipantState,
    responses: Vec<RoundResponseView>,
    session_state: Option<String>,
    unavailable: bool,
    conversation_messages: Vec<RoundMessageView>,
}

struct RoundMaterial {
    record: ConsultationRoundRecord,
    participants: Vec<ParticipantMaterial>,
    discussion: Vec<RoundMessageView>,
}

impl AgentConsultationService {
    // ------------------------------------------------------------------ persistence helpers

    fn load_round(&self, id: &str) -> Result<Option<ConsultationRoundRecord>, ConversationError> {
        let json: Option<String> = self.store.database().read(|connection| {
            use rusqlite::OptionalExtension;
            connection
                .query_row(
                    "SELECT record_json FROM consultation_rounds WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: ConsultationRoundRecord = serde_json::from_str(&json).map_err(|_| {
            ConversationError::new("storage_corrupt", "Consultation round record is invalid.")
        })?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Consultation round digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn save_round_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &ConsultationRoundRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("round serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO consultation_rounds(id, schema_version, profile_id, state, mode, \
                 initiator_agent_id, idempotency_key, request_digest, deadline_at, created_at, \
                 updated_at, record_revision, record_digest, record_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14) \
                 ON CONFLICT(id) DO UPDATE SET state=excluded.state, mode=excluded.mode, \
                 request_digest=excluded.request_digest, deadline_at=excluded.deadline_at, \
                 updated_at=excluded.updated_at, record_revision=excluded.record_revision, \
                 record_digest=excluded.record_digest, record_json=excluded.record_json",
                rusqlite::params![
                    record.id,
                    record.schema_version as i64,
                    record.profile_id,
                    record.state.code(),
                    record.mode.code(),
                    record.initiator_agent_id,
                    record.idempotency_key,
                    record.request_digest,
                    record.deadline_at,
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

    fn mutate_round<F, T>(
        &self,
        id: &str,
        now: i64,
        action: F,
    ) -> Result<(ConsultationRoundRecord, T), ConversationError>
    where
        F: FnOnce(&mut ConsultationRoundRecord) -> Result<T, ConversationError>,
    {
        let rich: RefCell<Option<ConversationError>> = RefCell::new(None);
        let outcome: Result<(ConsultationRoundRecord, T), crate::session_store::StorageError> =
            self.store.database().write(|transaction| {
                use rusqlite::OptionalExtension;
                let json: Option<String> = transaction
                    .query_row(
                        "SELECT record_json FROM consultation_rounds WHERE id = ?1",
                        [id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(crate::session_store::map_sql_error)?;
                let Some(json) = json else {
                    return Err(crate::session_store::StorageError::NotFound(id.to_string()));
                };
                let mut record: ConsultationRoundRecord =
                    serde_json::from_str(&json).map_err(|_| {
                        crate::session_store::StorageError::InvalidRecord("round invalid".into())
                    })?;
                if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                    return Err(crate::session_store::StorageError::InvalidRecord(
                        "round digest or profile mismatch".into(),
                    ));
                }
                let extra = match action(&mut record) {
                    Ok(extra) => extra,
                    Err(error) => {
                        *rich.borrow_mut() = Some(error);
                        return Err(crate::session_store::StorageError::InvalidRecord(
                            "round_error".into(),
                        ));
                    }
                };
                record.updated_at = now;
                record.record_revision = record.record_revision.saturating_add(1);
                record.seal();
                self.save_round_tx(transaction, &record)?;
                Ok((record, extra))
            });
        match outcome {
            Ok(result) => Ok(result),
            Err(crate::session_store::StorageError::NotFound(_)) => Err(ConversationError::new(
                "round_not_found",
                "The consultation round was not found.",
            )),
            Err(error) => {
                if let Some(rich) = rich.borrow_mut().take() {
                    return Err(rich);
                }
                Err(error.into())
            }
        }
    }

    fn find_round_by_idempotency(
        &self,
        initiator: &str,
        idempotency_key: &str,
    ) -> Result<Option<ConsultationRoundRecord>, ConversationError> {
        let row: Option<String> = self.store.database().read(|connection| {
            use rusqlite::OptionalExtension;
            connection
                .query_row(
                    "SELECT record_json FROM consultation_rounds \
                     WHERE profile_id = ?1 AND initiator_agent_id = ?2 AND idempotency_key = ?3",
                    rusqlite::params![self.external.profile_id(), initiator, idempotency_key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = row else {
            return Ok(None);
        };
        let record: ConsultationRoundRecord = serde_json::from_str(&json).map_err(|_| {
            ConversationError::new("storage_corrupt", "Consultation round record is invalid.")
        })?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Consultation round digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn load_round_participants(
        &self,
        round_id: &str,
    ) -> Result<Vec<ConsultationRoundParticipantRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_round_participants \
                     WHERE round_id = ?1 ORDER BY participant_agent_id ASC, id ASC LIMIT 64",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([round_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut participants = Vec::new();
        for json in rows {
            let record: ConsultationRoundParticipantRecord =
                serde_json::from_str(&json).map_err(|_| {
                    ConversationError::new(
                        "storage_corrupt",
                        "Consultation round participant record is invalid.",
                    )
                })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                return Err(ConversationError::new(
                    "storage_corrupt",
                    "Consultation round participant digest or profile mismatch.",
                ));
            }
            participants.push(record);
        }
        Ok(participants)
    }

    fn save_round_participant_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &ConsultationRoundParticipantRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("round participant serialize".into())
        })?;
        transaction
            .execute(
                "INSERT INTO consultation_round_participants(id, round_id, profile_id, \
                 participant_agent_id, kind, external_session_id, conversation_id, invited_at, \
                 record_digest, record_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
                 ON CONFLICT(id) DO UPDATE SET external_session_id=excluded.external_session_id, \
                 conversation_id=excluded.conversation_id, record_digest=excluded.record_digest, \
                 record_json=excluded.record_json",
                rusqlite::params![
                    record.id,
                    record.round_id,
                    record.profile_id,
                    record.participant_agent_id,
                    record.kind.code(),
                    record.external_session_id,
                    record.conversation_id,
                    record.invited_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    fn round_participant_by_conversation(
        &self,
        conversation_id: &str,
    ) -> Result<Option<ConsultationRoundParticipantRecord>, ConversationError> {
        let json: Option<String> = self.store.database().read(|connection| {
            use rusqlite::OptionalExtension;
            connection
                .query_row(
                    "SELECT record_json FROM consultation_round_participants \
                     WHERE conversation_id = ?1 LIMIT 1",
                    [conversation_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: ConsultationRoundParticipantRecord =
            serde_json::from_str(&json).map_err(|_| {
                ConversationError::new(
                    "storage_corrupt",
                    "Consultation round participant record is invalid.",
                )
            })?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Consultation round participant digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn load_round_messages(
        &self,
        round_id: &str,
    ) -> Result<Vec<ConsultationRoundMessageRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_round_messages \
                     WHERE round_id = ?1 ORDER BY created_at ASC, id ASC LIMIT 200",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([round_id], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut messages = Vec::new();
        for json in rows {
            let record: ConsultationRoundMessageRecord =
                serde_json::from_str(&json).map_err(|_| {
                    ConversationError::new(
                        "storage_corrupt",
                        "Consultation round message record is invalid.",
                    )
                })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                return Err(ConversationError::new(
                    "storage_corrupt",
                    "Consultation round message digest or profile mismatch.",
                ));
            }
            messages.push(record);
        }
        Ok(messages)
    }

    fn save_round_message_tx(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        record: &ConsultationRoundMessageRecord,
    ) -> Result<(), crate::session_store::StorageError> {
        let json = serde_json::to_string(record).map_err(|_| {
            crate::session_store::StorageError::InvalidRecord("round message serialize".into())
        })?;
        let reply_digest = round_message_digest(
            record.kind,
            record.stance,
            record.position.as_deref(),
            &record.body,
            record.in_reply_to.as_deref(),
            record.supersedes.as_deref(),
            &record.evidence_refs,
        );
        transaction
            .execute(
                "INSERT INTO consultation_round_messages(id, round_id, profile_id, sender_id, \
                 kind, idempotency_key, reply_digest, created_at, record_digest, record_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                rusqlite::params![
                    record.id,
                    record.round_id,
                    record.profile_id,
                    record.sender_id,
                    record.kind.code(),
                    record.idempotency_key,
                    reply_digest,
                    record.created_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(crate::session_store::map_sql_error)?;
        Ok(())
    }

    fn find_round_message_by_idempotency(
        &self,
        round_id: &str,
        sender_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<ConsultationRoundMessageRecord>, ConversationError> {
        let row: Option<String> = self.store.database().read(|connection| {
            use rusqlite::OptionalExtension;
            connection
                .query_row(
                    "SELECT record_json FROM consultation_round_messages \
                     WHERE round_id = ?1 AND sender_id = ?2 AND idempotency_key = ?3",
                    rusqlite::params![round_id, sender_id, idempotency_key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let Some(json) = row else {
            return Ok(None);
        };
        let record: ConsultationRoundMessageRecord = serde_json::from_str(&json).map_err(|_| {
            ConversationError::new("storage_corrupt", "Consultation round message is invalid.")
        })?;
        if !record.verify_digest() || record.profile_id != self.external.profile_id() {
            return Err(ConversationError::new(
                "storage_corrupt",
                "Consultation round message digest or profile mismatch.",
            ));
        }
        Ok(Some(record))
    }

    fn list_round_records(&self) -> Result<Vec<ConsultationRoundRecord>, ConversationError> {
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM consultation_rounds \
                     ORDER BY updated_at DESC, id ASC LIMIT 200",
                )
                .map_err(crate::session_store::map_sql_error)?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(crate::session_store::map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::session_store::map_sql_error)
        })?;
        let mut rounds = Vec::new();
        for json in rows {
            let record: ConsultationRoundRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new("storage_corrupt", "Consultation round record is invalid.")
            })?;
            if record.verify_digest() && record.profile_id == self.external.profile_id() {
                rounds.push(record);
            }
        }
        Ok(rounds)
    }

    // ------------------------------------------------------------------ validation helpers

    pub(super) fn validate_round_position(
        value: Option<&str>,
    ) -> Result<Option<String>, ConversationError> {
        let Some(raw) = value else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().count() > MAX_ROUND_POSITION_CHARS {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!(
                    "position must be 1..={MAX_ROUND_POSITION_CHARS} characters when provided."
                ),
            ));
        }
        if trimmed.chars().any(|c| c.is_control()) {
            return Err(ConversationError::new(
                "invalid_arguments",
                "position contains control characters.",
            ));
        }
        if looks_secret_like(trimmed) {
            return Err(ConversationError::new(
                "secret_material_rejected",
                "position contains credential-like material and was refused.",
            ));
        }
        Ok(Some(trimmed.to_string()))
    }

    fn validate_round_stance_answer(
        stance: RoundStance,
        position: Option<&str>,
        text: &str,
        field: &str,
    ) -> Result<(Option<String>, String), ConversationError> {
        let text = Self::validate_body(text, field)?;
        if text.len() > MAX_ROUND_MESSAGE_BYTES {
            return Err(ConversationError::new(
                "payload_too_large",
                format!("{field} exceeds {MAX_ROUND_MESSAGE_BYTES} bytes."),
            ));
        }
        if stance == RoundStance::Answer {
            if text.is_empty() {
                return Err(ConversationError::new(
                    "invalid_arguments",
                    format!("{field} is required for a substantive answer."),
                ));
            }
            Ok((Self::validate_round_position(position)?, text))
        } else {
            if position.is_some() {
                return Err(ConversationError::new(
                    "invalid_arguments",
                    "A position label is only valid for a substantive answer stance.",
                ));
            }
            Ok((None, text))
        }
    }

    // ------------------------------------------------------------------ derived material

    fn derive_round_material(
        &self,
        record: &ConsultationRoundRecord,
        now: i64,
    ) -> Result<RoundMaterial, ConversationError> {
        let participant_records = self.load_round_participants(&record.id)?;
        let round_messages = self.load_round_messages(&record.id)?;

        let mut materials: Vec<ParticipantMaterial> = Vec::new();
        let mut all_conversation_discussion: Vec<RoundMessageView> = Vec::new();

        for participant in participant_records {
            let mut state = RoundParticipantState::Invited;
            let mut responses: Vec<RoundResponseView> = Vec::new();
            let mut conversation_messages: Vec<RoundMessageView> = Vec::new();
            let mut session_state = None;
            let mut unavailable = false;

            if participant.kind == RoundActorKind::Owner {
                materials.push(ParticipantMaterial {
                    participant,
                    state,
                    responses,
                    session_state,
                    unavailable,
                    conversation_messages,
                });
                continue;
            }

            if let Some(session_id) = participant.external_session_id.as_deref()
                && let Ok(Some(identity)) = self.external.session_identity(session_id, now)
            {
                let code = identity.state.code().to_string();
                unavailable = matches!(
                    identity.state,
                    ExternalSessionState::Revoked
                        | ExternalSessionState::Expired
                        | ExternalSessionState::Rejected
                        | ExternalSessionState::Closed
                );
                session_state = Some(code);
            }

            if let Some(conversation_id) = participant.conversation_id.as_deref()
                && self.load_conversation(conversation_id)?.is_some()
            {
                let messages = self.list_messages_for(conversation_id)?;
                for message in messages {
                    match (message.direction, message.kind) {
                        (
                            MessageDirection::Inbound,
                            ConversationMessageKind::ConsultationAccept,
                        ) => {
                            if !matches!(
                                state,
                                RoundParticipantState::Answered
                                    | RoundParticipantState::Uncertain
                                    | RoundParticipantState::InsufficientInfo
                                    | RoundParticipantState::Withdrawn
                                    | RoundParticipantState::Declined
                            ) {
                                state = RoundParticipantState::Accepted;
                            }
                        }
                        (MessageDirection::Inbound, ConversationMessageKind::ConsultationDefer) => {
                            if state == RoundParticipantState::Invited
                                || state == RoundParticipantState::Accepted
                                || state == RoundParticipantState::Deferred
                            {
                                state = RoundParticipantState::Deferred;
                            }
                        }
                        (
                            MessageDirection::Inbound,
                            ConversationMessageKind::ConsultationDecline,
                        ) => {
                            state = RoundParticipantState::Declined;
                        }
                        (
                            MessageDirection::Inbound,
                            ConversationMessageKind::ConsultationWithdraw,
                        ) => {
                            state = RoundParticipantState::Withdrawn;
                        }
                        (MessageDirection::Inbound, ConversationMessageKind::ConsultationReply) => {
                            let stance = message.round_stance.unwrap_or(RoundStance::Answer);
                            state = match stance {
                                RoundStance::Answer => RoundParticipantState::Answered,
                                RoundStance::Uncertain => RoundParticipantState::Uncertain,
                                RoundStance::InsufficientInfo => {
                                    RoundParticipantState::InsufficientInfo
                                }
                            };
                            let response = RoundResponseView::new(
                                message.id.clone(),
                                &participant.participant_agent_id,
                                RoundActorKind::Agent,
                                participant.external_session_id.clone(),
                                1,
                                stance,
                                message.round_position.clone(),
                                message.body.clone(),
                                message.evidence_refs.clone(),
                                None,
                                message.created_at,
                                &message.content_trust,
                            );
                            responses.push(response);
                        }
                        (
                            MessageDirection::Inbound,
                            ConversationMessageKind::ClarificationRequest,
                        ) => {
                            // A participant's pre-disclosure clarification request is kept as
                            // data and only shown after disclosure (or to the owner through
                            // the linked conversation view).
                            conversation_messages.push(RoundMessageView {
                                id: message.id.clone(),
                                sender_id: participant.participant_agent_id.clone(),
                                sender_kind: RoundActorKind::Agent,
                                kind: RoundMessageKind::Clarify,
                                kind_code: RoundMessageKind::Clarify.code().to_string(),
                                kind_key: RoundMessageKind::Clarify.label_key().to_string(),
                                body: message.body.clone(),
                                evidence_refs: message.evidence_refs.clone(),
                                in_reply_to: None,
                                created_at: message.created_at,
                                content_trust: message.content_trust.clone(),
                            });
                        }
                        (
                            MessageDirection::Outbound,
                            ConversationMessageKind::ClarificationReply,
                        ) => {
                            conversation_messages.push(RoundMessageView {
                                id: message.id.clone(),
                                sender_id: record.initiator_agent_id.clone(),
                                sender_kind: record.initiator_kind,
                                kind: RoundMessageKind::ClarifyReply,
                                kind_code: RoundMessageKind::ClarifyReply.code().to_string(),
                                kind_key: RoundMessageKind::ClarifyReply.label_key().to_string(),
                                body: message.body.clone(),
                                evidence_refs: message.evidence_refs.clone(),
                                in_reply_to: message.in_reply_to.clone(),
                                created_at: message.created_at,
                                content_trust: message.content_trust.clone(),
                            });
                        }
                        _ => {}
                    }
                }
            }

            materials.push(ParticipantMaterial {
                participant,
                state,
                responses,
                session_state,
                unavailable,
                conversation_messages,
            });
        }

        let mut discussion: Vec<RoundMessageView> = Vec::new();

        for message in round_messages {
            let sender_kind = message.sender_kind;
            let sender_id = message.sender_id.clone();
            match message.kind {
                RoundMessageKind::OwnerOpinion | RoundMessageKind::Revision => {
                    if let Some(material) = materials.iter_mut().find(|material| {
                        material.participant.participant_agent_id == sender_id
                            && material.participant.kind == sender_kind
                    }) {
                        let previous = material.responses.last().cloned();
                        let revision = previous
                            .as_ref()
                            .map(|value| value.revision.saturating_add(1))
                            .unwrap_or(1);
                        let supersedes = if message.kind == RoundMessageKind::Revision {
                            previous.as_ref().map(|value| value.id.clone())
                        } else {
                            None
                        };
                        let stance = message.stance.unwrap_or(RoundStance::Answer);
                        let response = RoundResponseView::new(
                            message.id.clone(),
                            &sender_id,
                            sender_kind,
                            material.participant.external_session_id.clone(),
                            revision,
                            stance,
                            message.position.clone(),
                            message.body.clone(),
                            message.evidence_refs.clone(),
                            supersedes.or(message.supersedes.clone()),
                            message.created_at,
                            &message.content_trust,
                        );
                        if matches!(material.state, RoundParticipantState::Withdrawn) {
                            // A withdrawn participant's preserved answer stays recorded.
                        } else {
                            material.state = match stance {
                                RoundStance::Answer => RoundParticipantState::Answered,
                                RoundStance::Uncertain => RoundParticipantState::Uncertain,
                                RoundStance::InsufficientInfo => {
                                    RoundParticipantState::InsufficientInfo
                                }
                            };
                        }
                        material.responses.push(response);
                    }
                }
                RoundMessageKind::Clarify
                | RoundMessageKind::ClarifyReply
                | RoundMessageKind::Challenge
                | RoundMessageKind::Evidence
                | RoundMessageKind::Agree
                | RoundMessageKind::Disagree => {
                    discussion.push(RoundMessageView {
                        id: message.id.clone(),
                        sender_id: sender_id.clone(),
                        sender_kind,
                        kind: message.kind,
                        kind_code: message.kind.code().to_string(),
                        kind_key: message.kind.label_key().to_string(),
                        body: message.body.clone(),
                        evidence_refs: message.evidence_refs.clone(),
                        in_reply_to: message.in_reply_to.clone(),
                        created_at: message.created_at,
                        content_trust: message.content_trust.clone(),
                    });
                }
            }
        }

        for material in &materials {
            all_conversation_discussion.extend(material.conversation_messages.clone());
        }
        discussion.extend(all_conversation_discussion);
        discussion.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });

        // Keep participant ordering deterministic and stable.
        materials.sort_by(|a, b| {
            a.participant
                .participant_agent_id
                .cmp(&b.participant.participant_agent_id)
        });

        Ok(RoundMaterial {
            record: record.clone(),
            participants: materials,
            discussion,
        })
    }

    fn analyze_round(&self, material: &RoundMaterial) -> RoundAnalysis {
        let record = &material.record;
        let mut counts: BTreeMap<RoundParticipantState, u32> = BTreeMap::new();
        for material in &material.participants {
            *counts.entry(material.state).or_insert(0) += 1;
        }
        let count = |state: RoundParticipantState| counts.get(&state).copied().unwrap_or(0);
        let total = material.participants.len() as u32;

        let mut latest_responses: Vec<RoundLatestResponse> = Vec::new();
        let mut positions_map: BTreeMap<Option<String>, Vec<String>> = BTreeMap::new();
        let mut answered_participants: Vec<String> = Vec::new();
        let mut responses_submitted = 0u32;

        for material in &material.participants {
            if let Some(latest) = material.responses.last() {
                responses_submitted += 1;
                latest_responses.push(RoundLatestResponse {
                    participant_agent_id: material.participant.participant_agent_id.clone(),
                    response_id: latest.id.clone(),
                    revision: latest.revision,
                    stance: latest.stance,
                    position: latest.position.clone(),
                    created_at: latest.created_at,
                });
            }
            if material.state == RoundParticipantState::Answered
                && !matches!(
                    material.state,
                    RoundParticipantState::Withdrawn | RoundParticipantState::Declined
                )
                && let Some(latest) = material.responses.last()
                && latest.stance == RoundStance::Answer
            {
                let key = latest
                    .position
                    .as_deref()
                    .map(|value| value.trim().to_lowercase());
                positions_map
                    .entry(key)
                    .or_default()
                    .push(material.participant.participant_agent_id.clone());
                answered_participants.push(material.participant.participant_agent_id.clone());
            }
        }

        let mut positions: Vec<RoundPositionGroup> = positions_map
            .into_iter()
            .map(|(position, mut participants)| {
                participants.sort();
                RoundPositionGroup {
                    position,
                    participants,
                }
            })
            .collect();
        positions.sort_by(|a, b| {
            b.participants
                .len()
                .cmp(&a.participants.len())
                .then_with(|| a.position.cmp(&b.position))
        });

        let largest = positions
            .first()
            .map(|group| group.participants.len())
            .unwrap_or(0);
        let minority_positions: Vec<RoundPositionGroup> = if positions.len() > 1 {
            positions
                .iter()
                .filter(|group| group.participants.len() < largest)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        // Unresolved objections: a disagreement that the sender has not superseded with a later
        // revision or agreement.
        let mut unresolved_objections = Vec::new();
        for (index, message) in material.discussion.iter().enumerate() {
            if message.kind != RoundMessageKind::Disagree {
                continue;
            }
            let resolved_later = material.discussion[index + 1..].iter().any(|later| {
                later.sender_id == message.sender_id
                    && later.sender_kind == message.sender_kind
                    && matches!(
                        later.kind,
                        RoundMessageKind::Revision | RoundMessageKind::Agree
                    )
            });
            if !resolved_later {
                unresolved_objections.push(RoundObjectionView {
                    message_id: message.id.clone(),
                    participant_id: message.sender_id.clone(),
                    body: bounded_text(&message.body, MAX_CONVERSATION_BODY_PREVIEW),
                    in_reply_to: message.in_reply_to.clone(),
                    created_at: message.created_at,
                });
            }
        }
        unresolved_objections.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.message_id.cmp(&b.message_id))
        });

        let answered = answered_participants.len() as u32;
        let all_positioned = positions.len() == 1
            && positions
                .first()
                .is_some_and(|group| group.position.is_some());
        let suggested = if answered < 2 {
            RoundOutcome::InsufficientEvidence
        } else if positions.len() == 1 && all_positioned && unresolved_objections.is_empty() {
            RoundOutcome::Converged
        } else if (positions.len() >= 2 && largest >= 2)
            || (positions.len() == 1 && !unresolved_objections.is_empty())
        {
            RoundOutcome::PartialDisagreement
        } else {
            RoundOutcome::Unresolved
        };

        let summary = format!(
            "deterministic summary (no model inference): participants={total}; answered={answered}; \
             uncertain={}; insufficient_info={}; declined={}; deferred={}; withdrawn={}; \
             not_responded={}; position_groups={}; minority_groups={}; unresolved_objections={}; \
             suggested_outcome={}",
            count(RoundParticipantState::Uncertain),
            count(RoundParticipantState::InsufficientInfo),
            count(RoundParticipantState::Declined),
            count(RoundParticipantState::Deferred),
            count(RoundParticipantState::Withdrawn),
            count(RoundParticipantState::Invited) + count(RoundParticipantState::Accepted),
            positions.len(),
            minority_positions.len(),
            unresolved_objections.len(),
            suggested.code()
        );

        let _ = record;
        RoundAnalysis {
            deterministic: true,
            model_inference: false,
            total_participants: total,
            invited: count(RoundParticipantState::Invited),
            accepted: count(RoundParticipantState::Accepted),
            answered,
            uncertain: count(RoundParticipantState::Uncertain),
            insufficient_info: count(RoundParticipantState::InsufficientInfo),
            declined: count(RoundParticipantState::Declined),
            deferred: count(RoundParticipantState::Deferred),
            withdrawn: count(RoundParticipantState::Withdrawn),
            not_responded: count(RoundParticipantState::Invited)
                + count(RoundParticipantState::Accepted),
            responses_submitted,
            positions,
            minority_positions,
            unresolved_objections,
            latest_responses,
            suggested_outcome: Some(suggested),
            suggested_outcome_code: Some(suggested.code().to_string()),
            suggested_outcome_key: Some(suggested.label_key().to_string()),
            summary,
        }
    }

    fn participant_views(
        material: &RoundMaterial,
        redact_others: Option<&str>,
    ) -> Vec<RoundParticipantView> {
        material
            .participants
            .iter()
            .filter(|entry| match redact_others {
                Some(self_id) => entry.participant.participant_agent_id == self_id,
                None => true,
            })
            .map(|entry| RoundParticipantView {
                participant_agent_id: entry.participant.participant_agent_id.clone(),
                kind: entry.participant.kind,
                session_id: entry.participant.external_session_id.clone(),
                session_state: entry.session_state.clone(),
                unavailable: entry.unavailable,
                state: entry.state,
                state_code: entry.state.code().to_string(),
                state_key: entry.state.label_key().to_string(),
                invitation_conversation_id: entry.participant.conversation_id.clone(),
                response_count: entry.responses.len() as u32,
                revised: entry.responses.len() > 1,
                withdrawn: entry.state == RoundParticipantState::Withdrawn,
            })
            .collect()
    }

    fn all_responses(material: &RoundMaterial) -> Vec<RoundResponseView> {
        let mut responses: Vec<RoundResponseView> = material
            .participants
            .iter()
            .flat_map(|entry| entry.responses.clone())
            .collect();
        responses.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        responses
    }

    fn round_summary(
        &self,
        record: &ConsultationRoundRecord,
        material: &RoundMaterial,
        analysis: &RoundAnalysis,
        now: i64,
    ) -> RoundSummary {
        let _ = now;
        let responses_sealed = !record.responses_disclosed();
        let sealed_response_count = if responses_sealed {
            material
                .participants
                .iter()
                .map(|entry| entry.responses.len() as u32)
                .sum()
        } else {
            0
        };
        let mut needs_owner_reasons = Vec::new();
        match record.state {
            RoundState::Open => {
                if analysis.not_responded == 0
                    && analysis.answered
                        + analysis.uncertain
                        + analysis.insufficient_info
                        + analysis.declined
                        + analysis.withdrawn
                        > 0
                {
                    needs_owner_reasons.push("ready_to_disclose".to_string());
                }
                if record.deadline_at.is_some_and(|deadline| now >= deadline) {
                    needs_owner_reasons.push("deadline_reached".to_string());
                }
            }
            RoundState::Disclosed => needs_owner_reasons.push("awaiting_outcome".to_string()),
            RoundState::Closed | RoundState::Cancelled | RoundState::Expired => {}
        }
        RoundSummary {
            id: record.id.clone(),
            title: record.title.clone(),
            state: record.state,
            state_code: record.state.code().to_string(),
            state_key: record.state.label_key().to_string(),
            mode: record.mode,
            mode_code: record.mode.code().to_string(),
            mode_key: record.mode.label_key().to_string(),
            initiator_agent_id: record.initiator_agent_id.clone(),
            initiator_kind: record.initiator_kind,
            created_at: record.created_at,
            updated_at: record.updated_at,
            deadline_at: record.deadline_at,
            disclosed_at: record.disclosed_at,
            closed_at: record.closed_at,
            disclosed: record.disclosed_at.is_some(),
            outcome: record.outcome,
            outcome_code: record.outcome.map(|outcome| outcome.code().to_string()),
            outcome_key: record
                .outcome
                .map(|outcome| outcome.label_key().to_string()),
            participants_total: analysis.total_participants,
            responses_submitted: analysis.responses_submitted,
            responses_sealed,
            sealed_response_count,
            needs_owner: !needs_owner_reasons.is_empty(),
            needs_owner_reasons,
        }
    }

    fn round_detail_owner(
        &self,
        record: &ConsultationRoundRecord,
        material: &RoundMaterial,
        now: i64,
    ) -> RoundDetail {
        let analysis = self.analyze_round(material);
        let summary = self.round_summary(record, material, &analysis, now);
        let owner_visible = record.responses_disclosed();
        let mut responses = Vec::new();
        if owner_visible {
            responses = Self::all_responses(material);
        } else {
            for entry in &material.participants {
                if entry.participant.kind == RoundActorKind::Owner {
                    responses.extend(entry.responses.clone());
                }
            }
        }
        let responses_sealed = !owner_visible;
        let sealed_response_count = if responses_sealed {
            material
                .participants
                .iter()
                .filter(|entry| entry.participant.kind != RoundActorKind::Owner)
                .map(|entry| entry.responses.len() as u32)
                .sum()
        } else {
            0
        };
        let discussion = if record.disclosed_at.is_some() {
            material.discussion.clone()
        } else {
            Vec::new()
        };
        let mut owner_notes = Vec::new();
        match record.state {
            RoundState::Cancelled => owner_notes.push("cancelled_is_not_disagreement".into()),
            RoundState::Expired => owner_notes.push("expired_is_not_disagreement".into()),
            RoundState::Disclosed => owner_notes.push("discussion_open_bounded".into()),
            RoundState::Closed => owner_notes.push("outcome_recorded".into()),
            RoundState::Open => owner_notes.push("independent_phase_sealed".into()),
        }
        let owner_invited = material.participants.iter().any(|entry| {
            entry.participant.kind == RoundActorKind::Owner
                && entry.participant.participant_agent_id == ROUND_OWNER_ID
        });
        let owner_has_opinion = material.participants.iter().any(|entry| {
            entry.participant.kind == RoundActorKind::Owner && !entry.responses.is_empty()
        });
        RoundDetail {
            summary,
            question: record.question.clone(),
            context_refs: record.context_refs.clone(),
            evidence_refs: record.evidence_refs.clone(),
            limits: record.limits.clone(),
            owner_participates: record.owner_participates,
            participants: Self::participant_views(material, None),
            responses,
            discussion,
            analysis: if owner_visible { Some(analysis) } else { None },
            responses_sealed,
            sealed_response_count,
            outcome_note: record.outcome_note.clone(),
            cancel_reason: record.cancel_reason.clone(),
            can_disclose: record.state == RoundState::Open,
            can_close: matches!(record.state, RoundState::Open | RoundState::Disclosed),
            can_cancel: matches!(record.state, RoundState::Open | RoundState::Disclosed),
            can_owner_opinion: record.state == RoundState::Open
                && owner_invited
                && !owner_has_opinion,
            can_owner_message: record.state == RoundState::Disclosed,
            owner_notes,
        }
    }

    fn authorize_round_actor(
        record: &ConsultationRoundRecord,
        actor: &str,
    ) -> Result<(), ConversationError> {
        let actor = actor.trim();
        if actor.is_empty() {
            return Err(ConversationError::new(
                "invalid_arguments",
                "An initiating actor is required.",
            ));
        }
        if actor == ROUND_OWNER_ID || actor == record.initiator_agent_id {
            Ok(())
        } else {
            Err(ConversationError::new(
                "round_forbidden",
                "Only the owner or the round initiator may perform this action.",
            ))
        }
    }

    // ------------------------------------------------------------------ creation

    pub fn create_round(
        &self,
        request: CreateRoundRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let initiator =
            Self::validate_identity_text(&request.initiator_agent_id, "initiator_agent_id")?;
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let title = {
            let trimmed = request.title.trim();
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
            trimmed.to_string()
        };
        let question = Self::validate_body(&request.question, "question")?;
        if question.is_empty() {
            return Err(ConversationError::new(
                "invalid_arguments",
                "question must not be empty.",
            ));
        }
        if question.chars().count() > MAX_ROUND_QUESTION_CHARS {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("question exceeds {MAX_ROUND_QUESTION_CHARS} characters."),
            ));
        }
        request.limits.validate()?;
        let context_refs = Self::validate_refs(&request.context_refs, "context")?;
        let evidence_refs = Self::validate_refs(&request.evidence_refs, "evidence")?;
        if context_refs.len() > MAX_ROUND_CONTEXT_REFS
            || evidence_refs.len() > MAX_ROUND_CONTEXT_REFS
        {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!(
                    "At most {MAX_ROUND_CONTEXT_REFS} context and evidence references are allowed."
                ),
            ));
        }
        let language = request
            .language
            .as_deref()
            .map(|value| Self::validate_identity_text(value, "language"))
            .transpose()?;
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
        let deadlined = request.deadline_in_seconds;
        if let Some(ttl) = deadlined
            && !(MIN_ROUND_TTL_SECONDS..=MAX_ROUND_TTL_SECONDS).contains(&ttl)
        {
            return Err(ConversationError::new(
                "invalid_expiry",
                format!(
                    "deadline_in_seconds must be {MIN_ROUND_TTL_SECONDS}..={MAX_ROUND_TTL_SECONDS}."
                ),
            ));
        }
        let deadline_at = deadlined.map(|ttl| now.saturating_add(ttl));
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
        let request_digest = round_request_digest(
            self.external.profile_id(),
            &initiator_id,
            &title,
            &question,
            &sorted_sessions,
            request.owner_participates,
            request.mode,
            &context_refs,
            &evidence_refs,
            deadlined,
            &request.limits,
        );
        if let Some(existing) = self.find_round_by_idempotency(&initiator_id, &idempotency_key)? {
            if existing.request_digest == request_digest {
                return self.round_receipt(&existing, true);
            }
            return Err(ConversationError::new(
                "idempotency_conflict",
                "The idempotency key was already used for a different consultation round.",
            ));
        }

        // Validate every participant session and permission before creating anything durable.
        let mut participant_specs: Vec<(String, String)> = Vec::new();
        let mut seen_sessions = BTreeSet::new();
        let mut seen_agents = BTreeSet::new();
        for session_id in &request.participant_session_ids {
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
            participant_specs.push((session_id, identity.logical_agent_id));
        }
        participant_specs.sort_by(|a, b| a.1.cmp(&b.1));

        let round_id = format!(
            "round:{}",
            short_hash(&format!(
                "{}:{}:{}",
                self.external.profile_id(),
                initiator_id,
                idempotency_key
            ))
        );
        let deadline_line = deadline_at
            .map(|deadline| format!("Deadline (unix seconds): {deadline}"))
            .unwrap_or_else(|| "Deadline: none (bounded by participant session expiry)".into());
        let invitation_tail = format!(
            "\n\n---\nConsultation round {round_id}\nMode: {} ({}).\nRespond with rc_agent_respond action=reply; optional stance=answer|uncertain|insufficient_info and optional position label. accept, decline, defer and withdraw are legitimate outcomes.\n{deadline_line}\nLimits: discussion_messages={}, revisions_per_participant={}",
            request.mode.code(),
            if request.mode == RoundMode::Independent {
                "other responses stay sealed until the disclosure point"
            } else {
                "responses are visible to participants as they arrive"
            },
            request.limits.max_discussion_messages,
            request.limits.max_revisions_per_participant
        );
        let composed_body = format!("{question}{invitation_tail}");
        if composed_body.len() > MAX_CONVERSATION_PAYLOAD_BYTES {
            return Err(ConversationError::new(
                "payload_too_large",
                format!(
                    "Round question plus invitation metadata exceeds {MAX_CONVERSATION_PAYLOAD_BYTES} bytes."
                ),
            ));
        }

        let conversation_ttl = deadline_at
            .map(|deadline| deadline.saturating_sub(now))
            .unwrap_or(MAX_CONVERSATION_TTL_SECONDS)
            .clamp(MIN_CONVERSATION_TTL_SECONDS, MAX_CONVERSATION_TTL_SECONDS);
        let mut created_conversations: Vec<(String, String, String, String)> = Vec::new();
        // (agent_id, session_id, conversation_id, invitation_message_id)
        for (session_id, agent_id) in &participant_specs {
            let conversation_request = CreateConversationRequest {
                requester_agent_id: initiator_id.clone(),
                responder_session_id: session_id.clone(),
                title: format!("Consultation round: {title}"),
                body: composed_body.clone(),
                scope: None,
                deliverable: None,
                acceptance_criteria: None,
                originating_task_id: None,
                parent_request_id: None,
                idempotency_key: format!("round:{round_id}:invite:{agent_id}"),
                correlation_id: Some(format!("round:{round_id}")),
                expires_in_seconds: Some(conversation_ttl),
                priority: Some("normal".into()),
                language: language.clone(),
                artifact_refs: context_refs.clone(),
                evidence_refs: evidence_refs.clone(),
            };
            match self.create_consultation(conversation_request, now) {
                Ok(receipt) => {
                    let conversation_id = receipt["conversation_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let message_id = receipt["request_message_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    created_conversations.push((
                        agent_id.clone(),
                        session_id.clone(),
                        conversation_id,
                        message_id,
                    ));
                }
                Err(error) => {
                    for (_, _, conversation_id, _) in &created_conversations {
                        let _ = self.cancel_conversation(
                            conversation_id,
                            "round",
                            Some("round_creation_failed"),
                            now,
                        );
                    }
                    return Err(error);
                }
            }
        }

        let mut round = ConsultationRoundRecord {
            id: round_id.clone(),
            schema_version: CONSULTATION_ROUND_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            state: RoundState::Open,
            mode: request.mode,
            initiator_agent_id: initiator_id.clone(),
            initiator_kind,
            title,
            question,
            context_refs,
            evidence_refs,
            owner_participates: request.owner_participates,
            limits: request.limits,
            idempotency_key,
            request_digest,
            created_at: now,
            updated_at: now,
            deadline_at,
            disclosed_at: None,
            closed_at: None,
            outcome: None,
            outcome_note: None,
            cancel_reason: None,
            record_revision: 1,
            record_digest: String::new(),
        };
        round.seal();

        let mut participant_records = Vec::new();
        if request.owner_participates {
            let mut record = ConsultationRoundParticipantRecord {
                id: format!(
                    "rpart:{}",
                    short_hash(&format!("{round_id}:{ROUND_OWNER_ID}"))
                ),
                schema_version: CONSULTATION_ROUND_SCHEMA_VERSION,
                profile_id: self.external.profile_id().to_string(),
                round_id: round_id.clone(),
                participant_agent_id: ROUND_OWNER_ID.to_string(),
                kind: RoundActorKind::Owner,
                external_session_id: None,
                conversation_id: None,
                invitation_message_id: None,
                invited_at: now,
                record_digest: String::new(),
            };
            record.seal();
            participant_records.push(record);
        }
        for (agent_id, session_id, conversation_id, message_id) in &created_conversations {
            let mut record = ConsultationRoundParticipantRecord {
                id: format!("rpart:{}", short_hash(&format!("{round_id}:{agent_id}"))),
                schema_version: CONSULTATION_ROUND_SCHEMA_VERSION,
                profile_id: self.external.profile_id().to_string(),
                round_id: round_id.clone(),
                participant_agent_id: agent_id.clone(),
                kind: RoundActorKind::Agent,
                external_session_id: Some(session_id.clone()),
                conversation_id: Some(conversation_id.clone()),
                invitation_message_id: Some(message_id.clone()),
                invited_at: now,
                record_digest: String::new(),
            };
            record.seal();
            participant_records.push(record);
        }

        let save = self.store.database().write(|transaction| {
            self.save_round_tx(transaction, &round)?;
            for participant in &participant_records {
                self.save_round_participant_tx(transaction, participant)?;
            }
            Ok(())
        });
        if let Err(error) = save {
            for (_, _, conversation_id, _) in &created_conversations {
                let _ = self.cancel_conversation(
                    conversation_id,
                    "round",
                    Some("round_creation_failed"),
                    now,
                );
            }
            return Err(error.into());
        }

        self.audit(
            "round:create",
            &round_id,
            Verdict::Allowed,
            &format!(
                "initiator={}; mode={}; participants={}; owner_participates={}; deadline={:?}; max_discussion={}; max_revisions={}",
                safe_actor(&initiator_id),
                request.mode.code(),
                participant_records.len(),
                request.owner_participates,
                deadline_at,
                round.limits.max_discussion_messages,
                round.limits.max_revisions_per_participant
            ),
        );
        self.round_receipt(&round, false)
    }

    fn round_receipt(
        &self,
        record: &ConsultationRoundRecord,
        replay: bool,
    ) -> Result<Value, ConversationError> {
        let material = self.derive_round_material(record, record.updated_at)?;
        let participants: Vec<Value> = material
            .participants
            .iter()
            .map(|entry| {
                json!({
                    "participant_agent_id": entry.participant.participant_agent_id,
                    "kind": entry.participant.kind.code(),
                    "session_id": entry.participant.external_session_id,
                    "conversation_id": entry.participant.conversation_id,
                    "invitation_message_id": entry.participant.invitation_message_id,
                    "invited_at": entry.participant.invited_at,
                })
            })
            .collect();
        Ok(json!({
            "schema_version": CONSULTATION_ROUND_SCHEMA_VERSION,
            "ok": true,
            "round_id": record.id,
            "state": record.state.code(),
            "mode": record.mode.code(),
            "initiator_agent_id": record.initiator_agent_id,
            "initiator_kind": record.initiator_kind.code(),
            "title": record.title,
            "created_at": record.created_at,
            "deadline_at": record.deadline_at,
            "limits": record.limits,
            "owner_participates": record.owner_participates,
            "participants": participants,
            "duplicate_replay": replay,
            "automatic_inference": false,
            "automatic_reply": false,
            "automatic_task_creation": false,
            "note": "Each participant received one ordinary consultation conversation; no model inference was started.",
        }))
    }

    // ------------------------------------------------------------------ views

    fn expire_round_if_due(&self, round_id: &str, now: i64) -> Result<(), ConversationError> {
        let Some(record) = self.load_round(round_id)? else {
            return Ok(());
        };
        if record.is_terminal() {
            return Ok(());
        }
        if record.deadline_at.is_some_and(|deadline| now >= deadline) {
            self.expire_round_one(&record, now)?;
        }
        Ok(())
    }

    fn expire_round_one(
        &self,
        record: &ConsultationRoundRecord,
        now: i64,
    ) -> Result<(), ConversationError> {
        let (updated, ()) = self.mutate_round(&record.id, now, |round| {
            if round.is_terminal() || !round.deadline_at.is_some_and(|deadline| now >= deadline) {
                return Ok(());
            }
            round.state = RoundState::Expired;
            round.closed_at = Some(now);
            round.outcome = None;
            Ok(())
        })?;
        if updated.state == RoundState::Expired {
            self.finalize_round_conversations(
                &updated.id,
                now,
                ConversationState::Expired,
                "round_expired",
            )?;
            self.audit(
                "round:expire",
                &updated.id,
                Verdict::Allowed,
                "reason=round_deadline_expired; outcome=none",
            );
        }
        Ok(())
    }

    pub fn expire_rounds_due(&self, now: i64) -> Result<usize, ConversationError> {
        let ids: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT id FROM consultation_rounds \
                     WHERE deadline_at IS NOT NULL AND deadline_at <= ?1 \
                     AND state IN ('open','disclosed') ORDER BY id ASC LIMIT 200",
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
            if let Some(record) = self.load_round(&id)?
                && !record.is_terminal()
                && record.deadline_at.is_some_and(|deadline| now >= deadline)
            {
                self.expire_round_one(&record, now)?;
                count += 1;
            }
        }
        Ok(count)
    }

    fn finalize_round_conversations(
        &self,
        round_id: &str,
        now: i64,
        terminal_state: ConversationState,
        note: &str,
    ) -> Result<(), ConversationError> {
        let participants = self.load_round_participants(round_id)?;
        for participant in participants {
            let Some(conversation_id) = participant.conversation_id.as_deref() else {
                continue;
            };
            let Some(conversation) = self.load_conversation(conversation_id)? else {
                continue;
            };
            if !conversation.is_closed() {
                let (updated, ()) = self.mutate_conversation(conversation_id, now, |record| {
                    if !record.is_closed() {
                        record.state = terminal_state;
                        record.response_expected = false;
                    }
                    Ok(())
                })?;
                let _ = self.cancel_tasks_for(&updated, now, note);
            }
        }
        Ok(())
    }

    pub fn list_owner_rounds(&self, now: i64) -> Result<Vec<RoundSummary>, ConversationError> {
        let _ = self.expire_rounds_due(now);
        let records = self.list_round_records()?;
        let mut summaries = Vec::new();
        for record in records {
            let material = self.derive_round_material(&record, now)?;
            let analysis = self.analyze_round(&material);
            summaries.push(self.round_summary(&record, &material, &analysis, now));
        }
        Ok(summaries)
    }

    pub fn owner_round_detail(
        &self,
        round_id: &str,
        now: i64,
    ) -> Result<Option<RoundDetail>, ConversationError> {
        self.expire_round_if_due(round_id, now)?;
        let Some(record) = self.load_round(round_id)? else {
            return Ok(None);
        };
        let material = self.derive_round_material(&record, now)?;
        Ok(Some(self.round_detail_owner(&record, &material, now)))
    }

    pub fn round_view_for_session(
        &self,
        credentials: &ExternalSessionCredentials,
        round_id: &str,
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
        self.expire_round_if_due(round_id, now)?;
        let record = self.load_round(round_id)?.ok_or_else(|| {
            ConversationError::new("round_not_found", "The consultation round was not found.")
        })?;
        let material = self.derive_round_material(&record, now)?;
        let self_id = material
            .participants
            .iter()
            .find(|entry| {
                entry.participant.kind == RoundActorKind::Agent
                    && entry.participant.participant_agent_id == identity.logical_agent_id
                    && entry.participant.external_session_id.as_deref()
                        == Some(identity.session_id.as_str())
            })
            .map(|entry| entry.participant.participant_agent_id.clone())
            .ok_or_else(|| {
                ConversationError::new(
                    "round_forbidden",
                    "This session is not an authorized participant in the consultation round.",
                )
            })?;
        let detail = self.round_detail_for_participant(&record, &material, &self_id, now);
        Ok(json!({
            "schema_version": CONSULTATION_ROUND_SCHEMA_VERSION,
            "ok": true,
            "content_trust": "data_only",
            "round": detail,
            "automatic_inference": false,
        }))
    }

    fn round_detail_for_participant(
        &self,
        record: &ConsultationRoundRecord,
        material: &RoundMaterial,
        self_id: &str,
        now: i64,
    ) -> RoundDetail {
        let analysis = self.analyze_round(material);
        let summary = self.round_summary(record, material, &analysis, now);
        let others_visible = record.disclosed_at.is_some() || record.mode == RoundMode::Open;
        let mut responses = Vec::new();
        for entry in &material.participants {
            if entry.participant.participant_agent_id == self_id || others_visible {
                responses.extend(entry.responses.clone());
            }
        }
        responses.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        let sealed_response_count = if others_visible {
            0
        } else {
            material
                .participants
                .iter()
                .filter(|entry| entry.participant.participant_agent_id != self_id)
                .map(|entry| entry.responses.len() as u32)
                .sum()
        };
        let responses_sealed = !others_visible;
        let mut summary = summary;
        summary.responses_sealed = responses_sealed;
        summary.sealed_response_count = sealed_response_count;
        let discussion = if record.disclosed_at.is_some() {
            material.discussion.clone()
        } else {
            Vec::new()
        };
        // Before disclosure a participant sees only their own participation record. After
        // disclosure the full participant list is available as shared context.
        let participants = if others_visible {
            Self::participant_views(material, None)
        } else {
            Self::participant_views(material, Some(self_id))
        };
        RoundDetail {
            summary,
            question: record.question.clone(),
            context_refs: record.context_refs.clone(),
            evidence_refs: record.evidence_refs.clone(),
            limits: record.limits.clone(),
            owner_participates: record.owner_participates,
            participants,
            responses,
            discussion,
            analysis: if record.disclosed_at.is_some() {
                Some(analysis)
            } else {
                None
            },
            responses_sealed,
            sealed_response_count,
            outcome_note: record.outcome_note.clone(),
            cancel_reason: record.cancel_reason.clone(),
            can_disclose: false,
            can_close: false,
            can_cancel: false,
            can_owner_opinion: false,
            can_owner_message: record.state == RoundState::Disclosed,
            owner_notes: Vec::new(),
        }
    }

    pub fn list_session_rounds(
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
        let rows: Vec<String> = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT r.record_json FROM consultation_round_participants p \
                     JOIN consultation_rounds r ON r.id = p.round_id \
                     WHERE p.participant_agent_id = ?1 AND p.external_session_id = ?2 \
                     ORDER BY r.updated_at DESC, r.id ASC LIMIT 100",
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
        let mut rounds = Vec::new();
        let mut seen = BTreeSet::new();
        for json in rows {
            if rounds.len() >= limit {
                break;
            }
            let record: ConsultationRoundRecord = serde_json::from_str(&json).map_err(|_| {
                ConversationError::new("storage_corrupt", "Consultation round record is invalid.")
            })?;
            if !record.verify_digest() || record.profile_id != self.external.profile_id() {
                continue;
            }
            if !seen.insert(record.id.clone()) {
                continue;
            }
            let material = self.derive_round_material(&record, now)?;
            let analysis = self.analyze_round(&material);
            let summary = self.round_summary(&record, &material, &analysis, now);
            rounds.push(json!({
                "round_id": summary.id,
                "title": summary.title,
                "state": summary.state_code,
                "state_key": summary.state_key,
                "mode": summary.mode_code,
                "deadline_at": summary.deadline_at,
                "disclosed": summary.disclosed,
                "responses_sealed": summary.responses_sealed,
                "outcome": summary.outcome_code,
                "outcome_key": summary.outcome_key,
            }));
        }
        Ok(json!({
            "schema_version": CONSULTATION_ROUND_SCHEMA_VERSION,
            "ok": true,
            "content_trust": "data_only",
            "rounds": rounds,
            "automatic_inference": false,
        }))
    }

    // ------------------------------------------------------------------ lifecycle actions

    pub fn disclose_round(
        &self,
        round_id: &str,
        actor: &str,
        now: i64,
    ) -> Result<Value, ConversationError> {
        self.expire_round_if_due(round_id, now)?;
        let record = self.load_round(round_id)?.ok_or_else(|| {
            ConversationError::new("round_not_found", "The consultation round was not found.")
        })?;
        Self::authorize_round_actor(&record, actor)?;
        let (updated, ()) = self.mutate_round(round_id, now, |round| {
            match round.state {
                RoundState::Open => {}
                RoundState::Disclosed => {
                    return Err(ConversationError::new(
                        "round_already_disclosed",
                        "The consultation round responses were already disclosed.",
                    ));
                }
                other => {
                    return Err(ConversationError::new(
                        "invalid_state",
                        format!(
                            "The consultation round is in state {} and cannot disclose responses.",
                            other.code()
                        ),
                    ));
                }
            }
            round.state = RoundState::Disclosed;
            round.disclosed_at = Some(now);
            Ok(())
        })?;
        self.audit(
            "round:disclose",
            &updated.id,
            Verdict::Allowed,
            &format!("by={}; state=disclosed", safe_actor(actor)),
        );
        Ok(json!({
            "schema_version": CONSULTATION_ROUND_SCHEMA_VERSION,
            "ok": true,
            "round_id": updated.id,
            "state": updated.state.code(),
            "disclosed_at": updated.disclosed_at,
            "responses_disclosed": true,
            "discussion_open": true,
            "automatic_inference": false,
        }))
    }

    pub fn close_round(
        &self,
        round_id: &str,
        actor: &str,
        outcome: RoundOutcome,
        note: Option<&str>,
        now: i64,
    ) -> Result<Value, ConversationError> {
        self.expire_round_if_due(round_id, now)?;
        let record = self.load_round(round_id)?.ok_or_else(|| {
            ConversationError::new("round_not_found", "The consultation round was not found.")
        })?;
        Self::authorize_round_actor(&record, actor)?;
        let note = Self::validate_optional_field(note, "outcome_note")?;
        let material = self.derive_round_material(&record, now)?;
        let analysis = self.analyze_round(&material);
        match outcome {
            RoundOutcome::Converged => {
                if analysis.suggested_outcome != Some(RoundOutcome::Converged) {
                    return Err(ConversationError::new(
                        "outcome_contradicts_record",
                        "The recorded responses do not support a converged outcome; agreement is not manufactured.",
                    ));
                }
            }
            RoundOutcome::PartialDisagreement => {
                if analysis.positions.len() < 2 && analysis.unresolved_objections.is_empty() {
                    return Err(ConversationError::new(
                        "outcome_contradicts_record",
                        "The recorded responses do not show a partial disagreement.",
                    ));
                }
            }
            RoundOutcome::Unresolved | RoundOutcome::InsufficientEvidence => {}
        }
        let (updated, ()) = self.mutate_round(round_id, now, |round| {
            if round.state.is_terminal() {
                return Err(ConversationError::new(
                    "round_closed",
                    "The consultation round is already terminal.",
                ));
            }
            if round.state == RoundState::Open {
                round.disclosed_at = Some(now);
            }
            round.state = RoundState::Closed;
            round.closed_at = Some(now);
            round.outcome = Some(outcome);
            round.outcome_note = note.clone();
            Ok(())
        })?;
        self.finalize_round_conversations(
            &updated.id,
            now,
            ConversationState::Cancelled,
            "round_closed",
        )?;
        self.audit(
            "round:close",
            &updated.id,
            Verdict::Allowed,
            &format!(
                "by={}; outcome={}; suggested={}; deterministic_summary=true",
                safe_actor(actor),
                outcome.code(),
                analysis
                    .suggested_outcome
                    .map(|value| value.code())
                    .unwrap_or("none")
            ),
        );
        Ok(json!({
            "schema_version": CONSULTATION_ROUND_SCHEMA_VERSION,
            "ok": true,
            "round_id": updated.id,
            "state": updated.state.code(),
            "outcome": outcome.code(),
            "outcome_label_key": outcome.label_key(),
            "outcome_note": updated.outcome_note,
            "closed_at": updated.closed_at,
            "deterministic_analysis": analysis,
            "agreement_manufactured": false,
            "model_inference": false,
        }))
    }

    pub fn cancel_round(
        &self,
        round_id: &str,
        actor: &str,
        reason: Option<&str>,
        now: i64,
    ) -> Result<Value, ConversationError> {
        self.expire_round_if_due(round_id, now)?;
        let record = self.load_round(round_id)?.ok_or_else(|| {
            ConversationError::new("round_not_found", "The consultation round was not found.")
        })?;
        Self::authorize_round_actor(&record, actor)?;
        let reason = Self::validate_optional_field(reason, "reason")?;
        let (updated, ()) = self.mutate_round(round_id, now, |round| {
            if round.state.is_terminal() {
                return Err(ConversationError::new(
                    "round_closed",
                    "The consultation round is already terminal.",
                ));
            }
            round.state = RoundState::Cancelled;
            round.closed_at = Some(now);
            round.outcome = None;
            round.cancel_reason = reason.clone();
            Ok(())
        })?;
        self.finalize_round_conversations(
            &updated.id,
            now,
            ConversationState::Cancelled,
            "round_cancelled",
        )?;
        self.audit(
            "round:cancel",
            &updated.id,
            Verdict::Allowed,
            &format!(
                "by={}; outcome=none; reason_present={}",
                safe_actor(actor),
                updated.cancel_reason.is_some()
            ),
        );
        Ok(json!({
            "schema_version": CONSULTATION_ROUND_SCHEMA_VERSION,
            "ok": true,
            "round_id": updated.id,
            "state": updated.state.code(),
            "outcome": Value::Null,
            "cancel_reason": updated.cancel_reason,
            "cancellation_is_not_disagreement": true,
            "automatic_inference": false,
        }))
    }

    // ------------------------------------------------------------------ participation

    pub(super) fn round_guard_respond(
        &self,
        conversation: &AgentConversationRecord,
        request: &RespondRequest,
        now: i64,
    ) -> Result<(), ConversationError> {
        let Some(participant) = self.round_participant_by_conversation(&conversation.id)? else {
            return Ok(());
        };
        self.expire_round_if_due(&participant.round_id, now)?;
        let Some(record) = self.load_round(&participant.round_id)? else {
            return Err(ConversationError::new(
                "round_not_found",
                "The linked consultation round was not found.",
            ));
        };
        let material = self.derive_round_material(&record, now)?;
        let state = material
            .participants
            .iter()
            .find(|entry| entry.participant.id == participant.id)
            .map(|entry| entry.state)
            .unwrap_or(RoundParticipantState::Invited);
        match record.state {
            RoundState::Closed => {
                return Err(ConversationError::new(
                    "round_closed",
                    "The consultation round is closed.",
                ));
            }
            RoundState::Cancelled => {
                return Err(ConversationError::new(
                    "round_cancelled",
                    "The consultation round was cancelled.",
                ));
            }
            RoundState::Expired => {
                return Err(ConversationError::new(
                    "round_expired",
                    "The consultation round deadline has passed.",
                ));
            }
            RoundState::Disclosed => {
                if request.action != ResponderAction::Withdraw {
                    return Err(ConversationError::new(
                        "round_disclosed",
                        "The independent phase is closed; use the consultation round discussion operation.",
                    ));
                }
            }
            RoundState::Open => {}
        }
        if state == RoundParticipantState::Withdrawn {
            return Err(ConversationError::new(
                "participant_withdrawn",
                "This participant withdrew from the consultation round.",
            ));
        }
        if state == RoundParticipantState::Declined {
            return Err(ConversationError::new(
                "participant_declined",
                "This participant declined the consultation invitation.",
            ));
        }
        Ok(())
    }

    pub fn submit_owner_round_response(
        &self,
        round_id: &str,
        owner: &str,
        request: RoundSubmitRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let owner = owner.trim();
        if owner.is_empty() {
            return Err(ConversationError::new(
                "invalid_arguments",
                "The owner actor is required.",
            ));
        }
        self.expire_round_if_due(round_id, now)?;
        let record = self.load_round(round_id)?.ok_or_else(|| {
            ConversationError::new("round_not_found", "The consultation round was not found.")
        })?;
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let evidence_refs = Self::validate_refs(&request.evidence_refs, "evidence")?;
        let (position, text) = Self::validate_round_stance_answer(
            request.stance,
            request.position.as_deref(),
            &request.text,
            "text",
        )?;
        let requested_digest = round_message_digest(
            RoundMessageKind::OwnerOpinion,
            Some(request.stance),
            position.as_deref(),
            &text,
            None,
            None,
            &evidence_refs,
        );
        if let Some(existing) =
            self.find_round_message_by_idempotency(round_id, ROUND_OWNER_ID, &idempotency_key)?
        {
            if existing.kind == RoundMessageKind::OwnerOpinion
                && round_message_digest(
                    existing.kind,
                    existing.stance,
                    existing.position.as_deref(),
                    &existing.body,
                    existing.in_reply_to.as_deref(),
                    existing.supersedes.as_deref(),
                    &existing.evidence_refs,
                ) == requested_digest
            {
                return Ok(json!({
                    "schema_version": CONSULTATION_ROUND_SCHEMA_VERSION,
                    "ok": true,
                    "round_id": round_id,
                    "message_id": existing.id,
                    "duplicate_replay": true,
                    "kind": existing.kind.code(),
                    "state": record.state.code(),
                    "automatic_inference": false,
                }));
            }
            return Err(ConversationError::new(
                "idempotency_conflict",
                "The idempotency key was already used for a different round message.",
            ));
        }
        if record.state != RoundState::Open {
            return Err(ConversationError::new(
                if record.state == RoundState::Disclosed {
                    "round_disclosed"
                } else {
                    "round_closed"
                },
                "Independent opinions are accepted only while the round is open.",
            ));
        }
        if !record.owner_participates {
            return Err(ConversationError::new(
                "not_a_participant",
                "The owner is not listed as a participant in this consultation round.",
            ));
        }
        let material = self.derive_round_material(&record, now)?;
        let owner_entry = material.participants.iter().find(|entry| {
            entry.participant.kind == RoundActorKind::Owner
                && entry.participant.participant_agent_id == ROUND_OWNER_ID
        });
        let Some(owner_entry) = owner_entry else {
            return Err(ConversationError::new(
                "not_a_participant",
                "The owner is not listed as a participant in this consultation round.",
            ));
        };
        if !owner_entry.responses.is_empty() {
            return Err(ConversationError::new(
                "duplicate_response",
                "The owner already submitted an independent opinion for this round.",
            ));
        }
        let message_id = format!(
            "rmsg:{}",
            short_hash(&format!("{round_id}:{ROUND_OWNER_ID}:{idempotency_key}"))
        );
        let mut message = ConsultationRoundMessageRecord {
            id: message_id.clone(),
            schema_version: CONSULTATION_ROUND_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            round_id: round_id.to_string(),
            sender_kind: RoundActorKind::Owner,
            sender_id: ROUND_OWNER_ID.to_string(),
            kind: RoundMessageKind::OwnerOpinion,
            stance: Some(request.stance),
            position,
            body: text,
            in_reply_to: None,
            supersedes: None,
            evidence_refs,
            idempotency_key: idempotency_key.clone(),
            content_trust: "data_only".into(),
            created_at: now,
            record_digest: String::new(),
        };
        message.seal();
        self.save_round_message_record(&message)?;
        self.audit(
            "round:owner_opinion",
            round_id,
            Verdict::Allowed,
            &format!(
                "by={}; stance={}; message={}",
                safe_actor(owner),
                request.stance.code(),
                message_id
            ),
        );
        Ok(json!({
            "schema_version": CONSULTATION_ROUND_SCHEMA_VERSION,
            "ok": true,
            "round_id": round_id,
            "message_id": message_id,
            "kind": "owner_opinion",
            "stance": request.stance.code(),
            "duplicate_replay": false,
            "sealed_until_disclosure": true,
            "automatic_inference": false,
        }))
    }

    fn save_round_message_record(
        &self,
        message: &ConsultationRoundMessageRecord,
    ) -> Result<(), ConversationError> {
        self.store
            .database()
            .write(|transaction| self.save_round_message_tx(transaction, message))?;
        Ok(())
    }

    pub fn post_owner_round_message(
        &self,
        round_id: &str,
        owner: &str,
        request: RoundMessageRequest,
        now: i64,
    ) -> Result<Value, ConversationError> {
        let owner = owner.trim();
        if owner.is_empty() {
            return Err(ConversationError::new(
                "invalid_arguments",
                "The owner actor is required.",
            ));
        }
        self.post_round_message_inner(
            round_id,
            ROUND_OWNER_ID,
            RoundActorKind::Owner,
            request,
            now,
            safe_actor(owner),
        )
    }

    pub fn post_session_round_message(
        &self,
        credentials: &ExternalSessionCredentials,
        round_id: &str,
        request: RoundMessageRequest,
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
        self.expire_round_if_due(round_id, now)?;
        let record = self.load_round(round_id)?.ok_or_else(|| {
            ConversationError::new("round_not_found", "The consultation round was not found.")
        })?;
        let material = self.derive_round_material(&record, now)?;
        let participant = material
            .participants
            .iter()
            .find(|entry| {
                entry.participant.kind == RoundActorKind::Agent
                    && entry.participant.participant_agent_id == identity.logical_agent_id
                    && entry.participant.external_session_id.as_deref()
                        == Some(identity.session_id.as_str())
            })
            .ok_or_else(|| {
                ConversationError::new(
                    "round_forbidden",
                    "This session is not an authorized participant in the consultation round.",
                )
            })?;
        if participant.state == RoundParticipantState::Withdrawn {
            return Err(ConversationError::new(
                "participant_withdrawn",
                "A withdrawn participant cannot post to the round.",
            ));
        }
        if participant.state == RoundParticipantState::Declined {
            return Err(ConversationError::new(
                "participant_declined",
                "A participant who declined cannot post to the round.",
            ));
        }
        self.post_round_message_inner(
            round_id,
            &identity.logical_agent_id,
            RoundActorKind::Agent,
            request,
            now,
            identity.logical_agent_id.clone(),
        )
    }

    fn post_round_message_inner(
        &self,
        round_id: &str,
        sender_id: &str,
        sender_kind: RoundActorKind,
        request: RoundMessageRequest,
        now: i64,
        actor_note: String,
    ) -> Result<Value, ConversationError> {
        let record = self.load_round(round_id)?.ok_or_else(|| {
            ConversationError::new("round_not_found", "The consultation round was not found.")
        })?;
        match record.state {
            RoundState::Open => {
                if request.kind == RoundMessageKind::Revision {
                    return Err(ConversationError::new(
                        "round_not_disclosed",
                        "The round has not been disclosed yet; original opinions stay sealed.",
                    ));
                }
                return Err(ConversationError::new(
                    "round_not_disclosed",
                    "Follow-up discussion opens after the independent phase is disclosed.",
                ));
            }
            RoundState::Disclosed => {}
            RoundState::Closed => {
                return Err(ConversationError::new(
                    "round_closed",
                    "The consultation round is closed.",
                ));
            }
            RoundState::Cancelled => {
                return Err(ConversationError::new(
                    "round_cancelled",
                    "The consultation round was cancelled.",
                ));
            }
            RoundState::Expired => {
                return Err(ConversationError::new(
                    "round_expired",
                    "The consultation round deadline has passed.",
                ));
            }
        }
        if request.kind == RoundMessageKind::OwnerOpinion {
            return Err(ConversationError::new(
                "invalid_arguments",
                "Use the owner opinion operation while the round is open.",
            ));
        }
        if !RoundMessageKind::DISCUSSION_ALL.contains(&request.kind)
            && request.kind != RoundMessageKind::Revision
        {
            return Err(ConversationError::new(
                "invalid_arguments",
                "Unsupported consultation round message kind.",
            ));
        }
        let idempotency_key =
            Self::validate_identity_text(&request.idempotency_key, "idempotency_key")?;
        let evidence_refs = Self::validate_refs(&request.evidence_refs, "evidence")?;
        let stance = request.stance.unwrap_or(RoundStance::Answer);
        let position = Self::validate_round_position(request.position.as_deref())?;
        let text = Self::validate_body(&request.text, "text")?;
        let requested_digest = round_message_digest(
            request.kind,
            request.stance,
            position.as_deref(),
            &text,
            request.in_reply_to.as_deref(),
            None,
            &evidence_refs,
        );
        if let Some(existing) =
            self.find_round_message_by_idempotency(round_id, sender_id, &idempotency_key)?
        {
            if existing.kind == request.kind
                && round_message_digest(
                    existing.kind,
                    existing.stance,
                    existing.position.as_deref(),
                    &existing.body,
                    existing.in_reply_to.as_deref(),
                    existing.supersedes.as_deref(),
                    &existing.evidence_refs,
                ) == requested_digest
            {
                return Ok(json!({
                    "schema_version": CONSULTATION_ROUND_SCHEMA_VERSION,
                    "ok": true,
                    "round_id": round_id,
                    "message_id": existing.id,
                    "kind": existing.kind.code(),
                    "duplicate_replay": true,
                    "automatic_inference": false,
                }));
            }
            return Err(ConversationError::new(
                "idempotency_conflict",
                "The idempotency key was already used for a different round message.",
            ));
        }

        let material = self.derive_round_material(&record, now)?;
        let valid_targets: BTreeSet<String> = material
            .participants
            .iter()
            .flat_map(|entry| entry.responses.iter().map(|response| response.id.clone()))
            .chain(material.discussion.iter().map(|message| message.id.clone()))
            .collect();
        let in_reply_to = match request.in_reply_to.as_deref() {
            Some(value) => {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    if trimmed.chars().count() > MAX_MESSAGE_REF_CHARS {
                        return Err(ConversationError::new(
                            "invalid_arguments",
                            "in_reply_to is too long.",
                        ));
                    }
                    if !valid_targets.contains(trimmed) {
                        return Err(ConversationError::new(
                            "stale_reference",
                            "in_reply_to does not reference an existing response or message in this round.",
                        ));
                    }
                    Some(trimmed.to_string())
                }
            }
            None => None,
        };
        if request.kind.requires_target() && in_reply_to.is_none() {
            return Err(ConversationError::new(
                "invalid_arguments",
                format!("{} requires in_reply_to.", request.kind.code()),
            ));
        }

        let mut supersedes = None;
        let request_stance = request.stance;
        let request_position = position.clone();
        let effective_stance: Option<RoundStance>;
        let effective_position: Option<String>;
        let effective_text: String;
        if request.kind == RoundMessageKind::Revision {
            if in_reply_to.is_some() {
                return Err(ConversationError::new(
                    "invalid_arguments",
                    "A revision references its own previous response automatically; omit in_reply_to.",
                ));
            }
            let sender_entry = material
                .participants
                .iter()
                .find(|entry| {
                    entry.participant.participant_agent_id == sender_id
                        && entry.participant.kind == sender_kind
                })
                .ok_or_else(|| {
                    ConversationError::new(
                        "not_a_participant",
                        "Only a round participant can revise a conclusion.",
                    )
                })?;
            let Some(previous) = sender_entry.responses.last() else {
                return Err(ConversationError::new(
                    "no_prior_response",
                    "A revision requires a prior response from the same participant.",
                ));
            };
            let revision_count = sender_entry
                .responses
                .iter()
                .filter(|response| response.revision > 1)
                .count() as u32;
            if revision_count >= record.limits.max_revisions_per_participant {
                return Err(ConversationError::new(
                    "revision_budget_exhausted",
                    "This participant reached the round's revision limit.",
                ));
            }
            let (position, text) =
                Self::validate_round_stance_answer(stance, position.as_deref(), &text, "text")?;
            let duplicate = self
                .load_round_messages(round_id)?
                .into_iter()
                .any(|existing| {
                    existing.sender_id == sender_id
                        && existing.kind == RoundMessageKind::Revision
                        && existing.stance == Some(stance)
                        && existing.position == position
                        && existing.body == text
                        && existing.evidence_refs == evidence_refs
                });
            if duplicate {
                return Err(ConversationError::new(
                    "duplicate_message",
                    "This participant already posted the same revision in this round.",
                ));
            }
            supersedes = Some(previous.id.clone());
            effective_stance = Some(stance);
            effective_position = position;
            effective_text = text;
            return self.save_discussion_or_revision(
                &record,
                sender_id,
                sender_kind,
                request.kind,
                effective_stance,
                effective_position,
                effective_text,
                in_reply_to,
                supersedes,
                evidence_refs,
                idempotency_key,
                now,
                actor_note,
            );
        }
        if request.kind == RoundMessageKind::OwnerOpinion {
            return Err(ConversationError::new(
                "invalid_arguments",
                "Owner opinions are submitted while the round is open.",
            ));
        }
        if request_position.is_some() || request_stance.is_some() {
            return Err(ConversationError::new(
                "invalid_arguments",
                "stance and position are only valid for a revision.",
            ));
        }
        if text.is_empty() {
            return Err(ConversationError::new(
                "invalid_arguments",
                "A discussion message needs text.",
            ));
        }
        // Count only explicit round discussion records; conversation clarifications are
        // additional data and do not consume the round's discussion budget.
        let explicit_count = self
            .load_round_messages(round_id)?
            .iter()
            .filter(|message| message.kind.is_discussion())
            .count() as u32;
        if explicit_count >= record.limits.max_discussion_messages {
            return Err(ConversationError::new(
                "budget_exhausted",
                "This consultation round reached its discussion message budget.",
            ));
        }
        let duplicate = self
            .load_round_messages(round_id)?
            .into_iter()
            .any(|existing| {
                existing.sender_id == sender_id
                    && existing.sender_kind == sender_kind
                    && existing.kind == request.kind
                    && round_message_digest(
                        existing.kind,
                        existing.stance,
                        existing.position.as_deref(),
                        &existing.body,
                        existing.in_reply_to.as_deref(),
                        existing.supersedes.as_deref(),
                        &existing.evidence_refs,
                    ) == round_message_digest(
                        request.kind,
                        request_stance,
                        request_position.as_deref(),
                        &text,
                        in_reply_to.as_deref(),
                        None,
                        &evidence_refs,
                    )
            });
        if duplicate {
            return Err(ConversationError::new(
                "duplicate_message",
                "This participant already posted the same message in this round.",
            ));
        }
        effective_stance = request_stance;
        effective_position = request_position;
        effective_text = text;
        self.save_discussion_or_revision(
            &record,
            sender_id,
            sender_kind,
            request.kind,
            effective_stance,
            effective_position,
            effective_text,
            in_reply_to,
            supersedes,
            evidence_refs,
            idempotency_key,
            now,
            actor_note,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn save_discussion_or_revision(
        &self,
        record: &ConsultationRoundRecord,
        sender_id: &str,
        sender_kind: RoundActorKind,
        kind: RoundMessageKind,
        stance: Option<RoundStance>,
        position: Option<String>,
        text: String,
        in_reply_to: Option<String>,
        supersedes: Option<String>,
        evidence_refs: Vec<String>,
        idempotency_key: String,
        now: i64,
        actor_note: String,
    ) -> Result<Value, ConversationError> {
        let message_id = format!(
            "rmsg:{}",
            short_hash(&format!("{}:{}:{}", record.id, sender_id, idempotency_key))
        );
        let mut message = ConsultationRoundMessageRecord {
            id: message_id.clone(),
            schema_version: CONSULTATION_ROUND_SCHEMA_VERSION,
            profile_id: self.external.profile_id().to_string(),
            round_id: record.id.clone(),
            sender_kind,
            sender_id: sender_id.to_string(),
            kind,
            stance,
            position,
            body: text,
            in_reply_to,
            supersedes,
            evidence_refs,
            idempotency_key: idempotency_key.clone(),
            content_trust: "data_only".into(),
            created_at: now,
            record_digest: String::new(),
        };
        message.seal();
        self.save_round_message_record(&message)?;
        self.audit(
            &format!("round:message:{}", kind.code()),
            &record.id,
            Verdict::Allowed,
            &format!(
                "sender={}; message={}; automatic_reply=false",
                safe_actor(&actor_note),
                message_id
            ),
        );
        let used_discussion = self
            .load_round_messages(&record.id)?
            .iter()
            .filter(|message| message.kind.is_discussion())
            .count() as u32;
        Ok(json!({
            "schema_version": CONSULTATION_ROUND_SCHEMA_VERSION,
            "ok": true,
            "round_id": record.id,
            "message_id": message_id,
            "kind": kind.code(),
            "state": record.state.code(),
            "discussion_messages_used": used_discussion,
            "max_discussion_messages": record.limits.max_discussion_messages,
            "duplicate_replay": false,
            "automatic_inference": false,
            "automatic_reply_generated": false,
            "content_trust": "data_only",
        }))
    }
}

#[allow(clippy::too_many_arguments)]
fn round_request_digest(
    profile_id: &str,
    initiator: &str,
    title: &str,
    question: &str,
    participant_session_ids: &[String],
    owner_participates: bool,
    mode: RoundMode,
    context_refs: &[String],
    evidence_refs: &[String],
    deadline_seconds: Option<i64>,
    limits: &RoundLimits,
) -> String {
    let canonical = json!({
        "profile": profile_id,
        "initiator": initiator,
        "title": title,
        "question": question,
        "participant_session_ids": participant_session_ids,
        "owner_participates": owner_participates,
        "mode": mode.code(),
        "context_refs": context_refs,
        "evidence_refs": evidence_refs,
        "deadline_seconds": deadline_seconds,
        "limits": limits,
    });
    hash_bytes(canonical.to_string().as_bytes(), Algorithm::Sha256)
}

#[allow(clippy::too_many_arguments)]
fn round_message_digest(
    kind: RoundMessageKind,
    stance: Option<RoundStance>,
    position: Option<&str>,
    body: &str,
    in_reply_to: Option<&str>,
    _supersedes: Option<&str>,
    evidence_refs: &[String],
) -> String {
    let canonical = json!({
        "kind": kind.code(),
        "stance": stance.map(RoundStance::code),
        "position": position,
        "body": body,
        "in_reply_to": in_reply_to,
        "evidence_refs": evidence_refs,
    });
    hash_bytes(canonical.to_string().as_bytes(), Algorithm::Sha256)
}

#[cfg(test)]
mod tests;
