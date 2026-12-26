//! Desktop bridge to the shared Agent Inbox (`rc_runtime::agent_inbox`).
//!
//! The UI calls these methods only; it never interprets replies or grants approvals
//! itself. Every request lives in the durable workload journal and is bound to the
//! current profile owner.

use super::{CommandOutcome, Model};
use rc_core::workload::{InboxAnswerKind, InboxRequestRecord, InboxRequestStatus, Journal};
use rc_runtime::agent_inbox::{AgentInbox, InboxResolution};
use std::sync::Arc;

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0)
}

impl Model {
    fn agent_inbox_service(&self) -> AgentInbox {
        let clock = Arc::new(now_seconds);
        AgentInbox::new(Journal::in_profile(&self.config_dir()), clock)
    }

    /// Every inbox request owned by this profile, from the cached snapshot.
    pub fn agent_inbox_requests(&mut self) -> Vec<InboxRequestRecord> {
        self.agent_snapshot().inbox
    }

    /// Count of open (pending or deferred) owner questions for the top-bar indicator.
    pub fn agent_inbox_pending_count(&mut self) -> usize {
        self.agent_snapshot().pending_inbox
    }

    /// Open the oldest pending question, if one is not already on screen.
    pub fn open_next_agent_inbox(&mut self) -> CommandOutcome {
        if self
            .dialogs
            .iter()
            .any(|dialog| matches!(dialog, super::Dialog::AgentInbox(_)))
        {
            return CommandOutcome::None;
        }
        let Some(request) = self
            .agent_inbox_requests()
            .into_iter()
            .find(|request| request.status == InboxRequestStatus::Pending)
        else {
            self.report(self.t("inbox.no_pending"));
            return CommandOutcome::None;
        };
        self.open_agent_inbox_request(&request.workload_id, &request.id)
    }

    /// Open one specific durable request by its workload and stable ID.
    pub fn open_agent_inbox_request(
        &mut self,
        workload_id: &str,
        request_id: &str,
    ) -> CommandOutcome {
        let Some(request) = self
            .agent_inbox_requests()
            .into_iter()
            .find(|request| request.workload_id == workload_id && request.id == request_id)
        else {
            return CommandOutcome::Failed(self.t("inbox.no_pending"));
        };
        self.dialogs
            .retain(|dialog| !matches!(dialog, super::Dialog::AgentInbox(_)));
        self.dialogs
            .push(super::Dialog::AgentInbox(super::dialogs::AgentInboxState {
                workload: workload_id.to_string(),
                request,
                reply: String::new(),
                status: String::new(),
            }));
        CommandOutcome::Ok
    }

    /// Send a natural-language reply through the shared inbox validator.
    ///
    /// The revision and scope digest from the snapshot are checked again by the inbox;
    /// a changed task or scope invalidates the stale request instead of approving it.
    pub fn answer_agent_inbox(
        &mut self,
        workload_id: &str,
        request_id: &str,
        reply: &str,
        task_revision: u64,
        scope_digest: &str,
    ) -> CommandOutcome {
        let owner = super::github_connections::profile_owner();
        // Use the current durable task revision/scope when the request is bound to a
        // scheduled task, so a stale dialog snapshot cannot approve new work.
        let (current_revision, current_scope) = match self.workload_journal().load(workload_id) {
            Ok(workload) => workload
                .agent_tasks
                .into_iter()
                .find(|task| {
                    workload
                        .inbox_requests
                        .iter()
                        .find(|request| request.id == request_id)
                        .is_some_and(|request| task.task_id == request.task_id)
                })
                .map(|task| (task.task_revision.max(1), task.scope_digest))
                .unwrap_or_else(|| (task_revision, scope_digest.to_string())),
            Err(_) => (task_revision, scope_digest.to_string()),
        };
        let inbox = self.agent_inbox_service();
        let browser_grant_id = self
            .agent_inbox_requests()
            .into_iter()
            .find(|request| request.workload_id == workload_id && request.id == request_id)
            .and_then(|request| {
                super::browser_board::browser_restoration_grant_id(&request.permission_scope)
            });
        let result = inbox.answer_natural(
            &owner,
            workload_id,
            request_id,
            reply,
            current_revision,
            &current_scope,
        );
        match result {
            Ok(InboxResolution::Answered(answer)) => {
                if answer.kind == InboxAnswerKind::Approve
                    && let Some(grant_id) = browser_grant_id
                {
                    match self.restore_browser_grant_internal(&grant_id) {
                        Ok(()) => {
                            let message =
                                self.tf("agent.browser.restored", &[("grant", &grant_id)]);
                            self.report(message);
                        }
                        Err(key) => {
                            let message = self.t(key);
                            self.report_error(message);
                        }
                    }
                }
                if let Some(entry) = self.browser_board.sessions.values_mut().find(|entry| {
                    entry.workload_id == workload_id
                        && entry.request_id.as_deref() == Some(request_id)
                }) {
                    entry.request_id = None;
                }
                let text = self.t("inbox.answered");
                self.report(text);
                // Resume the waiting task with the new reply in its context.
                if let CommandOutcome::Failed(error) = self.run_agent_tasks() {
                    self.report_error(error);
                }
                self.invalidate_agent_snapshot();
                CommandOutcome::Ok
            }
            Ok(InboxResolution::Deferred(_)) => {
                let text = self.t("inbox.deferred");
                self.report(text);
                self.invalidate_agent_snapshot();
                CommandOutcome::Ok
            }
            Ok(InboxResolution::NeedsClarification { question }) => {
                CommandOutcome::Failed(question)
            }
            Ok(InboxResolution::Invalidated(reason)) => {
                self.invalidate_agent_snapshot();
                CommandOutcome::Failed(self.tf("inbox.invalidated", &[("reason", &reason)]))
            }
            Ok(InboxResolution::Expired) => {
                self.invalidate_agent_snapshot();
                CommandOutcome::Failed(self.t("inbox.expired"))
            }
            Ok(InboxResolution::Cancelled) => {
                self.invalidate_agent_snapshot();
                CommandOutcome::Failed(self.t("inbox.cancelled"))
            }
            Err(error) => CommandOutcome::Failed(error.to_string()),
        }
    }

    /// Withdraw an open question without approving anything.
    pub fn cancel_agent_inbox_request(
        &mut self,
        workload_id: &str,
        request_id: &str,
    ) -> CommandOutcome {
        let owner = super::github_connections::profile_owner();
        let inbox = self.agent_inbox_service();
        match inbox.cancel(&owner, workload_id, request_id) {
            Ok(_) => {
                self.invalidate_agent_snapshot();
                let _ = self.run_agent_tasks();
                CommandOutcome::Ok
            }
            Err(error) => CommandOutcome::Failed(error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CommandOutcome, Dialog, Model};
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_runtime::agent_inbox::AskRequest;

    #[test]
    fn desktop_bridge_lists_opens_and_answers_through_shared_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let location = Location::local(dir.path());
        let mut model = Model::for_test(Settings::default(), location.clone(), location);
        model.config_dir_override = Some(dir.path().to_path_buf());
        let inbox = AgentInbox::new(Journal::in_profile(dir.path()), Arc::new(|| 1_000));
        let request = AskRequest {
            owner: super::super::github_connections::profile_owner(),
            workload_id: "project-a".into(),
            agent_id: "agent-1".into(),
            project_id: "A".into(),
            conversation_id: "conv-1".into(),
            task_id: "task-1".into(),
            checkpoint: "checkpoint-1".into(),
            task_revision: 2,
            scope_digest: "scope-1".into(),
            kind: rc_core::workload::InboxRequestKind::Approval,
            prompt: "Publish release?".into(),
            description: "Please decide.".into(),
            expected: rc_core::workload::InboxExpected::Confirmation,
            options: Vec::new(),
            permission_scope: vec!["workspace:write".into()],
            priority: 4,
            expires_at: None,
            dedupe_key: "ui-test".into(),
        };
        let record = inbox.ask(request).unwrap().request;
        assert_eq!(model.agent_inbox_pending_count(), 1);
        assert_eq!(model.open_next_agent_inbox(), CommandOutcome::Ok);
        let Dialog::AgentInbox(state) = model.dialogs.last().unwrap().clone() else {
            panic!("expected inbox dialog");
        };
        assert!(matches!(
            model.answer_agent_inbox(
                &state.workload,
                &state.request.id,
                "Ano, můžeš pokračovat, ale zatím nic nepublikuj.",
                state.request.task_revision,
                &state.request.scope_digest,
            ),
            CommandOutcome::Failed(_)
        ));
        assert_eq!(model.agent_inbox_pending_count(), 1);
        assert_eq!(
            model.answer_agent_inbox(
                &state.workload,
                &state.request.id,
                "Ano, schvaluji.",
                state.request.task_revision,
                &state.request.scope_digest,
            ),
            CommandOutcome::Ok
        );
        assert_eq!(model.agent_inbox_pending_count(), 0);
        assert_eq!(model.agent_inbox_requests()[0].id, record.id);
    }
}
