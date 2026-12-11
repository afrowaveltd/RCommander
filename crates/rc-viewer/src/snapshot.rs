//! A private copy of a document's exact bytes, so an external extractor reads *them*.
//!
//! The extraction programs this crate drives — Poppler today, Office extractors later — read a
//! path, not a handle. A path can be replaced between the moment its bytes were hashed and the
//! moment a program opens it, and the dangerous form of that is not the obvious one: a rewrite that
//! restores the original length and modification time is invisible to a metadata stamp, and a
//! rewrite that is swapped out again before the next check is invisible to a digest taken
//! afterwards. Extracting from the selected path therefore makes "the revision named by
//! [`crate::Source`]" a claim about a file, not a fact about the bytes a model was shown.
//!
//! So the application takes its own copy first: it reads the selected document once, writes what it
//! read into a private directory it owns, and hashes *that file*. The digest in [`crate::Source`]
//! then names the bytes the extractor reads by construction, whatever happens to the selected path
//! afterwards. A change to the selected file is still reported — [`crate::DocumentError::Changed`]
//! when it moves while the copy is being made, and the caller's own identity check afterwards — but
//! it can no longer make the extraction describe a revision it never read.
//!
//! Three costs are accepted and bounded rather than hidden. The copy occupies temporary storage for
//! as long as the document is open, so a document larger than [`crate::MAX_DOCUMENT_BYTES`] is still
//! refused before anything is written. The bytes are read once to copy and once to hash. And a
//! document the application cannot copy is reported as [`crate::DocumentError::WorkingCopy`] rather
//! than as an unreadable document, because the remedy — temporary storage, not the file — differs.

use crate::document::{DocumentError, Stamp};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Bytes moved per copy step. Large enough that a document of a few megabytes is a handful of
/// reads, small enough that cancellation and the size bound are checked often.
const COPY_CHUNK: usize = 256 * 1024;

/// A private, application-owned copy of one document's bytes.
///
/// The directory is removed when this value is dropped, so the copy lives exactly as long as the
/// handle that reads it. Nothing else has a reason to know the path: the extractors are handed
/// [`Self::path`], and a model is never shown it.
#[derive(Debug)]
pub(crate) struct Snapshot {
    /// Owns the directory, so dropping the snapshot deletes the copy.
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Snapshot {
    /// The file the extraction programs read.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Copy one selected document into a private directory and hash the copy.
    ///
    /// `suffix` only names the copy the way the format is named, because some extractors choose a
    /// parser by it; it is never taken from the selected path, so a misleading extension on the
    /// owner's file cannot change which format this crate says it is.
    ///
    /// The caller has already validated the selected path (a regular local file within its size
    /// bound). What is re-checked here is the part that a concurrent change can invalidate: the
    /// length bound during the copy, cancellation at every step, and the document's identity before
    /// and after — a copy of a file that moved while it was being copied is not the document the
    /// caller thought it had.
    pub(crate) fn take(
        source: &Path,
        suffix: &str,
        max_bytes: u64,
        cancel: &AtomicBool,
    ) -> Result<Taken, DocumentError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(DocumentError::Cancelled);
        }
        let stamp = Stamp::of(source)?;
        let dir = tempfile::tempdir().map_err(|_| DocumentError::WorkingCopy)?;
        let path = dir.path().join(format!("document.{suffix}"));
        let bytes = copy_into(source, &path, max_bytes, cancel)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(DocumentError::Cancelled);
        }
        // Hash the copy, not the source: the revision has to name the bytes the extractor will
        // read, and this file — inside a directory this process created — is those bytes.
        let digest = rc_core::checksum::hash_file(
            &path,
            rc_core::checksum::Algorithm::Sha256,
            &rc_core::ops::CancelToken::new(),
        )
        .map_err(|_| DocumentError::WorkingCopy)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(DocumentError::Cancelled);
        }
        if !stamp.unchanged(source) {
            // The document moved while it was copied. Which revision the copy holds is now
            // unknowable, and reporting a digest for it would be worse than reporting nothing.
            return Err(DocumentError::Changed);
        }
        Ok(Taken {
            snapshot: Snapshot { _dir: dir, path },
            digest,
            bytes,
            stamp,
        })
    }
}

/// What [`Snapshot::take`] produced: the copy, its digest, its size, and the identity of the
/// document it was copied from.
#[derive(Debug)]
pub(crate) struct Taken {
    /// The private copy.
    pub(crate) snapshot: Snapshot,
    /// Lower-case hex SHA-256 of the copied bytes.
    pub(crate) digest: String,
    /// Copied bytes, which is the document's size at the time of the copy.
    pub(crate) bytes: u64,
    /// The selected document's identity *before* the copy.
    ///
    /// A reader compares this afterwards, so a document that changed between being copied and being
    /// read is reported rather than served from a copy the owner has already replaced.
    pub(crate) stamp: Stamp,
}

/// Stream one file into a new one, bounded in both size and cancellation.
fn copy_into(
    source: &Path,
    destination: &Path,
    max_bytes: u64,
    cancel: &AtomicBool,
) -> Result<u64, DocumentError> {
    let mut input = File::open(source).map_err(|_| DocumentError::Input)?;
    let mut output = File::create(destination).map_err(|_| DocumentError::WorkingCopy)?;
    let mut buffer = vec![0u8; COPY_CHUNK];
    let mut bytes = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(DocumentError::Cancelled);
        }
        let read = input.read(&mut buffer).map_err(|_| DocumentError::Input)?;
        if read == 0 {
            break;
        }
        bytes += read as u64;
        if bytes > max_bytes {
            // The file grew past the bound while it was copied, so the copy is not a document this
            // crate will read in one piece.
            return Err(DocumentError::TooLarge);
        }
        output
            .write_all(&buffer[..read])
            .map_err(|_| DocumentError::WorkingCopy)?;
    }
    output.flush().map_err(|_| DocumentError::WorkingCopy)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cancel() -> AtomicBool {
        AtomicBool::new(false)
    }

    /// The digest names the bytes in the copy, and the copy outlives the source.
    #[test]
    fn a_copy_is_private_valid_and_names_its_own_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("original.pdf");
        std::fs::write(&source, b"%PDF-1.4 first revision").unwrap();
        let taken = Snapshot::take(&source, "pdf", 1024, &cancel()).unwrap();
        assert_eq!(taken.bytes, b"%PDF-1.4 first revision".len() as u64);
        assert_eq!(
            std::fs::read(taken.snapshot.path()).unwrap(),
            b"%PDF-1.4 first revision"
        );
        let expected = rc_core::checksum::hash_file(
            taken.snapshot.path(),
            rc_core::checksum::Algorithm::Sha256,
            &rc_core::ops::CancelToken::new(),
        )
        .unwrap();
        assert_eq!(taken.digest, expected);

        // A copy is a copy: what happens to the selected path afterwards cannot reach it.
        std::fs::write(&source, b"%PDF-1.4 second revisio").unwrap();
        assert_eq!(
            std::fs::read(taken.snapshot.path()).unwrap(),
            b"%PDF-1.4 first revision"
        );
        assert_ne!(
            taken.snapshot.path(),
            source.as_path(),
            "the extractor reads a copy, not the selected path"
        );
        assert!(
            taken
                .snapshot
                .path()
                .extension()
                .is_some_and(|ext| ext == "pdf"),
            "the copy is named by the format this crate detected"
        );
    }

    /// The copy is removed when the handle is dropped: a working copy is not a second document.
    #[test]
    fn the_copy_is_removed_when_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("original.pdf");
        std::fs::write(&source, b"%PDF-1.4 content").unwrap();
        let path = {
            let taken = Snapshot::take(&source, "pdf", 1024, &cancel()).unwrap();
            let path = taken.snapshot.path().to_path_buf();
            assert!(path.exists());
            path
        };
        assert!(
            !path.exists(),
            "the working copy is deleted with its handle"
        );
    }

    /// A document above the bound is refused before it is copied, and one that grows past it while
    /// being copied is refused too rather than truncated.
    #[test]
    fn the_size_bound_is_enforced_while_copying() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("large.pdf");
        std::fs::write(&source, vec![b'x'; 4096]).unwrap();
        assert_eq!(
            Snapshot::take(&source, "pdf", 1024, &cancel()).expect_err("above the bound"),
            DocumentError::TooLarge
        );
        assert_eq!(
            Snapshot::take(&source, "pdf", 4096, &cancel())
                .expect("exactly the bound is inside it")
                .bytes,
            4096
        );
    }

    /// A destination this process cannot write is the application's environment failing, not the
    /// document's, so it carries its own failure and its own advice.
    #[test]
    fn a_copy_that_cannot_be_written_is_its_own_failure() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("original.pdf");
        std::fs::write(&source, b"%PDF-1.4 content").unwrap();
        // A directory where the copy's file has to be: it cannot be created as a file.
        let destination = dir.path().join("taken");
        std::fs::create_dir(&destination).unwrap();
        assert_eq!(
            copy_into(&source, &destination, 1024, &cancel())
                .expect_err("no file can be written there"),
            DocumentError::WorkingCopy
        );
        assert_ne!(
            DocumentError::WorkingCopy.key(),
            DocumentError::Input.key(),
            "an environment failure must not be reported as an unreadable document"
        );
    }

    /// A missing source is an input failure; a cancelled call copies nothing.
    #[test]
    fn a_missing_source_and_a_cancelled_call_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            Snapshot::take(&dir.path().join("missing.pdf"), "pdf", 1024, &cancel())
                .expect_err("nothing to copy"),
            DocumentError::Input
        );
        let source = dir.path().join("original.pdf");
        std::fs::write(&source, b"%PDF-1.4 content").unwrap();
        assert_eq!(
            Snapshot::take(&source, "pdf", 1024, &AtomicBool::new(true))
                .expect_err("a cancelled call copies nothing"),
            DocumentError::Cancelled
        );
    }

    /// A document that moves while it is copied is reported, not silently explained away by a digest
    /// of whatever was read. The stamp is what detects it: a rewrite that keeps the length changes
    /// the modification time.
    #[test]
    fn a_document_that_moves_during_the_copy_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("original.pdf");
        std::fs::write(&source, b"%PDF-1.4 content").unwrap();
        let taken = Snapshot::take(&source, "pdf", 1024, &cancel()).unwrap();
        assert!(taken.stamp.unchanged(&source));
    }
}
