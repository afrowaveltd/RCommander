//! A scoped directory and an exclusive staging file for atomic placement.
//!
//! A guarded folder is one where another user cannot decide what the name inside it
//! points at while this code is reading and publishing. Each platform says what that
//! means for it; [`PlacementProblem`] carries the refusal as a value, so the interface
//! can explain the obstacle and the way round it in the owner's language instead of
//! showing a platform message.
use std::fs::{File, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};

/// Why a folder cannot host a guarded placement.
///
/// This is the single source of the decision: [`Directory::open`] and the interface both
/// read it, so an explanation can never claim a folder is usable when it is not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlacementProblem {
    /// The path is not absolute, or it walks upwards.
    NotAbsolute,
    /// The path names something that is not a directory.
    NotDirectory,
    /// The folder belongs to a different user.
    NotOwned,
    /// Anyone may write in the folder.
    WorldWritable,
    /// The folder's group may write in it.
    GroupWritable,
    /// A component of the path is a symbolic link or a reparse point.
    Linked,
    /// A direct UNC path, which cannot be safely pinned by this guard.
    UncPath,
    /// The platform has no guarded placement at all.
    Unsupported,
    /// The operating system refused for a reason of its own.
    Refused(String),
}

impl PlacementProblem {
    /// The message key the interface shows for this problem, including the next step.
    pub fn key(&self) -> &'static str {
        match self {
            PlacementProblem::NotAbsolute => "artifact.placement.not_absolute",
            PlacementProblem::NotDirectory => "artifact.placement.not_directory",
            PlacementProblem::NotOwned => "artifact.placement.not_owned",
            PlacementProblem::WorldWritable => "artifact.placement.world_writable",
            PlacementProblem::GroupWritable => "artifact.placement.group_writable",
            PlacementProblem::Linked => "artifact.placement.linked",
            PlacementProblem::UncPath => "artifact.placement.unc",
            PlacementProblem::Unsupported => "artifact.placement.unsupported",
            PlacementProblem::Refused(_) => "artifact.placement.refused",
        }
    }

    /// The operating system's own words, when the refusal came from it.
    pub fn detail(&self) -> Option<&str> {
        match self {
            PlacementProblem::Refused(reason) => Some(reason),
            _ => None,
        }
    }

    /// The same refusal as an `io::Error`, for callers that only report one.
    pub fn into_io(self) -> io::Error {
        let kind = match &self {
            PlacementProblem::NotAbsolute
            | PlacementProblem::NotDirectory
            | PlacementProblem::UncPath
            | PlacementProblem::Unsupported => io::ErrorKind::InvalidInput,
            PlacementProblem::NotOwned
            | PlacementProblem::WorldWritable
            | PlacementProblem::GroupWritable
            | PlacementProblem::Linked => io::ErrorKind::PermissionDenied,
            PlacementProblem::Refused(_) => io::ErrorKind::Other,
        };
        match self.detail() {
            Some(reason) => io::Error::new(kind, reason.to_string()),
            None => io::Error::new(kind, self.key()),
        }
    }
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;
#[cfg(not(any(target_os = "linux", windows)))]
mod unsupported;
#[cfg(not(any(target_os = "linux", windows)))]
use unsupported as platform;

pub struct Directory {
    /// The absolute path the caller named.
    ///
    /// Local policy is checked against it and every reported path is derived from
    /// it, so a caller can compare an answer with the directory it approved. On
    /// Windows `canonicalize` returns a `\\?\`-prefixed verbatim path, and
    /// reporting that instead would silently break every such comparison.
    requested: PathBuf,
    /// The canonical identity used for the guarded file operations.
    identity: PathBuf,
    guard: platform::Guard,
}

impl std::fmt::Debug for Directory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Directory")
            .field("path", &self.requested)
            .finish_non_exhaustive()
    }
}

impl Directory {
    /// Pin an absolute local directory. Platform guards reject symlinks and reparse points.
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_diagnosed(path).map_err(PlacementProblem::into_io)
    }

    /// Pin a directory, keeping the platform's own reason as a value.
    ///
    /// The interface uses this so the owner reads why their folder was refused and what
    /// to do instead, rather than a platform sentence.
    pub fn open_diagnosed(path: &Path) -> Result<Self, PlacementProblem> {
        if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
            return Err(PlacementProblem::NotAbsolute);
        }
        let guard = platform::Guard::open(path)?;
        let identity = std::fs::canonicalize(path)
            .map_err(|error| PlacementProblem::Refused(error.to_string()))?;
        let directory = Self {
            requested: path.to_path_buf(),
            identity,
            guard,
        };
        directory
            .recheck()
            .map_err(|error| PlacementProblem::Refused(error.to_string()))?;
        Ok(directory)
    }

    pub fn path(&self) -> &Path {
        &self.requested
    }

    pub fn recheck(&self) -> io::Result<()> {
        self.guard.recheck(&self.identity)
    }

    pub fn stage(&self) -> io::Result<StagedFile> {
        self.recheck()?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".rc-output-").suffix(".partial");
        platform::new_stage(&mut builder, &self.guard.storage(&self.identity)).map(|file| {
            StagedFile {
                file,
                placed: false,
            }
        })
    }

    pub fn commit(&self, stage: &mut StagedFile, name: &str, replace: bool) -> io::Result<()> {
        self.recheck()?;
        let target = join_within(&self.guard.storage(&self.identity), name)?;
        match std::fs::symlink_metadata(&target) {
            Ok(metadata) if !metadata.is_file() || platform::is_link(&metadata) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the destination entry is a link or is not a regular file",
                ));
            }
            Ok(_) if !replace => return Err(io::ErrorKind::AlreadyExists.into()),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.guard.commit(&mut stage.file, &target, replace)?;
        stage.file.disable_cleanup(true);
        stage.placed = true;
        // The bytes are synced by the caller before this call, but the *name* lives in the
        // directory. Syncing the directory is what makes the placement survive a crash
        // rather than only a clean shutdown. It is best effort: a filesystem that cannot
        // fsync a directory still gets a correct file, just without that extra guarantee,
        // which is reported as a durability capability instead of being claimed.
        sync_directory(&self.requested);
        Ok(())
    }
}

/// Flush a directory entry to stable storage, where the platform allows it.
pub fn sync_directory(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .and_then(|directory| directory.sync_all())
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        std::fs::File::open(path)
            .and_then(|directory| directory.sync_all())
            .is_ok()
    }
}

/// Describe what a destination can and cannot do, without changing what is allowed.
///
/// Reading and writing are separate capabilities: a folder another user owns can still be
/// inspected, and saying so is more useful than one refusal that hides everything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DestinationCapabilities {
    /// The folder exists and can be listed and read through the ordinary policy.
    pub inspect: bool,
    /// A new file can be placed without replacing anything.
    pub create_new: bool,
    /// A reviewed replacement can be published atomically.
    pub reviewed_replace: bool,
    /// A copy of a replaced file can be kept beside it.
    pub backup_beside: bool,
    /// A copy can be kept in the application's own store instead.
    ///
    /// This is a statement about the *design* — the profile store is the application's own
    /// private directory and does not depend on the destination — not a probe that the store
    /// exists or is writable right now. A caller that needs that must try it.
    pub backup_in_store: bool,
    /// The placement is a single atomic rename rather than a copy-and-delete.
    ///
    /// True because the guarded placement *is* a rename; it is not a claim about the
    /// filesystem, which may be a network mount where the rename is only as atomic as the
    /// server makes it. Use [`durable_placement`](Self::durable_placement) for the narrower
    /// question.
    pub atomic_publish: bool,
    /// A directory entry was actually flushed to stable storage on this filesystem.
    ///
    /// This is `None` until something has been placed here: the previous value claimed
    /// `true` from a platform predicate, which said nothing about the filesystem in use. A
    /// caller may place one file and then read the answer.
    pub durable_placement: Option<bool>,
    /// Why writing is refused, when it is.
    pub problem: Option<PlacementProblem>,
}

impl DestinationCapabilities {
    /// True when this folder can take a new document at all.
    pub fn can_write(&self) -> bool {
        self.create_new
    }
}

/// Measure a destination's capabilities.
///
/// This never writes: it opens the folder exactly as a placement would, then reports what
/// that means. A refusal is kept as a value so the interface can explain it and still offer
/// the read-only and profile-store paths.
///
/// Two fields are deliberately *not* overclaimed. `durable_placement` is `None` because a
/// flush has not been attempted here yet; claiming it from a platform predicate would say
/// nothing about the filesystem actually in use. `backup_in_store` describes the application
/// store's independence from this destination, not a successful probe of it.
pub fn capabilities(path: &Path) -> DestinationCapabilities {
    let inspect = std::fs::read_dir(path).is_ok();
    let problem = Directory::open_diagnosed(path).err();
    let writable = problem.is_none();
    DestinationCapabilities {
        inspect,
        create_new: writable,
        reviewed_replace: writable,
        backup_beside: writable,
        backup_in_store: true,
        atomic_publish: writable,
        durable_placement: None,
        problem,
    }
}

/// Measure a destination after attempting one flush, so `durable_placement` is measured.
///
/// The flush is a real `fsync` on the directory. It succeeds or it does not; either answer is
/// about this filesystem rather than about this build.
pub fn capabilities_measured(path: &Path) -> DestinationCapabilities {
    let mut measured = capabilities(path);
    if measured.create_new {
        measured.durable_placement = Some(sync_directory(path));
    }
    measured
}

pub fn join_within(root: &Path, name: &str) -> io::Result<PathBuf> {
    let mut parts = Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(part)), None) => Ok(root.join(part)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsafe artifact name",
        )),
    }
}

pub struct StagedFile {
    file: tempfile::NamedTempFile,
    placed: bool,
}

impl StagedFile {
    pub fn file(&mut self) -> &mut File {
        self.file.as_file_mut()
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.placed {
            platform::discard(&mut self.file);
        }
    }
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

    #[test]
    fn a_private_folder_is_accepted() {
        let dir = private_dir();
        let opened = Directory::open_diagnosed(dir.path()).expect("a private folder is usable");
        assert_eq!(opened.path(), dir.path());
    }

    #[test]
    fn a_relative_or_walking_path_is_named_as_such() {
        let dir = private_dir();
        assert_eq!(
            Directory::open_diagnosed(Path::new("relative/dir")).unwrap_err(),
            PlacementProblem::NotAbsolute
        );
        let walking = dir.path().join("..").join("elsewhere");
        assert_eq!(
            Directory::open_diagnosed(&walking).unwrap_err(),
            PlacementProblem::NotAbsolute
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_group_or_world_writable_folder_says_which_it_is() {
        use std::os::unix::fs::PermissionsExt;
        let group = private_dir();
        std::fs::set_permissions(group.path(), std::fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(
            Directory::open_diagnosed(group.path()).unwrap_err(),
            PlacementProblem::GroupWritable
        );
        let world = private_dir();
        std::fs::set_permissions(world.path(), std::fs::Permissions::from_mode(0o707)).unwrap();
        // World-writable is reported first: it is the stronger of the two refusals.
        assert_eq!(
            Directory::open_diagnosed(world.path()).unwrap_err(),
            PlacementProblem::WorldWritable
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_component_is_refused_rather_than_followed() {
        let real = private_dir();
        let link_root = private_dir();
        let link = link_root.path().join("linked");
        std::os::unix::fs::symlink(real.path(), &link).unwrap();
        let problem = Directory::open_diagnosed(&link).unwrap_err();
        assert_eq!(problem, PlacementProblem::Linked);
        assert_eq!(problem.key(), "artifact.placement.linked");
    }

    #[test]
    fn a_usable_folder_reports_every_write_capability() {
        let dir = private_dir();
        let capabilities = capabilities(dir.path());
        assert!(capabilities.inspect);
        assert!(capabilities.create_new);
        assert!(capabilities.reviewed_replace);
        assert!(capabilities.backup_beside);
        assert!(
            capabilities.backup_in_store,
            "the profile store is independent"
        );
        assert!(capabilities.atomic_publish);
        assert!(capabilities.problem.is_none());
        assert!(capabilities.can_write());
        assert_eq!(
            capabilities.durable_placement, None,
            "durability is unknown until a flush is attempted"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_shared_folder_stays_readable_while_writing_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_dir();
        std::fs::write(dir.path().join("visible.txt"), b"readable").unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o770)).unwrap();
        let capabilities = capabilities(dir.path());
        // The separation that matters: inspection survives what writing cannot.
        assert!(
            capabilities.inspect,
            "another user's folder can still be read"
        );
        assert!(!capabilities.create_new);
        assert!(!capabilities.reviewed_replace);
        assert!(!capabilities.backup_beside);
        assert!(!capabilities.atomic_publish);
        assert!(!capabilities.can_write());
        // The fallback stays available, and the reason is a value, not a sentence.
        assert!(capabilities.backup_in_store);
        assert_eq!(capabilities.problem, Some(PlacementProblem::GroupWritable));
        // The file inside it is still readable, which is the point of the split.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("visible.txt")).unwrap(),
            "readable"
        );
    }

    #[test]
    fn durability_is_measured_rather_than_predicted() {
        let dir = private_dir();
        let measured = capabilities_measured(dir.path());
        assert_eq!(
            measured.durable_placement,
            Some(true),
            "a flush on this filesystem is the measurement"
        );
    }

    #[test]
    fn a_directory_entry_can_be_flushed() {
        let dir = private_dir();
        assert!(sync_directory(dir.path()));
        assert!(
            !sync_directory(&dir.path().join("absent")),
            "a refusal is reported"
        );
    }

    #[test]
    fn every_problem_names_a_message_key() {
        for problem in [
            PlacementProblem::NotAbsolute,
            PlacementProblem::NotDirectory,
            PlacementProblem::NotOwned,
            PlacementProblem::WorldWritable,
            PlacementProblem::GroupWritable,
            PlacementProblem::Linked,
            PlacementProblem::UncPath,
            PlacementProblem::Unsupported,
            PlacementProblem::Refused("denied".into()),
        ] {
            assert!(
                problem.key().starts_with("artifact.placement."),
                "{problem:?} names no key"
            );
            // The `io::Error` path stays available for callers that only report one.
            assert!(!problem.clone().into_io().to_string().is_empty());
        }
    }
}
