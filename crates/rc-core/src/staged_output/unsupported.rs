use super::{Metadata, Path, PathBuf, PlacementProblem, io};

pub(super) struct Guard;

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "guarded atomic download placement is unavailable on this platform",
    )
}

impl Guard {
    pub(super) fn open(_path: &Path) -> Result<Self, PlacementProblem> {
        Err(PlacementProblem::Unsupported)
    }
    pub(super) fn recheck(&self, _path: &Path) -> io::Result<()> {
        Err(unsupported())
    }
    pub(super) fn storage(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }
    pub(super) fn commit(
        &self,
        _file: &mut tempfile::NamedTempFile,
        _target: &Path,
        _replace: bool,
    ) -> io::Result<()> {
        Err(unsupported())
    }
}

pub(super) fn new_stage(
    _builder: &mut tempfile::Builder<'_, '_>,
    _path: &Path,
) -> io::Result<tempfile::NamedTempFile> {
    Err(unsupported())
}
pub(super) fn discard(_file: &mut tempfile::NamedTempFile) {}
pub(super) fn is_link(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}
