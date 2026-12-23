//! Shared Agent Inbox: durable agent questions, approvals and owner decisions.
//!
//! Requests live in the existing workload journal (`inbox_requests`), so they survive
//! restarts and share the single-writer ledger with waits and scheduler tasks. Replies
//! may be written in natural language; interpretation is kept separate from deterministic
//! validation of identity, revision, scope, expected answer type and option bounds.
//! Ambiguous, conditional or expanded approval never becomes an authorization.

use crate::agent_waits::WaitService;
use rc_core::workload::{
    InboxAnswer, InboxAnswerKind, InboxExpected, InboxOption, InboxRequestKind, InboxRequestRecord,
    InboxRequestStatus, Journal, WaitOutcome, Workload, WorkloadError,
};
use std::collections::BTreeSet;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub type InboxClock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InboxError {
    Ledger(WorkloadError),
    Invalid(String),
    Conflict(String),
    NotFound,
    Expired,
}

impl fmt::Display for InboxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InboxError::Ledger(error) => write!(formatter, "{error}"),
            InboxError::Invalid(reason) => write!(formatter, "inbox.invalid: {reason}"),
            InboxError::Conflict(reason) => write!(formatter, "inbox.conflict: {reason}"),
            InboxError::NotFound => write!(formatter, "inbox.not_found"),
            InboxError::Expired => write!(formatter, "inbox.expired"),
        }
    }
}
impl std::error::Error for InboxError {}
impl From<WorkloadError> for InboxError {
    fn from(error: WorkloadError) -> Self {
        InboxError::Ledger(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboxChannelKind {
    Desktop,
    Web,
    MailCraft,
    SmsGateway,
    Voice,
    Mobile,
    Test,
}

impl InboxChannelKind {
    pub fn name(self) -> &'static str {
        match self {
            InboxChannelKind::Desktop => "desktop",
            InboxChannelKind::Web => "web",
            InboxChannelKind::MailCraft => "mailcraft",
            InboxChannelKind::SmsGateway => "sms_gateway",
            InboxChannelKind::Voice => "voice",
            InboxChannelKind::Mobile => "mobile",
            InboxChannelKind::Test => "test",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxNotification {
    pub request_id: String,
    pub owner: String,
    pub workload_id: String,
    pub agent_id: String,
    pub project_id: String,
    pub task_id: String,
    pub kind: InboxRequestKind,
    pub prompt: String,
    pub priority: i64,
    pub pending_count: usize,
}

/// Transport-neutral channel contract for desktop today and future web/mail/SMS/voice/mobile.
pub trait InboxChannel: Send + Sync {
    fn kind(&self) -> InboxChannelKind;
    fn notify(&self, notification: &InboxNotification) -> Result<(), String>;
}

/// In-memory desktop/adapter channel. External paid channels are deliberately not wired.
pub struct RecordingInboxChannel {
    kind: InboxChannelKind,
    notifications: Mutex<Vec<InboxNotification>>,
    unread: AtomicUsize,
    fail: bool,
}

impl RecordingInboxChannel {
    pub fn new(kind: InboxChannelKind) -> Self {
        Self {
            kind,
            notifications: Mutex::new(Vec::new()),
            unread: AtomicUsize::new(0),
            fail: false,
        }
    }

    pub fn failing(kind: InboxChannelKind) -> Self {
        Self {
            kind,
            notifications: Mutex::new(Vec::new()),
            unread: AtomicUsize::new(0),
            fail: true,
        }
    }

    pub fn notifications(&self) -> Vec<InboxNotification> {
        self.notifications.lock().unwrap().clone()
    }

    pub fn unread(&self) -> usize {
        self.unread.load(Ordering::Acquire)
    }

    pub fn mark_read(&self) {
        self.unread.store(0, Ordering::Release);
    }
}

impl InboxChannel for RecordingInboxChannel {
    fn kind(&self) -> InboxChannelKind {
        self.kind
    }

    fn notify(&self, notification: &InboxNotification) -> Result<(), String> {
        if self.fail {
            return Err("channel unavailable".into());
        }
        self.notifications
            .lock()
            .unwrap()
            .push(notification.clone());
        self.unread.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskRequest {
    pub owner: String,
    pub workload_id: String,
    pub agent_id: String,
    pub project_id: String,
    pub conversation_id: String,
    pub task_id: String,
    pub checkpoint: String,
    pub task_revision: u64,
    pub scope_digest: String,
    pub kind: InboxRequestKind,
    pub prompt: String,
    pub description: String,
    pub expected: InboxExpected,
    pub options: Vec<InboxOption>,
    pub permission_scope: Vec<String>,
    pub priority: i64,
    pub expires_at: Option<i64>,
    /// Stable agent-provided key for idempotent re-asking of the same question.
    pub dedupe_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskOutcome {
    pub request: InboxRequestRecord,
    pub duplicate: bool,
    pub channel_errors: Vec<(InboxChannelKind, String)>,
}

/// Natural-language interpretation, kept distinct from authorization validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplyIntent {
    Approve {
        note: Option<String>,
    },
    Reject {
        note: Option<String>,
    },
    Choice {
        selected: Vec<String>,
        deferred: Vec<String>,
        note: Option<String>,
    },
    Defer {
        note: Option<String>,
    },
    Text(String),
    Clarify {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InboxResolution {
    Answered(InboxAnswer),
    Deferred(InboxAnswer),
    NeedsClarification { question: String },
    Invalidated(String),
    Expired,
    Cancelled,
}

pub struct AgentInbox {
    journal: Journal,
    clock: InboxClock,
    channels: Mutex<Vec<Arc<dyn InboxChannel>>>,
}

impl AgentInbox {
    pub fn new(journal: Journal, clock: InboxClock) -> Self {
        Self {
            journal,
            clock,
            channels: Mutex::new(Vec::new()),
        }
    }

    pub fn with_channel(self, channel: Arc<dyn InboxChannel>) -> Self {
        self.channels.lock().unwrap().push(channel);
        self
    }

    pub fn register_channel(&self, channel: Arc<dyn InboxChannel>) {
        self.channels.lock().unwrap().push(channel);
    }

    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    pub fn event_key(request_id: &str) -> String {
        format!("inbox:{request_id}")
    }

    fn validate_text(label: &str, value: &str, max_chars: usize) -> Result<(), InboxError> {
        if value.trim().is_empty() {
            return Err(InboxError::Invalid(format!("{label} must not be empty")));
        }
        if value.chars().count() > max_chars {
            return Err(InboxError::Invalid(format!("{label} is too long")));
        }
        if value
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
        {
            return Err(InboxError::Invalid(format!(
                "{label} contains control characters"
            )));
        }
        Ok(())
    }

    fn validate_identity(label: &str, value: &str) -> Result<(), InboxError> {
        if value.trim().is_empty()
            || value.len() > 256
            || value.chars().any(|c| c.is_control() || c == '\0')
        {
            return Err(InboxError::Invalid(format!(
                "{label} must be a short non-empty identifier"
            )));
        }
        Ok(())
    }

    fn looks_like_secret(value: &str) -> bool {
        let lower = value.to_ascii_lowercase();
        [
            "bearer ",
            "basic ",
            "password=",
            "token=",
            "api_key",
            "apikey",
            "secret=",
            "sk-",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
    }

    fn stable_id(request: &AskRequest) -> String {
        let mut hash = 0xcbf29ce484222325u64;
        for part in [
            request.owner.as_str(),
            request.workload_id.as_str(),
            request.agent_id.as_str(),
            request.conversation_id.as_str(),
            request.task_id.as_str(),
            &request.task_revision.to_string(),
            request.kind.name(),
            request.dedupe_key.as_str(),
            request.prompt.as_str(),
        ] {
            for byte in part.as_bytes() {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x100000001b3);
            }
            hash ^= 0xff;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("inbox-{hash:016x}")
    }

    fn validate_ask(request: &AskRequest) -> Result<(), InboxError> {
        for (label, value) in [
            ("owner", request.owner.as_str()),
            ("workload_id", request.workload_id.as_str()),
            ("agent_id", request.agent_id.as_str()),
            ("project_id", request.project_id.as_str()),
            ("task_id", request.task_id.as_str()),
            ("checkpoint", request.checkpoint.as_str()),
            ("scope_digest", request.scope_digest.as_str()),
        ] {
            Self::validate_identity(label, value)?;
        }
        Self::validate_text("prompt", &request.prompt, 8_192)?;
        if request.description.chars().count() > 8_192 {
            return Err(InboxError::Invalid("description is too long".into()));
        }
        if Self::looks_like_secret(&request.prompt)
            || Self::looks_like_secret(&request.description)
            || request
                .permission_scope
                .iter()
                .any(|scope| Self::looks_like_secret(scope))
        {
            return Err(InboxError::Invalid(
                "credentials or authorization tokens must never be stored in a question".into(),
            ));
        }
        let mut seen = BTreeSet::new();
        for option in &request.options {
            Self::validate_identity("option id", &option.id)?;
            Self::validate_text("option label", &option.label, 512)?;
            if !seen.insert(option.id.clone()) {
                return Err(InboxError::Invalid("duplicate option id".into()));
            }
            if option
                .permission_scope
                .as_deref()
                .is_some_and(Self::looks_like_secret)
            {
                return Err(InboxError::Invalid(
                    "permission option must name a scope, not a credential".into(),
                ));
            }
        }
        if matches!(request.expected, InboxExpected::Choice { .. }) && request.options.len() < 2 {
            return Err(InboxError::Invalid(
                "a choice request needs at least two options".into(),
            ));
        }
        if matches!(request.expected, InboxExpected::Confirmation)
            && request.kind == InboxRequestKind::Choice
        {
            return Err(InboxError::Invalid(
                "choice kind needs a choice expected answer".into(),
            ));
        }
        Ok(())
    }

    fn deliver_inbox_event(&self, workload_id: &str, request_id: &str, outcome: WaitOutcome) {
        let service = WaitService::new(self.journal.clone(), self.clock.clone());
        let _ = service.deliver_event(workload_id, &Self::event_key(request_id), outcome);
    }

    pub fn ask(&self, request: AskRequest) -> Result<AskOutcome, InboxError> {
        Self::validate_ask(&request)?;
        let id = Self::stable_id(&request);
        let now = self.now();
        let guard = self.journal.acquire(&request.workload_id, now)?;
        let mut workload = if self.journal.path_for(&request.workload_id).exists() {
            self.journal.load(&request.workload_id)?
        } else {
            Workload::new(&request.workload_id, "agent inbox requests", now)
        };
        if let Some(existing) = workload.inbox_requests.iter().find(|item| {
            item.id == id
                || (!request.dedupe_key.is_empty() && item.id == Self::stable_id_for_existing(item))
        }) {
            let same = existing.owner == request.owner
                && existing.agent_id == request.agent_id
                && existing.project_id == request.project_id
                && existing.conversation_id == request.conversation_id
                && existing.task_id == request.task_id
                && existing.task_revision == request.task_revision
                && existing.kind == request.kind
                && existing.prompt == request.prompt
                && existing.expected == request.expected
                && existing.options == request.options;
            if !same {
                return Err(InboxError::Conflict(
                    "same request id already exists with different content".into(),
                ));
            }
            return Ok(AskOutcome {
                request: existing.clone(),
                duplicate: true,
                channel_errors: Vec::new(),
            });
        }
        let record = InboxRequestRecord {
            id: id.clone(),
            owner: request.owner,
            workload_id: request.workload_id.clone(),
            agent_id: request.agent_id,
            project_id: request.project_id,
            conversation_id: request.conversation_id,
            task_id: request.task_id,
            checkpoint: request.checkpoint,
            task_revision: request.task_revision,
            scope_digest: request.scope_digest,
            kind: request.kind,
            prompt: request.prompt,
            description: request.description,
            expected: request.expected,
            options: request.options,
            permission_scope: request.permission_scope,
            priority: request.priority,
            expires_at: request.expires_at,
            status: InboxRequestStatus::Pending,
            answer: None,
            invalidated_reason: None,
            created_at: now,
            updated_at: now,
        };
        workload.inbox_requests.push(record.clone());
        let pending_count = workload
            .inbox_requests
            .iter()
            .filter(|item| item.owner == record.owner && Self::is_open(item.status))
            .count();
        self.journal.save(&guard, &mut workload, now)?;
        drop(guard);
        let notification = InboxNotification {
            request_id: record.id.clone(),
            owner: record.owner.clone(),
            workload_id: record.workload_id.clone(),
            agent_id: record.agent_id.clone(),
            project_id: record.project_id.clone(),
            task_id: record.task_id.clone(),
            kind: record.kind,
            prompt: record.prompt.clone(),
            priority: record.priority,
            pending_count,
        };
        let mut channel_errors = Vec::new();
        let channels = self
            .channels
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        for channel in channels {
            if let Err(error) = channel.notify(&notification) {
                channel_errors.push((channel.kind(), error));
            }
        }
        Ok(AskOutcome {
            request: record,
            duplicate: false,
            channel_errors,
        })
    }

    fn stable_id_for_existing(item: &InboxRequestRecord) -> String {
        let request = AskRequest {
            owner: item.owner.clone(),
            workload_id: item.workload_id.clone(),
            agent_id: item.agent_id.clone(),
            project_id: item.project_id.clone(),
            conversation_id: item.conversation_id.clone(),
            task_id: item.task_id.clone(),
            checkpoint: item.checkpoint.clone(),
            task_revision: item.task_revision,
            scope_digest: item.scope_digest.clone(),
            kind: item.kind,
            prompt: item.prompt.clone(),
            description: item.description.clone(),
            expected: item.expected.clone(),
            options: item.options.clone(),
            permission_scope: item.permission_scope.clone(),
            priority: item.priority,
            expires_at: item.expires_at,
            dedupe_key: String::new(),
        };
        Self::stable_id(&request)
    }

    fn is_open(status: InboxRequestStatus) -> bool {
        matches!(
            status,
            InboxRequestStatus::Pending | InboxRequestStatus::Deferred
        )
    }

    pub fn list(
        &self,
        owner: &str,
        workload_id: &str,
    ) -> Result<Vec<InboxRequestRecord>, InboxError> {
        let workload = self.journal.load(workload_id)?;
        let mut requests: Vec<InboxRequestRecord> = workload
            .inbox_requests
            .into_iter()
            .filter(|item| item.owner == owner)
            .collect();
        requests.sort_by(|left, right| {
            left.status
                .eq(&InboxRequestStatus::Pending)
                .cmp(&right.status.eq(&InboxRequestStatus::Pending))
                .reverse()
                .then_with(|| right.priority.cmp(&left.priority))
                .then_with(|| left.created_at.cmp(&right.created_at))
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(requests)
    }

    pub fn pending_count(&self, owner: &str, workload_id: &str) -> Result<usize, InboxError> {
        Ok(self
            .list(owner, workload_id)?
            .into_iter()
            .filter(|item| Self::is_open(item.status))
            .count())
    }

    pub fn expire_due(&self, workload_id: &str) -> Result<Vec<String>, InboxError> {
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        if !self.journal.path_for(workload_id).exists() {
            return Ok(Vec::new());
        }
        let mut workload = self.journal.load(workload_id)?;
        let mut expired = Vec::new();
        for request in &mut workload.inbox_requests {
            if Self::is_open(request.status)
                && request
                    .expires_at
                    .is_some_and(|expires_at| expires_at <= now)
            {
                request.status = InboxRequestStatus::Expired;
                request.updated_at = now;
                expired.push(request.id.clone());
            }
        }
        if !expired.is_empty() {
            self.journal.save(&guard, &mut workload, now)?;
        }
        drop(guard);
        for request_id in &expired {
            self.deliver_inbox_event(
                workload_id,
                request_id,
                WaitOutcome::Failed("expired".into()),
            );
        }
        Ok(expired)
    }

    pub fn cancel(
        &self,
        owner: &str,
        workload_id: &str,
        request_id: &str,
    ) -> Result<InboxResolution, InboxError> {
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = self.journal.load(workload_id)?;
        let request = workload
            .inbox_requests
            .iter_mut()
            .find(|item| item.id == request_id && item.owner == owner)
            .ok_or(InboxError::NotFound)?;
        if !Self::is_open(request.status) {
            return Err(InboxError::Conflict(
                "only an open request can be cancelled".into(),
            ));
        }
        request.status = InboxRequestStatus::Cancelled;
        request.updated_at = now;
        self.journal.save(&guard, &mut workload, now)?;
        drop(guard);
        self.deliver_inbox_event(
            workload_id,
            request_id,
            WaitOutcome::Failed("cancelled".into()),
        );
        Ok(InboxResolution::Cancelled)
    }

    /// Invalidate an open request because its task revision or scope changed.
    pub fn invalidate_request(
        &self,
        owner: &str,
        workload_id: &str,
        request_id: &str,
        reason: &str,
    ) -> Result<bool, InboxError> {
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = self.journal.load(workload_id)?;
        let Some(request) = workload
            .inbox_requests
            .iter_mut()
            .find(|item| item.id == request_id && item.owner == owner)
        else {
            return Err(InboxError::NotFound);
        };
        if !Self::is_open(request.status) {
            return Ok(false);
        }
        request.status = InboxRequestStatus::Invalidated;
        request.invalidated_reason = Some(reason.to_string());
        request.updated_at = now;
        self.journal.save(&guard, &mut workload, now)?;
        drop(guard);
        self.deliver_inbox_event(workload_id, request_id, WaitOutcome::Failed(reason.into()));
        Ok(true)
    }

    pub fn answer_natural(
        &self,
        owner: &str,
        workload_id: &str,
        request_id: &str,
        text: &str,
        current_revision: u64,
        current_scope_digest: &str,
    ) -> Result<InboxResolution, InboxError> {
        let now = self.now();
        let guard = self.journal.acquire(workload_id, now)?;
        let mut workload = self.journal.load(workload_id)?;
        let position = workload
            .inbox_requests
            .iter()
            .position(|item| item.id == request_id && item.owner == owner)
            .ok_or(InboxError::NotFound)?;
        let snapshot = workload.inbox_requests[position].clone();
        if !Self::is_open(snapshot.status) {
            return Err(InboxError::Conflict("request is no longer open".into()));
        }
        if snapshot
            .expires_at
            .is_some_and(|expires_at| expires_at <= now)
        {
            workload.inbox_requests[position].status = InboxRequestStatus::Expired;
            workload.inbox_requests[position].updated_at = now;
            self.journal.save(&guard, &mut workload, now)?;
            drop(guard);
            self.deliver_inbox_event(
                workload_id,
                request_id,
                WaitOutcome::Failed("expired".into()),
            );
            return Ok(InboxResolution::Expired);
        }
        if snapshot.task_revision != current_revision
            || snapshot.scope_digest != current_scope_digest
        {
            let reason = if snapshot.task_revision != current_revision {
                "task_revision_changed"
            } else {
                "scope_changed"
            };
            workload.inbox_requests[position].status = InboxRequestStatus::Invalidated;
            workload.inbox_requests[position].invalidated_reason = Some(reason.into());
            workload.inbox_requests[position].updated_at = now;
            self.journal.save(&guard, &mut workload, now)?;
            drop(guard);
            self.deliver_inbox_event(workload_id, request_id, WaitOutcome::Failed(reason.into()));
            return Ok(InboxResolution::Invalidated(reason.into()));
        }
        let intent = interpret_reply(&snapshot, text);
        let validated = validate_intent(&snapshot, intent);
        let (status, resolution) = match validated {
            ValidatedReply::Answered(answer) => (
                InboxRequestStatus::Answered,
                InboxResolution::Answered(answer.clone()),
            ),
            ValidatedReply::Deferred(answer) => (
                InboxRequestStatus::Deferred,
                InboxResolution::Deferred(answer.clone()),
            ),
            ValidatedReply::NeedsClarification(question) => {
                return Ok(InboxResolution::NeedsClarification { question });
            }
        };
        workload.inbox_requests[position].status = status;
        workload.inbox_requests[position].answer = match &resolution {
            InboxResolution::Answered(answer) | InboxResolution::Deferred(answer) => {
                Some(answer.clone())
            }
            _ => None,
        };
        workload.inbox_requests[position].updated_at = now;
        self.journal.save(&guard, &mut workload, now)?;
        drop(guard);
        if let InboxResolution::Answered(answer) = &resolution {
            let outcome = if answer.kind == InboxAnswerKind::Reject {
                WaitOutcome::Failed("user_rejected".into())
            } else {
                WaitOutcome::Succeeded
            };
            self.deliver_inbox_event(workload_id, request_id, outcome);
        }
        Ok(resolution)
    }
}

enum ValidatedReply {
    Answered(InboxAnswer),
    Deferred(InboxAnswer),
    NeedsClarification(String),
}

fn validate_intent(record: &InboxRequestRecord, intent: ReplyIntent) -> ValidatedReply {
    match (&record.expected, intent) {
        (InboxExpected::Text, ReplyIntent::Text(text)) => {
            let text = text.trim().to_string();
            if text.is_empty() {
                ValidatedReply::NeedsClarification("Please write an answer.".into())
            } else {
                ValidatedReply::Answered(InboxAnswer {
                    kind: InboxAnswerKind::Text,
                    text,
                    selected: Vec::new(),
                    deferred: Vec::new(),
                    note: None,
                })
            }
        }
        (InboxExpected::Text, ReplyIntent::Defer { note }) => {
            ValidatedReply::Deferred(InboxAnswer {
                kind: InboxAnswerKind::Defer,
                text: String::new(),
                selected: Vec::new(),
                deferred: Vec::new(),
                note,
            })
        }
        (InboxExpected::Text, ReplyIntent::Clarify { reason }) => {
            ValidatedReply::NeedsClarification(reason)
        }
        (InboxExpected::Text, ReplyIntent::Approve { note })
        | (InboxExpected::Text, ReplyIntent::Reject { note }) => {
            ValidatedReply::Answered(InboxAnswer {
                kind: InboxAnswerKind::Text,
                text: note.unwrap_or_default(),
                selected: Vec::new(),
                deferred: Vec::new(),
                note: None,
            })
        }
        (InboxExpected::Text, ReplyIntent::Choice { note, .. }) => {
            ValidatedReply::Answered(InboxAnswer {
                kind: InboxAnswerKind::Text,
                text: note.unwrap_or_default(),
                selected: Vec::new(),
                deferred: Vec::new(),
                note: None,
            })
        }
        (InboxExpected::Confirmation, ReplyIntent::Approve { .. }) => {
            // Authorization must never carry a condition or an expanded scope.
            ValidatedReply::Answered(InboxAnswer {
                kind: InboxAnswerKind::Approve,
                text: String::new(),
                selected: Vec::new(),
                deferred: Vec::new(),
                note: None,
            })
        }
        (InboxExpected::Confirmation, ReplyIntent::Reject { note }) => {
            ValidatedReply::Answered(InboxAnswer {
                kind: InboxAnswerKind::Reject,
                text: note.unwrap_or_default(),
                selected: Vec::new(),
                deferred: Vec::new(),
                note: None,
            })
        }
        (InboxExpected::Confirmation, ReplyIntent::Defer { note }) => {
            ValidatedReply::Deferred(InboxAnswer {
                kind: InboxAnswerKind::Defer,
                text: String::new(),
                selected: Vec::new(),
                deferred: Vec::new(),
                note,
            })
        }
        (InboxExpected::Confirmation, ReplyIntent::Text(_)) => ValidatedReply::NeedsClarification(
            "Please answer clearly yes or no; conditions need a new decision.".into(),
        ),
        (InboxExpected::Confirmation, ReplyIntent::Clarify { reason }) => {
            ValidatedReply::NeedsClarification(reason)
        }
        (InboxExpected::Confirmation, ReplyIntent::Choice { .. }) => {
            ValidatedReply::NeedsClarification("Please answer clearly yes or no.".into())
        }
        (
            InboxExpected::Choice { multiple },
            ReplyIntent::Choice {
                selected,
                deferred,
                note,
            },
        ) => {
            let ids: BTreeSet<&str> = record.options.iter().map(|item| item.id.as_str()).collect();
            let selected_valid = selected.iter().all(|item| ids.contains(item.as_str()));
            let deferred_valid = deferred.iter().all(|item| ids.contains(item.as_str()));
            let overlap = selected.iter().any(|item| deferred.contains(item));
            if !selected_valid || !deferred_valid || overlap {
                return ValidatedReply::NeedsClarification(
                    "Some selected options are not part of this question.".into(),
                );
            }
            if !multiple && selected.len() > 1 {
                return ValidatedReply::NeedsClarification("Please select only one option.".into());
            }
            if selected.is_empty() {
                if deferred.is_empty() {
                    ValidatedReply::NeedsClarification(
                        "Please name the option or options you mean.".into(),
                    )
                } else {
                    ValidatedReply::Deferred(InboxAnswer {
                        kind: InboxAnswerKind::Defer,
                        text: String::new(),
                        selected: Vec::new(),
                        deferred,
                        note,
                    })
                }
            } else {
                ValidatedReply::Answered(InboxAnswer {
                    kind: InboxAnswerKind::Choice,
                    text: String::new(),
                    selected,
                    deferred,
                    note,
                })
            }
        }
        (InboxExpected::Choice { .. }, ReplyIntent::Defer { note }) => {
            ValidatedReply::Deferred(InboxAnswer {
                kind: InboxAnswerKind::Defer,
                text: String::new(),
                selected: Vec::new(),
                deferred: Vec::new(),
                note,
            })
        }
        (InboxExpected::Choice { .. }, ReplyIntent::Clarify { reason }) => {
            ValidatedReply::NeedsClarification(reason)
        }
        (InboxExpected::Choice { .. }, ReplyIntent::Text(text)) => {
            ValidatedReply::NeedsClarification(format!(
                "Please choose by option name or number. I did not assign this answer: {text}"
            ))
        }
        (InboxExpected::Choice { .. }, ReplyIntent::Approve { .. }) => {
            ValidatedReply::NeedsClarification("Please name which option you approve.".into())
        }
        (InboxExpected::Choice { .. }, ReplyIntent::Reject { .. }) => {
            ValidatedReply::Answered(InboxAnswer {
                kind: InboxAnswerKind::Reject,
                text: String::new(),
                selected: Vec::new(),
                deferred: Vec::new(),
                note: None,
            })
        }
    }
}

/// Interpret user wording without granting anything. Authorization validation happens
/// separately in `validate_intent`.
pub fn interpret_reply(record: &InboxRequestRecord, text: &str) -> ReplyIntent {
    let cleaned = text.trim();
    if cleaned.is_empty() {
        return ReplyIntent::Clarify {
            reason: "The answer is empty.".into(),
        };
    }
    let lower = normalize(cleaned);
    let plain = lower.replace(" , ", " ").replace(" ; ", " ");
    let has_condition = [
        " ale ",
        "but",
        "až po",
        "az po",
        "after ",
        "jen pokud",
        "only if",
        "nepublikuj",
        "don't publish",
        "do not ",
        "také",
        "taky",
        "also ",
        "nejdřív",
        "nejdriv",
        "nejprve",
        "wait until",
        "po dokončení",
        "po dokonceni",
        "zatím nic",
        "zatim nic",
        "not yet",
        "pod podmínkou",
        "za předpokladu",
        "only when",
        "když ",
        "kdyz ",
    ]
    .iter()
    .any(|marker| contains_word(&plain, marker.trim()));
    let has_defer = [
        "zítra",
        "zitra",
        "později",
        "pozdeji",
        "remind",
        "připomeň",
        "pripomen",
        "defer",
        "later",
        "next week",
        "příští týden",
        "pristi tyden",
        "ještě promyslíme",
        "jeste promyslime",
        "promyslíme",
        "promyslime",
        "still thinking",
        "ještě uvidíme",
        "jeste uvidime",
    ]
    .iter()
    .any(|marker| lower.contains(marker));
    let reject_phrase = matches!(
        plain.as_str(),
        "ne" | "no"
            | "ne, děkuji"
            | "no, thanks"
            | "zamítám"
            | "zamitam"
            | "reject"
            | "nesouhlasím"
            | "nesouhlasim"
            | "nic z toho"
            | "stop"
            | "cancel"
    );
    let exact_approve = matches!(
        plain.as_str(),
        "ano"
            | "yes"
            | "jo"
            | "souhlasím"
            | "souhlasim"
            | "schvaluji"
            | "můžeš"
            | "muzes"
            | "ok"
            | "okay"
            | "pokračuj"
            | "pokracuj"
            | "approved"
            | "approve"
            | "go ahead"
            | "ano můžeš pokračovat"
            | "ano muzes pokracovat"
    );
    let starts_yes =
        plain == "ano" || plain.starts_with("ano ") || plain == "yes" || plain.starts_with("yes ");
    let approving_verb = [
        "schvaluji",
        "souhlasím",
        "souhlasim",
        "můžeš",
        "muzes",
        "pokračuj",
        "pokracuj",
        "approve",
        "approved",
        "ok",
        "můžeme",
        "muzeme",
    ]
    .iter()
    .any(|verb| plain.split_whitespace().any(|word| word == *verb));
    let approve_phrase =
        exact_approve || (starts_yes && approving_verb && !has_condition && !has_defer);
    if matches!(record.expected, InboxExpected::Choice { .. }) {
        let (selected, deferred) = parse_choices(record, &lower);
        if !selected.is_empty() || !deferred.is_empty() {
            return ReplyIntent::Choice {
                selected,
                deferred,
                note: Some(cleaned.to_string()),
            };
        }
        if reject_phrase || lower == "ne" || lower == "no" {
            return ReplyIntent::Reject { note: None };
        }
        if has_defer {
            return ReplyIntent::Defer {
                note: Some(cleaned.to_string()),
            };
        }
        if approve_phrase {
            return ReplyIntent::Clarify {
                reason: "Please name which option you approve.".into(),
            };
        }
        return ReplyIntent::Text(cleaned.to_string());
    }
    if matches!(record.expected, InboxExpected::Text) {
        // A text question takes the owner's words as text; it is not an operation approval.
        return ReplyIntent::Text(cleaned.to_string());
    }
    if reject_phrase {
        return ReplyIntent::Reject { note: None };
    }
    if approve_phrase {
        if record.kind.is_authorization() && has_condition {
            return ReplyIntent::Clarify {
                reason: "The reply adds a condition; please approve or reject the exact operation."
                    .into(),
            };
        }
        return ReplyIntent::Approve {
            note: Some(cleaned.to_string()),
        };
    }
    if record.kind.is_authorization() {
        if has_defer {
            return ReplyIntent::Defer {
                note: Some(cleaned.to_string()),
            };
        }
        if starts_yes {
            // "Ano, můžeš pokračovat, ale zatím nic nepublikuj." must not approve.
            return ReplyIntent::Clarify {
                reason: "The reply is conditional or not an exact yes/no decision.".into(),
            };
        }
        return ReplyIntent::Clarify {
            reason: "Please approve or reject this exact request in plain words.".into(),
        };
    }
    if has_defer && cleaned.split_whitespace().count() <= 8 {
        return ReplyIntent::Defer {
            note: Some(cleaned.to_string()),
        };
    }
    if has_condition && lower.starts_with("ano") {
        // A condition on a normal question is still just information for the agent,
        // never an authorization; store the full text as the answer.
        return ReplyIntent::Text(cleaned.to_string());
    }
    ReplyIntent::Text(cleaned.to_string())
}

fn normalize(text: &str) -> String {
    let lowered = text.to_lowercase().replace(',', " , ").replace(';', " ; ");
    let mut out = String::new();
    for word in lowered.split_whitespace() {
        let word = if word == "," || word == ";" {
            word
        } else {
            word.trim_matches(|c: char| {
                matches!(c, '.' | '!' | '?' | ':' | '"' | '(' | ')' | '„' | '“')
            })
        };
        if word.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.contains(' ') {
        return haystack.contains(needle);
    }
    haystack
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .any(|word| word == needle)
}

fn parse_choices(record: &InboxRequestRecord, lower: &str) -> (Vec<String>, Vec<String>) {
    let options = &record.options;
    let mut selected_indexes = BTreeSet::new();
    let mut deferred_indexes = BTreeSet::new();
    if lower.contains("first two") || lower.contains("první dvě") || lower.contains("prvni dve") {
        selected_indexes.extend([0usize, 1usize]);
    }
    if lower.contains("first three") || lower.contains("první tři") || lower.contains("prvni tri")
    {
        selected_indexes.extend([0usize, 1usize, 2usize]);
    }
    if lower.contains("all options")
        || lower.contains("všechny varianty")
        || lower.contains("vsechny varianty")
        || lower.contains("všechny možnosti")
        || lower.contains("vsechny moznosti")
        || lower == "all"
        || lower == "vše"
    {
        selected_indexes.extend(0..options.len());
    }
    let deferred_markers = [
        "ještě",
        "jeste",
        "promyslíme",
        "promyslime",
        "still",
        "later",
        "později",
        "pozdeji",
        "uvidíme",
        "uvidime",
    ];
    for clause in lower.split([',', ';']) {
        let clause_deferred = deferred_markers
            .iter()
            .any(|marker| clause.contains(marker));
        for index in extract_ordinals(clause) {
            if index >= options.len() {
                continue;
            }
            if clause_deferred {
                deferred_indexes.insert(index);
            } else {
                selected_indexes.insert(index);
            }
        }
    }
    // "ale"/"but" joins two clauses without a comma sometimes.
    if let Some((_, after)) = lower
        .split_once(" ale ")
        .or_else(|| lower.split_once(" but "))
    {
        for index in extract_ordinals(after) {
            if index < options.len() {
                deferred_indexes.insert(index);
            }
        }
    }
    let selected = selected_indexes
        .into_iter()
        .filter(|index| !deferred_indexes.contains(index))
        .filter_map(|index| options.get(index).map(|option| option.id.clone()))
        .collect();
    let deferred = deferred_indexes
        .into_iter()
        .filter_map(|index| options.get(index).map(|option| option.id.clone()))
        .collect();
    (selected, deferred)
}

fn extract_ordinals(text: &str) -> Vec<usize> {
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let mut out = Vec::new();
    for word in words {
        let index = match word {
            "first" | "první" | "prvni" | "1" | "one" | "jedna" | "jedni" => Some(0),
            "second" | "druhou" | "druhá" | "druha" | "2" | "two" | "dva" | "dvě" | "dve" => {
                Some(1)
            }
            "third" | "třetí" | "treti" | "3" | "three" | "tři" | "tri" => Some(2),
            "fourth" | "čtvrtý" | "ctvrty" | "4" => Some(3),
            "fifth" | "pátý" | "paty" | "5" => Some(4),
            _ => None,
        };
        if let Some(index) = index
            && !out.contains(&index)
        {
            out.push(index);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI64;

    fn fixture() -> (
        tempfile::TempDir,
        AgentInbox,
        Arc<RecordingInboxChannel>,
        Arc<AtomicI64>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(AtomicI64::new(1_000));
        let channel = Arc::new(RecordingInboxChannel::new(InboxChannelKind::Desktop));
        let journal = Journal::at(dir.path().join("workloads"));
        let inbox = AgentInbox::new(journal, {
            let clock = clock.clone();
            Arc::new(move || clock.load(Ordering::Acquire))
        })
        .with_channel(channel.clone());
        (dir, inbox, channel, clock)
    }

    fn ask(kind: InboxRequestKind, expected: InboxExpected, prompt: &str) -> AskRequest {
        let options = if matches!(expected, InboxExpected::Choice { .. }) {
            vec![
                InboxOption {
                    id: "a".into(),
                    label: "Option A".into(),
                    permission_scope: None,
                },
                InboxOption {
                    id: "b".into(),
                    label: "Option B".into(),
                    permission_scope: None,
                },
                InboxOption {
                    id: "c".into(),
                    label: "Option C".into(),
                    permission_scope: None,
                },
            ]
        } else {
            Vec::new()
        };
        AskRequest {
            owner: "owner".into(),
            workload_id: "project-a".into(),
            agent_id: "agent-1".into(),
            project_id: "A".into(),
            conversation_id: "conv-1".into(),
            task_id: "task-1".into(),
            checkpoint: "checkpoint-7".into(),
            task_revision: 3,
            scope_digest: "scope-1".into(),
            kind,
            prompt: prompt.into(),
            description: "Please decide.".into(),
            expected,
            options,
            permission_scope: vec!["workspace:read".into()],
            priority: 5,
            expires_at: Some(2_000),
            dedupe_key: "ask-1".into(),
        }
    }

    #[test]
    fn question_is_durable_and_idempotent_across_restart_with_notifications() {
        let (dir, inbox, channel, clock) = fixture();
        let first = inbox
            .ask(ask(
                InboxRequestKind::Question,
                InboxExpected::Text,
                "Which branch?",
            ))
            .unwrap();
        assert!(!first.duplicate);
        assert_eq!(channel.unread(), 1);
        assert_eq!(channel.notifications()[0].request_id, first.request.id);
        assert_eq!(inbox.pending_count("owner", "project-a").unwrap(), 1);
        let duplicate = inbox
            .ask(ask(
                InboxRequestKind::Question,
                InboxExpected::Text,
                "Which branch?",
            ))
            .unwrap();
        assert!(duplicate.duplicate);
        assert_eq!(duplicate.request.id, first.request.id);
        assert_eq!(channel.unread(), 1, "duplicate ask is not notified twice");
        drop(inbox);
        let restarted = AgentInbox::new(Journal::at(dir.path().join("workloads")), {
            let clock = clock.clone();
            Arc::new(move || clock.load(Ordering::Acquire))
        });
        let listed = restarted.list("owner", "project-a").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].prompt, "Which branch?");
        assert_eq!(
            restarted
                .answer_natural(
                    "owner",
                    "project-a",
                    &first.request.id,
                    "feature/inbox",
                    3,
                    "scope-1"
                )
                .unwrap(),
            InboxResolution::Answered(InboxAnswer {
                kind: InboxAnswerKind::Text,
                text: "feature/inbox".into(),
                selected: Vec::new(),
                deferred: Vec::new(),
                note: None,
            })
        );
        assert_eq!(restarted.pending_count("owner", "project-a").unwrap(), 0);
    }

    #[test]
    fn conditional_natural_approval_requires_clarification_and_never_approves() {
        let (_dir, inbox, _channel, _clock) = fixture();
        let request = inbox
            .ask(ask(
                InboxRequestKind::Approval,
                InboxExpected::Confirmation,
                "Publish release 1.2?",
            ))
            .unwrap()
            .request;
        let before = inbox.list("owner", "project-a").unwrap();
        let resolution = inbox
            .answer_natural(
                "owner",
                "project-a",
                &request.id,
                "Ano, můžeš pokračovat, ale zatím nic nepublikuj.",
                3,
                "scope-1",
            )
            .unwrap();
        assert!(matches!(
            resolution,
            InboxResolution::NeedsClarification { .. }
        ));
        let after = inbox.list("owner", "project-a").unwrap();
        assert_eq!(after[0].status, InboxRequestStatus::Pending);
        assert_eq!(after[0].updated_at, before[0].updated_at);
        assert!(after[0].answer.is_none());
        // Exact plain approval is accepted deterministically.
        assert!(matches!(
            inbox
                .answer_natural(
                    "owner",
                    "project-a",
                    &request.id,
                    "Ano, schvaluji.",
                    3,
                    "scope-1"
                )
                .unwrap(),
            InboxResolution::Answered(InboxAnswer {
                kind: InboxAnswerKind::Approve,
                ..
            })
        ));
    }

    #[test]
    fn natural_choice_accepts_first_two_and_defers_third_without_expanding_bounds() {
        let (_dir, inbox, _channel, _clock) = fixture();
        let request = inbox
            .ask(ask(
                InboxRequestKind::Choice,
                InboxExpected::Choice { multiple: true },
                "Which variants?",
            ))
            .unwrap()
            .request;
        let resolution = inbox
            .answer_natural(
                "owner",
                "project-a",
                &request.id,
                "První dvě varianty schvaluji, třetí ještě promyslíme.",
                3,
                "scope-1",
            )
            .unwrap();
        let InboxResolution::Answered(answer) = resolution else {
            panic!("expected answer");
        };
        assert_eq!(answer.kind, InboxAnswerKind::Choice);
        assert_eq!(answer.selected, vec!["a", "b"]);
        assert_eq!(answer.deferred, vec!["c"]);
        // Unknown option mention never becomes a selection.
        let second = inbox
            .ask({
                let mut next = ask(
                    InboxRequestKind::Choice,
                    InboxExpected::Choice { multiple: true },
                    "Which variants now?",
                );
                next.dedupe_key = "ask-2".into();
                next.task_revision = 3;
                next
            })
            .unwrap()
            .request;
        let resolution = inbox
            .answer_natural("owner", "project-a", &second.id, "first two", 3, "scope-1")
            .unwrap();
        assert!(matches!(resolution, InboxResolution::Answered(_)));
        let third = inbox
            .ask({
                let mut next = ask(
                    InboxRequestKind::Choice,
                    InboxExpected::Choice { multiple: false },
                    "Pick one.",
                );
                next.dedupe_key = "ask-3".into();
                next
            })
            .unwrap()
            .request;
        assert!(matches!(
            inbox
                .answer_natural("owner", "project-a", &third.id, "first two", 3, "scope-1")
                .unwrap(),
            InboxResolution::NeedsClarification { .. }
        ));
    }

    #[test]
    fn defer_expiry_revision_and_scope_never_approve_or_leak_between_owners() {
        let (_dir, inbox, _channel, clock) = fixture();
        let request = inbox
            .ask(ask(
                InboxRequestKind::Approval,
                InboxExpected::Confirmation,
                "Deploy now?",
            ))
            .unwrap()
            .request;
        let defer = inbox
            .answer_natural(
                "owner",
                "project-a",
                &request.id,
                "Připomeň mi to zítra kolem deváté.",
                3,
                "scope-1",
            )
            .unwrap();
        assert!(matches!(defer, InboxResolution::Deferred(_)));
        assert_eq!(inbox.pending_count("owner", "project-a").unwrap(), 1);
        // Another owner cannot answer this request.
        assert!(matches!(
            inbox.answer_natural("other", "project-a", &request.id, "ano", 3, "scope-1"),
            Err(InboxError::NotFound)
        ));
        // A newer task revision invalidates the stale approval request.
        let changed = inbox
            .answer_natural("owner", "project-a", &request.id, "ano", 4, "scope-1")
            .unwrap();
        assert_eq!(
            changed,
            InboxResolution::Invalidated("task_revision_changed".into())
        );
        assert!(matches!(
            inbox.answer_natural("owner", "project-a", &request.id, "ano", 4, "scope-1"),
            Err(InboxError::Conflict(_))
        ));
        // Timeout never becomes approval.
        let mut late = ask(
            InboxRequestKind::Approval,
            InboxExpected::Confirmation,
            "Late deploy?",
        );
        late.dedupe_key = "late".into();
        late.expires_at = Some(1_001);
        let late = inbox.ask(late).unwrap().request;
        clock.store(2_000, Ordering::Release);
        assert_eq!(
            inbox.expire_due("project-a").unwrap(),
            vec![late.id.clone()]
        );
        assert!(matches!(
            inbox.answer_natural("owner", "project-a", &late.id, "ano", 3, "scope-1"),
            Err(InboxError::Conflict(_))
        ));
    }

    #[test]
    fn natural_answer_wakes_a_durable_wait_but_defer_and_clarification_do_not() {
        let (dir, inbox, _channel, clock) = fixture();
        let request = inbox
            .ask(ask(
                InboxRequestKind::Approval,
                InboxExpected::Confirmation,
                "Deploy now?",
            ))
            .unwrap()
            .request;
        let service = WaitService::new(Journal::at(dir.path().join("workloads")), {
            let clock = clock.clone();
            Arc::new(move || clock.load(Ordering::Acquire))
        });
        let wait = service
            .register(
                "project-a",
                "task-1",
                "agent-1",
                rc_core::workload::WaitKind::Event {
                    key: AgentInbox::event_key(&request.id),
                },
                None,
            )
            .unwrap();
        assert!(service.poll().unwrap().is_empty());
        let clarification = inbox
            .answer_natural(
                "owner",
                "project-a",
                &request.id,
                "Ano, můžeš, ale nic nepublikuj.",
                3,
                "scope-1",
            )
            .unwrap();
        assert!(matches!(
            clarification,
            InboxResolution::NeedsClarification { .. }
        ));
        assert!(
            service.poll().unwrap().is_empty(),
            "clarification does not wake work"
        );
        let deferred = inbox
            .answer_natural(
                "owner",
                "project-a",
                &request.id,
                "Připomeň mi to zítra.",
                3,
                "scope-1",
            )
            .unwrap();
        assert!(matches!(deferred, InboxResolution::Deferred(_)));
        assert!(
            service.poll().unwrap().is_empty(),
            "deferral does not wake work"
        );
        let answered = inbox
            .answer_natural("owner", "project-a", &request.id, "Ano.", 3, "scope-1")
            .unwrap();
        assert!(matches!(answered, InboxResolution::Answered(_)));
        let batch = service.claim_ready("worker", 60).unwrap();
        assert_eq!(batch.claimed.len(), 1);
        assert_eq!(batch.claimed[0].record.id, wait.id);
        assert_eq!(
            batch.claimed[0].record.outcome,
            Some(WaitOutcome::Succeeded)
        );
    }

    #[test]
    fn credentials_are_refused_and_channel_failure_does_not_lose_the_request() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(AtomicI64::new(1_000));
        let failing = Arc::new(RecordingInboxChannel::failing(InboxChannelKind::Desktop));
        let inbox = AgentInbox::new(
            Journal::at(dir.path().join("workloads")),
            Arc::new(move || clock.load(Ordering::Acquire)),
        )
        .with_channel(failing);
        let mut secret = ask(
            InboxRequestKind::Question,
            InboxExpected::Text,
            "Use token?",
        );
        secret.dedupe_key = "secret".into();
        secret.prompt = "Bearer abc123".into();
        assert!(matches!(inbox.ask(secret), Err(InboxError::Invalid(_))));
        let outcome = inbox
            .ask(ask(
                InboxRequestKind::Question,
                InboxExpected::Text,
                "Which branch?",
            ))
            .unwrap();
        assert_eq!(outcome.channel_errors.len(), 1);
        assert_eq!(inbox.pending_count("owner", "project-a").unwrap(), 1);
    }
}
