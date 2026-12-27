//! Headless, read-only Workplace query and presentation contracts (Milestone 2E.1).
//!
//! This service reads the authoritative `ProposalStore` directly; it keeps no task counter and
//! no second proposal registry. The eventual Workplace UI can render these bounded summaries and
//! request a detailed record for one item. No secrets or raw proposal payloads are exposed.

use crate::durable_proposals::{
    DurableProposalRecord, DurableProposalState, ProposalQuery, ProposalStore, ProposalSummary,
    RecoveryState, VerificationStatus,
};
use crate::session_store::StorageError;
use serde::{Deserialize, Serialize};

/// Bounded Workplace filter. All fields are optional; the default is the newest page.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceProposalFilter {
    /// Proposals awaiting an owner decision (pending and valid).
    #[serde(default)]
    pub awaiting_my_decision: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_by_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related_task_id: Option<String>,
    /// Recently completed records updated at/after this unix timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recently_completed_since: Option<i64>,
    #[serde(default)]
    pub expired_or_invalidated: bool,
    #[serde(default)]
    pub requires_reconciliation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// Bounded by the storage layer (default 50, maximum 200).
    #[serde(default)]
    pub limit: usize,
}

impl WorkplaceProposalFilter {
    fn to_store_query(&self) -> ProposalQuery {
        ProposalQuery {
            state: None,
            recovery: None,
            awaiting_owner: self.awaiting_my_decision,
            agent_id: self.prepared_by_agent.clone(),
            connection_id: self.connection_id.clone(),
            parent_task_id: self.related_task_id.clone(),
            recently_completed_since: self.recently_completed_since,
            invalidated: self.expired_or_invalidated,
            requires_reconciliation: self.requires_reconciliation,
            cursor: self.cursor.clone(),
            limit: self.limit,
        }
    }
}

/// Navigation destination understood by a future Workplace shell and the current owner UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkplaceNavigation {
    SecurityProposals,
    SetupGuideConnection { connection_id: String },
    SetupGuideProposal { proposal_id: String },
}

/// Deterministic owner action required for this item, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkplaceOwnerAction {
    None,
    ReviewDecision,
    Reconcile,
    FreshDiagnosis,
    VerifyResult,
}

impl WorkplaceOwnerAction {
    pub fn code(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ReviewDecision => "review_decision",
            Self::Reconcile => "reconcile",
            Self::FreshDiagnosis => "fresh_diagnosis",
            Self::VerifyResult => "verify_result",
        }
    }
}

/// Compact Workplace row. Localized presentation uses stable keys and structured fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceProposalItem {
    pub id: String,
    /// Localization key for a human-readable title (repair kind).
    pub title_key: String,
    pub repair_kind: String,
    pub proposal_type: String,
    /// Preparing and requesting logical agents (deduplicated, honest when absent).
    pub agent_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving_model_id: Option<String>,
    pub status: DurableProposalState,
    pub recovery_state: RecoveryState,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_reason_code: Option<String>,
    pub required_owner_action: WorkplaceOwnerAction,
    pub verification_status: VerificationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    pub requires_reconciliation: bool,
    pub revert_available: bool,
    pub integrity_ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigation: Option<WorkplaceNavigation>,
}

impl WorkplaceProposalItem {
    pub fn from_summary(summary: &ProposalSummary) -> Self {
        let mut agent_ids = Vec::new();
        if !summary.preparing_agent_id.trim().is_empty() {
            agent_ids.push(summary.preparing_agent_id.clone());
        }
        if let Some(requesting) = &summary.requesting_agent_id
            && !requesting.trim().is_empty()
            && !agent_ids.contains(requesting)
        {
            agent_ids.push(requesting.clone());
        }
        let title_key = title_key_for_repair_kind(&summary.repair_kind).to_string();
        let awaiting = summary.state == DurableProposalState::Pending
            && summary.recovery_state == RecoveryState::Valid;
        let invalidated = summary.recovery_state.is_invalidated();
        let reconsider = summary.requires_reconciliation();
        let waiting_reason_code = if reconsider {
            summary
                .recovery_reason
                .clone()
                .or_else(|| Some("reconciliation_required".into()))
        } else if awaiting {
            Some("awaiting_owner_decision".into())
        } else if invalidated {
            summary
                .recovery_reason
                .clone()
                .or_else(|| Some(summary.recovery_state.code().to_string()))
        } else if summary.state == DurableProposalState::Applied
            && summary.verification == VerificationStatus::Pending
        {
            Some("verification_pending".into())
        } else {
            summary.recovery_reason.clone()
        };
        let required_owner_action = if reconsider {
            WorkplaceOwnerAction::Reconcile
        } else if invalidated {
            WorkplaceOwnerAction::FreshDiagnosis
        } else if awaiting {
            WorkplaceOwnerAction::ReviewDecision
        } else if summary.state == DurableProposalState::Applied
            && summary.verification == VerificationStatus::Pending
        {
            WorkplaceOwnerAction::VerifyResult
        } else {
            WorkplaceOwnerAction::None
        };
        let navigation = if invalidated {
            Some(WorkplaceNavigation::SetupGuideConnection {
                connection_id: summary.connection_id.clone(),
            })
        } else if summary.state == DurableProposalState::Pending {
            Some(WorkplaceNavigation::SetupGuideProposal {
                proposal_id: summary.id.clone(),
            })
        } else if summary.state == DurableProposalState::Applied && summary.revert_available {
            Some(WorkplaceNavigation::SecurityProposals)
        } else {
            None
        };
        let serving_model_id =
            (!summary.serving_model_id.trim().is_empty()).then(|| summary.serving_model_id.clone());
        let connection_id =
            (!summary.connection_id.trim().is_empty()).then(|| summary.connection_id.clone());
        Self {
            id: summary.id.clone(),
            title_key,
            repair_kind: summary.repair_kind.clone(),
            proposal_type: summary.proposal_type.clone(),
            agent_ids,
            serving_model_id,
            status: summary.state,
            recovery_state: summary.recovery_state,
            created_at: summary.created_at,
            updated_at: summary.updated_at,
            waiting_reason_code,
            required_owner_action,
            verification_status: summary.verification,
            connection_id,
            model_id: summary.model_id.clone(),
            parent_task_id: summary.parent_task_id.clone(),
            attempt_id: summary.attempt_id.clone(),
            requires_reconciliation: reconsider,
            revert_available: summary.revert_available,
            integrity_ok: summary.integrity_ok,
            navigation,
        }
    }
}

/// One bounded Workplace page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceProposalPage {
    pub items: Vec<WorkplaceProposalItem>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// Safe technical detail on demand for one proposal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceTechnicalDetails {
    pub baseline_revision: String,
    pub permission: String,
    pub grant_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approving_owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executing_runtime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_ref: Option<String>,
    pub evidence_refs: Vec<String>,
    pub decision_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply_attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_before_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_after_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_history_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_detail: Option<String>,
    pub repair_kind: String,
    pub reversible: bool,
    /// Safe, bounded one-line proposal summary; never a raw payload or secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_outcome_key: Option<String>,
    pub affected_settings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceProposalDetail {
    pub item: WorkplaceProposalItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub technical: Option<WorkplaceTechnicalDetails>,
}

/// Read-only query service over the authoritative proposal store.
pub struct WorkplaceProposalService<'a> {
    store: &'a dyn ProposalStore,
    now: i64,
}

impl<'a> WorkplaceProposalService<'a> {
    pub fn new(store: &'a dyn ProposalStore, now: i64) -> Self {
        Self { store, now }
    }

    pub fn now(&self) -> i64 {
        self.now
    }

    /// Bounded summaries first.
    pub fn query(
        &self,
        filter: &WorkplaceProposalFilter,
    ) -> Result<WorkplaceProposalPage, StorageError> {
        let page = self.store.query(&filter.to_store_query())?;
        Ok(WorkplaceProposalPage {
            items: page
                .summaries
                .iter()
                .map(WorkplaceProposalItem::from_summary)
                .collect(),
            next_cursor: page.next_cursor,
            has_more: page.has_more,
        })
    }

    /// Detailed record for one item on request.
    pub fn detail(&self, id: &str) -> Result<Option<WorkplaceProposalDetail>, StorageError> {
        self.store
            .load(id)
            .map(|record| record.as_ref().map(detail_from_record))
    }
}

fn detail_from_record(record: &DurableProposalRecord) -> WorkplaceProposalDetail {
    let summary = ProposalSummary::from_record(record);
    let item = WorkplaceProposalItem::from_summary(&summary);
    let safe_proposal = record.parse_proposal().ok();
    let proposed_summary = safe_proposal
        .as_ref()
        .map(|proposal| safe_summary(&proposal.proposal.proposed_summary(), 200));
    let receipt = record.receipt.as_ref();
    let technical = WorkplaceTechnicalDetails {
        baseline_revision: record.baseline_revision.to_string(),
        permission: record.permission.clone(),
        grant_id: record.grant_id.clone(),
        approving_owner: record.roles.approving_owner.clone(),
        executing_runtime: record.roles.executing_runtime.clone(),
        checkpoint_ref: record.checkpoint_ref.clone(),
        evidence_refs: record.evidence_refs.clone(),
        decision_count: record.decision_history.len(),
        effect_phase: record.effect_phase.map(|phase| phase.code().to_string()),
        apply_attempt_id: record
            .apply_intent
            .as_ref()
            .map(|intent| intent.attempt_id.clone()),
        revert_attempt_id: record.revert_attempt_id.clone(),
        receipt_before_revision: receipt
            .and_then(|receipt| receipt.before_settings_revision)
            .map(|revision| revision.to_string()),
        receipt_after_revision: receipt
            .and_then(|receipt| receipt.after_settings_revision)
            .map(|revision| revision.to_string()),
        revert_history_version: receipt
            .and_then(|receipt| receipt.revert.as_ref())
            .map(|revert| revert.history_version),
        recovery_reason: record.recovery_reason.clone(),
        recovery_detail: record.recovery_detail.clone(),
        repair_kind: record.repair_kind.clone(),
        reversible: safe_proposal
            .as_ref()
            .is_some_and(|proposal| proposal.proposal.reversible),
        proposed_summary,
        verify_step: safe_proposal
            .as_ref()
            .map(|proposal| proposal.proposal.verify_step.clone()),
        expected_outcome_key: safe_proposal
            .as_ref()
            .map(|proposal| proposal.proposal.expected_outcome_key.clone()),
        affected_settings: safe_proposal
            .as_ref()
            .map(|proposal| proposal.proposal.affected_settings.clone())
            .unwrap_or_default(),
    };
    WorkplaceProposalDetail {
        item,
        technical: Some(technical),
    }
}

fn title_key_for_repair_kind(code: &str) -> &'static str {
    match code {
        "fix_endpoint" => "guide.repair.endpoint.title",
        "set_executable" => "guide.repair.executable.title",
        "set_models_directory" => "guide.repair.models_dir.title",
        "add_manual_model" | "fix_manual_model" => "guide.repair.manual_model.title",
        "enable_connection" => "guide.repair.enable.title",
        "open_wallet" => "guide.repair.wallet.title",
        "open_settings" => "guide.repair.settings.title",
        _ => "agent.proposals.title.generic",
    }
}

/// Keep one-line summaries free of URL credentials and sensitive query parameters.
fn safe_summary(text: &str, limit: usize) -> String {
    let mut output = String::new();
    for token in text.split_whitespace() {
        let cleaned = if let Some(index) = token.find("://") {
            let scheme = &token[..index + 3];
            let rest = &token[index + 3..];
            let rest = rest.split(['?', '#']).next().unwrap_or(rest);
            let (authority, path) = match rest.find('/') {
                Some(position) => (&rest[..position], &rest[position..]),
                None => (rest, ""),
            };
            let host = authority.rsplit('@').next().unwrap_or(authority);
            format!("{scheme}{host}{path}")
        } else {
            token.to_string()
        };
        if !output.is_empty() {
            output.push(' ');
        }
        output.push_str(&cleaned);
        if output.chars().count() >= limit {
            break;
        }
    }
    output
        .chars()
        .filter(|character| !character.is_control())
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_provider_tools::{
        AgentRepairProposal, ProposalBinding, connection_binding_fingerprint,
        grant_scope_fingerprint,
    };
    use crate::configuration::{ConfigPatch, ConfigValue};
    use crate::durable_proposals::{DurableProposalRecord, SqliteProposalStore};
    use crate::provider_diagnostics::{RepairKind, RepairProposal};
    use crate::provider_setup::GuideActionKind;
    use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission, SETUP_ASSISTANT_AGENT_ID};
    use rc_core::config::Settings;
    use rc_core::providers::{ProviderConnection, ProviderKind};

    const NOW: i64 = 1_700_000_000;

    fn proposal(id: &str, agent: &str, now: i64) -> AgentRepairProposal {
        let mut settings = Settings::default();
        settings
            .agent
            .model_catalog
            .connections
            .push(ProviderConnection {
                id: "ollama-broken".into(),
                kind: ProviderKind::Ollama,
                base_url: "http://127.0.0.1:9".into(),
                ..ProviderConnection::default()
            });
        let baseline = crate::configuration::revision(&settings);
        let mut grant = AgentToolGrant::new(
            "agent-tool-test",
            "test",
            &[AgentToolPermission::ProviderRepairPropose],
        );
        grant.connections = vec!["ollama-broken".into()];
        grant.allow_any_agent = false;
        grant.agents = vec![agent.to_string()];
        grant.expires = Some(now + 3600);
        AgentRepairProposal {
            proposal: RepairProposal {
                id: id.into(),
                kind: RepairKind::FixEndpoint,
                connection_id: "ollama-broken".into(),
                model_id: None,
                problem_key: "guide.repair.endpoint.problem".into(),
                evidence: vec![],
                assumptions: vec![],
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
                connection_fingerprint: connection_binding_fingerprint(
                    &settings.agent.model_catalog.connections[0],
                    None,
                ),
                model_id: None,
                model_fingerprint: None,
                credential_generation: 0,
                credential_fingerprint: Some("not_required".into()),
                permission: AgentToolPermission::ProviderRepairPropose,
                grant_id: "agent-tool-test".into(),
                grant_fingerprint: grant_scope_fingerprint(&grant),
                agent_id: agent.to_string(),
                serving_model_id: "served-by".into(),
                definition_digest: None,
                baseline_revision: baseline,
                created_at: now,
            },
        }
    }

    fn seed_store() -> (tempfile::TempDir, SqliteProposalStore) {
        let dir = tempfile::tempdir().unwrap();
        let store =
            SqliteProposalStore::open_or_create(dir.path().join("session.sqlite3")).unwrap();
        for (index, agent) in [SETUP_ASSISTANT_AGENT_ID, "other-agent"]
            .into_iter()
            .enumerate()
        {
            let proposal = proposal(&format!("repair:test~{index}"), agent, NOW + index as i64);
            let mut record =
                DurableProposalRecord::from_proposal(&proposal, NOW + index as i64).unwrap();
            if index == 1 {
                record.parent_task_id = Some("task-42".into());
                record.seal();
            }
            store.insert_prepared(&record).unwrap();
        }
        (dir, store)
    }

    #[test]
    fn workplace_filters_paginates_and_returns_compact_summaries() {
        let (_dir, store) = seed_store();
        let service = WorkplaceProposalService::new(&store, NOW + 10);
        let page = service
            .query(&WorkplaceProposalFilter {
                limit: 1,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert!(page.has_more);
        assert!(page.next_cursor.is_some());
        let second = service
            .query(&WorkplaceProposalFilter {
                limit: 1,
                cursor: page.next_cursor.clone(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(second.items.len(), 1);
        assert!(!second.has_more);
        let filtered = service
            .query(&WorkplaceProposalFilter {
                prepared_by_agent: Some(SETUP_ASSISTANT_AGENT_ID.into()),
                awaiting_my_decision: true,
                connection_id: Some("ollama-broken".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(filtered.items.len(), 1);
        assert_eq!(filtered.items[0].title_key, "guide.repair.endpoint.title");
        assert_eq!(
            filtered.items[0].required_owner_action,
            WorkplaceOwnerAction::ReviewDecision
        );
        assert_eq!(
            filtered.items[0].serving_model_id.as_deref(),
            Some("served-by")
        );
        let task = service
            .query(&WorkplaceProposalFilter {
                related_task_id: Some("task-42".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(task.items.len(), 1);
        assert_eq!(task.items[0].parent_task_id.as_deref(), Some("task-42"));
    }

    #[test]
    fn workplace_detail_exposes_only_safe_technical_fields() {
        let (_dir, store) = seed_store();
        let service = WorkplaceProposalService::new(&store, NOW + 10);
        let detail = service.detail("repair:test~1").unwrap().unwrap();
        assert_eq!(detail.item.id, "repair:test~1");
        let technical = detail.technical.unwrap();
        assert_eq!(technical.repair_kind, "fix_endpoint");
        assert_eq!(
            technical.proposed_summary.as_deref(),
            Some("http://127.0.0.1:11434")
        );
        assert_eq!(technical.grant_id, "agent-tool-test");
        assert_eq!(technical.decision_count, 0);
        assert_eq!(service.detail("missing").unwrap(), None);
    }
}
