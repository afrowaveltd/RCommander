//! CHAT.3a.1 live integration: real chat/room transcripts, preview/consent and
//! dispatch through the ordinary provider path with a recording backend.

use super::*;
use crate::model::CommandOutcome;
use rc_core::chat_room::ComposerChoice;
use rc_llm::{ChatReply, ChatRequest, LlmError, Message, StreamControl, StreamEvent};
use rc_runtime::project_transfer::{TransferJournal, TransferMode, TransferPhase};
use std::sync::{Arc, Mutex};

#[derive(Debug)]
struct RecordingMessages {
    requests: Arc<Mutex<Vec<Vec<Message>>>>,
    answer: String,
}

impl rc_runtime::Backend for RecordingMessages {
    fn has_local_weights(&self, _resolved: &rc_core::providers::ResolvedModel) -> bool {
        true
    }

    fn chat(
        &self,
        resolved: &rc_core::providers::ResolvedModel,
        request: &ChatRequest,
    ) -> Result<ChatReply, LlmError> {
        self.chat_stream(resolved, request, &StreamControl::default(), &mut |_| {})
    }

    fn chat_stream(
        &self,
        _resolved: &rc_core::providers::ResolvedModel,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        assert!(!control.is_cancelled());
        self.requests.lock().unwrap().push(request.messages.clone());
        on_event(StreamEvent::Text(&self.answer));
        Ok(ChatReply {
            content: self.answer.clone(),
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(100),
            answer_tokens: Some(10),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

#[derive(Debug)]
struct RecordingProvider {
    requests: Arc<Mutex<Vec<Vec<Message>>>>,
    answer: String,
}

impl rc_llm::Provider for RecordingProvider {
    fn kind(&self) -> &'static str {
        "ollama"
    }

    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }

    fn list_models(&self) -> Result<Vec<rc_llm::Model>, LlmError> {
        Ok(Vec::new())
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        self.requests.lock().unwrap().push(request.messages.clone());
        Ok(ChatReply {
            content: self.answer.clone(),
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(100),
            answer_tokens: Some(10),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

fn recorder(model: &mut Model, answer: &str) -> Arc<Mutex<Vec<Vec<Message>>>> {
    let requests = Arc::new(Mutex::new(Vec::new()));
    model.ai_backend = Some(Arc::new(RecordingMessages {
        requests: requests.clone(),
        answer: answer.into(),
    }));
    requests
}

fn body(requests: &Arc<Mutex<Vec<Vec<Message>>>>, index: usize) -> String {
    requests.lock().unwrap()[index]
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>()
        .join("\n---\n")
}

#[test]
fn a_live_chat_preview_keeps_full_authorized_history_and_dispatches_it_once() {
    let (mut model, _calls, dir) = routed_model_with(true, 400_000, Some(32_768), Some(512));
    let requests = recorder(&mut model, "hotovo");
    model.chat().push(
        crate::model::chat::Speaker::User,
        "Prosím zachovej celý projekt.",
    );
    model.chat().push(
        crate::model::chat::Speaker::Model,
        "Rozumím, budu pokračovat.",
    );
    let private = model
        .chat()
        .push(crate::model::chat::Speaker::User, "Tajný lokální kontext");
    model.chat().lines[private].local_context = true;
    model.chat().input = "Pokračuj třetím krokem".into();

    assert_eq!(model.preview_chat_transfer(), CommandOutcome::Ok);
    let pending = model.pending_transfer().expect("pending preview");
    assert_eq!(pending.mode(), Some(TransferMode::FullHistory));
    let preview = pending.preview();
    assert_eq!(
        preview.included_entry_ids.len(),
        2,
        "the withheld line is not in the inventory"
    );
    assert_eq!(preview.omissions.len(), 0);
    assert!(
        model
            .dialogs
            .iter()
            .any(|dialog| matches!(dialog, crate::model::dialogs::Dialog::TransferPreview(_)))
    );

    assert_eq!(model.confirm_pending_transfer(), CommandOutcome::Ok);
    settle(&mut model);
    assert_eq!(requests.lock().unwrap().len(), 1, "one provider turn");
    let text = body(&requests, 0);
    assert!(text.contains("Prosím zachovej celý projekt."));
    assert!(text.contains("Rozumím, budu pokračovat."));
    assert!(text.contains("Pokračuj třetím krokem"));
    assert!(
        !text.contains("Tajný lokální kontext"),
        "withheld content never leaves"
    );
    assert_eq!(
        text.matches("Pokračuj třetím krokem").count(),
        1,
        "active turn once"
    );
    // The journal holds lifecycle/receipt metadata, never transcript or secrets.
    let journal_path = model.config_dir().join("transfer-journal.json");
    let journal = TransferJournal::load(&journal_path).unwrap();
    assert_eq!(journal.receipts.len(), 1);
    let digest = &journal.receipts[0].preview_digest;
    assert_eq!(
        journal.lifecycle_for_digest(digest).unwrap().phase,
        TransferPhase::Dispatched
    );
    let journal_text = std::fs::read_to_string(&journal_path).unwrap();
    assert!(!journal_text.contains("Prosím zachovej"));
    assert!(!journal_text.contains("Pokračuj třetím"));
    assert!(!journal_text.contains("Tajný"));
    drop(dir);
}

#[test]
fn a_small_chat_window_uses_reduced_payload_without_silently_dropping_essential_facts() {
    let (mut model, _calls, dir) = routed_model_with(true, 400_000, Some(4_096), Some(256));
    let requests = recorder(&mut model, "ok");
    model.chat().push(
        crate::model::chat::Speaker::User,
        "POVINNÝ POŽADAVEK: zachovej přesnou částku 1 250 Kč.",
    );
    for index in 0..24 {
        model.chat().push(
            crate::model::chat::Speaker::Model,
            format!(
                "Dlouhá odpověď číslo {index} vysvětluje podrobnosti projektu na mnoha řádcích. {}",
                "Opakování podrobností. ".repeat(40)
            ),
        );
    }
    model.chat().input = "Nyní shrň další krok".into();
    assert_eq!(model.preview_chat_transfer(), CommandOutcome::Ok);
    let pending = model.pending_transfer().unwrap();
    assert_eq!(pending.mode(), Some(TransferMode::ReducedContextWithLookup));
    let preview = pending.preview();
    assert!(preview.omissions.iter().any(|o| o.id == "chat-2"));
    // The live lookup reads the original with its exact revision while the preview is open.
    let original = model.lookup_transfer_original("chat-2", 1).unwrap();
    assert!(original.contains("Dlouhá odpověď číslo 1"));
    assert!(model.lookup_transfer_original("chat-2", 2).is_err());
    // Revoking the live conversation makes the next lookup fail, not trust the old inventory.
    let saved_id = model.chat_session.conversation_id.clone();
    model.chat_session.conversation_id.clear();
    assert!(model.lookup_transfer_original("chat-2", 1).is_err());
    model.chat_session.conversation_id = saved_id;

    assert_eq!(model.confirm_pending_transfer(), CommandOutcome::Ok);
    settle(&mut model);
    // The dispatched reduced transfer keeps its lookup reachable; every read rechecks the
    // still-open conversation and refuses after it changes.
    assert!(
        model
            .lookup_transfer_original("chat-2", 1)
            .unwrap()
            .contains("Dlouhá odpověď číslo 1")
    );
    let live_id = model.chat_session.conversation_id.clone();
    model.chat_session.conversation_id.clear();
    assert_eq!(
        model.lookup_transfer_original("chat-2", 1),
        Err(rc_runtime::project_transfer::LookupError::PermissionDenied)
    );
    model.chat_session.conversation_id = live_id;
    let text = body(&requests, 0);
    assert!(text.contains("POVINNÝ POŽADAVEK"));
    assert!(text.contains("Nyní shrň další krok"));
    assert!(!text.contains("Dlouhá odpověď číslo 0"));
    let journal = TransferJournal::load(&model.config_dir().join("transfer-journal.json")).unwrap();
    assert_eq!(
        journal.receipts[0].mode,
        TransferMode::ReducedContextWithLookup
    );
    assert!(journal.receipts[0].lookup_entries > 1);
    drop(dir);
}

#[test]
fn cancelling_a_live_preview_leaves_the_draft_provider_untouched_and_records_cancellation() {
    let (mut model, _calls, dir) = routed_model_with(true, 400_000, Some(32_768), Some(512));
    let requests = recorder(&mut model, "never");
    model
        .chat()
        .push(crate::model::chat::Speaker::User, "Původní otázka");
    model.chat().input = "Nová otázka".into();
    assert_eq!(model.preview_chat_transfer(), CommandOutcome::Ok);
    let digest = model.pending_transfer().unwrap().digest().to_string();
    assert_eq!(model.cancel_pending_transfer(), CommandOutcome::Ok);
    assert!(model.pending_transfer().is_none());
    assert_eq!(model.chat_session.input, "Nová otázka");
    assert!(
        requests.lock().unwrap().is_empty(),
        "nothing reached the provider"
    );
    let journal = TransferJournal::load(&model.config_dir().join("transfer-journal.json")).unwrap();
    if let Some(record) = journal.lifecycle_for_digest(&digest) {
        assert_eq!(record.phase, TransferPhase::Cancelled);
    }
    drop(dir);
}

#[test]
fn a_live_room_preview_transfers_the_participant_visible_transcript_and_dispatches() {
    let (mut model, _calls, dir) = routed_model_with(true, 400_000, Some(32_768), Some(512));
    model.open_room();
    let agent = model
        .room_add_agent("Anchor", "reviewer", "tiny:1b", "Ollama")
        .unwrap();
    model.room_session.as_mut().unwrap().bindings.insert(
        agent.clone(),
        rc_core::generation::GenerationBinding::new(
            Some("default"),
            "ollama",
            "http://127.0.0.1:11434",
            "tiny:1b",
        )
        .unwrap(),
    );
    let requests = Arc::new(Mutex::new(Vec::new()));
    model.set_ai_provider(Some(Arc::new(RecordingProvider {
        requests: requests.clone(),
        answer: "odpověď".into(),
    })));
    model
        .room_send(ComposerChoice::PublicTo(agent.clone()), "první otázka")
        .unwrap();
    for _ in 0..2000 {
        model.poll_room();
        if model.room_current_speaker().is_none() && !model.room_job_running() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        model
            .room()
            .unwrap()
            .messages
            .iter()
            .any(|m| m.text == "odpověď")
    );
    requests.lock().unwrap().clear();

    assert_eq!(
        model.preview_room_transfer(&agent, "druhá otázka"),
        CommandOutcome::Ok
    );
    let pending = model.pending_transfer().expect("room preview");
    assert_eq!(pending.mode(), Some(TransferMode::FullHistory));
    assert!(
        pending
            .preview()
            .included_entry_ids
            .iter()
            .any(|(id, _)| id.starts_with("room-msg-"))
    );
    assert_eq!(model.confirm_pending_transfer(), CommandOutcome::Ok);
    for _ in 0..2000 {
        model.poll_room();
        if model.room_current_speaker().is_none() && !model.room_job_running() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(requests.lock().unwrap().len(), 1, "one room provider turn");
    let text = body(&requests, 0);
    assert!(text.contains("první otázka"));
    assert!(text.contains("odpověď"));
    assert!(text.contains("druhá otázka"));
    let journal = TransferJournal::load(&model.config_dir().join("transfer-journal.json")).unwrap();
    assert_eq!(journal.receipts.len(), 1);
    assert!(
        model
            .room()
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.reply_to.is_some())
            .count()
            >= 2
    );
    drop(dir);
}

#[test]
fn a_crashed_dispatching_transfer_refuses_retry_and_never_calls_the_provider() {
    let (mut model, _calls, dir) = routed_model_with(true, 400_000, Some(32_768), Some(512));
    let requests = recorder(&mut model, "never");
    model
        .chat()
        .push(crate::model::chat::Speaker::User, "Otázka");
    model.chat().input = "Další krok".into();
    assert_eq!(model.preview_chat_transfer(), CommandOutcome::Ok);
    let digest = model.pending_transfer().unwrap().digest().to_string();
    let path = model.config_dir().join("transfer-journal.json");
    let mut journal = TransferJournal::load(&path).unwrap();
    let record = journal
        .transfers
        .iter_mut()
        .find(|record| record.preview_digest == digest)
        .unwrap();
    record.phase = TransferPhase::Dispatching;
    record.dispatch_started_at = Some(chrono::Local::now().timestamp());
    journal.save_atomic(&path).unwrap();

    let outcome = model.confirm_pending_transfer();
    assert!(matches!(outcome, CommandOutcome::Failed(_)));
    assert!(
        requests.lock().unwrap().is_empty(),
        "no duplicate send after a crash"
    );
    let restored = TransferJournal::load(&path).unwrap();
    assert_eq!(
        restored.lifecycle_for_digest(&digest).unwrap().phase,
        TransferPhase::Dispatching
    );
    assert!(restored.receipts.is_empty());
    drop(dir);
}
