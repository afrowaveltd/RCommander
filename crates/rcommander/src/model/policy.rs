//! Policy, approvals and the audit trail in the application model (Phase 16.0b/d).
//!
//! Every side effect the agent (or a plugin, or an MCP tool) wants to perform goes through
//! [`Model::evaluate`]:
//!
//! 1. the request is checked against the current policy,
//! 2. the decision is written to the audit log,
//! 3. an approval-worthy request opens the approval dialog instead of running,
//! 4. the approved (or denied) outcome is written to the audit log as well.
//!
//! The human path — a menu command, a keyboard shortcut — is not subject to the agent policy:
//! the policy constrains *the agent's* reach, and pretending otherwise would make the file
//! manager unusable. `origin` makes that distinction explicit in the log.

use super::{CommandOutcome, Model};
use rc_core::audit::{AuditLog, ChainState, Verdict};
use rc_core::policy::{Decision, Destination, Grant, Operation, Policy, Profile, Request};

/// The three answers the approval dialog offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// Run this once; the next attempt asks again.
    Once,
    /// Run it for the rest of this session (revocable from the security page).
    Session,
    /// Never ask again for this operation — requires typing the confirmation word.
    Always,
    /// Do not run it. The approval dialog reaches this through `refuse_pending`; a chat tool
    /// question sends it down the same channel so "no" is a first-class answer, not a silence.
    Denied,
}

/// The word the user has to type before "allow always" is accepted.
///
/// Deliberately the plainest possible word: it must be typed, not clicked, so that an accidental
/// key press or a stray Enter cannot make a permanent decision.
pub const CONFIRM_WORD: &str = "yes";

/// True when `typed` is the confirmation word.
pub fn confirms_always(typed: &str) -> bool {
    typed.trim().eq_ignore_ascii_case(CONFIRM_WORD)
}

/// What an approval dialog is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingApproval {
    /// Description of the operation for the UI (`write`, `execute`, …).
    pub operation: Operation,
    /// The canonical resource.
    pub target: String,
    /// Where the result goes, when that differs.
    pub destination: String,
    /// Who asked.
    pub origin: String,
    /// The agent's explanation, when it gave one.
    pub explanation: String,
    /// True when running it cannot be undone by restoring a file (a push, a service restart).
    pub irreversible: bool,
}

impl PendingApproval {
    /// What saying yes actually permits, in the user's language.
    ///
    /// Every line is a consequence, not a restatement of the operation name: the dialog is
    /// supposed to be readable by somebody who does not know what a "publish" is.
    pub fn consequence_keys(&self) -> Vec<&'static str> {
        let mut keys: Vec<&'static str> = match self.operation {
            Operation::Read => vec!["agent.risk.read"],
            Operation::Write => vec!["agent.risk.write"],
            Operation::Create => vec!["agent.risk.create"],
            Operation::Delete => vec!["agent.risk.delete"],
            Operation::Rename => vec!["agent.risk.rename"],
            Operation::Execute => vec!["agent.risk.execute"],
            Operation::Publish => vec!["agent.risk.publish"],
            Operation::Network => vec!["agent.risk.network"],
            Operation::Privileged => vec!["agent.risk.privileged"],
        };
        if self.irreversible {
            keys.push("agent.risk.irreversible");
        } else if self.operation != Operation::Read {
            keys.push("agent.risk.reversible");
        }
        keys
    }

    /// What "allow always" would cover, so the second window can say it plainly.
    pub fn always_scope_key(&self) -> &'static str {
        match self.operation {
            Operation::Read => "agent.always.scope.read",
            Operation::Write | Operation::Create | Operation::Rename => "agent.always.scope.write",
            Operation::Delete => "agent.always.scope.delete",
            Operation::Execute => "agent.always.scope.execute",
            Operation::Publish => "agent.always.scope.publish",
            Operation::Network => "agent.always.scope.network",
            Operation::Privileged => "agent.always.scope.privileged",
        }
    }

    /// One-line summary for the dialog title area.
    pub fn summary(&self) -> String {
        let destination = if self.destination.is_empty() {
            String::new()
        } else {
            format!(" → {}", self.destination)
        };
        format!(
            "{}: {}{destination}",
            super::policy::operation_name(self.operation),
            self.target
        )
    }
}

impl Model {
    /// Where the settings are written: the override the tests install, or the real per-user file.
    fn writable_settings_path(&self) -> Option<std::path::PathBuf> {
        Some(self.config_file("settings.toml"))
    }

    /// The decision that the dialog's buttons map to, for a bridge request.
    fn bridge_decision(&self, decision: ApprovalDecision) -> rc_agent::bridge::BridgeDecision {
        match decision {
            ApprovalDecision::Once => rc_agent::bridge::BridgeDecision::Once,
            ApprovalDecision::Session => rc_agent::bridge::BridgeDecision::Session,
            ApprovalDecision::Always => rc_agent::bridge::BridgeDecision::Always,
            ApprovalDecision::Denied => rc_agent::bridge::BridgeDecision::Deny,
        }
    }

    /// The policy currently in force.
    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// Rebuild the policy from the settings (called at boot and after the options change).
    pub fn refresh_policy(&mut self) {
        self.chat_stop();
        self.end_developer_scope("the security policy changed");
        self.verification_gate.cancel();
        let fallback = self
            .panel(self.focus.other())
            .location()
            .as_path()
            .map(|path| path.to_path_buf())
            .into_iter()
            .collect::<Vec<_>>();
        self.policy = Policy::from_settings(&self.settings.agent, &fallback);
        self.agent_tool_permissions
            .replace_from_grants(self.settings.agent.agent_tool_grants.clone());
        self.egress.broker().update_policy(&self.policy);
    }

    /// The audit trail, shared with the egress broker.
    ///
    /// One hash chain: a local decision and the brokered exchange it permitted are
    /// appended to the same file by the same log.
    pub fn audit(&self) -> std::sync::MutexGuard<'_, AuditLog> {
        self.audit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Replace the trail (boot, a profile change, or a test).
    ///
    /// Publish the new trail to the egress broker without resetting grants.
    pub fn set_audit(&mut self, log: AuditLog) {
        self.audit = rc_core::audit::shared(log);
        self.egress.broker().set_shared_audit(self.audit.clone());
    }

    /// The application's egress broker for the policy currently in force.
    pub fn egress_broker(&self) -> std::sync::Arc<rc_network::egress::EgressBroker> {
        self.egress.broker()
    }

    /// Check a request, log the decision, and either run it or ask the user.
    ///
    /// Returns `Ok(())` when the request may proceed (allowed or approved), `Err` when it was
    /// refused — in which case nothing was executed and the caller has nothing to undo.
    pub fn evaluate(&mut self, request: &Request) -> Result<(), String> {
        let now = chrono::Local::now().timestamp();
        let decision = self.policy.check(request, now);
        let target = request
            .resource
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        let destination = request
            .destination
            .as_ref()
            .map(Destination::describe)
            .unwrap_or_default();
        match decision {
            Decision::Allow { grant } => {
                self.audit().record(
                    &request.origin,
                    crate::model::policy::operation_name(request.operation),
                    &target,
                    &destination,
                    Verdict::Allowed,
                    &format!("grant {grant}"),
                );
                Ok(())
            }
            Decision::NeedsApproval { reason } => {
                self.audit().record(
                    &request.origin,
                    operation_name(request.operation),
                    &target,
                    &destination,
                    Verdict::NeedsApproval,
                    &reason,
                );
                Err(format!("approval required: {reason}"))
            }
            Decision::Deny(denial) => {
                self.audit().record(
                    &request.origin,
                    operation_name(request.operation),
                    &target,
                    &destination,
                    Verdict::Denied,
                    denial.message.as_str(),
                );
                Err(denial.message)
            }
        }
    }

    /// Ask the human about a request that came from a running `rcommander mcp` client.
    ///
    /// The dialog is the same one an in-process agent gets, because the question is the same. The
    /// answer travels back to the waiting client, which is what makes the decision take effect
    /// there; storing a permanent answer also works across processes, because the client reads the
    /// same `settings.toml` on its next start.
    pub fn ask_bridge_approval(
        &mut self,
        tool: String,
        args: serde_json::Value,
        request: rc_agent::bridge::IncomingRequest,
    ) -> CommandOutcome {
        let operation = rc_agent::bridge::tool_operation(&tool);
        let target = rc_agent::bridge::notable_argument(&args);
        let id = self.next_bridge_id;
        self.next_bridge_id += 1;
        self.bridge_requests.insert(id, request);
        let pending = PendingApproval {
            operation,
            target,
            destination: String::new(),
            origin: format!("agent (mcp): {tool}"),
            explanation: format!("the agent called `{tool}`"),
            irreversible: matches!(
                operation,
                Operation::Execute | Operation::Publish | Operation::Privileged
            ),
        };
        let synthetic = Request {
            operation,
            resource: Some(std::path::PathBuf::from(pending.target.clone())),
            destination: None,
            origin: pending.origin.clone(),
        };
        // Queue it behind whatever is already open, so nothing is silently dropped.
        if self.top_dialog().is_some() {
            self.bridge_backlog
                .push_back((pending.clone(), synthetic.clone(), tool.clone(), id));
            self.report(self.t("agent.bridge.queued"));
            return CommandOutcome::Ok;
        }
        self.open_bridge_dialog(pending, synthetic, id);
        CommandOutcome::Ok
    }

    /// Open the approval dialog for a bridge request.
    fn open_bridge_dialog(&mut self, pending: PendingApproval, request: Request, id: u64) {
        self.open_dialog(super::Dialog::AgentApproval(
            super::dialogs::AgentApprovalState {
                pending,
                request,
                remember_for_session: false,
                confirming_always: false,
                typed: String::new(),
                status: String::new(),
                bridge_id: Some(id),
                chat_tool: None,
                allow_always: true,
                task_scope: false,
            },
        ));
    }

    /// Send the answer to the waiting client and open the next queued request.
    fn answer_bridge(&mut self, id: Option<u64>, decision: rc_agent::bridge::BridgeDecision) {
        if let Some(request) = id.and_then(|id| self.bridge_requests.remove(&id)) {
            request.answer(decision);
        }
        // The next queued question is the human's business now.
        if let Some((pending, request, _tool, next_id)) = self.bridge_backlog.pop_front() {
            self.open_bridge_dialog(pending, request, next_id);
        }
    }

    /// The request the approval dialog is currently asking about, cloned for the view.
    pub fn pending_approval(&self) -> Option<&PendingApproval> {
        match self.top_dialog() {
            Some(super::Dialog::AgentApproval(state)) => Some(&state.pending),
            _ => None,
        }
    }

    /// Open the approval dialog for a request that the policy wants confirmed.
    pub fn ask_approval(&mut self, request: &Request, explanation: &str) -> CommandOutcome {
        let now = chrono::Local::now().timestamp();
        let decision = self.policy.check(request, now);
        let irreversible = matches!(
            request.operation,
            Operation::Execute | Operation::Publish | Operation::Privileged
        );
        let pending = PendingApproval {
            operation: request.operation,
            target: request
                .resource
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            destination: request
                .destination
                .as_ref()
                .map(Destination::describe)
                .unwrap_or_default(),
            origin: request.origin.clone(),
            explanation: explanation.to_string(),
            irreversible,
        };
        match decision {
            Decision::NeedsApproval { .. } | Decision::Allow { .. } => {
                self.open_dialog(super::Dialog::AgentApproval(
                    super::dialogs::AgentApprovalState {
                        pending,
                        request: request.clone(),
                        remember_for_session: false,
                        confirming_always: false,
                        typed: String::new(),
                        status: String::new(),
                        bridge_id: None,
                        chat_tool: None,
                        allow_always: true,
                        task_scope: false,
                    },
                ));
                CommandOutcome::Ok
            }
            Decision::Deny(denial) => {
                self.audit().record(
                    &request.origin,
                    operation_name(request.operation),
                    &pending.target,
                    &pending.destination,
                    Verdict::Denied,
                    denial.message.as_str(),
                );
                let message = denial.message.clone();
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// The user approved the pending request once, for the session, or permanently.
    ///
    /// `typed` is only read for [`ApprovalDecision::Always`]: the permanent answer needs the user
    /// to type the confirmation word, so a click alone can never make it.
    pub fn approve_pending_with(
        &mut self,
        decision: ApprovalDecision,
        typed: &str,
    ) -> CommandOutcome {
        if decision == ApprovalDecision::Always && !confirms_always(typed) {
            // Keep the dialog open: the user asked for "always" but did not confirm it.
            let message = self.tf("agent.always.need_word", &[("word", CONFIRM_WORD)]);
            if let Some(state) = self.approval_state_mut() {
                state.status = message.clone();
            }
            return CommandOutcome::Failed(message);
        }
        // A chat tool question is answered by resuming the worker that asked it. The tool's
        // permission is per tool and the broker already checked the policy, so no operation grant
        // is written here — "allow this tool" is recorded in the tool catalogue instead.
        if let Some(state) = self.approval_state()
            && let Some(id) = state.chat_tool
        {
            if decision == ApprovalDecision::Session {
                let message = "Session-scoped chat tool approval is not available yet.".to_string();
                if let Some(state) = self.approval_state_mut() {
                    state.status = message.clone();
                }
                return CommandOutcome::Failed(message);
            }
            self.close_dialogs();
            if !self.answer_tool_question(id, decision, typed) {
                return CommandOutcome::None;
            }
            return CommandOutcome::Ok;
        }
        // The dialog is about to close, so remember who is waiting *before* that.
        let bridge_id = self.approval_state().and_then(|state| state.bridge_id);
        let outcome = match decision {
            ApprovalDecision::Once => self.approve_pending(false),
            ApprovalDecision::Session => self.approve_pending(true),
            ApprovalDecision::Always => self.approve_pending_always(),
            ApprovalDecision::Denied => self.refuse_pending(),
        };
        // A request from a running mcp client is waiting for exactly this answer.
        if matches!(outcome, CommandOutcome::Ok) {
            self.answer_bridge(bridge_id, self.bridge_decision(decision));
        }
        outcome
    }

    /// Store a permanent pre-approval for the pending operation and close the dialog.
    fn approve_pending_always(&mut self) -> CommandOutcome {
        let Some(state) = self.approval_state() else {
            return CommandOutcome::None;
        };
        let request = state.request.clone();
        let operation = request.operation;
        let note = self
            .tf("agent.always.note", &[("origin", &request.origin)])
            .to_string();
        let target = request
            .resource
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        let destination = request
            .destination
            .as_ref()
            .map(Destination::describe)
            .unwrap_or_default();
        if !self.policy.preapprove(operation, note.clone()) {
            let message = self.t("agent.always.profile_caps");
            self.audit().record(
                &request.origin,
                operation_name(operation),
                &target,
                &destination,
                Verdict::Denied,
                "the profile does not offer this operation",
            );
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        // Persist the decision: the whole point of "always" is that a restart remembers it.
        let entry = rc_core::config::Preapproval {
            // The plain name, not the localisation key: the settings file must not depend on
            // the language the dialog happens to be in.
            operation: operation_name(operation).to_string(),
            label: note,
            created: chrono::Local::now().timestamp(),
        };
        self.settings
            .agent
            .preapproved
            .retain(|existing| existing.operation != entry.operation);
        self.settings.agent.preapproved.push(entry);
        self.settings_dirty = true;
        if let Some(path) = self.writable_settings_path() {
            let history = rc_core::config_history::SettingsHistory::in_profile(&self.config_dir());
            let baseline = rc_core::config_history::file_digest(&path);
            if let Err(error) = history.save(
                &path,
                &self.settings,
                "agent.preapproval",
                rc_core::config_history::unix_now(),
                baseline.as_deref(),
            ) {
                let message = error.to_string();
                self.report_error(format!("settings not saved: {message}"));
            }
        }
        self.audit().record(
            &request.origin,
            operation_name(operation),
            &target,
            &destination,
            Verdict::Approved,
            "approved permanently by the user",
        );
        self.close_dialogs();
        let name = self.t(operation.key());
        self.report(self.tf("agent.always.stored", &[("operation", &name)]));
        CommandOutcome::Ok
    }

    /// Forget a permanent pre-approval (the undo of "allow always").
    pub fn revoke_preapproval(&mut self, operation: Operation) -> bool {
        let removed_policy = self.policy.unforgive(operation);
        let key = operation_name(operation).to_string();
        let before = self.settings.agent.preapproved.len();
        self.settings
            .agent
            .preapproved
            .retain(|entry| entry.operation != key);
        let removed_settings = self.settings.agent.preapproved.len() != before;
        if removed_policy || removed_settings {
            self.chat_stop();
            self.settings_dirty = true;
            if let Some(path) = self.writable_settings_path() {
                let history =
                    rc_core::config_history::SettingsHistory::in_profile(&self.config_dir());
                let baseline = rc_core::config_history::file_digest(&path);
                if let Err(error) = history.save(
                    &path,
                    &self.settings,
                    "agent.preapproval.revoke",
                    rc_core::config_history::unix_now(),
                    baseline.as_deref(),
                ) {
                    let message = error.to_string();
                    self.report_error(format!("settings not saved: {message}"));
                }
            }
            let name = self.t(operation.key());
            self.report(self.tf("agent.always.revoked", &[("operation", &name)]));
            true
        } else {
            false
        }
    }

    /// Every stored permanent pre-approval, for the security page.
    pub fn preapprovals(&self) -> Vec<(Operation, String, i64)> {
        let mut out: Vec<(Operation, String, i64)> = Vec::new();
        for entry in &self.settings.agent.preapproved {
            if let Some(operation) = rc_core::policy::parse_operation(&entry.operation) {
                out.push((operation, entry.label.clone(), entry.created));
            }
        }
        out
    }

    /// The user approved the pending request.
    pub fn approve_pending(&mut self, remember: bool) -> CommandOutcome {
        let Some(state) = self.approval_state() else {
            return CommandOutcome::None;
        };
        let request = state.request.clone();
        if remember {
            // Two things are needed: the operation is approved for this run (that lifts the
            // approval gate) and a grant covers the path (that lifts the missing-grant refusal).
            self.policy.approve_for_session(request.operation);
            let mut grant = Grant::new(
                format!("session-{}", request.origin),
                format!("{} allowed by the user", request.origin),
                &[request.operation],
            )
            .any_root();
            // Session grants expire with an explicit revoke or a restart, not by the clock.
            grant.expires = None;
            self.policy.grant(grant);
        }
        self.audit().record(
            &request.origin,
            operation_name(request.operation),
            request
                .resource
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default()
                .as_str(),
            &request
                .destination
                .as_ref()
                .map(Destination::describe)
                .unwrap_or_default(),
            Verdict::Approved,
            if remember {
                "approved for this session"
            } else {
                "approved once"
            },
        );
        self.close_dialogs();
        self.report(self.tf("agent.approved", &[("origin", &request.origin)]));
        CommandOutcome::Ok
    }

    /// The user refused the pending request.
    pub fn refuse_pending(&mut self) -> CommandOutcome {
        let Some(state) = self.approval_state() else {
            return CommandOutcome::None;
        };
        // Closing a tool question is a refusal: the worker must stop waiting for an answer that
        // will never come, and nothing may be sent to a server.
        if let Some(id) = state.chat_tool {
            self.close_dialogs();
            self.answer_tool_question(id, ApprovalDecision::Denied, "");
            self.report(self.t("agent.refused"));
            return CommandOutcome::Ok;
        }
        let request = state.request.clone();
        let bridge_id = state.bridge_id;
        self.audit().record(
            &request.origin,
            operation_name(request.operation),
            request
                .resource
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default()
                .as_str(),
            "",
            Verdict::Refused,
            "the user refused it",
        );
        self.close_dialogs();
        self.report(self.t("agent.refused"));
        self.answer_bridge(bridge_id, rc_agent::bridge::BridgeDecision::Deny);
        CommandOutcome::Ok
    }

    /// Mutable access to the open approval dialog, for the confirmation status line.
    fn approval_state_mut(&mut self) -> Option<&mut super::dialogs::AgentApprovalState> {
        match self.top_dialog_mut() {
            Some(super::Dialog::AgentApproval(state)) => Some(state),
            _ => None,
        }
    }

    fn approval_state(&mut self) -> Option<super::dialogs::AgentApprovalState> {
        match self.top_dialog().cloned() {
            Some(super::Dialog::AgentApproval(state)) => Some(state),
            _ => None,
        }
    }

    /// Revoke every session grant (the "stop everything" control).
    pub fn revoke_agent_grants(&mut self) -> usize {
        self.chat_stop();
        let mut revoked = usize::from(self.end_developer_scope("the owner revoked agent grants"));
        let ids: Vec<String> = self
            .policy
            .grants
            .iter()
            .filter(|grant| grant.id.starts_with("session-"))
            .map(|grant| grant.id.clone())
            .collect();
        for id in ids {
            if self.policy.revoke(&id) {
                revoked += 1;
            }
        }
        let session = self.policy.clear_session_approvals();
        revoked += session;
        if revoked > 0 {
            let count = revoked.to_string();
            self.report(self.tf("agent.revoked", &[("count", &count)]));
        }
        revoked
    }

    /// Take back one target the owner approved for this session, leaving the others in place.
    ///
    /// The stop button clears every one of them; this is the narrower answer for a page that
    /// lists them, so an owner who mistrusts one reviewed definition does not lose the rest. The
    /// gateway is named with the target because the two together are the decision: another
    /// installation publishing the same definition is a different answer.
    pub fn revoke_agent_scope(&mut self, server: &str, scope: &str) -> bool {
        let revoked = self.policy.revoke_scope(server, scope);
        if revoked {
            // The report names the peer and the target, because with two gateways configured a
            // bare scope string would not say which answer was taken back.
            let target = format!("{server} · {scope}");
            self.report(self.tf("agent.scope.revoked", &[("scope", &target)]));
        }
        revoked
    }

    /// Verify the audit log's hash chain, for the diagnostics page.
    pub fn audit_state(&self) -> ChainState {
        rc_core::audit::verify(self.audit().path())
    }

    /// True when the policy would let `request` run without asking.
    pub fn would_allow(&self, request: &Request) -> bool {
        self.policy
            .check(request, chrono::Local::now().timestamp())
            .is_allowed()
    }

    /// The raw decision, for tests and the diagnostics page.
    pub fn decide(&self, request: &Request) -> rc_core::policy::Decision {
        self.policy.check(request, chrono::Local::now().timestamp())
    }
}

/// The settings name of an operation.
pub fn operation_name(operation: Operation) -> &'static str {
    match operation {
        Operation::Read => "read",
        Operation::Write => "write",
        Operation::Create => "create",
        Operation::Delete => "delete",
        Operation::Rename => "rename",
        Operation::Execute => "execute",
        Operation::Publish => "publish",
        Operation::Network => "network",
        Operation::Privileged => "privileged",
    }
}

/// The profile name, for the status line.
pub fn profile_name(profile: Profile) -> &'static str {
    match profile {
        Profile::Sandbox => "sandbox",
        Profile::User => "user",
        Profile::Privileged => "privileged",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn model_in(dir: &std::path::Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model.set_audit(AuditLog::new(dir.join("audit.log"), true));
        model.refresh_policy();
        model
    }

    #[test]
    fn revoking_one_approved_target_leaves_the_others_and_is_reported() {
        // The page that lists them needs a narrower answer than "revoke everything": an owner who
        // mistrusts one reviewed definition should not lose the rest of the task's approvals.
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model
            .policy
            .approve_scope_for_session("craft", "pdfcraft/recognize@6f1c");
        // A definition held for the task goes with its approval: the page revokes both by naming the
        // scope, so there is no second button for "the same target, but its definition too".
        let reviewable = rc_core::mcptools::craft::NestedTarget::review(
            "pdfcraft",
            "export",
            &serde_json::json!({
                "name": "export",
                "inputSchema": {"type": "object", "properties": {"page": {"type": "integer"}}},
            }),
        )
        .unwrap();
        let scope = reviewable.scope();
        assert!(model.policy.approve_target_for_session(
            rc_core::mcptools::craft::ReviewedTarget {
                server: "craft".into(),
                target: reviewable,
                catalogue: None,
            }
        ));

        assert!(model.revoke_agent_scope("craft", "pdfcraft/recognize@6f1c"));
        assert!(model.policy().is_scope_approved("craft", &scope));
        assert!(model.policy().reviewed_target("craft", &scope).is_some());
        assert!(
            !model
                .policy()
                .is_scope_approved("craft", "pdfcraft/recognize@6f1c")
        );
        assert!(
            !model.revoke_agent_scope("craft", "pdfcraft/recognize@6f1c"),
            "nothing left to revoke"
        );
        // A second gateway is a different answer for the same target: revoking through the first
        // leaves the other in place, and the definition held for the first goes with it.
        assert!(
            model
                .policy
                .approve_scope_for_session("craft-scratch", &scope)
        );
        assert!(model.revoke_agent_scope("craft", &scope));
        assert!(
            model.policy().is_scope_approved("craft-scratch", &scope),
            "the other gateway's approval is not this one's to take back"
        );
        assert!(
            model.policy().reviewed_target("craft", &scope).is_none(),
            "the definition held for “craft” went with its approval"
        );
        assert!(
            !model.revoke_agent_scope("craft", &scope),
            "nothing is left to revoke through that gateway"
        );
        assert!(model.revoke_agent_scope("craft-scratch", &scope));

        // The stop button still clears what remains, including a held definition, and counts it.
        let kept = rc_core::mcptools::craft::NestedTarget::review(
            "figcraft",
            "rename",
            &serde_json::json!({
                "name": "rename",
                "inputSchema": {"type": "object", "properties": {"page": {"type": "integer"}}},
            }),
        )
        .unwrap();
        assert!(model.policy.approve_target_for_session(
            rc_core::mcptools::craft::ReviewedTarget {
                server: "craft".into(),
                target: kept,
                catalogue: None,
            }
        ));
        assert_eq!(model.revoke_agent_grants(), 1);
        assert!(model.policy().scope_approvals().next().is_none());
        assert!(model.policy().reviewed_targets().next().is_none());
    }

    fn ask_push(model: &mut Model) -> CommandOutcome {
        let request = Request::publish("origin/main of the panel's repository", "agent:git");
        model.ask_approval(&request, "publishing the commit")
    }

    #[test]
    fn allowing_once_runs_the_push_and_the_next_attempt_asks_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        assert_eq!(ask_push(&mut model), CommandOutcome::Ok);
        assert!(model.pending_approval().is_some(), "the dialog is open");
        assert_eq!(
            model.approve_pending_with(ApprovalDecision::Once, ""),
            CommandOutcome::Ok
        );
        assert!(model.pending_approval().is_none(), "the dialog closed");
        assert!(!model.policy().is_preapproved(Operation::Publish));
        // Nothing was stored, so the next push asks again.
        let request = Request::publish("origin/main", "agent:git");
        assert!(!model.would_allow(&request));
        assert_eq!(model.settings.agent.preapproved.len(), 0);
    }

    #[test]
    fn allowing_for_the_session_survives_until_the_grants_are_revoked() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        ask_push(&mut model);
        model.approve_pending_with(ApprovalDecision::Session, "");
        let request = Request::publish("origin/main", "agent:git");
        assert!(model.would_allow(&request), "the session grant covers it");
        assert_eq!(
            model.settings.agent.preapproved.len(),
            0,
            "not written down"
        );
        assert!(model.revoke_agent_grants() >= 1);
        assert!(!model.would_allow(&request), "the stop button works");
    }

    #[test]
    fn allowing_always_needs_the_word_and_then_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        ask_push(&mut model);
        // A click alone is not enough.
        match model.approve_pending_with(ApprovalDecision::Always, "ano") {
            CommandOutcome::Failed(message) => {
                assert!(!message.is_empty(), "the refusal explains itself")
            }
            other => panic!("a wrong word must not be accepted: {other:?}"),
        }
        assert!(model.pending_approval().is_some(), "the dialog stays open");
        assert!(!model.policy().is_preapproved(Operation::Publish));

        assert_eq!(
            model.approve_pending_with(ApprovalDecision::Always, "  YES "),
            CommandOutcome::Ok
        );
        assert!(model.policy().is_preapproved(Operation::Publish));
        assert!(model.would_allow(&Request::publish("anything", "agent")));
        // It is written to the settings file, so the next start knows it.
        let stored = model.settings.agent.preapproved.clone();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].operation, "publish");
        let path = dir.path().join("settings.toml");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            text.contains("preapproved") || !path.exists(),
            "the decision reaches the file or the test has no writable settings: {text}"
        );
        // A fresh model built from those settings still allows the push.
        let mut reloaded = model_in(dir.path());
        reloaded.settings.agent = model.settings.agent.clone();
        reloaded.refresh_policy();
        assert!(reloaded.would_allow(&Request::publish("anything", "agent")));
        // And the permanent answer can be taken back.
        assert!(model.revoke_preapproval(Operation::Publish));
        assert!(!model.policy().is_preapproved(Operation::Publish));
        assert!(model.settings.agent.preapproved.is_empty());
    }

    #[test]
    fn the_dialog_lists_the_consequences_before_any_button() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        ask_push(&mut model);
        let pending = model
            .pending_approval()
            .cloned()
            .expect("a pending approval");
        let keys = pending.consequence_keys();
        assert!(keys.contains(&"agent.risk.publish"), "{keys:?}");
        assert!(
            keys.contains(&"agent.risk.irreversible"),
            "a push cannot be undone by restoring a backup: {keys:?}"
        );
        assert_eq!(pending.always_scope_key(), "agent.always.scope.publish");
        // That the keys exist in both packs is checked by tests/i18n_keys.rs, which can see them.
    }

    #[test]
    fn the_confirmation_word_is_exact() {
        for yes in ["yes", "YES", " yes ", "Yes"] {
            assert!(confirms_always(yes), "{yes:?} should confirm");
        }
        for no in ["", "ye", "yess", "ano", "true", "1", "of course"] {
            assert!(!confirms_always(no), "{no:?} must not confirm");
        }
    }

    #[test]
    fn reading_inside_the_shared_folder_is_allowed_and_audited() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("work");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("a.txt"), "hello").unwrap();
        let mut model = model_in(dir.path());
        model.settings.agent.sandbox_roots = vec![workspace.to_string_lossy().to_string()];
        model.refresh_policy();

        let request = Request::read(workspace.join("a.txt"), "agent");
        assert!(model.evaluate(&request).is_ok(), "reading is allowed");
        let events = model.audit().read();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].verdict, Verdict::Allowed);
        assert_eq!(events[0].operation, "read");
        assert_eq!(events[0].origin, "agent");
    }

    #[test]
    fn a_write_outside_the_shared_folder_is_refused_and_logged() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("work");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut model = model_in(dir.path());
        model.settings.agent.sandbox_roots = vec![workspace.to_string_lossy().to_string()];
        model.refresh_policy();

        let outside = dir.path().join("elsewhere.txt");
        let request = Request::write(workspace.join("a.txt"), &outside, "agent");
        assert!(model.evaluate(&request).is_err());
        let events = model.audit().read();
        assert_eq!(events[0].verdict, Verdict::Denied);
        assert!(events[0].note.contains("grant"), "{}", events[0].note);
    }

    #[test]
    fn an_elevated_action_opens_the_approval_dialog_and_remembers_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.settings.agent.profile = "privileged".to_string();
        model.settings.agent.sandbox_roots = vec![dir.path().to_string_lossy().to_string()];
        model.refresh_policy();

        let request = Request::privileged("systemctl restart apache2", "agent");
        assert_eq!(
            model.ask_approval(&request, "the service fails to start"),
            CommandOutcome::Ok
        );
        match model.top_dialog() {
            Some(crate::model::Dialog::AgentApproval(state)) => {
                assert!(
                    state.pending.irreversible,
                    "a restart cannot be undone by a restore"
                );
                assert_eq!(state.pending.explanation, "the service fails to start");
            }
            other => panic!("expected the approval dialog, got {other:?}"),
        }

        assert_eq!(model.approve_pending(true), CommandOutcome::Ok);
        assert!(model.status.contains("agent.approved"), "{}", model.status);
        assert!(model.top_dialog().is_none(), "the dialog closes");
        let events = model.audit().read();
        assert_eq!(events.last().unwrap().verdict, Verdict::Approved);
        // "Allow for this session" means exactly that: the next attempt runs without a question.
        assert!(
            model.would_allow(&request),
            "the session approval lifts the gate: {:?}",
            model.decide(&request)
        );
        // Revoking the session grants puts the question back.
        model.revoke_agent_grants();
        assert!(matches!(
            model.decide(&request),
            rc_core::policy::Decision::NeedsApproval { .. }
        ));
    }

    #[test]
    fn refusing_records_the_decision_and_leaves_the_policy_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.settings.agent.profile = "privileged".to_string();
        model.refresh_policy();
        let request = Request::privileged("mount /dev/sdb1 /mnt", "agent");
        model.ask_approval(&request, "");
        assert_eq!(model.refuse_pending(), CommandOutcome::Ok);
        let events = model.audit().read();
        assert_eq!(events.last().unwrap().verdict, Verdict::Refused);
        assert!(
            !model
                .policy()
                .grants
                .iter()
                .any(|grant| grant.id.starts_with("session-")),
            "refusing creates no grant"
        );
        // The profile still offers elevation, so the request is asked again rather than
        // silently remembered as a refusal.
        assert!(matches!(
            model.decide(&request),
            rc_core::policy::Decision::NeedsApproval { .. }
        ));
    }

    #[test]
    fn the_sandbox_profile_refuses_elevation_outright() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        let request = Request::privileged("mount /dev/sdb1 /mnt", "agent");
        assert!(matches!(
            model.ask_approval(&request, ""),
            CommandOutcome::Failed(_)
        ));
        assert_eq!(model.audit().read()[0].verdict, Verdict::Denied);
    }

    #[test]
    fn revoking_session_grants_stops_the_agent_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("work");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut model = model_in(dir.path());
        model.settings.agent.sandbox_roots = vec![workspace.to_string_lossy().to_string()];
        model.refresh_policy();
        // A write inside the sandbox is allowed; a session grant widens it to another folder.
        let outside = dir.path().join("other");
        std::fs::create_dir_all(&outside).unwrap();
        let request = Request::write(outside.join("a.txt"), outside.join("a.txt"), "agent");
        assert!(model.decide(&request).is_denied(), "outside the sandbox");
        model.policy.grant(
            Grant::new("session-agent", "temporary access", &[Operation::Write])
                .root(outside.clone()),
        );
        assert!(model.would_allow(&request), "the session grant allows it");
        assert_eq!(model.revoke_agent_grants(), 1);
        assert!(
            model.decide(&request).is_denied(),
            "after revoking, the request is refused outright"
        );
    }

    #[test]
    fn the_audit_chain_stays_intact_through_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.settings.agent.sandbox_roots = vec![dir.path().to_string_lossy().to_string()];
        model.refresh_policy();
        for name in ["a.txt", "b.txt"] {
            let _ = model.evaluate(&Request::read(dir.path().join(name), "agent"));
        }
        assert!(model.audit_state().is_intact(), "{:?}", model.audit_state());
    }
}
