//! Collision-free artifact creation for new documents.
//!
//! Creating a *new* document is a distinct effect from editing an existing one, and this
//! module owns only the first: the owner names a destination, the application resolves a
//! collision the way the owner asked, and the bytes are placed with a guarded no-replace
//! create that cannot silently overwrite anything.
//!
//! It lives in `rc-core` because the numbering rule and the atomic create are shared
//! policy, not an AI feature: any new artifact goes through the same two decisions. The
//! existing `ops::unique_name` helper numbers as `name (2).ext` for file transfers, which
//! is the convention users already know there; new documents use the numbered-suffix form
//! below, stated once and tested once.

use crate::error::{CoreError, CoreResult};
use crate::staged_output::{Directory, StagedFile};
use std::io::Write;
use std::path::{Path, PathBuf};

/// How many numbered candidates to try before giving up.
///
/// A bounded attempt count is what turns a concurrent creation race into a reported
/// failure instead of an unbounded loop.
pub const MAX_RENAME_ATTEMPTS: u32 = 1_000;

/// What the owner decided about an existing destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CollisionChoice {
    /// Replace the existing file. Subject to the ordinary write policy, never implied.
    Overwrite,
    /// Keep the existing file and create the next free numbered name.
    AutoRename,
    /// Use a name the owner typed. Another collision asks the same question again.
    Name(String),
    /// Leave everything alone and keep the draft.
    Skip,
}

/// The saved preference for what to do when a destination already exists.
///
/// `Ask` is the default and the only choice that can do something destructive, because it
/// is answered per file. The two unattended options are non-destructive by construction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionPreference {
    /// Show the four choices with the exact target.
    #[default]
    Ask,
    /// Always create the next free numbered name.
    AutoRename,
    /// Never create anything over an existing file.
    Skip,
}

impl CollisionPreference {
    /// The label used in settings and on the command line.
    pub fn label(self) -> &'static str {
        match self {
            CollisionPreference::Ask => "ask",
            CollisionPreference::AutoRename => "auto_rename",
            CollisionPreference::Skip => "skip",
        }
    }

    /// True for the default, so the settings file stays quiet unless the owner chose.
    pub fn is_ask(&self) -> bool {
        *self == CollisionPreference::Ask
    }

    /// Read a label back, tolerating an older settings file that never had this key.
    ///
    /// An unknown label is `Ask`: guessing `Skip` would look like a refusal and guessing
    /// `AutoRename` would quietly produce a differently-named file.
    pub fn parse(text: &str) -> CollisionPreference {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto_rename" | "auto-rename" | "rename" => CollisionPreference::AutoRename,
            "skip" => CollisionPreference::Skip,
            _ => CollisionPreference::Ask,
        }
    }
}

/// Split a file name the way the numbering rule needs it.
///
/// The split is at the *final* dot, so `archive.tar.gz` becomes `archive.tar` + `gz`. A
/// name whose only dot is its first character has no extension: `.gitignore` numbers as
/// `.gitignore_1`, not `.gitignore_1.` and not `._1gitignore`.
fn split_name(name: &str) -> (&str, Option<&str>) {
    match name.rfind('.') {
        Some(index) if index > 0 => (&name[..index], Some(&name[index + 1..])),
        _ => (name, None),
    }
}

/// Insert `_n` before the final extension.
fn numbered(name: &str, number: u32) -> String {
    let (stem, extension) = split_name(name);
    match extension {
        Some(extension) => format!("{stem}_{number}.{extension}"),
        None => format!("{stem}_{number}"),
    }
}

/// A path is occupied when anything is there, including a dangling symlink.
///
/// `Path::exists` follows links, so a broken link would look free and a create would then
/// fail — or, worse, replace the link. `symlink_metadata` does not follow.
pub fn is_occupied(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// The first free numbered variant of `path`, filling gaps rather than appending.
///
/// `Context.md` becomes `Context_1.md`; if `_1` is taken and `_2` is free while `_3` also
/// exists, the answer is `Context_2.md`. Availability is decided by the real filesystem,
/// so Windows case-insensitivity and case-sensitive volumes behave as they actually are.
pub fn numbered_name(path: &Path) -> PathBuf {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    for number in 1..=MAX_RENAME_ATTEMPTS {
        let candidate = match parent {
            Some(parent) => parent.join(numbered(&name, number)),
            None => PathBuf::from(numbered(&name, number)),
        };
        if !is_occupied(&candidate) {
            return candidate;
        }
    }
    // Every candidate was taken: return the last one so the caller reports a real
    // collision instead of inventing a name nobody asked for.
    match parent {
        Some(parent) => parent.join(numbered(&name, MAX_RENAME_ATTEMPTS)),
        None => PathBuf::from(numbered(&name, MAX_RENAME_ATTEMPTS)),
    }
}

/// Why a destination cannot be used, checked before any expensive work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DestinationProblem {
    /// The parent directory does not exist.
    NoParent(PathBuf),
    /// The parent exists but is not a directory.
    ParentNotDirectory(PathBuf),
    /// The destination has no file name.
    NoName(PathBuf),
    /// The destination is occupied and the preference forbids replacing it.
    Occupied(PathBuf),
    /// The parent could not be written to, with the operating system's own words.
    ParentUnwritable { parent: PathBuf, reason: String },
}

impl DestinationProblem {
    /// The message key the interface shows for this problem.
    pub fn key(&self) -> &'static str {
        match self {
            DestinationProblem::NoParent(_) => "artifact.destination.no_parent",
            DestinationProblem::ParentNotDirectory(_) => "artifact.destination.not_directory",
            DestinationProblem::NoName(_) => "artifact.destination.no_name",
            DestinationProblem::Occupied(_) => "artifact.collision.occupied",
            DestinationProblem::ParentUnwritable { .. } => "artifact.destination.unwritable",
        }
    }

    /// The path the problem is about.
    pub fn path(&self) -> &Path {
        match self {
            DestinationProblem::NoParent(path)
            | DestinationProblem::ParentNotDirectory(path)
            | DestinationProblem::NoName(path)
            | DestinationProblem::Occupied(path) => path,
            DestinationProblem::ParentUnwritable { parent, .. } => parent,
        }
    }

    /// The operating system's own explanation, when there is one.
    pub fn detail(&self) -> Option<&str> {
        match self {
            DestinationProblem::ParentUnwritable { reason, .. } => Some(reason),
            _ => None,
        }
    }
}

/// Check the destination's shape without creating, modifying or probing destructively.
///
/// This is advisory: it never grants permission and never proves the write will succeed.
/// It exists so a known impossibility is reported before inference is spent, which is why
/// it looks only at the parent's shape and at what is already there.
pub fn preflight(path: &Path, preference: CollisionPreference) -> CoreResult<()> {
    let problem = inspect(path, preference)?;
    match problem {
        Some(problem) => Err(problem_error(&problem)),
        None => Ok(()),
    }
}

fn inspect(path: &Path, preference: CollisionPreference) -> CoreResult<Option<DestinationProblem>> {
    if path.file_name().is_none_or(|name| name.is_empty()) {
        return Ok(Some(DestinationProblem::NoName(path.to_path_buf())));
    }
    let parent = match path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        Some(parent) => parent.to_path_buf(),
        None => return Ok(Some(DestinationProblem::NoParent(path.to_path_buf()))),
    };
    match std::fs::metadata(&parent) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Ok(Some(DestinationProblem::ParentNotDirectory(parent))),
        Err(_) => return Ok(Some(DestinationProblem::NoParent(parent))),
    }
    if preference == CollisionPreference::Skip && is_occupied(path) {
        return Ok(Some(DestinationProblem::Occupied(path.to_path_buf())));
    }
    Ok(None)
}

fn problem_error(problem: &DestinationProblem) -> CoreError {
    match problem {
        DestinationProblem::ParentUnwritable { parent, reason } => {
            CoreError::Invalid(format!("{}: {reason}", parent.display()))
        }
        other => CoreError::Invalid(format!("{}: {}", other.path().display(), other.key())),
    }
}

/// Create `path` with `bytes`, never replacing a file that already exists.
pub fn create_new(path: &Path, bytes: &[u8], choice: &CollisionChoice) -> CoreResult<PathBuf> {
    let absolute = std::path::absolute(path).map_err(|error| CoreError::io(path, error))?;
    let (parent, name) = parent_and_name(&absolute)?;
    let directory = Directory::open(parent).map_err(|error| CoreError::io(parent, error))?;
    let created = create_in(&directory, name, bytes, choice, |_| Ok(()))?;
    Ok(path.with_file_name(created.file_name().unwrap_or_default()))
}

fn parent_and_name(path: &Path) -> CoreResult<(&Path, &str)> {
    path.parent()
        .zip(path.file_name().and_then(|name| name.to_str()))
        .ok_or_else(|| CoreError::Invalid("artifact.destination.no_name".into()))
}

/// Stage a complete document and publish it atomically in the reviewed directory.
/// The caller checks permission for the exact target before staging or retrying any new name.
pub fn create_in(
    directory: &Directory,
    name: &str,
    bytes: &[u8],
    choice: &CollisionChoice,
    mut authorize: impl FnMut(&Path) -> CoreResult<()>,
) -> CoreResult<PathBuf> {
    let path = destination_for(directory.path(), name)?;
    let (_, name) = parent_and_name(&path)?;
    let mut stage: Option<StagedFile> = None;
    for attempt in 0..=MAX_RENAME_ATTEMPTS {
        directory
            .recheck()
            .map_err(|error| CoreError::io(directory.path(), error))?;
        let candidate = if attempt == 0 {
            name.to_string()
        } else {
            numbered(name, attempt)
        };
        let target = directory.path().join(&candidate);
        if !is_occupied(&target) {
            authorize(&target)?;
            if stage.is_none() {
                let mut file = directory
                    .stage()
                    .map_err(|error| CoreError::io(&target, error))?;
                file.file()
                    .write_all(bytes)
                    .and_then(|()| file.file().sync_all())
                    .map_err(|error| CoreError::io(&target, error))?;
                stage = Some(file);
            }
            if let Some(file) = &mut stage {
                match directory.commit(file, &candidate, false) {
                    Ok(()) => return Ok(target),
                    Err(error)
                        if error.kind() == std::io::ErrorKind::AlreadyExists
                            || is_occupied(&target) => {}
                    Err(error) => return Err(CoreError::io(&target, error)),
                }
            }
        }
        match choice {
            CollisionChoice::AutoRename => {}
            CollisionChoice::Skip | CollisionChoice::Name(_) => {
                return Err(CoreError::Invalid(format!(
                    "{}: artifact.collision.occupied",
                    target.display()
                )));
            }
            CollisionChoice::Overwrite => {
                return Err(CoreError::Invalid(
                    "replacing an existing document is a separate authorized operation".to_string(),
                ));
            }
        }
    }
    Err(CoreError::Invalid(format!(
        "{}: no free numbered name",
        path.display()
    )))
}

/// Resolve `name` inside `directory` to a path that is safe to create.
///
/// A name with a separator or a parent reference is refused: the owner picks a destination
/// through the interface, and a model-proposed default must not be able to walk elsewhere.
pub fn destination_for(directory: &Path, name: &str) -> CoreResult<PathBuf> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Invalid("artifact.destination.no_name".into()));
    }
    let candidate = Path::new(trimmed);
    if candidate.file_name() != Some(candidate.as_os_str()) {
        return Err(CoreError::Invalid("artifact.destination.no_name".into()));
    }
    #[cfg(windows)]
    if trimmed.contains([':', '/', '\\']) || trimmed.ends_with('.') {
        return Err(CoreError::Invalid("artifact.destination.no_name".into()));
    }
    Ok(directory.join(trimmed))
}

/// The platform identity of a file *object*, as opposed to its contents.
///
/// Two files with the same bytes are still different objects. A replacement must not
/// destroy an object the review never saw, even when the newcomer has identical content —
/// that is how another program's atomic write gets silently discarded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    primary: u64,
    secondary: u64,
}

impl FileIdentity {
    /// Identity of the file at `path`, when the platform reports one.
    ///
    /// Unix reads the device and inode from the metadata it already has. Windows has no stable
    /// `MetadataExt` accessor for this, so it opens the file once and asks
    /// `GetFileInformationByHandle` for the volume serial number and file index. The identity is
    /// what makes "same path, different object" distinguishable from a legitimate replacement.
    pub fn of(path: &Path, metadata: &std::fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        {
            let _ = path;
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                primary: metadata.dev(),
                secondary: metadata.ino(),
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
            };
            let _ = metadata;
            let file = std::fs::File::open(path).ok()?;
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
            if ok == 0 {
                return None;
            }
            Some(Self {
                primary: u64::from(info.dwVolumeSerialNumber),
                secondary: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (path, metadata);
            None
        }
    }

    /// A stable, loggable description.
    pub fn describe(&self) -> String {
        format!("{}:{}", self.primary, self.secondary)
    }
}

/// The identity, content and metadata of a file a review showed.
///
/// A replacement is only allowed to destroy bytes the owner actually saw. This records
/// what was there when the destination was reviewed so the create can prove nothing
/// changed in between; a same-size rewrite with a restored modification time is caught
/// because the content comparison is a fingerprint, not a timestamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalSnapshot {
    length: u64,
    digest: String,
    identity: Option<FileIdentity>,
    mode: Option<u32>,
    modified: Option<i64>,
}

impl OriginalSnapshot {
    /// Fingerprint the file that is there now.
    pub fn capture(path: &Path) -> CoreResult<Self> {
        let metadata = std::fs::metadata(path).map_err(|error| CoreError::io(path, error))?;
        let bytes = std::fs::read(path).map_err(|error| CoreError::io(path, error))?;
        Ok(Self::of_file(path, &bytes, &metadata))
    }

    /// Fingerprint a byte slice with no filesystem identity.
    pub fn of_bytes(bytes: &[u8]) -> Self {
        Self {
            length: bytes.len() as u64,
            digest: crate::checksum::hash_bytes(bytes, crate::checksum::Algorithm::Sha256),
            identity: None,
            mode: None,
            modified: None,
        }
    }

    fn of_file(path: &Path, bytes: &[u8], metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            Some(metadata.permissions().mode() & 0o7_777)
        };
        #[cfg(not(unix))]
        let mode = None;
        Self {
            length: bytes.len() as u64,
            digest: crate::checksum::hash_bytes(bytes, crate::checksum::Algorithm::Sha256),
            identity: FileIdentity::of(path, metadata),
            mode,
            modified: metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|since| since.as_secs() as i64),
        }
    }

    /// Bytes this snapshot describes.
    pub fn length(&self) -> u64 {
        self.length
    }

    /// The content fingerprint, as recorded in the backup index.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// The file object's platform identity, when the platform reports one.
    pub fn identity(&self) -> Option<String> {
        self.identity.map(|identity| identity.describe())
    }

    /// Permission bits, where the platform reports them.
    pub fn mode(&self) -> Option<u32> {
        self.mode
    }

    /// Modification time in Unix seconds, where it is available.
    pub fn modified(&self) -> Option<i64> {
        self.modified
    }

    /// True when both describe exactly the same bytes.
    pub fn same_content(&self, other: &Self) -> bool {
        self.length == other.length && self.digest == other.digest
    }

    /// True when both describe the same file object.
    ///
    /// `None` when either side has no platform identity, because "unknown" is not "same".
    pub fn same_file(&self, other: &Self) -> Option<bool> {
        match (self.identity, other.identity) {
            (Some(left), Some(right)) => Some(left == right),
            _ => None,
        }
    }

    /// True when `path` still holds exactly these bytes.
    pub fn matches(&self, path: &Path) -> bool {
        Self::capture(path).is_ok_and(|current| self.same_content(&current))
    }
}

/// A path replaced in place, with the copy that preserves what was there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    /// The file that now holds the new bytes.
    pub path: PathBuf,
    /// The verified copy of the previous bytes.
    pub backup: PathBuf,
}

/// The first free backup path beside `path`.
///
/// An existing backup is never replaced: it is the owner's earlier evidence, not ours to
/// discard. `Context.md` becomes `Context.md.backup`, then `Context.md_1.backup`, and so
/// on, using the same bounded attempt count as the numbered-name rule.
pub fn backup_beside(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let candidate = |suffix: &str| match parent {
        Some(parent) => parent.join(format!("{name}{suffix}")),
        None => PathBuf::from(format!("{name}{suffix}")),
    };
    let plain = candidate(".backup");
    if !is_occupied(&plain) {
        return plain;
    }
    for number in 1..=MAX_RENAME_ATTEMPTS {
        let next = candidate(&format!("_{number}.backup"));
        if !is_occupied(&next) {
            return next;
        }
    }
    candidate(&format!("_{MAX_RENAME_ATTEMPTS}.backup"))
}

/// A plain file name for a copy beside the original, never one already taken.
pub fn free_backup_name(path: &Path) -> String {
    backup_beside(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Where the copy that preserves the destroyed content is placed.
#[derive(Clone, Debug)]
pub enum BackupTarget {
    /// Beside the original, inside the reviewed directory, under this plain name.
    Beside(String),
    /// In the application's copy store: a pinned directory and a plain name.
    ///
    /// This is the fallback when the reviewed folder cannot take a new entry. The
    /// directory is opened by the caller, which is what makes it *explicitly authorized*
    /// rather than a second place the application writes without asking.
    Store {
        directory: std::sync::Arc<Directory>,
        name: String,
    },
}

impl BackupTarget {
    /// The exact path the copy will occupy.
    pub fn path(&self, reviewed: &Directory) -> CoreResult<PathBuf> {
        match self {
            BackupTarget::Beside(name) => destination_for(reviewed.path(), name),
            BackupTarget::Store { directory, name } => destination_for(directory.path(), name),
        }
    }

    fn directory<'a>(&'a self, reviewed: &'a Directory) -> &'a Directory {
        match self {
            BackupTarget::Beside(_) => reviewed,
            BackupTarget::Store { directory, .. } => directory,
        }
    }

    fn name(&self) -> &str {
        match self {
            BackupTarget::Beside(name) | BackupTarget::Store { name, .. } => name,
        }
    }

    /// True when the copy lives beside the original.
    pub fn is_beside(&self) -> bool {
        matches!(self, BackupTarget::Beside(_))
    }
}

/// Replace `name` in `directory` with `bytes`, keeping a verified backup.
///
/// The order is the contract, and everything before the last step is reversible:
///
/// 1. the target must still be a regular file holding the reviewed bytes, and it must be
///    the same *file object* the review saw ([`OriginalSnapshot`]);
/// 2. the replacement is authorized for its exact path, and the copy is authorized for
///    *its* exact path — two separate decisions, because creating a backup is its own
///    filesystem creation;
/// 3. the new bytes are staged and made durable, and the original's permission bits are
///    carried onto them;
/// 4. the copy is published with no-replace semantics and read back, so a partial or
///    damaged backup cannot pass as evidence;
/// 5. the target is checked once more, immediately before publication — identity as well
///    as content;
/// 6. only then is the staged file published over the original atomically.
///
/// A failure at any of steps 1–5 leaves the original untouched. From step 4 on it also
/// leaves a verified copy behind, which is safe to keep.
pub fn replace_with_backup(
    directory: &Directory,
    name: &str,
    bytes: &[u8],
    reviewed: &OriginalSnapshot,
    backup: &BackupTarget,
    mut authorize: impl FnMut(&Path) -> CoreResult<()>,
) -> CoreResult<Replacement> {
    replace_with_hook(
        directory,
        name,
        bytes,
        reviewed,
        backup,
        &mut authorize,
        &mut |_| {},
    )
}

/// A seam that runs after staging and before the final verification, so a test can make
/// the destination change at exactly the moment the window is smallest.
#[doc(hidden)]
pub fn replace_with_hook(
    directory: &Directory,
    name: &str,
    bytes: &[u8],
    reviewed: &OriginalSnapshot,
    backup: &BackupTarget,
    authorize: &mut dyn FnMut(&Path) -> CoreResult<()>,
    hook: &mut dyn FnMut(&Path),
) -> CoreResult<Replacement> {
    directory
        .recheck()
        .map_err(|error| CoreError::io(directory.path(), error))?;
    let target = destination_for(directory.path(), name)?;
    let metadata =
        std::fs::symlink_metadata(&target).map_err(|error| CoreError::io(&target, error))?;
    if !metadata.is_file() {
        return Err(CoreError::Invalid(format!(
            "{}: artifact.replace.not_a_file",
            target.display()
        )));
    }
    let current = std::fs::read(&target).map_err(|error| CoreError::io(&target, error))?;
    let seen = OriginalSnapshot::of_file(&target, &current, &metadata);
    if !reviewed.same_content(&seen) {
        return Err(CoreError::Invalid(format!(
            "{}: artifact.replace.changed",
            target.display()
        )));
    }
    if reviewed.same_file(&seen) == Some(false) {
        return Err(CoreError::Invalid(format!(
            "{}: artifact.replace.changed_identity",
            target.display()
        )));
    }
    // Two independent decisions. Approving the replacement says nothing about creating a
    // new file for the copy, so the copy is asked about on its own.
    authorize(&target)?;
    let backup_path = backup.path(directory)?;
    authorize(&backup_path)?;

    // The slow part — staging, writing and syncing the new bytes — happens *before* the
    // last verification, so that verification is as close to publication as the platform
    // allows.
    let (_, file_name) = parent_and_name(&target)?;
    let mut stage = directory
        .stage()
        .map_err(|error| CoreError::io(&target, error))?;
    stage
        .file()
        .write_all(bytes)
        .and_then(|()| stage.file().sync_all())
        .map_err(|error| CoreError::io(&target, error))?;
    preserve_permissions(stage.file(), reviewed).map_err(|error| CoreError::io(&target, error))?;
    hook(&target);

    // The copy of what is about to be destroyed, published without replacing anything.
    write_copy(backup.directory(directory), backup.name(), &current)?;

    // Last check: the object and the bytes must be the ones already preserved.
    let before =
        std::fs::symlink_metadata(&target).map_err(|error| CoreError::io(&target, error))?;
    let now = OriginalSnapshot::of_file(
        &target,
        &std::fs::read(&target).map_err(|error| CoreError::io(&target, error))?,
        &before,
    );
    if !now.same_content(&seen) || now.same_file(&seen) == Some(false) {
        return Err(CoreError::Invalid(format!(
            "{}: artifact.replace.changed",
            target.display()
        )));
    }
    directory
        .commit(&mut stage, file_name, true)
        .map_err(|error| CoreError::io(&target, error))?;
    Ok(Replacement {
        path: target,
        backup: backup_path,
    })
}

/// Carry the original's permission bits onto the staged replacement.
///
/// Only the nine permission bits are carried. Set-user-ID, set-group-ID and the sticky bit
/// are deliberately dropped: reproducing them on a file this application just wrote would
/// create a privileged file nobody asked for. Ownership, ACLs and extended attributes
/// cannot be reproduced without elevation and are documented as not preserved.
fn preserve_permissions(stage: &std::fs::File, reviewed: &OriginalSnapshot) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Some(mode) = reviewed.mode() {
        use std::os::unix::fs::PermissionsExt;
        stage.set_permissions(std::fs::Permissions::from_mode(mode & 0o777))?;
    }
    #[cfg(not(unix))]
    let _ = (stage, reviewed);
    Ok(())
}

/// True when the failure came from taking the copy rather than from the original.
///
/// Only these may be retried somewhere else: a changed or vanished original must never be
/// replaced just because a different backup location happens to be available.
pub fn is_backup_failure(error: &CoreError) -> bool {
    let text = error.to_string();
    [
        "artifact.replace.backup_occupied",
        "artifact.replace.backup_mismatch",
    ]
    .iter()
    .any(|key| text.contains(key))
}

/// Publish the copy with a no-replace create and prove it before returning.
fn write_copy(directory: &Directory, name: &str, bytes: &[u8]) -> CoreResult<PathBuf> {
    let target = destination_for(directory.path(), name)?;
    let written =
        create_in(directory, name, bytes, &CollisionChoice::Skip, |_| Ok(())).map_err(|error| {
            // A taken name is not a failure to report to the owner as a mystery: it means
            // the reserved copy slot was consumed, so say so in the domain's own terms.
            if is_occupied(&target) {
                CoreError::Invalid(format!(
                    "{}: artifact.replace.backup_occupied",
                    target.display()
                ))
            } else {
                error
            }
        })?;
    let copied = std::fs::read(&written).map_err(|error| CoreError::io(&written, error))?;
    if copied != bytes {
        return Err(CoreError::Invalid(format!(
            "{}: artifact.replace.backup_mismatch",
            written.display()
        )));
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn private_dir() -> tempfile::TempDir {
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::PermissionsExt;
            let mut builder = builder;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
            builder
        };
        builder.tempdir().unwrap()
    }

    fn touch(path: &Path) {
        std::fs::write(path, b"existing").unwrap();
    }

    #[test]
    fn an_original_snapshot_reports_the_files_platform_identity() {
        let dir = private_dir();
        let file = dir.path().join("identity.txt");
        std::fs::write(&file, b"identity").unwrap();
        let snapshot = OriginalSnapshot::capture(&file).unwrap();
        #[cfg(any(unix, windows))]
        assert!(
            snapshot.identity().is_some(),
            "the platform reports a file object identity for an existing file"
        );
        let same = OriginalSnapshot::capture(&file).unwrap();
        #[cfg(any(unix, windows))]
        assert_eq!(
            snapshot.same_file(&same),
            Some(true),
            "two captures of the same untouched file are the same object"
        );
    }

    #[test]
    fn the_numbered_rule_fills_gaps_and_keeps_the_final_extension() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Context.md");
        // Nothing exists yet.
        assert_eq!(numbered_name(&target).file_name().unwrap(), "Context_1.md");
        touch(&target);
        assert_eq!(numbered_name(&target).file_name().unwrap(), "Context_1.md");
        touch(&dir.path().join("Context_1.md"));
        assert_eq!(numbered_name(&target).file_name().unwrap(), "Context_2.md");
        // A gap is filled rather than appended after the highest number.
        touch(&dir.path().join("Context_3.md"));
        touch(&dir.path().join("Context_4.md"));
        assert_eq!(
            numbered_name(&target).file_name().unwrap(),
            "Context_2.md",
            "the smallest unused number wins"
        );
    }

    #[test]
    fn extensionless_compound_and_dot_only_names_follow_the_documented_rule() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("README");
        touch(&plain);
        assert_eq!(numbered_name(&plain).file_name().unwrap(), "README_1");

        // Only the final extension moves: archive.tar.gz -> archive.tar_1.gz
        let compound = dir.path().join("archive.tar.gz");
        touch(&compound);
        assert_eq!(
            numbered_name(&compound).file_name().unwrap(),
            "archive.tar_1.gz"
        );

        // A leading dot is not an extension: .gitignore -> .gitignore_1
        let dotted = dir.path().join(".gitignore");
        touch(&dotted);
        assert_eq!(numbered_name(&dotted).file_name().unwrap(), ".gitignore_1");
    }

    #[test]
    fn a_directory_or_a_dangling_link_occupies_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Report.md");
        std::fs::create_dir(&target).unwrap();
        assert!(is_occupied(&target), "a directory occupies the name");
        assert_eq!(numbered_name(&target).file_name().unwrap(), "Report_1.md");

        #[cfg(unix)]
        {
            let link = dir.path().join("Report_1.md");
            std::os::unix::fs::symlink(dir.path().join("nowhere"), &link).unwrap();
            assert!(
                is_occupied(&link),
                "a dangling link occupies the name it names"
            );
            assert_eq!(numbered_name(&target).file_name().unwrap(), "Report_2.md");
        }
    }

    #[test]
    fn creating_never_replaces_an_existing_file() {
        let dir = private_dir();
        let target = dir.path().join("Notes.md");
        std::fs::write(&target, b"the owner's file").unwrap();
        // AutoRename writes beside it and leaves the original untouched.
        let written = create_new(&target, b"new draft", &CollisionChoice::AutoRename).unwrap();
        assert_eq!(written.file_name().unwrap(), "Notes_1.md");
        assert_eq!(std::fs::read(&target).unwrap(), b"the owner's file");
        assert_eq!(std::fs::read(&written).unwrap(), b"new draft");
        // Skip refuses and writes nothing.
        assert!(create_new(&target, b"x", &CollisionChoice::Skip).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"the owner's file");
        // Overwrite is not this operation.
        let error = create_new(&target, b"x", &CollisionChoice::Overwrite).unwrap_err();
        assert!(error.to_string().contains("separate authorized operation"));
        assert_eq!(std::fs::read(&target).unwrap(), b"the owner's file");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_linked_parent_cannot_redirect_artifact_placement() {
        let fixture = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let linked = fixture.path().join("output");
        std::os::unix::fs::symlink(elsewhere.path(), &linked).unwrap();
        assert!(create_new(&linked.join("report.md"), b"draft", &CollisionChoice::Skip).is_err());
        assert!(!elsewhere.path().join("report.md").exists());
    }

    #[test]
    fn a_concurrent_create_is_preserved_and_the_new_name_is_authorized() {
        let parent = private_dir();
        let directory = Directory::open(parent.path()).unwrap();
        let target = parent.path().join("report.md");
        let next = parent.path().join("report_1.md");
        let mut reviewed = Vec::new();
        let created = create_in(
            &directory,
            "report.md",
            b"draft",
            &CollisionChoice::AutoRename,
            |candidate| {
                reviewed.push(candidate.to_path_buf());
                if candidate == target {
                    touch(candidate);
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(reviewed, [target.clone(), next.clone()]);
        assert_eq!(created, next);
        assert_eq!(std::fs::read(target).unwrap(), b"existing");
        assert_eq!(std::fs::read(created).unwrap(), b"draft");
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 2);
    }

    fn directory(path: &Path) -> Directory {
        Directory::open(path).unwrap()
    }

    #[test]
    fn a_replacement_keeps_a_verified_copy_beside_the_original() {
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"the reviewed original").unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        let directory = directory(dir.path());
        let mut authorized = Vec::new();
        let replaced = replace_with_backup(
            &directory,
            "Context.md",
            b"the new document",
            &reviewed,
            &BackupTarget::Beside("Context.md.backup".into()),
            |candidate| {
                authorized.push(candidate.to_path_buf());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(replaced.path, target);
        assert_eq!(replaced.backup, dir.path().join("Context.md.backup"));
        assert_eq!(std::fs::read(&target).unwrap(), b"the new document");
        // The copy is the previous content, and it is what the review fingerprinted.
        assert_eq!(
            std::fs::read(&replaced.backup).unwrap(),
            b"the reviewed original"
        );
        // Two independent decisions: the replacement and the copy it creates.
        assert_eq!(authorized, [target.clone(), replaced.backup.clone()]);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn an_existing_backup_is_never_replaced() {
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"v1").unwrap();
        std::fs::write(dir.path().join("Context.md.backup"), b"older evidence").unwrap();
        std::fs::write(dir.path().join("Context.md_1.backup"), b"even older").unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        let replaced = replace_with_backup(
            &directory(dir.path()),
            "Context.md",
            b"v2",
            &reviewed,
            &BackupTarget::Beside("Context.md_2.backup".into()),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(replaced.backup, dir.path().join("Context.md_2.backup"));
        assert_eq!(std::fs::read(&replaced.backup).unwrap(), b"v1");
        assert_eq!(
            std::fs::read(dir.path().join("Context.md.backup")).unwrap(),
            b"older evidence"
        );
        assert_eq!(
            std::fs::read(dir.path().join("Context.md_1.backup")).unwrap(),
            b"even older"
        );
    }

    #[test]
    fn a_changed_original_stops_the_replacement_and_keeps_its_bytes() {
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"reviewed body").unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        // A same-length rewrite is what a metadata check would miss.
        std::fs::write(&target, b"REVIEWED BODY").unwrap();
        let mut authorized = false;
        let error = replace_with_backup(
            &directory(dir.path()),
            "Context.md",
            b"new",
            &reviewed,
            &BackupTarget::Beside("Context.md.backup".into()),
            |_| {
                authorized = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("artifact.replace.changed"),
            "{error}"
        );
        assert!(
            !authorized,
            "a refused replacement must not ask for permission"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"REVIEWED BODY");
        assert!(!dir.path().join("Context.md.backup").exists());
    }

    #[test]
    fn a_refused_authorization_preserves_the_original_and_writes_no_backup() {
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"kept").unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        let error = replace_with_backup(
            &directory(dir.path()),
            "Context.md",
            b"new",
            &reviewed,
            &BackupTarget::Beside("Context.md.backup".into()),
            |_| Err(CoreError::Invalid("artifact.replace.denied".into())),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("artifact.replace.denied"),
            "{error}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"kept");
        assert!(!dir.path().join("Context.md.backup").exists());
    }

    #[test]
    fn a_destination_that_is_not_a_regular_file_is_never_replaced() {
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"kept").unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        let directory = directory(dir.path());
        // The reviewed file was swapped for a directory of the same name.
        std::fs::remove_file(&target).unwrap();
        std::fs::create_dir(&target).unwrap();
        let error = replace_with_backup(
            &directory,
            "Context.md",
            b"new",
            &reviewed,
            &BackupTarget::Beside("Context.md.backup".into()),
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("artifact.replace"), "{error}");
        assert!(target.is_dir(), "the directory must survive untouched");
        assert!(!dir.path().join("Context.md.backup").exists());
    }

    #[test]
    fn a_vanished_original_is_reported_instead_of_recreated() {
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"kept").unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        let directory = directory(dir.path());
        std::fs::remove_file(&target).unwrap();
        let error = replace_with_backup(
            &directory,
            "Context.md",
            b"new",
            &reviewed,
            &BackupTarget::Beside("Context.md.backup".into()),
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("Context.md"), "{error}");
        assert!(!target.exists() && !dir.path().join("Context.md.backup").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_destination_is_refused_rather_than_followed() {
        let dir = private_dir();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), b"outside").unwrap();
        let target = dir.path().join("Context.md");
        std::os::unix::fs::symlink(outside.path().join("secret"), &target).unwrap();
        let reviewed = OriginalSnapshot::of_bytes(b"outside");
        let error = replace_with_backup(
            &directory(dir.path()),
            "Context.md",
            b"new",
            &reviewed,
            &BackupTarget::Beside("Context.md.backup".into()),
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("artifact.replace"), "{error}");
        assert_eq!(
            std::fs::read(outside.path().join("secret")).unwrap(),
            b"outside"
        );
    }

    #[test]
    fn a_denied_backup_destination_writes_nothing_at_all() {
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"kept").unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        let error = replace_with_backup(
            &directory(dir.path()),
            "Context.md",
            b"new",
            &reviewed,
            &BackupTarget::Beside("Context.md.backup".into()),
            |candidate| {
                // The replacement itself is approved; the copy is not.
                if candidate.extension().is_some_and(|ext| ext == "backup") {
                    return Err(CoreError::Invalid("artifact.replace.backup_denied".into()));
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("artifact.replace.backup_denied"),
            "{error}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"kept");
        assert!(!dir.path().join("Context.md.backup").exists());
        // Nothing else was created either.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_changed_file_object_is_refused_even_when_its_bytes_match() {
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"the same bytes").unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        // Replace the object, keeping the content identical: a different file now owns
        // these bytes, and destroying it would discard someone else's write.
        let aside = dir.path().join("aside.md");
        std::fs::write(&aside, b"the same bytes").unwrap();
        std::fs::rename(&aside, &target).unwrap();
        let error = replace_with_backup(
            &directory(dir.path()),
            "Context.md",
            b"new",
            &reviewed,
            &BackupTarget::Beside("Context.md.backup".into()),
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("artifact.replace.changed_identity"),
            "{error}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"the same bytes");
        assert!(!dir.path().join("Context.md.backup").exists());
    }

    #[test]
    fn a_change_during_staging_is_caught_before_publication() {
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"reviewed").unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        let guarded = directory(dir.path());
        let backup = BackupTarget::Beside("Context.md.backup".into());
        // Another program writes the file while this replacement is staging its bytes.
        let mut hook = |path: &Path| {
            std::fs::write(path, b"ANOTHER WRITE").unwrap();
        };
        let error = replace_with_hook(
            &guarded,
            "Context.md",
            b"new",
            &reviewed,
            &backup,
            &mut |_| Ok(()),
            &mut hook,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("artifact.replace.changed"),
            "{error}"
        );
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"ANOTHER WRITE",
            "the other program's write must survive"
        );
    }

    #[test]
    fn a_failed_copy_stops_the_replacement_and_keeps_the_original() {
        let dir = private_dir();
        let store = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"kept").unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        // The store is pinned while it exists, then becomes unavailable — the shape of a
        // volume or folder that disappears mid-operation. Windows cannot remove a directory
        // whose guard deliberately denies delete sharing, so there the slot itself is made
        // unusable instead; the copy failure and the rollback it must trigger are the same.
        let pinned = std::sync::Arc::new(directory(store.path()));
        #[cfg(not(windows))]
        std::fs::remove_dir_all(store.path()).unwrap();
        #[cfg(windows)]
        std::fs::create_dir(store.path().join("copy.bin")).unwrap();
        let backup = BackupTarget::Store {
            directory: pinned,
            name: "copy.bin".into(),
        };
        let error = replace_with_backup(
            &directory(dir.path()),
            "Context.md",
            b"new",
            &reviewed,
            &backup,
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert_eq!(std::fs::read(&target).unwrap(), b"kept");
        assert!(!dir.path().join("Context.md.backup").exists());
    }

    #[test]
    fn a_taken_copy_name_is_reported_and_never_reused() {
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"kept").unwrap();
        std::fs::write(dir.path().join("copy.bin"), b"earlier evidence").unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        let error = replace_with_backup(
            &directory(dir.path()),
            "Context.md",
            b"new",
            &reviewed,
            &BackupTarget::Beside("copy.bin".into()),
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("artifact.replace.backup_occupied"),
            "{error}"
        );
        assert_eq!(
            std::fs::read(dir.path().join("copy.bin")).unwrap(),
            b"earlier evidence"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"kept");
    }

    #[cfg(unix)]
    #[test]
    fn the_replacement_keeps_the_originals_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"reviewed").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        assert_eq!(reviewed.mode(), Some(0o640));
        replace_with_backup(
            &directory(dir.path()),
            "Context.md",
            b"new",
            &reviewed,
            &BackupTarget::Beside("Context.md.backup".into()),
            |_| Ok(()),
        )
        .unwrap();
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "the replacement must not widen or drop access");
    }

    #[cfg(unix)]
    #[test]
    fn privileged_bits_are_not_copied_onto_the_replacement() {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        std::fs::write(&target, b"reviewed").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o7755)).unwrap();
        let reviewed = OriginalSnapshot::capture(&target).unwrap();
        replace_with_backup(
            &directory(dir.path()),
            "Context.md",
            b"new",
            &reviewed,
            &BackupTarget::Beside("Context.md.backup".into()),
            |_| Ok(()),
        )
        .unwrap();
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o7777;
        assert_eq!(
            mode, 0o755,
            "set-user-ID and set-group-ID must not be inherited"
        );
    }

    #[test]
    fn identity_content_and_metadata_are_separate_facts() {
        let bytes = b"same";
        let left = OriginalSnapshot::of_bytes(bytes);
        let right = OriginalSnapshot::of_bytes(bytes);
        assert!(left.same_content(&right));
        // With no platform identity there is no answer, and unknown is not "same file".
        assert_eq!(left.same_file(&right), None);
        let dir = private_dir();
        let path = dir.path().join("x.md");
        std::fs::write(&path, bytes).unwrap();
        let one = OriginalSnapshot::capture(&path).unwrap();
        assert_eq!(one.same_file(&one), Some(true));
        assert!(one.identity().is_some());
        assert_eq!(
            one.digest(),
            crate::checksum::hash_bytes(bytes, crate::checksum::Algorithm::Sha256)
        );
    }

    #[test]
    fn an_empty_directory_takes_the_plain_name() {
        let dir = private_dir();
        let target = dir.path().join("Context.md");
        let written = create_new(&target, b"body", &CollisionChoice::Skip).unwrap();
        assert_eq!(written, target);
        assert_eq!(std::fs::read(&target).unwrap(), b"body");
    }

    #[test]
    fn a_name_cannot_walk_out_of_the_chosen_directory() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "../escape.md",
            "sub/escape.md",
            "/absolute.md",
            ".",
            "..",
            "  ",
        ] {
            assert!(
                destination_for(dir.path(), name).is_err(),
                "{name:?} must be refused"
            );
        }
        assert_eq!(
            destination_for(dir.path(), " Context.md ").unwrap(),
            dir.path().join("Context.md"),
            "surrounding space is trimmed, not kept as part of the name"
        );
    }

    #[test]
    fn preflight_reports_a_missing_parent_without_touching_anything() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent").join("Report.md");
        let error = preflight(&missing, CollisionPreference::Ask).unwrap_err();
        assert!(error.to_string().contains("artifact.destination.no_parent"));
        assert!(!is_occupied(&missing));
        let file = dir.path().join("plain.txt");
        touch(&file);
        let error = preflight(&file.join("inside.txt"), CollisionPreference::Ask).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("artifact.destination.not_directory")
        );
    }

    #[test]
    fn preflight_only_refuses_an_occupied_target_when_the_preference_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Context.md");
        touch(&target);
        // Ask must be able to reach the question.
        assert!(preflight(&target, CollisionPreference::Ask).is_ok());
        assert!(preflight(&target, CollisionPreference::AutoRename).is_ok());
        let error = preflight(&target, CollisionPreference::Skip).unwrap_err();
        assert!(error.to_string().contains("artifact.collision.occupied"));
        assert_eq!(std::fs::read(&target).unwrap(), b"existing");
    }

    #[test]
    fn an_unknown_saved_preference_falls_back_to_asking() {
        assert_eq!(CollisionPreference::parse(""), CollisionPreference::Ask);
        assert_eq!(
            CollisionPreference::parse("nonsense"),
            CollisionPreference::Ask
        );
        assert_eq!(
            CollisionPreference::parse("AUTO-RENAME"),
            CollisionPreference::AutoRename
        );
        assert_eq!(
            CollisionPreference::parse("skip"),
            CollisionPreference::Skip
        );
        assert_eq!(CollisionPreference::parse("ask").label(), "ask");
    }
}
