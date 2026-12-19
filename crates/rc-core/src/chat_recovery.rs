//! One rolling automatic recovery point per chat conversation (CHAT.2).
//!
//! A turn that is interrupted — by a closed window, a provider limit or a crash — has to be
//! recoverable without guessing. This module stores the small, application-owned part of that
//! state: the draft, the admitted turn, the accepted transcript, the answering binding and the
//! requested settings. It deliberately has no field for credentials or provider reasoning, so they
//! cannot be written by accident.
//!
//! # Two generations, one readable answer
//!
//! Each conversation directory holds two slots. A save writes the slot that is *not* the current
//! one, reads it back and validates its checksum, and only then removes the older slot. A crash
//! therefore leaves either the previous generation or both generations, never a half-written one:
//! [`ChatRecoveryStore::load`] chooses the highest valid sequence and reconciles the leftover. A
//! stale writer cannot publish over a newer generation because every save derives its sequence
//! from the valid slots it can read, not from the caller's state.
//!
//! Writers are serialized in this process, which is the desktop's shape: one application writes a
//! profile. A second OS process writing the same profile is not coordinated here and is recorded as
//! a remaining limit rather than claimed as safe.
//!
//! The checksum detects a torn or unintended write, not a deliberate forger who already has write
//! access to the profile: it is an unkeyed digest of user-local data, never an authenticity proof.
//!
//! Named snapshots live beside the rolling pair and are never collected by the rolling save. They
//! are the owner's deliberate restore points, not a part of the automatic pointer.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Version of the on-disk record. A record with another version is refused rather than guessed.
pub const RECOVERY_VERSION: u32 = 1;

/// Longest accepted conversation or snapshot name, in bytes.
const MAX_NAME_BYTES: usize = 96;

const SLOTS: [&str; 2] = ["generation-0.json", "generation-1.json"];

/// One line of the accepted transcript. Reasoning is not a line and has no field here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecoveredLine {
    /// Stable role name: `user`, `model` or `system`.
    pub speaker: String,
    pub text: String,
    /// True when this line carries local evidence and must not be offered to a remote provider.
    pub local_context: bool,
    /// True while the line is still being produced.
    pub streaming: bool,
}

/// The binding that answered, or was about to answer, the admitted turn.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecoveredBinding {
    pub connection: Option<String>,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub local: bool,
}

/// Generation choices this turn requested. Absent values mean "not stated", never zero.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecoveredSettings {
    pub working_context: Option<u64>,
    pub max_generated: Option<u64>,
    pub answer_reserve: Option<u64>,
    pub reasoning: Option<String>,
}

/// One file reference from a workspace, without its contents.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecoveredAttachment {
    /// Path inside the workspace, never the absolute source.
    pub relative: String,
    pub bytes: u64,
    /// The SHA-256 of the original when the workspace was prepared.
    pub fingerprint: String,
}

/// The workspace a conversation was built on.
///
/// This is a reference, not a permission: the path, the files and their revision are evidence for
/// a warning after a restart. Nothing here reopens the workspace, re-grants access or copies a file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecoveredWorkspace {
    pub label: String,
    /// Digest over the label and every file's relative path, size and fingerprint.
    pub revision: String,
    pub file_count: usize,
    /// A bounded sample of the files; `file_count` and `revision` cover all of them.
    pub files: Vec<RecoveredAttachment>,
}

/// The last tool step of a turn, recorded without arguments or results.
///
/// A label such as `server/tool` and a state are enough to warn that an effect may be in flight.
/// Arguments, results, refusals' reasons and errors stay out: they can carry private data and are
/// not needed to decide that nothing may be replayed automatically.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecoveredToolIntent {
    pub label: String,
    /// `requested`, `ran`, `refused`, `failed` or `unknown`.
    pub state: String,
}

impl Default for RecoveredToolIntent {
    fn default() -> Self {
        Self {
            label: String::new(),
            state: "unknown".into(),
        }
    }
}

/// A turn that was admitted (the user pressed Send) and has not been finally resolved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecoveredTurn {
    pub question: String,
    /// `left` or `right` when the chat was shown in a panel.
    pub placement: Option<String>,
    pub local_only: bool,
    pub binding: Option<RecoveredBinding>,
    pub settings: RecoveredSettings,
}

/// The evidence of what the last answered turn cost and which connection produced it.
///
/// This is the actual receipt, not a re-derived guess: restoring it lets the chat details show
/// who answered and what was booked after a restart.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecoveredReceipt {
    pub request_id: String,
    pub model_id: String,
    pub connection_id: String,
    pub provider_model: String,
    pub remote: bool,
    pub reserved: u64,
    pub charged: Option<u64>,
    pub usage_missing: bool,
    pub reported_tokens: Option<u64>,
    pub save_error: Option<String>,
}

/// Why the turn is waiting, and what the application can safely do next.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecoveredWait {
    /// Stable reason code, e.g. `quota`, `provider`, `approval`, `user`.
    pub reason: String,
    /// Unix seconds of a known reset, when the provider announced one.
    pub retry_at: Option<i64>,
    /// Stable code for the next safe action, e.g. `resume_turn`, `await_user`.
    pub next_action: String,
}

/// The application-owned recovery state of one conversation.
///
/// The sequence and save time are assigned by [`ChatRecoveryStore::save`]; a caller-supplied value
/// is replaced rather than trusted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatRecoveryState {
    pub version: u32,
    /// Stable identity of the profile that wrote the record. A record moved between profiles is
    /// refused rather than restored under the wrong owner.
    pub owner: String,
    pub conversation: String,
    /// Unix seconds the record was written.
    pub saved_at: i64,
    /// Monotonic per conversation, derived from the readable generations.
    pub sequence: u64,
    pub draft: String,
    /// The draft carries imported local evidence and must stay private through edits. Provenance
    /// cannot be inferred from the text after a restart, so the flag is part of the record.
    pub draft_private: bool,
    pub turn: Option<RecoveredTurn>,
    pub lines: Vec<RecoveredLine>,
    /// How many leading lines of `lines` are accepted output. Later lines may be provisional.
    pub confirmed_lines: usize,
    /// Stable codes for the local evidence in this conversation (`local_file`,
    /// `project_folder`, `clipboard`). Restoring the transcript without them could turn a private
    /// conversation public, so they are part of the record.
    pub privacy: Vec<String>,
    pub model: String,
    pub binding: Option<RecoveredBinding>,
    pub settings: RecoveredSettings,
    pub wait: Option<RecoveredWait>,
    pub receipt: Option<RecoveredReceipt>,
    /// The last tool step of the turn, when one was requested. Never an authorization to retry it.
    pub tool: Option<RecoveredToolIntent>,
    /// The workspace this conversation was built on, as a reference with a revision.
    pub workspace: Option<RecoveredWorkspace>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecoveryError {
    #[error("the conversation or snapshot name is not usable: {0}")]
    InvalidName(String),
    #[error("the recovery record could not be written: {0}")]
    Io(String),
    #[error("the recovery record belongs to another conversation or version")]
    Foreign,
    #[error("no readable recovery generation remains: {0}")]
    Unrecoverable(String),
    #[error("the recovery record is invalid: {0}")]
    Invalid(String),
    #[error("another process is using the recovery store")]
    Busy,
}

/// How long finished automatic records are kept.
///
/// Unfinished work, drafts, unreadable records and conversations with named snapshots are never
/// collected, whatever this policy says. A `max_age_days` of zero disables automatic collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub max_age_days: u64,
    /// The newest finished records kept regardless of age, so a recent history survives a purge.
    pub keep_newest: usize,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            max_age_days: 90,
            keep_newest: 20,
        }
    }
}

/// A named snapshot as the browser sees it, without loading its transcript into the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedSnapshot {
    pub conversation: String,
    pub name: String,
    pub saved_at: i64,
    pub lines: usize,
    pub model: String,
}

/// The result of scanning every conversation's named snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NamedSnapshotList {
    pub snapshots: Vec<NamedSnapshot>,
    /// Snapshot files that exist but could not be validated, named for inspection.
    pub unreadable: Vec<String>,
}

/// What a retention pass removed, kept deliberately, or could not remove.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub removed: Vec<String>,
    pub kept_unfinished: Vec<String>,
    pub kept_named: Vec<String>,
    pub failed: Vec<(String, String)>,
}

/// What a startup scan found: the newest readable record and conversations that could not be read.
#[derive(Clone, Debug, Default)]
pub struct LatestRecovery {
    pub newest: Option<ChatRecoveryState>,
    /// Conversation ids whose record exists but could not be read. They are left on disk for
    /// inspection and are never silently treated as absent.
    pub unreadable: Vec<String>,
}

/// The readable generations in one conversation directory.
struct Generations {
    active: Option<usize>,
    valid: Vec<(usize, ChatRecoveryState)>,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    checksum: String,
    state: ChatRecoveryState,
}

/// The cross-process lock held for one store operation.
///
/// On Unix this is an advisory `flock`; on Windows the file is opened with no sharing. The
/// operating system releases it when the handle closes, including after a crash, so there is no
/// stale-lock timeout to guess.
struct StoreLock {
    _file: std::fs::File,
}

#[cfg(unix)]
impl Drop for StoreLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        unsafe {
            libc::flock(self._file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// The store is a directory root; one directory per conversation is created on first save.
pub struct ChatRecoveryStore {
    root: PathBuf,
    owner: String,
    writer: Mutex<()>,
    #[cfg(test)]
    fail_persist: std::sync::atomic::AtomicBool,
}

impl ChatRecoveryStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self::with_owner(root, "local")
    }

    /// A store whose owner is derived from the profile directory itself.
    ///
    /// The profile root is the owner boundary: two profiles get different ids without storing a
    /// user name, and a record copied into another profile is refused instead of being restored
    /// as if it belonged there.
    pub fn for_profile(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let owner = profile_owner(&root);
        Self::with_owner(root, owner)
    }

    pub fn with_owner(root: impl Into<PathBuf>, owner: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            owner: owner.into(),
            writer: Mutex::new(()),
            #[cfg(test)]
            fail_persist: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The newest readable record across every conversation, for offering a restore at startup.
    ///
    /// Corrupt conversations are skipped: one unreadable record must not prevent the app from
    /// opening. An I/O failure reading the root is reported because it means the store itself is
    /// unavailable, not that a conversation happens to be damaged.
    pub fn latest(&self) -> Result<LatestRecovery, RecoveryError> {
        if !self.root.exists() {
            return Ok(LatestRecovery::default());
        }
        let _guard = self.lock();
        let _file = self.acquire_lock()?;
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(LatestRecovery::default());
            }
            Err(error) => return Err(RecoveryError::Io(error.to_string())),
        };
        let mut latest = LatestRecovery::default();
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let Some(conversation) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if check_name(&conversation).is_err() {
                continue;
            }
            match self.load_unlocked(&conversation) {
                Ok(Some(state)) => {
                    if latest
                        .newest
                        .as_ref()
                        .is_none_or(|current| state.saved_at > current.saved_at)
                    {
                        latest.newest = Some(state);
                    }
                }
                Ok(None) => {}
                // A record that belongs to another profile is not a corrupt one and is not this
                // profile's business. Every other failure is evidence the owner should see.
                Err(RecoveryError::Foreign) => {}
                Err(_) => latest.unreadable.push(conversation),
            }
        }
        Ok(latest)
    }

    /// Remove finished automatic records past the retention policy.
    ///
    /// This is deliberately conservative: a record with an admitted turn, a draft, a streaming
    /// line or any named snapshot is left alone, and an unreadable record is kept for inspection.
    /// A named snapshot protects the whole conversation, because it refers to that evidence.
    pub fn prune(&self, policy: RetentionPolicy, now: i64) -> Result<PruneReport, RecoveryError> {
        if !self.root.exists() {
            return Ok(PruneReport::default());
        }
        let _guard = self.lock();
        let _file = self.acquire_lock()?;
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(PruneReport::default());
            }
            Err(error) => return Err(RecoveryError::Io(error.to_string())),
        };
        let mut report = PruneReport::default();
        let mut finished: Vec<(String, i64)> = Vec::new();
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let Some(conversation) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if check_name(&conversation).is_err() {
                continue;
            }
            let dir = entry.path();
            if has_named_snapshots(&dir) {
                report.kept_named.push(conversation);
                continue;
            }
            match self.load_unlocked(&conversation) {
                Ok(Some(state)) => {
                    let unfinished = state.turn.is_some()
                        || !state.draft.trim().is_empty()
                        || state.lines.last().is_some_and(|line| line.streaming);
                    if unfinished {
                        report.kept_unfinished.push(conversation);
                    } else {
                        finished.push((conversation, state.saved_at));
                    }
                }
                Ok(None) => {}
                // Never collect a record that could not be read or belongs elsewhere.
                Err(_) => {}
            }
        }
        if policy.max_age_days == 0 {
            return Ok(report);
        }
        finished.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
        let age = i64::try_from(policy.max_age_days.saturating_mul(86_400)).unwrap_or(i64::MAX);
        for (conversation, saved_at) in finished.into_iter().skip(policy.keep_newest) {
            if now.saturating_sub(saved_at) <= age {
                continue;
            }
            let dir = self.root.join(&conversation);
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => report.removed.push(conversation),
                Err(error) => report.failed.push((conversation, error.to_string())),
            }
        }
        Ok(report)
    }

    /// Load the newest valid generation and reconcile a leftover candidate.
    ///
    /// A lower but valid generation is removed only after the higher one has been validated, so a
    /// crash during reconciliation still leaves one readable record. An invalid file is removed when
    /// another generation is readable; two unreadable generations are reported, never guessed.
    pub fn load(&self, conversation: &str) -> Result<Option<ChatRecoveryState>, RecoveryError> {
        check_name(conversation)?;
        if !self.root.exists() {
            return Ok(None);
        }
        let _guard = self.lock();
        let _file = self.acquire_lock()?;
        self.load_unlocked(conversation)
    }

    /// Load while the caller already holds the process and file locks.
    fn load_unlocked(
        &self,
        conversation: &str,
    ) -> Result<Option<ChatRecoveryState>, RecoveryError> {
        check_name(conversation)?;
        let dir = self.root.join(conversation);
        self.load_in(&dir, conversation)
    }

    /// Write a new generation and return the state as stored (sequence and time assigned).
    ///
    /// The target slot is the one that is not currently readable. A failed write leaves the previous
    /// generation untouched.
    pub fn save(&self, mut state: ChatRecoveryState) -> Result<ChatRecoveryState, RecoveryError> {
        check_name(&state.conversation)?;
        let _guard = self.lock();
        let _file = self.acquire_lock()?;
        state.owner = self.owner.clone();
        let dir = self.root.join(&state.conversation);
        self.stage_new_generation(&dir, &mut state)?;
        self.reclaim_older(&dir, state.sequence)?;
        Ok(state)
    }

    /// Persist an independent named snapshot. It is never collected by a rolling save.
    pub fn save_named(
        &self,
        name: &str,
        mut state: ChatRecoveryState,
    ) -> Result<(), RecoveryError> {
        check_name(name)?;
        check_name(&state.conversation)?;
        let _guard = self.lock();
        let _file = self.acquire_lock()?;
        let dir = self.root.join(&state.conversation).join("snapshots");
        create_dir(&dir)?;
        // A snapshot keeps the caller's sequence: it is a copy of one point, not a new generation.
        // Its `saved_at` is when the owner named it, which is what the browser sorts and shows.
        state.version = RECOVERY_VERSION;
        state.owner = self.owner.clone();
        state.saved_at = chrono::Utc::now().timestamp();
        let target = dir.join(format!("{name}.json"));
        self.write_envelope(&target, &state)?;
        Ok(())
    }

    /// List every named snapshot in this profile, newest first.
    ///
    /// The transcript is read to validate the record and count its lines, but it is not returned
    /// here: the browser only needs a safe label, so a private transcript is not copied into the UI
    /// state just to draw a list. A file that cannot be validated is named in `unreadable` instead
    /// of being hidden or presented as a working snapshot.
    pub fn list_all_named(&self) -> Result<NamedSnapshotList, RecoveryError> {
        if !self.root.exists() {
            return Ok(NamedSnapshotList::default());
        }
        let _guard = self.lock();
        let _file = self.acquire_lock()?;
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(NamedSnapshotList::default());
            }
            Err(error) => return Err(RecoveryError::Io(error.to_string())),
        };
        let mut list = NamedSnapshotList::default();
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let Some(conversation) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if check_name(&conversation).is_err() {
                continue;
            }
            let dir = entry.path().join("snapshots");
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            for file in files.flatten() {
                if !file.file_type().is_ok_and(|kind| kind.is_file()) {
                    continue;
                }
                let path = file.path();
                if path.extension().is_none_or(|extension| extension != "json") {
                    continue;
                }
                let Some(name) = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .map(str::to_owned)
                else {
                    continue;
                };
                let label = format!("{conversation}/{name}");
                match self.read_named(&conversation, &name) {
                    Ok(Some(state)) => list.snapshots.push(NamedSnapshot {
                        conversation: conversation.clone(),
                        name,
                        saved_at: state.saved_at,
                        lines: state.lines.len(),
                        model: state.model,
                    }),
                    Ok(None) | Err(RecoveryError::Foreign) => {}
                    Err(_) => list.unreadable.push(label),
                }
            }
        }
        list.snapshots.sort_by(|left, right| {
            right
                .saved_at
                .cmp(&left.saved_at)
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left.conversation.cmp(&right.conversation))
        });
        list.unreadable.sort();
        Ok(list)
    }

    pub fn load_named(
        &self,
        conversation: &str,
        name: &str,
    ) -> Result<Option<ChatRecoveryState>, RecoveryError> {
        check_name(conversation)?;
        check_name(name)?;
        if !self.root.exists() {
            return Ok(None);
        }
        let _guard = self.lock();
        let _file = self.acquire_lock()?;
        self.read_named(conversation, name)
    }

    /// Read one named snapshot while the caller holds the process and file locks.
    fn read_named(
        &self,
        conversation: &str,
        name: &str,
    ) -> Result<Option<ChatRecoveryState>, RecoveryError> {
        check_name(conversation)?;
        check_name(name)?;
        let path = self
            .root
            .join(conversation)
            .join("snapshots")
            .join(format!("{name}.json"));
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(RecoveryError::Io(error.to_string())),
        };
        // A named snapshot is deliberate evidence, not a candidate generation: a malformed or
        // tampered file is reported instead of disappearing as "not found".
        let envelope: Envelope = serde_json::from_slice(&bytes).map_err(|error| {
            RecoveryError::Invalid(format!("the snapshot is not readable: {error}"))
        })?;
        if checksum(&envelope.state)? != envelope.checksum {
            return Err(RecoveryError::Invalid(
                "the snapshot checksum does not match".into(),
            ));
        }
        if envelope.state.version != RECOVERY_VERSION
            || envelope.state.owner != self.owner
            || envelope.state.conversation != conversation
        {
            return Err(RecoveryError::Foreign);
        }
        Ok(Some(envelope.state))
    }

    pub fn list_named(&self, conversation: &str) -> Result<Vec<String>, RecoveryError> {
        check_name(conversation)?;
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let _guard = self.lock();
        let _file = self.acquire_lock()?;
        let dir = self.root.join(conversation).join("snapshots");
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(RecoveryError::Io(error.to_string())),
        };
        let mut names = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
                && let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
            {
                names.push(stem.to_string());
            }
        }
        names.sort();
        Ok(names)
    }

    pub fn delete_named(&self, conversation: &str, name: &str) -> Result<bool, RecoveryError> {
        check_name(conversation)?;
        check_name(name)?;
        if !self.root.exists() {
            return Ok(false);
        }
        let _guard = self.lock();
        let _file = self.acquire_lock()?;
        let path = self
            .root
            .join(conversation)
            .join("snapshots")
            .join(format!("{name}.json"));
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(RecoveryError::Io(error.to_string())),
        }
    }

    /// Write a new generation into the inactive slot, without removing the older one.
    fn stage_new_generation(
        &self,
        dir: &Path,
        state: &mut ChatRecoveryState,
    ) -> Result<(), RecoveryError> {
        let conversation = state.conversation.clone();
        let scan = self.scan(dir, &conversation)?;
        let sequence = scan
            .valid
            .iter()
            .map(|(_, state)| state.sequence)
            .max()
            .unwrap_or(0)
            + 1;
        state.version = RECOVERY_VERSION;
        state.sequence = sequence;
        state.saved_at = chrono::Utc::now().timestamp();
        // Prefer an invalid leftover over the readable slot: replacing it keeps both slots usable.
        let target = match scan.active {
            Some(index) => (index + 1) % SLOTS.len(),
            None => 0,
        };
        create_dir(dir)?;
        self.write_envelope(&dir.join(SLOTS[target]), state)?;
        Ok(())
    }

    /// Remove the generation older than `sequence`, after the new one has been read back.
    fn reclaim_older(&self, dir: &Path, sequence: u64) -> Result<(), RecoveryError> {
        let conversation = dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let scan = self.scan(dir, conversation)?;
        for (index, state) in scan.valid {
            if state.sequence < sequence {
                // A failed cleanup is not a lost record: load() reconciles it next time. The caller
                // still learns that the operation did not leave exactly one generation.
                if let Err(error) = std::fs::remove_file(dir.join(SLOTS[index])) {
                    return Err(RecoveryError::Io(format!(
                        "the older generation could not be removed: {error}"
                    )));
                }
            }
        }
        Ok(())
    }

    fn load_in(
        &self,
        dir: &Path,
        conversation: &str,
    ) -> Result<Option<ChatRecoveryState>, RecoveryError> {
        let scan = self.scan(dir, conversation)?;
        let Some((active, newest)) = scan
            .valid
            .iter()
            .max_by_key(|(_, state)| state.sequence)
            .cloned()
        else {
            // No readable state. A directory with slot files is an inconsistency; an absent one is
            // simply a conversation that has no recovery point yet.
            let any = SLOTS.iter().any(|slot| dir.join(slot).exists());
            if any {
                let mut unreadable = Vec::new();
                for slot in SLOTS {
                    let path = dir.join(slot);
                    if path.exists() {
                        unreadable.push(slot);
                    }
                }
                return Err(RecoveryError::Unrecoverable(format!(
                    "{} contains no valid generation ({})",
                    conversation,
                    unreadable.join(", ")
                )));
            }
            return Ok(None);
        };
        // Drop every other generation and invalid candidate now that the newest is proven readable.
        for (index, slot) in SLOTS.iter().enumerate() {
            if index == active {
                continue;
            }
            let path = dir.join(slot);
            if path.exists() {
                let _ = std::fs::remove_file(path);
            }
        }
        Ok(Some(newest))
    }

    /// Every readable generation in this directory, with its slot index.
    fn scan(&self, dir: &Path, conversation: &str) -> Result<Generations, RecoveryError> {
        let mut valid = Vec::new();
        for (index, slot) in SLOTS.iter().enumerate() {
            match self.read_envelope(&dir.join(slot), conversation) {
                Ok(Some(state)) => valid.push((index, state)),
                Ok(None) | Err(RecoveryError::Foreign) => {}
                Err(error) => return Err(error),
            }
        }
        let active = valid
            .iter()
            .max_by_key(|(_, state)| state.sequence)
            .map(|(index, _)| *index);
        Ok(Generations { active, valid })
    }

    fn read_envelope(
        &self,
        path: &Path,
        conversation: &str,
    ) -> Result<Option<ChatRecoveryState>, RecoveryError> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(RecoveryError::Io(error.to_string())),
        };
        let envelope: Envelope = match serde_json::from_slice(&bytes) {
            Ok(envelope) => envelope,
            Err(_) => return Ok(None),
        };
        let checksum = checksum(&envelope.state)?;
        if checksum != envelope.checksum {
            return Ok(None);
        }
        if envelope.state.version != RECOVERY_VERSION {
            return Err(RecoveryError::Foreign);
        }
        if envelope.state.owner != self.owner {
            return Err(RecoveryError::Foreign);
        }
        if envelope.state.conversation != conversation {
            return Err(RecoveryError::Foreign);
        }
        Ok(Some(envelope.state))
    }

    fn write_envelope(
        &self,
        target: &Path,
        state: &ChatRecoveryState,
    ) -> Result<(), RecoveryError> {
        #[cfg(test)]
        if self
            .fail_persist
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(RecoveryError::Io("injected write failure".into()));
        }
        let envelope = Envelope {
            checksum: checksum(state)?,
            state: state.clone(),
        };
        let body = serde_json::to_vec_pretty(&envelope)
            .map_err(|error| RecoveryError::Invalid(error.to_string()))?;
        let tmp = tempfile::NamedTempFile::new_in(
            target
                .parent()
                .ok_or_else(|| RecoveryError::Io("the record has no directory".into()))?,
        )
        .map_err(|error| RecoveryError::Io(error.to_string()))?;
        {
            use std::io::Write;
            let mut file = tmp.as_file();
            file.write_all(&body)
                .map_err(|error| RecoveryError::Io(error.to_string()))?;
        }
        tmp.as_file()
            .sync_all()
            .map_err(|error| RecoveryError::Io(error.to_string()))?;
        tmp.persist(target)
            .map_err(|error| RecoveryError::Io(error.to_string()))?;
        // Read back through the same path a later load uses, so a checksum or identity mistake is
        // caught while the caller still has the previous generation.
        let read_back = self
            .read_envelope(target, &state.conversation)?
            .ok_or_else(|| {
                RecoveryError::Invalid("the written generation is not readable".into())
            })?;
        if read_back.sequence != state.sequence {
            return Err(RecoveryError::Invalid(
                "the written generation has another sequence".into(),
            ));
        }
        Ok(())
    }

    /// Open the operation lock, creating the root for a write.
    ///
    /// A competing process is waited for briefly; a long-held lock is reported as [`RecoveryError::Busy`]
    /// rather than silently proceeding without serialization.
    fn acquire_lock(&self) -> Result<StoreLock, RecoveryError> {
        create_dir(&self.root)?;
        let path = self.root.join(".lock");
        for _ in 0..200 {
            match self.try_lock(&path) {
                Ok(Some(lock)) => return Ok(lock),
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                Err(error) => return Err(RecoveryError::Io(error.to_string())),
            }
        }
        Err(RecoveryError::Busy)
    }

    #[cfg(unix)]
    fn try_lock(&self, path: &Path) -> std::io::Result<Option<StoreLock>> {
        use std::os::unix::io::AsRawFd;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            return Ok(Some(StoreLock { _file: file }));
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
            Ok(None)
        } else {
            Err(error)
        }
    }

    #[cfg(windows)]
    fn try_lock(&self, path: &Path) -> std::io::Result<Option<StoreLock>> {
        use std::os::windows::fs::OpenOptionsExt;
        // A sharing violation means another handle owns the lock.
        const ERROR_SHARING_VIOLATION: i32 = 32;
        match std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .share_mode(0)
            .open(path)
        {
            Ok(file) => Ok(Some(StoreLock { _file: file })),
            Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => Ok(None),
            Err(error) => Err(error),
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn try_lock(&self, path: &Path) -> std::io::Result<Option<StoreLock>> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        Ok(Some(StoreLock { _file: file }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.writer
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    #[cfg(test)]
    fn fail_next_write(&self) {
        self.fail_persist
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Stage a new generation without reclaiming the old one, modelling a crash between the two
    /// boundaries. Test-only: production commit always calls [`Self::save`].
    #[cfg(test)]
    fn stage_without_reclaim(
        &self,
        conversation: &str,
        mut state: ChatRecoveryState,
    ) -> ChatRecoveryState {
        let dir = self.root.join(conversation);
        state.owner = self.owner.clone();
        self.stage_new_generation(&dir, &mut state)
            .expect("the test staging write succeeds");
        state
    }
}

/// True when the conversation holds at least one named snapshot.
fn has_named_snapshots(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir.join("snapshots")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_type().is_ok_and(|kind| kind.is_file())
            && entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "json")
    })
}

/// A stable, non-identifying owner id for a profile directory.
fn profile_owner(root: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"rcommander-chat-recovery-owner-v1\0");
    hasher.update(root.to_string_lossy().as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    format!("profile-{}", &digest[..16])
}

fn checksum(state: &ChatRecoveryState) -> Result<String, RecoveryError> {
    let body =
        serde_json::to_vec(state).map_err(|error| RecoveryError::Invalid(error.to_string()))?;
    let mut hasher = Sha256::new();
    hasher.update(b"rcommander-chat-recovery-v1\0");
    hasher.update(&body);
    Ok(format!("{:x}", hasher.finalize()))
}

fn check_name(name: &str) -> Result<(), RecoveryError> {
    if name.is_empty()
        || name.len() > MAX_NAME_BYTES
        || name.trim() != name
        || name == "."
        || name == ".."
        || name.ends_with('.')
    {
        return Err(RecoveryError::InvalidName(name.to_string()));
    }
    // A name is one portable path component: no separators, no characters Windows refuses, and no
    // control characters. Unicode letters and spaces are allowed so an owner can name a snapshot in
    // their own language.
    if name.chars().any(|character| {
        character.is_control()
            || matches!(
                character,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            )
    }) {
        return Err(RecoveryError::InvalidName(name.to_string()));
    }
    let stem = name.split('.').next().unwrap_or(name);
    if is_reserved_windows_name(stem) {
        return Err(RecoveryError::InvalidName(name.to_string()));
    }
    Ok(())
}

/// Names Windows refuses as devices, with or without an extension.
fn is_reserved_windows_name(stem: &str) -> bool {
    let stem = stem.trim().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|number| number.len() == 1 && matches!(number.as_bytes()[0], b'1'..=b'9'))
}

fn create_dir(path: &Path) -> Result<(), RecoveryError> {
    std::fs::create_dir_all(path).map_err(|error| RecoveryError::Io(error.to_string()))
}

#[cfg(test)]
mod tests;
