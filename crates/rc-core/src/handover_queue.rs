//! Durable queue of work waiting for an approved handover route (CHAT.3).
//!
//! The queue is deliberately independent of the composer and of a GUI session: a frozen question
//! waiting for another route is written to the profile directory as plain data, with no
//! credentials, grants or provider reasoning. A short-lived per-conversation lease prevents two
//! clients (or a restart) from starting the same queued question at once. The lease expires and can
//! be taken over only after its deadline; a released lease can be acquired immediately.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const QUEUE_VERSION: u32 = 1;
const LEASE_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueBinding {
    pub connection: Option<String>,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub local: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueSelection {
    Automatic,
    Prefer(String),
    Only(String),
}

/// One frozen question waiting for an authorized route. It carries only the fields needed to
/// resend that question safely: no API key, no grant and no model reasoning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedHandover {
    pub version: u32,
    /// Stable key; one waiting item per conversation.
    pub conversation: String,
    pub input: String,
    pub placement: Option<String>,
    pub local_only: bool,
    pub local_context: bool,
    pub selection: QueueSelection,
    pub binding: Option<QueueBinding>,
    pub prompt_tokens: u64,
    pub max_output_tokens: u64,
    pub tried_models: Vec<String>,
    /// Localized/stable wait code recorded for the UI; never interpreted as permission.
    pub wait_reason: String,
    /// True only when the previous attempt was verified to have produced no output and no
    /// unresolved side effect. A false value must never be auto-resumed.
    pub previous_attempt_verified_clean: bool,
    /// True when a write/side effect from the previous attempt has an unknown outcome.
    #[serde(default)]
    pub write_unknown: bool,
    /// Frozen participant identity required by the handover policy; never a fixed label.
    #[serde(default)]
    pub participant: String,
    #[serde(default)]
    pub turn_id: u64,
    #[serde(default)]
    pub language: String,
    /// Owner-requested reasoning mode, as a boolean setting only; provider reasoning text
    /// is never stored in the queue.
    #[serde(default)]
    pub thinking: bool,
    #[serde(default)]
    pub required_tools: Vec<String>,
    /// A client that claimed the send writes its exact lease token here. A claim present means
    /// an attempt may have reached the provider; no other client may auto-repeat it.
    #[serde(default)]
    pub sending_token: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl QueuedHandover {
    pub fn new(conversation: impl Into<String>, input: impl Into<String>, now: i64) -> Self {
        Self {
            version: QUEUE_VERSION,
            conversation: conversation.into(),
            input: input.into(),
            placement: None,
            local_only: false,
            local_context: false,
            selection: QueueSelection::Automatic,
            binding: None,
            prompt_tokens: 0,
            max_output_tokens: 0,
            tried_models: Vec::new(),
            wait_reason: "handover.wait.none".into(),
            previous_attempt_verified_clean: false,
            write_unknown: false,
            participant: "owner".into(),
            turn_id: 0,
            language: String::new(),
            thinking: false,
            required_tools: Vec::new(),
            sending_token: None,
            created_at: now,
            updated_at: now,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HandoverQueue {
    pub version: u32,
    pub items: Vec<QueuedHandover>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum QueueError {
    #[error("the handover queue could not be read or written: {0}")]
    Io(String),
    #[error("the handover queue is invalid: {0}")]
    Invalid(String),
    #[error("another client already holds the handover lease for {0}")]
    Busy(String),
}

#[derive(Clone, Debug)]
pub struct HandoverQueueStore {
    root: PathBuf,
}

impl HandoverQueueStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn queue_path(&self) -> PathBuf {
        self.root.join("queue.json")
    }

    fn leases_dir(&self) -> PathBuf {
        self.root.join("leases")
    }

    fn lease_path(&self, conversation: &str) -> PathBuf {
        let digest = Sha256::digest(conversation.as_bytes());
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        self.leases_dir().join(format!("{hex}.lease"))
    }

    /// Serialize queue mutations across processes with an atomic create-new lock. The lock is
    /// short-lived; a stale lock older than 30 s (a crashed holder) may be broken once.
    fn with_queue_lock<T>(
        &self,
        operation: impl FnOnce() -> Result<T, QueueError>,
    ) -> Result<T, QueueError> {
        fs::create_dir_all(&self.root).map_err(|error| QueueError::Io(error.to_string()))?;
        let path = self.root.join("queue.lock");
        let mut held = false;
        for _ in 0..400 {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    let _ = file.write_all(lease_token().as_bytes());
                    let _ = file.sync_all();
                    held = true;
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = fs::metadata(&path)
                        .and_then(|meta| meta.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age > std::time::Duration::from_secs(30));
                    if stale {
                        let _ = fs::remove_file(&path);
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
                Err(error) => return Err(QueueError::Io(error.to_string())),
            }
        }
        if !held {
            return Err(QueueError::Busy("handover queue lock".into()));
        }
        let result = operation();
        let _ = fs::remove_file(&path);
        result
    }

    pub fn load(&self) -> Result<HandoverQueue, QueueError> {
        let path = self.queue_path();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(HandoverQueue {
                    version: QUEUE_VERSION,
                    items: Vec::new(),
                });
            }
            Err(error) => return Err(QueueError::Io(error.to_string())),
        };
        let queue: HandoverQueue =
            serde_json::from_str(&text).map_err(|error| QueueError::Invalid(error.to_string()))?;
        if queue.version != QUEUE_VERSION {
            return Err(QueueError::Invalid(format!(
                "unsupported queue version {}",
                queue.version
            )));
        }
        Ok(queue)
    }

    pub fn save(&self, queue: &HandoverQueue) -> Result<(), QueueError> {
        if queue.version != QUEUE_VERSION {
            return Err(QueueError::Invalid(format!(
                "unsupported queue version {}",
                queue.version
            )));
        }
        fs::create_dir_all(&self.root).map_err(|error| QueueError::Io(error.to_string()))?;
        let path = self.queue_path();
        let temporary = self.root.join(format!("queue-{}.tmp", std::process::id()));
        let encoded =
            serde_json::to_vec(queue).map_err(|error| QueueError::Io(error.to_string()))?;
        {
            let mut file =
                fs::File::create(&temporary).map_err(|error| QueueError::Io(error.to_string()))?;
            file.write_all(&encoded)
                .map_err(|error| QueueError::Io(error.to_string()))?;
            file.sync_all()
                .map_err(|error| QueueError::Io(error.to_string()))?;
        }
        if fs::rename(&temporary, &path).is_err() {
            // Windows cannot replace an existing file with rename; remove and retry, keeping the
            // temporary file if the final rename still fails.
            let _ = fs::remove_file(&path);
            fs::rename(&temporary, &path).map_err(|error| QueueError::Io(error.to_string()))?;
        }
        // Read back the exact file so a silent partial write is reported rather than assumed.
        let stored = fs::read(&path).map_err(|error| QueueError::Io(error.to_string()))?;
        if stored != encoded {
            return Err(QueueError::Io(
                "queue read-back differed from the written bytes".into(),
            ));
        }
        Ok(())
    }

    /// Insert or update one waiting conversation. The queue holds at most one item per
    /// conversation; the frozen question is preserved when only its wait state changes.
    pub fn enqueue(&self, item: QueuedHandover) -> Result<(), QueueError> {
        if item.conversation.trim().is_empty() || item.input.trim().is_empty() {
            return Err(QueueError::Invalid(
                "a queued item needs a conversation and input".into(),
            ));
        }
        if item.version != QUEUE_VERSION {
            return Err(QueueError::Invalid(
                "unsupported queued item version".into(),
            ));
        }
        self.with_queue_lock(|| {
            let mut queue = self.load()?;
            if let Some(existing) = queue
                .items
                .iter_mut()
                .find(|existing| existing.conversation == item.conversation)
            {
                let created_at = existing.created_at;
                *existing = item;
                existing.created_at = created_at;
            } else {
                queue.items.push(item);
            }
            self.save(&queue)
        })
    }

    pub fn remove(&self, conversation: &str) -> Result<bool, QueueError> {
        self.with_queue_lock(|| {
            let mut queue = self.load()?;
            let before = queue.items.len();
            queue.items.retain(|item| item.conversation != conversation);
            let removed = queue.items.len() != before;
            if removed {
                self.save(&queue)?;
            }
            Ok(removed)
        })
    }

    /// Atomically claim the right to send one queued item under this exact lease token. A
    /// second client or an expired-lease holder gets `None`; an existing claim is never
    /// overwritten, because it may represent an unknown remote outcome.
    pub fn claim_send(
        &self,
        conversation: &str,
        lease: &HandoverLease,
        now: i64,
    ) -> Result<Option<QueuedHandover>, QueueError> {
        if !lease.is_still_owned() {
            return Ok(None);
        }
        self.with_queue_lock(|| {
            let mut queue = self.load()?;
            let Some(item) = queue
                .items
                .iter_mut()
                .find(|item| item.conversation == conversation)
            else {
                return Ok(None);
            };
            if item.sending_token.is_some() {
                return Ok(None);
            }
            item.sending_token = Some(lease.token().to_string());
            item.updated_at = now;
            let claimed = item.clone();
            self.save(&queue)?;
            Ok(Some(claimed))
        })
    }

    /// Undo a claim before anything was sent (the caller verified no send happened).
    pub fn release_send(
        &self,
        conversation: &str,
        lease: &HandoverLease,
        wait_reason: Option<&str>,
        now: i64,
    ) -> Result<(), QueueError> {
        if !lease.is_still_owned() {
            return Ok(());
        }
        self.with_queue_lock(|| {
            let mut queue = self.load()?;
            if let Some(item) = queue
                .items
                .iter_mut()
                .find(|item| item.conversation == conversation)
                && item.sending_token.as_deref() == Some(lease.token())
            {
                item.sending_token = None;
                if let Some(reason) = wait_reason {
                    item.wait_reason = reason.to_string();
                }
                item.updated_at = now;
                self.save(&queue)?;
            }
            Ok(())
        })
    }

    /// Finish a send that returned success: remove the item only while the exact lease still
    /// owns the claim. After a takeover the item stays marked in-flight so nothing auto-repeats.
    pub fn finish_send(
        &self,
        conversation: &str,
        lease: &HandoverLease,
    ) -> Result<bool, QueueError> {
        if !lease.is_still_owned() {
            return Ok(false);
        }
        self.with_queue_lock(|| {
            let mut queue = self.load()?;
            let before = queue.items.len();
            queue.items.retain(|item| {
                !(item.conversation == conversation
                    && item.sending_token.as_deref() == Some(lease.token()))
            });
            let removed = queue.items.len() != before;
            if removed {
                self.save(&queue)?;
            }
            Ok(removed)
        })
    }

    /// Record why a waiting item is still waiting without touching its claim or text.
    pub fn note_wait_reason(
        &self,
        conversation: &str,
        reason: &str,
        now: i64,
    ) -> Result<(), QueueError> {
        self.with_queue_lock(|| {
            let mut queue = self.load()?;
            if let Some(item) = queue
                .items
                .iter_mut()
                .find(|item| item.conversation == conversation)
            {
                item.wait_reason = reason.to_string();
                item.updated_at = now;
                self.save(&queue)?;
            }
            Ok(())
        })
    }

    pub fn get(&self, conversation: &str) -> Result<Option<QueuedHandover>, QueueError> {
        Ok(self
            .load()?
            .items
            .into_iter()
            .find(|item| item.conversation == conversation))
    }

    /// Acquire the exclusive lease for one conversation. A live lease returns `Busy`; an expired
    /// lease is taken over once, after re-reading it to avoid removing a freshly renewed lease.
    pub fn acquire(
        &self,
        conversation: &str,
        owner: &str,
        now: i64,
        ttl_seconds: i64,
    ) -> Result<HandoverLease, QueueError> {
        fs::create_dir_all(self.leases_dir()).map_err(|error| QueueError::Io(error.to_string()))?;
        let path = self.lease_path(conversation);
        let token = lease_token();
        for attempt in 0..2 {
            let lease = LeaseFile {
                version: LEASE_VERSION,
                conversation: conversation.to_string(),
                owner: owner.to_string(),
                token: token.clone(),
                expires_at: now + ttl_seconds.max(1),
            };
            let encoded =
                serde_json::to_vec(&lease).map_err(|error| QueueError::Io(error.to_string()))?;
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    file.write_all(&encoded)
                        .map_err(|error| QueueError::Io(error.to_string()))?;
                    file.sync_all()
                        .map_err(|error| QueueError::Io(error.to_string()))?;
                    return Ok(HandoverLease {
                        path,
                        token,
                        conversation: conversation.to_string(),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let existing = fs::read_to_string(&path)
                        .ok()
                        .and_then(|text| serde_json::from_str::<LeaseFile>(&text).ok());
                    if existing
                        .as_ref()
                        .is_some_and(|lease| lease.expires_at > now)
                    {
                        return Err(QueueError::Busy(conversation.to_string()));
                    }
                    if attempt == 0 {
                        // Re-read before unlinking so we do not delete a lease renewed in between.
                        let again = fs::read_to_string(&path)
                            .ok()
                            .and_then(|text| serde_json::from_str::<LeaseFile>(&text).ok());
                        if again.as_ref().is_some_and(|lease| lease.expires_at <= now) {
                            let _ = fs::remove_file(&path);
                            continue;
                        }
                        return Err(QueueError::Busy(conversation.to_string()));
                    }
                    return Err(QueueError::Busy(conversation.to_string()));
                }
                Err(error) => return Err(QueueError::Io(error.to_string())),
            }
        }
        Err(QueueError::Busy(conversation.to_string()))
    }

    pub fn lease_is_live(&self, conversation: &str, now: i64) -> bool {
        fs::read_to_string(self.lease_path(conversation))
            .ok()
            .and_then(|text| serde_json::from_str::<LeaseFile>(&text).ok())
            .is_some_and(|lease| lease.expires_at > now)
    }

    /// True only when the live lease on disk names this exact conversation and token and has
    /// not expired at `now`. This is the authoritative single-writer check for dispatch.
    pub fn lease_is_held_by(&self, conversation: &str, token: &str, now: i64) -> bool {
        if conversation.trim().is_empty() || token.trim().is_empty() {
            return false;
        }
        fs::read_to_string(self.lease_path(conversation))
            .ok()
            .and_then(|text| serde_json::from_str::<LeaseFile>(&text).ok())
            .is_some_and(|lease| {
                lease.version == LEASE_VERSION
                    && lease.conversation == conversation
                    && lease.token == token
                    && lease.expires_at > now
            })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LeaseFile {
    version: u32,
    conversation: String,
    owner: String,
    token: String,
    expires_at: i64,
}

/// Held while one client may start the queued conversation. Dropping it releases the exact token
/// it acquired; a lease taken over after expiry is never released by the older holder.
#[derive(Debug)]
pub struct HandoverLease {
    path: PathBuf,
    token: String,
    conversation: String,
}

impl HandoverLease {
    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn conversation(&self) -> &str {
        &self.conversation
    }

    /// Verify both the exact owner token and the lease deadline. Unlike `is_still_owned`,
    /// an expired lease is not active even before another client takes it over.
    pub fn is_still_owned_at(&self, now: i64) -> bool {
        fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<LeaseFile>(&text).ok())
            .is_some_and(|lease| {
                lease.version == LEASE_VERSION
                    && lease.conversation == self.conversation
                    && lease.token == self.token
                    && lease.expires_at > now
            })
    }

    /// True only while the on-disk lease still carries this holder's exact token. After an expiry
    /// takeover the original holder must not remove the new lease or send the work again.
    pub fn is_still_owned(&self) -> bool {
        fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<LeaseFile>(&text).ok())
            .is_some_and(|lease| lease.token == self.token)
    }

    /// Extend this holder's lease while it is still the exact owner. Returns false after a
    /// takeover or release; the caller must then stop any further work.
    pub fn renew(&self, now: i64, ttl_seconds: i64) -> bool {
        Self::renew_token(&self.path, &self.token, now, ttl_seconds)
    }

    fn renew_token(path: &Path, token: &str, now: i64, ttl_seconds: i64) -> bool {
        let Some(mut lease) = fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<LeaseFile>(&text).ok())
            .filter(|lease| lease.token == token)
        else {
            return false;
        };
        lease.expires_at = now + ttl_seconds.max(1);
        let Ok(encoded) = serde_json::to_vec(&lease) else {
            return false;
        };
        let Ok(mut file) = fs::OpenOptions::new().write(true).truncate(true).open(path) else {
            return false;
        };
        use std::io::Write;
        if file.write_all(&encoded).is_err() || file.sync_all().is_err() {
            return false;
        }
        fs::read(path).is_ok_and(|stored| stored == encoded)
    }

    /// Renew this lease in a background thread while the holder is doing long work. Dropping
    /// the heartbeat stops renewal but does not release the lease itself.
    pub fn heartbeat(&self, ttl_seconds: i64) -> LeaseHeartbeat {
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let path = self.path.clone();
        let token = self.token.clone();
        let interval = std::time::Duration::from_secs((ttl_seconds.max(3) / 3) as u64);
        let ttl = ttl_seconds.max(3);
        let handle = std::thread::spawn(move || {
            while !signal.load(Ordering::Acquire) {
                let mut waited = std::time::Duration::ZERO;
                while waited < interval && !signal.load(Ordering::Acquire) {
                    let step = std::time::Duration::from_millis(100);
                    std::thread::sleep(step);
                    waited += step;
                }
                if signal.load(Ordering::Acquire) {
                    break;
                }
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_secs() as i64)
                    .unwrap_or_default();
                if !HandoverLease::renew_token(&path, &token, now, ttl) {
                    break;
                }
            }
        });
        LeaseHeartbeat {
            stop,
            handle: Some(handle),
        }
    }
}

pub struct LeaseHeartbeat {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for LeaseHeartbeat {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for HandoverLease {
    fn drop(&mut self) {
        let Some(current) = fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<LeaseFile>(&text).ok())
        else {
            return;
        };
        if current.token == self.token {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn lease_token() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!(
        "{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(conversation: &str, input: &str, now: i64) -> QueuedHandover {
        let mut item = QueuedHandover::new(conversation, input, now);
        item.previous_attempt_verified_clean = true;
        item.wait_reason = "handover.wait.unavailable".into();
        item
    }

    #[test]
    fn a_frozen_question_survives_restart_without_credentials_or_grants() {
        let dir = tempfile::tempdir().unwrap();
        let store = HandoverQueueStore::new(dir.path());
        let item = item("chat-1", "Keep this exact question", 10);
        store.enqueue(item.clone()).unwrap();

        let restarted = HandoverQueueStore::new(dir.path());
        assert_eq!(restarted.get("chat-1").unwrap(), Some(item));
        let text = fs::read_to_string(dir.path().join("queue.json")).unwrap();
        assert!(!text.contains("api_key"));
        assert!(!text.contains("authorization"));
        assert!(!text.contains("reasoning"));
    }

    #[test]
    fn one_conversation_has_at_most_one_waiting_item() {
        let dir = tempfile::tempdir().unwrap();
        let store = HandoverQueueStore::new(dir.path());
        store
            .enqueue(item("chat-1", "first frozen text", 10))
            .unwrap();
        let mut updated = item("chat-1", "first frozen text", 20);
        updated.wait_reason = "handover.wait.unauthorized".into();
        store.enqueue(updated).unwrap();
        let queue = store.load().unwrap();
        assert_eq!(queue.items.len(), 1);
        assert_eq!(queue.items[0].wait_reason, "handover.wait.unauthorized");
        assert_eq!(queue.items[0].created_at, 10);
        assert_eq!(queue.items[0].updated_at, 20);
    }

    #[test]
    fn two_clients_cannot_hold_the_same_lease_and_release_allows_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let first = HandoverQueueStore::new(dir.path());
        let second = HandoverQueueStore::new(dir.path());
        let lease = first.acquire("chat-1", "client-a", 100, 60).unwrap();
        assert_eq!(
            second.acquire("chat-1", "client-b", 100, 60).unwrap_err(),
            QueueError::Busy("chat-1".into())
        );
        assert!(first.lease_is_live("chat-1", 120));
        drop(lease);
        assert!(!first.lease_is_live("chat-1", 120));
        let _next = second.acquire("chat-1", "client-b", 120, 60).unwrap();
    }

    #[test]
    fn an_expired_lease_can_be_taken_over_but_a_live_one_cannot() {
        let dir = tempfile::tempdir().unwrap();
        let store = HandoverQueueStore::new(dir.path());
        let lease = store.acquire("chat-1", "client-a", 100, 60).unwrap();
        assert_eq!(
            store.acquire("chat-1", "client-b", 159, 60).unwrap_err(),
            QueueError::Busy("chat-1".into())
        );
        // At the deadline the old lease has expired and may be replaced.
        let next = store.acquire("chat-1", "client-b", 160, 60).unwrap();
        drop(lease); // The older holder must not remove the new lease.
        assert!(store.lease_is_live("chat-1", 190));
        drop(next);
        assert!(!store.lease_is_live("chat-1", 161));
    }

    #[test]
    fn an_old_holder_cannot_act_after_a_takeover_and_a_thread_race_has_one_winner() {
        let dir = tempfile::tempdir().unwrap();
        let store = HandoverQueueStore::new(dir.path());
        let old = store.acquire("chat-1", "client-old", 100, 60).unwrap();
        let new = store.acquire("chat-1", "client-new", 160, 60).unwrap();
        assert!(!old.is_still_owned());
        assert!(!old.renew(170, 60), "a fenced holder cannot renew");
        assert!(new.is_still_owned());
        assert!(new.renew(180, 60), "the live holder can extend its lease");
        assert_eq!(
            store
                .acquire("chat-1", "client-third", 220, 60)
                .unwrap_err(),
            QueueError::Busy("chat-1".into())
        );
        drop(old);
        assert!(
            new.is_still_owned(),
            "the older holder must not remove the new lease"
        );
        drop(new);

        let dir = tempfile::tempdir().unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for owner in ["client-a", "client-b"] {
            let root = dir.path().to_path_buf();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let store = HandoverQueueStore::new(root);
                barrier.wait();
                store.acquire("chat-2", owner, 100, 60).is_ok()
            }));
        }
        let mut winners = 0;
        for handle in handles {
            if handle.join().unwrap() {
                winners += 1;
            }
        }
        assert_eq!(
            winners, 1,
            "exactly one concurrent client may hold the lease"
        );
    }

    #[test]
    fn removing_a_waiting_item_is_durable_and_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let store = HandoverQueueStore::new(dir.path());
        store.enqueue(item("chat-1", "question", 10)).unwrap();
        assert!(store.remove("chat-1").unwrap());
        assert!(!store.remove("chat-1").unwrap());
        assert!(store.load().unwrap().items.is_empty());
    }

    #[test]
    fn empty_or_malformed_queue_is_refused_rather_than_guessed() {
        let dir = tempfile::tempdir().unwrap();
        let store = HandoverQueueStore::new(dir.path());
        assert_eq!(
            store.enqueue(item("", "question", 10)),
            Err(QueueError::Invalid(
                "a queued item needs a conversation and input".into()
            ))
        );
        fs::create_dir_all(dir.path()).unwrap();
        fs::write(dir.path().join("queue.json"), b"{ not json").unwrap();
        assert!(matches!(store.load(), Err(QueueError::Invalid(_))));
    }

    #[test]
    fn a_send_claim_is_atomic_and_never_auto_repeated_after_a_takeover() {
        let dir = tempfile::tempdir().unwrap();
        let store = HandoverQueueStore::new(dir.path());
        store.enqueue(item("chat-1", "question", 10)).unwrap();
        let old = store.acquire("chat-1", "old", 100, 60).unwrap();
        let claimed = store.claim_send("chat-1", &old, 101).unwrap().unwrap();
        assert!(claimed.sending_token.is_some());
        assert!(
            store.claim_send("chat-1", &old, 102).unwrap().is_none(),
            "a second claim is refused while the first may be in flight"
        );
        let new = store.acquire("chat-1", "new", 170, 60).unwrap();
        assert!(
            store.claim_send("chat-1", &new, 171).unwrap().is_none(),
            "the new holder never repeats an in-flight claim"
        );
        assert!(
            !store.finish_send("chat-1", &old).unwrap(),
            "the old holder cannot remove the item after takeover"
        );
        store.release_send("chat-1", &old, None, 172).unwrap();
        let still = store.get("chat-1").unwrap().unwrap();
        assert!(
            still.sending_token.is_some(),
            "an old holder cannot clear the claim"
        );
        store
            .release_send("chat-1", &new, Some("handover.wait.in_flight"), 173)
            .unwrap();
        let still = store.get("chat-1").unwrap().unwrap();
        assert_eq!(
            still.sending_token.as_deref(),
            Some(old.token()),
            "a replacement holder never auto-clears an in-flight claim"
        );
        assert!(
            store.claim_send("chat-1", &new, 174).unwrap().is_none(),
            "the in-flight claim is not auto-repeated"
        );
        assert!(
            store.remove("chat-1").unwrap(),
            "only an explicit cancel removes it"
        );
        assert!(store.get("chat-1").unwrap().is_none());
    }

    #[test]
    fn a_heartbeat_keeps_a_lease_alive_across_its_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let store = HandoverQueueStore::new(dir.path());
        let lease = store.acquire("chat-hb", "holder", 0, 2).unwrap();
        let heartbeat = lease.heartbeat(2);
        std::thread::sleep(std::time::Duration::from_millis(1500));
        assert!(
            lease.is_still_owned(),
            "the heartbeat renewed the exact token"
        );
        assert!(
            store.acquire("chat-hb", "other", 1500, 2).is_err(),
            "the renewed lease blocks another holder"
        );
        drop(heartbeat);
        drop(lease);
        assert!(!store.lease_is_live("chat-hb", 1500));
    }

    #[test]
    #[ignore = "spawns two child test processes; run explicitly for the cross-process race"]
    fn process_race_helper() {
        let Ok(root) = std::env::var("RCOMMANDER_QUEUE_RACE_ROOT") else {
            return;
        };
        let Ok(role) = std::env::var("RCOMMANDER_QUEUE_RACE_ROLE") else {
            return;
        };
        let store = HandoverQueueStore::new(root);
        let now = chrono::Local::now().timestamp();
        if let Ok(lease) = store.acquire("chat-race", &role, now, 300)
            && let Ok(Some(claimed)) = store.claim_send("chat-race", &lease, now)
        {
            println!(
                "RACE_WON token={:?} input={}",
                claimed.sending_token, claimed.input
            );
            std::thread::sleep(std::time::Duration::from_millis(200));
            let _ = store.finish_send("chat-race", &lease);
        }
    }

    #[test]
    #[ignore = "spawns two child test processes; run explicitly for the cross-process race"]
    fn two_processes_race_for_one_queue_item() {
        let dir = tempfile::tempdir().unwrap();
        let store = HandoverQueueStore::new(dir.path());
        store
            .enqueue(item("chat-race", "Frozen cross-process question", 10))
            .unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut children = Vec::new();
        for role in ["process-a", "process-b"] {
            let child = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "handover_queue::tests::process_race_helper",
                    "--ignored",
                    "--nocapture",
                ])
                .env("RCOMMANDER_QUEUE_RACE_ROOT", dir.path())
                .env("RCOMMANDER_QUEUE_RACE_ROLE", role)
                .output();
            children.push(child);
        }
        let wins = children
            .iter()
            .filter_map(|result| result.as_ref().ok())
            .map(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .filter(|line| line.starts_with("RACE_WON"))
                    .count()
            })
            .sum::<usize>();
        assert_eq!(wins, 1, "exactly one OS process claims the queued send");
        assert!(
            store.get("chat-race").unwrap().is_none(),
            "the winner removed the item"
        );
    }
}

#[cfg(test)]
mod frozen_identity_tests {
    use super::*;

    #[test]
    fn requested_language_reasoning_identity_and_tools_survive_queue_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = HandoverQueueStore::new(dir.path());
        let mut item = QueuedHandover::new("cz-project", "Opravte částku", 10);
        item.participant = "cz-project".into();
        item.turn_id = 4;
        item.language = "cs".into();
        item.thinking = true;
        item.required_tools = vec!["files.write".into()];
        store.enqueue(item.clone()).unwrap();
        let restarted = HandoverQueueStore::new(dir.path());
        let loaded = restarted.get("cz-project").unwrap().unwrap();
        assert_eq!(loaded.participant, "cz-project");
        assert_eq!(loaded.turn_id, 4);
        assert_eq!(loaded.language, "cs");
        assert!(loaded.thinking);
        assert_eq!(loaded.required_tools, vec!["files.write"]);
        let text = std::fs::read_to_string(dir.path().join("queue.json")).unwrap();
        assert!(
            !text.contains("PRIVATE REASONING"),
            "no provider reasoning is stored"
        );
    }
}
