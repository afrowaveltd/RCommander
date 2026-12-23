//! Live desktop Agent Task Board and workflow loop over `AgentScheduler`.
//!
//! The UI renders cached snapshots; disk scans happen only when the snapshot is stale,
//! invalidated after a local action, or the owner/profile changed. Provider calls still
//! use the shared catalogue, quota ledger and `LlmBackend` (or an injected test backend).

use super::{CommandOutcome, Model};
use rc_core::workload::{AgentTaskRecord, AgentTaskState, InboxRequestRecord, Journal, WaitKind};
use rc_runtime::agent_provider::DispatchSchedulerProvider;
use rc_runtime::agent_scheduler::{AgentScheduler, ModelBinding, TaskBinding};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTaskRow {
    pub workload_id: String,
    pub task: AgentTaskRecord,
    pub waiting_for: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub context_capacity_tokens: Option<u64>,
    pub context_tokens: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentSnapshot {
    pub tasks: Vec<AgentTaskRow>,
    pub inbox: Vec<InboxRequestRecord>,
    pub pending_inbox: usize,
}

pub struct AgentUiState {
    pub snapshot: Option<AgentSnapshot>,
    refreshed_at: Option<Instant>,
    source: String,
    pub reads: u64,
    pub ttl: Duration,
    pub selected_task: Option<(String, String)>,
    pub draft_prompt: String,
    pub draft_project: String,
    pub draft_agent: String,
    pub draft_binding: String,
    pub draft_conversation: String,
    pub revision_prompt: String,
}

impl Default for AgentUiState {
    fn default() -> Self {
        Self {
            snapshot: None,
            refreshed_at: None,
            source: String::new(),
            reads: 0,
            ttl: Duration::from_secs(1),
            selected_task: None,
            draft_prompt: String::new(),
            draft_project: "project".into(),
            draft_agent: "agent".into(),
            draft_binding: String::new(),
            draft_conversation: String::new(),
            revision_prompt: String::new(),
        }
    }
}

fn now_seconds() -> i64 {
    chrono::Local::now().timestamp()
}

impl Model {
    fn agent_source(&self) -> String {
        format!(
            "{}|{}",
            super::github_connections::profile_owner(),
            self.config_dir().display()
        )
    }

    fn refresh_agent_snapshot_if(&mut self, force: bool) {
        let source = self.agent_source();
        let stale = force
            || self.agent_ui.source != source
            || self
                .agent_ui
                .refreshed_at
                .is_none_or(|at| at.elapsed() >= self.agent_ui.ttl);
        if !stale {
            return;
        }
        let owner = super::github_connections::profile_owner();
        let (workloads, _) = self.workload_journal().scan();
        let bindings = self.agent_bindings();
        let catalogue = self.settings.agent.model_catalog.clone();
        let mut tasks = Vec::new();
        let mut inbox = Vec::new();
        let mut pending_inbox = 0usize;
        for workload in workloads {
            for request in workload
                .inbox_requests
                .iter()
                .filter(|request| request.owner == owner)
            {
                if matches!(
                    request.status,
                    rc_core::workload::InboxRequestStatus::Pending
                        | rc_core::workload::InboxRequestStatus::Deferred
                ) {
                    pending_inbox += 1;
                }
                inbox.push(request.clone());
            }
            for task in &workload.agent_tasks {
                if !task.owner.is_empty() && task.owner != owner {
                    continue;
                }
                let waiting = waiting_for(task, &workload);
                let profile = catalogue
                    .models
                    .iter()
                    .find(|profile| profile.id == task.provider_binding);
                let provider = profile
                    .and_then(|profile| {
                        catalogue
                            .connections
                            .iter()
                            .find(|connection| connection.id == profile.connection_id)
                            .map(|connection| connection.kind.label().to_string())
                    })
                    .or_else(|| {
                        bindings
                            .get(&task.provider_binding)
                            .map(|binding| binding.provider.clone())
                    });
                let model = profile.map(|profile| profile.model_id.clone());
                let context_tokens =
                    rc_runtime::context_budget::estimate_text_tokens(&task.context);
                let context_capacity_tokens = profile.and_then(|profile| profile.context_tokens);
                tasks.push(AgentTaskRow {
                    workload_id: workload.id.clone(),
                    task: task.clone(),
                    waiting_for: waiting,
                    provider,
                    model,
                    context_capacity_tokens,
                    context_tokens,
                });
            }
        }
        tasks.sort_by(|left, right| {
            task_order(left.task.state)
                .cmp(&task_order(right.task.state))
                .then_with(|| right.task.priority.cmp(&left.task.priority))
                .then_with(|| left.task.created_at.cmp(&right.task.created_at))
                .then_with(|| left.task.task_id.cmp(&right.task.task_id))
        });
        inbox.sort_by(|left, right| {
            right
                .priority
                .cmp(&left.priority)
                .then_with(|| left.created_at.cmp(&right.created_at))
                .then_with(|| left.id.cmp(&right.id))
        });
        self.agent_ui.snapshot = Some(AgentSnapshot {
            tasks,
            inbox,
            pending_inbox,
        });
        self.agent_ui.refreshed_at = Some(Instant::now());
        self.agent_ui.source = source;
        self.agent_ui.reads = self.agent_ui.reads.saturating_add(1);
    }

    /// Cached desktop snapshot; no disk work while a recent snapshot is valid.
    pub fn agent_snapshot(&mut self) -> AgentSnapshot {
        self.refresh_agent_snapshot_if(false);
        self.agent_ui.snapshot.clone().unwrap_or_default()
    }

    /// Force a fresh read after a durable action or external change request.
    pub fn invalidate_agent_snapshot(&mut self) {
        self.refresh_agent_snapshot_if(true);
    }

    pub fn agent_snapshot_reads(&self) -> u64 {
        self.agent_ui.reads
    }

    fn agent_bindings(&self) -> BTreeMap<String, ModelBinding> {
        let mut bindings = BTreeMap::new();
        for profile in &self.settings.agent.model_catalog.models {
            if !profile.enabled {
                continue;
            }
            let provider = self
                .settings
                .agent
                .model_catalog
                .connections
                .iter()
                .find(|connection| connection.id == profile.connection_id)
                .map(|connection| connection.kind.label().to_string())
                .unwrap_or_default();
            bindings.insert(
                profile.id.clone(),
                ModelBinding {
                    provider,
                    model: profile.id.clone(),
                    context_tokens: profile.context_tokens.unwrap_or(0),
                },
            );
        }
        bindings
    }

    fn build_agent_scheduler(&mut self) -> Result<AgentScheduler, String> {
        let catalogue = self.settings.agent.model_catalog.clone();
        let backend = self.run_backend(&catalogue);
        let shared = match self.quota_ledger()? {
            Some(ledger) => ledger,
            None => Arc::new(Mutex::new(self.workload_quota()?)),
        };
        let clock: rc_runtime::agent_waits::WaitClock = Arc::new(now_seconds);
        let provider =
            DispatchSchedulerProvider::from_shared(backend, catalogue, shared, clock.clone())
                .with_allow_remote(self.remote_inference_allowed());
        Ok(AgentScheduler::new(
            Journal::in_profile(&self.config_dir()),
            clock,
            Arc::new(provider),
            self.agent_bindings(),
            "rcommander-desktop",
        ))
    }

    /// Run one scheduler round over ready durable tasks and refresh the board snapshot.
    pub fn run_agent_tasks(&mut self) -> CommandOutcome {
        let result = {
            let scheduler = match self.build_agent_scheduler() {
                Ok(scheduler) => scheduler,
                Err(error) => return CommandOutcome::Failed(error),
            };
            scheduler.run_round()
        };
        match result {
            Ok(_) => {
                self.invalidate_agent_snapshot();
                CommandOutcome::Ok
            }
            Err(error) => {
                self.invalidate_agent_snapshot();
                CommandOutcome::Failed(error.to_string())
            }
        }
    }

    /// Submit a durable agent task and start its first step.
    // Arguments mirror the persisted task binding and user-facing identity fields.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_agent_task(
        &mut self,
        workload_id: &str,
        task_id: &str,
        project_id: &str,
        agent_id: &str,
        provider_binding: &str,
        conversation_id: &str,
        prompt: &str,
    ) -> CommandOutcome {
        if prompt.trim().is_empty() || workload_id.trim().is_empty() {
            return CommandOutcome::Failed(self.t("agent.task.error_missing"));
        }
        let owner = super::github_connections::profile_owner();
        let scope_digest = format!("agent-task:{workload_id}:{provider_binding}");
        let context = format!("ASSIGNMENT: {prompt}");
        let result = {
            let scheduler = match self.build_agent_scheduler() {
                Ok(scheduler) => scheduler,
                Err(error) => return CommandOutcome::Failed(error),
            };
            scheduler.submit_task_bound(
                workload_id,
                task_id,
                agent_id,
                project_id,
                provider_binding,
                5,
                context,
                TaskBinding {
                    owner,
                    conversation_id: conversation_id.to_string(),
                    task_revision: 1,
                    scope_digest,
                    task_prompt: prompt.to_string(),
                },
            )
        };
        match result {
            Ok(_) => {
                let run = self.run_agent_tasks();
                self.invalidate_agent_snapshot();
                run
            }
            Err(error) => CommandOutcome::Failed(error.to_string()),
        }
    }

    /// Submit the board's draft fields with a generated stable task id.
    pub fn submit_agent_task_draft(&mut self) -> CommandOutcome {
        let prompt = self.agent_ui.draft_prompt.trim().to_string();
        let binding = if self.agent_ui.draft_binding.trim().is_empty() {
            self.agent_ui.draft_binding = self
                .agent_bindings()
                .keys()
                .next()
                .cloned()
                .unwrap_or_default();
            self.agent_ui.draft_binding.clone()
        } else {
            self.agent_ui.draft_binding.trim().to_string()
        };
        let project = self.agent_ui.draft_project.trim().to_string();
        let agent = self.agent_ui.draft_agent.trim().to_string();
        let conversation = if self.agent_ui.draft_conversation.trim().is_empty() {
            format!("conversation:{project}")
        } else {
            self.agent_ui.draft_conversation.trim().to_string()
        };
        let task_id = format!("agent-task-{}", chrono::Local::now().timestamp_millis());
        let outcome = self.submit_agent_task(
            &project,
            &task_id,
            &project,
            &agent,
            &binding,
            &conversation,
            &prompt,
        );
        if outcome.is_ok() {
            self.agent_ui.draft_prompt.clear();
        }
        outcome
    }

    pub fn pause_agent_task(&mut self, workload_id: &str, task_id: &str) -> CommandOutcome {
        let result = self.build_agent_scheduler().and_then(|scheduler| {
            scheduler
                .pause_task(workload_id, task_id)
                .map_err(|e| e.to_string())
        });
        self.after_agent_action(result)
    }

    pub fn resume_agent_task(&mut self, workload_id: &str, task_id: &str) -> CommandOutcome {
        let result = self.build_agent_scheduler().and_then(|scheduler| {
            scheduler
                .resume_task(workload_id, task_id)
                .map_err(|e| e.to_string())
        });
        self.after_agent_action(result)
    }

    pub fn cancel_agent_task(&mut self, workload_id: &str, task_id: &str) -> CommandOutcome {
        let result = self.build_agent_scheduler().and_then(|scheduler| {
            scheduler
                .cancel_task(workload_id, task_id)
                .map_err(|e| e.to_string())
        });
        self.after_agent_action(result)
    }

    pub fn set_agent_task_priority(
        &mut self,
        workload_id: &str,
        task_id: &str,
        priority: i64,
    ) -> CommandOutcome {
        let result = self.build_agent_scheduler().and_then(|scheduler| {
            scheduler
                .set_priority(workload_id, task_id, priority)
                .map_err(|e| e.to_string())
        });
        self.after_agent_action(result)
    }

    pub fn revise_agent_task(
        &mut self,
        workload_id: &str,
        task_id: &str,
        new_prompt: &str,
    ) -> CommandOutcome {
        let revised = self.build_agent_scheduler().and_then(|scheduler| {
            scheduler
                .revise_task(workload_id, task_id, new_prompt)
                .map_err(|e| e.to_string())
        });
        match revised {
            Ok(_) => {
                let run = self.run_agent_tasks();
                self.invalidate_agent_snapshot();
                run
            }
            Err(error) => CommandOutcome::Failed(error),
        }
    }

    fn after_agent_action(&mut self, result: Result<AgentTaskRecord, String>) -> CommandOutcome {
        match result {
            Ok(_) => {
                let run = self.run_agent_tasks();
                self.invalidate_agent_snapshot();
                run
            }
            Err(error) => CommandOutcome::Failed(error),
        }
    }
}

fn task_order(state: AgentTaskState) -> u8 {
    match state {
        AgentTaskState::Ready => 0,
        AgentTaskState::Waiting => 1,
        AgentTaskState::Paused => 2,
        AgentTaskState::OutcomeUnknown => 3,
        AgentTaskState::Completed => 4,
        AgentTaskState::Failed => 5,
        AgentTaskState::Cancelled => 6,
    }
}

fn waiting_for(task: &AgentTaskRecord, workload: &rc_core::workload::Workload) -> Option<String> {
    if !task.wait_targets.is_empty() {
        return Some(format!(
            "agents: {}",
            task.wait_targets
                .iter()
                .map(|(workload_id, task_id)| format!("{workload_id}/{task_id}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let wait_id = task.wait_id.as_ref()?;
    let wait = workload.waits.iter().find(|wait| &wait.id == wait_id)?;
    Some(match &wait.kind {
        WaitKind::Event { key } => {
            if let Some(request_id) = key.strip_prefix("inbox:") {
                workload
                    .inbox_requests
                    .iter()
                    .find(|request| request.id == request_id)
                    .map(|request| format!("user: {}", request.prompt))
                    .unwrap_or_else(|| format!("event: {key}"))
            } else {
                format!("event: {key}")
            }
        }
        WaitKind::Delay { due_at } => format!("timer until {due_at}"),
        WaitKind::WaitUntil { at } => format!("until {at}"),
        WaitKind::Process { pid, .. } => format!("process {pid}"),
        WaitKind::File { path, present } => format!(
            "file {} ({})",
            path,
            if *present { "present" } else { "absent" }
        ),
        WaitKind::Agent {
            workload_id,
            task_id,
        } => format!("agent {workload_id}/{task_id}"),
        WaitKind::All { children } => format!("all of {} waits", children.len()),
        WaitKind::Any { children } => format!("any of {} waits", children.len()),
        WaitKind::Quorum { children, required } => {
            format!("{required} of {} waits", children.len())
        }
        WaitKind::ContinueWith { wait_id, .. } => format!("after wait {wait_id}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Dialog, Model};
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
    use rc_core::providers::{ProviderConnection, ResolvedModel};
    use rc_llm::{ChatReply, ChatRequest, LlmError};
    use std::collections::VecDeque;

    struct ScriptedBackend {
        replies: Mutex<VecDeque<String>>,
        calls: Mutex<Vec<(String, String)>>,
    }

    impl ScriptedBackend {
        fn new(replies: Vec<&str>) -> Self {
            Self {
                replies: Mutex::new(replies.into_iter().map(str::to_string).collect()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<(String, String)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl rc_runtime::Backend for ScriptedBackend {
        fn chat(
            &self,
            _resolved: &ResolvedModel,
            request: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            let user = request
                .messages
                .last()
                .map(|message| message.content.clone())
                .unwrap_or_default();
            self.calls.lock().unwrap().push((
                request
                    .messages
                    .last()
                    .map(|message| message.content.clone())
                    .unwrap_or_default(),
                user,
            ));
            let content = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| LlmError::new("no scripted scheduler reply"))?;
            Ok(ChatReply {
                content,
                model: "tiny:1b".into(),
                done_reason: Some("stop".into()),
                prompt_tokens: Some(3),
                answer_tokens: Some(2),
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    fn catalogue() -> ModelCatalog {
        ModelCatalog {
            connections: vec![ProviderConnection::new("local", "http://127.0.0.1:11434")],
            models: vec![ModelProfile {
                id: "tiny".into(),
                connection_id: "local".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                context_tokens: Some(8_192),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            }],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: vec!["tiny".into()],
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        }
    }

    fn model(fixture: &std::path::Path, backend: Arc<ScriptedBackend>) -> Model {
        let mut settings = Settings::default();
        settings.agent.model_catalog = catalogue();
        settings.agent.allow_remote_models = false;
        let home = tempfile::tempdir().unwrap();
        let mut model = Model::for_test(
            settings,
            Location::local(fixture),
            Location::local(home.path()),
        );
        model.config_dir_override = Some(fixture.to_path_buf());
        model.ai_backend = Some(backend);
        model
    }

    const ASK_BRANCH: &str = r#"{"action":"ask","context":"A-CONTEXT|ASKED","ask":{"kind":"question","prompt":"Which branch should I use?","description":"Please answer.","expected":{"kind":"text"},"dedupe_key":"q1"}}"#;

    #[test]
    fn scenario_a_answer_reaches_scheduler_context_and_task_completes() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(ScriptedBackend::new(vec![
            ASK_BRANCH,
            r#"{"action":"complete","context":"A-CONTEXT|DONE","result":"RESULT-A"}"#,
        ]));
        let mut model = model(dir.path(), backend.clone());
        let outcome = model.submit_agent_task(
            "project-a",
            "task-a",
            "A",
            "agent-a",
            "tiny",
            "conv-a",
            "Find the right branch",
        );
        assert_eq!(outcome, CommandOutcome::Ok);
        assert_eq!(backend.calls().len(), 1);
        let snapshot = model.agent_snapshot();
        assert_eq!(snapshot.tasks.len(), 1);
        assert_eq!(snapshot.tasks[0].task.state, AgentTaskState::Waiting);
        assert!(
            snapshot.tasks[0]
                .waiting_for
                .as_deref()
                .unwrap()
                .contains("Which branch should I use?")
        );
        assert_eq!(snapshot.pending_inbox, 1);
        let request = snapshot.inbox[0].clone();
        assert_eq!(request.conversation_id, "conv-a");
        assert_eq!(
            request.owner,
            crate::model::github_connections::profile_owner()
        );
        assert_eq!(model.open_next_agent_inbox(), CommandOutcome::Ok);
        assert!(matches!(model.dialogs.last(), Some(Dialog::AgentInbox(_))));
        assert_eq!(
            model.answer_agent_inbox(
                "project-a",
                &request.id,
                "feature/agent-inbox",
                request.task_revision,
                &request.scope_digest,
            ),
            CommandOutcome::Ok
        );
        let calls = backend.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].1.contains(&format!("USER_REPLY[{}]", request.id)));
        assert!(calls[1].1.contains("feature/agent-inbox"));
        let snapshot = model.agent_snapshot();
        assert_eq!(snapshot.tasks[0].task.state, AgentTaskState::Completed);
        assert_eq!(snapshot.tasks[0].task.result.as_deref(), Some("RESULT-A"));
        assert_eq!(snapshot.pending_inbox, 0);
        // Duplicate answer is refused and never repeats the provider step.
        assert!(matches!(
            model.answer_agent_inbox(
                "project-a",
                &request.id,
                "feature/agent-inbox",
                request.task_revision,
                &request.scope_digest,
            ),
            CommandOutcome::Failed(_)
        ));
        assert_eq!(backend.calls().len(), 2);
    }

    #[test]
    fn scenario_b_waiting_task_releases_slot_for_another_project() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(ScriptedBackend::new(vec![
            ASK_BRANCH,
            r#"{"action":"complete","context":"B-DONE","result":"RESULT-B"}"#,
            r#"{"action":"complete","context":"A-DONE","result":"RESULT-A"}"#,
        ]));
        let mut model = model(dir.path(), backend.clone());
        model.submit_agent_task(
            "project-a",
            "task-a",
            "A",
            "agent-a",
            "tiny",
            "conv-a",
            "Ask A",
        );
        model.submit_agent_task(
            "project-b",
            "task-b",
            "B",
            "agent-b",
            "tiny",
            "conv-b",
            "Do B",
        );
        let snapshot = model.agent_snapshot();
        let b = snapshot
            .tasks
            .iter()
            .find(|row| row.task.task_id == "task-b")
            .unwrap();
        assert_eq!(b.task.state, AgentTaskState::Completed);
        assert_eq!(b.task.result.as_deref(), Some("RESULT-B"));
        let calls = backend.calls();
        assert_eq!(
            calls.len(),
            2,
            "B runs while A waits; no model call for waiting A"
        );
        assert!(calls[1].1.contains("Do B"));
        let request = snapshot.inbox[0].clone();
        model.answer_agent_inbox(
            "project-a",
            &request.id,
            "branch-b",
            request.task_revision,
            &request.scope_digest,
        );
        let calls = backend.calls();
        assert_eq!(calls.len(), 3);
        assert!(calls[2].1.contains("USER_REPLY") && calls[2].1.contains("branch-b"));
        let snapshot = model.agent_snapshot();
        let a = snapshot
            .tasks
            .iter()
            .find(|row| row.task.task_id == "task-a")
            .unwrap();
        assert_eq!(a.task.state, AgentTaskState::Completed);
    }

    #[test]
    fn scenario_c_restart_keeps_question_and_resumes_without_duplicate_work() {
        let dir = tempfile::tempdir().unwrap();
        let first_backend = Arc::new(ScriptedBackend::new(vec![ASK_BRANCH]));
        let mut first = model(dir.path(), first_backend);
        first.submit_agent_task(
            "project-a",
            "task-a",
            "A",
            "agent-a",
            "tiny",
            "conv-a",
            "Ask A",
        );
        let request = first.agent_snapshot().inbox[0].clone();
        drop(first);
        let second_backend = Arc::new(ScriptedBackend::new(vec![
            r#"{"action":"complete","context":"A-RESTARTED","result":"RESULT-RESTART"}"#,
        ]));
        let mut restarted = model(dir.path(), second_backend.clone());
        let snapshot = restarted.agent_snapshot();
        assert_eq!(snapshot.pending_inbox, 1);
        assert_eq!(snapshot.inbox[0].id, request.id);
        assert_eq!(restarted.open_next_agent_inbox(), CommandOutcome::Ok);
        assert_eq!(
            restarted.answer_agent_inbox(
                "project-a",
                &request.id,
                "feature/restart",
                request.task_revision,
                &request.scope_digest,
            ),
            CommandOutcome::Ok
        );
        assert_eq!(second_backend.calls().len(), 1);
        assert!(second_backend.calls()[0].1.contains("feature/restart"));
        let task = restarted.agent_snapshot().tasks[0].task.clone();
        assert_eq!(task.state, AgentTaskState::Completed);
        assert_eq!(task.result.as_deref(), Some("RESULT-RESTART"));
        // A second restart does not repeat anything.
        drop(restarted);
        let third_backend = Arc::new(ScriptedBackend::new(vec![]));
        let mut third = model(dir.path(), third_backend.clone());
        assert_eq!(third.agent_snapshot().pending_inbox, 0);
        third.run_agent_tasks();
        assert_eq!(third_backend.calls().len(), 0);
    }

    #[test]
    fn scenario_d_revised_assignment_invalidates_stale_answer() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(ScriptedBackend::new(vec![
            r#"{"action":"ask","context":"OLD","ask":{"kind":"approval","prompt":"Publish release?","expected":{"kind":"confirmation"},"dedupe_key":"q1"}}"#,
            r#"{"action":"complete","context":"NEW-DONE","result":"REVISED-RESULT"}"#,
        ]));
        let mut model = model(dir.path(), backend.clone());
        model.submit_agent_task(
            "project-a",
            "task-a",
            "A",
            "agent-a",
            "tiny",
            "conv-a",
            "Publish release",
        );
        let request = model.agent_snapshot().inbox[0].clone();
        assert_eq!(
            model.revise_agent_task("project-a", "task-a", "Draft release notes only"),
            CommandOutcome::Ok
        );
        let snapshot = model.agent_snapshot();
        assert_eq!(
            snapshot.inbox[0].status,
            rc_core::workload::InboxRequestStatus::Invalidated
        );
        assert_eq!(snapshot.tasks[0].task.task_revision, 2);
        assert_eq!(snapshot.tasks[0].task.state, AgentTaskState::Completed);
        let calls = backend.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].1.contains("Draft release notes only"));
        assert!(!calls[1].1.contains("Publish release"));
        // Answering the stale dialog snapshot cannot approve anything or call the provider.
        assert!(matches!(
            model.answer_agent_inbox(
                "project-a",
                &request.id,
                "ano",
                request.task_revision,
                &request.scope_digest,
            ),
            CommandOutcome::Failed(_)
        ));
        assert_eq!(backend.calls().len(), 2);
    }

    #[test]
    fn scenario_e_foreign_owner_and_removed_binding_cannot_view_or_resume() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(ScriptedBackend::new(vec![ASK_BRANCH]));
        let mut model = model(dir.path(), backend.clone());
        model.submit_agent_task(
            "project-a",
            "task-a",
            "A",
            "agent-a",
            "tiny",
            "conv-a",
            "Ask A",
        );
        let request = model.agent_snapshot().inbox[0].clone();
        // Foreign owner cannot see the request in this profile's snapshot/UI bridge.
        let journal = Journal::in_profile(dir.path());
        let inbox =
            rc_runtime::agent_inbox::AgentInbox::new(journal.clone(), Arc::new(now_seconds));
        let foreign = inbox.list("intruder", "project-a").unwrap();
        assert!(foreign.is_empty());
        assert!(
            inbox
                .answer_natural("intruder", "project-a", &request.id, "ano", 1, "x")
                .is_err()
        );
        // Remove the provider binding while the task waits; answering cannot resume it.
        model.settings.agent.model_catalog.models.clear();
        model.answer_agent_inbox(
            "project-a",
            &request.id,
            "feature/x",
            request.task_revision,
            &request.scope_digest,
        );
        assert_eq!(
            backend.calls().len(),
            1,
            "no provider call after binding removal"
        );
        let task = model.agent_snapshot().tasks[0].task.clone();
        assert_eq!(task.state, AgentTaskState::Failed);
        assert_eq!(task.error.as_deref(), Some("provider_binding_unavailable"));
    }

    #[test]
    fn scenario_f_snapshots_cache_reads_and_refresh_on_external_change_and_profile() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(ScriptedBackend::new(vec![]));
        let mut model = model(dir.path(), backend);
        model.agent_ui.ttl = Duration::from_secs(60);
        let _ = model.agent_snapshot();
        let reads = model.agent_snapshot_reads();
        assert_eq!(reads, 1);
        for _ in 0..20 {
            let _ = model.agent_snapshot();
            assert_eq!(model.agent_inbox_pending_count(), 0);
            assert_eq!(model.agent_snapshot_reads(), reads);
        }
        // Another process writes a task; cached snapshot stays stable until refresh.
        let journal = Journal::in_profile(dir.path());
        let scheduler = AgentScheduler::new(
            journal,
            Arc::new(now_seconds),
            Arc::new(DummyProvider),
            BTreeMap::new(),
            "other-process",
        );
        scheduler
            .submit_task(
                "external",
                "ext-task",
                "external-agent",
                "EXT",
                "none",
                1,
                "CTX",
            )
            .unwrap();
        let _ = model.agent_snapshot();
        assert_eq!(model.agent_snapshot_reads(), reads);
        model.agent_ui.ttl = Duration::ZERO;
        let snapshot = model.agent_snapshot();
        assert_eq!(model.agent_snapshot_reads(), reads + 1);
        assert!(
            snapshot
                .tasks
                .iter()
                .any(|row| row.task.task_id == "ext-task")
        );
        // Profile source change invalidates immediately even with a long TTL.
        model.agent_ui.ttl = Duration::from_secs(60);
        model.config_dir_override = Some(dir.path().join("other-profile"));
        std::fs::create_dir_all(dir.path().join("other-profile")).unwrap();
        let _ = model.agent_snapshot();
        assert_eq!(model.agent_snapshot_reads(), reads + 2);
    }

    #[test]
    fn scenario_f_board_render_reuses_snapshot_with_many_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(ScriptedBackend::new(vec![]));
        let mut model = model(dir.path(), backend);
        model.agent_ui.ttl = Duration::from_secs(60);
        let journal = Journal::in_profile(dir.path());
        let scheduler = AgentScheduler::new(
            journal,
            Arc::new(now_seconds),
            Arc::new(DummyProvider),
            BTreeMap::new(),
            "bulk",
        );
        for index in 0..120 {
            scheduler
                .submit_task(
                    "bulk",
                    &format!("task-{index:03}"),
                    "bulk-agent",
                    "BULK",
                    "none",
                    1,
                    "CTX",
                )
                .unwrap();
        }
        let palette = crate::theme::Palette::for_model(&model);
        let ctx = egui::Context::default();
        let render = |model: &mut Model| {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                crate::ui::workload_view::embedded(ui, model, &palette);
            });
            output.textures_delta.clear();
        };
        render(&mut model);
        let reads = model.agent_snapshot_reads();
        assert_eq!(reads, 1);
        for _ in 0..10 {
            render(&mut model);
            assert_eq!(
                model.agent_snapshot_reads(),
                reads,
                "repeated rendering must not reread the workload journal"
            );
        }
        // External change is picked up when the TTL expires, never silently lost.
        scheduler
            .submit_task("bulk", "task-extra", "bulk-agent", "BULK", "none", 1, "CTX")
            .unwrap();
        model.agent_ui.ttl = Duration::ZERO;
        render(&mut model);
        assert_eq!(model.agent_snapshot_reads(), reads + 1);
        assert!(
            model
                .agent_snapshot()
                .tasks
                .iter()
                .any(|row| row.task.task_id == "task-extra")
        );
    }

    struct DummyProvider;
    impl rc_runtime::agent_scheduler::SchedulerProvider for DummyProvider {
        fn run(
            &self,
            _task: &rc_runtime::agent_scheduler::TaskView,
            _binding: &ModelBinding,
        ) -> Result<rc_runtime::agent_scheduler::ProviderReply, String> {
            Err("unused".into())
        }
    }
}
