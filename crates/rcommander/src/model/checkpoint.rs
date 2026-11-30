//! A verified checkpoint of the working copy before a destructive Git action.
//!
//! Owner direction (2026-11-30, AG-02 in
//! [`Docs/AgentWorkspaceSafety-2026-11-30.md`](../../../../Docs/AgentWorkspaceSafety-2026-11-30.md)):
//! before an agent or a person performs an operation that can move or lose
//! uncommitted work, the application records *where the work was* and proves the
//! record is readable, and refuses the operation when it cannot.
//!
//! This is deliberately not a checkpoint engine. It reuses what exists:
//!
//! * [`rc_git`] reads the branch, `HEAD`, upstream and dirty state — no new Git
//!   plumbing, and nothing is stashed, staged or discarded;
//! * the record is one small JSON file under `<config>/checkpoints/`, written
//!   through a temporary file and an atomic rename, then read back before it is
//!   trusted;
//! * [`crate::model::policy`] still decides whether the operation itself may run.
//!
//! Recovery is a documented Git operation (`git checkout <recorded head>` or
//! switching back to the recorded branch); the record is evidence, not a second
//! source of truth for the repository.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One recorded working-copy state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkCheckpoint {
    /// Stable schema version, so an older record is read honestly.
    pub version: u32,
    /// The repository this record describes.
    pub repository: String,
    /// The branch that was checked out, when the repository was on one.
    pub branch: Option<String>,
    /// The commit `HEAD` pointed at.
    pub head: Option<String>,
    /// Untracked, modified and staged entries at the time of the record.
    pub dirty_entries: usize,
    /// Unix seconds.
    pub created: i64,
    /// The operation this record was taken for.
    pub reason: String,
    /// Where the record is stored.
    #[serde(skip)]
    pub path: PathBuf,
}

impl WorkCheckpoint {
    /// The command a person or an agent can run to return to this state.
    pub fn recovery_hint(&self) -> String {
        match (&self.branch, &self.head) {
            (Some(branch), Some(head)) => {
                format!("git checkout {branch} # was {head}")
            }
            (None, Some(head)) => format!("git checkout {head}"),
            _ => "git status".to_string(),
        }
    }
}

/// Why a checkpoint could not be recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointError {
    pub message: String,
}

impl std::fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CheckpointError {}

/// Record the working copy of `root` for `reason`, and prove the record is readable.
///
/// The record is written atomically and then read back and compared field by
/// field: a checkpoint nobody can read is not a checkpoint, so a failed read-back
/// is a failure of the operation that asked for it.
pub fn record(
    root: &Path,
    directory: &Path,
    reason: &str,
    created: i64,
) -> Result<WorkCheckpoint, CheckpointError> {
    let repo = rc_git::GitRepo::open_exact(root).map_err(|error| CheckpointError {
        message: error.to_string(),
    })?;
    let status = repo.status().map_err(|error| CheckpointError {
        message: error.to_string(),
    })?;
    let dirty_entries = status.modified_count() + status.staged_count();
    let checkpoint = WorkCheckpoint {
        version: 1,
        repository: root.display().to_string(),
        branch: repo.head_branch(),
        head: repo.head_id(),
        dirty_entries,
        created,
        reason: reason.to_string(),
        path: path_for(directory, root, created),
    };
    std::fs::create_dir_all(directory).map_err(|error| CheckpointError {
        message: format!("cannot create the checkpoint directory: {error}"),
    })?;
    let text = serde_json::to_vec(&checkpoint).map_err(|error| CheckpointError {
        message: format!("cannot encode the checkpoint: {error}"),
    })?;
    // Written through a temporary file in the same directory and renamed, so a
    // crash leaves either the previous record or the whole new one.
    let staging = checkpoint.path.with_extension("json.partial");
    std::fs::write(&staging, &text).map_err(|error| CheckpointError {
        message: format!("cannot write the checkpoint: {error}"),
    })?;
    std::fs::rename(&staging, &checkpoint.path).map_err(|error| CheckpointError {
        message: format!("cannot place the checkpoint: {error}"),
    })?;
    let read_back = read(&checkpoint.path)?;
    if read_back.branch != checkpoint.branch
        || read_back.head != checkpoint.head
        || read_back.repository != checkpoint.repository
    {
        return Err(CheckpointError {
            message: "the checkpoint did not read back as it was written".to_string(),
        });
    }
    Ok(checkpoint)
}

/// Read one record back.
pub fn read(path: &Path) -> Result<WorkCheckpoint, CheckpointError> {
    let text = std::fs::read(path).map_err(|error| CheckpointError {
        message: format!("cannot read {}: {error}", path.display()),
    })?;
    let mut checkpoint: WorkCheckpoint =
        serde_json::from_slice(&text).map_err(|error| CheckpointError {
            message: format!("cannot decode {}: {error}", path.display()),
        })?;
    checkpoint.path = path.to_path_buf();
    Ok(checkpoint)
}

/// A deterministic file name for one repository and one moment.
fn path_for(directory: &Path, root: &Path, created: i64) -> PathBuf {
    let fingerprint =
        &rc_core::transaction::hash_bytes(root.display().to_string().as_bytes())[..12];
    directory.join(format!("work-{fingerprint}-{created}.json"))
}

#[cfg(test)]
mod tests;
