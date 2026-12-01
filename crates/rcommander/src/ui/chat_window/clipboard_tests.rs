use super::*;
use crate::i18n::TranslatorStrings;
use egui_kittest::{Harness, kittest::Queryable};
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
        })
    }
}

fn fixture(
    language: &str,
    embedded: bool,
    snapshots: Vec<ClipboardSnapshot>,
) -> (Harness<'static, (Model, ChatUi)>, Arc<Mutex<usize>>) {
    let dir = tempfile::tempdir().unwrap();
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
