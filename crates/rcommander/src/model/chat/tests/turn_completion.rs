//! Final transcript and tool receipts must describe the accepted result.

use super::super::*;
use super::chat_model;

fn finish(events: Vec<ChatEvent>, text: &str, reason: &str) -> Model {
    let (_profile, mut model, _) = chat_model(vec![], None);
    let (sender, receiver) = std::sync::mpsc::channel();
    let now = Instant::now();
    model.chat_session.push(Speaker::User, "go");
    model.chat_session.push_streaming(false);
    model.chat_session.job = Some(ChatJob {
        receiver,
        control: StreamControl::default(),
        started: now,
        last_activity: now,
        interval: Duration::from_secs(120),
        loaded: None,
        cold: false,
        initial_probe: false,
        phase: ChatPhase::Waiting,
        load_duration: None,
        estimate_key: "test".into(),
        estimate: None,
        local_context: false,
        clipboard_turn: false,
        turn_lines: 0,
        attempt: None,
        selection: Default::default(),
        local_only: false,
        prompt_tokens: 0,
        max_output: 0,
        produced_output: false,
        usage: ChatUsage::default(),
        workspace: None,
        routed_worker: None,
    });
    for event in events {
        sender.send(event).unwrap();
    }
    let reply = rc_llm::ChatReply {
        content: text.into(),
        model: "fixture".into(),
        done_reason: Some(reason.into()),
        prompt_tokens: None,
        answer_tokens: None,
        tool_calls: Vec::new(),
        reasoning: None,
    };
    sender.send(ChatEvent::Done(Box::new(reply))).unwrap();
    drop(sender);
    assert!(model.poll_chat());
    assert!(!model.chat_is_running());
    model
}

#[test]
fn the_joined_answer_wins_over_raw_chunks_and_a_missing_stream() {
    for chunk in ["", "Hello Hello world"] {
        let model = finish(
            vec![
                ChatEvent::Chunk(chunk.into()),
                ChatEvent::AnswerContinued {
                    continuations: 1,
                    incomplete: false,
                },
            ],
            "Hello world",
            "stop",
        );
        let answer = &model.chat_session.lines[1];
        assert!(!answer.streaming);
        let note = model.t("workspace.continuation.continued");
        assert_eq!(answer.text, format!("Hello world\n\n{note}"));
    }
}

#[test]
fn reasoning_without_visible_text_does_not_finish_as_an_answer() {
    for reason in ["stop", "length", "max_tokens", "max_output_tokens"] {
        let events = vec![ChatEvent::ReasoningChunk("fixture".into())];
        let model = finish(events, "", reason);
        let note = model.chat_session.lines.last().unwrap();
        assert_eq!(note.speaker, Speaker::System);
        let key = if reason == "stop" {
            "ai.chat.no_visible_answer"
        } else {
            "ai.chat.reasoning_limit"
        };
        assert!(note.text.contains(&model.t(key)), "{}", note.text);
        assert!(!note.text.contains("fixture"));
    }
}

#[test]
fn create_receipt_uses_the_native_result_and_not_an_external_namesake() {
    use crate::model::toolchat::ToolNote;
    let (_profile, model, _) = chat_model(vec![], None);
    let note = |server: &str| ToolNote::Ran {
        label: format!("{server}/create_project_text_file"),
        text: r#"{"created":true,"path":"hello.txt","bytes":42,"revision":"abc"}"#.into(),
    };
    let receipt = model.tool_note_message(&note(rc_runtime::native::BUILTIN_SERVER));
    assert!(receipt.contains("hello.txt"), "{receipt}");
    assert!(receipt.contains("42"), "{receipt}");
    let other = model.tool_note_message(&note("external"));
    assert!(!other.contains("hello.txt"));
}
