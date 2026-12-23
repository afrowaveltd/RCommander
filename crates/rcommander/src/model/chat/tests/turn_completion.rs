//! Final transcript and tool receipts must describe the accepted result.

use super::super::*;
use super::chat_model;

fn job_model() -> (tempfile::TempDir, Model, std::sync::mpsc::Sender<ChatEvent>) {
    let (profile, mut model, _) = chat_model(vec![], None);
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
        reasoning: false,
        required_tools: Vec::new(),
        produced_output: false,
        side_effects: false,
        usage: GenerationTracker::default(),
        workspace: None,
        routed_worker: None,
    });
    (profile, model, sender)
}

fn finish_with_dir(events: Vec<ChatEvent>, text: &str, reason: &str) -> (tempfile::TempDir, Model) {
    let (profile, mut model, sender) = job_model();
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
    (profile, model)
}

fn finish(events: Vec<ChatEvent>, text: &str, reason: &str) -> Model {
    finish_with_dir(events, text, reason).1
}

#[test]
fn an_unprofiled_first_round_schema_refusal_returns_the_draft_before_dispatch() {
    use rc_core::model_catalog::Capability;
    use rc_runtime::chat_context::WindowShortfall;
    let (_profile, mut model, provider) = super::generation_fixture(true, 20_000);
    let entry = &mut model.settings.agent.model_catalog.models[0];
    entry.context_tokens = Some(320);
    entry.capabilities.insert(Capability::ToolCalling);
    model.chat_session.context_free = true;
    model.chat_session.system = "Assist.".into();
    let question = "Create Hello.ps1";
    model.chat_session.input = question.into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    super::settle(&mut model);
    assert!(provider.calls.lock().unwrap().is_empty());
    assert_eq!(model.chat_session.input, question);
    let context = model.chat_request_context().expect("refused before send");
    assert_eq!(context.shortfall, Some(WindowShortfall::ToolSchema));
    assert_eq!(context.share.window, 320);
}

#[test]
fn the_joined_answer_wins_over_raw_chunks_and_a_missing_stream() {
    for chunk in ["", "Hello Hello world"] {
        let model = finish(
            vec![
                ChatEvent::Chunk(chunk.into(), Instant::now()),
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
        let copied: String = model.chat_session.response_fragments().collect();
        assert_eq!(copied, answer.text);
    }
}

#[test]
fn rejected_code_stays_out_of_the_answer_and_copy() {
    let events = vec![
        ChatEvent::Chunk(
            "```powershell\n$na```powershell\ninvalid".into(),
            Instant::now(),
        ),
        ChatEvent::AnswerContinued {
            continuations: 1,
            incomplete: true,
        },
    ];
    let prefix = "```powershell\n$na";
    let model = finish(events, prefix, "length");
    let copied: String = model.chat_session.response_fragments().collect();
    assert_eq!(copied, prefix);
    let note = model.chat_session.lines.last().unwrap();
    assert_eq!(note.speaker, Speaker::System);
    let message = model.t("ai.chat.continuation_incomplete");
    assert!(note.text.contains(&message));
}

#[test]
fn reasoning_without_visible_text_does_not_finish_as_an_answer() {
    for reason in ["stop", "length", "max_tokens", "max_output_tokens"] {
        let events = vec![ChatEvent::ReasoningChunk("fixture".into(), Instant::now())];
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
fn reasoning_token_counts_are_evidence_even_without_a_reasoning_stream() {
    let events = vec![ChatEvent::ProviderMetrics(rc_llm::GenerationMetrics {
        reasoning_tokens: Some(12),
        ..Default::default()
    })];
    let model = finish(events, "   ", "length");
    let expected = model.t("ai.chat.reasoning_limit");
    assert!(
        model
            .last_error
            .as_deref()
            .is_some_and(|error| error.starts_with(&expected)),
        "the generation limit is named: {:?}",
        model.last_error
    );
    let events = vec![ChatEvent::ReasoningChunk("fixture".into(), Instant::now())];
    let complete = finish(events, "Here it is.", "stop");
    assert!(complete.last_error.is_none());
    assert_eq!(
        complete.chat_session.lines.last().unwrap().text,
        "Here it is."
    );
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
    for text in [
        r#"{"created":false,"path":"hello.txt","bytes":42}"#,
        r#"{"created":true,"path":"hello.txt"}"#,
        r#"{"created":true,"path":"new\nline","bytes":42}"#,
        "not a receipt",
    ] {
        let invalid = ToolNote::Ran {
            label: "rcommander_builtin/create_project_text_file".into(),
            text: text.into(),
        };
        assert_eq!(invalid.created_file(), None);
    }
}

#[test]
fn recovery_keeps_the_generation_settings_and_binding_the_turn_used() {
    use rc_core::generation::{GenerationPreferences, GenerationTask, ReasoningSetting};
    use std::num::NonZeroU64;

    let (_dir, mut model, _) = super::generation_fixture(false, 2048);
    let binding = model.chat_generation_bindings().remove(0);
    model.chat_set_generation_override(
        binding,
        GenerationTask::Chat,
        GenerationPreferences {
            max_generated: NonZeroU64::new(64),
            reasoning: Some(ReasoningSetting::Effort("extended".into())),
            ..GenerationPreferences::default()
        },
    );
    model.chat_session.context_free = true;
    model.chat().input = "Question.".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    super::settle(&mut model);

    let state = model.chat_session.recovery_state();
    assert_eq!(
        state.settings.max_generated,
        Some(64),
        "the output allowance is evidence"
    );
    assert_eq!(
        state.settings.reasoning.as_deref(),
        Some("effort:extended"),
        "the requested reasoning is evidence, not a re-grant"
    );
    let binding = state.binding.expect("the provider is recorded");
    assert!(!binding.model.is_empty());
    assert!(!binding.endpoint.is_empty());
    assert!(!binding.provider.is_empty());
}

#[test]
fn a_tool_note_becomes_a_label_and_state_without_its_result_text() {
    use crate::model::toolchat::ToolNote;

    let note = ToolNote::Ran {
        label: "rcommander_builtin/create_project_text_file".into(),
        text: "the file contained a private body".into(),
    };
    let intent = tool_intent(&note);
    assert_eq!(intent.label, "rcommander_builtin/create_project_text_file");
    assert_eq!(intent.state, "ran");
    assert!(!intent.label.contains("private body"));

    let refused = ToolNote::Refused {
        label: "external/read".into(),
        reason: "a private reason".into(),
    };
    let intent = tool_intent(&refused);
    assert_eq!(intent.state, "refused");
    assert_eq!(intent.label, "external/read");
}

#[test]
fn a_context_rejection_is_distinct_from_a_generic_bad_request() {
    let notice = rc_llm::ProviderNotice::new(
        400,
        None,
        r#"{"error":"the input length exceeds the context length"}"#,
    );
    let text = provider_failure_context(
        "the provider refused the request",
        None,
        Some(&notice),
        "ollama",
        "fixture:1b",
        "http://127.0.0.1:11434",
    );
    assert!(text.contains("provider.context"), "{text}");

    let generic = rc_llm::ProviderNotice::new(400, None, r#"{"error":"bad request"}"#);
    let text = provider_failure_context(
        "the provider refused the request",
        None,
        Some(&generic),
        "ollama",
        "fixture:1b",
        "http://127.0.0.1:11434",
    );
    assert!(text.contains("provider.request"), "{text}");
    assert!(!text.contains("provider.context"), "{text}");
}

#[test]
fn an_exported_continued_answer_is_written_once() {
    let (profile, mut model) = finish_with_dir(
        vec![
            ChatEvent::Chunk("Hello ".into(), Instant::now()),
            ChatEvent::AnswerContinued {
                continuations: 1,
                incomplete: false,
            },
        ],
        "Hello world",
        "stop",
    );
    assert!(matches!(model.chat_export(), CommandOutcome::Ok));
    let file = std::fs::read_dir(profile.path())
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("chat-") && name.ends_with(".md"))
        })
        .expect("one exported conversation");
    let text = std::fs::read_to_string(file).unwrap();
    assert_eq!(
        text.matches("Hello world").count(),
        1,
        "the joined text appears once: {text}"
    );
    assert!(
        text.contains(&model.t("workspace.continuation.continued")),
        "the continuation notice is preserved: {text}"
    );
}

#[test]
fn a_cancelled_continuation_keeps_the_accepted_prefix_once() {
    let (_profile, mut model, sender) = job_model();
    sender
        .send(ChatEvent::Chunk(
            "```powershell\n$na".into(),
            Instant::now(),
        ))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while model.chat_session.lines[1].text.is_empty() {
        assert!(
            Instant::now() < deadline,
            "the chunk reached the transcript"
        );
        model.poll_chat();
        std::thread::sleep(Duration::from_millis(5));
    }
    sender
        .send(ChatEvent::AnswerContinued {
            continuations: 1,
            incomplete: true,
        })
        .unwrap();
    let _ = model.poll_chat();
    assert_eq!(model.chat_stop(), CommandOutcome::Ok);
    assert!(!model.chat_is_running());
    let answer = &model.chat_session.lines[1];
    assert!(!answer.streaming);
    assert_eq!(answer.text, "```powershell\n$na");
    let copied: String = model.chat_session.response_fragments().collect();
    assert_eq!(
        copied.matches("```powershell").count(),
        1,
        "the accepted prefix is not duplicated: {copied}"
    );
    assert!(
        model
            .chat_session
            .lines
            .last()
            .is_some_and(|line| line.text == model.t("ai.stopped")),
        "the stop is stated: {:?}",
        model.chat_session.lines
    );
}

#[test]
fn live_usage_reports_a_rate_before_completion_and_keeps_it_after_stop() {
    use rc_runtime::generation_telemetry::GenerationState;
    let (_profile, mut model, sender) = job_model();
    let base = Instant::now();
    sender
        .send(ChatEvent::RoundStarted(100, base - Duration::from_secs(1)))
        .unwrap();
    sender
        .send(ChatEvent::Chunk(
            "Hello world".into(),
            base - Duration::from_millis(500),
        ))
        .unwrap();
    sender
        .send(ChatEvent::Chunk(
            " again".into(),
            base - Duration::from_millis(400),
        ))
        .unwrap();
    assert!(model.poll_chat());
    let live = model.chat_usage().expect("live usage");
    assert_eq!(live.state, GenerationState::Generating);
    assert_eq!(live.requests, 1);
    assert!(live.rate.is_some(), "live rate during generation");
    assert!(live.rate_estimated);
    assert!(live.ttft.is_some());
    assert!(live.first_visible.is_some());
    assert!(live.active_duration > Duration::ZERO);
    assert_eq!(model.chat_stop(), CommandOutcome::Ok);
    let stopped = model.chat_usage().expect("stopped usage is preserved");
    assert_eq!(stopped.state, GenerationState::Interrupted);
    assert!(stopped.rate.is_some());
    assert_eq!(stopped.output, Some(5));
}
