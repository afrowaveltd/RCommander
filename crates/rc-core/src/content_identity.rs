//! Content identity for a pinned original, so a rewritten file cannot be analysed as if it were the
//! file that was captured.
//!
//! The metadata check in [`crate::original_text`] is necessary but not sufficient. A writer can
//! rewrite bytes in place, keep the size, and restore the modification time. On a file system with a
//! coarse change time the replacement lands inside the same tick and nothing about the metadata
//! moves at all; on Windows there is no change time to compare in the first place. The handle stays
//! the same, so the reader then returns the *new* bytes while reporting the *pinned* identity.
//!
//! A content fingerprint closes that gap. Nothing here is a guess about the file: the fingerprint
//! covers exactly the bytes a reader has already delivered, in order, and verification re-reads
//! those same bytes through the same guarded handle and compares them block by block.
//!
//! # What a verification proves
//!
//! The limits are the point of this module, so they are stated rather than implied:
//!
//! * At or below [`FULL_VERIFY_BYTES`] **every** delivered byte is re-read and compared. A change
//!   anywhere in the delivered prefix is detected, including one with the metadata restored.
//! * Above it, only the head and tail windows are re-read, and the returned [`Coverage`] says so. A
//!   change in the unverified middle of a very large prefix is **not** detected by that check.
//!   Pretending otherwise would be a false claim, so the type carries the difference.
//! * Verification compares what was delivered with what the file holds *now*. A writer that changes
//!   the file after the comparison and before the next read is not caught by that comparison; it is
//!   caught by the next one. That race is inherent to reading a file another process may be
//!   writing, and it is why verification happens at checkpoints rather than once at the start.
//!
//! Verification never copies the file, never writes, and never seeks outside the pinned handle. Its
//! cost is one re-read of a bounded prefix per checkpoint, in [`VERIFY_CHUNK`] blocks.

use sha2::{Digest, Sha256};

/// The largest prefix a verification re-reads in full.
pub const FULL_VERIFY_BYTES: u64 = 64 * 1024 * 1024;

/// The head window re-read when the prefix is larger than [`FULL_VERIFY_BYTES`].
pub const VERIFY_HEAD_BYTES: u64 = 4 * 1024 * 1024;

/// The tail window re-read when the prefix is larger than [`FULL_VERIFY_BYTES`].
pub const VERIFY_TAIL_BYTES: u64 = 4 * 1024 * 1024;

/// The block size a fingerprint is kept in, and the read size used to verify it.
pub const VERIFY_CHUNK: usize = 64 * 1024;

/// How much of the delivered prefix one verification compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    /// Every delivered byte was compared.
    Full { bytes: u64 },
    /// Only these windows were compared; the middle of the prefix was not.
    Windows { head: u64, tail: u64, bytes: u64 },
}

impl Coverage {
    /// How many delivered bytes were compared.
    pub fn verified_bytes(self) -> u64 {
        match self {
            Coverage::Full { bytes } => bytes,
            Coverage::Windows { head, tail, .. } => head.saturating_add(tail),
        }
    }

    /// How many delivered bytes were not compared.
    pub fn unverified_bytes(self) -> u64 {
        match self {
            Coverage::Full { .. } => 0,
            Coverage::Windows { head, tail, bytes } => {
                bytes.saturating_sub(head.saturating_add(tail))
            }
        }
    }

    /// True only when the whole delivered prefix was compared.
    pub fn is_complete(self) -> bool {
        matches!(self, Coverage::Full { .. })
    }

    /// The delivered prefix size this coverage describes.
    pub fn delivered_bytes(self) -> u64 {
        match self {
            Coverage::Full { bytes } | Coverage::Windows { bytes, .. } => bytes,
        }
    }
}

/// One block of delivered bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Block {
    /// Byte offset in the file.
    pub(crate) offset: u64,
    /// Byte length of this block.
    pub(crate) length: u64,
    /// Digest of exactly these bytes.
    pub(crate) digest: [u8; 32],
}

/// A running record of the bytes one reader has delivered, in the order it delivered them.
///
/// Kept per [`VERIFY_CHUNK`] block, so a verification compares exactly the blocks it re-reads. It
/// holds no handle and no file data: only digests and counts.
#[derive(Clone, PartialEq, Eq)]
pub struct ContentFingerprint {
    blocks: Vec<Block>,
    /// Bytes of the block in progress, kept only until that block is complete.
    pending: Vec<u8>,
    bytes: u64,
}

impl Default for ContentFingerprint {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for ContentFingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContentFingerprint")
            .field("bytes", &self.bytes)
            .field("blocks", &self.blocks.len())
            .field(
                "block_bytes",
                &(self.blocks.len() as u64 * VERIFY_CHUNK as u64),
            )
            .finish()
    }
}

impl ContentFingerprint {
    pub fn new() -> Self {
        ContentFingerprint {
            blocks: Vec::new(),
            pending: Vec::new(),
            bytes: 0,
        }
    }

    /// Add the next delivered bytes. They must arrive in reading order.
    pub fn extend(&mut self, delivered: &[u8]) {
        self.bytes = self.bytes.saturating_add(delivered.len() as u64);
        let mut rest = delivered;
        while !rest.is_empty() {
            let room = VERIFY_CHUNK - self.pending.len();
            let take = room.min(rest.len());
            self.pending.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.pending.len() == VERIFY_CHUNK {
                self.push_block();
            }
        }
    }

    fn push_block(&mut self) {
        let offset = self.blocks.len() as u64 * VERIFY_CHUNK as u64;
        let digest = digest(&self.pending);
        self.blocks.push(Block {
            offset,
            length: self.pending.len() as u64,
            digest,
        });
        self.pending.clear();
    }

    /// How many bytes have been delivered to this fingerprint.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// True when nothing has been delivered, so nothing can be stale.
    pub fn is_empty(&self) -> bool {
        self.bytes == 0
    }

    /// How many blocks this fingerprint is kept in.
    pub fn blocks(&self) -> usize {
        self.blocks.len() + usize::from(!self.pending.is_empty())
    }

    pub(crate) fn blocks_covering(&self, start: u64, end: u64) -> impl Iterator<Item = Block> + '_ {
        let chunk = VERIFY_CHUNK as u64;
        let first = (start / chunk) as usize;
        let after = (end.div_ceil(chunk) as usize).min(self.blocks());
        (first..after).map(move |index| {
            self.blocks.get(index).copied().unwrap_or_else(|| Block {
                offset: index as u64 * chunk,
                length: self.pending.len() as u64,
                digest: digest(&self.pending),
            })
        })
    }

    /// The blocks a verification of this fingerprint compares, given its limit.
    ///
    /// `full` compares every block. Otherwise the head window `[0, head)` and the tail window
    /// `[bytes - tail, bytes)` are compared, and everything between them is left unexamined — which
    /// is exactly what the returned [`Coverage`] reports to the caller.
    pub(crate) fn blocks_for(&self, full: bool, head: u64, tail: u64) -> (Vec<Block>, Coverage) {
        let pending_block = (!self.pending.is_empty()).then(|| Block {
            offset: self.blocks.len() as u64 * VERIFY_CHUNK as u64,
            length: self.pending.len() as u64,
            digest: digest(&self.pending),
        });
        let all: Vec<Block> = self.blocks.iter().copied().chain(pending_block).collect();
        if full {
            return (all, Coverage::Full { bytes: self.bytes });
        }
        let tail_start = self.bytes.saturating_sub(tail);
        let wanted: Vec<Block> = all
            .into_iter()
            .filter(|block| block.offset < head || block.offset + block.length > tail_start)
            .collect();
        (
            wanted,
            Coverage::Windows {
                head: head.min(self.bytes),
                tail: tail.min(self.bytes),
                bytes: self.bytes,
            },
        )
    }
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

/// The error a caller reports when the delivered bytes are no longer what the file holds.
pub fn changed() -> String {
    "The selected original changed during analysis; the saved position was discarded.".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fingerprint of delivered bytes keeps the exact prefix, in blocks, across arbitrary
    /// delivery boundaries.
    #[test]
    fn delivery_boundaries_do_not_change_the_fingerprint() {
        let total = VERIFY_CHUNK * 2 + 100;
        let body: Vec<u8> = (0..total).map(|index| (index % 251) as u8).collect();
        let mut whole = ContentFingerprint::new();
        whole.extend(&body);
        let mut split = ContentFingerprint::new();
        for piece in body.chunks(7_919) {
            split.extend(piece);
        }
        assert_eq!(whole.bytes(), total as u64);
        assert_eq!(split.bytes(), total as u64);
        assert_eq!(whole.blocks(), split.blocks());
        let (left, _) = whole.blocks_for(true, 0, 0);
        let (right, _) = split.blocks_for(true, 0, 0);
        assert_eq!(left, right, "the same bytes give the same blocks");
        assert_eq!(left.len(), 3);
        assert_eq!(left[0].offset, 0);
        assert_eq!(left[0].length, VERIFY_CHUNK as u64);
        assert_eq!(left[2].offset, VERIFY_CHUNK as u64 * 2);
        assert_eq!(left[2].length, 100);
        assert_eq!(left[2].offset + left[2].length, total as u64);
    }

    /// A block digest is sensitive to a single changed byte anywhere in the block.
    #[test]
    fn a_single_changed_byte_changes_its_block() {
        let mut base = vec![b'a'; 1_000];
        let original = digest(&base);
        for index in [0usize, 500, 999] {
            base[index] = b'b';
            assert_ne!(digest(&base), original, "{index}");
            base[index] = b'a';
        }
        assert_eq!(digest(&base), original);
    }

    /// A small prefix is compared in full; a large one reports the windows it compared and how much
    /// it did not.
    #[test]
    fn a_large_prefix_reports_the_windows_it_compared() {
        let mut fingerprint = ContentFingerprint::new();
        fingerprint.extend(&vec![
            7u8;
            (FULL_VERIFY_BYTES + VERIFY_CHUNK as u64) as usize
        ]);
        let (blocks, coverage) =
            fingerprint.blocks_for(false, VERIFY_HEAD_BYTES, VERIFY_TAIL_BYTES);
        assert!(!coverage.is_complete());
        assert_eq!(
            coverage.delivered_bytes(),
            FULL_VERIFY_BYTES + VERIFY_CHUNK as u64
        );
        assert!(coverage.unverified_bytes() > 0);
        assert!(!blocks.is_empty());
        // Every compared block is either inside the head window or the tail window.
        let tail_start = coverage.delivered_bytes() - VERIFY_TAIL_BYTES;
        for block in &blocks {
            assert!(
                block.offset < VERIFY_HEAD_BYTES || block.offset + block.length > tail_start,
                "{block:?}"
            );
        }
        // The full comparison covers everything.
        let (all, coverage) = fingerprint.blocks_for(true, 0, 0);
        assert!(coverage.is_complete());
        assert_eq!(coverage.unverified_bytes(), 0);
        assert_eq!(all.len(), fingerprint.blocks());
    }

    #[test]
    fn an_empty_fingerprint_compares_nothing() {
        let fingerprint = ContentFingerprint::new();
        assert!(fingerprint.is_empty());
        assert_eq!(fingerprint.bytes(), 0);
        assert_eq!(fingerprint.blocks(), 0);
        let (blocks, coverage) = fingerprint.blocks_for(true, 0, 0);
        assert!(blocks.is_empty());
        assert_eq!(coverage, Coverage::Full { bytes: 0 });
    }
}
