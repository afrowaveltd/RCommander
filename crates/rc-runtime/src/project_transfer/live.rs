//! The queue lease and the durable send fence must cover the entire provider call.
use super::*;
use rc_core::handover_queue::{HandoverLease, HandoverQueueStore, LeaseHeartbeat};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

type Record = TransferJournal;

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
    if rec.version != TRANSFER_PROTOCOL_VERSION
        || rec.transfers.is_empty()
        || rec.transfers.iter().any(|r| r.conversation_id != conversation)
    {
        return Err("handover.invalid_journal".into());
    }
    Ok(Some(rec))
}

fn save(path: &Path, record: &Record, lease: &HandoverLease, now: i64) -> Result<(), String> {
    use std::io::Write;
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
        if !lease.is_still_owned_at(now) {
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
    receipt: TransferDispatchReceipt,
    messages: Option<Vec<Message>>,
    expires: Option<i64>,
    heartbeat: Option<LeaseHeartbeat>,
    lease: HandoverLease,
}

impl TransferSession {
    pub fn status(root: &Path, conversation: &str) -> Result<Option<TransferPhase>, String> {
        Ok(load(&path(root, conversation), conversation)?
            .and_then(|mut r| r.transfers.pop())
            .map(|r| r.phase))
    }

    pub fn uncertain(
        root: &Path,
        conversation: &str,
    ) -> Result<Option<TransferLifecycleRecord>, String> {
        Ok(load(&path(root, conversation), conversation)?
            .and_then(|mut r| r.transfers.pop())
            .filter(|r| r.phase == TransferPhase::Dispatching))
    }

    /// Explicit owner reconciliation, pinned to the uncertain receipt. Never replay it.
    pub fn reconcile(
        root: &Path,
        conversation: &str,
        digest: &str,
        now: i64,
    ) -> Result<(), String> {
        let lease = HandoverQueueStore::new(root.join("handover-queue"))
            .acquire(conversation, "transfer-review", now, 300)
            .map_err(|_| "handover.writer_busy")?;
        let path = path(root, conversation);
        let mut record = load(&path, conversation)?.ok_or("handover.missing")?;
        let last = record.transfers.last_mut().unwrap();
        if last.phase != TransferPhase::Dispatching || last.preview_digest != digest {
            return Err("handover.stale_review".into());
        }
        last.phase = TransferPhase::Cancelled;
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
        let mut record = load(&path, conversation)?.unwrap_or_default();
        if record.transfers.iter().any(|r| r.phase == TransferPhase::Dispatching) {
            return Err("handover.uncertain".into());
        }
        let claim = TransferWriterClaim {
            conversation_id: conversation.clone(),
            task_id: request.inventory.task_id.clone(),
            token: lease.token().into(),
            active: lease.is_still_owned_at(now),
        };
        let plan = begin_dispatch_transfer(
            request,
            prepared,
            Some(consent),
            scopes,
            Some(&claim),
            Some(&LeaseClaimVerifier { lease: &lease }),
            &mut record,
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
            receipt: plan.receipt,
            messages: plan.messages,
            expires,
            heartbeat: None,
            lease,
        })
    }

    fn verify(&self, now: i64) -> Result<(), String> {
        if self.expires.is_some_and(|end| now >= end)
            || !self.lease.is_still_owned_at(now)
        {
            return Err("handover.writer_lost".into());
        }
        Ok(())
    }

    /// Commit the uncertain state before releasing the payload, even on process termination.
    pub fn begin(&mut self, now: i64) -> Result<Vec<Message>, String> {
        self.verify(now)?;
        let messages = self.messages.take().ok_or("handover.already_sent")?;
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
        self.receipt.dispatched_at = now;
        complete_dispatch_transfer(&mut self.record, self.receipt).map_err(|e| e.code())?;
        save(&self.path, &self.record, &self.lease, now)
    }

    /// Reopen a completed transfer only with a fresh, authorized inventory.
    pub fn recall(
        root: &Path,
        digest: &str,
        mut authorize: impl FnMut() -> Option<TransferRequest>,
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
        if record.receipt_for_digest(digest).is_none() {
            return Err(LookupError::PermissionDenied);
        }
        Self::passages(current, digest, id, revision, before, after, authorize)
    }

    /// The host must rebuild the currently permitted inventory for every lookup.
    pub fn read(
        &self,
        mut authorize: impl FnMut() -> Option<TransferRequest>,
        id: &str,
        revision: u64,
        before: usize,
        after: usize,
        now: i64,
    ) -> Result<Vec<ProjectEntry>, LookupError> {
        self.verify(now)
            .map_err(|_| LookupError::PermissionDenied)?;
        let current = authorize().ok_or(LookupError::PermissionDenied)?;
        let receipt = &self.receipt;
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
            authorize,
        )
    }

    fn passages(
        current: TransferRequest,
        digest: &str,
        id: &str,
        revision: u64,
        before: usize,
        after: usize,
        mut authorize: impl FnMut() -> Option<TransferRequest>,
    ) -> Result<Vec<ProjectEntry>, LookupError> {
        if prepare_transfer(&current).record.digest != digest {
            return Err(LookupError::PermissionDenied);
        }
        let access = LookupAccess {
            participant: current.destination.participant.clone(),
            account: current.destination.account.clone(),
            disclosure: current.destination.disclosure,
        };
        let mut check = |_: &ProjectInventory, _: &ProjectEntry, _: &LookupAccess| {
            let fresh = authorize().ok_or(LookupError::PermissionDenied)?;
            if fresh == current {
                Ok(())
            } else {
                Err(LookupError::PermissionDenied)
            }
        };
        lookup_neighbors(&current.inventory, id, revision, before, after, &access, &mut check)
            .map(|entries| entries.into_iter().cloned().collect())
    }
}
