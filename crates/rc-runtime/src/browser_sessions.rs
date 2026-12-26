//! Durable multi-session browser bookkeeping and the background worker that owns a live session.
//!
//! One `BrowserWorker` owns one `BrowserSession` on its own thread. The UI or the scheduler only
//! sends typed commands and reads an immutable snapshot, so Chrome navigation, page loads and
//! shutdown can never block the frame or the scheduler's inference slot.
//!
//! `BrowserSessionRegistry` is the durable side: each session keeps its stable identity (owner,
//! project, task, agent, workload, grant), current phase, page state and a fenced lease
//! `(holder, epoch, expires_at)`. Only the exact live lease holder may act on a session; a lease
//! taken over after expiry increments the epoch and the old holder is refused. After a restart
//! live sessions are marked `Interrupted` and never silently replayed; their metadata stays for
//! inspection and cleanup.

use crate::agent_browser::{
    BrowserAction, BrowserObservation, BrowserSession, BrowserSessionConfig, SessionState,
    StepOutcome, TaskBoardActivity,
};
use crate::browser_chrome::BrowserBackendKind;
use crate::browser_egress::BrowserNetworkDenial;
use crate::visual::{
    ModelObservationCaps, ObservationConsideration, ObservationMode, VisualObservation,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub const BROWSER_SESSION_REGISTRY_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSessionIdentity {
    pub session_id: String,
    pub workload_id: String,
    pub task_id: String,
    pub project_id: String,
    pub agent_id: String,
    pub grant_id: String,
}

impl BrowserSessionIdentity {
    pub fn new(
        session_id: impl Into<String>,
        workload_id: impl Into<String>,
        task_id: impl Into<String>,
        project_id: impl Into<String>,
        agent_id: impl Into<String>,
        grant_id: impl Into<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            workload_id: workload_id.into(),
            task_id: task_id.into(),
            project_id: project_id.into(),
            agent_id: agent_id.into(),
            grant_id: grant_id.into(),
        }
    }

    pub fn validate(&self) -> Result<(), RegistryError> {
        for value in [
            &self.session_id,
            &self.workload_id,
            &self.task_id,
            &self.project_id,
            &self.agent_id,
            &self.grant_id,
        ] {
            if value.trim().is_empty() || value.chars().any(char::is_control) {
                return Err(RegistryError::InvalidIdentity);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSessionPhase {
    Active,
    Waiting,
    Paused,
    Takeover,
    /// A previous process stopped while this session was live; page state must be revalidated.
    Interrupted,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserLease {
    pub holder: String,
    pub epoch: u64,
    pub expires_at_ms: u64,
}

impl BrowserLease {
    pub fn live_for(&self, holder: &str, epoch: u64, now_ms: u64) -> bool {
        self.epoch == epoch && self.holder == holder && self.expires_at_ms > now_ms
    }

    pub fn live(&self, now_ms: u64) -> bool {
        !self.holder.is_empty() && self.expires_at_ms > now_ms
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSessionRecord {
    pub version: u32,
    pub identity: BrowserSessionIdentity,
    pub config: BrowserSessionConfig,
    pub phase: BrowserSessionPhase,
    pub revision: u64,
    pub page_count: u32,
    pub current_url: String,
    pub last_action: Option<String>,
    pub steps_executed: u32,
    pub lease: BrowserLease,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub stopped_at_ms: Option<u64>,
    /// True until the owning worker has closed Chrome and the temporary profile is gone.
    pub cleanup_pending: bool,
}

impl BrowserSessionRecord {
    pub fn is_live(&self) -> bool {
        !matches!(
            self.phase,
            BrowserSessionPhase::Stopped | BrowserSessionPhase::Interrupted
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryError {
    InvalidIdentity,
    DuplicateSession(String),
    Missing(String),
    LeaseBusy(String),
    LeaseFenced(String),
    LeaseExpired(String),
    Io(String),
}

impl std::fmt::Display for RegistryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegistryError::InvalidIdentity => {
                write!(formatter, "browser.registry.invalid_identity")
            }
            RegistryError::DuplicateSession(id) => {
                write!(formatter, "browser.registry.duplicate_session: {id}")
            }
            RegistryError::Missing(id) => write!(formatter, "browser.registry.missing: {id}"),
            RegistryError::LeaseBusy(id) => write!(formatter, "browser.registry.lease_busy: {id}"),
            RegistryError::LeaseFenced(id) => {
                write!(formatter, "browser.registry.lease_fenced: {id}")
            }
            RegistryError::LeaseExpired(id) => {
                write!(formatter, "browser.registry.lease_expired: {id}")
            }
            RegistryError::Io(error) => write!(formatter, "browser.registry.io: {error}"),
        }
    }
}

impl std::error::Error for RegistryError {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RegistryFile {
    version: u32,
    sessions: BTreeMap<String, BrowserSessionRecord>,
}

/// Durable registry of browser session metadata. No page text, screenshots, cookies or
/// credentials are stored here: only identity, origin grant reference, page state counters and
/// the lease needed to fence one controller.
#[derive(Clone, Debug)]
pub struct BrowserSessionRegistry {
    path: PathBuf,
    file: RegistryFile,
}

impl BrowserSessionRegistry {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, RegistryError> {
        let path = path.into();
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<RegistryFile>(&text)
                .map_err(|error| RegistryError::Io(error.to_string()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => RegistryFile {
                version: BROWSER_SESSION_REGISTRY_VERSION,
                sessions: BTreeMap::new(),
            },
            Err(error) => return Err(RegistryError::Io(error.to_string())),
        };
        Ok(Self { path, file })
    }

    fn save(&self) -> Result<(), RegistryError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|error| RegistryError::Io(error.to_string()))?;
        }
        let encoded = serde_json::to_vec_pretty(&self.file)
            .map_err(|error| RegistryError::Io(error.to_string()))?;
        let temporary = self.path.with_extension("json.tmp");
        fs::write(&temporary, &encoded).map_err(|error| RegistryError::Io(error.to_string()))?;
        if let Err(first) = fs::rename(&temporary, &self.path) {
            // Windows may refuse replacing an existing file with rename in some configurations.
            let _ = fs::remove_file(&self.path);
            fs::rename(&temporary, &self.path).map_err(|_| RegistryError::Io(first.to_string()))?;
        }
        Ok(())
    }

    pub fn sessions(&self) -> Vec<&BrowserSessionRecord> {
        self.file.sessions.values().collect()
    }

    pub fn get(&self, session_id: &str) -> Option<&BrowserSessionRecord> {
        self.file.sessions.get(session_id)
    }

    /// Register a new session under a fresh lease. Duplicate ids are refused rather than
    /// silently replacing an earlier session's identity.
    pub fn create(
        &mut self,
        identity: BrowserSessionIdentity,
        config: BrowserSessionConfig,
        now_ms: u64,
        holder: &str,
        lease_ttl_ms: u64,
    ) -> Result<BrowserSessionRecord, RegistryError> {
        identity.validate()?;
        if holder.trim().is_empty() {
            return Err(RegistryError::InvalidIdentity);
        }
        if self.file.sessions.contains_key(&identity.session_id) {
            return Err(RegistryError::DuplicateSession(identity.session_id.clone()));
        }
        let record = BrowserSessionRecord {
            version: BROWSER_SESSION_REGISTRY_VERSION,
            identity,
            config,
            phase: BrowserSessionPhase::Active,
            revision: 1,
            page_count: 1,
            current_url: String::new(),
            last_action: None,
            steps_executed: 0,
            lease: BrowserLease {
                holder: holder.to_string(),
                epoch: 1,
                expires_at_ms: now_ms.saturating_add(lease_ttl_ms.max(1)),
            },
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            stopped_at_ms: None,
            cleanup_pending: false,
        };
        self.file
            .sessions
            .insert(record.identity.session_id.clone(), record.clone());
        self.save()?;
        Ok(record)
    }

    /// Verify the exact holder, epoch and deadline. A live foreign lease is never displaced by
    /// this check: the caller has to wait for expiry or use `take_over`.
    pub fn verify_lease(
        &self,
        session_id: &str,
        holder: &str,
        epoch: u64,
        now_ms: u64,
    ) -> Result<&BrowserSessionRecord, RegistryError> {
        let record = self
            .get(session_id)
            .ok_or_else(|| RegistryError::Missing(session_id.to_string()))?;
        if record.phase == BrowserSessionPhase::Stopped {
            return Err(RegistryError::LeaseFenced(session_id.to_string()));
        }
        if !record.lease.live(now_ms) {
            return Err(RegistryError::LeaseExpired(session_id.to_string()));
        }
        if !record.lease.live_for(holder, epoch, now_ms) {
            return Err(RegistryError::LeaseFenced(session_id.to_string()));
        }
        Ok(record)
    }

    /// Take over an expired or unheld lease, incrementing the fencing epoch.
    pub fn take_over_lease(
        &mut self,
        session_id: &str,
        holder: &str,
        now_ms: u64,
        lease_ttl_ms: u64,
    ) -> Result<u64, RegistryError> {
        if holder.trim().is_empty() {
            return Err(RegistryError::InvalidIdentity);
        }
        let record = self
            .file
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| RegistryError::Missing(session_id.to_string()))?;
        if record.phase == BrowserSessionPhase::Stopped {
            return Err(RegistryError::LeaseFenced(session_id.to_string()));
        }
        if record.lease.live(now_ms) && record.lease.holder != holder {
            return Err(RegistryError::LeaseBusy(session_id.to_string()));
        }
        record.lease.epoch = record.lease.epoch.saturating_add(1);
        record.lease.holder = holder.to_string();
        record.lease.expires_at_ms = now_ms.saturating_add(lease_ttl_ms.max(1));
        record.updated_at_ms = now_ms;
        let epoch = record.lease.epoch;
        self.save()?;
        Ok(epoch)
    }

    pub fn renew_lease(
        &mut self,
        session_id: &str,
        holder: &str,
        epoch: u64,
        now_ms: u64,
        lease_ttl_ms: u64,
    ) -> Result<(), RegistryError> {
        let record = self
            .file
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| RegistryError::Missing(session_id.to_string()))?;
        if record.phase == BrowserSessionPhase::Stopped {
            return Err(RegistryError::LeaseFenced(session_id.to_string()));
        }
        if !record.lease.live_for(holder, epoch, now_ms) {
            return Err(RegistryError::LeaseFenced(session_id.to_string()));
        }
        record.lease.expires_at_ms = now_ms.saturating_add(lease_ttl_ms.max(1));
        record.updated_at_ms = now_ms;
        self.save()
    }

    /// Record progress (revision, pages, URL, phase) only under the exact live lease.
    #[allow(clippy::too_many_arguments)]
    pub fn update_progress(
        &mut self,
        session_id: &str,
        holder: &str,
        epoch: u64,
        now_ms: u64,
        phase: BrowserSessionPhase,
        revision: u64,
        page_count: u32,
        current_url: &str,
        last_action: Option<&str>,
    ) -> Result<(), RegistryError> {
        self.verify_lease(session_id, holder, epoch, now_ms)?;
        let record = self
            .file
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| RegistryError::Missing(session_id.to_string()))?;
        record.phase = phase;
        record.revision = revision;
        record.page_count = page_count;
        record.current_url = current_url.to_string();
        if let Some(action) = last_action {
            record.last_action = Some(action.to_string());
        }
        record.steps_executed = record
            .steps_executed
            .saturating_add(u64::from(last_action.is_some()) as u32);
        record.updated_at_ms = now_ms;
        self.save()
    }

    /// Mark a session stopped and require its worker to clean its profile before the record is
    /// purged. This is also valid for an expired lease during shutdown.
    pub fn mark_stopped(
        &mut self,
        session_id: &str,
        now_ms: u64,
    ) -> Result<BrowserSessionRecord, RegistryError> {
        let record = self
            .file
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| RegistryError::Missing(session_id.to_string()))?;
        record.phase = BrowserSessionPhase::Stopped;
        record.stopped_at_ms = Some(now_ms);
        record.updated_at_ms = now_ms;
        record.cleanup_pending = true;
        record.lease.expires_at_ms = 0;
        record.lease.holder.clear();
        let clone = record.clone();
        self.save()?;
        Ok(clone)
    }

    pub fn acknowledge_cleanup(&mut self, session_id: &str) -> Result<bool, RegistryError> {
        if let Some(record) = self.file.sessions.get_mut(session_id) {
            record.cleanup_pending = false;
            let removed = record.phase == BrowserSessionPhase::Stopped;
            if removed {
                self.file.sessions.remove(session_id);
            }
            self.save()?;
            Ok(removed)
        } else {
            Ok(false)
        }
    }

    /// Sessions that still need their Chrome process/profile cleaned before their record may go.
    pub fn cleanup_pending(&self) -> Vec<BrowserSessionRecord> {
        self.file
            .sessions
            .values()
            .filter(|record| record.cleanup_pending)
            .cloned()
            .collect()
    }

    /// Called once by a new process at startup. Any session that was live is marked
    /// `Interrupted`, its lease cleared and its profile flagged for cleanup. Stopped records
    /// with `cleanup_pending` stay until acknowledged. Returns the records that were live.
    pub fn recover_after_restart(&mut self, now_ms: u64) -> Vec<BrowserSessionRecord> {
        let mut recovered = Vec::new();
        for record in self.file.sessions.values_mut() {
            if record.is_live() {
                record.phase = BrowserSessionPhase::Interrupted;
                record.lease.holder.clear();
                record.lease.expires_at_ms = 0;
                record.cleanup_pending = true;
                record.updated_at_ms = now_ms;
                recovered.push(record.clone());
            }
        }
        if !recovered.is_empty() {
            let _ = self.save();
        }
        recovered
    }

    /// Remove interrupted records whose process is gone and whose cleanup needs no worker.
    pub fn purge_interrupted(&mut self) -> usize {
        let before = self.file.sessions.len();
        self.file
            .sessions
            .retain(|_, record| record.phase != BrowserSessionPhase::Interrupted);
        let removed = before - self.file.sessions.len();
        if removed > 0 {
            let _ = self.save();
        }
        removed
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Immutable view the UI and scheduler read without locking the browser session itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserWorkerPhase {
    Starting,
    Running,
    Failed(String),
    Stopped,
}

impl BrowserWorkerPhase {
    fn is_busy(&self) -> bool {
        matches!(self, Self::Starting | Self::Running)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserWorkerSnapshot {
    pub session_id: String,
    pub phase: BrowserWorkerPhase,
    pub activity: Option<TaskBoardActivity>,
    pub observation: Option<BrowserObservation>,
    pub last_outcome: Option<StepOutcome>,
    pub backend_denial: Option<BrowserNetworkDenial>,
    pub outcome_seq: u64,
}

impl BrowserWorkerSnapshot {
    pub fn is_stopped(&self) -> bool {
        matches!(
            self.phase,
            BrowserWorkerPhase::Stopped | BrowserWorkerPhase::Failed(_)
        )
    }

    pub fn state(&self) -> Option<SessionState> {
        self.activity.as_ref().map(|activity| activity.state)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserWorkerEvent {
    Outcome {
        session_id: String,
        seq: u64,
        outcome: Box<StepOutcome>,
    },
    OwnerReturned {
        session_id: String,
        ok: bool,
        revision: Option<u64>,
        error: Option<String>,
    },
    Stopped {
        session_id: String,
    },
    StartFailed {
        session_id: String,
        error: String,
    },
    Visual {
        session_id: String,
        seq: u64,
        visual: Box<VisualObservation>,
        mode: ObservationMode,
        image_tokens: u64,
    },
    VisualFailed {
        session_id: String,
        seq: u64,
        error: String,
    },
}

enum BrowserWorkerCommand {
    Action {
        action: BrowserAction,
        now_ms: u64,
    },
    Step {
        now_ms: u64,
    },
    Pause,
    Resume,
    Takeover {
        now_ms: u64,
    },
    Return {
        now_ms: u64,
    },
    ClearDenial,
    Refresh {
        now_ms: u64,
    },
    CaptureVisual {
        caps: ModelObservationCaps,
        mode: ObservationMode,
        consideration: ObservationConsideration,
        patch_px: u32,
    },
    Stop,
}

/// One live browser session on its own thread.
///
/// Commands are queued; the handle never waits for Chrome. The latest snapshot is shared behind
/// a short mutex and events are drained by the caller (`try_events`).
pub struct BrowserWorker {
    session_id: String,
    commands: Sender<BrowserWorkerCommand>,
    snapshot: Arc<Mutex<BrowserWorkerSnapshot>>,
    events: Receiver<BrowserWorkerEvent>,
    join: Option<JoinHandle<()>>,
}

impl BrowserWorker {
    pub fn spawn(
        session_id: impl Into<String>,
        backend: BrowserBackendKind,
        config: BrowserSessionConfig,
        start_ms: u64,
    ) -> Self {
        let session_id = session_id.into();
        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let snapshot = Arc::new(Mutex::new(BrowserWorkerSnapshot {
            session_id: session_id.clone(),
            phase: BrowserWorkerPhase::Starting,
            activity: None,
            observation: None,
            last_outcome: None,
            backend_denial: None,
            outcome_seq: 0,
        }));
        let thread_snapshot = snapshot.clone();
        let thread_session_id = session_id.clone();
        let join = std::thread::Builder::new()
            .name(format!("rc-browser-{session_id}"))
            .spawn(move || {
                let mut session = match BrowserSession::start(backend, config, start_ms) {
                    Ok(session) => session,
                    Err(error) => {
                        let text = error.to_string();
                        if let Ok(mut slot) = thread_snapshot.lock() {
                            slot.phase = BrowserWorkerPhase::Failed(text.clone());
                        }
                        let _ = event_tx.send(BrowserWorkerEvent::StartFailed {
                            session_id: thread_session_id.clone(),
                            error: text,
                        });
                        return;
                    }
                };
                let mut seq = 0u64;
                publish(
                    &thread_snapshot,
                    &thread_session_id,
                    &session,
                    BrowserWorkerPhase::Running,
                    None,
                    seq,
                );
                while let Ok(command) = command_rx.recv() {
                    match command {
                        BrowserWorkerCommand::Action { action, now_ms } => {
                            let outcome = match session.queue_action(action.clone()) {
                                Ok(()) => session.step(now_ms),
                                Err(error) => StepOutcome::Failed {
                                    action,
                                    error: error.to_string(),
                                },
                            };
                            seq = seq.saturating_add(1);
                            publish(
                                &thread_snapshot,
                                &thread_session_id,
                                &session,
                                BrowserWorkerPhase::Running,
                                Some(outcome.clone()),
                                seq,
                            );
                            let _ = event_tx.send(BrowserWorkerEvent::Outcome {
                                session_id: thread_session_id.clone(),
                                seq,
                                outcome: Box::new(outcome),
                            });
                        }
                        BrowserWorkerCommand::Step { now_ms } => {
                            let outcome = session.step(now_ms);
                            seq = seq.saturating_add(1);
                            publish(
                                &thread_snapshot,
                                &thread_session_id,
                                &session,
                                BrowserWorkerPhase::Running,
                                Some(outcome.clone()),
                                seq,
                            );
                            let _ = event_tx.send(BrowserWorkerEvent::Outcome {
                                session_id: thread_session_id.clone(),
                                seq,
                                outcome: Box::new(outcome),
                            });
                        }
                        BrowserWorkerCommand::Pause => {
                            session.pause();
                            publish(
                                &thread_snapshot,
                                &thread_session_id,
                                &session,
                                BrowserWorkerPhase::Running,
                                None,
                                seq,
                            );
                        }
                        BrowserWorkerCommand::Resume => {
                            session.resume();
                            // Work queued while paused stayed in the session queue; run it now.
                            while session.state() == SessionState::Active
                                && session.activity().queued_actions > 0
                            {
                                let outcome = session.step(crate::agent_browser::now_ms());
                                seq = seq.saturating_add(1);
                                publish(
                                    &thread_snapshot,
                                    &thread_session_id,
                                    &session,
                                    BrowserWorkerPhase::Running,
                                    Some(outcome.clone()),
                                    seq,
                                );
                                let _ = event_tx.send(BrowserWorkerEvent::Outcome {
                                    session_id: thread_session_id.clone(),
                                    seq,
                                    outcome: Box::new(outcome),
                                });
                            }
                            publish(
                                &thread_snapshot,
                                &thread_session_id,
                                &session,
                                BrowserWorkerPhase::Running,
                                None,
                                seq,
                            );
                        }
                        BrowserWorkerCommand::Takeover { now_ms } => {
                            session.owner_takeover(now_ms);
                            publish(
                                &thread_snapshot,
                                &thread_session_id,
                                &session,
                                BrowserWorkerPhase::Running,
                                None,
                                seq,
                            );
                        }
                        BrowserWorkerCommand::Return { now_ms } => {
                            let result = session.owner_return(now_ms);
                            let (ok, revision, error) = match result {
                                Ok(observation) => (true, Some(observation.revision), None),
                                Err(error) => (false, None, Some(error.to_string())),
                            };
                            publish(
                                &thread_snapshot,
                                &thread_session_id,
                                &session,
                                BrowserWorkerPhase::Running,
                                None,
                                seq,
                            );
                            let _ = event_tx.send(BrowserWorkerEvent::OwnerReturned {
                                session_id: thread_session_id.clone(),
                                ok,
                                revision,
                                error,
                            });
                        }
                        BrowserWorkerCommand::ClearDenial => {
                            session.backend().clear_pending_network_denial();
                            publish(
                                &thread_snapshot,
                                &thread_session_id,
                                &session,
                                BrowserWorkerPhase::Running,
                                None,
                                seq,
                            );
                        }
                        BrowserWorkerCommand::Refresh { now_ms } => {
                            session.refresh_clock(now_ms);
                            publish(
                                &thread_snapshot,
                                &thread_session_id,
                                &session,
                                BrowserWorkerPhase::Running,
                                None,
                                seq,
                            );
                        }
                        BrowserWorkerCommand::CaptureVisual {
                            caps,
                            mode,
                            consideration,
                            patch_px,
                        } => {
                            seq = seq.saturating_add(1);
                            match session.capture_observation(mode, caps, &consideration, patch_px)
                            {
                                Ok((visual, chosen, image_tokens)) => {
                                    publish(
                                        &thread_snapshot,
                                        &thread_session_id,
                                        &session,
                                        BrowserWorkerPhase::Running,
                                        None,
                                        seq,
                                    );
                                    let _ = event_tx.send(BrowserWorkerEvent::Visual {
                                        session_id: thread_session_id.clone(),
                                        seq,
                                        visual: Box::new(visual),
                                        mode: chosen,
                                        image_tokens,
                                    });
                                }
                                Err(error) => {
                                    publish(
                                        &thread_snapshot,
                                        &thread_session_id,
                                        &session,
                                        BrowserWorkerPhase::Running,
                                        None,
                                        seq,
                                    );
                                    let _ = event_tx.send(BrowserWorkerEvent::VisualFailed {
                                        session_id: thread_session_id.clone(),
                                        seq,
                                        error: error.to_string(),
                                    });
                                }
                            }
                        }
                        BrowserWorkerCommand::Stop => {
                            session.stop();
                            publish(
                                &thread_snapshot,
                                &thread_session_id,
                                &session,
                                BrowserWorkerPhase::Stopped,
                                None,
                                seq,
                            );
                            let _ = event_tx.send(BrowserWorkerEvent::Stopped {
                                session_id: thread_session_id.clone(),
                            });
                            break;
                        }
                    }
                }
            })
            .ok();
        Self {
            session_id,
            commands: command_tx,
            snapshot,
            events: event_rx,
            join,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn snapshot(&self) -> BrowserWorkerSnapshot {
        self.snapshot
            .lock()
            .map(|slot| slot.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    pub fn is_busy(&self) -> bool {
        self.snapshot().phase.is_busy()
    }

    pub fn try_events(&self) -> Vec<BrowserWorkerEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            events.push(event);
        }
        events
    }

    pub fn queue_action(&self, action: BrowserAction, now_ms: u64) -> Result<(), String> {
        self.commands
            .send(BrowserWorkerCommand::Action { action, now_ms })
            .map_err(|_| "browser.worker.closed".to_string())
    }

    pub fn step(&self, now_ms: u64) -> Result<(), String> {
        self.commands
            .send(BrowserWorkerCommand::Step { now_ms })
            .map_err(|_| "browser.worker.closed".to_string())
    }

    pub fn pause(&self) -> Result<(), String> {
        self.commands
            .send(BrowserWorkerCommand::Pause)
            .map_err(|_| "browser.worker.closed".to_string())
    }

    pub fn resume(&self) -> Result<(), String> {
        self.commands
            .send(BrowserWorkerCommand::Resume)
            .map_err(|_| "browser.worker.closed".to_string())
    }

    pub fn takeover(&self, now_ms: u64) -> Result<(), String> {
        self.commands
            .send(BrowserWorkerCommand::Takeover { now_ms })
            .map_err(|_| "browser.worker.closed".to_string())
    }

    pub fn return_to_agent(&self, now_ms: u64) -> Result<(), String> {
        self.commands
            .send(BrowserWorkerCommand::Return { now_ms })
            .map_err(|_| "browser.worker.closed".to_string())
    }

    pub fn clear_denial(&self) -> Result<(), String> {
        self.commands
            .send(BrowserWorkerCommand::ClearDenial)
            .map_err(|_| "browser.worker.closed".to_string())
    }

    pub fn refresh_clock(&self, now_ms: u64) -> Result<(), String> {
        self.commands
            .send(BrowserWorkerCommand::Refresh { now_ms })
            .map_err(|_| "browser.worker.closed".to_string())
    }

    pub fn capture_visual(
        &self,
        caps: ModelObservationCaps,
        mode: ObservationMode,
        consideration: ObservationConsideration,
        patch_px: u32,
    ) -> Result<(), String> {
        self.commands
            .send(BrowserWorkerCommand::CaptureVisual {
                caps,
                mode,
                consideration,
                patch_px,
            })
            .map_err(|_| "browser.worker.closed".to_string())
    }

    pub fn stop(&self) -> Result<(), String> {
        self.commands
            .send(BrowserWorkerCommand::Stop)
            .map_err(|_| "browser.worker.closed".to_string())
    }
}

fn publish(
    shared: &Arc<Mutex<BrowserWorkerSnapshot>>,
    session_id: &str,
    session: &BrowserSession<BrowserBackendKind>,
    phase: BrowserWorkerPhase,
    last_outcome: Option<StepOutcome>,
    outcome_seq: u64,
) {
    let next = BrowserWorkerSnapshot {
        session_id: session_id.to_string(),
        phase,
        activity: Some(session.activity()),
        observation: Some(session.observation().clone()),
        last_outcome,
        backend_denial: session.backend().last_network_denial(),
        outcome_seq,
    };
    if let Ok(mut slot) = shared.lock() {
        // Preserve the last outcome when a control command (pause, takeover, refresh) republishes
        // the snapshot without a new browser outcome.
        let outcome = if next.last_outcome.is_some() {
            next.last_outcome.clone()
        } else {
            slot.last_outcome.clone()
        };
        let seq = if next.last_outcome.is_some() {
            next.outcome_seq
        } else {
            slot.outcome_seq
        };
        *slot = BrowserWorkerSnapshot {
            outcome_seq: seq,
            last_outcome: outcome,
            ..next
        };
    }
}

impl Drop for BrowserWorker {
    fn drop(&mut self) {
        let _ = self.commands.send(BrowserWorkerCommand::Stop);
        // Never block a frame or model drop on a slow Chrome page load: the worker thread closes
        // the process and removes its profile as soon as its current step returns.
        if let Some(join) = self.join.take()
            && join.is_finished()
        {
            let _ = join.join();
        }
    }
}

/// Helper the UI/scheduler can call repeatedly while a worker is starting or stepping, so the
/// current thread yields briefly without busy-spinning in production code.
pub fn wait_briefly() {
    std::thread::sleep(std::time::Duration::from_millis(5));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_browser::OfflineFixtureBackend;

    fn identity(id: &str, agent: &str) -> BrowserSessionIdentity {
        BrowserSessionIdentity::new(id, "w", "t", "p", agent, "grant")
    }

    #[test]
    fn the_registry_fences_leases_across_restart_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("browser_sessions.json");
        let mut registry = BrowserSessionRegistry::open(&path).unwrap();
        let config = BrowserSessionConfig::fixture("owner", "p", "t", "agent-a");
        let created = registry
            .create(
                identity("s1", "agent-a"),
                config.clone(),
                100,
                "worker-a",
                1_000,
            )
            .unwrap();
        assert_eq!(created.lease.epoch, 1);
        // Duplicate identity is refused rather than replaced.
        assert!(matches!(
            registry.create(
                identity("s1", "agent-a"),
                config.clone(),
                100,
                "worker-b",
                1_000
            ),
            Err(RegistryError::DuplicateSession(_))
        ));
        // The exact live holder may update; another holder is fenced out.
        assert!(
            registry
                .update_progress(
                    "s1",
                    "worker-a",
                    1,
                    110,
                    BrowserSessionPhase::Active,
                    2,
                    2,
                    "https://docs.fixture.test/a",
                    Some("navigate")
                )
                .is_ok()
        );
        assert!(matches!(
            registry.update_progress(
                "s1",
                "worker-b",
                1,
                110,
                BrowserSessionPhase::Active,
                3,
                3,
                "https://docs.fixture.test/b",
                None
            ),
            Err(RegistryError::LeaseFenced(_))
        ));
        // A live lease cannot be stolen; after expiry a takeover bumps the epoch and fences the
        // old holder.
        assert!(matches!(
            registry.take_over_lease("s1", "worker-b", 500, 1_000),
            Err(RegistryError::LeaseBusy(_))
        ));
        let epoch = registry
            .take_over_lease("s1", "worker-b", 2_000, 1_000)
            .unwrap();
        assert_eq!(epoch, 2);
        assert!(matches!(
            registry.renew_lease("s1", "worker-a", 1, 2_100, 1_000),
            Err(RegistryError::LeaseFenced(_))
        ));
        assert!(
            registry
                .renew_lease("s1", "worker-b", 2, 2_100, 1_000)
                .is_ok()
        );

        // Restart: a live session is marked Interrupted, its lease is cleared, and the old
        // worker token cannot act on it; stopped records wait for cleanup acknowledgement.
        let mut restarted = BrowserSessionRegistry::open(&path).unwrap();
        let recovered = restarted.recover_after_restart(5_000);
        assert_eq!(recovered.len(), 1);
        let record = restarted.get("s1").unwrap();
        assert_eq!(record.phase, BrowserSessionPhase::Interrupted);
        assert!(record.cleanup_pending);
        assert!(record.lease.holder.is_empty());
        assert!(matches!(
            restarted.renew_lease("s1", "worker-b", 2, 5_100, 1_000),
            Err(RegistryError::LeaseFenced(_))
        ));
        // An interrupted record can be purged without touching another session.
        restarted
            .create(identity("s2", "agent-b"), config, 5_000, "worker-c", 1_000)
            .unwrap();
        assert_eq!(restarted.purge_interrupted(), 1);
        assert!(restarted.get("s1").is_none());
        assert!(restarted.get("s2").is_some());
        // Stopping leaves a cleanup marker; the record goes only after cleanup is acknowledged.
        restarted.mark_stopped("s2", 5_100).unwrap();
        assert_eq!(restarted.cleanup_pending().len(), 1);
        assert!(restarted.acknowledge_cleanup("s2").unwrap());
        assert!(restarted.get("s2").is_none());
    }

    #[test]
    fn independent_sessions_do_not_share_identity_or_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut registry = BrowserSessionRegistry::open(dir.path().join("sessions.json")).unwrap();
        let config_a = BrowserSessionConfig::fixture("owner", "p", "t-a", "agent-a");
        let config_b = BrowserSessionConfig::fixture("owner", "p", "t-b", "agent-b");
        registry
            .create(identity("s-a", "agent-a"), config_a, 10, "worker-a", 500)
            .unwrap();
        registry
            .create(identity("s-b", "agent-b"), config_b, 10, "worker-b", 500)
            .unwrap();
        assert_eq!(registry.sessions().len(), 2);
        assert!(
            registry
                .take_over_lease("s-a", "worker-x", 1_000, 500)
                .is_ok()
        );
        assert_eq!(registry.get("s-a").unwrap().lease.epoch, 2);
        // Session B's lease is untouched by a takeover of session A.
        assert_eq!(registry.get("s-b").unwrap().lease.epoch, 1);
        assert!(registry.verify_lease("s-b", "worker-b", 1, 400).is_ok());
    }

    #[test]
    fn the_worker_runs_fixture_actions_off_the_calling_thread() {
        let mut config = BrowserSessionConfig::fixture("owner", "p", "t", "agent");
        config.allowed_origins = vec!["https://docs.fixture.test".into()];
        let worker = BrowserWorker::spawn(
            "s-worker",
            BrowserBackendKind::Fixture(OfflineFixtureBackend::new()),
            config,
            1_000,
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while worker.snapshot().phase != BrowserWorkerPhase::Running {
            assert!(std::time::Instant::now() < deadline, "worker did not start");
            wait_briefly();
        }
        assert_eq!(worker.snapshot().activity.unwrap().task, "t");
        worker
            .queue_action(
                BrowserAction::Click {
                    target: "tab:streaming".into(),
                },
                1_100,
            )
            .unwrap();
        let mut outcomes = 0usize;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while outcomes < 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "worker produced no outcome"
            );
            for event in worker.try_events() {
                if matches!(event, BrowserWorkerEvent::Outcome { .. }) {
                    outcomes += 1;
                }
            }
            wait_briefly();
        }
        let snapshot = worker.snapshot();
        assert!(snapshot.observation.unwrap().text.contains("version 4.2.0"));
        worker.stop().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !worker.snapshot().is_stopped() {
            assert!(std::time::Instant::now() < deadline, "worker did not stop");
            wait_briefly();
        }
    }
}
