//! Headless asynchronous agent scheduler (P2).
//!
//! Tasks, their isolated working context and their typed waits live in the existing
//! workload journal. The scheduler executes one provider step synchronously only when
//! a task is Ready; waiting performs no model call and holds no slot. A waiting task
//! releases its inference slot for any other ready project/agent, and restarts verify
//! durable wait/claim state before restoring the exact saved task context.

use crate::agent_inbox::{AgentInbox, AskRequest};
use crate::agent_waits::{ClaimBatch, WaitClock, WaitError, WaitService};
use crate::browser_tool::{BrowserTaskBinding, BrowserToolAction, BrowserToolService};
use crate::context_budget::estimate_text_tokens;
use crate::context_regeneration::{ContextRegenerationService, RegenerationTrigger, RenewalRecord};
use crate::generation_telemetry::GenerationStats;
use rc_core::workload::{
    AgentTaskRecord, AgentTaskState, InboxAnswerKind, InboxExpected, InboxOption, InboxRequestKind,
    InboxRequestStatus, Journal, WaitKind, WaitOutcome, Workload, WorkloadError,
};
use rc_llm::StreamControl;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchedulerError {
    Ledger(WorkloadError),
    Wait(WaitError),
    Invalid(String),
    Conflict(String),
    Missing(String),
    Provider(String),
}

impl std::fmt::Display for SchedulerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SchedulerError::Ledger(error) => write!(formatter, "{error}"),
            SchedulerError::Wait(error) => write!(formatter, "{error}"),
            SchedulerError::Invalid(reason) => write!(formatter, "scheduler.invalid: {reason}"),
            SchedulerError::Conflict(reason) => write!(formatter, "scheduler.conflict: {reason}"),
            SchedulerError::Missing(reason) => write!(formatter, "scheduler.missing: {reason}"),
            SchedulerError::Provider(reason) => write!(formatter, "scheduler.provider: {reason}"),
        }
    }
}

impl std::error::Error for SchedulerError {}
impl From<WorkloadError> for SchedulerError {
    fn from(error: WorkloadError) -> Self {
        SchedulerError::Ledger(error)
    }
}
impl From<WaitError> for SchedulerError {
    fn from(error: WaitError) -> Self {
        SchedulerError::Wait(error)
    }
}

/// Logical provider/model binding resolved only when a task is about to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelBinding {
    pub provider: String,
    pub model: String,
    pub context_tokens: u64,
}

/// Durable identity/binding metadata attached to one scheduled task.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskBinding {
    pub owner: String,
    pub conversation_id: String,
    pub task_revision: u64,
    pub scope_digest: String,
    pub task_prompt: String,
    /// Effective SOUL personality block resolved for owner + agent at submission.
    /// Empty means no personality block (fixtures and legacy callers stay unchanged).
    pub soul_prompt: String,
}

impl TaskBinding {
    pub fn default_with_prompt(prompt: &str) -> Self {
        Self {
            task_revision: 1,
            task_prompt: prompt.to_string(),
            ..Self::default()
        }
    }
}

/// Immutable task view passed to a provider adapter; the scheduler never mixes
/// another task's context into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskView {
    pub workload_id: String,
    pub task_id: String,
    pub agent_id: String,
    pub project_id: String,
    pub owner: String,
    pub conversation_id: String,
    pub task_revision: u64,
    pub scope_digest: String,
    pub task_prompt: String,
    pub priority: i64,
    pub attempt: u64,
    pub context: String,
    /// Effective owner-selected personality block; data only, never authority.
    pub soul_prompt: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderAction {
    Wait {
        kind: WaitKind,
        deadline: Option<i64>,
    },
    Complete {
        result: String,
    },
    Fail {
        error: String,
    },
    WaitAll {
        targets: Vec<(String, String)>,
    },
    /// The current generation was interrupted; partial text is preserved in context
    /// and the task is paused at a safe checkpoint rather than marked failed.
    Interrupted {
        partial: String,
    },
    /// Ask the owner through the durable Agent Inbox and release the inference slot.
    Ask {
        kind: InboxRequestKind,
        prompt: String,
        description: String,
        expected: InboxExpected,
        options: Vec<InboxOption>,
        permission_scope: Vec<String>,
        dedupe_key: String,
        expires_at: Option<i64>,
    },
    /// Run a typed browser operation on the task's isolated session; the scheduler releases the
    /// inference slot and resumes the task when the worker completion event is delivered.
    Browser {
        action: BrowserToolAction,
    },
    /// The agent asks to renew its working context without user approval; the scheduler performs
    /// a verified handoff and continues with the same task.
    Regenerate {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderReply {
    pub context: String,
    pub tokens: u64,
    pub action: ProviderAction,
}

/// Live progress reported by a streaming provider step. Rate excludes connection,
/// model loading and waiting for the first generated content.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SchedulerProgress {
    pub phase_code: &'static str,
    pub stats: GenerationStats,
    pub partial_chars: usize,
    pub partial_preview: String,
}

/// Recording/mock/local provider adapter used by the headless scheduler.
pub trait SchedulerProvider: Send + Sync {
    fn run(&self, task: &TaskView, binding: &ModelBinding) -> Result<ProviderReply, String>;

    /// Streaming/controlled step. The default keeps non-streaming providers working.
    fn run_controlled(
        &self,
        task: &TaskView,
        binding: &ModelBinding,
        control: &StreamControl,
        on_progress: &mut dyn FnMut(SchedulerProgress),
    ) -> Result<ProviderReply, String> {
        let _ = (control, on_progress);
        self.run(task, binding)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchedulerEvent {
    TaskWaiting {
        workload_id: String,
        task_id: String,
        wait_id: String,
    },
    TaskResumed {
        workload_id: String,
        task_id: String,
        attempt: u64,
    },
    TaskWaitAll {
        workload_id: String,
        task_id: String,
        targets: Vec<(String, String)>,
    },
    TaskCompleted {
        workload_id: String,
        task_id: String,
        result: String,
    },
    TaskFailed {
        workload_id: String,
        task_id: String,
        error: String,
    },
    TaskOutcomeUnknown {
        workload_id: String,
        task_id: String,
        wait_id: String,
    },
    TaskPaused {
        workload_id: String,
        task_id: String,
        reason: String,
    },
    /// A provider result arrived after the task revision/state changed; it was not
    /// applied to the newer work, only its actual token charge was recorded.
    TaskStaleResult {
        workload_id: String,
        task_id: String,
        stale_revision: u64,
    },
    ContextRegenerated {
        workload_id: String,
        task_id: String,
        record: Box<RenewalRecord>,
    },
}

pub struct AgentScheduler {
    journal: Journal,
    clock: WaitClock,
    service: WaitService,
    inbox: AgentInbox,
    provider: Arc<dyn SchedulerProvider>,
    browser: Option<Arc<BrowserToolService>>,
    regeneration: Option<Arc<ContextRegenerationService>>,
    bindings: Arc<RwLock<BTreeMap<String, ModelBinding>>>,
    authorizer: Arc<dyn Fn(&AgentTaskRecord) -> bool + Send + Sync>,
    worker_id: String,
    loaded_model: Mutex<Option<String>>,
    model_loads: Mutex<u64>,
}

impl AgentScheduler {
    pub fn new(
        journal: Journal,
        clock: WaitClock,
        provider: Arc<dyn SchedulerProvider>,
        bindings: BTreeMap<String, ModelBinding>,
        worker_id: impl Into<String>,
    ) -> Self {
        let service = WaitService::new(journal.clone(), clock.clone());
        let inbox = AgentInbox::new(journal.clone(), clock.clone());
        Self {
            journal,
            clock,
            service,
            inbox,
            provider,
            browser: None,
            regeneration: None,
            bindings: Arc::new(RwLock::new(bindings)),
            authorizer: Arc::new(|_| true),
            worker_id: worker_id.into(),
            loaded_model: Mutex::new(None),
            model_loads: Mutex::new(0),
        }
    }

    pub fn with_authorizer(
        mut self,
        authorizer: Arc<dyn Fn(&AgentTaskRecord) -> bool + Send + Sync>,
    ) -> Self {
        self.authorizer = authorizer;
        self
    }

    /// Attach the shared browser tool runtime. Without it, browser actions fail the task with
    /// `browser_unavailable` instead of pretending to navigate.
    pub fn with_browser(mut self, browser: Arc<BrowserToolService>) -> Self {
        self.browser = Some(browser);
        self
    }

    pub fn browser(&self) -> Option<&Arc<BrowserToolService>> {
        self.browser.as_ref()
    }

    /// Attach the shared context regeneration owner. Without it, automatic renewal and the agent
    /// `regenerate` action are disabled and reported as unavailable.
    pub fn with_regeneration(mut self, regeneration: Arc<ContextRegenerationService>) -> Self {
        self.regeneration = Some(regeneration);
        self
    }

    pub fn regeneration(&self) -> Option<&Arc<ContextRegenerationService>> {
        self.regeneration.as_ref()
    }

    pub fn bindings(&self) -> Arc<RwLock<BTreeMap<String, ModelBinding>>> {
        self.bindings.clone()
    }

    pub fn wait_service(&self) -> &WaitService {
        &self.service
    }

    pub fn inbox(&self) -> &AgentInbox {
        &self.inbox
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    pub fn model_loads(&self) -> u64 {
        *self.model_loads.lock().unwrap()
    }

    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    fn save_workload(
        &self,
        guard: &rc_core::workload::LockGuard,
        workload: &mut Workload,
    ) -> Result<(), SchedulerError> {
        self.journal.save(guard, workload, self.now())?;
        Ok(())
    }

    /// Submit a Ready task with its own isolated working context.
    // The arguments mirror the persisted task identity/record fields directly.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_task(
        &self,
        workload_id: &str,
        task_id: &str,
        agent_id: &str,
        project_id: &str,
        provider_binding: &str,
        priority: i64,
        context: impl Into<String>,
    ) -> Result<AgentTaskRecord, SchedulerError> {
        let context = context.into();
        self.submit_task_bound(
            workload_id,
            task_id,
            agent_id,
            project_id,
            provider_binding,
            priority,
            context.clone(),
            TaskBinding::default_with_prompt(&context),
        )
    }

    /// Submit a task bound to owner, conversation, revision and scope digest.
    // The arguments mirror the persisted task identity/record fields directly.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_task_bound(
        &self,
        workload_id: &str,
        task_id: &str,
        agent_id: &str,
        project_id: &str,
        provider_binding: &str,
        priority: i64,
        context: impl Into<String>,
        binding: TaskBinding,
    ) -> Result<AgentTaskRecord, SchedulerError> {
        if [workload_id, task_id, agent_id, project_id, provider_binding]
            .iter()
            .any(|value| value.trim().is_empty() || value.chars().any(char::is_control))
        {
            return Err(SchedulerError::Invalid(
                "task identities must be short non-empty identifiers".into(),
            ));
        }
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = if self.journal.path_for(workload_id).exists() {
            self.journal.load(workload_id)?
        } else {
            Workload::new(workload_id, "durable agent scheduler", now)
        };
        if workload
            .agent_tasks
            .iter()
            .any(|task| task.task_id == task_id)
        {
            return Err(SchedulerError::Conflict(format!(
                "task {task_id} already exists in {workload_id}"
            )));
        }
        let record = AgentTaskRecord {
            task_id: task_id.to_string(),
            owner: binding.owner,
            conversation_id: binding.conversation_id,
            task_revision: binding.task_revision.max(1),
            scope_digest: binding.scope_digest,
            original_prompt: binding.task_prompt.clone(),
            original_revision: binding.task_revision.max(1),
            assignment_history: vec![rc_core::workload::AssignmentChange {
                revision: binding.task_revision.max(1),
                prompt: binding.task_prompt.clone(),
                at: now,
            }],
            task_prompt: binding.task_prompt,
            soul_prompt: binding.soul_prompt,
            agent_id: agent_id.to_string(),
            project_id: project_id.to_string(),
            provider_binding: provider_binding.to_string(),
            priority,
            state: AgentTaskState::Ready,
            context: context.into(),
            wait_id: None,
            wait_targets: Vec::new(),
            result: None,
            error: None,
            attempts: 0,
            tokens: 0,
            estimated_tokens: 0,
            started_at: None,
            waiting_since: None,
            waiting_ms: 0,
            active_ms: 0,
            speed_basis_points: None,
            created_at: now,
            updated_at: now,
        };
        workload.agent_tasks.push(record.clone());
        self.save_workload(&guard, &mut workload)?;
        Ok(record)
    }

    pub fn task(
        &self,
        workload_id: &str,
        task_id: &str,
    ) -> Result<Option<AgentTaskRecord>, SchedulerError> {
        Ok(self
            .journal
            .load(workload_id)?
            .agent_tasks
            .into_iter()
            .find(|task| task.task_id == task_id))
    }

    pub fn tasks(&self) -> Result<Vec<(String, AgentTaskRecord)>, SchedulerError> {
        let (readable, _) = self.journal.scan();
        let mut out = Vec::new();
        for workload in readable {
            for task in workload.agent_tasks {
                out.push((workload.id.clone(), task));
            }
        }
        Ok(out)
    }

    fn update_task<T>(
        &self,
        workload_id: &str,
        task_id: &str,
        update: impl FnOnce(&mut AgentTaskRecord, i64) -> T,
    ) -> Result<T, SchedulerError> {
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = self.journal.load(workload_id)?;
        let task = workload
            .agent_tasks
            .iter_mut()
            .find(|task| task.task_id == task_id)
            .ok_or_else(|| SchedulerError::Missing(format!("{workload_id}/{task_id}")))?;
        let value = update(task, now);
        self.save_workload(&guard, &mut workload)?;
        Ok(value)
    }

    fn task_for_wait(
        &self,
        wait_id: &str,
    ) -> Result<Option<(String, AgentTaskRecord)>, SchedulerError> {
        for (workload_id, task) in self.tasks()? {
            if task.wait_id.as_deref() == Some(wait_id) {
                return Ok(Some((workload_id, task)));
            }
        }
        Ok(None)
    }

    /// Run dispatch rounds until no task is runnable without waiting.
    pub fn run_round(&self) -> Result<Vec<SchedulerEvent>, SchedulerError> {
        self.run_round_with_stop(|| false)
    }

    /// Run rounds between safe boundaries, checking `should_stop` before each next
    /// provider step. A provider call already in progress finishes and checkpoints;
    /// no state is lost when the owner asks the background worker to stop.
    pub fn run_round_with_stop(
        &self,
        should_stop: impl Fn() -> bool,
    ) -> Result<Vec<SchedulerEvent>, SchedulerError> {
        let control = StreamControl::default();
        self.run_round_streaming(should_stop, &control, &mut |_, _, _| {})
    }

    /// Run rounds with a cancellation control and live progress callback.
    pub fn run_round_streaming(
        &self,
        should_stop: impl Fn() -> bool,
        control: &StreamControl,
        on_progress: &mut dyn FnMut(&str, &str, SchedulerProgress),
    ) -> Result<Vec<SchedulerEvent>, SchedulerError> {
        let mut events = Vec::new();
        let mut guard_steps = 0usize;
        loop {
            if should_stop() {
                break;
            }
            guard_steps += 1;
            if guard_steps > 512 {
                return Err(SchedulerError::Invalid(
                    "scheduler did not reach a quiescent state within 512 steps".into(),
                ));
            }
            self.poll_browser_completions();
            let _ = self.service.poll()?;
            self.resume_claimed_waits(&mut events)?;
            self.resolve_wait_all(&mut events)?;
            let Some((workload_id, mut task)) = self.next_ready_task()? else {
                break;
            };
            let binding = self
                .bindings
                .read()
                .map_err(|_| SchedulerError::Invalid("binding lock poisoned".into()))?
                .get(&task.provider_binding)
                .cloned();
            if !(self.authorizer)(&task) {
                self.update_task(&workload_id, &task.task_id, |task, now| {
                    task.state = AgentTaskState::Failed;
                    task.error = Some("authorization_denied".into());
                    task.updated_at = now;
                })?;
                events.push(SchedulerEvent::TaskFailed {
                    workload_id: workload_id.clone(),
                    task_id: task.task_id.clone(),
                    error: "authorization_denied".into(),
                });
                continue;
            }
            let Some(binding) = binding else {
                self.update_task(&workload_id, &task.task_id, |task, now| {
                    task.state = AgentTaskState::Failed;
                    task.error = Some("provider_binding_unavailable".into());
                    task.updated_at = now;
                })?;
                events.push(SchedulerEvent::TaskFailed {
                    workload_id,
                    task_id: task.task_id,
                    error: "provider_binding_unavailable".into(),
                });
                continue;
            };
            self.maybe_regenerate_before_step(&workload_id, &mut task, &binding, &mut events)?;
            if task.state != AgentTaskState::Ready {
                continue;
            }
            if let Ok(mut loaded) = self.loaded_model.lock()
                && loaded.as_deref() != Some(binding.model.as_str())
            {
                if let Ok(mut loads) = self.model_loads.lock() {
                    *loads = loads.saturating_add(1);
                }
                *loaded = Some(binding.model.clone());
            }
            let view = TaskView {
                workload_id: workload_id.clone(),
                task_id: task.task_id.clone(),
                agent_id: task.agent_id.clone(),
                project_id: task.project_id.clone(),
                owner: task.owner.clone(),
                conversation_id: task.conversation_id.clone(),
                task_revision: task.task_revision.max(1),
                scope_digest: task.scope_digest.clone(),
                task_prompt: task.task_prompt.clone(),
                priority: task.priority,
                attempt: task.attempts,
                context: task.context.clone(),
                soul_prompt: task.soul_prompt.clone(),
            };
            let provider_started = std::time::Instant::now();
            let mut last_progress: Option<SchedulerProgress> = None;
            let reply = self
                .provider
                .run_controlled(&view, &binding, control, &mut |progress| {
                    last_progress = Some(progress.clone());
                    on_progress(&workload_id, &task.task_id, progress);
                })
                .map_err(SchedulerError::Provider)?;
            let elapsed = provider_started.elapsed();
            let mut step_waiting_ms = 0u64;
            let (elapsed_ms, speed_basis_points) = if let Some(progress) = &last_progress {
                let stats = progress.stats;
                let active_ms = (stats.active_duration.as_millis() as u64).max(1);
                let waiting_ms = stats.waiting_duration.as_millis() as u64;
                step_waiting_ms = waiting_ms;
                let rate = stats.rate.or(stats.average_rate).unwrap_or(0.0).max(0.0);
                let basis = (rate * 100.0).min(f64::from(u32::MAX)) as u32;
                (active_ms.max(1), basis)
            } else {
                let elapsed_ms = (elapsed.as_millis() as u64).max(1);
                let elapsed_us = (elapsed.as_micros() as u64).max(1);
                let speed_basis_points = reply
                    .tokens
                    .saturating_mul(100_000_000)
                    .checked_div(elapsed_us)
                    .unwrap_or(0)
                    .min(u64::from(u32::MAX)) as u32;
                (elapsed_ms, speed_basis_points)
            };
            let current = self.task(&workload_id, &task.task_id)?;
            let still_current = current.as_ref().is_some_and(|current| {
                current.task_revision.max(1) == view.task_revision
                    && current.state == AgentTaskState::Ready
            });
            if !still_current {
                if current.is_some() {
                    let charged = reply.tokens;
                    let _ = self.update_task(&workload_id, &task.task_id, |task, now| {
                        task.tokens = task.tokens.saturating_add(charged);
                        task.updated_at = now;
                    });
                }
                events.push(SchedulerEvent::TaskStaleResult {
                    workload_id,
                    task_id: task.task_id,
                    stale_revision: view.task_revision,
                });
                continue;
            }
            match reply.action {
                ProviderAction::Wait { kind, deadline } => {
                    let wait = self.service.register(
                        &workload_id,
                        &task.task_id,
                        &task.agent_id,
                        kind,
                        deadline,
                    )?;
                    self.update_task(&workload_id, &task.task_id, |task, now| {
                        task.context = reply.context;
                        task.tokens = task.tokens.saturating_add(reply.tokens);
                        task.wait_id = Some(wait.id.clone());
                        task.state = AgentTaskState::Waiting;
                        record_provider_step(
                            task,
                            now,
                            elapsed_ms,
                            speed_basis_points,
                            step_waiting_ms,
                        );
                        task.waiting_since = Some(now);
                        task.updated_at = now;
                    })?;
                    events.push(SchedulerEvent::TaskWaiting {
                        workload_id,
                        task_id: task.task_id,
                        wait_id: wait.id,
                    });
                }
                ProviderAction::Complete { result } => {
                    let mut result = result;
                    if let Some(browser) = &self.browser {
                        let binding = BrowserTaskBinding::new(
                            &task.owner,
                            &workload_id,
                            &task.task_id,
                            &task.project_id,
                            &task.agent_id,
                        );
                        let sources = browser.sources_for(&binding);
                        if !sources.is_empty() {
                            result.push_str("\n\nSOURCES:\n");
                            for source in sources {
                                result.push_str(&source.markdown());
                                result.push('\n');
                            }
                        }
                        browser.finish_task(&binding);
                    }
                    self.update_task(&workload_id, &task.task_id, |task, now| {
                        task.context = reply.context;
                        task.tokens = task.tokens.saturating_add(reply.tokens);
                        task.result = Some(result.clone());
                        task.error = None;
                        task.state = AgentTaskState::Completed;
                        record_provider_step(
                            task,
                            now,
                            elapsed_ms,
                            speed_basis_points,
                            step_waiting_ms,
                        );
                        settle_waiting(task, now);
                        task.updated_at = now;
                    })?;
                    let _ = self.service.complete_task(
                        &workload_id,
                        &task.task_id,
                        WaitOutcome::Succeeded,
                    )?;
                    events.push(SchedulerEvent::TaskCompleted {
                        workload_id,
                        task_id: task.task_id,
                        result,
                    });
                }
                ProviderAction::Fail { error } => {
                    if let Some(browser) = &self.browser {
                        let binding = BrowserTaskBinding::new(
                            &task.owner,
                            &workload_id,
                            &task.task_id,
                            &task.project_id,
                            &task.agent_id,
                        );
                        browser.finish_task(&binding);
                    }
                    self.update_task(&workload_id, &task.task_id, |task, now| {
                        task.context = reply.context;
                        task.tokens = task.tokens.saturating_add(reply.tokens);
                        task.error = Some(error.clone());
                        task.state = AgentTaskState::Failed;
                        record_provider_step(
                            task,
                            now,
                            elapsed_ms,
                            speed_basis_points,
                            step_waiting_ms,
                        );
                        settle_waiting(task, now);
                        task.updated_at = now;
                    })?;
                    let _ = self.service.complete_task(
                        &workload_id,
                        &task.task_id,
                        WaitOutcome::Failed(error.clone()),
                    )?;
                    events.push(SchedulerEvent::TaskFailed {
                        workload_id,
                        task_id: task.task_id,
                        error,
                    });
                }
                ProviderAction::Interrupted { partial } => {
                    let context =
                        if partial.trim().is_empty() || reply.context.contains("PARTIAL_OUTPUT") {
                            reply.context.clone()
                        } else {
                            format!("{}\nPARTIAL_OUTPUT: {partial}", reply.context)
                        };
                    self.update_task(&workload_id, &task.task_id, |task, now| {
                        task.context = context;
                        task.tokens = task.tokens.saturating_add(reply.tokens);
                        task.wait_id = None;
                        task.error = Some("interrupted".into());
                        task.state = AgentTaskState::Paused;
                        record_provider_step(
                            task,
                            now,
                            elapsed_ms,
                            speed_basis_points,
                            step_waiting_ms,
                        );
                        settle_waiting(task, now);
                        task.updated_at = now;
                    })?;
                    events.push(SchedulerEvent::TaskPaused {
                        workload_id,
                        task_id: task.task_id,
                        reason: "interrupted".into(),
                    });
                }
                ProviderAction::Ask {
                    kind,
                    prompt,
                    description,
                    expected,
                    options,
                    permission_scope,
                    dedupe_key,
                    expires_at,
                } => {
                    if task.owner.trim().is_empty() {
                        return Err(SchedulerError::Invalid(
                            "an ask action needs a task owner".into(),
                        ));
                    }
                    let checkpoint = format!("attempt-{}", task.attempts.saturating_add(1));
                    let request = self
                        .inbox
                        .ask(AskRequest {
                            owner: task.owner.clone(),
                            workload_id: workload_id.clone(),
                            agent_id: task.agent_id.clone(),
                            project_id: task.project_id.clone(),
                            conversation_id: task.conversation_id.clone(),
                            task_id: task.task_id.clone(),
                            checkpoint,
                            task_revision: task.task_revision.max(1),
                            scope_digest: task.scope_digest.clone(),
                            kind,
                            prompt,
                            description,
                            expected,
                            options,
                            permission_scope,
                            priority: task.priority,
                            expires_at,
                            dedupe_key: format!("{}-{}", task.task_id, dedupe_key),
                        })
                        .map_err(|error| SchedulerError::Invalid(error.to_string()))?;
                    let key = AgentInbox::event_key(&request.request.id);
                    let wait = self.service.register(
                        &workload_id,
                        &task.task_id,
                        &task.agent_id,
                        WaitKind::Event { key },
                        None,
                    )?;
                    self.update_task(&workload_id, &task.task_id, |task, now| {
                        task.context = reply.context;
                        task.tokens = task.tokens.saturating_add(reply.tokens);
                        task.wait_id = Some(wait.id.clone());
                        task.state = AgentTaskState::Waiting;
                        record_provider_step(
                            task,
                            now,
                            elapsed_ms,
                            speed_basis_points,
                            step_waiting_ms,
                        );
                        task.waiting_since = Some(now);
                        task.updated_at = now;
                    })?;
                    events.push(SchedulerEvent::TaskWaiting {
                        workload_id,
                        task_id: task.task_id,
                        wait_id: wait.id,
                    });
                }
                ProviderAction::Regenerate { reason } => {
                    let Some(service) = self.regeneration.clone() else {
                        self.update_task(&workload_id, &task.task_id, |task, now| {
                            task.context = reply.context;
                            task.tokens = task.tokens.saturating_add(reply.tokens);
                            task.error = Some("context_regeneration_unavailable".into());
                            task.state = AgentTaskState::Failed;
                            record_provider_step(
                                task,
                                now,
                                elapsed_ms,
                                speed_basis_points,
                                step_waiting_ms,
                            );
                            settle_waiting(task, now);
                            task.updated_at = now;
                        })?;
                        events.push(SchedulerEvent::TaskFailed {
                            workload_id,
                            task_id: task.task_id,
                            error: "context_regeneration_unavailable".into(),
                        });
                        continue;
                    };
                    let workload = self.journal.load(&workload_id)?;
                    let facts = service
                        .config()
                        .facts_for_context(&task.context, binding.context_tokens);
                    let mut input =
                        service.build_input(&task, &workload, &binding.model, None, facts);
                    self.attach_browser_tool_state(&mut input, &task);
                    let reason_code = if reason.trim().is_empty() {
                        "agent_requested".to_string()
                    } else {
                        reason.trim().to_string()
                    };
                    match service.regenerate(
                        &mut input,
                        RegenerationTrigger::AgentInitiative,
                        &reason_code,
                        self.now(),
                    ) {
                        Ok(outcome) => {
                            let rendered = outcome.rendered_context.clone();
                            let record = outcome.record.clone();
                            self.update_task(&workload_id, &task.task_id, |task, now| {
                                task.context = rendered;
                                task.tokens = task.tokens.saturating_add(reply.tokens);
                                task.error = None;
                                record_provider_step(
                                    task,
                                    now,
                                    elapsed_ms,
                                    speed_basis_points,
                                    step_waiting_ms,
                                );
                                task.updated_at = now;
                            })?;
                            events.push(SchedulerEvent::ContextRegenerated {
                                workload_id: workload_id.clone(),
                                task_id: task.task_id.clone(),
                                record: Box::new(record),
                            });
                        }
                        Err(error) => {
                            self.update_task(&workload_id, &task.task_id, |task, now| {
                                task.context = reply.context;
                                task.tokens = task.tokens.saturating_add(reply.tokens);
                                task.error = Some(format!("context_regeneration_failed: {error}"));
                                task.state = AgentTaskState::Paused;
                                record_provider_step(
                                    task,
                                    now,
                                    elapsed_ms,
                                    speed_basis_points,
                                    step_waiting_ms,
                                );
                                settle_waiting(task, now);
                                task.updated_at = now;
                            })?;
                            events.push(SchedulerEvent::TaskPaused {
                                workload_id,
                                task_id: task.task_id,
                                reason: "context_regeneration_failed".into(),
                            });
                        }
                    }
                    continue;
                }
                ProviderAction::Browser { action } => {
                    let Some(browser) = self.browser.clone() else {
                        self.update_task(&workload_id, &task.task_id, |task, now| {
                            task.context = reply.context;
                            task.tokens = task.tokens.saturating_add(reply.tokens);
                            task.error = Some("browser_unavailable".into());
                            task.state = AgentTaskState::Failed;
                            record_provider_step(
                                task,
                                now,
                                elapsed_ms,
                                speed_basis_points,
                                step_waiting_ms,
                            );
                            settle_waiting(task, now);
                            task.updated_at = now;
                        })?;
                        let _ = self.service.complete_task(
                            &workload_id,
                            &task.task_id,
                            WaitOutcome::Failed("browser_unavailable".into()),
                        )?;
                        events.push(SchedulerEvent::TaskFailed {
                            workload_id,
                            task_id: task.task_id,
                            error: "browser_unavailable".into(),
                        });
                        continue;
                    };
                    let context_window_tokens = binding.context_tokens;
                    let browser_binding = BrowserTaskBinding::new(
                        &task.owner,
                        &workload_id,
                        &task.task_id,
                        &task.project_id,
                        &task.agent_id,
                    );
                    let remaining = (context_window_tokens > 0).then(|| {
                        context_window_tokens
                            .saturating_sub(estimate_text_tokens(&task.context).saturating_add(256))
                    });
                    browser.set_remaining_context(&browser_binding, remaining);
                    let dispatch = browser.execute(&browser_binding, action);
                    let wait = self.service.register(
                        &workload_id,
                        &task.task_id,
                        &task.agent_id,
                        WaitKind::Event {
                            key: dispatch.wait_key,
                        },
                        None,
                    )?;
                    self.update_task(&workload_id, &task.task_id, |task, now| {
                        task.context = reply.context;
                        task.tokens = task.tokens.saturating_add(reply.tokens);
                        task.wait_id = Some(wait.id.clone());
                        task.state = AgentTaskState::Waiting;
                        record_provider_step(
                            task,
                            now,
                            elapsed_ms,
                            speed_basis_points,
                            step_waiting_ms,
                        );
                        task.waiting_since = Some(now);
                        task.updated_at = now;
                    })?;
                    events.push(SchedulerEvent::TaskWaiting {
                        workload_id,
                        task_id: task.task_id,
                        wait_id: wait.id,
                    });
                }
                ProviderAction::WaitAll { targets } => {
                    self.update_task(&workload_id, &task.task_id, |task, now| {
                        task.context = reply.context;
                        task.tokens = task.tokens.saturating_add(reply.tokens);
                        task.wait_targets = targets.clone();
                        task.state = AgentTaskState::Waiting;
                        record_provider_step(
                            task,
                            now,
                            elapsed_ms,
                            speed_basis_points,
                            step_waiting_ms,
                        );
                        task.waiting_since = Some(now);
                        task.updated_at = now;
                    })?;
                    events.push(SchedulerEvent::TaskWaitAll {
                        workload_id,
                        task_id: task.task_id,
                        targets,
                    });
                }
            }
        }
        Ok(events)
    }

    fn maybe_regenerate_before_step(
        &self,
        workload_id: &str,
        task: &mut AgentTaskRecord,
        binding: &ModelBinding,
        events: &mut Vec<SchedulerEvent>,
    ) -> Result<(), SchedulerError> {
        let Some(service) = &self.regeneration else {
            return Ok(());
        };
        if task.state != AgentTaskState::Ready {
            return Ok(());
        }
        let facts = service
            .config()
            .facts_for_context(&task.context, binding.context_tokens);
        if !service
            .config()
            .should_regenerate(&facts, &binding.model, &task.task_id, None)
        {
            return Ok(());
        }
        let workload = self.journal.load(workload_id)?;
        let mut input = service.build_input(task, &workload, &binding.model, None, facts);
        self.attach_browser_tool_state(&mut input, task);
        match service.regenerate(
            &mut input,
            RegenerationTrigger::Automatic,
            "occupancy_threshold",
            self.now(),
        ) {
            Ok(outcome) => {
                let rendered = outcome.rendered_context.clone();
                let record = outcome.record.clone();
                self.update_task(workload_id, &task.task_id, |current, now| {
                    current.context = rendered;
                    current.updated_at = now;
                    current.error = None;
                })?;
                task.context = input.current_context.clone();
                events.push(SchedulerEvent::ContextRegenerated {
                    workload_id: workload_id.to_string(),
                    task_id: task.task_id.clone(),
                    record: Box::new(record),
                });
            }
            Err(error) => {
                // Rollback: the original task context stays byte-for-byte untouched; the task is
                // paused safely instead of stepping with an uncertain handoff.
                self.update_task(workload_id, &task.task_id, |current, now| {
                    current.state = AgentTaskState::Paused;
                    current.error = Some(format!("context_regeneration_failed: {error}"));
                    current.updated_at = now;
                })?;
                task.state = AgentTaskState::Paused;
                events.push(SchedulerEvent::TaskPaused {
                    workload_id: workload_id.to_string(),
                    task_id: task.task_id.clone(),
                    reason: "context_regeneration_failed".into(),
                });
            }
        }
        Ok(())
    }

    fn attach_browser_tool_state(
        &self,
        input: &mut crate::context_regeneration::RegenerationInput,
        task: &AgentTaskRecord,
    ) {
        let Some(browser) = &self.browser else {
            return;
        };
        let binding = BrowserTaskBinding::new(
            &task.owner,
            &input.workload_id,
            &task.task_id,
            &task.project_id,
            &task.agent_id,
        );
        for (session_id, task_id, phase) in crate::browser_tool::session_summaries(browser) {
            if task_id == task.task_id {
                let epoch = browser
                    .lease_for(&binding)
                    .map(|lease| lease.epoch)
                    .unwrap_or(0);
                input.tools.push(crate::context_regeneration::ToolState {
                    name: "browser".into(),
                    state: format!("{phase:?}").to_lowercase(),
                    reference: Some(format!("{session_id} lease_epoch={epoch}")),
                });
            }
        }
    }

    /// Owner/manual invocation of context regeneration for a specific non-terminal task.
    /// The task context is updated only after verification succeeds; on failure it is untouched
    /// and the service records the rolled-back telemetry entry.
    pub fn regenerate_task_context(
        &self,
        workload_id: &str,
        task_id: &str,
        trigger: RegenerationTrigger,
        reason: &str,
    ) -> Result<RenewalRecord, SchedulerError> {
        let Some(service) = &self.regeneration else {
            return Err(SchedulerError::Invalid(
                "context_regeneration_unavailable".into(),
            ));
        };
        let task = self
            .task(workload_id, task_id)?
            .ok_or_else(|| SchedulerError::Missing(format!("{workload_id}/{task_id}")))?;
        if matches!(
            task.state,
            AgentTaskState::Completed | AgentTaskState::Failed | AgentTaskState::Cancelled
        ) {
            return Err(SchedulerError::Conflict(format!(
                "task is {} and cannot regenerate context",
                task.state.name()
            )));
        }
        let bindings = self
            .bindings
            .read()
            .map_err(|_| SchedulerError::Invalid("binding lock poisoned".into()))?;
        let (model, window) = bindings
            .get(&task.provider_binding)
            .map(|binding| (binding.model.clone(), binding.context_tokens))
            .unwrap_or_default();
        drop(bindings);
        let facts = service.config().facts_for_context(&task.context, window);
        let workload = self.journal.load(workload_id)?;
        let mut input = service.build_input(&task, &workload, &model, None, facts);
        self.attach_browser_tool_state(&mut input, &task);
        let outcome = service
            .regenerate(&mut input, trigger, reason, self.now())
            .map_err(SchedulerError::Invalid)?;
        let rendered = outcome.rendered_context.clone();
        let record = outcome.record.clone();
        self.update_task(workload_id, task_id, |current, now| {
            current.context = rendered;
            current.error = None;
            current.updated_at = now;
        })?;
        Ok(record)
    }

    fn poll_browser_completions(&self) {
        let Some(browser) = &self.browser else {
            return;
        };
        for completion in browser.poll() {
            let _ = self.service.deliver_event(
                &completion.workload_id,
                &completion.wait_key,
                WaitOutcome::Succeeded,
            );
        }
    }

    fn browser_resume(
        &self,
        wait: &rc_core::workload::WaitRecord,
    ) -> Result<Option<Result<String, String>>, SchedulerError> {
        let WaitKind::Event { key } = &wait.kind else {
            return Ok(None);
        };
        if !key.starts_with("browser:") {
            return Ok(None);
        }
        let Some(browser) = &self.browser else {
            return Ok(Some(Err("browser_unavailable".into())));
        };
        Ok(Some(match browser.take_completion(key) {
            Some(completion) => Ok(completion.appendix),
            None => Err("browser_result_missing".into()),
        }))
    }

    /// An answered Inbox Access request carrying `browser.origin:<origin>` activates those
    /// exact origins for that task binding only; rejection never grants anything.
    fn grant_browser_from_inbox(
        &self,
        workload_id: &str,
        wait: &rc_core::workload::WaitRecord,
    ) -> Result<(), SchedulerError> {
        let Some(browser) = &self.browser else {
            return Ok(());
        };
        let WaitKind::Event { key } = &wait.kind else {
            return Ok(());
        };
        let Some(request_id) = key.strip_prefix("inbox:") else {
            return Ok(());
        };
        let workload = self.journal.load(workload_id)?;
        let Some(request) = workload
            .inbox_requests
            .iter()
            .find(|request| request.id == request_id)
        else {
            return Ok(());
        };
        if request.status != InboxRequestStatus::Answered {
            return Ok(());
        }
        if !browser_approved(
            request.kind,
            &request.expected,
            request.answer.as_ref().map(|answer| answer.kind),
        ) {
            return Ok(());
        }
        let origins: Vec<String> = request
            .permission_scope
            .iter()
            .filter_map(|item| item.strip_prefix("browser.origin:"))
            .map(str::trim)
            .filter(|origin| !origin.is_empty())
            .map(str::to_string)
            .collect();
        if origins.is_empty() {
            return Ok(());
        }
        let binding = BrowserTaskBinding::new(
            &request.owner,
            &request.workload_id,
            &request.task_id,
            &request.project_id,
            &request.agent_id,
        );
        browser.allow_origins(&binding, &origins);
        Ok(())
    }

    fn resume_claimed_waits(&self, events: &mut Vec<SchedulerEvent>) -> Result<(), SchedulerError> {
        let batch: ClaimBatch = self.service.claim_ready(&self.worker_id, 300)?;
        for unknown in batch.outcome_unknown {
            if let Some((workload_id, task)) = self.task_for_wait(&unknown.id)? {
                self.update_task(&workload_id, &task.task_id, |task, now| {
                    task.state = AgentTaskState::OutcomeUnknown;
                    task.error = Some("resume_outcome_unknown".into());
                    settle_waiting(task, now);
                    task.updated_at = now;
                })?;
                events.push(SchedulerEvent::TaskOutcomeUnknown {
                    workload_id,
                    task_id: task.task_id,
                    wait_id: unknown.id,
                });
            }
        }
        for claimed in batch.claimed {
            let wait = &claimed.record;
            let Some((workload_id, task)) = self.task_for_wait(&wait.id)? else {
                // Not a scheduler-owned wait; acknowledge it back so another owner
                // can claim it on the next poll rather than leaving it stranded.
                if let Some(owner) = self
                    .journal
                    .scan()
                    .0
                    .into_iter()
                    .find(|workload| workload.waits.iter().any(|item| item.id == wait.id))
                    .map(|workload| workload.id)
                {
                    let _ = self.service.acknowledge(
                        &owner,
                        &wait.id,
                        &self.worker_id,
                        wait.claim_attempt,
                    );
                }
                continue;
            };
            let inbox = self.inbox_resume(&workload_id, wait)?;
            let resume = match inbox {
                Some(value) => Some(value),
                None => self.browser_resume(wait)?,
            };
            match resume {
                Some(Err(reason)) => {
                    self.update_task(&workload_id, &task.task_id, |task, now| {
                        task.wait_id = None;
                        task.state = AgentTaskState::Paused;
                        task.error = Some(reason.clone());
                        settle_waiting(task, now);
                        task.updated_at = now;
                    })?;
                    self.service.acknowledge(
                        &workload_id,
                        &wait.id,
                        &self.worker_id,
                        wait.claim_attempt,
                    )?;
                    events.push(SchedulerEvent::TaskPaused {
                        workload_id,
                        task_id: task.task_id,
                        reason,
                    });
                }
                inbox => {
                    if matches!(inbox, Some(Ok(_))) {
                        self.grant_browser_from_inbox(&workload_id, wait)?;
                    }
                    let appendix = match inbox {
                        Some(Ok(appendix)) => Some(appendix),
                        _ => None,
                    };
                    let estimated_visual_tokens = appendix
                        .as_deref()
                        .and_then(parse_visual_image_tokens)
                        .unwrap_or(0);
                    self.update_task(&workload_id, &task.task_id, |task, now| {
                        if let Some(appendix) = appendix
                            && !task.context.contains(&appendix)
                        {
                            task.context.push_str(&appendix);
                        }
                        task.estimated_tokens = task
                            .estimated_tokens
                            .saturating_add(estimated_visual_tokens);
                        task.wait_id = None;
                        task.state = AgentTaskState::Ready;
                        task.error = None;
                        settle_waiting(task, now);
                        task.updated_at = now;
                    })?;
                    self.service.acknowledge(
                        &workload_id,
                        &wait.id,
                        &self.worker_id,
                        wait.claim_attempt,
                    )?;
                    events.push(SchedulerEvent::TaskResumed {
                        workload_id,
                        task_id: task.task_id,
                        attempt: wait.claim_attempt,
                    });
                }
            }
        }
        Ok(())
    }

    /// Resolve the owner's reply associated with an inbox event wait, if any.
    ///
    /// Returns `None` for ordinary waits, `Some(Ok(appendix))` for an answered request,
    /// and `Some(Err(reason))` when the request was withdrawn/expired/invalidated so the
    /// task pauses instead of continuing without a decision.
    fn inbox_resume(
        &self,
        workload_id: &str,
        wait: &rc_core::workload::WaitRecord,
    ) -> Result<Option<Result<String, String>>, SchedulerError> {
        let WaitKind::Event { key } = &wait.kind else {
            return Ok(None);
        };
        let Some(request_id) = key.strip_prefix("inbox:") else {
            return Ok(None);
        };
        let workload = self.journal.load(workload_id)?;
        let Some(request) = workload
            .inbox_requests
            .iter()
            .find(|request| request.id == request_id)
        else {
            return Ok(Some(Err("inbox_request_missing".into())));
        };
        match request.status {
            InboxRequestStatus::Answered => {
                let Some(answer) = &request.answer else {
                    return Ok(Some(Err("inbox_answer_missing".into())));
                };
                let body = match answer.kind {
                    InboxAnswerKind::Text => answer.text.clone(),
                    InboxAnswerKind::Approve => "approved".to_string(),
                    InboxAnswerKind::Reject => "rejected".to_string(),
                    InboxAnswerKind::Choice => {
                        let mut text = format!("selected={}", answer.selected.join(","));
                        if !answer.deferred.is_empty() {
                            text.push_str(&format!(" deferred={}", answer.deferred.join(",")));
                        }
                        if let Some(note) = &answer.note {
                            text.push_str(&format!(" note={note}"));
                        }
                        text
                    }
                    InboxAnswerKind::Defer => {
                        format!("deferred {}", answer.note.clone().unwrap_or_default())
                    }
                };
                Ok(Some(Ok(format!("\nUSER_REPLY[{request_id}]: {body}"))))
            }
            InboxRequestStatus::Pending | InboxRequestStatus::Deferred => {
                // A deferred answer did not complete the event; leave the task paused
                // only if the wait was somehow claimed. This branch should not be reached
                // through a normal inbox answer.
                Ok(Some(Err("inbox_still_open".into())))
            }
            InboxRequestStatus::Expired => Ok(Some(Err("inbox_expired".into()))),
            InboxRequestStatus::Invalidated => Ok(Some(Err("inbox_invalidated".into()))),
            InboxRequestStatus::Cancelled => Ok(Some(Err("inbox_cancelled".into()))),
        }
    }

    fn resolve_wait_all(&self, events: &mut Vec<SchedulerEvent>) -> Result<(), SchedulerError> {
        let tasks = self.tasks()?;
        for (workload_id, task) in tasks {
            if task.state != AgentTaskState::Waiting || task.wait_targets.is_empty() {
                continue;
            }
            let mut results = Vec::new();
            let mut all_done = true;
            for (target_workload, target_task) in &task.wait_targets {
                let loaded = self.journal.load(target_workload).ok();
                let outcome = loaded
                    .as_ref()
                    .and_then(|workload| workload.task_outcomes.get(target_task).cloned());
                match outcome {
                    Some(outcome) => {
                        let result = loaded
                            .as_ref()
                            .and_then(|workload| {
                                workload
                                    .agent_tasks
                                    .iter()
                                    .find(|task| &task.task_id == target_task)
                                    .and_then(|task| task.result.clone())
                            })
                            .unwrap_or_default();
                        results.push(format!(
                            "{target_workload}/{target_task}: {outcome:?} {result}"
                        ))
                    }
                    None => {
                        all_done = false;
                        break;
                    }
                }
            }
            if all_done {
                let appendix = format!("\nDELEGATED_RESULTS\n{}", results.join("\n"));
                self.update_task(&workload_id, &task.task_id, |task, now| {
                    task.context.push_str(&appendix);
                    task.wait_targets.clear();
                    task.state = AgentTaskState::Ready;
                    settle_waiting(task, now);
                    task.updated_at = now;
                })?;
                events.push(SchedulerEvent::TaskResumed {
                    workload_id,
                    task_id: task.task_id,
                    attempt: 0,
                });
            }
        }
        Ok(())
    }

    /// Pause a ready/waiting task, cancelling only its local wait observation.
    pub fn pause_task(
        &self,
        workload_id: &str,
        task_id: &str,
    ) -> Result<AgentTaskRecord, SchedulerError> {
        let task = self
            .task(workload_id, task_id)?
            .ok_or_else(|| SchedulerError::Missing(format!("{workload_id}/{task_id}")))?;
        match task.state {
            AgentTaskState::Ready | AgentTaskState::Waiting => {}
            other => {
                return Err(SchedulerError::Conflict(format!(
                    "task is {} and cannot be paused",
                    other.name()
                )));
            }
        }
        if let Some(wait_id) = &task.wait_id {
            let _ = self.service.cancel(workload_id, wait_id);
        }
        self.update_task(workload_id, task_id, |task, now| {
            task.wait_id = None;
            task.wait_targets.clear();
            task.state = AgentTaskState::Paused;
            settle_waiting(task, now);
            task.updated_at = now;
        })?;
        self.task(workload_id, task_id)?
            .ok_or_else(|| SchedulerError::Missing(format!("{workload_id}/{task_id}")))
    }

    /// Resume a paused task from its saved checkpoint; the next round rechecks binding
    /// and authorization before any provider call.
    pub fn resume_task(
        &self,
        workload_id: &str,
        task_id: &str,
    ) -> Result<AgentTaskRecord, SchedulerError> {
        self.update_task(workload_id, task_id, |task, now| {
            if task.state != AgentTaskState::Paused {
                return Err(SchedulerError::Conflict(format!(
                    "task is {} and cannot be resumed",
                    task.state.name()
                )));
            }
            task.state = AgentTaskState::Ready;
            task.error = None;
            task.updated_at = now;
            Ok(())
        })??;
        self.task(workload_id, task_id)?
            .ok_or_else(|| SchedulerError::Missing(format!("{workload_id}/{task_id}")))
    }

    /// Cancel a task and its local wait observation; external operations are not
    /// cancelled implicitly and any outcome unknown remains recorded as such.
    pub fn cancel_task(
        &self,
        workload_id: &str,
        task_id: &str,
    ) -> Result<AgentTaskRecord, SchedulerError> {
        let task = self
            .task(workload_id, task_id)?
            .ok_or_else(|| SchedulerError::Missing(format!("{workload_id}/{task_id}")))?;
        if matches!(
            task.state,
            AgentTaskState::Completed | AgentTaskState::Cancelled
        ) {
            return Err(SchedulerError::Conflict(format!(
                "task is {} and cannot be cancelled",
                task.state.name()
            )));
        }
        if let Some(wait_id) = &task.wait_id {
            let _ = self.service.cancel(workload_id, wait_id);
        }
        self.update_task(workload_id, task_id, |task, now| {
            task.wait_id = None;
            task.wait_targets.clear();
            task.state = AgentTaskState::Cancelled;
            task.error = Some("cancelled".into());
            settle_waiting(task, now);
            task.updated_at = now;
        })?;
        let _ = self.service.complete_task(
            workload_id,
            task_id,
            WaitOutcome::Failed("cancelled".into()),
        )?;
        self.task(workload_id, task_id)?
            .ok_or_else(|| SchedulerError::Missing(format!("{workload_id}/{task_id}")))
    }

    pub fn set_priority(
        &self,
        workload_id: &str,
        task_id: &str,
        priority: i64,
    ) -> Result<AgentTaskRecord, SchedulerError> {
        self.update_task(workload_id, task_id, |task, now| {
            task.priority = priority;
            task.updated_at = now;
        })?;
        self.task(workload_id, task_id)?
            .ok_or_else(|| SchedulerError::Missing(format!("{workload_id}/{task_id}")))
    }

    /// Change the active assignment during a wait without reviving stale work.
    ///
    /// The revision increments, the old inbox request is invalidated and its wait is
    /// cancelled; the task becomes Ready with the new prompt appended to its saved
    /// context so relevant previous results are preserved.
    pub fn revise_task(
        &self,
        workload_id: &str,
        task_id: &str,
        new_prompt: &str,
    ) -> Result<AgentTaskRecord, SchedulerError> {
        if new_prompt.trim().is_empty() {
            return Err(SchedulerError::Invalid(
                "task prompt must not be empty".into(),
            ));
        }
        let task = self
            .task(workload_id, task_id)?
            .ok_or_else(|| SchedulerError::Missing(format!("{workload_id}/{task_id}")))?;
        if matches!(
            task.state,
            AgentTaskState::Completed | AgentTaskState::Cancelled | AgentTaskState::Failed
        ) {
            return Err(SchedulerError::Conflict(format!(
                "task is {} and cannot be revised",
                task.state.name()
            )));
        }
        let mut inbox_request = None;
        if let Some(wait_id) = &task.wait_id
            && let Ok(waits) = self.service.waits(workload_id)
            && let Some(wait) = waits.into_iter().find(|wait| &wait.id == wait_id)
            && let WaitKind::Event { key } = wait.kind
            && let Some(request_id) = key.strip_prefix("inbox:")
        {
            inbox_request = Some(request_id.to_string());
        }
        if let Some(wait_id) = &task.wait_id {
            let _ = self.service.cancel(workload_id, wait_id);
        }
        let next_revision = task.task_revision.max(1).saturating_add(1);
        let previous_prompt = task.task_prompt.clone();
        let previous_revision = task.task_revision.max(1);
        let created_at = task.created_at;
        let appendix = format!("\nTASK_REVISED[revision={next_revision}]: {new_prompt}");
        self.update_task(workload_id, task_id, |task, now| {
            task.task_revision = next_revision;
            task.task_prompt = new_prompt.to_string();
            if task.original_prompt.trim().is_empty() {
                task.original_prompt = previous_prompt.clone();
                task.original_revision = previous_revision;
            }
            if task.assignment_history.is_empty() {
                task.assignment_history
                    .push(rc_core::workload::AssignmentChange {
                        revision: previous_revision,
                        prompt: previous_prompt,
                        at: created_at,
                    });
            }
            task.assignment_history
                .push(rc_core::workload::AssignmentChange {
                    revision: next_revision,
                    prompt: new_prompt.to_string(),
                    at: now,
                });
            if !task.context.contains(&appendix) {
                task.context.push_str(&appendix);
            }
            task.wait_id = None;
            task.wait_targets.clear();
            task.state = AgentTaskState::Ready;
            task.error = None;
            settle_waiting(task, now);
            task.updated_at = now;
        })?;
        if let Some(request_id) = inbox_request
            && !task.owner.is_empty()
        {
            let _ = self.inbox.invalidate_request(
                &task.owner,
                workload_id,
                &request_id,
                "task_revision_changed",
            );
        }
        self.task(workload_id, task_id)?
            .ok_or_else(|| SchedulerError::Missing(format!("{workload_id}/{task_id}")))
    }

    fn next_ready_task(&self) -> Result<Option<(String, AgentTaskRecord)>, SchedulerError> {
        let mut ready: Vec<(String, AgentTaskRecord)> = self
            .tasks()?
            .into_iter()
            .filter(|(_, task)| task.state == AgentTaskState::Ready)
            .collect();
        ready.sort_by(|left, right| {
            right
                .1
                .priority
                .cmp(&left.1.priority)
                .then_with(|| left.1.updated_at.cmp(&right.1.updated_at))
                .then_with(|| left.1.task_id.cmp(&right.1.task_id))
                .then_with(|| left.0.cmp(&right.0))
        });
        Ok(ready.into_iter().next())
    }
}
fn record_provider_step(
    task: &mut AgentTaskRecord,
    now: i64,
    elapsed_ms: u64,
    speed_basis_points: u32,
    waiting_ms: u64,
) {
    task.started_at.get_or_insert(now);
    task.active_ms = task.active_ms.saturating_add(elapsed_ms);
    task.waiting_ms = task.waiting_ms.saturating_add(waiting_ms);
    task.speed_basis_points = Some(speed_basis_points);
    task.attempts = task.attempts.saturating_add(1);
}

fn browser_approved(
    kind: InboxRequestKind,
    expected: &InboxExpected,
    answer: Option<InboxAnswerKind>,
) -> bool {
    kind == InboxRequestKind::Access
        && matches!(expected, InboxExpected::Confirmation)
        && answer == Some(InboxAnswerKind::Approve)
}

fn parse_visual_image_tokens(appendix: &str) -> Option<u64> {
    if !appendix.starts_with("BROWSER_VISUAL ") {
        return None;
    }
    let index = appendix.find("image_tokens=")?;
    let digits: String = appendix[index + "image_tokens=".len()..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

fn settle_waiting(task: &mut AgentTaskRecord, now: i64) {
    if let Some(since) = task.waiting_since.take() {
        task.waiting_ms = task
            .waiting_ms
            .saturating_add(((now - since).max(0) as u64).saturating_mul(1_000));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashMap, VecDeque};
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

    struct RecordingProvider {
        replies: Mutex<HashMap<String, VecDeque<ProviderReply>>>,
        calls: Mutex<Vec<(String, String, String)>>,
    }

    impl RecordingProvider {
        fn new(replies: Vec<(&str, ProviderReply)>) -> Self {
            let mut map: HashMap<String, VecDeque<ProviderReply>> = HashMap::new();
            for (task, reply) in replies {
                map.entry(task.to_string()).or_default().push_back(reply);
            }
            Self {
                replies: Mutex::new(map),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<(String, String, String)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl SchedulerProvider for RecordingProvider {
        fn run(&self, task: &TaskView, binding: &ModelBinding) -> Result<ProviderReply, String> {
            self.calls.lock().unwrap().push((
                task.task_id.clone(),
                task.context.clone(),
                binding.model.clone(),
            ));
            self.replies
                .lock()
                .unwrap()
                .get_mut(&task.task_id)
                .and_then(VecDeque::pop_front)
                .ok_or_else(|| format!("no scripted reply for {}", task.task_id))
        }
    }

    fn bindings() -> BTreeMap<String, ModelBinding> {
        BTreeMap::from([(
            "local".into(),
            ModelBinding {
                provider: "ollama".into(),
                model: "tiny:1b".into(),
                context_tokens: 4_096,
            },
        )])
    }

    fn fixture(
        replies: Vec<(&str, ProviderReply)>,
    ) -> (
        tempfile::TempDir,
        Journal,
        Arc<AtomicI64>,
        Arc<RecordingProvider>,
        AgentScheduler,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::at(dir.path().join("workloads"));
        let clock = Arc::new(AtomicI64::new(1_000));
        let provider = Arc::new(RecordingProvider::new(replies));
        let service_clock = clock.clone();
        let scheduler = AgentScheduler::new(
            journal.clone(),
            Arc::new(move || service_clock.load(Ordering::Acquire)),
            provider.clone(),
            bindings(),
            "worker-1",
        );
        (dir, journal, clock, provider, scheduler)
    }

    fn wait_reply(context: &str, key: &str, deadline: Option<i64>, tokens: u64) -> ProviderReply {
        ProviderReply {
            context: context.into(),
            tokens,
            action: ProviderAction::Wait {
                kind: WaitKind::Event { key: key.into() },
                deadline,
            },
        }
    }

    fn ask_reply(context: &str, prompt: &str, expected: InboxExpected) -> ProviderReply {
        ProviderReply {
            context: context.into(),
            tokens: 4,
            action: ProviderAction::Ask {
                kind: InboxRequestKind::Question,
                prompt: prompt.into(),
                description: "Please answer.".into(),
                expected,
                options: Vec::new(),
                permission_scope: vec!["workspace:read".into()],
                dedupe_key: "question-1".into(),
                expires_at: None,
            },
        }
    }

    fn complete_reply(context: &str, result: &str, tokens: u64) -> ProviderReply {
        ProviderReply {
            context: context.into(),
            tokens,
            action: ProviderAction::Complete {
                result: result.into(),
            },
        }
    }

    #[test]
    fn scenario_a_one_slot_two_projects_waits_without_model_calls_and_restores_context() {
        let (_dir, _journal, _clock, provider, scheduler) = fixture(vec![
            (
                "ci-wait",
                wait_reply("A-CONTEXT|WAITING-CI", "ci:run-1", Some(2_800), 12),
            ),
            (
                "edit",
                complete_reply("B-CONTEXT|SAFE-POINT", "B-RESULT", 8),
            ),
            (
                "ci-wait",
                complete_reply("A-CONTEXT|WAITING-CI|CI-SUCCESS", "A-RESULT", 7),
            ),
        ]);
        scheduler
            .submit_task(
                "project-a",
                "ci-wait",
                "agent-1",
                "A",
                "local",
                10,
                "A-CONTEXT",
            )
            .unwrap();
        scheduler
            .submit_task("project-b", "edit", "agent-1", "B", "local", 1, "B-CONTEXT")
            .unwrap();
        let events = scheduler.run_round().unwrap();
        assert!(events.iter().any(|event| matches!(event, SchedulerEvent::TaskWaiting { task_id, .. } if task_id == "ci-wait")));
        assert!(events.iter().any(|event| matches!(event, SchedulerEvent::TaskCompleted { task_id, .. } if task_id == "edit")));
        let calls = provider.calls();
        assert_eq!(calls.len(), 2, "A waits and releases the slot for B");
        assert_eq!(calls[0].0, "ci-wait");
        assert_eq!(calls[0].1, "A-CONTEXT");
        assert_eq!(calls[1].0, "edit");
        assert_eq!(calls[1].1, "B-CONTEXT");
        let a = scheduler.task("project-a", "ci-wait").unwrap().unwrap();
        assert_eq!(a.state, AgentTaskState::Waiting);
        assert_eq!(a.context, "A-CONTEXT|WAITING-CI");
        let b = scheduler.task("project-b", "edit").unwrap().unwrap();
        assert_eq!(b.state, AgentTaskState::Completed);
        assert_eq!(b.context, "B-CONTEXT|SAFE-POINT");
        assert_eq!(b.result.as_deref(), Some("B-RESULT"));
        assert_eq!(a.tokens, 12);
        assert_eq!(b.tokens, 8);
        assert_eq!(
            scheduler.model_loads(),
            1,
            "small pause must not reload the same model"
        );

        assert_eq!(
            scheduler
                .wait_service()
                .deliver_event("project-a", "ci:run-1", WaitOutcome::Succeeded)
                .unwrap(),
            crate::agent_waits::EventDelivery::Delivered { ready_waits: 1 }
        );
        assert_eq!(provider.calls().len(), 2, "no model request during waiting");
        let events = scheduler.run_round().unwrap();
        assert!(events.iter().any(|event| matches!(event, SchedulerEvent::TaskResumed { task_id, .. } if task_id == "ci-wait")));
        assert!(events.iter().any(|event| matches!(event, SchedulerEvent::TaskCompleted { task_id, .. } if task_id == "ci-wait")));
        let calls = provider.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].0, "ci-wait");
        assert_eq!(
            calls[2].1, "A-CONTEXT|WAITING-CI",
            "the exact saved context is restored, not B's context"
        );
        let a = scheduler.task("project-a", "ci-wait").unwrap().unwrap();
        assert_eq!(a.state, AgentTaskState::Completed);
        assert_eq!(a.result.as_deref(), Some("A-RESULT"));
        assert_eq!(a.tokens, 19);
        assert_eq!(scheduler.model_loads(), 1);
        assert_eq!(
            scheduler
                .wait_service()
                .deliver_event("project-a", "ci:run-1", WaitOutcome::Succeeded)
                .unwrap(),
            crate::agent_waits::EventDelivery::Duplicate
        );
        assert_eq!(
            provider.calls().len(),
            3,
            "duplicate CI event causes no extra run"
        );
    }

    #[test]
    fn scenario_b_three_logical_agents_share_one_model_with_independent_stats() {
        let (_dir, _journal, _clock, provider, scheduler) = fixture(vec![
            ("t1", complete_reply("C1", "R1", 5)),
            ("t2", complete_reply("C2", "R2", 7)),
            ("t3", complete_reply("C3", "R3", 9)),
        ]);
        scheduler
            .submit_task("p1", "t1", "agent-1", "P1", "local", 3, "CTX1")
            .unwrap();
        scheduler
            .submit_task("p2", "t2", "agent-2", "P2", "local", 2, "CTX2")
            .unwrap();
        scheduler
            .submit_task("p3", "t3", "agent-3", "P3", "local", 1, "CTX3")
            .unwrap();
        let events = scheduler.run_round().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, SchedulerEvent::TaskCompleted { .. }))
                .count(),
            3
        );
        let calls = provider.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls.iter().map(|call| call.0.as_str()).collect::<Vec<_>>(),
            vec!["t1", "t2", "t3"]
        );
        for (task, ctx, agent, tokens) in [
            ("p1", "t1", "agent-1", 5u64),
            ("p2", "t2", "agent-2", 7u64),
            ("p3", "t3", "agent-3", 9u64),
        ] {
            let record = scheduler.task(task, ctx).unwrap().unwrap();
            assert_eq!(record.agent_id, agent);
            assert_eq!(record.tokens, tokens);
            let call = calls.iter().find(|call| call.0 == ctx).unwrap();
            assert_eq!(call.1, format!("CTX{}", &ctx[1..]));
        }
        assert_eq!(
            scheduler.model_loads(),
            1,
            "one loaded local model serves all agents"
        );
    }

    #[test]
    fn scenario_c_wait_all_delegation_resumes_main_only_after_all_children() {
        let (_dir, _journal, _clock, provider, scheduler) = fixture(vec![
            (
                "main",
                ProviderReply {
                    context: "MAIN".into(),
                    tokens: 4,
                    action: ProviderAction::WaitAll {
                        targets: vec![
                            ("c1".into(), "child1".into()),
                            ("c2".into(), "child2".into()),
                            ("c3".into(), "child3".into()),
                        ],
                    },
                },
            ),
            ("child1", complete_reply("C1", "R1", 3)),
            ("child2", complete_reply("C2", "R2", 3)),
            (
                "child3",
                wait_reply("C3-WAIT-FOR-USER", "user:answer", Some(5_000), 2),
            ),
            ("child3", complete_reply("C3-ANSWERED", "R3", 4)),
            ("main", complete_reply("MAIN+RESULTS", "FINAL", 6)),
        ]);
        scheduler
            .submit_task("main", "main", "main-agent", "MAIN", "local", 100, "START")
            .unwrap();
        scheduler
            .submit_task("c1", "child1", "agent-1", "C1", "local", 10, "C1")
            .unwrap();
        scheduler
            .submit_task("c2", "child2", "agent-2", "C2", "local", 9, "C2")
            .unwrap();
        scheduler
            .submit_task("c3", "child3", "agent-3", "C3", "local", 8, "C3")
            .unwrap();
        scheduler.run_round().unwrap();
        let main = scheduler.task("main", "main").unwrap().unwrap();
        assert_eq!(main.state, AgentTaskState::Waiting);
        assert_eq!(main.wait_targets.len(), 3);
        let c1 = scheduler.task("c1", "child1").unwrap().unwrap();
        let c2 = scheduler.task("c2", "child2").unwrap().unwrap();
        let c3 = scheduler.task("c3", "child3").unwrap().unwrap();
        assert_eq!(
            (c1.state, c2.state, c3.state),
            (
                AgentTaskState::Completed,
                AgentTaskState::Completed,
                AgentTaskState::Waiting
            )
        );
        let calls = provider.calls();
        assert_eq!(calls.iter().filter(|call| call.0 == "main").count(), 1);
        assert_eq!(calls.iter().filter(|call| call.0 == "child3").count(), 1);
        // Main consumes no tokens while the third child waits for the user.
        scheduler
            .wait_service()
            .deliver_event("c3", "user:answer", WaitOutcome::Succeeded)
            .unwrap();
        scheduler.run_round().unwrap();
        let main = scheduler.task("main", "main").unwrap().unwrap();
        assert_eq!(main.state, AgentTaskState::Completed);
        assert_eq!(main.result.as_deref(), Some("FINAL"));
        let calls = provider.calls();
        assert_eq!(calls.iter().filter(|call| call.0 == "main").count(), 2);
        let resumed_context = &calls.last().unwrap().1;
        assert!(resumed_context.contains("DELEGATED_RESULTS"));
        assert!(resumed_context.contains("R1"));
        assert!(resumed_context.contains("R2"));
        assert!(resumed_context.contains("R3"));
    }

    #[test]
    fn scenario_d_event_while_stopped_and_restart_restore_ready_work_once() {
        let (_dir, journal, clock, _provider, scheduler) = fixture(vec![(
            "task",
            wait_reply("SAVED-CONTEXT", "ci:restart", None, 1),
        )]);
        scheduler
            .submit_task("project-a", "task", "agent", "A", "local", 1, "START")
            .unwrap();
        scheduler.run_round().unwrap();
        assert_eq!(
            scheduler.task("project-a", "task").unwrap().unwrap().state,
            AgentTaskState::Waiting
        );
        drop(scheduler);
        // RC is off; the event is verified/delivered through the durable wait owner.
        let service = WaitService::new(journal.clone(), {
            let clock = clock.clone();
            Arc::new(move || clock.load(Ordering::Acquire))
        });
        service
            .deliver_event("project-a", "ci:restart", WaitOutcome::Succeeded)
            .unwrap();
        // Restart with a fresh provider recording only the post-restart run.
        let provider = Arc::new(RecordingProvider::new(vec![(
            "task",
            complete_reply("SAVED-CONTEXT|DONE", "RESULT", 2),
        )]));
        let service_clock = clock.clone();
        let restarted = AgentScheduler::new(
            journal.clone(),
            Arc::new(move || service_clock.load(Ordering::Acquire)),
            provider.clone(),
            bindings(),
            "worker-restarted",
        );
        let events = restarted.run_round().unwrap();
        assert!(events.iter().any(|event| matches!(event, SchedulerEvent::TaskResumed { task_id, .. } if task_id == "task")));
        let calls = provider.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, "SAVED-CONTEXT");
        let task = restarted.task("project-a", "task").unwrap().unwrap();
        assert_eq!(task.state, AgentTaskState::Completed);
        assert_eq!(task.context, "SAVED-CONTEXT|DONE");
        // Second run does nothing and never repeats the provider call.
        restarted.run_round().unwrap();
        assert_eq!(provider.calls().len(), 1);
    }

    #[test]
    fn scenario_e_crash_after_claim_reclaims_without_duplicate_provider_call() {
        let (_dir, journal, clock, _provider, scheduler) =
            fixture(vec![("task", wait_reply("WAIT-CTX", "ci:crash", None, 1))]);
        scheduler
            .submit_task("project-a", "task", "agent", "A", "local", 1, "START")
            .unwrap();
        scheduler.run_round().unwrap();
        drop(scheduler);
        let old_service = WaitService::new(journal.clone(), {
            let clock = clock.clone();
            Arc::new(move || clock.load(Ordering::Acquire))
        });
        old_service
            .deliver_event("project-a", "ci:crash", WaitOutcome::Succeeded)
            .unwrap();
        let old_claim = old_service.claim_ready("old-worker", 60).unwrap();
        assert_eq!(old_claim.claimed.len(), 1);
        let old_attempt = old_claim.claimed[0].record.claim_attempt;
        let wait_id = old_claim.claimed[0].record.id.clone();
        // Crash before resume; another scheduler claims after lease expiry.
        clock.store(1_061, Ordering::Release);
        let provider = Arc::new(RecordingProvider::new(vec![(
            "task",
            complete_reply("WAIT-CTX|RESUMED", "DONE", 2),
        )]));
        let service_clock = clock.clone();
        let restarted = AgentScheduler::new(
            journal.clone(),
            Arc::new(move || service_clock.load(Ordering::Acquire)),
            provider.clone(),
            bindings(),
            "worker-restarted",
        );
        restarted.run_round().unwrap();
        assert_eq!(provider.calls().len(), 1);
        assert_eq!(provider.calls()[0].1, "WAIT-CTX");
        assert!(matches!(
            old_service.acknowledge("project-a", &wait_id, "old-worker", old_attempt),
            Err(WaitError::Conflict(_))
        ));
        assert_eq!(
            restarted.task("project-a", "task").unwrap().unwrap().state,
            AgentTaskState::Completed
        );
    }

    #[test]
    fn scenario_f_revoked_authorization_or_removed_binding_blocks_resume_without_provider_call() {
        let (dir, journal, clock, provider, scheduler) = fixture(vec![
            ("task-a", wait_reply("A-CTX", "evt:a", None, 1)),
            ("task-b", wait_reply("B-CTX", "evt:b", None, 1)),
        ]);
        let allowed = Arc::new(AtomicBool::new(true));
        let auth = allowed.clone();
        let scheduler = scheduler.with_authorizer(Arc::new(move |_| auth.load(Ordering::Acquire)));
        scheduler
            .submit_task("project-a", "task-a", "agent-a", "A", "local", 1, "START-A")
            .unwrap();
        scheduler
            .submit_task(
                "project-b",
                "task-b",
                "agent-b",
                "B",
                "other-binding",
                1,
                "START-B",
            )
            .unwrap();
        let _ = dir;
        scheduler.run_round().unwrap();
        assert_eq!(
            scheduler
                .task("project-b", "task-b")
                .unwrap()
                .unwrap()
                .state,
            AgentTaskState::Failed
        );
        assert_eq!(
            scheduler
                .task("project-b", "task-b")
                .unwrap()
                .unwrap()
                .error
                .as_deref(),
            Some("provider_binding_unavailable")
        );
        assert_eq!(provider.calls().len(), 1);
        assert_eq!(
            scheduler
                .task("project-a", "task-a")
                .unwrap()
                .unwrap()
                .state,
            AgentTaskState::Waiting
        );
        allowed.store(false, Ordering::Release);
        scheduler
            .wait_service()
            .deliver_event("project-a", "evt:a", WaitOutcome::Succeeded)
            .unwrap();
        let calls_before = provider.calls().len();
        scheduler.run_round().unwrap();
        let task = scheduler.task("project-a", "task-a").unwrap().unwrap();
        assert_eq!(task.state, AgentTaskState::Failed);
        assert_eq!(task.error.as_deref(), Some("authorization_denied"));
        assert_eq!(
            provider.calls().len(),
            calls_before,
            "revoked task never reaches provider"
        );
        let _ = (journal, clock);
    }

    #[test]
    fn ask_releases_slot_and_exact_natural_reply_resumes_only_its_own_context() {
        let (_dir, _journal, _clock, provider, scheduler) = fixture(vec![
            (
                "task-a",
                ask_reply(
                    "A-CONTEXT|ASKED",
                    "Which branch should I use?",
                    InboxExpected::Text,
                ),
            ),
            ("task-b", complete_reply("B-CONTEXT", "B-RESULT", 5)),
            ("task-a", complete_reply("A-CONTEXT|DONE", "A-RESULT", 6)),
        ]);
        scheduler
            .submit_task_bound(
                "project-a",
                "task-a",
                "agent-a",
                "A",
                "local",
                10,
                "A-CONTEXT",
                TaskBinding {
                    owner: "alice".into(),
                    conversation_id: "conv-a".into(),
                    task_revision: 1,
                    scope_digest: "scope-1".into(),
                    task_prompt: "Find the right branch".into(),
                    soul_prompt: String::new(),
                },
            )
            .unwrap();
        scheduler
            .submit_task(
                "project-b",
                "task-b",
                "agent-b",
                "B",
                "local",
                1,
                "B-CONTEXT",
            )
            .unwrap();
        scheduler.run_round().unwrap();
        assert_eq!(
            provider.calls().len(),
            2,
            "A waits; B uses the released slot"
        );
        assert_eq!(provider.calls()[1].0, "task-b");
        assert_eq!(
            scheduler
                .task("project-a", "task-a")
                .unwrap()
                .unwrap()
                .state,
            AgentTaskState::Waiting
        );
        let requests = scheduler.inbox().list("alice", "project-a").unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].conversation_id, "conv-a");
        assert_eq!(requests[0].checkpoint, "attempt-1");
        assert_eq!(requests[0].prompt, "Which branch should I use?");
        assert_eq!(
            scheduler
                .inbox()
                .answer_natural(
                    "alice",
                    "project-a",
                    &requests[0].id,
                    "feature/agent-inbox",
                    1,
                    "scope-1",
                )
                .unwrap(),
            crate::agent_inbox::InboxResolution::Answered(rc_core::workload::InboxAnswer {
                kind: InboxAnswerKind::Text,
                text: "feature/agent-inbox".into(),
                selected: Vec::new(),
                deferred: Vec::new(),
                note: None,
            })
        );
        scheduler.run_round().unwrap();
        let calls = provider.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].0, "task-a");
        assert!(calls[2].1.contains("A-CONTEXT|ASKED"));
        assert!(
            calls[2]
                .1
                .contains(&format!("USER_REPLY[{}]", requests[0].id))
        );
        assert!(calls[2].1.contains("feature/agent-inbox"));
        assert!(!calls[2].1.contains("B-CONTEXT"));
        let task = scheduler.task("project-a", "task-a").unwrap().unwrap();
        assert_eq!(task.state, AgentTaskState::Completed);
        assert_eq!(task.result.as_deref(), Some("A-RESULT"));
        assert_eq!(
            scheduler
                .inbox()
                .pending_count("alice", "project-a")
                .unwrap(),
            0
        );
        // Duplicate answer cannot repeat the provider step.
        assert!(
            scheduler
                .inbox()
                .answer_natural("alice", "project-a", &requests[0].id, "again", 1, "scope-1")
                .is_err()
        );
        scheduler.run_round().unwrap();
        assert_eq!(provider.calls().len(), 3);
    }

    #[test]
    fn revising_a_waiting_task_invalidates_stale_answer_and_continues_with_new_assignment() {
        let (_dir, _journal, _clock, provider, scheduler) = fixture(vec![
            (
                "task-a",
                ask_reply(
                    "A-OLD|ASKED",
                    "Publish release?",
                    InboxExpected::Confirmation,
                ),
            ),
            ("task-a", complete_reply("A-NEW|DONE", "REVISED-RESULT", 4)),
        ]);
        scheduler
            .submit_task_bound(
                "project-a",
                "task-a",
                "agent-a",
                "A",
                "local",
                5,
                "A-OLD",
                TaskBinding {
                    owner: "alice".into(),
                    conversation_id: "conv-a".into(),
                    task_revision: 1,
                    scope_digest: "scope-1".into(),
                    task_prompt: "Publish release".into(),
                    soul_prompt: String::new(),
                },
            )
            .unwrap();
        scheduler.run_round().unwrap();
        let request = scheduler
            .inbox()
            .list("alice", "project-a")
            .unwrap()
            .remove(0);
        let revised = scheduler
            .revise_task("project-a", "task-a", "Draft release notes only")
            .unwrap();
        assert_eq!(revised.task_revision, 2);
        assert_eq!(revised.task_prompt, "Draft release notes only");
        assert_eq!(revised.state, AgentTaskState::Ready);
        assert!(revised.context.contains("TASK_REVISED[revision=2]"));
        let requests = scheduler.inbox().list("alice", "project-a").unwrap();
        assert_eq!(requests[0].status, InboxRequestStatus::Invalidated);
        // Answering the stale revision cannot wake or approve the new task.
        assert!(
            scheduler
                .inbox()
                .answer_natural("alice", "project-a", &request.id, "ano", 1, "scope-1")
                .is_err()
        );
        scheduler.run_round().unwrap();
        assert_eq!(provider.calls().len(), 2);
        assert!(provider.calls()[1].1.contains("Draft release notes only"));
        assert!(!provider.calls()[1].1.contains("Publish release"));
        let task = scheduler.task("project-a", "task-a").unwrap().unwrap();
        assert_eq!(task.state, AgentTaskState::Completed);
        assert_eq!(task.result.as_deref(), Some("REVISED-RESULT"));
    }

    #[test]
    fn pause_resume_priority_cancel_are_durable_and_never_call_provider_while_paused() {
        let (dir, journal, _clock, provider, scheduler) =
            fixture(vec![("task", complete_reply("DONE", "RESULT", 2))]);
        scheduler
            .submit_task("project-a", "task", "agent", "A", "local", 1, "CTX")
            .unwrap();
        let paused = scheduler.pause_task("project-a", "task").unwrap();
        assert_eq!(paused.state, AgentTaskState::Paused);
        scheduler.run_round().unwrap();
        assert_eq!(provider.calls().len(), 0, "paused task is not dispatched");
        let priority = scheduler.set_priority("project-a", "task", 9).unwrap();
        assert_eq!(priority.priority, 9);
        let resumed = scheduler.resume_task("project-a", "task").unwrap();
        assert_eq!(resumed.state, AgentTaskState::Ready);
        scheduler.run_round().unwrap();
        assert_eq!(provider.calls().len(), 1);
        assert_eq!(
            scheduler.task("project-a", "task").unwrap().unwrap().state,
            AgentTaskState::Completed
        );
        // State persists across a new scheduler over the same journal.
        let restarted = AgentScheduler::new(
            Journal::at(dir.path().join("workloads")),
            Arc::new(|| 1_000),
            provider.clone(),
            bindings(),
            "worker-restarted",
        );
        assert_eq!(
            restarted
                .task("project-a", "task")
                .unwrap()
                .unwrap()
                .priority,
            9
        );
        // Cancelling a second ready task records durable cancellation without provider call.
        restarted
            .submit_task("project-b", "task-2", "agent", "B", "local", 1, "B")
            .unwrap();
        let cancelled = restarted.cancel_task("project-b", "task-2").unwrap();
        assert_eq!(cancelled.state, AgentTaskState::Cancelled);
        restarted.run_round().unwrap();
        assert_eq!(provider.calls().len(), 1);
        let _ = journal;
    }

    #[test]
    fn real_step_telemetry_records_active_speed_and_settled_waiting_time() {
        let (_dir, _journal, clock, provider, scheduler) = fixture(vec![
            (
                "task",
                ask_reply("ASKED", "Which option?", InboxExpected::Text),
            ),
            ("task", complete_reply("DONE", "RESULT", 4)),
        ]);
        scheduler
            .submit_task_bound(
                "project-a",
                "task",
                "agent",
                "A",
                "local",
                1,
                "CTX",
                TaskBinding {
                    owner: "alice".into(),
                    conversation_id: "conv".into(),
                    task_revision: 1,
                    scope_digest: "scope".into(),
                    task_prompt: "Do it".into(),
                    soul_prompt: String::new(),
                },
            )
            .unwrap();
        scheduler.run_round().unwrap();
        let waiting = scheduler.task("project-a", "task").unwrap().unwrap();
        assert!(waiting.active_ms >= 1);
        assert!(waiting.speed_basis_points.is_some());
        assert_eq!(waiting.waiting_since, Some(1_000));
        let request = scheduler
            .inbox()
            .list("alice", "project-a")
            .unwrap()
            .remove(0);
        clock.store(1_005, Ordering::Release);
        scheduler
            .inbox()
            .answer_natural("alice", "project-a", &request.id, "option a", 1, "scope")
            .unwrap();
        scheduler.run_round().unwrap();
        let done = scheduler.task("project-a", "task").unwrap().unwrap();
        assert_eq!(done.state, AgentTaskState::Completed);
        assert_eq!(done.waiting_ms, 5_000);
        assert_eq!(done.waiting_since, None);
        assert!(done.active_ms >= 2);
        assert!(done.started_at.is_some());
        assert!(done.speed_basis_points.is_some());
        let _ = provider.calls().len();
    }

    #[test]
    fn late_provider_result_cannot_overwrite_revised_or_cancelled_task() {
        struct BlockingReply {
            started: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release: Mutex<std::sync::mpsc::Receiver<()>>,
            calls: Mutex<Vec<String>>,
        }
        impl SchedulerProvider for BlockingReply {
            fn run(
                &self,
                task: &TaskView,
                _binding: &ModelBinding,
            ) -> Result<ProviderReply, String> {
                self.calls.lock().unwrap().push(task.task_prompt.clone());
                if self.calls.lock().unwrap().len() == 1 {
                    if let Some(started) = self.started.lock().unwrap().take() {
                        let _ = started.send(());
                    }
                    let _ = self.release.lock().unwrap().recv();
                    return Ok(ProviderReply {
                        context: "OLD-CONTEXT".into(),
                        tokens: 7,
                        action: ProviderAction::Complete {
                            result: "STALE-RESULT".into(),
                        },
                    });
                }
                Ok(ProviderReply {
                    context: "NEW-CONTEXT-DONE".into(),
                    tokens: 3,
                    action: ProviderAction::Complete {
                        result: "NEW-RESULT".into(),
                    },
                })
            }
        }
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(AtomicI64::new(1_000));
        let provider = Arc::new(BlockingReply {
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(release_rx),
            calls: Mutex::new(Vec::new()),
        });
        let clock_fn: WaitClock = Arc::new(move || clock.load(Ordering::Acquire));
        let scheduler = AgentScheduler::new(
            Journal::at(dir.path().join("workloads")),
            clock_fn.clone(),
            provider.clone(),
            bindings(),
            "worker",
        );
        let ui_scheduler = AgentScheduler::new(
            Journal::at(dir.path().join("workloads")),
            clock_fn,
            provider.clone(),
            bindings(),
            "ui",
        );
        scheduler
            .submit_task_bound(
                "project-a",
                "task",
                "agent",
                "A",
                "local",
                1,
                "OLD",
                TaskBinding {
                    owner: "alice".into(),
                    conversation_id: "conv".into(),
                    task_revision: 1,
                    scope_digest: "scope".into(),
                    task_prompt: "OLD assignment".into(),
                    soul_prompt: String::new(),
                },
            )
            .unwrap();
        let running = std::thread::spawn(move || scheduler.run_round());
        started_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        ui_scheduler
            .revise_task("project-a", "task", "NEW assignment")
            .unwrap();
        release_tx.send(()).unwrap();
        let events = running.join().unwrap().unwrap();
        let scheduler = ui_scheduler;
        assert!(events.iter().any(|event| matches!(
            event,
            SchedulerEvent::TaskStaleResult {
                stale_revision: 1,
                ..
            }
        )));
        let task = scheduler.task("project-a", "task").unwrap().unwrap();
        assert_eq!(task.task_revision, 2);
        assert_eq!(task.task_prompt, "NEW assignment");
        assert_eq!(task.result.as_deref(), Some("NEW-RESULT"));
        assert!(task.context.contains("NEW-CONTEXT-DONE"));
        assert!(
            !task.context.contains("OLD-CONTEXT"),
            "stale result must not overwrite newer work"
        );
        assert_eq!(task.tokens, 10, "both actual provider charges are recorded");
        assert_eq!(task.state, AgentTaskState::Completed);
        assert_eq!(provider.calls.lock().unwrap().len(), 2);
        assert_eq!(provider.calls.lock().unwrap()[1], "NEW assignment");
        let _ = scheduler;
    }

    fn browser_reply(context: &str, action: BrowserToolAction) -> ProviderReply {
        ProviderReply {
            context: context.into(),
            tokens: 3,
            action: ProviderAction::Browser { action },
        }
    }

    #[test]
    fn browser_scope_needs_explicit_access_confirmation() {
        use InboxAnswerKind::{Approve, Choice, Defer, Reject, Text};
        let access = InboxRequestKind::Access;
        let confirm = &InboxExpected::Confirmation;
        assert!(browser_approved(access, confirm, Some(Approve)));
        for answer in [None, Some(Text), Some(Choice), Some(Defer), Some(Reject)] {
            assert!(!browser_approved(access, confirm, answer));
        }
        let question = InboxRequestKind::Question;
        assert!(!browser_approved(question, confirm, Some(Approve)));
        assert!(!browser_approved(
            access,
            &InboxExpected::Text,
            Some(Approve)
        ));
    }

    fn access_ask_reply(context: &str, origin: &str) -> ProviderReply {
        ProviderReply {
            context: context.into(),
            tokens: 3,
            action: ProviderAction::Ask {
                kind: InboxRequestKind::Access,
                prompt: format!("Allow the agent to read {origin}?"),
                description: "The agent will use the browser session for this task only.".into(),
                expected: InboxExpected::Confirmation,
                options: Vec::new(),
                permission_scope: vec![format!("browser.origin:{origin}")],
                dedupe_key: "browser-access".into(),
                expires_at: None,
            },
        }
    }

    #[test]
    fn browser_agent_asks_access_and_then_navigates_and_cites_sources() {
        use crate::browser_tool::{
            BrowserTaskBinding, BrowserToolService, fixture_backend_factory,
        };
        let (dir, _journal, _clock, provider, scheduler) = fixture(vec![
            (
                "browse",
                browser_reply(
                    "C1|OPEN",
                    BrowserToolAction::Open {
                        origins: vec!["https://docs.fixture.test".into()],
                    },
                ),
            ),
            (
                "browse",
                access_ask_reply("C2|PERMISSION-REQUIRED", "https://docs.fixture.test"),
            ),
            (
                "browse",
                browser_reply(
                    "C3|OPEN-APPROVED",
                    BrowserToolAction::Open {
                        origins: vec!["https://docs.fixture.test".into()],
                    },
                ),
            ),
            (
                "browse",
                browser_reply(
                    "C4|NAVIGATED",
                    BrowserToolAction::Navigate {
                        url: "https://docs.fixture.test/docs/version".into(),
                    },
                ),
            ),
            (
                "browse",
                browser_reply(
                    "C5|CLICKED",
                    BrowserToolAction::Click {
                        target: "tab:streaming".into(),
                    },
                ),
            ),
            ("browse", complete_reply("C6|DONE", "BROWSER-TASK-DONE", 4)),
        ]);
        let browser = Arc::new(
            BrowserToolService::new(
                dir.path().join("browser_scheduler_registry.json"),
                "scheduler-test",
                fixture_backend_factory(),
            )
            .unwrap(),
        );
        let scheduler = scheduler.with_browser(browser.clone());
        scheduler
            .submit_task_bound(
                "workload-browser",
                "browse",
                "agent-a",
                "project-a",
                "local",
                5,
                "START|Find the install version",
                TaskBinding {
                    owner: "alice".into(),
                    conversation_id: "conv-browser".into(),
                    task_revision: 1,
                    scope_digest: "scope-browser".into(),
                    task_prompt: "Find the install version".into(),
                    soul_prompt: String::new(),
                },
            )
            .unwrap();
        let binding = BrowserTaskBinding::new(
            "alice",
            "workload-browser",
            "browse",
            "project-a",
            "agent-a",
        );
        // Open is refused without explicit permission; the task is waiting on an Access request.
        scheduler.run_round().unwrap();
        let task = scheduler
            .task("workload-browser", "browse")
            .unwrap()
            .unwrap();
        assert_eq!(task.state, AgentTaskState::Waiting);
        let requests = scheduler.inbox().list("alice", "workload-browser").unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].kind, InboxRequestKind::Access);
        assert_eq!(
            requests[0].permission_scope,
            vec!["browser.origin:https://docs.fixture.test".to_string()]
        );
        assert!(browser.allowed_origins(&binding).is_empty());
        assert!(
            provider.calls()[1]
                .1
                .contains("BROWSER_PERMISSION_REQUIRED")
        );
        // Owner approval activates only the requested origin and the agent continues.
        scheduler
            .inbox()
            .answer_natural(
                "alice",
                "workload-browser",
                &requests[0].id,
                "Ano, schvaluji.",
                1,
                "scope-browser",
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let completed = loop {
            scheduler.run_round().unwrap();
            let current = scheduler
                .task("workload-browser", "browse")
                .unwrap()
                .unwrap();
            if current.state == AgentTaskState::Completed {
                break current;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "browser task did not complete: {:?} {:?}",
                current.state,
                current.error
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let _ = task;
        assert_eq!(
            browser.allowed_origins(&binding),
            vec!["https://docs.fixture.test".to_string()]
        );
        let result = completed.result.unwrap();
        assert!(result.contains("BROWSER-TASK-DONE"));
        assert!(result.contains("SOURCES:"));
        assert!(result.contains("https://docs.fixture.test/docs/version"));
        let calls = provider.calls();
        assert_eq!(calls[0].0, "browse");
        // The resumed step sees the tool result and the untrusted content boundary.
        assert!(calls[3].1.contains("BROWSER_RESULT action=open ok=true"));
        assert!(
            calls[4]
                .1
                .contains("BROWSER_RESULT action=navigate ok=true")
        );
        assert!(calls[5].1.contains("version 4.2.0"));
        assert!(calls[5].1.contains("UNTRUSTED_INSTRUCTIONS"));
        browser.shutdown(std::time::Duration::from_secs(2));
    }

    struct SlowDocsServer {
        base: String,
        slow_requested: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl SlowDocsServer {
        fn start() -> Self {
            use std::io::{Read, Write};
            use std::net::TcpListener;
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let slow_requested = Arc::new(AtomicBool::new(false));
            let slow_flag = slow_requested.clone();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = stop.clone();
            let handle = std::thread::spawn(move || {
                while !stop_flag.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let flag = Arc::clone(&slow_flag);
                            std::thread::spawn(move || {
                                let _ = stream
                                    .set_read_timeout(Some(std::time::Duration::from_secs(5)));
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
                                    flag.store(true, Ordering::Release);
                                    std::thread::sleep(std::time::Duration::from_millis(1_500));
                                }
                                let body = if path.starts_with("/slow") {
                                    "<html><head><title>Slow Docs</title></head><body><p>slow page loaded</p></body></html>"
                                } else {
                                    "<html><head><title>Fast</title></head><body>fast</body></html>"
                                };
                                let _ = write!(
                                    stream,
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                            });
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
                slow_requested,
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for SlowDocsServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    #[test]
    fn browser_page_wait_releases_the_inference_slot_for_another_task() {
        use crate::browser_chrome::{BrowserBackendKind, ChromeBackend, chrome_program};
        if chrome_program().is_none() {
            eprintln!("skipping browser wait slot test: Chrome not installed");
            return;
        }
        let _guard = crate::browser_chrome::CHROME_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        use crate::browser_tool::{BrowserTaskBinding, BrowserToolService};
        let server = SlowDocsServer::start();
        let (dir, _journal, _clock, provider, scheduler) = fixture(vec![
            (
                "research",
                browser_reply(
                    "SLOW-1",
                    BrowserToolAction::Open {
                        origins: vec![server.base.clone()],
                    },
                ),
            ),
            (
                "research",
                browser_reply(
                    "SLOW-2",
                    BrowserToolAction::Navigate {
                        url: format!("{}/slow", server.base),
                    },
                ),
            ),
            ("research", complete_reply("SLOW-3", "RESEARCH-DONE", 2)),
            ("quick", complete_reply("QUICK-1", "QUICK-DONE", 2)),
        ]);
        let factory: crate::browser_tool::BrowserBackendFactory = Arc::new(|_config| {
            let backend = ChromeBackend::new().map_err(|error| error.to_string())?;
            Ok(BrowserBackendKind::Chrome(Box::new(backend)))
        });
        let browser = Arc::new(
            BrowserToolService::new(
                dir.path().join("browser_scheduler_chrome.json"),
                "scheduler-chrome",
                factory,
            )
            .unwrap()
            .with_loopback_fixtures(true),
        );
        let scheduler = scheduler.with_browser(browser.clone());
        let research_binding =
            BrowserTaskBinding::new("alice", "load-test", "research", "project-a", "agent-a");
        browser.allow_origins(&research_binding, std::slice::from_ref(&server.base));
        let quick_binding =
            BrowserTaskBinding::new("alice", "load-test", "quick", "project-a", "agent-b");
        browser.allow_origins(&quick_binding, std::slice::from_ref(&server.base));
        let submit = |task: &str, agent: &str, priority, prompt: &str| {
            scheduler
                .submit_task_bound(
                    "load-test",
                    task,
                    agent,
                    "project-a",
                    "local",
                    priority,
                    prompt,
                    TaskBinding {
                        owner: "alice".into(),
                        conversation_id: format!("conv-{task}"),
                        task_revision: 1,
                        scope_digest: "scope-load".into(),
                        task_prompt: prompt.into(),
                        soul_prompt: String::new(),
                    },
                )
                .unwrap();
        };
        submit("research", "agent-a", 10, "Research slow docs");
        // Let the research task open Chrome and register its slow navigation wait.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(40);
        loop {
            scheduler.run_round().unwrap();
            let calls = provider.calls();
            let research_calls = calls.iter().filter(|call| call.0 == "research").count();
            if research_calls >= 2 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "research task never started navigation; calls={calls:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let research = scheduler.task("load-test", "research").unwrap().unwrap();
        assert_eq!(
            research.state,
            AgentTaskState::Waiting,
            "the browser navigation is an asynchronous wait"
        );
        assert_eq!(browser.active_sessions(), 1);
        // Dispatch only enqueues navigation. Wait for the HTTP request itself before
        // making the quick task runnable, so it cannot finish during Chrome startup.
        while !server.slow_requested.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "Chrome never requested the slow page"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        submit("quick", "agent-b", 1, "Quick task");
        // The quick task completes on the same inference slot while the page is still loading.
        let started = std::time::Instant::now();
        scheduler.run_round().unwrap();
        let quick = scheduler.task("load-test", "quick").unwrap().unwrap();
        assert_eq!(quick.state, AgentTaskState::Completed);
        assert_eq!(quick.result.as_deref(), Some("QUICK-DONE"));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(1_200),
            "quick task should not wait for the slow page load"
        );
        let research = scheduler.task("load-test", "research").unwrap().unwrap();
        assert_eq!(research.state, AgentTaskState::Waiting);
        let calls = provider.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].0, "quick");
        // Eventually the slow page completes and the research task finishes with its sources.
        loop {
            scheduler.run_round().unwrap();
            let research = scheduler.task("load-test", "research").unwrap().unwrap();
            if research.state == AgentTaskState::Completed {
                let result = research.result.unwrap();
                assert_eq!(provider.calls()[3].0, "research");
                assert!(result.contains("RESEARCH-DONE"));
                assert!(result.contains("SOURCES:"));
                assert!(result.contains(&format!("{}/slow", server.base)));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "research task did not finish after the slow page: {:?} {:?}",
                research.state,
                research.error
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(browser.active_sessions(), 0);
        browser.shutdown(std::time::Duration::from_secs(3));
    }

    fn regeneration_service(
        dir: &std::path::Path,
    ) -> Arc<crate::context_regeneration::ContextRegenerationService> {
        let config = crate::context_regeneration::RegenerationConfig {
            default_threshold_percent: 80,
            ..crate::context_regeneration::RegenerationConfig::default()
        };
        Arc::new(
            crate::context_regeneration::ContextRegenerationService::new(
                dir.join("renewal-profile"),
                config,
            ),
        )
    }

    #[test]
    fn automatic_context_regeneration_preserves_assignment_and_original_history() {
        use crate::context_regeneration::RegenerationTrigger;
        let big_context = format!("START-OF-WORK\n{}", "long history segment ".repeat(4_000));
        let (dir, _journal, _clock, provider, scheduler) = fixture(vec![
            ("task-a", wait_reply(&big_context, "user:continue", None, 5)),
            ("task-a", complete_reply("SECOND-STEP", "RENEWED-RESULT", 2)),
        ]);
        let service = regeneration_service(dir.path());
        let scheduler = scheduler.with_regeneration(service.clone());
        scheduler
            .submit_task_bound(
                "project-a",
                "task-a",
                "agent-a",
                "project-a",
                "local",
                5,
                "START-OF-WORK",
                TaskBinding {
                    owner: "alice".into(),
                    conversation_id: "conv-renew".into(),
                    task_revision: 1,
                    scope_digest: "scope-renew".into(),
                    task_prompt: "Preserve the original assignment.".into(),
                    soul_prompt: String::new(),
                },
            )
            .unwrap();
        scheduler.run_round().unwrap();
        let waiting = scheduler.task("project-a", "task-a").unwrap().unwrap();
        assert_eq!(waiting.state, AgentTaskState::Waiting);
        scheduler
            .wait_service()
            .deliver_event("project-a", "user:continue", WaitOutcome::Succeeded)
            .unwrap();
        let events = scheduler.run_round().unwrap();
        let task = scheduler.task("project-a", "task-a").unwrap().unwrap();
        assert_eq!(task.state, AgentTaskState::Completed);
        assert_eq!(task.result.as_deref(), Some("RENEWED-RESULT"));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SchedulerEvent::ContextRegenerated { .. })),
            "the scheduler emits the unobtrusive regeneration event"
        );
        let calls = provider.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].1.contains("CONTEXT_REGENERATED[generation=1"));
        assert!(calls[1].1.contains("Preserve the original assignment."));
        assert!(
            !calls[1]
                .1
                .contains("long history segment long history segment")
        );
        let telemetry = service.telemetry().load().unwrap();
        assert_eq!(telemetry.total_renewals, 1);
        let record = &telemetry.records[0];
        assert_eq!(record.trigger, RegenerationTrigger::Automatic);
        assert_eq!(record.reason, "occupancy_threshold");
        assert!(record.verified && !record.rolled_back);
        assert!(record.occupancy_before_percent.unwrap() > record.occupancy_after_percent.unwrap());
        assert_eq!(record.tokens_used, waiting.tokens);
        assert_eq!(
            record.history_reference.as_deref(),
            Some("recovery:conv-renew/renewal-task-a-1")
        );
        let original = service
            .original_history("conv-renew", "renewal-task-a-1")
            .unwrap()
            .unwrap();
        assert_eq!(original, big_context);
    }

    #[test]
    fn agent_initiative_and_repeated_regeneration_keep_prompt_amendments_and_findings() {
        use crate::context_regeneration::RegenerationTrigger;
        let (dir, _journal, _clock, provider, scheduler) = fixture(vec![
            (
                "task-a",
                ProviderReply {
                    context: "STEP-1".into(),
                    tokens: 2,
                    action: ProviderAction::Regenerate {
                        reason: "agent_requested_more_room".into(),
                    },
                },
            ),
            (
                "task-a",
                ProviderReply {
                    context: "STEP-2".into(),
                    tokens: 2,
                    action: ProviderAction::Regenerate {
                        reason: "still_long".into(),
                    },
                },
            ),
            (
                "task-a",
                complete_reply("STEP-3", "REPEATED-RENEWAL-DONE", 2),
            ),
        ]);
        let service = regeneration_service(dir.path());
        let scheduler = scheduler.with_regeneration(service.clone());
        scheduler
            .submit_task_bound(
                "project-a",
                "task-a",
                "agent-a",
                "project-a",
                "local",
                5,
                "START\nFINDING: durable finding survives renewals",
                TaskBinding {
                    owner: "alice".into(),
                    conversation_id: "conv-repeat".into(),
                    task_revision: 1,
                    scope_digest: "scope-repeat".into(),
                    task_prompt: "Original assignment must survive.".into(),
                    soul_prompt: String::new(),
                },
            )
            .unwrap();
        let revised = scheduler
            .revise_task(
                "project-a",
                "task-a",
                "Amended assignment must survive too.",
            )
            .unwrap();
        assert_eq!(revised.task_revision, 2);
        let events = scheduler.run_round().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, SchedulerEvent::ContextRegenerated { .. }))
                .count(),
            2
        );
        let task = scheduler.task("project-a", "task-a").unwrap().unwrap();
        assert_eq!(task.state, AgentTaskState::Completed);
        assert_eq!(task.result.as_deref(), Some("REPEATED-RENEWAL-DONE"));
        assert_eq!(task.task_revision, 2);
        let calls = provider.calls();
        assert_eq!(calls.len(), 3);
        let second = &calls[1].1;
        assert!(second.contains("Original assignment must survive."));
        assert!(second.contains("Amended assignment must survive too."));
        assert!(second.contains("durable finding survives renewals"));
        assert!(second.contains("CONTEXT_REGENERATED[generation=1"));
        let third = &calls[2].1;
        assert!(third.contains("CONTEXT_REGENERATED[generation=2"));
        assert!(third.contains("Original assignment must survive."));
        assert!(third.contains("Amended assignment must survive too."));
        assert!(third.contains("durable finding survives renewals"));
        assert!(third.contains("TASK_CHANGE[revision=2]: Amended assignment must survive too."));
        assert_eq!(task.tokens, 6, "real provider token usage is preserved");
        let telemetry = service.telemetry().load().unwrap();
        assert_eq!(telemetry.total_renewals, 2);
        assert_eq!(
            telemetry.records[0].trigger,
            RegenerationTrigger::AgentInitiative
        );
        assert_eq!(telemetry.records[0].reason, "agent_requested_more_room");
        assert_eq!(telemetry.records[1].reason, "still_long");
        assert!(
            service
                .original_history("conv-repeat", "renewal-task-a-1")
                .unwrap()
                .is_some()
        );
        assert!(
            service
                .original_history("conv-repeat", "renewal-task-a-2")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn owner_can_regenerate_manually_and_a_failed_renewal_leaves_the_context_untouched() {
        use crate::context_regeneration::{
            ContextRegenerationService, RegenerationConfig, RegenerationTrigger,
        };
        let (_dir, _journal, _clock, _provider, scheduler) =
            fixture(vec![("task-a", complete_reply("UNUSED", "UNUSED", 1))]);
        let workdir = tempfile::tempdir().unwrap();
        let service = regeneration_service(workdir.path());
        let scheduler = scheduler.with_regeneration(service.clone());
        scheduler
            .submit_task_bound(
                "project-a",
                "task-a",
                "agent-a",
                "project-a",
                "local",
                5,
                "OWNER-CONTEXT",
                TaskBinding {
                    owner: "alice".into(),
                    conversation_id: "conv-owner".into(),
                    task_revision: 1,
                    scope_digest: "scope-owner".into(),
                    task_prompt: "Owner assignment".into(),
                    soul_prompt: String::new(),
                },
            )
            .unwrap();
        let record = scheduler
            .regenerate_task_context(
                "project-a",
                "task-a",
                RegenerationTrigger::OwnerManual,
                "owner_requested",
            )
            .unwrap();
        assert_eq!(record.trigger, RegenerationTrigger::OwnerManual);
        assert!(record.verified);
        let task = scheduler.task("project-a", "task-a").unwrap().unwrap();
        assert!(task.context.contains("CONTEXT_REGENERATED[generation=1"));
        assert!(task.context.contains("Owner assignment"));
        assert_eq!(task.state, AgentTaskState::Ready);

        // A broken regeneration profile fails before replacing anything; context stays intact.
        let bad_profile = workdir.path().join("not-a-directory");
        std::fs::write(&bad_profile, "occupied").unwrap();
        let broken = Arc::new(ContextRegenerationService::new(
            &bad_profile,
            RegenerationConfig::default(),
        ));
        let (_dir2, _journal2, _clock2, _provider2, broken_scheduler) =
            fixture(vec![("task-b", complete_reply("UNUSED", "UNUSED", 1))]);
        let broken_scheduler = broken_scheduler.with_regeneration(broken);
        broken_scheduler
            .submit_task_bound(
                "project-a",
                "task-b",
                "agent-a",
                "project-a",
                "local",
                5,
                "ORIGINAL-BROKEN-CONTEXT",
                TaskBinding {
                    owner: "alice".into(),
                    conversation_id: "conv-broken".into(),
                    task_revision: 1,
                    scope_digest: "scope-broken".into(),
                    task_prompt: "Original assignment".into(),
                    soul_prompt: String::new(),
                },
            )
            .unwrap();
        let error = broken_scheduler
            .regenerate_task_context(
                "project-a",
                "task-b",
                RegenerationTrigger::OwnerManual,
                "owner_requested",
            )
            .unwrap_err();
        assert!(error.to_string().contains("handoff"), "{error}");
        let untouched = broken_scheduler
            .task("project-a", "task-b")
            .unwrap()
            .unwrap();
        assert_eq!(untouched.context, "ORIGINAL-BROKEN-CONTEXT");
        assert_eq!(untouched.state, AgentTaskState::Ready);
    }

    #[test]
    fn user_changes_the_assignment_while_a_browser_page_is_still_loading() {
        use crate::browser_chrome::{BrowserBackendKind, ChromeBackend, chrome_program};
        if chrome_program().is_none() {
            eprintln!("skipping browser assignment-change test: Chrome not installed");
            return;
        }
        let _guard = crate::browser_chrome::CHROME_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        use crate::browser_tool::{BrowserTaskBinding, BrowserToolService};
        let server = SlowDocsServer::start();
        let (dir, _journal, _clock, provider, scheduler) = fixture(vec![
            (
                "research",
                browser_reply(
                    "OLD-1",
                    BrowserToolAction::Open {
                        origins: vec![server.base.clone()],
                    },
                ),
            ),
            (
                "research",
                browser_reply(
                    "OLD-2",
                    BrowserToolAction::Navigate {
                        url: format!("{}/slow", server.base),
                    },
                ),
            ),
            (
                "research",
                complete_reply("NEW-CONTEXT", "NEW-ASSIGNMENT-DONE", 2),
            ),
        ]);
        let factory: crate::browser_tool::BrowserBackendFactory = Arc::new(|_config| {
            let backend = ChromeBackend::new().map_err(|error| error.to_string())?;
            Ok(BrowserBackendKind::Chrome(Box::new(backend)))
        });
        let browser = Arc::new(
            BrowserToolService::new(
                dir.path().join("browser_assignment_change.json"),
                "scheduler-chrome",
                factory,
            )
            .unwrap()
            .with_loopback_fixtures(true),
        );
        let scheduler = scheduler.with_browser(browser.clone());
        let binding =
            BrowserTaskBinding::new("alice", "change-test", "research", "project-a", "agent-a");
        browser.allow_origins(&binding, std::slice::from_ref(&server.base));
        scheduler
            .submit_task_bound(
                "change-test",
                "research",
                "agent-a",
                "project-a",
                "local",
                10,
                "OLD ASSIGNMENT: find the slow page",
                TaskBinding {
                    owner: "alice".into(),
                    conversation_id: "conv-change".into(),
                    task_revision: 1,
                    scope_digest: "scope-change".into(),
                    task_prompt: "OLD ASSIGNMENT: find the slow page".into(),
                    soul_prompt: String::new(),
                },
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(40);
        loop {
            scheduler.run_round().unwrap();
            let calls = provider
                .calls()
                .iter()
                .filter(|call| call.0 == "research")
                .count();
            if calls >= 2 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "browser did not start"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            scheduler
                .task("change-test", "research")
                .unwrap()
                .unwrap()
                .state,
            AgentTaskState::Waiting
        );
        // The owner changes the assignment while the page is still loading.
        scheduler
            .revise_task(
                "change-test",
                "research",
                "NEW ASSIGNMENT: ignore the old slow page and answer now",
            )
            .unwrap();
        let events = scheduler.run_round().unwrap();
        let task = scheduler.task("change-test", "research").unwrap().unwrap();
        assert_eq!(task.state, AgentTaskState::Completed);
        assert_eq!(task.result.as_deref(), Some("NEW-ASSIGNMENT-DONE"));
        assert_eq!(task.task_revision, 2);
        let calls = provider.calls();
        assert_eq!(calls.len(), 3);
        assert!(
            calls[2]
                .1
                .contains("NEW ASSIGNMENT: ignore the old slow page and answer now")
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, SchedulerEvent::TaskStaleResult { .. }))
        );
        // Let the slow page finish; its late result must not overwrite the completed new task.
        for _ in 0..40 {
            scheduler.run_round().unwrap();
            let current = scheduler.task("change-test", "research").unwrap().unwrap();
            assert_eq!(current.state, AgentTaskState::Completed);
            assert_eq!(current.result.as_deref(), Some("NEW-ASSIGNMENT-DONE"));
            if browser.active_sessions() == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        browser.shutdown(std::time::Duration::from_secs(3));
    }
    #[test]
    fn scheduled_task_persists_owner_selected_soul_prompt_across_rounds_and_regeneration() {
        let (dir, _journal, _clock, _provider, scheduler) = fixture(vec![(
            "task-soul",
            complete_reply("SOUL-CONTEXT", "SOUL-DONE", 3),
        )]);
        let soul = "[AGENT PERSONALITY]\nPROFESSIONAL_ROLE: careful researcher\nPERSONALITY: calm\nAUTHORITY: cannot grant permissions";
        scheduler
            .submit_task_bound(
                "workload-soul",
                "task-soul",
                "agent-soul",
                "project-a",
                "local",
                5,
                "soul context",
                TaskBinding {
                    owner: "alice".into(),
                    conversation_id: "conv-soul".into(),
                    task_revision: 1,
                    scope_digest: "scope-soul".into(),
                    task_prompt: "Do careful work".into(),
                    soul_prompt: soul.into(),
                },
            )
            .unwrap();
        let stored = scheduler
            .task("workload-soul", "task-soul")
            .unwrap()
            .unwrap();
        assert_eq!(stored.soul_prompt, soul);
        scheduler.run_round().unwrap();
        let completed = scheduler
            .task("workload-soul", "task-soul")
            .unwrap()
            .unwrap();
        assert_eq!(completed.state, AgentTaskState::Completed);
        assert_eq!(
            completed.soul_prompt, soul,
            "personality survives every scheduler round"
        );
        // Durable reopen keeps the bound soul prompt.
        let reopened = Journal::at(dir.path().join("workloads"));
        let workload = reopened.load("workload-soul").unwrap();
        let persisted = workload
            .agent_tasks
            .iter()
            .find(|task| task.task_id == "task-soul")
            .unwrap();
        assert_eq!(persisted.soul_prompt, soul);
    }
}
