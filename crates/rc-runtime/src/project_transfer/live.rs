//! Durable, lease-held transfer session for one conversation.
//!
//! The queue lease is acquired before any provider request and renewed by the existing
//! `LeaseHeartbeat`; the journal is saved under that lease with fsync and a unique temporary
//! file. A crash leaves `Dispatching` or `ProviderStarted`, which the owner resolves explicitly
//! and which is never automatically replayed.

use super::*;
use rc_core::handover_queue::{HandoverLease, HandoverQueueStore, LeaseHeartbeat};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const LEASE_TTL_SECONDS: i64 = 300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferSessionError {
    Dispatch(TransferDispatchError),
    Journal(String),
    Claim(String),
    Uncertain(Box<TransferLifecycleRecord>),
    WriterLost,
    NotStarted,
    AlreadySent,
    MissingTransfer,
    StaleReview,
}

impl TransferSessionError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Dispatch(error) => error.code(),
            Self::Journal(_) => "transfer.error.journal",
            Self::Claim(_) => "transfer.error.claim",
            Self::Uncertain(_) => "handover.dispatch.outcome_unknown",
            Self::WriterLost => "handover.dispatch.claim_mismatch",
            Self::NotStarted => "handover.dispatch.consent_required",
            Self::AlreadySent => "handover.dispatch.already_dispatched",
            Self::MissingTransfer => "handover.dispatch.stale_preview",
            Self::StaleReview => "handover.dispatch.stale_preview",
        }
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Journal(reason) | Self::Claim(reason) => Some(reason.as_str()),
            _ => None,
        }
    }
}

impl From<TransferDispatchError> for TransferSessionError {
    fn from(error: TransferDispatchError) -> Self {
        Self::Dispatch(error)
    }
}

/// Per-conversation durable transfer journal (hashed path; no conversation text in the name).
pub fn journal_path(root: &Path, conversation: &str) -> PathBuf {
    let key = Sha256::digest(conversation.as_bytes());
    root.join("transfers").join(format!("{key:x}.json"))
}

/// Load a conversation journal and verify every record belongs to this conversation.
pub fn load_journal(root: &Path, conversation: &str) -> Result<Option<TransferJournal>, String> {
    let path = journal_path(root, conversation);
    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let journal: TransferJournal =
        serde_json::from_slice(&data).map_err(|error| error.to_string())?;
    if journal.version != TRANSFER_PROTOCOL_VERSION {
        return Err("unsupported transfer journal version".into());
    }
    if journal
        .transfers
        .iter()
        .any(|record| record.conversation_id != conversation)
        || journal
            .receipts
            .iter()
            .any(|receipt| receipt.conversation_id != conversation)
    {
        return Err("transfer journal conversation mismatch".into());
    }
    Ok(Some(journal))
}

fn save_locked(
    path: &Path,
    record: &TransferJournal,
    lease: &HandoverLease,
    now: i64,
) -> Result<(), TransferSessionError> {
    use std::io::Write;
    if !lease.is_still_owned_at(now) {
        return Err(TransferSessionError::WriterLost);
    }
    let parent = path.parent().ok_or(TransferSessionError::WriterLost)?;
    std::fs::create_dir_all(parent)
        .map_err(|error| TransferSessionError::Journal(error.to_string()))?;
    let key = Sha256::digest(lease.token().as_bytes());
    let mut temporary = path.to_path_buf();
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    temporary.set_extension(format!("{key:x}.{sequence}.tmp"));
    let data = serde_json::to_vec(record)
        .map_err(|error| TransferSessionError::Journal(error.to_string()))?;
    let result = (|| -> Result<(), TransferSessionError> {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|error| TransferSessionError::Journal(error.to_string()))?;
        file.write_all(&data)
            .and_then(|()| file.sync_all())
            .map_err(|error| TransferSessionError::Journal(error.to_string()))?;
        drop(file);
        if !lease.is_still_owned_at(now) {
            return Err(TransferSessionError::WriterLost);
        }
        std::fs::rename(&temporary, path)
            .map_err(|error| TransferSessionError::Journal(error.to_string()))?;
        #[cfg(unix)]
        std::fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| TransferSessionError::Journal(error.to_string()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

pub struct TransferSession {
    path: PathBuf,
    record: TransferJournal,
    receipt: TransferDispatchReceipt,
    messages: Option<Vec<Message>>,
    expires: Option<i64>,
    heartbeat: Option<LeaseHeartbeat>,
    lease: HandoverLease,
    started: bool,
    provider_started: bool,
}

impl TransferSession {
    pub fn status(root: &Path, conversation: &str) -> Result<Option<TransferPhase>, String> {
        Ok(load_journal(root, conversation)?
            .and_then(|journal| journal.transfers.last().map(|record| record.phase)))
    }

    /// Latest interrupted/unresolved transfer record for explicit owner review.
    pub fn uncertain(
        root: &Path,
        conversation: &str,
    ) -> Result<Option<TransferLifecycleRecord>, String> {
        Ok(load_journal(root, conversation)?.and_then(|journal| {
            journal.transfers.into_iter().rev().find(|record| {
                matches!(
                    record.phase,
                    TransferPhase::Dispatching | TransferPhase::ProviderStarted
                )
            })
        }))
    }

    /// Open a session: acquire the real single-writer lease, refuse unresolved work and validate
    /// the exact consent/preview against the current request before any provider can be called.
    pub fn open(
        root: &Path,
        request: &TransferRequest,
        prepared: &PreparedTransfer,
        consent: &TransferConsent,
        scopes: &[PreapprovedTransferScope],
        now: i64,
    ) -> Result<Self, TransferSessionError> {
        let conversation = &request.inventory.conversation_id;
        let store = HandoverQueueStore::new(root.join("handover-queue"));
        let lease = store
            .acquire(
                conversation,
                &request.destination.participant,
                now,
                LEASE_TTL_SECONDS,
            )
            .map_err(|error| TransferSessionError::Claim(error.to_string()))?;
        let path = journal_path(root, conversation);
        let mut record = load_journal(root, conversation)
            .map_err(TransferSessionError::Journal)?
            .unwrap_or_default();
        if let Some(unresolved) = record.transfers.iter().rev().find(|record| {
            matches!(
                record.phase,
                TransferPhase::Dispatching | TransferPhase::ProviderStarted
            )
        }) {
            return Err(TransferSessionError::Uncertain(Box::new(
                unresolved.clone(),
            )));
        }
        let claim = TransferWriterClaim {
            conversation_id: conversation.clone(),
            task_id: request.inventory.task_id.clone(),
            token: lease.token().to_string(),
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
        )?;
        let expires = match consent {
            TransferConsent::Manual { .. } => None,
            TransferConsent::Automatic { scope_id, .. } => scopes
                .iter()
                .find(|scope| &scope.id == scope_id)
                .and_then(|scope| scope.expires_at),
        };
        Ok(Self {
            path,
            record,
            receipt: plan.receipt,
            messages: plan.messages,
            expires,
            heartbeat: None,
            lease,
            started: false,
            provider_started: false,
        })
    }

    pub fn receipt(&self) -> &TransferDispatchReceipt {
        &self.receipt
    }

    pub fn digest(&self) -> &str {
        &self.receipt.preview_digest
    }

    pub fn lease_ok(&self, now: i64) -> bool {
        self.verify(now).is_ok()
    }

    pub fn phase(&self) -> Option<TransferPhase> {
        self.record
            .lifecycle_for_digest(&self.receipt.preview_digest)
            .map(|record| record.phase)
    }

    fn verify(&self, now: i64) -> Result<(), TransferSessionError> {
        if self.expires.is_some_and(|end| now >= end) || !self.lease.is_still_owned_at(now) {
            return Err(TransferSessionError::WriterLost);
        }
        Ok(())
    }

    /// Commit the Dispatching state under the lease before releasing the payload to the internal
    /// send path, then start the existing heartbeat for a long provider call.
    pub fn begin(&mut self, now: i64) -> Result<Vec<Message>, TransferSessionError> {
        if self.started {
            return Err(TransferSessionError::AlreadySent);
        }
        self.verify(now)?;
        let messages = self
            .messages
            .take()
            .ok_or(TransferSessionError::AlreadySent)?;
        save_locked(&self.path, &self.record, &self.lease, now)?;
        self.verify(now)?;
        self.heartbeat = Some(self.lease.heartbeat(LEASE_TTL_SECONDS));
        self.started = true;
        Ok(messages)
    }

    /// Record that the actual provider request has started. This is distinct from internal queue
    /// acceptance and is still not a confirmed result.
    pub fn provider_started(&mut self, now: i64) -> Result<(), TransferSessionError> {
        if !self.started {
            return Err(TransferSessionError::NotStarted);
        }
        if self.provider_started {
            self.verify(now)?;
            return Ok(());
        }
        self.verify(now)?;
        self.record
            .mark_provider_started(&self.receipt.preview_digest, now)?;
        save_locked(&self.path, &self.record, &self.lease, now)?;
        self.verify(now)?;
        self.provider_started = true;
        Ok(())
    }

    /// Close an internally accepted transfer that never reached the provider. A provider-started
    /// transfer cannot be cancelled blindly; it stays unresolved for owner review.
    pub fn cancel_before_provider(&mut self, now: i64) -> Result<(), TransferSessionError> {
        if self.provider_started {
            return Err(TransferSessionError::StaleReview);
        }
        self.verify(now)?;
        let record = self
            .record
            .lifecycle_for_digest(&self.receipt.preview_digest)
            .cloned()
            .ok_or(TransferSessionError::MissingTransfer)?;
        if record.phase != TransferPhase::Dispatching {
            return Err(TransferSessionError::StaleReview);
        }
        self.record
            .cancel_dispatching(&self.receipt.preview_digest, now);
        save_locked(&self.path, &self.record, &self.lease, now)
    }

    /// Confirm the actual provider result and store the receipt while the lease is still held.
    pub fn complete(mut self, now: i64) -> Result<(), TransferSessionError> {
        self.verify(now)?;
        if !self.started || self.heartbeat.is_none() {
            return Err(TransferSessionError::NotStarted);
        }
        let mut receipt = self.receipt;
        receipt.dispatched_at = now;
        complete_dispatch_transfer(&mut self.record, receipt)?;
        save_locked(&self.path, &self.record, &self.lease, now)
    }

    /// Explicit owner resolution of an interrupted transfer: close it without replaying. The
    /// exact digest remains closed and a fresh preview/consent is required for another attempt.
    pub fn reconcile(
        root: &Path,
        conversation: &str,
        digest: &str,
        now: i64,
    ) -> Result<(), TransferSessionError> {
        let store = HandoverQueueStore::new(root.join("handover-queue"));
        let lease = store
            .acquire(conversation, "transfer-review", now, LEASE_TTL_SECONDS)
            .map_err(|error| TransferSessionError::Claim(error.to_string()))?;
        let path = journal_path(root, conversation);
        let mut record = load_journal(root, conversation)
            .map_err(TransferSessionError::Journal)?
            .ok_or(TransferSessionError::MissingTransfer)?;
        let target = record
            .lifecycle_for_digest(digest)
            .cloned()
            .ok_or(TransferSessionError::MissingTransfer)?;
        if !matches!(
            target.phase,
            TransferPhase::Dispatching | TransferPhase::ProviderStarted
        ) {
            return Err(TransferSessionError::StaleReview);
        }
        record.reconcile_uncertain(digest, now)?;
        save_locked(&path, &record, &lease, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(window: Option<u64>) -> TransferRequest {
        let entries = vec![
            SourceEntry::project(
                ProjectEntry::included(
                    "m1",
                    1,
                    EntryKind::Requirement,
                    EntryRole::User,
                    "owner",
                    "Requirement one",
                )
                .essential(),
            ),
            SourceEntry::project(ProjectEntry::included(
                "m2",
                1,
                EntryKind::Exchange,
                EntryRole::Assistant,
                "assistant",
                "Answer two",
            )),
        ];
        let inventory = build_inventory(
            InventoryRequest {
                revision: 1,
                conversation_id: "conv-session".into(),
                task_id: "task-session".into(),
                source_participant: "agent-a".into(),
                source_model: "old-model".into(),
                source_account: "local".into(),
                destination_participant: "agent-a".into(),
                destination_account: "account-a".into(),
                language: "cs".into(),
                reasoning: false,
                required_tools: Vec::new(),
                source_compressed_view: false,
                workspace: None,
            },
            entries,
        );
        TransferRequest {
            inventory,
            destination: TransferDestination {
                conversation_id: "conv-session".into(),
                task_id: "task-session".into(),
                participant: "agent-a".into(),
                delegated_from: None,
                account: "account-a".into(),
                endpoint: "http://127.0.0.1:11434".into(),
                provider: "ollama".into(),
                model: "new-model".into(),
                local: true,
                language_supported: true,
                reasoning_supported: false,
                tools: Vec::new(),
                context_window: window,
                disclosure: TransferDisclosure::FullProjectHistory,
                cost: TransferCost::Free,
                budget_remaining: None,
            },
            system_instructions: "Take over the project.".into(),
            active_turn: Some("Continue".into()),
            tool_specs: Vec::new(),
            output_reserve_tokens: 128,
            reasoning_reserve_tokens: 0,
        }
    }

    #[test]
    fn durable_session_fences_real_lease_expiry_crash_reconcile_and_no_replay() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let request = request(Some(100_000));
        let prepared = prepare_transfer(&request);
        let consent = prepared.approve_manual(100).unwrap();
        let mut old = TransferSession::open(root, &request, &prepared, &consent, &[], 100).unwrap();
        assert!(matches!(
            TransferSession::open(root, &request, &prepared, &consent, &[], 101),
            Err(TransferSessionError::Claim(_))
        ));
        let mut writer =
            TransferSession::open(root, &request, &prepared, &consent, &[], 401).unwrap();
        assert!(matches!(
            old.begin(402),
            Err(TransferSessionError::WriterLost)
        ));
        drop(old);
        let messages = writer.begin(402).unwrap();
        assert_eq!(messages.len(), 4);
        assert!(matches!(
            writer.begin(403),
            Err(TransferSessionError::AlreadySent)
        ));
        assert_eq!(
            TransferSession::status(root, "conv-session").unwrap(),
            Some(TransferPhase::Dispatching)
        );
        writer.provider_started(404).unwrap();
        assert_eq!(
            TransferSession::status(root, "conv-session").unwrap(),
            Some(TransferPhase::ProviderStarted)
        );
        drop(writer);
        let uncertain = TransferSession::uncertain(root, "conv-session")
            .unwrap()
            .unwrap();
        assert_eq!(uncertain.provider_started_at, Some(404));
        assert!(matches!(
            TransferSession::open(root, &request, &prepared, &consent, &[], 405),
            Err(TransferSessionError::Uncertain(_))
        ));
        assert!(matches!(
            TransferSession::reconcile(root, "conv-session", "wrong-digest", 406),
            Err(TransferSessionError::MissingTransfer | TransferSessionError::StaleReview)
        ));
        TransferSession::reconcile(root, "conv-session", &prepared.record.digest, 406).unwrap();
        assert!(
            TransferSession::uncertain(root, "conv-session")
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            TransferSession::open(root, &request, &prepared, &consent, &[], 407),
            Err(TransferSessionError::Dispatch(
                TransferDispatchError::Cancelled
            ))
        ));
    }

    #[test]
    fn a_provider_started_transfer_completes_only_while_the_exact_lease_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let request = request(Some(100_000));
        let prepared = prepare_transfer(&request);
        let consent = prepared.approve_manual(100).unwrap();
        let mut session =
            TransferSession::open(root, &request, &prepared, &consent, &[], 100).unwrap();
        session.begin(101).unwrap();
        session.provider_started(102).unwrap();
        session.complete(103).unwrap();
        assert_eq!(
            TransferSession::status(root, "conv-session").unwrap(),
            Some(TransferPhase::Dispatched)
        );
        assert!(matches!(
            TransferSession::open(root, &request, &prepared, &consent, &[], 104),
            Err(TransferSessionError::Dispatch(
                TransferDispatchError::AlreadyDispatched(_)
            ))
        ));
        let journal = load_journal(root, "conv-session").unwrap().unwrap();
        assert_eq!(journal.receipts.len(), 1);
        assert_eq!(journal.receipts[0].dispatched_at, 103);
    }

    #[test]
    fn cancel_before_provider_closes_only_dispatching_and_never_a_started_request() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let request = request(Some(100_000));
        let prepared = prepare_transfer(&request);
        let consent = prepared.approve_manual(100).unwrap();
        let mut session =
            TransferSession::open(root, &request, &prepared, &consent, &[], 100).unwrap();
        session.begin(101).unwrap();
        session.cancel_before_provider(102).unwrap();
        assert_eq!(
            TransferSession::status(root, "conv-session").unwrap(),
            Some(TransferPhase::Cancelled)
        );
        drop(session);
        let mut journal = load_journal(root, "conv-session").unwrap().unwrap();
        journal.record_prepared(&prepared, 103);
        journal
            .save_atomic(&journal_path(root, "conv-session"))
            .unwrap();
        let mut session =
            TransferSession::open(root, &request, &prepared, &consent, &[], 104).unwrap();
        session.begin(105).unwrap();
        session.provider_started(106).unwrap();
        assert!(matches!(
            session.cancel_before_provider(107),
            Err(TransferSessionError::StaleReview)
        ));
        assert_eq!(
            TransferSession::status(root, "conv-session").unwrap(),
            Some(TransferPhase::ProviderStarted)
        );
    }
}
