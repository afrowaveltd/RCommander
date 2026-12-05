//! The worker-to-window approval channel for consequential workload operations (priority 1).
//!
//! A workload worker runs on its own thread with no window, so it cannot ask the owner anything by
//! itself. This module is the one structured way it can: a [`ApprovalRequest`] describes exactly what
//! is about to happen, the GUI renders it with the application's own controls, and the answer comes
//! back as a [`ApprovalDecision`]. It reuses the pattern the chat's tool questions already use — a
//! bounded channel, a deadline, and silence that is never consent — rather than inventing a second
//! question mechanism.
//!
//! Five properties are structural rather than aspirational.
//!
//! **Silence is never consent.** A timeout, a closed dialog, a shutdown, a dropped handle or a
//! cancelled run each produce [`Ask::Expired`], [`Ask::Cancelled`] or [`Ask::ShuttingDown`], and
//! every one of them is treated as "not approved".
//!
//! **The request is bound, not paraphrased.** It names the workload, its approved assignment
//! revision, the step, the operation identifier, the capability, the exact input and a fingerprint of
//! all of them. An approval answers *that* binding, and the executor then runs exactly the operation
//! it asked about — so an approval for one resource cannot authorize another.
//!
//! **A scope is stated, never implied.** [`ApprovalScope::Once`] covers one operation.
//! [`ApprovalScope::Session`] covers one capability in one target directory for the rest of this run
//! and nothing else; it is memory-only and disappears with the run.
//!
//! **Nothing here authorizes anything.** The application's policy engine still decides whether the
//! operation is permitted at all, and it is consulted *before* the question is asked. An approval is
//! a person agreeing to an operation the application already allowed this workload to attempt.
//!
//! **The worker cannot block forever.** Every wait is bounded by the caller's timeout and by the run's
//! own cancellation and shutdown signals, so a window that never answers cannot wedge an executor.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The largest operation input a request will carry to a dialog.
const MAX_INPUT_CHARS: usize = 4_096;

/// What the owner agreed to cover, stated as one of two scopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalScope {
    /// This one operation. The next operation asks again.
    Once,
    /// This capability, in this target directory, for the rest of this run.
    ///
    /// Memory-only on purpose: a scope that outlived the run would be a standing permission nobody
    /// is watching, and the owner asked for an answer about this work.
    Session,
}

impl ApprovalScope {
    /// A bounded identifier safe to record.
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalScope::Once => "once",
            ApprovalScope::Session => "session",
        }
    }
}

/// What the owner said about one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// Approved, within the given scope.
    Approve(ApprovalScope),
    /// Refused. The operation does not run and nothing is replayed automatically.
    Deny,
    /// Not now. The work is paused durably and may be continued later.
    Defer,
}

impl ApprovalDecision {
    /// True when this decision permits the operation.
    pub fn approves(self) -> bool {
        matches!(self, ApprovalDecision::Approve(_))
    }
}

/// One consequential operation, as the owner is asked about it.
///
/// Every field is part of the question rather than decoration: a dialogue that showed only the
/// capability and the target would leave the owner unable to tell one artifact from another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// The durable workload this operation belongs to.
    pub workload: String,
    /// The revision of the workload record the operation was planned against.
    pub revision: u64,
    /// The step that would perform it.
    pub step: String,
    /// The operation identifier inside the step; replaying it is the same work.
    pub operation: String,
    /// The capability the operation needs.
    pub capability: String,
    /// What the plan says it does, in the planner's words.
    pub intent: String,
    /// The exact input the tool will receive.
    pub input: String,
    /// What the operation would touch, resolved for display.
    pub target: String,
    /// The permission the application's policy engine names for it.
    pub permission: String,
    /// What agreeing actually permits, as localisation keys.
    pub consequences: Vec<&'static str>,
    /// True when this application can undo the effect. False is the honest default.
    pub reversible: bool,
    /// Fingerprint of the whole binding, so a changed operation is visibly a different question.
    pub fingerprint: String,
}

impl ApprovalRequest {
    /// The part of the request the session scope covers, when the owner chooses it.
    ///
    /// A scope is bound to the capability *and* the directory it was granted for, so "this kind of
    /// operation in this directory" can never be read as "this kind of operation anywhere".
    pub fn scope_key(&self) -> String {
        format!("{}|{}", self.capability, self.target)
    }

    /// A bounded, non-secret description for a log line.
    pub fn summary(&self) -> String {
        format!(
            "{} on {} ({})",
            self.capability,
            bounded(&self.target, 200),
            self.permission
        )
    }
}

/// Where one ask ended, as the run must report it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// A person approved it, within the given scope.
    Approved(ApprovalScope),
    /// A person refused it.
    Denied,
    /// A person deferred it, so the work pauses rather than failing.
    Deferred,
    /// Nothing answered in time. Not approval.
    Expired,
    /// The owner cancelled the run while the question was open.
    Cancelled,
    /// The application is closing while the question is open.
    ShuttingDown,
}

impl Ask {
    /// True when the operation may run.
    pub fn approved(self) -> bool {
        matches!(self, Ask::Approved(_))
    }

    /// True when the owner's answer is the reason the run stopped, rather than a failure of it.
    ///
    /// A refused, deferred or unanswered question is a normal outcome: it stops this run at a safe
    /// point and is recorded as a decision the owner may revisit, never as an agent failure.
    pub fn stops_the_run(self) -> bool {
        !self.approved()
    }

    /// The recorded reason this run is durable-paused because of, when the owner caused it.
    pub fn pause_reason(self) -> Option<rc_core::provider_capacity::PauseReason> {
        match self {
            Ask::Approved(_) | Ask::Cancelled | Ask::ShuttingDown => None,
            Ask::Denied => Some(rc_core::provider_capacity::PauseReason::other_verified(
                "you declined this operation",
            )),
            Ask::Deferred => Some(rc_core::provider_capacity::PauseReason::other_verified(
                "waiting for your approval",
            )),
            Ask::Expired => Some(rc_core::provider_capacity::PauseReason::other_verified(
                "the approval question went unanswered",
            )),
        }
    }
}

/// The worker end of the channel: it registers a question and waits for the answer.
///
/// The open questions live in a map shared with the [`crate::workload_exec::RunHandle`], so the GUI
/// answers through the handle it already owns instead of through a sender it had to keep from an
/// event. A question nobody can answer therefore cannot be answered by accident.
pub(crate) struct ApprovalGate {
    open: Arc<Mutex<BTreeMap<u64, Sender<ApprovalDecision>>>>,
    next: AtomicU64,
    timeout: Duration,
    approved: Mutex<Vec<String>>,
}

impl ApprovalGate {
    pub(crate) fn new(
        open: Arc<Mutex<BTreeMap<u64, Sender<ApprovalDecision>>>>,
        timeout: Duration,
    ) -> Self {
        Self {
            open,
            next: AtomicU64::new(1),
            timeout,
            approved: Mutex::new(Vec::new()),
        }
    }

    /// Ask about one operation, waiting at most the configured timeout.
    ///
    /// `announce` publishes the question to the application. `control` is polled while waiting so a
    /// cancellation or an orderly shutdown is honoured immediately rather than after the timeout.
    pub(crate) fn ask(
        &self,
        request: &ApprovalRequest,
        announce: impl FnOnce(u64),
        control: &crate::workload_exec::RunControl,
    ) -> Ask {
        // A session-scoped grant for this exact capability and target directory is already the
        // owner's answer to the same question, so asking again would be asking them to repeat it.
        if self.session_granted(request) {
            return Ask::Approved(ApprovalScope::Session);
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = channel();
        match self.open.lock() {
            Ok(mut open) => {
                open.insert(id, sender);
            }
            Err(_) => return Ask::Expired,
        }
        announce(id);
        let deadline = Instant::now() + self.timeout;
        loop {
            match receiver.recv_timeout(Duration::from_millis(25)) {
                Ok(decision) => {
                    self.close(id);
                    return self.record(request, decision);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.close(id);
                    return Ask::Expired;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if control.cancelled() {
                        self.close(id);
                        return Ask::Cancelled;
                    }
                    if control.shutting_down() {
                        self.close(id);
                        return Ask::ShuttingDown;
                    }
                    if Instant::now() >= deadline {
                        self.close(id);
                        return Ask::Expired;
                    }
                }
            }
        }
    }

    /// Forget one open question, whether it was answered, expired or abandoned.
    fn close(&self, id: u64) {
        let mut open = self.open.lock().unwrap_or_else(|error| error.into_inner());
        open.remove(&id);
    }

    /// Record the owner's answer, keeping a session grant for the rest of the run.
    fn record(&self, request: &ApprovalRequest, decision: ApprovalDecision) -> Ask {
        match decision {
            ApprovalDecision::Approve(scope) => {
                if scope == ApprovalScope::Session
                    && let Ok(mut approved) = self.approved.lock()
                    && !approved.iter().any(|key| *key == request.scope_key())
                {
                    approved.push(request.scope_key());
                }
                Ask::Approved(scope)
            }
            ApprovalDecision::Deny => Ask::Denied,
            ApprovalDecision::Defer => Ask::Deferred,
        }
    }

    /// True when the owner already approved this capability in this directory for this run.
    fn session_granted(&self, request: &ApprovalRequest) -> bool {
        self.approved
            .lock()
            .map(|approved| {
                let key = request.scope_key();
                approved.contains(&key)
            })
            .unwrap_or(false)
    }
}

/// Answer one open question on a run.
///
/// Returns false when the question is no longer open — answered already, expired, or belonged to a
/// finished run — so a stale dialog cannot pretend its click did something.
pub(crate) fn answer(
    open: &Arc<Mutex<BTreeMap<u64, Sender<ApprovalDecision>>>>,
    id: u64,
    decision: ApprovalDecision,
) -> bool {
    let sender = match open.lock() {
        Ok(mut open) => open.remove(&id),
        Err(_) => return false,
    };
    sender.is_some_and(|sender| sender.send(decision).is_ok())
}

/// True when a question with this id is still waiting.
pub(crate) fn is_open(open: &Arc<Mutex<BTreeMap<u64, Sender<ApprovalDecision>>>>, id: u64) -> bool {
    open.lock()
        .map(|open| open.contains_key(&id))
        .unwrap_or(false)
}

/// Build the request for one planned operation.
///
/// The target and the permission are resolved here rather than by the dialog, so what the owner reads
/// is derived from the same input the tool receives.
pub(crate) fn request_for(
    workload: &str,
    revision: u64,
    step: &str,
    operation: &rc_core::executor::PlannedOperation,
) -> ApprovalRequest {
    let arguments = rc_core::runtime_tools::Arguments::parse(&operation.input);
    let target = if let (Some(directory), Some(name)) = (&arguments.directory, &arguments.name) {
        directory.join(name).display().to_string()
    } else if let Some(path) = &arguments.path {
        path.display().to_string()
    } else {
        // An operation whose target cannot be named cannot be authorized either; the executor's
        // authorizer refuses it, and the request says so rather than inventing a target.
        String::new()
    };
    let permission = if operation.external_effect {
        "create".to_string()
    } else {
        "read".to_string()
    };
    let fingerprint = fingerprint(workload, revision, step, operation, &target);
    ApprovalRequest {
        workload: workload.to_string(),
        revision,
        step: step.to_string(),
        operation: operation.id.clone(),
        capability: operation.capability.clone(),
        intent: bounded(&operation.intent, 500),
        input: bounded(&operation.input, MAX_INPUT_CHARS),
        target,
        permission,
        consequences: consequences_for(operation),
        // Only an operation this build can prove it can undo is reported as reversible.
        reversible: false,
        fingerprint,
    }
}

/// The consequence keys a dialogue must show for one capability.
fn consequences_for(operation: &rc_core::executor::PlannedOperation) -> Vec<&'static str> {
    if operation.capability == rc_core::runtime_tools::CAPABILITY_ARTIFACT {
        vec![
            "workload.approval.consequence.creates_file",
            "workload.approval.consequence.never_replaces",
            "workload.approval.consequence.guarded_path",
        ]
    } else if operation.external_effect {
        vec!["workload.approval.consequence.effects"]
    } else {
        vec!["workload.approval.consequence.reads"]
    }
}

/// A stable fingerprint of everything the approval answers.
fn fingerprint(
    workload: &str,
    revision: u64,
    step: &str,
    operation: &rc_core::executor::PlannedOperation,
    target: &str,
) -> String {
    // The input is part of the binding: two operations that differ only in what the tool receives
    // are different questions, and a fingerprint that ignored it would let one answer stand for the
    // other.
    let binding = format!(
        "{workload}\u{1f}{revision}\u{1f}{step}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{target}\u{1f}{}",
        operation.id, operation.capability, operation.intent, operation.input
    );
    rc_core::checksum::hash_bytes(binding.as_bytes(), rc_core::checksum::Algorithm::Sha256)
}

/// Trim text to `limit` characters without splitting a character.
fn bounded(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|character| !character.is_control() || *character == '\n')
        .take(limit)
        .collect::<String>()
        .trim()
        .to_string()
}
