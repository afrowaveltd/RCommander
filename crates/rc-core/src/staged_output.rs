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
        Ok(())
    }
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
