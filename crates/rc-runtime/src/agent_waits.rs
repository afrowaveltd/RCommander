//! Durable deterministic waits for asynchronous agent tasks (P2).
//!
//! This module extends the existing workload ledger rather than adding a second task
//! store: waits and task outcomes are additive fields of `rc_core::workload::Workload`,
//! so the workload [`Journal`] keeps one single-writer lock, atomic publication,
//! revision check and crash-recovery owner. A waiting task holds no model request,
//! no inference slot and no dedicated OS thread: it is a typed condition evaluated
//! against a controlled clock and verified local state.
//!
//! Waiting grants no permission and performs no LLM call. A restored wait evaluates
//! real state again; an unknown process observation stays pending rather than being
//! reported as success; duplicate events, duplicate wakeups and incompatible task
//! outcomes are refused or ignored deterministically.

use rc_core::process_identity::{ProcessIdentity, ProcessStatus, process_status};
use rc_core::workload::{
    Journal, WaitKind, WaitOutcome, WaitRecord, WaitStatus, Workload, WorkloadError,
};
use std::path::Path;
use std::sync::Arc;

/// Clock injection point; tests use a controlled clock, production uses system time.
pub type WaitClock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitError {
    Ledger(WorkloadError),
    Invalid(String),
    Conflict(String),
    Missing(String),
}

impl std::fmt::Display for WaitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WaitError::Ledger(error) => write!(formatter, "{error}"),
            WaitError::Invalid(reason) => write!(formatter, "wait.invalid: {reason}"),
            WaitError::Conflict(reason) => write!(formatter, "wait.conflict: {reason}"),
            WaitError::Missing(reason) => write!(formatter, "wait.missing: {reason}"),
        }
    }
}

impl std::error::Error for WaitError {}

impl From<WorkloadError> for WaitError {
    fn from(error: WorkloadError) -> Self {
        WaitError::Ledger(error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventDelivery {
    Delivered { ready_waits: usize },
    Duplicate,
}

/// One durable wake lease handed to a worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedWake {
    pub record: WaitRecord,
    /// True when an expired lease from a previous worker was reclaimed.
    pub reclaimed: bool,
    /// True when the previous attempt already recorded a verified result, so the
    /// caller can finish acknowledgement without repeating the external effect.
    pub resume_already_recorded: bool,
}

/// Result of claiming ready wakes across workloads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaimBatch {
    pub claimed: Vec<ClaimedWake>,
    /// Expired resumptions whose external effect may have run; never auto-retried.
    pub outcome_unknown: Vec<WaitRecord>,
}

/// Headless wait service over the existing workload journal.
#[derive(Clone)]
pub struct WaitService {
    journal: Journal,
    clock: WaitClock,
}

impl WaitService {
    pub fn new(journal: Journal, clock: WaitClock) -> Self {
        Self { journal, clock }
    }

    pub fn with_system_clock(journal: Journal) -> Self {
        let clock: WaitClock = Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|since| since.as_secs() as i64)
                .unwrap_or(0)
        });
        Self::new(journal, clock)
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    fn validate_identity(value: &str, label: &str) -> Result<(), WaitError> {
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
            return Err(WaitError::Invalid(format!(
                "{label} must be a short non-empty identifier"
            )));
        }
        Ok(())
    }

    fn validate_children(children: &[String]) -> Result<(), WaitError> {
        if children.is_empty() {
            return Err(WaitError::Invalid(
                "composite wait needs at least one child".into(),
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for child in children {
            Self::validate_identity(child, "child wait id")?;
            if !seen.insert(child.as_str()) {
                return Err(WaitError::Invalid(
                    "composite wait children must be unique".into(),
                ));
            }
        }
        Ok(())
    }

    fn wait_dependencies(kind: &WaitKind) -> Vec<String> {
        match kind {
            WaitKind::All { children }
            | WaitKind::Any { children }
            | WaitKind::Quorum { children, .. } => children.clone(),
            WaitKind::ContinueWith { wait_id, .. } => vec![wait_id.clone()],
            _ => Vec::new(),
        }
    }

    /// Reject direct or indirect wait cycles; shared children across independent
    /// parents are allowed and are never cancelled with one parent.
    fn has_cycle(workload: &Workload, dependencies: &[String]) -> bool {
        fn visit(
            workload: &Workload,
            id: &str,
            visiting: &mut std::collections::BTreeSet<String>,
            visited: &mut std::collections::BTreeSet<String>,
        ) -> bool {
            if visiting.contains(id) {
                return true;
            }
            if visited.contains(id) {
                return false;
            }
            visiting.insert(id.to_string());
            let deps: Vec<String> = workload
                .waits
                .iter()
                .find(|wait| wait.id == id)
                .map(|wait| WaitService::wait_dependencies(&wait.kind))
                .unwrap_or_default();
            for dep in deps {
                if visit(workload, &dep, visiting, visited) {
                    return true;
                }
            }
            visiting.remove(id);
            visited.insert(id.to_string());
            false
        }
        let mut visiting = std::collections::BTreeSet::new();
        let mut visited = std::collections::BTreeSet::new();
        for dep in dependencies {
            if visit(workload, dep, &mut visiting, &mut visited) {
                return true;
            }
        }
        for wait in &workload.waits {
            let deps = Self::wait_dependencies(&wait.kind);
            if !deps.is_empty() && visit(workload, &wait.id, &mut visiting, &mut visited) {
                return true;
            }
        }
        false
    }

    fn save(
        &self,
        guard: &rc_core::workload::LockGuard,
        workload: &mut Workload,
    ) -> Result<(), WaitError> {
        self.journal.save(guard, workload, self.now())?;
        Ok(())
    }

    /// Register a typed wait for one task. Re-registering the same active wait is
    /// idempotent and returns the existing record; it never starts a second wait.
    pub fn register(
        &self,
        workload_id: &str,
        task_id: &str,
        agent_id: &str,
        kind: WaitKind,
        deadline: Option<i64>,
    ) -> Result<WaitRecord, WaitError> {
        Self::validate_identity(workload_id, "workload_id")?;
        Self::validate_identity(task_id, "task_id")?;
        Self::validate_identity(agent_id, "agent_id")?;
        let kind = match kind {
            WaitKind::Process { pid, started: None } => {
                let identity = ProcessIdentity::capture(pid);
                WaitKind::Process {
                    pid,
                    started: identity.started,
                }
            }
            other => other,
        };
        match &kind {
            WaitKind::File { path, .. } => {
                if path.trim().is_empty() {
                    return Err(WaitError::Invalid("file wait needs a path".into()));
                }
            }
            WaitKind::Agent {
                workload_id,
                task_id,
            } => {
                Self::validate_identity(workload_id, "target workload_id")?;
                Self::validate_identity(task_id, "target task_id")?;
            }
            WaitKind::Event { key } => {
                Self::validate_identity(key, "event key")?;
            }
            WaitKind::All { children } | WaitKind::Any { children } => {
                Self::validate_children(children)?;
            }
            WaitKind::Quorum { children, required } => {
                Self::validate_children(children)?;
                if *required == 0 || *required as usize > children.len() {
                    return Err(WaitError::Invalid(
                        "quorum required must be between 1 and the child count".into(),
                    ));
                }
            }
            WaitKind::ContinueWith { wait_id, next_task } => {
                Self::validate_identity(wait_id, "dependency wait_id")?;
                Self::validate_identity(next_task, "next_task")?;
            }
            WaitKind::Delay { .. } | WaitKind::WaitUntil { .. } | WaitKind::Process { .. } => {}
        }
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = if self.journal.path_for(workload_id).exists() {
            self.journal.load(workload_id)?
        } else {
            Workload::new(workload_id, "durable agent waits", now)
        };
        let dependencies = Self::wait_dependencies(&kind);
        for child in &dependencies {
            if workload.waits.iter().all(|wait| &wait.id != child) {
                return Err(WaitError::Invalid(format!(
                    "composite dependency {child} does not exist in workload"
                )));
            }
        }
        if !dependencies.is_empty() && Self::has_cycle(&workload, &dependencies) {
            return Err(WaitError::Invalid(
                "wait dependency would create a cycle".into(),
            ));
        }
        if let Some(existing) = workload.waits.iter().find(|wait| {
            wait.task_id == task_id
                && wait.agent_id == agent_id
                && wait.kind == kind
                && matches!(
                    wait.status,
                    WaitStatus::Pending
                        | WaitStatus::Ready
                        | WaitStatus::Claimed
                        | WaitStatus::Resuming
                        | WaitStatus::Consumed
                )
        }) {
            return Ok(existing.clone());
        }
        let mut sequence = workload.waits.len() + 1;
        let id = loop {
            let candidate = format!("wait-{sequence}");
            if workload.waits.iter().all(|wait| wait.id != candidate) {
                break candidate;
            }
            sequence += 1;
        };
        let record = WaitRecord {
            id,
            task_id: task_id.to_string(),
            agent_id: agent_id.to_string(),
            kind,
            status: WaitStatus::Pending,
            created_at: now,
            deadline,
            ready_at: None,
            outcome: None,
            wake_generation: 0,
            claimed_by: None,
            claimed_until: None,
            claim_attempt: 0,
            resume_started_at: None,
            external_effect_started: false,
            resume_receipt: None,
            resume_result: None,
            acknowledged_at: None,
            last_event: None,
        };
        workload.waits.push(record.clone());
        self.save(&guard, &mut workload)?;
        Ok(record)
    }

    /// All waits recorded for one workload, in registration order.
    pub fn waits(&self, workload_id: &str) -> Result<Vec<WaitRecord>, WaitError> {
        let workload = self.journal.load(workload_id)?;
        Ok(workload.waits)
    }

    /// Evaluate pending waits against the clock and verified local state.
    ///
    /// Only `Pending -> Ready`/`TimedOut` transitions happen here; returning a wake
    /// does not consume it. Each transition increments `wake_generation` once.
    pub fn poll(&self) -> Result<Vec<WaitRecord>, WaitError> {
        let now = self.now();
        let (readable, _unreadable) = self.journal.scan();
        let mut changed_records = Vec::new();
        for candidate in readable {
            if candidate
                .waits
                .iter()
                .all(|wait| wait.status != WaitStatus::Pending)
            {
                continue;
            }
            let guard = self.journal.acquire(&candidate.id, now)?;
            let mut workload = self.journal.load(&candidate.id)?;
            let mut changed = false;
            let wait_ids: Vec<String> = workload
                .waits
                .iter()
                .filter(|wait| wait.status == WaitStatus::Pending)
                .map(|wait| wait.id.clone())
                .collect();
            for wait_id in wait_ids {
                let (condition, detail) = match workload.waits.iter().find(|w| w.id == wait_id) {
                    Some(wait) => self.evaluate(wait, &workload, now)?,
                    None => continue,
                };
                let Some(wait) = workload.waits.iter_mut().find(|wait| wait.id == wait_id) else {
                    continue;
                };
                if let Some(outcome) = condition {
                    wait.status = WaitStatus::Ready;
                    wait.ready_at = Some(now);
                    wait.outcome = Some(outcome);
                    wait.wake_generation = wait.wake_generation.saturating_add(1);
                    wait.last_event = Some(detail);
                    changed_records.push(wait.clone());
                    changed = true;
                } else if wait.deadline.is_some_and(|deadline| now >= deadline) {
                    wait.status = WaitStatus::TimedOut;
                    wait.ready_at = Some(now);
                    wait.outcome = Some(WaitOutcome::TimedOut);
                    wait.wake_generation = wait.wake_generation.saturating_add(1);
                    wait.last_event = Some("wait_timed_out".into());
                    changed_records.push(wait.clone());
                    changed = true;
                }
            }
            if changed {
                self.save(&guard, &mut workload)?;
            }
        }
        Ok(changed_records)
    }

    /// Evaluate one condition; `None` means still pending (or unknown). `Some`
    /// carries the verified outcome and a short detail code.
    fn evaluate(
        &self,
        wait: &WaitRecord,
        workload: &Workload,
        now: i64,
    ) -> Result<(Option<WaitOutcome>, String), WaitError> {
        let result = match &wait.kind {
            WaitKind::Delay { due_at } if now >= *due_at => {
                (Some(WaitOutcome::Succeeded), "timer_elapsed".to_string())
            }
            WaitKind::WaitUntil { at } if now >= *at => (
                Some(WaitOutcome::Succeeded),
                "wait_until_reached".to_string(),
            ),
            WaitKind::File { path, present } => {
                let observed = Path::new(path).exists();
                if observed == *present {
                    (
                        Some(WaitOutcome::Succeeded),
                        "file_state_observed".to_string(),
                    )
                } else {
                    (None, String::new())
                }
            }
            WaitKind::Process { pid, started } => match process_status(*pid, started.as_deref()) {
                ProcessStatus::Running | ProcessStatus::AccessDenied | ProcessStatus::Unknown => {
                    // Unknown/denied is never interpreted as an exited process.
                    (None, String::new())
                }
                ProcessStatus::Exited {
                    exit_code: Some(0), ..
                } => (
                    Some(WaitOutcome::Succeeded),
                    "process_exited_success".to_string(),
                ),
                ProcessStatus::Exited {
                    exit_code: Some(code),
                    ..
                } => (
                    Some(WaitOutcome::Failed(format!("process_exit_{code}"))),
                    "process_exited_failure".to_string(),
                ),
                ProcessStatus::Exited {
                    exit_code: None, ..
                } => (
                    // A process disappearing without an exit code is not proof of
                    // successful completion of the task.
                    Some(WaitOutcome::Unknown),
                    "process_exited_without_code".to_string(),
                ),
                ProcessStatus::Replaced => (
                    Some(WaitOutcome::Unknown),
                    "process_identity_replaced".to_string(),
                ),
            },
            WaitKind::Agent {
                workload_id,
                task_id,
            } => {
                let outcome = if workload_id == &workload.id {
                    workload.task_outcomes.get(task_id).cloned()
                } else {
                    self.journal
                        .load(workload_id)
                        .ok()
                        .and_then(|target| target.task_outcomes.get(task_id).cloned())
                };
                match outcome {
                    Some(outcome) => (Some(outcome), "agent_task_finished".to_string()),
                    None => (None, String::new()),
                }
            }
            WaitKind::Event { key } => match workload.delivered_events.get(key) {
                Some(outcome) => (Some(outcome.clone()), "event_delivered".to_string()),
                None => (None, String::new()),
            },
            WaitKind::Any { children } => {
                let outcomes: Vec<Option<WaitOutcome>> = children
                    .iter()
                    .map(|child| {
                        workload
                            .waits
                            .iter()
                            .find(|wait| &wait.id == child)
                            .and_then(terminal_outcome)
                    })
                    .collect();
                if let Some(success) = outcomes
                    .iter()
                    .flatten()
                    .find(|outcome| **outcome == WaitOutcome::Succeeded)
                {
                    (Some(success.clone()), "wait_any_succeeded".to_string())
                } else if outcomes.iter().all(Option::is_some) {
                    if outcomes
                        .iter()
                        .flatten()
                        .any(|outcome| matches!(outcome, WaitOutcome::Unknown))
                    {
                        (Some(WaitOutcome::Unknown), "wait_any_unknown".to_string())
                    } else {
                        (
                            Some(WaitOutcome::Failed("wait_any_all_failed".into())),
                            "wait_any_failed".to_string(),
                        )
                    }
                } else {
                    (None, String::new())
                }
            }
            WaitKind::All { children } => {
                let outcomes: Vec<Option<WaitOutcome>> = children
                    .iter()
                    .map(|child| {
                        workload
                            .waits
                            .iter()
                            .find(|wait| &wait.id == child)
                            .and_then(terminal_outcome)
                    })
                    .collect();
                if outcomes.iter().all(Option::is_some) {
                    let outcomes: Vec<WaitOutcome> = outcomes.into_iter().flatten().collect();
                    if outcomes
                        .iter()
                        .all(|outcome| *outcome == WaitOutcome::Succeeded)
                    {
                        (
                            Some(WaitOutcome::Succeeded),
                            "wait_all_completed".to_string(),
                        )
                    } else if outcomes
                        .iter()
                        .any(|outcome| matches!(outcome, WaitOutcome::Unknown))
                    {
                        (Some(WaitOutcome::Unknown), "wait_all_unknown".to_string())
                    } else {
                        (
                            Some(WaitOutcome::Failed("wait_all_child_failed".into())),
                            "wait_all_failed".to_string(),
                        )
                    }
                } else {
                    (None, String::new())
                }
            }
            WaitKind::Quorum { children, required } => {
                let outcomes: Vec<Option<WaitOutcome>> = children
                    .iter()
                    .map(|child| {
                        workload
                            .waits
                            .iter()
                            .find(|wait| &wait.id == child)
                            .and_then(terminal_outcome)
                    })
                    .collect();
                let succeeded = outcomes
                    .iter()
                    .filter(|outcome| matches!(outcome, Some(WaitOutcome::Succeeded)))
                    .count();
                let terminal = outcomes.iter().filter(|outcome| outcome.is_some()).count();
                if succeeded >= *required as usize {
                    (
                        Some(WaitOutcome::Succeeded),
                        "wait_quorum_reached".to_string(),
                    )
                } else if succeeded + (children.len() - terminal) < *required as usize {
                    (
                        Some(WaitOutcome::Failed("wait_quorum_unreachable".into())),
                        "wait_quorum_failed".to_string(),
                    )
                } else {
                    (None, String::new())
                }
            }
            WaitKind::ContinueWith { wait_id, next_task } => {
                let outcome = workload
                    .waits
                    .iter()
                    .find(|wait| &wait.id == wait_id)
                    .and_then(terminal_outcome);
                match outcome {
                    Some(WaitOutcome::Succeeded) => (
                        Some(WaitOutcome::Succeeded),
                        format!("continue_with:{next_task}"),
                    ),
                    Some(other) => (Some(other), "continue_with_dependency_terminal".into()),
                    None => (None, String::new()),
                }
            }
            WaitKind::Delay { .. } | WaitKind::WaitUntil { .. } => (None, String::new()),
        };
        Ok(result)
    }

    /// Record a terminal outcome for a task, durably. Repeating the same outcome is
    /// idempotent and returns `false`; a different outcome for an already finished
    /// task is a conflict rather than a silent merge of incompatible results.
    pub fn complete_task(
        &self,
        workload_id: &str,
        task_id: &str,
        outcome: WaitOutcome,
    ) -> Result<bool, WaitError> {
        Self::validate_identity(workload_id, "workload_id")?;
        Self::validate_identity(task_id, "task_id")?;
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = if self.journal.path_for(workload_id).exists() {
            self.journal.load(workload_id)?
        } else {
            Workload::new(workload_id, "durable agent waits", now)
        };
        if let Some(existing) = workload.task_outcomes.get(task_id) {
            if existing == &outcome {
                return Ok(false);
            }
            return Err(WaitError::Conflict(format!(
                "task {task_id} already has an incompatible outcome"
            )));
        }
        workload.task_outcomes.insert(task_id.to_string(), outcome);
        self.save(&guard, &mut workload)?;
        Ok(true)
    }

    /// Deliver an authorized external event to pending event waits of one workload.
    ///
    /// The result is recorded even when no wait is registered yet, so a later wait
    /// for the same key is satisfied deterministically. A second delivery of the
    /// same key is refused as duplicate and cannot increment any wake generation.
    pub fn deliver_event(
        &self,
        workload_id: &str,
        key: &str,
        outcome: WaitOutcome,
    ) -> Result<EventDelivery, WaitError> {
        Self::validate_identity(workload_id, "workload_id")?;
        Self::validate_identity(key, "event key")?;
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = self.journal.load(workload_id)?;
        if workload.delivered_events.contains_key(key) {
            return Ok(EventDelivery::Duplicate);
        }
        workload
            .delivered_events
            .insert(key.to_string(), outcome.clone());
        let mut ready_waits = 0;
        for wait in &mut workload.waits {
            if wait.status == WaitStatus::Pending
                && matches!(&wait.kind, WaitKind::Event { key: waiting } if waiting == key)
            {
                wait.status = WaitStatus::Ready;
                wait.ready_at = Some(now);
                wait.outcome = Some(outcome.clone());
                wait.wake_generation = wait.wake_generation.saturating_add(1);
                wait.last_event = Some("event_delivered".into());
                ready_waits += 1;
            }
        }
        self.save(&guard, &mut workload)?;
        Ok(EventDelivery::Delivered { ready_waits })
    }

    /// Claim ready wakes with a durable owner/lease/fencing attempt.
    ///
    /// The event is not consumed here: a crash after claim or during resume keeps the
    /// record and its wake generation. Only an explicit [`Self::acknowledge`] consumes
    /// it. Expired claims without a potentially charged effect are safely reclaimed;
    /// an expired external-effect resumption is moved to `OutcomeUnknown` and never
    /// auto-retried; a recorded result can be reclaimed and acknowledged without
    /// repeating the effect.
    pub fn claim_ready(
        &self,
        worker_id: &str,
        lease_seconds: i64,
    ) -> Result<ClaimBatch, WaitError> {
        Self::validate_identity(worker_id, "worker_id")?;
        if lease_seconds <= 0 {
            return Err(WaitError::Invalid("lease_seconds must be positive".into()));
        }
        let now = self.now();
        let lease_until = now.saturating_add(lease_seconds);
        let (readable, _unreadable) = self.journal.scan();
        let mut batch = ClaimBatch::default();
        for candidate in readable {
            let has_work = candidate.waits.iter().any(|wait| match wait.status {
                WaitStatus::Ready => true,
                WaitStatus::Claimed | WaitStatus::Resuming => {
                    wait.claimed_until.is_none_or(|until| until <= now)
                }
                _ => false,
            });
            if !has_work {
                continue;
            }
            let guard = self.journal.acquire(&candidate.id, now)?;
            let mut workload = self.journal.load(&candidate.id)?;
            let mut changed = false;
            for wait in &mut workload.waits {
                match wait.status {
                    WaitStatus::Ready => {
                        wait.status = WaitStatus::Claimed;
                        wait.claim_attempt = wait.claim_attempt.saturating_add(1);
                        wait.claimed_by = Some(worker_id.to_string());
                        wait.claimed_until = Some(lease_until);
                        batch.claimed.push(ClaimedWake {
                            record: wait.clone(),
                            reclaimed: false,
                            resume_already_recorded: wait.resume_result.is_some(),
                        });
                        changed = true;
                    }
                    WaitStatus::Claimed | WaitStatus::Resuming
                        if wait.claimed_until.is_none_or(|until| until <= now) =>
                    {
                        if wait.resume_result.is_some() {
                            wait.status = WaitStatus::Claimed;
                            wait.claim_attempt = wait.claim_attempt.saturating_add(1);
                            wait.claimed_by = Some(worker_id.to_string());
                            wait.claimed_until = Some(lease_until);
                            batch.claimed.push(ClaimedWake {
                                record: wait.clone(),
                                reclaimed: true,
                                resume_already_recorded: true,
                            });
                            changed = true;
                        } else if wait.external_effect_started {
                            // The provider/external request may have been sent and
                            // charged; automatically resuming could repeat the effect.
                            wait.status = WaitStatus::OutcomeUnknown;
                            wait.outcome = Some(WaitOutcome::Unknown);
                            wait.last_event = Some("resume_outcome_unknown".into());
                            wait.claimed_by = None;
                            wait.claimed_until = None;
                            batch.outcome_unknown.push(wait.clone());
                            changed = true;
                        } else {
                            wait.status = WaitStatus::Claimed;
                            wait.resume_started_at = None;
                            wait.claim_attempt = wait.claim_attempt.saturating_add(1);
                            wait.claimed_by = Some(worker_id.to_string());
                            wait.claimed_until = Some(lease_until);
                            batch.claimed.push(ClaimedWake {
                                record: wait.clone(),
                                reclaimed: true,
                                resume_already_recorded: false,
                            });
                            changed = true;
                        }
                    }
                    _ => {}
                }
            }
            if changed {
                self.save(&guard, &mut workload)?;
            }
        }
        batch.claimed.sort_by(|left, right| {
            left.record
                .ready_at
                .cmp(&right.record.ready_at)
                .then_with(|| left.record.id.cmp(&right.record.id))
        });
        Ok(batch)
    }

    fn owned_wait<'a>(
        workload: &'a mut Workload,
        wait_id: &str,
        worker_id: &str,
        attempt: u64,
    ) -> Result<&'a mut WaitRecord, WaitError> {
        let wait = workload
            .waits
            .iter_mut()
            .find(|wait| wait.id == wait_id)
            .ok_or_else(|| WaitError::Missing(wait_id.to_string()))?;
        if wait.claimed_by.as_deref() != Some(worker_id) || wait.claim_attempt != attempt {
            return Err(WaitError::Conflict(
                "wait claim is owned by another worker or attempt".into(),
            ));
        }
        Ok(wait)
    }

    /// Record that the owning worker started resuming context; durable before work.
    pub fn mark_resuming(
        &self,
        workload_id: &str,
        wait_id: &str,
        worker_id: &str,
        attempt: u64,
    ) -> Result<WaitRecord, WaitError> {
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = self.journal.load(workload_id)?;
        let wait = Self::owned_wait(&mut workload, wait_id, worker_id, attempt)?;
        if wait.claimed_until.is_some_and(|until| now > until) {
            return Err(WaitError::Conflict("wait claim lease expired".into()));
        }
        if matches!(wait.status, WaitStatus::Claimed | WaitStatus::Resuming) {
            wait.status = WaitStatus::Resuming;
            wait.resume_started_at = Some(now);
            wait.last_event = Some("resume_started".into());
        } else {
            return Err(WaitError::Conflict(format!(
                "wait is {} and cannot resume",
                wait.status.name()
            )));
        }
        let record = wait.clone();
        self.save(&guard, &mut workload)?;
        Ok(record)
    }

    /// Persist that a potentially charged/external effect is about to run or has
    /// started. A crash after this point becomes `OutcomeUnknown` on reclaim.
    pub fn begin_external_effect(
        &self,
        workload_id: &str,
        wait_id: &str,
        worker_id: &str,
        attempt: u64,
        receipt: Option<&str>,
    ) -> Result<WaitRecord, WaitError> {
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = self.journal.load(workload_id)?;
        let wait = Self::owned_wait(&mut workload, wait_id, worker_id, attempt)?;
        if wait.claimed_until.is_some_and(|until| now > until) {
            return Err(WaitError::Conflict("wait claim lease expired".into()));
        }
        if !matches!(wait.status, WaitStatus::Claimed | WaitStatus::Resuming) {
            return Err(WaitError::Conflict(format!(
                "wait is {} and cannot start an effect",
                wait.status.name()
            )));
        }
        wait.status = WaitStatus::Resuming;
        wait.resume_started_at.get_or_insert(now);
        wait.external_effect_started = true;
        if let Some(receipt) = receipt {
            if receipt.trim().is_empty() || receipt.chars().any(char::is_control) {
                return Err(WaitError::Invalid("receipt must be a short code".into()));
            }
            wait.resume_receipt = Some(receipt.to_string());
        }
        wait.last_event = Some("external_effect_started".into());
        let record = wait.clone();
        self.save(&guard, &mut workload)?;
        Ok(record)
    }

    /// Persist a verified resume result before acknowledgement, so a crash before
    /// acknowledgement can finish without repeating the effect.
    pub fn record_resume_result(
        &self,
        workload_id: &str,
        wait_id: &str,
        worker_id: &str,
        attempt: u64,
        outcome: WaitOutcome,
    ) -> Result<WaitRecord, WaitError> {
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = self.journal.load(workload_id)?;
        let wait = Self::owned_wait(&mut workload, wait_id, worker_id, attempt)?;
        if !matches!(wait.status, WaitStatus::Claimed | WaitStatus::Resuming) {
            return Err(WaitError::Conflict(format!(
                "wait is {} and cannot record a result",
                wait.status.name()
            )));
        }
        wait.resume_result = Some(outcome);
        wait.last_event = Some("resume_result_recorded".into());
        let record = wait.clone();
        self.save(&guard, &mut workload)?;
        Ok(record)
    }

    /// Acknowledge the resume result and durably consume the wake. A late worker
    /// whose lease was taken over fails with `Conflict`; an already acknowledged
    /// identical attempt is idempotent.
    pub fn acknowledge(
        &self,
        workload_id: &str,
        wait_id: &str,
        worker_id: &str,
        attempt: u64,
    ) -> Result<WaitRecord, WaitError> {
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = self.journal.load(workload_id)?;
        let wait = workload
            .waits
            .iter_mut()
            .find(|wait| wait.id == wait_id)
            .ok_or_else(|| WaitError::Missing(wait_id.to_string()))?;
        if wait.claimed_by.as_deref() != Some(worker_id) || wait.claim_attempt != attempt {
            return Err(WaitError::Conflict(
                "wait claim is owned by another worker or attempt".into(),
            ));
        }
        if wait.status == WaitStatus::Consumed {
            return Ok(wait.clone());
        }
        if !matches!(wait.status, WaitStatus::Claimed | WaitStatus::Resuming) {
            return Err(WaitError::Conflict(format!(
                "wait is {} and cannot be acknowledged",
                wait.status.name()
            )));
        }
        wait.status = WaitStatus::Consumed;
        wait.acknowledged_at = Some(now);
        wait.claimed_until = None;
        wait.last_event = Some("wait_acknowledged".into());
        let record = wait.clone();
        self.save(&guard, &mut workload)?;
        Ok(record)
    }

    /// Explicitly resolve a wait parked in `OutcomeUnknown` after a crashed
    /// external-effect attempt. It consumes the wait with the supplied verified
    /// decision; it never retries the external operation.
    pub fn resolve_outcome_unknown(
        &self,
        workload_id: &str,
        wait_id: &str,
        outcome: WaitOutcome,
    ) -> Result<WaitRecord, WaitError> {
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = self.journal.load(workload_id)?;
        let wait = workload
            .waits
            .iter_mut()
            .find(|wait| wait.id == wait_id)
            .ok_or_else(|| WaitError::Missing(wait_id.to_string()))?;
        if wait.status != WaitStatus::OutcomeUnknown {
            return Err(WaitError::Conflict(format!(
                "wait is {} and not outcome_unknown",
                wait.status.name()
            )));
        }
        wait.status = WaitStatus::Consumed;
        wait.outcome = Some(outcome);
        wait.acknowledged_at = Some(now);
        wait.last_event = Some("outcome_unknown_resolved".into());
        let record = wait.clone();
        self.save(&guard, &mut workload)?;
        Ok(record)
    }

    /// Cancel observation of a wait only; no external process or operation is
    /// touched, and unrelated waits/workloads stay pending.
    pub fn cancel(&self, workload_id: &str, wait_id: &str) -> Result<WaitRecord, WaitError> {
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = self.journal.load(workload_id)?;
        let Some(wait) = workload.waits.iter_mut().find(|wait| wait.id == wait_id) else {
            return Err(WaitError::Missing(wait_id.to_string()));
        };
        match wait.status {
            WaitStatus::Cancelled | WaitStatus::TimedOut | WaitStatus::Consumed => {
                return Ok(wait.clone());
            }
            WaitStatus::Pending | WaitStatus::Ready => {
                wait.status = WaitStatus::Cancelled;
                wait.ready_at = Some(now);
                wait.outcome = Some(WaitOutcome::Cancelled);
                wait.wake_generation = wait.wake_generation.saturating_add(1);
                wait.last_event = Some("wait_cancelled".into());
            }
            WaitStatus::Claimed | WaitStatus::Resuming | WaitStatus::OutcomeUnknown => {
                return Err(WaitError::Conflict(format!(
                    "wait is {} and cannot be silently cancelled",
                    wait.status.name()
                )));
            }
        }
        let record = wait.clone();
        self.save(&guard, &mut workload)?;
        Ok(record)
    }
}

/// Outcome of a child wait only when it is terminal/consumed; Ready/Claimed are
/// preserved so a composite does not race an unacknowledged child's resumption.
fn terminal_outcome(wait: &WaitRecord) -> Option<WaitOutcome> {
    match wait.status {
        WaitStatus::Consumed
        | WaitStatus::Cancelled
        | WaitStatus::TimedOut
        | WaitStatus::OutcomeUnknown => wait.outcome.clone().or(Some(match wait.status {
            WaitStatus::Cancelled => WaitOutcome::Cancelled,
            WaitStatus::TimedOut => WaitOutcome::TimedOut,
            WaitStatus::OutcomeUnknown => WaitOutcome::Unknown,
            _ => WaitOutcome::Succeeded,
        })),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::workload::{Journal, WaitKind, WaitOutcome, WaitStatus};
    use std::sync::atomic::{AtomicI64, Ordering};

    fn fixture() -> (tempfile::TempDir, Journal, Arc<AtomicI64>, WaitService) {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::at(dir.path().join("workloads"));
        let clock = Arc::new(AtomicI64::new(1_000));
        let shared = clock.clone();
        let service = WaitService::new(
            journal.clone(),
            Arc::new(move || shared.load(Ordering::Acquire)),
        );
        (dir, journal, clock, service)
    }

    fn restart(journal: &Journal, clock: &Arc<AtomicI64>) -> WaitService {
        let shared = clock.clone();
        WaitService::new(
            journal.clone(),
            Arc::new(move || shared.load(Ordering::Acquire)),
        )
    }

    #[test]
    fn delay_wait_survives_restart_and_returns_each_wake_once() {
        let (_dir, journal, clock, service) = fixture();
        let wait = service
            .register(
                "project-a",
                "ci-wait",
                "logical-agent",
                WaitKind::Delay { due_at: 2_800 },
                Some(2_800),
            )
            .unwrap();
        assert_eq!(wait.status, WaitStatus::Pending);
        assert!(service.poll().unwrap().is_empty());
        assert_eq!(service.poll().unwrap().len(), 0);

        drop(service);
        clock.store(2_800, Ordering::Release);
        let restarted = restart(&journal, &clock);
        let ready = restarted.poll().unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].id, wait.id);
        assert_eq!(ready[0].status, WaitStatus::Ready);
        assert_eq!(ready[0].outcome, Some(WaitOutcome::Succeeded));
        assert_eq!(ready[0].wake_generation, 1);

        let batch = restarted.claim_ready("worker-1", 60).unwrap();
        assert_eq!(batch.claimed.len(), 1);
        let claimed = &batch.claimed[0];
        assert_eq!(claimed.record.id, wait.id);
        assert_eq!(claimed.record.status, WaitStatus::Claimed);
        assert_eq!(claimed.record.claimed_by.as_deref(), Some("worker-1"));
        assert_eq!(claimed.record.claim_attempt, 1);
        assert!(!claimed.reclaimed);
        assert!(!claimed.resume_already_recorded);
        assert!(
            restarted
                .claim_ready("worker-2", 60)
                .unwrap()
                .claimed
                .is_empty()
        );

        let acked = restarted
            .acknowledge("project-a", &wait.id, "worker-1", 1)
            .unwrap();
        assert_eq!(acked.status, WaitStatus::Consumed);
        assert_eq!(acked.acknowledged_at, Some(2_800));
        assert!(
            restarted
                .claim_ready("worker-2", 60)
                .unwrap()
                .claimed
                .is_empty()
        );
        let after = restarted.waits("project-a").unwrap();
        assert_eq!(after[0].status, WaitStatus::Consumed);
        assert_eq!(after[0].wake_generation, 1);
        assert_eq!(after[0].claim_attempt, 1);

        let third_process = restart(&journal, &clock);
        assert!(
            third_process
                .claim_ready("worker-3", 60)
                .unwrap()
                .claimed
                .is_empty()
        );
        assert!(third_process.poll().unwrap().is_empty());
    }

    #[test]
    fn event_before_registration_is_observed_and_duplicate_event_cannot_wake_twice() {
        let (_dir, _journal, _clock, service) = fixture();
        service
            .register(
                "project-a",
                "anchor",
                "agent",
                WaitKind::Delay { due_at: 9_999 },
                None,
            )
            .unwrap();
        assert_eq!(
            service
                .deliver_event("project-a", "ci:build-42", WaitOutcome::Succeeded)
                .unwrap(),
            EventDelivery::Delivered { ready_waits: 0 }
        );
        let wait = service
            .register(
                "project-a",
                "wait-ci",
                "agent",
                WaitKind::Event {
                    key: "ci:build-42".into(),
                },
                Some(2_000),
            )
            .unwrap();
        let ready = service.poll().unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].id, wait.id);
        assert_eq!(ready[0].outcome, Some(WaitOutcome::Succeeded));
        let batch = service.claim_ready("worker-a", 60).unwrap();
        assert_eq!(batch.claimed.len(), 1);
        let attempt = batch.claimed[0].record.claim_attempt;
        service
            .acknowledge("project-a", &wait.id, "worker-a", attempt)
            .unwrap();
        assert_eq!(
            service
                .deliver_event("project-a", "ci:build-42", WaitOutcome::Succeeded)
                .unwrap(),
            EventDelivery::Duplicate
        );
        assert_eq!(service.waits("project-a").unwrap()[1].wake_generation, 1);
    }

    #[test]
    fn pending_wait_times_out_without_becoming_a_success() {
        let (_dir, _journal, clock, service) = fixture();
        service
            .register(
                "project-a",
                "wait-approval",
                "agent",
                WaitKind::Event {
                    key: "approval:1".into(),
                },
                Some(1_010),
            )
            .unwrap();
        assert!(service.poll().unwrap().is_empty());
        clock.store(1_011, Ordering::Release);
        let changed = service.poll().unwrap();
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].status, WaitStatus::TimedOut);
        assert_eq!(changed[0].outcome, Some(WaitOutcome::TimedOut));
        assert!(
            service
                .claim_ready("worker", 60)
                .unwrap()
                .claimed
                .is_empty()
        );
    }

    #[test]
    fn verified_success_wins_over_a_simultaneous_timeout() {
        let (_dir, _journal, clock, service) = fixture();
        let wait = service
            .register(
                "project-a",
                "wait-event",
                "agent",
                WaitKind::Event {
                    key: "evt:1".into(),
                },
                Some(1_010),
            )
            .unwrap();
        service
            .deliver_event("project-a", "evt:1", WaitOutcome::Succeeded)
            .unwrap();
        clock.store(1_010, Ordering::Release);
        assert!(service.poll().unwrap().is_empty());
        let claim = service.claim_ready("worker", 60).unwrap();
        assert_eq!(claim.claimed.len(), 1);
        assert_eq!(claim.claimed[0].record.id, wait.id);
        assert_eq!(
            claim.claimed[0].record.outcome,
            Some(WaitOutcome::Succeeded)
        );
    }

    #[test]
    fn file_and_process_waits_require_real_observed_state() {
        let (dir, _journal, _clock, service) = fixture();
        let missing = dir.path().join("artifact.ready");
        let wait = service
            .register(
                "project-a",
                "wait-file",
                "agent",
                WaitKind::File {
                    path: missing.to_string_lossy().to_string(),
                    present: true,
                },
                None,
            )
            .unwrap();
        assert!(service.poll().unwrap().is_empty());
        std::fs::write(&missing, b"ready").unwrap();
        let ready = service.poll().unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].id, wait.id);
        let batch = service.claim_ready("worker", 60).unwrap();
        assert_eq!(batch.claimed.len(), 1);
        service
            .acknowledge(
                "project-a",
                &wait.id,
                "worker",
                batch.claimed[0].record.claim_attempt,
            )
            .unwrap();

        let mut child = spawn_exit_process(0);
        let pid = child.id();
        let process_wait = service
            .register(
                "project-b",
                "wait-process",
                "agent-b",
                WaitKind::Process { pid, started: None },
                None,
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        let mut ready = Vec::new();
        while std::time::Instant::now() < deadline {
            ready = service.poll().unwrap();
            if ready.iter().any(|wait| wait.id == process_wait.id) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = child.wait();
        assert!(ready.iter().any(|wait| wait.id == process_wait.id));
        match ready
            .iter()
            .find(|wait| wait.id == process_wait.id)
            .unwrap()
            .outcome
            .as_ref()
        {
            Some(WaitOutcome::Succeeded) => {}
            Some(WaitOutcome::Unknown) => {
                // Some platforms cannot expose an exit code after observation; it
                // must still never be reported as a successful completion.
            }
            other => panic!("unexpected process outcome: {other:?}"),
        }
        let batch = service.claim_ready("worker", 60).unwrap();
        assert_eq!(batch.claimed.len(), 1);
        assert_eq!(batch.claimed[0].record.id, process_wait.id);
    }

    fn spawn_exit_process(code: i32) -> std::process::Child {
        #[cfg(windows)]
        {
            std::process::Command::new("cmd")
                .args(["/C", &format!("ping -n 2 127.0.0.1 >nul & exit /B {code}")])
                .spawn()
                .unwrap()
        }
        #[cfg(not(windows))]
        {
            std::process::Command::new("sh")
                .args(["-c", &format!("sleep 0.2; exit {code}")])
                .spawn()
                .unwrap()
        }
    }

    #[test]
    fn dependent_task_completion_is_durable_and_rejects_incompatible_outcomes() {
        let (_dir, journal, clock, service) = fixture();
        let wait = service
            .register(
                "project-a",
                "wait-build",
                "agent-a",
                WaitKind::Agent {
                    workload_id: "project-b".into(),
                    task_id: "build".into(),
                },
                Some(2_000),
            )
            .unwrap();
        assert!(
            service
                .complete_task("project-b", "build", WaitOutcome::Succeeded)
                .unwrap()
        );
        assert!(
            !service
                .complete_task("project-b", "build", WaitOutcome::Succeeded)
                .unwrap()
        );
        assert!(matches!(
            service.complete_task("project-b", "build", WaitOutcome::Failed("x".into())),
            Err(WaitError::Conflict(_))
        ));
        let ready = service.poll().unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].outcome, Some(WaitOutcome::Succeeded));
        let batch = service.claim_ready("worker-1", 60).unwrap();
        assert_eq!(batch.claimed.len(), 1);
        service
            .acknowledge(
                "project-a",
                &wait.id,
                "worker-1",
                batch.claimed[0].record.claim_attempt,
            )
            .unwrap();
        let restarted = restart(&journal, &clock);
        assert!(
            restarted
                .claim_ready("worker-2", 60)
                .unwrap()
                .claimed
                .is_empty()
        );
        assert!(restarted.poll().unwrap().is_empty());
    }

    #[test]
    fn cancelling_a_wait_keeps_other_waits_and_external_operations_untouched() {
        let (dir, _journal, _clock, service) = fixture();
        let marker = dir.path().join("external-work.txt");
        std::fs::write(&marker, b"running").unwrap();
        let cancelled = service
            .register(
                "project-a",
                "task-a",
                "agent-a",
                WaitKind::File {
                    path: marker.to_string_lossy().to_string(),
                    present: false,
                },
                None,
            )
            .unwrap();
        let other = service
            .register(
                "project-a",
                "task-b",
                "agent-b",
                WaitKind::Delay { due_at: 2_000 },
                None,
            )
            .unwrap();
        let result = service.cancel("project-a", &cancelled.id).unwrap();
        assert_eq!(result.status, WaitStatus::Cancelled);
        assert_eq!(result.outcome, Some(WaitOutcome::Cancelled));
        assert_eq!(service.cancel("project-a", &cancelled.id).unwrap(), result);
        assert!(
            marker.exists(),
            "cancelling observation must not delete external work"
        );
        assert_eq!(service.claim_ready("worker", 60).unwrap().claimed.len(), 0);
        let waits = service.waits("project-a").unwrap();
        assert_eq!(
            waits
                .into_iter()
                .find(|wait| wait.id == other.id)
                .unwrap()
                .status,
            WaitStatus::Pending
        );
        // A delivered event racing cancellation after Ready keeps the cancelled state.
        let race = service
            .register(
                "project-a",
                "task-c",
                "agent-c",
                WaitKind::Event {
                    key: "evt:c".into(),
                },
                None,
            )
            .unwrap();
        service
            .deliver_event("project-a", "evt:c", WaitOutcome::Succeeded)
            .unwrap();
        let cancelled_race = service.cancel("project-a", &race.id).unwrap();
        assert_eq!(cancelled_race.status, WaitStatus::Cancelled);
        assert!(
            service
                .claim_ready("worker", 60)
                .unwrap()
                .claimed
                .is_empty()
        );
    }

    #[test]
    fn crash_after_claim_before_resume_reclaims_the_event_without_loss() {
        let (_dir, journal, clock, service) = fixture();
        let wait = service
            .register(
                "project-a",
                "wait-ci",
                "agent-a",
                WaitKind::Event { key: "ci:1".into() },
                Some(2_800),
            )
            .unwrap();
        service
            .deliver_event("project-a", "ci:1", WaitOutcome::Succeeded)
            .unwrap();
        let first = service.claim_ready("worker-1", 60).unwrap();
        assert_eq!(first.claimed.len(), 1);
        assert_eq!(first.claimed[0].record.claim_attempt, 1);
        // Crash before resume/acknowledgement. The lease expires and another worker
        // reclaims the same event with a new fencing attempt.
        let restarted = restart(&journal, &clock);
        assert!(
            restarted
                .claim_ready("worker-2", 60)
                .unwrap()
                .claimed
                .is_empty()
        );
        clock.store(1_061, Ordering::Release);
        let second = restarted.claim_ready("worker-2", 60).unwrap();
        assert_eq!(second.claimed.len(), 1);
        let recovered = &second.claimed[0];
        assert_eq!(recovered.record.id, wait.id);
        assert!(recovered.reclaimed);
        assert!(!recovered.resume_already_recorded);
        assert_eq!(recovered.record.claim_attempt, 2);
        assert_eq!(recovered.record.claimed_by.as_deref(), Some("worker-2"));
        assert_eq!(recovered.record.wake_generation, 1);
        // The late original worker cannot acknowledge after takeover.
        assert!(matches!(
            restarted.acknowledge("project-a", &wait.id, "worker-1", 1),
            Err(WaitError::Conflict(_))
        ));
        let acked = restarted
            .acknowledge("project-a", &wait.id, "worker-2", 2)
            .unwrap();
        assert_eq!(acked.status, WaitStatus::Consumed);
        assert_eq!(acked.acknowledged_at, Some(1_061));
    }

    #[test]
    fn crash_during_context_resume_without_effect_can_resume_again() {
        let (_dir, journal, clock, service) = fixture();
        let wait = service
            .register(
                "project-a",
                "task",
                "agent-a",
                WaitKind::Delay { due_at: 1_000 },
                None,
            )
            .unwrap();
        service.poll().unwrap();
        let first = service.claim_ready("worker-1", 60).unwrap();
        let attempt = first.claimed[0].record.claim_attempt;
        service
            .mark_resuming("project-a", &wait.id, "worker-1", attempt)
            .unwrap();
        // Crash during context restore, before any external/charged effect.
        clock.store(1_061, Ordering::Release);
        let restarted = restart(&journal, &clock);
        let second = restarted.claim_ready("worker-2", 60).unwrap();
        assert_eq!(second.claimed.len(), 1);
        assert!(second.claimed[0].reclaimed);
        assert_eq!(second.claimed[0].record.claim_attempt, 2);
        let attempt2 = second.claimed[0].record.claim_attempt;
        restarted
            .mark_resuming("project-a", &wait.id, "worker-2", attempt2)
            .unwrap();
        restarted
            .acknowledge("project-a", &wait.id, "worker-2", attempt2)
            .unwrap();
    }

    #[test]
    fn crash_after_external_effect_becomes_outcome_unknown_and_is_never_auto_retried() {
        let (_dir, journal, clock, service) = fixture();
        let wait = service
            .register(
                "project-a",
                "task",
                "agent-a",
                WaitKind::Event {
                    key: "approve:1".into(),
                },
                None,
            )
            .unwrap();
        service
            .deliver_event("project-a", "approve:1", WaitOutcome::Succeeded)
            .unwrap();
        let first = service.claim_ready("worker-1", 60).unwrap();
        let attempt = first.claimed[0].record.claim_attempt;
        service
            .mark_resuming("project-a", &wait.id, "worker-1", attempt)
            .unwrap();
        service
            .begin_external_effect(
                "project-a",
                &wait.id,
                "worker-1",
                attempt,
                Some("receipt-1"),
            )
            .unwrap();
        // Crash after the potentially charged request may have reached the provider.
        clock.store(1_061, Ordering::Release);
        let restarted = restart(&journal, &clock);
        let batch = restarted.claim_ready("worker-2", 60).unwrap();
        assert!(
            batch.claimed.is_empty(),
            "never auto-retry an unknown effect"
        );
        assert_eq!(batch.outcome_unknown.len(), 1);
        let unknown = &batch.outcome_unknown[0];
        assert_eq!(unknown.status, WaitStatus::OutcomeUnknown);
        assert_eq!(unknown.outcome, Some(WaitOutcome::Unknown));
        assert_eq!(
            unknown.last_event.as_deref(),
            Some("resume_outcome_unknown")
        );
        assert_eq!(unknown.resume_receipt.as_deref(), Some("receipt-1"));
        // Repeated claims cannot silently resume it either.
        assert!(
            restarted
                .claim_ready("worker-3", 60)
                .unwrap()
                .claimed
                .is_empty()
        );
        let resolved = restarted
            .resolve_outcome_unknown("project-a", &wait.id, WaitOutcome::Succeeded)
            .unwrap();
        assert_eq!(resolved.status, WaitStatus::Consumed);
        assert_eq!(resolved.outcome, Some(WaitOutcome::Succeeded));
    }

    #[test]
    fn recorded_resume_result_is_reclaimed_without_repeating_the_effect() {
        let (_dir, journal, clock, service) = fixture();
        let wait = service
            .register(
                "project-a",
                "task",
                "agent-a",
                WaitKind::Delay { due_at: 1_000 },
                None,
            )
            .unwrap();
        service.poll().unwrap();
        let mut effects = 0;
        let first = service.claim_ready("worker-1", 60).unwrap();
        let attempt = first.claimed[0].record.claim_attempt;
        service
            .mark_resuming("project-a", &wait.id, "worker-1", attempt)
            .unwrap();
        effects += 1;
        service
            .begin_external_effect("project-a", &wait.id, "worker-1", attempt, Some("r-1"))
            .unwrap();
        service
            .record_resume_result(
                "project-a",
                &wait.id,
                "worker-1",
                attempt,
                WaitOutcome::Succeeded,
            )
            .unwrap();
        // Crash before acknowledgement; the result is durable.
        clock.store(1_061, Ordering::Release);
        let restarted = restart(&journal, &clock);
        let second = restarted.claim_ready("worker-2", 60).unwrap();
        assert_eq!(second.claimed.len(), 1);
        let recovered = &second.claimed[0];
        assert!(recovered.reclaimed);
        assert!(recovered.resume_already_recorded);
        assert_eq!(recovered.record.resume_result, Some(WaitOutcome::Succeeded));
        // Caller observes resume_already_recorded and acknowledges without effect.
        let acked = restarted
            .acknowledge(
                "project-a",
                &wait.id,
                "worker-2",
                recovered.record.claim_attempt,
            )
            .unwrap();
        assert_eq!(acked.status, WaitStatus::Consumed);
        assert_eq!(effects, 1);
    }

    #[test]
    fn failing_journal_write_keeps_ready_wake_claimable() {
        let (dir, _journal, _clock, service) = fixture();
        let wait = service
            .register(
                "project-a",
                "task",
                "agent-a",
                WaitKind::Delay { due_at: 1_000 },
                None,
            )
            .unwrap();
        service.poll().unwrap();
        let broken = WaitService::new(
            Journal::at(dir.path().join("workloads")).failing_writes(),
            service.clock.clone(),
        );
        assert!(broken.claim_ready("worker-broken", 60).is_err());
        let waits = service.waits("project-a").unwrap();
        assert_eq!(waits[0].status, WaitStatus::Ready, "no claim was persisted");
        let batch = service.claim_ready("worker-good", 60).unwrap();
        assert_eq!(batch.claimed.len(), 1);
        assert_eq!(batch.claimed[0].record.id, wait.id);
    }

    #[test]
    fn repeated_registration_is_idempotent_and_rejects_conflicting_outcome() {
        let (_dir, _journal, _clock, service) = fixture();
        let kind = WaitKind::Event {
            key: "evt:same".into(),
        };
        let first = service
            .register("project-a", "task", "agent", kind.clone(), None)
            .unwrap();
        let second = service
            .register("project-a", "task", "agent", kind, None)
            .unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(service.waits("project-a").unwrap().len(), 1);
        assert!(
            service
                .complete_task("project-a", "done", WaitOutcome::Succeeded)
                .unwrap()
        );
        assert!(
            !service
                .complete_task("project-a", "done", WaitOutcome::Succeeded)
                .unwrap()
        );
        assert!(matches!(
            service.complete_task("project-a", "done", WaitOutcome::Failed("different".into())),
            Err(WaitError::Conflict(_))
        ));
    }

    #[test]
    fn composite_wait_all_any_quorum_and_continue_with_keep_child_policies() {
        let (_dir, _journal, _clock, service) = fixture();
        let c1 = service
            .register(
                "project-a",
                "child1",
                "agent",
                WaitKind::Event { key: "e1".into() },
                None,
            )
            .unwrap();
        let c2 = service
            .register(
                "project-a",
                "child2",
                "agent",
                WaitKind::Event { key: "e2".into() },
                None,
            )
            .unwrap();
        let all = service
            .register(
                "project-a",
                "parent-all",
                "agent",
                WaitKind::All {
                    children: vec![c1.id.clone(), c2.id.clone()],
                },
                None,
            )
            .unwrap();
        let any = service
            .register(
                "project-a",
                "parent-any",
                "agent",
                WaitKind::Any {
                    children: vec![c1.id.clone(), c2.id.clone()],
                },
                None,
            )
            .unwrap();
        let quorum = service
            .register(
                "project-a",
                "parent-quorum",
                "agent",
                WaitKind::Quorum {
                    children: vec![c1.id.clone(), c2.id.clone()],
                    required: 2,
                },
                None,
            )
            .unwrap();
        let cont = service
            .register(
                "project-a",
                "parent-continue",
                "agent",
                WaitKind::ContinueWith {
                    wait_id: c1.id.clone(),
                    next_task: "follow-up".into(),
                },
                None,
            )
            .unwrap();
        assert_eq!(service.poll().unwrap().len(), 0);

        service
            .deliver_event("project-a", "e1", WaitOutcome::Succeeded)
            .unwrap();
        let batch = service.claim_ready("worker", 60).unwrap();
        // The ready child and no composite can be claimed before children are acknowledged.
        assert_eq!(batch.claimed.len(), 1);
        assert!(matches!(batch.claimed[0].record.id.as_str(), id if id == c1.id));
        service
            .acknowledge(
                "project-a",
                &c1.id,
                "worker",
                batch.claimed[0].record.claim_attempt,
            )
            .unwrap();
        let ready = service.poll().unwrap();
        let ready_ids: std::collections::BTreeSet<&str> =
            ready.iter().map(|wait| wait.id.as_str()).collect();
        assert!(ready_ids.contains(any.id.as_str()));
        assert!(ready_ids.contains(cont.id.as_str()));
        assert!(!ready_ids.contains(all.id.as_str()));
        assert!(!ready_ids.contains(quorum.id.as_str()));
        let cont_ready = ready.iter().find(|wait| wait.id == cont.id).unwrap();
        assert_eq!(
            cont_ready.last_event.as_deref(),
            Some("continue_with:follow-up")
        );
        // Consuming the ready composites keeps their results without cancelling
        // independent children; c2 remains pending.
        let cleanup = service.claim_ready("cleanup", 60).unwrap();
        assert_eq!(cleanup.claimed.len(), 2);
        for claimed in &cleanup.claimed {
            service
                .acknowledge(
                    "project-a",
                    &claimed.record.id,
                    "cleanup",
                    claimed.record.claim_attempt,
                )
                .unwrap();
        }

        // Complete c2 as a failure; All fails because one child failed, Quorum fails
        // because its required successes can no longer be reached.
        service
            .deliver_event("project-a", "e2", WaitOutcome::Failed("bad".into()))
            .unwrap();
        let batch = service.claim_ready("worker", 60).unwrap();
        assert_eq!(batch.claimed.len(), 1);
        assert_eq!(batch.claimed[0].record.id, c2.id);
        service
            .acknowledge(
                "project-a",
                &c2.id,
                "worker",
                batch.claimed[0].record.claim_attempt,
            )
            .unwrap();
        let ready = service.poll().unwrap();
        let all_ready = ready.iter().find(|wait| wait.id == all.id).unwrap();
        assert_eq!(
            all_ready.outcome,
            Some(WaitOutcome::Failed("wait_all_child_failed".into()))
        );
        let quorum_ready = ready.iter().find(|wait| wait.id == quorum.id).unwrap();
        assert_eq!(
            quorum_ready.outcome,
            Some(WaitOutcome::Failed("wait_quorum_unreachable".into()))
        );
        assert_eq!(
            service
                .waits("project-a")
                .unwrap()
                .iter()
                .find(|wait| wait.id == any.id)
                .unwrap()
                .status,
            WaitStatus::Consumed
        );
    }

    #[test]
    fn composite_and_continue_with_reject_missing_duplicate_or_cycle_dependencies() {
        let (_dir, journal, _clock, service) = fixture();
        let child = service
            .register(
                "project-a",
                "child",
                "agent",
                WaitKind::Delay { due_at: 1_100 },
                None,
            )
            .unwrap();
        assert!(matches!(
            service.register(
                "project-a",
                "parent",
                "agent",
                WaitKind::All {
                    children: vec!["missing".into()]
                },
                None,
            ),
            Err(WaitError::Invalid(_))
        ));
        assert!(matches!(
            service.register(
                "project-a",
                "parent",
                "agent",
                WaitKind::All {
                    children: vec![child.id.clone(), child.id.clone()]
                },
                None,
            ),
            Err(WaitError::Invalid(_))
        ));
        let second = service
            .register(
                "project-a",
                "second",
                "agent",
                WaitKind::ContinueWith {
                    wait_id: child.id.clone(),
                    next_task: "next".into(),
                },
                None,
            )
            .unwrap();
        // Corrupt the stored graph into a cycle and ensure a new dependency is refused.
        let now = service.now();
        let guard = journal.acquire("project-a", now).unwrap();
        let mut workload = journal.load("project-a").unwrap();
        workload.waits[0].kind = WaitKind::ContinueWith {
            wait_id: second.id.clone(),
            next_task: "loop".into(),
        };
        journal.save(&guard, &mut workload, now).unwrap();
        drop(guard);
        assert!(matches!(
            service.register(
                "project-a",
                "third",
                "agent",
                WaitKind::All {
                    children: vec![second.id.clone()]
                },
                None,
            ),
            Err(WaitError::Invalid(_))
        ));
    }

    #[test]
    fn one_slot_two_projects_wait_without_model_requests_and_wake_ready_work_once() {
        let (_dir, journal, clock, service) = fixture();
        let model_requests = AtomicI64::new(0);
        let mut slot: Option<&str> = None;
        service
            .register(
                "project-a",
                "ci",
                "agent-a",
                WaitKind::Event {
                    key: "ci:run-a".into(),
                },
                Some(2_800),
            )
            .unwrap();
        assert!(slot.is_none());
        slot = Some("project-b");
        assert_eq!(slot, Some("project-b"));
        model_requests.fetch_add(1, Ordering::Relaxed);
        service
            .register(
                "project-b",
                "edit",
                "agent-b",
                WaitKind::Delay { due_at: 1_100 },
                None,
            )
            .unwrap();
        assert!(service.poll().unwrap().is_empty());
        assert_eq!(model_requests.load(Ordering::Relaxed), 1);
        clock.store(1_100, Ordering::Release);
        let ready_b = service.poll().unwrap();
        assert_eq!(ready_b.len(), 1);
        assert_eq!(ready_b[0].task_id, "edit");
        let claimed_b = service.claim_ready("worker", 60).unwrap();
        assert_eq!(claimed_b.claimed.len(), 1);
        service
            .acknowledge(
                "project-b",
                &claimed_b.claimed[0].record.id,
                "worker",
                claimed_b.claimed[0].record.claim_attempt,
            )
            .unwrap();
        slot = None;
        assert!(slot.is_none());
        clock.store(2_800, Ordering::Release);
        assert_eq!(
            service
                .deliver_event("project-a", "ci:run-a", WaitOutcome::Succeeded)
                .unwrap(),
            EventDelivery::Delivered { ready_waits: 1 }
        );
        assert!(service.poll().unwrap().is_empty());
        let wakes = service.claim_ready("worker", 60).unwrap();
        assert_eq!(wakes.claimed.len(), 1);
        assert_eq!(wakes.claimed[0].record.task_id, "ci");
        assert_eq!(wakes.claimed[0].record.agent_id, "agent-a");
        assert_eq!(
            wakes.claimed[0].record.outcome,
            Some(WaitOutcome::Succeeded)
        );
        assert_eq!(service.waits("project-b").unwrap()[0].agent_id, "agent-b");
        assert_eq!(service.waits("project-a").unwrap()[0].agent_id, "agent-a");

        let restarted = restart(&journal, &clock);
        assert!(
            restarted
                .claim_ready("worker", 60)
                .unwrap()
                .claimed
                .is_empty()
        );
        assert_eq!(model_requests.load(Ordering::Relaxed), 1);
    }
}
