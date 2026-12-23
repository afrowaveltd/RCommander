//! Desktop bridge to the shared Agent Inbox (`rc_runtime::agent_inbox`).
//!
//! The UI calls these methods only; it never interprets replies or grants approvals
//! itself. Every request lives in the durable workload journal and is bound to the
//! current profile owner.

use super::{CommandOutcome, Model};
use rc_core::workload::{InboxRequestRecord, InboxRequestStatus, Journal};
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

    /// Every inbox request owned by this profile, pending first then priority/age.
    pub fn agent_inbox_requests(&self) -> Vec<InboxRequestRecord> {
        let owner = super::github_connections::profile_owner();
        let (workloads, _) = self.workload_journal().scan();
        let mut requests: Vec<InboxRequestRecord> = workloads
            .into_iter()
            .flat_map(|workload| workload.inbox_requests)
            .filter(|request| request.owner == owner)
            .collect();
        requests.sort_by(|left, right| {
            open_rank(left.status)
                .cmp(&open_rank(right.status))
                .then_with(|| right.priority.cmp(&left.priority))
                .then_with(|| left.created_at.cmp(&right.created_at))
                .then_with(|| left.id.cmp(&right.id))
        });
        requests
    }

    /// Count of open (pending or deferred) owner questions for the top-bar indicator.
    pub fn agent_inbox_pending_count(&self) -> usize {
        self.agent_inbox_requests()
            .into_iter()
            .filter(|request| {
                matches!(
                    request.status,
                    InboxRequestStatus::Pending | InboxRequestStatus::Deferred
                )
            })
            .count()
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
        let inbox = self.agent_inbox_service();
        match inbox.answer_natural(
            &owner,
            workload_id,
            request_id,
            reply,
            task_revision,
            scope_digest,
        ) {
            Ok(InboxResolution::Answered(_)) => {
                let text = self.t("inbox.answered");
                self.report(text);
                CommandOutcome::Ok
            }
            Ok(InboxResolution::Deferred(_)) => {
                let text = self.t("inbox.deferred");
                self.report(text);
                CommandOutcome::Ok
            }
            Ok(InboxResolution::NeedsClarification { question }) => {
                CommandOutcome::Failed(question)
            }
            Ok(InboxResolution::Invalidated(reason)) => {
                CommandOutcome::Failed(self.tf("inbox.invalidated", &[("reason", &reason)]))
            }
            Ok(InboxResolution::Expired) => CommandOutcome::Failed(self.t("inbox.expired")),
            Ok(InboxResolution::Cancelled) => CommandOutcome::Failed(self.t("inbox.cancelled")),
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
            Ok(_) => CommandOutcome::Ok,
            Err(error) => CommandOutcome::Failed(error.to_string()),
        }
    }
}

fn open_rank(status: InboxRequestStatus) -> u8 {
    match status {
        InboxRequestStatus::Pending => 0,
        InboxRequestStatus::Deferred => 1,
        InboxRequestStatus::Answered => 2,
        InboxRequestStatus::Expired => 3,
        InboxRequestStatus::Invalidated => 4,
        InboxRequestStatus::Cancelled => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CommandOutcome, Dialog, Model};
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_runtime::agent_inbox::AskRequest;

    fn ask_request(prompt: &str) -> AskRequest {
        AskRequest {
            owner: super::super::github_connections::profile_owner(),
            workload_id: "project-a".into(),
            agent_id: "agent-1".into(),
            project_id: "A".into(),
            task_id: "task-1".into(),
            checkpoint: "checkpoint-1".into(),
            task_revision: 2,
            scope_digest: "scope-1".into(),
            kind: rc_core::workload::InboxRequestKind::Approval,
            prompt: prompt.into(),
            description: "Please decide.".into(),
            expected: rc_core::workload::InboxExpected::Confirmation,
            options: Vec::new(),
            permission_scope: vec!["workspace:write".into()],
            priority: 4,
            expires_at: None,
            dedupe_key: "ui-test".into(),
        }
    }

    #[test]
    fn desktop_bridge_lists_opens_and_answers_through_shared_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let location = Location::local(dir.path());
        let mut model = Model::for_test(Settings::default(), location.clone(), location);
        model.config_dir_override = Some(dir.path().to_path_buf());
        let inbox = AgentInbox::new(Journal::in_profile(dir.path()), Arc::new(|| 1_000));
        let record = inbox.ask(ask_request("Publish release?")).unwrap().request;
        assert_eq!(model.agent_inbox_pending_count(), 1);
        assert_eq!(model.open_next_agent_inbox(), CommandOutcome::Ok);
        let Dialog::AgentInbox(state) = model.dialogs.last().unwrap().clone() else {
            panic!("expected inbox dialog");
        };
        assert_eq!(state.request.prompt, "Publish release?");
        // Conditional wording stays open and asks for a clear decision.
        let conditional = model.answer_agent_inbox(
            &state.workload,
            &state.request.id,
            "Ano, můžeš pokračovat, ale zatím nic nepublikuj.",
            state.request.task_revision,
            &state.request.scope_digest,
        );
        assert!(matches!(conditional, CommandOutcome::Failed(_)));
        assert_eq!(model.agent_inbox_pending_count(), 1);
        // Exact plain approval is stored and counted as resolved.
        let ok = model.answer_agent_inbox(
            &state.workload,
            &state.request.id,
            "Ano, schvaluji.",
            state.request.task_revision,
            &state.request.scope_digest,
        );
        assert_eq!(ok, CommandOutcome::Ok);
        assert_eq!(model.agent_inbox_pending_count(), 0);
        let stored = model.agent_inbox_requests();
        assert_eq!(stored[0].id, record.id);
        assert_eq!(
            stored[0].answer.as_ref().unwrap().kind,
            rc_core::workload::InboxAnswerKind::Approve
        );
    }
}
