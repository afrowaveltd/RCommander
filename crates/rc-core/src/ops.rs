//! File operations: copy, move, delete, rename, create.
//!
//! Every operation is cancellable and reports progress, so the same code can
//! drive a modal progress dialog on the desktop, a background transfer queue or
//! an MCP tool call.

use crate::error::{CoreError, CoreResult};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Shared cancellation and pause flag. Workers consult it between chunks and items so a paused
/// job stops writing promptly without losing its place; cancellation is distinct from pausing.
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    pub fn check(&self) -> CoreResult<()> {
        if self.is_cancelled() {
            Err(CoreError::Cancelled)
        } else {
            Ok(())
        }
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Check cancellation and pause. A paused worker returns `CoreError::Paused` at the next
    /// chunk boundary so it stops writing promptly and releases its worker slot instead of
    /// blocking; resuming starts a fresh worker from the last persisted item boundary.
    pub fn checkpoint(&self) -> CoreResult<()> {
        self.check()?;
        if self.is_paused() {
            Err(CoreError::Paused)
        } else {
            Ok(())
        }
    }
}

/// Live-transfer pacing limit shared between the durable worker and its control API. A value of
/// zero (or an unset control) means unlimited. `set_initial_if_unset` lets a fresh worker adopt
/// the persisted requested limit without overwriting a newer edit that raced worker startup.
#[derive(Debug)]
pub struct RateLimitControl {
    configured: AtomicBool,
    limit_bytes_per_sec: AtomicU64,
}

impl RateLimitControl {
    pub fn new() -> Self {
        Self {
            configured: AtomicBool::new(false),
            limit_bytes_per_sec: AtomicU64::new(0),
        }
    }

    pub fn with_limit(limit: Option<u64>) -> Self {
        let control = Self::new();
        control.set_limit(limit);
        control
    }

    pub fn set_limit(&self, limit: Option<u64>) {
        self.limit_bytes_per_sec
            .store(limit.unwrap_or(0), Ordering::SeqCst);
        self.configured.store(true, Ordering::SeqCst);
    }

    pub fn set_initial_if_unset(&self, limit: Option<u64>) {
        if self
            .configured
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.limit_bytes_per_sec
                .store(limit.unwrap_or(0), Ordering::SeqCst);
        }
    }

    pub fn is_configured(&self) -> bool {
        self.configured.load(Ordering::SeqCst)
    }

    pub fn limit(&self) -> Option<u64> {
        if !self.is_configured() {
            return None;
        }
        match self.limit_bytes_per_sec.load(Ordering::SeqCst) {
            0 => None,
            value => Some(value),
        }
    }

    pub fn effective_limit(&self, fallback: Option<u64>) -> Option<u64> {
        if self.is_configured() {
            self.limit()
        } else {
            fallback.filter(|limit| *limit > 0)
        }
    }
}

impl Default for RateLimitControl {
    fn default() -> Self {
        Self::new()
    }
}

/// Progress of a long running operation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub files_done: u64,
    pub files_total: u64,
    /// File currently being processed.
    pub current: PathBuf,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        if self.bytes_total == 0 {
            if self.files_total == 0 {
                0.0
            } else {
                (self.files_done as f32 / self.files_total as f32).clamp(0.0, 1.0)
            }
        } else {
            (self.bytes_done as f32 / self.bytes_total as f32).clamp(0.0, 1.0)
        }
    }
}

/// What to do when the destination already exists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverwriteMode {
    /// Fail with [`CoreError::Invalid`].
    #[default]
    Fail,
    /// Replace the destination.
    Overwrite,
    /// Leave the destination untouched and skip the source.
    Skip,
    /// Copy next to the existing file as `name (2).ext`.
    Rename,
    /// Append the source content to the destination file.
    Append,
}

/// Deterministic fault injection for tests. Never set by the UI or normal callers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferFault {
    /// Corrupt the staged bytes before verification re-reads them.
    CorruptWrittenData,
    /// Fail the flush/sync step of the staged file.
    FailFlush,
    /// Fail publication of the staged replacement.
    FailPublish,
    /// Treat a same-volume rename as a genuine cross-device move.
    ForceCrossDevice,
    /// Fail removal of the source after publication (cleanup failure).
    FailSourceCleanup,
    /// Add an extra child to a source directory while its move is in progress.
    AddSourceChildDuringMove,
    /// Simulate insufficient destination space during the next write.
    InsufficientSpace,
    /// Simulate a suspected media error during the next write.
    MediaError,
    /// Simulate a disappeared destination during the next write.
    DestinationLost,
    /// Simulate a directory enumeration failure while planning a nested directory.
    DirectoryReadError,
    /// Simulate a process interruption immediately after the old destination becomes the backup.
    InterruptAfterBackup,
    /// Simulate a process interruption immediately after the staged replacement takes its name.
    InterruptAfterStageRename,
    /// Fail the staged-replacement rename after the old destination became the backup.
    FailStageRename,
    /// Fail both the staged-replacement rename and the rollback that should restore the backup.
    FailStageRenameAndRollback,
    /// Force the conservative exclusive-create publication fallback even when hard links work.
    DisableHardLink,
    /// Add an untracked source child after the final verification comparison, before cleanup.
    AddSourceChildAfterVerify,
    /// Add an untracked source child inside a nested directory during cleanup.
    AddSourceChildDuringNestedCleanup,
}

/// Snapshot of a path used to prove a destination or backup is still the approved original.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileState {
    pub exists: bool,
    pub kind: String,
    pub identity: Option<String>,
    pub len: u64,
    pub modified_nanos: Option<u64>,
}

/// Capture metadata including file identity for publication expectations and rollback proof.
pub fn file_state(path: &Path) -> FileState {
    match fs::symlink_metadata(path) {
        Ok(md) => FileState {
            exists: true,
            kind: if md.file_type().is_symlink() {
                "symlink".into()
            } else if md.is_dir() {
                "dir".into()
            } else if md.is_file() {
                "file".into()
            } else {
                "special".into()
            },
            identity: path_identity(path),
            len: md.len(),
            modified_nanos: md
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64),
        },
        Err(_) => FileState {
            exists: false,
            kind: "missing".into(),
            identity: None,
            len: 0,
            modified_nanos: None,
        },
    }
}

/// Deterministic observation points for publication race tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicationPoint {
    StagingComplete,
    BeforeBackupMove,
    BackupMoved,
    BeforeStageRename,
    /// Deterministic barrier after the final existence check and immediately before the
    /// directory entry is changed. Test-only; production leaves the hook unset.
    AfterFinalExistenceCheck,
    /// Deterministic barrier immediately before restoring a backup into its original path.
    BeforeRestoreRename,
    StageRenamed,
}

#[doc(hidden)]
pub type PublicationHook = std::sync::Arc<dyn Fn(PublicationPoint, &Path) + Send + Sync>;
type StageCreatedCallback<'a> = &'a mut dyn FnMut(&Path, Option<&str>) -> CoreResult<()>;

/// Deterministic observation points inside the no-replace fallback used on platforms or
/// filesystems without an atomic no-replace rename. Test-only; production leaves the hook unset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoReplaceFallbackPoint {
    /// The new link exists at the destination; the source name has not been touched yet.
    AfterLink,
    /// Immediately before the source name is moved to a private sibling name for inspection.
    BeforeSourceRemoval,
    /// Immediately before the verified private duplicate is removed after the source name moved.
    BeforePrivateCleanup,
}

#[doc(hidden)]
pub type NoReplaceFallbackHook = std::sync::Arc<
    dyn Fn(NoReplaceFallbackPoint, &Path, &Path) -> std::io::Result<()> + Send + Sync,
>;

struct NoReplaceFallbackTestControl {
    prefix: PathBuf,
    hook: Option<NoReplaceFallbackHook>,
}

fn no_replace_fallback_test_control()
-> &'static std::sync::Mutex<Option<NoReplaceFallbackTestControl>> {
    static CONTROL: std::sync::OnceLock<std::sync::Mutex<Option<NoReplaceFallbackTestControl>>> =
        std::sync::OnceLock::new();
    CONTROL.get_or_init(|| std::sync::Mutex::new(None))
}

static NO_REPLACE_FALLBACK_TEST_ENABLED: AtomicBool = AtomicBool::new(false);

/// Test-only: force [`rename_no_replace`] for paths below `prefix` to use the documented
/// fallback and invoke `hook` at its observation points. Always clear with `(None, None)`.
#[doc(hidden)]
pub fn set_no_replace_fallback_for_test(
    prefix: Option<PathBuf>,
    hook: Option<NoReplaceFallbackHook>,
) {
    let mut control = no_replace_fallback_test_control()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    match prefix {
        Some(prefix) => {
            *control = Some(NoReplaceFallbackTestControl { prefix, hook });
            NO_REPLACE_FALLBACK_TEST_ENABLED.store(true, Ordering::SeqCst);
        }
        None => {
            *control = None;
            NO_REPLACE_FALLBACK_TEST_ENABLED.store(false, Ordering::SeqCst);
        }
    }
}

fn force_no_replace_fallback_for_test(from: &Path) -> bool {
    if !NO_REPLACE_FALLBACK_TEST_ENABLED.load(Ordering::Relaxed) {
        return false;
    }
    no_replace_fallback_test_control()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .is_some_and(|control| from.starts_with(&control.prefix))
}

fn call_no_replace_fallback_hook(
    point: NoReplaceFallbackPoint,
    from: &Path,
    to: &Path,
) -> std::io::Result<()> {
    let hook = {
        let control = no_replace_fallback_test_control()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        control
            .as_ref()
            .filter(|control| from.starts_with(&control.prefix))
            .and_then(|control| control.hook.clone())
    };
    match hook {
        Some(hook) => hook(point, from, to),
        None => Ok(()),
    }
}

fn publication_hook() -> &'static std::sync::Mutex<Option<PublicationHook>> {
    static HOOK: std::sync::OnceLock<std::sync::Mutex<Option<PublicationHook>>> =
        std::sync::OnceLock::new();
    HOOK.get_or_init(|| std::sync::Mutex::new(None))
}

/// Test-only hook consulted at publication boundaries. Tests must target a unique destination
/// path and clear the hook afterwards; production code leaves it unset.
#[doc(hidden)]
pub fn set_publication_hook_for_test(hook: Option<PublicationHook>) {
    *publication_hook().lock().unwrap_or_else(|p| p.into_inner()) = hook;
}

fn call_publication_hook(point: PublicationPoint, dest: &Path) {
    let hook = publication_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook(point, dest);
    }
}

/// Options shared by copy and move.
#[derive(Clone, Debug)]
pub struct TransferOptions {
    pub overwrite: OverwriteMode,
    /// Preserve file modification times.
    pub preserve_times: bool,
    /// Recursively copy directories.
    pub recursive: bool,
    /// Copy symbolic links as links instead of following them.
    pub keep_symlinks: bool,
    /// Copy unix permission bits.
    pub preserve_permissions: bool,
    /// Previously a UI overwrite hook. Kept for compatibility; `Fail` is the honest default when
    /// no explicit overwrite mode was chosen.
    pub confirm_overwrite: bool,
    /// Re-read and compare the written content with the source before publishing it.
    pub verify: bool,
    /// Copy buffer size in bytes.
    pub buffer_size: usize,
    /// Optional pacing limit for staged writes.
    pub rate_limit_bytes_per_sec: Option<u64>,
    /// Optional live pacing control. When present it overrides
    /// `rate_limit_bytes_per_sec` once configured and lets a running job's limit be changed
    /// between staging chunks (within one chunk plus the 20 ms pacer wake bound).
    pub rate_limit_control: Option<Arc<RateLimitControl>>,
    /// Test-only fault injection.
    pub fault: Option<TransferFault>,
    /// Test-only: simulate a genuine cross-device move even on the same volume.
    pub force_cross_device: bool,
    /// Snapshot the destination must still match at publication (proves the approved original
    /// was not changed by a concurrent writer while the new content was being staged).
    pub expected_target: Option<FileState>,
    /// Leave a replaced destination's backup in place after successful publication so the durable
    /// queue can persist confirmed publication first and then remove or preserve the backup with
    /// ownership proof. Direct callers keep the default automatic cleanup.
    pub keep_backup_until_cleanup: bool,
}

impl Default for TransferOptions {
    fn default() -> Self {
        TransferOptions {
            overwrite: OverwriteMode::Fail,
            preserve_times: true,
            recursive: true,
            keep_symlinks: true,
            preserve_permissions: true,
            confirm_overwrite: false,
            verify: false,
            buffer_size: 256 * 1024,
            rate_limit_bytes_per_sec: None,
            rate_limit_control: None,
            fault: None,
            force_cross_device: false,
            expected_target: None,
            keep_backup_until_cleanup: false,
        }
    }
}

/// A per-item failure retained while healthy siblings continue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferFailure {
    pub path: PathBuf,
    pub code: &'static str,
    pub message: String,
}

/// Summary of a completed transfer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransferOutcome {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    pub skipped: u64,
    /// Destination paths that were written, in completion order.
    pub written: Vec<PathBuf>,
    /// Recoverable per-item failures discovered while healthy siblings continued.
    pub failures: Vec<TransferFailure>,
    /// Non-fatal metadata warnings (for example a preserved time could not be applied).
    pub warnings: Vec<String>,
}

type ProgressFn<'a> = dyn FnMut(&Progress) + 'a;

/// Recursively calculate the size and number of files below `path`.
pub fn measure(path: &Path, cancel: &CancelToken) -> CoreResult<(u64, u64)> {
    let md = fs::symlink_metadata(path).map_err(|e| CoreError::io(path, e))?;
    if md.is_dir() {
        let mut bytes = 0;
        let mut files = 0;
        let rd = fs::read_dir(path).map_err(|e| CoreError::io(path, e))?;
        for item in rd {
            cancel.check()?;
            let item = item.map_err(|e| CoreError::io(path, e))?;
            let (b, f) = measure(&item.path(), cancel)?;
            bytes += b;
            files += f;
        }
        Ok((bytes, files))
    } else if md.file_type().is_symlink() {
        Ok((0, 1))
    } else {
        Ok((md.len(), 1))
    }
}

/// Copy a single path (file, symlink or directory tree) to `dest`.
///
/// Nested per-item failures are collected in [`TransferOutcome::failures`] while healthy
/// siblings continue; a failure of the root item itself is returned as an error. A cancelled
/// operation removes only a new destination root it created, and never touches an existing one.
pub fn copy(
    src: &Path,
    dest: &Path,
    opts: &TransferOptions,
    cancel: &CancelToken,
    progress: Option<&mut ProgressFn<'_>>,
) -> CoreResult<TransferOutcome> {
    cancel.checkpoint()?;
    if same_file(src, dest) {
        return Err(CoreError::Invalid(format!(
            "source and destination are the same file: {}",
            src.display()
        )));
    }
    if destination_inside_source(src, dest)? {
        return Err(CoreError::Invalid(format!(
            "destination {} is inside source directory {}",
            dest.display(),
            src.display()
        )));
    }
    let dest_existed = path_exists(dest);
    let mut outcome = TransferOutcome::default();
    let mut progress = progress;
    match copy_inner(src, dest, opts, cancel, &mut outcome, &mut progress) {
        Ok(()) => Ok(outcome),
        Err(error) => {
            if !dest_existed && (error.is_cancelled() || error.is_paused()) {
                let _ = remove_created_root(dest);
            }
            Err(error)
        }
    }
}

fn copy_inner(
    src: &Path,
    dest: &Path,
    opts: &TransferOptions,
    cancel: &CancelToken,
    outcome: &mut TransferOutcome,
    progress: &mut Option<&mut ProgressFn<'_>>,
) -> CoreResult<()> {
    cancel.checkpoint()?;
    let md = fs::symlink_metadata(src).map_err(|e| CoreError::io(src, e))?;
    let ft = md.file_type();

    if ft.is_symlink() && opts.keep_symlinks {
        if path_exists(dest) {
            match opts.overwrite {
                OverwriteMode::Skip => {
                    outcome.skipped += 1;
                    return Ok(());
                }
                OverwriteMode::Fail => return Err(exists_error(dest)),
                OverwriteMode::Rename => {
                    let renamed = unique_name(dest);
                    return symlink_copy_atomic(src, &renamed, opts, cancel, outcome, progress);
                }
                OverwriteMode::Overwrite | OverwriteMode::Append => {}
            }
        }
        return symlink_copy_atomic(src, dest, opts, cancel, outcome, progress);
    }

    if ft.is_dir() {
        if !opts.recursive {
            return Err(CoreError::Invalid(format!(
                "{} is a directory",
                src.display()
            )));
        }
        if path_exists(dest) {
            let dest_md = fs::symlink_metadata(dest).map_err(|e| CoreError::io(dest, e))?;
            if !dest_md.is_dir() {
                return Err(CoreError::Invalid(format!(
                    "destination {} exists and is not a directory",
                    dest.display()
                )));
            }
        } else {
            fs::create_dir_all(dest).map_err(|e| CoreError::io(dest, e))?;
            outcome.dirs += 1;
        }
        let rd = fs::read_dir(src).map_err(|e| CoreError::io(src, e))?;
        for item in rd {
            cancel.checkpoint()?;
            let item = match item {
                Ok(item) => item,
                Err(error) => {
                    outcome.failures.push(TransferFailure {
                        path: src.to_path_buf(),
                        code: "directory_read_error",
                        message: CoreError::io(src, error).to_string(),
                    });
                    continue;
                }
            };
            let name = item.file_name();
            let child_src = item.path();
            let child_dest = dest.join(&name);
            if let Err(error) = copy_inner(&child_src, &child_dest, opts, cancel, outcome, progress)
            {
                if error.is_cancelled() {
                    return Err(error);
                }
                outcome.failures.push(TransferFailure {
                    path: child_src,
                    code: failure_code(&error),
                    message: error.to_string(),
                });
            }
        }
        return Ok(());
    }

    // Regular file (or a special file which we refuse to copy).
    if !ft.is_file() {
        return Err(CoreError::Unsupported(format!(
            "cannot copy special file {}",
            src.display()
        )));
    }
    let mut dest_path = dest.to_path_buf();
    let mut mode = opts.overwrite;
    if path_exists(&dest_path) {
        match mode {
            OverwriteMode::Skip => {
                outcome.skipped += 1;
                return Ok(());
            }
            OverwriteMode::Fail => return Err(exists_error(&dest_path)),
            OverwriteMode::Rename => {
                dest_path = unique_name(&dest_path);
                mode = OverwriteMode::Fail;
            }
            OverwriteMode::Overwrite | OverwriteMode::Append => {}
        }
    }
    if let Some(parent) = dest_path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(|e| CoreError::io(parent, e))?;
    }
    if mode == OverwriteMode::Append {
        let (copied, warnings) =
            append_file_atomic(src, &dest_path, opts, cancel, progress, outcome)?;
        outcome.warnings.extend(warnings);
        outcome.bytes += copied;
    } else {
        let copied = copy_file_atomic(src, &dest_path, opts, cancel, progress, outcome)?;
        outcome.bytes += copied;
    }
    outcome.files += 1;
    outcome.written.push(dest_path);
    Ok(())
}

struct StagedMetadata {
    modified: Option<std::time::SystemTime>,
    permissions: Option<fs::Permissions>,
}

fn metadata_to_preserve(src: &Path, opts: &TransferOptions) -> StagedMetadata {
    let md = match fs::metadata(src) {
        Ok(md) => md,
        Err(_) => {
            return StagedMetadata {
                modified: None,
                permissions: None,
            };
        }
    };
    StagedMetadata {
        modified: if opts.preserve_times {
            md.modified().ok()
        } else {
            None
        },
        permissions: if opts.preserve_permissions {
            Some(md.permissions())
        } else {
            None
        },
    }
}

fn apply_staged_metadata(path: &Path, meta: &StagedMetadata, warnings: &mut Vec<String>) {
    if let Some(mtime) = meta.modified
        && let Err(error) = set_mtime(path, mtime)
    {
        warnings.push(format!(
            "could not preserve modification time on {}: {error}",
            path.display()
        ));
    }
    if let Some(permissions) = &meta.permissions
        && let Err(error) = fs::set_permissions(path, permissions.clone())
    {
        warnings.push(format!(
            "could not preserve permissions on {}: {error}",
            path.display()
        ));
    }
}

fn temp_sibling(dest: &Path, tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let serial = COUNTER.fetch_add(1, AtomicOrdering::SeqCst);
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "transfer".to_string());
    parent.join(format!(
        ".{name}.rcux-{tag}-{}-{serial}",
        std::process::id()
    ))
}

/// Safely replace `dest` with `stage`, preserving the previous destination if publication
/// fails. When the caller supplies a persisted `backup_path`, it is used so a crash between the
/// backup rename and publication can be recovered by the durable transfer job.
///
/// Publication checks the approved target snapshot again immediately before moving it aside and
/// verifies the resulting backup; concurrent writer data is preserved rather than overwritten.
/// With `keep_backup_until_cleanup` the proven backup is left in place for the durable queue to
/// remove only after confirmed publication is persisted.
pub fn publish_staged(
    stage: &Path,
    dest: &Path,
    opts: &TransferOptions,
    backup_path: Option<&Path>,
) -> CoreResult<Option<String>> {
    if opts.fault == Some(TransferFault::FailPublish) {
        return Err(CoreError::io(
            dest,
            std::io::Error::other("injected publication failure"),
        ));
    }
    let original = file_state(dest);
    call_publication_hook(PublicationPoint::StagingComplete, dest);
    let existing = path_exists(dest);
    if matches!(opts.overwrite, OverwriteMode::Fail | OverwriteMode::Skip) {
        if existing {
            return Err(exists_error(dest));
        }
        return publish_no_clobber(stage, dest, opts);
    }
    if let Some(expected) = &opts.expected_target {
        let now = file_state(dest);
        if now != *expected {
            return Err(target_changed_error(
                dest,
                "changed after approval; competing data was preserved",
            ));
        }
    }
    if !existing {
        // A fresh destination approved as Overwrite/Append (direct callers) still publishes with
        // atomic no-clobber semantics; a queue-approved replacement expects the original target
        // to exist and was rejected above when it disappeared.
        return publish_no_clobber(stage, dest, opts);
    }
    let backup = backup_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| temp_sibling(dest, "bak"));
    if path_exists(&backup) {
        return Err(temp_conflict_error(
            &backup,
            "already exists; refusing to overwrite or delete it",
        ));
    }
    let original_state = opts.expected_target.clone().unwrap_or(original);
    call_publication_hook(PublicationPoint::BeforeBackupMove, dest);
    if let Some(expected) = &opts.expected_target
        && file_state(dest) != *expected
    {
        return Err(target_changed_error(
            dest,
            "changed immediately before publication; competing data was preserved",
        ));
    }
    if let Err(error) = rename_no_replace(dest, &backup) {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            return Err(temp_conflict_error(
                &backup,
                "already exists; refusing to overwrite or delete it",
            ));
        }
        return Err(CoreError::io(dest, error));
    }
    call_publication_hook(PublicationPoint::BackupMoved, dest);
    if opts.fault == Some(TransferFault::InterruptAfterBackup) {
        return Err(CoreError::Invalid(format!(
            "publication_interrupted_after_backup: previous destination preserved at {}; new destination not published",
            backup.display()
        )));
    }
    let moved_state = file_state(&backup);
    if moved_state != original_state {
        // A concurrent writer changed the destination between the check and the rename. The
        // moved file is the competing data (or an unrelated replacement); restore it rather than
        // clobbering it, and preserve it if the destination path is occupied again.
        return rollback_conflict_or_restore(
            &backup,
            dest,
            "target_changed: destination changed before publication; competing data preserved",
            opts,
        );
    }
    call_publication_hook(PublicationPoint::BeforeStageRename, dest);
    if path_exists(dest) {
        return Err(CoreError::Invalid(format!(
            "target_changed: new destination {} appeared during publication; previous destination preserved at {}",
            dest.display(),
            backup.display()
        )));
    }
    call_publication_hook(PublicationPoint::AfterFinalExistenceCheck, dest);
    let stage_rename_result = if matches!(
        opts.fault,
        Some(TransferFault::FailStageRename) | Some(TransferFault::FailStageRenameAndRollback)
    ) {
        Err(std::io::Error::other(
            "injected publication failure after backup",
        ))
    } else {
        rename_no_replace(stage, dest)
    };
    match stage_rename_result {
        Ok(()) => {
            call_publication_hook(PublicationPoint::StageRenamed, dest);
            if opts.fault == Some(TransferFault::InterruptAfterStageRename) {
                return Err(CoreError::Invalid(format!(
                    "publication_interrupted_after_stage_rename: previous destination preserved at {}; destination has newly published bytes",
                    backup.display()
                )));
            }
            if opts.keep_backup_until_cleanup {
                return Ok(None);
            }
            let backup_now = file_state(&backup);
            if backup_now != original_state {
                return Ok(Some(format!(
                    "previous destination backup {} changed or disappeared during publication; preserved for review",
                    backup.display()
                )));
            }
            match remove_path_if_exists(&backup) {
                Ok(()) => Ok(None),
                Err(error) => Ok(Some(format!(
                    "could not remove previous destination backup {}: {error}",
                    backup.display()
                ))),
            }
        }
        Err(error) => {
            if path_exists(dest) {
                return Err(CoreError::Invalid(format!(
                    "publication_rollback_failed: publication failed ({error}) and destination {} is now occupied; previous destination preserved at {}",
                    dest.display(),
                    backup.display()
                )));
            }
            call_publication_hook(PublicationPoint::BeforeRestoreRename, dest);
            let restored = if opts.fault == Some(TransferFault::FailStageRenameAndRollback) {
                Err(std::io::Error::other("injected rollback failure"))
            } else {
                rename_no_replace(&backup, dest)
            };
            match restored {
                Ok(()) => Err(CoreError::io(dest, error)),
                Err(restore_error) => Err(CoreError::Invalid(format!(
                    "publication_rollback_failed: publication failed ({error}); rollback failed ({restore_error}); previous destination preserved at {}",
                    backup.display()
                ))),
            }
        }
    }
}

fn target_changed_error(dest: &Path, detail: &str) -> CoreError {
    CoreError::Invalid(format!(
        "target_changed: destination {} {detail}",
        dest.display()
    ))
}

fn temp_conflict_error(path: &Path, detail: &str) -> CoreError {
    CoreError::Invalid(format!(
        "temp_path_conflict: temporary path {} {detail}",
        path.display()
    ))
}

fn rollback_conflict_or_restore(
    backup: &Path,
    dest: &Path,
    reason: &str,
    opts: &TransferOptions,
) -> CoreResult<Option<String>> {
    if path_exists(dest) {
        return Err(CoreError::Invalid(format!(
            "{reason}; previous destination preserved at {}; new destination {} was left untouched",
            backup.display(),
            dest.display()
        )));
    }
    call_publication_hook(PublicationPoint::BeforeRestoreRename, dest);
    let restored = if opts.fault == Some(TransferFault::FailStageRenameAndRollback) {
        Err(std::io::Error::other("injected rollback failure"))
    } else {
        rename_no_replace(backup, dest)
    };
    match restored {
        Ok(()) => Err(CoreError::Invalid(reason.to_string())),
        Err(error) => Err(CoreError::Invalid(format!(
            "publication_rollback_failed: {reason}; rollback failed ({error}); previous destination preserved at {}",
            backup.display()
        ))),
    }
}

fn publish_no_clobber(
    stage: &Path,
    dest: &Path,
    opts: &TransferOptions,
) -> CoreResult<Option<String>> {
    call_publication_hook(PublicationPoint::AfterFinalExistenceCheck, dest);
    if opts.fault != Some(TransferFault::DisableHardLink) {
        match fs::hard_link(stage, dest) {
            Ok(()) => {
                let _ = remove_path_if_exists(stage);
                return Ok(None);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(exists_error(dest));
            }
            Err(_) => {}
        }
    }
    // Conservative fallback when atomic hard links are unavailable: reserve the destination with
    // exclusive create (an existing or competing target makes this fail without touching it) and
    // stream the staged bytes into the file this job exclusively created.
    let mut output = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(exists_error(dest));
        }
        Err(error) => return Err(CoreError::io(dest, error)),
    };
    let reserved_identity = path_identity(dest);
    let copy_result: CoreResult<()> = (|| {
        let mut input = fs::File::open(stage).map_err(|e| CoreError::io(stage, e))?;
        std::io::copy(&mut input, &mut output).map_err(|e| CoreError::io(dest, e))?;
        output.flush().map_err(|e| CoreError::io(dest, e))?;
        output.sync_all().map_err(|e| CoreError::io(dest, e))?;
        Ok(())
    })();
    drop(output);
    if let Err(error) = copy_result {
        if reserved_identity.is_some() && path_identity(dest) == reserved_identity {
            let _ = remove_path_if_exists(dest);
        }
        return Err(error);
    }
    if let Ok(metadata) = fs::metadata(stage) {
        let _ = fs::set_permissions(dest, metadata.permissions());
        if let Ok(modified) = metadata.modified() {
            let _ = set_mtime(dest, modified);
        }
    }
    let _ = remove_path_if_exists(stage);
    Ok(None)
}

fn cleanup_created_stage(stage: &Path, identity: Option<&str>) {
    if let Some(identity) = identity
        && path_identity(stage).as_deref() == Some(identity)
    {
        let _ = remove_path_if_exists(stage);
    }
}

/// Stage one regular file copy through a caller-owned path without publishing it. The optional
/// callback runs immediately after exclusive creation with the created file's identity so the
/// durable queue can persist ownership proof before any bytes are written.
#[allow(clippy::too_many_arguments)]
pub fn stage_file_copy(
    src: &Path,
    dest: &Path,
    stage: &Path,
    opts: &TransferOptions,
    cancel: &CancelToken,
    progress: &mut Option<&mut ProgressFn<'_>>,
    warnings: &mut Vec<String>,
    on_stage_created: Option<StageCreatedCallback<'_>>,
) -> CoreResult<u64> {
    use std::io::{Seek, SeekFrom};
    let mut input = fs::File::open(src).map_err(|e| CoreError::io(src, e))?;
    let mut output = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(stage)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(temp_conflict_error(
                stage,
                "already exists; refusing to reuse or delete it",
            ));
        }
        Err(error) => return Err(CoreError::io(stage, error)),
    };
    let stage_identity = path_identity(stage);
    if let Some(callback) = on_stage_created {
        let result = callback(stage, stage_identity.as_deref());
        if let Err(error) = result {
            drop(output);
            cleanup_created_stage(stage, stage_identity.as_deref());
            return Err(error);
        }
    }
    let buffer_size = opts.buffer_size.max(1);
    let mut buf = vec![0u8; buffer_size];
    let mut written = 0u64;
    let mut pacing = RatePacing::new(opts.rate_limit_bytes_per_sec);
    let write_result: CoreResult<()> = (|| {
        loop {
            cancel.checkpoint()?;
            if let Some(fault) = opts.fault {
                fault_write_error(fault, dest)?;
            }
            let n = input.read(&mut buf).map_err(|e| CoreError::io(src, e))?;
            if n == 0 {
                break;
            }
            output
                .write_all(&buf[..n])
                .map_err(|e| CoreError::io(dest, e))?;
            written += n as u64;
            if let Some(cb) = progress {
                cb(&Progress {
                    bytes_done: written,
                    current: src.to_path_buf(),
                    ..Progress::default()
                });
            }
            pacing.pace(
                written,
                opts.rate_limit_bytes_per_sec,
                opts.rate_limit_control.as_deref(),
                cancel,
            )?;
        }
        if opts.fault == Some(TransferFault::CorruptWrittenData) {
            output.sync_all().map_err(|e| CoreError::io(dest, e))?;
            output
                .seek(SeekFrom::Start(0))
                .map_err(|e| CoreError::io(dest, e))?;
            let mut first = [0u8; 1];
            let mut probe = fs::File::open(stage).map_err(|e| CoreError::io(stage, e))?;
            probe
                .read_exact(&mut first)
                .map_err(|e| CoreError::io(stage, e))?;
            first[0] ^= 0xFF;
            output
                .write_all(&first)
                .map_err(|e| CoreError::io(dest, e))?;
        }
        if opts.fault == Some(TransferFault::FailFlush) {
            return Err(CoreError::io(
                dest,
                std::io::Error::other("injected flush failure"),
            ));
        }
        output.flush().map_err(|e| CoreError::io(dest, e))?;
        output.sync_all().map_err(|e| CoreError::io(dest, e))?;
        Ok(())
    })();
    drop(output);
    if let Err(error) = write_result {
        cleanup_created_stage(stage, stage_identity.as_deref());
        return Err(error);
    }
    drop(input);
    if opts.verify
        && let Err(error) = verify_same_contents(src, stage)
    {
        cleanup_created_stage(stage, stage_identity.as_deref());
        return Err(error);
    }
    let meta = metadata_to_preserve(src, opts);
    apply_staged_metadata(stage, &meta, warnings);
    Ok(written)
}

/// Copy one regular file through caller-owned stage/backup paths. The durable transfer queue uses
/// the staged/publication phases directly; this wrapper keeps the shared operation-layer contract.
#[allow(clippy::too_many_arguments)]
pub fn copy_file_with_staging(
    src: &Path,
    dest: &Path,
    stage: &Path,
    backup: &Path,
    opts: &TransferOptions,
    cancel: &CancelToken,
    progress: &mut Option<&mut ProgressFn<'_>>,
    warnings: &mut Vec<String>,
) -> CoreResult<u64> {
    let written = stage_file_copy(src, dest, stage, opts, cancel, progress, warnings, None)?;
    let stage_identity = path_identity(stage);
    match publish_staged(stage, dest, opts, Some(backup)) {
        Ok(warning) => {
            if let Some(warning) = warning {
                warnings.push(warning);
            }
            Ok(written)
        }
        Err(error) => {
            cleanup_created_stage(stage, stage_identity.as_deref());
            Err(error)
        }
    }
}

fn copy_file_atomic(
    src: &Path,
    dest: &Path,
    opts: &TransferOptions,
    cancel: &CancelToken,
    progress: &mut Option<&mut ProgressFn<'_>>,
    outcome: &mut TransferOutcome,
) -> CoreResult<u64> {
    let stage = temp_sibling(dest, "tmp");
    let backup = temp_sibling(dest, "bak");
    let mut warnings = Vec::new();
    let copied = copy_file_with_staging(
        src,
        dest,
        &stage,
        &backup,
        opts,
        cancel,
        progress,
        &mut warnings,
    )?;
    outcome.warnings.extend(warnings);
    Ok(copied)
}

fn append_file_atomic(
    src: &Path,
    dest: &Path,
    opts: &TransferOptions,
    cancel: &CancelToken,
    progress: &mut Option<&mut ProgressFn<'_>>,
    outcome: &mut TransferOutcome,
) -> CoreResult<(u64, Vec<String>)> {
    let stage = temp_sibling(dest, "tmp");
    let backup = temp_sibling(dest, "bak");
    let mut warnings = Vec::new();
    let copied = append_file_with_staging(
        src,
        dest,
        &stage,
        &backup,
        opts,
        cancel,
        progress,
        &mut warnings,
    )?;
    outcome.warnings.extend(warnings.clone());
    Ok((copied, warnings))
}

/// Stage the full result of an append (existing destination bytes followed by source bytes)
/// without publishing it. The original destination is not opened for writing.
#[allow(clippy::too_many_arguments)]
pub fn stage_append_file(
    src: &Path,
    dest: &Path,
    stage: &Path,
    opts: &TransferOptions,
    cancel: &CancelToken,
    progress: &mut Option<&mut ProgressFn<'_>>,
    warnings: &mut Vec<String>,
    on_stage_created: Option<StageCreatedCallback<'_>>,
) -> CoreResult<u64> {
    let mut stage_file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(stage)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(temp_conflict_error(
                stage,
                "already exists; refusing to reuse or delete it",
            ));
        }
        Err(error) => return Err(CoreError::io(stage, error)),
    };
    let stage_identity = path_identity(stage);
    if let Some(callback) = on_stage_created {
        let result = callback(stage, stage_identity.as_deref());
        if let Err(error) = result {
            drop(stage_file);
            cleanup_created_stage(stage, stage_identity.as_deref());
            return Err(error);
        }
    }
    let mut existing_bytes = 0u64;
    if path_exists(dest) {
        let mut existing = fs::File::open(dest).map_err(|e| CoreError::io(dest, e))?;
        let mut buf = vec![0u8; opts.buffer_size.max(1)];
        loop {
            cancel.checkpoint()?;
            let n = existing
                .read(&mut buf)
                .map_err(|e| CoreError::io(dest, e))?;
            if n == 0 {
                break;
            }
            stage_file
                .write_all(&buf[..n])
                .map_err(|e| CoreError::io(stage, e))?;
            existing_bytes += n as u64;
        }
    }
    let mut input = fs::File::open(src).map_err(|e| CoreError::io(src, e))?;
    let mut buf = vec![0u8; opts.buffer_size.max(1)];
    let mut written = 0u64;
    let mut pacing = RatePacing::new(opts.rate_limit_bytes_per_sec);
    let write_result: CoreResult<()> = (|| {
        loop {
            cancel.checkpoint()?;
            if let Some(fault) = opts.fault {
                fault_write_error(fault, dest)?;
            }
            let n = input.read(&mut buf).map_err(|e| CoreError::io(src, e))?;
            if n == 0 {
                break;
            }
            stage_file
                .write_all(&buf[..n])
                .map_err(|e| CoreError::io(dest, e))?;
            written += n as u64;
            if let Some(cb) = progress {
                cb(&Progress {
                    bytes_done: written,
                    current: src.to_path_buf(),
                    ..Progress::default()
                });
            }
            pacing.pace(
                written,
                opts.rate_limit_bytes_per_sec,
                opts.rate_limit_control.as_deref(),
                cancel,
            )?;
        }
        if opts.fault == Some(TransferFault::CorruptWrittenData) {
            use std::io::{Seek, SeekFrom};
            stage_file.sync_all().map_err(|e| CoreError::io(dest, e))?;
            stage_file
                .seek(SeekFrom::Start(existing_bytes))
                .map_err(|e| CoreError::io(dest, e))?;
            stage_file
                .write_all(&[0xFF])
                .map_err(|e| CoreError::io(dest, e))?;
        }
        if opts.fault == Some(TransferFault::FailFlush) {
            return Err(CoreError::io(
                dest,
                std::io::Error::other("injected flush failure"),
            ));
        }
        stage_file.flush().map_err(|e| CoreError::io(dest, e))?;
        stage_file.sync_all().map_err(|e| CoreError::io(dest, e))?;
        Ok(())
    })();
    drop(stage_file);
    drop(input);
    if let Err(error) = write_result {
        cleanup_created_stage(stage, stage_identity.as_deref());
        return Err(error);
    }
    if opts.verify
        && let Err(error) = verify_append_stage(dest, src, stage)
    {
        cleanup_created_stage(stage, stage_identity.as_deref());
        return Err(error);
    }
    let meta = metadata_to_preserve(src, opts);
    apply_staged_metadata(stage, &meta, warnings);
    Ok(written)
}

/// Append through a staged full-content replacement so failure or cancellation preserves the
/// original destination and a crash never produces a blindly replayed partial append.
#[allow(clippy::too_many_arguments)]
pub fn append_file_with_staging(
    src: &Path,
    dest: &Path,
    stage: &Path,
    backup: &Path,
    opts: &TransferOptions,
    cancel: &CancelToken,
    progress: &mut Option<&mut ProgressFn<'_>>,
    warnings: &mut Vec<String>,
) -> CoreResult<u64> {
    let written = stage_append_file(src, dest, stage, opts, cancel, progress, warnings, None)?;
    let stage_identity = path_identity(stage);
    match publish_staged(stage, dest, opts, Some(backup)) {
        Ok(warning) => {
            if let Some(warning) = warning {
                warnings.push(warning);
            }
            Ok(written)
        }
        Err(error) => {
            cleanup_created_stage(stage, stage_identity.as_deref());
            Err(error)
        }
    }
}

fn fault_write_error(fault: TransferFault, dest: &Path) -> CoreResult<()> {
    match fault {
        TransferFault::InsufficientSpace => {
            #[cfg(windows)]
            let raw = 112;
            #[cfg(not(windows))]
            let raw = 28;
            Err(CoreError::io(dest, std::io::Error::from_raw_os_error(raw)))
        }
        TransferFault::MediaError => {
            #[cfg(windows)]
            let raw = 19;
            #[cfg(not(windows))]
            let raw = 5;
            Err(CoreError::io(dest, std::io::Error::from_raw_os_error(raw)))
        }
        TransferFault::DestinationLost => Err(CoreError::io(
            dest,
            std::io::Error::from(std::io::ErrorKind::NotFound),
        )),
        _ => Ok(()),
    }
}

struct RatePacing {
    limit: Option<u64>,
    baseline_written: u64,
    baseline: std::time::Instant,
}

impl RatePacing {
    fn new(limit: Option<u64>) -> Self {
        Self {
            limit: limit.filter(|value| *value > 0),
            baseline_written: 0,
            baseline: std::time::Instant::now(),
        }
    }

    /// Pace staged writes against the current limit. A limit change starts a new accounting
    /// baseline at the current byte count, so lowering takes effect from the next chunk without
    /// retroactive debt, and raising/removing the limit stops sleeping within one 20 ms wake.
    /// The maximum overshoot is one copy buffer chunk plus the 20 ms wake latency.
    fn pace(
        &mut self,
        written: u64,
        fallback_limit: Option<u64>,
        control: Option<&RateLimitControl>,
        cancel: &CancelToken,
    ) -> CoreResult<()> {
        loop {
            cancel.checkpoint()?;
            let current = control
                .map(|control| control.effective_limit(fallback_limit))
                .unwrap_or(fallback_limit)
                .filter(|limit| *limit > 0);
            if current != self.limit {
                self.limit = current;
                self.baseline = std::time::Instant::now();
                self.baseline_written = written;
            }
            let Some(limit) = self.limit else {
                return Ok(());
            };
            let bytes = written.saturating_sub(self.baseline_written);
            let expected = std::time::Duration::from_secs_f64(bytes as f64 / limit as f64);
            let elapsed = self.baseline.elapsed();
            if elapsed >= expected {
                return Ok(());
            }
            let remaining = expected - elapsed;
            std::thread::sleep(remaining.min(std::time::Duration::from_millis(20)));
        }
    }
}

fn verify_same_contents(left: &Path, right: &Path) -> CoreResult<()> {
    let left_md = fs::metadata(left).map_err(|e| CoreError::io(left, e))?;
    let right_md = fs::metadata(right).map_err(|e| CoreError::io(right, e))?;
    if left_md.len() != right_md.len() {
        return Err(CoreError::Invalid(format!(
            "verification mismatch: {} has {} bytes but {} has {} bytes",
            left.display(),
            left_md.len(),
            right.display(),
            right_md.len()
        )));
    }
    let mut a = fs::File::open(left).map_err(|e| CoreError::io(left, e))?;
    let mut b = fs::File::open(right).map_err(|e| CoreError::io(right, e))?;
    let mut buf_a = vec![0u8; 256 * 1024];
    let mut buf_b = vec![0u8; 256 * 1024];
    loop {
        let na = a.read(&mut buf_a).map_err(|e| CoreError::io(left, e))?;
        let nb = b.read(&mut buf_b).map_err(|e| CoreError::io(right, e))?;
        if na != nb {
            return Err(CoreError::Invalid(format!(
                "verification mismatch between {} and {}",
                left.display(),
                right.display()
            )));
        }
        if na == 0 {
            return Ok(());
        }
        if buf_a[..na] != buf_b[..nb] {
            return Err(CoreError::Invalid(format!(
                "verification mismatch between {} and {}",
                left.display(),
                right.display()
            )));
        }
    }
}

fn verify_append_stage(dest_before: &Path, src: &Path, stage: &Path) -> CoreResult<()> {
    let mut staged = fs::File::open(stage).map_err(|e| CoreError::io(stage, e))?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut compare_file = |source: &Path| -> CoreResult<()> {
        let mut file = fs::File::open(source).map_err(|e| CoreError::io(source, e))?;
        loop {
            let n = file.read(&mut buf).map_err(|e| CoreError::io(source, e))?;
            if n == 0 {
                return Ok(());
            }
            let mut staged_buf = vec![0u8; n];
            staged
                .read_exact(&mut staged_buf)
                .map_err(|e| CoreError::io(stage, e))?;
            if staged_buf != buf[..n] {
                return Err(CoreError::Invalid(format!(
                    "verification mismatch: appended content differs from {}",
                    source.display()
                )));
            }
        }
    };
    if path_exists(dest_before) {
        compare_file(dest_before)?;
    }
    compare_file(src)?;
    let mut extra = [0u8; 1];
    if staged
        .read(&mut extra)
        .map_err(|e| CoreError::io(stage, e))?
        != 0
    {
        return Err(CoreError::Invalid(format!(
            "verification mismatch: {} has trailing data",
            stage.display()
        )));
    }
    Ok(())
}

fn symlink_copy_atomic(
    src: &Path,
    dest: &Path,
    opts: &TransferOptions,
    cancel: &CancelToken,
    outcome: &mut TransferOutcome,
    progress: &mut Option<&mut ProgressFn<'_>>,
) -> CoreResult<()> {
    cancel.checkpoint()?;
    let target = fs::read_link(src).map_err(|e| CoreError::io(src, e))?;
    let stage = temp_sibling(dest, "lnk");
    create_symlink_like(src, &target, &stage)?;
    if let Err(error) = publish_staged(&stage, dest, opts, None) {
        let _ = remove_path_if_exists(&stage);
        return Err(error);
    }
    outcome.files += 1;
    outcome.written.push(dest.to_path_buf());
    if let Some(cb) = progress {
        cb(&Progress {
            current: dest.to_path_buf(),
            ..Progress::default()
        });
    }
    Ok(())
}

fn create_symlink_like(src: &Path, target: &Path, dest: &Path) -> CoreResult<()> {
    #[cfg(unix)]
    {
        let _ = src;
        std::os::unix::fs::symlink(target, dest).map_err(|e| CoreError::io(dest, e))?;
    }
    #[cfg(windows)]
    {
        let md = fs::metadata(src).map_err(|e| CoreError::io(src, e))?;
        if md.is_dir() {
            std::os::windows::fs::symlink_dir(target, dest).map_err(|e| CoreError::io(dest, e))?;
        } else {
            std::os::windows::fs::symlink_file(target, dest).map_err(|e| CoreError::io(dest, e))?;
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (src, target, dest);
        return Err(CoreError::Unsupported("symbolic links".to_string()));
    }
    Ok(())
}

fn exists_error(dest: &Path) -> CoreError {
    CoreError::io(
        dest,
        std::io::Error::new(std::io::ErrorKind::AlreadyExists, "destination exists"),
    )
}

fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Move a directory entry without replacing an existing destination entry.
///
/// Linux uses `renameat2(RENAME_NOREPLACE)` and Windows uses `MoveFileExW` without
/// `MOVEFILE_REPLACE_EXISTING`. On other platforms, or filesystems reporting the no-replace
/// operation as unsupported, regular files and symlinks fall back to an atomic hard link followed
/// by removing the source name; directories return `Unsupported` instead of using a replacing
/// rename. Callers must handle `AlreadyExists` without overwriting the competing entry.
pub fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    if force_no_replace_fallback_for_test(from) {
        return rename_no_replace_fallback(from, to);
    }
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let from_c = CString::new(from.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL")
        })?;
        let to_c = CString::new(to.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL")
        })?;
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                from_c.as_ptr(),
                libc::AT_FDCWD,
                to_c.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        let unsupported = error.raw_os_error().is_some_and(|code| {
            code == libc::ENOSYS || code == libc::EINVAL || code == libc::ENOTSUP
        });
        if unsupported {
            return rename_no_replace_fallback(from, to);
        }
        Err(error)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
        }
        let from_w: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
        let to_w: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
        let ok = unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), 0) };
        if ok != 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(80) | Some(183) => Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "destination exists",
            )),
            Some(50) => rename_no_replace_fallback(from, to),
            _ => Err(error),
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        rename_no_replace_fallback(from, to)
    }
}

fn entry_identity(path: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(path).ok()?;
        Some(format!("unix-entry:{}:{}", metadata.dev(), metadata.ino()))
    }
    #[cfg(windows)]
    {
        windows_file_identity(path).map(|(volume, index)| format!("win-entry:{volume}:{index}"))
    }
    #[cfg(not(any(unix, windows)))]
    {
        path_identity(path)
    }
}

fn entry_kind(path: &Path) -> Option<String> {
    let metadata = fs::symlink_metadata(path).ok()?;
    Some(if metadata.file_type().is_symlink() {
        "symlink".into()
    } else if metadata.is_dir() {
        "dir".into()
    } else if metadata.is_file() {
        "file".into()
    } else {
        "special".into()
    })
}

fn entry_matches(path: &Path, identity: Option<&str>, kind: &str) -> bool {
    entry_kind(path).as_deref() == Some(kind)
        && match (identity, entry_identity(path).as_deref()) {
            (Some(expected), Some(current)) => expected == current,
            (None, None) => true,
            (None, Some(_)) => true,
            (Some(_), None) => false,
        }
}

fn unique_absent_private_sibling(path: &Path, tag: &str) -> std::io::Result<PathBuf> {
    for _ in 0..16 {
        let candidate = temp_sibling(path, tag);
        match fs::symlink_metadata(&candidate) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(candidate),
            Ok(_) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate a private sibling name",
    ))
}

/// Restore an inspected private entry to a public name without replacing an occupant. On
/// success the private hard link is intentionally kept as a preserved copy: without an atomic
/// no-replace rename or conditional unlink, unlinking it could lose the only link if the public
/// name is replaced again immediately. The error message names the preserved path.
fn restore_private_preserving_copy(private: &Path, public: &Path) -> String {
    match fs::hard_link(private, public) {
        Ok(()) => format!(
            "{} (restored; extra preserved link kept at {})",
            public.display(),
            private.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => format!(
            "{} (occupied by competing data; preserved at {})",
            public.display(),
            private.display()
        ),
        Err(error) => format!(
            "{} (restore failed: {error}; preserved at {})",
            public.display(),
            private.display()
        ),
    }
}

/// Undo the link we just created at `to` after a failed source removal, without deleting a
/// competing replacement that may now occupy the destination name.
fn rollback_fallback_link(
    from: &Path,
    to: &Path,
    linked_identity: Option<&str>,
    linked_kind: &str,
    cause: std::io::Error,
) -> std::io::Error {
    if !entry_matches(to, linked_identity, linked_kind) {
        // Either the destination is gone or a competitor replaced it. Never unlink it.
        return std::io::Error::new(
            cause.kind(),
            format!(
                "{cause}; no-replace fallback did not remove destination {} because it no longer matches the just-created link; any competing data there and source {} were preserved",
                to.display(),
                from.display()
            ),
        );
    }
    let private = match unique_absent_private_sibling(to, "nrfallback-undo") {
        Ok(private) => private,
        Err(error) => {
            return std::io::Error::new(
                cause.kind(),
                format!(
                    "{cause}; source {} and destination {} were preserved; could not allocate cleanup name ({error})",
                    from.display(),
                    to.display()
                ),
            );
        }
    };
    match fs::rename(to, &private) {
        Ok(()) => {
            if entry_matches(&private, linked_identity, linked_kind) {
                match fs::remove_file(&private) {
                    Ok(()) => cause,
                    Err(error) => std::io::Error::new(
                        error.kind(),
                        format!(
                            "{cause}; source {} preserved; previous destination link preserved at {} because cleanup failed ({error})",
                            from.display(),
                            private.display()
                        ),
                    ),
                }
            } else {
                // A competitor arrived between our check and the rename. Put it back without
                // replacing and keep the inspected private entry as a preserved copy.
                let restored = restore_private_preserving_copy(&private, to);
                std::io::Error::new(
                    cause.kind(),
                    format!(
                        "{cause}; competing destination preserved: {restored}; source {} preserved",
                        from.display()
                    ),
                )
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => cause,
        Err(error) => std::io::Error::new(
            cause.kind(),
            format!(
                "{cause}; source {} preserved; destination {} left untouched after cleanup error ({error})",
                from.display(),
                to.display()
            ),
        ),
    }
}

/// Move a directory entry without replacing an existing destination entry.
///
/// Linux uses `renameat2(RENAME_NOREPLACE)` and Windows uses `MoveFileExW` without
/// `MOVEFILE_REPLACE_EXISTING`. On other platforms, or filesystems reporting the no-replace
/// operation as unsupported, regular files and symlinks fall back to an atomic hard link followed
/// by a safely inspected removal of the source name: the source name is moved to a unique
/// private sibling before its identity is checked, so an editor's atomic replacement (or a
/// competing destination replacement) is restored/preserved instead of being unlinked by name.
/// Directories return `Unsupported` instead of using a replacing rename. Callers must handle
/// `AlreadyExists` without overwriting the competing entry.
fn rename_no_replace_fallback(from: &Path, to: &Path) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "no-replace directory rename is unsupported on this platform",
        ));
    }
    fs::hard_link(from, to)?;
    let linked_identity = entry_identity(to);
    let linked_kind = entry_kind(to).unwrap_or_else(|| "file".into());
    if let Err(error) = call_no_replace_fallback_hook(NoReplaceFallbackPoint::AfterLink, from, to) {
        return Err(rollback_fallback_link(
            from,
            to,
            linked_identity.as_deref(),
            &linked_kind,
            error,
        ));
    }
    if let Err(error) =
        call_no_replace_fallback_hook(NoReplaceFallbackPoint::BeforeSourceRemoval, from, to)
    {
        return Err(rollback_fallback_link(
            from,
            to,
            linked_identity.as_deref(),
            &linked_kind,
            error,
        ));
    }
    let private = match unique_absent_private_sibling(from, "nrfallback-src") {
        Ok(private) => private,
        Err(error) => {
            return Err(rollback_fallback_link(
                from,
                to,
                linked_identity.as_deref(),
                &linked_kind,
                error,
            ));
        }
    };
    match fs::rename(from, &private) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // The source name disappeared after the link was established; the linked object is
            // already preserved at the destination.
            return Ok(());
        }
        Err(error) => {
            return Err(rollback_fallback_link(
                from,
                to,
                linked_identity.as_deref(),
                &linked_kind,
                error,
            ));
        }
    }
    if !entry_matches(&private, linked_identity.as_deref(), &linked_kind) {
        // A newer source version was moved here by the atomic rename. Preserve it back at the
        // source path (without replacing any newer occupant) and keep the linked version at the
        // destination untouched.
        let restored = restore_private_preserving_copy(&private, from);
        return Err(std::io::Error::other(format!(
            "no-replace rename fallback detected a concurrent source replacement at {}; linked version preserved at {}; newer version preserved at {}",
            from.display(),
            to.display(),
            restored
        )));
    }
    if let Err(error) =
        call_no_replace_fallback_hook(NoReplaceFallbackPoint::BeforePrivateCleanup, from, to)
    {
        let restored = restore_private_preserving_copy(&private, from);
        return Err(std::io::Error::new(
            error.kind(),
            format!(
                "{error}; no-replace fallback preserved source version at {} and destination {}",
                restored,
                to.display()
            ),
        ));
    }
    if !entry_matches(to, linked_identity.as_deref(), &linked_kind) {
        let restored = restore_private_preserving_copy(&private, from);
        return Err(std::io::Error::other(format!(
            "no-replace rename fallback detected a competing replacement at destination {}; competing data preserved there; source version preserved at {}",
            to.display(),
            restored
        )));
    }
    match fs::remove_file(&private) {
        Ok(()) => Ok(()),
        Err(error) => Err(std::io::Error::new(
            error.kind(),
            format!(
                "no-replace rename fallback moved source to destination {} but could not remove private duplicate {} ({error}); original preserved at {}",
                to.display(),
                private.display(),
                private.display()
            ),
        )),
    }
}

/// Restore a backup/job-owned object into a destination path without overwriting a competing
/// entry. Calls the test-only restore barrier immediately before the exclusive rename.
pub fn restore_backup_no_replace(backup: &Path, dest: &Path) -> std::io::Result<()> {
    call_publication_hook(PublicationPoint::BeforeRestoreRename, dest);
    rename_no_replace(backup, dest)
}

/// Test seam: private same-directory name used while claiming a verified source object.
pub fn cleanup_claim_path(source: &Path) -> PathBuf {
    temp_sibling(source, "claim")
}

/// Result of attempting to remove one verified source object through an exclusive claim rename.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaimedSourceResult {
    /// The verified original was removed after the published counterpart was re-verified.
    Removed,
    /// The source path was already absent.
    Absent,
    /// The claimed object did not match the verified original or its published counterpart, and
    /// was safely restored to the original source path (without overwriting any competitor).
    Restored { at: PathBuf, detail: String },
    /// The claimed object could not be restored because the original source path is occupied;
    /// both the claimed object and the occupier are preserved, with the claimed copy at
    /// `preserved_at`.
    Conflict {
        preserved_at: PathBuf,
        original: PathBuf,
        detail: String,
    },
    /// The source was retained/preserved at `preserved_at` (for example the private claim path
    /// collided or removal failed).
    Preserved {
        preserved_at: PathBuf,
        detail: String,
    },
    /// The verified original was safely removed, but a newer source version appeared at the
    /// original path before completion and was preserved there.
    ReplacedAfterClaim {
        source_path: PathBuf,
        detail: String,
    },
}

/// Remove a verified source file or symlink by atomically claiming it under a private
/// same-directory name first, then checking the identity and content of the object actually
/// claimed against the expected original and its published counterpart. Any mismatch, changed
/// destination or disappearance of the counterpart restores the claimed data (or preserves it at
/// the private path if the original path became occupied) instead of unlinking by pathname.
pub fn remove_verified_file_object(
    source: &Path,
    expected: &FileState,
    published_counterpart: &Path,
    expected_counterpart: Option<&FileState>,
    claim_path: &Path,
    cancel: &CancelToken,
) -> CoreResult<ClaimedSourceResult> {
    cancel.check()?;
    match rename_no_replace(source, claim_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ClaimedSourceResult::Absent);
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Ok(ClaimedSourceResult::Preserved {
                preserved_at: source.to_path_buf(),
                detail: format!(
                    "private cleanup path {} already exists; source kept at {}",
                    claim_path.display(),
                    source.display()
                ),
            });
        }
        Err(error) => return Err(CoreError::io(source, error)),
    }
    let claimed = file_state(claim_path);
    let identity_ok = match (&expected.identity, &claimed.identity) {
        (Some(expected_id), Some(claimed_id)) => expected_id == claimed_id,
        _ => {
            expected.identity.is_none()
                && claimed.kind == expected.kind
                && claimed.len == expected.len
        }
    };
    let metadata_ok = claimed.exists
        && claimed.kind == expected.kind
        && (expected.kind == "dir"
            || (claimed.len == expected.len
                && (expected.modified_nanos.is_none()
                    || claimed.modified_nanos == expected.modified_nanos)));
    let counterpart_ok = verify_tree_equal(claim_path, published_counterpart).is_ok()
        && expected_counterpart
            .is_none_or(|expected_target| file_state(published_counterpart) == *expected_target);
    if !(identity_ok && metadata_ok && counterpart_ok) {
        let detail = if !identity_ok {
            format!(
                "source object at {} was replaced by a different filesystem object during cleanup",
                source.display()
            )
        } else if !metadata_ok {
            format!(
                "source object at {} changed after verification",
                source.display()
            )
        } else {
            format!(
                "published counterpart {} is missing or no longer verifies",
                published_counterpart.display()
            )
        };
        return Ok(restore_claimed_or_preserve(claim_path, source, detail));
    }
    if cancel.is_cancelled() {
        match restore_claimed_or_preserve(claim_path, source, "cleanup cancelled".into()) {
            ClaimedSourceResult::Restored { .. } => return Err(CoreError::Cancelled),
            other => return Ok(other),
        }
    }
    if path_exists(source) {
        // A newer source version appeared at the original path after the verified original was
        // claimed. Keep the new version; the claimed verified copy is redundant with the
        // published counterpart and can be removed by its private name.
        return match remove_file_or_link(claim_path) {
            Ok(()) => Ok(ClaimedSourceResult::ReplacedAfterClaim {
                source_path: source.to_path_buf(),
                detail: format!(
                    "source path {} was recreated during cleanup; new version preserved there and published version preserved at {}",
                    source.display(),
                    published_counterpart.display()
                ),
            }),
            Err(error) => Ok(ClaimedSourceResult::Preserved {
                preserved_at: claim_path.to_path_buf(),
                detail: format!(
                    "source path {} was recreated; claimed verified copy could not be removed ({error}) and is preserved at {}",
                    source.display(),
                    claim_path.display()
                ),
            }),
        };
    }
    match remove_file_or_link(claim_path) {
        Ok(()) => {
            if path_exists(source) {
                Ok(ClaimedSourceResult::ReplacedAfterClaim {
                    source_path: source.to_path_buf(),
                    detail: format!(
                        "source path {} was recreated during cleanup; new version preserved there and published version preserved at {}",
                        source.display(),
                        published_counterpart.display()
                    ),
                })
            } else {
                Ok(ClaimedSourceResult::Removed)
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if path_exists(source) {
                Ok(ClaimedSourceResult::ReplacedAfterClaim {
                    source_path: source.to_path_buf(),
                    detail: "source path was recreated during cleanup; new version preserved"
                        .into(),
                })
            } else {
                Ok(ClaimedSourceResult::Absent)
            }
        }
        Err(error) => Ok(ClaimedSourceResult::Preserved {
            preserved_at: claim_path.to_path_buf(),
            detail: format!(
                "verified copy could not be removed from {} ({error}); preserved there",
                claim_path.display()
            ),
        }),
    }
}

fn restore_claimed_or_preserve(
    claim_path: &Path,
    source: &Path,
    detail: String,
) -> ClaimedSourceResult {
    match rename_no_replace(claim_path, source) {
        Ok(()) => ClaimedSourceResult::Restored {
            at: source.to_path_buf(),
            detail: format!("{detail}; preserved at {}", source.display()),
        },
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            ClaimedSourceResult::Conflict {
                preserved_at: claim_path.to_path_buf(),
                original: source.to_path_buf(),
                detail: format!(
                    "{detail}; original source path {} is now occupied; preserved at {}",
                    source.display(),
                    claim_path.display()
                ),
            }
        }
        Err(error) => ClaimedSourceResult::Preserved {
            preserved_at: claim_path.to_path_buf(),
            detail: format!(
                "{detail}; restore failed ({error}); preserved at {}",
                claim_path.display()
            ),
        },
    }
}

fn failure_code(error: &CoreError) -> &'static str {
    match error {
        CoreError::Cancelled => "cancelled",
        CoreError::Io { source, .. } => match source.kind() {
            std::io::ErrorKind::NotFound => "source_missing",
            std::io::ErrorKind::PermissionDenied => "permission_denied",
            std::io::ErrorKind::AlreadyExists => "destination_exists",
            _ => "io_error",
        },
        CoreError::Invalid(_) => "invalid",
        CoreError::Unsupported(_) => "unsupported",
        _ => "error",
    }
}

fn remove_path_if_exists(path: &Path) -> CoreResult<()> {
    if !path_exists(path) {
        return Ok(());
    }
    let md = fs::symlink_metadata(path).map_err(|e| CoreError::io(path, e))?;
    if md.is_dir() && !md.file_type().is_symlink() {
        fs::remove_dir_all(path).map_err(|e| CoreError::io(path, e))
    } else {
        fs::remove_file(path).map_err(|e| CoreError::io(path, e))
    }
}

fn remove_created_root(path: &Path) -> CoreResult<()> {
    remove_path_if_exists(path)
}

#[cfg(windows)]
fn windows_file_identity(path: &Path) -> Option<(u32, u64)> {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: [u32; 2],
        last_access_time: [u32; 2],
        last_write_time: [u32; 2],
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(
            file: *mut core::ffi::c_void,
            information: *mut ByHandleFileInformation,
        ) -> i32;
    }
    use std::os::windows::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS: directories can be opened
        .open(path)
        .ok()?;
    let mut information: ByHandleFileInformation = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) };
    if ok == 0 {
        None
    } else {
        Some((
            information.volume_serial_number,
            ((information.file_index_high as u64) << 32) | information.file_index_low as u64,
        ))
    }
}

/// True when both paths refer to the same existing file (aliases and hard links included).
pub fn same_file(left: &Path, right: &Path) -> bool {
    let (Ok(a), Ok(b)) = (fs::metadata(left), fs::metadata(right)) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(windows)]
    {
        let _ = (a, b);
        match (windows_file_identity(left), windows_file_identity(right)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        left.canonicalize().ok() == right.canonicalize().ok()
    }
}

pub fn destination_inside_source(src: &Path, dest: &Path) -> CoreResult<bool> {
    let src_md = match fs::symlink_metadata(src) {
        Ok(md) => md,
        Err(_) => return Ok(false),
    };
    if !src_md.is_dir() || src_md.file_type().is_symlink() {
        return Ok(false);
    }
    let Ok(src_canonical) = fs::canonicalize(src) else {
        return Ok(false);
    };
    // Resolve the nearest existing ancestor of the destination; the destination may not exist.
    let mut anchor = dest.to_path_buf();
    while !anchor.exists() {
        match anchor.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => anchor = parent.to_path_buf(),
            _ => return Ok(false),
        }
    }
    let Ok(anchor_canonical) = fs::canonicalize(&anchor) else {
        return Ok(false);
    };
    let mut resolved = anchor_canonical;
    if let Ok(rest) = dest.strip_prefix(&anchor) {
        resolved.push(rest);
    }
    Ok(resolved == src_canonical || resolved.starts_with(&src_canonical))
}

/// Stable identity of an existing filesystem object (volume + file index on Windows, device +
/// inode on Unix). Used for alias detection and resume validation.
pub fn path_identity(path: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        windows_file_identity(path).map(|(volume, index)| format!("win:{volume}:{index}"))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let md = fs::metadata(path).ok()?;
        Some(format!("unix:{}:{}", md.dev(), md.ino()))
    }
    #[cfg(not(any(unix, windows)))]
    {
        fs::canonicalize(path)
            .ok()
            .map(|path| format!("path:{}", path.display()))
    }
}

/// Volume identity of the filesystem holding `path`. A bare drive letter or matching path is not
/// enough after a disconnect/substitution.
pub fn volume_identity(path: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        windows_file_identity(path).map(|(volume, _)| format!("winvol:{volume}"))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let md = fs::metadata(path).ok()?;
        Some(format!("unixdev:{}", md.dev()))
    }
    #[cfg(not(any(unix, windows)))]
    {
        fs::canonicalize(path)
            .ok()
            .map(|path| format!("pathvol:{}", path.display()))
    }
}

/// Compact deterministic fingerprint of a directory tree (names, kinds, sizes and modification
/// times) used to detect newly added, removed or changed source children before source deletion.
/// Bounded source cleanup for a verified cross-device move. Only entries present in the verified
/// source snapshot with a valid published counterpart are removed; unknown children, changed
/// entries, unreadable directories and failed removals are retained and reported. Directories are
/// removed only when empty.
fn remove_verified_move_source(
    src: &Path,
    target: &Path,
    expected: &[TreeEntry],
    cancel: &CancelToken,
    opts: &TransferOptions,
) -> CoreResult<()> {
    if opts.fault == Some(TransferFault::AddSourceChildAfterVerify)
        && fs::symlink_metadata(src).is_ok_and(|md| md.is_dir())
    {
        let _ = fs::write(src.join(".rcux-injected-new-child"), b"new child");
    }
    let mut expected_map: std::collections::BTreeMap<PathBuf, &TreeEntry> =
        std::collections::BTreeMap::new();
    for entry in expected {
        expected_map.insert(entry.relative.clone(), entry);
    }
    let mut report = VerifiedCleanupReport::default();
    let md = fs::symlink_metadata(src).map_err(|e| CoreError::io(src, e))?;
    if md.is_dir() && !md.file_type().is_symlink() {
        let mut nested_injected = false;
        let removed_root = verified_cleanup_dir(
            src,
            target,
            Path::new(""),
            &expected_map,
            cancel,
            opts,
            &mut report,
            &mut nested_injected,
        )?;
        if removed_root {
            report.removed_dirs += 1;
        }
    } else {
        let expected_entry = expected_map.get(Path::new(""));
        let kind = if md.file_type().is_symlink() {
            "symlink"
        } else {
            "file"
        };
        let matches =
            expected_entry.is_some_and(|entry| entry.kind == kind && entry.size == md.len());
        if !matches {
            report.retained.push((
                src.to_path_buf(),
                "entry changed or was not part of the verified snapshot".into(),
            ));
        } else {
            let expected_state = file_state(src);
            let expected_counterpart = file_state(target);
            if let Err(error) = verify_tree_equal(src, target) {
                report.retained.push((
                    src.to_path_buf(),
                    format!("published counterpart did not verify: {error}"),
                ));
            } else {
                let claim_path = cleanup_claim_path(src);
                match remove_verified_file_object(
                    src,
                    &expected_state,
                    target,
                    Some(&expected_counterpart),
                    &claim_path,
                    cancel,
                )? {
                    ClaimedSourceResult::Removed => report.removed_files += 1,
                    ClaimedSourceResult::Absent => report.absent += 1,
                    ClaimedSourceResult::Restored { at, detail }
                    | ClaimedSourceResult::ReplacedAfterClaim {
                        source_path: at,
                        detail,
                    } => {
                        report.retained.push((
                            at,
                            format!(
                                "source replacement preserved; published counterpart {} remains: {detail}",
                                target.display()
                            ),
                        ));
                    }
                    ClaimedSourceResult::Conflict {
                        preserved_at,
                        original,
                        detail,
                    } => {
                        report
                            .errors
                            .push(format!("{}: {detail}", original.display()));
                        report.retained.push((preserved_at, detail));
                    }
                    ClaimedSourceResult::Preserved {
                        preserved_at,
                        detail,
                    } => {
                        report.retained.push((preserved_at, detail));
                    }
                }
            }
        }
    }
    if cancel.is_cancelled() {
        return Err(CoreError::Cancelled);
    }
    if !report.retained.is_empty() || !report.errors.is_empty() {
        let sample: Vec<String> = report
            .retained
            .iter()
            .take(8)
            .map(|(path, reason)| format!("{} ({reason})", path.display()))
            .collect();
        let more = report.retained.len().saturating_sub(sample.len());
        return Err(CoreError::Invalid(format!(
            "cleanup_incomplete: removed {} file(s) and {} dir(s); retained {} entr{} [{}]{}; errors: {}; both copies remain or may partially remain",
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
        )));
    }
    Ok(())
}

#[derive(Default)]
struct VerifiedCleanupReport {
    removed_files: u64,
    removed_dirs: u64,
    absent: u64,
    retained: Vec<(PathBuf, String)>,
    errors: Vec<String>,
}

fn remove_file_or_link(path: &Path) -> std::io::Result<()> {
    let md = fs::symlink_metadata(path)?;
    if md.is_dir() && !md.file_type().is_symlink() {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

#[allow(clippy::too_many_arguments)]
fn verified_cleanup_dir(
    src_dir: &Path,
    target_dir: &Path,
    relative: &Path,
    expected: &std::collections::BTreeMap<PathBuf, &TreeEntry>,
    cancel: &CancelToken,
    opts: &TransferOptions,
    report: &mut VerifiedCleanupReport,
    nested_injected: &mut bool,
) -> CoreResult<bool> {
    if opts.fault == Some(TransferFault::AddSourceChildDuringNestedCleanup)
        && !*nested_injected
        && !relative.as_os_str().is_empty()
    {
        let _ = fs::write(
            src_dir.join(".rcux-injected-new-child"),
            b"new child during cleanup",
        );
        *nested_injected = true;
    }
    let entries = match fs::read_dir(src_dir) {
        Ok(entries) => entries,
        Err(error) => {
            let message = format!("source directory cannot be read: {error}");
            report
                .errors
                .push(format!("{}: {error}", src_dir.display()));
            report.retained.push((src_dir.to_path_buf(), message));
            return Ok(false);
        }
    };
    for entry in entries {
        cancel.checkpoint()?;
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
        let child_relative = relative.join(entry.file_name());
        let target_path = target_dir.join(entry.file_name());
        let md = match fs::symlink_metadata(&path) {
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
        let kind = if md.file_type().is_symlink() {
            "symlink"
        } else if md.is_dir() {
            "dir"
        } else if md.is_file() {
            "file"
        } else {
            "special"
        };
        let Some(expected_entry) = expected.get(&child_relative) else {
            report.retained.push((
                path.clone(),
                "untracked or newly added during cleanup; not copied and preserved".into(),
            ));
            continue;
        };
        if expected_entry.kind != kind || (kind != "dir" && expected_entry.size != md.len()) {
            report.retained.push((
                path.clone(),
                "source entry changed after verification; preserved".into(),
            ));
            continue;
        }
        if kind == "dir" {
            match verified_cleanup_dir(
                &path,
                &target_path,
                &child_relative,
                expected,
                cancel,
                opts,
                report,
                nested_injected,
            ) {
                Ok(true) => report.removed_dirs += 1,
                Ok(false) => {}
                Err(error) => return Err(error),
            }
        } else {
            let expected_state = file_state(&path);
            let expected_counterpart = file_state(&target_path);
            if let Err(error) = verify_tree_equal(&path, &target_path) {
                report.retained.push((
                    path.clone(),
                    format!("published counterpart did not verify: {error}"),
                ));
                continue;
            }
            let claim_path = cleanup_claim_path(&path);
            match remove_verified_file_object(
                &path,
                &expected_state,
                &target_path,
                Some(&expected_counterpart),
                &claim_path,
                cancel,
            )? {
                ClaimedSourceResult::Removed => report.removed_files += 1,
                ClaimedSourceResult::Absent => report.absent += 1,
                ClaimedSourceResult::Restored { at, detail }
                | ClaimedSourceResult::ReplacedAfterClaim {
                    source_path: at,
                    detail,
                } => {
                    report.retained.push((
                        at,
                        format!(
                            "source replacement preserved; published counterpart {} remains: {detail}",
                            target_path.display()
                        ),
                    ));
                }
                ClaimedSourceResult::Conflict {
                    preserved_at,
                    original,
                    detail,
                } => {
                    report
                        .errors
                        .push(format!("{}: {detail}", original.display()));
                    report.retained.push((preserved_at, detail));
                }
                ClaimedSourceResult::Preserved {
                    preserved_at,
                    detail,
                } => {
                    report.retained.push((preserved_at, detail));
                }
            }
        }
    }
    match fs::read_dir(src_dir) {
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
    match fs::remove_dir(src_dir) {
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

pub fn tree_fingerprint(root: &Path) -> CoreResult<String> {
    let md = fs::symlink_metadata(root).map_err(|e| CoreError::io(root, e))?;
    if !md.is_dir() || md.file_type().is_symlink() {
        return Ok(format!(
            "{}:{}:{}",
            if md.file_type().is_symlink() {
                "l"
            } else {
                "f"
            },
            md.len(),
            md.modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
    }
    let mut entries: Vec<TreeEntry> = Vec::new();
    collect_tree_snapshot(root, root, &mut entries)?;
    entries.sort_by(|a, b| a.relative.cmp(&b.relative));
    let mut out = String::new();
    for entry in entries {
        let path = root.join(&entry.relative);
        let modified = fs::symlink_metadata(&path)
            .ok()
            .and_then(|md| md.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        out.push_str(&format!(
            "{}|{}|{}|{}|{};",
            entry.relative.display(),
            entry.kind,
            entry.size,
            modified,
            entry
                .link
                .as_ref()
                .map(|link| link.display().to_string())
                .unwrap_or_default()
        ));
    }
    Ok(out)
}

/// Produce a non-existing variant of `path` by inserting ` (n)` before the
/// extension.
pub fn unique_name(path: &Path) -> PathBuf {
    let parent = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let ext = path.extension().map(|s| s.to_string_lossy().to_string());
    for n in 2..10_000 {
        let name = match &ext {
            Some(e) => format!("{stem} ({n}).{e}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = parent.join(name);
        if !path_exists(&candidate) {
            return candidate;
        }
    }
    let fallback = format!("{stem} (copy)");
    match &ext {
        Some(e) => parent.join(format!("{fallback}.{e}")),
        None => parent.join(fallback),
    }
}

fn is_cross_device_error(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(18) {
        return true;
    }
    #[cfg(windows)]
    if error.raw_os_error() == Some(17) {
        return true;
    }
    matches!(error.kind(), std::io::ErrorKind::CrossesDevices)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TreeEntry {
    relative: PathBuf,
    kind: &'static str,
    size: u64,
    link: Option<PathBuf>,
}

fn tree_snapshot(root: &Path) -> CoreResult<Vec<TreeEntry>> {
    let mut entries = Vec::new();
    let md = fs::symlink_metadata(root).map_err(|e| CoreError::io(root, e))?;
    if md.file_type().is_symlink() || md.is_file() {
        entries.push(TreeEntry {
            relative: PathBuf::new(),
            kind: if md.file_type().is_symlink() {
                "symlink"
            } else {
                "file"
            },
            size: md.len(),
            link: if md.file_type().is_symlink() {
                fs::read_link(root).ok()
            } else {
                None
            },
        });
        return Ok(entries);
    }
    collect_tree_snapshot(root, root, &mut entries)?;
    entries.sort_by(|a, b| a.relative.cmp(&b.relative));
    Ok(entries)
}

fn collect_tree_snapshot(root: &Path, dir: &Path, entries: &mut Vec<TreeEntry>) -> CoreResult<()> {
    let rd = fs::read_dir(dir).map_err(|e| CoreError::io(dir, e))?;
    for item in rd {
        let item = item.map_err(|e| CoreError::io(dir, e))?;
        let path = item.path();
        let relative = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
        let md = fs::symlink_metadata(&path).map_err(|e| CoreError::io(&path, e))?;
        let ft = md.file_type();
        if ft.is_symlink() {
            entries.push(TreeEntry {
                relative,
                kind: "symlink",
                size: md.len(),
                link: fs::read_link(&path).ok(),
            });
        } else if ft.is_dir() {
            entries.push(TreeEntry {
                relative,
                kind: "dir",
                size: 0,
                link: None,
            });
            collect_tree_snapshot(root, &path, entries)?;
        } else if ft.is_file() {
            entries.push(TreeEntry {
                relative,
                kind: "file",
                size: md.len(),
                link: None,
            });
        } else {
            entries.push(TreeEntry {
                relative,
                kind: "special",
                size: md.len(),
                link: None,
            });
        }
    }
    Ok(())
}

/// Verify that a copied destination tree matches its source (content for every regular file).
pub fn verify_tree_equal(src: &Path, dest: &Path) -> CoreResult<()> {
    let src_md = fs::symlink_metadata(src).map_err(|e| CoreError::io(src, e))?;
    if src_md.is_file() && !src_md.file_type().is_symlink() {
        return verify_same_contents(src, dest);
    }
    if src_md.file_type().is_symlink() {
        let src_target = fs::read_link(src).map_err(|e| CoreError::io(src, e))?;
        let dest_target = fs::read_link(dest).map_err(|e| CoreError::io(dest, e))?;
        if src_target != dest_target {
            return Err(CoreError::Invalid(format!(
                "verification mismatch: symlink {} differs from {}",
                src.display(),
                dest.display()
            )));
        }
        return Ok(());
    }
    let source = tree_snapshot(src)?;
    let target = tree_snapshot(dest)?;
    if source != target {
        return Err(CoreError::Invalid(format!(
            "verification mismatch: destination tree {} does not match source {}",
            dest.display(),
            src.display()
        )));
    }
    for entry in source {
        if entry.kind == "file" {
            let src_file = if entry.relative.as_os_str().is_empty() {
                src.to_path_buf()
            } else {
                src.join(&entry.relative)
            };
            let dst_file = if entry.relative.as_os_str().is_empty() {
                dest.to_path_buf()
            } else {
                dest.join(&entry.relative)
            };
            verify_same_contents(&src_file, &dst_file)?;
        }
    }
    Ok(())
}

/// Move (rename) `src` to `dest`, falling back to copy+delete only for a genuine cross-device
/// error. A destination is never removed before a successful replacement; a source tree is
/// removed only after the destination matches it and the source tree is unchanged.
pub fn move_path(
    src: &Path,
    dest: &Path,
    opts: &TransferOptions,
    cancel: &CancelToken,
) -> CoreResult<TransferOutcome> {
    cancel.checkpoint()?;
    if same_file(src, dest) {
        return Err(CoreError::Invalid(format!(
            "source and destination are the same file: {}",
            src.display()
        )));
    }
    if destination_inside_source(src, dest)? {
        return Err(CoreError::Invalid(format!(
            "destination {} is inside source directory {}",
            dest.display(),
            src.display()
        )));
    }
    let mut append_move = false;
    let mut merge_directory = false;
    let src_is_dir = fs::symlink_metadata(src).is_ok_and(|md| md.is_dir());
    let dest_is_dir = fs::symlink_metadata(dest).is_ok_and(|md| md.is_dir());
    let target = if path_exists(dest) {
        match opts.overwrite {
            OverwriteMode::Fail => return Err(exists_error(dest)),
            OverwriteMode::Skip => {
                if src_is_dir && dest_is_dir {
                    merge_directory = true;
                    dest.to_path_buf()
                } else {
                    return Ok(TransferOutcome {
                        skipped: 1,
                        ..Default::default()
                    });
                }
            }
            OverwriteMode::Rename => unique_name(dest),
            OverwriteMode::Overwrite => {
                if src_is_dir && dest_is_dir {
                    merge_directory = true;
                }
                dest.to_path_buf()
            }
            OverwriteMode::Append => {
                append_move = true;
                dest.to_path_buf()
            }
        }
    } else {
        dest.to_path_buf()
    };
    let source_snapshot = tree_snapshot(src)?;
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(|e| CoreError::io(parent, e))?;
    }
    if !append_move
        && !merge_directory
        && !opts.force_cross_device
        && opts.fault != Some(TransferFault::ForceCrossDevice)
    {
        let backup = temp_sibling(&target, "bak");
        match same_volume_move_managed(src, &target, &backup, opts, cancel) {
            SameVolumeMove::Moved(outcome) => return Ok(outcome),
            SameVolumeMove::CrossDevice => {}
            SameVolumeMove::Failed(error) => return Err(error),
        }
    }
    // Cross-device move (or Append move): copy, verify content, recheck the source snapshot,
    // and only then remove the source.
    let copy_outcome = copy(src, &target, opts, cancel, None)?;
    if !copy_outcome.failures.is_empty() || copy_outcome.skipped > 0 {
        return Ok(copy_outcome);
    }
    if opts.fault == Some(TransferFault::AddSourceChildDuringMove)
        && fs::symlink_metadata(src).is_ok_and(|md| md.is_dir())
    {
        let extra = src.join(".rcux-injected-new-child");
        let _ = fs::write(&extra, b"new child");
    }
    if verify_tree_equal(src, &target).is_err() {
        let mut outcome = copy_outcome;
        outcome.failures.push(TransferFailure {
            path: src.to_path_buf(),
            code: "verification_mismatch",
            message: format!(
                "move source retained: destination {} did not verify against {}",
                target.display(),
                src.display()
            ),
        });
        return Ok(outcome);
    }
    let after = tree_snapshot(src)?;
    if after != source_snapshot {
        let mut outcome = copy_outcome;
        outcome.failures.push(TransferFailure {
            path: src.to_path_buf(),
            code: "source_changed",
            message: "source changed while moving; source retained and both copies remain"
                .to_string(),
        });
        return Ok(outcome);
    }
    if opts.fault == Some(TransferFault::FailSourceCleanup) {
        return Err(CoreError::Invalid(format!(
            "destination {} published but source cleanup failed; both copies remain: {}",
            target.display(),
            src.display()
        )));
    }
    let before_remove = tree_snapshot(src)?;
    if before_remove != source_snapshot {
        return Err(CoreError::Invalid(format!(
            "source changed immediately before cleanup; both copies remain: {}",
            src.display()
        )));
    }
    if let Err(error) = remove_verified_move_source(src, &target, &source_snapshot, cancel, opts) {
        if error.is_cancelled() {
            return Err(error);
        }
        return Err(CoreError::Invalid(format!(
            "destination {} published but source cleanup failed; both copies remain or may partially remain: {error}",
            target.display()
        )));
    }
    let mut outcome = copy_outcome;
    if outcome.files == 0 {
        outcome.files = 1;
    }
    Ok(outcome)
}

#[derive(Debug)]
pub enum SameVolumeMove {
    Moved(TransferOutcome),
    CrossDevice,
    Failed(CoreError),
}

/// Try the safe same-volume rename path for one source. Direct callers use an automatically
/// named backup; the durable queue uses [`same_volume_move_managed`] with its persisted backup
/// path so interruption at the backup boundary remains recoverable after restart.
pub fn same_volume_move(
    src: &Path,
    target: &Path,
    opts: &TransferOptions,
    cancel: &CancelToken,
) -> SameVolumeMove {
    let backup = temp_sibling(target, "bak");
    let mut direct = opts.clone();
    direct.keep_backup_until_cleanup = false;
    same_volume_move_managed(src, target, &backup, &direct, cancel)
}

/// Same-volume rename with a caller-owned backup path. The backup is left in place on success
/// when `keep_backup_until_cleanup` is set so the caller can persist confirmed publication before
/// cleaning the proven previous destination.
pub fn same_volume_move_managed(
    src: &Path,
    target: &Path,
    backup: &Path,
    opts: &TransferOptions,
    cancel: &CancelToken,
) -> SameVolumeMove {
    if let Err(error) = cancel.checkpoint() {
        return SameVolumeMove::Failed(error);
    }
    if opts.fault == Some(TransferFault::FailPublish) {
        return SameVolumeMove::Failed(CoreError::io(
            target,
            std::io::Error::other("injected publication failure"),
        ));
    }
    call_publication_hook(PublicationPoint::StagingComplete, target);
    if let (Some(source_volume), Some(target_volume)) = (
        volume_identity(src.parent().unwrap_or(src)),
        volume_identity(target.parent().unwrap_or(target)),
    ) && !source_volume.is_empty()
        && !target_volume.is_empty()
        && source_volume != target_volume
    {
        return SameVolumeMove::CrossDevice;
    }
    let original_state = file_state(target);
    if let Some(expected) = &opts.expected_target
        && original_state != *expected
    {
        return SameVolumeMove::Failed(target_changed_error(
            target,
            "changed after approval; competing data was preserved",
        ));
    }
    let existing = path_exists(target);
    if existing {
        if path_exists(backup) {
            return SameVolumeMove::Failed(temp_conflict_error(
                backup,
                "already exists; refusing to overwrite or delete it",
            ));
        }
        call_publication_hook(PublicationPoint::BeforeBackupMove, target);
        if let Some(expected) = &opts.expected_target
            && file_state(target) != *expected
        {
            return SameVolumeMove::Failed(target_changed_error(
                target,
                "changed immediately before publication; competing data was preserved",
            ));
        }
        if let Err(error) = rename_no_replace(target, backup) {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                return SameVolumeMove::Failed(temp_conflict_error(
                    backup,
                    "already exists; refusing to overwrite or delete it",
                ));
            }
            return SameVolumeMove::Failed(CoreError::io(target, error));
        }
        call_publication_hook(PublicationPoint::BackupMoved, target);
        if opts.fault == Some(TransferFault::InterruptAfterBackup) {
            return SameVolumeMove::Failed(CoreError::Invalid(format!(
                "publication_interrupted_after_backup: previous destination preserved at {}",
                backup.display()
            )));
        }
        let expected_original = opts
            .expected_target
            .clone()
            .unwrap_or_else(|| original_state.clone());
        let moved_state = file_state(backup);
        if moved_state != expected_original {
            return SameVolumeMove::Failed(rollback_rename_error(
                backup,
                target,
                "target_changed: destination changed during publication; competing data preserved",
                opts,
            ));
        }
    }
    call_publication_hook(PublicationPoint::BeforeStageRename, target);
    if path_exists(target) {
        return SameVolumeMove::Failed(CoreError::Invalid(format!(
            "target_changed: new destination {} appeared during publication; previous destination preserved at {}",
            target.display(),
            backup.display()
        )));
    }
    call_publication_hook(PublicationPoint::AfterFinalExistenceCheck, target);
    let rename_result = if matches!(
        opts.fault,
        Some(TransferFault::FailStageRename) | Some(TransferFault::FailStageRenameAndRollback)
    ) {
        Err(std::io::Error::other(
            "injected publication failure after backup",
        ))
    } else {
        rename_no_replace(src, target)
    };
    match rename_result {
        Ok(()) => {
            call_publication_hook(PublicationPoint::StageRenamed, target);
            if opts.fault == Some(TransferFault::InterruptAfterStageRename) {
                return SameVolumeMove::Failed(CoreError::Invalid(format!(
                    "publication_interrupted_after_stage_rename: previous destination preserved at {}; source renamed to destination",
                    backup.display()
                )));
            }
            let mut warnings = Vec::new();
            if existing {
                let original_state = opts.expected_target.clone().unwrap_or(original_state);
                if opts.keep_backup_until_cleanup {
                    // Caller persists confirmed publication first, then removes or preserves.
                } else {
                    let backup_now = file_state(backup);
                    if backup_now != original_state {
                        warnings.push(format!(
                            "previous destination backup {} changed or disappeared during publication; preserved for review",
                            backup.display()
                        ));
                    } else if let Err(error) = remove_path_if_exists(backup) {
                        warnings.push(format!(
                            "could not remove previous destination backup {}: {error}",
                            backup.display()
                        ));
                    }
                }
            }
            let (bytes, files) = match measure(target, cancel) {
                Ok(measured) => measured,
                Err(error) => return SameVolumeMove::Failed(error),
            };
            SameVolumeMove::Moved(TransferOutcome {
                files,
                dirs: 0,
                bytes,
                skipped: 0,
                written: vec![target.to_path_buf()],
                warnings,
                ..Default::default()
            })
        }
        Err(error) => {
            let is_cross = is_cross_device_error(&error);
            let rollback_error_value = if existing {
                if path_exists(target) {
                    Some(CoreError::Invalid(format!(
                        "publication_rollback_failed: publication failed ({error}) and destination {} is now occupied; previous destination preserved at {}",
                        target.display(),
                        backup.display()
                    )))
                } else {
                    call_publication_hook(PublicationPoint::BeforeRestoreRename, target);
                    let restored = if opts.fault == Some(TransferFault::FailStageRenameAndRollback)
                    {
                        Err(std::io::Error::other("injected rollback failure"))
                    } else {
                        rename_no_replace(backup, target)
                    };
                    match restored {
                        Ok(()) => None,
                        Err(restore_error) => Some(CoreError::Invalid(format!(
                            "publication_rollback_failed: publication failed ({error}); rollback failed ({restore_error}); previous destination preserved at {}",
                            backup.display()
                        ))),
                    }
                }
            } else {
                None
            };
            if let Some(rollback_error_value) = rollback_error_value {
                return SameVolumeMove::Failed(rollback_error_value);
            }
            if is_cross {
                SameVolumeMove::CrossDevice
            } else {
                SameVolumeMove::Failed(CoreError::io(src, error))
            }
        }
    }
}

fn rollback_rename_error(
    backup: &Path,
    target: &Path,
    reason: &str,
    opts: &TransferOptions,
) -> CoreError {
    if path_exists(target) {
        return CoreError::Invalid(format!(
            "{reason}; previous destination preserved at {}; new destination {} was left untouched",
            backup.display(),
            target.display()
        ));
    }
    call_publication_hook(PublicationPoint::BeforeRestoreRename, target);
    let restored = if opts.fault == Some(TransferFault::FailStageRenameAndRollback) {
        Err(std::io::Error::other("injected rollback failure"))
    } else {
        rename_no_replace(backup, target)
    };
    match restored {
        Ok(()) => CoreError::Invalid(reason.to_string()),
        Err(error) => CoreError::Invalid(format!(
            "publication_rollback_failed: {reason}; rollback failed ({error}); previous destination preserved at {}",
            backup.display()
        )),
    }
}

/// Rename inside the same directory (or to a new path), without moving data.
pub fn rename(from: &Path, to: &Path) -> CoreResult<()> {
    if path_exists(to) {
        return Err(exists_error(to));
    }
    rename_no_replace(from, to).map_err(|e| CoreError::io(from, e))
}

/// Delete a file or a whole directory tree.
pub fn remove(path: &Path, cancel: &CancelToken) -> CoreResult<u64> {
    cancel.check()?;
    let md = fs::symlink_metadata(path).map_err(|e| CoreError::io(path, e))?;
    if md.is_dir() {
        let mut removed = 0u64;
        for item in fs::read_dir(path).map_err(|e| CoreError::io(path, e))? {
            cancel.check()?;
            let item = item.map_err(|e| CoreError::io(path, e))?;
            removed += remove(&item.path(), cancel)?;
        }
        // Make sure a read-only directory can be removed.
        let perms = fs::metadata(path)
            .map_err(|e| CoreError::io(path, e))?
            .permissions();
        if perms.readonly() {
            let _ = make_writable(path);
        }
        fs::remove_dir(path).map_err(|e| CoreError::io(path, e))?;
        Ok(removed + 1)
    } else {
        let perms = md.permissions();
        if perms.readonly() {
            let _ = make_writable(path);
        }
        fs::remove_file(path).map_err(|e| CoreError::io(path, e))?;
        Ok(1)
    }
}

/// Create a directory, including missing parents.
pub fn create_dir(path: &Path) -> CoreResult<()> {
    if path.exists() {
        return Err(exists_error(path));
    }
    fs::create_dir_all(path).map_err(|e| CoreError::io(path, e))
}

/// Create an empty file.
pub fn create_file(path: &Path) -> CoreResult<()> {
    if path.exists() {
        return Err(exists_error(path));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| CoreError::io(parent, e))?;
    }
    fs::File::create(path).map_err(|e| CoreError::io(path, e))?;
    Ok(())
}

/// Clear the read-only flag of `path` so that it can be deleted.
fn make_writable(path: &Path) -> std::io::Result<()> {
    let mut perms = fs::metadata(path)?.permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    fs::set_permissions(path, perms)
}

fn set_mtime(path: &Path, mtime: std::time::SystemTime) -> std::io::Result<()> {
    let f = fs::OpenOptions::new().write(true).open(path)?;
    f.set_modified(mtime)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(path: &Path, content: &[u8]) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        let mut f = fs::File::create(path).unwrap();
        f.write_all(content).unwrap();
    }

    #[test]
    fn a_cancelled_copy_removes_a_destination_it_created() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        write(&src.join("big.bin"), &vec![7u8; 1_000_000]);
        let dst = dir.path().join("out");
        let cancel = CancelToken::new();
        let watch = cancel.clone();
        let mut progress = |_progress: &Progress| watch.cancel();
        let result = copy(
            &src,
            &dst,
            &TransferOptions::default(),
            &cancel,
            Some(&mut progress),
        );
        assert!(matches!(result, Err(CoreError::Cancelled)), "{result:?}");
        assert!(
            !dst.exists(),
            "a cancelled copy removes the destination it created"
        );
    }

    #[test]
    fn copies_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a.txt");
        let dst = dir.path().join("out/b.txt");
        write(&src, b"hello");
        let out = copy(
            &src,
            &dst,
            &TransferOptions::default(),
            &CancelToken::new(),
            None,
        )
        .unwrap();
        assert_eq!(out.files, 1);
        assert_eq!(fs::read(&dst).unwrap(), b"hello");
        assert!(src.exists(), "copy keeps the source");
    }

    #[test]
    fn refuses_to_overwrite_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a.txt");
        let dst = dir.path().join("b.txt");
        write(&src, b"new");
        write(&dst, b"old");
        let err = copy(
            &src,
            &dst,
            &TransferOptions::default(),
            &CancelToken::new(),
            None,
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Io { .. }));
        assert_eq!(fs::read(&dst).unwrap(), b"old");
    }

    #[test]
    fn overwrite_skip_and_rename_modes_behave() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a.txt");
        let dst = dir.path().join("b.txt");
        write(&src, b"new");
        write(&dst, b"old");

        let overwrite = TransferOptions {
            overwrite: OverwriteMode::Overwrite,
            ..Default::default()
        };
        copy(&src, &dst, &overwrite, &CancelToken::new(), None).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"new");

        write(&dst, b"old");
        let skip = TransferOptions {
            overwrite: OverwriteMode::Skip,
            ..Default::default()
        };
        let out = copy(&src, &dst, &skip, &CancelToken::new(), None).unwrap();
        assert_eq!(out.skipped, 1);
        assert_eq!(fs::read(&dst).unwrap(), b"old");

        let rename = TransferOptions {
            overwrite: OverwriteMode::Rename,
            ..Default::default()
        };
        write(&dst, b"old");
        let out = copy(&src, &dst, &rename, &CancelToken::new(), None).unwrap();
        assert_eq!(out.written[0].file_name().unwrap(), "b (2).txt");
        assert_eq!(fs::read(&out.written[0]).unwrap(), b"new");
    }

    #[test]
    fn append_mode_concatenates() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a.txt");
        let dst = dir.path().join("b.txt");
        write(&src, b"B");
        write(&dst, b"A");
        let opts = TransferOptions {
            overwrite: OverwriteMode::Append,
            ..Default::default()
        };
        copy(&src, &dst, &opts, &CancelToken::new(), None).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"AB");
    }

    #[test]
    fn copies_directory_trees_recursively() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("tree");
        write(&src.join("a.txt"), b"a");
        write(&src.join("sub/b.txt"), b"bb");
        let dst = dir.path().join("copy");
        let out = copy(
            &src,
            &dst,
            &TransferOptions::default(),
            &CancelToken::new(),
            None,
        )
        .unwrap();
        assert_eq!(out.files, 2);
        assert!(out.dirs >= 1);
        assert_eq!(fs::read(dst.join("sub/b.txt")).unwrap(), b"bb");
    }

    #[test]
    fn non_recursive_copy_of_a_directory_fails() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("tree");
        fs::create_dir_all(&src).unwrap();
        let opts = TransferOptions {
            recursive: false,
            ..Default::default()
        };
        assert!(
            copy(
                &src,
                &dir.path().join("x"),
                &opts,
                &CancelToken::new(),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn cancellation_stops_the_copy() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a.txt");
        write(&src, &vec![0u8; 1024]);
        let token = CancelToken::new();
        token.cancel();
        let err = copy(
            &src,
            &dir.path().join("b.txt"),
            &TransferOptions::default(),
            &token,
            None,
        )
        .unwrap_err();
        assert!(err.is_cancelled());
    }

    #[test]
    fn moves_files_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a.txt");
        write(&src, b"data");
        let dst = dir.path().join("sub/b.txt");
        move_path(&src, &dst, &TransferOptions::default(), &CancelToken::new()).unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read(&dst).unwrap(), b"data");
    }

    #[test]
    fn rename_and_create_helpers_check_existence() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        write(&a, b"x");
        let b = dir.path().join("b.txt");
        rename(&a, &b).unwrap();
        assert!(b.exists());
        assert!(rename(&b, &b).is_err());
        let nd = dir.path().join("newdir");
        create_dir(&nd).unwrap();
        assert!(nd.is_dir());
        assert!(create_dir(&nd).is_err());
        let nf = dir.path().join("new.txt");
        create_file(&nf).unwrap();
        assert!(nf.exists());
        assert_eq!(fs::metadata(&nf).unwrap().len(), 0);
        assert!(create_file(&nf).is_err());
    }

    #[test]
    fn removes_trees_and_counts_entries() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("t");
        write(&tree.join("a"), b"1");
        write(&tree.join("s/b"), b"2");
        let removed = remove(&tree, &CancelToken::new()).unwrap();
        assert!(removed >= 3);
        assert!(!tree.exists());
    }

    #[test]
    fn measure_counts_bytes_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("t");
        write(&tree.join("a"), b"12345");
        write(&tree.join("s/b"), b"123");
        let (bytes, files) = measure(&tree, &CancelToken::new()).unwrap();
        assert_eq!(bytes, 8);
        assert_eq!(files, 2);
    }

    #[test]
    fn unique_name_numbers_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("x.txt");
        assert_eq!(unique_name(&f).file_name().unwrap(), "x (2).txt");
        write(&f, b"");
        write(&dir.path().join("x (2).txt"), b"");
        assert_eq!(unique_name(&f).file_name().unwrap(), "x (3).txt");
        let noext = dir.path().join("plain");
        write(&noext, b"");
        assert_eq!(unique_name(&noext).file_name().unwrap(), "plain (2)");
    }

    #[test]
    fn progress_reports_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big.bin");
        write(&src, &vec![7u8; 700_000]);
        let mut seen = 0u64;
        {
            let mut cb = |p: &Progress| seen = seen.max(p.bytes_done);
            copy(
                &src,
                &dir.path().join("out.bin"),
                &TransferOptions::default(),
                &CancelToken::new(),
                Some(&mut cb),
            )
            .unwrap();
        }
        assert_eq!(seen, 700_000);
        assert!(
            (Progress {
                bytes_done: 5,
                bytes_total: 10,
                ..Default::default()
            }
            .fraction()
                - 0.5)
                .abs()
                < 1e-6
        );
        assert_eq!(Progress::default().fraction(), 0.0);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_preserved_when_requested() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        write(&target, b"t");
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink("target.txt", &link).unwrap();
        let dst = dir.path().join("out");
        copy(
            &link,
            &dst,
            &TransferOptions::default(),
            &CancelToken::new(),
            None,
        )
        .unwrap();
        assert!(fs::symlink_metadata(&dst).unwrap().file_type().is_symlink());
    }
}

#[cfg(test)]
mod coreux2_tests {
    use super::*;

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    #[cfg(windows)]
    fn lock_for_read(path: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap()
    }

    #[cfg(unix)]
    fn lock_for_read(path: &Path) -> fs::File {
        use std::os::unix::fs::PermissionsExt;
        let handle = fs::File::open(path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        handle
    }

    #[cfg(windows)]
    fn unlock(path: &Path, handle: fs::File) {
        drop(handle);
        let _ = path;
    }

    #[cfg(unix)]
    fn unlock(path: &Path, handle: fs::File) {
        use std::os::unix::fs::PermissionsExt;
        drop(handle);
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[test]
    fn nested_failure_is_retained_while_healthy_siblings_copy() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("tree");
        write(&src.join("a_locked.txt"), b"locked");
        write(&src.join("b_ok.txt"), b"healthy");
        let dst = dir.path().join("out");
        let locked = lock_for_read(&src.join("a_locked.txt"));
        let outcome = copy(
            &src,
            &dst,
            &TransferOptions::default(),
            &CancelToken::new(),
            None,
        );
        unlock(&src.join("a_locked.txt"), locked);
        let outcome = outcome.expect("healthy siblings copy, failures are reported in the outcome");
        assert_eq!(fs::read(dst.join("b_ok.txt")).unwrap(), b"healthy");
        assert_eq!(outcome.failures.len(), 1, "{outcome:?}");
        assert!(outcome.failures[0].path.ends_with("a_locked.txt"));
        assert_eq!(outcome.files, 1);
    }

    #[test]
    fn byte_and_file_accounting_is_exact_for_files_dirs_empty_and_skips() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("tree");
        write(&src.join("three.txt"), b"abc");
        write(&src.join("empty.txt"), b"");
        write(&src.join("sub/four.bin"), b"1234");
        let dst = dir.path().join("out");
        let outcome = copy(
            &src,
            &dst,
            &TransferOptions::default(),
            &CancelToken::new(),
            None,
        )
        .unwrap();
        assert_eq!(outcome.bytes, 7, "bytes must be counted once: {outcome:?}");
        assert_eq!(outcome.files, 3);
        assert!(outcome.dirs >= 2);
        assert_eq!(outcome.failures.len(), 0);

        let single_src = dir.path().join("single.txt");
        write(&single_src, b"new");
        let single_dst = dir.path().join("existing.txt");
        write(&single_dst, b"old");
        let skip = TransferOptions {
            overwrite: OverwriteMode::Skip,
            ..Default::default()
        };
        let skipped = copy(&single_src, &single_dst, &skip, &CancelToken::new(), None).unwrap();
        assert_eq!(skipped.skipped, 1);
        assert_eq!(skipped.files, 0, "a skipped file is not a copied file");
        assert_eq!(skipped.bytes, 0);
        assert!(skipped.written.is_empty());
    }

    #[test]
    fn verification_reads_back_and_rejects_corrupt_output_preserving_destination() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.bin");
        write(&src, b"new-content");
        let dst = dir.path().join("dst.bin");
        write(&dst, b"old-content");
        let opts = TransferOptions {
            overwrite: OverwriteMode::Overwrite,
            verify: true,
            fault: Some(TransferFault::CorruptWrittenData),
            ..Default::default()
        };
        let err = copy(&src, &dst, &opts, &CancelToken::new(), None).unwrap_err();
        assert!(
            err.to_string().contains("verif") || err.to_string().contains("mismatch"),
            "unexpected error: {err}"
        );
        assert_eq!(fs::read(&dst).unwrap(), b"old-content");
        // A failed flush also preserves the old destination and source.
        let opts = TransferOptions {
            overwrite: OverwriteMode::Overwrite,
            fault: Some(TransferFault::FailFlush),
            ..Default::default()
        };
        assert!(copy(&src, &dst, &opts, &CancelToken::new(), None).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"old-content");
        assert_eq!(fs::read(&src).unwrap(), b"new-content");
        // Cleanup leaves no job-owned temporary files behind.
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains("rcux") || name.contains("rcpart"))
            .collect();
        assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
    }

    #[test]
    fn failed_publication_preserves_existing_destination_for_copy_and_move() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.txt");
        write(&src, b"new");
        let dst = dir.path().join("dst.txt");
        write(&dst, b"old");
        let opts = TransferOptions {
            overwrite: OverwriteMode::Overwrite,
            fault: Some(TransferFault::FailPublish),
            ..Default::default()
        };
        assert!(copy(&src, &dst, &opts, &CancelToken::new(), None).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"old");
        assert_eq!(fs::read(&src).unwrap(), b"new");
        // Same-volume move with a failing replacement must not remove the destination first.
        assert!(move_path(&src, &dst, &opts, &CancelToken::new()).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"old");
        assert_eq!(fs::read(&src).unwrap(), b"new");
        assert!(src.exists(), "source remains when move did not publish");
    }

    #[test]
    fn append_failure_preserves_original_destination() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.txt");
        write(&src, b"B");
        let dst = dir.path().join("dst.txt");
        write(&dst, b"A");
        let opts = TransferOptions {
            overwrite: OverwriteMode::Append,
            fault: Some(TransferFault::FailPublish),
            ..Default::default()
        };
        assert!(copy(&src, &dst, &opts, &CancelToken::new(), None).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"A");
        let opts = TransferOptions {
            overwrite: OverwriteMode::Append,
            ..Default::default()
        };
        let out = copy(&src, &dst, &opts, &CancelToken::new(), None).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"AB");
        assert_eq!(out.bytes, 1, "append counts only the newly appended bytes");
    }

    #[test]
    fn move_with_skipped_child_never_removes_the_source_tree() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("tree");
        write(&src.join("a.txt"), b"new-a");
        write(&src.join("b.txt"), b"new-b");
        let dst = dir.path().join("out");
        write(&dst.join("b.txt"), b"existing-b");
        let opts = TransferOptions {
            overwrite: OverwriteMode::Skip,
            ..Default::default()
        };
        let outcome = move_path(&src, &dst, &opts, &CancelToken::new()).unwrap();
        assert_eq!(outcome.skipped, 1);
        assert!(
            src.join("b.txt").exists(),
            "skipped child stays in the source"
        );
        assert!(
            src.join("a.txt").exists(),
            "incomplete source tree stays intact"
        );
        assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"new-a");
        assert_eq!(fs::read(dst.join("b.txt")).unwrap(), b"existing-b");
    }

    #[test]
    fn cross_device_move_preserves_source_on_cleanup_failure_and_reports_both_copies() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.txt");
        write(&src, b"payload");
        let dst = dir.path().join("dst.txt");
        let opts = TransferOptions {
            fault: Some(TransferFault::ForceCrossDevice),
            ..Default::default()
        };
        move_path(&src, &dst, &opts, &CancelToken::new()).unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read(&dst).unwrap(), b"payload");

        let src2 = dir.path().join("src2.txt");
        write(&src2, b"payload2");
        let dst2 = dir.path().join("dst2.txt");
        let opts = TransferOptions {
            fault: Some(TransferFault::ForceCrossDevice),
            overwrite: OverwriteMode::Fail,
            ..Default::default()
        };
        // Cross-device copy failure via fault: source must remain.
        let mut opts_fail = opts.clone();
        opts_fail.fault = Some(TransferFault::FailPublish);
        let err = move_path(&src2, &dst2, &opts_fail, &CancelToken::new()).unwrap_err();
        assert!(src2.exists(), "source remains after publish failure: {err}");
        assert!(!dst2.exists());
        // Cleanup failure is explicit that both copies remain.
        let cleanup_fail = TransferOptions {
            force_cross_device: true,
            fault: Some(TransferFault::FailSourceCleanup),
            ..TransferOptions::default()
        };
        let dst3 = dir.path().join("dst3.txt");
        let outcome = move_path(&src2, &dst3, &cleanup_fail, &CancelToken::new());
        assert!(outcome.is_err());
        let message = outcome.unwrap_err().to_string();
        assert!(message.contains("both copies"), "message: {message}");
        assert!(src2.exists());
        assert_eq!(fs::read(&dst3).unwrap(), b"payload2");
    }

    #[test]
    fn same_file_and_destination_inside_source_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        write(&tree.join("a.txt"), b"x");
        let opts = TransferOptions::default();
        let same = copy(
            &tree.join("a.txt"),
            &tree.join("a.txt"),
            &opts,
            &CancelToken::new(),
            None,
        );
        assert!(same.is_err(), "copying a file onto itself must be refused");
        let inside = copy(
            &tree,
            &tree.join("inside"),
            &opts,
            &CancelToken::new(),
            None,
        );
        assert!(inside.is_err(), "destination inside source must be refused");
        assert!(!tree.join("inside").exists());
    }

    #[test]
    fn verified_claim_preserves_same_path_replacement_and_changed_destination() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("draft.txt");
        let dest = dir.path().join("draft-copy.txt");
        write(&src, b"version 1");
        write(&dest, b"version 1");
        let expected = file_state(&src);
        let replacement = dir.path().join("editor-save.txt");
        write(&replacement, b"version 2");
        fs::rename(&replacement, &src).unwrap();
        let claim = cleanup_claim_path(&src);
        let outcome =
            remove_verified_file_object(&src, &expected, &dest, None, &claim, &CancelToken::new())
                .unwrap();
        assert!(matches!(outcome, ClaimedSourceResult::Restored { .. }));
        assert_eq!(fs::read(&src).unwrap(), b"version 2");
        assert_eq!(fs::read(&dest).unwrap(), b"version 1");
        assert!(!claim.exists());

        // A changed published destination keeps the source and preserves both versions.
        write(&src, b"version 1");
        write(&dest, b"destination changed elsewhere");
        let expected = file_state(&src);
        let claim = cleanup_claim_path(&src);
        let outcome =
            remove_verified_file_object(&src, &expected, &dest, None, &claim, &CancelToken::new())
                .unwrap();
        assert!(matches!(outcome, ClaimedSourceResult::Restored { .. }));
        assert_eq!(fs::read(&src).unwrap(), b"version 1");
        assert_eq!(fs::read(&dest).unwrap(), b"destination changed elsewhere");

        // Restore conflict: source path occupied by newer data while claimed copy differs.
        let claim = dir.path().join(".draft.rcux-claim-test");
        write(&claim, b"version 2");
        write(&src, b"version 3");
        let outcome = restore_claimed_or_preserve(&claim, &src, "replaced".into());
        assert!(matches!(outcome, ClaimedSourceResult::Conflict { .. }));
        assert_eq!(fs::read(&src).unwrap(), b"version 3");
        assert_eq!(fs::read(&claim).unwrap(), b"version 2");

        // A pre-existing unrelated file at the private claim path is never overwritten.
        let _ = fs::remove_file(&claim);
        write(&claim, b"unrelated");
        write(&src, b"version 1");
        write(&dest, b"version 1");
        let expected = file_state(&src);
        let outcome =
            remove_verified_file_object(&src, &expected, &dest, None, &claim, &CancelToken::new())
                .unwrap();
        assert!(matches!(outcome, ClaimedSourceResult::Preserved { .. }));
        assert_eq!(fs::read(&src).unwrap(), b"version 1");
        assert_eq!(fs::read(&claim).unwrap(), b"unrelated");
    }

    static FALLBACK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct FallbackTestReset;
    impl Drop for FallbackTestReset {
        fn drop(&mut self) {
            set_no_replace_fallback_for_test(None, None);
        }
    }

    fn fallback_atomically_replace(target: &Path, bytes: &[u8]) {
        let temporary = target.with_extension("rcux-replacement-tmp");
        write(&temporary, bytes);
        fs::rename(&temporary, target).unwrap();
    }

    #[test]
    fn no_replace_fallback_normal_rename_removes_source_and_keeps_no_private_files() {
        let _lock = FALLBACK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let _reset = FallbackTestReset;
        set_no_replace_fallback_for_test(Some(dir.path().to_path_buf()), None);
        let src = dir.path().join("source.bin");
        let dst = dir.path().join("dest.bin");
        write(&src, b"original-payload");
        rename_no_replace(&src, &dst).expect("fallback rename");
        assert!(!src.exists());
        assert_eq!(fs::read(&dst).unwrap(), b"original-payload");
        let leftovers: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains("nrfallback"))
            .collect();
        assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
    }

    #[test]
    fn no_replace_fallback_preserves_editor_replacement_after_link() {
        let _lock = FALLBACK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let _reset = FallbackTestReset;
        let src = dir.path().join("draft.txt");
        let dst = dir.path().join("claim.txt");
        write(&src, b"source version 1");
        let hook_src = src.clone();
        set_no_replace_fallback_for_test(
            Some(dir.path().to_path_buf()),
            Some(Arc::new(move |point, from, _to| {
                if point == NoReplaceFallbackPoint::AfterLink && from == hook_src {
                    fallback_atomically_replace(&hook_src, b"source version 2");
                }
                Ok(())
            })),
        );
        let error = rename_no_replace(&src, &dst).expect_err("replacement must be reported");
        assert!(
            error.to_string().contains("source replacement"),
            "unexpected error: {error}"
        );
        assert_eq!(fs::read(&src).unwrap(), b"source version 2");
        assert_eq!(fs::read(&dst).unwrap(), b"source version 1");
        // The error names the preserved location of the linked version and the newer version
        // stays at the public source path.
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path != &src && path != &dst)
            .collect();
        assert!(
            leftovers
                .iter()
                .any(|path| fs::read(path).unwrap() == b"source version 2"),
            "restored source's extra preserved link should exist: {leftovers:?}"
        );
    }

    #[test]
    fn no_replace_fallback_failed_source_removal_preserves_competing_destination() {
        let _lock = FALLBACK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let _reset = FallbackTestReset;
        let src = dir.path().join("source.bin");
        let dst = dir.path().join("dest.bin");
        write(&src, b"source bytes");
        let hook_dst = dst.clone();
        set_no_replace_fallback_for_test(
            Some(dir.path().to_path_buf()),
            Some(Arc::new(move |point, _from, _to| {
                if point == NoReplaceFallbackPoint::BeforeSourceRemoval {
                    fallback_atomically_replace(&hook_dst, b"competing destination");
                    return Err(std::io::Error::other("simulated source removal failure"));
                }
                Ok(())
            })),
        );
        let error = rename_no_replace(&src, &dst).expect_err("removal failure");
        assert!(
            error.to_string().contains("competing"),
            "unexpected error: {error}"
        );
        assert_eq!(fs::read(&src).unwrap(), b"source bytes");
        assert_eq!(fs::read(&dst).unwrap(), b"competing destination");
    }

    #[test]
    fn no_replace_fallback_rollback_does_not_delete_our_link_when_source_removal_fails() {
        let _lock = FALLBACK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let _reset = FallbackTestReset;
        let src = dir.path().join("source.bin");
        let dst = dir.path().join("dest.bin");
        write(&src, b"source bytes");
        set_no_replace_fallback_for_test(
            Some(dir.path().to_path_buf()),
            Some(Arc::new(move |point, _from, _to| {
                if point == NoReplaceFallbackPoint::BeforeSourceRemoval {
                    return Err(std::io::Error::other("simulated source removal failure"));
                }
                Ok(())
            })),
        );
        let error = rename_no_replace(&src, &dst).expect_err("removal failure");
        assert!(
            error
                .to_string()
                .contains("simulated source removal failure"),
            "unexpected error: {error}"
        );
        assert_eq!(fs::read(&src).unwrap(), b"source bytes");
        assert!(!dst.exists(), "rolled back link must not be left behind");
    }

    #[test]
    fn no_replace_fallback_competing_replacement_before_private_cleanup_preserves_both() {
        let _lock = FALLBACK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let _reset = FallbackTestReset;
        let src = dir.path().join("source.bin");
        let dst = dir.path().join("dest.bin");
        write(&src, b"original source bytes");
        let hook_dst = dst.clone();
        set_no_replace_fallback_for_test(
            Some(dir.path().to_path_buf()),
            Some(Arc::new(move |point, _from, _to| {
                if point == NoReplaceFallbackPoint::BeforePrivateCleanup {
                    fallback_atomically_replace(&hook_dst, b"late competitor");
                }
                Ok(())
            })),
        );
        let error = rename_no_replace(&src, &dst).expect_err("competing replacement");
        assert!(
            error
                .to_string()
                .contains("competing replacement at destination"),
            "unexpected error: {error}"
        );
        assert_eq!(fs::read(&src).unwrap(), b"original source bytes");
        assert_eq!(fs::read(&dst).unwrap(), b"late competitor");
        let preserved: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path != &src && path != &dst)
            .collect();
        assert!(
            preserved
                .iter()
                .any(|path| fs::read(path).unwrap() == b"original source bytes"),
            "original version should remain preserved at a private path: {preserved:?}"
        );
    }
}
