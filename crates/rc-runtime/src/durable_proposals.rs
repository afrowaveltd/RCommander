//! Durable owner-reviewable repair proposals (Milestone 2E.1).
//!
//! The SQLite-backed store is the persistent source of truth for proposal lifecycle, decision
//! history, effect intent and durable receipts. `agent_provider_tools::AgentProposalRegistry`
//! remains a small in-memory cache/view over these records; cache eviction never discards a
//! pending or uncertain durable record.
//!
//! Only the exact typed `AgentRepairProposal` is stored — never settings snapshots, credentials,
//! model conversations or model reasoning. Revert uses the existing bounded configuration-history
//! backup referenced by digest/version, so a restart can restore the exact before state without
//! persisting a second copy of the whole configuration in the database.

// Persistence transition methods intentionally take explicit typed fields (identity, expected
// revision, before/after evidence, decision, timestamp) rather than an opaque options bag; the
// trait boundary stays easier to audit for callers and future non-SQL backends.
#![allow(clippy::too_many_arguments)]

use crate::agent_provider_tools::{AgentRepairProposal, repair_kind_codes};
use crate::session_store::{
    DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT, SessionDatabase, StorageError, map_sql_error,
};
use rc_core::agent_tools::AgentToolPermission;
use rc_core::checksum::{Algorithm, hash_bytes};
use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, Transaction, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

/// Schema version of one persisted proposal record, independent of the database schema version.
pub const PROPOSAL_SCHEMA_VERSION: u32 = 1;
pub const PROPOSAL_TYPE_PROVIDER_REPAIR: &str = "provider.repair";
pub const PROPOSAL_DOMAIN_PROVIDER: &str = "provider";
pub const MAX_RECORD_BYTES: usize = 256 * 1024;
pub const MAX_DECISION_HISTORY: usize = 64;
pub const MAX_RECOVERY_DETAIL_CHARS: usize = 240;
pub const DEFAULT_TERMINAL_RETENTION_SECONDS: i64 = 90 * 24 * 60 * 60;
pub const DEFAULT_MAX_TERMINAL_RECORDS: usize = 500;

/// Lifecycle state persisted for a proposal. `Pending`/`Rejected`/`Applied`/`Reverted` match the
/// existing owner-review states; `Applying`/`Reverting`/`Uncertain` are durable crash-recovery
/// states that exist only in storage (a recovered uncertain record is surfaced in the owner UI
/// with an explicit reconciliation notice and cannot be applied).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DurableProposalState {
    Pending,
    Rejected,
    Applying,
    Applied,
    Reverting,
    Reverted,
    Uncertain,
}

impl DurableProposalState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Rejected => "rejected",
            Self::Applying => "applying",
            Self::Applied => "applied",
            Self::Reverting => "reverting",
            Self::Reverted => "reverted",
            Self::Uncertain => "uncertain",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        match code {
            "pending" => Some(Self::Pending),
            "rejected" => Some(Self::Rejected),
            "applying" => Some(Self::Applying),
            "applied" => Some(Self::Applied),
            "reverting" => Some(Self::Reverting),
            "reverted" => Some(Self::Reverted),
            "uncertain" => Some(Self::Uncertain),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Rejected | Self::Applied | Self::Reverted)
    }
}

/// Result of validating a recovered record against current reality.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryState {
    Valid,
    Stale,
    Expired,
    Revoked,
    Superseded,
    Unsupported,
    Unavailable,
    IntegrityInvalid,
    Uncertain,
}

impl RecoveryState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Stale => "stale",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
            Self::Superseded => "superseded",
            Self::Unsupported => "unsupported",
            Self::Unavailable => "unavailable",
            Self::IntegrityInvalid => "integrity_invalid",
            Self::Uncertain => "uncertain",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        match code {
            "valid" => Some(Self::Valid),
            "stale" => Some(Self::Stale),
            "expired" => Some(Self::Expired),
            "revoked" => Some(Self::Revoked),
            "superseded" => Some(Self::Superseded),
            "unsupported" => Some(Self::Unsupported),
            "unavailable" => Some(Self::Unavailable),
            "integrity_invalid" => Some(Self::IntegrityInvalid),
            "uncertain" => Some(Self::Uncertain),
            _ => None,
        }
    }

    pub fn is_valid(self) -> bool {
        self == Self::Valid
    }

    pub fn is_invalidated(self) -> bool {
        matches!(
            self,
            Self::Stale
                | Self::Expired
                | Self::Revoked
                | Self::Superseded
                | Self::Unavailable
                | Self::Unsupported
                | Self::IntegrityInvalid
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    #[default]
    NotApplicable,
    Pending,
    Verified,
    Failed,
}

impl VerificationStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotApplicable => "not_applicable",
            Self::Pending => "pending",
            Self::Verified => "verified",
            Self::Failed => "failed",
        }
    }
}

/// Durable effect journal phase, separate from the owner-facing lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectPhase {
    Intent,
    ConfigurationPublished,
    ReceiptRecorded,
    RevertIntent,
    RevertPublished,
}

impl EffectPhase {
    pub fn code(self) -> &'static str {
        match self {
            Self::Intent => "intent",
            Self::ConfigurationPublished => "configuration_published",
            Self::ReceiptRecorded => "receipt_recorded",
            Self::RevertIntent => "revert_intent",
            Self::RevertPublished => "revert_published",
        }
    }
}

/// The five distinct roles in the approval chain. Missing/unknown values are `None` or an empty
/// serving-model string, never invented identities.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalRoles {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requesting_agent_id: Option<String>,
    pub preparing_agent_id: String,
    pub serving_model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approving_owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executing_runtime: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalDecisionRecord {
    pub at: i64,
    pub kind: String,
    pub detail: String,
}

impl ProposalDecisionRecord {
    pub fn new(at: i64, kind: &str, detail: &str) -> Self {
        Self {
            at,
            kind: bounded_text(kind, 64),
            detail: bounded_text(detail, 180),
        }
    }
}

/// Durable revert reference: the existing configuration-history backup version and digests.
/// The settings snapshot itself stays in the existing history store, not in the database.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableRevertReference {
    pub history_version: u32,
    pub history_digest: String,
    pub before_settings_revision: u64,
    pub after_settings_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_file_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_file_digest: Option<String>,
}

/// Secret-free durable receipt. Same-session revert still uses the existing in-memory
/// `ApplyReceipt::before` snapshot; restart revert uses `revert`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableReceipt {
    pub action_only: bool,
    pub applied_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_settings_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_settings_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_file_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert: Option<DurableRevertReference>,
    #[serde(default)]
    pub reverted: bool,
    #[serde(default)]
    pub verification: VerificationStatus,
}

/// Intent written durably before any configuration publication.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyIntent {
    pub attempt_id: String,
    pub expected_before_revision: u64,
    pub expected_after_revision: u64,
    pub before_file_digest: Option<String>,
    pub expected_after_file_digest: Option<String>,
    #[serde(default)]
    pub action_only: bool,
}

/// Complete persistent proposal record. `record_digest` covers every field except itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableProposalRecord {
    pub id: String,
    pub schema_version: u32,
    pub proposal_type: String,
    pub domain: String,
    pub repair_kind: String,
    pub proposal_json: String,
    pub record_digest: String,
    pub connection_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    pub connection_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_digest: Option<String>,
    pub baseline_revision: u64,
    pub credential_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_fingerprint: Option<String>,
    pub permission: String,
    pub grant_id: String,
    #[serde(default)]
    pub grant_fingerprint: String,
    /// Settings this proposal would change, sorted and deduplicated. Older 2E.1 records have
    /// this absent (empty) and derive it from the sealed proposal payload when a supersession
    /// scope is computed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_settings: Vec<String>,
    pub roles: ProposalRoles,
    pub state: DurableProposalState,
    pub recovery_state: RecoveryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_detail: Option<String>,
    pub verification: VerificationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<DurableReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply_intent: Option<ApplyIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_phase: Option<EffectPhase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_ref: Option<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub decision_history: Vec<ProposalDecisionRecord>,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
}

impl DurableProposalRecord {
    /// Build the durable envelope around one exact typed proposal. Refuses proposals containing
    /// obvious secret material in a configuration value (the normal repair generators emit clean
    /// endpoints; a hand-crafted record must not smuggle credentials into the database).
    pub fn from_proposal(proposal: &AgentRepairProposal, now: i64) -> Result<Self, StorageError> {
        validate_proposal_input(proposal)?;
        let proposal_json = serde_json::to_string(proposal)
            .map_err(|error| StorageError::InvalidRecord(error.to_string()))?;
        if proposal_json.len() > MAX_RECORD_BYTES {
            return Err(StorageError::InvalidRecord(
                "proposal record exceeds the bounded storage size".into(),
            ));
        }
        let binding = &proposal.binding;
        let mut affected_settings = proposal.proposal.affected_settings.clone();
        affected_settings.sort();
        affected_settings.dedup();
        let mut record = Self {
            id: proposal.proposal.id.clone(),
            schema_version: PROPOSAL_SCHEMA_VERSION,
            proposal_type: PROPOSAL_TYPE_PROVIDER_REPAIR.to_string(),
            domain: PROPOSAL_DOMAIN_PROVIDER.to_string(),
            repair_kind: proposal.proposal.kind.code().to_string(),
            proposal_json,
            record_digest: String::new(),
            connection_id: binding.connection_id.clone(),
            model_id: binding.model_id.clone(),
            connection_fingerprint: binding.connection_fingerprint.clone(),
            model_fingerprint: binding.model_fingerprint.clone(),
            definition_digest: binding.definition_digest.clone(),
            baseline_revision: binding.baseline_revision,
            credential_generation: binding.credential_generation,
            credential_fingerprint: binding.credential_fingerprint.clone(),
            permission: binding.permission.code().to_string(),
            grant_id: binding.grant_id.clone(),
            grant_fingerprint: binding.grant_fingerprint.clone(),
            affected_settings,
            roles: ProposalRoles {
                requesting_agent_id: None,
                preparing_agent_id: binding.agent_id.clone(),
                serving_model_id: binding.serving_model_id.clone(),
                approving_owner: None,
                executing_runtime: None,
            },
            state: DurableProposalState::Pending,
            recovery_state: RecoveryState::Valid,
            recovery_reason: None,
            recovery_detail: None,
            verification: VerificationStatus::NotApplicable,
            receipt: None,
            apply_intent: None,
            effect_phase: None,
            revert_attempt_id: None,
            parent_task_id: None,
            attempt_id: None,
            checkpoint_ref: None,
            evidence_refs: Vec::new(),
            decision_history: Vec::new(),
            created_at: binding.created_at,
            updated_at: now,
            record_revision: 1,
        };
        record.seal();
        Ok(record)
    }

    pub fn parse_proposal(&self) -> Result<AgentRepairProposal, StorageError> {
        let proposal: AgentRepairProposal =
            serde_json::from_str(&self.proposal_json).map_err(|_| {
                StorageError::InvalidRecord("proposal payload is not valid JSON".into())
            })?;
        validate_against_record(self, &proposal)?;
        Ok(proposal)
    }

    pub fn seal(&mut self) {
        self.record_digest = compute_record_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_record_digest(self)
    }

    pub fn revert_available(&self) -> bool {
        self.state == DurableProposalState::Applied
            && self.recovery_state == RecoveryState::Valid
            && self
                .receipt
                .as_ref()
                .is_some_and(|receipt| !receipt.reverted && receipt.revert.is_some())
    }

    pub fn awaiting_owner(&self) -> bool {
        self.state == DurableProposalState::Pending && self.recovery_state == RecoveryState::Valid
    }

    /// Settings this proposal targets, preferring the stored projection and falling back to the
    /// sealed proposal payload for records created before the projection existed.
    pub fn effective_affected_settings(&self) -> Vec<String> {
        let mut settings = self.affected_settings.clone();
        if settings.is_empty()
            && let Ok(proposal) = self.parse_proposal()
        {
            settings = proposal.proposal.affected_settings.clone();
        }
        settings.sort();
        settings.dedup();
        settings
    }

    /// Explicit supersession scope (owner investigation 1.2, 2026-12-27).
    ///
    /// A newer proposal supersedes an older pending/valid one only when both describe the same
    /// concrete repair target for the same logical agent under the same permission grant:
    /// connection, model (exactly, including "no specific model"), repair kind, preparing agent,
    /// grant identity and the exact set of affected settings. Different models on one connection,
    /// two agents, two grants, different settings and different repair kinds are independent
    /// proposals and never invalidate each other.
    pub fn supersession_scope(&self) -> SupersessionScope {
        SupersessionScope {
            connection_id: self.connection_id.clone(),
            model_id: self.model_id.clone(),
            repair_kind: self.repair_kind.clone(),
            preparing_agent_id: self.roles.preparing_agent_id.clone(),
            grant_id: self.grant_id.clone(),
            affected_settings: self.effective_affected_settings(),
        }
    }
}

fn validate_proposal_input(proposal: &AgentRepairProposal) -> Result<(), StorageError> {
    let id = &proposal.proposal.id;
    if id.is_empty() || id.chars().count() > 240 || id.chars().any(char::is_control) {
        return Err(StorageError::InvalidRecord(
            "proposal identity is empty or invalid".into(),
        ));
    }
    if !repair_kind_codes().contains(&proposal.proposal.kind.code()) {
        return Err(StorageError::InvalidRecord(
            "proposal repair kind is not supported".into(),
        ));
    }
    if proposal.binding.agent_id.trim().is_empty() {
        return Err(StorageError::InvalidRecord(
            "proposal preparing agent is missing".into(),
        ));
    }
    if proposal.proposal.baseline_revision != proposal.binding.baseline_revision {
        return Err(StorageError::InvalidRecord(
            "proposal baseline does not match its binding".into(),
        ));
    }
    if proposal.proposal.connection_id != proposal.binding.connection_id {
        return Err(StorageError::InvalidRecord(
            "proposal connection does not match its binding".into(),
        ));
    }
    if let Some(patch) = &proposal.proposal.config_patch {
        if crate::configuration::find_step(&patch.step_id).is_none() {
            return Err(StorageError::InvalidRecord(
                "proposal configuration step is not supported".into(),
            ));
        }
        if let Some(text) = config_value_text(&patch.value)
            && text_contains_secret_material(text)
        {
            return Err(StorageError::InvalidRecord(
                "proposal contains sensitive credential material and was not persisted".into(),
            ));
        }
    }
    Ok(())
}

fn config_value_text(value: &crate::configuration::ConfigValue) -> Option<&str> {
    match value {
        crate::configuration::ConfigValue::Text { value } => Some(value),
        crate::configuration::ConfigValue::Choice { value } => Some(value),
        crate::configuration::ConfigValue::FontStyle { family, .. } => Some(family),
        _ => None,
    }
}

/// Conservative detector for credentials embedded in URL userinfo or common sensitive query
/// parameters. Plain endpoints and ordinary query strings are not rejected.
pub fn text_contains_secret_material(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("-----begin ") || lower.contains("rcsecret") {
        return true;
    }
    if lower.trim_start().starts_with("bearer ") {
        return true;
    }
    for token in text.split_whitespace() {
        let Some(scheme_end) = token.find("://") else {
            continue;
        };
        let rest = &token[scheme_end + 3..];
        let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        if authority.contains('@') {
            return true;
        }
        let query = rest
            .split_once('?')
            .map(|(_, query)| query)
            .or_else(|| rest.split_once('#').map(|(_, query)| query))
            .unwrap_or("");
        for pair in query.split('&') {
            let name = pair
                .split_once('=')
                .map(|(name, _)| name)
                .unwrap_or(pair)
                .to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "token"
                    | "api_key"
                    | "apikey"
                    | "key"
                    | "secret"
                    | "password"
                    | "passwd"
                    | "auth"
                    | "authorization"
                    | "access_token"
                    | "sig"
                    | "signature"
            ) {
                return true;
            }
        }
    }
    false
}

fn validate_against_record(
    record: &DurableProposalRecord,
    proposal: &AgentRepairProposal,
) -> Result<(), StorageError> {
    let binding = &proposal.binding;
    if proposal.proposal.id != record.id
        || proposal.proposal.kind.code() != record.repair_kind
        || binding.connection_id != record.connection_id
        || binding.model_id != record.model_id
        || binding.connection_fingerprint != record.connection_fingerprint
        || binding.model_fingerprint != record.model_fingerprint
        || binding.definition_digest != record.definition_digest
        || binding.baseline_revision != record.baseline_revision
        || proposal.proposal.baseline_revision != record.baseline_revision
        || binding.credential_generation != record.credential_generation
        || binding.credential_fingerprint != record.credential_fingerprint
        || binding.permission.code() != record.permission
        || binding.grant_id != record.grant_id
        || binding.grant_fingerprint != record.grant_fingerprint
        || binding.agent_id != record.roles.preparing_agent_id
        || binding.serving_model_id != record.roles.serving_model_id
    {
        return Err(StorageError::InvalidRecord(
            "durable record fields do not match the typed proposal".into(),
        ));
    }
    if binding.permission != AgentToolPermission::ProviderRepairPropose {
        return Err(StorageError::InvalidRecord(
            "durable proposal permission is not allowed for repair review".into(),
        ));
    }
    validate_proposal_input(proposal)?;
    Ok(())
}

fn compute_record_digest(record: &DurableProposalRecord) -> String {
    let mut copy = record.clone();
    copy.record_digest.clear();
    let bytes = serde_json::to_vec(&copy).unwrap_or_default();
    hash_bytes(&bytes, Algorithm::Sha256)
}

fn bounded_text(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|character| !character.is_control() || *character == ' ')
        .take(limit)
        .collect()
}

/// Summary projection used by bounded list queries and the Workplace read model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalSummary {
    pub id: String,
    pub proposal_type: String,
    pub domain: String,
    pub repair_kind: String,
    pub state: DurableProposalState,
    pub recovery_state: RecoveryState,
    pub recovery_reason: Option<String>,
    pub connection_id: String,
    pub model_id: Option<String>,
    pub preparing_agent_id: String,
    pub requesting_agent_id: Option<String>,
    pub serving_model_id: String,
    pub approving_owner: Option<String>,
    pub executing_runtime: Option<String>,
    pub baseline_revision: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub parent_task_id: Option<String>,
    pub attempt_id: Option<String>,
    pub verification: VerificationStatus,
    pub revert_available: bool,
    pub receipt_present: bool,
    pub integrity_ok: bool,
    pub record_revision: u64,
}

impl ProposalSummary {
    pub fn from_record(record: &DurableProposalRecord) -> Self {
        Self {
            id: record.id.clone(),
            proposal_type: record.proposal_type.clone(),
            domain: record.domain.clone(),
            repair_kind: record.repair_kind.clone(),
            state: record.state,
            recovery_state: record.recovery_state,
            recovery_reason: record.recovery_reason.clone(),
            connection_id: record.connection_id.clone(),
            model_id: record.model_id.clone(),
            preparing_agent_id: record.roles.preparing_agent_id.clone(),
            requesting_agent_id: record.roles.requesting_agent_id.clone(),
            serving_model_id: record.roles.serving_model_id.clone(),
            approving_owner: record.roles.approving_owner.clone(),
            executing_runtime: record.roles.executing_runtime.clone(),
            baseline_revision: record.baseline_revision,
            created_at: record.created_at,
            updated_at: record.updated_at,
            parent_task_id: record.parent_task_id.clone(),
            attempt_id: record.attempt_id.clone(),
            verification: record.verification,
            revert_available: record.revert_available(),
            receipt_present: record.receipt.is_some(),
            integrity_ok: true,
            record_revision: record.record_revision,
        }
    }

    pub fn requires_reconciliation(&self) -> bool {
        self.recovery_state == RecoveryState::Uncertain
            || matches!(
                self.state,
                DurableProposalState::Applying | DurableProposalState::Reverting
            )
    }
}

/// Bounded, backend-independent query used by owner UI and the Workplace read model.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProposalQuery {
    pub state: Option<DurableProposalState>,
    pub recovery: Option<RecoveryState>,
    pub awaiting_owner: bool,
    pub agent_id: Option<String>,
    pub connection_id: Option<String>,
    pub parent_task_id: Option<String>,
    pub recently_completed_since: Option<i64>,
    pub invalidated: bool,
    pub requires_reconciliation: bool,
    pub cursor: Option<String>,
    pub limit: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProposalPage {
    pub summaries: Vec<ProposalSummary>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// Supersession scope of one proposal (see `DurableProposalRecord::supersession_scope`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupersessionScope {
    pub connection_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    pub repair_kind: String,
    pub preparing_agent_id: String,
    pub grant_id: String,
    #[serde(default)]
    pub affected_settings: Vec<String>,
}

/// Priority bucket used by complete paginated startup recovery. Lower value is examined first:
/// 0 = interrupted effects (applying/reverting/uncertain), 1 = pending proposals, 2 = remaining
/// integrity-invalid rows. Within a bucket records are ordered by stable id, never by a mutable
/// timestamp, so a record changing state during recovery cannot make the cursor skip an
/// unvisited row.
pub fn recovery_priority(state: DurableProposalState, recovery: RecoveryState) -> u8 {
    if matches!(
        state,
        DurableProposalState::Applying | DurableProposalState::Reverting
    ) || recovery == RecoveryState::Uncertain
    {
        0
    } else if state == DurableProposalState::Pending {
        1
    } else {
        2
    }
}

/// Keyset cursor for [`ProposalStore::load_recovery_page`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryCursor {
    pub priority: u8,
    pub id: String,
}

impl RecoveryCursor {
    pub fn encode(&self) -> String {
        format!("{}:{}", self.priority, self.id)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let (priority, id) = text.split_once(':')?;
        let priority = priority.parse::<u8>().ok()?;
        if priority > 2 || id.is_empty() {
            return None;
        }
        Some(Self {
            priority,
            id: id.to_string(),
        })
    }
}

/// One bounded page of startup recovery candidates. `next_cursor` addresses the next eligible
/// record after the last returned one; `has_more` says whether another page exists.
#[derive(Clone, Debug, Default)]
pub struct RecoveryPage {
    pub candidates: Vec<RecoveryCandidate>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// Durable state of one startup recovery run across pages and restarts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryRunState {
    InProgress,
    Completed,
    Interrupted,
}

impl RecoveryRunState {
    pub fn code(self) -> &'static str {
        match self {
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        match code {
            "in_progress" => Some(Self::InProgress),
            "completed" => Some(Self::Completed),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }
}

/// Ordered phases of a complete recovery run. Revalidation classifies every eligible record
/// against current reality; supersession then marks older duplicates among the survivors (so a
/// newer proposal that failed revalidation never suppresses an older valid one); the final phase
/// verifies that applied records with revert receipts still have usable history material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryPhase {
    Revalidate,
    Supersede,
    VerifyRevert,
}

impl RecoveryPhase {
    pub fn code(self) -> &'static str {
        match self {
            Self::Revalidate => "revalidate",
            Self::Supersede => "supersede",
            Self::VerifyRevert => "verify_revert",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        match code {
            "revalidate" => Some(Self::Revalidate),
            "supersede" => Some(Self::Supersede),
            "verify_revert" => Some(Self::VerifyRevert),
            _ => None,
        }
    }
}

/// One persisted recovery run. Progress survives restart; an interrupted run is retained and a
/// fresh complete run starts from the beginning so no eligible record is skipped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryRun {
    pub id: i64,
    pub started_at: i64,
    pub updated_at: i64,
    pub phase: RecoveryPhase,
    pub cursor: Option<String>,
    pub processed: u64,
    pub superseded: u64,
    pub total_eligible: u64,
    pub state: RecoveryRunState,
    pub finished_at: Option<i64>,
    pub resumed_after_interruption: bool,
    pub last_error: Option<String>,
}

/// One bounded page of surviving pending/valid records (newest-first by `created_at`, then id)
/// examined by the supersession phase.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SupersessionPage {
    pub entries: Vec<(String, i64)>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// A candidate examined during startup recovery. If parsing/integrity verification failed the
/// safe column summary is still available for `integrity_invalid` reporting.
#[derive(Clone, Debug)]
pub struct RecoveryCandidate {
    pub summary: ProposalSummary,
    pub record: Result<DurableProposalRecord, StorageError>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub terminal_retention_seconds: i64,
    pub max_terminal_records: usize,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            terminal_retention_seconds: DEFAULT_TERMINAL_RETENTION_SECONDS,
            max_terminal_records: DEFAULT_MAX_TERMINAL_RECORDS,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub deleted: Vec<String>,
    pub retained_pending: usize,
    pub retained_uncertain: usize,
}

/// Backend-independent proposal persistence contract. Application-facing callers use only these
/// typed records and error categories; a future PostgreSQL/MariaDB/SQL Server implementation can
/// implement the same trait without leaking SQL into callers.
pub trait ProposalStore: Send + Sync {
    fn insert_prepared(&self, record: &DurableProposalRecord) -> Result<(), StorageError>;
    fn load(&self, id: &str) -> Result<Option<DurableProposalRecord>, StorageError>;
    fn load_recovery_candidates(
        &self,
        limit: usize,
    ) -> Result<Vec<RecoveryCandidate>, StorageError>;
    /// Complete, deterministic paginated recovery across all eligible records. Priority first
    /// (interrupted effects, then pending, then remaining invalid rows), stable id order inside
    /// each bucket, keyset cursor that does not depend on a mutable `updated_at`.
    fn load_recovery_page(
        &self,
        cursor: Option<&RecoveryCursor>,
        limit: usize,
    ) -> Result<RecoveryPage, StorageError>;
    /// Page the pending/valid records that survived revalidation, newest first.
    fn load_supersession_page(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<SupersessionPage, StorageError>;
    /// True (as `Some(other_id)`) when another pending/valid record in the same explicit
    /// supersession scope is strictly newer by `(created_at, id)`.
    fn find_newer_pending_in_scope(
        &self,
        scope: &SupersessionScope,
        created_at: i64,
        id: &str,
    ) -> Result<Option<String>, StorageError>;
    fn query(&self, query: &ProposalQuery) -> Result<ProposalPage, StorageError>;
    fn update_recovery(
        &self,
        id: &str,
        expected_revision: u64,
        recovery_state: RecoveryState,
        reason: Option<&str>,
        detail: Option<&str>,
        state: Option<DurableProposalState>,
        now: i64,
    ) -> Result<DurableProposalRecord, StorageError>;
    fn mark_integrity_invalid(
        &self,
        id: &str,
        reason: &str,
        now: i64,
    ) -> Result<ProposalSummary, StorageError>;
    fn reject(
        &self,
        id: &str,
        expected_revision: u64,
        now: i64,
        decision: &ProposalDecisionRecord,
    ) -> Result<DurableProposalRecord, StorageError>;
    fn claim_apply(
        &self,
        id: &str,
        expected_revision: u64,
        intent: &ApplyIntent,
        approving_owner: Option<&str>,
        executing_runtime: &str,
        now: i64,
        decision: &ProposalDecisionRecord,
    ) -> Result<DurableProposalRecord, StorageError>;
    fn finish_apply(
        &self,
        id: &str,
        expected_revision: u64,
        receipt: &DurableReceipt,
        now: i64,
        decision: &ProposalDecisionRecord,
    ) -> Result<DurableProposalRecord, StorageError>;
    fn finish_action_apply(
        &self,
        id: &str,
        expected_revision: u64,
        now: i64,
        decision: &ProposalDecisionRecord,
    ) -> Result<DurableProposalRecord, StorageError>;
    fn abort_apply(
        &self,
        id: &str,
        expected_revision: u64,
        state: DurableProposalState,
        recovery_state: RecoveryState,
        reason: &str,
        detail: Option<&str>,
        now: i64,
        decision: Option<&ProposalDecisionRecord>,
    ) -> Result<DurableProposalRecord, StorageError>;
    fn claim_revert(
        &self,
        id: &str,
        expected_revision: u64,
        attempt_id: &str,
        now: i64,
        decision: &ProposalDecisionRecord,
    ) -> Result<DurableProposalRecord, StorageError>;
    fn finish_revert(
        &self,
        id: &str,
        expected_revision: u64,
        receipt: &DurableReceipt,
        now: i64,
        decision: &ProposalDecisionRecord,
    ) -> Result<DurableProposalRecord, StorageError>;
    fn abort_revert(
        &self,
        id: &str,
        expected_revision: u64,
        state: DurableProposalState,
        recovery_state: RecoveryState,
        reason: &str,
        detail: Option<&str>,
        now: i64,
    ) -> Result<DurableProposalRecord, StorageError>;
    fn prune_terminal(
        &self,
        policy: &RetentionPolicy,
        now: i64,
    ) -> Result<PruneReport, StorageError>;
}

/// SQLite implementation of [`ProposalStore`].
#[derive(Clone)]
pub struct SqliteProposalStore {
    database: Arc<SessionDatabase>,
}

impl SqliteProposalStore {
    pub fn open_or_create(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Ok(Self {
            database: Arc::new(SessionDatabase::open_or_create(path)?),
        })
    }

    /// Open the store bound to one profile identity; a database copied from another profile is
    /// refused untouched instead of exposing its records.
    pub fn open_for_profile(
        path: impl AsRef<Path>,
        profile_id: &str,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            database: Arc::new(SessionDatabase::open_for_profile(path, profile_id)?),
        })
    }

    #[doc(hidden)]
    pub fn open_with_fault_for_test(
        path: impl AsRef<Path>,
        fault: crate::session_store::StorageFault,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            database: Arc::new(SessionDatabase::open_with_fault_for_test(path, fault)?),
        })
    }

    #[doc(hidden)]
    pub fn open_with_timeout_for_test(
        path: impl AsRef<Path>,
        busy_timeout_ms: u64,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            database: Arc::new(SessionDatabase::open_with_timeout_for_test(
                path,
                busy_timeout_ms,
            )?),
        })
    }

    pub fn database(&self) -> &Arc<SessionDatabase> {
        &self.database
    }

    /// Task store sharing this proposal store's open session database and serialized connection,
    /// so proposals, recovery runs and durable tasks live in one profile-local database.
    pub fn task_store(&self) -> crate::durable_tasks::SqliteTaskStore {
        crate::durable_tasks::SqliteTaskStore::from_database(self.database.clone())
    }

    pub fn schema_version(&self) -> Result<u32, StorageError> {
        self.database.schema_version()
    }

    #[doc(hidden)]
    pub fn inject_fault_once(&self, fault: crate::session_store::StorageFault) {
        self.database.inject_fault_once(fault);
    }

    /// Number of records currently eligible for startup recovery.
    pub fn count_recovery_eligible(&self) -> Result<u64, StorageError> {
        self.database.read(|connection| {
            let count: i64 = connection
                .query_row(
                    "SELECT count(*) FROM durable_proposals \
                     WHERE state IN ('pending', 'applying', 'reverting') \
                        OR recovery_state IN ('uncertain', 'integrity_invalid')",
                    [],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            Ok(count.max(0) as u64)
        })
    }

    /// Most recent persisted recovery run, if any (newest id first).
    pub fn latest_recovery_run(&self) -> Result<Option<RecoveryRun>, StorageError> {
        self.database.read(|connection| {
            connection
                .query_row(
                    &format!("{RECOVERY_RUN_COLUMNS} ORDER BY id DESC LIMIT 1"),
                    [],
                    parse_recovery_run_row,
                )
                .optional()
                .map_err(map_sql_error)
        })
    }

    /// Begin a new complete recovery run. Old completed/interrupted runs are retained only up to
    /// a small bounded history so the table cannot grow without limit.
    pub fn begin_recovery_run(
        &self,
        now: i64,
        resumed_after_interruption: bool,
    ) -> Result<RecoveryRun, StorageError> {
        self.database.write(|transaction| {
            let eligible: i64 = transaction
                .query_row(
                    "SELECT count(*) FROM durable_proposals \
                     WHERE state IN ('pending', 'applying', 'reverting') \
                        OR recovery_state IN ('uncertain', 'integrity_invalid')",
                    [],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            transaction
                .execute(
                    "INSERT INTO proposal_recovery_runs(started_at, updated_at, phase, cursor, \
                        processed, superseded, total_eligible, state, resumed_after_interruption) \
                     VALUES (?1, ?2, 'revalidate', NULL, 0, 0, ?3, 'in_progress', ?4)",
                    params![
                        now,
                        now,
                        eligible.max(0),
                        i64::from(resumed_after_interruption)
                    ],
                )
                .map_err(map_sql_error)?;
            let id = transaction.last_insert_rowid();
            transaction
                .execute(
                    "DELETE FROM proposal_recovery_runs WHERE id NOT IN \
                     (SELECT id FROM proposal_recovery_runs ORDER BY id DESC LIMIT 20)",
                    [],
                )
                .map_err(map_sql_error)?;
            fetch_recovery_run(transaction, id)?
                .ok_or_else(|| StorageError::NotFound("recovery run".into()))
        })
    }

    /// Persist progress after one bounded recovery page.
    pub fn update_recovery_run(
        &self,
        id: i64,
        phase: RecoveryPhase,
        cursor: Option<&str>,
        processed: u64,
        superseded: u64,
        now: i64,
    ) -> Result<RecoveryRun, StorageError> {
        self.database.write(|transaction| {
            transaction
                .execute(
                    "UPDATE proposal_recovery_runs SET updated_at = ?1, phase = ?2, cursor = ?3, \
                        processed = ?4, superseded = ?5 WHERE id = ?6",
                    params![
                        now,
                        phase.code(),
                        cursor,
                        processed as i64,
                        superseded as i64,
                        id,
                    ],
                )
                .map_err(map_sql_error)?;
            fetch_recovery_run(transaction, id)?
                .ok_or_else(|| StorageError::NotFound(format!("recovery run {id}")))
        })
    }

    /// Mark a run as completed with its final cursor.
    pub fn finish_recovery_run(&self, id: i64, now: i64) -> Result<RecoveryRun, StorageError> {
        self.database.write(|transaction| {
            transaction
                .execute(
                    "UPDATE proposal_recovery_runs SET updated_at = ?1, state = 'completed', \
                        finished_at = ?1, cursor = NULL WHERE id = ?2",
                    params![now, id],
                )
                .map_err(map_sql_error)?;
            fetch_recovery_run(transaction, id)?
                .ok_or_else(|| StorageError::NotFound(format!("recovery run {id}")))
        })
    }

    /// Mark an in-progress run as interrupted (for example because the application exited before
    /// finishing it) without losing its last recorded progress.
    pub fn interrupt_recovery_run(
        &self,
        id: i64,
        now: i64,
        reason: Option<&str>,
    ) -> Result<RecoveryRun, StorageError> {
        self.database.write(|transaction| {
            transaction
                .execute(
                    "UPDATE proposal_recovery_runs SET updated_at = ?1, state = 'interrupted', \
                        finished_at = ?1, last_error = COALESCE(?2, last_error) WHERE id = ?3",
                    params![now, reason.map(|text| bounded_text(text, 160)), id],
                )
                .map_err(map_sql_error)?;
            fetch_recovery_run(transaction, id)?
                .ok_or_else(|| StorageError::NotFound(format!("recovery run {id}")))
        })
    }

    /// Record a bounded, secret-free failure message for an in-progress run.
    pub fn record_recovery_run_error(
        &self,
        id: i64,
        error: &str,
        now: i64,
    ) -> Result<(), StorageError> {
        self.database.write(|transaction| {
            transaction
                .execute(
                    "UPDATE proposal_recovery_runs SET updated_at = ?1, last_error = ?2 \
                     WHERE id = ?3",
                    params![now, bounded_text(error, 160), id],
                )
                .map_err(map_sql_error)?;
            Ok(())
        })
    }

    fn mutate_valid<T>(
        &self,
        id: &str,
        expected_revision: u64,
        now: i64,
        event_kind: &str,
        event_detail: &str,
        action: impl FnOnce(&mut DurableProposalRecord) -> Result<T, StorageError>,
    ) -> Result<(DurableProposalRecord, T), StorageError> {
        self.database.write(|transaction| {
            let row = fetch_raw_row(transaction, id)?
                .ok_or_else(|| StorageError::NotFound(id.to_string()))?;
            let mut record = row.parse_valid()?;
            if record.record_revision != expected_revision {
                return Err(StorageError::Conflict {
                    expected: expected_revision,
                    found: record.record_revision,
                });
            }
            let extra = action(&mut record)?;
            record.updated_at = now;
            record.record_revision = record.record_revision.saturating_add(1);
            if record.decision_history.len() > MAX_DECISION_HISTORY {
                let excess = record.decision_history.len() - MAX_DECISION_HISTORY;
                record.decision_history.drain(0..excess);
            }
            record.seal();
            let changed = update_record(transaction, &record)?;
            if changed == 0 {
                return Err(StorageError::Conflict {
                    expected: expected_revision,
                    found: record.record_revision.saturating_sub(1),
                });
            }
            append_event(transaction, id, now, event_kind, event_detail)?;
            Ok((record, extra))
        })
    }
}

impl ProposalStore for SqliteProposalStore {
    fn insert_prepared(&self, record: &DurableProposalRecord) -> Result<(), StorageError> {
        if !record.verify_digest() {
            return Err(StorageError::InvalidRecord(
                "proposal record digest is invalid".into(),
            ));
        }
        record.parse_proposal()?;
        self.database.write(|transaction| {
            let exists: Option<i64> = transaction
                .query_row(
                    "SELECT 1 FROM durable_proposals WHERE id = ?1",
                    [&record.id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            if exists.is_some() {
                return Err(StorageError::Constraint(
                    "a proposal with this preparation identity already exists".into(),
                ));
            }
            insert_record(transaction, record)?;
            append_event(
                transaction,
                &record.id,
                record.updated_at,
                "prepared",
                "prepared; state=pending; recovery=valid",
            )?;
            Ok(())
        })
    }

    fn load(&self, id: &str) -> Result<Option<DurableProposalRecord>, StorageError> {
        self.database.read(|connection| {
            let Some(row) = fetch_raw_row(connection, id)? else {
                return Ok(None);
            };
            row.parse_valid().map(Some)
        })
    }

    fn load_recovery_candidates(
        &self,
        limit: usize,
    ) -> Result<Vec<RecoveryCandidate>, StorageError> {
        let limit = limit.clamp(1, MAX_PAGE_LIMIT);
        self.database.read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT id, schema_version, proposal_type, domain, repair_kind, state, \
                            recovery_state, recovery_reason, connection_id, model_id, \
                            requesting_agent_id, preparing_agent_id, serving_model_id, \
                            parent_task_id, attempt_id, baseline_revision, created_at, \
                            updated_at, record_revision, record_digest, record_json \
                     FROM durable_proposals \
                     WHERE state IN ('pending', 'applying', 'reverting') \
                        OR recovery_state IN ('uncertain', 'integrity_invalid') \
                     ORDER BY updated_at ASC, id ASC LIMIT ?1",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([limit as i64], RawRow::from_row)
                .map_err(map_sql_error)?;
            let mut candidates = Vec::new();
            for row in rows {
                let raw = row.map_err(map_sql_error)?;
                candidates.push(raw.into_candidate());
            }
            Ok(candidates)
        })
    }

    fn load_recovery_page(
        &self,
        cursor: Option<&RecoveryCursor>,
        limit: usize,
    ) -> Result<RecoveryPage, StorageError> {
        let limit = limit.clamp(1, MAX_PAGE_LIMIT);
        const PRIORITY: &str = "CASE WHEN state IN ('applying', 'reverting') \
             OR recovery_state = 'uncertain' THEN 0 WHEN state = 'pending' THEN 1 ELSE 2 END";
        let sql = format!(
            "SELECT id, schema_version, proposal_type, domain, repair_kind, state, \
                    recovery_state, recovery_reason, connection_id, model_id, \
                    requesting_agent_id, preparing_agent_id, serving_model_id, \
                    parent_task_id, attempt_id, baseline_revision, created_at, \
                    updated_at, record_revision, record_digest, record_json \
             FROM durable_proposals \
             WHERE (state IN ('pending', 'applying', 'reverting') \
                    OR recovery_state IN ('uncertain', 'integrity_invalid')) \
               AND (?1 IS NULL OR {PRIORITY} > ?2 OR ({PRIORITY} = ?2 AND id > ?3)) \
             ORDER BY {PRIORITY} ASC, id ASC LIMIT ?4"
        );
        self.database.read(|connection| {
            let mut statement = connection.prepare(&sql).map_err(map_sql_error)?;
            let rows = statement
                .query_map(
                    params![
                        cursor.map(|_| 1i64),
                        cursor.map(|cursor| cursor.priority as i64),
                        cursor.map(|cursor| cursor.id.clone()),
                        (limit as i64) + 1,
                    ],
                    RawRow::from_row,
                )
                .map_err(map_sql_error)?;
            let mut candidates = Vec::new();
            let mut priority_of = Vec::new();
            for row in rows {
                let raw = row.map_err(map_sql_error)?;
                priority_of.push(recovery_priority(
                    raw.summary.state,
                    raw.summary.recovery_state,
                ));
                candidates.push(raw.into_candidate());
            }
            let has_more = candidates.len() > limit;
            if has_more {
                candidates.truncate(limit);
                priority_of.truncate(limit);
            }
            let next_cursor = candidates.last().map(|candidate| {
                RecoveryCursor {
                    priority: *priority_of.last().unwrap_or(&2),
                    id: candidate.summary.id.clone(),
                }
                .encode()
            });
            Ok(RecoveryPage {
                candidates,
                next_cursor,
                has_more,
            })
        })
    }

    fn load_supersession_page(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<SupersessionPage, StorageError> {
        let limit = limit.clamp(1, MAX_PAGE_LIMIT);
        let parsed = cursor.and_then(parse_cursor);
        self.database.read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT id, created_at FROM durable_proposals \
                     WHERE state = 'pending' AND recovery_state = 'valid' \
                       AND (?1 IS NULL OR created_at < ?2 OR (created_at = ?2 AND id < ?3)) \
                     ORDER BY created_at DESC, id DESC LIMIT ?4",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map(
                    params![
                        cursor.map(|_| 1i64),
                        parsed.as_ref().map(|(created, _)| *created),
                        parsed.as_ref().map(|(_, id)| id.clone()),
                        (limit as i64) + 1,
                    ],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                )
                .map_err(map_sql_error)?;
            let mut entries = Vec::new();
            for row in rows {
                entries.push(row.map_err(map_sql_error)?);
            }
            let has_more = entries.len() > limit;
            if has_more {
                entries.truncate(limit);
            }
            let next_cursor = entries
                .last()
                .map(|(id, created)| encode_cursor(*created, id));
            Ok(SupersessionPage {
                entries,
                next_cursor,
                has_more,
            })
        })
    }

    fn find_newer_pending_in_scope(
        &self,
        scope: &SupersessionScope,
        created_at: i64,
        id: &str,
    ) -> Result<Option<String>, StorageError> {
        self.database.read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT record_json FROM durable_proposals \
                     WHERE state = 'pending' AND recovery_state = 'valid' \
                       AND connection_id = ?1 AND repair_kind = ?2 \
                       AND preparing_agent_id = ?3 \
                       AND ((model_id IS NULL AND ?4 IS NULL) OR model_id = ?4) \
                       AND (created_at > ?5 OR (created_at = ?5 AND id > ?6)) \
                     ORDER BY created_at ASC, id ASC",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map(
                    params![
                        scope.connection_id,
                        scope.repair_kind,
                        scope.preparing_agent_id,
                        scope.model_id,
                        created_at,
                        id,
                    ],
                    |row| row.get::<_, String>(0),
                )
                .map_err(map_sql_error)?;
            for row in rows {
                let json = row.map_err(map_sql_error)?;
                let Ok(record) = serde_json::from_str::<DurableProposalRecord>(&json) else {
                    continue;
                };
                if !record.verify_digest() || record.parse_proposal().is_err() {
                    continue;
                }
                if record.supersession_scope() == *scope {
                    return Ok(Some(record.id));
                }
            }
            Ok(None)
        })
    }

    fn query(&self, query: &ProposalQuery) -> Result<ProposalPage, StorageError> {
        let limit = if query.limit == 0 {
            DEFAULT_PAGE_LIMIT
        } else {
            query.limit.min(MAX_PAGE_LIMIT)
        };
        let mut clauses: Vec<&'static str> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();
        if let Some(state) = query.state {
            clauses.push("state = ?");
            values.push(SqlValue::Text(state.code().to_string()));
        }
        if let Some(recovery) = query.recovery {
            clauses.push("recovery_state = ?");
            values.push(SqlValue::Text(recovery.code().to_string()));
        }
        if query.awaiting_owner {
            clauses.push("(state = 'pending' AND recovery_state = 'valid')");
        }
        if let Some(agent) = &query.agent_id {
            clauses.push("(preparing_agent_id = ? OR requesting_agent_id = ?)");
            values.push(SqlValue::Text(agent.clone()));
            values.push(SqlValue::Text(agent.clone()));
        }
        if let Some(connection) = &query.connection_id {
            clauses.push("connection_id = ?");
            values.push(SqlValue::Text(connection.clone()));
        }
        if let Some(parent) = &query.parent_task_id {
            clauses.push("parent_task_id = ?");
            values.push(SqlValue::Text(parent.clone()));
        }
        if let Some(since) = query.recently_completed_since {
            clauses.push("(state IN ('applied', 'reverted', 'rejected') AND updated_at >= ?)");
            values.push(SqlValue::Integer(since));
        }
        if query.invalidated {
            clauses.push(
                "recovery_state IN ('stale', 'expired', 'revoked', 'superseded', 'unavailable', \
                 'unsupported', 'integrity_invalid')",
            );
        }
        if query.requires_reconciliation {
            clauses.push("(recovery_state = 'uncertain' OR state IN ('applying', 'reverting'))");
        }
        if let Some(cursor) = &query.cursor
            && let Some((updated, id)) = parse_cursor(cursor)
        {
            clauses.push("(updated_at < ? OR (updated_at = ? AND id > ?))");
            values.push(SqlValue::Integer(updated));
            values.push(SqlValue::Integer(updated));
            values.push(SqlValue::Text(id));
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT id, schema_version, proposal_type, domain, repair_kind, state, \
                    recovery_state, recovery_reason, connection_id, model_id, \
                    requesting_agent_id, preparing_agent_id, serving_model_id, \
                    parent_task_id, attempt_id, baseline_revision, created_at, \
                    updated_at, record_revision, record_digest, record_json \
             FROM durable_proposals {where_sql} \
             ORDER BY updated_at DESC, id ASC LIMIT ?"
        );
        values.push(SqlValue::Integer((limit as i64) + 1));
        self.database.read(|connection| {
            let mut statement = connection.prepare(&sql).map_err(map_sql_error)?;
            let rows = statement
                .query_map(params_from_iter(values.iter()), RawRow::from_row)
                .map_err(map_sql_error)?;
            let mut summaries = Vec::new();
            let mut has_more = false;
            for row in rows {
                let raw = row.map_err(map_sql_error)?;
                if summaries.len() == limit {
                    has_more = true;
                    break;
                }
                match raw.parse_valid() {
                    Ok(record) => summaries.push(ProposalSummary::from_record(&record)),
                    Err(_) => {
                        let mut summary = raw.summary;
                        summary.integrity_ok = false;
                        summary.recovery_state = RecoveryState::IntegrityInvalid;
                        summary.recovery_reason = Some("integrity_check_failed".into());
                        summary.revert_available = false;
                        summary.receipt_present = false;
                        summary.verification = VerificationStatus::NotApplicable;
                        summaries.push(summary);
                    }
                }
            }
            let next_cursor = if has_more {
                summaries
                    .last()
                    .map(|summary| encode_cursor(summary.updated_at, &summary.id))
            } else {
                None
            };
            Ok(ProposalPage {
                summaries,
                next_cursor,
                has_more,
            })
        })
    }

    fn update_recovery(
        &self,
        id: &str,
        expected_revision: u64,
        recovery_state: RecoveryState,
        reason: Option<&str>,
        detail: Option<&str>,
        state: Option<DurableProposalState>,
        now: i64,
    ) -> Result<DurableProposalRecord, StorageError> {
        let (record, ()) = self.mutate_valid(
            id,
            expected_revision,
            now,
            "recovery",
            &format!(
                "recovery={}; reason={}; state={}",
                recovery_state.code(),
                reason.unwrap_or("-"),
                state.map(DurableProposalState::code).unwrap_or("-")
            ),
            |record| {
                record.recovery_state = recovery_state;
                record.recovery_reason = reason.map(|value| bounded_text(value, 80));
                record.recovery_detail =
                    detail.map(|value| bounded_text(value, MAX_RECOVERY_DETAIL_CHARS));
                if let Some(state) = state {
                    record.state = state;
                }
                Ok(())
            },
        )?;
        Ok(record)
    }

    fn mark_integrity_invalid(
        &self,
        id: &str,
        reason: &str,
        now: i64,
    ) -> Result<ProposalSummary, StorageError> {
        self.database.write(|transaction| {
            let Some(raw) = fetch_raw_row(transaction, id)? else {
                return Err(StorageError::NotFound(id.to_string()));
            };
            let next_revision = raw.summary.record_revision.saturating_add(1);
            transaction
                .execute(
                    "UPDATE durable_proposals SET recovery_state = 'integrity_invalid', \
                     recovery_reason = ?1, updated_at = ?2, record_revision = ?3 WHERE id = ?4",
                    params![bounded_text(reason, 80), now, next_revision as i64, id],
                )
                .map_err(map_sql_error)?;
            append_event(
                transaction,
                id,
                now,
                "integrity_invalid",
                &format!(
                    "recovery=integrity_invalid; reason={}",
                    bounded_text(reason, 80)
                ),
            )?;
            let mut summary = raw.summary;
            summary.recovery_state = RecoveryState::IntegrityInvalid;
            summary.recovery_reason = Some(bounded_text(reason, 80));
            summary.updated_at = now;
            summary.record_revision = next_revision;
            summary.integrity_ok = false;
            summary.revert_available = false;
            Ok(summary)
        })
    }

    fn reject(
        &self,
        id: &str,
        expected_revision: u64,
        now: i64,
        decision: &ProposalDecisionRecord,
    ) -> Result<DurableProposalRecord, StorageError> {
        let (record, ()) = self.mutate_valid(
            id,
            expected_revision,
            now,
            "decision",
            &format!("decision=rejected; owner={}", decision.detail),
            |record| {
                if record.state != DurableProposalState::Pending {
                    return Err(StorageError::Constraint(format!(
                        "cannot reject a proposal in state {}",
                        record.state.code()
                    )));
                }
                record.state = DurableProposalState::Rejected;
                record.recovery_state = RecoveryState::Valid;
                record.recovery_reason = Some("owner_rejected".into());
                record.decision_history.push(decision.clone());
                Ok(())
            },
        )?;
        Ok(record)
    }

    fn claim_apply(
        &self,
        id: &str,
        expected_revision: u64,
        intent: &ApplyIntent,
        approving_owner: Option<&str>,
        executing_runtime: &str,
        now: i64,
        decision: &ProposalDecisionRecord,
    ) -> Result<DurableProposalRecord, StorageError> {
        let (record, ()) = self.mutate_valid(
            id,
            expected_revision,
            now,
            "decision",
            &format!("decision=approve_intent; attempt={}", intent.attempt_id),
            |record| {
                if record.state != DurableProposalState::Pending
                    || record.recovery_state != RecoveryState::Valid
                {
                    return Err(StorageError::Constraint(format!(
                        "cannot approve a proposal in state {} / recovery {}",
                        record.state.code(),
                        record.recovery_state.code()
                    )));
                }
                if record.apply_intent.is_some() {
                    return Err(StorageError::Constraint(
                        "proposal already has a recorded apply attempt".into(),
                    ));
                }
                record.state = DurableProposalState::Applying;
                record.apply_intent = Some(intent.clone());
                record.effect_phase = Some(EffectPhase::Intent);
                record.roles.approving_owner = approving_owner.map(str::to_string);
                record.roles.executing_runtime = Some(bounded_text(executing_runtime, 80));
                record.verification = if intent.action_only {
                    VerificationStatus::NotApplicable
                } else {
                    VerificationStatus::Pending
                };
                record.decision_history.push(decision.clone());
                Ok(())
            },
        )?;
        Ok(record)
    }

    fn finish_apply(
        &self,
        id: &str,
        expected_revision: u64,
        receipt: &DurableReceipt,
        now: i64,
        decision: &ProposalDecisionRecord,
    ) -> Result<DurableProposalRecord, StorageError> {
        let (record, ()) = self.mutate_valid(
            id,
            expected_revision,
            now,
            "effect",
            "effect=applied; receipt=recorded",
            |record| {
                if record.state != DurableProposalState::Applying {
                    return Err(StorageError::Constraint(
                        "proposal is not in an applying state".into(),
                    ));
                }
                record.state = DurableProposalState::Applied;
                record.recovery_state = RecoveryState::Valid;
                record.recovery_reason = None;
                record.recovery_detail = None;
                record.effect_phase = Some(EffectPhase::ReceiptRecorded);
                record.receipt = Some(receipt.clone());
                record.verification = if receipt.action_only {
                    VerificationStatus::NotApplicable
                } else {
                    VerificationStatus::Pending
                };
                record.decision_history.push(decision.clone());
                Ok(())
            },
        )?;
        Ok(record)
    }

    fn finish_action_apply(
        &self,
        id: &str,
        expected_revision: u64,
        now: i64,
        decision: &ProposalDecisionRecord,
    ) -> Result<DurableProposalRecord, StorageError> {
        let (record, ()) = self.mutate_valid(
            id,
            expected_revision,
            now,
            "effect",
            "effect=action_only_reviewed",
            |record| {
                if record.state != DurableProposalState::Pending
                    || record.recovery_state != RecoveryState::Valid
                {
                    return Err(StorageError::Constraint(format!(
                        "cannot apply an action-only proposal in state {} / recovery {}",
                        record.state.code(),
                        record.recovery_state.code()
                    )));
                }
                record.state = DurableProposalState::Applied;
                record.receipt = Some(DurableReceipt {
                    action_only: true,
                    applied_at: now,
                    before_settings_revision: None,
                    after_settings_revision: None,
                    after_file_digest: None,
                    revert: None,
                    reverted: false,
                    verification: VerificationStatus::NotApplicable,
                });
                record.effect_phase = Some(EffectPhase::ReceiptRecorded);
                record.verification = VerificationStatus::NotApplicable;
                record.decision_history.push(decision.clone());
                Ok(())
            },
        )?;
        Ok(record)
    }

    fn abort_apply(
        &self,
        id: &str,
        expected_revision: u64,
        state: DurableProposalState,
        recovery_state: RecoveryState,
        reason: &str,
        detail: Option<&str>,
        now: i64,
        decision: Option<&ProposalDecisionRecord>,
    ) -> Result<DurableProposalRecord, StorageError> {
        let (record, ()) = self.mutate_valid(
            id,
            expected_revision,
            now,
            "recovery",
            &format!(
                "effect=aborted; state={}; recovery={}; reason={}",
                state.code(),
                recovery_state.code(),
                reason
            ),
            |record| {
                if record.state != DurableProposalState::Applying {
                    return Err(StorageError::Constraint(
                        "proposal is not in an applying state".into(),
                    ));
                }
                record.state = state;
                record.recovery_state = recovery_state;
                record.recovery_reason = Some(bounded_text(reason, 80));
                record.recovery_detail =
                    detail.map(|value| bounded_text(value, MAX_RECOVERY_DETAIL_CHARS));
                record.effect_phase = Some(EffectPhase::Intent);
                if state == DurableProposalState::Pending {
                    record.apply_intent = None;
                }
                if let Some(decision) = decision {
                    record.decision_history.push(decision.clone());
                }
                Ok(())
            },
        )?;
        Ok(record)
    }

    fn claim_revert(
        &self,
        id: &str,
        expected_revision: u64,
        attempt_id: &str,
        now: i64,
        decision: &ProposalDecisionRecord,
    ) -> Result<DurableProposalRecord, StorageError> {
        let (record, ()) = self.mutate_valid(
            id,
            expected_revision,
            now,
            "decision",
            &format!("decision=revert_intent; attempt={attempt_id}"),
            |record| {
                if record.state != DurableProposalState::Applied
                    || record.recovery_state != RecoveryState::Valid
                {
                    return Err(StorageError::Constraint(format!(
                        "cannot revert a proposal in state {} / recovery {}",
                        record.state.code(),
                        record.recovery_state.code()
                    )));
                }
                let Some(receipt) = record.receipt.as_ref() else {
                    return Err(StorageError::Constraint(
                        "proposal has no durable receipt to revert".into(),
                    ));
                };
                if receipt.action_only || receipt.reverted {
                    return Err(StorageError::Constraint(
                        "proposal has nothing revertible or was already reverted".into(),
                    ));
                }
                if receipt.revert.is_none() {
                    return Err(StorageError::Constraint(
                        "revert recovery material is unavailable".into(),
                    ));
                }
                record.state = DurableProposalState::Reverting;
                record.revert_attempt_id = Some(attempt_id.to_string());
                record.effect_phase = Some(EffectPhase::RevertIntent);
                record.decision_history.push(decision.clone());
                Ok(())
            },
        )?;
        Ok(record)
    }

    fn finish_revert(
        &self,
        id: &str,
        expected_revision: u64,
        receipt: &DurableReceipt,
        now: i64,
        decision: &ProposalDecisionRecord,
    ) -> Result<DurableProposalRecord, StorageError> {
        let (record, ()) = self.mutate_valid(
            id,
            expected_revision,
            now,
            "effect",
            "effect=reverted",
            |record| {
                if record.state != DurableProposalState::Reverting {
                    return Err(StorageError::Constraint(
                        "proposal is not in a reverting state".into(),
                    ));
                }
                record.state = DurableProposalState::Reverted;
                record.recovery_state = RecoveryState::Valid;
                record.recovery_reason = None;
                record.recovery_detail = None;
                record.effect_phase = Some(EffectPhase::RevertPublished);
                record.revert_attempt_id = None;
                record.receipt = Some(receipt.clone());
                record.decision_history.push(decision.clone());
                Ok(())
            },
        )?;
        Ok(record)
    }

    fn abort_revert(
        &self,
        id: &str,
        expected_revision: u64,
        state: DurableProposalState,
        recovery_state: RecoveryState,
        reason: &str,
        detail: Option<&str>,
        now: i64,
    ) -> Result<DurableProposalRecord, StorageError> {
        let (record, ()) = self.mutate_valid(
            id,
            expected_revision,
            now,
            "recovery",
            &format!(
                "effect=revert_aborted; state={}; recovery={}; reason={}",
                state.code(),
                recovery_state.code(),
                reason
            ),
            |record| {
                if record.state != DurableProposalState::Reverting {
                    return Err(StorageError::Constraint(
                        "proposal is not in a reverting state".into(),
                    ));
                }
                record.state = state;
                record.recovery_state = recovery_state;
                record.recovery_reason = Some(bounded_text(reason, 80));
                record.recovery_detail =
                    detail.map(|value| bounded_text(value, MAX_RECOVERY_DETAIL_CHARS));
                record.revert_attempt_id = None;
                record.effect_phase = Some(EffectPhase::RevertIntent);
                Ok(())
            },
        )?;
        Ok(record)
    }

    fn prune_terminal(
        &self,
        policy: &RetentionPolicy,
        now: i64,
    ) -> Result<PruneReport, StorageError> {
        let cutoff = now.saturating_sub(policy.terminal_retention_seconds.max(0));
        self.database.write(|transaction| {
            let mut report = PruneReport::default();
            let pending: i64 = transaction
                .query_row(
                    "SELECT count(*) FROM durable_proposals WHERE state = 'pending'",
                    [],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            let uncertain: i64 = transaction
                .query_row(
                    "SELECT count(*) FROM durable_proposals \
                     WHERE state IN ('uncertain', 'applying', 'reverting') \
                        OR recovery_state = 'uncertain'",
                    [],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            report.retained_pending = pending as usize;
            report.retained_uncertain = uncertain as usize;

            let mut candidates = Vec::new();
            {
                let mut statement = transaction
                    .prepare(
                        "SELECT id, updated_at FROM durable_proposals \
                         WHERE state IN ('rejected', 'reverted') \
                         ORDER BY updated_at ASC, id ASC",
                    )
                    .map_err(map_sql_error)?;
                let rows = statement
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                    })
                    .map_err(map_sql_error)?;
                for row in rows {
                    candidates.push(row.map_err(map_sql_error)?);
                }
            }
            let excess = candidates.len().saturating_sub(policy.max_terminal_records);
            let mut delete_ids = BTreeSet::new();
            for (index, (id, updated_at)) in candidates.iter().enumerate() {
                if index < excess || *updated_at < cutoff {
                    delete_ids.insert(id.clone());
                }
            }
            for id in &delete_ids {
                transaction
                    .execute("DELETE FROM durable_proposals WHERE id = ?1", [id])
                    .map_err(map_sql_error)?;
                report.deleted.push(id.clone());
            }
            Ok(report)
        })
    }
}

fn encode_cursor(updated_at: i64, id: &str) -> String {
    format!("{updated_at}|{id}")
}

fn parse_cursor(cursor: &str) -> Option<(i64, String)> {
    let (updated, id) = cursor.split_once('|')?;
    let updated = updated.parse::<i64>().ok()?;
    (!id.is_empty()).then(|| (updated, id.to_string()))
}

const RECOVERY_RUN_COLUMNS: &str = "SELECT id, started_at, updated_at, phase, cursor, processed, \
     superseded, total_eligible, state, finished_at, resumed_after_interruption, last_error \
     FROM proposal_recovery_runs";

fn parse_recovery_run_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RecoveryRun> {
    let phase_code: String = row.get(3)?;
    let state_code: String = row.get(8)?;
    let resumed: i64 = row.get(10)?;
    Ok(RecoveryRun {
        id: row.get(0)?,
        started_at: row.get(1)?,
        updated_at: row.get(2)?,
        phase: RecoveryPhase::from_code(&phase_code).unwrap_or(RecoveryPhase::Revalidate),
        cursor: row.get(4)?,
        processed: row.get::<_, i64>(5)?.max(0) as u64,
        superseded: row.get::<_, i64>(6)?.max(0) as u64,
        total_eligible: row.get::<_, i64>(7)?.max(0) as u64,
        state: RecoveryRunState::from_code(&state_code).unwrap_or(RecoveryRunState::Interrupted),
        finished_at: row.get(9)?,
        resumed_after_interruption: resumed != 0,
        last_error: row.get(11)?,
    })
}

fn fetch_recovery_run(
    connection: &rusqlite::Connection,
    id: i64,
) -> Result<Option<RecoveryRun>, StorageError> {
    connection
        .query_row(
            &format!("{RECOVERY_RUN_COLUMNS} WHERE id = ?1"),
            [id],
            parse_recovery_run_row,
        )
        .optional()
        .map_err(map_sql_error)
}

fn insert_record(
    transaction: &Transaction<'_>,
    record: &DurableProposalRecord,
) -> Result<(), StorageError> {
    let record_json = serde_json::to_string(record)
        .map_err(|error| StorageError::InvalidRecord(error.to_string()))?;
    transaction
        .execute(
            "INSERT INTO durable_proposals(\
                id, schema_version, proposal_type, domain, repair_kind, state, recovery_state, \
                recovery_reason, connection_id, model_id, requesting_agent_id, \
                preparing_agent_id, serving_model_id, parent_task_id, attempt_id, \
                baseline_revision, created_at, updated_at, record_revision, record_digest, \
                record_json\
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, \
                       ?17, ?18, ?19, ?20, ?21)",
            params![
                record.id,
                record.schema_version as i64,
                record.proposal_type,
                record.domain,
                record.repair_kind,
                record.state.code(),
                record.recovery_state.code(),
                record.recovery_reason,
                record.connection_id,
                record.model_id,
                record.roles.requesting_agent_id,
                record.roles.preparing_agent_id,
                record.roles.serving_model_id,
                record.parent_task_id,
                record.attempt_id,
                record.baseline_revision.to_string(),
                record.created_at,
                record.updated_at,
                record.record_revision as i64,
                record.record_digest,
                record_json,
            ],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

fn update_record(
    transaction: &Transaction<'_>,
    record: &DurableProposalRecord,
) -> Result<usize, StorageError> {
    let record_json = serde_json::to_string(record)
        .map_err(|error| StorageError::InvalidRecord(error.to_string()))?;
    transaction
        .execute(
            "UPDATE durable_proposals SET schema_version = ?1, proposal_type = ?2, domain = ?3, \
                repair_kind = ?4, state = ?5, recovery_state = ?6, recovery_reason = ?7, \
                connection_id = ?8, model_id = ?9, requesting_agent_id = ?10, \
                preparing_agent_id = ?11, serving_model_id = ?12, parent_task_id = ?13, \
                attempt_id = ?14, baseline_revision = ?15, created_at = ?16, updated_at = ?17, \
                record_revision = ?18, record_digest = ?19, record_json = ?20 \
             WHERE id = ?21 AND record_revision = ?22",
            params![
                record.schema_version as i64,
                record.proposal_type,
                record.domain,
                record.repair_kind,
                record.state.code(),
                record.recovery_state.code(),
                record.recovery_reason,
                record.connection_id,
                record.model_id,
                record.roles.requesting_agent_id,
                record.roles.preparing_agent_id,
                record.roles.serving_model_id,
                record.parent_task_id,
                record.attempt_id,
                record.baseline_revision.to_string(),
                record.created_at,
                record.updated_at,
                record.record_revision as i64,
                record.record_digest,
                record_json,
                record.id,
                (record.record_revision.saturating_sub(1)) as i64,
            ],
        )
        .map_err(map_sql_error)
}

fn append_event(
    transaction: &Transaction<'_>,
    id: &str,
    at: i64,
    kind: &str,
    detail: &str,
) -> Result<(), StorageError> {
    transaction
        .execute(
            "INSERT INTO durable_proposal_events(proposal_id, at, kind, detail) \
             VALUES (?1, ?2, ?3, ?4)",
            params![id, at, bounded_text(kind, 64), bounded_text(detail, 240)],
        )
        .map_err(map_sql_error)?;
    Ok(())
}

fn fetch_raw_row(
    connection: &rusqlite::Connection,
    id: &str,
) -> Result<Option<RawRow>, StorageError> {
    connection
        .query_row(
            "SELECT id, schema_version, proposal_type, domain, repair_kind, state, \
                    recovery_state, recovery_reason, connection_id, model_id, \
                    requesting_agent_id, preparing_agent_id, serving_model_id, \
                    parent_task_id, attempt_id, baseline_revision, created_at, \
                    updated_at, record_revision, record_digest, record_json \
             FROM durable_proposals WHERE id = ?1",
            [id],
            RawRow::from_row,
        )
        .optional()
        .map_err(map_sql_error)
}

struct RawRow {
    summary: ProposalSummary,
    schema_version: u32,
    record_digest: String,
    record_json: String,
    connection_id: String,
    model_id: Option<String>,
    requesting_agent_id: Option<String>,
    preparing_agent_id: String,
    serving_model_id: String,
    parent_task_id: Option<String>,
    attempt_id: Option<String>,
    created_at: i64,
    updated_at: i64,
    record_revision: u64,
}

impl RawRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let schema_version = row.get::<_, i64>(1)?;
        let state_code: String = row.get(5)?;
        let recovery_code: String = row.get(6)?;
        let state = DurableProposalState::from_code(&state_code);
        let recovery = RecoveryState::from_code(&recovery_code);
        let baseline_text: String = row.get(15)?;
        let baseline_revision = baseline_text.parse::<u64>().unwrap_or(u64::MAX);
        let record_revision = row.get::<_, i64>(18)?;
        let id: String = row.get(0)?;
        let proposal_type: String = row.get(2)?;
        let domain: String = row.get(3)?;
        let repair_kind: String = row.get(4)?;
        let recovery_reason: Option<String> = row.get(7)?;
        let connection_id: String = row.get(8)?;
        let model_id: Option<String> = row.get(9)?;
        let requesting_agent_id: Option<String> = row.get(10)?;
        let preparing_agent_id: String = row.get(11)?;
        let serving_model_id: String = row.get(12)?;
        let parent_task_id: Option<String> = row.get(13)?;
        let attempt_id: Option<String> = row.get(14)?;
        let created_at: i64 = row.get(16)?;
        let updated_at: i64 = row.get(17)?;
        let record_digest: String = row.get(19)?;
        let record_json: String = row.get(20)?;
        let summary = ProposalSummary {
            id,
            proposal_type,
            domain,
            repair_kind,
            state: state.unwrap_or(DurableProposalState::Pending),
            recovery_state: recovery.unwrap_or(RecoveryState::IntegrityInvalid),
            recovery_reason,
            connection_id: connection_id.clone(),
            model_id: model_id.clone(),
            preparing_agent_id: preparing_agent_id.clone(),
            requesting_agent_id: requesting_agent_id.clone(),
            serving_model_id: serving_model_id.clone(),
            approving_owner: None,
            executing_runtime: None,
            baseline_revision,
            created_at,
            updated_at,
            parent_task_id: parent_task_id.clone(),
            attempt_id: attempt_id.clone(),
            verification: VerificationStatus::NotApplicable,
            revert_available: false,
            receipt_present: false,
            integrity_ok: false,
            record_revision: record_revision.max(0) as u64,
        };
        Ok(Self {
            summary,
            schema_version: schema_version.max(0) as u32,
            record_digest,
            record_json,
            connection_id,
            model_id,
            requesting_agent_id,
            preparing_agent_id,
            serving_model_id,
            parent_task_id,
            attempt_id,
            created_at,
            updated_at,
            record_revision: record_revision.max(0) as u64,
        })
    }

    fn into_candidate(self) -> RecoveryCandidate {
        let record = self.parse_valid();
        let mut summary = self.summary;
        if record.is_err() {
            summary.integrity_ok = false;
            summary.recovery_state = RecoveryState::IntegrityInvalid;
            summary.recovery_reason = Some("integrity_check_failed".into());
        } else if let Ok(record) = &record {
            summary = ProposalSummary::from_record(record);
        }
        RecoveryCandidate { summary, record }
    }

    fn parse_valid(&self) -> Result<DurableProposalRecord, StorageError> {
        if self.schema_version != PROPOSAL_SCHEMA_VERSION {
            return Err(StorageError::InvalidRecord(format!(
                "unsupported proposal record schema version {}",
                self.schema_version
            )));
        }
        let record: DurableProposalRecord = serde_json::from_str(&self.record_json)
            .map_err(|_| StorageError::InvalidRecord("durable record JSON is invalid".into()))?;
        if record.record_digest != self.record_digest || !record.verify_digest() {
            return Err(StorageError::InvalidRecord(
                "durable record integrity digest does not match its metadata".into(),
            ));
        }
        if record.id != self.summary.id
            || record.schema_version != self.schema_version
            || record.proposal_type != self.summary.proposal_type
            || record.domain != self.summary.domain
            || record.repair_kind != self.summary.repair_kind
            || record.state != self.summary.state
            || record.recovery_state != self.summary.recovery_state
            || record.recovery_reason != self.summary.recovery_reason
            || record.connection_id != self.connection_id
            || record.model_id != self.model_id
            || record.roles.requesting_agent_id != self.requesting_agent_id
            || record.roles.preparing_agent_id != self.preparing_agent_id
            || record.roles.serving_model_id != self.serving_model_id
            || record.parent_task_id != self.parent_task_id
            || record.attempt_id != self.attempt_id
            || record.baseline_revision != self.summary.baseline_revision
            || record.created_at != self.created_at
            || record.updated_at != self.updated_at
            || record.record_revision != self.record_revision
        {
            return Err(StorageError::InvalidRecord(format!(
                "durable record columns do not match the stored record body \
                 (id={}, schema={}, type={}, domain={}, kind={}, state={}, recovery={}, \
                  reason={:?}/{:?}, conn={}, model={:?}/{:?}, req={:?}/{:?}, prep={}, \
                  serving={}, parent={:?}/{:?}, attempt={:?}/{:?}, baseline={}/{} \
                  created={}/{}, updated={}/{}, revision={}/{})",
                record.id == self.summary.id,
                record.schema_version == self.schema_version,
                record.proposal_type == self.summary.proposal_type,
                record.domain == self.summary.domain,
                record.repair_kind == self.summary.repair_kind,
                record.state == self.summary.state,
                record.recovery_state == self.summary.recovery_state,
                record.recovery_reason,
                self.summary.recovery_reason,
                record.connection_id == self.connection_id,
                record.model_id,
                self.model_id,
                record.roles.requesting_agent_id,
                self.requesting_agent_id,
                record.roles.preparing_agent_id == self.preparing_agent_id,
                record.roles.serving_model_id == self.serving_model_id,
                record.parent_task_id,
                self.parent_task_id,
                record.attempt_id,
                self.attempt_id,
                record.baseline_revision,
                self.summary.baseline_revision,
                record.created_at,
                self.created_at,
                record.updated_at,
                self.updated_at,
                record.record_revision,
                self.record_revision
            )));
        }
        record.parse_proposal()?;
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_provider_tools::{
        AgentRepairProposal, ProposalBinding, grant_scope_fingerprint,
    };
    use crate::configuration::{ConfigPatch, ConfigValue};
    use crate::provider_diagnostics::{RepairKind, RepairProposal};
    use crate::provider_setup::GuideActionKind;
    use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission, SETUP_ASSISTANT_AGENT_ID};
    use rc_core::config::Settings;

    fn fixture_proposal(id: &str, now: i64) -> AgentRepairProposal {
        let settings = Settings::default();
        let baseline = crate::configuration::revision(&settings);
        let mut grant = AgentToolGrant::new(
            "agent-tool-test",
            "test",
            &[AgentToolPermission::ProviderRepairPropose],
        );
        grant.connections = vec!["ollama-broken".into()];
        grant.allow_any_agent = false;
        grant.agents = vec![SETUP_ASSISTANT_AGENT_ID.into()];
        grant.expires = Some(now + 3600);
        AgentRepairProposal {
            proposal: RepairProposal {
                id: id.into(),
                kind: RepairKind::FixEndpoint,
                connection_id: "ollama-broken".into(),
                model_id: None,
                problem_key: "guide.repair.endpoint.problem".into(),
                evidence: vec!["guide.repair.evidence.invalid_endpoint".into()],
                assumptions: vec!["the proposed endpoint is the documented default".into()],
                affected_settings: vec!["ai.connection.url".into()],
                expected_outcome_key: "guide.repair.endpoint.expected".into(),
                required_permission: crate::provider_diagnostics::RepairPermission::OwnerApproval,
                reversible: true,
                verify_step: "test_connection".into(),
                baseline_revision: baseline,
                config_patch: Some(ConfigPatch {
                    step_id: "ai.connection.url".into(),
                    target: Some("ollama-broken".into()),
                    value: ConfigValue::text("http://127.0.0.1:11434"),
                }),
                action: GuideActionKind::TestConnection,
            },
            binding: ProposalBinding {
                connection_id: "ollama-broken".into(),
                connection_fingerprint: "connection-fp".into(),
                model_id: None,
                model_fingerprint: None,
                credential_generation: 0,
                permission: AgentToolPermission::ProviderRepairPropose,
                grant_id: grant.id.clone(),
                grant_fingerprint: grant_scope_fingerprint(&grant),
                agent_id: SETUP_ASSISTANT_AGENT_ID.into(),
                serving_model_id: "local-test-model".into(),
                definition_digest: None,
                baseline_revision: baseline,
                credential_fingerprint: Some("not_required".into()),
                created_at: now,
            },
        }
    }

    fn store() -> (tempfile::TempDir, SqliteProposalStore) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.sqlite3");
        let store = SqliteProposalStore::open_or_create(&path).unwrap();
        (dir, store)
    }

    #[test]
    fn durable_record_round_trips_and_is_bounded() {
        let (dir, store) = store();
        assert_eq!(
            store.schema_version().unwrap(),
            crate::session_store::SESSION_SCHEMA_VERSION
        );
        let proposal = fixture_proposal("repair:test~1", 100);
        let record = DurableProposalRecord::from_proposal(&proposal, 100).unwrap();
        store.insert_prepared(&record).unwrap();
        let loaded = store.load(&record.id).unwrap().unwrap();
        assert_eq!(loaded, record);
        assert_eq!(loaded.parse_proposal().unwrap(), proposal);
        drop(store);
        let reopened =
            SqliteProposalStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
        assert_eq!(reopened.load(&record.id).unwrap().unwrap().id, record.id);
    }

    #[test]
    fn terminal_proposals_cannot_be_reopened_by_reinsertion_and_ids_do_not_reuse() {
        let (_dir, store) = store();
        let proposal = fixture_proposal("repair:test~1", 100);
        let record = DurableProposalRecord::from_proposal(&proposal, 100).unwrap();
        store.insert_prepared(&record).unwrap();
        let rejected = store
            .reject(
                &record.id,
                record.record_revision,
                101,
                &ProposalDecisionRecord::new(101, "rejected", "owner"),
            )
            .unwrap();
        assert_eq!(rejected.state, DurableProposalState::Rejected);
        let duplicate = DurableProposalRecord::from_proposal(&proposal, 102).unwrap();
        assert!(matches!(
            store.insert_prepared(&duplicate),
            Err(StorageError::Constraint(_))
        ));
        let other =
            DurableProposalRecord::from_proposal(&fixture_proposal("repair:test~2", 103), 103)
                .unwrap();
        store.insert_prepared(&other).unwrap();
        let page = store
            .query(&ProposalQuery {
                awaiting_owner: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.summaries.len(), 1);
        assert_eq!(page.summaries[0].id, "repair:test~2");
    }

    #[test]
    fn concurrent_claim_transitions_allow_only_one_winner() {
        let (_dir, store) = store();
        let proposal = fixture_proposal("repair:test~1", 100);
        let record = DurableProposalRecord::from_proposal(&proposal, 100).unwrap();
        store.insert_prepared(&record).unwrap();
        let intent = ApplyIntent {
            attempt_id: "attempt-1".into(),
            expected_before_revision: record.baseline_revision,
            expected_after_revision: record.baseline_revision + 1,
            before_file_digest: Some("before".into()),
            expected_after_file_digest: Some("after".into()),
            action_only: false,
        };
        let first = store
            .claim_apply(
                &record.id,
                record.record_revision,
                &intent,
                Some("owner"),
                "rcommander",
                101,
                &ProposalDecisionRecord::new(101, "approved", "owner"),
            )
            .unwrap();
        assert_eq!(first.state, DurableProposalState::Applying);
        let second = store.claim_apply(
            &record.id,
            record.record_revision,
            &intent,
            Some("owner"),
            "rcommander",
            102,
            &ProposalDecisionRecord::new(102, "approved", "owner"),
        );
        assert!(second.is_err());
        assert_eq!(
            store.load(&record.id).unwrap().unwrap().state,
            DurableProposalState::Applying
        );
    }

    #[test]
    fn tampered_record_is_detected_and_marked_integrity_invalid_without_execution() {
        let (_dir, store) = store();
        let proposal = fixture_proposal("repair:test~1", 100);
        let record = DurableProposalRecord::from_proposal(&proposal, 100).unwrap();
        store.insert_prepared(&record).unwrap();
        // Externally modify the JSON payload without updating the digest.
        store
            .database
            .write(|transaction| {
                transaction
                    .execute(
                        "UPDATE durable_proposals SET record_json = replace(record_json, \
                         'http://127.0.0.1:11434', 'http://evil.invalid:1') WHERE id = ?1",
                        [&record.id],
                    )
                    .map_err(map_sql_error)?;
                Ok(())
            })
            .unwrap();
        assert!(store.load(&record.id).is_err());
        let summary = store
            .mark_integrity_invalid(&record.id, "integrity_check_failed", 105)
            .unwrap();
        assert_eq!(summary.recovery_state, RecoveryState::IntegrityInvalid);
        let candidates = store.load_recovery_candidates(10).unwrap();
        assert_eq!(candidates.len(), 1);
        assert!(candidates[0].record.is_err());
        assert_eq!(
            candidates[0].summary.recovery_state,
            RecoveryState::IntegrityInvalid
        );
    }

    #[test]
    fn bounded_query_filters_pagination_and_retention_protect_pending() {
        let (_dir, store) = store();
        for index in 0..4 {
            let proposal = fixture_proposal(&format!("repair:test~{index}"), 100 + index);
            let record = DurableProposalRecord::from_proposal(&proposal, 100 + index).unwrap();
            store.insert_prepared(&record).unwrap();
        }
        let first = store
            .query(&ProposalQuery {
                limit: 2,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(first.summaries.len(), 2);
        assert!(first.has_more);
        let second = store
            .query(&ProposalQuery {
                limit: 2,
                cursor: first.next_cursor,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(second.summaries.len(), 2);
        assert!(!second.has_more);
        let pending: Vec<String> = first
            .summaries
            .iter()
            .chain(second.summaries.iter())
            .map(|summary| summary.id.clone())
            .collect();
        assert_eq!(pending.len(), 4);
        let report = store
            .prune_terminal(
                &RetentionPolicy {
                    terminal_retention_seconds: 0,
                    max_terminal_records: 0,
                },
                10_000,
            )
            .unwrap();
        assert_eq!(report.deleted.len(), 0);
        assert_eq!(report.retained_pending, 4);
    }

    #[test]
    fn secret_bearing_patch_is_refused_at_persistence_boundary() {
        let proposal = fixture_proposal("repair:secret~1", 100);
        let mut leaked = proposal.clone();
        leaked.proposal.config_patch.as_mut().unwrap().value =
            ConfigValue::text("https://user:pass@example.invalid/v1");
        assert!(matches!(
            DurableProposalRecord::from_proposal(&leaked, 100),
            Err(StorageError::InvalidRecord(_))
        ));
        let mut query = proposal;
        query.proposal.config_patch.as_mut().unwrap().value =
            ConfigValue::text("https://example.invalid/v1?api_key=abc");
        assert!(text_contains_secret_material(
            config_value_text(&query.proposal.config_patch.as_ref().unwrap().value).unwrap()
        ));
    }

    fn scoped_record(
        id: &str,
        agent: &str,
        model_id: Option<&str>,
        grant_id: &str,
        affected_settings: &[&str],
        created_at: i64,
    ) -> DurableProposalRecord {
        let mut proposal = fixture_proposal(id, created_at);
        proposal.binding.agent_id = agent.into();
        proposal.binding.model_id = model_id.map(str::to_string);
        proposal.proposal.model_id = model_id.map(str::to_string);
        proposal.binding.grant_id = grant_id.into();
        proposal.proposal.affected_settings = affected_settings
            .iter()
            .map(|value| value.to_string())
            .collect();
        DurableProposalRecord::from_proposal(&proposal, created_at).unwrap()
    }

    #[test]
    fn complete_recovery_pagination_covers_every_eligible_record_with_stable_priority_cursor() {
        let (_dir, store) = store();
        let now = 1_000;
        for index in 0..260 {
            let id = format!("repair:page~{index:04}");
            let record = DurableProposalRecord::from_proposal(
                &fixture_proposal(&id, now + index),
                now + index,
            )
            .unwrap();
            store.insert_prepared(&record).unwrap();
        }
        let applying =
            DurableProposalRecord::from_proposal(&fixture_proposal("repair:page~9999", now), now)
                .unwrap();
        store.insert_prepared(&applying).unwrap();
        let intent = ApplyIntent {
            attempt_id: "attempt-page".into(),
            expected_before_revision: applying.baseline_revision,
            expected_after_revision: applying.baseline_revision + 1,
            before_file_digest: Some("before".into()),
            expected_after_file_digest: Some("after".into()),
            action_only: false,
        };
        store
            .claim_apply(
                &applying.id,
                applying.record_revision,
                &intent,
                Some("owner"),
                "rcommander",
                now,
                &ProposalDecisionRecord::new(now, "approved", "owner"),
            )
            .unwrap();
        assert_eq!(store.count_recovery_eligible().unwrap(), 261);

        let mut cursor: Option<RecoveryCursor> = None;
        let mut seen: Vec<String> = Vec::new();
        let mut pages = 0;
        loop {
            let page = store.load_recovery_page(cursor.as_ref(), 25).unwrap();
            pages += 1;
            for candidate in &page.candidates {
                seen.push(candidate.summary.id.clone());
            }
            if pages == 1 {
                assert_eq!(
                    seen[0], "repair:page~9999",
                    "interrupted effects must be examined before ordinary pending proposals"
                );
            }
            if pages == 2 {
                // State changes during recovery: reject one record that has not been visited yet
                // and move the visited interrupted record to uncertain. The keyset cursor on the
                // stable id must neither duplicate nor skip records.
                let target = "repair:page~0250";
                let record = store.load(target).unwrap().unwrap();
                store
                    .reject(
                        target,
                        record.record_revision,
                        now + 500,
                        &ProposalDecisionRecord::new(now + 500, "rejected", "owner"),
                    )
                    .unwrap();
                let applying_now = store.load(&applying.id).unwrap().unwrap();
                store
                    .abort_apply(
                        &applying.id,
                        applying_now.record_revision,
                        DurableProposalState::Uncertain,
                        RecoveryState::Uncertain,
                        "configuration_changed_during_apply",
                        None,
                        now + 500,
                        None,
                    )
                    .unwrap();
            }
            if page.has_more {
                cursor = Some(RecoveryCursor::parse(&page.next_cursor.unwrap()).unwrap());
            } else {
                break;
            }
        }
        assert!(pages >= 10, "several complete pages are required: {pages}");
        let unique: std::collections::BTreeSet<&String> = seen.iter().collect();
        assert_eq!(unique.len(), seen.len(), "no record may be returned twice");
        assert_eq!(
            seen.len(),
            260,
            "rejected-before-visit row leaves the eligible set"
        );
        assert!(!seen.contains(&"repair:page~0250".to_string()));
        let pending: Vec<&String> = seen.iter().skip(1).collect();
        let mut sorted = pending.clone();
        sorted.sort();
        assert_eq!(pending, sorted, "stable id order inside a priority bucket");
    }

    #[test]
    fn recovery_run_progress_is_persisted_and_restart_marks_interruption() {
        let (_dir, store) = store();
        let now = 3_000;
        let record =
            DurableProposalRecord::from_proposal(&fixture_proposal("repair:run~1", now), now)
                .unwrap();
        store.insert_prepared(&record).unwrap();
        let run = store.begin_recovery_run(now, false).unwrap();
        assert_eq!(run.state, RecoveryRunState::InProgress);
        assert_eq!(run.total_eligible, 1);
        store
            .update_recovery_run(
                run.id,
                RecoveryPhase::Revalidate,
                Some("1:repair:run~1"),
                1,
                0,
                now + 1,
            )
            .unwrap();
        let latest = store.latest_recovery_run().unwrap().unwrap();
        assert_eq!(latest.phase, RecoveryPhase::Revalidate);
        assert_eq!(latest.cursor.as_deref(), Some("1:repair:run~1"));
        assert_eq!(latest.processed, 1);
        let interrupted = store
            .interrupt_recovery_run(run.id, now + 2, Some("application_restarted"))
            .unwrap();
        assert_eq!(interrupted.state, RecoveryRunState::Interrupted);
        assert!(interrupted.finished_at.is_some());
        let resumed = store.begin_recovery_run(now + 3, true).unwrap();
        assert!(resumed.resumed_after_interruption);
        let completed = store.finish_recovery_run(resumed.id, now + 4).unwrap();
        assert_eq!(completed.state, RecoveryRunState::Completed);
        assert!(completed.finished_at.is_some());
        assert_eq!(
            store.latest_recovery_run().unwrap().unwrap().id,
            completed.id
        );
    }

    #[test]
    fn supersession_scope_respects_agent_model_grant_and_settings() {
        let (_dir, store) = store();
        let now = 2_000;
        let base = scoped_record(
            "repair:scope-base",
            "agent-a",
            None,
            "grant-1",
            &["ai.connection.url"],
            now,
        );
        store.insert_prepared(&base).unwrap();
        let independents = [
            scoped_record(
                "repair:scope-agent",
                "agent-b",
                None,
                "grant-1",
                &["ai.connection.url"],
                now + 10,
            ),
            scoped_record(
                "repair:scope-model",
                "agent-a",
                Some("model-x"),
                "grant-1",
                &["ai.connection.url"],
                now + 11,
            ),
            scoped_record(
                "repair:scope-grant",
                "agent-a",
                None,
                "grant-2",
                &["ai.connection.url"],
                now + 12,
            ),
            scoped_record(
                "repair:scope-settings",
                "agent-a",
                None,
                "grant-1",
                &["ai.connection.timeout"],
                now + 13,
            ),
        ];
        for record in &independents {
            store.insert_prepared(record).unwrap();
        }
        // Independent identities never invalidate the baseline proposal.
        assert_eq!(
            store
                .find_newer_pending_in_scope(&base.supersession_scope(), base.created_at, &base.id)
                .unwrap(),
            None
        );
        // No independent pair supersedes its own counterpart either.
        for record in &independents {
            assert_eq!(
                store
                    .find_newer_pending_in_scope(
                        &record.supersession_scope(),
                        record.created_at,
                        &record.id
                    )
                    .unwrap(),
                None,
                "{} must stay independent",
                record.id
            );
        }
        // Same timestamp resolution: deterministic id tie-break, newer id wins.
        let tie_a = scoped_record(
            "repair:scope-tie~a",
            "agent-a",
            None,
            "grant-1",
            &["ai.connection.url"],
            now + 20,
        );
        let tie_b = scoped_record(
            "repair:scope-tie~b",
            "agent-a",
            None,
            "grant-1",
            &["ai.connection.url"],
            now + 20,
        );
        store.insert_prepared(&tie_a).unwrap();
        store.insert_prepared(&tie_b).unwrap();
        assert_eq!(
            store
                .find_newer_pending_in_scope(
                    &tie_a.supersession_scope(),
                    tie_a.created_at,
                    &tie_a.id
                )
                .unwrap()
                .as_deref(),
            Some("repair:scope-tie~b")
        );
        assert_eq!(
            store
                .find_newer_pending_in_scope(
                    &tie_b.supersession_scope(),
                    tie_b.created_at,
                    &tie_b.id
                )
                .unwrap(),
            None
        );
        assert!(
            store
                .find_newer_pending_in_scope(&base.supersession_scope(), base.created_at, &base.id)
                .unwrap()
                .is_some()
        );
        // Once the newer records are invalidated they must stop suppressing the older one.
        for id in ["repair:scope-tie~a", "repair:scope-tie~b"] {
            let record = store.load(id).unwrap().unwrap();
            store
                .reject(
                    id,
                    record.record_revision,
                    now + 30,
                    &ProposalDecisionRecord::new(now + 30, "rejected", "owner"),
                )
                .unwrap();
        }
        assert_eq!(
            store
                .find_newer_pending_in_scope(&base.supersession_scope(), base.created_at, &base.id)
                .unwrap(),
            None
        );
        // Newest-first supersession pages cover every surviving pending/valid record once.
        let mut collected = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0;
        loop {
            let page = store.load_supersession_page(cursor.as_deref(), 2).unwrap();
            pages += 1;
            collected.extend(page.entries.iter().map(|(id, _)| id.clone()));
            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
        }
        assert_eq!(collected.len(), 5);
        assert_eq!(pages, 3);
        let unique: std::collections::BTreeSet<&String> = collected.iter().collect();
        assert_eq!(unique.len(), 5);
        assert_eq!(collected[0], "repair:scope-settings");
    }
}
