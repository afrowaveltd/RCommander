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

/// The identity and content of a file a review showed.
///
/// A replacement is only allowed to destroy bytes the owner actually saw. This records
/// what was there when the destination was reviewed so the create can prove nothing
/// changed in between; a same-size rewrite with a restored modification time is caught
/// because the comparison is over content, not metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalSnapshot {
    length: u64,
    digest: String,
}

impl OriginalSnapshot {
    /// Fingerprint the file that is there now.
    pub fn capture(path: &Path) -> CoreResult<Self> {
        let bytes = std::fs::read(path).map_err(|error| CoreError::io(path, error))?;
        Ok(Self::of(&bytes))
    }

    fn of(bytes: &[u8]) -> Self {
        Self {
            length: bytes.len() as u64,
            digest: crate::checksum::hash_bytes(bytes, crate::checksum::Algorithm::Sha256),
        }
    }

    /// Bytes this snapshot describes.
    pub fn length(&self) -> u64 {
        self.length
    }

    /// True when `path` still holds exactly these bytes.
    pub fn matches(&self, path: &Path) -> bool {
        Self::capture(path).is_ok_and(|current| current == *self)
    }
}

/// A path replaced in place, with the copy that preserves what was there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    /// The file that now holds the new bytes.
    pub path: PathBuf,
    /// The verified copy of the previous bytes, beside the original.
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

/// Replace `name` in `directory` with `bytes`, keeping a verified backup beside it.
///
/// The order is the contract, and every step but the last is reversible:
///
/// 1. the target must still be the bytes the review showed ([`OriginalSnapshot`]);
/// 2. the current bytes are read once and become both the backup and the second check;
/// 3. the copy is written with a no-replace open, so an existing backup cannot be lost;
/// 4. the copy is read back and compared, so a short or damaged backup stops the work;
/// 5. the target is checked again, so a change during the backup window stops the work;
/// 6. only then is the staged file published over the original atomically.
///
/// A failure at any of steps 1–5 leaves the original untouched and, from step 3 on, an
/// extra backup copy that is safe to keep. `authorize` is asked for the exact target
/// before anything is written.
pub fn replace_with_backup(
    directory: &Directory,
    name: &str,
    bytes: &[u8],
    reviewed: &OriginalSnapshot,
    mut authorize: impl FnMut(&Path) -> CoreResult<()>,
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
    if OriginalSnapshot::of(&current) != *reviewed {
        return Err(CoreError::Invalid(format!(
            "{}: artifact.replace.changed",
            target.display()
        )));
    }
    authorize(&target)?;
    let backup = backup_beside(&target);
    write_backup(&backup, &current)?;
    // The target could have moved while the copy was being made. The bytes that are about
    // to be destroyed must be the bytes already preserved.
    let again = std::fs::read(&target).map_err(|error| CoreError::io(&target, error))?;
    if again != current {
        return Err(CoreError::Invalid(format!(
            "{}: artifact.replace.changed",
            target.display()
        )));
    }
    let (_, file_name) = parent_and_name(&target)?;
    let mut stage = directory
        .stage()
        .map_err(|error| CoreError::io(&target, error))?;
    stage
        .file()
        .write_all(bytes)
        .and_then(|()| stage.file().sync_all())
        .map_err(|error| CoreError::io(&target, error))?;
    directory
        .commit(&mut stage, file_name, true)
        .map_err(|error| CoreError::io(&target, error))?;
    Ok(Replacement {
        path: target,
        backup,
    })
}

/// Write the backup with a no-replace open and prove the copy before returning.
fn write_backup(path: &Path, bytes: &[u8]) -> CoreResult<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| CoreError::io(path, error))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| CoreError::io(path, error))?;
    drop(file);
    let copied = std::fs::read(path).map_err(|error| CoreError::io(path, error))?;
    if copied != bytes {
        return Err(CoreError::Invalid(format!(
            "{}: artifact.replace.backup_mismatch",
            path.display()
        )));
    }
    Ok(())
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
        assert_eq!(authorized, [target.as_path()]);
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
        let error = replace_with_backup(&directory, "Context.md", b"new", &reviewed, |_| Ok(()))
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
        let error = replace_with_backup(&directory, "Context.md", b"new", &reviewed, |_| Ok(()))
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
        let reviewed = OriginalSnapshot {
            length: 7,
            digest: crate::checksum::hash_bytes(b"outside", crate::checksum::Algorithm::Sha256),
        };
        let error = replace_with_backup(
            &directory(dir.path()),
            "Context.md",
            b"new",
            &reviewed,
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
