//! CORE.UX.2 — durable, resumable multi-file copy and move queue.
//!
//! One shared planning and execution path serves foreground, background and API callers. A job
//! and every item are persisted in the profile's existing session database (schema v20) with
//! sealed JSON records. Workers run off the UI thread, continue healthy siblings after
//! recoverable per-item failures, queue bounded retries with backoff, pause safely on
//! destination loss / full media / suspected media failure, and keep independent jobs running.
//! Moves publish and verify before removing a source; a crash after publication is recovered
//! without a second copy or blind deletion.

use crate::capability_routing::RoutingAuthorization;
use crate::durable_tasks::SqliteTaskStore;
use crate::orders::{OrderActor, OrderService};
use crate::session_store::{DbOperationMetrics, StorageError, map_sql_error};
use rc_core::error::{CoreError, CoreResult};
use rc_core::ops::{
    self, CancelToken, OverwriteMode, Progress, SameVolumeMove, TransferFault, TransferOptions,
};
use rc_core::transaction::hash_bytes;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;

pub const FILE_TRANSFER_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_MAX_ATTEMPTS: u32 = 3;
pub const DEFAULT_RETRY_BACKOFF_MS: u64 = 200;
pub const MAX_PRIORITY: u8 = 9;
/// Bounded dispatcher defaults: at most two active worker threads per service instance and one
/// active job per known filesystem-volume bottleneck. Unknown topology shares one conservative
/// bottleneck key so two unrelated jobs cannot both assume an unproven independent device.
pub const DEFAULT_MAX_ACTIVE_WORKERS: usize = 2;
pub const DEFAULT_MAX_PER_RESOURCE: usize = 1;
/// Fairness rule: each genuinely qualifying skip raises a waiting job's effective priority by one
/// level after two skips (capped at 9). A skip qualifies only when the waiting job was itself
/// eligible to run (submitted, retry-due, and its volume/global capacity was available) while a
/// strictly higher requested-priority job was dispatched ahead of it; jobs blocked by another
/// bottleneck or in retry backoff are not aged by unrelated activity. A priority-0 job reaches
/// effective 9 after 18 qualifying skips, but this is NOT an unconditional 18-dispatch deadline:
/// an older priority-9 backlog still wins the created_at tie, while newer arrivals created after
/// the low job lose that tie. Equal effective priority falls back to oldest created_at then
/// lowest job id.
pub const FAIRNESS_SKIPS_PER_LEVEL: u32 = 2;
pub const UNKNOWN_TOPOLOGY_RESOURCE: &str = "topology:unknown";
/// A running file at or above this size is reported in the UI as a possible delay before a
/// priority change or queued job can take the next file boundary.
pub const LARGE_FILE_BOUNDARY_NOTICE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferKind {
    Copy,
    Move,
}

impl TransferKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Move => "move",
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Copy => "status.copying",
            Self::Move => "cmd.move",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferJobState {
    Queued,
    Running,
    Paused,
    Stopping,
    Stopped,
    Partial,
    Completed,
    Failed,
}

impl TransferJobState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Partial => "partial",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Queued => "transfer.state.queued",
            Self::Running => "transfer.state.running",
            Self::Paused => "transfer.state.paused",
            Self::Stopping => "transfer.state.stopping",
            Self::Stopped => "transfer.state.stopped",
            Self::Partial => "transfer.state.partial",
            Self::Completed => "transfer.state.completed",
            Self::Failed => "transfer.state.failed",
        }
    }
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Stopped | Self::Partial | Self::Completed | Self::Failed
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferItemState {
    Queued,
    Running,
    Succeeded,
    Skipped,
    Failed,
    /// Move item whose destination was published and verified; source cleanup is pending.
    Published,
    /// Stop-on-error left this item unprocessed.
    NotRun,
}

impl TransferItemState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
            Self::Published => "published",
            Self::NotRun => "not_run",
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Queued => "transfer.item.queued",
            Self::Running => "transfer.item.running",
            Self::Succeeded => "transfer.item.succeeded",
            Self::Skipped => "transfer.item.skipped",
            Self::Failed => "transfer.item.failed",
            Self::Published => "transfer.item.published",
            Self::NotRun => "transfer.item.not_run",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferJobOptions {
    pub overwrite: OverwriteMode,
    pub preserve_times: bool,
    pub preserve_permissions: bool,
    pub keep_symlinks: bool,
    pub verify: bool,
    pub stop_on_error: bool,
    pub priority: u8,
    pub max_attempts: u32,
    pub retry_backoff_ms: u64,
    pub rate_limit_bytes_per_sec: Option<u64>,
    pub buffer_size: usize,
    #[serde(default)]
    pub order_id: Option<String>,
    #[serde(default)]
    pub assignment_revision: Option<u32>,
    #[serde(default)]
    pub fault: Option<TransferFault>,
    #[serde(default)]
    pub force_cross_device: bool,
}

impl Default for TransferJobOptions {
    fn default() -> Self {
        Self {
            overwrite: OverwriteMode::Fail,
            preserve_times: true,
            preserve_permissions: true,
            keep_symlinks: true,
            verify: false,
            stop_on_error: false,
            priority: 0,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            retry_backoff_ms: DEFAULT_RETRY_BACKOFF_MS,
            rate_limit_bytes_per_sec: None,
            buffer_size: 256 * 1024,
            order_id: None,
            assignment_revision: None,
            fault: None,
            force_cross_device: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferRequest {
    pub kind: Option<TransferKind>,
    pub sources: Vec<PathBuf>,
    pub destination: PathBuf,
    pub options: TransferJobOptions,
}

impl TransferRequest {
    pub fn new(kind: TransferKind, sources: Vec<PathBuf>, destination: PathBuf) -> Self {
        Self {
            kind: Some(kind),
            sources,
            destination,
            options: TransferJobOptions::default(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathSnapshot {
    pub exists: bool,
    pub kind: String,
    pub identity: Option<String>,
    pub len: u64,
    pub modified_nanos: Option<u64>,
}

fn next_instance_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
    format!("{}-{serial}", std::process::id())
}

fn destination_identity(path: &Path) -> String {
    format!(
        "{}|{}",
        ops::volume_identity(path).unwrap_or_default(),
        ops::path_identity(path).unwrap_or_default()
    )
}

fn compute_bottleneck_keys(destination: &Path, sources: &[PathBuf]) -> Vec<String> {
    let mut keys = Vec::new();
    let mut push = |key: String| {
        if !keys.contains(&key) {
            keys.push(key);
        }
    };
    match ops::volume_identity(destination) {
        Some(volume) if !volume.is_empty() => push(format!("vol:{volume}")),
        _ => push(UNKNOWN_TOPOLOGY_RESOURCE.to_string()),
    }
    for source in sources {
        match ops::volume_identity(source) {
            Some(volume) if !volume.is_empty() => push(format!("vol:{volume}")),
            _ => push(UNKNOWN_TOPOLOGY_RESOURCE.to_string()),
        }
    }
    keys
}

fn effective_bottleneck_keys(record: &FileTransferJobRecord) -> Vec<String> {
    if !record.bottleneck_keys.is_empty() {
        return record.bottleneck_keys.clone();
    }
    match ops::volume_identity(&record.destination) {
        Some(volume) if !volume.is_empty() => vec![format!("vol:{volume}")],
        _ => vec![UNKNOWN_TOPOLOGY_RESOURCE.to_string()],
    }
}

fn snapshot_path(path: &Path) -> PathSnapshot {
    match std::fs::symlink_metadata(path) {
        Ok(md) => {
            let kind = if md.file_type().is_symlink() {
                "symlink"
            } else if md.is_dir() {
                "dir"
            } else if md.is_file() {
                "file"
            } else {
                "special"
            };
            PathSnapshot {
                exists: true,
                kind: kind.into(),
                identity: ops::path_identity(path),
                len: md.len(),
                modified_nanos: md
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64),
            }
        }
        Err(_) => PathSnapshot {
            exists: false,
            kind: "missing".into(),
            identity: None,
            len: 0,
            modified_nanos: None,
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileTransferItem {
    pub job_id: u64,
    pub item_id: u64,
    pub seq: u32,
    pub source_path: PathBuf,
    pub target_path: PathBuf,
    pub source_root: PathBuf,
    pub kind: String,
    pub size_bytes: u64,
    pub state: TransferItemState,
    pub attempts: u32,
    pub max_attempts: u32,
    pub next_attempt_at: i64,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub stage_path: Option<PathBuf>,
    pub backup_path: Option<PathBuf>,
    pub published: bool,
    pub source_removed: bool,
    pub collision_decision: Option<String>,
    pub source_snapshot: Option<String>,
    pub target_snapshot: Option<String>,
    pub warnings: Vec<String>,
    /// Publication/recovery journal: "none", "staging", "publishing" or "published".
    pub recovery_phase: String,
    /// Identity of the stage file this job exclusively created; ownership proof for cleanup.
    pub stage_identity: Option<String>,
    /// Snapshot of the confirmed published destination used to reconcile after a crash.
    pub published_snapshot: Option<String>,
    /// Persisted private same-directory path used to claim a verified source object immediately
    /// before removal; recovery inspects it before deleting anything.
    pub cleanup_claim_path: Option<PathBuf>,
    pub updated_at: i64,
}

impl FileTransferItem {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.state,
            TransferItemState::Succeeded | TransferItemState::Skipped | TransferItemState::NotRun
        )
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Effective settings last applied to a worker slice. The persisted `options.priority` and
/// `options.rate_limit_bytes_per_sec` are the user's requested settings; this records what the
/// scheduler or live pacing control has actually applied so the UI can distinguish pending edits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveJobSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub rate_limit_set: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_bytes_per_sec: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub rate_limit_unlimited: bool,
}

impl EffectiveJobSettings {
    pub fn is_unset(&self) -> bool {
        self.priority.is_none() && !self.rate_limit_set
    }

    pub fn rate_limit(&self) -> Option<Option<u64>> {
        if !self.rate_limit_set {
            None
        } else if self.rate_limit_unlimited {
            Some(None)
        } else {
            Some(self.rate_limit_bytes_per_sec)
        }
    }

    pub fn apply_rate(&mut self, requested: Option<u64>) {
        self.rate_limit_set = true;
        match requested {
            Some(value) => {
                self.rate_limit_unlimited = false;
                self.rate_limit_bytes_per_sec = Some(value);
            }
            None => {
                self.rate_limit_unlimited = true;
                self.rate_limit_bytes_per_sec = None;
            }
        }
    }
}

/// Durable ownership record for the process currently executing or dispatching a submitted job.
/// Startup reconciliation consults it so a live worker in another service instance is not
/// mistaken for a crashed one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutorLease {
    pub instance_id: String,
    pub pid: u32,
    pub host: String,
    pub boot_tag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<String>,
}

impl ExecutorLease {
    fn current(instance_id: &str) -> Self {
        let pid = std::process::id();
        let identity = rc_core::process_identity::ProcessIdentity::capture(pid);
        Self {
            instance_id: instance_id.to_string(),
            pid,
            host: rc_core::file_lock::host_label(),
            boot_tag: rc_core::file_lock::boot_tag(),
            started: identity.started,
        }
    }

    fn is_live(&self) -> bool {
        if self.host != rc_core::file_lock::host_label() {
            return false;
        }
        if self.boot_tag != rc_core::file_lock::boot_tag() {
            let parse = |value: &str| {
                value
                    .strip_prefix("windows-boot:")
                    .and_then(|seconds| seconds.parse::<i64>().ok())
            };
            match (
                parse(&self.boot_tag),
                parse(&rc_core::file_lock::boot_tag()),
            ) {
                (Some(left), Some(right)) if (left - right).abs() <= 5 => {}
                _ => return false,
            }
        }
        if self.pid == std::process::id() {
            // Same process (another service instance or a test): conservative ownership keeps
            // reconciliation from touching a live in-process worker.
            return true;
        }
        if !rc_core::file_lock::process_is_alive(self.pid) {
            return false;
        }
        if let Some(stored) = self.started.as_deref()
            && let Some(current) =
                rc_core::process_identity::ProcessIdentity::capture(self.pid).started
            && stored != current
        {
            return false;
        }
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileTransferJobRecord {
    pub schema_version: u32,
    pub id: u64,
    pub profile_id: String,
    pub owner_principal: String,
    pub kind: TransferKind,
    pub destination: PathBuf,
    pub destination_identity: String,
    pub options: TransferJobOptions,
    pub state: TransferJobState,
    pub reason: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub total_items: u64,
    pub total_bytes: u64,
    pub revision: u64,
    pub record_digest: String,
    /// True once a caller explicitly submitted the job (started or resumed). A merely planned
    /// job stays false and is never started by the capacity dispatcher.
    #[serde(default, skip_serializing_if = "is_false")]
    pub submitted: bool,
    /// Earliest time a submitted job waiting on per-item retry backoff may be dispatched again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_ready_at: Option<i64>,
    /// Requested-vs-effective settings (additive; absent in legacy sealed rows).
    #[serde(default, skip_serializing_if = "EffectiveJobSettings::is_unset")]
    pub effective: EffectiveJobSettings,
    /// Filesystem bottleneck keys computed at planning time (destination/source volume identities
    /// or the shared conservative unknown-topology key).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bottleneck_keys: Vec<String>,
    /// Durable executor ownership; cleared on clean worker exit/yield completion and consulted
    /// conservatively by startup reconciliation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<ExecutorLease>,
}

impl FileTransferJobRecord {
    fn seal(&mut self) {
        self.record_digest.clear();
        let material = serde_json::to_string(self).unwrap_or_default();
        self.record_digest = hash_bytes(material.as_bytes());
    }
    pub fn verify_digest(&self) -> bool {
        let mut clone = self.clone();
        let expected = clone.record_digest.clone();
        clone.seal();
        clone.record_digest == expected
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileTransferJob {
    pub record: FileTransferJobRecord,
    pub items: Vec<FileTransferItem>,
    pub bytes_done: u64,
    pub succeeded_items: u64,
    pub skipped_items: u64,
    pub failed_items: u64,
    pub not_run_items: u64,
    /// Localized UI reason code/constraint for a queued or waiting job (for example
    /// `waiting_bottleneck:<key>`, `waiting_large_file:<bytes>`, `waiting_retry`, `planned`).
    pub queue_reason: Option<String>,
}

/// Lightweight job summary used by list/detail-on-demand UI refresh without decoding every item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileTransferJobSummary {
    pub record: FileTransferJobRecord,
    pub bytes_done: u64,
    pub succeeded_items: u64,
    pub skipped_items: u64,
    pub failed_items: u64,
    pub not_run_items: u64,
    pub queue_reason: Option<String>,
    /// Size of the currently running file when it is at/above the large-file notice threshold
    /// candidate (raw running file size; the UI compares with LARGE_FILE_BOUNDARY_NOTICE_BYTES).
    pub running_file_bytes: u64,
}

impl FileTransferJobSummary {
    pub fn id(&self) -> u64 {
        self.record.id
    }
    pub fn state(&self) -> TransferJobState {
        self.record.state
    }
    pub fn fraction(&self) -> f32 {
        if self.record.total_bytes > 0 {
            (self.bytes_done as f32 / self.record.total_bytes as f32).clamp(0.0, 1.0)
        } else {
            let done = self.succeeded_items + self.skipped_items + self.failed_items;
            if self.record.total_items > 0 {
                (done as f32 / self.record.total_items as f32).clamp(0.0, 1.0)
            } else {
                0.0
            }
        }
    }
    pub fn needs_detail(&self) -> bool {
        self.failed_items > 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileTransferJobSummaryIndexEntry {
    pub id: u64,
    pub revision: u64,
    pub state: TransferJobState,
}

/// Build a summary from an already-loaded full job (planning/activation/reporting paths).
pub fn summary_from_job(job: &FileTransferJob) -> FileTransferJobSummary {
    let running_file_bytes = job
        .items
        .iter()
        .filter(|item| item.state == TransferItemState::Running && item.kind == "file")
        .map(|item| item.size_bytes)
        .max()
        .unwrap_or(0);
    FileTransferJobSummary {
        record: job.record.clone(),
        bytes_done: job.bytes_done,
        succeeded_items: job.succeeded_items,
        skipped_items: job.skipped_items,
        failed_items: job.failed_items,
        not_run_items: job.not_run_items,
        queue_reason: job.queue_reason.clone(),
        running_file_bytes,
    }
}

impl FileTransferJob {
    pub fn id(&self) -> u64 {
        self.record.id
    }
    pub fn state(&self) -> TransferJobState {
        self.record.state
    }
    pub fn destination(&self) -> &Path {
        &self.record.destination
    }
    pub fn kind(&self) -> TransferKind {
        self.record.kind
    }
    pub fn options(&self) -> &TransferJobOptions {
        &self.record.options
    }
    pub fn fraction(&self) -> f32 {
        if self.record.total_bytes > 0 {
            (self.bytes_done as f32 / self.record.total_bytes as f32).clamp(0.0, 1.0)
        } else if self.record.total_items > 0 {
            ((self.succeeded_items + self.skipped_items + self.failed_items) as f32
                / self.record.total_items as f32)
                .clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
    pub fn current_file(&self) -> String {
        self.items
            .iter()
            .find(|item| item.state == TransferItemState::Running)
            .or_else(|| {
                self.items
                    .iter()
                    .find(|item| item.state == TransferItemState::Failed)
            })
            .map(|item| {
                if item.state == TransferItemState::Running {
                    item.source_path.to_string_lossy().to_string()
                } else {
                    item.error_message.clone().unwrap_or_default()
                }
            })
            .unwrap_or_default()
    }
    pub fn grouped_exceptions(&self) -> Vec<TransferExceptionGroup> {
        let mut groups: BTreeMap<(String, Option<String>), TransferExceptionGroup> =
            BTreeMap::new();
        for item in &self.items {
            if item.state != TransferItemState::Failed {
                continue;
            }
            let code = item
                .error_code
                .clone()
                .unwrap_or_else(|| "failed".to_string());
            let key = (code.clone(), item.error_message.clone());
            let entry = groups.entry(key).or_insert_with(|| TransferExceptionGroup {
                error_code: code.clone(),
                message: item.error_message.clone().unwrap_or_default(),
                items: Vec::new(),
            });
            entry.items.push(item.clone());
        }
        groups.into_values().collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferWaitOutcome {
    /// The worker reached an observed terminal, paused or planned-unsubmitted boundary.
    Finished(FileTransferJob),
    /// The deadline expired while the job was still active or waiting. The job remains
    /// discoverable and controllable by its id; the caller must not treat this as failure.
    TimedOut {
        job: FileTransferJob,
        still_active: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferExceptionGroup {
    pub error_code: String,
    pub message: String,
    pub items: Vec<FileTransferItem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferBulkAction {
    RetryFailed,
    SkipFailed,
    RenameFailed,
    ApproveReplacements,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferError {
    code: String,
    message: String,
}

impl TransferError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
    pub fn code(&self) -> &str {
        &self.code
    }
    pub fn message(&self) -> &str {
        &self.message
    }
}
impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for TransferError {}
impl From<StorageError> for TransferError {
    fn from(error: StorageError) -> Self {
        Self::new(error.code(), error.detail())
    }
}

#[derive(Clone, Debug, Default)]
struct LiveProgress {
    bytes_done: u64,
    files_done: u64,
    current_file: String,
    current_file_size: u64,
}

struct LiveJob {
    cancel: CancelToken,
    stop_requested: Arc<AtomicBool>,
    rate_control: Arc<rc_core::ops::RateLimitControl>,
    join: Mutex<Option<JoinHandle<()>>>,
}

struct DispatchRunning {
    resources: Vec<String>,
    /// Fairness skips this job had accumulated when it was dispatched; kept for the duration of
    /// its run so aging that earned it a turn is not immediately cancelled at the first boundary.
    skips: u32,
}

struct DispatchReady {
    skips: u32,
}

struct DispatchState {
    global_limit: usize,
    resource_limit: usize,
    running: BTreeMap<u64, DispatchRunning>,
    /// Slots reserved for candidates whose durable claim is in flight. Reservations count
    /// against global/resource capacity so a concurrent submit cannot start a second worker
    /// while the first claim is between selection and registration.
    reserved: BTreeMap<u64, DispatchRunning>,
    ready: BTreeMap<u64, DispatchReady>,
    carry_skips: BTreeMap<u64, u32>,
}

impl DispatchState {
    fn new() -> Self {
        Self {
            global_limit: DEFAULT_MAX_ACTIVE_WORKERS,
            resource_limit: DEFAULT_MAX_PER_RESOURCE,
            running: BTreeMap::new(),
            reserved: BTreeMap::new(),
            ready: BTreeMap::new(),
            carry_skips: BTreeMap::new(),
        }
    }

    fn active_count(&self) -> usize {
        self.running.len() + self.reserved.len()
    }

    fn resource_usage(&self, resource: &str) -> usize {
        self.running
            .values()
            .chain(self.reserved.values())
            .filter(|slot| slot.resources.iter().any(|key| key == resource))
            .count()
    }
}

struct DispatchCandidate {
    id: u64,
    record: FileTransferJobRecord,
    skips: u32,
    resources: Vec<String>,
    base_priority: u8,
}

/// Doc-hidden operational counters for transfer benchmarks and focused regression tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransferOperationMetrics {
    pub db: DbOperationMetrics,
    pub job_records_decoded: u64,
    pub item_rows_decoded: u64,
    pub item_loads: u64,
    pub full_job_loads: u64,
    pub worker_starts: u64,
    pub yields: u64,
    pub boundary_checks: u64,
    pub job_list_calls: u64,
    pub job_summary_loads: u64,
    pub wait_poll_reads: u64,
}

#[derive(Default)]
struct TransferMetricCounters {
    job_records_decoded: AtomicU64,
    item_rows_decoded: AtomicU64,
    item_loads: AtomicU64,
    full_job_loads: AtomicU64,
    worker_starts: AtomicU64,
    yields: AtomicU64,
    boundary_checks: AtomicU64,
    job_list_calls: AtomicU64,
    job_summary_loads: AtomicU64,
    wait_poll_reads: AtomicU64,
}

struct Inner {
    store: SqliteTaskStore,
    profile_id: String,
    orders_root: Option<PathBuf>,
    instance_id: String,
    live: Mutex<BTreeMap<u64, Arc<LiveJob>>>,
    progress: Mutex<BTreeMap<u64, LiveProgress>>,
    dispatch: Mutex<DispatchState>,
    dispatch_cv: Condvar,
    completion_epoch: Mutex<u64>,
    completion_cv: Condvar,
    timer_started: AtomicBool,
    shutdown: AtomicBool,
    crashed: AtomicBool,
    metrics: TransferMetricCounters,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _guard = self.dispatch.lock().unwrap_or_else(|p| p.into_inner());
        self.dispatch_cv.notify_all();
    }
}

#[derive(Clone)]
pub struct FileTransferService {
    inner: Arc<Inner>,
}

fn reset_item_for_retry(item: &mut FileTransferItem, now: i64) {
    item.state = TransferItemState::Queued;
    item.published = false;
    item.source_removed = false;
    item.recovery_phase = "none".into();
    item.published_snapshot = None;
    item.cleanup_claim_path = None;
    item.stage_path = None;
    item.stage_identity = None;
    item.backup_path = None;
    item.error_code = None;
    item.error_message = None;
    item.updated_at = now;
}

fn mark_recovery_failure(item: &mut FileTransferItem, code: &str, message: String, now: i64) {
    item.state = TransferItemState::Failed;
    item.error_code = Some(code.to_string());
    item.error_message = Some(message);
    item.updated_at = now;
}

fn item_source_snapshot_unchanged(item: &FileTransferItem) -> bool {
    let Some(stored) = &item.source_snapshot else {
        return false;
    };
    let Ok(expected) = serde_json::from_str::<PathSnapshot>(stored) else {
        return false;
    };
    snapshot_path(&item.source_path) == expected
}

fn copy_publication_verifies(item: &FileTransferItem) -> bool {
    item_source_snapshot_unchanged(item)
        && ops::verify_tree_equal(&item.source_path, &item.target_path).is_ok()
}

fn append_publication_verifies(item: &FileTransferItem, original_backup: &Path) -> bool {
    if !item_source_snapshot_unchanged(item) {
        return false;
    }
    let (Ok(original), Ok(source), Ok(dest)) = (
        std::fs::metadata(original_backup),
        std::fs::metadata(&item.source_path),
        std::fs::metadata(&item.target_path),
    ) else {
        return false;
    };
    if dest.len() != original.len().saturating_add(source.len()) {
        return false;
    }
    let (Ok(mut original_file), Ok(mut source_file), Ok(mut dest_file)) = (
        std::fs::File::open(original_backup),
        std::fs::File::open(&item.source_path),
        std::fs::File::open(&item.target_path),
    ) else {
        return false;
    };
    use std::io::Read;
    let mut buf_dest = vec![0u8; 256 * 1024];
    let mut buf_orig = vec![0u8; 256 * 1024];
    // Compare destination against original bytes followed by source bytes.
    let mut original_remaining = original.len();
    loop {
        let want = buf_dest.len().min(original_remaining as usize);
        if want == 0 {
            break;
        }
        let mut chunk = vec![0u8; want];
        if original_file.read_exact(&mut chunk).is_err()
            || dest_file.read_exact(&mut chunk).is_err()
        {
            return false;
        }
        original_remaining -= want as u64;
    }
    let _ = &mut buf_dest;
    let _ = &mut buf_orig;
    loop {
        let n = match source_file.read(&mut buf_dest) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return false,
        };
        let mut chunk = vec![0u8; n];
        if dest_file.read_exact(&mut chunk).is_err() || chunk.as_slice() != &buf_dest[..n] {
            return false;
        }
    }
    true
}

fn target_matches_published_snapshot(item: &FileTransferItem) -> bool {
    let Some(stored) = &item.published_snapshot else {
        return std::fs::symlink_metadata(&item.target_path).is_ok();
    };
    match serde_json::from_str::<PathSnapshot>(stored) {
        Ok(expected) => snapshot_path(&item.target_path) == expected,
        Err(_) => false,
    }
}

/// Reconcile one interrupted item against actual filesystem state before deleting any temporary
/// path. Proven backups are restored first; uncertain data is preserved and reported.
fn recover_item_state(record: &FileTransferJobRecord, item: &mut FileTransferItem, now: i64) {
    let phase = item.recovery_phase.as_str();
    let source_exists = std::fs::symlink_metadata(&item.source_path).is_ok();
    let target_exists = std::fs::symlink_metadata(&item.target_path).is_ok();
    let backup = item.backup_path.clone();
    let backup_exists = backup
        .as_ref()
        .is_some_and(|path| std::fs::symlink_metadata(path).is_ok());
    let proven_backup = backup
        .as_ref()
        .filter(|path| backup_is_original_target(item, path))
        .cloned();
    let expected_original = expected_target_state(item);
    let original_expected_exists = expected_original
        .as_ref()
        .is_some_and(|expected| expected.exists);
    let is_top_level_move = record.kind == TransferKind::Move
        && item.source_path == item.source_root
        && item.kind != "dir";
    let is_copy_like = record.kind == TransferKind::Copy || !item.source_path.eq(&item.source_root);

    if phase == "published" {
        if !target_exists || !target_matches_published_snapshot(item) {
            mark_recovery_failure(
                item,
                "recovery_uncertain",
                format!(
                    "Confirmed published destination {} is missing or changed; source {} and backup {:?} preserved for review",
                    item.target_path.display(),
                    item.source_path.display(),
                    item.backup_path
                ),
                now,
            );
            return;
        }
        cleanup_owned_stage_item(item);
        if backup_exists {
            if proven_backup.is_some() {
                cleanup_proven_backup(item);
            } else {
                item.warnings.push(format!(
                    "temporary backup {:?} could not be proven as the previous destination; preserved",
                    item.backup_path
                ));
            }
        }
        if record.kind == TransferKind::Move && item.source_path == item.source_root {
            if source_exists {
                item.state = TransferItemState::Published;
                item.published = true;
                item.updated_at = now;
            } else {
                item.source_removed = true;
                item.state = TransferItemState::Succeeded;
                item.error_code = None;
                item.error_message = None;
                item.updated_at = now;
            }
        } else {
            item.published = record.kind == TransferKind::Copy;
            item.source_removed = false;
            item.state = TransferItemState::Succeeded;
            item.error_code = None;
            item.error_message = None;
            item.updated_at = now;
        }
        return;
    }

    // Legacy v20 items have phase "none"; a Published state in v20 was written before a
    // same-volume rename was attempted, so equal destination bytes never prove source removal.
    if phase == "none" && item.state == TransferItemState::Published {
        if item.kind == "dir" && item.source_path == item.source_root {
            if source_exists || target_exists {
                item.updated_at = now;
                // Leave Published for explicit resume, which runs bounded verified cleanup.
            } else {
                mark_recovery_failure(
                    item,
                    "recovery_uncertain",
                    "Neither source tree nor destination tree exists for the published intent."
                        .into(),
                    now,
                );
            }
            return;
        }
        if source_exists {
            mark_recovery_failure(
                item,
                "recovery_uncertain",
                format!(
                    "Legacy publication intent cannot prove that the destination {} came from {}; source and destination were preserved (backup {:?}){}",
                    item.target_path.display(),
                    item.source_path.display(),
                    item.backup_path,
                    legacy_candidate_note(&item.target_path)
                ),
                now,
            );
            return;
        }
        if target_exists {
            let target_len = std::fs::metadata(&item.target_path)
                .map(|m| m.len())
                .unwrap_or(0);
            if item.size_bytes == 0 || target_len == item.size_bytes {
                item.source_removed = true;
                item.state = TransferItemState::Succeeded;
                item.error_code = None;
                item.error_message = None;
                item.updated_at = now;
            } else {
                mark_recovery_failure(
                    item,
                    "recovery_uncertain",
                    format!(
                        "Legacy source is missing but destination {} size does not match recorded evidence; preserved for review",
                        item.target_path.display()
                    ),
                    now,
                );
            }
        } else {
            mark_recovery_failure(
                item,
                "recovery_uncertain",
                format!(
                    "Legacy source and destination are both missing; preserved evidence for review{}",
                    legacy_candidate_note(&item.target_path)
                ),
                now,
            );
        }
        return;
    }

    if phase == "staging" || phase == "publishing" || phase == "none" {
        if backup_exists {
            if let Some(proven) = proven_backup {
                if !target_exists {
                    match ops::restore_backup_no_replace(&proven, &item.target_path) {
                        Ok(()) => {
                            item.warnings.push(format!(
                                "restored previous destination from backup {}",
                                proven.display()
                            ));
                            item.backup_path = None;
                            cleanup_owned_stage_item(item);
                            reset_item_for_retry(item, now);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                            item.recovery_phase = "publishing".into();
                            item.backup_path = Some(proven.clone());
                            mark_recovery_failure(
                                item,
                                "recovery_conflict",
                                format!(
                                    "Original path {} became occupied during recovery; competing data preserved there and previous destination preserved at backup {}",
                                    item.target_path.display(),
                                    proven.display()
                                ),
                                now,
                            );
                        }
                        Err(error) => {
                            item.recovery_phase = "publishing".into();
                            item.backup_path = Some(proven.clone());
                            mark_recovery_failure(
                                item,
                                "publication_rollback_failed",
                                format!(
                                    "Could not restore previous destination {} from backup {}: {error}; both preserved",
                                    item.target_path.display(),
                                    proven.display()
                                ),
                                now,
                            );
                        }
                    }
                    return;
                }
                let stage_missing = item
                    .stage_path
                    .as_ref()
                    .is_none_or(|path| std::fs::symlink_metadata(path).is_err());
                if (phase == "publishing" || phase == "none")
                    && is_copy_like
                    && stage_missing
                    && source_exists
                    && item.collision_decision.as_deref() == Some("append")
                    && append_publication_verifies(item, &proven)
                {
                    item.recovery_phase = "published".into();
                    item.published = record.kind == TransferKind::Copy;
                    item.published_snapshot = Some(
                        serde_json::to_string(&snapshot_path(&item.target_path))
                            .unwrap_or_default(),
                    );
                    item.stage_path = None;
                    cleanup_proven_backup(item);
                    item.state = TransferItemState::Succeeded;
                    item.error_code = None;
                    item.error_message = None;
                    item.updated_at = now;
                    return;
                }
                if phase == "publishing"
                    && is_copy_like
                    && stage_missing
                    && source_exists
                    && copy_publication_verifies(item)
                {
                    item.recovery_phase = "published".into();
                    item.published = record.kind == TransferKind::Copy;
                    item.published_snapshot = Some(
                        serde_json::to_string(&snapshot_path(&item.target_path))
                            .unwrap_or_default(),
                    );
                    item.stage_path = None;
                    cleanup_proven_backup(item);
                    item.state = TransferItemState::Succeeded;
                    item.error_code = None;
                    item.error_message = None;
                    item.updated_at = now;
                    return;
                }
                if record.kind == TransferKind::Move
                    && is_top_level_move
                    && !source_exists
                    && let Some(stored) = &item.source_snapshot
                    && let Ok(expected) = serde_json::from_str::<PathSnapshot>(stored)
                {
                    let current = snapshot_path(&item.target_path);
                    if current.exists
                        && current.identity.is_some()
                        && current.identity == expected.identity
                    {
                        item.recovery_phase = "published".into();
                        item.published = true;
                        item.source_removed = true;
                        item.published_snapshot = Some(
                            serde_json::to_string(&snapshot_path(&item.target_path))
                                .unwrap_or_default(),
                        );
                        item.stage_path = None;
                        item.state = TransferItemState::Succeeded;
                        item.error_code = None;
                        item.error_message = None;
                        cleanup_proven_backup(item);
                        item.updated_at = now;
                        return;
                    }
                }
                item.recovery_phase = "publishing".into();
                item.backup_path = Some(proven.clone());
                mark_recovery_failure(
                    item,
                    "recovery_conflict",
                    format!(
                        "New destination {} exists while the previous destination is preserved at backup {}; source {} preserved; both copies require review",
                        item.target_path.display(),
                        proven.display(),
                        item.source_path.display()
                    ),
                    now,
                );
                return;
            }
            mark_recovery_failure(
                item,
                "recovery_conflict",
                format!(
                    "Temporary backup {} exists but does not match the approved original destination; preserved without deleting or restoring",
                    backup
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                ),
                now,
            );
            return;
        }

        if phase == "publishing" && original_expected_exists {
            if target_exists
                && let Some(expected) = &expected_original
                && ops::file_state(&item.target_path) == *expected
            {
                cleanup_owned_stage_item(item);
                reset_item_for_retry(item, now);
                return;
            }
            if item.collision_decision.as_deref() == Some("append") {
                mark_recovery_failure(
                    item,
                    "recovery_uncertain",
                    format!(
                        "Append publication could not be confirmed and its backup is missing; destination {} and source {} preserved; append was not replayed",
                        item.target_path.display(),
                        item.source_path.display()
                    ),
                    now,
                );
            } else {
                mark_recovery_failure(
                    item,
                    "recovery_uncertain",
                    format!(
                        "Previous destination backup is missing; destination {} and source {} preserved for explicit review",
                        item.target_path.display(),
                        item.source_path.display()
                    ),
                    now,
                );
            }
            return;
        }

        if target_exists {
            let stage_missing = item
                .stage_path
                .as_ref()
                .is_none_or(|path| std::fs::symlink_metadata(path).is_err());
            if record.kind == TransferKind::Move && is_top_level_move && !source_exists {
                if let Some(stored) = &item.source_snapshot
                    && let Ok(expected) = serde_json::from_str::<PathSnapshot>(stored)
                {
                    let current = snapshot_path(&item.target_path);
                    if current.exists
                        && current.identity.is_some()
                        && current.identity == expected.identity
                    {
                        item.recovery_phase = "published".into();
                        item.published = true;
                        item.source_removed = true;
                        item.published_snapshot = Some(
                            serde_json::to_string(&snapshot_path(&item.target_path))
                                .unwrap_or_default(),
                        );
                        item.stage_path = None;
                        item.backup_path = None;
                        item.state = TransferItemState::Succeeded;
                        item.error_code = None;
                        item.error_message = None;
                        item.updated_at = now;
                        return;
                    }
                }
                mark_recovery_failure(
                    item,
                    "recovery_uncertain",
                    format!(
                        "Source is missing and destination {} could not be proven by file identity to be the renamed source; destination preserved for review",
                        item.target_path.display()
                    ),
                    now,
                );
                return;
            }
            if (phase == "publishing" || phase == "none")
                && is_copy_like
                && stage_missing
                && source_exists
                && item.collision_decision.as_deref() != Some("append")
                && copy_publication_verifies(item)
            {
                item.recovery_phase = "published".into();
                item.published = record.kind == TransferKind::Copy;
                item.published_snapshot = Some(
                    serde_json::to_string(&snapshot_path(&item.target_path)).unwrap_or_default(),
                );
                item.stage_path = None;
                item.state = TransferItemState::Succeeded;
                item.error_code = None;
                item.error_message = None;
                item.updated_at = now;
                return;
            }
            if record.kind == TransferKind::Move
                && is_top_level_move
                && phase == "none"
                && source_exists
            {
                mark_recovery_failure(
                    item,
                    "recovery_uncertain",
                    format!(
                        "Legacy interruption left both source {} and destination {} present; neither was deleted and explicit review is required",
                        item.source_path.display(),
                        item.target_path.display()
                    ),
                    now,
                );
                return;
            }
            if phase == "staging" || phase == "none" {
                cleanup_owned_stage_item(item);
                reset_item_for_retry(item, now);
                return;
            }
            mark_recovery_failure(
                item,
                "recovery_conflict",
                format!(
                    "Destination {} exists without confirmed publication evidence; source {} preserved and destination left untouched",
                    item.target_path.display(),
                    item.source_path.display()
                ),
                now,
            );
            return;
        }
        cleanup_owned_stage_item(item);
        if record.kind == TransferKind::Move && is_top_level_move && !source_exists {
            mark_recovery_failure(
                item,
                "recovery_uncertain",
                "Neither source nor destination exists after interruption; explicit review required."
                    .into(),
                now,
            );
            return;
        }
        reset_item_for_retry(item, now);
    }
}

impl FileTransferService {
    pub fn new(
        store: SqliteTaskStore,
        profile_id: impl Into<String>,
        orders_root: Option<PathBuf>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                profile_id: profile_id.into(),
                orders_root,
                instance_id: next_instance_id(),
                live: Mutex::new(BTreeMap::new()),
                progress: Mutex::new(BTreeMap::new()),
                dispatch: Mutex::new(DispatchState::new()),
                dispatch_cv: Condvar::new(),
                completion_epoch: Mutex::new(0),
                completion_cv: Condvar::new(),
                timer_started: AtomicBool::new(false),
                shutdown: AtomicBool::new(false),
                crashed: AtomicBool::new(false),
                metrics: TransferMetricCounters::default(),
            }),
        }
    }

    pub fn store(&self) -> &SqliteTaskStore {
        &self.inner.store
    }

    pub fn profile_id(&self) -> &str {
        &self.inner.profile_id
    }

    fn require_owner(auth: &RoutingAuthorization) -> Result<(), TransferError> {
        if auth.revoked() {
            return Err(TransferError::new(
                "authorization_revoked",
                "Authorization was revoked; the transfer operation was refused.",
            ));
        }
        if !auth.is_owner {
            return Err(TransferError::new(
                "owner_required",
                "Only the local owner may control durable file transfer jobs.",
            ));
        }
        Ok(())
    }

    /// Mark jobs left running by a previous process as interrupted and paused, never auto-run.
    pub fn reconcile_startup(&self, now: i64) -> Result<Vec<FileTransferJob>, TransferError> {
        let ids = self.list_job_ids()?;
        let mut recovered = Vec::new();
        for id in ids {
            if let Some(mut record) = self.load_record(id)? {
                // A live executor lease (active worker or dispatcher-owned waiting job) in this or
                // another service instance must not be mistaken for a crashed worker. Recovery is
                // conservative when ownership is uncertain: leave the persisted job untouched.
                if record.executor.as_ref().is_some_and(ExecutorLease::is_live) {
                    continue;
                }
                // Reconcile every persisted in-flight or interrupted-publication item against
                // actual filesystem state before cleaning or deleting any temporary path. Proven
                // backups restore the previous destination first; uncertain data stays in place
                // and is reported. This also runs for Partial jobs whose rollback failed.
                let mut items = self.load_items(id)?;
                let record_for_recovery = record.clone();
                let mut any_changed = false;
                for item in &mut items {
                    let mut claim_failed = false;
                    if item.cleanup_claim_path.is_some() {
                        let before = item.clone();
                        reconcile_cleanup_claim(item, now);
                        claim_failed = item.state == TransferItemState::Failed;
                        if *item != before {
                            any_changed = true;
                        }
                        self.persist_item(item)?;
                    }
                    if claim_failed {
                        continue;
                    }
                    let needs_recovery = matches!(
                        item.state,
                        TransferItemState::Running | TransferItemState::Published
                    ) || (item.recovery_phase != "none"
                        && (item.state == TransferItemState::Failed
                            || item.state == TransferItemState::Queued
                            || item.state == TransferItemState::Running))
                        || (item.state == TransferItemState::Failed
                            && item.recovery_phase == "publishing");
                    if needs_recovery {
                        let before = item.clone();
                        recover_item_state(&record_for_recovery, item, now);
                        if *item != before {
                            any_changed = true;
                        }
                        self.persist_item(item)?;
                    }
                }
                let interrupted_state = matches!(
                    record.state,
                    TransferJobState::Running | TransferJobState::Stopping
                ) || (record.state == TransferJobState::Queued
                    && record.submitted);
                if interrupted_state {
                    record.state = TransferJobState::Paused;
                    record.submitted = false;
                    record.reason = Some("interrupted".into());
                    record.retry_ready_at = None;
                    record.executor = None;
                    record.updated_at = now;
                    self.save_record(&mut record)?;
                    recovered.push(self.assemble_job(record)?);
                } else if any_changed {
                    recovered.push(self.assemble_job(record)?);
                }
            }
        }
        Ok(recovered)
    }

    fn list_job_ids(&self) -> Result<Vec<u64>, TransferError> {
        let rows = self.inner.store.database().read(|conn| {
            let mut statement = conn
                .prepare("SELECT id FROM file_transfer_jobs WHERE profile_id = ?1 ORDER BY priority DESC, created_at ASC, id ASC")
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([&self.inner.profile_id], |row| row.get::<_, i64>(0))
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)
        })?;
        Ok(rows.into_iter().map(|id| id as u64).collect())
    }

    /// Ordering helper: highest priority first, then oldest first, then lowest id. The current
    /// service runs every started job in its own worker without a capacity limit, so this order is
    /// persisted/displayed and would apply to a future constrained dispatcher; it does not by
    /// itself preempt or reorder running workers (recorded gap, no second scheduler).
    pub fn priority_order(&self) -> Result<Vec<u64>, TransferError> {
        self.list_job_ids()
    }

    pub fn list_jobs(
        &self,
        auth: &RoutingAuthorization,
    ) -> Result<Vec<FileTransferJob>, TransferError> {
        Self::require_owner(auth)?;
        self.inner
            .metrics
            .job_list_calls
            .fetch_add(1, Ordering::Relaxed);
        let mut jobs = Vec::new();
        for id in self.list_job_ids()? {
            if let Some(job) = self.load_job_internal(id)? {
                jobs.push(job);
            }
        }
        Ok(jobs)
    }

    pub fn get_job(
        &self,
        auth: &RoutingAuthorization,
        id: u64,
    ) -> Result<Option<FileTransferJob>, TransferError> {
        Self::require_owner(auth)?;
        self.load_job_internal(id)
    }

    fn load_record(&self, id: u64) -> Result<Option<FileTransferJobRecord>, TransferError> {
        let row: Option<(String, String)> = self.inner.store.database().read(|conn| {
            conn.query_row(
                "SELECT record_digest, record_json FROM file_transfer_jobs WHERE id = ?1 AND profile_id = ?2",
                rusqlite::params![id as i64, self.inner.profile_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(map_sql_error)
        })?;
        let Some((digest, json)) = row else {
            return Ok(None);
        };
        self.inner
            .metrics
            .job_records_decoded
            .fetch_add(1, Ordering::Relaxed);
        let record: FileTransferJobRecord = serde_json::from_str(&json).map_err(|_| {
            TransferError::new(
                "transfer_storage_corrupt",
                "Stored transfer job is invalid.",
            )
        })?;
        if record.record_digest != digest
            || !record.verify_digest()
            || record.profile_id != self.inner.profile_id
        {
            return Err(TransferError::new(
                "transfer_storage_integrity",
                "Stored transfer job failed its integrity check.",
            ));
        }
        Ok(Some(record))
    }

    fn save_record_expecting(
        &self,
        record: &mut FileTransferJobRecord,
        expected_revision: u64,
    ) -> Result<(), TransferError> {
        let mut next = record.clone();
        next.revision = expected_revision.saturating_add(1);
        next.seal();
        let json = serde_json::to_string(&next).map_err(|_| {
            TransferError::new("transfer_storage_error", "Transfer serialization failed.")
        })?;
        let updated = self.inner.store.database().write(|tx| {
            let updated = tx
                .execute(
                    "UPDATE file_transfer_jobs SET state = ?1, priority = ?2, updated_at = ?3, started_at = ?4, finished_at = ?5, record_revision = ?6, record_digest = ?7, record_json = ?8 \
                     WHERE id = ?9 AND profile_id = ?10 AND record_revision = ?11",
                    rusqlite::params![
                        next.state.code(),
                        next.options.priority as i64,
                        next.updated_at,
                        next.started_at,
                        next.finished_at,
                        next.revision as i64,
                        next.record_digest,
                        json,
                        next.id as i64,
                        next.profile_id,
                        expected_revision as i64,
                    ],
                )
                .map_err(map_sql_error)?;
            Ok(updated)
        })?;
        if updated == 1 {
            *record = next;
            self.notify_completion();
            Ok(())
        } else {
            Err(TransferError::new(
                "transfer_revision_conflict",
                "The transfer job changed concurrently; the stale edit was not saved.",
            ))
        }
    }

    fn save_record(&self, record: &mut FileTransferJobRecord) -> Result<(), TransferError> {
        let expected = record.revision;
        self.save_record_expecting(record, expected)
    }

    fn edit_record_with_retry(
        &self,
        id: u64,
        mut mutate: impl FnMut(&mut FileTransferJobRecord) -> Result<bool, TransferError>,
    ) -> Result<FileTransferJobRecord, TransferError> {
        for _ in 0..32 {
            let mut record = self.load_record(id)?.ok_or_else(|| {
                TransferError::new("transfer_job_not_found", "Transfer job was not found.")
            })?;
            let expected = record.revision;
            if !mutate(&mut record)? {
                return Ok(record);
            }
            match self.save_record_expecting(&mut record, expected) {
                Ok(()) => return Ok(record),
                Err(error) if error.code() == "transfer_revision_conflict" => continue,
                Err(error) => return Err(error),
            }
        }
        Err(TransferError::new(
            "transfer_revision_conflict",
            "The transfer job changed concurrently; the edit could not be applied.",
        ))
    }

    /// Atomically submit a planned or resumable job for dispatch without claiming a worker yet.
    /// The dispatcher starts it only when capacity and bottleneck rules allow, at the requested
    /// priority; a planned job that was never submitted stays `submitted = false`.
    fn try_submit_for_dispatch(
        &self,
        record: &FileTransferJobRecord,
        now: i64,
        allowed_states: &[TransferJobState],
    ) -> Result<Option<FileTransferJobRecord>, TransferError> {
        if !allowed_states.contains(&record.state) {
            return Ok(None);
        }
        let mut submitted = record.clone();
        submitted.state = TransferJobState::Queued;
        submitted.submitted = true;
        submitted.reason = Some("waiting_capacity".into());
        submitted.retry_ready_at = None;
        submitted.updated_at = now;
        let expected_revision = record.revision;
        submitted.revision = submitted.revision.saturating_add(1);
        submitted.seal();
        let json = serde_json::to_string(&submitted).map_err(|_| {
            TransferError::new("transfer_storage_error", "Transfer serialization failed.")
        })?;
        let changed = self.inner.store.database().write(|tx| {
            let rows = tx
                .execute(
                    "UPDATE file_transfer_jobs SET state = ?1, updated_at = ?2, record_revision = ?3, record_digest = ?4, record_json = ?5 \
                     WHERE id = ?6 AND profile_id = ?7 AND record_revision = ?8 \
                       AND state = ?9",
                    rusqlite::params![
                        submitted.state.code(),
                        submitted.updated_at,
                        submitted.revision as i64,
                        submitted.record_digest,
                        json,
                        submitted.id as i64,
                        submitted.profile_id,
                        expected_revision as i64,
                        record.state.code(),
                    ],
                )
                .map_err(map_sql_error)?;
            Ok(rows)
        })?;
        if changed == 1 {
            Ok(Some(submitted))
        } else {
            Ok(None)
        }
    }

    /// Atomically claim a submitted queued job for execution. Two services or two dispatchers
    /// cannot both win the same persisted revision, so exactly one active executor starts.
    fn try_claim_queued_running(
        &self,
        record: &FileTransferJobRecord,
        now: i64,
    ) -> Result<Option<FileTransferJobRecord>, TransferError> {
        if !record.submitted || record.state != TransferJobState::Queued {
            return Ok(None);
        }
        let mut claimed = record.clone();
        claimed.state = TransferJobState::Running;
        claimed.submitted = true;
        claimed.reason = None;
        claimed.retry_ready_at = None;
        claimed.effective.priority = Some(claimed.options.priority.min(MAX_PRIORITY));
        claimed
            .effective
            .apply_rate(claimed.options.rate_limit_bytes_per_sec);
        claimed.executor = Some(ExecutorLease::current(&self.inner.instance_id));
        claimed.updated_at = now;
        if claimed.started_at.is_none() {
            claimed.started_at = Some(now);
        }
        let expected_revision = record.revision;
        claimed.revision = claimed.revision.saturating_add(1);
        claimed.seal();
        let json = serde_json::to_string(&claimed).map_err(|_| {
            TransferError::new("transfer_storage_error", "Transfer serialization failed.")
        })?;
        let changed = self.inner.store.database().write(|tx| {
            let rows = tx
                .execute(
                    "UPDATE file_transfer_jobs SET state = ?1, updated_at = ?2, started_at = ?3, record_revision = ?4, record_digest = ?5, record_json = ?6 \
                     WHERE id = ?7 AND profile_id = ?8 AND record_revision = ?9 \
                       AND state = 'queued'",
                    rusqlite::params![
                        claimed.state.code(),
                        claimed.updated_at,
                        claimed.started_at,
                        claimed.revision as i64,
                        claimed.record_digest,
                        json,
                        claimed.id as i64,
                        claimed.profile_id,
                        expected_revision as i64,
                    ],
                )
                .map_err(map_sql_error)?;
            Ok(rows)
        })?;
        if changed == 1 {
            Ok(Some(claimed))
        } else {
            Ok(None)
        }
    }

    fn enqueue_ready(&self, id: u64) {
        let mut dispatch = self
            .inner
            .dispatch
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if dispatch.ready.contains_key(&id) {
            return;
        }
        dispatch.carry_skips.remove(&id);
        dispatch.ready.insert(id, DispatchReady { skips: 0 });
    }

    fn remove_ready_state(&self, id: u64) {
        let mut dispatch = self
            .inner
            .dispatch
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        dispatch.ready.remove(&id);
        dispatch.carry_skips.remove(&id);
    }

    fn dispatch_running_resources(dispatch: &DispatchState, resources: &[String]) -> bool {
        if dispatch.active_count() >= dispatch.global_limit {
            return false;
        }
        for resource in resources {
            if dispatch.resource_usage(resource) >= dispatch.resource_limit {
                return false;
            }
        }
        true
    }

    /// True only when releasing `running_id` alone would let a candidate with `resources` fit,
    /// considering both running and in-flight reserved slots. Used to avoid yielding when another
    /// running/reserved job still occupies the candidate's bottleneck (for example A on X, B on Y
    /// leaving no room for urgent C on Y).
    fn dispatch_would_unblock_without(
        dispatch: &DispatchState,
        running_id: u64,
        resources: &[String],
    ) -> bool {
        let total_after = dispatch
            .running
            .len()
            .saturating_sub(1)
            .saturating_add(dispatch.reserved.len());
        if total_after >= dispatch.global_limit {
            return false;
        }
        for resource in resources {
            let in_running_after = dispatch
                .running
                .iter()
                .filter(|(id, slot)| **id != running_id && slot.resources.contains(resource))
                .count();
            let in_reserved = dispatch
                .reserved
                .values()
                .filter(|slot| slot.resources.contains(resource))
                .count();
            if in_running_after + in_reserved >= dispatch.resource_limit {
                return false;
            }
        }
        true
    }

    fn requeue_ready_preserving(&self, id: u64, skips: u32) -> bool {
        let Ok(Some(record)) = self.load_record(id) else {
            return false;
        };
        if !record.submitted || record.state != TransferJobState::Queued {
            return false;
        }
        if self
            .inner
            .live
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(&id)
        {
            return false;
        }
        let mut dispatch = self
            .inner
            .dispatch
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if dispatch.ready.contains_key(&id) {
            return true;
        }
        dispatch.ready.insert(id, DispatchReady { skips });
        true
    }

    /// Release a durable claim whose worker thread could not be launched, restoring a still
    /// submitted queued job without leaving it stuck in Running with no executor.
    fn revert_claim_after_launch_failure(&self, id: u64, now: i64) -> bool {
        let instance_id = self.inner.instance_id.clone();
        let mut reverted = false;
        let result = self.edit_record_with_retry(id, |record| {
            if record.state != TransferJobState::Running || !record.submitted {
                return Ok(false);
            }
            if record
                .executor
                .as_ref()
                .map(|lease| lease.instance_id.as_str())
                != Some(instance_id.as_str())
            {
                return Ok(false);
            }
            record.state = TransferJobState::Queued;
            record.submitted = true;
            record.reason = Some("waiting_capacity".into());
            record.executor = None;
            record.updated_at = now;
            reverted = true;
            Ok(true)
        });
        result.is_ok() && reverted
    }

    /// Try to start as many ready jobs as bounded capacity and bottleneck rules allow. Selection
    /// is deterministic: effective priority (requested priority plus fairness aging), then oldest
    /// created_at, then lowest job id. Unrelated destinations can start while another bottleneck
    /// is occupied when a global slot remains.
    ///
    /// A candidate is reserved under the dispatch mutex before the durable claim is attempted; the
    /// reservation counts against capacity until the claim succeeds or is released, and no slow
    /// database I/O is performed while holding the dispatcher lock.
    fn dispatch_try_start(&self) {
        let now = runtime_now_secs();
        let mut attempts = 0usize;
        loop {
            attempts = attempts.saturating_add(1);
            if attempts > 64 {
                break;
            }
            let (chosen, passed_over) = {
                let mut dispatch = self
                    .inner
                    .dispatch
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if self.inner.shutdown.load(Ordering::SeqCst) || dispatch.ready.is_empty() {
                    break;
                }
                if dispatch.active_count() >= dispatch.global_limit {
                    break;
                }
                let mut candidates: Vec<DispatchCandidate> = Vec::new();
                let mut remove_ids = Vec::new();
                for (&id, ready) in &dispatch.ready {
                    if dispatch.reserved.contains_key(&id) {
                        continue;
                    }
                    let record = match self.load_record(id) {
                        Ok(Some(record)) => record,
                        _ => {
                            remove_ids.push(id);
                            continue;
                        }
                    };
                    if !record.submitted || record.state != TransferJobState::Queued {
                        remove_ids.push(id);
                        continue;
                    }
                    if record
                        .retry_ready_at
                        .is_some_and(|due| due > runtime_now_secs())
                    {
                        continue;
                    }
                    let live_duplicate = self
                        .inner
                        .live
                        .lock()
                        .map(|map| map.contains_key(&id))
                        .unwrap_or(false);
                    if live_duplicate {
                        continue;
                    }
                    let resources = effective_bottleneck_keys(&record);
                    let base_priority = record.options.priority.min(MAX_PRIORITY);
                    candidates.push(DispatchCandidate {
                        id,
                        record,
                        skips: ready.skips,
                        resources,
                        base_priority,
                    });
                }
                for id in remove_ids {
                    dispatch.ready.remove(&id);
                    dispatch.carry_skips.remove(&id);
                }
                candidates.sort_by(|left, right| {
                    let left_priority = effective_priority_for(&left.record, left.skips);
                    let right_priority = effective_priority_for(&right.record, right.skips);
                    right_priority
                        .cmp(&left_priority)
                        .then_with(|| left.record.created_at.cmp(&right.record.created_at))
                        .then_with(|| left.record.id.cmp(&right.record.id))
                });
                let Some(chosen_index) = candidates.iter().position(|candidate| {
                    Self::dispatch_running_resources(&dispatch, &candidate.resources)
                }) else {
                    break;
                };
                let chosen = candidates.remove(chosen_index);
                // Qualifying skips: only lower-priority ready jobs that were eligible to run
                // alongside this dispatch decision (capacity/resources free before reserving the
                // chosen job) are passed over by it. Jobs blocked by another bottleneck or waiting
                // for retry backoff are not aged by unrelated activity.
                let passed_over: Vec<u64> = candidates
                    .iter()
                    .filter(|candidate| {
                        candidate.base_priority < chosen.base_priority
                            && Self::dispatch_running_resources(&dispatch, &candidate.resources)
                    })
                    .map(|candidate| candidate.id)
                    .collect();
                dispatch.ready.remove(&chosen.id);
                dispatch.carry_skips.remove(&chosen.id);
                dispatch.reserved.insert(
                    chosen.id,
                    DispatchRunning {
                        resources: chosen.resources.clone(),
                        skips: chosen.skips,
                    },
                );
                (chosen, passed_over)
            };
            let id = chosen.id;
            call_dispatch_before_claim_hook_for_test(id);
            match self.try_claim_queued_running(&chosen.record, now) {
                Ok(Some(claimed)) => {
                    {
                        let mut dispatch = self
                            .inner
                            .dispatch
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        let reserved = dispatch.reserved.remove(&id).unwrap_or(DispatchRunning {
                            resources: chosen.resources.clone(),
                            skips: chosen.skips,
                        });
                        dispatch.running.insert(id, reserved);
                    }
                    match self.spawn_worker_from_record(id, now, &claimed) {
                        Ok(()) => {
                            if !passed_over.is_empty() {
                                let mut dispatch = self
                                    .inner
                                    .dispatch
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner());
                                for passed_id in passed_over {
                                    if let Some(ready) = dispatch.ready.get_mut(&passed_id) {
                                        ready.skips = ready.skips.saturating_add(1);
                                    }
                                }
                            }
                            continue;
                        }
                        Err(_error) => {
                            let reverted = self.revert_claim_after_launch_failure(id, now);
                            {
                                let mut dispatch = self
                                    .inner
                                    .dispatch
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner());
                                dispatch.running.remove(&id);
                            }
                            if reverted && self.requeue_ready_preserving(id, chosen.skips) {
                                // Give a still-eligible job another turn; the attempt cap above
                                // bounds a persistent launch failure without leaking a slot.
                                continue;
                            }
                            break;
                        }
                    }
                }
                Ok(None) | Err(_) => {
                    {
                        let mut dispatch = self
                            .inner
                            .dispatch
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        dispatch.reserved.remove(&id);
                    }
                    // The job may still be submitted/eligible after a concurrent revision edit or
                    // transient claim failure; give it another turn with its accumulated skips.
                    if self.requeue_ready_preserving(id, chosen.skips) {
                        continue;
                    }
                    break;
                }
            }
        }
        // Wake the single retry timer thread if any ready job waits on backoff; compute ready ids
        // under the lock and read records outside it to avoid holding the dispatcher across I/O.
        let ready_ids: Vec<u64> = {
            let dispatch = self
                .inner
                .dispatch
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            dispatch.ready.keys().copied().collect()
        };
        let has_retry_wait = ready_ids.iter().any(|id| {
            self.load_record(*id)
                .ok()
                .flatten()
                .and_then(|record| record.retry_ready_at)
                .is_some()
        });
        if has_retry_wait {
            self.ensure_dispatch_timer();
        }
        self.inner.dispatch_cv.notify_all();
    }

    fn ensure_dispatch_timer(&self) {
        if self.inner.timer_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(&self.inner);
        std::thread::spawn(move || dispatch_timer_loop(weak));
    }

    /// True when a ready job that ranks ahead of the running job is blocked specifically by this
    /// running job's slot or bottleneck, so yielding here will actually let it start. Called only
    /// at verified file boundaries, never during publication/cleanup.
    fn should_yield_for_higher_priority(&self, running_id: u64) -> bool {
        self.inner
            .metrics
            .boundary_checks
            .fetch_add(1, Ordering::Relaxed);
        {
            let dispatch = self
                .inner
                .dispatch
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if dispatch.ready.is_empty() || !dispatch.running.contains_key(&running_id) {
                return false;
            }
        }
        let Ok(Some(current_record)) = self.load_record(running_id) else {
            return false;
        };
        if current_record.state != TransferJobState::Running || !current_record.submitted {
            return false;
        }
        let now = runtime_now_secs();
        let dispatch = self
            .inner
            .dispatch
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let Some(current_slot) = dispatch.running.get(&running_id) else {
            return false;
        };
        let current_priority = effective_priority_for(&current_record, current_slot.skips);
        for (&ready_id, ready) in &dispatch.ready {
            if ready_id == running_id || dispatch.reserved.contains_key(&ready_id) {
                continue;
            }
            let Ok(Some(record)) = self.load_record(ready_id) else {
                continue;
            };
            if !record.submitted || record.state != TransferJobState::Queued {
                continue;
            }
            if record.retry_ready_at.is_some_and(|due| due > now) {
                continue;
            }
            let resources = effective_bottleneck_keys(&record);
            // If it fits right now, capacity is not blocked by this running job; the dispatcher
            // will start it without preempting.
            if Self::dispatch_running_resources(&dispatch, &resources) {
                continue;
            }
            // Only yield when releasing this running job alone would let the candidate run.
            if !Self::dispatch_would_unblock_without(&dispatch, running_id, &resources) {
                continue;
            }
            let candidate_priority = effective_priority_for(&record, ready.skips);
            let ahead = candidate_priority > current_priority
                || (candidate_priority == current_priority
                    && (record.created_at < current_record.created_at
                        || (record.created_at == current_record.created_at
                            && record.id < current_record.id)));
            if ahead {
                return true;
            }
        }
        false
    }

    /// Persist a safe-boundary yield without losing progress: the job remains submitted and
    /// queued, its completed items stay `Succeeded`, and a fresh worker resumes at the next item.
    fn yield_running_job(&self, id: u64, now: i64) -> Result<bool, TransferError> {
        let mut yielded = false;
        self.edit_record_with_retry(id, |record| {
            if record.state != TransferJobState::Running || !record.submitted {
                return Ok(false);
            }
            record.state = TransferJobState::Queued;
            record.reason = Some("waiting_capacity".into());
            record.retry_ready_at = None;
            record.updated_at = now;
            yielded = true;
            Ok(true)
        })?;
        if yielded {
            self.inner.metrics.yields.fetch_add(1, Ordering::Relaxed);
            emit_transfer_event_for_test("yield", id);
        }
        Ok(yielded)
    }

    fn load_record_control_snapshot(
        &self,
        id: u64,
    ) -> Result<Option<(TransferJobState, u64)>, TransferError> {
        let row: Option<(String, i64)> = self.inner.store.database().read(|conn| {
            conn.query_row(
                "SELECT state, record_revision FROM file_transfer_jobs WHERE id = ?1 AND profile_id = ?2",
                rusqlite::params![id as i64, self.inner.profile_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(map_sql_error)
        })?;
        let Some((state, revision)) = row else {
            return Ok(None);
        };
        let state = match state.as_str() {
            "queued" => TransferJobState::Queued,
            "running" => TransferJobState::Running,
            "paused" => TransferJobState::Paused,
            "stopping" => TransferJobState::Stopping,
            "stopped" => TransferJobState::Stopped,
            "partial" => TransferJobState::Partial,
            "completed" => TransferJobState::Completed,
            "failed" => TransferJobState::Failed,
            _ => {
                return Err(TransferError::new(
                    "transfer_storage_corrupt",
                    "Stored transfer job state is invalid.",
                ));
            }
        };
        Ok(Some((state, revision.max(0) as u64)))
    }

    /// Persist requested-vs-effective settings at a verified file boundary (no interruption of
    /// publication, rollback or cleanup). The common path performs one cheap primary-key control
    /// query and decodes no JSON when no record edit changed the revision since the worker loaded
    /// its record; a real priority edit still loads/applies the full record once.
    fn apply_boundary_settings(&self, record: &mut FileTransferJobRecord, now: i64) {
        let Ok(Some((state, revision))) = self.load_record_control_snapshot(record.id) else {
            return;
        };
        if state != TransferJobState::Running || revision == record.revision {
            return;
        }
        if let Ok(updated) = self.edit_record_with_retry(record.id, |current| {
            if current.state != TransferJobState::Running || !current.submitted {
                return Ok(false);
            }
            let requested_priority = current.options.priority.min(MAX_PRIORITY);
            if current.effective.priority == Some(requested_priority) {
                return Ok(false);
            }
            current.effective.priority = Some(requested_priority);
            current.updated_at = now;
            Ok(true)
        }) {
            *record = updated;
        }
    }

    #[doc(hidden)]
    pub fn set_dispatch_limits_for_test(&self, global_limit: usize, resource_limit: usize) {
        let mut dispatch = self
            .inner
            .dispatch
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        dispatch.global_limit = global_limit.max(1);
        dispatch.resource_limit = resource_limit.max(1);
    }

    fn load_items(&self, job_id: u64) -> Result<Vec<FileTransferItem>, TransferError> {
        let rows = self.inner.store.database().read(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT item_id, seq, source_path, target_path, source_root, item_kind, size_bytes, state, attempts, max_attempts, next_attempt_at, error_code, error_message, stage_path, backup_path, published, source_removed, collision_decision, source_snapshot, target_snapshot, warnings_json, updated_at, recovery_phase, stage_identity, published_snapshot, cleanup_claim_path \
                     FROM file_transfer_items WHERE job_id = ?1 ORDER BY seq ASC, item_id ASC",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([job_id as i64], |row| {
                    let warnings_json: String = row.get(20)?;
                    let state_code: String = row.get(7)?;
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, i64>(6)?,
                        state_code,
                        row.get::<_, i64>(8)?,
                        row.get::<_, i64>(9)?,
                        row.get::<_, i64>(10)?,
                        row.get::<_, Option<String>>(11)?,
                        row.get::<_, Option<String>>(12)?,
                        row.get::<_, Option<String>>(13)?,
                        row.get::<_, Option<String>>(14)?,
                        row.get::<_, i64>(15)?,
                        row.get::<_, i64>(16)?,
                        row.get::<_, Option<String>>(17)?,
                        row.get::<_, Option<String>>(18)?,
                        row.get::<_, Option<String>>(19)?,
                        warnings_json,
                        row.get::<_, i64>(21)?,
                        row.get::<_, String>(22)?,
                        row.get::<_, Option<String>>(23)?,
                        row.get::<_, Option<String>>(24)?,
                        row.get::<_, Option<String>>(25)?,
                    ))
                })
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)
        })?;
        self.inner
            .metrics
            .item_rows_decoded
            .fetch_add(rows.len() as u64, Ordering::Relaxed);
        self.inner
            .metrics
            .item_loads
            .fetch_add(1, Ordering::Relaxed);
        let mut items = Vec::new();
        for row in rows {
            let state = match row.7.as_str() {
                "queued" => TransferItemState::Queued,
                "running" => TransferItemState::Running,
                "succeeded" => TransferItemState::Succeeded,
                "skipped" => TransferItemState::Skipped,
                "failed" => TransferItemState::Failed,
                "published" => TransferItemState::Published,
                "not_run" => TransferItemState::NotRun,
                _ => {
                    return Err(TransferError::new(
                        "transfer_storage_corrupt",
                        "Stored transfer item state is invalid.",
                    ));
                }
            };
            let warnings: Vec<String> = serde_json::from_str(&row.20).unwrap_or_default();
            items.push(FileTransferItem {
                job_id,
                item_id: row.0 as u64,
                seq: row.1 as u32,
                source_path: PathBuf::from(row.2),
                target_path: PathBuf::from(row.3),
                source_root: PathBuf::from(row.4.unwrap_or_default()),
                kind: row.5,
                size_bytes: row.6.max(0) as u64,
                state,
                attempts: row.8.max(0) as u32,
                max_attempts: row.9.max(1) as u32,
                next_attempt_at: row.10,
                error_code: row.11,
                error_message: row.12,
                stage_path: row.13.map(PathBuf::from),
                backup_path: row.14.map(PathBuf::from),
                published: row.15 != 0,
                source_removed: row.16 != 0,
                collision_decision: row.17,
                source_snapshot: row.18,
                target_snapshot: row.19,
                warnings,
                recovery_phase: row.22,
                stage_identity: row.23,
                published_snapshot: row.24,
                cleanup_claim_path: row.25.map(PathBuf::from),
                updated_at: row.21,
            });
        }
        Ok(items)
    }

    fn assemble_job(
        &self,
        record: FileTransferJobRecord,
    ) -> Result<FileTransferJob, TransferError> {
        let items = self.load_items(record.id)?;
        let mut job = FileTransferJob {
            record,
            items,
            bytes_done: 0,
            succeeded_items: 0,
            skipped_items: 0,
            failed_items: 0,
            not_run_items: 0,
            queue_reason: None,
        };
        recompute_summary(&mut job);
        job.queue_reason = self.queue_reason_for(&job);
        if let Ok(progress) = self.inner.progress.lock()
            && let Some(live) = progress.get(&job.record.id)
        {
            job.bytes_done = job.bytes_done.max(live.bytes_done);
        }
        Ok(job)
    }

    fn queue_reason_for(&self, job: &FileTransferJob) -> Option<String> {
        self.queue_reason_for_record(&job.record)
    }

    fn running_file_bytes(&self, job_id: u64) -> u64 {
        if let Ok(progress) = self.inner.progress.lock()
            && let Some(live) = progress.get(&job_id)
            && live.current_file_size > 0
        {
            return live.current_file_size;
        }
        self.inner
            .store
            .database()
            .read(|conn| {
                conn.query_row(
                    "SELECT COALESCE(MAX(size_bytes), 0) FROM file_transfer_items WHERE job_id = ?1 AND state = 'running' AND item_kind = 'file'",
                    rusqlite::params![job_id as i64],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(map_sql_error)
            })
            .map(|value| value.max(0) as u64)
            .unwrap_or(0)
    }

    fn queue_reason_for_record(&self, record: &FileTransferJobRecord) -> Option<String> {
        if record.state == TransferJobState::Queued && !record.submitted {
            return Some("planned".into());
        }
        if record.state != TransferJobState::Queued || !record.submitted {
            return None;
        }
        if record
            .retry_ready_at
            .is_some_and(|due| due > runtime_now_secs())
        {
            return Some("waiting_retry".into());
        }
        let resources = effective_bottleneck_keys(record);
        let blocking: Vec<u64> = {
            let dispatch = self
                .inner
                .dispatch
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let mut blockers = Vec::new();
            let shares_blocking = dispatch.running.iter().any(|(&running_id, slot)| {
                let shares = resources
                    .iter()
                    .any(|resource| slot.resources.contains(resource));
                if shares {
                    blockers.push(running_id);
                }
                shares
            });
            if dispatch.running.len() >= dispatch.global_limit {
                for &running_id in dispatch.running.keys() {
                    if !blockers.contains(&running_id) {
                        blockers.push(running_id);
                    }
                }
            }
            if shares_blocking || !blockers.is_empty() {
                blockers
            } else {
                Vec::new()
            }
        };
        if blocking.is_empty() {
            let dispatch = self
                .inner
                .dispatch
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if dispatch.ready.len() > 1 {
                return Some("waiting_higher_priority".into());
            }
            return Some("waiting_capacity".into());
        }
        let mut largest_running_file = 0u64;
        for running_id in blocking {
            largest_running_file = largest_running_file.max(self.running_file_bytes(running_id));
        }
        if largest_running_file >= LARGE_FILE_BOUNDARY_NOTICE_BYTES {
            return Some(format!("waiting_large_file:{largest_running_file}"));
        }
        Some(format!("waiting_bottleneck:{}", resources.join(",")))
    }

    fn load_item_summary_counts(
        &self,
        job_id: u64,
    ) -> Result<(u64, u64, u64, u64, u64, u64), TransferError> {
        let row: (i64, i64, i64, i64, i64, i64) = self.inner.store.database().read(|conn| {
            conn.query_row(
                "SELECT \
                   COALESCE(SUM(CASE WHEN state = 'succeeded' THEN 1 ELSE 0 END), 0), \
                   COALESCE(SUM(CASE WHEN state = 'skipped' THEN 1 ELSE 0 END), 0), \
                   COALESCE(SUM(CASE WHEN state = 'failed' THEN 1 ELSE 0 END), 0), \
                   COALESCE(SUM(CASE WHEN state = 'not_run' THEN 1 ELSE 0 END), 0), \
                   COALESCE(SUM(CASE WHEN state IN ('succeeded','published') AND item_kind = 'file' THEN size_bytes ELSE 0 END), 0), \
                   COALESCE(MAX(CASE WHEN state = 'running' AND item_kind = 'file' THEN size_bytes ELSE 0 END), 0) \
                 FROM file_transfer_items WHERE job_id = ?1",
                rusqlite::params![job_id as i64],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .map_err(map_sql_error)
        })?;
        Ok((
            row.0.max(0) as u64,
            row.1.max(0) as u64,
            row.2.max(0) as u64,
            row.3.max(0) as u64,
            row.4.max(0) as u64,
            row.5.max(0) as u64,
        ))
    }

    fn assemble_summary(
        &self,
        record: FileTransferJobRecord,
    ) -> Result<FileTransferJobSummary, TransferError> {
        self.inner
            .metrics
            .job_summary_loads
            .fetch_add(1, Ordering::Relaxed);
        let (succeeded, skipped, failed, not_run, mut bytes_done, mut running_file_bytes) =
            self.load_item_summary_counts(record.id)?;
        if let Ok(progress) = self.inner.progress.lock()
            && let Some(live) = progress.get(&record.id)
        {
            bytes_done = bytes_done.max(live.bytes_done);
            running_file_bytes = running_file_bytes.max(live.current_file_size);
        }
        let queue_reason = self.queue_reason_for_record(&record);
        Ok(FileTransferJobSummary {
            record,
            bytes_done,
            succeeded_items: succeeded,
            skipped_items: skipped,
            failed_items: failed,
            not_run_items: not_run,
            queue_reason,
            running_file_bytes,
        })
    }

    /// Cheap ordered identity/revision/state index for UI refresh; no item rows are decoded.
    pub fn list_job_summary_index(
        &self,
        auth: &RoutingAuthorization,
    ) -> Result<Vec<FileTransferJobSummaryIndexEntry>, TransferError> {
        Self::require_owner(auth)?;
        self.inner
            .metrics
            .job_list_calls
            .fetch_add(1, Ordering::Relaxed);
        let rows: Vec<(i64, i64, String)> = self.inner.store.database().read(|conn| {
            let mut statement = conn
                .prepare("SELECT id, record_revision, state FROM file_transfer_jobs WHERE profile_id = ?1 ORDER BY priority DESC, created_at ASC, id ASC")
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([&self.inner.profile_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)
        })?;
        let mut entries = Vec::with_capacity(rows.len());
        for (id, revision, state_code) in rows {
            let state = match state_code.as_str() {
                "queued" => TransferJobState::Queued,
                "running" => TransferJobState::Running,
                "paused" => TransferJobState::Paused,
                "stopping" => TransferJobState::Stopping,
                "stopped" => TransferJobState::Stopped,
                "partial" => TransferJobState::Partial,
                "completed" => TransferJobState::Completed,
                "failed" => TransferJobState::Failed,
                _ => {
                    return Err(TransferError::new(
                        "transfer_storage_corrupt",
                        "Stored transfer job state is invalid.",
                    ));
                }
            };
            entries.push(FileTransferJobSummaryIndexEntry {
                id: id.max(0) as u64,
                revision: revision.max(0) as u64,
                state,
            });
        }
        Ok(entries)
    }

    /// Load one exact summary (record + SQL-aggregated counts + live overlay) without decoding
    /// every item row into Rust.
    pub fn get_job_summary(
        &self,
        auth: &RoutingAuthorization,
        id: u64,
    ) -> Result<Option<FileTransferJobSummary>, TransferError> {
        Self::require_owner(auth)?;
        match self.load_record(id)? {
            None => Ok(None),
            Some(record) => Ok(Some(self.assemble_summary(record)?)),
        }
    }

    /// Full summary list using the lightweight index and per-job aggregate summaries.
    pub fn list_job_summaries(
        &self,
        auth: &RoutingAuthorization,
    ) -> Result<Vec<FileTransferJobSummary>, TransferError> {
        let index = self.list_job_summary_index(auth)?;
        let mut summaries = Vec::with_capacity(index.len());
        for entry in index {
            if let Some(record) = self.load_record(entry.id)? {
                summaries.push(self.assemble_summary(record)?);
            }
        }
        Ok(summaries)
    }

    fn load_job_internal(&self, id: u64) -> Result<Option<FileTransferJob>, TransferError> {
        match self.load_record(id)? {
            None => Ok(None),
            Some(record) => {
                self.inner
                    .metrics
                    .full_job_loads
                    .fetch_add(1, Ordering::Relaxed);
                Ok(Some(self.assemble_job(record)?))
            }
        }
    }

    fn persist_item(&self, item: &FileTransferItem) -> Result<(), TransferError> {
        let warnings = serde_json::to_string(&item.warnings).unwrap_or_else(|_| "[]".into());
        self.inner.store.database().write(|tx| {
            tx.execute(
                "UPDATE file_transfer_items SET state = ?1, attempts = ?2, next_attempt_at = ?3, error_code = ?4, error_message = ?5, stage_path = ?6, backup_path = ?7, published = ?8, source_removed = ?9, target_path = ?10, collision_decision = ?11, source_snapshot = ?12, target_snapshot = ?13, warnings_json = ?14, size_bytes = ?15, updated_at = ?16, recovery_phase = ?19, stage_identity = ?20, published_snapshot = ?21, cleanup_claim_path = ?22 WHERE job_id = ?17 AND item_id = ?18",
                rusqlite::params![
                    item.state.code(),
                    item.attempts as i64,
                    item.next_attempt_at,
                    item.error_code,
                    item.error_message,
                    item.stage_path.as_ref().map(|path| path.to_string_lossy().to_string()),
                    item.backup_path.as_ref().map(|path| path.to_string_lossy().to_string()),
                    item.published as i64,
                    item.source_removed as i64,
                    item.target_path.to_string_lossy().to_string(),
                    item.collision_decision,
                    item.source_snapshot,
                    item.target_snapshot,
                    warnings,
                    item.size_bytes as i64,
                    item.updated_at,
                    item.job_id as i64,
                    item.item_id as i64,
                    item.recovery_phase,
                    item.stage_identity,
                    item.published_snapshot,
                    item.cleanup_claim_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                ],
            )
            .map_err(map_sql_error)?;
            Ok(())
        })?;
        Ok(())
    }

    fn insert_item(&self, item: &FileTransferItem) -> Result<(), TransferError> {
        let warnings = serde_json::to_string(&item.warnings).unwrap_or_else(|_| "[]".into());
        self.inner.store.database().write(|tx| {
            tx.execute(
                "INSERT INTO file_transfer_items(job_id, item_id, seq, source_path, target_path, source_root, item_kind, size_bytes, state, attempts, max_attempts, next_attempt_at, error_code, error_message, stage_path, backup_path, published, source_removed, collision_decision, source_snapshot, target_snapshot, warnings_json, updated_at, recovery_phase, stage_identity, published_snapshot, cleanup_claim_path) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27)",
                rusqlite::params![
                    item.job_id as i64,
                    item.item_id as i64,
                    item.seq as i64,
                    item.source_path.to_string_lossy().to_string(),
                    item.target_path.to_string_lossy().to_string(),
                    item.source_root.to_string_lossy().to_string(),
                    item.kind,
                    item.size_bytes as i64,
                    item.state.code(),
                    item.attempts as i64,
                    item.max_attempts as i64,
                    item.next_attempt_at,
                    item.error_code,
                    item.error_message,
                    item.stage_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                    item.backup_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                    item.published as i64,
                    item.source_removed as i64,
                    item.collision_decision,
                    item.source_snapshot,
                    item.target_snapshot,
                    warnings,
                    item.updated_at,
                    item.recovery_phase,
                    item.stage_identity,
                    item.published_snapshot,
                    item.cleanup_claim_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                ],
            )
            .map_err(map_sql_error)?;
            Ok(())
        })?;
        Ok(())
    }

    /// Plan and durably create a job. No destination is written here.
    pub fn create_job(
        &self,
        auth: &RoutingAuthorization,
        request: TransferRequest,
        now: i64,
    ) -> Result<FileTransferJob, TransferError> {
        self.create_job_cancellable(auth, request, now, &CancelToken::new())
    }

    /// Cooperative cancellation variant used by the GUI's background planning worker. The cancel
    /// token is checked between directory entries, after expensive OS calls and before the
    /// persistence transaction; cancellation returns `transfer_cancelled` and creates no job.
    pub fn create_job_cancellable(
        &self,
        auth: &RoutingAuthorization,
        request: TransferRequest,
        now: i64,
        cancel: &CancelToken,
    ) -> Result<FileTransferJob, TransferError> {
        Self::require_owner(auth)?;
        let cancelled = || {
            TransferError::new(
                "transfer_cancelled",
                "Transfer planning was cancelled; no job was created and nothing was copied.",
            )
        };
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        if request.sources.is_empty() {
            return Err(TransferError::new(
                "transfer_invalid_arguments",
                "At least one source is required.",
            ));
        }
        if request.destination.as_os_str().is_empty() {
            return Err(TransferError::new(
                "transfer_invalid_arguments",
                "A destination is required.",
            ));
        }
        let kind = request.kind.unwrap_or(TransferKind::Copy);
        let destination = if request.destination.is_absolute() {
            request.destination.clone()
        } else {
            std::env::current_dir()
                .unwrap_or_default()
                .join(&request.destination)
        };
        let destination_meta = std::fs::symlink_metadata(&destination);
        let destination_ok = destination_meta
            .as_ref()
            .is_ok_and(|md| md.is_dir() && !md.file_type().is_symlink());
        let destination_identity = if destination_ok {
            destination_identity(&destination)
        } else {
            String::new()
        };
        let mut options = request.options.clone();
        options.priority = options.priority.min(MAX_PRIORITY);
        options.max_attempts = options.max_attempts.max(1);
        options.buffer_size = options.buffer_size.max(1024);
        // Planning uses a placeholder job id; the real id is allocated atomically inside the
        // persistence transaction below so concurrent planning threads cannot collide.
        let mut items: Vec<FileTransferItem> = Vec::new();
        let mut job_failure: Option<(&'static str, String)> = None;
        let mut normalized_sources = Vec::new();
        for source in &request.sources {
            let source = if source.is_absolute() {
                source.clone()
            } else {
                std::env::current_dir().unwrap_or_default().join(source)
            };
            if ops::destination_inside_source(&source, &destination).unwrap_or(false) {
                job_failure = Some((
                    "destination_inside_source",
                    format!(
                        "Destination {} is inside source directory {}; refusing recursive copy.",
                        destination.display(),
                        source.display()
                    ),
                ));
                break;
            }
            normalized_sources.push(source);
        }
        if job_failure.is_none() && !destination_ok {
            job_failure = Some((
                "destination_unavailable",
                format!(
                    "Destination {} is missing or is not a directory; nothing was written.",
                    destination.display()
                ),
            ));
        }
        if job_failure.is_none() {
            for source in &normalized_sources {
                if let Err(error) =
                    plan_source(source, &destination, &options, &mut items, 0, now, cancel)
                {
                    if error.is_cancelled() {
                        return Err(cancelled());
                    }
                    return Err(TransferError::new(
                        "transfer_plan_failed",
                        error.to_string(),
                    ));
                }
            }
        }
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let bottleneck_keys = compute_bottleneck_keys(&destination, &normalized_sources);
        let mut record = FileTransferJobRecord {
            schema_version: FILE_TRANSFER_SCHEMA_VERSION,
            id: 0,
            profile_id: self.inner.profile_id.clone(),
            owner_principal: auth.principal_id.clone(),
            kind,
            destination,
            destination_identity,
            options,
            state: if job_failure.is_some() {
                TransferJobState::Failed
            } else {
                TransferJobState::Queued
            },
            reason: job_failure.as_ref().map(|(code, _)| (*code).to_string()),
            created_at: now,
            updated_at: now,
            started_at: None,
            finished_at: if job_failure.is_some() {
                Some(now)
            } else {
                None
            },
            total_items: items.len() as u64,
            total_bytes: items
                .iter()
                .filter(|item| item.kind == "file")
                .map(|item| item.size_bytes)
                .sum(),
            revision: 0,
            record_digest: String::new(),
            submitted: false,
            retry_ready_at: None,
            effective: EffectiveJobSettings::default(),
            bottleneck_keys,
            executor: None,
        };
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let items_clone = items.clone();
        let assigned_id = self.inner.store.database().write(|tx| {
            let next_id: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(id), 0) + 1 FROM file_transfer_jobs WHERE profile_id = ?1",
                    [&self.inner.profile_id],
                    |row| row.get(0),
                )
                .map_err(map_sql_error)?;
            let assigned_id = next_id as u64;
            let mut record_clone = record.clone();
            record_clone.id = assigned_id;
            record_clone.seal();
            let json = serde_json::to_string(&record_clone).map_err(|_| {
                StorageError::InvalidRecord("transfer serialization failed".into())
            })?;
            tx.execute(
                "INSERT INTO file_transfer_jobs(id, profile_id, owner_principal, kind, destination, destination_identity, state, priority, created_at, updated_at, started_at, finished_at, record_revision, record_digest, record_json) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
                rusqlite::params![
                    record_clone.id as i64,
                    record_clone.profile_id,
                    record_clone.owner_principal,
                    record_clone.kind.code(),
                    record_clone.destination.to_string_lossy().to_string(),
                    record_clone.destination_identity,
                    record_clone.state.code(),
                    record_clone.options.priority as i64,
                    record_clone.created_at,
                    record_clone.updated_at,
                    record_clone.started_at,
                    record_clone.finished_at,
                    record_clone.revision as i64,
                    record_clone.record_digest,
                    json,
                ],
            )
            .map_err(map_sql_error)?;
            for item in &items_clone {
                let warnings = serde_json::to_string(&item.warnings).unwrap_or_else(|_| "[]".into());
                tx.execute(
                    "INSERT INTO file_transfer_items(job_id, item_id, seq, source_path, target_path, source_root, item_kind, size_bytes, state, attempts, max_attempts, next_attempt_at, error_code, error_message, stage_path, backup_path, published, source_removed, collision_decision, source_snapshot, target_snapshot, warnings_json, updated_at, recovery_phase, stage_identity, published_snapshot, cleanup_claim_path) \
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27)",
                    rusqlite::params![
                        assigned_id as i64,
                        item.item_id as i64,
                        item.seq as i64,
                        item.source_path.to_string_lossy().to_string(),
                        item.target_path.to_string_lossy().to_string(),
                        item.source_root.to_string_lossy().to_string(),
                        item.kind,
                        item.size_bytes as i64,
                        item.state.code(),
                        item.attempts as i64,
                        item.max_attempts as i64,
                        item.next_attempt_at,
                        item.error_code,
                        item.error_message,
                        item.stage_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                        item.backup_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                        item.published as i64,
                        item.source_removed as i64,
                        item.collision_decision,
                        item.source_snapshot,
                        item.target_snapshot,
                        warnings,
                        item.updated_at,
                        item.recovery_phase,
                        item.stage_identity,
                        item.published_snapshot,
                        item.cleanup_claim_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                    ],
                )
                .map_err(map_sql_error)?;
            }
            Ok(assigned_id)
        })?;
        record.id = assigned_id;
        record.seal();
        let hook_destination = record.destination.clone();
        call_planning_commit_hook_for_test(&hook_destination);
        let failure_reason = record.reason.clone();
        let mut job = self.assemble_job(record)?;
        recompute_summary(&mut job);
        if let Some((_, message)) = job_failure {
            // Surface the job-level refusal through the grouped failure list.
            let failed = FileTransferItem {
                job_id: assigned_id,
                item_id: 1,
                seq: 0,
                source_path: request.destination.clone(),
                target_path: request.destination.clone(),
                source_root: request.destination.clone(),
                kind: "job".into(),
                size_bytes: 0,
                state: TransferItemState::Failed,
                attempts: 0,
                max_attempts: 1,
                next_attempt_at: 0,
                error_code: failure_reason.clone(),
                error_message: Some(message),
                stage_path: None,
                backup_path: None,
                published: false,
                source_removed: false,
                collision_decision: None,
                source_snapshot: None,
                target_snapshot: None,
                warnings: Vec::new(),
                recovery_phase: "none".into(),
                stage_identity: None,
                published_snapshot: None,
                cleanup_claim_path: None,
                updated_at: now,
            };
            job.items.push(failed.clone());
            let _ = self.insert_extra_item(&failed);
            job.record.total_items = job.items.len() as u64;
        }
        Ok(job)
    }

    fn insert_extra_item(&self, item: &FileTransferItem) -> Result<(), TransferError> {
        let warnings = serde_json::to_string(&item.warnings).unwrap_or_else(|_| "[]".into());
        self.inner.store.database().write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO file_transfer_items(job_id, item_id, seq, source_path, target_path, source_root, item_kind, size_bytes, state, attempts, max_attempts, next_attempt_at, error_code, error_message, stage_path, backup_path, published, source_removed, collision_decision, source_snapshot, target_snapshot, warnings_json, updated_at, recovery_phase, stage_identity, published_snapshot, cleanup_claim_path) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27)",
                rusqlite::params![
                    item.job_id as i64,
                    item.item_id as i64,
                    item.seq as i64,
                    item.source_path.to_string_lossy().to_string(),
                    item.target_path.to_string_lossy().to_string(),
                    item.source_root.to_string_lossy().to_string(),
                    item.kind,
                    item.size_bytes as i64,
                    item.state.code(),
                    item.attempts as i64,
                    item.max_attempts as i64,
                    item.next_attempt_at,
                    item.error_code,
                    item.error_message,
                    item.stage_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                    item.backup_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                    item.published as i64,
                    item.source_removed as i64,
                    item.collision_decision,
                    item.source_snapshot,
                    item.target_snapshot,
                    warnings,
                    item.updated_at,
                    item.recovery_phase,
                    item.stage_identity,
                    item.published_snapshot,
                    item.cleanup_claim_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                ],
            )
            .map_err(map_sql_error)?;
            Ok(())
        })?;
        Ok(())
    }

    /// Submit a freshly created queued job to the bounded dispatcher. Planning (`create_job`)
    /// alone never starts work; this explicit submission marks the job and the dispatcher starts it
    /// when capacity and bottleneck rules allow.
    pub fn start_job(
        &self,
        auth: &RoutingAuthorization,
        id: u64,
        now: i64,
    ) -> Result<FileTransferJob, TransferError> {
        Self::require_owner(auth)?;
        let record = self.load_record(id)?.ok_or_else(|| {
            TransferError::new("transfer_job_not_found", "Transfer job was not found.")
        })?;
        if record.state != TransferJobState::Queued {
            return Err(TransferError::new(
                "transfer_state_invalid",
                "Only a queued transfer job can be started.",
            ));
        }
        if record.submitted {
            return Err(TransferError::new(
                "transfer_state_changed",
                "The transfer job was already submitted by another caller.",
            ));
        }
        if self
            .try_submit_for_dispatch(&record, now, &[TransferJobState::Queued])?
            .is_none()
        {
            return Err(TransferError::new(
                "transfer_state_changed",
                "The transfer job was started or changed by another caller.",
            ));
        }
        self.enqueue_ready(id);
        self.dispatch_try_start();
        self.load_job_internal(id)?.ok_or_else(|| {
            TransferError::new("transfer_job_not_found", "Transfer job was not found.")
        })
    }

    fn spawn_worker_from_record(
        &self,
        id: u64,
        now: i64,
        record: &FileTransferJobRecord,
    ) -> Result<(), TransferError> {
        if should_fail_worker_launch_for_test(id) {
            return Err(TransferError::new(
                "transfer_state_changed",
                "Simulated worker launch failure.",
            ));
        }
        let inner = self.inner.clone();
        let cancel = CancelToken::new();
        let stop_requested = Arc::new(AtomicBool::new(false));
        let rate_control = Arc::new(rc_core::ops::RateLimitControl::new());
        let live = Arc::new(LiveJob {
            cancel: cancel.clone(),
            stop_requested: stop_requested.clone(),
            rate_control: rate_control.clone(),
            join: Mutex::new(None),
        });
        {
            let mut map = self.inner.live.lock().unwrap_or_else(|p| p.into_inner());
            if map.contains_key(&id) {
                return Err(TransferError::new(
                    "transfer_state_changed",
                    "A live worker already exists for this transfer job.",
                ));
            }
            map.insert(id, live.clone());
        }
        self.inner
            .metrics
            .worker_starts
            .fetch_add(1, Ordering::Relaxed);
        emit_transfer_event_for_test("worker_start", id);
        let thread_cancel = cancel.clone();
        let thread_stop = stop_requested.clone();
        let thread_rate = rate_control.clone();
        let inner_for_thread = inner.clone();
        let live_for_thread = live.clone();
        let _ = record;
        let handle = std::thread::spawn(move || {
            worker_entry(
                inner_for_thread.clone(),
                id,
                thread_cancel,
                thread_stop,
                thread_rate,
                now,
            );
            let service = FileTransferService {
                inner: inner_for_thread.clone(),
            };
            let crashed = inner_for_thread.crashed.load(Ordering::SeqCst);
            let instance_id = inner_for_thread.instance_id.clone();
            let mut enqueue = false;
            if let Ok(Some(snapshot)) = service.load_record(id) {
                let our_lease = snapshot
                    .executor
                    .as_ref()
                    .is_some_and(|lease| lease.instance_id == instance_id);
                if crashed {
                    // Simulated interruption leaves persisted state as-is at the crash point;
                    // wrapper cleanup only releases executor ownership like a dead process would.
                    if our_lease {
                        let _ = service.edit_record_with_retry(id, |record| {
                            if record
                                .executor
                                .as_ref()
                                .is_some_and(|lease| lease.instance_id == instance_id)
                            {
                                record.executor = None;
                                record.updated_at = runtime_now_secs();
                                Ok(true)
                            } else {
                                Ok(false)
                            }
                        });
                    }
                } else if snapshot.submitted && snapshot.state == TransferJobState::Queued {
                    // Safe-boundary yield or retry wait: the dispatcher still owns the job.
                    enqueue = true;
                } else if our_lease {
                    let _ = service.edit_record_with_retry(id, |record| {
                        if record
                            .executor
                            .as_ref()
                            .is_some_and(|lease| lease.instance_id == instance_id)
                        {
                            record.executor = None;
                            record.updated_at = runtime_now_secs();
                            Ok(true)
                        } else {
                            Ok(false)
                        }
                    });
                }
            }
            {
                let mut dispatch = inner_for_thread
                    .dispatch
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                dispatch.running.remove(&id);
            }
            let mut map = inner_for_thread
                .live
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(current) = map.get(&id)
                && Arc::ptr_eq(current, &live_for_thread)
            {
                map.remove(&id);
            }
            drop(map);
            // Emit exit before dispatching the next job so concurrency observers see the slot
            // released before a successor's worker_start event.
            emit_transfer_event_for_test("worker_exit", id);
            service.notify_completion();
            if enqueue {
                service.enqueue_ready(id);
                service.dispatch_try_start();
            } else if !crashed {
                service.dispatch_try_start();
            }
        });
        if let Ok(mut guard) = live.join.lock() {
            *guard = Some(handle);
        }
        Ok(())
    }

    fn validate_resume(
        &self,
        record: &FileTransferJobRecord,
        now: i64,
    ) -> Result<Vec<FileTransferItem>, TransferError> {
        let mut items = self.load_items(record.id)?;
        let destination_meta = std::fs::symlink_metadata(&record.destination);
        let destination_ok = destination_meta
            .as_ref()
            .is_ok_and(|md| md.is_dir() && !md.file_type().is_symlink());
        let current_volume = if destination_ok {
            destination_identity(&record.destination)
        } else {
            String::new()
        };
        if !destination_ok || current_volume.is_empty() {
            return Err(TransferError::new(
                "destination_changed",
                "Destination is missing or is not a directory; refusing to write into a bare path.",
            ));
        }
        if !record.destination_identity.is_empty() && current_volume != record.destination_identity
        {
            return Err(TransferError::new(
                "destination_changed",
                "The filesystem at the destination path changed identity; refusing to resume.",
            ));
        }
        if let Some(order_id) = &record.options.order_id {
            let Some(root) = &self.inner.orders_root else {
                return Err(TransferError::new(
                    "order_scope_unavailable",
                    "The Order scope for this job is unavailable.",
                ));
            };
            let orders = OrderService::new(self.inner.store.clone(), root.clone());
            let detail = orders
                .get_order(&OrderActor::owner(), order_id)
                .map_err(|_| {
                    TransferError::new(
                        "order_not_found",
                        "The Order this transfer belongs to no longer exists.",
                    )
                })?;
            if let Some(expected) = record.options.assignment_revision
                && detail.order.current_assignment_revision != expected
            {
                return Err(TransferError::new(
                    "order_assignment_revision_stale",
                    "The Order assignment changed; explicit review is required before resuming.",
                ));
            }
        }
        let now2 = now;
        for item in &mut items {
            if item.cleanup_claim_path.is_some() {
                reconcile_cleanup_claim(item, now2);
                self.persist_item(item)?;
                if item.state == TransferItemState::Failed {
                    continue;
                }
            }
            if matches!(
                item.state,
                TransferItemState::Running | TransferItemState::Published
            ) || (matches!(
                item.state,
                TransferItemState::Failed | TransferItemState::Queued
            ) && item.recovery_phase != "none")
            {
                recover_item_state(record, item, now2);
                self.persist_item(item)?;
            }
            match item.state {
                TransferItemState::Running => {
                    clean_owned_temps(item);
                    item.state = TransferItemState::Queued;
                    item.published = false;
                    item.updated_at = now2;
                    self.persist_item(item)?;
                }
                TransferItemState::Queued => {
                    if let Some(stored) = &item.source_snapshot {
                        if item.kind == "dir" && item.source_path == item.source_root {
                            let current = ops::tree_fingerprint(&item.source_path)
                                .map(|fingerprint| {
                                    serde_json::to_string(&fingerprint).unwrap_or_default()
                                })
                                .unwrap_or_default();
                            if current != *stored {
                                item.state = TransferItemState::Failed;
                                item.error_code = Some("source_changed".into());
                                item.error_message = Some(
                                    "Source tree changed while paused; explicit retry required."
                                        .into(),
                                );
                                item.updated_at = now2;
                                self.persist_item(item)?;
                            }
                        } else if let Ok(snapshot) = serde_json::from_str::<PathSnapshot>(stored) {
                            let current = snapshot_path(&item.source_path);
                            if current != snapshot {
                                item.state = TransferItemState::Failed;
                                item.error_code = Some("source_changed".into());
                                item.error_message = Some(
                                    "Source changed while paused; explicit retry required.".into(),
                                );
                                item.updated_at = now2;
                                self.persist_item(item)?;
                            }
                        }
                    }
                }
                TransferItemState::Published => {
                    // Recovery is handled by the worker, which verifies both sides.
                }
                _ => {}
            }
        }
        Ok(items)
    }

    /// Resume a paused/interrupted/partial job after revalidating destination, Order revision and
    /// source snapshots. Uncertain items become explicit exceptions instead of blind replay. The
    /// job is submitted to the bounded dispatcher rather than spawning an unbounded worker.
    pub fn resume_job(
        &self,
        auth: &RoutingAuthorization,
        id: u64,
        now: i64,
    ) -> Result<FileTransferJob, TransferError> {
        Self::require_owner(auth)?;
        let record = self.load_record(id)?.ok_or_else(|| {
            TransferError::new("transfer_job_not_found", "Transfer job was not found.")
        })?;
        if !matches!(
            record.state,
            TransferJobState::Paused | TransferJobState::Partial | TransferJobState::Stopped
        ) {
            return Err(TransferError::new(
                "transfer_state_invalid",
                "Only a paused, interrupted or partial job can be resumed.",
            ));
        }
        if let Err(error) = self.validate_resume(&record, now) {
            let mut record = record;
            record.state = TransferJobState::Paused;
            record.submitted = false;
            record.reason = Some(error.code().to_string());
            record.updated_at = now;
            let _ = self.save_record(&mut record);
            return Err(error);
        }
        let latest = self.load_record(id)?.ok_or_else(|| {
            TransferError::new("transfer_job_not_found", "Transfer job was not found.")
        })?;
        if self
            .try_submit_for_dispatch(
                &latest,
                now,
                &[
                    TransferJobState::Paused,
                    TransferJobState::Partial,
                    TransferJobState::Stopped,
                ],
            )?
            .is_none()
        {
            return Err(TransferError::new(
                "transfer_state_changed",
                "The transfer job was resumed or changed by another caller.",
            ));
        }
        self.enqueue_ready(id);
        self.dispatch_try_start();
        self.load_job_internal(id)?.ok_or_else(|| {
            TransferError::new("transfer_job_not_found", "Transfer job was not found.")
        })
    }

    pub fn pause_job(
        &self,
        auth: &RoutingAuthorization,
        id: u64,
        now: i64,
    ) -> Result<(), TransferError> {
        Self::require_owner(auth)?;
        self.edit_record_with_retry(id, |record| {
            if matches!(
                record.state,
                TransferJobState::Paused
                    | TransferJobState::Stopping
                    | TransferJobState::Stopped
                    | TransferJobState::Completed
                    | TransferJobState::Failed
            ) {
                return Err(TransferError::new(
                    "transfer_state_invalid",
                    "The transfer job cannot be paused in its current state.",
                ));
            }
            record.state = TransferJobState::Paused;
            record.submitted = false;
            record.reason = Some("paused".into());
            record.retry_ready_at = None;
            record.updated_at = now;
            Ok(true)
        })?;
        self.remove_ready_state(id);
        let map = self.inner.live.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(live) = map.get(&id) {
            live.cancel.pause();
        }
        Ok(())
    }

    /// Request cancellation. The persisted state becomes `Stopping` first; only the worker's
    /// observed exit changes it to `Stopped`. A denied or stale request never signals a worker.
    pub fn request_stop(
        &self,
        auth: &RoutingAuthorization,
        id: u64,
        now: i64,
    ) -> Result<(), TransferError> {
        Self::require_owner(auth)?;
        let latest = self.edit_record_with_retry(id, |record| {
            if record.state.is_terminal() || record.state == TransferJobState::Stopping {
                return Err(TransferError::new(
                    "transfer_state_invalid",
                    "The transfer job is already stopping or finished.",
                ));
            }
            record.state = TransferJobState::Stopping;
            record.submitted = false;
            record.reason = Some("stop_requested".into());
            record.retry_ready_at = None;
            record.updated_at = now;
            Ok(true)
        })?;
        self.remove_ready_state(id);
        let map = self.inner.live.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(live) = map.get(&id) {
            live.stop_requested.store(true, Ordering::SeqCst);
            live.cancel.cancel();
        } else {
            drop(map);
            let _ = self.edit_record_with_retry(id, |record| {
                if record.state.is_terminal() {
                    return Ok(false);
                }
                record.state = TransferJobState::Stopped;
                record.submitted = false;
                record.reason = Some("stopped".into());
                record.finished_at = Some(now);
                record.updated_at = now;
                Ok(true)
            })?;
            let _ = latest;
        }
        Ok(())
    }

    pub fn set_priority(
        &self,
        auth: &RoutingAuthorization,
        id: u64,
        priority: u8,
        now: i64,
    ) -> Result<(), TransferError> {
        Self::require_owner(auth)?;
        self.edit_record_with_retry(id, |record| {
            record.options.priority = priority.min(MAX_PRIORITY);
            record.updated_at = now;
            Ok(true)
        })?;
        // Re-evaluate queued jobs immediately; a running job applies the edit at its next verified
        // file boundary (never inside publication, rollback or source cleanup).
        self.dispatch_try_start();
        Ok(())
    }

    pub fn set_rate_limit(
        &self,
        auth: &RoutingAuthorization,
        id: u64,
        rate_limit_bytes_per_sec: Option<u64>,
        now: i64,
    ) -> Result<(), TransferError> {
        Self::require_owner(auth)?;
        let requested = rate_limit_bytes_per_sec.filter(|limit| *limit > 0);
        for _ in 0..32 {
            let mut record = self.load_record(id)?.ok_or_else(|| {
                TransferError::new("transfer_job_not_found", "Transfer job was not found.")
            })?;
            let expected = record.revision;
            let live_control = self
                .inner
                .live
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&id)
                .map(|live| live.rate_control.clone());
            record.options.rate_limit_bytes_per_sec = requested;
            if let Some(control) = &live_control {
                // Apply to the running pacer immediately; effective settings reflect the applied
                // limit. The pacer observes the new value within one chunk plus its 20 ms wake.
                control.set_limit(requested);
                record.effective.apply_rate(requested);
            }
            record.updated_at = now;
            match self.save_record_expecting(&mut record, expected) {
                Ok(()) => return Ok(()),
                Err(error) if error.code() == "transfer_revision_conflict" => continue,
                Err(error) => return Err(error),
            }
        }
        Err(TransferError::new(
            "transfer_revision_conflict",
            "The transfer job changed concurrently; the rate edit could not be applied.",
        ))
    }

    /// Apply one explicit bulk action to a reviewed exception group. Successful items are never
    /// re-run.
    pub fn bulk_action(
        &self,
        auth: &RoutingAuthorization,
        id: u64,
        action: TransferBulkAction,
        now: i64,
    ) -> Result<FileTransferJob, TransferError> {
        Self::require_owner(auth)?;
        let mut record = self.load_record(id)?.ok_or_else(|| {
            TransferError::new("transfer_job_not_found", "Transfer job was not found.")
        })?;
        let items = self.load_items(id)?;
        let mut changed = false;
        let mut next_item_id = items.iter().map(|item| item.item_id).max().unwrap_or(0) + 1;
        let mut next_seq = items.iter().map(|item| item.seq).max().unwrap_or(0) + 1;
        let mut replan_additions: Vec<FileTransferItem> = Vec::new();
        for mut item in items {
            if item.state != TransferItemState::Failed {
                continue;
            }
            match action {
                TransferBulkAction::RetryFailed => {
                    if item.error_code.as_deref() == Some("directory_read_error") {
                        let root = item.source_root.clone();
                        let mut planned = Vec::new();
                        plan_walk(
                            &root,
                            &item.source_path,
                            &item.target_path,
                            &record.options,
                            &mut planned,
                            id,
                            now,
                            false,
                            &CancelToken::new(),
                        )
                        .ok();
                        let still_unreadable = planned.len() == 1
                            && planned[0].state == TransferItemState::Failed
                            && planned[0].error_code.as_deref() == Some("directory_read_error");
                        if still_unreadable {
                            continue;
                        }
                        item.kind = "dir".into();
                        if let Some(first) = planned.first() {
                            item.collision_decision = first.collision_decision.clone();
                        }
                        for mut child in planned.into_iter().skip(1) {
                            child.item_id = next_item_id;
                            child.seq = next_seq;
                            next_item_id += 1;
                            next_seq += 1;
                            replan_additions.push(child);
                        }
                    }
                    if let Some(stored) = &item.source_snapshot
                        && item.kind != "dir"
                        && let Ok(snapshot) = serde_json::from_str::<PathSnapshot>(stored)
                    {
                        let current = snapshot_path(&item.source_path);
                        if current.exists && current.kind == snapshot.kind {
                            item.source_snapshot =
                                Some(serde_json::to_string(&current).unwrap_or_default());
                        }
                    }
                    if item.published {
                        item.state = TransferItemState::Published;
                    } else {
                        item.state = TransferItemState::Queued;
                    }
                    item.attempts = 0;
                    item.next_attempt_at = 0;
                    item.error_code = None;
                    item.error_message = None;
                    item.updated_at = now;
                    self.persist_item(&item)?;
                    changed = true;
                }
                TransferBulkAction::SkipFailed => {
                    item.state = TransferItemState::Skipped;
                    item.error_code = None;
                    item.error_message = None;
                    item.updated_at = now;
                    self.persist_item(&item)?;
                    changed = true;
                }
                TransferBulkAction::RenameFailed => {
                    if item.kind == "file" || item.kind == "symlink" {
                        let renamed = ops::unique_name(&item.target_path);
                        item.target_path = renamed;
                        item.collision_decision = Some("rename".into());
                        item.target_snapshot = None;
                        item.error_code = None;
                        item.error_message = None;
                        item.state = TransferItemState::Queued;
                        item.attempts = 0;
                        item.next_attempt_at = 0;
                        item.updated_at = now;
                        self.persist_item(&item)?;
                        changed = true;
                    }
                }
                TransferBulkAction::ApproveReplacements => {
                    if item.collision_decision.as_deref() == Some("replace")
                        || matches!(
                            item.error_code.as_deref(),
                            Some("target_changed") | Some("collision_changed")
                        )
                    {
                        item.collision_decision = Some("replace".into());
                        item.target_snapshot = Some(
                            serde_json::to_string(&snapshot_path(&item.target_path))
                                .unwrap_or_default(),
                        );
                        item.error_code = None;
                        item.error_message = None;
                        item.state = TransferItemState::Queued;
                        item.attempts = 0;
                        item.next_attempt_at = 0;
                        item.updated_at = now;
                        self.persist_item(&item)?;
                        changed = true;
                    }
                }
            }
        }
        for child in &replan_additions {
            self.insert_item(child)?;
        }
        if changed {
            record.state = TransferJobState::Paused;
            record.reason = Some("bulk_action_review".into());
            record.updated_at = now;
            self.save_record(&mut record)?;
        }
        self.load_job_internal(id)?.ok_or_else(|| {
            TransferError::new("transfer_job_not_found", "Transfer job was not found.")
        })
    }

    /// Wait for a job worker to finish. Used by tests and by synchronous API/CLI callers.
    ///
    /// The deadline is checked between polls; joining a worker handle only happens after it has
    /// finished, so a long-running/queued job never blocks past the deadline. A timeout returns
    /// the current snapshot (callers can inspect the job by id); it never proves failure or
    /// cancellation.
    fn notify_completion(&self) {
        let mut epoch = self
            .inner
            .completion_epoch
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        *epoch = epoch.wrapping_add(1);
        self.inner.completion_cv.notify_all();
    }

    fn load_wait_state(&self, id: u64) -> Result<Option<(TransferJobState, bool)>, TransferError> {
        let row: Option<(String, i64)> = self.inner.store.database().read(|conn| {
            conn.query_row(
                "SELECT state, COALESCE(json_extract(record_json, '$.submitted'), 0) FROM file_transfer_jobs WHERE id = ?1 AND profile_id = ?2",
                rusqlite::params![id as i64, self.inner.profile_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(map_sql_error)
        })?;
        let Some((state, submitted)) = row else {
            return Ok(None);
        };
        let state = match state.as_str() {
            "queued" => TransferJobState::Queued,
            "running" => TransferJobState::Running,
            "paused" => TransferJobState::Paused,
            "stopping" => TransferJobState::Stopping,
            "stopped" => TransferJobState::Stopped,
            "partial" => TransferJobState::Partial,
            "completed" => TransferJobState::Completed,
            "failed" => TransferJobState::Failed,
            _ => {
                return Err(TransferError::new(
                    "transfer_storage_corrupt",
                    "Stored transfer job state is invalid.",
                ));
            }
        };
        Ok(Some((state, submitted != 0)))
    }

    pub fn wait_for_job(&self, id: u64) -> Result<FileTransferJob, TransferError> {
        match self.wait_for_job_timeout(id, std::time::Duration::from_secs(120))? {
            TransferWaitOutcome::Finished(job) => Ok(job),
            TransferWaitOutcome::TimedOut { job, .. } => Ok(job),
        }
    }

    /// Deadline-aware wait. `TimedOut` still leaves the job discoverable and runnable by id.
    pub fn wait_for_job_timeout(
        &self,
        id: u64,
        timeout: std::time::Duration,
    ) -> Result<TransferWaitOutcome, TransferError> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let observed_epoch = *self
                .inner
                .completion_epoch
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let live = {
                let map = self.inner.live.lock().unwrap_or_else(|p| p.into_inner());
                map.get(&id).cloned()
            };
            if let Some(live) = live {
                let finished_handle = {
                    let mut guard = live.join.lock().unwrap_or_else(|p| p.into_inner());
                    let ready = guard.as_ref().is_some_and(|handle| handle.is_finished());
                    if ready { guard.take() } else { None }
                };
                if let Some(handle) = finished_handle {
                    let _ = handle.join();
                }
            }
            self.inner
                .metrics
                .wait_poll_reads
                .fetch_add(1, Ordering::Relaxed);
            let Some((state, submitted)) = self.load_wait_state(id)? else {
                return Err(TransferError::new(
                    "transfer_job_not_found",
                    "Transfer job was not found.",
                ));
            };
            let has_live = self
                .inner
                .live
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains_key(&id);
            let crashed = self.inner.crashed.load(Ordering::SeqCst);
            let finished = if crashed {
                !has_live
            } else if !has_live {
                state.is_terminal()
                    || state == TransferJobState::Paused
                    || (state == TransferJobState::Queued && !submitted)
            } else {
                false
            };
            if finished {
                let job = self.load_job_internal(id)?.ok_or_else(|| {
                    TransferError::new("transfer_job_not_found", "Transfer job was not found.")
                })?;
                return Ok(TransferWaitOutcome::Finished(job));
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                let job = self.load_job_internal(id)?.ok_or_else(|| {
                    TransferError::new("transfer_job_not_found", "Transfer job was not found.")
                })?;
                let still_active = has_live
                    || matches!(
                        state,
                        TransferJobState::Running | TransferJobState::Stopping
                    )
                    || (state == TransferJobState::Queued && submitted);
                return Ok(TransferWaitOutcome::TimedOut { job, still_active });
            }
            // In-process completions notify the condvar immediately; another service instance
            // has no in-process notification, so bound the wait to a short cross-instance poll.
            let wait_for = (deadline - now).min(std::time::Duration::from_millis(50));
            let guard = self
                .inner
                .completion_epoch
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if *guard == observed_epoch {
                let _ = self
                    .inner
                    .completion_cv
                    .wait_timeout(guard, wait_for)
                    .unwrap_or_else(|p| p.into_inner());
            }
        }
    }

    #[doc(hidden)]
    pub fn set_fault_for_test(
        &self,
        auth: &RoutingAuthorization,
        id: u64,
        fault: Option<TransferFault>,
        now: i64,
    ) -> Result<(), TransferError> {
        Self::require_owner(auth)?;
        let mut record = self.load_record(id)?.ok_or_else(|| {
            TransferError::new("transfer_job_not_found", "Transfer job was not found.")
        })?;
        record.options.fault = fault;
        record.updated_at = now;
        self.save_record(&mut record)
    }

    #[doc(hidden)]
    pub fn simulate_crash_for_test(&self) {
        self.inner.crashed.store(true, Ordering::SeqCst);
        let live: Vec<Arc<LiveJob>> = self
            .inner
            .live
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect();
        for job in &live {
            job.cancel.cancel();
        }
        for job in live {
            if let Ok(mut guard) = job.join.lock()
                && let Some(handle) = guard.take()
            {
                let _ = handle.join();
            }
        }
        self.inner
            .live
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    /// Reset doc-hidden transfer operational counters.
    #[doc(hidden)]
    pub fn reset_metrics_for_test(&self) {
        self.inner.store.database().reset_metrics_for_test();
        self.inner
            .metrics
            .job_records_decoded
            .store(0, Ordering::Relaxed);
        self.inner
            .metrics
            .item_rows_decoded
            .store(0, Ordering::Relaxed);
        self.inner.metrics.item_loads.store(0, Ordering::Relaxed);
        self.inner
            .metrics
            .full_job_loads
            .store(0, Ordering::Relaxed);
        self.inner.metrics.worker_starts.store(0, Ordering::Relaxed);
        self.inner.metrics.yields.store(0, Ordering::Relaxed);
        self.inner
            .metrics
            .boundary_checks
            .store(0, Ordering::Relaxed);
        self.inner
            .metrics
            .job_list_calls
            .store(0, Ordering::Relaxed);
        self.inner
            .metrics
            .job_summary_loads
            .store(0, Ordering::Relaxed);
        self.inner
            .metrics
            .wait_poll_reads
            .store(0, Ordering::Relaxed);
    }

    /// Snapshot doc-hidden transfer operational counters plus the shared SQLite counters.
    #[doc(hidden)]
    pub fn metrics_for_test(&self) -> TransferOperationMetrics {
        let m = &self.inner.metrics;
        TransferOperationMetrics {
            db: self.inner.store.database().metrics_for_test(),
            job_records_decoded: m.job_records_decoded.load(Ordering::Relaxed),
            item_rows_decoded: m.item_rows_decoded.load(Ordering::Relaxed),
            item_loads: m.item_loads.load(Ordering::Relaxed),
            full_job_loads: m.full_job_loads.load(Ordering::Relaxed),
            worker_starts: m.worker_starts.load(Ordering::Relaxed),
            yields: m.yields.load(Ordering::Relaxed),
            boundary_checks: m.boundary_checks.load(Ordering::Relaxed),
            job_list_calls: m.job_list_calls.load(Ordering::Relaxed),
            job_summary_loads: m.job_summary_loads.load(Ordering::Relaxed),
            wait_poll_reads: m.wait_poll_reads.load(Ordering::Relaxed),
        }
    }

    pub fn live_progress(&self, id: u64) -> Option<(f32, String)> {
        let job = self.load_job_internal(id).ok().flatten()?;
        let progress = self
            .inner
            .progress
            .lock()
            .ok()
            .and_then(|map| map.get(&id).cloned())
            .unwrap_or_default();
        let fraction = if job.record.total_bytes > 0 {
            (progress.bytes_done as f32 / job.record.total_bytes as f32).clamp(0.0, 1.0)
        } else {
            job.fraction()
        };
        let current = if progress.current_file.is_empty() {
            job.current_file()
        } else {
            progress.current_file
        };
        Some((fraction, current))
    }
}

fn recompute_summary(job: &mut FileTransferJob) {
    let mut bytes_done = 0u64;
    let mut succeeded = 0u64;
    let mut skipped = 0u64;
    let mut failed = 0u64;
    let mut not_run = 0u64;
    for item in &job.items {
        match item.state {
            TransferItemState::Succeeded => {
                succeeded += 1;
                if item.kind == "file" {
                    bytes_done += item.size_bytes;
                }
            }
            TransferItemState::Skipped => skipped += 1,
            TransferItemState::Failed => failed += 1,
            TransferItemState::NotRun => not_run += 1,
            TransferItemState::Published => {
                if item.kind == "file" {
                    bytes_done += item.size_bytes;
                }
            }
            TransferItemState::Queued | TransferItemState::Running => {}
        }
    }
    job.bytes_done = bytes_done;
    job.succeeded_items = succeeded;
    job.skipped_items = skipped;
    job.failed_items = failed;
    job.not_run_items = not_run;
}

#[allow(clippy::too_many_arguments)]
fn plan_source(
    source: &Path,
    destination: &Path,
    options: &TransferJobOptions,
    items: &mut Vec<FileTransferItem>,
    job_id: u64,
    now: i64,
    cancel: &CancelToken,
) -> CoreResult<()> {
    cancel.check()?;
    maybe_delay_planning(source, cancel)?;
    let root_name = match source.file_name() {
        Some(name) => name.to_owned(),
        None => {
            push_plan_failure(
                items,
                job_id,
                now,
                source,
                destination.to_path_buf(),
                source,
                "invalid_source",
                "Source has no file name.",
            );
            return Ok(());
        }
    };
    let target = destination.join(root_name);
    plan_walk(
        source, source, &target, options, items, job_id, now, true, cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn plan_walk(
    root: &Path,
    source: &Path,
    target: &Path,
    options: &TransferJobOptions,
    items: &mut Vec<FileTransferItem>,
    job_id: u64,
    now: i64,
    is_root: bool,
    cancel: &CancelToken,
) -> CoreResult<()> {
    cancel.check()?;
    let md = match std::fs::symlink_metadata(source) {
        Ok(md) => md,
        Err(error) => {
            let code = if error.kind() == std::io::ErrorKind::NotFound {
                "source_missing"
            } else if error.kind() == std::io::ErrorKind::PermissionDenied {
                "permission_denied"
            } else {
                "source_unavailable"
            };
            push_plan_failure(
                items,
                job_id,
                now,
                source,
                target.to_path_buf(),
                root,
                code,
                &error.to_string(),
            );
            return Ok(());
        }
    };
    let ft = md.file_type();
    if ft.is_symlink() && !options.keep_symlinks {
        // Follow the link as a regular file/directory copy.
        let followed = std::fs::metadata(source);
        match followed {
            Ok(followed_md) if followed_md.is_dir() => {
                plan_directory(
                    root,
                    source,
                    target,
                    options,
                    items,
                    job_id,
                    now,
                    is_root,
                    &followed_md,
                    cancel,
                )?;
            }
            Ok(_) => {
                plan_file(root, source, target, options, items, job_id, now, md.len());
            }
            Err(error) => push_plan_failure(
                items,
                job_id,
                now,
                source,
                target.to_path_buf(),
                root,
                "source_unavailable",
                &error.to_string(),
            ),
        }
        return Ok(());
    }
    if ft.is_dir() {
        plan_directory(
            root, source, target, options, items, job_id, now, is_root, &md, cancel,
        )?;
    } else if ft.is_symlink() {
        plan_symlink(root, source, target, options, items, job_id, now, &md);
    } else if ft.is_file() {
        plan_file(root, source, target, options, items, job_id, now, md.len());
    } else {
        push_plan_failure(
            items,
            job_id,
            now,
            source,
            target.to_path_buf(),
            root,
            "unsupported",
            "Special files cannot be copied.",
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn plan_directory(
    root: &Path,
    source: &Path,
    target: &Path,
    options: &TransferJobOptions,
    items: &mut Vec<FileTransferItem>,
    job_id: u64,
    now: i64,
    is_root: bool,
    md: &std::fs::Metadata,
    cancel: &CancelToken,
) -> CoreResult<()> {
    cancel.check()?;
    let fingerprint = if is_root {
        match ops::tree_fingerprint(source) {
            Ok(fingerprint) => Some(serde_json::to_string(&fingerprint).unwrap_or_default()),
            Err(error) => {
                push_plan_failure(
                    items,
                    job_id,
                    now,
                    source,
                    target.to_path_buf(),
                    root,
                    "directory_read_error",
                    &error.to_string(),
                );
                mark_last_item_dir(items);
                return Ok(());
            }
        }
    } else {
        None
    };
    cancel.check()?;
    if !is_root && options.fault == Some(TransferFault::DirectoryReadError) {
        push_plan_failure(
            items,
            job_id,
            now,
            source,
            target.to_path_buf(),
            root,
            "directory_read_error",
            "injected directory enumeration failure",
        );
        mark_last_item_dir(items);
        return Ok(());
    }
    let target_exists = std::fs::symlink_metadata(target).is_ok();
    let target_is_dir = std::fs::symlink_metadata(target).is_ok_and(|m| m.is_dir());
    let (state, decision, code, message) = if !target_exists {
        (TransferItemState::Queued, Some("create"), None, None)
    } else if target_is_dir {
        (TransferItemState::Queued, Some("merge"), None, None)
    } else if matches!(options.overwrite, OverwriteMode::Overwrite) {
        (TransferItemState::Queued, Some("replace_dir"), None, None)
    } else if matches!(options.overwrite, OverwriteMode::Skip) {
        (TransferItemState::Skipped, Some("skip"), None, None)
    } else {
        (
            TransferItemState::Failed,
            Some("stop"),
            Some("destination_exists"),
            Some("Destination exists and is not a directory.".to_string()),
        )
    };
    items.push(FileTransferItem {
        job_id,
        item_id: items.len() as u64 + 1,
        seq: items.len() as u32,
        source_path: source.to_path_buf(),
        target_path: target.to_path_buf(),
        source_root: root.to_path_buf(),
        kind: "dir".into(),
        size_bytes: 0,
        state,
        attempts: 0,
        max_attempts: options.max_attempts.max(1),
        next_attempt_at: 0,
        error_code: code.map(str::to_string),
        error_message: message,
        stage_path: None,
        backup_path: None,
        published: false,
        source_removed: false,
        collision_decision: decision.map(str::to_string),
        source_snapshot: fingerprint,
        target_snapshot: None,
        warnings: Vec::new(),
        recovery_phase: "none".into(),
        stage_identity: None,
        published_snapshot: None,
        cleanup_claim_path: None,
        updated_at: now,
    });
    let _ = md;
    if matches!(
        state,
        TransferItemState::Skipped | TransferItemState::Failed
    ) {
        return Ok(());
    }
    cancel.check()?;
    match std::fs::read_dir(source) {
        Ok(rd) => {
            for item in rd {
                cancel.check()?;
                call_planning_entry_hook_for_test(source);
                cancel.check()?;
                match item {
                    Ok(entry) => {
                        let child_source = entry.path();
                        let child_target = target.join(entry.file_name());
                        plan_walk(
                            root,
                            &child_source,
                            &child_target,
                            options,
                            items,
                            job_id,
                            now,
                            false,
                            cancel,
                        )?;
                    }
                    Err(error) => {
                        push_plan_failure(
                            items,
                            job_id,
                            now,
                            source,
                            target.to_path_buf(),
                            root,
                            "directory_read_error",
                            &error.to_string(),
                        );
                        mark_last_item_dir(items);
                    }
                }
            }
        }
        Err(error) => {
            push_plan_failure(
                items,
                job_id,
                now,
                source,
                target.to_path_buf(),
                root,
                "directory_read_error",
                &error.to_string(),
            );
            mark_last_item_dir(items);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn plan_file(
    root: &Path,
    source: &Path,
    target: &Path,
    options: &TransferJobOptions,
    items: &mut Vec<FileTransferItem>,
    job_id: u64,
    now: i64,
    size: u64,
) {
    let snapshot = serde_json::to_string(&snapshot_path(source)).unwrap_or_default();
    let (state, final_target, decision, target_snapshot, code, message) =
        resolve_collision(source, target, options);
    items.push(FileTransferItem {
        job_id,
        item_id: items.len() as u64 + 1,
        seq: items.len() as u32,
        source_path: source.to_path_buf(),
        target_path: final_target,
        source_root: root.to_path_buf(),
        kind: "file".into(),
        size_bytes: size,
        state,
        attempts: 0,
        max_attempts: options.max_attempts.max(1),
        next_attempt_at: 0,
        error_code: code.map(str::to_string),
        error_message: message,
        stage_path: None,
        backup_path: None,
        published: false,
        source_removed: false,
        collision_decision: Some(decision.to_string()),
        source_snapshot: Some(snapshot),
        target_snapshot,
        warnings: Vec::new(),
        recovery_phase: "none".into(),
        stage_identity: None,
        published_snapshot: None,
        cleanup_claim_path: None,
        updated_at: now,
    });
}

#[allow(clippy::too_many_arguments)]
fn plan_symlink(
    root: &Path,
    source: &Path,
    target: &Path,
    options: &TransferJobOptions,
    items: &mut Vec<FileTransferItem>,
    job_id: u64,
    now: i64,
    md: &std::fs::Metadata,
) {
    let snapshot = serde_json::to_string(&snapshot_path(source)).unwrap_or_default();
    let (state, final_target, decision, target_snapshot, code, message) =
        resolve_collision(source, target, options);
    items.push(FileTransferItem {
        job_id,
        item_id: items.len() as u64 + 1,
        seq: items.len() as u32,
        source_path: source.to_path_buf(),
        target_path: final_target,
        source_root: root.to_path_buf(),
        kind: "symlink".into(),
        size_bytes: md.len(),
        state,
        attempts: 0,
        max_attempts: options.max_attempts.max(1),
        next_attempt_at: 0,
        error_code: code.map(str::to_string),
        error_message: message,
        stage_path: None,
        backup_path: None,
        published: false,
        source_removed: false,
        collision_decision: Some(decision.to_string()),
        source_snapshot: Some(snapshot),
        target_snapshot,
        warnings: Vec::new(),
        recovery_phase: "none".into(),
        stage_identity: None,
        published_snapshot: None,
        cleanup_claim_path: None,
        updated_at: now,
    });
}

type CollisionPlan = (
    TransferItemState,
    PathBuf,
    &'static str,
    Option<String>,
    Option<&'static str>,
    Option<String>,
);

fn resolve_collision(source: &Path, target: &Path, options: &TransferJobOptions) -> CollisionPlan {
    if !std::fs::symlink_metadata(target).is_ok() {
        return (
            TransferItemState::Queued,
            target.to_path_buf(),
            "create",
            None,
            None,
            None,
        );
    }
    if ops::same_file(source, target) {
        return (
            TransferItemState::Failed,
            target.to_path_buf(),
            "stop",
            None,
            Some("same_file"),
            Some("Source and destination are the same file.".into()),
        );
    }
    match options.overwrite {
        OverwriteMode::Fail => (
            TransferItemState::Failed,
            target.to_path_buf(),
            "stop",
            None,
            Some("destination_exists"),
            Some("Destination exists; stop-on-error mode left it untouched.".into()),
        ),
        OverwriteMode::Skip => (
            TransferItemState::Skipped,
            target.to_path_buf(),
            "skip",
            None,
            None,
            None,
        ),
        OverwriteMode::Rename => {
            let renamed = ops::unique_name(target);
            (
                TransferItemState::Queued,
                renamed,
                "rename",
                None,
                None,
                None,
            )
        }
        OverwriteMode::Overwrite => (
            TransferItemState::Queued,
            target.to_path_buf(),
            "replace",
            Some(serde_json::to_string(&snapshot_path(target)).unwrap_or_default()),
            None,
            None,
        ),
        OverwriteMode::Append => (
            TransferItemState::Queued,
            target.to_path_buf(),
            "append",
            Some(serde_json::to_string(&snapshot_path(target)).unwrap_or_default()),
            None,
            None,
        ),
    }
}

fn mark_last_item_dir(items: &mut [FileTransferItem]) {
    if let Some(last) = items.last_mut() {
        last.kind = "dir".into();
    }
}

#[allow(clippy::too_many_arguments)]
fn push_plan_failure(
    items: &mut Vec<FileTransferItem>,
    job_id: u64,
    now: i64,
    source: &Path,
    target: PathBuf,
    root: &Path,
    code: &str,
    message: &str,
) {
    items.push(FileTransferItem {
        job_id,
        item_id: items.len() as u64 + 1,
        seq: items.len() as u32,
        source_path: source.to_path_buf(),
        target_path: target,
        source_root: root.to_path_buf(),
        kind: "scan".into(),
        size_bytes: 0,
        state: TransferItemState::Failed,
        attempts: 0,
        max_attempts: 1,
        next_attempt_at: 0,
        error_code: Some(code.into()),
        error_message: Some(message.into()),
        stage_path: None,
        backup_path: None,
        published: false,
        source_removed: false,
        collision_decision: Some("stop".into()),
        source_snapshot: None,
        target_snapshot: None,
        warnings: Vec::new(),
        recovery_phase: "none".into(),
        stage_identity: None,
        published_snapshot: None,
        cleanup_claim_path: None,
        updated_at: now,
    });
}

/// Remove only a staging file this job exclusively created and can prove by its recorded file
/// identity. A backup may hold the last good previous destination, so it is never deleted here;
/// reconciliation restores it or removes it only after confirmed publication.
fn clean_owned_temps(item: &mut FileTransferItem) {
    cleanup_owned_stage_item(item);
    if let Some(backup) = &item.backup_path
        && std::fs::symlink_metadata(backup).is_err()
    {
        item.backup_path = None;
    }
}

fn stage_path_for(item: &FileTransferItem, tag: &str) -> PathBuf {
    let parent = item
        .target_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = item
        .target_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    parent.join(format!(
        ".{name}.rcux-job{}item{}-{tag}",
        item.job_id, item.item_id
    ))
}

fn worker_entry(
    inner: Arc<Inner>,
    job_id: u64,
    cancel: CancelToken,
    stop_requested: Arc<AtomicBool>,
    rate_control: Arc<rc_core::ops::RateLimitControl>,
    now: i64,
) {
    let result = run_worker(&inner, job_id, &cancel, &stop_requested, &rate_control, now);
    if inner.crashed.load(Ordering::SeqCst) {
        // Simulated process crash: leave persisted state exactly as it was at the crash point.
        return;
    }
    if let Err(error) = result {
        let service = FileTransferService {
            inner: inner.clone(),
        };
        let _ = service.edit_record_with_retry(job_id, |record| {
            if record.state.is_terminal() {
                return Ok(false);
            }
            record.state = TransferJobState::Failed;
            record.submitted = false;
            record.reason = Some(error.code().to_string());
            record.finished_at = Some(now);
            record.executor = None;
            record.updated_at = now;
            Ok(true)
        });
    }
}

fn live_rate_control(
    inner: &Arc<Inner>,
    job_id: u64,
) -> Option<Arc<rc_core::ops::RateLimitControl>> {
    inner
        .live
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&job_id)
        .map(|live| live.rate_control.clone())
}

fn run_worker(
    inner: &Arc<Inner>,
    job_id: u64,
    cancel: &CancelToken,
    stop_requested: &Arc<AtomicBool>,
    rate_control: &Arc<rc_core::ops::RateLimitControl>,
    started_now: i64,
) -> Result<(), TransferError> {
    let service = FileTransferService {
        inner: inner.clone(),
    };
    let mut record = service.load_record(job_id)?.ok_or_else(|| {
        TransferError::new("transfer_job_not_found", "Transfer job was not found.")
    })?;
    if record.state == TransferJobState::Paused {
        return Ok(());
    }
    rate_control.set_initial_if_unset(record.options.rate_limit_bytes_per_sec);
    let mut items = service.load_items(job_id)?;
    let now_secs = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(started_now)
    };
    let base_completed: u64 = items
        .iter()
        .filter(|item| {
            matches!(
                item.state,
                TransferItemState::Succeeded | TransferItemState::Published
            ) && item.kind == "file"
        })
        .map(|item| item.size_bytes)
        .sum();
    let mut completed_bytes = base_completed;
    loop {
        if inner.crashed.load(Ordering::SeqCst) {
            return Ok(());
        }
        if cancel.is_paused() {
            finalize_paused(&service, &mut record, &mut items, now_secs())?;
            return Ok(());
        }
        if cancel.is_cancelled() || stop_requested.load(Ordering::SeqCst) {
            finalize_stopped(&service, &mut record, &mut items, now_secs())?;
            return Ok(());
        }
        let mut next_retry: Option<i64> = None;
        let mut stop_on_error = false;
        let options = record.options.clone();
        for index in 0..items.len() {
            if inner.crashed.load(Ordering::SeqCst) {
                return Ok(());
            }
            if cancel.is_paused() {
                finalize_paused(&service, &mut record, &mut items, now_secs())?;
                return Ok(());
            }
            if cancel.is_cancelled() || stop_requested.load(Ordering::SeqCst) {
                if inner.crashed.load(Ordering::SeqCst) {
                    return Ok(());
                }
                finalize_stopped(&service, &mut record, &mut items, now_secs())?;
                return Ok(());
            }
            if items[index].state == TransferItemState::Queued {
                service.apply_boundary_settings(&mut record, now_secs());
                if service.should_yield_for_higher_priority(job_id)
                    && service.yield_running_job(job_id, now_secs())?
                {
                    return Ok(());
                }
                if cancel.is_paused() {
                    finalize_paused(&service, &mut record, &mut items, now_secs())?;
                    return Ok(());
                }
                if cancel.is_cancelled() || stop_requested.load(Ordering::SeqCst) {
                    finalize_stopped(&service, &mut record, &mut items, now_secs())?;
                    return Ok(());
                }
            }
            let item_state = items[index].state;
            if item_state == TransferItemState::Published {
                let mut item = items[index].clone();
                if item.kind == "dir" {
                    handle_directory_cleanup(
                        &service, &record, &mut item, &items, cancel, &options,
                    )?;
                    if cancel.is_cancelled() && item.state == TransferItemState::Published {
                        service.persist_item(&item)?;
                        finalize_stopped(&service, &mut record, &mut items, now_secs())?;
                        return Ok(());
                    }
                } else {
                    handle_published_recovery(
                        &service,
                        &record,
                        &mut item,
                        cancel,
                        &options,
                        inner,
                        completed_bytes,
                    )?;
                }
                if item.state == TransferItemState::Failed {
                    // Cleanup failure is retained for review.
                }
                finalize_item_state(&mut items[index], &item);
                service.persist_item(&item)?;
                if item.state == TransferItemState::Succeeded && item.kind == "file" {
                    completed_bytes = completed_bytes.max(
                        items
                            .iter()
                            .filter(|i| i.state == TransferItemState::Succeeded && i.kind == "file")
                            .map(|i| i.size_bytes)
                            .sum(),
                    );
                }
                continue;
            }
            if item_state != TransferItemState::Queued {
                continue;
            }
            let now = now_secs();
            if items[index].next_attempt_at > now {
                let due = items[index].next_attempt_at;
                next_retry = Some(next_retry.map_or(due, |existing| existing.min(due)));
                continue;
            }
            let mut item = items[index].clone();
            clean_owned_temps(&mut item);
            item.state = TransferItemState::Running;
            item.stage_path = Some(stage_path_for(&item, "tmp"));
            item.backup_path = Some(stage_path_for(&item, "bak"));
            item.recovery_phase = "staging".into();
            item.stage_identity = None;
            item.published = false;
            item.published_snapshot = None;
            item.updated_at = now;
            service.persist_item(&item)?;
            record_live_progress(inner, job_id, &item, completed_bytes, &item.target_path);
            let outcome = execute_item(
                &service,
                &record,
                &mut item,
                cancel,
                &options,
                inner,
                completed_bytes,
                now,
            );
            match outcome {
                ItemExecution::SucceededPersisted => {
                    if item.kind == "file" {
                        completed_bytes = completed_bytes.saturating_add(item.size_bytes);
                    }
                }
                ItemExecution::Succeeded => {
                    item.state = TransferItemState::Succeeded;
                    item.error_code = None;
                    item.error_message = None;
                    item.next_attempt_at = 0;
                    item.updated_at = now_secs();
                    service.persist_item(&item)?;
                    if item.kind == "file" {
                        completed_bytes = completed_bytes.saturating_add(item.size_bytes);
                    }
                }
                ItemExecution::Skipped => {
                    item.state = TransferItemState::Skipped;
                    item.error_code = None;
                    item.error_message = None;
                    item.updated_at = now_secs();
                    service.persist_item(&item)?;
                }
                ItemExecution::Paused => {
                    clean_owned_temps(&mut item);
                    item.state = TransferItemState::Queued;
                    item.published = false;
                    service.persist_item(&item)?;
                    finalize_paused(&service, &mut record, &mut items, now_secs())?;
                    return Ok(());
                }
                ItemExecution::Cancelled => {
                    if inner.crashed.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    clean_owned_temps(&mut item);
                    item.state = TransferItemState::Queued;
                    item.published = false;
                    service.persist_item(&item)?;
                    finalize_stopped(&service, &mut record, &mut items, now_secs())?;
                    return Ok(());
                }
                ItemExecution::Crashed => {
                    // Simulated process interruption: leave persisted Running state and files
                    // exactly as they were at the crash boundary for restart reconciliation.
                    inner
                        .crashed
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    return Ok(());
                }
                ItemExecution::Failure(failure) => {
                    clean_owned_temps(&mut item);
                    item.error_code = Some(failure.code.clone());
                    item.error_message = Some(failure.message.clone());
                    item.updated_at = now_secs();
                    match failure.class {
                        FailureClass::Pause(reason) => {
                            item.state = TransferItemState::Queued;
                            item.next_attempt_at = 0;
                            service.persist_item(&item)?;
                            let reason_copy = reason.to_string();
                            let now = now_secs();
                            let _ = service.edit_record_with_retry(job_id, |record| {
                                if record.state != TransferJobState::Running || !record.submitted {
                                    return Ok(false);
                                }
                                record.state = TransferJobState::Paused;
                                record.submitted = false;
                                record.reason = Some(reason_copy.clone());
                                record.retry_ready_at = None;
                                record.updated_at = now;
                                Ok(true)
                            })?;
                            if let Ok(map) = inner.live.lock()
                                && let Some(live) = map.get(&job_id)
                            {
                                live.cancel.pause();
                            }
                            return Ok(());
                        }
                        FailureClass::Retryable => {
                            item.attempts = item.attempts.saturating_add(1);
                            if item.attempts < item.max_attempts.max(1) {
                                let exponent = item.attempts.saturating_sub(1).min(8);
                                let backoff = record
                                    .options
                                    .retry_backoff_ms
                                    .saturating_mul(1u64 << exponent)
                                    .min(30_000);
                                item.next_attempt_at = now_secs()
                                    + (backoff / 1000) as i64
                                    + i64::from(backoff % 1000 != 0);
                                item.state = TransferItemState::Queued;
                                service.persist_item(&item)?;
                                let due = item.next_attempt_at;
                                next_retry =
                                    Some(next_retry.map_or(due, |existing| existing.min(due)));
                            } else {
                                item.state = TransferItemState::Failed;
                                item.next_attempt_at = 0;
                                service.persist_item(&item)?;
                            }
                        }
                        FailureClass::NonRetryable => {
                            item.attempts = item.attempts.saturating_add(1);
                            item.state = TransferItemState::Failed;
                            item.next_attempt_at = 0;
                            service.persist_item(&item)?;
                        }
                    }
                    if item.state == TransferItemState::Failed && record.options.stop_on_error {
                        stop_on_error = true;
                    }
                }
            }
            finalize_item_state(&mut items[index], &item);
            if stop_on_error {
                break;
            }
        }
        if stop_on_error {
            let now = now_secs();
            for item in items.iter_mut() {
                if item.state == TransferItemState::Queued {
                    item.state = TransferItemState::NotRun;
                    item.updated_at = now;
                    service.persist_item(item)?;
                }
            }
            let _ = service.edit_record_with_retry(job_id, |record| {
                if record.state.is_terminal() {
                    return Ok(false);
                }
                record.state = TransferJobState::Partial;
                record.submitted = false;
                record.reason = Some("stop_on_error".into());
                record.finished_at = Some(now);
                record.retry_ready_at = None;
                record.updated_at = now;
                record.total_items = items.len() as u64;
                Ok(true)
            })?;
            update_inner_progress(inner, job_id, 0.0, String::new());
            return Ok(());
        }
        if let Some(due) = next_retry {
            let now = now_secs();
            if due > now {
                let mut queued = false;
                let _ = service.edit_record_with_retry(job_id, |record| {
                    if record.state != TransferJobState::Running || !record.submitted {
                        return Ok(false);
                    }
                    record.state = TransferJobState::Queued;
                    record.submitted = true;
                    record.reason = Some("waiting_retry".into());
                    record.retry_ready_at = Some(due);
                    record.updated_at = now;
                    queued = true;
                    Ok(true)
                })?;
                if queued {
                    return Ok(());
                }
            }
            continue;
        }
        // All items have reached a terminal/publishing state; finish move cleanup and the job.
        let now = now_secs();
        let mut move_root_failed = false;
        if record.kind == TransferKind::Move {
            let roots: Vec<(u64, PathBuf, PathBuf)> = items
                .iter()
                .filter(|item| {
                    item.kind == "dir"
                        && item.source_path == item.source_root
                        && item.collision_decision.as_deref() != Some("skip")
                })
                .map(|item| {
                    (
                        item.item_id,
                        item.source_path.clone(),
                        item.target_path.clone(),
                    )
                })
                .collect();
            let all_items_snapshot = items.clone();
            for (root_item_id, source_root, _target_root) in roots {
                let root_index = items
                    .iter()
                    .position(|item| item.item_id == root_item_id)
                    .unwrap();
                let incomplete = items.iter().any(|item| {
                    item.source_root == source_root
                        && matches!(
                            item.state,
                            TransferItemState::Failed
                                | TransferItemState::Skipped
                                | TransferItemState::NotRun
                                | TransferItemState::Queued
                                | TransferItemState::Running
                        )
                });
                if incomplete {
                    if items[root_index].state != TransferItemState::Published {
                        items[root_index].state = TransferItemState::Failed;
                        items[root_index].error_code = Some("source_incomplete".into());
                        items[root_index].error_message = Some(
                            "Source tree retained because some items were skipped or failed; both copies may exist."
                                .into(),
                        );
                        items[root_index].updated_at = now;
                        service.persist_item(&items[root_index])?;
                        move_root_failed = true;
                    }
                    continue;
                }
                // Mark publication intent durably before source removal or verification checks.
                if items[root_index].state != TransferItemState::Published {
                    items[root_index].state = TransferItemState::Published;
                    items[root_index].published = true;
                    items[root_index].recovery_phase = "published".into();
                    items[root_index].updated_at = now;
                    service.persist_item(&items[root_index])?;
                }
                let mut root_item = items[root_index].clone();
                handle_directory_cleanup(
                    &service,
                    &record,
                    &mut root_item,
                    &all_items_snapshot,
                    cancel,
                    &options,
                )?;
                finalize_item_state(&mut items[root_index], &root_item);
                service.persist_item(&items[root_index])?;
                if cancel.is_cancelled() && items[root_index].state == TransferItemState::Published
                {
                    finalize_stopped(&service, &mut record, &mut items, now_secs())?;
                    return Ok(());
                }
                if items[root_index].state == TransferItemState::Failed {
                    move_root_failed = true;
                }
            }
            // Single-file moves that ended Published but still need source cleanup.
            for item in items.iter_mut() {
                if item.state == TransferItemState::Published && item.kind != "dir" {
                    let mut single = item.clone();
                    handle_published_recovery(
                        &service,
                        &record,
                        &mut single,
                        cancel,
                        &options,
                        inner,
                        completed_bytes,
                    )?;
                    finalize_item_state(item, &single);
                    service.persist_item(item)?;
                    if item.state == TransferItemState::Failed {
                        move_root_failed = true;
                    }
                }
            }
        }
        let now = now_secs();
        let failed = items.iter().any(|item| {
            matches!(
                item.state,
                TransferItemState::Failed | TransferItemState::NotRun
            )
        });
        let skipped = items
            .iter()
            .any(|item| item.state == TransferItemState::Skipped);
        let final_state = if failed || skipped || move_root_failed {
            TransferJobState::Partial
        } else {
            TransferJobState::Completed
        };
        let final_reason = if failed || skipped || move_root_failed {
            Some("partial".to_string())
        } else {
            None
        };
        let item_count = items.len() as u64;
        let _ = service.edit_record_with_retry(job_id, |record| {
            if record.state.is_terminal() {
                return Ok(false);
            }
            if record.state == TransferJobState::Stopping {
                record.state = TransferJobState::Stopped;
                record.submitted = false;
                record.reason = Some("stopped".into());
                record.finished_at = Some(now);
                record.updated_at = now;
                record.total_items = item_count;
                record.executor = None;
                return Ok(true);
            }
            record.state = final_state;
            record.submitted = false;
            record.reason = final_reason.clone();
            record.finished_at = Some(now);
            record.retry_ready_at = None;
            record.updated_at = now;
            record.total_items = item_count;
            Ok(true)
        })?;
        update_inner_progress(inner, job_id, 1.0, String::new());
        return Ok(());
    }
}

fn finalize_item_state(target: &mut FileTransferItem, source: &FileTransferItem) {
    *target = source.clone();
}

enum FailureClass {
    Pause(&'static str),
    Retryable,
    NonRetryable,
}

struct ItemFailure {
    code: String,
    message: String,
    class: FailureClass,
}

enum ItemExecution {
    Succeeded,
    /// The item reached its durable terminal success state inside the execution helper; the
    /// outer loop must update its in-memory bookkeeping without issuing a duplicate write.
    SucceededPersisted,
    Skipped,
    Paused,
    Cancelled,
    Crashed,
    Failure(ItemFailure),
}

fn record_live_progress(
    inner: &Arc<Inner>,
    job_id: u64,
    item: &FileTransferItem,
    completed_bytes: u64,
    current: &Path,
) {
    let mut map = inner.progress.lock().unwrap_or_else(|p| p.into_inner());
    let entry = map.entry(job_id).or_default();
    entry.bytes_done = entry.bytes_done.max(completed_bytes);
    entry.files_done = entry.files_done.max(completed_bytes);
    entry.current_file = current.to_string_lossy().to_string();
    entry.current_file_size = item.size_bytes;
}

fn update_inner_progress(inner: &Arc<Inner>, job_id: u64, fraction: f32, current: String) {
    let _ = (fraction, current);
    let _ = inner;
    let _ = job_id;
}

fn finalize_paused(
    _service: &FileTransferService,
    _record: &mut FileTransferJobRecord,
    _items: &mut [FileTransferItem],
    _now: i64,
) -> Result<(), TransferError> {
    Ok(())
}

fn finalize_stopped(
    service: &FileTransferService,
    record: &mut FileTransferJobRecord,
    items: &mut [FileTransferItem],
    now: i64,
) -> Result<(), TransferError> {
    for item in items.iter_mut() {
        if (item.state == TransferItemState::Running || item.state == TransferItemState::Queued)
            && (item.stage_path.is_some() || item.backup_path.is_some())
        {
            clean_owned_temps(item);
            item.state = TransferItemState::Queued;
            item.published = false;
            item.updated_at = now;
            service.persist_item(item)?;
        }
    }
    // Remove directories this job created when cancellation left them empty, so a cancelled
    // copy does not leave an empty partial tree behind. Non-empty partial folders stay visible.
    for item in items.iter_mut() {
        if item.kind == "dir"
            && item.state == TransferItemState::Succeeded
            && item.collision_decision.as_deref() == Some("create")
            && std::fs::remove_dir(&item.target_path).is_ok()
        {
            item.state = TransferItemState::Queued;
            item.updated_at = now;
            let _ = service.persist_item(item);
        }
    }
    let latest = service.edit_record_with_retry(record.id, |current| {
        if current.state.is_terminal() {
            return Ok(false);
        }
        current.state = TransferJobState::Stopped;
        current.submitted = false;
        current.reason = Some("stopped".into());
        current.retry_ready_at = None;
        current.finished_at = Some(now);
        current.updated_at = now;
        Ok(true)
    })?;
    *record = latest;
    Ok(())
}

fn classify_error(error: &CoreError, item: &FileTransferItem, destination: &Path) -> FailureClass {
    match error {
        CoreError::Cancelled => FailureClass::NonRetryable,
        CoreError::Paused => FailureClass::NonRetryable,
        CoreError::Invalid(message) => {
            let _ = message;
            FailureClass::NonRetryable
        }
        CoreError::Unsupported(_) => FailureClass::NonRetryable,
        CoreError::Io { path, source } => {
            let raw = source.raw_os_error();
            #[cfg(windows)]
            {
                if matches!(raw, Some(32) | Some(33)) {
                    return FailureClass::Retryable;
                }
                if matches!(raw, Some(112) | Some(39)) {
                    return FailureClass::Pause("insufficient_space");
                }
                if matches!(
                    raw,
                    Some(21) | Some(53) | Some(59) | Some(64) | Some(67) | Some(1117) | Some(1231)
                ) {
                    return FailureClass::Pause("destination_lost");
                }
                if matches!(raw, Some(5) | Some(6) | Some(1224)) {
                    return FailureClass::Retryable;
                }
                if matches!(raw, Some(19) | Some(23)) {
                    return FailureClass::Pause("media_error");
                }
            }
            #[cfg(unix)]
            {
                if matches!(raw, Some(28)) {
                    return FailureClass::Pause("insufficient_space");
                }
                if matches!(raw, Some(5) | Some(116) | Some(30)) {
                    return FailureClass::Pause("media_error");
                }
                if matches!(raw, Some(19) | Some(2)) {
                    return FailureClass::Pause("destination_lost");
                }
                if matches!(raw, Some(13) | Some(11)) {
                    return FailureClass::Retryable;
                }
            }
            match source.kind() {
                std::io::ErrorKind::PermissionDenied => FailureClass::Retryable,
                std::io::ErrorKind::NotFound => {
                    if path == &item.source_path || path.starts_with(&item.source_path) {
                        FailureClass::NonRetryable
                    } else {
                        FailureClass::Pause("destination_lost")
                    }
                }
                std::io::ErrorKind::StorageFull => FailureClass::Pause("insufficient_space"),
                _ => {
                    let _ = (path, destination);
                    FailureClass::NonRetryable
                }
            }
        }
        _ => FailureClass::NonRetryable,
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_item(
    service: &FileTransferService,
    record: &FileTransferJobRecord,
    item: &mut FileTransferItem,
    cancel: &CancelToken,
    options: &TransferJobOptions,
    inner: &Arc<Inner>,
    completed_bytes: u64,
    now: i64,
) -> ItemExecution {
    if let Err(error) = validate_destination_volume(record) {
        return ItemExecution::Failure(ItemFailure {
            code: error.code().to_string(),
            message: error.message().to_string(),
            class: FailureClass::Pause("destination_lost"),
        });
    }
    let result: Result<ItemExecution, CoreError> = (|| {
        cancel.checkpoint()?;
        match item.kind.as_str() {
            "dir" => execute_directory(item, options, cancel),
            "file" => execute_file(
                service,
                record,
                item,
                cancel,
                options,
                inner,
                completed_bytes,
                now,
            ),
            "symlink" => execute_symlink(
                service,
                record,
                item,
                cancel,
                options,
                inner,
                completed_bytes,
                now,
            ),
            "scan" | "job" => Ok(ItemExecution::Failure(ItemFailure {
                code: item.error_code.clone().unwrap_or_else(|| "failed".into()),
                message: item.error_message.clone().unwrap_or_default(),
                class: FailureClass::NonRetryable,
            })),
            _ => Ok(ItemExecution::Failure(ItemFailure {
                code: "unsupported".into(),
                message: "Unsupported transfer item type was not executed.".into(),
                class: FailureClass::NonRetryable,
            })),
        }
    })();
    match result {
        Ok(execution) => execution,
        Err(CoreError::Paused) => ItemExecution::Paused,
        Err(CoreError::Cancelled) => ItemExecution::Cancelled,
        Err(error) if error.to_string().starts_with("publication_interrupted_") => {
            ItemExecution::Crashed
        }
        Err(error) => {
            let class = classify_error(&error, item, &record.destination);
            let code = failure_code(&error, item);
            ItemExecution::Failure(ItemFailure {
                code: code.to_string(),
                message: error.to_string(),
                class,
            })
        }
    }
}

fn failure_code(error: &CoreError, item: &FileTransferItem) -> &'static str {
    match error {
        CoreError::Io { path, source } => {
            if source.kind() == std::io::ErrorKind::PermissionDenied
                || matches!(source.raw_os_error(), Some(32) | Some(33))
            {
                return "locked_or_permission_denied";
            }
            if path == &item.source_path {
                return "source_error";
            }
            match source.kind() {
                std::io::ErrorKind::PermissionDenied => "locked_or_permission_denied",
                std::io::ErrorKind::NotFound => "destination_missing",
                std::io::ErrorKind::AlreadyExists => "destination_exists",
                std::io::ErrorKind::StorageFull => "insufficient_space",
                _ => "io_error",
            }
        }
        CoreError::Invalid(message) if message.contains("verification") => "verification_failed",
        CoreError::Invalid(message) if message.contains("same file") => "same_file",
        CoreError::Invalid(message) if message.contains("inside source") => {
            "destination_inside_source"
        }
        CoreError::Invalid(message) if message.starts_with("target_changed") => "target_changed",
        CoreError::Invalid(message) if message.starts_with("temp_path_conflict") => {
            "temp_path_conflict"
        }
        CoreError::Invalid(message) if message.starts_with("publication_rollback_failed") => {
            "publication_rollback_failed"
        }
        CoreError::Invalid(message) if message.starts_with("cleanup_incomplete") => {
            "cleanup_incomplete"
        }
        CoreError::Invalid(_) => "invalid",
        CoreError::Unsupported(_) => "unsupported",
        CoreError::Cancelled => "cancelled",
        CoreError::Paused => "paused",
        _ => "error",
    }
}

fn validate_destination_volume(record: &FileTransferJobRecord) -> Result<(), TransferError> {
    let md = std::fs::symlink_metadata(&record.destination).map_err(|_| {
        TransferError::new(
            "destination_changed",
            "Destination disappeared; refusing further writes.",
        )
    })?;
    if !md.is_dir() || md.file_type().is_symlink() {
        return Err(TransferError::new(
            "destination_changed",
            "Destination is no longer a directory.",
        ));
    }
    let current = destination_identity(&record.destination);
    if current.is_empty()
        || (!record.destination_identity.is_empty() && current != record.destination_identity)
    {
        return Err(TransferError::new(
            "destination_changed",
            "Destination filesystem identity changed; refusing to write into a substituted volume.",
        ));
    }
    Ok(())
}

fn execute_directory(
    item: &mut FileTransferItem,
    options: &TransferJobOptions,
    cancel: &CancelToken,
) -> Result<ItemExecution, CoreError> {
    cancel.checkpoint()?;
    if let Some(snapshot) = &item.target_snapshot
        && item.collision_decision.as_deref() == Some("replace_dir")
    {
        let _ = snapshot;
    }
    if std::fs::symlink_metadata(&item.target_path).is_ok() {
        let md = std::fs::symlink_metadata(&item.target_path)
            .map_err(|e| CoreError::io(&item.target_path, e))?;
        if md.is_dir() {
            return Ok(ItemExecution::Succeeded);
        }
        if item.collision_decision.as_deref() == Some("replace_dir")
            && matches!(options.overwrite, OverwriteMode::Overwrite)
        {
            // Replacing a file with a directory requires explicit staged publication; refuse
            // to delete the existing file blindly.
            return Ok(ItemExecution::Failure(ItemFailure {
                code: "destination_exists".into(),
                message:
                    "Destination exists as a file; directory replacement needs explicit review."
                        .into(),
                class: FailureClass::NonRetryable,
            }));
        }
        return Ok(ItemExecution::Failure(ItemFailure {
            code: "destination_exists".into(),
            message: "Destination exists and is not a directory.".into(),
            class: FailureClass::NonRetryable,
        }));
    }
    std::fs::create_dir_all(&item.target_path).map_err(|e| CoreError::io(&item.target_path, e))?;
    Ok(ItemExecution::Succeeded)
}

fn file_state_from_snapshot(snapshot: &PathSnapshot) -> ops::FileState {
    ops::FileState {
        exists: snapshot.exists,
        kind: snapshot.kind.clone(),
        identity: snapshot.identity.clone(),
        len: snapshot.len,
        modified_nanos: snapshot.modified_nanos,
    }
}

fn expected_target_state(item: &FileTransferItem) -> Option<ops::FileState> {
    let stored = item.target_snapshot.as_ref()?;
    serde_json::from_str::<PathSnapshot>(stored)
        .ok()
        .map(|snapshot| file_state_from_snapshot(&snapshot))
}

fn legacy_backup_candidates(target: &Path) -> Vec<PathBuf> {
    let Some(name) = target
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
    else {
        return Vec::new();
    };
    let prefix = format!(".{name}.rcux-bak-");
    let Some(parent) = target.parent() else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    if let Ok(entries) = std::fs::read_dir(parent) {
        for entry in entries.flatten() {
            let entry_name = entry.file_name().to_string_lossy().to_string();
            if entry_name.starts_with(&prefix) && entry.path().is_file() {
                candidates.push(entry.path());
            }
        }
    }
    candidates.sort();
    candidates
}

fn legacy_candidate_note(target: &Path) -> String {
    let candidates = legacy_backup_candidates(target);
    if candidates.is_empty() {
        String::new()
    } else {
        format!(
            "; possible legacy backup candidate(s) preserved without guessing ownership: {}",
            candidates
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

fn runtime_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn effective_priority_for(record: &FileTransferJobRecord, skips: u32) -> u8 {
    let boost = (skips / FAIRNESS_SKIPS_PER_LEVEL).min(MAX_PRIORITY as u32) as u8;
    record
        .options
        .priority
        .min(MAX_PRIORITY)
        .saturating_add(boost)
        .min(MAX_PRIORITY)
}

fn dispatch_timer_loop(weak: Weak<Inner>) {
    loop {
        let Some(inner) = weak.upgrade() else {
            return;
        };
        if inner.shutdown.load(Ordering::SeqCst) {
            return;
        }
        let service = FileTransferService {
            inner: inner.clone(),
        };
        let now = runtime_now_secs();
        let due_now = {
            let dispatch = inner.dispatch.lock().unwrap_or_else(|p| p.into_inner());
            dispatch.ready.keys().any(|id| {
                service
                    .load_record(*id)
                    .ok()
                    .flatten()
                    .and_then(|record| record.retry_ready_at)
                    .is_some_and(|due| due <= now)
            })
        };
        if due_now {
            service.dispatch_try_start();
        }
        drop(service);
        drop(inner);
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

fn expected_source_state(item: &FileTransferItem) -> Option<ops::FileState> {
    let stored = item.source_snapshot.as_ref()?;
    serde_json::from_str::<PathSnapshot>(stored)
        .ok()
        .map(|snapshot| file_state_from_snapshot(&snapshot))
}

/// Reconcile a persisted private cleanup-claim path before any temporary or source path is
/// removed. The claimed object is matched against the recorded source snapshot and the published
/// counterpart; mismatches are restored to the source path (or preserved at the private path if
/// that path became occupied) and reported instead of being deleted.
fn reconcile_cleanup_claim(item: &mut FileTransferItem, now: i64) {
    let Some(claim_path) = item.cleanup_claim_path.clone() else {
        return;
    };
    if std::fs::symlink_metadata(&claim_path).is_err() {
        item.cleanup_claim_path = None;
        item.updated_at = now;
        return;
    }
    let expected_ok = expected_source_state(item).is_some_and(|expected| {
        if !expected.exists {
            return false;
        }
        let claimed = ops::file_state(&claim_path);
        let identity_ok = match (&expected.identity, &claimed.identity) {
            (Some(expected_id), Some(claimed_id)) => expected_id == claimed_id,
            _ => {
                expected.identity.is_none()
                    && claimed.kind == expected.kind
                    && claimed.len == expected.len
            }
        };
        identity_ok
            && claimed.kind == expected.kind
            && (expected.kind == "dir"
                || (claimed.len == expected.len
                    && (expected.modified_nanos.is_none()
                        || claimed.modified_nanos == expected.modified_nanos)))
    });
    let target_valid = std::fs::symlink_metadata(&item.target_path).is_ok()
        && target_matches_published_snapshot(item)
        && ops::verify_tree_equal(&claim_path, &item.target_path).is_ok();
    let source_exists = std::fs::symlink_metadata(&item.source_path).is_ok();
    let claimed_is_dir = std::fs::symlink_metadata(&claim_path)
        .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink());
    let remove_claim = || -> std::io::Result<()> {
        if claimed_is_dir {
            std::fs::remove_dir(&claim_path)
        } else {
            std::fs::remove_file(&claim_path)
        }
    };
    if expected_ok && target_valid {
        if source_exists {
            // A newer source version exists at the original path. The claimed verified original
            // is a duplicate of the published counterpart; remove only that private duplicate.
            match remove_claim() {
                Ok(()) => {
                    item.cleanup_claim_path = None;
                    item.state = TransferItemState::Failed;
                    item.error_code = Some("source_changed_after_publish".into());
                    item.error_message = Some(format!(
                        "A different source version is preserved at {}; the verified published version remains at {}; the claimed duplicate at {} was removed",
                        item.source_path.display(),
                        item.target_path.display(),
                        claim_path.display()
                    ));
                }
                Err(error) => {
                    item.state = TransferItemState::Failed;
                    item.error_code = Some("both_copies_remain".into());
                    item.error_message = Some(format!(
                        "A different source version is preserved at {}; published version at {}; claimed duplicate could not be removed ({error}) and is preserved at {}",
                        item.source_path.display(),
                        item.target_path.display(),
                        claim_path.display()
                    ));
                }
            }
        } else {
            match remove_claim() {
                Ok(()) => {
                    item.cleanup_claim_path = None;
                    item.warnings.push(format!(
                        "Cleanup claim {} matched the verified source and published counterpart {}; duplicate claimed copy removed",
                        claim_path.display(),
                        item.target_path.display()
                    ));
                }
                Err(error) => {
                    item.cleanup_claim_path = Some(claim_path.clone());
                    item.state = TransferItemState::Failed;
                    item.error_code = Some("both_copies_remain".into());
                    item.error_message = Some(format!(
                        "Verified source copy preserved at {}; published destination {}; removal error: {error}",
                        claim_path.display(),
                        item.target_path.display()
                    ));
                }
            }
        }
    } else {
        let detail = if !expected_ok {
            "claimed object did not match the recorded verified source snapshot"
        } else {
            "published counterpart is missing, changed identity or no longer verifies"
        };
        if source_exists {
            item.cleanup_claim_path = Some(claim_path.clone());
            item.state = TransferItemState::Failed;
            item.error_code = Some("recovery_conflict".into());
            item.error_message = Some(format!(
                "{detail}; original source path {} is occupied by another version; claimed object preserved at {}; published destination evidence at {}",
                item.source_path.display(),
                claim_path.display(),
                item.target_path.display()
            ));
        } else {
            match ops::rename_no_replace(&claim_path, &item.source_path) {
                Ok(()) => {
                    item.cleanup_claim_path = None;
                    item.warnings.push(format!(
                        "Restored source object from cleanup claim {} to {}: {detail}",
                        claim_path.display(),
                        item.source_path.display()
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    item.cleanup_claim_path = Some(claim_path.clone());
                    item.state = TransferItemState::Failed;
                    item.error_code = Some("recovery_conflict".into());
                    item.error_message = Some(format!(
                        "{detail}; original source path {} became occupied; claimed object preserved at {}; published destination evidence at {}",
                        item.source_path.display(),
                        claim_path.display(),
                        item.target_path.display()
                    ));
                }
                Err(error) => {
                    item.cleanup_claim_path = Some(claim_path.clone());
                    item.state = TransferItemState::Failed;
                    item.error_code = Some("recovery_uncertain".into());
                    item.error_message = Some(format!(
                        "{detail}; could not restore claimed object to {} ({error}); preserved at {}; published destination evidence at {}",
                        item.source_path.display(),
                        claim_path.display(),
                        item.target_path.display()
                    ));
                }
            }
        }
    }
    item.updated_at = now;
}

fn backup_is_original_target(item: &FileTransferItem, backup: &Path) -> bool {
    let Some(expected) = expected_target_state(item) else {
        return false;
    };
    expected.exists && ops::file_state(backup) == expected
}

fn cleanup_owned_stage_item(item: &mut FileTransferItem) {
    let Some(path) = item.stage_path.clone() else {
        return;
    };
    if std::fs::symlink_metadata(&path).is_err() {
        item.stage_path = None;
        return;
    }
    let owned = item
        .stage_identity
        .as_deref()
        .is_some_and(|identity| ops::path_identity(&path).as_deref() == Some(identity))
        && path != item.source_path
        && path != item.target_path
        && path != item.source_root;
    if owned {
        match std::fs::remove_file(&path) {
            Ok(()) => item.stage_path = None,
            Err(error) => {
                item.warnings.push(format!(
                    "could not remove owned staging file {}: {error}",
                    path.display()
                ));
            }
        }
    } else {
        item.warnings.push(format!(
            "temporary path {} was not proven job-owned; preserved without deleting",
            path.display()
        ));
    }
}

fn cleanup_proven_backup(item: &mut FileTransferItem) {
    let Some(path) = item.backup_path.clone() else {
        return;
    };
    if std::fs::symlink_metadata(&path).is_err() {
        item.backup_path = None;
        return;
    }
    if backup_is_original_target(item, &path) {
        match std::fs::remove_file(&path) {
            Ok(()) => item.backup_path = None,
            Err(error) => item.warnings.push(format!(
                "could not remove previous destination backup {}: {error}; preserved",
                path.display()
            )),
        }
    } else {
        item.warnings.push(format!(
            "previous destination backup {} could not be proven as the approved original; preserved for review",
            path.display()
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_file(
    service: &FileTransferService,
    record: &FileTransferJobRecord,
    item: &mut FileTransferItem,
    cancel: &CancelToken,
    options: &TransferJobOptions,
    inner: &Arc<Inner>,
    completed_bytes: u64,
    now: i64,
) -> Result<ItemExecution, CoreError> {
    if item.collision_decision.as_deref() == Some("skip") {
        return Ok(ItemExecution::Skipped);
    }
    if let Some(snapshot) = &item.source_snapshot
        && let Ok(expected) = serde_json::from_str::<PathSnapshot>(snapshot)
    {
        let current = snapshot_path(&item.source_path);
        if !current.exists || current.kind != expected.kind {
            return Ok(ItemExecution::Failure(ItemFailure {
                code: "source_missing".into(),
                message: "Source disappeared before it could be copied.".into(),
                class: FailureClass::NonRetryable,
            }));
        }
        if current != expected {
            return Ok(ItemExecution::Failure(ItemFailure {
                code: "source_changed".into(),
                message: "Source changed after the job was planned; explicit retry required."
                    .into(),
                class: FailureClass::NonRetryable,
            }));
        }
    }
    let target_exists = std::fs::symlink_metadata(&item.target_path).is_ok();
    let expected_target = match item.collision_decision.as_deref() {
        Some("replace") | Some("append") => {
            if let Some(stored) = &item.target_snapshot {
                match serde_json::from_str::<PathSnapshot>(stored) {
                    Ok(snapshot) if snapshot != snapshot_path(&item.target_path) => {
                        return Ok(ItemExecution::Failure(ItemFailure {
                            code: "target_changed".into(),
                            message:
                                "Destination changed after approval; review and approve replacement again."
                                    .into(),
                            class: FailureClass::NonRetryable,
                        }));
                    }
                    Ok(_) => {}
                    Err(_) => {
                        return Ok(ItemExecution::Failure(ItemFailure {
                            code: "target_changed".into(),
                            message:
                                "Stored destination approval snapshot is invalid; review required."
                                    .into(),
                            class: FailureClass::NonRetryable,
                        }));
                    }
                }
            }
            expected_target_state(item)
        }
        Some("create") | Some("rename") if target_exists => {
            return Ok(ItemExecution::Failure(ItemFailure {
                code: "collision_changed".into(),
                message: "A competing write created the destination; nothing was overwritten."
                    .into(),
                class: FailureClass::NonRetryable,
            }));
        }
        _ => None,
    };
    let mut transfer_options = TransferOptions {
        overwrite: match item.collision_decision.as_deref() {
            Some("replace") | Some("append") => OverwriteMode::Overwrite,
            _ => OverwriteMode::Fail,
        },
        preserve_times: options.preserve_times,
        preserve_permissions: options.preserve_permissions,
        keep_symlinks: options.keep_symlinks,
        verify: options.verify || record.kind == TransferKind::Move,
        buffer_size: options.buffer_size,
        rate_limit_bytes_per_sec: options.rate_limit_bytes_per_sec,
        rate_limit_control: live_rate_control(inner, record.id),
        fault: options.fault,
        force_cross_device: options.force_cross_device,
        expected_target,
        keep_backup_until_cleanup: true,
        ..Default::default()
    };
    if item.collision_decision.as_deref() == Some("append") {
        transfer_options.overwrite = OverwriteMode::Append;
    }
    let stage = item
        .stage_path
        .clone()
        .unwrap_or_else(|| stage_path_for(item, "tmp"));
    let backup = item
        .backup_path
        .clone()
        .unwrap_or_else(|| stage_path_for(item, "bak"));
    item.stage_path = Some(stage.clone());
    item.backup_path = Some(backup.clone());
    item.published_snapshot = None;
    item.stage_identity = None;

    let top_level_single = record.kind == TransferKind::Move
        && item.source_path == item.source_root
        && item.collision_decision.as_deref() != Some("append")
        && !options.force_cross_device
        && options.fault != Some(TransferFault::ForceCrossDevice);
    if top_level_single {
        // Durable publication intent: the destination and its backup may be mid-rename now.
        item.recovery_phase = "publishing".into();
        item.state = TransferItemState::Running;
        item.published = false;
        item.source_removed = false;
        item.updated_at = now;
        service
            .persist_item(item)
            .map_err(|error| CoreError::Invalid(error.to_string()))?;
        let outcome = ops::same_volume_move_managed(
            &item.source_path,
            &item.target_path,
            &backup,
            &transfer_options,
            cancel,
        );
        match outcome {
            SameVolumeMove::Moved(outcome) => {
                item.published = true;
                item.source_removed = true;
                item.recovery_phase = "published".into();
                item.published_snapshot = Some(
                    serde_json::to_string(&snapshot_path(&item.target_path)).unwrap_or_default(),
                );
                item.size_bytes = outcome.bytes;
                item.stage_path = None;
                item.backup_path = if std::fs::symlink_metadata(&backup).is_ok() {
                    Some(backup.clone())
                } else {
                    None
                };
                item.warnings.extend(outcome.warnings);
                item.updated_at = now;
                service
                    .persist_item(item)
                    .map_err(|error| CoreError::Invalid(error.to_string()))?;
                cleanup_proven_backup(item);
                service
                    .persist_item(item)
                    .map_err(|error| CoreError::Invalid(error.to_string()))?;
                return Ok(ItemExecution::SucceededPersisted);
            }
            SameVolumeMove::CrossDevice => {
                item.published = false;
                item.source_removed = false;
                item.recovery_phase = "none".into();
                item.state = TransferItemState::Running;
                if std::fs::symlink_metadata(&backup).is_err() {
                    item.backup_path = None;
                }
                item.updated_at = now;
                service
                    .persist_item(item)
                    .map_err(|error| CoreError::Invalid(error.to_string()))?;
            }
            SameVolumeMove::Failed(error) => {
                let message = error.to_string();
                if message.starts_with("publication_interrupted_") {
                    return Err(error);
                }
                item.published = false;
                item.state = TransferItemState::Running;
                if std::fs::symlink_metadata(&backup).is_ok() {
                    item.recovery_phase = "publishing".into();
                    item.backup_path = Some(backup.clone());
                } else {
                    item.recovery_phase = "none".into();
                    item.backup_path = None;
                }
                item.updated_at = now;
                service
                    .persist_item(item)
                    .map_err(|error| CoreError::Invalid(error.to_string()))?;
                return Err(error);
            }
        }
    } else if record.kind == TransferKind::Move
        && item.source_path == item.source_root
        && item.collision_decision.as_deref() != Some("append")
    {
        item.published = false;
    }

    item.recovery_phase = "staging".into();
    item.state = TransferItemState::Running;
    item.published = false;
    item.updated_at = now;
    if top_level_single {
        // The common copy/append path was already persisted in Running/staging by the outer
        // loop immediately before execute_item; only a same-volume-move CrossDevice fallback
        // changed the persisted phase to `none` and needs this second durable intent write.
        service
            .persist_item(item)
            .map_err(|error| CoreError::Invalid(error.to_string()))?;
    }
    let current_item_size = item.size_bytes;
    let mut progress_cb = |progress: &Progress| {
        let mut map = inner.progress.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.entry(record.id).or_default();
        entry.bytes_done = entry
            .bytes_done
            .max(completed_bytes.saturating_add(progress.bytes_done));
        entry.current_file = progress.current.to_string_lossy().to_string();
        entry.current_file_size = current_item_size;
    };
    let mut progress_opt: Option<&mut dyn FnMut(&Progress)> = Some(&mut progress_cb);
    let mut warnings = Vec::new();
    let is_append = item.collision_decision.as_deref() == Some("append");
    let source_path = item.source_path.clone();
    let target_path = item.target_path.clone();
    {
        let mut on_created = |stage_path: &Path, identity: Option<&str>| -> Result<(), CoreError> {
            item.stage_path = Some(stage_path.to_path_buf());
            item.stage_identity = identity.map(str::to_string);
            item.recovery_phase = "staging".into();
            item.updated_at = now;
            service.persist_item(item).map_err(|error| {
                CoreError::Invalid(format!("could not persist stage ownership: {error}"))
            })
        };
        let stage_result = if is_append {
            ops::stage_append_file(
                &source_path,
                &target_path,
                &stage,
                &transfer_options,
                cancel,
                &mut progress_opt,
                &mut warnings,
                Some(&mut on_created),
            )
        } else {
            ops::stage_file_copy(
                &source_path,
                &target_path,
                &stage,
                &transfer_options,
                cancel,
                &mut progress_opt,
                &mut warnings,
                Some(&mut on_created),
            )
        };
        if let Err(error) = stage_result {
            cleanup_owned_stage_item(item);
            item.updated_at = now;
            let _ = service.persist_item(item);
            return Err(error);
        }
    }
    item.warnings.extend(warnings);
    item.recovery_phase = "publishing".into();
    item.updated_at = now;
    service
        .persist_item(item)
        .map_err(|error| CoreError::Invalid(error.to_string()))?;
    let publish_warning =
        match ops::publish_staged(&stage, &item.target_path, &transfer_options, Some(&backup)) {
            Ok(warning) => warning,
            Err(error) => {
                let message = error.to_string();
                if message.starts_with("publication_interrupted_") {
                    return Err(error);
                }
                cleanup_owned_stage_item(item);
                if std::fs::symlink_metadata(&backup).is_ok() {
                    item.recovery_phase = "publishing".into();
                    item.backup_path = Some(backup.clone());
                } else {
                    item.recovery_phase = "none".into();
                    item.backup_path = None;
                }
                item.updated_at = now;
                let _ = service.persist_item(item);
                return Err(error);
            }
        };
    item.recovery_phase = "published".into();
    item.published = true;
    item.published_snapshot =
        Some(serde_json::to_string(&snapshot_path(&item.target_path)).unwrap_or_default());
    item.stage_path = None;
    item.stage_identity = None;
    item.size_bytes = copied_bytes(&stage, &item.target_path);
    item.backup_path = if std::fs::symlink_metadata(&backup).is_ok() {
        Some(backup.clone())
    } else {
        None
    };
    if let Some(warning) = publish_warning {
        item.warnings.push(warning);
    }
    item.updated_at = now;
    let published_had_backup = item.backup_path.is_some();
    if published_had_backup {
        // When a previous destination was moved to backup, persist the published marker before
        // removing that proven backup so a crash in between still recovers from `published`.
        service
            .persist_item(item)
            .map_err(|error| CoreError::Invalid(error.to_string()))?;
    }
    cleanup_proven_backup(item);

    if record.kind == TransferKind::Copy || item.source_path != item.source_root {
        item.published = record.kind == TransferKind::Copy;
        item.source_removed = false;
        item.state = TransferItemState::Succeeded;
        item.error_code = None;
        item.error_message = None;
        item.next_attempt_at = 0;
        item.updated_at = now;
        // For copy-like publication without a backup this single write records both the
        // published marker/metadata and terminal success (crash before it still recovers from
        // the durable `publishing` phase). With a backup the published marker above is already
        // durable, so a crash between them recovers the published result and cleans any leftover
        // backup idempotently.
        service
            .persist_item(item)
            .map_err(|error| CoreError::Invalid(error.to_string()))?;
        return Ok(ItemExecution::SucceededPersisted);
    }
    // Top-level cross-device move: publication is durably confirmed before source cleanup.
    item.state = TransferItemState::Published;
    service
        .persist_item(item)
        .map_err(|error| CoreError::Invalid(error.to_string()))?;
    let execution = remove_source_after_publish(service, record, item, cancel, options, now)?;
    cleanup_proven_backup(item);
    if matches!(execution, ItemExecution::Succeeded) {
        item.state = TransferItemState::Succeeded;
        item.error_code = None;
        item.error_message = None;
        item.next_attempt_at = 0;
        item.updated_at = now;
    }
    service
        .persist_item(item)
        .map_err(|error| CoreError::Invalid(error.to_string()))?;
    if matches!(execution, ItemExecution::Succeeded) {
        Ok(ItemExecution::SucceededPersisted)
    } else {
        Ok(execution)
    }
}

fn copied_bytes(stage: &Path, target: &Path) -> u64 {
    std::fs::metadata(target)
        .or_else(|_| std::fs::metadata(stage))
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
fn execute_symlink(
    service: &FileTransferService,
    record: &FileTransferJobRecord,
    item: &mut FileTransferItem,
    cancel: &CancelToken,
    options: &TransferJobOptions,
    inner: &Arc<Inner>,
    completed_bytes: u64,
    now: i64,
) -> Result<ItemExecution, CoreError> {
    let _ = inner;
    let _ = completed_bytes;
    let transfer_options = TransferOptions {
        overwrite: match item.collision_decision.as_deref() {
            Some("replace") => OverwriteMode::Overwrite,
            _ => OverwriteMode::Fail,
        },
        preserve_times: options.preserve_times,
        preserve_permissions: options.preserve_permissions,
        keep_symlinks: true,
        verify: options.verify,
        buffer_size: options.buffer_size,
        rate_limit_bytes_per_sec: options.rate_limit_bytes_per_sec,
        rate_limit_control: live_rate_control(inner, record.id),
        fault: options.fault,
        force_cross_device: options.force_cross_device,
        ..Default::default()
    };
    let outcome = ops::copy(
        &item.source_path,
        &item.target_path,
        &transfer_options,
        cancel,
        None,
    )?;
    item.size_bytes = outcome.bytes;
    item.updated_at = now;
    if record.kind == TransferKind::Copy || item.source_path != item.source_root {
        item.published = record.kind == TransferKind::Copy;
        return Ok(ItemExecution::Succeeded);
    }
    item.published = true;
    item.state = TransferItemState::Published;
    service
        .persist_item(item)
        .map_err(|error| CoreError::Invalid(error.to_string()))?;
    remove_source_after_publish(service, record, item, cancel, options, now)
}

fn remove_source_after_publish(
    service: &FileTransferService,
    record: &FileTransferJobRecord,
    item: &mut FileTransferItem,
    cancel: &CancelToken,
    options: &TransferJobOptions,
    now: i64,
) -> Result<ItemExecution, CoreError> {
    cancel.checkpoint()?;
    if item.cleanup_claim_path.is_some() {
        reconcile_cleanup_claim(item, now);
        service
            .persist_item(item)
            .map_err(|error| CoreError::Invalid(error.to_string()))?;
        if item.state == TransferItemState::Failed {
            return Ok(ItemExecution::Failure(ItemFailure {
                code: item
                    .error_code
                    .clone()
                    .unwrap_or_else(|| "recovery_uncertain".into()),
                message: item.error_message.clone().unwrap_or_default(),
                class: FailureClass::NonRetryable,
            }));
        }
    }
    if let Err(error) = validate_destination_volume(record) {
        return Ok(ItemExecution::Failure(ItemFailure {
            code: error.code().to_string(),
            message: error.message().to_string(),
            class: FailureClass::NonRetryable,
        }));
    }
    let target_exists = std::fs::symlink_metadata(&item.target_path).is_ok();
    let target_verified = target_exists && target_matches_published_snapshot(item);
    let source_metadata = match std::fs::symlink_metadata(&item.source_path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Ok(ItemExecution::Failure(ItemFailure {
                code: "both_copies_remain".into(),
                message: format!(
                    "Destination published but source {} could not be inspected: {error}; preserved for review",
                    item.source_path.display()
                ),
                class: FailureClass::NonRetryable,
            }));
        }
    };
    let Some(metadata) = source_metadata else {
        if target_verified {
            item.source_removed = true;
            item.stage_path = None;
            item.backup_path = None;
            item.cleanup_claim_path = None;
            item.updated_at = now;
            let _ = (service, record);
            return Ok(ItemExecution::Succeeded);
        }
        return Ok(ItemExecution::Failure(ItemFailure {
            code: "recovery_uncertain".into(),
            message: "Source is absent and the published destination cannot be verified; review required.".into(),
            class: FailureClass::NonRetryable,
        }));
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        return Ok(ItemExecution::Failure(ItemFailure {
            code: "recovery_uncertain".into(),
            message: "Single-file source cleanup found a directory; preserved for explicit review."
                .into(),
            class: FailureClass::NonRetryable,
        }));
    }
    if let Some(stored) = &item.source_snapshot
        && let Ok(expected) = serde_json::from_str::<PathSnapshot>(stored)
    {
        let current = snapshot_path(&item.source_path);
        if current != expected {
            return Ok(ItemExecution::Failure(ItemFailure {
                code: "source_changed_after_publish".into(),
                message: format!(
                    "Destination version is preserved at {}; source {} changed and is preserved there for review",
                    item.target_path.display(),
                    item.source_path.display()
                ),
                class: FailureClass::NonRetryable,
            }));
        }
    }
    if !target_verified {
        return Ok(ItemExecution::Failure(ItemFailure {
            code: "verification_failed".into(),
            message: format!(
                "Published destination {} is missing or changed identity; source preserved at {}",
                item.target_path.display(),
                item.source_path.display()
            ),
            class: FailureClass::NonRetryable,
        }));
    }
    if let Err(error) = ops::verify_tree_equal(&item.source_path, &item.target_path) {
        return Ok(ItemExecution::Failure(ItemFailure {
            code: "verification_failed".into(),
            message: format!(
                "Published destination {} did not verify; source preserved at {}: {error}",
                item.target_path.display(),
                item.source_path.display()
            ),
            class: FailureClass::NonRetryable,
        }));
    }
    if options.fault == Some(TransferFault::FailSourceCleanup) {
        return Ok(ItemExecution::Failure(ItemFailure {
            code: "both_copies_remain".into(),
            message: "Destination published but source cleanup failed; both copies remain.".into(),
            class: FailureClass::NonRetryable,
        }));
    }
    if let Err(error) = validate_destination_volume(record) {
        return Ok(ItemExecution::Failure(ItemFailure {
            code: error.code().to_string(),
            message: format!(
                "{}; source retained because destination identity changed before removal",
                error.message()
            ),
            class: FailureClass::NonRetryable,
        }));
    }
    let expected_state =
        expected_source_state(item).unwrap_or_else(|| ops::file_state(&item.source_path));
    let expected_counterpart = ops::file_state(&item.target_path);
    let claim_path = ops::cleanup_claim_path(&item.source_path);
    item.cleanup_claim_path = Some(claim_path.clone());
    item.updated_at = now;
    service
        .persist_item(item)
        .map_err(|error| CoreError::Invalid(error.to_string()))?;
    call_cleanup_hook(&item.source_path);
    if cancel.is_cancelled() {
        item.cleanup_claim_path = None;
        item.updated_at = now;
        let _ = service.persist_item(item);
        return Err(CoreError::Cancelled);
    }
    let outcome = match ops::remove_verified_file_object(
        &item.source_path,
        &expected_state,
        &item.target_path,
        Some(&expected_counterpart),
        &claim_path,
        cancel,
    ) {
        Ok(outcome) => outcome,
        Err(error) if error.is_cancelled() => {
            item.cleanup_claim_path = None;
            item.updated_at = now;
            let _ = service.persist_item(item);
            return Err(error);
        }
        Err(error) => {
            if std::fs::symlink_metadata(&claim_path).is_err() {
                item.cleanup_claim_path = None;
                item.updated_at = now;
                let _ = service.persist_item(item);
            }
            return Err(error);
        }
    };
    match outcome {
        ops::ClaimedSourceResult::Removed => {
            item.source_removed = true;
            item.stage_path = None;
            item.backup_path = None;
            item.cleanup_claim_path = None;
            item.updated_at = now;
            let _ = service;
            Ok(ItemExecution::Succeeded)
        }
        ops::ClaimedSourceResult::Absent => {
            item.cleanup_claim_path = None;
            item.updated_at = now;
            if target_verified {
                item.source_removed = true;
                item.stage_path = None;
                item.backup_path = None;
                Ok(ItemExecution::Succeeded)
            } else {
                Ok(ItemExecution::Failure(ItemFailure {
                    code: "recovery_uncertain".into(),
                    message: format!(
                        "Source disappeared during cleanup and destination {} evidence did not match; review required",
                        item.target_path.display()
                    ),
                    class: FailureClass::NonRetryable,
                }))
            }
        }
        ops::ClaimedSourceResult::Restored { at, detail } => {
            item.cleanup_claim_path = None;
            item.updated_at = now;
            let code = if detail.contains("published counterpart") {
                "verification_failed"
            } else {
                "source_changed_after_publish"
            };
            Ok(ItemExecution::Failure(ItemFailure {
                code: code.into(),
                message: format!(
                    "Source cleanup preserved a different or unpublishable version at {}; published destination evidence remains at {}: {detail}",
                    at.display(),
                    item.target_path.display()
                ),
                class: FailureClass::NonRetryable,
            }))
        }
        ops::ClaimedSourceResult::ReplacedAfterClaim {
            source_path,
            detail,
        } => {
            item.cleanup_claim_path = None;
            item.updated_at = now;
            Ok(ItemExecution::Failure(ItemFailure {
                code: "source_changed_after_publish".into(),
                message: format!(
                    "A newer source version was preserved at {}; the verified published version remains at {}: {detail}",
                    source_path.display(),
                    item.target_path.display()
                ),
                class: FailureClass::NonRetryable,
            }))
        }
        ops::ClaimedSourceResult::Conflict {
            preserved_at,
            original,
            detail,
        } => {
            item.cleanup_claim_path = Some(preserved_at.clone());
            item.updated_at = now;
            Ok(ItemExecution::Failure(ItemFailure {
                code: "recovery_conflict".into(),
                message: format!(
                    "Source cleanup conflict: original source path {} is occupied; claimed version preserved at {}; published destination evidence at {}: {detail}",
                    original.display(),
                    preserved_at.display(),
                    item.target_path.display()
                ),
                class: FailureClass::NonRetryable,
            }))
        }
        ops::ClaimedSourceResult::Preserved {
            preserved_at,
            detail,
        } => {
            item.cleanup_claim_path = Some(preserved_at.clone());
            item.updated_at = now;
            Ok(ItemExecution::Failure(ItemFailure {
                code: "both_copies_remain".into(),
                message: format!(
                    "Source preserved at {}; published destination evidence at {}: {detail}",
                    preserved_at.display(),
                    item.target_path.display()
                ),
                class: FailureClass::NonRetryable,
            }))
        }
    }
}

fn handle_published_recovery(
    service: &FileTransferService,
    record: &FileTransferJobRecord,
    item: &mut FileTransferItem,
    cancel: &CancelToken,
    options: &TransferJobOptions,
    inner: &Arc<Inner>,
    completed_bytes: u64,
) -> Result<(), TransferError> {
    let _ = (inner, completed_bytes);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if item.cleanup_claim_path.is_some() {
        reconcile_cleanup_claim(item, now);
        service.persist_item(item)?;
        if item.state == TransferItemState::Failed {
            return Ok(());
        }
    }
    let source_exists = std::fs::symlink_metadata(&item.source_path).is_ok();
    let target_exists = std::fs::symlink_metadata(&item.target_path).is_ok();
    if item.recovery_phase == "none" && source_exists && target_exists {
        // Legacy v20 Published intent is not proof of publication; never delete a source because
        // the destination happens to have equal bytes.
        item.state = TransferItemState::Failed;
        item.error_code = Some("recovery_uncertain".into());
        item.error_message = Some(
            "Legacy publication intent cannot prove the destination came from this source; both copies preserved for review."
                .into(),
        );
        item.updated_at = now;
        service.persist_item(item)?;
        return Ok(());
    }
    if !source_exists && target_exists {
        if target_matches_published_snapshot(item) {
            item.source_removed = true;
            item.state = TransferItemState::Succeeded;
            item.error_code = None;
            item.error_message = None;
            item.stage_path = None;
            item.backup_path = None;
            item.updated_at = now;
        } else {
            item.state = TransferItemState::Failed;
            item.error_code = Some("recovery_uncertain".into());
            item.error_message = Some(
                "Source is missing but the published destination evidence changed; review required."
                    .into(),
            );
            item.updated_at = now;
        }
        service.persist_item(item)?;
        return Ok(());
    }
    if source_exists && !target_exists {
        // Publication never happened (crash before rename); restart this item from zero.
        item.published = false;
        item.state = TransferItemState::Queued;
        item.stage_path = None;
        item.backup_path = None;
        item.updated_at = now;
        service.persist_item(item)?;
        return Ok(());
    }
    if !source_exists && !target_exists {
        item.state = TransferItemState::Failed;
        item.error_code = Some("recovery_uncertain".into());
        item.error_message = Some(
            "Neither source nor destination exists; recovery requires explicit review.".into(),
        );
        item.updated_at = now;
        service.persist_item(item)?;
        return Ok(());
    }
    // Both exist: publication was durably confirmed before this phase. Recheck destination
    // identity/evidence and source content before deleting anything.
    if let Err(error) = validate_destination_volume(record) {
        item.state = TransferItemState::Failed;
        item.error_code = Some(error.code().to_string());
        item.error_message = Some(error.message().to_string());
        item.updated_at = now;
        service.persist_item(item)?;
        return Ok(());
    }
    if !target_matches_published_snapshot(item) {
        item.state = TransferItemState::Failed;
        item.error_code = Some("recovery_uncertain".into());
        item.error_message = Some(
            "Published destination changed after confirmation; source preserved for review.".into(),
        );
        item.updated_at = now;
        service.persist_item(item)?;
        return Ok(());
    }
    if let Err(error) = ops::verify_tree_equal(&item.source_path, &item.target_path) {
        item.state = TransferItemState::Failed;
        item.error_code = Some("verification_failed".into());
        item.error_message = Some(format!(
            "published destination did not verify; source retained: {error}"
        ));
        item.updated_at = now;
        service.persist_item(item)?;
        return Ok(());
    }
    let execution = remove_source_after_publish(service, record, item, cancel, options, now)
        .map_err(|error| TransferError::new("source_cleanup_error", error.to_string()))?;
    match execution {
        ItemExecution::Succeeded => {
            item.state = TransferItemState::Succeeded;
            item.error_code = None;
            item.error_message = None;
        }
        ItemExecution::Failure(failure) => {
            item.state = TransferItemState::Failed;
            item.error_code = Some(failure.code);
            item.error_message = Some(failure.message);
        }
        _ => {}
    }
    item.updated_at = now;
    service.persist_item(item)?;
    Ok(())
}

static PLANNING_DELAY_FOR_TEST: Mutex<Option<(PathBuf, std::time::Duration)>> = Mutex::new(None);

/// Test-only deterministic delay applied while planning a matching source path (used to observe
/// that GUI callers move planning off the UI thread).
#[doc(hidden)]
pub fn set_planning_delay_for_test(prefix: Option<(PathBuf, std::time::Duration)>) {
    *PLANNING_DELAY_FOR_TEST
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = prefix;
}

fn maybe_delay_planning(source: &Path, cancel: &CancelToken) -> CoreResult<()> {
    let delay = PLANNING_DELAY_FOR_TEST
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some((prefix, duration)) = delay
        && source.starts_with(prefix)
    {
        // Sleep in short slices so cancellation during a slow enumeration/delay is prompt even
        // though the surrounding directory OS call itself is not interruptible.
        let deadline = std::time::Instant::now() + duration;
        loop {
            cancel.check()?;
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            std::thread::sleep((deadline - now).min(std::time::Duration::from_millis(10)));
        }
    }
    cancel.check()
}

#[doc(hidden)]
pub type TransferEventHook = Arc<dyn Fn(&str, u64) + Send + Sync>;

fn transfer_event_hook() -> &'static Mutex<Option<TransferEventHook>> {
    static HOOK: std::sync::OnceLock<Mutex<Option<TransferEventHook>>> = std::sync::OnceLock::new();
    HOOK.get_or_init(|| Mutex::new(None))
}

/// Test-only observer for transfer lifecycle events (`worker_start`, `yield`, `worker_exit`).
#[doc(hidden)]
pub fn set_transfer_event_hook_for_test(hook: Option<TransferEventHook>) {
    *transfer_event_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = hook;
}

fn emit_transfer_event_for_test(event: &str, job_id: u64) {
    let hook = transfer_event_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook(event, job_id);
    }
}

#[doc(hidden)]
pub type DispatchBeforeClaimHook = Arc<dyn Fn(u64) + Send + Sync>;

fn dispatch_before_claim_hook() -> &'static Mutex<Option<DispatchBeforeClaimHook>> {
    static HOOK: std::sync::OnceLock<Mutex<Option<DispatchBeforeClaimHook>>> =
        std::sync::OnceLock::new();
    HOOK.get_or_init(|| Mutex::new(None))
}

/// Test-only barrier reached after a dispatch slot is reserved but before the durable claim.
#[doc(hidden)]
pub fn set_dispatch_before_claim_hook_for_test(hook: Option<DispatchBeforeClaimHook>) {
    *dispatch_before_claim_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = hook;
}

fn call_dispatch_before_claim_hook_for_test(job_id: u64) {
    let hook = dispatch_before_claim_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook(job_id);
    }
}

#[doc(hidden)]
pub type WorkerLaunchFailureHook = Arc<dyn Fn(u64) -> bool + Send + Sync>;

fn worker_launch_failure_hook() -> &'static Mutex<Option<WorkerLaunchFailureHook>> {
    static HOOK: std::sync::OnceLock<Mutex<Option<WorkerLaunchFailureHook>>> =
        std::sync::OnceLock::new();
    HOOK.get_or_init(|| Mutex::new(None))
}

/// Test-only injection of a worker-thread launch failure for a selected job id.
#[doc(hidden)]
pub fn set_worker_launch_failure_hook_for_test(hook: Option<WorkerLaunchFailureHook>) {
    *worker_launch_failure_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = hook;
}

fn should_fail_worker_launch_for_test(job_id: u64) -> bool {
    let hook = worker_launch_failure_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    hook.is_some_and(|hook| hook(job_id))
}

#[doc(hidden)]
pub type PlanningCommitHook = Arc<dyn Fn(&Path) + Send + Sync>;

fn planning_commit_hook() -> &'static Mutex<Option<PlanningCommitHook>> {
    static HOOK: std::sync::OnceLock<Mutex<Option<PlanningCommitHook>>> =
        std::sync::OnceLock::new();
    HOOK.get_or_init(|| Mutex::new(None))
}

/// Test-only barrier called after a job is committed to storage but before planning returns it.
#[doc(hidden)]
pub fn set_planning_commit_hook_for_test(hook: Option<PlanningCommitHook>) {
    *planning_commit_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = hook;
}

fn call_planning_commit_hook_for_test(destination: &Path) {
    let hook = planning_commit_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook(destination);
    }
}

#[doc(hidden)]
pub type PlanningEntryHook = Arc<dyn Fn(&Path) + Send + Sync>;

fn planning_entry_hook() -> &'static Mutex<Option<PlanningEntryHook>> {
    static HOOK: std::sync::OnceLock<Mutex<Option<PlanningEntryHook>>> = std::sync::OnceLock::new();
    HOOK.get_or_init(|| Mutex::new(None))
}

/// Test-only hook called once per directory entry examined during planning.
#[doc(hidden)]
pub fn set_planning_entry_hook_for_test(hook: Option<PlanningEntryHook>) {
    *planning_entry_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = hook;
}

fn call_planning_entry_hook_for_test(directory: &Path) {
    let hook = planning_entry_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook(directory);
    }
}

#[doc(hidden)]
pub type CleanupHook = Arc<dyn Fn(&Path) + Send + Sync>;

fn cleanup_hook() -> &'static Mutex<Option<CleanupHook>> {
    static HOOK: std::sync::OnceLock<Mutex<Option<CleanupHook>>> = std::sync::OnceLock::new();
    HOOK.get_or_init(|| Mutex::new(None))
}

/// Test-only hook called immediately before each source entry removal during verified cleanup.
#[doc(hidden)]
pub fn set_cleanup_hook_for_test(hook: Option<CleanupHook>) {
    *cleanup_hook().lock().unwrap_or_else(|p| p.into_inner()) = hook;
}

fn call_cleanup_hook(path: &Path) {
    let hook = cleanup_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook(path);
    }
}

#[derive(Default)]
struct RuntimeCleanupReport {
    removed_files: u64,
    removed_dirs: u64,
    absent: u64,
    retained: Vec<(PathBuf, String)>,
    errors: Vec<String>,
    cancelled: bool,
}

fn destination_manifest_matches(items: &[FileTransferItem], source_root: &Path) -> bool {
    let mut seen = 0usize;
    for item in items.iter().filter(|item| item.source_root == source_root) {
        match item.kind.as_str() {
            "file" | "symlink" => {
                if item.state != TransferItemState::Succeeded {
                    return false;
                }
                seen += 1;
                match std::fs::symlink_metadata(&item.target_path) {
                    Ok(metadata) => {
                        if item.kind == "file"
                            && item.size_bytes > 0
                            && metadata.len() != item.size_bytes
                        {
                            return false;
                        }
                    }
                    Err(_) => return false,
                }
            }
            "dir" => {
                if item.state != TransferItemState::Succeeded
                    && !(item.source_path == item.source_root
                        && matches!(
                            item.state,
                            TransferItemState::Published | TransferItemState::Succeeded
                        ))
                {
                    return false;
                }
                if std::fs::symlink_metadata(&item.target_path).is_err() {
                    return false;
                }
            }
            _ => {}
        }
    }
    seen > 0
        || items.iter().any(|item| {
            item.kind == "dir"
                && item.source_root == source_root
                && item.source_path == source_root
                && std::fs::symlink_metadata(&item.target_path).is_ok()
        })
}

#[allow(clippy::too_many_arguments)]
fn cleanup_verified_runtime_dir(
    service: &FileTransferService,
    record: &FileTransferJobRecord,
    src_dir: &Path,
    relative: &Path,
    expected: &BTreeMap<PathBuf, &FileTransferItem>,
    allowed_dirs: &std::collections::BTreeSet<PathBuf>,
    cancel: &CancelToken,
    options: &TransferJobOptions,
    report: &mut RuntimeCleanupReport,
    nested_injected: &mut bool,
) -> Result<bool, TransferError> {
    if cancel.is_cancelled() {
        report.cancelled = true;
        return Ok(false);
    }
    if options.fault == Some(TransferFault::AddSourceChildDuringNestedCleanup)
        && !*nested_injected
        && !relative.as_os_str().is_empty()
    {
        let _ = std::fs::write(
            src_dir.join(".rcux-injected-new-child"),
            b"new child during cleanup",
        );
        *nested_injected = true;
    }
    let entries = match std::fs::read_dir(src_dir) {
        Ok(entries) => entries,
        Err(error) => {
            report
                .errors
                .push(format!("{}: {error}", src_dir.display()));
            report.retained.push((
                src_dir.to_path_buf(),
                format!("source directory could not be read: {error}"),
            ));
            return Ok(false);
        }
    };
    for entry in entries {
        if cancel.is_cancelled() {
            report.cancelled = true;
            return Ok(false);
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                report
                    .errors
                    .push(format!("{}: {error}", src_dir.display()));
                report
                    .retained
                    .push((src_dir.to_path_buf(), error.to_string()));
                continue;
            }
        };
        let path = entry.path();
        let rel = relative.join(entry.file_name());
        let md = match std::fs::symlink_metadata(&path) {
            Ok(md) => md,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                report.absent += 1;
                continue;
            }
            Err(error) => {
                report.errors.push(format!("{}: {error}", path.display()));
                report.retained.push((path, error.to_string()));
                continue;
            }
        };
        let is_dir = md.is_dir() && !md.file_type().is_symlink();
        if is_dir {
            if !allowed_dirs.contains(&path) {
                report.retained.push((
                    path.clone(),
                    "untracked or newly added directory; preserved without copying or deleting"
                        .into(),
                ));
                continue;
            }
            match cleanup_verified_runtime_dir(
                service,
                record,
                &path,
                &rel,
                expected,
                allowed_dirs,
                cancel,
                options,
                report,
                nested_injected,
            ) {
                Ok(true) => report.removed_dirs += 1,
                Ok(false) => {}
                Err(error) => return Err(error),
            }
            continue;
        }
        let Some(item) = expected.get(&path) else {
            report.retained.push((
                path.clone(),
                "untracked or newly added child; not copied and preserved".into(),
            ));
            continue;
        };
        if item.state != TransferItemState::Succeeded {
            report.retained.push((
                path.clone(),
                format!(
                    "planned item is not verified successful ({:?}); preserved",
                    item.state
                ),
            ));
            continue;
        }
        if let Some(stored) = &item.source_snapshot
            && let Ok(expected_snapshot) = serde_json::from_str::<PathSnapshot>(stored)
            && snapshot_path(&path) != expected_snapshot
        {
            report.retained.push((
                path.clone(),
                "source entry changed after verification; preserved".into(),
            ));
            continue;
        }
        validate_destination_volume(record)?;
        if std::fs::symlink_metadata(&item.target_path).is_err() {
            report.retained.push((
                path.clone(),
                "published counterpart is missing; source preserved".into(),
            ));
            continue;
        }
        if let Err(error) = ops::verify_tree_equal(&path, &item.target_path) {
            report.retained.push((
                path.clone(),
                format!("published counterpart did not verify: {error}"),
            ));
            continue;
        }
        let expected_state = expected_source_state(item).unwrap_or_else(|| ops::file_state(&path));
        let expected_counterpart = ops::file_state(&item.target_path);
        let claim_path = ops::cleanup_claim_path(&path);
        let mut persisted_item = (*item).clone();
        persisted_item.cleanup_claim_path = Some(claim_path.clone());
        persisted_item.updated_at = runtime_now_secs();
        service.persist_item(&persisted_item)?;
        call_cleanup_hook(&path);
        if cancel.is_cancelled() {
            persisted_item.cleanup_claim_path = None;
            persisted_item.updated_at = runtime_now_secs();
            let _ = service.persist_item(&persisted_item);
            report.cancelled = true;
            return Ok(false);
        }
        let outcome = match ops::remove_verified_file_object(
            &path,
            &expected_state,
            &item.target_path,
            Some(&expected_counterpart),
            &claim_path,
            cancel,
        ) {
            Ok(outcome) => outcome,
            Err(error) if error.is_cancelled() => {
                persisted_item.cleanup_claim_path = None;
                persisted_item.updated_at = runtime_now_secs();
                let _ = service.persist_item(&persisted_item);
                report.cancelled = true;
                return Ok(false);
            }
            Err(error) => {
                if std::fs::symlink_metadata(&claim_path).is_err() {
                    persisted_item.cleanup_claim_path = None;
                    persisted_item.updated_at = runtime_now_secs();
                    let _ = service.persist_item(&persisted_item);
                }
                return Err(TransferError::new(
                    "source_cleanup_error",
                    error.to_string(),
                ));
            }
        };
        persisted_item.updated_at = runtime_now_secs();
        match outcome {
            ops::ClaimedSourceResult::Removed => {
                persisted_item.cleanup_claim_path = None;
                service.persist_item(&persisted_item)?;
                report.removed_files += 1;
            }
            ops::ClaimedSourceResult::Absent => {
                persisted_item.cleanup_claim_path = None;
                service.persist_item(&persisted_item)?;
                report.absent += 1;
            }
            ops::ClaimedSourceResult::Restored { at, detail } => {
                persisted_item.cleanup_claim_path = None;
                let message = format!(
                    "source replacement preserved at {}; published counterpart {} remains: {detail}",
                    at.display(),
                    item.target_path.display()
                );
                persisted_item.warnings.push(message.clone());
                service.persist_item(&persisted_item)?;
                report.retained.push((at, message));
            }
            ops::ClaimedSourceResult::ReplacedAfterClaim {
                source_path,
                detail,
            } => {
                persisted_item.cleanup_claim_path = None;
                let message = format!(
                    "new source version preserved at {}; published counterpart {} remains: {detail}",
                    source_path.display(),
                    item.target_path.display()
                );
                persisted_item.warnings.push(message.clone());
                service.persist_item(&persisted_item)?;
                report.retained.push((source_path, message));
            }
            ops::ClaimedSourceResult::Conflict {
                preserved_at,
                original,
                detail,
            } => {
                persisted_item.cleanup_claim_path = Some(preserved_at.clone());
                let message = format!(
                    "source conflict at {}: claimed version preserved at {}; published counterpart {} remains: {detail}",
                    original.display(),
                    preserved_at.display(),
                    item.target_path.display()
                );
                persisted_item.warnings.push(message.clone());
                service.persist_item(&persisted_item)?;
                report.errors.push(message.clone());
                report.retained.push((preserved_at, message));
            }
            ops::ClaimedSourceResult::Preserved {
                preserved_at,
                detail,
            } => {
                persisted_item.cleanup_claim_path = Some(preserved_at.clone());
                let message = format!(
                    "source preserved at {}; published counterpart {} remains: {detail}",
                    preserved_at.display(),
                    item.target_path.display()
                );
                persisted_item.warnings.push(message.clone());
                service.persist_item(&persisted_item)?;
                report.retained.push((preserved_at, message));
            }
        }
    }
    if cancel.is_cancelled() {
        report.cancelled = true;
        return Ok(false);
    }
    match std::fs::read_dir(src_dir) {
        Ok(mut remaining) => {
            if remaining.next().is_some() {
                if !report.retained.iter().any(|(path, _)| path == src_dir) {
                    report.retained.push((
                        src_dir.to_path_buf(),
                        "directory not empty; uncertain entries preserved".into(),
                    ));
                }
                return Ok(false);
            }
        }
        Err(error) => {
            report
                .errors
                .push(format!("{}: {error}", src_dir.display()));
            report
                .retained
                .push((src_dir.to_path_buf(), error.to_string()));
            return Ok(false);
        }
    }
    validate_destination_volume(record)?;
    call_cleanup_hook(src_dir);
    if cancel.is_cancelled() {
        report.cancelled = true;
        return Ok(false);
    }
    match std::fs::remove_dir(src_dir) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            report.absent += 1;
            Ok(true)
        }
        Err(error) => {
            report
                .errors
                .push(format!("{}: {error}", src_dir.display()));
            report
                .retained
                .push((src_dir.to_path_buf(), error.to_string()));
            Ok(false)
        }
    }
}

fn precheck_published_cleanup_dir(
    src_dir: &Path,
    expected: &BTreeMap<PathBuf, &FileTransferItem>,
    allowed_dirs: &std::collections::BTreeSet<PathBuf>,
) -> Result<(), (String, String)> {
    let entries = std::fs::read_dir(src_dir).map_err(|error| {
        (
            "source_incomplete".to_string(),
            format!(
                "Source directory {} could not be read ({error}); source retained and destination preserved",
                src_dir.display()
            ),
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            (
                "source_incomplete".to_string(),
                format!(
                    "Source directory {} could not be listed completely ({error}); source retained",
                    src_dir.display()
                ),
            )
        })?;
        let path = entry.path();
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err((
                    "source_incomplete".to_string(),
                    format!(
                        "Source entry {} could not be inspected ({error}); source retained",
                        path.display()
                    ),
                ));
            }
        };
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            if !allowed_dirs.contains(&path) {
                return Err((
                    "source_changed".to_string(),
                    format!(
                        "Source tree contains untracked or newly added directory {}; preserved without deleting remaining verified entries",
                        path.display()
                    ),
                ));
            }
            precheck_published_cleanup_dir(&path, expected, allowed_dirs)?;
            continue;
        }
        let Some(item) = expected.get(&path) else {
            return Err((
                "source_changed".to_string(),
                format!(
                    "Source tree contains untracked or newly added child {}; not copied and preserved",
                    path.display()
                ),
            ));
        };
        if item.state != TransferItemState::Succeeded {
            return Err((
                "source_incomplete".to_string(),
                format!(
                    "Source entry {} is not verified successful ({:?}); preserved",
                    path.display(),
                    item.state
                ),
            ));
        }
        if let Some(stored) = &item.source_snapshot
            && let Ok(expected_snapshot) = serde_json::from_str::<PathSnapshot>(stored)
            && snapshot_path(&path) != expected_snapshot
        {
            return Err((
                "source_changed".to_string(),
                format!(
                    "Source entry {} changed after verification; preserved",
                    path.display()
                ),
            ));
        }
        match std::fs::symlink_metadata(&item.target_path) {
            Ok(_) => {}
            Err(_) => {
                return Err((
                    "verification_failed".to_string(),
                    format!(
                        "Published counterpart {} for {} is missing; source retained",
                        item.target_path.display(),
                        path.display()
                    ),
                ));
            }
        }
        if let Err(error) = ops::verify_tree_equal(&path, &item.target_path) {
            return Err((
                "verification_failed".to_string(),
                format!(
                    "Published counterpart {} for {} did not verify ({error}); source retained",
                    item.target_path.display(),
                    path.display()
                ),
            ));
        }
    }
    Ok(())
}

fn handle_directory_cleanup(
    service: &FileTransferService,
    record: &FileTransferJobRecord,
    item: &mut FileTransferItem,
    all_items: &[FileTransferItem],
    cancel: &CancelToken,
    options: &TransferJobOptions,
) -> Result<(), TransferError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let metadata = match std::fs::symlink_metadata(&item.source_path) {
        Ok(md) => md,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Reconcile instead of guessing: missing source succeeds only when published
            // destination evidence matches every planned item.
            let destination_ok = std::fs::symlink_metadata(&item.target_path)
                .is_ok_and(|md| md.is_dir() && !md.file_type().is_symlink())
                && destination_manifest_matches(all_items, &item.source_root);
            if destination_ok {
                item.source_removed = true;
                item.state = TransferItemState::Succeeded;
                item.error_code = None;
                item.error_message = None;
                item.updated_at = now;
            } else {
                item.state = TransferItemState::Failed;
                item.error_code = Some("recovery_uncertain".into());
                item.error_message = Some(
                    "Source is absent but the published destination evidence could not be verified; review required."
                        .into(),
                );
                item.updated_at = now;
            }
            return Ok(());
        }
        Err(error) => {
            item.state = TransferItemState::Failed;
            item.error_code = Some("source_unavailable".into());
            item.error_message = Some(format!(
                "Source cleanup could not access {}: {error}; source retained and destination preserved",
                item.source_path.display()
            ));
            item.updated_at = now;
            return Ok(());
        }
    };
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        item.state = TransferItemState::Failed;
        item.error_code = Some("recovery_uncertain".into());
        item.error_message = Some(
            "Cleanup expected a source directory but found another type; preserved for review."
                .into(),
        );
        item.updated_at = now;
        return Ok(());
    }
    if let Err(error) = validate_destination_volume(record) {
        item.state = TransferItemState::Failed;
        item.error_code = Some(error.code().to_string());
        item.error_message = Some(error.message().to_string());
        item.updated_at = now;
        return Ok(());
    }
    if options.fault == Some(TransferFault::AddSourceChildDuringMove) {
        let _ = std::fs::write(
            item.source_path.join(".rcux-injected-new-child"),
            b"new child",
        );
    }
    if item.state != TransferItemState::Published {
        if let Some(stored) = &item.source_snapshot
            && let Ok(expected_fingerprint) = serde_json::from_str::<String>(stored)
        {
            match ops::tree_fingerprint(&item.source_path) {
                Ok(current) if current == expected_fingerprint => {}
                Ok(_) => {
                    item.state = TransferItemState::Failed;
                    item.error_code = Some("source_changed".into());
                    item.error_message = Some(
                        "Source tree changed (new or modified children); source retained and both copies remain.".into(),
                    );
                    item.updated_at = now;
                    return Ok(());
                }
                Err(error) => {
                    item.state = TransferItemState::Failed;
                    item.error_code = Some("source_incomplete".into());
                    item.error_message = Some(format!(
                        "Source tree could not be re-read completely; source retained: {error}"
                    ));
                    item.updated_at = now;
                    return Ok(());
                }
            }
        }
        if let Err(error) = ops::verify_tree_equal(&item.source_path, &item.target_path) {
            item.state = TransferItemState::Failed;
            item.error_code = Some("verification_failed".into());
            item.error_message = Some(format!(
                "Destination tree did not verify; source retained: {error}"
            ));
            item.updated_at = now;
            return Ok(());
        }
    }
    if options.fault == Some(TransferFault::FailSourceCleanup) {
        item.state = TransferItemState::Failed;
        item.error_code = Some("both_copies_remain".into());
        item.error_message =
            Some("Destination published but source cleanup failed; both copies remain.".into());
        item.updated_at = now;
        return Ok(());
    }
    let mut expected: BTreeMap<PathBuf, &FileTransferItem> = BTreeMap::new();
    let mut allowed_dirs = std::collections::BTreeSet::new();
    for other in all_items
        .iter()
        .filter(|other| other.source_root == item.source_root)
    {
        if other.kind == "dir" {
            if other.state == TransferItemState::Succeeded
                || (other.source_path == item.source_root
                    && matches!(
                        other.state,
                        TransferItemState::Published | TransferItemState::Succeeded
                    ))
            {
                allowed_dirs.insert(other.source_path.clone());
            }
        } else if matches!(other.kind.as_str(), "file" | "symlink") {
            expected.insert(other.source_path.clone(), other);
        }
    }
    allowed_dirs.insert(item.source_path.clone());
    if item.state == TransferItemState::Published
        && let Err((code, message)) =
            precheck_published_cleanup_dir(&item.source_path, &expected, &allowed_dirs)
    {
        item.state = TransferItemState::Failed;
        item.error_code = Some(code);
        item.error_message = Some(message);
        item.updated_at = now;
        return Ok(());
    }
    if options.fault == Some(TransferFault::AddSourceChildAfterVerify) {
        let _ = std::fs::write(
            item.source_path.join(".rcux-injected-new-child"),
            b"new child after verification",
        );
    }
    let mut report = RuntimeCleanupReport::default();
    let mut nested_injected = false;
    match cleanup_verified_runtime_dir(
        service,
        record,
        &item.source_path,
        Path::new(""),
        &expected,
        &allowed_dirs,
        cancel,
        options,
        &mut report,
        &mut nested_injected,
    ) {
        Ok(true) => report.removed_dirs += 1,
        Ok(false) => {}
        Err(error) => {
            item.state = TransferItemState::Failed;
            item.error_code = Some(error.code().to_string());
            item.error_message = Some(format!(
                "Source cleanup stopped: {}; source and destination preserved",
                error.message()
            ));
            item.updated_at = now;
            return Ok(());
        }
    }
    if report.cancelled || cancel.is_cancelled() {
        item.warnings.push(format!(
            "Cleanup stopped after removing {} file(s) and {} dir(s); remaining source {} preserved for explicit resume",
            report.removed_files,
            report.removed_dirs,
            item.source_path.display()
        ));
        item.updated_at = now;
        return Ok(());
    }
    if !report.retained.is_empty() || !report.errors.is_empty() {
        let sample: Vec<String> = report
            .retained
            .iter()
            .take(8)
            .map(|(path, reason)| format!("{} ({reason})", path.display()))
            .collect();
        let more = report.retained.len().saturating_sub(sample.len());
        item.state = TransferItemState::Failed;
        item.error_code = Some("cleanup_incomplete".into());
        item.error_message = Some(format!(
            "Cleanup removed {} file(s) and {} dir(s); retained {} entr{} [{}]{}; errors: {}; uncertain source entries and destination copies remain",
            report.removed_files,
            report.removed_dirs,
            report.retained.len(),
            if report.retained.len() == 1 {
                "y"
            } else {
                "ies"
            },
            sample.join("; "),
            if more > 0 {
                format!("; and {more} more")
            } else {
                String::new()
            },
            if report.errors.is_empty() {
                "none".to_string()
            } else {
                report.errors.join(" | ")
            }
        ));
        item.updated_at = now;
        return Ok(());
    }
    item.source_removed = true;
    item.state = TransferItemState::Succeeded;
    item.error_code = None;
    item.error_message = None;
    item.updated_at = now;
    Ok(())
}

#[cfg(test)]
mod tests;
