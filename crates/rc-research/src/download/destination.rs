//! A scoped directory and an exclusive staging file for atomic placement.
use std::fs::{File, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};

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

pub(crate) struct Directory {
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

impl Directory {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an absolute download directory without parent traversal",
            ));
        }
        let guard = platform::Guard::open(path)?;
        let identity = std::fs::canonicalize(path)?;
        let directory = Self {
            requested: path.to_path_buf(),
            identity,
            guard,
        };
        directory.recheck()?;
        Ok(directory)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.requested
    }

    pub(super) fn recheck(&self) -> io::Result<()> {
        self.guard.recheck(&self.identity)
    }

    pub(super) fn stage(&self) -> io::Result<StagedFile> {
        self.recheck()?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".rc-download-").suffix(".partial");
        platform::new_stage(&mut builder, &self.guard.storage(&self.identity)).map(|file| {
            StagedFile {
                file,
                placed: false,
            }
        })
    }

    pub(super) fn commit(
        &self,
        stage: &mut StagedFile,
        name: &str,
        replace: bool,
    ) -> io::Result<()> {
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

pub(super) fn join_within(root: &Path, name: &str) -> io::Result<PathBuf> {
    let mut parts = Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(part)), None) => Ok(root.join(part)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsafe artifact name",
        )),
    }
}

pub(super) struct StagedFile {
    file: tempfile::NamedTempFile,
    placed: bool,
}

impl StagedFile {
    pub(super) fn file(&mut self) -> &mut File {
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
