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
///
/// The create is an atomic no-replace open (`O_CREAT|O_EXCL`, `CREATE_NEW`), so a file
/// that appears between the name being chosen and the bytes being written is a reported
/// collision rather than a silent overwrite. `AutoRename` retries a bounded number of
/// times; `Overwrite` is deliberately *not* handled here — replacing an existing document
/// is a separate, explicitly authorized operation.
pub fn create_new(path: &Path, bytes: &[u8], choice: &CollisionChoice) -> CoreResult<PathBuf> {
    let mut target = path.to_path_buf();
    let mut attempts = 0;
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(mut file) => {
                file.write_all(bytes)
                    .map_err(|error| CoreError::io(&target, error))?;
                file.sync_all()
                    .map_err(|error| CoreError::io(&target, error))?;
                return Ok(target);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => match choice {
                CollisionChoice::AutoRename => {
                    attempts += 1;
                    if attempts > MAX_RENAME_ATTEMPTS {
                        return Err(CoreError::Invalid(format!(
                            "{}: no free numbered name",
                            path.display()
                        )));
                    }
                    target = numbered_name(path);
                }
                CollisionChoice::Skip => {
                    return Err(CoreError::Invalid(format!(
                        "{}: artifact.collision.occupied",
                        target.display()
                    )));
                }
                CollisionChoice::Name(_) => {
                    return Err(CoreError::Invalid(format!(
                        "{}: artifact.collision.occupied",
                        target.display()
                    )));
                }
                CollisionChoice::Overwrite => {
                    return Err(CoreError::Invalid(
                        "replacing an existing document is a separate authorized operation"
                            .to_string(),
                    ));
                }
            },
            Err(error) => return Err(CoreError::io(&target, error)),
        }
    }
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
    if candidate.is_absolute()
        || candidate.components().count() != 1
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains(MAIN_SEPARATOR)
    {
        return Err(CoreError::Invalid("artifact.destination.no_name".into()));
    }
    Ok(directory.join(trimmed))
}

#[cfg(unix)]
const MAIN_SEPARATOR: char = '/';
#[cfg(not(unix))]
const MAIN_SEPARATOR: char = '\\';

#[cfg(test)]
mod tests {
    use super::*;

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
        let dir = tempfile::tempdir().unwrap();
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
    fn an_empty_directory_takes_the_plain_name() {
        let dir = tempfile::tempdir().unwrap();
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
