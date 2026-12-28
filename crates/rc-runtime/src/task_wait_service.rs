//! Shared deterministic waiting service for durable tasks (Milestone 2E.3).
//!
//! The service extends the existing durable task store and wait records; it is not a second
//! registry or journal. A single headless instance observes due conditions in bounded,
//! fair batches using an injected clock, a process probe (reusing `rc_core::process_identity`
//! or an owned-child probe that preserves exit status), and an explicit file authorizer.
//!
//! Zero-inference guarantees:
//! - recording and observing a wait performs no model/provider call;
//! - an unchanged pending observation writes no wait record or activity and consumes no
//!   inference;
//! - a wait holds no OS thread, database transaction, inference slot or quota lock between
//!   bounded ticks; the GUI remains a consumer that schedules [`TaskWaitService::tick`];
//! - timeouts and lost observations never manufacture completion evidence.
//!
//! When RCommander is closed nothing observes external conditions: on the next start the
//! startup reconciliation marks transient observations unavailable and the service safely
//! reconsiders them when trustworthy evidence is available (matching process identity,
//! re-authorized file root, existing dependency task, or elapsed scheduled time).

use crate::durable_tasks::{
    ResultReference, TaskError, TaskState, TaskStore, WaitEventSource, WaitKind, WaitObservation,
    WaitObservationOutcome, WaitingConditionRecord, WaitingConditionState,
    evaluate_process_observation, evaluate_time_observation,
};
use crate::task_events::{ContinuationEventQuery, ContinuationEventRecord};
use rc_core::policy::{Policy, Request};
use rc_core::process_identity::{ProcessIdentity, ProcessStatus, process_status};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

pub type WaitClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Deterministic observation of a process identity. Production uses the OS probe; tests can use
/// [`OwnedProcessProbe`] to preserve exit status for children that RC itself spawned.
pub trait ProcessProbe: Send + Sync {
    fn observe(&self, pid: u32, started: Option<&str>) -> ProcessStatus;
}

/// Default probe backed by `rc_core::process_identity::process_status`.
#[derive(Clone, Debug, Default)]
pub struct SystemProcessProbe;

impl ProcessProbe for SystemProcessProbe {
    fn observe(&self, pid: u32, started: Option<&str>) -> ProcessStatus {
        process_status(pid, started)
    }
}

struct OwnedEntry {
    identity: ProcessIdentity,
    child: Option<std::process::Child>,
    final_status: Option<ProcessStatus>,
}

/// Process probe for children owned by RC: preserves the real exit code even after the child is
/// reaped, and reports `Replaced` if the PID later names a different process identity.
#[derive(Default)]
pub struct OwnedProcessProbe {
    entries: Mutex<BTreeMap<u32, OwnedEntry>>,
}

impl OwnedProcessProbe {
    pub fn new() -> Self {
        Self::default()
    }

    /// Spawn a child under RC ownership and return its captured identity.
    pub fn spawn(&self, command: &mut std::process::Command) -> std::io::Result<ProcessIdentity> {
        let child = command.spawn()?;
        let identity = ProcessIdentity::capture(child.id());
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() >= 128 {
            // Bound retained completed handles; keep entries whose child is still running.
            let removable: Vec<u32> = entries
                .iter()
                .filter(|(_, entry)| entry.child.is_none())
                .map(|(pid, _)| *pid)
                .collect();
            for pid in removable
                .into_iter()
                .take(entries.len().saturating_sub(127))
            {
                entries.remove(&pid);
            }
        }
        entries.insert(
            identity.pid,
            OwnedEntry {
                identity: identity.clone(),
                child: Some(child),
                final_status: None,
            },
        );
        Ok(identity)
    }

    /// Explicitly register a child process without spawning it (for tests or adopted children).
    pub fn adopt(&self, mut child: std::process::Child) -> ProcessIdentity {
        let identity = ProcessIdentity::capture(child.id());
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match child.try_wait() {
            Ok(Some(status)) => {
                entries.insert(
                    identity.pid,
                    OwnedEntry {
                        identity: identity.clone(),
                        child: None,
                        final_status: Some(exit_status_to_process_status(&status)),
                    },
                );
            }
            Err(_) => {
                entries.insert(
                    identity.pid,
                    OwnedEntry {
                        identity: identity.clone(),
                        child: None,
                        final_status: Some(ProcessStatus::Unknown),
                    },
                );
            }
            Ok(None) => {
                entries.insert(
                    identity.pid,
                    OwnedEntry {
                        identity: identity.clone(),
                        child: Some(child),
                        final_status: None,
                    },
                );
            }
        }
        identity
    }

    /// Wait for an owned child to exit and return its preserved process status.
    pub fn wait(&self, pid: u32) -> Option<ProcessStatus> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries.get_mut(&pid)?;
        if let Some(status) = &entry.final_status {
            return Some(status.clone());
        }
        if let Some(child) = entry.child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let converted = exit_status_to_process_status(&status);
                    entry.final_status = Some(converted.clone());
                    entry.child = None;
                    return Some(converted);
                }
                Ok(None) => return Some(ProcessStatus::Running),
                Err(_) => return Some(ProcessStatus::Unknown),
            }
        }
        entry.final_status.clone()
    }
}

fn exit_status_to_process_status(status: &std::process::ExitStatus) -> ProcessStatus {
    ProcessStatus::Exited {
        exit_code: status.code().map(|code| code as u32),
    }
}

impl ProcessProbe for OwnedProcessProbe {
    fn observe(&self, pid: u32, started: Option<&str>) -> ProcessStatus {
        {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = entries.get_mut(&pid) {
                if let (Some(expected), Some(actual)) = (started, entry.identity.started.as_deref())
                    && expected != actual
                {
                    return ProcessStatus::Replaced;
                }
                if let Some(status) = &entry.final_status {
                    return status.clone();
                }
                if let Some(child) = entry.child.as_mut() {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            let converted = exit_status_to_process_status(&status);
                            entry.final_status = Some(converted.clone());
                            entry.child = None;
                            return converted;
                        }
                        Ok(None) => return ProcessStatus::Running,
                        Err(_) => return ProcessStatus::Unknown,
                    }
                }
                if let Some(status) = &entry.final_status {
                    return status.clone();
                }
                return ProcessStatus::Unknown;
            }
        }
        SystemProcessProbe.observe(pid, started)
    }
}

/// Authorizes a file-wait target and returns its canonicalized path. Errors are short, secret-free
/// reason codes (`file_wait_not_authorized`, `file_observation_permission_revoked`,
/// `file_root_unavailable`, ...).
pub trait FileWaitAuthorizer: Send + Sync {
    fn authorize(&self, reference: &str, now: i64) -> Result<PathBuf, String>;
}

/// Explicit-root authorizer used by tests and callers with a known workspace grant. Roots are
/// re-read on every authorization so revoking a root stops observation immediately.
pub struct PathRootAuthorizer {
    roots: Mutex<Vec<PathBuf>>,
    revoked: std::sync::atomic::AtomicBool,
}

impl PathRootAuthorizer {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        let canonical: Vec<PathBuf> = roots
            .into_iter()
            .filter_map(|root| {
                if root.exists() {
                    std::fs::canonicalize(&root).ok()
                } else {
                    None
                }
            })
            .collect();
        Self {
            roots: Mutex::new(canonical),
            revoked: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn set_roots(&self, roots: Vec<PathBuf>) {
        let canonical: Vec<PathBuf> = roots
            .into_iter()
            .filter_map(|root| std::fs::canonicalize(&root).ok())
            .collect();
        *self.roots.lock().unwrap_or_else(|e| e.into_inner()) = canonical;
        self.revoked
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Revoke all authorized roots while waiting; observation must stop and explain.
    pub fn revoke(&self) {
        self.roots.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.revoked
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn authorize_path(&self, reference: &str) -> Result<PathBuf, String> {
        let raw = Path::new(reference);
        if reference.trim().is_empty() || !raw.is_absolute() {
            return Err("file_wait_path_not_absolute".into());
        }
        if raw
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err("file_wait_path_not_authorized".into());
        }
        if self.revoked.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("file_observation_permission_revoked".into());
        }
        let canonical = rc_core::policy::canonical_for_check(raw)
            .ok_or_else(|| "file_root_unavailable".to_string())?;
        let roots = self.roots.lock().unwrap_or_else(|e| e.into_inner());
        if roots.is_empty() {
            return Err("file_wait_not_authorized".into());
        }
        if !roots.iter().any(|root| canonical.starts_with(root)) {
            return Err("file_wait_not_authorized".into());
        }
        Ok(canonical)
    }
}

impl FileWaitAuthorizer for PathRootAuthorizer {
    fn authorize(&self, reference: &str, _now: i64) -> Result<PathBuf, String> {
        self.authorize_path(reference)
    }
}

/// Authorizer backed by the established `rc_core::policy::Policy` read check. Revoking or expiring
/// the covering grant denies further observation immediately.
pub struct PolicyFileWaitAuthorizer {
    policy: Mutex<Policy>,
    clock: WaitClock,
}

impl PolicyFileWaitAuthorizer {
    pub fn new(policy: Policy, clock: WaitClock) -> Self {
        Self {
            policy: Mutex::new(policy),
            clock,
        }
    }

    pub fn revoke_grant(&self, id: &str) -> bool {
        self.policy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .revoke(id)
    }
}

impl FileWaitAuthorizer for PolicyFileWaitAuthorizer {
    fn authorize(&self, reference: &str, _now: i64) -> Result<PathBuf, String> {
        let raw = Path::new(reference);
        if reference.trim().is_empty() || !raw.is_absolute() {
            return Err("file_wait_path_not_absolute".into());
        }
        if raw
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err("file_wait_path_not_authorized".into());
        }
        let canonical = rc_core::policy::canonical_for_check(raw)
            .ok_or_else(|| "file_root_unavailable".to_string())?;
        let now = (self.clock)();
        let policy = self.policy.lock().unwrap_or_else(|e| e.into_inner());
        let decision = policy.check(&Request::read(&canonical, "task-wait-observer"), now);
        if decision.is_allowed() {
            Ok(canonical)
        } else {
            Err("file_observation_permission_revoked".into())
        }
    }
}

/// Configuration for the deterministic waiter. Intervals are seconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitServiceConfig {
    pub batch_limit: usize,
    pub process_interval_secs: i64,
    pub file_interval_secs: i64,
    pub task_interval_secs: i64,
    pub recheck_unavailable_interval_secs: i64,
    pub max_fallback_interval_secs: i64,
}

impl Default for WaitServiceConfig {
    fn default() -> Self {
        Self {
            batch_limit: 32,
            process_interval_secs: 2,
            file_interval_secs: 5,
            task_interval_secs: 1,
            recheck_unavailable_interval_secs: 10,
            max_fallback_interval_secs: 60,
        }
    }
}

/// Input for registering one durable wait. Use the constructors for the supported condition
/// families; `event_source` and scheduling fields are normalized by the service.
#[derive(Clone, Debug)]
pub struct WaitRegistration {
    pub id: Option<String>,
    pub task_id: String,
    pub attempt_id: Option<String>,
    pub agent_id: Option<String>,
    pub kind: WaitKind,
    pub awaited: String,
    pub event_source: WaitEventSource,
    pub deadline_at: Option<i64>,
    pub resumption_requires_owner: bool,
    pub result_destination: Option<String>,
}

impl WaitRegistration {
    pub fn new(task_id: impl Into<String>, kind: WaitKind, awaited: impl Into<String>) -> Self {
        Self {
            id: None,
            task_id: task_id.into(),
            attempt_id: None,
            agent_id: None,
            kind,
            awaited: awaited.into(),
            event_source: WaitEventSource::Manual {
                instruction: "unspecified".into(),
            },
            deadline_at: None,
            resumption_requires_owner: false,
            result_destination: None,
        }
    }

    pub fn process(
        task_id: impl Into<String>,
        kind: WaitKind,
        awaited: impl Into<String>,
        pid: u32,
        label: impl Into<String>,
    ) -> Self {
        let mut registration = Self::new(task_id, kind, awaited);
        registration.event_source = WaitEventSource::Process {
            pid,
            started: None,
            label: label.into(),
        };
        registration
    }

    pub fn file(
        task_id: impl Into<String>,
        awaited: impl Into<String>,
        path: impl Into<String>,
    ) -> Self {
        let mut registration = Self::new(task_id, WaitKind::FileAvailability, awaited);
        registration.event_source = WaitEventSource::FilePath {
            reference: path.into(),
        };
        registration
    }

    pub fn scheduled_time(task_id: impl Into<String>, awaited: impl Into<String>, at: i64) -> Self {
        let mut registration = Self::new(task_id, WaitKind::ScheduledTime, awaited);
        registration.event_source = WaitEventSource::Time { at };
        registration
    }

    pub fn task_completion(
        task_id: impl Into<String>,
        awaited: impl Into<String>,
        dependency_task_id: impl Into<String>,
    ) -> Self {
        let mut registration = Self::new(task_id, WaitKind::TaskCompletion, awaited);
        registration.event_source = WaitEventSource::Task {
            task_id: dependency_task_id.into(),
        };
        registration
    }

    pub fn owner_approval(
        task_id: impl Into<String>,
        awaited: impl Into<String>,
        decision_id: impl Into<String>,
    ) -> Self {
        let mut registration = Self::new(task_id, WaitKind::OwnerApproval, awaited);
        registration.event_source = WaitEventSource::OwnerDecision {
            decision_id: decision_id.into(),
        };
        registration.resumption_requires_owner = true;
        registration
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn with_attempt(mut self, attempt_id: impl Into<String>) -> Self {
        self.attempt_id = Some(attempt_id.into());
        self
    }

    pub fn with_agent(mut self, agent_id: impl Into<String>) -> Self {
        self.agent_id = Some(agent_id.into());
        self
    }

    pub fn with_deadline(mut self, deadline_at: i64) -> Self {
        self.deadline_at = Some(deadline_at);
        self
    }

    pub fn with_destination(mut self, destination: impl Into<String>) -> Self {
        self.result_destination = Some(destination.into());
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitServiceOutcome {
    Unchanged,
    Updated,
    Satisfied,
    Failed,
    TimedOut,
    Superseded,
    ObservationUnavailable,
    Reactivated,
    StoppedObservation,
    AlreadyClosed,
}

impl WaitServiceOutcome {
    pub fn code(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::Updated => "updated",
            Self::Satisfied => "satisfied",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Superseded => "superseded",
            Self::ObservationUnavailable => "observation_unavailable",
            Self::Reactivated => "reactivated",
            Self::StoppedObservation => "stopped_observation",
            Self::AlreadyClosed => "already_closed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitServiceItem {
    pub wait_id: String,
    pub task_id: String,
    pub outcome: WaitServiceOutcome,
    pub detail: String,
    pub event_id: Option<String>,
}

impl WaitServiceItem {
    fn new(
        wait: &WaitingConditionRecord,
        outcome: WaitServiceOutcome,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            wait_id: wait.id.clone(),
            task_id: wait.task_id.clone(),
            outcome,
            detail: detail.into(),
            event_id: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaitTickReport {
    pub now: i64,
    pub examined: usize,
    pub unchanged: usize,
    pub updated: usize,
    pub satisfied: usize,
    pub failed: usize,
    pub timed_out: usize,
    pub superseded: usize,
    pub observation_unavailable: usize,
    pub reactivated: usize,
    pub stopped_observation: usize,
    pub already_closed: usize,
    pub items: Vec<WaitServiceItem>,
    pub has_more_due: bool,
    pub next_due_at: Option<i64>,
}

impl WaitTickReport {
    pub fn changed(&self) -> bool {
        self.updated > 0
            || self.satisfied > 0
            || self.failed > 0
            || self.timed_out > 0
            || self.superseded > 0
            || self.observation_unavailable > 0
            || self.reactivated > 0
            || self.stopped_observation > 0
            || self.already_closed > 0
    }
}

/// Headless deterministic waiter over the durable task store.
#[derive(Clone)]
pub struct TaskWaitService {
    store: crate::durable_tasks::SqliteTaskStore,
    clock: WaitClock,
    config: WaitServiceConfig,
    process_probe: Arc<dyn ProcessProbe>,
    file_authorizer: Arc<dyn FileWaitAuthorizer>,
}

impl TaskWaitService {
    pub fn new(store: crate::durable_tasks::SqliteTaskStore, clock: WaitClock) -> Self {
        Self {
            store,
            clock,
            config: WaitServiceConfig::default(),
            process_probe: Arc::new(SystemProcessProbe),
            file_authorizer: Arc::new(PathRootAuthorizer::new(Vec::new())),
        }
    }

    pub fn with_system_clock(store: crate::durable_tasks::SqliteTaskStore) -> Self {
        let clock: WaitClock = Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|since| since.as_secs() as i64)
                .unwrap_or(0)
        });
        Self::new(store, clock)
    }

    pub fn with_config(mut self, config: WaitServiceConfig) -> Self {
        self.config = config;
        self
    }

    pub fn with_process_probe(mut self, probe: Arc<dyn ProcessProbe>) -> Self {
        self.process_probe = probe;
        self
    }

    pub fn with_file_authorizer(mut self, authorizer: Arc<dyn FileWaitAuthorizer>) -> Self {
        self.file_authorizer = authorizer;
        self
    }

    pub fn store(&self) -> &crate::durable_tasks::SqliteTaskStore {
        &self.store
    }

    pub fn config(&self) -> &WaitServiceConfig {
        &self.config
    }

    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    fn base_interval_secs(&self, kind: WaitKind) -> i64 {
        match kind {
            WaitKind::Compilation | WaitKind::Tests | WaitKind::ExternalProcess => {
                self.config.process_interval_secs
            }
            WaitKind::FileAvailability => self.config.file_interval_secs,
            WaitKind::TaskCompletion => self.config.task_interval_secs,
            _ => self.config.max_fallback_interval_secs,
        }
    }

    /// Progressive bounded fallback interval: cheap for fresh waits, calmer for hours-long waits.
    fn fallback_interval(&self, kind: WaitKind, started_at: i64, now: i64) -> i64 {
        let base = self.base_interval_secs(kind).max(1);
        let elapsed = now.saturating_sub(started_at).max(0);
        let steps = ((elapsed / 300).min(4)) as u32;
        let scaled = base.saturating_mul(1i64 << steps);
        scaled.clamp(1, self.config.max_fallback_interval_secs.max(1))
    }

    fn pending_due_at(&self, wait: &WaitingConditionRecord, now: i64) -> Option<i64> {
        match wait.kind {
            WaitKind::ScheduledTime => {
                let scheduled = match &wait.event_source {
                    WaitEventSource::Time { at } => Some(*at),
                    _ => None,
                };
                let earliest = match (scheduled, wait.deadline_at) {
                    (Some(at), Some(deadline)) => Some(at.min(deadline)),
                    (Some(at), None) => Some(at),
                    (None, Some(deadline)) => Some(deadline),
                    (None, None) => None,
                };
                earliest.and_then(|at| (at > now).then_some(at))
            }
            _ => {
                let interval = self.fallback_interval(wait.kind, wait.started_at, now);
                Some(now.saturating_add(interval))
            }
        }
    }

    fn derive_wait_id(
        &self,
        registration: &WaitRegistration,
        task_revision: u32,
        source: &WaitEventSource,
    ) -> String {
        let mut material = format!(
            "{}|{}|{}|{}|{:?}|{}",
            registration.task_id,
            task_revision,
            registration.kind.code(),
            registration.awaited,
            source,
            registration.attempt_id.clone().unwrap_or_default()
        );
        let digest = rc_core::checksum::hash_bytes(
            material.as_bytes(),
            rc_core::checksum::Algorithm::Sha256,
        );
        material.clear();
        format!(
            "wait:{}:{}:{}",
            registration.kind.code(),
            task_revision,
            digest.chars().take(16).collect::<String>()
        )
    }

    /// Register a durable wait for a task. Supported automatic conditions are observed by the
    /// worker; unsupported kinds remain explicit manual/owner waits with automatic observation
    /// disabled. Registration is idempotent for the same active wait identity.
    pub fn register(
        &self,
        registration: WaitRegistration,
    ) -> Result<WaitingConditionRecord, TaskError> {
        let now = self.now();
        let Some(task) = self.store.load_task(&registration.task_id)? else {
            return Err(TaskError::NotFound(registration.task_id.clone()));
        };
        if task.state.is_terminal() {
            return Err(TaskError::InvalidInput(
                "terminal task cannot register a waiting condition".into(),
            ));
        }
        let revision = task.current_revision;
        let mut source = registration.event_source.clone();
        let automatic_supported: bool;
        let mut transition = Some(TaskState::Waiting);
        let mut reason = Some(format!("waiting_{}", registration.kind.code()));
        let mut next_action = Some("observe_waiting_condition_without_inference");
        let due_at: Option<i64>;
        match registration.kind {
            WaitKind::Compilation | WaitKind::Tests | WaitKind::ExternalProcess => {
                match &mut source {
                    WaitEventSource::Process { pid, started, .. } => {
                        if *pid == 0 {
                            return Err(TaskError::InvalidInput(
                                "process wait needs a positive pid".into(),
                            ));
                        }
                        if started.is_none() {
                            let identity = ProcessIdentity::capture(*pid);
                            *started = identity.started;
                        }
                    }
                    _ => {
                        return Err(TaskError::InvalidInput(
                            "process wait needs a process event source".into(),
                        ));
                    }
                }
                automatic_supported = true;
                due_at =
                    Some(now.saturating_add(self.fallback_interval(registration.kind, now, now)));
            }
            WaitKind::FileAvailability => {
                let WaitEventSource::FilePath { reference } = &source else {
                    return Err(TaskError::InvalidInput(
                        "file wait needs a file path event source".into(),
                    ));
                };
                self.file_authorizer
                    .authorize(reference, now)
                    .map_err(|reason| {
                        TaskError::InvalidInput(format!("file wait not authorized: {reason}"))
                    })?;
                automatic_supported = true;
                due_at =
                    Some(now.saturating_add(self.fallback_interval(registration.kind, now, now)));
            }
            WaitKind::ScheduledTime => {
                let WaitEventSource::Time { at } = &source else {
                    return Err(TaskError::InvalidInput(
                        "scheduled time wait needs a time event source".into(),
                    ));
                };
                let earliest = registration.deadline_at.map(|d| d.min(*at)).unwrap_or(*at);
                automatic_supported = true;
                due_at = Some(earliest);
            }
            WaitKind::TaskCompletion => {
                let WaitEventSource::Task { task_id } = &source else {
                    return Err(TaskError::InvalidInput(
                        "task completion wait needs a task event source".into(),
                    ));
                };
                if task_id.trim().is_empty() {
                    return Err(TaskError::InvalidInput(
                        "task completion wait needs a dependency task id".into(),
                    ));
                }
                if task_id == &registration.task_id {
                    return Err(TaskError::CircularRelationship);
                }
                automatic_supported = true;
                due_at = Some(now);
            }
            WaitKind::CiWorkflow
            | WaitKind::NetworkAvailability
            | WaitKind::ProviderAvailability
            | WaitKind::MemoryOrVram => {
                automatic_supported = false;
                next_action = Some("automatic_observation_unsupported");
                due_at = None;
            }
            WaitKind::OwnerApproval => {
                automatic_supported = false;
                transition = Some(TaskState::AwaitingOwner);
                reason = Some("waiting_owner_approval".into());
                next_action = Some("owner_decision_required");
                due_at = None;
            }
            WaitKind::ManualIntervention => {
                automatic_supported = false;
                reason = Some("waiting_manual_intervention".into());
                next_action = Some("manual_intervention_required");
                due_at = None;
            }
        }
        let agent_id = registration
            .agent_id
            .clone()
            .or_else(|| task.responsible_agent_id.clone())
            .or_else(|| {
                registration.attempt_id.as_ref().and_then(|attempt_id| {
                    self.store
                        .list_attempts(&registration.task_id)
                        .ok()
                        .and_then(|attempts| {
                            attempts
                                .into_iter()
                                .find(|attempt| &attempt.id == attempt_id)
                                .map(|attempt| attempt.responsible_agent_id)
                        })
                })
            });
        let destination = registration
            .result_destination
            .clone()
            .or_else(|| agent_id.clone())
            .unwrap_or_else(|| "owner".to_string());
        let id = registration
            .id
            .clone()
            .unwrap_or_else(|| self.derive_wait_id(&registration, revision, &source));
        let base_interval = self.base_interval_secs(registration.kind).max(1) as u32;
        let mut wait = WaitingConditionRecord::new(
            &id,
            &registration.task_id,
            registration.attempt_id.as_deref(),
            registration.kind,
            &registration.awaited,
            now,
        )?;
        wait.task_revision = revision;
        wait.attempt_agent_id = agent_id;
        wait.event_source = source;
        wait.deadline_at = registration.deadline_at;
        wait.wake_policy = if automatic_supported {
            match registration.kind {
                WaitKind::ScheduledTime => crate::durable_tasks::WakePolicy::OnEvent,
                _ => crate::durable_tasks::WakePolicy::Scheduled {
                    interval_seconds: base_interval,
                },
            }
        } else {
            crate::durable_tasks::WakePolicy::Manual
        };
        wait.automatic_observation = automatic_supported;
        wait.resumption_requires_owner =
            registration.resumption_requires_owner || registration.kind == WaitKind::OwnerApproval;
        wait.result_destination = Some(destination);
        wait.next_check_at = due_at;
        wait.next_due_at = due_at;
        wait.seal();
        let (stored, _created) = self.store.register_task_wait(
            &wait,
            transition,
            reason.as_deref(),
            next_action,
            now,
        )?;
        Ok(stored)
    }

    fn evaluate_condition(&self, wait: &WaitingConditionRecord, now: i64) -> WaitObservation {
        match wait.kind {
            WaitKind::Compilation | WaitKind::Tests | WaitKind::ExternalProcess => {
                let WaitEventSource::Process { pid, started, .. } = &wait.event_source else {
                    return WaitObservation::Unavailable {
                        detail: "process_source_missing".into(),
                    };
                };
                let status = self.process_probe.observe(*pid, started.as_deref());
                evaluate_process_observation(wait.kind, &status)
            }
            WaitKind::FileAvailability => {
                let WaitEventSource::FilePath { reference } = &wait.event_source else {
                    return WaitObservation::Unavailable {
                        detail: "file_source_missing".into(),
                    };
                };
                let path = match self.file_authorizer.authorize(reference, now) {
                    Ok(path) => path,
                    Err(reason) => {
                        return WaitObservation::Unavailable { detail: reason };
                    }
                };
                match std::fs::metadata(&path) {
                    Ok(metadata) if metadata.is_file() => WaitObservation::Satisfied {
                        detail: "file_present".into(),
                    },
                    Ok(_) => WaitObservation::Pending {
                        detail: "file_target_not_regular".into(),
                    },
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        let parent_missing = path.parent().is_none_or(|parent| !parent.exists());
                        if parent_missing {
                            WaitObservation::Unavailable {
                                detail: "file_parent_unavailable".into(),
                            }
                        } else {
                            WaitObservation::Pending {
                                detail: "file_not_present".into(),
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                        WaitObservation::Unavailable {
                            detail: "file_observation_access_denied".into(),
                        }
                    }
                    Err(_) => WaitObservation::Unavailable {
                        detail: "file_observation_unavailable".into(),
                    },
                }
            }
            WaitKind::ScheduledTime => {
                let scheduled = match &wait.event_source {
                    WaitEventSource::Time { at } => Some(*at),
                    _ => None,
                };
                evaluate_time_observation(now, wait.deadline_at, scheduled)
            }
            WaitKind::TaskCompletion => {
                let WaitEventSource::Task { task_id } = &wait.event_source else {
                    return WaitObservation::Unavailable {
                        detail: "task_source_missing".into(),
                    };
                };
                match self.store.load_task(task_id) {
                    Ok(Some(dependency)) => match dependency.state {
                        TaskState::Completed => WaitObservation::Satisfied {
                            detail: "dependency_completed".into(),
                        },
                        TaskState::Failed => WaitObservation::Failed {
                            detail: "dependency_failed".into(),
                        },
                        TaskState::Cancelled => WaitObservation::Failed {
                            detail: "dependency_cancelled".into(),
                        },
                        TaskState::Interrupted | TaskState::Reconciling | TaskState::Unknown => {
                            WaitObservation::Pending {
                                detail: "dependency_requires_reconciliation".into(),
                            }
                        }
                        _ => WaitObservation::Pending {
                            detail: "dependency_pending".into(),
                        },
                    },
                    Ok(None) => WaitObservation::Failed {
                        detail: "dependency_task_missing".into(),
                    },
                    Err(error) => WaitObservation::Unavailable {
                        detail: format!("dependency_unreadable_{}", error.code()),
                    },
                }
            }
            _ => WaitObservation::Unavailable {
                detail: "automatic_observation_unsupported".into(),
            },
        }
    }
}

fn unavailable_stops_observation(detail: &str) -> bool {
    matches!(
        detail,
        "process_identity_replaced"
            | "process_exited_without_exit_code"
            | "file_observation_permission_revoked"
            | "file_wait_not_authorized"
            | "file_observation_access_denied"
            | "automatic_observation_unsupported"
    )
}

impl TaskWaitService {
    fn latest_event_id(&self, wait_id: &str, observed_at: i64) -> Option<String> {
        self.store
            .list_continuation_events(&ContinuationEventQuery {
                waiting_id: Some(wait_id.to_string()),
                include_fenced: true,
                limit: 4,
                ..Default::default()
            })
            .ok()
            .and_then(|events| {
                events
                    .into_iter()
                    .find(|event| event.observed_at == observed_at)
                    .map(|event| event.id)
            })
    }

    fn finish_item(
        &self,
        report: &mut WaitTickReport,
        wait: &WaitingConditionRecord,
        outcome: WaitServiceOutcome,
        detail: impl Into<String>,
        now: i64,
    ) {
        match outcome {
            WaitServiceOutcome::Unchanged => report.unchanged += 1,
            WaitServiceOutcome::Updated => report.updated += 1,
            WaitServiceOutcome::Satisfied => report.satisfied += 1,
            WaitServiceOutcome::Failed => report.failed += 1,
            WaitServiceOutcome::TimedOut => report.timed_out += 1,
            WaitServiceOutcome::Superseded => report.superseded += 1,
            WaitServiceOutcome::ObservationUnavailable => report.observation_unavailable += 1,
            WaitServiceOutcome::Reactivated => report.reactivated += 1,
            WaitServiceOutcome::StoppedObservation => report.stopped_observation += 1,
            WaitServiceOutcome::AlreadyClosed => report.already_closed += 1,
        }
        let mut item = WaitServiceItem::new(wait, outcome, detail);
        if matches!(
            outcome,
            WaitServiceOutcome::Satisfied
                | WaitServiceOutcome::Failed
                | WaitServiceOutcome::TimedOut
                | WaitServiceOutcome::Superseded
                | WaitServiceOutcome::ObservationUnavailable
                | WaitServiceOutcome::StoppedObservation
        ) {
            item.event_id = self.latest_event_id(&wait.id, now);
        }
        report.items.push(item);
    }

    fn process_active_wait(
        &self,
        wait: &WaitingConditionRecord,
        now: i64,
        report: &mut WaitTickReport,
    ) -> Result<(), TaskError> {
        let observation = self.evaluate_condition(wait, now);
        match observation {
            WaitObservation::Pending { ref detail } => {
                let result = self.store.observe_wait(&wait.id, None, &observation, now)?;
                let outcome = match result.outcome {
                    WaitObservationOutcome::Unchanged => WaitServiceOutcome::Unchanged,
                    WaitObservationOutcome::Updated => WaitServiceOutcome::Updated,
                    WaitObservationOutcome::Superseded => WaitServiceOutcome::Superseded,
                    WaitObservationOutcome::AlreadyClosed => WaitServiceOutcome::AlreadyClosed,
                    _ => WaitServiceOutcome::Unchanged,
                };
                self.finish_item(report, &result.condition, outcome, detail.clone(), now);
                let due = if matches!(
                    outcome,
                    WaitServiceOutcome::Superseded | WaitServiceOutcome::AlreadyClosed
                ) {
                    None
                } else {
                    self.pending_due_at(&result.condition, now)
                };
                self.store.schedule_wait_due(&wait.id, due, now)?;
            }
            WaitObservation::Satisfied { ref detail } => {
                let result =
                    self.store
                        .observe_wait(&wait.id, Some("waiter-outcome"), &observation, now)?;
                let outcome = match result.outcome {
                    WaitObservationOutcome::Satisfied => WaitServiceOutcome::Satisfied,
                    WaitObservationOutcome::AlreadySatisfied => WaitServiceOutcome::Satisfied,
                    WaitObservationOutcome::Superseded => WaitServiceOutcome::Superseded,
                    WaitObservationOutcome::AlreadyClosed => WaitServiceOutcome::AlreadyClosed,
                    _ => WaitServiceOutcome::Satisfied,
                };
                self.finish_item(report, &result.condition, outcome, detail.clone(), now);
                self.store.schedule_wait_due(&wait.id, None, now)?;
            }
            WaitObservation::Failed { ref detail } => {
                let result =
                    self.store
                        .observe_wait(&wait.id, Some("waiter-outcome"), &observation, now)?;
                let outcome = match result.outcome {
                    WaitObservationOutcome::Failed => WaitServiceOutcome::Failed,
                    WaitObservationOutcome::Superseded => WaitServiceOutcome::Superseded,
                    WaitObservationOutcome::AlreadyClosed => WaitServiceOutcome::AlreadyClosed,
                    _ => WaitServiceOutcome::Failed,
                };
                self.finish_item(report, &result.condition, outcome, detail.clone(), now);
                self.store.schedule_wait_due(&wait.id, None, now)?;
            }
            WaitObservation::TimedOut => {
                let result = self.store.observe_wait(&wait.id, None, &observation, now)?;
                let outcome = match result.outcome {
                    WaitObservationOutcome::TimedOut => WaitServiceOutcome::TimedOut,
                    WaitObservationOutcome::Superseded => WaitServiceOutcome::Superseded,
                    WaitObservationOutcome::AlreadyClosed => WaitServiceOutcome::AlreadyClosed,
                    _ => WaitServiceOutcome::TimedOut,
                };
                self.finish_item(report, &result.condition, outcome, "deadline_elapsed", now);
                self.store.schedule_wait_due(&wait.id, None, now)?;
            }
            WaitObservation::Unavailable { ref detail } => {
                let stop = unavailable_stops_observation(detail);
                let record = self
                    .store
                    .record_wait_observation_unavailable(&wait.id, detail, stop, now)?;
                let outcome = if record.state == WaitingConditionState::Superseded {
                    WaitServiceOutcome::Superseded
                } else {
                    WaitServiceOutcome::ObservationUnavailable
                };
                self.finish_item(report, &record, outcome, detail.clone(), now);
                if stop && outcome == WaitServiceOutcome::ObservationUnavailable {
                    report.stopped_observation += 1;
                }
                let due = if stop {
                    None
                } else {
                    Some(now.saturating_add(self.config.recheck_unavailable_interval_secs.max(1)))
                };
                self.store.schedule_wait_due(&wait.id, due, now)?;
            }
        }
        Ok(())
    }

    fn reconsider_unavailable_wait(
        &self,
        wait: &WaitingConditionRecord,
        now: i64,
        report: &mut WaitTickReport,
    ) -> Result<(), TaskError> {
        let observation = self.evaluate_condition(wait, now);
        match observation {
            WaitObservation::Satisfied { ref detail } | WaitObservation::Failed { ref detail } => {
                let reactivated = self.store.reactivate_wait_observation(
                    &wait.id,
                    "observation_reconsidered_after_restart",
                    Some(now),
                    now,
                )?;
                if reactivated.state == WaitingConditionState::Superseded {
                    self.finish_item(
                        report,
                        &reactivated,
                        WaitServiceOutcome::Superseded,
                        "task_changed_while_unavailable",
                        now,
                    );
                    self.store.schedule_wait_due(&wait.id, None, now)?;
                    return Ok(());
                }
                let result =
                    self.store
                        .observe_wait(&wait.id, Some("waiter-outcome"), &observation, now)?;
                let outcome = match result.outcome {
                    WaitObservationOutcome::Satisfied => WaitServiceOutcome::Satisfied,
                    WaitObservationOutcome::AlreadySatisfied => WaitServiceOutcome::Satisfied,
                    WaitObservationOutcome::Failed => WaitServiceOutcome::Failed,
                    WaitObservationOutcome::Superseded => WaitServiceOutcome::Superseded,
                    _ => WaitServiceOutcome::AlreadyClosed,
                };
                self.finish_item(report, &result.condition, outcome, detail.clone(), now);
                self.store.schedule_wait_due(&wait.id, None, now)?;
            }
            WaitObservation::TimedOut => {
                let reactivated = self.store.reactivate_wait_observation(
                    &wait.id,
                    "observation_reconsidered_after_restart",
                    Some(now),
                    now,
                )?;
                if reactivated.state == WaitingConditionState::Superseded {
                    self.finish_item(
                        report,
                        &reactivated,
                        WaitServiceOutcome::Superseded,
                        "task_changed_while_unavailable",
                        now,
                    );
                    self.store.schedule_wait_due(&wait.id, None, now)?;
                    return Ok(());
                }
                let result = self.store.observe_wait(&wait.id, None, &observation, now)?;
                let outcome = match result.outcome {
                    WaitObservationOutcome::TimedOut => WaitServiceOutcome::TimedOut,
                    WaitObservationOutcome::Superseded => WaitServiceOutcome::Superseded,
                    _ => WaitServiceOutcome::AlreadyClosed,
                };
                self.finish_item(report, &result.condition, outcome, "deadline_elapsed", now);
                self.store.schedule_wait_due(&wait.id, None, now)?;
            }
            WaitObservation::Pending { ref detail } => {
                let due = self.pending_due_at(wait, now);
                let record = self
                    .store
                    .reactivate_wait_observation(&wait.id, detail, due, now)?;
                let outcome = if record.state == WaitingConditionState::Superseded {
                    WaitServiceOutcome::Superseded
                } else {
                    WaitServiceOutcome::Reactivated
                };
                self.finish_item(report, &record, outcome, detail.clone(), now);
            }
            WaitObservation::Unavailable { ref detail } => {
                let stop = unavailable_stops_observation(detail);
                if stop && wait.automatic_observation {
                    let record = self
                        .store
                        .stop_unavailable_wait_observation(&wait.id, detail, now)?;
                    self.finish_item(
                        report,
                        &record,
                        WaitServiceOutcome::StoppedObservation,
                        detail,
                        now,
                    );
                }
                let due = if stop {
                    None
                } else {
                    Some(
                        now.saturating_add(
                            self.config
                                .recheck_unavailable_interval_secs
                                .max(1)
                                .saturating_mul(2),
                        ),
                    )
                };
                self.store.schedule_wait_due(&wait.id, due, now)?;
            }
        }
        Ok(())
    }

    /// Observe all due automatic waits in one bounded, fair batch. The caller (GUI loop, CLI or
    /// tests) schedules the next tick from the returned `next_due_at`; the service itself holds no
    /// thread, database transaction or inference resource between ticks.
    pub fn tick(&self) -> Result<WaitTickReport, TaskError> {
        let now = self.now();
        let batch_limit = self.config.batch_limit.max(1);
        let due = self.store.list_due_waits(now, batch_limit)?;
        let mut report = WaitTickReport {
            now,
            examined: due.len(),
            ..Default::default()
        };
        for wait in &due {
            if wait.state == WaitingConditionState::ObservationUnavailable {
                self.reconsider_unavailable_wait(wait, now, &mut report)?;
            } else if wait.state == WaitingConditionState::Active {
                self.process_active_wait(wait, now, &mut report)?;
            }
        }
        report.has_more_due = if due.len() >= batch_limit {
            self.store
                .list_due_waits(now, 1)
                .map(|more| !more.is_empty())
                .unwrap_or(false)
        } else {
            false
        };
        report.next_due_at = self.store.next_wait_due_at()?;
        Ok(report)
    }

    /// Number of active/observation-unavailable waits with automatic observation enabled.
    pub fn pending_automatic_wait_count(&self) -> Result<usize, TaskError> {
        Ok(self
            .store
            .active_waits(crate::session_store::MAX_PAGE_LIMIT)?
            .into_iter()
            .filter(|wait| wait.automatic_observation && !wait.state.is_terminal())
            .count())
    }

    /// Convenience re-export of the latest continuation event for a wait (for consumers/tests).
    pub fn latest_event_for_wait(
        &self,
        wait_id: &str,
    ) -> Result<Option<ContinuationEventRecord>, TaskError> {
        Ok(self
            .store
            .list_continuation_events(&ContinuationEventQuery {
                waiting_id: Some(wait_id.to_string()),
                include_fenced: true,
                limit: 1,
                ..Default::default()
            })?
            .into_iter()
            .next())
    }

    /// Convenience re-export of a wait's durable result reference when satisfied.
    pub fn wait_result(
        &self,
        wait: &WaitingConditionRecord,
    ) -> Result<Option<ResultReference>, TaskError> {
        if wait.state != WaitingConditionState::Satisfied {
            return Ok(None);
        }
        let events = self
            .store
            .list_continuation_events(&ContinuationEventQuery {
                waiting_id: Some(wait.id.clone()),
                limit: 4,
                ..Default::default()
            })?;
        let Some(event) = events.iter().find(|event| {
            event.category == crate::task_events::ContinuationEventCategory::WaitSatisfied
        }) else {
            return Ok(None);
        };
        let Some(result_id) = event.evidence_refs.first() else {
            return Ok(None);
        };
        self.store.load_task_result(result_id)
    }
}

#[cfg(test)]
mod tests;
