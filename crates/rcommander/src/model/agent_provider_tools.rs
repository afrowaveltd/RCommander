//! Model bridge to the 2C agent-facing provider tools (inventory, inspection, diagnosis, Setup
//! Guide, resources and typed repair proposals) and the 2C.1 agent-scoped permission and
//! human repair-review surfaces.
//!
//! It builds the one passive `ProviderToolContext` from the same profile paths, credential
//! presence, observed surfaces, shared resource coordinator, proposal registry and live scoped
//! permission store the GUI/CLI use, and adds the six native tools to the ordinary chat registry.
//! Nothing here contacts a provider, downloads a model, starts an engine, runs inference or
//! changes configuration without an explicit owner decision on a typed proposal.

use super::Model;
use rc_core::agent_soul::CHAT_AGENT_ID;
use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission};
use rc_core::audit::Verdict;
use rc_runtime::agent_provider_tools::{
    AgentProposalState, AgentRepairProposal, ProposalProblem, ProposalReviewEnvironment,
    ProposalReviewError, ProviderAgentTool, ProviderToolContext, SharedAuditSink,
    StoredAgentProposal,
};
use rc_runtime::configuration::ApplyReceipt;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Explicit, validated request from the owner permission form.
///
/// The caller must choose connections and agents deliberately: an empty specific list with its
/// `any_*` flag false is refused, never widened silently.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentToolGrantRequest {
    pub permissions: Vec<AgentToolPermission>,
    pub any_connection: bool,
    pub connections: Vec<String>,
    pub any_agent: bool,
    pub agents: Vec<String>,
    /// Absolute unix timestamp after which the grant is dead.
    pub expires: Option<i64>,
    pub label: String,
}

impl Model {
    /// Stable logical identity of the agent currently acting in this profile: the Bootstrap
    /// agent while a chat session carries that specialization, otherwise the ordinary desktop
    /// chat agent. Never derived from the serving model.
    pub fn current_agent_id(&self) -> String {
        if self.chat_session.specialization.is_some() {
            rc_runtime::bootstrap_agent::BOOTSTRAP_AGENT_QUALIFICATION.to_string()
        } else {
            CHAT_AGENT_ID.to_string()
        }
    }

    /// Catalogue model id currently serving the agent (audit/display only, never authorization).
    pub fn current_serving_model_id(&self) -> String {
        self.chat_session.model.clone()
    }

    /// Build the passive tool context for this profile. Read-only; safe to call while rendering
    /// or building a chat round.
    pub fn provider_tool_context(&self) -> ProviderToolContext {
        let strata_surfaces: BTreeMap<String, rc_runtime::provider_diagnostics::StrataSurface> =
            self.provider_surfaces
                .borrow()
                .iter()
                .map(|(id, surface)| {
                    let mapped = match surface {
                        rc_llm::ProviderSurface::DirectEngine => {
                            rc_runtime::provider_diagnostics::StrataSurface::DirectEngine
                        }
                        rc_llm::ProviderSurface::DesktopHost => {
                            rc_runtime::provider_diagnostics::StrataSurface::DesktopHost
                        }
                    };
                    (id.clone(), mapped)
                })
                .collect();
        let credential_generations = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .map(|connection| {
                (
                    connection.id.clone(),
                    super::provider_verification_job::credential_generation_for(self, connection),
                )
            })
            .collect();
        let credential_fingerprints = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .filter_map(|connection| {
                self.proposal_credential_fingerprint(connection)
                    .map(|fingerprint| (connection.id.clone(), fingerprint))
            })
            .collect();
        ProviderToolContext {
            settings: self.settings.clone(),
            plugin_root: self.plugin_dir(),
            definition_dirs: self.provider_definition_dirs(),
            host_version: crate::VERSION.to_string(),
            evidence_path: Some(self.provider_evidence_path()),
            credentials: self.guide_credentials(),
            credential_generations,
            credential_fingerprints,
            strata_surfaces,
            resource_snapshot: self.resource_snapshot(),
            resource_coordinator: Some(self.resource_coordinator.clone()),
            permissions: self.agent_tool_permissions.clone(),
            audit: Some(SharedAuditSink::new(super::toolchat::AuditForward::new(
                self.chat_audit.0.clone(),
            ))),
            agent_id: self.current_agent_id(),
            model_id: self.current_serving_model_id(),
            proposal_registry: Some(self.agent_proposal_registry.clone()),
            now: chrono::Local::now().timestamp(),
        }
    }

    /// The live scoped permission store (shared with worker threads).
    pub fn agent_tool_permissions(&self) -> &rc_core::agent_tools::AgentToolPermissions {
        &self.agent_tool_permissions
    }

    /// Every configured agent-tool grant, active or revoked.
    pub fn agent_tool_grants(&self) -> Vec<AgentToolGrant> {
        self.agent_tool_permissions.snapshot()
    }

    /// Grants that carry one permission, for the owner-facing security page.
    pub fn agent_tool_grants_for(&self, permission: AgentToolPermission) -> Vec<AgentToolGrant> {
        self.agent_tool_permissions.grants_for(permission)
    }

    /// True when an active grant currently covers `permission` for any connection and agent.
    pub fn agent_tool_permission_active(&self, permission: AgentToolPermission) -> bool {
        let now = chrono::Local::now().timestamp();
        self.agent_tool_permissions
            .snapshot()
            .iter()
            .any(|grant| grant.covers(permission, None, now))
    }

    /// True when an active grant covers `permission` for the agent currently acting here.
    pub fn agent_tool_permission_active_for_current_agent(
        &self,
        permission: AgentToolPermission,
    ) -> bool {
        let now = chrono::Local::now().timestamp();
        self.agent_tool_permissions
            .is_granted_for(&self.current_agent_id(), permission, None, now)
    }

    /// Owner action: grant one read-only permission for every connection and every agent
    /// (legacy 2C convenience used by tests; the owner form uses [`Self::grant_agent_tool_scope`]).
    pub fn grant_agent_tool_permission(
        &mut self,
        permission: AgentToolPermission,
    ) -> Option<String> {
        if !permission.is_read_only() {
            return None;
        }
        let id = format!("agent-tool-{}", permission.code());
        let grant = AgentToolGrant::new(id.clone(), permission.code(), &[permission])
            .any_connection()
            .any_agent();
        self.agent_tool_permissions.grant(grant.clone());
        self.settings
            .agent
            .agent_tool_grants
            .retain(|existing| existing.id != id);
        self.settings.agent.agent_tool_grants.push(grant);
        self.mark_settings_dirty();
        Some(id)
    }

    fn next_agent_tool_grant_id(&self, now: i64) -> String {
        let existing: BTreeSet<String> = self
            .agent_tool_permissions
            .snapshot()
            .into_iter()
            .map(|grant| grant.id)
            .chain(
                self.settings
                    .agent
                    .agent_tool_grants
                    .iter()
                    .map(|grant| grant.id.clone()),
            )
            .collect();
        let base = format!("agent-tool-{now:x}");
        if !existing.contains(&base) {
            return base;
        }
        let mut suffix = 2u32;
        loop {
            let candidate = format!("{base}-{suffix}");
            if !existing.contains(&candidate) {
                return candidate;
            }
            suffix = suffix.saturating_add(1);
        }
    }

    /// Owner action: create a grant with an explicit connection scope and agent scope.
    ///
    /// Returns localization keys on invalid input; nothing is granted on error. Existing grants
    /// are never widened: a request always creates a new grant with exactly the requested scope.
    pub fn grant_agent_tool_scope(
        &mut self,
        request: &AgentToolGrantRequest,
    ) -> Result<String, &'static str> {
        let mut permissions: Vec<AgentToolPermission> = Vec::new();
        for permission in &request.permissions {
            if !permission.is_read_only() {
                return Err("agent.tools.grant.error.permission");
            }
            if !permissions.contains(permission) {
                permissions.push(*permission);
            }
        }
        if permissions.is_empty() {
            return Err("agent.tools.grant.error.permission");
        }
        let known_connections: BTreeSet<String> = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .map(|connection| connection.id.clone())
            .collect();
        let mut connections: Vec<String> = Vec::new();
        if !request.any_connection {
            for id in &request.connections {
                let id = id.trim().to_string();
                if id.is_empty() || !known_connections.contains(&id) {
                    return Err("agent.tools.grant.error.connection");
                }
                if !connections.contains(&id) {
                    connections.push(id);
                }
            }
            if connections.is_empty() {
                return Err("agent.tools.grant.error.connection");
            }
        }
        let mut agents: Vec<String> = Vec::new();
        if !request.any_agent {
            for agent in &request.agents {
                let agent = agent.trim().to_string();
                if agent.is_empty() || agent.chars().any(|c| c.is_control()) {
                    return Err("agent.tools.grant.error.agent");
                }
                if !agents.contains(&agent) {
                    agents.push(agent);
                }
            }
            if agents.is_empty() {
                return Err("agent.tools.grant.error.agent");
            }
        }
        let now = chrono::Local::now().timestamp();
        if let Some(expires) = request.expires
            && expires <= now
        {
            return Err("agent.tools.grant.error.expiry");
        }
        let id = self.next_agent_tool_grant_id(now);
        let label = if request.label.trim().is_empty() {
            permissions
                .iter()
                .map(|permission| permission.code())
                .collect::<Vec<_>>()
                .join("+")
        } else {
            request.label.trim().to_string()
        };
        let mut grant = AgentToolGrant::new(id.clone(), label, &permissions);
        if request.any_connection {
            grant = grant.any_connection();
        } else {
            for connection in &connections {
                grant = grant.connection(connection.clone());
            }
        }
        if request.any_agent {
            grant = grant.any_agent();
        } else {
            grant = grant.agents(agents.iter().cloned());
        }
        if let Some(expires) = request.expires {
            grant = grant.until(expires);
        }
        self.agent_tool_permissions.grant(grant.clone());
        self.settings
            .agent
            .agent_tool_grants
            .retain(|existing| existing.id != id);
        self.settings.agent.agent_tool_grants.push(grant);
        self.mark_settings_dirty();
        Ok(id)
    }

    /// Owner action: revoke one grant by id. Takes effect immediately in the shared store, so a
    /// running worker's next check and any pending result are refused; a running chat answer is
    /// stopped like any other grant revocation.
    pub fn revoke_agent_tool_grant(&mut self, id: &str) -> bool {
        let revoked = self.agent_tool_permissions.revoke(id);
        if revoked {
            if let Some(grant) = self
                .settings
                .agent
                .agent_tool_grants
                .iter_mut()
                .find(|grant| grant.id == id)
            {
                grant.revoked = true;
            }
            self.chat_stop();
            self.mark_settings_dirty();
        }
        revoked
    }

    /// Owner action: revoke every open agent-tool grant.
    pub fn revoke_all_agent_tool_grants(&mut self) -> usize {
        let count = self.agent_tool_permissions.revoke_all();
        for grant in &mut self.settings.agent.agent_tool_grants {
            grant.revoked = true;
        }
        if count > 0 {
            self.chat_stop();
            self.mark_settings_dirty();
        }
        count
    }

    /// The provider tools currently offered to chat: only those whose scoped permission covers
    /// the acting agent. A tool the agent cannot use costs no context window; the capability
    /// index still lists all six for discovery, and the service re-authorizes every call.
    pub fn offered_provider_agent_tools(
        &self,
    ) -> Vec<std::sync::Arc<dyn rc_runtime::native::NativeTool>> {
        let now = chrono::Local::now().timestamp();
        let agent = self.current_agent_id();
        let grants = self.agent_tool_permissions.snapshot();
        let allowed: Vec<ProviderAgentTool> = ProviderAgentTool::ALL
            .into_iter()
            .filter(|tool| {
                grants
                    .iter()
                    .any(|grant| grant.covers_for(tool.permission(), &agent, None, now))
            })
            .collect();
        if allowed.is_empty() {
            return Vec::new();
        }
        let context = self.provider_tool_context();
        rc_runtime::native::ProviderAgentTools::new(context).tools_for(&allowed)
    }

    /// Call one agent tool directly on the owner thread (CLI-like or test use). It follows the
    /// same typed contract, permission check, audit and passive guarantees as the chat tool path.
    pub fn call_provider_agent_tool(&self, tool: ProviderAgentTool, arguments: &Value) -> Value {
        let context = self.provider_tool_context();
        rc_runtime::agent_provider_tools::call_tool(&context, tool, arguments)
    }

    /// Runtime-held typed proposals, newest entries last by id order, with review state.
    /// Durable records are authoritative and survive in-memory cache eviction.
    pub fn agent_repair_proposals(&self) -> Vec<StoredAgentProposal> {
        self.merged_agent_proposals()
    }

    /// One runtime-held proposal by id.
    pub fn agent_repair_proposal(&self, id: &str) -> Option<StoredAgentProposal> {
        self.stored_proposal_for_id(id)
    }

    pub(crate) fn proposal_review_generation(&self, connection_id: &str) -> u64 {
        self.settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .map(|connection| {
                super::provider_verification_job::credential_generation_for(self, connection)
            })
            .unwrap_or(0)
    }

    /// Review a prepared agent repair proposal against current configuration, target identity,
    /// credential generation and live permission scope. Never changes anything.
    pub fn review_agent_repair_proposal(
        &self,
        proposal: &AgentRepairProposal,
    ) -> Result<(), ProposalProblem> {
        if self.durable_proposal_store.is_none() && self.durable_storage_failure.is_some() {
            return Err(ProposalProblem::StorageUnavailable);
        }
        if let Some(record) = self.durable_proposal_record(&proposal.proposal.id) {
            if record.parse_proposal().ok().as_ref() != Some(proposal) {
                return Err(ProposalProblem::ProposalChanged);
            }
            if let Some(problem) = self.durable_record_problem(&record) {
                return Err(problem);
            }
        }
        let definition_dirs = self.provider_definition_dirs();
        let plugin_root = self.plugin_dir();
        let credential_fingerprint =
            self.proposal_credential_fingerprint_for(&proposal.binding.connection_id);
        let environment = ProposalReviewEnvironment {
            definition_dirs: &definition_dirs,
            plugin_root: &plugin_root,
            credential_generation: self.proposal_review_generation(&proposal.binding.connection_id),
            credential_fingerprint: credential_fingerprint.as_deref(),
            permissions: &self.agent_tool_permissions,
            now: chrono::Local::now().timestamp(),
        };
        rc_runtime::agent_provider_tools::review_proposal(&self.settings, proposal, &environment)
    }

    /// Check a typed proposal against the original held under runtime ownership and its
    /// owner-review state. Returns the refusal when it may not be applied.
    fn proposal_state_problem(&self, proposal: &AgentRepairProposal) -> Option<ProposalProblem> {
        let stored = self.agent_proposal_registry.get(&proposal.proposal.id)?;
        if stored.proposal != *proposal {
            return Some(ProposalProblem::ProposalChanged);
        }
        match stored.state {
            AgentProposalState::Pending => None,
            AgentProposalState::Rejected => Some(ProposalProblem::ProposalRejected),
            AgentProposalState::Applied { .. } => Some(ProposalProblem::ProposalAlreadyApplied),
            AgentProposalState::Reverted => Some(ProposalProblem::ProposalReverted),
        }
    }

    /// Apply a reviewed agent proposal through the existing configuration contract. This is a
    /// human-review path: no agent tool calls it. Stale, changed, expired, rejected or revoked
    /// proposals are refused before any effect, and the existing `ApplyReceipt` / revert
    /// behavior is kept. When the proposal is held by the runtime registry its exact original
    /// must match and its state becomes `Applied`.
    pub fn apply_agent_repair_proposal(
        &mut self,
        proposal: &AgentRepairProposal,
    ) -> Result<Option<ApplyReceipt>, ProposalReviewError> {
        if self.durable_proposal_store.is_some() {
            return self.apply_durable_proposal(proposal);
        }
        if self.durable_storage_failure.is_some() {
            return Err(ProposalReviewError::Invalid(
                ProposalProblem::StorageUnavailable,
            ));
        }
        if let Some(problem) = self.proposal_state_problem(proposal) {
            return Err(ProposalReviewError::Invalid(problem));
        }
        let definition_dirs = self.provider_definition_dirs();
        let plugin_root = self.plugin_dir();
        let credential_fingerprint =
            self.proposal_credential_fingerprint_for(&proposal.binding.connection_id);
        let environment = ProposalReviewEnvironment {
            definition_dirs: &definition_dirs,
            plugin_root: &plugin_root,
            credential_generation: self.proposal_review_generation(&proposal.binding.connection_id),
            credential_fingerprint: credential_fingerprint.as_deref(),
            permissions: &self.agent_tool_permissions,
            now: chrono::Local::now().timestamp(),
        };
        let receipt = rc_runtime::agent_provider_tools::apply_reviewed_proposal(
            &mut self.settings,
            proposal,
            &environment,
        )?;
        if receipt.is_some() {
            self.refresh_provider_views_after_change();
            self.mark_settings_dirty();
        }
        if self
            .agent_proposal_registry
            .get(&proposal.proposal.id)
            .is_some()
        {
            self.agent_proposal_registry.mark_applied(
                &proposal.proposal.id,
                receipt.clone(),
                chrono::Local::now().timestamp(),
            );
        }
        Ok(receipt)
    }

    pub(crate) fn audit_agent_proposal_decision(
        &mut self,
        operation: &str,
        proposal: &AgentRepairProposal,
        verdict: Verdict,
        status: &str,
    ) {
        let origin = format!("agent:{}", proposal.binding.agent_id);
        let note = format!(
            "decision=owner; status={}; agent={}; model={}; permission={}; grant={}; proposal={}; connection={}",
            sanitize_audit_field(status),
            sanitize_audit_field(&proposal.binding.agent_id),
            sanitize_audit_field(&proposal.binding.serving_model_id),
            proposal.binding.permission.code(),
            sanitize_audit_field(&proposal.binding.grant_id),
            sanitize_audit_field(&proposal.proposal.id),
            sanitize_audit_field(&proposal.binding.connection_id),
        );
        let compact: String = note
            .chars()
            .map(|character| {
                if character.is_control() {
                    ' '
                } else {
                    character
                }
            })
            .collect();
        let bounded = if compact.chars().count() <= 240 {
            compact
        } else {
            compact.chars().take(239).collect::<String>() + "…"
        };
        self.audit().record(
            &origin,
            operation,
            &proposal.binding.connection_id,
            "owner-review",
            verdict,
            &bounded,
        );
    }

    /// Owner decision: approve a runtime-held proposal by id and apply its exact original typed
    /// proposal. A stale, rejected, revoked or changed proposal produces no configuration change.
    pub fn approve_agent_repair_proposal(
        &mut self,
        id: &str,
    ) -> Result<Option<ApplyReceipt>, ProposalReviewError> {
        let stored = self
            .stored_proposal_for_id(id)
            .ok_or(ProposalReviewError::Invalid(
                ProposalProblem::ProposalUnknown,
            ))?;
        let proposal = stored.proposal;
        let durable_present = self.durable_proposal_record(id).is_some();
        let receipt = match self.apply_agent_repair_proposal(&proposal) {
            Ok(receipt) => receipt,
            Err(error) => {
                self.audit_agent_proposal_decision(
                    "agent-repair:apply",
                    &proposal,
                    Verdict::Denied,
                    "refused",
                );
                return Err(error);
            }
        };
        if !durable_present {
            let status = if receipt.is_some() {
                "applied"
            } else {
                "action_only_reviewed"
            };
            self.audit_agent_proposal_decision(
                "agent-repair:apply",
                &proposal,
                Verdict::Approved,
                status,
            );
        }
        Ok(receipt)
    }

    /// Owner decision: reject a pending runtime-held proposal. No configuration changes; the
    /// rejection is bound to the proposal id and an audit record names the agent and scope.
    pub fn reject_agent_repair_proposal(&mut self, id: &str) -> bool {
        let Some(stored) = self.stored_proposal_for_id(id) else {
            return false;
        };
        if self.durable_proposal_store.is_none() && self.durable_storage_failure.is_some() {
            return false;
        }
        if self.durable_proposal_store.is_some() {
            let rejected = self.reject_durable_proposal(id).unwrap_or_default();
            if rejected {
                self.audit_agent_proposal_decision(
                    "agent-repair:reject",
                    &stored.proposal,
                    Verdict::Denied,
                    "rejected",
                );
            }
            return rejected;
        }
        if !self
            .agent_proposal_registry
            .reject(id, chrono::Local::now().timestamp())
        {
            return false;
        }
        self.audit_agent_proposal_decision(
            "agent-repair:reject",
            &stored.proposal,
            Verdict::Denied,
            "rejected",
        );
        true
    }

    /// Revert an applied configuration proposal by id through the existing `ApplyReceipt`
    /// contract. Action-only proposals have nothing to revert.
    pub fn revert_agent_repair_proposal(&mut self, id: &str) -> Result<(), ProposalReviewError> {
        let stored = self
            .stored_proposal_for_id(id)
            .ok_or(ProposalReviewError::Invalid(
                ProposalProblem::ProposalUnknown,
            ))?;
        if let Some(record) = self.durable_proposal_record(id) {
            if record.state == rc_runtime::durable_proposals::DurableProposalState::Reverted {
                return Err(ProposalReviewError::Invalid(
                    ProposalProblem::ProposalNotReversible,
                ));
            }
            if let Some(result) = self.revert_durable_proposal(id)? {
                return Ok(result);
            }
        } else if self.durable_proposal_store.is_some() {
            return Err(ProposalReviewError::Invalid(
                ProposalProblem::ProposalUnknown,
            ));
        }
        let Some(mut receipt) = stored.state.receipt().cloned() else {
            return Err(ProposalReviewError::Invalid(
                ProposalProblem::ProposalNotReversible,
            ));
        };
        match rc_runtime::provider_diagnostics::revert_repair(&mut self.settings, &mut receipt) {
            Ok(()) => {
                let _ = self.reload_quota_ledger();
                self.refresh_chat_context_indicator();
                self.refresh_provider_views_after_change();
                self.mark_settings_dirty();
                self.agent_proposal_registry
                    .mark_reverted(id, chrono::Local::now().timestamp());
                self.audit_agent_proposal_decision(
                    "agent-repair:revert",
                    &stored.proposal,
                    Verdict::Approved,
                    "reverted",
                );
                Ok(())
            }
            Err(error) => Err(ProposalReviewError::Config(error)),
        }
    }

    /// Re-exported for callers that want the same typed change classification.
    pub fn repair_change_type(
        proposal: &rc_runtime::provider_diagnostics::RepairProposal,
    ) -> &'static str {
        rc_runtime::agent_provider_tools::proposal_change_type(proposal)
    }
}

fn sanitize_audit_field(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|character| {
            if character.is_control() || character == ';' || character == '=' {
                ' '
            } else {
                character
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= 80 {
        trimmed.to_string()
    } else {
        trimmed.chars().take(79).collect::<String>() + "…"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::toolchat::run_tool_loop;
    use rc_core::audit::AuditLog;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::providers::{ProviderConnection, ProviderKind};
    use rc_llm::{ChatReply, Message, Role, StreamControl, ToolCall, ToolSpec};

    struct Profile {
        _profile: tempfile::TempDir,
        _left: tempfile::TempDir,
        model: Model,
    }

    fn model_with_profile(configured: bool, audit: bool) -> Profile {
        let profile = tempfile::tempdir().unwrap();
        let left = tempfile::tempdir().unwrap();
        let mut settings = Settings::default();
        if configured {
            settings
                .agent
                .model_catalog
                .connections
                .push(ProviderConnection {
                    id: "ollama-broken".into(),
                    kind: ProviderKind::Ollama,
                    base_url: "not-a-valid-url".into(),
                    ..ProviderConnection::default()
                });
            settings
                .agent
                .model_catalog
                .connections
                .push(ProviderConnection {
                    id: "ollama-main".into(),
                    kind: ProviderKind::Ollama,
                    base_url: "http://127.0.0.1:11434".into(),
                    ..ProviderConnection::default()
                });
        }
        let mut model = Model::for_test(
            settings,
            Location::local(left.path()),
            Location::local(left.path()),
        );
        model.config_dir_override = Some(profile.path().to_path_buf());
        if audit {
            model.set_audit(AuditLog::new(profile.path().join("audit.log"), true));
        }
        Profile {
            _profile: profile,
            _left: left,
            model,
        }
    }

    fn call_reply(name: &str, arguments: serde_json::Value) -> ChatReply {
        ChatReply {
            content: String::new(),
            model: "tiny:1b".into(),
            done_reason: Some("tool_calls".into()),
            prompt_tokens: Some(10),
            answer_tokens: Some(5),
            tool_calls: vec![ToolCall::new(name, arguments)],
            reasoning: None,
        }
    }

    fn answer() -> ChatReply {
        ChatReply {
            content: "done".into(),
            model: "tiny:1b".into(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(10),
            answer_tokens: Some(5),
            tool_calls: Vec::new(),
            reasoning: None,
        }
    }

    /// Dispatch one native tool call through `run_tool_loop`, returning the parsed tool result.
    fn dispatch(model: &Model, name: &str, arguments: serde_json::Value) -> Value {
        let round = model.tool_round();
        let mut messages = vec![Message::user("check the provider")];
        let mut calls = 0;
        let result = run_tool_loop(
            &round,
            &mut messages,
            &StreamControl::default(),
            &mut |_| {},
            &mut |_: &[Message], _: &[ToolSpec]| {
                calls += 1;
                if calls == 1 {
                    Ok(call_reply(name, arguments.clone()))
                } else {
                    Ok(answer())
                }
            },
        );
        assert!(result.is_ok(), "tool round failed: {result:?}");
        let content = messages
            .iter()
            .rev()
            .find(|message| message.role == Role::Tool)
            .map(|message| message.content.clone())
            .expect("a tool result message");
        match content.find('{') {
            Some(start) => serde_json::from_str(&content[start..])
                .unwrap_or_else(|_| Value::String(content.clone())),
            None => Value::String(content),
        }
    }

    #[test]
    fn provider_tools_are_offered_read_only_only_when_their_permission_is_granted() {
        let mut profile = model_with_profile(true, false);
        let ungranted = profile.model.chat_tools();
        let ungranted_names: Vec<String> = ungranted.iter().map(|tool| tool.tool.clone()).collect();
        for unoffered in [
            "list_providers",
            "inspect_provider",
            "diagnose_provider",
            "inspect_setup_guide",
            "inspect_resources",
            "propose_provider_repair",
        ] {
            assert!(
                !ungranted.iter().any(|tool| tool.tool == unoffered),
                "an ungranted tool must not spend context: {unoffered} in {ungranted_names:?}"
            );
        }
        // The catalogue still lists them for discoverability with their permission hint.
        let records = profile.model.catalogue_records();
        for discoverable in [
            "list_providers",
            "inspect_provider",
            "diagnose_provider",
            "inspect_setup_guide",
            "inspect_resources",
            "propose_provider_repair",
        ] {
            let record = records
                .iter()
                .find(|record| record.tool == discoverable)
                .unwrap_or_else(|| panic!("missing capability record {discoverable}"));
            assert!(record.summary.contains("Requires the owner's permission"));
            assert_eq!(record.danger, rc_core::mcptools::Danger::ReadOnly);
            assert_eq!(record.trust, rc_core::mcptools::ToolTrust::Allow);
        }
        profile
            .model
            .grant_agent_tool_permission(AgentToolPermission::ProviderDiagnostics);
        let tools = profile.model.chat_tools();
        let names: Vec<&str> = tools
            .iter()
            .filter(|tool| tool.server == rc_runtime::native::BUILTIN_SERVER)
            .map(|tool| tool.tool.as_str())
            .collect();
        assert!(names.contains(&"diagnose_provider"), "{names:?}");
        assert!(!names.contains(&"list_providers"), "{names:?}");
        for tool in &tools {
            if names.contains(&tool.tool.as_str()) {
                assert_eq!(tool.danger, Some(rc_core::mcptools::Danger::ReadOnly));
                assert_eq!(tool.trust, rc_core::mcptools::ToolTrust::Allow);
                assert!(!tool.reaches_network);
            }
        }
        // Granting a second permission adds exactly its tool.
        profile
            .model
            .grant_agent_tool_permission(AgentToolPermission::ProviderInventory);
        let names: Vec<String> = profile
            .model
            .chat_tools()
            .into_iter()
            .filter(|tool| tool.server == rc_runtime::native::BUILTIN_SERVER)
            .map(|tool| tool.tool.clone())
            .collect();
        assert!(
            names.iter().any(|name| name == "list_providers"),
            "{names:?}"
        );
        assert!(
            names.iter().any(|name| name == "diagnose_provider"),
            "{names:?}"
        );
        assert!(
            !names.iter().any(|name| name == "inspect_provider"),
            "{names:?}"
        );
        // The owner-facing grant is stored in settings and mirrored in the live store.
        assert!(
            profile
                .model
                .settings
                .agent
                .agent_tool_grants
                .iter()
                .any(|grant| grant
                    .permissions
                    .contains(&AgentToolPermission::ProviderDiagnostics))
        );
        assert!(
            profile
                .model
                .agent_tool_permission_active(AgentToolPermission::ProviderDiagnostics)
        );
        assert!(
            !profile
                .model
                .agent_tool_permission_active(AgentToolPermission::ProviderInspect)
        );
    }

    #[test]
    fn an_agent_round_dispatches_the_real_tool_path_with_authorization_results_and_audit() {
        let mut profile = model_with_profile(true, true);
        // 1. Without a grant the tool is not even offered; a call attempt yields no data.
        let unoffered = dispatch(
            &profile.model,
            "diagnose_provider",
            serde_json::json!({ "connection": "ollama-broken" }),
        );
        assert_ne!(unoffered["status"], "ok", "{unoffered}");
        let unoffered_text = unoffered.to_string();
        assert!(
            !unoffered_text.contains("not-a-valid-url"),
            "no provider detail leaked: {unoffered_text}"
        );
        assert!(
            !unoffered_text.contains("first_blocker"),
            "{unoffered_text}"
        );
        profile.model.drain_chat_audit();

        // 2. Grant diagnostics scoped to one connection: the tool is offered and succeeds for
        // its connection, while another connection is refused with a structured denial.
        profile.model.agent_tool_permissions().grant(
            rc_core::agent_tools::AgentToolGrant::new(
                "g-diag-broken",
                "diagnostics for one connection",
                &[AgentToolPermission::ProviderDiagnostics],
            )
            .connection("ollama-broken"),
        );
        let ok = dispatch(
            &profile.model,
            "diagnose_provider",
            serde_json::json!({ "connection": "ollama-broken" }),
        );
        assert_eq!(ok["status"], "ok", "{ok}");
        assert_eq!(ok["tool"], "diagnose_provider");
        assert_eq!(ok["passive"], true);
        assert_eq!(ok["data"]["first_blocker"], "configuration", "{ok}");
        assert!(
            ok["data"]["stages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|stage| stage["category"] == "configuration")
        );
        let outside = dispatch(
            &profile.model,
            "diagnose_provider",
            serde_json::json!({ "connection": "ollama-main" }),
        );
        assert_eq!(outside["status"], "denied", "{outside}");
        assert_eq!(outside["reason_code"], "target_out_of_scope", "{outside}");
        assert!(outside["data"].is_null(), "{outside}");
        profile.model.drain_chat_audit();

        // 3. Revocation is immediate: the tool is no longer offered and a call leaks nothing.
        assert!(profile.model.revoke_agent_tool_grant("g-diag-broken"));
        let refused = dispatch(
            &profile.model,
            "diagnose_provider",
            serde_json::json!({ "connection": "ollama-broken" }),
        );
        assert_ne!(refused["status"], "ok", "{refused}");
        let refused_text = refused.to_string();
        assert!(!refused_text.contains("first_blocker"), "{refused_text}");
        assert!(!refused_text.contains("not-a-valid-url"), "{refused_text}");
        profile.model.drain_chat_audit();

        // 4. Audit: denied and allowed events exist in the hash-chained log, with the agent
        // identity and grant id, and without endpoints or diagnostic content.
        let events = profile.model.audit().read();
        let diagnostic_events: Vec<_> = events
            .iter()
            .filter(|event| event.operation == "provider-tool:provider.diagnostics")
            .collect();
        assert!(diagnostic_events.len() >= 2, "{diagnostic_events:?}");
        assert!(diagnostic_events.iter().any(|event| {
            event.verdict == rc_core::audit::Verdict::Denied
                && event.note.contains("grant=-")
                && event.note.contains("reason=target_out_of_scope")
        }));
        assert!(diagnostic_events.iter().any(|event| {
            event.verdict == rc_core::audit::Verdict::Approved
                && event.note.contains("grant=g-diag-broken")
                && event.note.contains("status=ok")
                && event.note.contains("passive=true")
        }));
        let notes = diagnostic_events
            .iter()
            .map(|event| event.note.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!notes.contains("not-a-valid-url"));
        assert!(!notes.contains("first_blocker"));
        assert!(rc_core::audit::verify(&profile._profile.path().join("audit.log")).is_intact());
    }

    #[test]
    fn direct_tool_calls_use_the_same_contract_and_keep_unknown_scope_refusals() {
        let mut profile = model_with_profile(true, true);
        profile
            .model
            .grant_agent_tool_permission(AgentToolPermission::ProviderInventory);
        let response = profile.model.call_provider_agent_tool(
            rc_runtime::agent_provider_tools::ProviderAgentTool::Inventory,
            &serde_json::json!({}),
        );
        assert_eq!(response["status"], "ok", "{response}");
        assert_eq!(response["data"]["connections"].as_array().unwrap().len(), 2);
        let denied = profile.model.call_provider_agent_tool(
            rc_runtime::agent_provider_tools::ProviderAgentTool::ProposeRepair,
            &serde_json::json!({ "connection": "ollama-broken" }),
        );
        assert_eq!(denied["status"], "denied");
        assert_eq!(denied["reason_code"], "permission_required");
        // Revoking everything takes effect for the next call.
        let count = profile.model.revoke_all_agent_tool_grants();
        assert_eq!(count, 1);
        assert!(
            profile
                .model
                .agent_tool_grants()
                .iter()
                .all(|grant| grant.revoked)
        );
        let after = profile.model.call_provider_agent_tool(
            rc_runtime::agent_provider_tools::ProviderAgentTool::Inventory,
            &serde_json::json!({}),
        );
        assert_eq!(after["status"], "denied");
        assert_eq!(after["reason_code"], "grant_revoked");
        assert!(after["data"].is_null());
    }

    #[test]
    fn a_proposal_round_trip_reviews_and_applies_only_when_still_current() {
        let mut profile = model_with_profile(true, false);
        profile
            .model
            .grant_agent_tool_permission(AgentToolPermission::ProviderRepairPropose);
        let response = profile.model.call_provider_agent_tool(
            rc_runtime::agent_provider_tools::ProviderAgentTool::ProposeRepair,
            &serde_json::json!({ "connection": "ollama-broken" }),
        );
        assert_eq!(response["status"], "ok", "{response}");
        let entry = response["data"]["proposals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == "fix_endpoint")
            .unwrap();
        let proposal: AgentRepairProposal = serde_json::from_value(serde_json::json!({
            "proposal": entry["proposal"],
            "binding": entry["binding"],
        }))
        .unwrap();
        assert!(
            profile
                .model
                .review_agent_repair_proposal(&proposal)
                .is_ok()
        );
        let before = crate::model::agent_provider_tools::tests::revision(&profile.model);
        let receipt = profile
            .model
            .apply_agent_repair_proposal(&proposal)
            .expect("current proposal applies")
            .expect("configuration patch receipt");
        assert_eq!(receipt.step_id, "ai.connection.url");
        assert_ne!(
            crate::model::agent_provider_tools::tests::revision(&profile.model),
            before
        );
        let connection = profile
            .model
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == "ollama-broken")
            .unwrap();
        assert_eq!(connection.base_url, "http://127.0.0.1:11434");
        // The same proposal cannot be used a second time.
        let repeated = profile.model.apply_agent_repair_proposal(&proposal);
        assert!(
            matches!(
                repeated,
                Err(ProposalReviewError::Invalid(
                    ProposalProblem::ProposalAlreadyApplied
                ))
            ),
            "a second approval of the stored proposal is refused: {repeated:?}"
        );
    }

    fn revision(model: &Model) -> u64 {
        rc_runtime::configuration::revision(&model.settings)
    }

    fn scoped_request(
        permission: AgentToolPermission,
        connection: &str,
        agent: &str,
    ) -> AgentToolGrantRequest {
        AgentToolGrantRequest {
            permissions: vec![permission],
            any_connection: false,
            connections: vec![connection.into()],
            any_agent: false,
            agents: vec![agent.into()],
            expires: None,
            label: String::new(),
        }
    }

    #[test]
    fn owner_scoped_grants_are_explicit_agent_scoped_and_never_widen_existing_grants() {
        let mut profile = model_with_profile(true, false);
        assert_eq!(profile.model.current_agent_id(), "chat");
        let initial = AgentToolGrantRequest {
            permissions: vec![
                AgentToolPermission::ProviderInventory,
                AgentToolPermission::ProviderInspect,
            ],
            any_connection: false,
            connections: vec!["ollama-main".into()],
            any_agent: false,
            agents: vec!["chat".into()],
            expires: Some(chrono::Local::now().timestamp() + 3600),
            label: "my grant".into(),
        };
        let grant_id = profile.model.grant_agent_tool_scope(&initial).unwrap();
        let grant = profile
            .model
            .agent_tool_grants()
            .into_iter()
            .find(|grant| grant.id == grant_id)
            .unwrap();
        assert_eq!(grant.connections, vec!["ollama-main".to_string()]);
        assert!(!grant.allow_any_connection);
        assert_eq!(grant.agents, vec!["chat".to_string()]);
        assert!(!grant.allow_any_agent);
        assert!(grant.expires.is_some());
        assert_eq!(grant.label, "my grant");
        let offered: Vec<String> = profile
            .model
            .offered_provider_agent_tools()
            .into_iter()
            .map(|tool| tool.name().to_string())
            .collect();
        assert!(offered.contains(&"list_providers".into()), "{offered:?}");
        assert!(offered.contains(&"inspect_provider".into()), "{offered:?}");
        assert!(
            !offered.contains(&"diagnose_provider".into()),
            "{offered:?}"
        );

        // Same agent, different serving model: the grant still follows the agent identity.
        profile.model.chat_session.model = "another:catalogue-model".into();
        assert_eq!(profile.model.current_agent_id(), "chat");
        let offered_other_model: Vec<String> = profile
            .model
            .offered_provider_agent_tools()
            .into_iter()
            .map(|tool| tool.name().to_string())
            .collect();
        assert_eq!(offered_other_model, offered);

        // Invalid input never grants anything.
        let before_grants = profile.model.agent_tool_grants().len();
        let empty_permissions = AgentToolGrantRequest {
            permissions: Vec::new(),
            ..scoped_request(AgentToolPermission::ResourceInspect, "ollama-main", "chat")
        };
        assert_eq!(
            profile.model.grant_agent_tool_scope(&empty_permissions),
            Err("agent.tools.grant.error.permission")
        );
        let unknown_connection =
            scoped_request(AgentToolPermission::ResourceInspect, "missing", "chat");
        assert_eq!(
            profile.model.grant_agent_tool_scope(&unknown_connection),
            Err("agent.tools.grant.error.connection")
        );
        let empty_agents = AgentToolGrantRequest {
            any_agent: false,
            agents: Vec::new(),
            ..scoped_request(AgentToolPermission::ResourceInspect, "ollama-main", "chat")
        };
        assert_eq!(
            profile.model.grant_agent_tool_scope(&empty_agents),
            Err("agent.tools.grant.error.agent")
        );
        let past_expiry = AgentToolGrantRequest {
            expires: Some(chrono::Local::now().timestamp() - 1),
            ..scoped_request(AgentToolPermission::ResourceInspect, "ollama-main", "chat")
        };
        assert_eq!(
            profile.model.grant_agent_tool_scope(&past_expiry),
            Err("agent.tools.grant.error.expiry")
        );
        assert_eq!(profile.model.agent_tool_grants().len(), before_grants);

        // A grant for another agent is stored but not offered to or usable by chat.
        let other_agent = scoped_request(
            AgentToolPermission::ProviderDiagnostics,
            "ollama-main",
            "agent-b",
        );
        let other_id = profile.model.grant_agent_tool_scope(&other_agent).unwrap();
        let offered_chat: Vec<String> = profile
            .model
            .offered_provider_agent_tools()
            .into_iter()
            .map(|tool| tool.name().to_string())
            .collect();
        assert!(!offered_chat.contains(&"diagnose_provider".into()));
        let denied = profile.model.call_provider_agent_tool(
            ProviderAgentTool::Diagnose,
            &serde_json::json!({ "connection": "ollama-main" }),
        );
        assert_eq!(denied["status"], "denied", "{denied}");
        assert_eq!(denied["reason_code"], "agent_out_of_scope");
        assert!(denied["data"].is_null());

        // A narrow connection grant does not cover another connection for the same agent.
        let diagnostics_chat = scoped_request(
            AgentToolPermission::ProviderDiagnostics,
            "ollama-main",
            "chat",
        );
        let diagnostics_id = profile
            .model
            .grant_agent_tool_scope(&diagnostics_chat)
            .unwrap();
        let outside = profile.model.call_provider_agent_tool(
            ProviderAgentTool::Diagnose,
            &serde_json::json!({ "connection": "ollama-broken" }),
        );
        assert_eq!(outside["reason_code"], "target_out_of_scope");

        // Independent revocation: revoking the other agent's grant keeps chat's diagnostics.
        assert!(profile.model.revoke_agent_tool_grant(&other_id));
        assert!(
            profile
                .model
                .offered_provider_agent_tools()
                .iter()
                .any(|tool| tool.name() == "diagnose_provider")
        );
        assert!(profile.model.revoke_agent_tool_grant(&diagnostics_id));
        assert!(profile.model.revoke_agent_tool_grant(&grant_id));
        let denied_again = profile.model.call_provider_agent_tool(
            ProviderAgentTool::Inspect,
            &serde_json::json!({ "connection": "ollama-main" }),
        );
        assert_eq!(denied_again["reason_code"], "grant_revoked");
        // Creating a scoped grant never changed the earlier grant's scope.
        let original = profile
            .model
            .agent_tool_grants()
            .into_iter()
            .find(|grant| grant.id == grant_id)
            .unwrap();
        assert_eq!(original.connections, vec!["ollama-main".to_string()]);
        assert_eq!(original.agents, vec!["chat".to_string()]);
        assert!(!original.allow_any_connection);
        assert!(!original.allow_any_agent);
    }

    #[test]
    fn owner_review_reject_stale_revoked_approve_and_revert_follow_the_original_typed_proposal() {
        // Reject: no configuration change, no later approval of the same proposal.
        let mut rejected = model_with_profile(true, true);
        rejected
            .model
            .grant_agent_tool_scope(&scoped_request(
                AgentToolPermission::ProviderRepairPropose,
                "ollama-broken",
                "chat",
            ))
            .unwrap();
        let response = rejected.model.call_provider_agent_tool(
            ProviderAgentTool::ProposeRepair,
            &serde_json::json!({ "connection": "ollama-broken", "kind": "fix_endpoint" }),
        );
        assert_eq!(response["status"], "ok", "{response}");
        let stored = rejected.model.agent_repair_proposals();
        assert_eq!(stored.len(), 1);
        let proposal_id = stored[0].proposal.proposal.id.clone();
        assert_eq!(stored[0].proposal.binding.agent_id, "chat");
        let before = revision(&rejected.model);
        assert!(rejected.model.reject_agent_repair_proposal(&proposal_id));
        assert_eq!(revision(&rejected.model), before);
        assert!(matches!(
            rejected.model.approve_agent_repair_proposal(&proposal_id),
            Err(ProposalReviewError::Invalid(
                ProposalProblem::ProposalRejected
            ))
        ));
        assert_eq!(revision(&rejected.model), before);
        assert!(!rejected.model.reject_agent_repair_proposal(&proposal_id));

        // Approve by id applies the stored original, never a tampered copy; revert restores.
        let mut approved = model_with_profile(true, true);
        approved
            .model
            .grant_agent_tool_scope(&scoped_request(
                AgentToolPermission::ProviderRepairPropose,
                "ollama-broken",
                "chat",
            ))
            .unwrap();
        let response = approved.model.call_provider_agent_tool(
            ProviderAgentTool::ProposeRepair,
            &serde_json::json!({ "connection": "ollama-broken", "kind": "fix_endpoint" }),
        );
        assert_eq!(response["status"], "ok", "{response}");
        let stored = approved.model.agent_repair_proposals();
        let id = stored[0].proposal.proposal.id.clone();
        let original = stored[0].proposal.clone();
        let mut tampered = original.clone();
        tampered.proposal.expected_outcome_key = "tampered".into();
        let before = revision(&approved.model);
        assert!(matches!(
            approved.model.apply_agent_repair_proposal(&tampered),
            Err(ProposalReviewError::Invalid(
                ProposalProblem::ProposalChanged
            ))
        ));
        assert_eq!(revision(&approved.model), before);
        let receipt = approved
            .model
            .approve_agent_repair_proposal(&id)
            .expect("owner approval applies the stored original")
            .expect("configuration patch receipt");
        assert_eq!(receipt.step_id, "ai.connection.url");
        let after_apply = revision(&approved.model);
        assert_ne!(after_apply, before);
        let connection = approved
            .model
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == "ollama-broken")
            .unwrap();
        assert_eq!(connection.base_url, "http://127.0.0.1:11434");
        assert!(matches!(
            approved.model.approve_agent_repair_proposal(&id),
            Err(ProposalReviewError::Invalid(
                ProposalProblem::ProposalAlreadyApplied
            ))
        ));
        // The owner's revert restores the exact earlier configuration through the existing
        // ApplyReceipt contract.
        approved.model.revert_agent_repair_proposal(&id).unwrap();
        assert_eq!(revision(&approved.model), before);
        assert_eq!(
            approved.model.agent_repair_proposal(&id).unwrap().state,
            rc_runtime::agent_provider_tools::AgentProposalState::Reverted
        );
        assert!(matches!(
            approved.model.revert_agent_repair_proposal(&id),
            Err(ProposalReviewError::Invalid(
                ProposalProblem::ProposalNotReversible
            ))
        ));
        for grant in approved.model.agent_tool_grants() {
            approved.model.revoke_agent_tool_grant(&grant.id);
        }
        let events = approved.model.audit().read();
        assert!(events.iter().any(|event| {
            event.operation == "agent-repair:apply"
                && event.origin == "agent:chat"
                && event.note.contains("model=")
                && event.note.contains("status=applied")
                && event.note.contains("decision=owner")
        }));
        assert!(events.iter().any(|event| {
            event.operation == "agent-repair:revert"
                && event.note.contains("status=reverted")
                && event.note.contains("decision=owner")
        }));
        assert!(rc_core::audit::verify(&approved._profile.path().join("audit.log")).is_intact());

        // Stale proposal (configuration changed after preparation) and revoked permission are
        // both refused before any configuration write and are audited as refused.
        let mut stale = model_with_profile(true, true);
        stale
            .model
            .grant_agent_tool_scope(&scoped_request(
                AgentToolPermission::ProviderRepairPropose,
                "ollama-broken",
                "chat",
            ))
            .unwrap();
        let response = stale.model.call_provider_agent_tool(
            ProviderAgentTool::ProposeRepair,
            &serde_json::json!({ "connection": "ollama-broken", "kind": "fix_endpoint" }),
        );
        assert_eq!(response["status"], "ok");
        let stale_id = stale.model.agent_repair_proposals()[0]
            .proposal
            .proposal
            .id
            .clone();
        // An unrelated settings edit changes the revision while connection fingerprints stay
        // valid, so the proposal is stale for its baseline rather than for its target.
        stale.model.settings.language = "cs".into();
        let before_stale = revision(&stale.model);
        assert!(matches!(
            stale.model.approve_agent_repair_proposal(&stale_id),
            Err(ProposalReviewError::Invalid(
                ProposalProblem::ConfigurationChanged
            ))
        ));
        assert_eq!(revision(&stale.model), before_stale);
        assert_eq!(
            stale.model.agent_repair_proposals()[0].state,
            rc_runtime::agent_provider_tools::AgentProposalState::Pending
        );

        let mut revoked = model_with_profile(true, true);
        let grant_id = revoked
            .model
            .grant_agent_tool_scope(&scoped_request(
                AgentToolPermission::ProviderRepairPropose,
                "ollama-broken",
                "chat",
            ))
            .unwrap();
        let response = revoked.model.call_provider_agent_tool(
            ProviderAgentTool::ProposeRepair,
            &serde_json::json!({ "connection": "ollama-broken", "kind": "fix_endpoint" }),
        );
        assert_eq!(response["status"], "ok");
        let revoked_id = revoked.model.agent_repair_proposals()[0]
            .proposal
            .proposal
            .id
            .clone();
        revoked.model.revoke_agent_tool_grant(&grant_id);
        let before_revoked = revision(&revoked.model);
        let refused = revoked.model.approve_agent_repair_proposal(&revoked_id);
        assert!(matches!(
            refused,
            Err(ProposalReviewError::Invalid(
                ProposalProblem::PermissionRevoked
            ))
        ));
        assert_eq!(revision(&revoked.model), before_revoked);
    }
}
