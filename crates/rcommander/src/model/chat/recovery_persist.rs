//! The desktop's rolling chat recovery point (CHAT.2, first wiring slice).
//!
//! The durable store lives in `rc_core::chat_recovery`. This module decides *what* is safe to save
//! and *when*: the draft, the admitted turn, the transcript, the model and the privacy evidence.
//! It deliberately does not persist credentials, provider reasoning, sources or grants — a restored
//! remote turn is never re-sent automatically; it goes back through the ordinary review.
//!
//! A first record is written before an ordinary send is allowed to do anything. Later records are
//! written on a short interval from the UI thread and once more on exit. A failure after the first
//! record is reported once but never blocks a turn whose work is already recoverable.

use super::*;
use crate::model::privacy::PrivateEvidence;
use rc_core::chat_recovery::{
    ChatRecoveryState, ChatRecoveryStore, RecoveredBinding, RecoveredLine, RecoveredReceipt,
    RecoveredSettings, RecoveredToolIntent, RecoveredTurn, RecoveredWait, RecoveryError,
};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::time::Instant;

/// The shortest interval between two automatic recovery saves.
const SAVE_INTERVAL: Duration = Duration::from_secs(2);

/// What a restored record actually held, so the notice can name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestoreOutcome {
    /// Only a draft was waiting.
    Draft,
    /// A turn was admitted but no answer text had arrived.
    Unfinished,
    /// Part of an answer had arrived; it is not a finished answer.
    Partial,
}

/// A fresh, file-name-safe conversation id.
pub(crate) fn fresh_conversation_id() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let counter = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("chat-{nanos}-{}-{counter}", std::process::id())
}

fn privacy_code(evidence: PrivateEvidence) -> &'static str {
    match evidence {
        PrivateEvidence::LocalFile => "local_file",
        PrivateEvidence::ProjectFolder => "project_folder",
        PrivateEvidence::Clipboard => "clipboard",
    }
}

fn privacy_from_code(code: &str) -> Option<PrivateEvidence> {
    match code {
        "local_file" => Some(PrivateEvidence::LocalFile),
        "project_folder" => Some(PrivateEvidence::ProjectFolder),
        "clipboard" => Some(PrivateEvidence::Clipboard),
        _ => None,
    }
}

fn speaker_code(speaker: Speaker) -> &'static str {
    match speaker {
        Speaker::User => "user",
        Speaker::Model => "model",
        Speaker::System => "system",
    }
}

fn speaker_from_code(code: &str) -> Speaker {
    match code {
        "user" => Speaker::User,
        "model" => Speaker::Model,
        _ => Speaker::System,
    }
}

fn wait_state(reason: &str, next_action: &str) -> RecoveredWait {
    RecoveredWait {
        reason: reason.into(),
        retry_at: None,
        next_action: next_action.into(),
    }
}

fn reasoning_code(control: &rc_core::generation::ReasoningControl) -> String {
    use rc_core::generation::ReasoningControl;
    match control {
        ReasoningControl::Off => "off".into(),
        ReasoningControl::On => "on".into(),
        ReasoningControl::Effort(effort) => format!("effort:{effort}"),
        ReasoningControl::Budget(budget) => format!("budget:{}", budget.get()),
    }
}

fn placement_code(side: Side) -> &'static str {
    match side {
        Side::Left => "left",
        Side::Right => "right",
    }
}

fn side_from_code(code: &str) -> Option<Side> {
    match code {
        "left" => Some(Side::Left),
        "right" => Some(Side::Right),
        _ => None,
    }
}

impl ChatSession {
    /// Give the conversation a stable record identity, once.
    ///
    /// The id is only a file-name-safe label; the record itself is what makes the conversation
    /// recoverable. A restored conversation keeps the id it was saved under.
    pub(crate) fn ensure_conversation_id(&mut self) {
        if !self.conversation_id.is_empty() {
            return;
        }
        self.conversation_id = fresh_conversation_id();
    }

    /// Start a new record identity after an old one became unreadable.
    ///
    /// The unreadable files stay on disk for inspection; nothing pretends the old transcript was
    /// recovered. The next save writes a fresh conversation under a new id.
    pub(crate) fn rotate_conversation_id(&mut self) {
        self.conversation_id.clear();
        self.ensure_conversation_id();
    }

    /// The generation settings the last (or running) turn actually resolved.
    ///
    /// These are evidence, not permission: restoring a conversation never reuses a binding or
    /// re-sends anything. Values that the planner did not state remain `None`, never zero.
    fn recovered_settings(&self) -> RecoveredSettings {
        if let Some(diagnostics) = &self.generation_diagnostics {
            return RecoveredSettings {
                working_context: diagnostics
                    .resolved
                    .working_context
                    .map(|value| value.get()),
                max_generated: diagnostics.resolved.max_generated.map(|value| value.get()),
                answer_reserve: diagnostics.resolved.answer_reserve.map(|value| value.get()),
                reasoning: diagnostics.resolved.reasoning.as_ref().map(reasoning_code),
            };
        }
        let Some(override_) = &self.generation_override else {
            return RecoveredSettings::default();
        };
        RecoveredSettings {
            working_context: override_
                .preferences
                .working_context
                .map(|value| value.get()),
            max_generated: override_.preferences.max_generated.map(|value| value.get()),
            answer_reserve: override_
                .preferences
                .answer_reserve
                .map(|value| value.get()),
            reasoning: override_.preferences.reasoning.as_ref().map(|reasoning| {
                use rc_core::generation::ReasoningSetting;
                match reasoning {
                    ReasoningSetting::ProviderDefault => "provider_default".into(),
                    ReasoningSetting::Automatic => "automatic".into(),
                    ReasoningSetting::Off => "off".into(),
                    ReasoningSetting::On => "on".into(),
                    ReasoningSetting::Effort(effort) => format!("effort:{effort}"),
                    ReasoningSetting::Budget(budget) => format!("budget:{}", budget.get()),
                }
            }),
        }
    }

    /// The exact provider binding the last (or running) turn was planned for.
    fn recovered_binding(&self) -> Option<RecoveredBinding> {
        let binding = self
            .generation_diagnostics
            .as_ref()
            .map(|diagnostics| &diagnostics.binding)
            .or_else(|| {
                self.generation_override
                    .as_ref()
                    .map(|override_| &override_.binding)
            })?;
        Some(RecoveredBinding {
            connection: binding.connection().map(str::to_string),
            provider: binding.provider().to_string(),
            model: binding.name().to_string(),
            endpoint: binding.endpoint().to_string(),
            // Only a routed attempt records locality; a direct turn leaves this false rather than
            // guessing from the endpoint.
            local: self
                .job
                .as_ref()
                .and_then(|job| job.attempt.as_ref())
                .is_some_and(|attempt| attempt.local),
        })
    }

    /// The application-owned part of the conversation, ready for the store.
    #[cfg(test)]
    pub(crate) fn recovery_state(&self) -> ChatRecoveryState {
        self.recovery_state_with(None)
    }

    /// Include the frozen provider-recovery request, when one is waiting for a route.
    pub(crate) fn recovery_state_with(
        &self,
        recovery: Option<&super::super::chat_recovery::ChatRecovery>,
    ) -> ChatRecoveryState {
        let running = self.job.is_some();
        let settings = self.recovered_settings();
        let binding = self.recovered_binding();
        let turn = if running {
            Some(RecoveredTurn {
                question: self.turn_input.clone(),
                placement: self.turn_placement.map(placement_code).map(str::to_string),
                local_only: self.job.as_ref().is_some_and(|job| job.local_only),
                binding: binding.clone(),
                settings: settings.clone(),
            })
        } else {
            recovery.map(|recovery| RecoveredTurn {
                question: recovery.request.input.clone(),
                placement: recovery
                    .request
                    .placement
                    .map(placement_code)
                    .map(str::to_string),
                local_only: recovery.request.local_only || recovery.request.local_context,
                binding: recovery
                    .current
                    .binding
                    .as_ref()
                    .map(|binding| RecoveredBinding {
                        connection: binding.connection().map(str::to_string),
                        provider: binding.provider().to_string(),
                        model: binding.name().to_string(),
                        endpoint: binding.endpoint().to_string(),
                        local: recovery.current.local,
                    }),
                settings: settings.clone(),
            })
        };
        let lines: Vec<RecoveredLine> = self
            .lines
            .iter()
            .map(|line| RecoveredLine {
                speaker: speaker_code(line.speaker).into(),
                text: line.text.clone(),
                local_context: line.local_context,
                streaming: line.streaming,
            })
            .collect();
        let confirmed_lines = lines.iter().take_while(|line| !line.streaming).count();
        // Why the application stopped at this point and what a person can safely do next. These
        // are advisory: no pending approval or grant is restored by reading them.
        let wait = if self.context_choice.is_some() {
            Some(wait_state("context_window", "choose_window"))
        } else if self.pending_remote.is_some() {
            Some(wait_state("remote_review", "review"))
        } else if self.pending_consent.is_some() {
            Some(wait_state("sources_changed", "choose_sources"))
        } else if self.workspace_offer.is_some() {
            Some(wait_state("workspace_offer", "decide_workspace"))
        } else if let Some(recovery) = recovery {
            let reason =
                if recovery.stage == super::super::chat_recovery::RecoveryStage::Unavailable {
                    "route_wait"
                } else {
                    "service_recovery"
                };
            Some(wait_state(reason, "review_or_resume"))
        } else if running {
            Some(wait_state("turn_running", "resume_or_review"))
        } else if !self.input.trim().is_empty() {
            Some(wait_state("draft", "review_draft"))
        } else {
            None
        };
        let receipt = self.last_receipt.as_ref().map(|receipt| RecoveredReceipt {
            request_id: receipt.request_id.clone(),
            model_id: receipt.model_id.clone(),
            connection_id: receipt.connection_id.clone(),
            provider_model: receipt.provider_model.clone(),
            remote: receipt.remote,
            reserved: receipt.reserved,
            charged: receipt.charged,
            usage_missing: receipt.usage_missing,
            reported_tokens: receipt.reported_tokens,
            save_error: receipt.save_error.clone(),
        });
        ChatRecoveryState {
            version: rc_core::chat_recovery::RECOVERY_VERSION,
            owner: String::new(),
            conversation: self.conversation_id.clone(),
            saved_at: 0,
            sequence: 0,
            draft: self.input.clone(),
            draft_private: self.clipboard_draft,
            turn,
            lines,
            confirmed_lines,
            privacy: self
                .privacy
                .evidence()
                .map(privacy_code)
                .map(str::to_string)
                .collect(),
            model: self.model.clone(),
            binding,
            settings,
            wait,
            receipt,
            tool: self.last_tool.clone(),
            workspace: self.workspace_ref.clone(),
        }
    }

    /// Restore a saved conversation. Returns true when the record held an unfinished turn.
    ///
    /// The transcript is restored as accepted history. A trailing empty answer placeholder is
    /// dropped, and the unanswered question is put back into the composer rather than re-sent.
    /// Nothing here dispatches a request or re-grants a destination.
    pub(crate) fn restore_recovery(&mut self, state: ChatRecoveryState) -> RestoreOutcome {
        self.conversation_id = state.conversation;
        let had_empty_placeholder = state
            .lines
            .last()
            .is_some_and(|line| line.streaming && line.text.is_empty());
        let had_partial_answer = state
            .lines
            .last()
            .is_some_and(|line| line.streaming && !line.text.trim().is_empty());
        self.lines.clear();
        for (index, line) in state.lines.into_iter().enumerate() {
            self.lines.push(ChatLine {
                seq: index as u64,
                speaker: speaker_from_code(&line.speaker),
                text: line.text,
                streaming: false,
                response_id: None,
                local_context: line.local_context,
            });
        }
        self.next_seq = self.lines.len() as u64;
        self.model = state.model;
        self.last_tool = state.tool;
        self.workspace_ref = state.workspace;
        self.input = state.draft;
        self.clipboard_draft = state.draft_private;
        self.last_receipt = state.receipt.map(|receipt| Receipt {
            request_id: receipt.request_id,
            model_id: receipt.model_id,
            connection_id: receipt.connection_id,
            provider_model: receipt.provider_model,
            remote: receipt.remote,
            reserved: receipt.reserved,
            charged: receipt.charged,
            usage_missing: receipt.usage_missing,
            reported_tokens: receipt.reported_tokens,
            save_error: receipt.save_error,
        });
        self.privacy.make_public();
        for code in state.privacy {
            if let Some(evidence) = privacy_from_code(&code) {
                self.privacy.note(evidence);
            }
        }
        // Older records may carry withheld lines without a privacy code. Conservatively keep the
        // conversation private: a missing code must never make local evidence shareable.
        if self.lines.iter().any(|line| line.local_context) && !self.privacy.is_private() {
            self.privacy.note(PrivateEvidence::LocalFile);
        }
        let Some(turn) = state.turn else {
            return if had_partial_answer {
                RestoreOutcome::Partial
            } else {
                RestoreOutcome::Draft
            };
        };
        if had_empty_placeholder {
            self.lines.pop();
        }
        self.turn_input = turn.question.clone();
        self.turn_placement = turn.placement.as_deref().and_then(side_from_code);
        if self.input.trim().is_empty() {
            self.input = turn.question;
        }
        if had_partial_answer {
            RestoreOutcome::Partial
        } else {
            RestoreOutcome::Unfinished
        }
    }
}

impl ChatSession {
    /// Clear the state that is specific to the *running* conversation before a snapshot replaces it.
    ///
    /// A snapshot carries the transcript, draft, model, receipt and privacy evidence. It does not
    /// carry live jobs, pending decisions, workspace edits, sources, an unsaved document or a remote
    /// approval, so none of those may leak from the conversation being replaced into the restored
    /// one. Refusing a restore while a job runs happens before this is called.
    fn reset_transient_for_restore(&mut self) {
        self.job = None;
        self.pending_turn = None;
        self.pending_consent = None;
        self.pending_remote = None;
        self.context_choice = None;
        self.workspace_offer = None;
        self.workspace_continue = false;
        self.parked_draft = None;
        self.parked_is_failed = false;
        self.missing_tool = None;
        self.latest_response = None;
        self.analysis_provisional.clear();
        self.synthesis_line = None;
        self.analysis_context = None;
        self.analysis_stage_failure = None;
        self.continuation_record = None;
        self.provider_metrics = Default::default();
        self.latest_reasoning.clear();
        self.generation_override = None;
        self.generation_diagnostics = None;
        self.request_context = None;
        self.document = None;
        self.document_job = None;
        self.progressive = None;
        self.workspace_checkpoint = None;
        self.workspace_editing = false;
        self.project_remote = None;
        self.last_tool = None;
        self.workspace_ref = None;
        self.read_original = false;
        self.sources = Default::default();
        self.original_encoding.clear();
        self.specialization = None;
    }
}

impl Model {
    /// Attach the recovery store under the active profile's configuration directory.
    pub fn attach_chat_recovery(&mut self) {
        self.attach_chat_recovery_at(self.config_dir().join("chat-recovery"));
    }

    /// Attach a store at an explicit root. Tests use a temporary directory; the window uses the
    /// profile directory through [`Self::attach_chat_recovery`].
    pub fn attach_chat_recovery_at(&mut self, root: PathBuf) {
        let store = ChatRecoveryStore::for_profile(root);
        // Finished automatic records are kept for a bounded time; drafts, unfinished turns,
        // unreadable records and named snapshots are never collected here.
        match store.prune(
            rc_core::chat_recovery::RetentionPolicy::default(),
            chrono::Utc::now().timestamp(),
        ) {
            Ok(report) if !report.removed.is_empty() => {
                let note = self.tf(
                    "ai.chat.recovery.pruned",
                    &[("count", &report.removed.len().to_string())],
                );
                self.report(note);
            }
            Ok(_) => {}
            // Maintenance failure is not a reason to refuse startup; the store's own errors are
            // surfaced when it is actually read.
            Err(_) => {}
        }
        match store.latest() {
            Ok(report) => {
                if !report.unreadable.is_empty() {
                    // A record that exists but cannot be read is evidence, not an empty slot.
                    let note = self.tf(
                        "ai.chat.recovery.unreadable",
                        &[("reason", &report.unreadable.join(", "))],
                    );
                    self.report_error(&note);
                }
                // Recovery restores *unfinished* work: an admitted turn or a draft. A cleanly
                // finished transcript with an empty composer is left on disk rather than reopened
                // on every start, which keeps a restart predictable and the record available for
                // a later named-history feature.
                let resumable = report.newest.as_ref().is_some_and(|state| {
                    state.turn.is_some()
                        || !state.draft.trim().is_empty()
                        || state.lines.last().is_some_and(|line| line.streaming)
                });
                if resumable && let Some(state) = report.newest {
                    let unfinished_turn = state.turn.is_some();
                    let tool = state.tool.clone();
                    let workspace = state.workspace.clone();
                    let pending_decision = state.wait.as_ref().is_some_and(|wait| {
                        matches!(
                            wait.next_action.as_str(),
                            "choose_window" | "review" | "choose_sources" | "decide_workspace"
                        )
                    });
                    let outcome = self.chat_session.restore_recovery(state);
                    if let Some(workspace) = workspace {
                        self.push_recovered_workspace_note(&workspace);
                    }
                    if unfinished_turn && let Some(tool) = tool {
                        self.push_recovered_tool_note(&tool);
                    }
                    let key = match outcome {
                        RestoreOutcome::Partial => "ai.chat.recovery.restored_partial",
                        _ if pending_decision => "ai.chat.recovery.restored_decision",
                        RestoreOutcome::Draft => "ai.chat.recovery.restored",
                        RestoreOutcome::Unfinished => "ai.chat.recovery.restored_unfinished",
                    };
                    let note = self.t(key);
                    self.chat_session.push(Speaker::System, note);
                    self.chat_recovery_hash = recovery_hash(
                        &self
                            .chat_session
                            .recovery_state_with(self.chat_recovery.as_ref()),
                    );
                }
            }
            Err(error) => {
                let note = self.tf(
                    "ai.chat.recovery.unreadable",
                    &[("reason", &error.to_string())],
                );
                self.report_error(&note);
            }
        }
        self.chat_recovery_store = Some(store);
        let _ = self.resume_queued_handover();
    }

    /// Write a recovery point when enough has changed, or unconditionally when asked.
    ///
    /// The store assigns the sequence and time, so a caller cannot publish an older state over a
    /// newer one by mistake. Errors are reported once per distinct message.
    pub fn persist_chat_recovery(&mut self, now: Instant, force: bool) {
        if self.chat_recovery_store.is_none() {
            return;
        }
        if !force
            && self
                .chat_recovery_saved
                .is_some_and(|last| now.duration_since(last) < SAVE_INTERVAL)
        {
            return;
        }
        self.chat_session.ensure_conversation_id();
        let state = self
            .chat_session
            .recovery_state_with(self.chat_recovery.as_ref());
        let hash = recovery_hash(&state);
        if !force && hash == self.chat_recovery_hash {
            return;
        }
        let result = self
            .chat_recovery_store
            .as_ref()
            .expect("the store was checked above")
            .save(state);
        match result {
            Ok(_) => {
                self.chat_recovery_saved = Some(now);
                self.chat_recovery_hash = hash;
                self.chat_recovery_error = None;
            }
            Err(error) => {
                // Retry at the same interval as a success; a failing disk must not be hammered
                // once per frame.
                self.chat_recovery_saved = Some(now);
                let note = self.tf("ai.chat.recovery.failed", &[("reason", &error.to_string())]);
                if self.chat_recovery_error.as_deref() != Some(&note) {
                    self.chat_recovery_error = Some(note.clone());
                    self.report_error(&note);
                }
            }
        }
    }

    /// Say whether the workspace this conversation used is still open and unchanged.
    ///
    /// This is a warning built from a saved reference and digest. It never reopens the workspace,
    /// re-grants access or copies anything; the owner decides what to do next.
    fn push_recovered_workspace_note(
        &mut self,
        workspace: &rc_core::chat_recovery::RecoveredWorkspace,
    ) {
        let current = self.workspace().map(|current| current.revision());
        let key = match current {
            Some(revision) if revision == workspace.revision => {
                "ai.chat.recovery.workspace_unchanged"
            }
            Some(_) => "ai.chat.recovery.workspace_changed",
            None => "ai.chat.recovery.workspace_missing",
        };
        let revision: String = workspace.revision.chars().take(12).collect();
        let note = self.tf(
            key,
            &[
                ("label", &workspace.label),
                ("count", &workspace.file_count.to_string()),
                ("revision", &revision),
            ],
        );
        self.chat_session.push(Speaker::System, note);
    }

    /// Name an interrupted tool step in one transcript note.
    ///
    /// The note is the only place a tool label is shown after a restart. It never carries the
    /// arguments, result, refusal reason or error, and it never offers to retry the call.
    fn push_recovered_tool_note(&mut self, tool: &RecoveredToolIntent) {
        let key = match tool.state.as_str() {
            "requested" => "ai.chat.recovery.tool_requested",
            "ran" => "ai.chat.recovery.tool_ran",
            "refused" => "ai.chat.recovery.tool_refused",
            "failed" => "ai.chat.recovery.tool_failed",
            _ => "ai.chat.recovery.tool_unknown",
        };
        let note = self.tf(key, &[("label", &tool.label)]);
        self.chat_session.push(Speaker::System, note);
    }

    /// Reopen a saved conversation by its id, only into a completely empty chat.
    ///
    /// Used by the saved Bootstrap Agent profile to restore its own conversation
    /// after a restart without ever replacing the owner's current conversation.
    pub(crate) fn chat_restore_persisted_conversation(&mut self, conversation: &str) -> bool {
        if conversation.is_empty()
            || self.chat_is_running()
            || !self.chat_session.lines.is_empty()
            || !self.chat_session.input.trim().is_empty()
            || self.chat_session.has_clipboard_draft()
            || self.chat_session.progressive.is_some()
            || self.has_workspace()
            || self.chat_session.project_pin.is_some()
            || self.chat_session.document.is_some()
        {
            return false;
        }
        let Some(store) = self.chat_recovery_store.as_ref() else {
            return false;
        };
        let Ok(Some(state)) = store.load(conversation) else {
            return false;
        };
        if state.conversation != conversation
            || (state.lines.is_empty() && state.draft.trim().is_empty())
        {
            return false;
        }
        let unfinished_turn = state.turn.is_some();
        let tool = state.tool.clone();
        let workspace = state.workspace.clone();
        self.chat_session.clear_conversation();
        self.chat_session.reset_transient_for_restore();
        self.chat_session.restore_recovery(state);
        if let Some(workspace) = workspace {
            self.push_recovered_workspace_note(&workspace);
        }
        if unfinished_turn && let Some(tool) = tool {
            self.push_recovered_tool_note(&tool);
        }
        self.chat_recovery_hash = recovery_hash(
            &self
                .chat_session
                .recovery_state_with(self.chat_recovery.as_ref()),
        );
        true
    }

    /// Whether this profile has a recovery store to keep named snapshots in.
    pub fn chat_recovery_available(&self) -> bool {
        self.chat_recovery_store.is_some()
    }

    /// Whether the current conversation has anything worth naming.
    pub fn chat_can_save_recovery_snapshot(&self) -> bool {
        self.chat_recovery_store.is_some()
            && (!self.chat_session.lines.is_empty() || !self.chat_session.input.trim().is_empty())
    }

    /// The named snapshots that belong to the current conversation.
    ///
    /// A conversation that has never been saved has no id and therefore no snapshots; an
    /// unreadable snapshot directory is reported as an empty list rather than inventing names.
    pub fn chat_recovery_snapshots(&self) -> Vec<String> {
        let (Some(store), false) = (
            self.chat_recovery_store.as_ref(),
            self.chat_session.conversation_id.is_empty(),
        ) else {
            return Vec::new();
        };
        store
            .list_named(&self.chat_session.conversation_id)
            .unwrap_or_default()
    }

    /// The current conversation's stable record id, empty before its first save.
    pub fn chat_conversation_id(&self) -> &str {
        &self.chat_session.conversation_id
    }

    /// Every named snapshot in this profile, including conversations other than the current one.
    ///
    /// This is what makes a named copy independent of the rolling pointer: after a clean restart
    /// starts a new conversation, its snapshot is still reachable. The list carries only metadata;
    /// the transcript is read when the owner chooses to restore it.
    pub fn chat_all_recovery_snapshots(&self) -> rc_core::chat_recovery::NamedSnapshotList {
        self.chat_recovery_store
            .as_ref()
            .and_then(|store| store.list_all_named().ok())
            .unwrap_or_default()
    }

    /// Save the current conversation under a name the owner chose.
    pub fn chat_save_recovery_snapshot(&mut self, name: &str) -> Result<(), String> {
        let Some(store) = self.chat_recovery_store.as_ref() else {
            return Err(self.t("ai.chat.snapshots.unavailable"));
        };
        self.chat_session.ensure_conversation_id();
        let state = self
            .chat_session
            .recovery_state_with(self.chat_recovery.as_ref());
        store
            .save_named(name, state)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Replace the current conversation with a named snapshot.
    ///
    /// This never sends anything and never reconstructs a grant, admission or live job. It is
    /// refused while an answer is running, because the live job would otherwise write into a
    /// transcript it no longer owns.
    pub fn chat_restore_recovery_snapshot(&mut self, name: &str) -> Result<(), String> {
        let conversation = self.chat_session.conversation_id.clone();
        if conversation.is_empty() {
            return Err(self.t("ai.chat.snapshots.missing"));
        }
        self.chat_restore_recovery_snapshot_from(&conversation, name)
    }

    /// Restore a named snapshot from any conversation in this profile.
    ///
    /// The snapshot becomes the current conversation, including its own id, so a later automatic
    /// save continues the restored conversation rather than the one it replaced. Nothing is sent.
    pub fn chat_restore_recovery_snapshot_from(
        &mut self,
        conversation: &str,
        name: &str,
    ) -> Result<(), String> {
        if self.chat_is_running() {
            return Err(self.t("ai.chat.snapshots.running"));
        }
        let Some(store) = self.chat_recovery_store.as_ref() else {
            return Err(self.t("ai.chat.snapshots.unavailable"));
        };
        let Some(state) = store
            .load_named(conversation, name)
            .map_err(|error| error.to_string())?
        else {
            return Err(self.t("ai.chat.snapshots.missing"));
        };
        let unfinished_turn = state.turn.is_some();
        let tool = state.tool.clone();
        let workspace = state.workspace.clone();
        self.chat_session.clear_conversation();
        self.chat_session.reset_transient_for_restore();
        self.chat_session.restore_recovery(state);
        if let Some(workspace) = workspace {
            self.push_recovered_workspace_note(&workspace);
        }
        if unfinished_turn && let Some(tool) = tool {
            self.push_recovered_tool_note(&tool);
        }
        let note = self.t("ai.chat.recovery.snapshot_restored");
        self.chat_session.push(Speaker::System, note);
        // Make the restored point the rolling record too, so an immediate crash reopens what the
        // owner just chose rather than an older draft. A failure is reported, not hidden.
        self.persist_chat_recovery(Instant::now(), true);
        // A restored Bootstrap Agent conversation keeps its scoped profile; any
        // other conversation is left ordinary even if a profile file exists.
        let _ = self.hf_bootstrap_apply_saved_profile();
        Ok(())
    }

    /// Delete one named snapshot in the current conversation. Returns whether a file was removed.
    pub fn chat_delete_recovery_snapshot(&mut self, name: &str) -> Result<bool, String> {
        let conversation = self.chat_session.conversation_id.clone();
        if conversation.is_empty() {
            return Ok(false);
        }
        self.chat_delete_recovery_snapshot_from(&conversation, name)
    }

    /// Delete a named snapshot from any conversation in this profile.
    pub fn chat_delete_recovery_snapshot_from(
        &mut self,
        conversation: &str,
        name: &str,
    ) -> Result<bool, String> {
        let Some(store) = self.chat_recovery_store.as_ref() else {
            return Err(self.t("ai.chat.snapshots.unavailable"));
        };
        store
            .delete_named(conversation, name)
            .map_err(|error| error.to_string())
    }

    /// Ensure a first record exists before an ordinary send can do anything.
    ///
    /// Only the first save is a gate. Once the conversation has a readable generation, a later
    /// failed save does not block a turn whose work is already recoverable.
    pub(crate) fn chat_recovery_prepare_send(&mut self) -> Result<(), String> {
        if self.chat_recovery_store.is_none() {
            return Ok(());
        }
        self.chat_session.ensure_conversation_id();
        let conversation = self.chat_session.conversation_id.clone();
        let loaded = self
            .chat_recovery_store
            .as_ref()
            .expect("the store was checked above")
            .load(&conversation);
        match loaded {
            Ok(Some(_)) => Ok(()),
            Ok(None) => {
                let state = self
                    .chat_session
                    .recovery_state_with(self.chat_recovery.as_ref());
                self.chat_recovery_store
                    .as_ref()
                    .expect("the store was checked above")
                    .save(state)
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            }
            Err(RecoveryError::Unrecoverable(reason)) => {
                // The transcript is gone, but the draft in memory is not: keep the broken files
                // for inspection and start a fresh record rather than blocking every send.
                self.chat_session.rotate_conversation_id();
                let note = self.tf(
                    "ai.chat.recovery.unreadable_started",
                    &[("reason", &reason)],
                );
                self.report_error(&note);
                let state = self
                    .chat_session
                    .recovery_state_with(self.chat_recovery.as_ref());
                self.chat_recovery_store
                    .as_ref()
                    .expect("the store was checked above")
                    .save(state)
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            }
            Err(error) => Err(error.to_string()),
        }
    }
}

fn recovery_hash(state: &ChatRecoveryState) -> u64 {
    let body = serde_json::to_vec(state).unwrap_or_default();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    body.hash(&mut hasher);
    hasher.finish()
}
