//! Model bridge to the 2C agent-facing provider tools (inventory, inspection, diagnosis, Setup
//! Guide, resources and typed repair proposals).
//!
//! It builds the one passive `ProviderToolContext` from the same profile paths, credential
//! presence, observed surfaces, shared resource coordinator and live scoped permission store the
//! GUI/CLI use, and adds the six native tools to the ordinary chat registry. Nothing here
//! contacts a provider, downloads a model, starts an engine, runs inference or changes
//! configuration.

use super::Model;
use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission};
use rc_runtime::agent_provider_tools::{
    AgentRepairProposal, ProposalProblem, ProposalReviewEnvironment, ProposalReviewError,
    ProviderAgentTool, ProviderToolContext, SharedAuditSink,
};
use rc_runtime::configuration::ApplyReceipt;
use serde_json::Value;
use std::collections::BTreeMap;

impl Model {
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
        ProviderToolContext {
            settings: self.settings.clone(),
            plugin_root: self.plugin_dir(),
            definition_dirs: self.provider_definition_dirs(),
            host_version: crate::VERSION.to_string(),
            evidence_path: Some(self.provider_evidence_path()),
            credentials: self.guide_credentials(),
            credential_generations,
            strata_surfaces,
            resource_snapshot: self.resource_snapshot(),
            resource_coordinator: Some(self.resource_coordinator.clone()),
            permissions: self.agent_tool_permissions.clone(),
            audit: Some(SharedAuditSink::new(super::toolchat::AuditForward::new(
                self.chat_audit.0.clone(),
            ))),
            agent_identity: rc_runtime::broker::agent_origin(&self.chat_session.model, None),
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

    /// True when an active grant currently covers `permission` for any connection.
    pub fn agent_tool_permission_active(&self, permission: AgentToolPermission) -> bool {
        let now = chrono::Local::now().timestamp();
        self.agent_tool_permissions
            .snapshot()
            .iter()
            .any(|grant| grant.covers(permission, None, now))
    }

    /// Owner action: grant one read-only permission for every configured connection. The grant
    /// is stored in settings and published to the shared live store immediately. An active
    /// operation permission cannot be granted through this read-tool entry point.
    pub fn grant_agent_tool_permission(
        &mut self,
        permission: AgentToolPermission,
    ) -> Option<String> {
        if !permission.is_read_only() {
            return None;
        }
        let id = format!("agent-tool-{}", permission.code());
        let grant =
            AgentToolGrant::new(id.clone(), permission.code(), &[permission]).any_connection();
        self.agent_tool_permissions.grant(grant.clone());
        self.settings
            .agent
            .agent_tool_grants
            .retain(|existing| existing.id != id);
        self.settings.agent.agent_tool_grants.push(grant);
        self.mark_settings_dirty();
        Some(id)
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

    /// The provider tools currently offered to chat: only those whose scoped permission the
    /// owner granted. A tool the agent cannot use costs no context window; the capability index
    /// still lists all six for discovery, and the service re-authorizes every call.
    pub fn offered_provider_agent_tools(
        &self,
    ) -> Vec<std::sync::Arc<dyn rc_runtime::native::NativeTool>> {
        let context = self.provider_tool_context();
        let allowed: Vec<ProviderAgentTool> = ProviderAgentTool::ALL
            .into_iter()
            .filter(|tool| {
                context
                    .permissions
                    .is_granted(tool.permission(), None, context.now)
            })
            .collect();
        rc_runtime::native::ProviderAgentTools::new(context).tools_for(&allowed)
    }

    /// Call one agent tool directly on the owner thread (CLI-like or test use). It follows the
    /// same typed contract, permission check, audit and passive guarantees as the chat tool path.
    pub fn call_provider_agent_tool(&self, tool: ProviderAgentTool, arguments: &Value) -> Value {
        let context = self.provider_tool_context();
        rc_runtime::agent_provider_tools::call_tool(&context, tool, arguments)
    }

    fn proposal_review_generation(&self, connection_id: &str) -> u64 {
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
        let definition_dirs = self.provider_definition_dirs();
        let plugin_root = self.plugin_dir();
        let environment = ProposalReviewEnvironment {
            definition_dirs: &definition_dirs,
            plugin_root: &plugin_root,
            credential_generation: self.proposal_review_generation(&proposal.binding.connection_id),
            permissions: &self.agent_tool_permissions,
            now: chrono::Local::now().timestamp(),
        };
        rc_runtime::agent_provider_tools::review_proposal(&self.settings, proposal, &environment)
    }

    /// Apply a reviewed agent proposal through the existing configuration contract. This is a
    /// human-review path: no agent tool calls it. Stale, changed, expired or revoked proposals
    /// are refused before any effect, and the existing `ApplyReceipt` / revert behavior is kept.
    pub fn apply_agent_repair_proposal(
        &mut self,
        proposal: &AgentRepairProposal,
    ) -> Result<Option<ApplyReceipt>, ProposalReviewError> {
        let definition_dirs = self.provider_definition_dirs();
        let plugin_root = self.plugin_dir();
        let environment = ProposalReviewEnvironment {
            definition_dirs: &definition_dirs,
            plugin_root: &plugin_root,
            credential_generation: self.proposal_review_generation(&proposal.binding.connection_id),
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
        Ok(receipt)
    }

    /// Re-exported for callers that want the same typed change classification.
    pub fn repair_change_type(
        proposal: &rc_runtime::provider_diagnostics::RepairProposal,
    ) -> &'static str {
        rc_runtime::agent_provider_tools::proposal_change_type(proposal)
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
        assert!(matches!(
            repeated,
            Err(ProposalReviewError::Invalid(
                ProposalProblem::ConnectionChanged
            ))
        ));
    }

    fn revision(model: &Model) -> u64 {
        rc_runtime::configuration::revision(&model.settings)
    }
}
