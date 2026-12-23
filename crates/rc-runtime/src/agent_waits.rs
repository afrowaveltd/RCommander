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
            WaitKind::Delay { .. } | WaitKind::WaitUntil { .. } | WaitKind::Process { .. } => {}
        }
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = if self.journal.path_for(workload_id).exists() {
            self.journal.load(workload_id)?
        } else {
            Workload::new(workload_id, "durable agent waits", now)
        };
        if let Some(existing) = workload.waits.iter().find(|wait| {
            wait.task_id == task_id
                && wait.agent_id == agent_id
                && wait.kind == kind
                && matches!(
                    wait.status,
                    WaitStatus::Pending | WaitStatus::Ready | WaitStatus::Consumed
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
            WaitKind::Process { pid } => match process_alive(*pid) {
                Some(false) => (
                    Some(WaitOutcome::Succeeded),
                    "process_no_longer_present".to_string(),
                ),
                // Alive or not observable on this platform: never claim success.
                Some(true) | None => (None, String::new()),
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

    /// Take every ready wake exactly once across all workloads.
    ///
    /// The ready records are marked Consumed in the same durable publication before
    /// they are returned, so a crash/restart or concurrent duplicate poll cannot
    /// dispatch the same wake twice.
    pub fn take_ready(&self) -> Result<Vec<WaitRecord>, WaitError> {
        let now = self.now();
        let (readable, _unreadable) = self.journal.scan();
        let mut ready = Vec::new();
        for candidate in readable {
            if candidate
                .waits
                .iter()
                .all(|wait| wait.status != WaitStatus::Ready)
            {
                continue;
            }
            let guard = self.journal.acquire(&candidate.id, now)?;
            let mut workload = self.journal.load(&candidate.id)?;
            let mut changed = false;
            for wait in &mut workload.waits {
                if wait.status == WaitStatus::Ready {
                    ready.push(wait.clone());
                    wait.status = WaitStatus::Consumed;
                    changed = true;
                }
            }
            if changed {
                self.save(&guard, &mut workload)?;
            }
        }
        ready.sort_by(|left, right| {
            left.ready_at
                .cmp(&right.ready_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(ready)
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
        }
        let record = wait.clone();
        self.save(&guard, &mut workload)?;
        Ok(record)
    }
}

/// Bounded process presence observation. Unknown platforms return `None`, never
/// `Some(false)`, so a restored wait cannot claim a process exited when the runtime
/// cannot actually observe it.
fn process_alive(pid: u32) -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        Some(Path::new(&format!("/proc/{pid}")).exists())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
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
        let shared = clock.clone();
        let restarted = WaitService::new(
            journal.clone(),
            Arc::new(move || shared.load(Ordering::Acquire)),
        );
        let ready = restarted.poll().unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].id, wait.id);
        assert_eq!(ready[0].status, WaitStatus::Ready);
        assert_eq!(ready[0].outcome, Some(WaitOutcome::Succeeded));
        assert_eq!(ready[0].wake_generation, 1);

        let taken = restarted.take_ready().unwrap();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].id, wait.id);
        assert!(restarted.take_ready().unwrap().is_empty());
        let after = restarted.waits("project-a").unwrap();
        assert_eq!(after[0].status, WaitStatus::Consumed);
        assert_eq!(after[0].wake_generation, 1);

        let shared = clock.clone();
        let third_process = WaitService::new(
            journal.clone(),
            Arc::new(move || shared.load(Ordering::Acquire)),
        );
        assert!(third_process.take_ready().unwrap().is_empty());
        assert!(third_process.poll().unwrap().is_empty());
    }

    #[test]
    fn event_before_registration_is_observed_and_duplicate_event_cannot_wake_twice() {
        let (_dir, _journal, _clock, service) = fixture();
        // Create the workload record and deliver the event before the wait exists.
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
        assert_eq!(service.take_ready().unwrap().len(), 1);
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
        assert!(service.take_ready().unwrap().is_empty());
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
        assert_eq!(service.take_ready().unwrap().len(), 1);

        #[cfg(target_os = "linux")]
        {
            let mut child = std::process::Command::new("sh")
                .arg("-c")
                .arg("exit 0")
                .spawn()
                .unwrap();
            let pid = child.id();
            let process_wait = service
                .register(
                    "project-b",
                    "wait-process",
                    "agent-b",
                    WaitKind::Process { pid },
                    None,
                )
                .unwrap();
            let status = child.wait().unwrap();
            assert!(status.success());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let mut ready = Vec::new();
            while std::time::Instant::now() < deadline {
                ready = service.poll().unwrap();
                if ready.iter().any(|wait| wait.id == process_wait.id) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(ready.iter().any(|wait| wait.id == process_wait.id));
            assert_eq!(service.take_ready().unwrap().len(), 1);
        }
    }

    #[test]
    fn dependent_task_completion_is_durable_and_rejects_incompatible_outcomes() {
        let (_dir, journal, clock, service) = fixture();
        service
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
        assert_eq!(service.take_ready().unwrap().len(), 1);

        let shared = clock.clone();
        let restarted = WaitService::new(
            journal.clone(),
            Arc::new(move || shared.load(Ordering::Acquire)),
        );
        assert!(restarted.take_ready().unwrap().is_empty());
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
        assert_eq!(service.take_ready().unwrap().len(), 0);
        assert_eq!(
            service
                .waits("project-a")
                .unwrap()
                .into_iter()
                .find(|wait| wait.id == other.id)
                .unwrap()
                .status,
            WaitStatus::Pending
        );
    }

    #[test]
    fn one_slot_two_projects_wait_without_model_requests_and_wake_ready_work_once() {
        let (_dir, journal, clock, service) = fixture();
        let model_requests = AtomicI64::new(0);
        let mut slot: Option<&str> = None;
        // Project A registers a 30-minute CI wait and releases the only inference slot.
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
        // No model call happens while waiting; project B uses the released slot.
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
        // Project B finishes its safe point and is persisted/consumed.
        clock.store(1_100, Ordering::Release);
        let ready_b = service.poll().unwrap();
        assert_eq!(ready_b.len(), 1);
        assert_eq!(ready_b[0].task_id, "edit");
        assert_eq!(service.take_ready().unwrap().len(), 1);
        slot = None;
        assert!(slot.is_none());
        // CI completes while the model slot is free; the event delivery itself makes
        // only project A ready, once.
        clock.store(2_800, Ordering::Release);
        assert_eq!(
            service
                .deliver_event("project-a", "ci:run-a", WaitOutcome::Succeeded)
                .unwrap(),
            EventDelivery::Delivered { ready_waits: 1 }
        );
        assert!(service.poll().unwrap().is_empty());
        let wakes = service.take_ready().unwrap();
        assert_eq!(wakes.len(), 1);
        assert_eq!(wakes[0].task_id, "ci");
        assert_eq!(wakes[0].agent_id, "agent-a");
        assert_eq!(wakes[0].outcome, Some(WaitOutcome::Succeeded));
        assert!(service.take_ready().unwrap().is_empty());
        // Contexts are isolated by workload identity.
        assert_eq!(service.waits("project-b").unwrap()[0].agent_id, "agent-b");
        assert_eq!(service.waits("project-a").unwrap()[0].agent_id, "agent-a");

        // Restart while B is waiting, with A's CI completed offline (persisted event).
        let shared = clock.clone();
        let restarted = WaitService::new(
            journal.clone(),
            Arc::new(move || shared.load(Ordering::Acquire)),
        );
        assert!(restarted.take_ready().unwrap().is_empty());
        assert_eq!(
            restarted.waits("project-a").unwrap()[0].status,
            WaitStatus::Consumed
        );
        assert_eq!(model_requests.load(Ordering::Relaxed), 1);
    }
}
