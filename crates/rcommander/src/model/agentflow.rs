//! Live desktop Agent Task Board and workflow loop over `AgentScheduler`.
//!
//! The UI renders cached snapshots; disk scans happen only when the snapshot is stale,
//! invalidated after a local action, or the owner/profile changed. Provider calls still
//! use the shared catalogue, quota ledger and `LlmBackend` (or an injected test backend).

use super::{CommandOutcome, Model};
use rc_core::workload::{AgentTaskRecord, AgentTaskState, InboxRequestRecord, Journal, WaitKind};
use rc_llm::StreamControl;
use rc_runtime::agent_provider::DispatchSchedulerProvider;
use rc_runtime::agent_scheduler::{AgentScheduler, ModelBinding, TaskBinding};
use rc_runtime::generation_telemetry::GenerationStats;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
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

/// Live telemetry for the provider step currently running on the worker.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveTaskTelemetry {
    pub workload_id: String,
    pub task_id: String,
    pub phase_code: &'static str,
    pub stats: GenerationStats,
    pub partial_chars: usize,
    pub partial_preview: String,
}

/// One background scheduler round. The UI polls it without blocking.
pub struct AgentJob {
    receiver: Receiver<Result<Vec<rc_runtime::agent_scheduler::SchedulerEvent>, String>>,
    stop: Arc<AtomicBool>,
    control: Arc<StreamControl>,
    live: Arc<Mutex<Option<LiveTaskTelemetry>>>,
    pub started_at: Instant,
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
    last_browser_wake: Option<Instant>,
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
            last_browser_wake: None,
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

    /// Explicit SOUL prompt for desktop chat: owner+chat selection, else explicit personal
    /// default. Returns None when the owner has configured nothing (migration-safe).
    pub(crate) fn effective_soul_prompt_explicit(&self) -> Option<String> {
        let owner = super::github_connections::profile_owner();
        let store = rc_core::agent_soul::AgentSoulStore::for_profile(self.config_dir()).ok()?;
        store
            .resolve_explicit(&owner, rc_core::agent_soul::CHAT_AGENT_ID)
            .map(|profile| profile.render(false))
    }

    /// Effective SOUL prompt for an owner + agent bound to this profile. The store is
    /// independent of provider/model and never changes permissions or tool policy.
    fn effective_soul_prompt(&self, owner: &str, agent: &str) -> String {
        match rc_core::agent_soul::AgentSoulStore::for_profile(self.config_dir()) {
            Ok(store) => store.resolve(owner, agent).render(false),
            Err(_) => rc_core::agent_soul::SoulProfile::factory().render(false),
        }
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
        let regeneration = Arc::new(
            rc_runtime::context_regeneration::ContextRegenerationService::new(
                self.config_dir(),
                rc_runtime::context_regeneration::RegenerationConfig::default(),
            ),
        );
        Ok(AgentScheduler::new(
            Journal::in_profile(&self.config_dir()),
            clock,
            Arc::new(provider),
            self.agent_bindings(),
            "rcommander-desktop",
        )
        .with_browser(self.scheduler_browser()?)
        .with_regeneration(regeneration))
    }

    /// Owner-invoked regeneration of one task's working context; verified handoff or no change.
    pub fn regenerate_agent_context(&mut self, workload_id: &str, task_id: &str) -> CommandOutcome {
        let scheduler = match self.build_agent_scheduler() {
            Ok(scheduler) => scheduler,
            Err(error) => return CommandOutcome::Failed(error),
        };
        match scheduler.regenerate_task_context(
            workload_id,
            task_id,
            rc_runtime::context_regeneration::RegenerationTrigger::OwnerManual,
            "owner_requested",
        ) {
            Ok(_) => {
                let notice = self.t("agent.notice.context_regenerated");
                self.report(notice);
                self.invalidate_agent_snapshot();
                CommandOutcome::Ok
            }
            Err(error) => {
                let message = error.to_string();
                self.report_error(message.clone());
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Start one background scheduler round; returns immediately even on a slow provider.
    pub fn run_agent_tasks(&mut self) -> CommandOutcome {
        if self.agent_shutting_down {
            return CommandOutcome::Ok;
        }
        if self.agent_job.is_some() {
            return CommandOutcome::Ok;
        }
        let scheduler = match self.build_agent_scheduler() {
            Ok(scheduler) => scheduler,
            Err(error) => return CommandOutcome::Failed(error),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let control = Arc::new(StreamControl::default());
        let thread_control = control.clone();
        let live = Arc::new(Mutex::new(None::<LiveTaskTelemetry>));
        let thread_live = live.clone();
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rc-agent-scheduler".into())
            .spawn(move || {
                let result = scheduler
                    .run_round_streaming(
                        move || thread_stop.load(Ordering::Acquire),
                        &thread_control,
                        &mut |workload_id, task_id, progress| {
                            if let Ok(mut slot) = thread_live.lock() {
                                *slot = Some(LiveTaskTelemetry {
                                    workload_id: workload_id.to_string(),
                                    task_id: task_id.to_string(),
                                    phase_code: progress.phase_code,
                                    stats: progress.stats,
                                    partial_chars: progress.partial_chars,
                                    partial_preview: progress.partial_preview,
                                });
                            }
                        },
                    )
                    .map_err(|error| error.to_string());
                let _ = sender.send(result);
            });
        match spawned {
            Ok(_) => {
                self.agent_job = Some(AgentJob {
                    receiver,
                    stop,
                    control,
                    live,
                    started_at: Instant::now(),
                });
                self.invalidate_agent_snapshot();
                CommandOutcome::Ok
            }
            Err(error) => CommandOutcome::Failed(error.to_string()),
        }
    }

    /// True while the shared scheduler browser service owns a live session. The desktop polls
    /// this to keep repainting and to wake the scheduler after an asynchronous browser operation.
    pub fn scheduler_browser_active(&self) -> bool {
        self.scheduler_browser_service()
            .is_some_and(|service| service.active_sessions() > 0)
    }

    /// A browser action is an asynchronous wait: the scheduler round ends while Chrome works and
    /// a waiting task remains durable. Wake another round after a short throttle so a finished
    /// open/navigation event is delivered without requiring unrelated owner action.
    fn maybe_wake_scheduler_browser(&mut self) {
        if self.agent_job.is_some() || self.agent_shutting_down || !self.scheduler_browser_active()
        {
            return;
        }
        let has_waiting = self.agent_ui.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot
                .tasks
                .iter()
                .any(|row| row.task.state == AgentTaskState::Waiting)
        });
        if !has_waiting {
            return;
        }
        let now = Instant::now();
        if self
            .agent_ui
            .last_browser_wake
            .is_some_and(|at| now.duration_since(at) < Duration::from_millis(120))
        {
            return;
        }
        self.agent_ui.last_browser_wake = Some(now);
        let _ = self.run_agent_tasks();
    }

    /// Poll the background scheduler worker; true when it delivered a result.
    pub fn poll_agent_jobs(&mut self) -> bool {
        self.maybe_wake_scheduler_browser();
        let Some(job) = self.agent_job.as_ref() else {
            return false;
        };
        let user_stopped = job.stop.load(Ordering::Acquire);
        match job.receiver.try_recv() {
            Ok(Ok(events)) => {
                self.agent_job = None;
                self.invalidate_agent_snapshot();
                let context_regenerated = events.iter().any(|event| {
                    matches!(
                        event,
                        rc_runtime::agent_scheduler::SchedulerEvent::ContextRegenerated { .. }
                    )
                });
                if context_regenerated {
                    let notice = self.t("agent.notice.context_regenerated");
                    self.report(notice);
                }
                if !user_stopped && !self.agent_shutting_down {
                    // A task submitted while the worker was busy is durable and Ready;
                    // automatically start the next round so it is never stranded. An
                    // explicit Stop worker keeps it Ready until the next owner action.
                    let has_ready = self.agent_ui.snapshot.as_ref().is_some_and(|snapshot| {
                        snapshot
                            .tasks
                            .iter()
                            .any(|row| row.task.state == AgentTaskState::Ready)
                    });
                    if has_ready {
                        let _ = self.run_agent_tasks();
                    }
                }
                true
            }
            Ok(Err(error)) => {
                self.agent_job = None;
                self.invalidate_agent_snapshot();
                self.report_error(error);
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.agent_job = None;
                self.invalidate_agent_snapshot();
                self.report_error(self.t("agent.worker.error_disconnected"));
                true
            }
        }
    }

    pub fn agent_worker_running(&self) -> bool {
        self.agent_job.is_some()
    }

    /// Orderly application shutdown: stop scheduling, cancel the in-flight generation
    /// (checkpointing partial output as interrupted) and wait up to `timeout` for the
    /// worker to settle durable state. Returns true when no worker remains.
    pub fn shutdown_agent_worker(&mut self, timeout: Duration) -> bool {
        self.agent_shutting_down = true;
        let Some(job) = self.agent_job.take() else {
            return true;
        };
        job.stop.store(true, Ordering::Release);
        job.control.cancel();
        let deadline = Instant::now() + timeout;
        loop {
            match job.receiver.try_recv() {
                Ok(result) => {
                    if let Err(error) = result {
                        self.report_error(error);
                    }
                    self.invalidate_agent_snapshot();
                    return true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.invalidate_agent_snapshot();
                    return true;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if Instant::now() >= deadline {
                        self.agent_job = Some(job);
                        self.invalidate_agent_snapshot();
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    /// Ask the worker to stop at the next safe boundary (after a call in progress).
    pub fn stop_agent_worker(&mut self) {
        if let Some(job) = &self.agent_job {
            job.stop.store(true, Ordering::Release);
        }
    }

    /// Interrupt the provider generation in flight; partial output is checkpointed and
    /// the task pauses as interrupted instead of failing or retrying.
    pub fn interrupt_agent_generation(&mut self) {
        if let Some(job) = &self.agent_job {
            job.control.cancel();
        }
    }

    /// Live telemetry of the currently running provider step for one task, if any.
    pub fn agent_live_telemetry(
        &self,
        workload_id: &str,
        task_id: &str,
    ) -> Option<LiveTaskTelemetry> {
        let job = self.agent_job.as_ref()?;
        let live = job.live.lock().ok()?.clone()?;
        (live.workload_id == workload_id && live.task_id == task_id).then_some(live)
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
        let soul_prompt = self.effective_soul_prompt(&owner, agent_id);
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
                    soul_prompt,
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

    #[test]
    fn scheduler_reuses_browser_only_inside_one_profile() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let backend = Arc::new(ScriptedBackend::new(vec![]));
        let mut model = model(first.path(), backend);
        model.build_agent_scheduler().unwrap();
        let service = model.scheduler_browser().unwrap();
        model.build_agent_scheduler().unwrap();
        assert!(Arc::ptr_eq(&service, &model.scheduler_browser().unwrap()));
        model.config_dir_override = Some(second.path().to_path_buf());
        assert!(!Arc::ptr_eq(&service, &model.scheduler_browser().unwrap()));
        assert!(model.shutdown_browser_workers(Duration::from_secs(1)));
    }

    fn wait_agent(model: &mut Model) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            model.poll_agent_jobs();
            if !model.agent_worker_running() {
                break;
            }
            assert!(Instant::now() < deadline, "agent worker did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
        model.poll_agent_jobs();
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
        wait_agent(&mut model);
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
        wait_agent(&mut model);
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
        wait_agent(&mut model);
        model.submit_agent_task(
            "project-b",
            "task-b",
            "B",
            "agent-b",
            "tiny",
            "conv-b",
            "Do B",
        );
        wait_agent(&mut model);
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
        wait_agent(&mut model);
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
        wait_agent(&mut first);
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
        wait_agent(&mut restarted);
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
        wait_agent(&mut third);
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
        wait_agent(&mut model);
        let request = model.agent_snapshot().inbox[0].clone();
        assert_eq!(
            model.revise_agent_task("project-a", "task-a", "Draft release notes only"),
            CommandOutcome::Ok
        );
        wait_agent(&mut model);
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
        wait_agent(&mut model);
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
        wait_agent(&mut model);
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
                crate::ui::workload_view::embedded(ui, model, &palette, crate::model::Side::Left);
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

    struct SlowBackend {
        delay: Duration,
        content: String,
        calls: Mutex<usize>,
    }

    impl rc_runtime::Backend for SlowBackend {
        fn chat(
            &self,
            _resolved: &ResolvedModel,
            _request: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            *self.calls.lock().unwrap() += 1;
            std::thread::sleep(self.delay);
            Ok(ChatReply {
                content: self.content.clone(),
                model: "tiny:1b".into(),
                done_reason: Some("stop".into()),
                prompt_tokens: Some(10),
                answer_tokens: Some(5),
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    #[test]
    fn blocking_provider_does_not_block_desktop_actions_and_records_telemetry() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(SlowBackend {
            delay: Duration::from_millis(350),
            content: r#"{"action":"wait","context":"WAIT-CTX","wait":{"kind":"event","key":"ci:1","deadline":9999999999}}"#.into(),
            calls: Mutex::new(0),
        });
        let mut model = model(dir.path(), Arc::new(ScriptedBackend::new(vec![])));
        model.ai_backend = Some(backend.clone());
        let started = Instant::now();
        let outcome = model.submit_agent_task(
            "project-a",
            "task-a",
            "A",
            "agent-a",
            "tiny",
            "conv-a",
            "Long task",
        );
        let action_elapsed = started.elapsed();
        assert_eq!(outcome, CommandOutcome::Ok);
        assert!(
            action_elapsed < Duration::from_millis(200),
            "submit returned after {action_elapsed:?}, not blocked by provider"
        );
        assert!(model.agent_worker_running());
        let snapshot_started = Instant::now();
        let _ = model.agent_snapshot();
        assert!(
            snapshot_started.elapsed() < Duration::from_millis(100),
            "snapshot/render must not wait for the worker"
        );
        wait_agent(&mut model);
        assert_eq!(*backend.calls.lock().unwrap(), 1);
        let task = model.agent_snapshot().tasks[0].task.clone();
        assert_eq!(task.state, AgentTaskState::Waiting);
        // Time before the first generated content is wait time, not generation speed.
        assert!(task.waiting_ms >= 250, "waiting_ms={}", task.waiting_ms);
        assert!(task.active_ms >= 1, "active_ms={}", task.active_ms);
        assert!(task.speed_basis_points.unwrap_or(0) > 0);
        assert!(task.waiting_since.is_some());
        assert!(task.started_at.is_some());
    }

    #[test]
    fn stop_worker_finishes_current_step_and_does_not_start_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(SlowBackend {
            delay: Duration::from_millis(180),
            content: r#"{"action":"complete","context":"DONE","result":"OK"}"#.into(),
            calls: Mutex::new(0),
        });
        let mut model = model(dir.path(), Arc::new(ScriptedBackend::new(vec![])));
        model.ai_backend = Some(backend.clone());
        // Queue two ready tasks directly in the ledger; start one background round.
        {
            let scheduler = model.build_agent_scheduler().unwrap();
            scheduler
                .submit_task("project-a", "task-1", "agent", "A", "tiny", 10, "ONE")
                .unwrap();
            scheduler
                .submit_task("project-b", "task-2", "agent", "B", "tiny", 1, "TWO")
                .unwrap();
        }
        model.run_agent_tasks();
        // Wait until the first provider call really started, then ask to stop at the
        // safe boundary (so a slow thread spawn cannot make the stop flag win the race).
        let deadline = Instant::now() + Duration::from_secs(5);
        while *backend.calls.lock().unwrap() == 0 && Instant::now() < deadline {
            model.poll_agent_jobs();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*backend.calls.lock().unwrap(), 1);
        model.stop_agent_worker();
        wait_agent(&mut model);
        assert_eq!(
            *backend.calls.lock().unwrap(),
            1,
            "stop flag prevents the second provider step"
        );
        let snapshot = model.agent_snapshot();
        let one = snapshot
            .tasks
            .iter()
            .find(|row| row.task.task_id == "task-1")
            .unwrap();
        let two = snapshot
            .tasks
            .iter()
            .find(|row| row.task.task_id == "task-2")
            .unwrap();
        assert_eq!(one.task.state, AgentTaskState::Completed);
        assert_eq!(
            two.task.state,
            AgentTaskState::Ready,
            "queued work is preserved"
        );
    }

    struct ShutdownThenCompleteBackend {
        calls: Mutex<usize>,
    }

    impl rc_runtime::Backend for ShutdownThenCompleteBackend {
        fn chat(
            &self,
            _resolved: &ResolvedModel,
            _request: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            Err(LlmError::new("streaming-only test backend"))
        }

        fn chat_stream(
            &self,
            _resolved: &ResolvedModel,
            _request: &ChatRequest,
            control: &StreamControl,
            on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
        ) -> Result<ChatReply, LlmError> {
            let call = {
                let mut calls = self.calls.lock().unwrap();
                *calls += 1;
                *calls
            };
            if call == 1 {
                on_event(rc_llm::StreamEvent::Text("saved partial progress"));
                for _ in 0..200 {
                    if control.is_cancelled() {
                        return Err(LlmError::new("request cancelled"));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                return Err(LlmError::new("request cancelled"));
            }
            let content =
                r#"{"action":"complete","context":"RESUMED-CONTEXT","result":"AFTER-RESTART"}"#;
            on_event(rc_llm::StreamEvent::Text(content));
            Ok(ChatReply {
                content: content.into(),
                model: "tiny:1b".into(),
                done_reason: Some("stop".into()),
                prompt_tokens: Some(8),
                answer_tokens: Some(9),
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    #[test]
    fn orderly_shutdown_drains_generation_and_restart_resumes_without_duplicate_work() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(ShutdownThenCompleteBackend {
            calls: Mutex::new(0),
        });
        let mut first = model(dir.path(), Arc::new(ScriptedBackend::new(vec![])));
        first.ai_backend = Some(backend.clone());
        first.submit_agent_task(
            "project-a",
            "task-a",
            "A",
            "agent-a",
            "tiny",
            "conv-a",
            "Work then quit",
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            first.poll_agent_jobs();
            if first
                .agent_live_telemetry("project-a", "task-a")
                .is_some_and(|live| live.partial_chars > 0)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(first.shutdown_agent_worker(Duration::from_secs(3)));
        let task = first.agent_snapshot().tasks[0].task.clone();
        assert_eq!(task.state, AgentTaskState::Paused);
        assert_eq!(task.error.as_deref(), Some("interrupted"));
        assert!(task.context.contains("saved partial progress"));
        assert_eq!(*backend.calls.lock().unwrap(), 1);
        assert!(!first.agent_worker_running());

        // Simulate application restart over the same profile/journal.
        let mut restarted = model(dir.path(), Arc::new(ScriptedBackend::new(vec![])));
        restarted.ai_backend = Some(backend.clone());
        let task = restarted.agent_snapshot().tasks[0].task.clone();
        assert_eq!(task.state, AgentTaskState::Paused);
        assert!(task.context.contains("saved partial progress"));
        assert_eq!(
            *backend.calls.lock().unwrap(),
            1,
            "restart must not automatically repeat the interrupted provider call"
        );
        let outcome = restarted.resume_agent_task("project-a", "task-a");
        assert_eq!(outcome, CommandOutcome::Ok);
        wait_agent(&mut restarted);
        let task = restarted.agent_snapshot().tasks[0].task.clone();
        assert_eq!(task.state, AgentTaskState::Completed);
        assert_eq!(task.result.as_deref(), Some("AFTER-RESTART"));
        assert_eq!(*backend.calls.lock().unwrap(), 2);
    }

    struct StreamingBackend {
        pre_delay: Duration,
        chunks: Vec<String>,
        content: String,
        calls: Mutex<usize>,
        block_after_partial: bool,
    }

    impl rc_runtime::Backend for StreamingBackend {
        fn chat(
            &self,
            _resolved: &ResolvedModel,
            _request: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            Err(LlmError::new("streaming-only test backend"))
        }

        fn chat_stream(
            &self,
            _resolved: &ResolvedModel,
            _request: &ChatRequest,
            control: &StreamControl,
            on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
        ) -> Result<ChatReply, LlmError> {
            *self.calls.lock().unwrap() += 1;
            if !self.pre_delay.is_zero() {
                std::thread::sleep(self.pre_delay);
            }
            for chunk in &self.chunks {
                if control.is_cancelled() {
                    return Err(LlmError::new("request cancelled"));
                }
                std::thread::sleep(Duration::from_millis(70));
                on_event(rc_llm::StreamEvent::Text(chunk));
                if self.block_after_partial {
                    for _ in 0..100 {
                        if control.is_cancelled() {
                            return Err(LlmError::new("request cancelled"));
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    return Err(LlmError::new("request cancelled"));
                }
            }
            if control.is_cancelled() {
                return Err(LlmError::new("request cancelled"));
            }
            let generation = Duration::from_millis(70 * self.chunks.len().max(1) as u64);
            on_event(rc_llm::StreamEvent::Metrics(rc_llm::GenerationMetrics {
                generation_duration: Some(generation),
                ..Default::default()
            }));
            Ok(ChatReply {
                content: self.content.clone(),
                model: "tiny:1b".into(),
                done_reason: Some("stop".into()),
                prompt_tokens: Some(10),
                answer_tokens: Some(20),
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    #[test]
    fn streaming_backend_reports_live_speed_phase_and_excludes_pre_content_wait() {
        let dir = tempfile::tempdir().unwrap();
        let content = r#"{"action":"complete","context":"STREAM-DONE","result":"STREAM-RESULT"}"#;
        let backend = Arc::new(StreamingBackend {
            pre_delay: Duration::from_millis(160),
            chunks: vec![
                r#"{"action":"#.into(),
                r#""complete","context":"STREAM-DONE""#.into(),
                r#","result":"STREAM-RESULT"}"#.into(),
            ],
            content: content.into(),
            calls: Mutex::new(0),
            block_after_partial: false,
        });
        let mut model = model(dir.path(), Arc::new(ScriptedBackend::new(vec![])));
        model.ai_backend = Some(backend.clone());
        model.submit_agent_task(
            "project-a",
            "task-a",
            "A",
            "agent-a",
            "tiny",
            "conv-a",
            "Stream it",
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_live = false;
        while Instant::now() < deadline {
            model.poll_agent_jobs();
            if let Some(live) = model.agent_live_telemetry("project-a", "task-a")
                && live.partial_chars > 0
                && live.stats.rate.is_some()
            {
                saw_live = true;
                assert!(!live.partial_preview.is_empty());
                assert!(
                    live.phase_code.contains("generating") || live.phase_code.contains("stream"),
                    "phase={}",
                    live.phase_code
                );
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(saw_live, "live streaming telemetry was never observed");
        wait_agent(&mut model);
        let task = model.agent_snapshot().tasks[0].task.clone();
        assert_eq!(task.state, AgentTaskState::Completed);
        assert_eq!(task.result.as_deref(), Some("STREAM-RESULT"));
        assert!(task.speed_basis_points.is_some());
        assert!(task.active_ms > 0);
        assert!(
            task.waiting_ms >= 100,
            "pre-content wait belongs to waiting time, got {}",
            task.waiting_ms
        );
        assert_eq!(*backend.calls.lock().unwrap(), 1);
    }

    #[test]
    fn interrupting_generation_preserves_partial_output_and_pauses_task() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(StreamingBackend {
            pre_delay: Duration::ZERO,
            chunks: vec!["partial answer text".into()],
            content: "never returned".into(),
            calls: Mutex::new(0),
            block_after_partial: true,
        });
        let mut model = model(dir.path(), Arc::new(ScriptedBackend::new(vec![])));
        model.ai_backend = Some(backend.clone());
        model.submit_agent_task(
            "project-a",
            "task-a",
            "A",
            "agent-a",
            "tiny",
            "conv-a",
            "Interrupt me",
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            model.poll_agent_jobs();
            if model
                .agent_live_telemetry("project-a", "task-a")
                .is_some_and(|live| live.partial_chars > 0)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(model.agent_live_telemetry("project-a", "task-a").is_some());
        model.interrupt_agent_generation();
        wait_agent(&mut model);
        let task = model.agent_snapshot().tasks[0].task.clone();
        assert_eq!(task.state, AgentTaskState::Paused);
        assert_eq!(task.error.as_deref(), Some("interrupted"));
        assert!(task.context.contains("PARTIAL_OUTPUT"));
        assert!(task.context.contains("partial answer text"));
        assert_eq!(
            *backend.calls.lock().unwrap(),
            1,
            "no automatic retry after interrupt"
        );
        assert!(!model.agent_worker_running());
    }

    #[test]
    fn task_submitted_while_worker_runs_is_picked_up_automatically() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(SlowBackend {
            delay: Duration::from_millis(160),
            content: r#"{"action":"complete","context":"DONE","result":"OK"}"#.into(),
            calls: Mutex::new(0),
        });
        let mut model = model(dir.path(), Arc::new(ScriptedBackend::new(vec![])));
        model.ai_backend = Some(backend.clone());
        model.submit_agent_task(
            "project-a",
            "task-1",
            "A",
            "agent",
            "tiny",
            "conv-1",
            "First",
        );
        assert!(model.agent_worker_running());
        // Submitted while the first provider call is still running.
        model.submit_agent_task(
            "project-b",
            "task-2",
            "B",
            "agent",
            "tiny",
            "conv-2",
            "Second",
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            model.poll_agent_jobs();
            if !model.agent_worker_running()
                && model
                    .agent_snapshot()
                    .tasks
                    .iter()
                    .all(|row| row.task.state == AgentTaskState::Completed)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let snapshot = model.agent_snapshot();
        assert_eq!(snapshot.tasks.len(), 2);
        assert!(
            snapshot
                .tasks
                .iter()
                .all(|row| row.task.state == AgentTaskState::Completed)
        );
        assert_eq!(*backend.calls.lock().unwrap(), 2);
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

    struct WakeSlowServer {
        base: String,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl WakeSlowServer {
        fn start() -> Self {
            use std::io::{Read, Write};
            use std::net::TcpListener;
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_thread = stop.clone();
            let handle = std::thread::spawn(move || {
                while !stop_thread.load(std::sync::atomic::Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ =
                                stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                            let mut head = Vec::new();
                            let mut byte = [0u8; 1];
                            while head.len() < 16 * 1024 {
                                match stream.read(&mut byte) {
                                    Ok(0) | Err(_) => break,
                                    Ok(_) => {
                                        head.push(byte[0]);
                                        if head.ends_with(b"\r\n\r\n") {
                                            break;
                                        }
                                    }
                                }
                            }
                            let text = String::from_utf8_lossy(&head);
                            let path = text
                                .lines()
                                .next()
                                .and_then(|line| line.split_whitespace().nth(1))
                                .unwrap_or("/");
                            if path.starts_with("/slow") {
                                std::thread::sleep(std::time::Duration::from_millis(350));
                            }
                            let body = "<html><head><title>Wake Test</title></head><body>wake test page</body></html>";
                            let _ = write!(
                                stream,
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                base: format!("http://127.0.0.1:{port}"),
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for WakeSlowServer {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    #[test]
    fn desktop_scheduler_wakes_when_a_browser_operation_completes() {
        use rc_runtime::browser_chrome::{BrowserBackendKind, ChromeBackend, chrome_program};
        use rc_runtime::browser_tool::{BrowserTaskBinding, BrowserToolService};
        if chrome_program().is_none() {
            eprintln!("skipping desktop browser wake test: Chrome not installed");
            return;
        }
        let server = WakeSlowServer::start();
        let dir = tempfile::tempdir().unwrap();
        let open = format!(
            r#"{{"action":"browser","context":"B1|OPEN","browser":{{"action":"open","origins":["{}"]}}}}"#,
            server.base
        );
        let navigate = format!(
            r#"{{"action":"browser","context":"B2|NAVIGATE","browser":{{"action":"navigate","url":"{}/slow"}}}}"#,
            server.base
        );
        let backend = Arc::new(ScriptedBackend::new(vec![
            open.as_str(),
            navigate.as_str(),
            r#"{"action":"complete","context":"B3|DONE","result":"WAKE-DONE"}"#,
        ]));
        let mut model = model(dir.path(), backend.clone());
        let factory: rc_runtime::browser_tool::BrowserBackendFactory = Arc::new(|_config| {
            let chrome = ChromeBackend::new().map_err(|error| error.to_string())?;
            Ok(BrowserBackendKind::Chrome(Box::new(chrome)))
        });
        let service = Arc::new(
            BrowserToolService::new(
                dir.path().join("scheduler_wake_registry.json"),
                "desktop-wake-test",
                factory,
            )
            .unwrap()
            .with_loopback_fixtures(true),
        );
        let owner = crate::model::github_connections::profile_owner();
        let binding = BrowserTaskBinding::new(owner, "project-a", "task-a", "project-a", "agent-a");
        service.allow_origins(&binding, std::slice::from_ref(&server.base));
        model.install_scheduler_browser_for_test(service.clone());
        assert_eq!(
            model.submit_agent_task(
                "project-a",
                "task-a",
                "project-a",
                "agent-a",
                "tiny",
                "conv-a",
                "Verify the desktop scheduler browser wakeup",
            ),
            CommandOutcome::Ok
        );
        wait_agent(&mut model);
        // The first round ends with the browser task waiting; no Ready task remains.
        let snapshot = model.agent_snapshot();
        assert_eq!(snapshot.tasks[0].task.state, AgentTaskState::Waiting);
        assert!(model.scheduler_browser_active());
        assert_eq!(backend.calls().len(), 1);
        // The desktop polling loop must wake new scheduler rounds until the slow page finishes.
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            model.poll_agent_jobs();
            let snapshot = model.agent_snapshot();
            if snapshot.tasks[0].task.state == AgentTaskState::Completed {
                let result = snapshot.tasks[0].task.result.as_deref().unwrap_or("");
                assert!(result.starts_with("WAKE-DONE"), "{result}");
                assert!(
                    result.contains("/slow"),
                    "source link is retained: {result}"
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "desktop scheduler did not wake after browser completion: {:?}",
                snapshot.tasks[0].task.state
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(backend.calls().len(), 3);
        assert!(!model.scheduler_browser_active());
        assert!(model.shutdown_browser_workers(Duration::from_secs(2)));
    }
}
