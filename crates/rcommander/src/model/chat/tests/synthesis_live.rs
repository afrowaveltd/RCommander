//! The final synthesis streams into one live line and is replaced by its authoritative text.

use super::super::*;

fn session() -> ChatSession {
    ChatSession {
        latest_response: Some(synthesising()),
        ..ChatSession::default()
    }
}

fn synthesising() -> ChatResponse {
    ChatResponse {
        id: 7,
        complete: false,
        answering_model: String::new(),
        provider_label: String::new(),
        fallback_notice: None,
        target: ResponseTarget::Synthesising,
    }
}

#[test]
fn the_live_synthesis_line_is_replaced_by_the_final_answer() {
    let mut session = session();
    let seq = session.begin_synthesis_line();
    session.push_analysis_provisional("half an answer");
    assert_eq!(session.lines.len(), 1, "the live text keeps one entry");
    assert_eq!(session.analysis_provisional(), Some("half an answer"));

    let settled = session.settle_synthesis("the full answer".into());
    assert_eq!(settled, seq);
    assert_eq!(session.lines.len(), 1, "no second line is added");
    assert_eq!(session.lines[0].text, "the full answer");
    assert!(!session.lines[0].streaming);
    assert!(session.analysis_provisional().is_none());
    assert!(!session.has_synthesis_line());
}

#[test]
fn a_settled_synthesis_without_a_live_line_adds_exactly_one() {
    let mut session = session();
    let seq = session.settle_synthesis("the answer arrived without streaming".into());
    assert_eq!(session.lines.len(), 1);
    assert_eq!(session.lines[0].seq, seq);
    assert_eq!(
        session.lines[0].text,
        "the answer arrived without streaming"
    );
    assert!(!session.lines[0].streaming);
}

#[test]
fn beginning_another_synthesis_does_not_reuse_a_closed_line() {
    let mut session = session();
    session.begin_synthesis_line();
    session.settle_synthesis("first attempt".into());
    let second = session.begin_synthesis_line();
    assert_eq!(session.lines.len(), 2, "a retry is a new answer line");
    assert_eq!(session.lines[1].seq, second);
    assert!(session.lines[1].streaming);
}

fn job(receiver: std::sync::mpsc::Receiver<ChatEvent>) -> ChatJob {
    ChatJob {
        receiver,
        control: StreamControl::default(),
        started: std::time::Instant::now(),
        last_activity: std::time::Instant::now(),
        interval: Duration::from_secs(60),
        loaded: None,
        cold: false,
        initial_probe: false,
        phase: ChatPhase::Waiting,
        load_duration: None,
        estimate_key: String::new(),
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
    }
}

#[test]
fn the_synthesis_events_render_live_text_and_leave_one_answer_line() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = Model::for_test(
        rc_core::config::Settings::default(),
        rc_core::location::Location::local(dir.path()),
        rc_core::location::Location::local(dir.path()),
    );
    model.chat_session.latest_response = Some(synthesising());
    let (sender, receiver) = std::sync::mpsc::channel();
    model.chat_session.job = Some(job(receiver));

    sender.send(ChatEvent::SynthesisStarted).unwrap();
    model.poll_chat();
    assert_eq!(model.chat_session.lines.len(), 1);
    assert!(model.chat_session.lines[0].streaming);
    assert!(matches!(
        model.chat_session.latest_response.as_ref().unwrap().target,
        ResponseTarget::Synthesising
    ));

    sender
        .send(ChatEvent::AnalysisOutput {
            characters: 5,
            text: "half ".into(),
            at: Instant::now(),
        })
        .unwrap();
    model.poll_chat();
    assert_eq!(
        model.chat_session.analysis_provisional(),
        Some("half "),
        "the live synthesis text reaches the view while it is still composing"
    );

    sender
        .send(ChatEvent::SynthesisCompleted {
            text: "half an answer".into(),
            partial: false,
            continued: None,
        })
        .unwrap();
    model.poll_chat();
    assert_eq!(model.chat_session.lines.len(), 1, "one answer, one line");
    assert_eq!(model.chat_session.lines[0].text, "half an answer");
    assert!(!model.chat_session.lines[0].streaming);
    assert!(model.chat_session.analysis_provisional().is_none());
    assert!(matches!(
        model.chat_session.latest_response.as_ref().unwrap().target,
        ResponseTarget::Synthesis { partial: false, .. }
    ));
}
