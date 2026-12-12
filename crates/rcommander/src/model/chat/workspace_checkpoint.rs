//! Durable payload for the progressive workspace analysis. The file contains
//! confirmed evidence and task scope. Provider credentials and grants stay with their owners.

#[cfg(test)]
mod tests;

use super::{AnalysisUnit, Model, Pin, ProgressiveSession};
use rc_core::checksum::{Algorithm, hash_bytes};
use rc_core::original_text::TextTarget;
use rc_core::policy::Policy;
use rc_core::staged_output::{Directory, join_within};
use rc_core::workload::{contains_secret, scrub};
use rc_core::workspace::Workspace;
use rc_runtime::analysis_sources::SourceUnit;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const BYTE_VERSION: u32 = 1;
const DOCUMENT_VERSION: u32 = 2;
const MAX_RECORD_BYTES: u64 = 128 * 1024 * 1024;
const DIRECTORY: &str = "workspace-analysis";

pub(super) fn supported() -> bool {
    cfg!(any(target_os = "linux", windows))
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    Running,
    Paused,
    Interrupted,
    Complete,
}

#[derive(Serialize, Deserialize)]
struct Finding {
    start: u64,
    end: u64,
    text: String,
    model: String,
}

#[derive(Serialize, Deserialize)]
struct Source {
    relative: String,
    /// Size and fingerprint identify the original bytes. Coverage is measured separately.
    size: u64,
    fingerprint: String,
    #[serde(default, skip_serializing_if = "Measure::is_bytes")]
    measure: Measure,
    encoding: Option<String>,
    changed: bool,
    findings: Vec<Finding>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Measure {
    #[default]
    Bytes,
    Document {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<DocumentLayout>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct DocumentLayout {
    unit: SourceUnit,
    total: u32,
}

impl Measure {
    fn is_bytes(&self) -> bool {
        matches!(self, Self::Bytes)
    }

    fn coverage(self, size: u64) -> Option<(SourceUnit, u64)> {
        match self {
            Self::Bytes => Some((SourceUnit::Bytes, size)),
            Self::Document { layout } => {
                layout.map(|layout| (layout.unit, u64::from(layout.total)))
            }
        }
    }
}

impl Source {
    fn confirmed(&self) -> u64 {
        self.findings.last().map_or(0, |range| range.end)
    }

    fn complete(&self) -> bool {
        !self.changed
            && !self.findings.is_empty()
            && self
                .measure
                .coverage(self.size)
                .is_some_and(|(_, total)| self.confirmed() == total)
    }

    fn valid_span(&self, start: u64, end: u64) -> bool {
        self.measure
            .coverage(self.size)
            .is_some_and(|(unit, total)| {
                end <= total
                    && (end > start || (unit == SourceUnit::Bytes && start == 0 && total == 0))
            })
    }

    fn valid(&self) -> bool {
        if self.fingerprint.len() != 64 || !self.fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return false;
        }
        if let Measure::Document { layout } = self.measure
            && (self.encoding.is_some()
                || layout
                    .is_some_and(|layout| layout.unit == SourceUnit::Bytes || layout.total == 0))
        {
            return false;
        }
        let mut next = 0;
        for (index, range) in self.findings.iter().enumerate() {
            if range.start != next
                || !self.valid_span(range.start, range.end)
                || (range.end == 0 && index != 0)
                || range.text.is_empty()
                || range.text.len() > 3 * 4096
            {
                return false;
            }
            next = range.end;
        }
        !self.changed || self.findings.is_empty()
    }

    /// The journal stores half-open spans. A document label uses its 1-based inclusive positions.
    fn document_range_label(&self, model: &Model, start: u64, end: u64) -> Option<String> {
        let Measure::Document {
            layout: Some(layout),
        } = self.measure
        else {
            return None;
        };
        let first = u32::try_from(start).ok()?.checked_add(1)?;
        Some(model.range_unit_label(layout.unit, first, u32::try_from(end).ok()?))
    }
}

#[derive(Serialize, Deserialize)]
struct PendingRange {
    source: usize,
    start: u64,
    end: u64,
}

#[derive(Serialize, Deserialize)]
struct RemoteSelection {
    model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding: Option<Pin>,
}

impl RemoteSelection {
    fn for_pass(pass: &ProgressiveSession) -> Option<Self> {
        let run = pass.remote.as_ref()?;
        Some(Self {
            model_id: run
                .target
                .resolved
                .as_ref()
                .map(|model| model.model_id.clone()),
            binding: run.composer_binding(),
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    workspace_id: String,
    manifest: String,
    objective: String,
    #[serde(default)]
    edits: bool,
    system: String,
    last_model: String,
    cursor: usize,
    output_tokens: Option<u64>,
    state: State,
    sources: Vec<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<PendingRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote: Option<RemoteSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local_binding: Option<Pin>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn workspace_id(workspace: &Workspace) -> Result<&str, String> {
    workspace
        .directory
        .file_name()
        .and_then(|part| part.to_str())
        .filter(|id| valid_id(id))
        .ok_or_else(|| "Invalid workspace identity.".to_owned())
}

/// A workspace name with one separator, for comparing a record with a manifest.
fn portable(name: &str) -> String {
    name.replace('\\', "/")
}

fn manifest_digest(workspace: &Workspace) -> Result<String, String> {
    let manifest = serde_json::to_vec(workspace).map_err(|error| error.to_string())?;
    Ok(hash_bytes(&manifest, Algorithm::Sha256))
}

fn regular_entry(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(invalid("A linked checkpoint entry is not allowed."));
                }
            }
            if meta.is_file() {
                Ok(true)
            } else {
                Err(invalid("The checkpoint entry must be a regular file."))
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

struct Store {
    directory: Directory,
    name: String,
    // OS locks are released on process exit, including a crash. Keep a stable
    // lock entry while publishing or discarding a checkpoint.
    lock: File,
}

impl Store {
    fn open(profile: &Path, id: &str) -> io::Result<Self> {
        if !valid_id(id) {
            return Err(invalid("Invalid workspace identity."));
        }
        let folder = profile.join(DIRECTORY);
        let mut create = std::fs::DirBuilder::new();
        create.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            create.mode(0o700);
        }
        create.create(&folder)?;
        let directory = Directory::open(&folder)?;
        let lock_path = join_within(&folder, &format!("{id}.lock"))?;
        regular_entry(&lock_path)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        lock.try_lock().map_err(io::Error::other)?;
        Ok(Self {
            directory,
            name: format!("{id}.json"),
            lock,
        })
    }

    fn path(&self) -> PathBuf {
        self.directory.path().join(&self.name)
    }

    fn save(&self, record: &Record) -> io::Result<()> {
        let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(invalid(
                "The workspace checkpoint has reached its storage limit.",
            ));
        }
        let previous = regular_entry(&self.path())?;
        {
            let mut stage = self.directory.stage()?;
            stage.file().write_all(&bytes)?;
            stage.file().sync_all()?;
            self.directory.commit(&mut stage, &self.name, previous)?;
            // The staged handle is closed here, deliberately: the commit publishes the staged file
            // under the record's name, and Windows refuses to open a name while a handle to that
            // file is still open without delete sharing (`ERROR_SHARING_VIOLATION`, os error 32).
            // The verification below therefore reads the record only after the stage is gone.
        }
        if read_bytes(&self.path())? != bytes {
            return Err(invalid("The workspace checkpoint could not be verified."));
        }
        Ok(())
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        // A child process can briefly inherit the handle before exec. Release
        // the lock at the end of the store's lifetime even if a duplicate is open.
        let _ = self.lock.unlock();
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn checkpoint_lock_is_released_when_the_store_drops_with_a_duplicate_handle() {
    let profile = tempfile::tempdir().unwrap();
    let id = "workspace";
    let store = Store::open(profile.path(), id).unwrap();
    // A concurrent fork can retain this open file description until exec.
    let inherited = store.lock.try_clone().unwrap();
    assert!(Store::open(profile.path(), id).is_err());
    drop(store);
    let reopened = Store::open(profile.path(), id);
    drop(inherited);
    assert!(reopened.is_ok(), "dropping the store must release the lock");
}

fn read_bytes(path: &Path) -> io::Result<Vec<u8>> {
    if !regular_entry(path)? {
        return Err(io::ErrorKind::NotFound.into());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(invalid(
            "The workspace checkpoint exceeds its storage limit.",
        ));
    }
    Ok(bytes)
}

/// Walk the store's own steps and report the first failure of each.
///
/// This exists because the checkpoint path is the one part of the analysis that touches the
/// filesystem in a platform-specific way, and a failing test only ever says "could not be saved".
/// The steps are the real calls, in the real order, with their own error text kept.
#[cfg(test)]
pub(super) fn probe(profile: &Path, id: &str) -> Vec<(&'static str, Result<(), String>)> {
    let mut steps: Vec<(&'static str, Result<(), String>)> = Vec::new();
    let folder = profile.join(DIRECTORY);
    let mut create = std::fs::DirBuilder::new();
    create.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        create.mode(0o700);
    }
    steps.push((
        "create the store directory",
        create.create(&folder).map_err(|error| error.to_string()),
    ));
    let opened = Directory::open(&folder).map_err(|error| error.to_string());
    let lock_name = format!("{id}.lock");
    steps.push((
        "join_within for the lock name",
        join_within(&folder, &lock_name)
            .map(|_| ())
            .map_err(|error| error.to_string()),
    ));
    steps.push((
        "guarded directory open",
        opened.as_ref().map(|_| ()).map_err(|error| error.clone()),
    ));
    let lock_path = folder.join(&lock_name);
    steps.push((
        "regular_entry for the lock",
        regular_entry(&lock_path)
            .map(|_| ())
            .map_err(|error| error.to_string()),
    ));
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| error.to_string());
    steps.push((
        "open the lock file",
        lock.as_ref().map(|_| ()).map_err(|error| error.clone()),
    ));
    if let Ok(lock) = &lock {
        steps.push((
            "try_lock the store",
            lock.try_lock().map_err(|error| error.to_string()),
        ));
    }
    if let Ok(directory) = &opened {
        let bytes = b"{\"probe\":true}".to_vec();
        let staged = directory.stage().map_err(|error| error.to_string());
        if let Ok(mut stage) = staged {
            let written = stage
                .file()
                .write_all(&bytes)
                .and_then(|()| stage.file().sync_all())
                .map_err(|error| error.to_string());
            steps.push(("stage and flush the record", written));
            let target = format!("{id}.json");
            let committed = directory
                .commit(&mut stage, &target, false)
                .map_err(|error| error.to_string());
            steps.push(("commit the record", committed));
            // Drop the staged handle before reading, exactly as `Store::save` does.
            drop(stage);
            steps.push((
                "read the record back",
                std::fs::read(folder.join(&target))
                    .map(|read| {
                        assert_eq!(read, bytes, "the record round-trips");
                    })
                    .map_err(|error| error.to_string()),
            ));
        } else if let Err(error) = staged {
            steps.push(("stage and flush the record", Err(error)));
        }
    }
    steps
}

pub(super) struct LiveCheckpoint {
    store: Arc<Store>,
    record: Record,
}

/// One confirmed finding: the bytes it was made from and the answer about them.
pub(super) struct ConfirmedRange {
    pub span: rc_runtime::workspace_synthesis::RangeSpan,
    pub report: String,
}

impl LiveCheckpoint {
    pub(super) fn remote_selection(&self) -> Option<Option<&str>> {
        Some(self.record.remote.as_ref()?.model_id.as_deref())
    }

    pub(super) fn remote_binding(&self) -> Option<&Pin> {
        self.record.remote.as_ref()?.binding.as_ref()
    }

    pub(super) fn matches_versions(&self, digests: &[String]) -> bool {
        self.record.sources.len() == digests.len()
            && self
                .record
                .sources
                .iter()
                .zip(digests)
                .all(|(source, digest)| !source.changed && &source.fingerprint == digest)
    }

    pub(super) fn verify_document_sources(
        &self,
        progress: &ProgressiveSession,
        policy: &Policy,
        now: i64,
    ) -> Result<(), (String, String)> {
        let sources = &self.record.sources;
        if progress.sources.len() != sources.len() {
            return Err((
                String::new(),
                "The saved workspace source set changed.".into(),
            ));
        }
        for (source, saved) in progress.sources.iter().zip(sources) {
            if source.findings.is_empty() {
                continue;
            }
            let (digest, prefix) = source
                .target
                .checkpoint_identity(policy, now, saved.confirmed())
                .map_err(|error| (source.name.clone(), error))?;
            if saved.changed
                || saved.relative != source.name
                || digest != saved.fingerprint
                || source
                    .byte_checkpoint()
                    .map(|checkpoint| checkpoint.fingerprint())
                    != Some(&prefix)
            {
                return Err((source.name.clone(), rc_core::content_identity::changed()));
            }
        }
        Ok(())
    }

    pub(super) fn document_ranges(&self) -> Vec<Vec<rc_runtime::workspace_synthesis::RangeSpan>> {
        self.findings()
            .into_iter()
            .map(|source| source.into_iter().map(|finding| finding.span).collect())
            .collect()
    }

    /// True when this record is about the copies of `workspace`, in the same order.
    ///
    /// The findings are only meaningful for the copies they were made from: a record that names
    /// other files must not be used to edit these ones, even when the counts happen to match.
    pub(super) fn describes(&self, workspace: &Workspace) -> bool {
        self.mismatch(workspace).is_none()
    }

    /// What does not match between this record and `workspace`, for the refusal message.
    pub(super) fn mismatch(&self, workspace: &Workspace) -> Option<String> {
        if workspace_id(workspace).as_deref().ok() != Some(self.record.workspace_id.as_str()) {
            return Some("The analysis belongs to a different workspace.".into());
        }
        if self.record.sources.len() != workspace.files.len() {
            return Some(format!(
                "the analysis knows {} copies, the workspace has {}",
                self.record.sources.len(),
                workspace.files.len()
            ));
        }
        self.record
            .sources
            .iter()
            .zip(&workspace.files)
            .find_map(|(source, file)| {
                // Compare portably: an older record may hold a Windows-formatted name, and that
                // is a spelling difference, not a different file.
                if portable(&source.relative) != portable(&file.relative) {
                    Some(format!(
                        "the analysis names {:?}, the workspace names {:?}",
                        source.relative, file.relative
                    ))
                } else {
                    None
                }
            })
    }

    /// What was confirmed, per source, with the byte span each finding covers.
    ///
    /// The span and the text travel together: a caller that pairs one source's range with
    /// another source's answer would assemble an edit against the wrong bytes.
    pub(super) fn findings(&self) -> Vec<Vec<ConfirmedRange>> {
        self.record
            .sources
            .iter()
            .map(|source| {
                source
                    .findings
                    .iter()
                    .map(|finding| ConfirmedRange {
                        span: rc_runtime::workspace_synthesis::RangeSpan {
                            start: finding.start,
                            end: finding.end,
                        },
                        report: finding.text.clone(),
                    })
                    .collect()
            })
            .collect()
    }

    fn begin(
        profile: &Path,
        workspace: &Workspace,
        progress: &ProgressiveSession,
        policy: &Policy,
        system: &str,
        model: &str,
        previous: Option<&Self>,
    ) -> Result<Self, String> {
        if contains_secret(&progress.objective) || contains_secret(system) {
            return Err(
                "Remove credentials from the task or instructions before saving analysis.".into(),
            );
        }
        let id = workspace_id(workspace)?;
        let store = match previous {
            Some(previous) if previous.record.workspace_id == id => previous.store.clone(),
            _ => Arc::new(Store::open(profile, id).map_err(|error| error.to_string())?),
        };
        let now = chrono::Utc::now().timestamp();
        let sources = progress
            .sources
            .iter()
            .map(|source| {
                let (fingerprint, _) = source.target.checkpoint_identity(policy, now, 0)?;
                Ok(Source {
                    relative: source.name.clone(),
                    size: source.target.total_bytes(),
                    fingerprint,
                    measure: Measure::Bytes,
                    encoding: None,
                    changed: false,
                    findings: Vec::new(),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        if sources.len() != workspace.files.len() {
            return Err("The workspace analysis must account for every selected copy.".into());
        }
        let record = Record {
            version: BYTE_VERSION,
            workspace_id: id.into(),
            manifest: manifest_digest(workspace)?,
            objective: progress.objective.clone(),
            edits: progress.edits,
            system: system.to_owned(),
            last_model: scrub(model).0,
            cursor: 0,
            output_tokens: None,
            state: State::Running,
            sources,
            pending: None,
            remote: RemoteSelection::for_pass(progress),
            local_binding: None,
        };
        let checkpoint = Self { store, record };
        checkpoint.check_remote_versions(progress)?;
        checkpoint.save()?;
        Ok(checkpoint)
    }

    fn save(&self) -> Result<(), String> {
        self.store
            .save(&self.record)
            .map_err(|error| error.to_string())
    }

    fn check_remote_versions(&self, pass: &ProgressiveSession) -> Result<(), String> {
        if let Some(versions) = pass
            .remote
            .as_ref()
            .and_then(|run| run.workspace_versions.as_ref())
            && (versions.len() != self.record.sources.len()
                || self
                    .record
                    .sources
                    .iter()
                    .zip(versions)
                    .any(|(source, version)| {
                        source.changed || source.fingerprint != version.digest
                    }))
        {
            return Err("The workspace copies changed after disclosure was reviewed.".into());
        }
        Ok(())
    }

    fn resume(&mut self, pass: &ProgressiveSession) -> Result<(), String> {
        self.check_remote_versions(pass)?;
        let previous = std::mem::replace(&mut self.record.remote, RemoteSelection::for_pass(pass));
        if let Err(error) = self.set_state(State::Running) {
            self.record.remote = previous;
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn set_state(&mut self, state: State) -> Result<(), String> {
        let previous = self.record.state;
        let complete = self.record.sources.iter().all(Source::complete);
        self.record.state = if complete { State::Complete } else { state };
        if let Err(error) = self.save() {
            self.record.state = previous;
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn begin_range(&mut self, index: usize, start: u64, end: u64) -> Result<(), String> {
        let source = self
            .record
            .sources
            .get(index)
            .ok_or("Unknown workspace source.")?;
        if source.changed
            || source.complete()
            || start != source.confirmed()
            || end > source.size
            || (source.size != 0 && end <= start)
        {
            return Err("The requested range does not match the saved workspace analysis.".into());
        }
        let previous = self.record.pending.replace(PendingRange {
            source: index,
            start,
            end,
        });
        if let Err(error) = self.save() {
            self.record.pending = previous;
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn confirm(
        &mut self,
        source_index: usize,
        target: &TextTarget,
        end: u64,
        report: &str,
        model: &str,
        output_tokens: u64,
    ) -> Result<(), String> {
        let count = self.record.sources.len();
        let source = self
            .record
            .sources
            .get_mut(source_index)
            .ok_or("Unknown workspace source.")?;
        let text = scrub(report).0;
        let start = source.confirmed();
        if source.changed
            || end > source.size
            || (source.size != 0 && end <= start)
            || text.is_empty()
            || (source.size == 0 && !source.findings.is_empty())
            || !self.record.pending.as_ref().is_some_and(|pending| {
                pending.source == source_index && pending.start == start && pending.end == end
            })
        {
            return Err("Workspace findings do not match the confirmed byte range.".into());
        }
        let model = scrub(model).0;
        let old_model = std::mem::replace(&mut self.record.last_model, model.clone());
        let old_cursor = std::mem::replace(&mut self.record.cursor, (source_index + 1) % count);
        let old_output = self.record.output_tokens.replace(output_tokens);
        let pending = self.record.pending.take();
        let old_encoding = std::mem::replace(
            &mut source.encoding,
            target.detected_encoding().map(str::to_owned),
        );
        source.findings.push(Finding {
            start,
            end,
            text,
            model,
        });
        if let Err(error) = self.save() {
            let source = &mut self.record.sources[source_index];
            source.findings.pop();
            source.encoding = old_encoding;
            self.record.last_model = old_model;
            self.record.cursor = old_cursor;
            self.record.output_tokens = old_output;
            self.record.pending = pending;
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn invalidate(&mut self, source_index: usize) -> Result<(), String> {
        let source = self
            .record
            .sources
            .get_mut(source_index)
            .ok_or("Unknown workspace source.")?;
        let old = std::mem::take(&mut source.findings);
        source.changed = true;
        let pending = if self
            .record
            .pending
            .as_ref()
            .is_some_and(|range| range.source == source_index)
        {
            self.record.pending.take()
        } else {
            None
        };
        if let Err(error) = self.save() {
            let source = &mut self.record.sources[source_index];
            source.findings = old;
            source.changed = false;
            if pending.is_some() {
                self.record.pending = pending;
            }
            return Err(error);
        }
        Ok(())
    }
}

impl Model {
    pub(crate) fn workspace_recovery_supported(&self) -> bool {
        supported()
    }

    pub(super) fn workspace_checkpoint_error(&self, reason: &str) -> String {
        let message = self.tf("workspace.checkpoint.error", &[("reason", reason)]);
        // The reason is the useful half of this sentence: it names the file, the path or the
        // platform refusal. A pack (or a test build) that drops the placeholder must not turn a
        // diagnosis into "something went wrong", so the reason is appended when it is missing.
        if reason.is_empty() || message.contains(reason) {
            message
        } else {
            format!("{message}: {reason}")
        }
    }

    pub(crate) fn workspace_pending_range_notice(&self) -> Option<String> {
        self.pending_range_notice(&self.chat_session.workspace_checkpoint.as_ref()?.record)
    }

    fn pending_range_notice(&self, record: &Record) -> Option<String> {
        let pending = record.pending.as_ref()?;
        let source = &record.sources[pending.source];
        if let Some(range) = source.document_range_label(self, pending.start, pending.end) {
            return Some(self.tf(
                "workspace.checkpoint.uncertain_document",
                &[("source", &source.relative), ("range", &range)],
            ));
        }
        Some(self.tf(
            "workspace.checkpoint.uncertain",
            &[
                ("source", &source.relative),
                ("start", &pending.start.to_string()),
                ("end", &pending.end.to_string()),
            ],
        ))
    }

    pub(super) fn confirm_workspace_range(
        &mut self,
        source_id: rc_runtime::analysis_sources::SourceId,
        index: usize,
        end: u64,
        report: &str,
        model: &str,
        output_tokens: u64,
    ) -> Result<(), String> {
        let progress = self
            .chat_session
            .progressive
            .as_ref()
            .ok_or("Workspace analysis is unavailable.")?;
        let index = index
            .checked_sub(1)
            .ok_or("Invalid workspace source order.")?;
        let source = progress
            .sources
            .get(index)
            .filter(|source| source.id == source_id)
            .ok_or("Unknown workspace source.")?;
        self.chat_session
            .workspace_checkpoint
            .as_mut()
            .ok_or("The saved workspace analysis is unavailable.")?
            .confirm(index, &source.target, end, report, model, output_tokens)
    }

    pub(super) fn set_workspace_checkpoint_idle(&mut self, state: State) -> Option<String> {
        let checkpoint = self.chat_session.workspace_checkpoint.as_mut()?;
        if checkpoint.record.state != State::Running {
            return None;
        }
        let error = checkpoint.set_state(state).err()?;
        Some(self.workspace_checkpoint_error(&error))
    }

    pub(super) fn finish_workspace_checkpoint(&mut self, state: State) {
        if let Some(message) = self.set_workspace_checkpoint_idle(state) {
            self.report_error(message);
        }
    }

    pub(super) fn record_workspace_binding(&mut self, pin: &Pin) -> Result<(), String> {
        let Some(checkpoint) = self.chat_session.workspace_checkpoint.as_mut() else {
            return Ok(());
        };
        if checkpoint.record.local_binding.as_ref() == Some(pin) {
            return Ok(());
        }
        let previous = checkpoint.record.local_binding.replace(pin.clone());
        if let Err(error) = checkpoint.save() {
            checkpoint.record.local_binding = previous;
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn begin_workspace_checkpoint(
        &mut self,
        pass: &mut ProgressiveSession,
        continuing: bool,
        model: &str,
    ) -> Result<(), String> {
        let Some(workspace) = &pass.workspace else {
            return Ok(());
        };
        if continuing {
            let checkpoint = self
                .chat_session
                .workspace_checkpoint
                .as_mut()
                .ok_or("The saved workspace analysis is unavailable.")?;
            if manifest_digest(workspace)? != checkpoint.record.manifest
                || pass.sources.iter().map(|source| &source.name).ne(checkpoint
                    .record
                    .sources
                    .iter()
                    .map(|source| &source.relative))
            {
                return Err("The workspace manifest changed.".into());
            }
            checkpoint.resume(pass)?;
            pass.resume_fingerprints = Some(
                checkpoint
                    .record
                    .sources
                    .iter()
                    .map(|source| source.fingerprint.clone())
                    .collect(),
            );
            return Ok(());
        }
        let policy = self.workspace_text_policy(workspace, chrono::Utc::now().timestamp())?;
        let profile = self.config_dir();
        let instructions = if pass.remote.is_some() {
            ""
        } else {
            &self.chat_session.system
        };
        let checkpoint = LiveCheckpoint::begin(
            &profile,
            workspace,
            pass,
            &policy,
            instructions,
            model,
            self.chat_session.workspace_checkpoint.as_ref(),
        )?;
        self.chat_session.workspace_checkpoint = Some(checkpoint);
        Ok(())
    }
}

impl Record {
    fn load(path: &Path, id: &str) -> io::Result<Self> {
        let record: Self = serde_json::from_slice(&read_bytes(path)?).map_err(io::Error::other)?;
        if !matches!(record.version, BYTE_VERSION | DOCUMENT_VERSION) {
            return Err(invalid("Unsupported workspace checkpoint version."));
        }
        if record.workspace_id != id
            || record.objective.trim().is_empty()
            || contains_secret(&record.objective)
            || contains_secret(&record.system)
            || record.sources.is_empty()
            || record.cursor >= record.sources.len()
            || !record.sources.iter().all(Source::valid)
            || (record.version == BYTE_VERSION
                && record
                    .sources
                    .iter()
                    .any(|source| !source.measure.is_bytes()))
            || (record.state == State::Complete && !record.sources.iter().all(Source::complete))
            || record.pending.as_ref().is_some_and(|range| {
                !record.sources.get(range.source).is_some_and(|source| {
                    !source.changed
                        && !source.complete()
                        && range.start == source.confirmed()
                        && source.valid_span(range.start, range.end)
                })
            })
        {
            return Err(invalid("The workspace checkpoint is inconsistent."));
        }
        Ok(record)
    }

    fn progress(&self) -> (AnalysisUnit, u64, u64) {
        let shared = self
            .sources
            .first()
            .and_then(|source| source.measure.coverage(source.size))
            .map(|(unit, _)| unit);
        if let Some(unit) = shared {
            let counts =
                self.sources
                    .iter()
                    .try_fold((0u64, 0u64), |(confirmed, total), source| {
                        let (source_unit, limit) = source.measure.coverage(source.size)?;
                        (source_unit == unit).then(|| {
                            (
                                confirmed.saturating_add(source.confirmed()),
                                total.saturating_add(limit),
                            )
                        })
                    });
            if let Some((confirmed, total)) = counts {
                return (unit.into(), confirmed, total);
            }
        }
        (
            AnalysisUnit::Sources,
            self.sources
                .iter()
                .filter(|source| source.complete())
                .count() as u64,
            self.sources.len() as u64,
        )
    }
}

/// A summary for the recovery picker. It is historical until a resume revalidates the copies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceRecoveryInfo {
    pub id: String,
    pub objective: String,
    pub confirmed: u64,
    pub total: u64,
    pub unit: AnalysisUnit,
    pub state_key: &'static str,
    pub error: Option<String>,
    pub pending_notice: Option<String>,
}

impl Model {
    pub(crate) fn workspace_recoveries(&self) -> Result<Vec<WorkspaceRecoveryInfo>, String> {
        let folder = self.config_dir().join(DIRECTORY);
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(self.workspace_checkpoint_error(&error.to_string())),
        };
        let _directory = Directory::open(&folder)
            .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?;
        let mut records = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?
                .path();
            if path.extension().and_then(|part| part.to_str()) != Some("json") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|part| part.to_str())
                .filter(|id| valid_id(id))
            else {
                continue;
            };
            records.push(match Record::load(&path, id) {
                Ok(record) => {
                    let (unit, confirmed, total) = record.progress();
                    WorkspaceRecoveryInfo {
                        id: id.into(),
                        pending_notice: self.pending_range_notice(&record),
                        objective: record.objective,
                        confirmed,
                        total,
                        unit,
                        state_key: match record.state {
                            State::Paused => "workspace.checkpoint.paused",
                            State::Running | State::Interrupted => {
                                "workspace.checkpoint.interrupted"
                            }
                            State::Complete => "workspace.checkpoint.complete",
                        },
                        error: None,
                    }
                }
                Err(error) => WorkspaceRecoveryInfo {
                    id: id.into(),
                    objective: id.into(),
                    confirmed: 0,
                    total: 0,
                    unit: AnalysisUnit::Sources,
                    state_key: "workspace.checkpoint.error",
                    error: Some(error.to_string()),
                    pending_notice: None,
                },
            });
        }
        records.sort_by(|left, right| right.id.cmp(&left.id));
        Ok(records)
    }

    pub(crate) fn inspect_workspace_checkpoint(&self, id: &str) -> Result<String, String> {
        if !valid_id(id) {
            return Err(self.workspace_checkpoint_error("Invalid workspace identity."));
        }
        let folder = self.config_dir().join(DIRECTORY);
        let _directory = Directory::open(&folder)
            .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?;
        let record = Record::load(&folder.join(format!("{id}.json")), id)
            .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?;
        let pending = self.pending_range_notice(&record);
        let mut lines = vec![record.objective, self.t("workspace.checkpoint.historical")];
        lines.extend(pending);
        if !record.last_model.is_empty() {
            lines.push(self.tf(
                "workspace.checkpoint.model",
                &[("model", &record.last_model)],
            ));
        }
        for source in record.sources {
            let coverage = match source.measure.coverage(source.size) {
                Some((unit, total)) => self.tf(
                    AnalysisUnit::from(unit).detail_key(source.complete()),
                    &[
                        ("processed", &source.confirmed().to_string()),
                        ("total", &total.to_string()),
                    ],
                ),
                None => self.t("ai.chat.analysis_starting"),
            };
            lines.push(format!("{}\n{}", source.relative, coverage));
            for finding in &source.findings {
                let range = source
                    .document_range_label(self, finding.start, finding.end)
                    .unwrap_or_else(|| {
                        self.tf(
                            "workspace.read_range",
                            &[
                                ("start", &finding.start.to_string()),
                                ("end", &finding.end.to_string()),
                            ],
                        )
                    });
                lines.push(format!("{range}\n{}", finding.text));
            }
        }
        Ok(lines.join("\n\n"))
    }

    pub(crate) fn discard_workspace_checkpoint(&mut self, id: &str) -> Result<(), String> {
        let store = Store::open(&self.config_dir(), id)
            .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?;
        store
            .directory
            .recheck()
            .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?;
        std::fs::remove_file(store.path())
            .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?;
        rc_core::staged_output::sync_directory(store.directory.path());
        Ok(())
    }

    pub(crate) fn recover_workspace_analysis(
        &mut self,
        id: &str,
        restart: bool,
    ) -> super::CommandOutcome {
        let result = self.restore_workspace_analysis(id, restart);
        if let Err(reason) = result {
            let message = self.workspace_checkpoint_error(&reason);
            self.report_error(&message);
            return super::CommandOutcome::Failed(message);
        }
        self.chat_continue_original()
    }

    fn restore_workspace_analysis(&mut self, id: &str, restart: bool) -> Result<(), String> {
        use rc_runtime::analysis_sources::{AnalysisSourceSet, SourceLimits};
        use rc_runtime::original_analysis::AnalysisCheckpoint;
        if self.has_workspace() || self.chat_is_running() || self.chat_document_is_composing() {
            return Err(self.t("workspace.busy"));
        }
        let profile = self.config_dir();
        let store = Store::open(&profile, id).map_err(|error| error.to_string())?;
        let mut record = Record::load(&store.path(), id).map_err(|error| error.to_string())?;
        if record
            .sources
            .iter()
            .any(|source| !source.measure.is_bytes())
        {
            return Err(self.t(super::progressive::WORKSPACE_DOCUMENT.key));
        }
        let directory = profile.join("agent-workspaces").join(id);
        let _directory = Directory::open(&directory).map_err(|error| error.to_string())?;
        if !regular_entry(&directory.join("workspace.toml")).map_err(|error| error.to_string())? {
            return Err("Workspace manifest is missing.".into());
        }
        let workspace = Workspace::load(&directory).map_err(|error| error.to_string())?;
        if workspace.directory != directory || manifest_digest(&workspace)? != record.manifest {
            return Err("The workspace manifest changed.".into());
        }

        let now = chrono::Utc::now().timestamp();
        let policy = self.workspace_text_policy(&workspace, now)?;
        let targets = workspace
            .files
            .iter()
            .map(|file| TextTarget::capture(&file.copy, &policy, now))
            .collect::<Result<Vec<_>, _>>()?;
        let mut sources = AnalysisSourceSet::new(SourceLimits {
            max_sources: workspace.files.len(),
            max_total_bytes: u64::MAX,
        });
        sources.add(targets);
        let mut progress = ProgressiveSession::new(
            sources.snapshot(),
            record.objective.clone(),
            self.chat_session.next_seq,
            None,
            Some(workspace.clone()),
            &policy,
            now,
        )?;
        progress.edits = record.edits;
        progress.pin.clone_from(&record.local_binding);
        progress.local_only = record.remote.is_none();
        if progress.sources.len() != record.sources.len() {
            return Err("The saved source set does not match the workspace.".into());
        }
        let pending_source = record.pending.as_ref().map(|range| range.source);
        for (index, (source, saved)) in progress
            .sources
            .iter_mut()
            .zip(&mut record.sources)
            .enumerate()
        {
            if source.name != saved.relative {
                return Err("The saved source order does not match the workspace.".into());
            }
            if !restart
                && source.byte_checkpoint().is_none()
                && (!saved.findings.is_empty() || pending_source == Some(index))
            {
                return Err(self.tf(
                    "workspace.read_source_failed",
                    &[
                        ("name", &source.name),
                        (
                            "reason",
                            &self.t(super::progressive::WORKSPACE_DOCUMENT.key),
                        ),
                    ],
                ));
            }
            let confirmed = if restart { 0 } else { saved.confirmed() };
            let (digest, prefix) = source
                .target
                .checkpoint_identity(&policy, now, confirmed)
                .map_err(|error| format!("{} · {error}", source.name))?;
            if restart {
                saved.size = source.target.total_bytes();
                saved.fingerprint = digest;
                saved.findings.clear();
                saved.changed = false;
                saved.encoding = None;
                continue;
            }
            if saved.changed
                || digest != saved.fingerprint
                || source.target.total_bytes() != saved.size
            {
                return Err(self.tf("workspace.checkpoint.changed", &[("source", &source.name)]));
            }
            if let Some(last) = saved.findings.last() {
                source.restore_byte_checkpoint(AnalysisCheckpoint::restored(prefix, &last.text));
                // The durable record already pairs each span with its text; it becomes the same
                // finding record the worker and the session use, so a restored analysis has
                // consistent evidence rather than two collections that could disagree.
                source.findings = saved
                    .findings
                    .iter()
                    .map(|finding| crate::model::chat::progressive::RangeFinding {
                        span: rc_runtime::workspace_synthesis::RangeSpan {
                            start: finding.start,
                            end: finding.end,
                        },
                        report: finding.text.clone(),
                        model: finding.model.clone(),
                    })
                    .collect();
                source.reads = saved.findings.len() as u64;
                source.completed = saved.complete();
                if let Some(checkpoint) = source.byte_checkpoint() {
                    let checkpoint = checkpoint.clone();
                    sources.record_checkpoint(source.id, checkpoint);
                }
            }
        }
        if restart {
            record.cursor = 0;
            record.output_tokens = None;
            record.last_model.clear();
            record.pending = None;
        }
        progress.cursor = record.cursor;
        progress.preferred_output_tokens = record.output_tokens;
        let mut checkpoint = LiveCheckpoint {
            store: Arc::new(store),
            record,
        };
        checkpoint.set_state(State::Paused)?;
        self.open_recovered_workspace(workspace, progress, sources, checkpoint);
        Ok(())
    }

    fn open_recovered_workspace(
        &mut self,
        workspace: Workspace,
        progress: ProgressiveSession,
        sources: rc_runtime::analysis_sources::AnalysisSourceSet,
        checkpoint: LiveCheckpoint,
    ) {
        self.exit_original_analysis();
        self.chat_session.lines.clear();
        self.chat_session.context_free = false;
        self.chat_session
            .system
            .clone_from(&checkpoint.record.system);
        self.chat_session.replace_draft(String::new());
        self.chat_session
            .privacy
            .note(crate::model::privacy::PrivateEvidence::LocalFile);
        let input = self
            .chat_session
            .push(super::Speaker::User, &progress.objective);
        self.chat_session.lines[input].local_context = true;
        self.chat_note(self.t("workspace.checkpoint.restored"));
        for source in &checkpoint.record.sources {
            for finding in &source.findings {
                let range = self.tf(
                    "workspace.read_range",
                    &[
                        ("start", &finding.start.to_string()),
                        ("end", &finding.end.to_string()),
                    ],
                );
                let report = format!("{} · {range}\n\n{}", source.relative, finding.text);
                let line = self.chat_session.push(super::Speaker::Model, &report);
                self.chat_session.lines[line].local_context = true;
            }
        }
        self.chat_session.progressive = Some(progress);
        self.chat_session.sources = sources;
        self.chat_session
            .model
            .clone_from(&checkpoint.record.last_model);
        self.chat_session.workspace_checkpoint = Some(checkpoint);
        let side = self.focus.other();
        self.agent_workspace = Some(crate::model::AgentWorkspaceState {
            workspace,
            skipped: Vec::new(),
            side,
        });
        self.set_panel_chat(side, true);
    }
}
