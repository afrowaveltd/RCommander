//! HF.3 durable streaming downloads, review receipts and atomic publication.
//!
//! The downloader owns no network stack: a bounded streaming transport is injected
//! (the desktop adapter uses the existing EgressBroker). Data is written directly to
//! staging on the approved library volume in fixed-size chunks, with SHA-256 computed
//! while streaming, so RAM use is constant and files larger than 4 GiB use u64 offsets.

use crate::library::{
    DESCRIPTOR_NAME, LibraryDescriptor, LibraryFile, LibraryId, LibraryModel, read_descriptor,
    safe_join, validate_relative, write_descriptor,
};
use rc_llm::StreamControl;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadState {
    Queued,
    Preparing,
    Downloading,
    Paused,
    WaitingForNetwork,
    WaitingForStorage,
    WaitingForAuthorization,
    Verifying,
    Publishing,
    PublishPending,
    Completed,
    Cancelled,
    Failed,
}

impl DownloadState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }
}

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum DownloadError {
    #[error("storage is unavailable")]
    StorageUnavailable,
    #[error("insufficient space")]
    InsufficientSpace,
    #[error("authorization required or revoked")]
    Unauthorized,
    #[error("access forbidden")]
    Forbidden,
    #[error("rate limited")]
    RateLimited,
    #[error("network unavailable")]
    Network,
    #[error("request timed out")]
    Timeout,
    #[error("server error")]
    Server,
    #[error("file not found")]
    NotFound,
    #[error("range response was invalid")]
    InvalidRange,
    #[error("content length mismatch")]
    LengthMismatch,
    #[error("remote file changed during resume")]
    ValidatorChanged,
    #[error("redirect target was not approved")]
    RedirectRefused,
    #[error("approved download budget exhausted")]
    BudgetExhausted,
    #[error("explicit owner confirmation required")]
    ConfirmationRequired,
    #[error("digest mismatch")]
    DigestMismatch,
    #[error("cancelled")]
    Cancelled,
    #[error("another download already owns this target")]
    AlreadyInProgress,
    #[error("existing file differs; refusing to overwrite")]
    Collision,
    #[error("invalid receipt or binding")]
    InvalidBinding,
    #[error("invalid path")]
    InvalidPath,
    #[error("storage io failed")]
    Io,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptFile {
    pub path: String,
    pub size: u64,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkScope {
    pub origins: Vec<String>,
    pub max_bytes: u64,
    pub purpose: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptResult {
    pub state: DownloadState,
    pub transferred_bytes: u64,
    pub verified: bool,
    pub published: bool,
    pub completed_at: Option<i64>,
    pub detail: Option<String>,
}

/// Review receipt persisted before any transfer. It contains only identifiers,
/// relative paths and approved scope — never credentials, signed URLs or prompts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewReceipt {
    pub version: u32,
    pub receipt_id: String,
    pub owner: String,
    pub operation: String,
    pub repo_id: String,
    pub commit: String,
    pub variant: String,
    pub files: Vec<ReceiptFile>,
    pub license: Option<String>,
    pub license_acknowledged: bool,
    pub library_id: LibraryId,
    pub destination_root: String,
    pub required_bytes: u64,
    pub expected_free_after: Option<u64>,
    pub network: NetworkScope,
    pub created_at: i64,
    pub result: Option<ReceiptResult>,
}

impl ReviewReceipt {
    pub fn validate(&self) -> Result<(), DownloadError> {
        if self.version != 1
            || self.owner.trim().is_empty()
            || self.receipt_id.trim().is_empty()
            || self.repo_id.trim().is_empty()
            || self.commit.trim().is_empty()
            || self.files.is_empty()
        {
            return Err(DownloadError::InvalidBinding);
        }
        let total: u64 = self.files.iter().map(|f| f.size).sum();
        if total != self.required_bytes || total > self.network.max_bytes {
            return Err(DownloadError::InvalidBinding);
        }
        if self.license.is_some() && !self.license_acknowledged {
            return Err(DownloadError::InvalidBinding);
        }
        for file in &self.files {
            validate_relative(&file.path).map_err(|_| DownloadError::InvalidPath)?;
            if file.path.eq_ignore_ascii_case(DESCRIPTOR_NAME) {
                return Err(DownloadError::InvalidPath);
            }
        }
        Ok(())
    }

    pub fn save(&self, root: &Path) -> Result<(), DownloadError> {
        self.validate()?;
        let dir = root.join(".rc-receipts");
        std::fs::create_dir_all(&dir).map_err(|_| DownloadError::Io)?;
        let path = dir.join(format!("{}.json", self.receipt_id));
        let bytes = serde_json::to_vec_pretty(self).map_err(|_| DownloadError::Io)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, bytes).map_err(|_| DownloadError::Io)?;
        std::fs::rename(&tmp, &path).map_err(|_| DownloadError::Io)
    }

    pub fn load(root: &Path, receipt_id: &str) -> Result<Self, DownloadError> {
        if receipt_id.is_empty()
            || !receipt_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(DownloadError::InvalidBinding);
        }
        let path = root.join(".rc-receipts").join(format!("{receipt_id}.json"));
        let bytes = std::fs::read(path).map_err(|_| DownloadError::InvalidBinding)?;
        let receipt: Self =
            serde_json::from_slice(&bytes).map_err(|_| DownloadError::InvalidBinding)?;
        receipt.validate()?;
        Ok(receipt)
    }

    pub fn record_result(
        &mut self,
        root: &Path,
        result: ReceiptResult,
    ) -> Result<(), DownloadError> {
        self.result = Some(result);
        self.save(root)
    }

    /// Compare the approved intent with what is actually on disk after restart.
    pub fn reconcile(&self, root: &Path) -> ReconcileReport {
        let mut complete = 0usize;
        let mut present_bytes = 0u64;
        let mut verified_bytes = 0u64;
        for file in &self.files {
            let Ok(path) = safe_join(root, &file.path) else {
                continue;
            };
            if let Ok(meta) = std::fs::metadata(&path)
                && meta.is_file()
            {
                present_bytes += meta.len();
                if meta.len() == file.size {
                    if let Some(expected) = &file.sha256 {
                        if hash_file(&path).ok().as_deref() == Some(expected.as_str()) {
                            complete += 1;
                            verified_bytes += file.size;
                        }
                    } else if self.result.as_ref().is_some_and(|r| r.published) {
                        complete += 1;
                        verified_bytes += file.size;
                    }
                }
            }
        }
        ReconcileReport {
            expected_files: self.files.len(),
            complete_files: complete,
            present_bytes,
            verified_bytes,
            published: complete == self.files.len(),
            result_state: self.result.as_ref().map(|r| r.state),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconcileReport {
    pub expected_files: usize,
    pub complete_files: usize,
    pub present_bytes: u64,
    pub verified_bytes: u64,
    pub published: bool,
    pub result_state: Option<DownloadState>,
}

fn hash_file(path: &Path) -> Result<String, DownloadError> {
    let mut file = std::fs::File::open(path).map_err(|_| DownloadError::Io)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|_| DownloadError::Io)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadRequest {
    pub url: String,
    pub range: Option<(u64, u64)>,
    pub validator: Option<String>,
    pub max_bytes: u64,
    pub operation: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadHead {
    pub status: u16,
    pub content_length: Option<u64>,
    pub content_range: Option<String>,
    pub validator: Option<String>,
}

pub trait DownloadTransport {
    /// Perform one authorized streaming GET. `on_head` receives response metadata
    /// before any body chunk; `sink` receives chunks directly (bounded memory).
    fn fetch(
        &mut self,
        request: &DownloadRequest,
        control: &StreamControl,
        on_head: &mut dyn FnMut(&DownloadHead) -> Result<(), DownloadError>,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), DownloadError>,
    ) -> Result<(), DownloadError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedRange {
    StartEndTotal { start: u64, end: u64, total: u64 },
    Unsatisfied { total: u64 },
}

/// Parse `Content-Range` using 64-bit arithmetic, supporting artifacts above 4 GiB.
pub fn parse_content_range(value: &str) -> Result<ParsedRange, DownloadError> {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix("bytes */") {
        let total: u64 = rest
            .trim()
            .parse()
            .map_err(|_| DownloadError::InvalidRange)?;
        return Ok(ParsedRange::Unsatisfied { total });
    }
    let rest = value
        .strip_prefix("bytes ")
        .ok_or(DownloadError::InvalidRange)?;
    let (range, total) = rest.split_once('/').ok_or(DownloadError::InvalidRange)?;
    let total: u64 = total
        .trim()
        .parse()
        .map_err(|_| DownloadError::InvalidRange)?;
    let (start, end) = range.split_once('-').ok_or(DownloadError::InvalidRange)?;
    let start: u64 = start
        .trim()
        .parse()
        .map_err(|_| DownloadError::InvalidRange)?;
    let end: u64 = end
        .trim()
        .parse()
        .map_err(|_| DownloadError::InvalidRange)?;
    if end < start || end >= total {
        return Err(DownloadError::InvalidRange);
    }
    Ok(ParsedRange::StartEndTotal { start, end, total })
}

/// Decide how to continue given the staging bytes and a response head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeOutcome {
    AppendFrom(u64),
    RestartFromZero,
    AlreadyComplete,
}

pub fn resume_decision(
    existing_len: u64,
    expected_len: u64,
    head: &DownloadHead,
) -> Result<ResumeOutcome, DownloadError> {
    match head.status {
        200 => {
            if let Some(length) = head.content_length
                && length != expected_len
            {
                return Err(DownloadError::LengthMismatch);
            }
            Ok(ResumeOutcome::RestartFromZero)
        }
        206 => {
            let Some(range) = head.content_range.as_deref() else {
                return Err(DownloadError::InvalidRange);
            };
            match parse_content_range(range)? {
                ParsedRange::StartEndTotal { start, end, total } => {
                    if total != expected_len || end < start {
                        return Err(DownloadError::LengthMismatch);
                    }
                    if start != existing_len {
                        return Err(DownloadError::InvalidRange);
                    }
                    if end.saturating_add(1) >= total && existing_len == 0 && total == 0 {
                        Ok(ResumeOutcome::AlreadyComplete)
                    } else {
                        Ok(ResumeOutcome::AppendFrom(start))
                    }
                }
                ParsedRange::Unsatisfied { .. } => Err(DownloadError::InvalidRange),
            }
        }
        416 => Ok(if existing_len == expected_len {
            ResumeOutcome::AlreadyComplete
        } else {
            // The range starting at `existing_len` was refused; the caller
            // restarts from zero instead of appending to unknown content.
            return Err(DownloadError::InvalidRange);
        }),
        401 => Err(DownloadError::Unauthorized),
        403 => Err(DownloadError::Forbidden),
        429 => Err(DownloadError::RateLimited),
        500..=599 => Err(DownloadError::Server),
        _ => Err(DownloadError::Network),
    }
}

#[derive(Clone, Debug)]
pub struct DownloadProgress {
    pub state: DownloadState,
    pub file_index: usize,
    pub file_count: usize,
    pub file_path: String,
    pub file_done: u64,
    pub file_total: u64,
    pub total_done: u64,
    pub total_bytes: u64,
    pub bytes_per_second: Option<f64>,
    pub eta_seconds: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PartialBinding {
    repo_id: String,
    commit: String,
    path: String,
    expected_len: u64,
    validator: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadStateFile {
    pub receipt_id: String,
    pub state: DownloadState,
    pub files_done: u64,
    pub current_path: Option<String>,
    binding: Option<PartialBinding>,
}

fn staging_paths(
    staging_root: &Path,
    relative: &str,
) -> Result<(PathBuf, PathBuf, PathBuf), DownloadError> {
    let clean = validate_relative(relative).map_err(|_| DownloadError::InvalidPath)?;
    let part = staging_root.join(clean).with_extension("rc-part");
    let meta = part.with_extension("rc-part.json");
    let lock = part.with_extension("rc-part.lock");
    Ok((part, meta, lock))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DownloadLock {
    #[serde(default)]
    host: String,
    #[serde(default)]
    os: String,
    pid: u32,
    started: Option<String>,
    token: u64,
}

fn current_host() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
        .trim()
        .to_ascii_lowercase()
}

fn current_os() -> String {
    std::env::consts::OS.to_string()
}

struct LockGuard {
    path: PathBuf,
    token: u64,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        // Never remove a lock another operation has since taken over.
        if let Ok(bytes) = std::fs::read(&self.path)
            && let Ok(lock) = serde_json::from_slice::<DownloadLock>(&bytes)
            && lock.token == self.token
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn lock_is_stale(path: &Path) -> bool {
    matches!(inspect_lock_file(path), TargetLockState::StaleReclaimable)
}

/// What the per-target staging lock says about who is (or was) writing.
///
/// A lock from another OS or machine is never proof that its owner is gone, so
/// it is reported as `Foreign` and stays in place until the owner explicitly
/// clears it after confirming the other side is not writing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetLockState {
    Absent,
    OwnOrLive,
    StaleReclaimable,
    Foreign { host: String, os: String, pid: u32 },
    LegacyOrMalformed,
}

fn inspect_lock_file(path: &Path) -> TargetLockState {
    let Ok(bytes) = std::fs::read(path) else {
        return TargetLockState::Absent;
    };
    let Ok(lock) = serde_json::from_slice::<DownloadLock>(&bytes) else {
        return TargetLockState::LegacyOrMalformed;
    };
    if lock.pid == 0 {
        return TargetLockState::LegacyOrMalformed;
    }
    if lock.host.is_empty() || lock.os.is_empty() {
        return TargetLockState::LegacyOrMalformed;
    }
    if lock.host != current_host() || lock.os != current_os() {
        return TargetLockState::Foreign {
            host: lock.host,
            os: lock.os,
            pid: lock.pid,
        };
    }
    let identity = rc_core::process_identity::ProcessIdentity {
        pid: lock.pid,
        started: lock.started.clone(),
    };
    if identity.status().is_confirmed_gone() {
        TargetLockState::StaleReclaimable
    } else {
        TargetLockState::OwnOrLive
    }
}

/// Inspect the staging locks for every file of a receipt, reporting the most
/// significant state. Never mutates or removes anything.
pub fn inspect_target_lock(receipt: &ReviewReceipt, staging_root: &Path) -> TargetLockState {
    let mut state = TargetLockState::Absent;
    for file in &receipt.files {
        let Ok((_, _, lock)) = staging_paths(staging_root, &file.path) else {
            continue;
        };
        match inspect_lock_file(&lock) {
            TargetLockState::Absent => {}
            TargetLockState::OwnOrLive => return TargetLockState::OwnOrLive,
            TargetLockState::Foreign { .. } => {
                if !matches!(state, TargetLockState::OwnOrLive) {
                    state = inspect_lock_file(&lock);
                }
            }
            TargetLockState::LegacyOrMalformed => {
                if matches!(
                    state,
                    TargetLockState::Absent | TargetLockState::StaleReclaimable
                ) {
                    state = TargetLockState::LegacyOrMalformed;
                }
            }
            TargetLockState::StaleReclaimable => {
                if state == TargetLockState::Absent {
                    state = TargetLockState::StaleReclaimable;
                }
            }
        }
    }
    state
}

/// Explicit owner action: clear foreign/malformed/stale staging locks after the
/// owner confirmed the other machine is not writing. A live lock is refused.
pub fn clear_foreign_target_lock(
    receipt: &ReviewReceipt,
    staging_root: &Path,
    confirmed: bool,
) -> Result<usize, DownloadError> {
    if !confirmed {
        return Err(DownloadError::ConfirmationRequired);
    }
    receipt.validate()?;
    let mut removed = 0usize;
    for file in &receipt.files {
        let (_, _, lock) = staging_paths(staging_root, &file.path)?;
        match inspect_lock_file(&lock) {
            TargetLockState::Absent => {}
            TargetLockState::OwnOrLive => return Err(DownloadError::AlreadyInProgress),
            TargetLockState::Foreign { .. }
            | TargetLockState::LegacyOrMalformed
            | TargetLockState::StaleReclaimable => {
                std::fs::remove_file(&lock).map_err(|_| DownloadError::Io)?;
                removed += 1;
            }
        }
    }
    Ok(removed)
}

fn acquire_lock(path: &Path) -> Result<LockGuard, DownloadError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| DownloadError::StorageUnavailable)?;
    }
    let token = rand::random::<u64>().max(1);
    let current = rc_core::process_identity::ProcessIdentity::current();
    let lock = DownloadLock {
        host: current_host(),
        os: current_os(),
        pid: current.pid,
        started: current.started.clone(),
        token,
    };
    let bytes = serde_json::to_vec(&lock).map_err(|_| DownloadError::Io)?;
    for attempt in 0..2 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(mut file) => {
                file.write_all(&bytes).map_err(|_| DownloadError::Io)?;
                file.sync_all().map_err(|_| DownloadError::Io)?;
                return Ok(LockGuard {
                    path: path.to_path_buf(),
                    token,
                });
            }
            Err(_) if attempt == 0 && lock_is_stale(path) => {
                // Only a lock whose captured process is confirmed exited/replaced may be
                // reclaimed; live, access-denied, unknown or malformed locks fail closed.
                let _ = std::fs::remove_file(path);
            }
            Err(_) => return Err(DownloadError::AlreadyInProgress),
        }
    }
    Err(DownloadError::AlreadyInProgress)
}

fn acquire_lock_wait(path: &Path, budget: std::time::Duration) -> Result<LockGuard, DownloadError> {
    let deadline = std::time::Instant::now() + budget;
    loop {
        match acquire_lock(path) {
            Ok(guard) => return Ok(guard),
            Err(DownloadError::AlreadyInProgress) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(error) => return Err(error),
        }
    }
}

fn free_bytes(root: &Path) -> Option<u64> {
    rc_core::drive::free_space(root).map(|s| s.available)
}

/// Download one file with bounded memory, resumable staging and verified atomic
/// publication. `progress` receives real byte/rate/ETA updates.
#[allow(clippy::too_many_arguments)]
pub fn download_file(
    transport: &mut dyn DownloadTransport,
    receipt: &ReviewReceipt,
    library_root: &Path,
    staging_root: &Path,
    file: &ReceiptFile,
    url: &str,
    validator: Option<&str>,
    control: &StreamControl,
    progress: &mut dyn FnMut(DownloadProgress),
) -> Result<u64, DownloadError> {
    receipt.validate()?;
    if !library_root.is_dir() {
        return Err(DownloadError::StorageUnavailable);
    }
    let destination =
        safe_join(library_root, &file.path).map_err(|_| DownloadError::InvalidPath)?;
    if let Ok(meta) = std::fs::metadata(&destination)
        && meta.is_file()
    {
        if meta.len() == file.size {
            if let Some(expected) = &file.sha256
                && hash_file(&destination).ok().as_deref() == Some(expected.as_str())
            {
                return Ok(0);
            }
            return Err(DownloadError::Collision);
        }
        return Err(DownloadError::Collision);
    }
    if let Some(free) = free_bytes(library_root)
        && free < file.size
    {
        return Err(DownloadError::InsufficientSpace);
    }
    let (part, meta_path, lock_path) = staging_paths(staging_root, &file.path)?;
    let _lock = acquire_lock(&lock_path)?;
    let binding = PartialBinding {
        repo_id: receipt.repo_id.clone(),
        commit: receipt.commit.clone(),
        path: file.path.clone(),
        expected_len: file.size,
        validator: validator.map(str::to_string),
    };
    if let Some(parent) = part.parent() {
        std::fs::create_dir_all(parent).map_err(|_| DownloadError::StorageUnavailable)?;
    }
    let existing = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let previous: Option<PartialBinding> = std::fs::read(&meta_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let resume_ok = previous.as_ref() == Some(&binding);
    let existing = if resume_ok {
        existing.min(file.size)
    } else {
        0
    };
    if !resume_ok {
        let _ = std::fs::remove_file(&part);
    }
    // A complete partial (crash before verification/publish) is verified and
    // published without sending an invalid `bytes=N-(N-1)` range request.
    if resume_ok && existing == file.size {
        let outcome = verify_and_publish_partial(&part, &destination, file, progress);
        let _ = std::fs::remove_file(&meta_path);
        return outcome;
    }
    let request = DownloadRequest {
        url: url.to_string(),
        range: (existing > 0).then_some((existing, file.size.saturating_sub(1))),
        validator: validator.map(str::to_string),
        max_bytes: file.size.saturating_add(1024 * 1024),
        operation: "hf.download",
    };
    struct FetchState {
        start: u64,
        written: u64,
        output: Option<std::fs::File>,
        hasher: Sha256,
    }
    let state = std::cell::RefCell::new(FetchState {
        start: 0,
        written: 0,
        output: None,
        hasher: Sha256::new(),
    });
    let mut already_complete = false;
    let mut head_error: Option<DownloadError> = None;
    let mut sink_error: Option<DownloadError> = None;
    let file_index = receipt
        .files
        .iter()
        .position(|f| f.path == file.path)
        .unwrap_or(0);
    let start_total: u64 = receipt.files.iter().take(file_index).map(|f| f.size).sum();
    let started = Instant::now();
    let fetch_result = transport.fetch(
        &request,
        control,
        &mut |head| {
            let outcome = match resume_decision(existing, file.size, head) {
                Ok(outcome) => outcome,
                Err(error) => {
                    head_error = Some(error.clone());
                    return Err(error);
                }
            };
            let mut st = state.borrow_mut();
            st.start = match outcome {
                ResumeOutcome::RestartFromZero => {
                    let _ = std::fs::remove_file(&part);
                    0
                }
                ResumeOutcome::AppendFrom(offset) => offset,
                ResumeOutcome::AlreadyComplete => {
                    already_complete = true;
                    file.size
                }
            };
            if already_complete {
                return Ok(());
            }
            let mut file_out = match std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(st.start == 0)
                .append(st.start > 0)
                .open(&part)
            {
                Ok(file) => file,
                Err(_) => {
                    let error = DownloadError::StorageUnavailable;
                    head_error = Some(error.clone());
                    return Err(error);
                }
            };
            if st.start > 0 {
                if file_out.seek(SeekFrom::Start(st.start)).is_err() {
                    head_error = Some(DownloadError::Io);
                    return Err(DownloadError::Io);
                }
                let mut prefix = match std::fs::File::open(&part) {
                    Ok(prefix) => prefix,
                    Err(_) => {
                        head_error = Some(DownloadError::Io);
                        return Err(DownloadError::Io);
                    }
                };
                let mut buffer = [0u8; 64 * 1024];
                let mut remaining = st.start;
                while remaining > 0 {
                    let want = remaining.min(buffer.len() as u64) as usize;
                    let got = match prefix.read(&mut buffer[..want]) {
                        Ok(got) if got > 0 => got,
                        _ => {
                            head_error = Some(DownloadError::Io);
                            return Err(DownloadError::Io);
                        }
                    };
                    st.hasher.update(&buffer[..got]);
                    remaining -= got as u64;
                }
            }
            if std::fs::write(&meta_path, serde_json::to_vec(&binding).unwrap_or_default()).is_err()
            {
                head_error = Some(DownloadError::Io);
                return Err(DownloadError::Io);
            }
            st.written = st.start;
            st.output = Some(file_out);
            Ok(())
        },
        &mut |chunk| {
            if control.is_cancelled() {
                return Err(DownloadError::Cancelled);
            }
            let mut st = state.borrow_mut();
            if st.written.saturating_add(chunk.len() as u64) > file.size {
                sink_error = Some(DownloadError::LengthMismatch);
                return Err(DownloadError::LengthMismatch);
            }
            let Some(file_out) = st.output.as_mut() else {
                return Err(DownloadError::InvalidRange);
            };
            if file_out.write_all(chunk).is_err() {
                sink_error = Some(DownloadError::Io);
                return Err(DownloadError::Io);
            }
            st.hasher.update(chunk);
            st.written += chunk.len() as u64;
            let elapsed = started.elapsed().as_secs_f64();
            let speed = if elapsed > 0.0 {
                Some((st.written.saturating_sub(st.start)) as f64 / elapsed)
            } else {
                None
            };
            let eta = speed
                .filter(|s| *s > 0.0)
                .map(|s| ((file.size.saturating_sub(st.written)) as f64 / s).ceil() as u64);
            progress(DownloadProgress {
                state: DownloadState::Downloading,
                file_index,
                file_count: receipt.files.len(),
                file_path: file.path.clone(),
                file_done: st.written,
                file_total: file.size,
                total_done: start_total.saturating_add(st.written),
                total_bytes: receipt.required_bytes,
                bytes_per_second: speed,
                eta_seconds: eta,
            });
            Ok(())
        },
    );
    let pump = fetch_result;
    let FetchState {
        start,
        written,
        mut output,
        hasher,
    } = state.into_inner();
    if already_complete
        && existing == file.size
        && (pump.is_ok() || pump == Err(DownloadError::Cancelled))
    {
        return verify_and_publish_partial(&part, &destination, file, progress);
    }
    if let Err(error) = pump {
        if let Some(file_out) = output.as_mut() {
            let _ = file_out.flush();
        }
        let state = if error == DownloadError::Cancelled {
            DownloadState::Paused
        } else {
            DownloadState::WaitingForNetwork
        };
        let _ = save_state(
            staging_root,
            &DownloadStateFile {
                receipt_id: receipt.receipt_id.clone(),
                state,
                files_done: start_total.saturating_add(written),
                current_path: Some(file.path.clone()),
                binding: Some(binding),
            },
        );
        return Err(head_error.or(sink_error).unwrap_or(error));
    }
    let mut output = output.ok_or(DownloadError::Io)?;
    output.flush().map_err(|_| DownloadError::Io)?;
    output.sync_all().map_err(|_| DownloadError::Io)?;
    if written != file.size {
        if control.is_cancelled() {
            let _ = save_state(
                staging_root,
                &DownloadStateFile {
                    receipt_id: receipt.receipt_id.clone(),
                    state: DownloadState::Paused,
                    files_done: start_total.saturating_add(written),
                    current_path: Some(file.path.clone()),
                    binding: Some(binding),
                },
            );
            return Err(DownloadError::Cancelled);
        }
        return Err(DownloadError::LengthMismatch);
    }
    let actual = hex(&hasher.finalize());
    if let Some(expected) = &file.sha256
        && !actual.eq_ignore_ascii_case(expected.strip_prefix("sha256:").unwrap_or(expected))
    {
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&meta_path);
        return Err(DownloadError::DigestMismatch);
    }
    progress(DownloadProgress {
        state: DownloadState::Verifying,
        file_index,
        file_count: receipt.files.len(),
        file_path: file.path.clone(),
        file_done: file.size,
        file_total: file.size,
        total_done: start_total.saturating_add(file.size),
        total_bytes: receipt.required_bytes,
        bytes_per_second: None,
        eta_seconds: Some(0),
    });
    publish_part(&part, &destination)?;
    let _ = std::fs::remove_file(&meta_path);
    Ok(written.saturating_sub(start))
}

fn verify_and_publish_partial(
    part: &Path,
    destination: &Path,
    file: &ReceiptFile,
    progress: &mut dyn FnMut(DownloadProgress),
) -> Result<u64, DownloadError> {
    if let Some(expected) = &file.sha256
        && hash_file(part).ok().as_deref()
            != Some(expected.strip_prefix("sha256:").unwrap_or(expected))
    {
        let _ = std::fs::remove_file(part);
        return Err(DownloadError::DigestMismatch);
    }
    progress(DownloadProgress {
        state: DownloadState::Publishing,
        file_index: 0,
        file_count: 1,
        file_path: file.path.clone(),
        file_done: file.size,
        file_total: file.size,
        total_done: file.size,
        total_bytes: file.size,
        bytes_per_second: None,
        eta_seconds: Some(0),
    });
    publish_part(part, destination)?;
    Ok(0)
}

fn publish_part(part: &Path, destination: &Path) -> Result<(), DownloadError> {
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).map_err(|_| DownloadError::StorageUnavailable)?;
    }
    if let Ok(meta) = std::fs::metadata(destination) {
        if meta.is_file() {
            let existing = hash_file(destination).ok();
            let staged = hash_file(part).ok();
            if existing.is_some() && existing == staged {
                let _ = std::fs::remove_file(part);
                return Ok(());
            }
        }
        return Err(DownloadError::Collision);
    }
    std::fs::rename(part, destination).map_err(|_| DownloadError::Io)
}

fn save_state(staging_root: &Path, state: &DownloadStateFile) -> Result<(), DownloadError> {
    let path = staging_root.join(format!("{}.state.json", state.receipt_id));
    let bytes = serde_json::to_vec_pretty(state).map_err(|_| DownloadError::Io)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes).map_err(|_| DownloadError::Io)?;
    std::fs::rename(&tmp, &path).map_err(|_| DownloadError::Io)
}

pub fn load_state(staging_root: &Path, receipt_id: &str) -> Option<DownloadStateFile> {
    let bytes = std::fs::read(staging_root.join(format!("{receipt_id}.state.json"))).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Stage, verify and publish all files of a receipt, then update the portable library
/// descriptor atomically. The previous descriptor remains intact on any failure.
pub fn download_receipt(
    transport: &mut dyn DownloadTransport,
    receipt: &mut ReviewReceipt,
    library_root: &Path,
    staging_root: &Path,
    urls: &[(String, Option<String>)],
    control: &StreamControl,
    progress: &mut dyn FnMut(DownloadProgress),
) -> Result<ReceiptResult, DownloadError> {
    download_receipt_with_fault(
        transport,
        receipt,
        library_root,
        staging_root,
        urls,
        control,
        progress,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn download_receipt_with_fault(
    transport: &mut dyn DownloadTransport,
    receipt: &mut ReviewReceipt,
    library_root: &Path,
    staging_root: &Path,
    urls: &[(String, Option<String>)],
    control: &StreamControl,
    progress: &mut dyn FnMut(DownloadProgress),
    fault: Option<DownloadFault>,
) -> Result<ReceiptResult, DownloadError> {
    receipt.validate()?;
    if urls.len() != receipt.files.len() {
        return Err(DownloadError::InvalidBinding);
    }
    if !library_root.is_dir() {
        return Err(DownloadError::StorageUnavailable);
    }
    receipt.save(library_root)?;
    receipt.record_result(
        library_root,
        ReceiptResult {
            state: DownloadState::Preparing,
            transferred_bytes: 0,
            verified: false,
            published: false,
            completed_at: None,
            detail: None,
        },
    )?;
    let mut transferred = 0u64;
    for (index, file) in receipt.files.iter().enumerate() {
        if control.is_cancelled() {
            return finish_error(
                library_root,
                receipt,
                DownloadState::Cancelled,
                "cancelled".into(),
            );
        }
        let (url, validator) = &urls[index];
        match download_file(
            transport,
            receipt,
            library_root,
            staging_root,
            file,
            url,
            validator.as_deref(),
            control,
            progress,
        ) {
            Ok(bytes) => transferred += bytes,
            Err(error) => {
                let state = match error {
                    DownloadError::Unauthorized
                    | DownloadError::Forbidden
                    | DownloadError::BudgetExhausted => DownloadState::WaitingForAuthorization,
                    DownloadError::InsufficientSpace
                    | DownloadError::StorageUnavailable
                    | DownloadError::Collision
                    | DownloadError::AlreadyInProgress => DownloadState::WaitingForStorage,
                    DownloadError::Cancelled => DownloadState::Cancelled,
                    DownloadError::Network
                    | DownloadError::Timeout
                    | DownloadError::RateLimited
                    | DownloadError::Server
                    | DownloadError::ValidatorChanged => DownloadState::WaitingForNetwork,
                    _ => DownloadState::Failed,
                };
                return finish_error(library_root, receipt, state, format!("{error}"));
            }
        }
    }
    progress(DownloadProgress {
        state: DownloadState::Publishing,
        file_index: receipt.files.len().saturating_sub(1),
        file_count: receipt.files.len(),
        file_path: String::new(),
        file_done: receipt.required_bytes,
        file_total: receipt.required_bytes,
        total_done: receipt.required_bytes,
        total_bytes: receipt.required_bytes,
        bytes_per_second: None,
        eta_seconds: Some(0),
    });
    receipt.record_result(
        library_root,
        ReceiptResult {
            state: DownloadState::Publishing,
            transferred_bytes: transferred,
            verified: true,
            published: false,
            completed_at: None,
            detail: None,
        },
    )?;
    if fault == Some(DownloadFault::FailBeforeDescriptor) {
        receipt.record_result(
            library_root,
            ReceiptResult {
                state: DownloadState::PublishPending,
                transferred_bytes: transferred,
                verified: true,
                published: false,
                completed_at: None,
                detail: Some("injected fault before descriptor publication".into()),
            },
        )?;
        return Err(DownloadError::Io);
    }
    match finalize_publish(receipt, library_root) {
        Ok(result) => Ok(result),
        Err(error) => {
            if error != DownloadError::InvalidBinding {
                let _ = receipt.record_result(
                    library_root,
                    ReceiptResult {
                        state: DownloadState::PublishPending,
                        transferred_bytes: transferred,
                        verified: true,
                        published: false,
                        completed_at: None,
                        detail: Some(format!("descriptor publication failed: {error}")),
                    },
                );
            }
            Err(error)
        }
    }
}

fn finish_error(
    library_root: &Path,
    receipt: &mut ReviewReceipt,
    state: DownloadState,
    detail: String,
) -> Result<ReceiptResult, DownloadError> {
    let result = ReceiptResult {
        state,
        transferred_bytes: receipt.result.as_ref().map_or(0, |r| r.transferred_bytes),
        verified: false,
        published: false,
        completed_at: if state.is_terminal() {
            Some(now_seconds())
        } else {
            None
        },
        detail: Some(detail),
    };
    receipt.record_result(library_root, result.clone())?;
    Ok(result)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryState {
    /// Files verified and descriptor references the model.
    Complete,
    /// Files verified but descriptor update did not happen; safe to publish without network.
    PublishPending,
    /// Partial/missing files with a valid checkpoint/staging binding; safe to resume.
    Resumable,
    /// Conflicting or unverifiable state; requires an explicit owner decision.
    NeedsUserDecision,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reconciliation {
    pub state: RecoveryState,
    pub files_expected: usize,
    pub files_verified: usize,
    pub verified_bytes: u64,
    pub descriptor_has_model: bool,
    pub staging_bytes: u64,
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadFault {
    /// Simulates process loss after all files were renamed and before the descriptor write.
    FailBeforeDescriptor,
}

fn descriptor_matches_model(descriptor: &LibraryDescriptor, receipt: &ReviewReceipt) -> bool {
    descriptor
        .find_model(&receipt.repo_id, &receipt.commit, &receipt.variant)
        .is_some_and(|model| {
            model.files.len() == receipt.files.len()
                && receipt.files.iter().all(|file| {
                    model.files.iter().any(|stored| {
                        stored.path == file.path
                            && stored.size == file.size
                            && stored.sha256 == file.sha256
                    })
                })
        })
}

fn files_verified_count(
    root: &Path,
    receipt: &ReviewReceipt,
    require_digest: bool,
) -> (usize, u64, bool) {
    let mut count = 0usize;
    let mut bytes = 0u64;
    let mut all_have_digest = true;
    for file in &receipt.files {
        if file.sha256.is_none() {
            all_have_digest = false;
        }
        let Ok(path) = safe_join(root, &file.path) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() != file.size {
            continue;
        }
        let verified = match &file.sha256 {
            Some(expected) => hash_file(&path).ok().is_some_and(|actual| {
                actual.eq_ignore_ascii_case(expected.strip_prefix("sha256:").unwrap_or(expected))
            }),
            None => !require_digest,
        };
        if verified {
            count += 1;
            bytes += file.size;
        }
    }
    (count, bytes, all_have_digest)
}

pub fn staging_bytes(staging_root: &Path, receipt: &ReviewReceipt) -> u64 {
    receipt
        .files
        .iter()
        .filter_map(|file| staging_paths(staging_root, &file.path).ok())
        .filter_map(|(part, _, _)| std::fs::metadata(part).ok())
        .map(|meta| meta.len())
        .sum()
}

impl ReviewReceipt {
    /// Reconcile approved intent, staging, published files and the portable descriptor.
    pub fn reconcile_full(&self, root: &Path, staging_root: &Path) -> Reconciliation {
        let (files_verified, verified_bytes, all_have_digest) =
            files_verified_count(root, self, false);
        let descriptor = read_descriptor(root).ok();
        let descriptor_has_model = descriptor
            .as_ref()
            .is_some_and(|descriptor| descriptor_matches_model(descriptor, self));
        let staging = staging_bytes(staging_root, self);
        let terminal_bad = matches!(
            self.result.as_ref().map(|r| r.state),
            Some(DownloadState::Failed | DownloadState::Cancelled)
        );
        let state = if files_verified == self.files.len() && descriptor_has_model {
            RecoveryState::Complete
        } else if files_verified == self.files.len() && descriptor.is_some() && all_have_digest {
            RecoveryState::PublishPending
        } else if !terminal_bad && files_verified < self.files.len() {
            RecoveryState::Resumable
        } else {
            RecoveryState::NeedsUserDecision
        };
        let detail = match state {
            RecoveryState::PublishPending => {
                Some("files verified; descriptor publication pending".into())
            }
            RecoveryState::NeedsUserDecision => {
                Some("partial or unverifiable content requires owner decision".into())
            }
            _ => None,
        };
        Reconciliation {
            state,
            files_expected: self.files.len(),
            files_verified,
            verified_bytes,
            descriptor_has_model,
            staging_bytes: staging,
            detail,
        }
    }

    pub fn complete(&self, root: &Path) -> bool {
        let descriptor = read_descriptor(root).ok();
        let (verified, _, _) = files_verified_count(root, self, false);
        verified == self.files.len()
            && descriptor
                .as_ref()
                .is_some_and(|d| descriptor_matches_model(d, self))
    }
}

/// List the valid review receipts stored under `root/.rc-receipts`. Corrupt or
/// invalid receipt files are skipped; nothing is modified.
pub fn list_receipts(root: &Path) -> Result<Vec<ReviewReceipt>, DownloadError> {
    let dir = root.join(".rc-receipts");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut receipts = Vec::new();
    let entries = std::fs::read_dir(&dir).map_err(|_| DownloadError::Io)?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if let Ok(receipt) = serde_json::from_slice::<ReviewReceipt>(&bytes)
            && receipt.validate().is_ok()
        {
            receipts.push(receipt);
        }
    }
    receipts.sort_by_key(|receipt| receipt.created_at);
    Ok(receipts)
}

/// Remove staging partial files and the receipt record for one job. Published
/// library content and the portable descriptor are never touched.
pub fn discard_staging(
    receipt: &ReviewReceipt,
    staging_root: &Path,
) -> Result<usize, DownloadError> {
    receipt.validate()?;
    let mut removed = 0usize;
    for file in &receipt.files {
        let (part, meta, lock) = staging_paths(staging_root, &file.path)?;
        for path in [&part, &meta, &lock] {
            if path.exists() {
                std::fs::remove_file(path).map_err(|_| DownloadError::Io)?;
                removed += 1;
            }
        }
    }
    let state_path = staging_root.join(format!("{}.state.json", receipt.receipt_id));
    if state_path.exists() {
        std::fs::remove_file(state_path).map_err(|_| DownloadError::Io)?;
        removed += 1;
    }
    Ok(removed)
}

/// Remove the persisted receipt record after an explicit cancel/discard.
pub fn remove_receipt(root: &Path, receipt_id: &str) -> Result<(), DownloadError> {
    if receipt_id.is_empty()
        || !receipt_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(DownloadError::InvalidBinding);
    }
    let path = root.join(".rc-receipts").join(format!("{receipt_id}.json"));
    if path.exists() {
        std::fs::remove_file(path).map_err(|_| DownloadError::Io)?;
    }
    Ok(())
}

/// Publish a receipt whose files are already verified on the library volume. This is
/// idempotent, updates only the matching model entry, preserves every other existing
/// model, and writes the descriptor atomically so a failure leaves the previous one.
pub fn finalize_publish(
    receipt: &mut ReviewReceipt,
    root: &Path,
) -> Result<ReceiptResult, DownloadError> {
    receipt.validate()?;
    if !root.is_dir() {
        return Err(DownloadError::StorageUnavailable);
    }
    let (verified, _, _) = files_verified_count(root, receipt, true);
    if verified != receipt.files.len() {
        return Err(DownloadError::LengthMismatch);
    }
    // Serialize descriptor read-modify-write so two concurrent publications of
    // different models cannot lose an update; the lock is local and fail-closed.
    let _library_lock = acquire_lock_wait(
        &root.join(".rc-library.lock"),
        std::time::Duration::from_secs(5),
    )?;
    let mut descriptor = read_descriptor(root).map_err(|_| DownloadError::InvalidBinding)?;
    if descriptor.library_id != receipt.library_id {
        return Err(DownloadError::InvalidBinding);
    }
    let model = LibraryModel {
        repo_id: receipt.repo_id.clone(),
        repo_type: "model".into(),
        commit: receipt.commit.clone(),
        variant: receipt.variant.clone(),
        quantization: crate::gguf::quantization_from_name(&receipt.variant),
        total_bytes: receipt.required_bytes,
        files: receipt
            .files
            .iter()
            .map(|file| LibraryFile {
                path: file.path.clone(),
                size: file.size,
                sha256: file.sha256.clone(),
            })
            .collect(),
        license: receipt.license.clone(),
        provenance: format!("huggingface.co/{}@{}", receipt.repo_id, receipt.commit),
    };
    descriptor.models.retain(|existing| {
        !(existing.repo_id == model.repo_id
            && existing.commit == model.commit
            && existing.variant == model.variant)
    });
    descriptor.models.push(model);
    if write_descriptor(root, &descriptor).is_err() {
        let pending = ReceiptResult {
            state: DownloadState::PublishPending,
            transferred_bytes: receipt.result.as_ref().map_or(0, |r| r.transferred_bytes),
            verified: true,
            published: false,
            completed_at: None,
            detail: Some("descriptor publication failed; previous descriptor preserved".into()),
        };
        let _ = receipt.record_result(root, pending);
        return Err(DownloadError::Io);
    }
    let result = ReceiptResult {
        state: DownloadState::Completed,
        transferred_bytes: receipt.result.as_ref().map_or(0, |r| r.transferred_bytes),
        verified: true,
        published: true,
        completed_at: Some(now_seconds()),
        detail: None,
    };
    receipt.record_result(root, result.clone())?;
    Ok(result)
}

/// Roll back unpublished renamed files into `.rc-rollback/<receipt_id>/`, touching
/// only files that match the receipt and leaving a published model untouched.
pub fn rollback_unpublished(receipt: &ReviewReceipt, root: &Path) -> Result<usize, DownloadError> {
    receipt.validate()?;
    if let Ok(descriptor) = read_descriptor(root)
        && descriptor_matches_model(&descriptor, receipt)
    {
        return Err(DownloadError::Collision);
    }
    let target = root.join(".rc-rollback").join(&receipt.receipt_id);
    let mut moved = 0usize;
    for file in &receipt.files {
        let source = safe_join(root, &file.path).map_err(|_| DownloadError::InvalidPath)?;
        if !source.is_file() {
            continue;
        }
        if let Some(expected) = &file.sha256
            && hash_file(&source).ok().as_deref()
                != Some(expected.strip_prefix("sha256:").unwrap_or(expected))
        {
            continue;
        }
        let destination =
            target.join(validate_relative(&file.path).map_err(|_| DownloadError::InvalidPath)?);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent).map_err(|_| DownloadError::StorageUnavailable)?;
        }
        std::fs::rename(&source, &destination).map_err(|_| DownloadError::Io)?;
        moved += 1;
    }
    Ok(moved)
}

/// Recover without network when files are already verified but publication was
/// interrupted; returns `Resumable`/`NeedsUserDecision` for other states.
pub fn recover_receipt(
    receipt: &mut ReviewReceipt,
    root: &Path,
    staging_root: &Path,
) -> Result<Reconciliation, DownloadError> {
    let report = receipt.reconcile_full(root, staging_root);
    if report.state == RecoveryState::PublishPending {
        finalize_publish(receipt, root)?;
        let mut after = receipt.reconcile_full(root, staging_root);
        after.state = if receipt.complete(root) {
            RecoveryState::Complete
        } else {
            after.state
        };
        return Ok(after);
    }
    Ok(report)
}

fn now_seconds() -> i64 {
    chrono::Local::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;

    type ScriptedReply = Result<(DownloadHead, Vec<Vec<u8>>), DownloadError>;

    struct ScriptedDownload {
        responses: std::collections::VecDeque<ScriptedReply>,
        requests: Vec<DownloadRequest>,
    }

    impl DownloadTransport for ScriptedDownload {
        fn fetch(
            &mut self,
            request: &DownloadRequest,
            _control: &StreamControl,
            on_head: &mut dyn FnMut(&DownloadHead) -> Result<(), DownloadError>,
            sink: &mut dyn FnMut(&[u8]) -> Result<(), DownloadError>,
        ) -> Result<(), DownloadError> {
            self.requests.push(request.clone());
            let (head, chunks) = self.responses.pop_front().ok_or(DownloadError::Network)??;
            on_head(&head)?;
            for chunk in chunks {
                sink(&chunk)?;
            }
            Ok(())
        }
    }

    fn fixture_file(content: &[u8]) -> ReceiptFile {
        ReceiptFile {
            path: "Q8_0/model.gguf".into(),
            size: content.len() as u64,
            sha256: Some(hex(&Sha256::digest(content))),
        }
    }

    fn fixture_receipt(root: &Path, files: Vec<ReceiptFile>, total: u64) -> ReviewReceipt {
        let descriptor = crate::library::initialize_library(root, "lib").unwrap();
        ReviewReceipt {
            version: 1,
            receipt_id: "receipt-1".into(),
            owner: "alice".into(),
            operation: "hf.download".into(),
            repo_id: "org/model".into(),
            commit: "0123456789abcdef".into(),
            variant: "Q8_0".into(),
            files,
            license: Some("apache-2.0".into()),
            license_acknowledged: true,
            library_id: descriptor.library_id,
            destination_root: root.to_string_lossy().into(),
            required_bytes: total,
            expected_free_after: Some(1000),
            network: NetworkScope {
                origins: vec!["https://huggingface.co".into()],
                max_bytes: total + 1024,
                purpose: "download reviewed model files".into(),
            },
            created_at: 1,
            result: None,
        }
    }

    #[test]
    fn receipt_persists_intent_roundtrips_and_reconciles_real_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        std::fs::create_dir_all(&root).unwrap();
        let content = b"tiny-gguf";
        let receipt = fixture_receipt(&root, vec![fixture_file(content)], content.len() as u64);
        receipt.save(&root).unwrap();
        let raw = std::fs::read_to_string(root.join(".rc-receipts/receipt-1.json")).unwrap();
        assert!(raw.contains("0123456789abcdef") && raw.contains("apache-2.0"));
        assert!(!raw.contains("hf_secret") && !raw.contains("https://cdn"));
        let loaded = ReviewReceipt::load(&root, "receipt-1").unwrap();
        assert_eq!(loaded, receipt);
        assert!(!loaded.reconcile(&root).published);
        std::fs::create_dir_all(root.join("Q8_0")).unwrap();
        std::fs::write(root.join("Q8_0/model.gguf"), content).unwrap();
        let report = loaded.reconcile(&root);
        assert!(report.published && report.complete_files == 1);
        let mut unacked = receipt.clone();
        unacked.license_acknowledged = false;
        assert_eq!(unacked.validate(), Err(DownloadError::InvalidBinding));
    }

    #[test]
    fn streaming_download_resumes_after_cancel_and_publishes_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        let staging = root.join(".rc-staging");
        std::fs::create_dir_all(&root).unwrap();
        let content = b"0123456789abcdefghij";
        let file = fixture_file(content);
        let mut receipt = fixture_receipt(&root, vec![file.clone()], content.len() as u64);
        receipt.save(&root).unwrap();
        // First attempt: 200 answer streams 10 bytes then is cancelled.
        let head = DownloadHead {
            status: 200,
            content_length: Some(content.len() as u64),
            content_range: None,
            validator: Some("etag-1".into()),
        };
        let mut transport = ScriptedDownload {
            responses: vec![Ok((head, vec![content[..10].to_vec()]))].into(),
            requests: vec![],
        };
        // Simulate cancellation by using a control that cancels inside the progress callback.
        let mut first_calls = 0;
        let cancelled_control = StreamControl::default();
        let cancel_handle = cancelled_control.clone();
        let error = download_file(
            &mut transport,
            &receipt,
            &root,
            &staging,
            &file,
            "https://huggingface.co/org/model/resolve/main/Q8_0/model.gguf",
            Some("etag-1"),
            &cancelled_control,
            &mut |_| {
                first_calls += 1;
                cancel_handle.cancel();
            },
        )
        .unwrap_err();
        assert_eq!(error, DownloadError::Cancelled);
        assert!(first_calls > 0);
        let part = staging.join("Q8_0/model.rc-part");
        assert_eq!(std::fs::metadata(&part).unwrap().len(), 10);
        assert!(!root.join("Q8_0/model.gguf").exists(), "no partial publish");

        // Second attempt: send Range and accept 206 from offset 10.
        let mut resume = ScriptedDownload {
            responses: vec![Ok((
                DownloadHead {
                    status: 206,
                    content_length: Some(10),
                    content_range: Some("bytes 10-19/20".into()),
                    validator: Some("etag-1".into()),
                },
                vec![content[10..15].to_vec(), content[15..].to_vec()],
            ))]
            .into(),
            requests: vec![],
        };
        let mut updates = Vec::new();
        let result = download_receipt(
            &mut resume,
            &mut receipt,
            &root,
            &staging,
            &[(
                "https://huggingface.co/org/model/resolve/main/Q8_0/model.gguf".into(),
                Some("etag-1".into()),
            )],
            &StreamControl::default(),
            &mut |p| updates.push(p),
        )
        .unwrap();
        assert_eq!(result.state, DownloadState::Completed);
        assert!(result.verified && result.published);
        assert_eq!(
            std::fs::read(root.join("Q8_0/model.gguf")).unwrap(),
            content
        );
        assert_eq!(resume.requests[0].range, Some((10, 19)));
        assert_eq!(resume.requests[0].validator.as_deref(), Some("etag-1"));
        let descriptor = read_descriptor(&root).unwrap();
        let model = descriptor
            .find_model("org/model", "0123456789abcdef", "Q8_0")
            .unwrap();
        assert_eq!(model.total_bytes, content.len() as u64);
        let reloaded = ReviewReceipt::load(&root, "receipt-1").unwrap();
        assert!(reloaded.reconcile(&root).published);
        assert!(
            updates
                .iter()
                .any(|p| p.state == DownloadState::Downloading)
        );
    }

    #[test]
    fn range_rules_cover_4gib_offsets_ignored_range_and_invalid_responses() {
        let big: u64 = 5 * 1024 * 1024 * 1024 + 123;
        assert_eq!(
            parse_content_range(&format!("bytes 4294967296-{}/{}", big - 1, big)),
            Ok(ParsedRange::StartEndTotal {
                start: 4_294_967_296,
                end: big - 1,
                total: big
            })
        );
        assert_eq!(
            parse_content_range(&format!("bytes */{big}")),
            Ok(ParsedRange::Unsatisfied { total: big })
        );
        let ok206 = DownloadHead {
            status: 206,
            content_length: None,
            content_range: Some(format!("bytes 4294967296-{}/{}", big - 1, big)),
            validator: None,
        };
        assert_eq!(
            resume_decision(4_294_967_296, big, &ok206),
            Ok(ResumeOutcome::AppendFrom(4_294_967_296))
        );
        let ignored = DownloadHead {
            status: 200,
            content_length: Some(big),
            content_range: None,
            validator: None,
        };
        assert_eq!(
            resume_decision(4_294_967_296, big, &ignored),
            Ok(ResumeOutcome::RestartFromZero)
        );
        let bad_start = DownloadHead {
            content_range: Some(format!("bytes 100-{}/{}", big - 1, big)),
            ..ok206.clone()
        };
        assert_eq!(
            resume_decision(4_294_967_296, big, &bad_start),
            Err(DownloadError::InvalidRange)
        );
        assert_eq!(
            resume_decision(
                0,
                10,
                &DownloadHead {
                    status: 401,
                    content_length: None,
                    content_range: None,
                    validator: None
                }
            ),
            Err(DownloadError::Unauthorized)
        );
        assert_eq!(
            resume_decision(
                0,
                10,
                &DownloadHead {
                    status: 429,
                    content_length: None,
                    content_range: None,
                    validator: None
                }
            ),
            Err(DownloadError::RateLimited)
        );
        assert_eq!(
            resume_decision(
                0,
                10,
                &DownloadHead {
                    status: 503,
                    content_length: None,
                    content_range: None,
                    validator: None
                }
            ),
            Err(DownloadError::Server)
        );
        assert_eq!(
            resume_decision(
                10,
                10,
                &DownloadHead {
                    status: 416,
                    content_length: None,
                    content_range: None,
                    validator: None
                }
            ),
            Ok(ResumeOutcome::AlreadyComplete)
        );
    }

    #[test]
    fn digest_mismatch_does_not_publish_and_refuses_overwriting_foreign_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        let staging = root.join(".rc-staging");
        std::fs::create_dir_all(&root).unwrap();
        let content = b"good-content";
        let file = fixture_file(content);
        let receipt = fixture_receipt(&root, vec![file.clone()], content.len() as u64);
        let mut transport = ScriptedDownload {
            responses: vec![Ok((
                DownloadHead {
                    status: 200,
                    content_length: Some(content.len() as u64),
                    content_range: None,
                    validator: None,
                },
                vec![b"EVIL-CONTENT".to_vec()],
            ))]
            .into(),
            requests: vec![],
        };
        assert_eq!(
            download_file(
                &mut transport,
                &receipt,
                &root,
                &staging,
                &file,
                "https://huggingface.co/org/model/resolve/main/x",
                None,
                &StreamControl::default(),
                &mut |_| {},
            ),
            Err(DownloadError::DigestMismatch)
        );
        assert!(!root.join("Q8_0/model.gguf").exists());
        // Foreign file at destination is never overwritten.
        std::fs::create_dir_all(root.join("Q8_0")).unwrap();
        std::fs::write(root.join("Q8_0/model.gguf"), b"foreign").unwrap();
        let mut transport = ScriptedDownload {
            responses: vec![].into(),
            requests: vec![],
        };
        assert_eq!(
            download_file(
                &mut transport,
                &receipt,
                &root,
                &staging,
                &file,
                "https://huggingface.co/x",
                None,
                &StreamControl::default(),
                &mut |_| {},
            ),
            Err(DownloadError::Collision)
        );
        assert_eq!(
            std::fs::read(root.join("Q8_0/model.gguf")).unwrap(),
            b"foreign"
        );
    }

    #[test]
    fn concurrent_same_target_is_refused_and_lock_is_released() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        let staging = root.join(".rc-staging");
        std::fs::create_dir_all(&root).unwrap();
        let content = b"data";
        let file = fixture_file(content);
        let receipt = fixture_receipt(&root, vec![file.clone()], content.len() as u64);
        let (part, _meta, lock) = staging_paths(&staging, &file.path).unwrap();
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        let _held = acquire_lock(&lock).unwrap();
        let mut transport = ScriptedDownload {
            responses: vec![].into(),
            requests: vec![],
        };
        assert_eq!(
            download_file(
                &mut transport,
                &receipt,
                &root,
                &staging,
                &file,
                "https://huggingface.co/x",
                None,
                &StreamControl::default(),
                &mut |_| {},
            ),
            Err(DownloadError::AlreadyInProgress)
        );
        drop(_held);
        assert!(!lock.exists());
    }

    #[test]
    fn stale_lock_is_reclaimed_but_live_or_malformed_lock_is_not_stolen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("target.lock");
        // A lock held by a confirmed-exited process is stale and may be reclaimed.
        let stale = DownloadLock {
            host: current_host(),
            os: current_os(),
            pid: u32::MAX - 7,
            started: None,
            token: 9,
        };
        std::fs::write(&path, serde_json::to_vec(&stale).unwrap()).unwrap();
        let guard = acquire_lock(&path).unwrap();
        let current: DownloadLock = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(current.pid, std::process::id());
        assert_ne!(current.token, 9);
        drop(guard);
        assert!(!path.exists(), "owner removes only its own lock");

        // A live owner's lock is never taken over, even if another caller races it.
        let live = acquire_lock(&path).unwrap();
        assert!(matches!(
            acquire_lock(&path),
            Err(DownloadError::AlreadyInProgress)
        ));
        let lock_bytes = std::fs::read(&path).unwrap();
        drop(live);
        let _ = lock_bytes;
        // Malformed lock fails closed instead of being deleted.
        std::fs::write(&path, b"not-json").unwrap();
        assert!(matches!(
            acquire_lock(&path),
            Err(DownloadError::AlreadyInProgress)
        ));
        assert_eq!(std::fs::read(&path).unwrap(), b"not-json");
    }

    #[test]
    fn interrupted_publication_reconciles_recovers_without_network_and_preserves_old_models() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        let staging = root.join(".rc-staging");
        std::fs::create_dir_all(&root).unwrap();
        let content = b"verified-model";
        let file = fixture_file(content);
        let mut receipt = fixture_receipt(&root, vec![file.clone()], content.len() as u64);
        // Seed a previous working model in the descriptor.
        let mut descriptor = read_descriptor(&root).unwrap();
        descriptor.models.push(LibraryModel {
            repo_id: "old/model".into(),
            repo_type: "model".into(),
            commit: "fedcba9876543210".into(),
            variant: "Q4_K_M".into(),
            quantization: Some("Q4_K_M".into()),
            total_bytes: 3,
            files: vec![LibraryFile {
                path: "old.gguf".into(),
                size: 3,
                sha256: None,
            }],
            license: None,
            provenance: "huggingface.co/old/model@fedcba9876543210".into(),
        });
        write_descriptor(&root, &descriptor).unwrap();
        let mut transport = ScriptedDownload {
            responses: vec![Ok((
                DownloadHead {
                    status: 200,
                    content_length: Some(content.len() as u64),
                    content_range: None,
                    validator: None,
                },
                vec![content.to_vec()],
            ))]
            .into(),
            requests: vec![],
        };
        let fault = download_receipt_with_fault(
            &mut transport,
            &mut receipt,
            &root,
            &staging,
            &[(
                "https://huggingface.co/org/model/resolve/main/x".into(),
                None,
            )],
            &StreamControl::default(),
            &mut |_| {},
            Some(DownloadFault::FailBeforeDescriptor),
        );
        assert_eq!(fault, Err(DownloadError::Io));
        assert_eq!(
            std::fs::read(root.join("Q8_0/model.gguf")).unwrap(),
            content
        );
        let old_descriptor = read_descriptor(&root).unwrap();
        assert_eq!(
            old_descriptor.models.len(),
            1,
            "previous descriptor preserved"
        );
        assert_eq!(old_descriptor.models[0].repo_id, "old/model");
        let loaded = ReviewReceipt::load(&root, "receipt-1").unwrap();
        assert_eq!(
            loaded.result.as_ref().unwrap().state,
            DownloadState::PublishPending
        );
        assert_eq!(
            loaded.reconcile_full(&root, &staging).state,
            RecoveryState::PublishPending
        );

        // Crash/restart recovery publishes without any network transfer.
        let mut recovered = loaded;
        let report = recover_receipt(&mut recovered, &root, &staging).unwrap();
        assert_eq!(report.state, RecoveryState::Complete);
        assert_eq!(transport.requests.len(), 1, "no second network call");
        let final_descriptor = read_descriptor(&root).unwrap();
        assert_eq!(final_descriptor.models.len(), 2, "old model retained");
        assert!(
            final_descriptor
                .find_model("old/model", "fedcba9876543210", "Q4_K_M")
                .is_some()
        );
        assert!(
            final_descriptor
                .find_model("org/model", "0123456789abcdef", "Q8_0")
                .is_some()
        );
        assert_eq!(
            recovered.result.as_ref().unwrap().state,
            DownloadState::Completed
        );
    }

    #[test]
    fn rollback_of_unpublished_files_preserves_previous_model_and_published_model_is_never_rolled_back()
     {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        let staging = root.join(".rc-staging");
        std::fs::create_dir_all(&root).unwrap();
        let content = b"rollback-data";
        let file = fixture_file(content);
        let mut receipt = fixture_receipt(&root, vec![file.clone()], content.len() as u64);
        let mut transport = ScriptedDownload {
            responses: vec![Ok((
                DownloadHead {
                    status: 200,
                    content_length: Some(content.len() as u64),
                    content_range: None,
                    validator: None,
                },
                vec![content.to_vec()],
            ))]
            .into(),
            requests: vec![],
        };
        let _ = download_receipt_with_fault(
            &mut transport,
            &mut receipt,
            &root,
            &staging,
            &[("https://huggingface.co/x".into(), None)],
            &StreamControl::default(),
            &mut |_| {},
            Some(DownloadFault::FailBeforeDescriptor),
        );
        let moved = rollback_unpublished(&receipt, &root).unwrap();
        assert_eq!(moved, 1);
        assert!(!root.join("Q8_0/model.gguf").exists());
        assert_eq!(
            std::fs::read(root.join(".rc-rollback/receipt-1/Q8_0/model.gguf")).unwrap(),
            content
        );
        assert!(
            read_descriptor(&root)
                .unwrap()
                .find_model("org/model", "0123456789abcdef", "Q8_0")
                .is_none()
        );
        // Publish properly, then rollback must refuse to touch a published model.
        let mut receipt2 = receipt.clone();
        receipt2.receipt_id = "receipt-2".into();
        receipt2.result = None;
        std::fs::create_dir_all(root.join("Q8_0")).unwrap();
        std::fs::write(root.join("Q8_0/model.gguf"), content).unwrap();
        finalize_publish(&mut receipt2, &root).unwrap();
        assert_eq!(
            rollback_unpublished(&receipt2, &root),
            Err(DownloadError::Collision)
        );
        assert!(root.join("Q8_0/model.gguf").is_file());
    }

    #[test]
    fn detached_storage_waits_then_resumes_and_unknown_state_needs_decision() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        let moved = dir.path().join("lib-offline");
        let staging = root.join(".rc-staging");
        std::fs::create_dir_all(&root).unwrap();
        let content = b"offline-resume";
        let file = fixture_file(content);
        let mut receipt = fixture_receipt(&root, vec![file.clone()], content.len() as u64);
        let mut transport = ScriptedDownload {
            responses: vec![].into(),
            requests: vec![],
        };
        // Volume detached before the job starts: never falls back to another disk.
        std::fs::rename(&root, &moved).unwrap();
        assert_eq!(
            download_receipt(
                &mut transport,
                &mut receipt,
                &root,
                &staging,
                &[("https://huggingface.co/x".into(), None)],
                &StreamControl::default(),
                &mut |_| {},
            ),
            Err(DownloadError::StorageUnavailable)
        );
        assert!(!root.exists());
        // Reattach at the same local mapping and complete from scratch (no silent disk).
        std::fs::rename(&moved, &root).unwrap();
        let mut transport = ScriptedDownload {
            responses: vec![Ok((
                DownloadHead {
                    status: 200,
                    content_length: Some(content.len() as u64),
                    content_range: None,
                    validator: None,
                },
                vec![content.to_vec()],
            ))]
            .into(),
            requests: vec![],
        };
        let result = download_receipt(
            &mut transport,
            &mut receipt,
            &root,
            &staging,
            &[("https://huggingface.co/x".into(), None)],
            &StreamControl::default(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(result.state, DownloadState::Completed);
        // A failed job with an unverifiable staging remnant is never auto-resumed.
        let mut unknown = receipt.clone();
        unknown.receipt_id = "receipt-unknown".into();
        unknown.files = vec![fixture_file(b"different")];
        unknown.required_bytes = 9;
        unknown.network.max_bytes = 9 + 1024;
        unknown.result = Some(ReceiptResult {
            state: DownloadState::Failed,
            transferred_bytes: 2,
            verified: false,
            published: false,
            completed_at: Some(1),
            detail: Some("unknown".into()),
        });
        std::fs::create_dir_all(staging.join("Q8_0")).unwrap();
        std::fs::write(staging.join("Q8_0/model.rc-part"), b"xx").unwrap();
        assert_eq!(
            unknown.reconcile_full(&root, &staging).state,
            RecoveryState::NeedsUserDecision
        );
    }

    #[test]
    fn foreign_os_or_machine_lock_is_never_stolen_from_local_pid_absence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.lock");
        // Windows lock seen from Linux (dual boot): dead Windows PID locally says nothing.
        let foreign_os = DownloadLock {
            host: current_host(),
            os: if current_os() == "windows" {
                "linux"
            } else {
                "windows"
            }
            .into(),
            pid: u32::MAX - 7,
            started: None,
            token: 11,
        };
        std::fs::write(&path, serde_json::to_vec(&foreign_os).unwrap()).unwrap();
        assert!(matches!(
            acquire_lock(&path),
            Err(DownloadError::AlreadyInProgress)
        ));
        assert!(path.exists());
        // Another computer on a shared network library, even with a dead local PID.
        let remote = DownloadLock {
            host: "another-machine".into(),
            os: current_os(),
            pid: u32::MAX - 7,
            started: None,
            token: 12,
        };
        std::fs::write(&path, serde_json::to_vec(&remote).unwrap()).unwrap();
        assert!(matches!(
            acquire_lock(&path),
            Err(DownloadError::AlreadyInProgress)
        ));
        // Legacy lock without machine identity also fails closed.
        let legacy = r#"{"pid":999999,"started":null,"token":13}"#;
        std::fs::write(&path, legacy).unwrap();
        assert!(matches!(
            acquire_lock(&path),
            Err(DownloadError::AlreadyInProgress)
        ));
        // Same host+OS with a rebooted/expired identity token is stale and reclaimable.
        let rebooted = DownloadLock {
            host: current_host(),
            os: current_os(),
            pid: u32::MAX - 7,
            started: Some("old-boot-token".into()),
            token: 14,
        };
        std::fs::write(&path, serde_json::to_vec(&rebooted).unwrap()).unwrap();
        let guard = acquire_lock(&path).unwrap();
        drop(guard);
    }

    #[test]
    fn foreign_lock_is_reported_and_cleared_only_with_explicit_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        std::fs::create_dir_all(&root).unwrap();
        let staging = root.join(".rc-staging");
        std::fs::create_dir_all(&staging).unwrap();
        let content = b"tiny";
        let file = fixture_file(content);
        let receipt = fixture_receipt(&root, vec![file.clone()], content.len() as u64);
        let (part, meta, lock) = staging_paths(&staging, &file.path).unwrap();
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        std::fs::write(&part, b"part").unwrap();
        std::fs::write(&meta, b"{}").unwrap();
        let foreign = DownloadLock {
            host: "another-machine".into(),
            os: current_os(),
            pid: u32::MAX - 9,
            started: None,
            token: 77,
        };
        std::fs::write(&lock, serde_json::to_vec(&foreign).unwrap()).unwrap();
        assert_eq!(
            inspect_target_lock(&receipt, &staging),
            TargetLockState::Foreign {
                host: "another-machine".into(),
                os: current_os(),
                pid: u32::MAX - 9
            }
        );
        assert_eq!(
            clear_foreign_target_lock(&receipt, &staging, false),
            Err(DownloadError::ConfirmationRequired)
        );
        assert!(lock.exists(), "unconfirmed clear must not remove a lock");
        assert_eq!(
            clear_foreign_target_lock(&receipt, &staging, true).unwrap(),
            1
        );
        assert!(!lock.exists());
        assert_eq!(
            inspect_target_lock(&receipt, &staging),
            TargetLockState::Absent
        );

        // A live same-host lock is never cleared even with confirmation.
        let me = rc_core::process_identity::ProcessIdentity::current();
        let live = DownloadLock {
            host: current_host(),
            os: current_os(),
            pid: me.pid,
            started: me.started.clone(),
            token: 78,
        };
        std::fs::write(&lock, serde_json::to_vec(&live).unwrap()).unwrap();
        assert_eq!(
            inspect_target_lock(&receipt, &staging),
            TargetLockState::OwnOrLive
        );
        assert_eq!(
            clear_foreign_target_lock(&receipt, &staging, true),
            Err(DownloadError::AlreadyInProgress)
        );
        assert!(lock.exists());

        // Discard removes only staging and the receipt record, never published files.
        std::fs::create_dir_all(root.join("Q8_0")).unwrap();
        std::fs::write(root.join("Q8_0/published.gguf"), b"keep").unwrap();
        let removed = discard_staging(&receipt, &staging).unwrap();
        assert!(removed >= 3);
        assert!(!part.exists() && !meta.exists());
        receipt.save(&root).unwrap();
        assert_eq!(list_receipts(&root).unwrap().len(), 1);
        remove_receipt(&root, &receipt.receipt_id).unwrap();
        assert!(list_receipts(&root).unwrap().is_empty());
        assert!(!root.join("Q8_0/model.gguf").exists());
        assert!(root.join("Q8_0/published.gguf").exists());
    }

    #[test]
    fn concurrent_publications_of_different_models_do_not_lose_descriptor_updates() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        std::fs::create_dir_all(&root).unwrap();
        let descriptor = crate::library::initialize_library(&root, "lib").unwrap();
        let make = |repo: &str, path: &str, content: &[u8], id: &str| {
            let receipt = ReviewReceipt {
                version: 1,
                receipt_id: id.into(),
                owner: "alice".into(),
                operation: "hf.download".into(),
                repo_id: repo.into(),
                commit: "0123456789abcdef".into(),
                variant: "Q8_0".into(),
                files: vec![ReceiptFile {
                    path: path.into(),
                    size: content.len() as u64,
                    sha256: Some(hex(&Sha256::digest(content))),
                }],
                license: None,
                license_acknowledged: false,
                library_id: descriptor.library_id.clone(),
                destination_root: root.to_string_lossy().into(),
                required_bytes: content.len() as u64,
                expected_free_after: None,
                network: NetworkScope {
                    origins: vec!["https://huggingface.co".into()],
                    max_bytes: 1024,
                    purpose: "test".into(),
                },
                created_at: 1,
                result: None,
            };
            receipt.save(&root).unwrap();
            receipt
        };
        let one = make("org/one", "Q8_0/one.gguf", b"one-model", "receipt-one");
        let two = make("org/two", "Q8_0/two.gguf", b"two-model", "receipt-two");
        std::fs::create_dir_all(root.join("Q8_0")).unwrap();
        std::fs::write(root.join("Q8_0/one.gguf"), b"one-model").unwrap();
        std::fs::write(root.join("Q8_0/two.gguf"), b"two-model").unwrap();
        let root_one = root.clone();
        let root_two = root.clone();
        let t1 = std::thread::spawn(move || {
            let mut receipt = one;
            finalize_publish(&mut receipt, &root_one).unwrap();
        });
        let t2 = std::thread::spawn(move || {
            let mut receipt = two;
            finalize_publish(&mut receipt, &root_two).unwrap();
        });
        t1.join().unwrap();
        t2.join().unwrap();
        let final_descriptor = read_descriptor(&root).unwrap();
        assert!(
            final_descriptor
                .find_model("org/one", "0123456789abcdef", "Q8_0")
                .is_some()
        );
        assert!(
            final_descriptor
                .find_model("org/two", "0123456789abcdef", "Q8_0")
                .is_some()
        );
        assert!(!root.join(".rc-library.lock").exists());
    }

    #[test]
    fn insufficient_space_is_typed_before_any_staged_write() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        std::fs::create_dir_all(&root).unwrap();
        let receipt = ReviewReceipt {
            version: 1,
            receipt_id: "receipt-space".into(),
            owner: "alice".into(),
            operation: "hf.download".into(),
            repo_id: "org/model".into(),
            commit: "0123456789abcdef".into(),
            variant: "Q8_0".into(),
            files: vec![ReceiptFile {
                path: "Q8_0/model.gguf".into(),
                size: u64::MAX / 2,
                sha256: None,
            }],
            license: None,
            license_acknowledged: true,
            library_id: LibraryId::parse("a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d").unwrap(),
            destination_root: root.to_string_lossy().into(),
            required_bytes: u64::MAX / 2,
            expected_free_after: None,
            network: NetworkScope {
                origins: vec![],
                max_bytes: u64::MAX,
                purpose: "fixture".into(),
            },
            created_at: 1,
            result: None,
        };
        struct NeverCalled;
        impl super::DownloadTransport for NeverCalled {
            fn fetch(
                &mut self,
                _request: &super::DownloadRequest,
                _control: &super::StreamControl,
                _on_head: &mut dyn FnMut(&super::DownloadHead) -> Result<(), super::DownloadError>,
                _sink: &mut dyn FnMut(&[u8]) -> Result<(), super::DownloadError>,
            ) -> Result<(), super::DownloadError> {
                panic!("no network request may be sent when space is already known to be short")
            }
        }
        let staging = root.join(".rc-staging");
        let error = super::download_file(
            &mut NeverCalled,
            &receipt,
            &root,
            &staging,
            &receipt.files[0],
            "https://huggingface.co/org/model/resolve/abc/model.gguf",
            None,
            &super::StreamControl::default(),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(error, super::DownloadError::InsufficientSpace);
        assert!(!root.join("Q8_0/model.gguf").exists());
        assert!(!staging.join("Q8_0/model.gguf.rc-part").exists());
    }
}
