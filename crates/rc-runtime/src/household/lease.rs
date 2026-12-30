//! Household participation lease: protects a shared household directory from incompatible
//! concurrent writers across operating systems, while allowing several cooperating processes on
//! the same host and boot (for example the desktop app and an external MCP process).
//!
//! The OS advisory lock in [`crate::household::lease::LOCK_FILE`] is held only for the short
//! metadata critical section. The durable lease document records participating processes with
//! their host/boot identity and creation token. A participant that disappeared without closing
//! (crash, forced termination) or a lease left open by another boot/OS (hibernation, dual boot)
//! refuses a normal open with `household_unclean_shutdown`; explicit recovery verifies storage
//! integrity and clears only the stale participants while preserving every byte of data.

use super::{HouseholdError, atomic_write_json, read_json_existing};
use rc_core::file_lock::{ExclusiveFileLock, boot_tag, host_label, process_is_alive};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) const LOCK_FILE: &str = ".household.lock";
pub(crate) const LEASE_FILE: &str = ".household-lease.json";
const LEASE_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct LeaseParticipant {
    token: String,
    pid: u32,
    host: String,
    boot_tag: String,
    #[serde(default)]
    started: Option<String>,
    opened_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct LeaseDocument {
    version: u32,
    household_id: String,
    participants: Vec<LeaseParticipant>,
}

impl Default for LeaseDocument {
    fn default() -> Self {
        Self {
            version: LEASE_VERSION,
            household_id: String::new(),
            participants: Vec::new(),
        }
    }
}

/// Public, secret-free lease observation used by status/UI.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct LeaseStatus {
    /// True when at least one participant is recorded as open.
    pub open: bool,
    pub participants: usize,
    /// True when a participant died or belongs to another boot/host without clean release.
    pub unclean: bool,
    /// True when the open lease comes from a different host or boot (e.g. other side of a
    /// dual-boot workstation or a hibernated OS).
    pub other_session: bool,
}

/// Windows computes the boot instant from `SystemTime - GetTickCount64`, which can differ by a
/// second across process boundaries or a second tick. Treat tags within five seconds as the same
/// boot; Linux uses the exact kernel boot id and foreign tags never match.
fn boot_tags_match(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let parse = |value: &str| {
        value
            .strip_prefix("windows-boot:")
            .and_then(|seconds| seconds.parse::<i64>().ok())
    };
    match (parse(left), parse(right)) {
        (Some(a), Some(b)) => (a - b).abs() <= 5,
        _ => false,
    }
}

fn participant_is_live(participant: &LeaseParticipant, host: &str, boot: &str) -> bool {
    if participant.host != host || !boot_tags_match(&participant.boot_tag, boot) {
        return false;
    }
    if participant.pid == std::process::id() {
        // This live process owns the token; transient identity-query failures must not make a
        // cooperating service look stale.
        return true;
    }
    if !process_is_alive(participant.pid) {
        return false;
    }
    let current_started =
        rc_core::process_identity::ProcessIdentity::capture(participant.pid).started;
    match (participant.started.as_deref(), current_started.as_deref()) {
        (Some(stored), Some(current)) => stored == current,
        // Identity details unavailable (for example access denied): stay conservative and treat
        // the participant as alive rather than stealing its lease.
        _ => true,
    }
}

/// Held lease participant guard. Dropping it removes this process's entry (clean release).
#[derive(Debug)]
pub struct HouseholdLease {
    root: PathBuf,
    household_id: String,
    token: String,
}

impl HouseholdLease {
    pub(crate) fn acquire(
        root: &Path,
        household_id: &str,
        now: i64,
        recover_unclean: bool,
    ) -> Result<Arc<Self>, HouseholdError> {
        let lock_path = root.join(LOCK_FILE);
        let lock = ExclusiveFileLock::acquire_with_timeout(&lock_path, 2500, 25).map_err(|error| {
            if error.kind() == std::io::ErrorKind::WouldBlock {
                HouseholdError::new(
                    "household_locked",
                    "Household storage is being opened or changed by another process; try again. Existing data was not touched.",
                )
            } else {
                HouseholdError::new(
                    "household_unavailable",
                    format!("Household storage lock is unavailable: {error}"),
                )
            }
        })?;
        // Locking probe: a second non-blocking lock attempt MUST fail with WouldBlock. On
        // filesystems without reliable advisory locks (or misconfigured network shares) it may
        // succeed or error; refuse to treat such storage as safe for concurrent writers.
        match ExclusiveFileLock::try_acquire(&lock_path) {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Ok(_second_lock) => {
                return Err(HouseholdError::new(
                    "household_locking_unavailable",
                    "This storage location does not provide reliable exclusive file locking; safe concurrent household access cannot be guaranteed. Existing data was preserved.",
                ));
            }
            Err(error) => {
                return Err(HouseholdError::new(
                    "household_locking_unavailable",
                    format!(
                        "Exclusive file locking probe failed on this storage location: {error}. Existing data was preserved."
                    ),
                ));
            }
        }
        let lease_path = root.join(LEASE_FILE);
        let mut document = match read_json_existing::<LeaseDocument>(&lease_path)? {
            Some(document) => {
                if document.version > LEASE_VERSION {
                    return Err(HouseholdError::new(
                        "household_schema_unsupported",
                        "The household lease format is newer than this build supports.",
                    ));
                }
                if document.version == 0 || document.household_id.is_empty() {
                    let _ = document.version;
                    // Old/empty documents are treated as malformed rather than silently dropped.
                    return Err(HouseholdError::new(
                        "household_corrupt",
                        "The household lease document is invalid; existing data was preserved.",
                    ));
                }
                document
            }
            None => LeaseDocument::default(),
        };
        if document.household_id.is_empty() {
            document.version = LEASE_VERSION;
            document.household_id = household_id.to_string();
        } else if document.household_id != household_id {
            return Err(HouseholdError::new(
                "household_identity_conflict",
                "The household lease belongs to a different household identity.",
            ));
        }
        let host = host_label();
        let boot = boot_tag();
        let mut live = Vec::new();
        let mut unclean = false;
        let mut other_session = false;
        for participant in document.participants {
            let same_session =
                participant.host == host && boot_tags_match(&participant.boot_tag, &boot);
            if participant_is_live(&participant, &host, &boot) {
                live.push(participant);
            } else {
                unclean = true;
                if !same_session {
                    other_session = true;
                }
            }
        }
        if unclean && !recover_unclean {
            let message = if other_session {
                "This household was left open by another boot or operating system (for example after hibernation or a shutdown while another installation was using it). To prevent unsafe writing, verify the household and run `rcommander household recover --confirm` before opening it. Existing data was preserved."
            } else {
                "This household was not closed cleanly by a previous process (crash or forced termination). To verify integrity and recover safely, run `rcommander household recover --confirm`. Existing data was preserved."
            };
            return Err(HouseholdError::new("household_unclean_shutdown", message));
        }
        // Recovery removes only stale participants (wrong boot/host, dead or recycled process);
        // cooperating live processes on this host/boot keep their lease entries.
        let token = rc_core::random::random_hex(12);
        document.version = LEASE_VERSION;
        document.participants = live;
        document.participants.push(LeaseParticipant {
            token: token.clone(),
            pid: std::process::id(),
            host,
            boot_tag: boot,
            started: rc_core::process_identity::ProcessIdentity::current().started,
            opened_at: now,
        });
        atomic_write_json(&lease_path, &document)?;
        drop(lock);
        Ok(Arc::new(Self {
            root: root.to_path_buf(),
            household_id: household_id.to_string(),
            token,
        }))
    }

    pub fn household_id(&self) -> &str {
        &self.household_id
    }

    /// True while this participant token is still recorded and every recorded participant is
    /// live on this host/boot. A resumed hibernation that missed another boot's recovery (which
    /// removed this token) or a crashed peer is detected before further household work.
    pub fn is_current(&self) -> bool {
        let Ok(Some(document)) = read_json_existing::<LeaseDocument>(&self.root.join(LEASE_FILE))
        else {
            return false;
        };
        if document.household_id != self.household_id
            || !document
                .participants
                .iter()
                .any(|item| item.token == self.token)
        {
            return false;
        }
        let host = host_label();
        let boot = boot_tag();
        document
            .participants
            .iter()
            .all(|participant| participant_is_live(participant, &host, &boot))
    }
}

impl Drop for HouseholdLease {
    fn drop(&mut self) {
        let lock_path = self.root.join(LOCK_FILE);
        let Ok(_lock) = ExclusiveFileLock::acquire_with_timeout(&lock_path, 1500, 25) else {
            return;
        };
        let lease_path = self.root.join(LEASE_FILE);
        let Ok(Some(mut document)) = read_json_existing::<LeaseDocument>(&lease_path) else {
            return;
        };
        if document.household_id != self.household_id {
            return;
        }
        document
            .participants
            .retain(|item| item.token != self.token);
        let _ = atomic_write_json(&lease_path, &document);
    }
}

/// Read-only lease observation (does not acquire or modify the lock).
pub fn lease_status(root: &Path) -> LeaseStatus {
    let lease_path = root.join(LEASE_FILE);
    let Ok(Some(document)) = read_json_existing::<LeaseDocument>(&lease_path) else {
        return LeaseStatus::default();
    };
    let host = host_label();
    let boot = boot_tag();
    let mut status = LeaseStatus {
        open: !document.participants.is_empty(),
        participants: document.participants.len(),
        unclean: false,
        other_session: false,
    };
    for participant in &document.participants {
        let same_session =
            participant.host == host && boot_tags_match(&participant.boot_tag, &boot);
        let alive = participant_is_live(participant, &host, &boot);
        if !alive {
            status.unclean = true;
        }
        if !same_session {
            status.other_session = true;
        }
    }
    status
}

/// Current participant identity for tests that need to simulate a stale/foreign lease.
pub fn current_lease_participant(now: i64) -> serde_json::Value {
    serde_json::json!({
        "token": rc_core::random::random_hex(8),
        "pid": std::process::id(),
        "host": host_label(),
        "boot_tag": boot_tag(),
        "started": rc_core::process_identity::ProcessIdentity::current().started,
        "opened_at": now
    })
}
