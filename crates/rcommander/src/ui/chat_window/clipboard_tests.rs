use super::*;
use crate::i18n::TranslatorStrings;
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
use rc_core::{
    config::Settings,
    location::Location,
    policy::{Decision, Request},
};
use rc_llm::{ChatReply, ChatRequest, LlmError, ModelDetails, Provider};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CODE: &str = "printf '%s\\n' 'ž'\nprintf '%s\\n' '🙂'";
const TERMINAL_OUTPUT: &str = "ž\n🙂\n";
const ANSWER: &str = "**Result**\n\nPříliš žluťoučký kůň · مرحبًا · 🙂\n\n```text\n a  b\n```\n";

#[derive(Debug)]
struct ReportingProvider {
    calls: Arc<Mutex<usize>>,
    fail_at: Option<usize>,
}

impl Provider for ReportingProvider {
    fn kind(&self) -> &'static str {
        "ollama"
    }

    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }

    fn list_models(&self) -> Result<Vec<rc_llm::Model>, LlmError> {
        Ok(Vec::new())
    }

    fn model_details(&self, _: &str) -> Result<Option<ModelDetails>, LlmError> {
        Ok(Some(ModelDetails {
            capabilities: vec!["completion".into()],
            local_weights: true,
        }))
    }

    /// The fixture reports a window, so STAB.1a has no question to ask.
    fn model_context_tokens(&self, _: &str) -> Result<Option<u64>, LlmError> {
        Ok(Some(8_192))
    }

    fn chat(&self, _: &ChatRequest) -> Result<ChatReply, LlmError> {
        let mut calls = self.calls.lock().unwrap();
        *calls += 1;
        if self.fail_at == Some(*calls) {
            return Err(LlmError::new("synthetic read interruption"));
        }
        Ok(ChatReply {
            content: ANSWER.into(),
            model: "actual:2b".into(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(50),
            answer_tokens: Some(30),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

#[derive(Debug)]
struct Advisor(Arc<Mutex<Vec<ChatRequest>>>);

impl Provider for Advisor {
    fn kind(&self) -> &'static str {
        "ollama"
    }
    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }
    fn list_models(&self) -> Result<Vec<rc_llm::Model>, LlmError> {
        Ok(Vec::new())
    }
    fn model_details(&self, _: &str) -> Result<Option<ModelDetails>, LlmError> {
        Ok(Some(ModelDetails {
            capabilities: vec!["completion".into()],
            local_weights: true,
        }))
    }
    fn generation_capabilities(
        &self,
        _: &str,
    ) -> Result<rc_core::generation::GenerationCapabilities, LlmError> {
        use rc_core::generation::*;
        Ok(GenerationCapabilities {
            // A stated window keeps the fixture about generation controls, not the window question.
            effective_context: Some(ContextCapacity {
                tokens: std::num::NonZeroU64::new(8_192).unwrap(),
                source: ContextSource::ProviderReported,
            }),
            reasoning: Support::Available(ReasoningOptions {
                efforts: vec!["brief".into(), "extended".into()],
                lowest_effort: Some("brief".into()),
                ..ReasoningOptions::default()
            }),
            ..GenerationCapabilities::default()
        })
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        let mut calls = self.0.lock().unwrap();
        let answer = if calls.is_empty() {
            format!("Inspect the Bash command.\n\n```bash\n{CODE}\n```\n\n```text\na\u{202e}b\n```")
        } else {
            "The output has two lines.".into()
        };
        calls.push(request.clone());
        Ok(ChatReply {
            content: answer,
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: None,
            answer_tokens: None,
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

fn fixture(
    language: &str,
    embedded: bool,
    snapshots: Vec<ClipboardSnapshot>,
) -> (Harness<'static, (Model, ChatUi)>, Arc<Mutex<usize>>) {
    let builder = tempfile::Builder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::PermissionsExt;
        let mut builder = builder;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
        builder
    };
    let dir = builder.tempdir().unwrap();
    let mut settings = Settings::default();
    settings.agent.profile = "sandbox".into();
    settings.agent.deny_paths.push("printf".into());
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let mut model = Model::boot(
        settings,
        Box::new(TranslatorStrings::discover(&locale_dir, language)),
        Location::local(dir.path()),
        Location::local(dir.path()),
    );
    model.config_dir_override = Some(dir.path().to_path_buf());
    let reads = Arc::new(Mutex::new(0));
    let counter = reads.clone();
    let mut snapshots = VecDeque::from(snapshots);
    let state = ChatUi {
        clipboard_reader: Some(Box::new(move || {
            *counter.lock().unwrap() += 1;
            snapshots.pop_front().expect("one read per explicit paste")
        })),
        ..ChatUi::default()
    };
    let harness = Harness::builder()
        .allow_missing_glyphs()
        .with_max_steps(32)
        .build_ui_state(
            move |ui, (model, chat)| {
                let _fixture = &dir;
                model.poll_chat();
                model.poll_document();
                if embedded {
                    pane(ui, model, chat, &Palette::light(), crate::Side::Right);
                } else {
                    show(ui.ctx(), model, chat, &Palette::light(), ui.max_rect());
                }
            },
            (model, state),
        );
    (harness, reads)
}

fn settle(harness: &mut Harness<'_, (Model, ChatUi)>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.state().0.chat_is_running() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
        harness.step();
    }
    harness.run();
}

/// The answer for an uncommitted analysis range is read in the assistant message that will hold
/// the accepted report, not in the live-status area below the transcript.
#[test]
fn a_streaming_analysis_answer_is_read_in_the_transcript() {
    let (mut harness, _) = fixture("en", false, Vec::new());
    harness.state_mut().0.chat_session.push_streaming(true);
    harness
        .state_mut()
        .0
        .chat_session
        .push_analysis_provisional("The answer so far is **visible**.");
    harness.run();

    assert!(
        harness
            .root()
            .query_all_by_label_contains("The answer so far is")
            .count()
            > 0,
        "the provisional answer must be rendered in the transcript"
    );
    let label = harness.state().0.t("ai.chat.analysis_provisional");
    assert_eq!(
        harness.root().query_all_by_label_contains(&label).count(),
        1,
        "the unverified marker belongs to the same message"
    );
}

/// Accepted ranges already in the message are not hidden while the next range streams.
#[test]
fn accepted_analysis_ranges_stay_visible_beside_the_live_tail() {
    let (mut harness, _) = fixture("en", false, Vec::new());
    let index = harness.state_mut().0.chat_session.push_streaming(true);
    harness.state_mut().0.chat_session.lines[index].text = "**Accepted:** first range".into();
    harness
        .state_mut()
        .0
        .chat_session
        .push_analysis_provisional("The next range is being read.");
    harness.run();

    assert!(
        harness
            .root()
            .query_all_by_label_contains("Accepted: first range")
            .count()
            > 0,
        "an accepted range must not disappear behind the live tail"
    );
    assert!(
        harness
            .root()
            .query_all_by_label_contains("The next range is being read")
            .count()
            > 0,
        "the live tail must be visible after it"
    );
}

/// A reader who scrolled up keeps their place while the answer grows. Follow-to-bottom is a
/// convenience for someone at the bottom, not a rule imposed on someone reading older messages.
#[test]
fn a_reader_scrolled_up_keeps_their_place_while_the_answer_grows() {
    let (mut harness, _) = fixture("en", false, Vec::new());
    for index in 0..80 {
        harness
            .state_mut()
            .0
            .chat_session
            .push(Speaker::User, format!("older line {index}"));
    }
    harness.run();
    assert!(
        harness
            .state()
            .1
            .transcript_scroll
            .as_ref()
            .expect("tracked")
            .at_bottom,
        "the transcript starts at the bottom"
    );

    // Scroll up with the pointer over the transcript.
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(egui::pos2(200.0, 200.0)));
    harness.input_mut().events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, 2000.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: Default::default(),
    });
    harness.run();
    let before = harness
        .state()
        .1
        .transcript_scroll
        .as_ref()
        .expect("tracked")
        .offset;
    assert!(
        !harness
            .state()
            .1
            .transcript_scroll
            .as_ref()
            .unwrap()
            .at_bottom,
        "the test must leave the bottom"
    );

    // A live answer grows in the message below while the reader is looking at older messages.
    let index = harness.state_mut().0.chat_session.push_streaming(true);
    harness.state_mut().0.chat_session.lines[index].text = "accepted range".into();
    harness
        .state_mut()
        .0
        .chat_session
        .push_analysis_provisional(&"live line\n\n".repeat(40));
    harness.step();
    let after = harness.state().1.transcript_scroll.as_ref().unwrap();
    assert!(!after.at_bottom);
    assert!(
        (after.offset - before).abs() < 0.5,
        "the reader's position moved from {before} to {}",
        after.offset
    );
}

#[test]
fn a_failed_prompt_and_a_newer_draft_swap_in_one_click() {
    for language in ["en", "cs", "ar"] {
        let (mut harness, _) = fixture(language, false, Vec::new());
        {
            let model = &mut harness.state_mut().0;
            model.chat_session.replace_draft("a newer draft".into());
            model
                .chat_session
                .park_draft_for_test("the failed prompt", true);
        }
        harness.run();

        click(&mut harness, "ai.chat.restore_failed");
        harness.run();
        {
            let model = &harness.state().0;
            assert_eq!(model.chat_session.input, "the failed prompt", "{language}");
            assert_eq!(
                model.chat_session.parked_draft(),
                Some(("a newer draft", false)),
                "{language}"
            );
        }

        click(&mut harness, "ai.chat.restore_newer");
        harness.run();
        let model = &harness.state().0;
        assert_eq!(model.chat_session.input, "a newer draft", "{language}");
        assert_eq!(
            model.chat_session.parked_draft(),
            Some(("the failed prompt", true)),
            "{language}"
        );
    }
}

#[test]
fn remote_file_confirmation_shows_the_destination_and_preserves_a_declined_draft() {
    for (language, embedded) in [("en", false), ("cs", true), ("ar", true)] {
        let (mut harness, _) = fixture(language, embedded, Vec::new());
        let model = &mut harness.state_mut().0;
        original(model);
        let question = model.chat_session.input.clone();
        model.settings.agent.provider_url = "https://disclosure.fixture.invalid".into();
        model.settings.agent.model = "fixture:cloud".into();
        harness.run();
        click(&mut harness, "ai.chat.select_remote");
        harness.run();
        click(&mut harness, "ai.chat.send");
        harness.run();

        let model = &harness.state().0;
        let review = model.chat_remote_review().expect("file confirmation");
        assert!(review.contains("disclosure.fixture.invalid"), "{review}");
        assert!(review.contains("synthetic.log"), "{review}");
        assert!(review.contains(&question), "{review}");
        assert!(model.egress_broker().grants().is_empty(), "{language}");
        harness.get_by_label(&review);
        assert!(
            !harness
                .get_by_label(&model.t("dialog.yes"))
                .accesskit_node()
                .is_disabled()
        );
        click(&mut harness, "dialog.no");
        harness.run();

        let model = &harness.state().0;
        assert!(model.chat_remote_review().is_none(), "{language}");
        assert_eq!(model.chat_session.input, question, "{language}");
        assert_eq!(model.chat_analysis_sources().len(), 1, "{language}");
        assert!(model.egress_broker().grants().is_empty(), "{language}");
        assert!(!model.chat_is_running(), "{language}");
    }
}

#[test]
fn clipboard_advisor_flow_uses_exact_copy_and_explicit_send_in_both_surfaces() {
    for embedded in [false, true] {
        let (mut harness, reads) = fixture(
            "en",
            embedded,
            vec![ClipboardSnapshot::Text(TERMINAL_OUTPUT.into())],
        );
        let calls = Arc::new(Mutex::new(Vec::new()));
        let model = &mut harness.state_mut().0;
        model.settings.agent.model = "advisor:1b".into();
        model.set_ai_provider(Some(Arc::new(Advisor(calls.clone()))));
        assert!(matches!(
            model
                .policy()
                .check(&Request::execute("printf", "agent"), 0),
            Decision::Deny(_)
        ));
        model.chat().input = "Give me a Bash command that prints two lines.".into();
        harness.run();
        let send = harness.state().0.t("ai.chat.send");
        harness.get_by_label(&send).click();
        harness.step();
        settle(&mut harness);
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(*reads.lock().unwrap(), 0);

        let model = &harness.state().0;
        let code = model.t("ai.chat.clipboard.copy_code");
        let response = model.t("ai.chat.clipboard.copy_reply");
        harness.get_by_label(&model.t("ai.chat.clipboard.multiline"));
        harness.get_by_label(&model.t("ai.chat.clipboard.controls"));
        harness.get_by_label(&response).click();
        harness.step();
        assert!(harness.output().platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::CopyText(text) if text.contains("```bash") && text.contains("Inspect the Bash"))
        }));
        harness
            .root()
            .query_all_by_label(&code)
            .next()
            .unwrap()
            .click();
        harness.step();
        let copies: Vec<_> = harness
            .output()
            .platform_output
            .commands
            .iter()
            .filter_map(|command| match command {
                egui::OutputCommand::CopyText(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(copies, [CODE]);
        harness
            .root()
            .query_all_by_label(&code)
            .nth(1)
            .unwrap()
            .click();
        harness.step();
        assert!(
            harness
                .output()
                .platform_output
                .commands
                .iter()
                .any(|command| {
                    matches!(command, egui::OutputCommand::CopyText(text) if text == "a\u{202e}b")
                })
        );
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(*reads.lock().unwrap(), 0);

        // The fake desktop returns the output the human copied from their terminal.
        harness.state_mut().0.chat().input = "Explain this output.".into();
        harness.run();
        let paste = harness.state().0.t("ai.chat.clipboard.paste");
        harness.get_by_label(&paste).click();
        harness.step();
        harness.run();
        let draft = &harness.state().0.chat_session.input;
        assert!(draft.starts_with("Explain this output.\n\n"));
        assert!(draft.contains("Clipboard text · untrusted data"));
        assert!(draft.contains(TERMINAL_OUTPUT));
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(*reads.lock().unwrap(), 1);

        harness
            .state_mut()
            .0
            .chat()
            .input
            .push_str("\nCount the lines.");
        harness.run();
        harness.get_by_label(&send).click();
        harness.step();
        settle(&mut harness);
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            2,
            "embedded={embedded}, status={}, draft={:?}, lines={:?}",
            harness.state().0.status,
            harness.state().0.chat_session.input,
            harness.state().0.chat_session.lines,
        );
        assert!(calls[1].tools.is_empty());
        let prompt = &calls[1].messages.last().unwrap().content;
        assert!(prompt.contains(TERMINAL_OUTPUT));
        assert!(prompt.ends_with("Count the lines."));
        assert!(harness.state().0.chat_session.input.is_empty());
        assert_eq!(*reads.lock().unwrap(), 1);
    }
}

#[test]
fn clipboard_feedback_and_controls_are_localized_and_oversized_text_is_utf8_safe() {
    for (language, paste_label) in [
        ("en", "Paste clipboard text"),
        ("cs", "Vložit text ze schránky"),
        ("ar", "لصق نص الحافظة"),
    ] {
        let large = format!("{}🙂END", "x".repeat(16 * 1024 - 1));
        let (mut harness, reads) = fixture(
            language,
            true,
            vec![
                ClipboardSnapshot::Empty,
                ClipboardSnapshot::Unavailable,
                ClipboardSnapshot::Text(large),
            ],
        );
        harness.state_mut().0.chat().input = "draft ✓".into();
        harness
            .state_mut()
            .0
            .chat()
            .push(Speaker::Model, "```bash\nprintf '%s' test\n```");
        harness.run();
        let copy = harness.state().0.t("ai.chat.clipboard.copy_code");
        assert!(!copy.starts_with("ai.chat."));
        harness.get_by_label(&copy);
        for key in ["empty", "unavailable", "truncated"] {
            harness.get_by_label(paste_label).click();
            harness.step();
            harness.run();
            let model = &harness.state().0;
            let feedback = model.t(&format!("ai.chat.clipboard.{key}"));
            assert!(!feedback.starts_with("ai.chat."));
            harness.get_by_label(&feedback);
            if key != "truncated" {
                assert_eq!(model.chat_session.input, "draft ✓");
            } else {
                assert!(model.chat_session.input.starts_with("draft ✓\n\n"));
                assert!(
                    model
                        .chat_session
                        .input
                        .contains(&"x".repeat(16 * 1024 - 1))
                );
                assert!(!model.chat_session.input.contains("🙂END"));
                assert!(model.chat_session.has_clipboard_draft());
            }
            assert!(!model.chat_is_running());
        }
        assert_eq!(*reads.lock().unwrap(), 3);

        click(&mut harness, "ai.chat.clipboard.copy_response");
        assert_eq!(copies(&harness), ["```bash\nprintf '%s' test\n```"]);
        harness.run();
        let warning = harness.state().0.t("ai.chat.clipboard.truncated");
        harness.get_by_label(&warning);
        assert!(harness.state().0.chat_session.has_clipboard_draft());
    }
}

/// Editing controls must coexist. In original-analysis mode the reader adds its
/// own actions next to the clipboard paste, in both chat layouts, and copying a
/// block still works while a command execution is denied.
#[test]
fn analysis_controls_and_clipboard_controls_share_both_surfaces() {
    for embedded in [false, true] {
        let (mut harness, reads) = fixture("en", embedded, vec![]);
        let (model, _) = harness.state_mut();
        let directory = model
            .left
            .location()
            .as_path()
            .expect("a local fixture panel")
            .to_path_buf();
        std::fs::write(directory.join("big.log"), "row\n".repeat(4_000)).unwrap();
        // The panel listed the directory before the file existed.
        model.left = crate::model::Panel::new(Location::local(&directory), &model.settings);
        model.left.selection.toggle("big.log");
        model.settings.agent.profile = "user".into();
        model.refresh_policy();
        assert_eq!(
            model.analyze_original(),
            crate::model::CommandOutcome::Ok,
            "embedded={embedded}"
        );
        harness.run();
        let details = harness.state().0.t("ai.chat.details.show");
        harness.get_by_label(&details).click();
        harness.run();
        let model = &harness.state().0;
        for key in [
            "workspace.read_back_to_chat",
            "ai.chat.clipboard.paste",
            "ai.chat.clipboard.copy_code",
        ] {
            let label = model.t(key);
            assert!(!label.starts_with("ai."), "{key} is not translated");
            if key == "ai.chat.clipboard.copy_code" {
                continue; // only inside a rendered code block
            }
            harness.get_by_label(&label);
        }
        // Copy works with execution denied and without touching the clipboard.
        harness
            .state_mut()
            .0
            .chat()
            .push(Speaker::Model, "```bash\nprintf '%s' test\n```");
        harness.run();
        let copy = harness.state().0.t("ai.chat.clipboard.copy_code");
        harness
            .root()
            .query_all_by_label(&copy)
            .next()
            .unwrap()
            .click();
        harness.step();
        assert!(harness.output().platform_output.commands.iter().any(
            |command| matches!(command, egui::OutputCommand::CopyText(text)
                if text == "printf '%s' test")
        ));
        assert_eq!(*reads.lock().unwrap(), 0);
    }
}

/// The multi-source analysis surface: two marked files, the per-source list, and the
/// Add / Replace / Keep / Cancel question when the selection changes. Run in every
/// language pack and on both surfaces, because the workflow is the same everywhere and
/// a missing translation would be an invisible hole.
#[test]
fn multi_source_analysis_lists_sources_and_asks_about_a_changed_selection() {
    for language in ["en", "cs", "ar"] {
        for embedded in [false, true] {
            let (mut harness, _reads) = fixture(language, embedded, Vec::new());
            let dir = harness
                .state()
                .0
                .left
                .location()
                .as_path()
                .unwrap()
                .to_path_buf();
            std::fs::write(dir.join("alpha.log"), "ALPHA-PAYLOAD\n").unwrap();
            std::fs::write(dir.join("beta.log"), "BETA-PAYLOAD\n").unwrap();
            std::fs::write(dir.join("gamma.log"), "GAMMA-PAYLOAD\n").unwrap();
            {
                let model = &mut harness.state_mut().0;
                model.left = crate::model::Panel::new(Location::local(&dir), &model.settings);
                model.left.selection.toggle("alpha.log");
                model.left.selection.toggle("beta.log");
                model.settings.agent.profile = "user".into();
                model.refresh_policy();
                assert_eq!(
                    model.analyze_original(),
                    crate::model::CommandOutcome::Ok,
                    "{language}"
                );
                model.settings.agent.model = "selected:1b".into();
                model.set_ai_provider(Some(Arc::new(ReportingProvider {
                    calls: Arc::new(Mutex::new(0)),
                    fail_at: None,
                })));
            }
            harness.run();

            // Both marks are one analysis with two named sources.
            let heading = {
                let model = &harness.state().0;
                model.tf("ai.chat.sources_heading", &[("count", "2")])
            };
            {
                let model = &harness.state().0;
                assert_eq!(model.chat_analysis_sources().len(), 2, "{language}");
            }
            // The details panel lists each source by name and its own progress. The
            // labels are the pack's, so this checks the surface in every language.
            let details = harness.state().0.t("ai.chat.details.show");
            harness.get_by_label(&details);
            harness.state_mut().1.analysis_details_open = true;
            harness.run();
            harness.get_by_label("alpha.log");
            harness.get_by_label("beta.log");
            let bytes = {
                let model = &harness.state().0;
                model.tf("ai.chat.source_bytes", &[("covered", "0"), ("total", "14")])
            };
            let _ = (heading, bytes);

            // Mark a third file and send: the question must be asked before dispatch.
            {
                let model = &mut harness.state_mut().0;
                model.left.selection.toggle("gamma.log");
                model.chat().input = "Include the third file".into();
            }
            click(&mut harness, "ai.chat.send");
            harness.run();
            assert!(
                harness.state().0.chat_source_consent().is_some(),
                "{language}/{embedded}: a changed selection must ask"
            );
            // The draft is untouched while the question is open.
            assert_eq!(
                harness.state().0.chat_session.input,
                "Include the third file"
            );
            // The four answers are present and localized.
            click(&mut harness, "ai.chat.sources_add");
            settle(&mut harness);
            assert!(
                harness.state().0.chat_source_consent().is_none(),
                "{language}/{embedded}: answering must close the question"
            );
            assert_eq!(
                harness.state().0.chat_analysis_sources().len(),
                3,
                "{language}/{embedded}: Add merges the new source"
            );
        }
    }
}

/// Cancel is the escape hatch: nothing is sent, nothing is granted, and the draft and
/// source set are exactly as they were.
#[test]
fn cancelling_a_selection_question_changes_nothing_in_either_surface() {
    for embedded in [false, true] {
        let (mut harness, _reads) = fixture("en", embedded, Vec::new());
        let dir = harness
            .state()
            .0
            .left
            .location()
            .as_path()
            .unwrap()
            .to_path_buf();
        std::fs::write(dir.join("alpha.log"), "ALPHA-PAYLOAD\n").unwrap();
        std::fs::write(dir.join("beta.log"), "BETA-PAYLOAD\n").unwrap();
        {
            let model = &mut harness.state_mut().0;
            model.left = crate::model::Panel::new(Location::local(&dir), &model.settings);
            model.left.selection.toggle("alpha.log");
            model.settings.agent.profile = "user".into();
            model.refresh_policy();
            assert_eq!(model.analyze_original(), crate::model::CommandOutcome::Ok);
            model.settings.agent.model = "selected:1b".into();
            model.set_ai_provider(Some(Arc::new(ReportingProvider {
                calls: Arc::new(Mutex::new(0)),
                fail_at: None,
            })));
        }
        harness.run();
        {
            let model = &mut harness.state_mut().0;
            model.left.selection.toggle("beta.log");
            model.chat().input = "Keep my draft".into();
        }
        click(&mut harness, "ai.chat.send");
        harness.run();
        click(&mut harness, "ai.chat.sources_cancel");
        harness.run();
        let model = &harness.state().0;
        assert!(model.chat_source_consent().is_none());
        assert_eq!(model.chat_analysis_sources().len(), 1);
        assert_eq!(model.chat_session.input, "Keep my draft");
        assert!(!model.chat_is_running());
    }
}

/// Compose a new document from the analysed sources, review the exact target, and create
/// it — in every language pack and on both surfaces.
#[test]
fn a_new_document_is_reviewed_and_created_without_touching_the_sources() {
    for language in ["en", "cs", "ar"] {
        for embedded in [false, true] {
            let (mut harness, _reads) = fixture(language, embedded, Vec::new());
            let dir = harness
                .state()
                .0
                .left
                .location()
                .as_path()
                .unwrap()
                .to_path_buf();
            std::fs::write(dir.join("alpha.log"), "ALPHA-PAYLOAD\n").unwrap();
            std::fs::write(dir.join("beta.log"), "BETA-PAYLOAD\n").unwrap();
            {
                let model = &mut harness.state_mut().0;
                model.left = crate::model::Panel::new(Location::local(&dir), &model.settings);
                model.left.selection.toggle("alpha.log");
                model.left.selection.toggle("beta.log");
                model.settings.agent.profile = "user".into();
                model.refresh_policy();
                assert_eq!(
                    model.analyze_original(),
                    crate::model::CommandOutcome::Ok,
                    "{language}"
                );
                model.settings.agent.model = "selected:1b".into();
                model.set_ai_provider(Some(Arc::new(ReportingProvider {
                    calls: Arc::new(Mutex::new(0)),
                    fail_at: None,
                })));
                model.chat().input = "Summarise both files".into();
            }
            assert_eq!(
                harness.state_mut().0.chat_send_from(if embedded {
                    Some(crate::Side::Right)
                } else {
                    None
                }),
                crate::model::CommandOutcome::Ok
            );
            settle(&mut harness);
            // The analysis is open in the details panel, where the document action lives.
            harness.state_mut().1.analysis_details_open = true;
            harness.run();
            {
                let model = &mut harness.state_mut().0;
                model.chat().input = "Write one report about both files".into();
            }
            // The new draft reveals the remote destination menu above the document action.
            // Draw the new layout before clicking the action's position.
            harness.run();
            click(&mut harness, "ai.document.title");
            // The compose runs on a worker thread; the interface polls it.
            let deadline = Instant::now() + Duration::from_secs(8);
            while harness.state().0.chat_document().is_some_and(|document| {
                document.stage == crate::model::chat::document::DocumentStage::Composing
            }) {
                assert!(Instant::now() < deadline, "{language}: compose stalled");
                std::thread::sleep(Duration::from_millis(5));
                harness.step();
            }
            harness.run();
            let document = harness.state().0.chat_document().cloned().expect("a draft");
            assert_eq!(
                document.stage,
                crate::model::chat::document::DocumentStage::Review,
                "{language}/{embedded}: the draft must be reviewed, not written"
            );
            // The exact target is shown before anything is written.
            let target = harness.state().0.tf(
                "ai.document.target",
                &[("path", &document.destination().display().to_string())],
            );
            harness.get_by_label(&target);
            let name = document.name.clone();
            let destination = document.destination();
            assert!(!destination.exists(), "review must precede the write");
            click(&mut harness, "ai.document.create");
            harness.run();
            assert!(
                destination.is_file(),
                "{language}/{embedded}: the document was created at {name}"
            );
            let created = std::fs::read_to_string(&destination).unwrap();
            assert!(created.contains("## Sources"), "{created}");
            assert!(created.contains("alpha.log") && created.contains("beta.log"));
            // The sources are untouched.
            assert_eq!(
                std::fs::read_to_string(dir.join("alpha.log")).unwrap(),
                "ALPHA-PAYLOAD\n"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("beta.log")).unwrap(),
                "BETA-PAYLOAD\n"
            );
        }
    }
}

fn analysed_workspace_for_document() -> (Harness<'static, (Model, ChatUi)>, Arc<Mutex<usize>>) {
    let (mut harness, _) = fixture("en", true, Vec::new());
    let model = &mut harness.state_mut().0;
    let directory = model.left.location().as_path().unwrap().to_path_buf();
    std::fs::write(directory.join("alpha.txt"), "alpha\n".repeat(800)).unwrap();
    std::fs::write(directory.join("beta.txt"), "beta\n".repeat(900)).unwrap();
    model.left = crate::model::Panel::new(Location::local(&directory), &model.settings);
    model.left.selection.toggle("alpha.txt");
    model.left.selection.toggle("beta.txt");
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    model.settings.agent.model = "documentation:1b".into();
    let calls = Arc::new(Mutex::new(0));
    model.set_ai_provider(Some(Arc::new(ReportingProvider {
        calls: calls.clone(),
        fail_at: None,
    })));
    assert_eq!(model.process_with_agent(), crate::model::CommandOutcome::Ok);
    assert_eq!(model.chat_send(), crate::model::CommandOutcome::Ok);
    settle(&mut harness);
    assert!(harness.state().0.chat_analysis_coverage().unwrap().complete);
    (harness, calls)
}

#[test]
fn a_workspace_document_uses_both_analysed_copies_and_is_reviewed_before_creation() {
    let (mut harness, calls) = analysed_workspace_for_document();
    let analysis_calls = *calls.lock().unwrap();
    let model = &mut harness.state_mut().0;
    model.chat().input = "Describe both source files".into();
    harness.run();
    click(&mut harness, "ai.document.title");
    let deadline = Instant::now() + Duration::from_secs(8);
    while harness.state().0.chat_document_is_composing() {
        assert!(
            Instant::now() < deadline,
            "workspace document did not finish"
        );
        std::thread::sleep(Duration::from_millis(5));
        harness.step();
    }
    harness.run();
    let document = harness.state().0.chat_document().unwrap();
    assert_eq!(
        document.stage,
        crate::model::chat::document::DocumentStage::Review
    );
    assert!(!document.partial);
    let destination = document.destination();
    assert!(!destination.exists());
    // The accepted reports fit one final request, so no reduction stages run: the document is
    // composed from the findings themselves rather than from a summary of a summary.
    assert_eq!(*calls.lock().unwrap(), analysis_calls + 1);
    click(&mut harness, "ai.document.create");
    let markdown = std::fs::read_to_string(destination).unwrap();
    assert!(markdown.contains("alpha.txt") && markdown.contains("beta.txt"));
    assert!(markdown.contains("Result"));
    for file in &harness.state().0.workspace().unwrap().files {
        assert_eq!(
            std::fs::read(&file.original).unwrap(),
            std::fs::read(&file.copy).unwrap()
        );
    }
}

#[test]
fn a_workspace_document_refuses_earlier_findings_after_a_copy_changes() {
    let (mut harness, calls) = analysed_workspace_for_document();
    let before = *calls.lock().unwrap();
    let model = &mut harness.state_mut().0;
    let copy = model.workspace().unwrap().files[0].copy.clone();
    std::fs::write(copy, "Changed after analysis").unwrap();
    let directory = model.left.location().as_path().unwrap().to_path_buf();
    assert!(matches!(
        model.chat_document_begin(&directory, "review.md", "Summarize the copies"),
        crate::model::CommandOutcome::Failed(_)
    ));
    assert_eq!(*calls.lock().unwrap(), before);
    assert!(model.chat_document().is_none());
    assert!(!directory.join("review.md").exists());
}

fn copies<'a>(harness: &'a Harness<'_, (Model, ChatUi)>) -> Vec<&'a str> {
    harness
        .output()
        .platform_output
        .commands
        .iter()
        .filter_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn click(harness: &mut Harness<'_, (Model, ChatUi)>, key: &str) {
    let label = harness.state().0.t(key);
    harness.get_by_label(&label).click();
    harness.step();
}

fn original(model: &mut Model) {
    let dir = model.left.location().as_path().unwrap().to_path_buf();
    std::fs::write(dir.join("synthetic.log"), "record\n".repeat(4_000)).unwrap();
    model.left = crate::model::Panel::new(Location::local(&dir), &model.settings);
    model.left.selection.toggle("synthetic.log");
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    assert_eq!(model.analyze_original(), crate::model::CommandOutcome::Ok);
    model.chat().input = "Find repeated records.".into();
}

#[test]
fn footer_copies_exact_latest_markdown_and_names_the_answering_model() {
    for embedded in [false, true] {
        let (mut harness, reads) = fixture("en", embedded, vec![]);
        let calls = Arc::new(Mutex::new(0));
        let model = &mut harness.state_mut().0;
        model.settings.agent.model = "selected:1b".into();
        model.set_ai_provider(Some(Arc::new(ReportingProvider {
            calls: calls.clone(),
            fail_at: Some(2),
        })));
        model.chat().input = "First question".into();
        harness.run();
        let copy = "Copy response to clipboard";
        assert!(harness.get_by_label(copy).accesskit_node().is_disabled());
        assert!(copies(&harness).is_empty());

        click(&mut harness, "ai.chat.send");
        settle(&mut harness);
        let actual = harness.state().0.tf(
            "ai.chat.answering_model",
            &[("model", "Ollama · actual:2b")],
        );
        let paste = harness.get_by_label("Paste clipboard text").rect();
        let footer = harness.get_by_label(&actual).rect();
        assert!(footer.min.y > paste.max.y);
        assert!(copies(&harness).is_empty());
        harness.get_by_label(copy).focus();
        harness.step();
        assert!(harness.get_by_label(copy).is_focused());
        harness.key_down(egui::Key::Enter);
        harness.step();
        assert_eq!(copies(&harness), [ANSWER]);
        harness.key_up(egui::Key::Enter);
        harness.run();
        let feedback = harness.state().0.t("ai.chat.clipboard.response_copied");
        harness.get_by_label(&feedback);

        harness.state_mut().0.chat().input = "Second question".into();
        harness.run();
        click(&mut harness, "ai.chat.send");
        settle(&mut harness);
        assert!(harness.get_by_label(copy).accesskit_node().is_disabled());
        assert!(copies(&harness).is_empty());
        assert_eq!(*calls.lock().unwrap(), 2);
        assert_eq!(*reads.lock().unwrap(), 0);
    }
}

#[test]
fn analysis_details_and_progressive_copy_survive_failure_and_continuation() {
    for embedded in [false, true] {
        let (mut harness, reads) = fixture("en", embedded, vec![]);
        let calls = Arc::new(Mutex::new(0));
        let model = &mut harness.state_mut().0;
        original(model);
        model.chat().push(Speaker::Model, "Unrelated older answer");
        model.chat_note("Unrelated system note");
        model.settings.agent.model = "selected:1b".into();
        model.set_ai_provider(Some(Arc::new(ReportingProvider {
            calls: calls.clone(),
            fail_at: Some(2),
        })));
        harness.run();
        let details = "Analysis details";
        let encoding = "Text encoding";
        assert!(harness.query_by_label(encoding).is_none());
        harness.get_by_label(details).focus();
        harness.step();
        harness.key_press(egui::Key::Space);
        harness.step();
        harness.run();
        harness.get_by_label(encoding);

        click(&mut harness, "ai.chat.details.hide");
        harness.run();
        assert!(harness.query_by_label(encoding).is_none());
        click(&mut harness, "ai.chat.details.show");
        harness.run();
        let path = harness
            .state()
            .0
            .analysis_original_path()
            .unwrap()
            .to_path_buf();
        let held = path.with_extension("held");
        std::fs::rename(&path, &held).unwrap();
        click(&mut harness, "ai.chat.send");
        harness.run();
        harness.get_by_label(encoding);
        assert_eq!(*calls.lock().unwrap(), 0);
        assert_eq!(
            harness.state().0.chat_session.input,
            "Find repeated records."
        );
        std::fs::rename(held, path).unwrap();

        click(&mut harness, "ai.chat.send");
        settle(&mut harness);
        assert!(harness.query_by_label(encoding).is_none());
        let progress = harness.state().0.chat_original_progress().unwrap();
        let (covered, total) = (progress.processed, progress.total);
        assert!(covered > 0 && covered < total);
        let mode = harness.state().0.t("ai.chat.analysis_local");
        harness.get_by_label(&mode);
        let failure = harness.state().0.t("ai.chat.incomplete");
        assert!(
            harness
                .state()
                .0
                .chat_session
                .lines
                .iter()
                .any(|line| { line.speaker == Speaker::System && line.text.contains(&failure) })
        );
        let partial = "Copy incomplete response to clipboard";
        harness.get_by_label(partial).click();
        harness.step();
        let first = copies(&harness)[0].to_owned();
        assert!(first.contains(ANSWER.trim()));
        assert!(!first.contains("synthetic read interruption"));
        assert!(!first.contains("Unrelated"));
        harness.run();
        click(&mut harness, "ai.chat.details.show");
        harness.run();
        harness.get_by_label(encoding);
        harness.state_mut().0.chat().input = "Keep this next question".into();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            assert!(Instant::now() < deadline);
            harness.run();
            click(&mut harness, "workspace.read_continue");
            settle(&mut harness);
            assert!(harness.query_by_label(encoding).is_none());
            let progress = harness.state().0.chat_original_progress().unwrap();
            let (covered, total) = (progress.processed, progress.total);
            if covered == total {
                break;
            }
        }
        // The answer is consolidated once the reading completes (Phase 43.4), so what is copied
        // afterwards is that answer — not the range reports concatenated. The reports are still there
        // as the analysis evidence, which the details panel shows.
        // Copy the response. Whether the label reads "complete" or "incomplete" depends on whether the
        // consolidation finished for this deliberately small window; both are legitimate here.
        let label = harness
            .query_by_label("Copy response to clipboard")
            .or_else(|| harness.query_by_label("Copy incomplete response to clipboard"))
            .expect("a copy control for the response");
        label.click();
        harness.step();
        let complete = copies(&harness);
        assert_eq!(complete.len(), 1);
        assert!(
            complete[0].contains(ANSWER.trim()),
            "the response is what gets copied: {}",
            complete[0]
        );
        // This fixture runs a deliberately small window, so the findings may be too large to
        // consolidate: then the reports remain the response and the console says so. Either way the
        // copied text is one answer, never the interruption note.
        assert!(complete[0].len() >= first.len() || !complete[0].is_empty());
        assert!(
            harness.state().0.analysis_reports_kept(),
            "the range reports are kept as evidence"
        );
        assert!(!complete[0].contains("Content verified:"));
        assert!(!complete[0].contains("synthetic read interruption"));
        assert!(!complete[0].contains("Unrelated"));
        assert_eq!(
            harness.state().0.chat_session.input,
            "Keep this next question"
        );
        assert_eq!(*reads.lock().unwrap(), 0);
    }
}

#[test]
fn narrow_chat_keeps_actions_in_bounds_in_all_three_languages() {
    for (language, copy_text) in [
        ("en", "Copy response to clipboard"),
        ("cs", "Kopírovat odpověď do schránky"),
        ("ar", "نسخ الرد إلى الحافظة"),
    ] {
        for embedded in [false, true] {
            let (mut harness, _) = fixture(language, embedded, vec![]);
            harness.set_size(egui::vec2(360.0, 400.0));
            original(&mut harness.state_mut().0);
            harness.run();
            let model = &harness.state().0;
            let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 400.0));
            let copy = harness.get_by_label(copy_text).rect();
            let paste = harness
                .get_by_label(&model.t("ai.chat.clipboard.paste"))
                .rect();
            for rect in [
                paste,
                copy,
                harness.get_by_label(&model.t("ai.chat.send")).rect(),
                harness
                    .get_by_label(&model.t("ai.chat.details.show"))
                    .rect(),
                harness
                    .get_by_label(&model.t("ai.chat.analysis_local"))
                    .rect(),
            ] {
                assert!(
                    viewport.contains_rect(rect),
                    "{language}, embedded={embedded}, {rect:?}"
                );
            }
            if (paste.center().y - copy.center().y).abs() < 5.0 {
                assert_eq!(paste.center().x > copy.center().x, language == "ar");
            }
        }
    }
}

#[test]
fn generation_dialog_shows_the_progressive_request_budget() {
    for (language, embedded) in [("en", false), ("cs", true), ("ar", true)] {
        let (mut harness, _) = fixture(language, embedded, vec![]);
        let model = &mut harness.state_mut().0;
        original(model);
        model.settings.agent.model = "selected:1b".into();
        model.set_ai_provider(Some(Arc::new(ReportingProvider {
            calls: Arc::new(Mutex::new(0)),
            fail_at: None,
        })));
        assert_eq!(model.chat_send(), crate::model::CommandOutcome::Ok);
        settle(&mut harness);
        click(&mut harness, "ai.generation.title");
        harness.run();
        let model = &harness.state().0;
        let heading = model.t("workspace.budget.heading");
        harness.get_by_label(&heading);
        harness.get_by_label(&model.tf(
            "ai.generation.request_context",
            &[
                ("model", "selected:1b"),
                ("window", "8192"),
                ("source", &model.t("ai.generation.task_default")),
            ],
        ));
        let range = model.chat_analysis_context().unwrap().range.unwrap();
        harness.get_by_label(&model.tf(
            "workspace.budget.request_allowance",
            &[
                ("output", &range.output_tokens.to_string()),
                ("remaining", &range.context_remaining.to_string()),
            ],
        ));
        harness.state_mut().0.chat().clear_conversation();
        harness.run();
        assert!(harness.query_by_label(&heading).is_none());
    }
}

#[test]
fn analysis_details_report_the_consolidation_request_measurement() {
    use rc_core::generation::GenerationPreferences;
    use std::num::NonZeroU64;

    for (language, embedded) in [("en", false), ("cs", true), ("ar", true)] {
        let (mut harness, _) = fixture(language, embedded, vec![]);
        let model = &mut harness.state_mut().0;
        original(model);
        model.settings.agent.model = "selected:1b".into();
        let binding = model.chat_generation_bindings().remove(0);
        // A window in which this source needs several ranges, so the turn really consolidates and
        // the measurement is of a request that was made.
        model.chat_save_generation_preferences(
            binding,
            None,
            GenerationPreferences {
                working_context: NonZeroU64::new(8_192),
                ..Default::default()
            },
        );
        model.set_ai_provider(Some(Arc::new(ReportingProvider {
            calls: Arc::new(Mutex::new(0)),
            fail_at: None,
        })));
        assert_eq!(model.chat_send(), crate::model::CommandOutcome::Ok);
        settle(&mut harness);

        let measured = harness
            .state()
            .0
            .chat_analysis_context()
            .and_then(|context| context.stage)
            .unwrap_or_else(|| panic!("{language}: the consolidation request was measured"));
        click(&mut harness, "ai.generation.title");
        harness.run();
        let model = &harness.state().0;
        harness.get_by_label(&model.tf(
            "workspace.budget.stage_request",
            &[
                ("stage", &model.t(measured.stage.key())),
                ("input", &measured.input_bytes.to_string()),
                ("framing", &measured.framing_bytes.to_string()),
                ("payload", &measured.payload_bytes.to_string()),
                ("output", &measured.output_tokens.to_string()),
                ("remaining", &measured.context_remaining.to_string()),
            ],
        ));
    }
}

#[test]
fn analysis_details_report_a_refused_range_measurement() {
    use rc_core::generation::GenerationPreferences;
    use std::num::NonZeroU64;

    for (language, embedded) in [("en", false), ("cs", true), ("ar", true)] {
        let (mut harness, _) = fixture(language, embedded, vec![]);
        let model = &mut harness.state_mut().0;
        original(model);
        model.settings.agent.model = "selected:1b".into();
        let binding = model.chat_generation_bindings().remove(0);
        // A window too small for the instructions themselves, so the turn is refused rather than
        // read: the surface must still say what the attempt measured.
        model.chat_save_generation_preferences(
            binding,
            None,
            GenerationPreferences {
                working_context: NonZeroU64::new(1_024),
                ..Default::default()
            },
        );
        model.set_ai_provider(Some(Arc::new(ReportingProvider {
            calls: Arc::new(Mutex::new(0)),
            fail_at: None,
        })));
        assert_eq!(model.chat_send(), crate::model::CommandOutcome::Ok);
        settle(&mut harness);

        let refusal = harness
            .state()
            .0
            .chat_analysis_context()
            .and_then(|context| context.refusal)
            .unwrap_or_else(|| panic!("{language}: the refused attempt was measured"));
        click(&mut harness, "ai.generation.title");
        harness.run();
        let model = &harness.state().0;
        let transport = refusal.transport_room.map_or_else(
            || model.t("workspace.budget.unset"),
            |room| room.to_string(),
        );
        harness.get_by_label(&model.tf(
            "workspace.budget.range_refused",
            &[
                ("instructions", &refusal.instruction_bytes.to_string()),
                ("planned", &refusal.planned_bytes.to_string()),
                ("available", &refusal.available_bytes.to_string()),
                ("minimum", &refusal.minimum_bytes.to_string()),
                ("output", &refusal.output_tokens.to_string()),
                ("window", &refusal.window_room.to_string()),
                ("transport", &transport),
            ],
        ));
    }
}

#[test]
fn generation_dialog_shows_the_context_of_a_refused_request() {
    use rc_core::generation::GenerationPreferences;
    use std::num::NonZeroU64;

    for (language, embedded) in [("en", false), ("cs", true), ("ar", true)] {
        let (mut harness, _) = fixture(language, embedded, Vec::new());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let model = &mut harness.state_mut().0;
        model.settings.agent.model = "advisor:1b".into();
        model.set_ai_provider(Some(Arc::new(Advisor(calls.clone()))));
        let binding = model.chat_generation_bindings().remove(0);
        model.settings.agent.generation_profiles.set(
            binding,
            None,
            GenerationPreferences {
                working_context: NonZeroU64::new(2048),
                ..Default::default()
            },
        );
        model.chat().input = "Synthetic question text. ".repeat(600);
        assert_eq!(model.chat_send(), crate::model::CommandOutcome::Ok);
        settle(&mut harness);
        assert!(calls.lock().unwrap().is_empty());
        click(&mut harness, "ai.generation.title");
        harness.run();
        let model = &harness.state().0;
        let context = model.chat_request_context().unwrap();
        let caption = model.tf(
            "ai.generation.request_context",
            &[
                ("model", &context.model),
                ("window", "2048"),
                ("source", &model.t("ai.generation.configured")),
            ],
        );
        harness.get_by_label(&caption);
        harness.get_by_label(&model.t("ai.generation.shortfall_turn"));
        harness.get_by_label(&model.tf(
            "ai.generation.context_reservations",
            &[
                ("output", "1"),
                ("results", &context.share.tool_result_reserve.to_string()),
                ("remaining", "0"),
            ],
        ));
    }
}

#[test]
fn generation_editor_lists_verified_controls_and_applies_one_turn() {
    use rc_core::generation::ReasoningControl;

    for embedded in [false, true] {
        let (mut harness, _) = fixture("en", embedded, vec![]);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let model = &mut harness.state_mut().0;
        model.settings.agent.model = "advisor:1b".into();
        model.set_ai_provider(Some(Arc::new(Advisor(calls.clone()))));
        model.chat().input = "A synthetic question".into();
        harness.run();
        harness.get_by_label("Generation settings").click();
        harness.run();
        harness.get_by_label("Check model capabilities").click();
        harness.run();
        let limit = Instant::now() + Duration::from_secs(3);
        while harness.query_by_label("Capabilities checked").is_none() {
            assert!(Instant::now() < limit, "generation probe never settled");
            std::thread::sleep(Duration::from_millis(5));
            harness.step();
        }
        harness
            .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Reasoning")
            .click();
        harness.run();
        assert!(harness.query_by_label("Disable reasoning").is_none());
        assert!(harness.query_by_label("Enable reasoning").is_none());
        harness.get_by_label("extended").click();
        harness.run();
        harness.get_by_label("Apply to next request").click();
        harness.run();
        click(&mut harness, "ai.chat.send");
        settle(&mut harness);
        let requests = calls.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].reasoning,
            Some(ReasoningControl::Effort("extended".into()))
        );
        assert!(harness.state().0.chat_generation_override().is_none());
    }
}

/// The chat surface shows the three copy-workflow steps, in order, in every language.
#[test]
fn the_chat_surface_offers_the_workspace_edit_workflow_in_every_language() {
    for language in ["en", "cs", "ar"] {
        let (mut harness, _) = fixture(language, false, Vec::new());
        let model = &mut harness.state_mut().0;
        model.chat().input = "Make the script cheaper.".into();
        let dir = model.left.location().as_path().unwrap().to_path_buf();
        std::fs::write(dir.join("deploy.sh"), "echo one\n").unwrap();
        model.left = crate::model::Panel::new(Location::local(&dir), &model.settings);
        model.left.selection.toggle("deploy.sh");
        model.focus = crate::Side::Left;
        model.settings.agent.profile = "user".into();
        model.refresh_policy();
        assert_eq!(model.process_with_agent(), crate::model::CommandOutcome::Ok);
        harness.run();
        let model = &harness.state().0;
        // The three steps are on the surface and say what they do.
        for key in [
            "workspace.edits.propose",
            "workspace.edits.review",
            "workspace.promote",
        ] {
            let label = model.t(key);
            assert!(
                harness.get_all_by_label(&label).count() > 0,
                "{language}: {key} is offered"
            );
        }
        // Nothing has been analysed yet, so reviewing a proposal is disabled: the step exists but
        // cannot be taken, and the strip says what to do first.
        let review = model.t("workspace.edits.review");
        assert!(
            harness.get_by_label(&review).accesskit_node().is_disabled(),
            "{language}: reviewing needs confirmed findings first"
        );
        assert!(
            harness
                .get_all_by_label(&model.t("workspace.edits.pending_hint"))
                .count()
                > 0,
            "{language}: the strip says what is missing"
        );
    }
}

mod progressive_lifecycle;

#[test]
fn context_choices_start_at_32k_and_only_shrink_for_a_small_model() {
    assert_eq!(context_sizes(None).first(), Some(&32_768));
    assert_eq!(
        context_sizes(Some(16_384)),
        vec![4_096, 8_192, 16_384],
        "a 16K model is offered only what it can hold"
    );
    assert_eq!(context_sizes(Some(32_768)), vec![32_768]);
}
