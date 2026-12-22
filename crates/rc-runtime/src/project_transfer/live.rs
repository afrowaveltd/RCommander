//! The queue lease and the durable send fence must cover the entire provider call.
use super::*;
use rc_core::handover_queue::{HandoverLease, HandoverQueueStore, LeaseHeartbeat};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Uncertain,
    Completed,
    Abandoned,
}

#[derive(Serialize, Deserialize)]
struct Record {
    journal: TransferJournal,
    phase: Phase,
}

fn path(root: &Path, conversation: &str) -> PathBuf {
    let key = Sha256::digest(conversation.as_bytes());
    root.join("transfers").join(format!("{key:x}.json"))
}

fn load(path: &Path, conversation: &str) -> Result<Option<Record>, String> {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let rec: Record = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
    if rec.journal.version != TRANSFER_PROTOCOL_VERSION
        || rec.journal.receipts.is_empty()
        || rec
            .journal
            .receipts
            .iter()
            .any(|r| r.conversation_id != conversation)
    {
        return Err("handover.invalid_journal".into());
    }
    Ok(Some(rec))
}

fn save(path: &Path, record: &Record, lease: &HandoverLease, now: i64) -> Result<(), String> {
    use std::io::Write;
    let conversation = &record.journal.receipts.last().unwrap().conversation_id;
    let dir = path.parent().unwrap();
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let key = Sha256::digest(lease.token().as_bytes());
    let tmp = path.with_extension(format!("{key:x}.tmp"));
    let data = serde_json::to_vec(record).map_err(|e| e.to_string())?;
    let mut file = std::fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
    let result = (|| -> Result<(), String> {
        file.write_all(&data)
            .and_then(|()| file.sync_all())
            .map_err(|e| e.to_string())?;
        drop(file);
        if !lease.owns_at(conversation, now) {
            return Err("handover.writer_lost".into());
        }
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        std::fs::File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

pub struct TransferSession {
    path: PathBuf,
    record: Record,
    messages: Option<Vec<Message>>,
    expires: Option<i64>,
    heartbeat: Option<LeaseHeartbeat>,
    lease: HandoverLease,
}

impl TransferSession {
    pub fn status(root: &Path, conversation: &str) -> Result<Option<Phase>, String> {
        Ok(load(&path(root, conversation), conversation)?.map(|r| r.phase))
    }

    pub fn uncertain(
        root: &Path,
        conversation: &str,
    ) -> Result<Option<TransferDispatchReceipt>, String> {
        Ok(load(&path(root, conversation), conversation)?
            .filter(|r| r.phase == Phase::Uncertain)
            .and_then(|mut r| r.journal.receipts.pop()))
    }

    /// Explicit owner reconciliation, pinned to the uncertain receipt. Never replay it.
    pub fn reconcile(
        root: &Path,
        conversation: &str,
        digest: &str,
        completed: bool,
        now: i64,
    ) -> Result<(), String> {
        let lease = HandoverQueueStore::new(root.join("handover-queue"))
            .acquire(conversation, "transfer-review", now, 300)
            .map_err(|_| "handover.writer_busy")?;
        let path = path(root, conversation);
        let mut record = load(&path, conversation)?.ok_or("handover.missing")?;
        if record.phase != Phase::Uncertain
            || record.journal.receipts.last().unwrap().preview_digest != digest
        {
            return Err("handover.stale_review".into());
        }
        record.phase = if completed {
            Phase::Completed
        } else {
            Phase::Abandoned
        };
        save(&path, &record, &lease, now)
    }

    pub fn open(
        root: &Path,
        request: &TransferRequest,
        prepared: &PreparedTransfer,
        consent: &TransferConsent,
        scopes: &[PreapprovedTransferScope],
        now: i64,
    ) -> Result<Self, String> {
        let conversation = &request.inventory.conversation_id;
        let lease = HandoverQueueStore::new(root.join("handover-queue"))
            .acquire(conversation, &request.destination.participant, now, 300)
            .map_err(|_| "handover.writer_busy")?;
        let path = path(root, conversation);
        let mut record = load(&path, conversation)?.unwrap_or(Record {
            journal: TransferJournal::new(),
            phase: Phase::Completed,
        });
        if record.phase == Phase::Uncertain {
            return Err("handover.uncertain".into());
        }
        let claim = TransferWriterClaim {
            conversation_id: conversation.clone(),
            task_id: request.inventory.task_id.clone(),
            token: lease.token().into(),
            active: lease.owns_at(conversation, now),
        };
        let plan = dispatch_transfer(
            request,
            prepared,
            Some(consent),
            scopes,
            Some(&claim),
            &mut record.journal,
            now,
        )
        .map_err(|e| format!("{e:?}"))?;
        let expires = match consent {
            TransferConsent::Manual { .. } => None,
            TransferConsent::Automatic { scope_id, .. } => scopes
                .iter()
                .find(|s| &s.id == scope_id)
                .and_then(|s| s.expires_at),
        };
        Ok(Self {
            path,
            record,
            messages: plan.messages,
            expires,
            heartbeat: None,
            lease,
        })
    }

    fn verify(&self, now: i64) -> Result<(), String> {
        let last = self.record.journal.receipts.last().unwrap();
        if self.expires.is_some_and(|end| now >= end)
            || !self.lease.owns_at(&last.conversation_id, now)
        {
            return Err("handover.writer_lost".into());
        }
        Ok(())
    }

    /// Commit the uncertain state before releasing the payload, even on process termination.
    pub fn begin(&mut self, now: i64) -> Result<Vec<Message>, String> {
        self.verify(now)?;
        let messages = self.messages.take().ok_or("handover.already_sent")?;
        self.record.phase = Phase::Uncertain;
        save(&self.path, &self.record, &self.lease, now)?;
        self.verify(now)?;
        self.heartbeat = Some(self.lease.heartbeat(300));
        Ok(messages)
    }

    pub fn complete(mut self, now: i64) -> Result<(), String> {
        self.verify(now)?;
        if self.heartbeat.is_none() {
            return Err("handover.not_started".into());
        }
        self.record.phase = Phase::Completed;
        save(&self.path, &self.record, &self.lease, now)
    }

    /// Reopen a completed transfer only with a fresh, authorized inventory.
    pub fn recall(
        root: &Path,
        digest: &str,
        authorize: impl FnOnce() -> Option<TransferRequest>,
        id: &str,
        revision: u64,
        before: usize,
        after: usize,
    ) -> Result<Vec<ProjectEntry>, LookupError> {
        let current = authorize().ok_or(LookupError::PermissionDenied)?;
        let conversation = &current.inventory.conversation_id;
        let record = load(&path(root, conversation), conversation)
            .ok()
            .flatten()
            .ok_or(LookupError::PermissionDenied)?;
        if record.phase != Phase::Completed
            || record.journal.receipts.last().unwrap().preview_digest != digest
        {
            return Err(LookupError::PermissionDenied);
        }
        Self::passages(current, digest, id, revision, before, after)
    }

    /// The host must rebuild the currently permitted inventory for every lookup.
    pub fn read(
        &self,
        authorize: impl FnOnce() -> Option<TransferRequest>,
        id: &str,
        revision: u64,
        before: usize,
        after: usize,
        now: i64,
    ) -> Result<Vec<ProjectEntry>, LookupError> {
        self.verify(now)
            .map_err(|_| LookupError::PermissionDenied)?;
        let current = authorize().ok_or(LookupError::PermissionDenied)?;
        let receipt = self.record.journal.receipts.last().unwrap();
        if self.heartbeat.is_none() {
            return Err(LookupError::PermissionDenied);
        }
        Self::passages(
            current,
            &receipt.preview_digest,
            id,
            revision,
            before,
            after,
        )
    }

    fn passages(
        current: TransferRequest,
        digest: &str,
        id: &str,
        revision: u64,
        before: usize,
        after: usize,
    ) -> Result<Vec<ProjectEntry>, LookupError> {
        if prepare_transfer(&current).record.digest != digest {
            return Err(LookupError::PermissionDenied);
        }
        let access = LookupAccess {
            participant: current.destination.participant,
            account: current.destination.account,
            disclosure: current.destination.disclosure,
        };
        lookup_neighbors(&current.inventory, id, revision, before, after, &access)
            .map(|entries| entries.into_iter().cloned().collect())
    }
}
