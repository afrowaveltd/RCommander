use super::{File, Metadata, Path, PathBuf, PlacementProblem, io};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::path::{Component, Prefix};

const SHARE_READ_WRITE: u32 = 3;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const READ_WRITE_DELETE: u32 = 0xc001_0000;
const TRAVERSE_AND_READ_ATTRIBUTES: u32 = 0x0010_00a0;
/// `ERROR_CANT_ACCESS_FILE`: a reparse point the guard refused to follow.
const ERROR_CANT_ACCESS_FILE: i32 = 1920;

pub(super) struct Guard(Vec<File>);

impl Guard {
    pub(super) fn open(path: &Path) -> Result<Self, PlacementProblem> {
        let mut parts = path.components();
        let Some(Component::Prefix(prefix)) = parts.next() else {
            return Err(PlacementProblem::NotAbsolute);
        };
        if matches!(prefix.kind(), Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _)) {
            // A UNC share cannot be pinned by handle here, but a mapped drive can, and
            // that is the answer the owner gets told to use.
            return Err(PlacementProblem::UncPath);
        }
        if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            || parts.next() != Some(Component::RootDir)
        {
            return Err(PlacementProblem::NotAbsolute);
        }
        let mut current = PathBuf::from(prefix.as_os_str());
        current.push(r"\");
        let diagnose = |error: io::Error| match error.kind() {
            io::ErrorKind::NotFound => PlacementProblem::Refused(error.to_string()),
            io::ErrorKind::PermissionDenied => PlacementProblem::NotOwned,
            _ if error.raw_os_error() == Some(ERROR_CANT_ACCESS_FILE) => PlacementProblem::Linked,
            _ => PlacementProblem::Refused(error.to_string()),
        };
        let mut opened = vec![open_directory(&current).map_err(diagnose)?];
        for part in parts {
            let Component::Normal(name) = part else {
                return Err(PlacementProblem::NotAbsolute);
            };
            current.push(name);
            opened.push(open_directory(&current).map_err(diagnose)?);
        }
        Ok(Self(opened))
    }

    pub(super) fn recheck(&self, _path: &Path) -> io::Result<()> {
        for directory in &self.0 {
            if is_link(&directory.metadata()?) {
                return Err(invalid_path());
            }
        }
        Ok(())
    }

    pub(super) fn storage(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }

    pub(super) fn commit(
        &self,
        file: &mut tempfile::NamedTempFile,
        target: &Path,
        replace: bool,
    ) -> io::Result<()> {
        // The guard keeps the target's full directory chain open without
        // delete sharing. Win32 accepts an absolute destination with a null
        // root handle for a same-directory rename.
        let mut info = RenameInfo {
            flags: u32::from(replace),
            root: std::ptr::null_mut(),
            len: 0,
            name: [0; 32_768],
        };
        for word in target.as_os_str().encode_wide() {
            let index = info.len as usize / 2;
            if index >= info.name.len() - 1 {
                return Err(invalid_path());
            }
            info.name[index] = word;
            info.len += 2;
        }
        let size = std::mem::offset_of!(RenameInfo, name) as u32 + info.len + 2;
        set_info(file.as_file(), 3, &mut info, size)
    }
}

#[repr(C)]
struct RenameInfo {
    flags: u32,
    root: RawHandle,
    len: u32,
    name: [u16; 32_768],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetFileInformationByHandle(file: RawHandle, class: u32, data: *mut c_void, size: u32)
    -> i32;
}

fn set_info<T>(file: &File, class: u32, data: &mut T, size: u32) -> io::Result<()> {
    // SAFETY: the live file handle and initialized information buffer are valid for the call.
    let success = unsafe {
        SetFileInformationByHandle(file.as_raw_handle(), class, (data as *mut T).cast(), size)
    };
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn open_directory(path: &Path) -> io::Result<File> {
    let file = std::fs::OpenOptions::new()
        .access_mode(TRAVERSE_AND_READ_ATTRIBUTES)
        .share_mode(SHARE_READ_WRITE)
        .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_dir() || is_link(&metadata) {
        return Err(invalid_path());
    }
    Ok(file)
}

fn invalid_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "expected an ordinary directory on a local drive",
    )
}

pub(super) fn new_stage(
    builder: &mut tempfile::Builder<'_, '_>,
    path: &Path,
) -> io::Result<tempfile::NamedTempFile> {
    builder.disable_cleanup(true).make_in(path, |name| {
        std::fs::OpenOptions::new()
            .access_mode(READ_WRITE_DELETE)
            .share_mode(0)
            .custom_flags(OPEN_REPARSE_POINT)
            .create_new(true)
            .write(true)
            .open(name)
    })
}

pub(super) fn discard(file: &mut tempfile::NamedTempFile) {
    // FILE_DISPOSITION_INFO contains one Windows BOOL.
    let _ = set_info(file.as_file(), 4, &mut 1_i32, 4);
}

pub(super) fn is_link(metadata: &Metadata) -> bool {
    metadata.file_attributes() & 0x400 != 0
}
