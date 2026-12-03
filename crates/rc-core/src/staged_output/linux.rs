use super::{Metadata, Path, PathBuf, PlacementProblem, io};
use rustix::fs::{CWD, Mode, OFlags, RenameFlags, fstat, open, openat, renameat_with};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::Component;

pub(super) struct Guard(OwnedFd);

impl Guard {
    pub(super) fn open(path: &Path) -> Result<Self, PlacementProblem> {
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut directory = open("/", flags, Mode::empty())
            .map_err(|error| PlacementProblem::Refused(error.to_string()))?;
        let mut components = path.components();
        if components.next() != Some(Component::RootDir) {
            return Err(PlacementProblem::NotAbsolute);
        }
        for component in components {
            let Component::Normal(name) = component else {
                return Err(PlacementProblem::NotAbsolute);
            };
            directory =
                openat(&directory, name, flags, Mode::empty()).map_err(|error| match error {
                    rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR => PlacementProblem::Linked,
                    other => PlacementProblem::Refused(other.to_string()),
                })?;
        }
        let metadata =
            fstat(&directory).map_err(|error| PlacementProblem::Refused(error.to_string()))?;
        if metadata.st_uid != rustix::process::geteuid().as_raw() {
            return Err(PlacementProblem::NotOwned);
        }
        // Other users and group members are refused separately: the first is never safe,
        // while the second is the collaborative-folder case the owner may want to allow
        // one day. They are distinct so the interface can say which one applies.
        if metadata.st_mode & 0o002 != 0 {
            return Err(PlacementProblem::WorldWritable);
        }
        if metadata.st_mode & 0o020 != 0 {
            return Err(PlacementProblem::GroupWritable);
        }
        Ok(Self(directory))
    }

    pub(super) fn recheck(&self, path: &Path) -> io::Result<()> {
        let opened = fstat(&self.0)?;
        let current = fstat(&Self::open(path).map_err(PlacementProblem::into_io)?.0)?;
        if (opened.st_dev, opened.st_ino) != (current.st_dev, current.st_ino) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the download directory changed",
            ));
        }
        Ok(())
    }

    pub(super) fn storage(&self, _path: &Path) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
    }

    pub(super) fn commit(
        &self,
        file: &mut tempfile::NamedTempFile,
        target: &Path,
        replace: bool,
    ) -> io::Result<()> {
        let recorded = file.as_file().metadata()?;
        let current = std::fs::symlink_metadata(file.path())?;
        if !current.is_file() || (recorded.dev(), recorded.ino()) != (current.dev(), current.ino())
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the staged file changed",
            ));
        }
        let flags = if replace {
            RenameFlags::empty()
        } else {
            RenameFlags::NOREPLACE
        };
        renameat_with(CWD, file.path(), CWD, target, flags).map_err(Into::into)
    }
}

pub(super) fn new_stage(
    builder: &mut tempfile::Builder<'_, '_>,
    path: &Path,
) -> io::Result<tempfile::NamedTempFile> {
    builder.tempfile_in(path)
}

pub(super) fn discard(file: &mut tempfile::NamedTempFile) {
    let unchanged = file
        .as_file()
        .metadata()
        .ok()
        .zip(std::fs::symlink_metadata(file.path()).ok())
        .is_some_and(|(handle, path)| {
            path.is_file() && (handle.dev(), handle.ino()) == (path.dev(), path.ino())
        });
    if !unchanged {
        file.disable_cleanup(true);
    }
}

pub(super) fn is_link(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}
