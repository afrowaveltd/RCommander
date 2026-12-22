//! Bounded original-file text reads for explicit agent analysis.
use crate::policy::{Decision, Policy, Request};
use crate::text_encoding::{Scent, decode_range, from_label, looks_like_text, resolve_label};
use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The ordinary bounded tool read: one payload the owner asked to see.
pub const MAX_TEXT_BYTES: usize = 8192;

/// The ceiling for an application-owned progressive-analysis range.
///
/// Progressive analysis is a schedule of requests rather than one payload, and a model with a large
/// usable window should not be made to work in 8 KiB fragments. This is a *reader* ceiling, not a
/// target: the analysis budget decides how much a range actually asks for, and every permission,
/// pinning, encoding and content-identity check below is the same one the ordinary read performs.
/// The model-facing tool contract stays at [`MAX_TEXT_BYTES`].
pub const MAX_ANALYSIS_RANGE_BYTES: usize = 128 * 1024;

/// Hard safety ceiling for one application-owned whole-source analysis read.
///
/// CHAT.3b sends a complete authorized source in one request when the target model
/// has room for it. The ordinary tool contract and per-range safety bound above stay
/// in place; this larger ceiling applies only to the application's own read of one
/// pinned source and is still finite so a mistaken path cannot exhaust memory. It is
/// not a byte-based analysis decision: the context budget decides whether the whole
/// source is sent in one request or split into adaptive progressive ranges.
pub const MAX_ANALYSIS_SOURCE_BYTES: usize = 16 * 1024 * 1024;

const ENCODING_SAMPLE_BYTES: u64 = 64 * 1024;

/// The exact original selected for one turn, never a model-supplied arbitrary path.
pub struct TextTarget {
    path: PathBuf,
    canonical: PathBuf,
    metadata: Metadata,
    file: Mutex<File>,
    encoding_label: String,
    encoding: Mutex<Option<Scent>>,
}

#[derive(Clone, serde::Deserialize)]
pub struct TextRead {
    pub text: String,
    /// The original encoding, which may differ from the UTF-8 prompt.
    #[serde(default)]
    pub encoding: String,
    /// Only application-owned range reads need raw bytes for content identity.
    #[serde(default)]
    pub source_bytes: Option<Vec<u8>>,
    /// More bytes remain in this pinned original.
    pub truncated: bool,
    /// Inclusive byte offset of the returned text.
    pub start_offset: u64,
    /// Exclusive byte offset; use this for the next contiguous read.
    pub next_offset: u64,
    /// Size recorded when this original was captured.
    pub total_bytes: u64,
    /// The returned range reaches the recorded end of this original.
    pub eof: bool,
}

impl TextRead {
    pub fn original_bytes(&self) -> &[u8] {
        self.source_bytes.as_deref().unwrap_or(self.text.as_bytes())
    }
}

fn permitted(policy: &Policy, path: &Path, now: i64) -> Result<(), String> {
    match policy.check(&Request::read(path, "agent original text"), now) {
        Decision::Allow { .. } => Ok(()),
        _ => Err("Read access to the selected original is not granted.".into()),
    }
}

// Text detection belongs to the bounded reader, not to an extension allow-list.
// Keep sensitive targets and special filesystem namespaces out of this reader.
fn supported(path: &Path) -> bool {
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "key" | "pem" | "p12" | "pfx" | "keytab" | "kdbx"
            )
        })
    {
        return false;
    }
    !path.components().any(|part| {
        let name = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        matches!(
            name.as_str(),
            ".ssh"
                | ".gnupg"
                | ".aws"
                | ".azure"
                | ".kube"
                | ".git"
                | ".docker"
                | ".netrc"
                | ".npmrc"
                | ".pypirc"
                | "shadow"
                | "gshadow"
                | "shadow-"
                | "gshadow-"
                | "secrets"
                | "proc"
                | "sys"
                | "dev"
        ) || [
            "credential",
            "password",
            "private-key",
            "secret",
            "token",
            ".env",
        ]
        .iter()
        .any(|marker| name.contains(marker))
    })
}

/// Check the path-based text-analysis restrictions without opening or reading a file.
/// Both the selected spelling and its resolved target must be eligible. A workspace
/// must check this for the original as well as for the copy: copying a file does
/// not remove restrictions inherited from its original directory.
pub fn validate_text_source_path(path: &Path) -> Result<PathBuf, String> {
    check_text_path(path)?;
    let canonical = std::fs::canonicalize(path).map_err(|error| error.to_string())?;
    if !supported(&canonical) {
        return Err("The resolved original is not an allowed text target.".into());
    }
    Ok(canonical)
}

fn check_text_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() || path.to_str().is_none() {
        return Err("Select one ordinary local file with a valid absolute path.".into());
    }
    if !supported(path) {
        return Err("The selected file is protected from agent text analysis.".into());
    }
    Ok(())
}

fn regular_metadata(path: &Path) -> Result<Metadata, String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err("The selected original is not a regular non-link file.".into());
    }
    Ok(metadata)
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn same_metadata(before: &Metadata, after: &Metadata) -> bool {
    if !after.is_file() || is_link(after) || before.len() != after.len() {
        return false;
    }
    let same_time = before
        .modified()
        .is_ok_and(|time| after.modified().is_ok_and(|other| time == other));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        same_time
            && before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        same_time && before.creation_time() == after.creation_time()
    }
    #[cfg(not(any(unix, windows)))]
    {
        same_time
    }
}

impl TextTarget {
    pub fn capture(path: &Path, policy: &Policy, now: i64) -> Result<Self, String> {
        Self::capture_with_encoding(path, policy, now, "")
    }

    pub fn capture_with_encoding(
        path: &Path,
        policy: &Policy,
        now: i64,
        label: &str,
    ) -> Result<Self, String> {
        if !label.is_empty() && from_label(label).is_none() {
            return Err("Unknown original text encoding.".into());
        }
        check_text_path(path)?;
        permitted(policy, path, now)?;
        let metadata = regular_metadata(path)?;
        let canonical = validate_text_source_path(path)?;
        permitted(policy, &canonical, now)?;
        // A linked parent is not an implicit grant to a different target.
        for parent in path.ancestors().skip(1) {
            let meta = std::fs::symlink_metadata(parent).map_err(|error| error.to_string())?;
            if is_link(&meta) {
                return Err("Linked parent directories are not supported for analysis.".into());
            }
        }
        // Pin the authorized original's handle at send time; content is read
        // only through the brokered, policy-checked call.
        let file = open_checked(&canonical)?;
        if !same_metadata(
            &metadata,
            &file.metadata().map_err(|error| error.to_string())?,
        ) {
            return Err("The selected original changed; send a new request.".into());
        }
        Ok(Self {
            path: path.to_path_buf(),
            canonical,
            metadata,
            file: Mutex::new(file),
            encoding_label: label.to_string(),
            encoding: Mutex::new(None),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The resolved path this reader validated and pinned.
    ///
    /// Two selections that reach the same file through different names resolve to one
    /// path, so this — not the selected spelling — is what identifies a source for
    /// de-duplication and disclosure.
    pub fn canonical_path(&self) -> &Path {
        &self.canonical
    }

    pub fn total_bytes(&self) -> u64 {
        self.metadata.len()
    }

    pub fn detected_encoding(&self) -> Option<&'static str> {
        self.encoding
            .try_lock()
            .ok()?
            .as_ref()
            .map(|scent| scent.name)
    }

    // Sniff once, through the pinned guarded handle and only inside a permitted
    // read. All later ranges and retries use exactly the same encoding.
    fn resolve_encoding(&self, file: &mut File) -> Result<Scent, String> {
        let mut chosen = self
            .encoding
            .lock()
            .map_err(|_| "The original encoding is unavailable.")?;
        if let Some(scent) = *chosen {
            return Ok(scent);
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|error| error.to_string())?;
        let mut sample = Vec::new();
        file.take(ENCODING_SAMPLE_BYTES)
            .read_to_end(&mut sample)
            .map_err(|error| error.to_string())?;
        if sample.len() as u64 != self.total_bytes().min(ENCODING_SAMPLE_BYTES) {
            return Err("The original changed during encoding detection.".into());
        }
        let scent = resolve_label(&sample, &self.encoding_label);
        if self.encoding_label.is_empty() && !sample.is_empty() && !looks_like_text(&sample) {
            return Err(
                "The selected original does not look like plain text. Choose a text encoding or use a format-aware reader."
                    .into(),
            );
        }
        *chosen = Some(scent);
        Ok(scent)
    }

    fn validate_path(&self) -> Result<(), String> {
        let changed = "The selected original changed or is unavailable; send a new request.";
        let current = std::fs::canonicalize(&self.path).map_err(|_| changed)?;
        if current != self.canonical
            || !same_metadata(
                &self.metadata,
                &regular_metadata(&self.path).map_err(|_| changed)?,
            )
        {
            return Err(changed.into());
        }
        Ok(())
    }

    pub fn validate(&self, policy: &Policy, now: i64) -> Result<(), String> {
        permitted(policy, &self.path, now)?;
        permitted(policy, &self.canonical, now)?;
        self.validate_path()
    }

    /// Read up to eight signature bytes from the authorized, pinned file.
    pub fn read_header(&self, policy: &Policy, now: i64) -> Result<([u8; 8], usize), String> {
        self.validate(policy, now)?;
        let mut file = self
            .file
            .lock()
            .map_err(|_| "The original reader is unavailable.")?;
        let mut header = [0; 8];
        let len = self.total_bytes().min(header.len() as u64) as usize;
        file.seek(SeekFrom::Start(0))
            .and_then(|_| file.read_exact(&mut header[..len]))
            .map_err(|error| error.to_string())?;
        self.validate_path()?;
        Ok((header, len))
    }

    pub fn read(&self, policy: &Policy, now: i64) -> Result<TextRead, String> {
        self.read_range(policy, now, 0, MAX_TEXT_BYTES)
    }

    /// Fingerprint the entire pinned source and rebuild its confirmed prefix in one pass.
    /// Recovery uses the full digest so a changed unread suffix is detected too.
    pub fn checkpoint_identity(
        &self,
        policy: &Policy,
        now: i64,
        confirmed: u64,
    ) -> Result<(String, crate::content_identity::ContentFingerprint), String> {
        use crate::content_identity::{ContentFingerprint, VERIFY_CHUNK, changed};
        use sha2::{Digest, Sha256};
        use std::io::{Read, Seek, SeekFrom};

        self.validate(policy, now)?;
        let total = self.total_bytes();
        if confirmed > total {
            return Err(changed());
        }
        let mut file = self
            .file
            .lock()
            .map_err(|_| "The original reader is unavailable.")?;
        if !same_metadata(
            &self.metadata,
            &file.metadata().map_err(|error| error.to_string())?,
        ) {
            return Err(changed());
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|error| error.to_string())?;
        let mut hash = Sha256::new();
        let mut prefix = ContentFingerprint::new();
        let mut offset = 0;
        let mut buffer = vec![0; VERIFY_CHUNK];
        while offset < total {
            let count = (total - offset).min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..count])
                .map_err(|error| error.to_string())?;
            hash.update(&buffer[..count]);
            let covered = confirmed.saturating_sub(offset).min(count as u64) as usize;
            prefix.extend(&buffer[..covered]);
            offset += count as u64;
        }
        drop(file);
        self.validate_path()?;
        Ok((format!("{:x}", hash.finalize()), prefix))
    }

    /// Re-read what a reader already delivered and compare it with a content fingerprint.
    ///
    /// The metadata and policy are checked first, so an obvious change or a revoked grant is
    /// reported without re-reading anything, and then the delivered blocks are compared through the
    /// pinned handle. See [`crate::content_identity`] for exactly what a [`Coverage`] proves.
    pub fn verify_content(
        &self,
        fingerprint: &crate::content_identity::ContentFingerprint,
        policy: &Policy,
        now: i64,
    ) -> Result<crate::content_identity::Coverage, String> {
        use crate::content_identity::{
            FULL_VERIFY_BYTES, VERIFY_CHUNK, VERIFY_HEAD_BYTES, VERIFY_TAIL_BYTES, changed,
        };
        if fingerprint.is_empty() {
            return Ok(crate::content_identity::Coverage::Full { bytes: 0 });
        }
        self.validate(policy, now)?;
        let delivered = fingerprint.bytes();
        let full = delivered <= FULL_VERIFY_BYTES;
        let (blocks, coverage) = fingerprint.blocks_for(full, VERIFY_HEAD_BYTES, VERIFY_TAIL_BYTES);
        let mut file = self
            .file
            .lock()
            .map_err(|_| "The original reader is unavailable.")?;
        use sha2::{Digest, Sha256};
        use std::io::{Read, Seek, SeekFrom};
        let mut buffer = vec![0u8; VERIFY_CHUNK];
        for block in blocks {
            let mut hasher = Sha256::new();
            file.seek(SeekFrom::Start(block.offset))
                .map_err(|error| error.to_string())?;
            let mut remaining = block.length;
            while remaining > 0 {
                let want = (remaining as usize).min(buffer.len());
                let read = file
                    .read(&mut buffer[..want])
                    .map_err(|error| error.to_string())?;
                if read == 0 {
                    // Fewer bytes than were delivered: the file is not the one that was read.
                    return Err(changed());
                }
                hasher.update(&buffer[..read]);
                remaining -= read as u64;
            }
            let actual: [u8; 32] = hasher.finalize().into();
            if actual != block.digest {
                return Err(changed());
            }
        }
        drop(file);
        self.validate_path()?;
        Ok(coverage)
    }

    /// Check the exact bytes about to be disclosed against the approved source version.
    /// Check only overlapping digest blocks. Comparing the request bytes too closes the
    /// gap between reading the range and checking the pinned file again.
    pub fn verify_reviewed_range(
        &self,
        fingerprint: &crate::content_identity::ContentFingerprint,
        range: &TextRead,
        policy: &Policy,
        now: i64,
    ) -> Result<(), String> {
        use crate::content_identity::{VERIFY_CHUNK, changed};
        use sha2::{Digest, Sha256};
        use std::io::{Read, Seek, SeekFrom};

        self.validate(policy, now)?;
        let data = range.original_bytes();
        let start = range.start_offset;
        let end = range.next_offset;
        if fingerprint.bytes() != self.total_bytes()
            || end > fingerprint.bytes()
            || end.checked_sub(start) != Some(data.len() as u64)
        {
            return Err(changed());
        }
        let mut file = self
            .file
            .lock()
            .map_err(|_| "The original reader is unavailable.")?;
        let mut buffer = vec![0; VERIFY_CHUNK];
        for block in fingerprint.blocks_covering(start, end) {
            let chunk = &mut buffer[..block.length as usize];
            file.seek(SeekFrom::Start(block.offset))
                .map_err(|error| error.to_string())?;
            file.read_exact(chunk).map_err(|error| error.to_string())?;
            let digest: [u8; 32] = Sha256::digest(&*chunk).into();
            let low = start.max(block.offset);
            let high = end.min(block.offset + block.length);
            if digest != block.digest
                || chunk[(low - block.offset) as usize..(high - block.offset) as usize]
                    != data[(low - start) as usize..(high - start) as usize]
            {
                return Err(changed());
            }
        }
        drop(file);
        self.validate_path()
    }

    /// Read a bounded decoded text range from the same authorized, pinned file.
    /// Offsets are original bytes, not UTF-8 output bytes or line numbers.
    /// The caller must track contiguous coverage; EOF alone does not prove
    /// that all preceding ranges were inspected.
    pub fn read_range(
        &self,
        policy: &Policy,
        now: i64,
        offset: u64,
        maximum_bytes: usize,
    ) -> Result<TextRead, String> {
        self.read_bounded(policy, now, offset, maximum_bytes, MAX_TEXT_BYTES)
    }

    /// Read a bounded range on behalf of the application's own progressive analysis.
    ///
    /// The same reader, the same pinned handle, the same policy check and the same coverage
    /// arithmetic; the only difference is the ceiling the caller's range is validated against. A
    /// model never chooses this ceiling — the analysis budget does — and a request above
    /// [`MAX_ANALYSIS_RANGE_BYTES`] is still refused rather than honoured.
    pub fn read_analysis_range(
        &self,
        policy: &Policy,
        now: i64,
        offset: u64,
        maximum_bytes: usize,
    ) -> Result<TextRead, String> {
        self.read_bounded(policy, now, offset, maximum_bytes, MAX_ANALYSIS_RANGE_BYTES)
    }

    /// Read the complete pinned source for an application-owned whole-source analysis.
    ///
    /// The ordinary [`MAX_TEXT_BYTES`] and [`MAX_ANALYSIS_RANGE_BYTES`] limits remain in
    /// force for tools and progressive ranges. This method is only for the application's
    /// own whole-source-first request and refuses anything above the finite safety ceiling
    /// [`MAX_ANALYSIS_SOURCE_BYTES`]; the caller still measures the real context budget
    /// before deciding whether the complete text is sent in one provider request.
    pub fn read_analysis_source(&self, policy: &Policy, now: i64) -> Result<TextRead, String> {
        self.validate(policy, now)?;
        let total = self.total_bytes();
        if total > MAX_ANALYSIS_SOURCE_BYTES as u64 {
            return Err(
                "The original exceeds the application whole-source read safety ceiling.".into(),
            );
        }
        let maximum_bytes = (total as usize).max(4);
        self.read_bounded(policy, now, 0, maximum_bytes, MAX_ANALYSIS_SOURCE_BYTES)
    }

    fn read_bounded(
        &self,
        policy: &Policy,
        now: i64,
        offset: u64,
        maximum_bytes: usize,
        ceiling: usize,
    ) -> Result<TextRead, String> {
        self.validate(policy, now)?;
        let mut file = self
            .file
            .lock()
            .map_err(|_| "The original reader is unavailable.")?;
        if !same_metadata(
            &self.metadata,
            &file.metadata().map_err(|error| error.to_string())?,
        ) {
            return Err("The selected original changed; send a new request.".into());
        }
        let total_bytes = self.metadata.len();
        if !(4..=ceiling).contains(&maximum_bytes) || offset > total_bytes {
            return Err("Invalid original text range or byte limit.".into());
        }
        let scent = self.resolve_encoding(&mut file)?;
        let expected = (total_bytes - offset).min(maximum_bytes as u64 + 1);
        file.seek(SeekFrom::Start(offset))
            .map_err(|error| error.to_string())?;
        let mut bytes = Vec::new();
        (&mut *file)
            .take(maximum_bytes as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if !same_metadata(
            &self.metadata,
            &file.metadata().map_err(|error| error.to_string())?,
        ) {
            return Err("The original changed during reading; send a new request.".into());
        }
        if bytes.len() as u64 != expected {
            return Err("The original changed during reading; send a new request.".into());
        }
        self.validate_path()?;
        let (text, consumed) = decode_range(&bytes, offset, total_bytes, maximum_bytes, &scent)?;
        let source_bytes = (scent.name != "utf-8" || text.as_bytes() != &bytes[..consumed])
            .then(|| bytes[..consumed].to_vec());
        let next_offset = offset + consumed as u64;
        let eof = next_offset == total_bytes;
        Ok(TextRead {
            text,
            encoding: scent.name.to_string(),
            source_bytes,
            truncated: !eof,
            start_offset: offset,
            next_offset,
            total_bytes,
            eof,
        })
    }
}

// Walk the canonical path with directory handles. Neither a swapped parent symlink nor
// a final symlink can redirect the read; nonblocking open avoids waiting on a swapped FIFO.
#[cfg(unix)]
fn open_checked(path: &Path) -> Result<File, String> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;

    let mut file = File::open("/").map_err(|error| error.to_string())?;
    let mut parts = path.components().peekable();
    if parts.next() != Some(Component::RootDir) {
        return Err("Expected an absolute original path.".into());
    }
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err("Invalid original path component.".into());
        };
        let name = CString::new(name.as_bytes()).map_err(|error| error.to_string())?;
        let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        if parts.peek().is_some() {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: the directory fd and NUL-terminated component live through the call.
        let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        // SAFETY: a successful openat returned a newly owned descriptor.
        file = unsafe { File::from_raw_fd(fd) };
    }
    Ok(file)
}

#[cfg(windows)]
fn open_checked(path: &Path) -> Result<File, String> {
    use std::ffi::{OsString, c_void};
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Component, Prefix};

    if !matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    ) {
        return Err("Only local drive paths are supported for original analysis.".into());
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(
            file: *mut c_void,
            buffer: *mut u16,
            length: u32,
            flags: u32,
        ) -> u32;
    }
    // FILE_FLAG_OPEN_REPARSE_POINT: do not follow a final reparse point.
    //
    // FILE_SHARE_DELETE is deliberate. Without it this read handle blocks a rename over the same
    // name for the life of the handle, so replacing a working copy while its analysis is still open
    // fails with "Access is denied" — a user cannot promote a reviewed change until the session is
    // dropped. The handle still refers to the file it opened, and the caller's identity recheck
    // compares that handle with the path, so a substituted name is still detected.
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(0x00200000)
        .open(path)
        .map_err(|error| error.to_string())?;
    let mut buffer = vec![0u16; 32768];
    // SAFETY: file handle and writable buffer are valid for the duration of the call.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    } as usize;
    if length == 0 || length >= buffer.len() {
        return Err("Cannot verify the opened original's final path.".into());
    }
    let opened = PathBuf::from(OsString::from_wide(&buffer[..length]));
    if opened != path {
        return Err("The opened original resolved to another path.".into());
    }
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn open_checked(_path: &Path) -> Result<File, String> {
    Err("Guarded original reading is unavailable on this platform.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn selected_original_is_read_without_copy_and_with_a_strict_byte_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.txt");
        let content = "a".repeat(MAX_TEXT_BYTES + 32);
        std::fs::write(&path, &content).unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        let result = target.read(&policy, 0).unwrap();
        assert_eq!(result.text.len(), MAX_TEXT_BYTES);
        assert!(result.truncated);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn legacy_and_wide_encodings_preserve_raw_coverage_and_original() {
        let dir = tempfile::tempdir().unwrap();
        let policy = Policy::for_user_profile(None);
        let text = "Příliš žluťoučký kůň. Šířka: 42.\r\n".repeat(300);
        let (windows, _, errors) = encoding_rs::WINDOWS_1250.encode(&text);
        assert!(!errors);
        let mut wide = vec![0xff, 0xfe];
        for unit in text.encode_utf16() {
            wide.extend_from_slice(&unit.to_le_bytes());
        }
        for (label, bytes) in [
            ("windows-1250", windows.into_owned()),
            ("", wide),
            ("cp852", vec![0x9f, b'a', b'u']),
        ] {
            let path = dir.path().join("legacy.cmd");
            std::fs::write(&path, &bytes).unwrap();
            let target = TextTarget::capture_with_encoding(&path, &policy, 0, label).unwrap();
            let mut offset = 0;
            let mut decoded = String::new();
            let mut raw = Vec::new();
            let mut fingerprint = crate::content_identity::ContentFingerprint::new();
            loop {
                let range = target.read_range(&policy, 0, offset, 127).unwrap();
                assert_eq!(range.start_offset, offset);
                assert!(range.text.len() <= 127);
                assert!(range.next_offset > offset);
                assert_eq!(
                    range.next_offset - offset,
                    range.original_bytes().len() as u64
                );
                raw.extend_from_slice(range.original_bytes());
                fingerprint.extend(range.original_bytes());
                decoded.push_str(&range.text);
                offset = range.next_offset;
                if range.eof {
                    break;
                }
            }
            assert_eq!(raw, bytes);
            assert_eq!(decoded, if label == "cp852" { "čau" } else { &text });
            assert_eq!(
                target
                    .verify_content(&fingerprint, &policy, 0)
                    .unwrap()
                    .delivered_bytes(),
                bytes.len() as u64
            );
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn automatic_detection_accepts_legacy_windows_script() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run.cmd");
        let text = "@echo off\r\nREM Příliš žluťoučký kůň. Šířka: 42.\r\n".repeat(20);
        let (bytes, _, errors) = encoding_rs::WINDOWS_1250.encode(&text);
        assert!(!errors);
        std::fs::write(&path, &bytes).unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        let range = target.read(&policy, 0).unwrap();
        assert!(range.eof);
        assert!(range.text.starts_with("@echo off\r\n"));
        assert_ne!(range.encoding, "utf-8");
        assert_eq!(range.original_bytes(), bytes.as_ref());
    }

    #[test]
    fn bounded_ranges_reconstruct_large_utf8_original_without_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.log");
        let content = format!(
            "START\n{}ž🙂\nMIDDLE\n{}\nEND",
            "a".repeat(MAX_TEXT_BYTES - 7),
            "b".repeat(MAX_TEXT_BYTES * 6)
        );
        std::fs::write(&path, &content).unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        let mut offset = 0;
        let mut reconstructed = String::new();
        let mut blocks = 0;
        loop {
            let block = target
                .read_range(&policy, 0, offset, MAX_TEXT_BYTES)
                .unwrap();
            assert_eq!(block.start_offset, offset);
            assert_eq!(block.total_bytes, content.len() as u64);
            assert_eq!(block.next_offset - offset, block.text.len() as u64);
            assert!(block.text.len() <= MAX_TEXT_BYTES);
            if blocks == 0 {
                assert_eq!(block.next_offset, (MAX_TEXT_BYTES - 1) as u64);
            }
            reconstructed.push_str(&block.text);
            blocks += 1;
            assert_eq!(block.eof, !block.truncated);
            if block.eof {
                assert_eq!(block.next_offset, content.len() as u64);
                break;
            }
            assert!(block.next_offset > offset);
            offset = block.next_offset;
            assert!(blocks < 20);
        }
        assert!(blocks > 4);
        assert_eq!(reconstructed, content);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn ranges_handle_empty_eof_invalid_offsets_and_utf8_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report");
        let policy = Policy::for_user_profile(None);
        std::fs::write(&path, "").unwrap();
        let empty = TextTarget::capture(&path, &policy, 0).unwrap();
        let result = empty.read_range(&policy, 0, 0, 4).unwrap();
        assert!(result.eof);
        assert!(result.text.is_empty());
        assert_eq!(result.next_offset, 0);
        assert!(empty.read_range(&policy, 0, 1, 4).is_err());
        drop(empty);

        std::fs::write(&path, "a🙂b").unwrap();
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        let first = target.read_range(&policy, 0, 0, 4).unwrap();
        assert_eq!(first.text, "a");
        assert_eq!(first.next_offset, 1);
        let second = target.read_range(&policy, 0, 1, 4).unwrap();
        assert_eq!(second.text, "🙂");
        assert_eq!(second.next_offset, 5);
        let last = target.read_range(&policy, 0, 5, 4).unwrap();
        assert_eq!(last.text, "b");
        assert!(last.eof);
        let end = target.read_range(&policy, 0, 6, 4).unwrap();
        assert!(end.eof);
        assert!(end.text.is_empty());
        for offset in [2, 3, 4, 7, u64::MAX] {
            assert!(target.read_range(&policy, 0, offset, 4).is_err());
        }
        for limit in [0, 3, MAX_TEXT_BYTES + 1] {
            assert!(target.read_range(&policy, 0, 0, limit).is_err());
        }
    }

    /// The progressive-analysis entry point reads the same file through the same checks, with one
    /// difference: the ceiling its caller's budget may reach. The ordinary tool read keeps its own.
    #[test]
    fn an_analysis_range_reads_past_the_tool_ceiling_and_stops_at_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.log");
        let policy = Policy::for_user_profile(None);
        let body = "řádek přepisu o programování v jazyce C\n".repeat(1_500);
        assert!(
            body.len() < MAX_ANALYSIS_RANGE_BYTES,
            "the fixture must fit one analysis range: {}",
            body.len()
        );
        std::fs::write(&path, &body).unwrap();

        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        // The ordinary read refuses a range above its own ceiling.
        assert!(
            target
                .read_range(&policy, 0, 0, MAX_TEXT_BYTES + 1)
                .is_err()
        );
        // The analysis read is allowed one, and the returned bytes are the ones asked for.
        let wide = MAX_TEXT_BYTES * 2;
        let read = target
            .read_analysis_range(&policy, 0, 0, wide)
            .expect("an analysis range above the tool ceiling is allowed");
        assert!(
            read.next_offset > MAX_TEXT_BYTES as u64,
            "the read went past the ordinary tool ceiling: {}",
            read.next_offset
        );
        assert!(read.next_offset <= wide as u64);
        assert_eq!(read.total_bytes, body.len() as u64);
        assert!(!read.eof);
        // The decoded text is a prefix of the original; a boundary that split a character is
        // trimmed back, so the span and the text agree without inventing bytes.
        assert_eq!(&body[..read.next_offset as usize], read.text);
        // The ceiling itself is still a ceiling, and an impossible range is refused.
        assert!(
            target
                .read_analysis_range(&policy, 0, 0, MAX_ANALYSIS_RANGE_BYTES + 1)
                .is_err()
        );
        assert!(target.read_analysis_range(&policy, 0, 0, 3).is_err());
        // The whole source can be read in one request when the caller's budget allows it.
        let whole = target
            .read_analysis_range(&policy, 0, 0, body.len())
            .expect("the whole source fits the analysis ceiling");
        assert!(whole.eof);
        assert_eq!(whole.text, body);
    }

    /// A range read on the analysis path is still refused when the policy does not permit the read,
    /// which is the check that must never be weakened to make a larger read possible.
    #[test]
    fn an_analysis_range_still_requires_the_read_permission() {
        let allowed = tempfile::tempdir().unwrap();
        let path = allowed.path().join("permitted.log");
        std::fs::write(&path, "a".repeat(20_000)).unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        // A policy that grants nothing reaches the same reader and must be refused.
        let denying = Policy::restrictive();
        let refused = target.read_analysis_range(&denying, 0, 0, 16_384);
        assert!(refused.is_err(), "an analysis range must check policy");
        assert!(
            target.read_analysis_range(&policy, 0, 0, 16_384).is_ok(),
            "and the permitted policy still reads"
        );
    }

    #[test]
    fn subsequent_ranges_recheck_policy_and_original_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report");
        let policy = Policy::for_user_profile(None);
        std::fs::write(&path, "abcdefgh").unwrap();
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        let first = target.read_range(&policy, 0, 0, 4).unwrap();
        assert_eq!(first.text, "abcd");
        assert!(
            target
                .read_range(&Policy::restrictive(), 0, first.next_offset, 4)
                .is_err()
        );
        std::fs::write(&path, "changed length").unwrap();
        assert!(target.read_range(&policy, 0, first.next_offset, 4).is_err());
    }

    #[test]
    fn a_reviewed_range_checks_the_outgoing_bytes_across_fingerprint_blocks() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report.txt");
        let boundary = crate::content_identity::VERIFY_CHUNK;
        std::fs::write(&path, "x".repeat(boundary - 2) + "0123456789").unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        let (_, fingerprint) = target
            .checkpoint_identity(&policy, 0, target.total_bytes())
            .unwrap();
        let mut range = target
            .read_range(&policy, 0, (boundary - 4) as u64, 10)
            .unwrap();
        assert_eq!(range.text, "xx01234567");
        target
            .verify_reviewed_range(&fingerprint, &range, &policy, 0)
            .unwrap();
        range.text.replace_range(0..1, "z");
        assert!(
            target
                .verify_reviewed_range(&fingerprint, &range, &policy, 0)
                .is_err()
        );
    }

    #[test]
    fn changed_files_and_revoked_access_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.txt");
        std::fs::write(&path, "original").unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        assert!(target.read(&Policy::restrictive(), 0).is_err());
        std::fs::write(&path, "different content").unwrap();
        assert!(target.read(&policy, 0).is_err());
    }

    #[test]
    fn ordinary_text_is_recognized_by_content_not_extension() {
        let dir = tempfile::tempdir().unwrap();
        let policy = Policy::for_user_profile(None);
        for name in [
            "fstab",
            "hosts",
            "Makefile",
            "service.conf",
            "unknown.custom",
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, "ordinary text\n").unwrap();
            let target = TextTarget::capture(&path, &policy, 0).unwrap();
            assert_eq!(target.read(&policy, 0).unwrap().text, "ordinary text\n");
        }
        let path = dir.path().join("opaque");
        std::fs::write(&path, b"abc\0def").unwrap();
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        assert!(target.read(&policy, 0).is_err());
    }

    #[test]
    fn sensitive_names_and_binary_data_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let policy = Policy::for_user_profile(None);
        for name in [
            "credentials.json",
            ".env",
            "private-key.txt",
            "shadow",
            "gshadow",
            "server.key",
            "krb5.keytab",
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, "test").unwrap();
            assert!(TextTarget::capture(&path, &policy, 0).is_err());
        }
        let path = dir.path().join("binary.txt");
        std::fs::write(&path, b"abc\0def").unwrap();
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        assert!(target.read(&policy, 0).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn replacing_a_selected_file_with_a_symlink_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.txt");
        let other = dir.path().join("other.txt");
        std::fs::write(&path, "original").unwrap();
        std::fs::write(&other, "not authorized").unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        assert!(target.read(&policy, 0).is_err());
        assert!(TextTarget::capture(&path, &policy, 0).is_err());
    }

    /// A range checkpoint must not survive a rewrite that hides itself behind
    /// the same size and the same restored modification time. Truncating in
    /// place keeps the inode, so only a change time can reveal it on Unix.
    #[cfg(unix)]
    #[test]
    fn an_in_place_rewrite_with_restored_size_and_time_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.txt");
        std::fs::write(&path, "first record\n").unwrap();
        let policy = Policy::for_user_profile(None);
        let captured = std::fs::metadata(&path).unwrap().modified().unwrap();
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        assert_eq!(target.read(&policy, 0).unwrap().text, "first record\n");
        // Rewrite in place so the inode is unchanged, then restore the
        // modification time. Some filesystems store a coarse change time, so
        // wait for a boundary until the fixture has actually moved on; without
        // that the fixture would be indistinguishable from an untouched file
        // and the test would prove nothing.
        let changed = |path: &Path| {
            std::fs::metadata(path).unwrap().ctime().to_string()
                + &std::fs::metadata(path).unwrap().ctime_nsec().to_string()
        };
        let captured_change = changed(&path);
        for _ in 0..40 {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .write_all(b"OTHER record\n")
                .unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(captured)
                .unwrap();
            if changed(&path) != captured_change {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_ne!(
            changed(&path),
            captured_change,
            "the fixture needs a filesystem that records a change time"
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            target.total_bytes(),
            "the fixture must not change the size"
        );
        let refused = target.read_range(&policy, 0, 0, 64).err().unwrap();
        assert!(refused.contains("changed"), "{refused}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "OTHER record\n");
    }
    #[test]
    fn whole_source_analysis_read_returns_over_1_mib_complete_with_safety_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("whole.txt");
        let body = format!(
            "BEGIN-ž🙂\n{}\nMIDDLE\n{}\nEND-س",
            "a".repeat(700_000),
            "b".repeat(700_000)
        );
        assert!(body.len() > 1024 * 1024);
        std::fs::write(&path, &body).unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        let whole = target.read_analysis_source(&policy, 0).unwrap();
        assert!(whole.eof && !whole.truncated);
        assert_eq!(whole.start_offset, 0);
        assert_eq!(whole.next_offset, body.len() as u64);
        assert!(whole.text.starts_with("BEGIN-ž🙂"));
        assert!(whole.text.contains("MIDDLE"));
        assert!(whole.text.ends_with("END-س"));
        // The model-facing bounded reader still refuses to hand over more than 8 KiB.
        assert!(target.read(&policy, 0).unwrap().truncated);
    }
}
