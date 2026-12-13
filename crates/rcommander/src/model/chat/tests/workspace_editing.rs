use super::*;
use crate::model::{CommandOutcome, Panel, Side, dialogs::Dialog};

#[derive(Debug)]
struct EditProvider;

impl Provider for EditProvider {
    fn kind(&self) -> &'static str {
        "ollama"
    }
    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }
    fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
        Ok(Vec::new())
    }
    fn model_details(&self, _: &str) -> Result<Option<rc_llm::ModelDetails>, LlmError> {
        Ok(Some(rc_llm::ModelDetails {
            capabilities: vec!["completion".into()],
            local_weights: true,
        }))
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        assert!(
            request.messages[0].content.contains("workspace-edits"),
            "a proposal must receive the edit protocol even after recovery"
        );
        let payload = &request.messages.last().unwrap().content;
        let anchors = [("set mode=old", "set mode=new"), ("echo old", "echo new")];
        let edits = anchors
            .into_iter()
            .filter(|(old, _)| payload.contains(old))
            .map(|(before, after)| serde_json::json!({"before": before, "after": after}))
            .collect::<Vec<_>>();
        let content = if edits.is_empty() {
            "This range needs no edits.".into()
        } else {
            let fence = "\u{60}\u{60}\u{60}";
            format!(
                "Update the configured value.\n{fence}workspace-edits\n{}\n{fence}",
                serde_json::to_string(&edits).unwrap()
            )
        };
        Ok(ChatReply {
            content,
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: None,
            answer_tokens: None,
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

#[test]
fn a_recovered_edit_pass_keeps_requesting_edits_for_unconfirmed_copies() {
    let (root, mut model, _) = chat_model(Vec::new(), None);
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("a.txt"), "set mode=old\r\n").unwrap();
    std::fs::write(project.join("b.txt"), "echo old\r\n").unwrap();
    marked_panel(
        &mut model,
        root.path(),
        &[("project/a.txt", "set mode=old\r\n")],
    );
    model.left = Panel::new(Location::local(root.path()), &model.settings);
    model.left.selection.toggle("project");
    model.focus = Side::Left;
    model.set_ai_provider(Some(Arc::new(EditProvider)));
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Update each configured value".into();
    assert_eq!(model.chat_send_workspace_edits(None), CommandOutcome::Ok);
    model.chat_pause_workspace();
    settle(&mut model);
    let history = model.workspace_recoveries().unwrap().remove(0);
    assert_eq!(history.confirmed, 14);
    drop(model);

    let (_profile, mut reopened, _) = chat_model(Vec::new(), None);
    reopened.config_dir_override = Some(root.path().to_path_buf());
    reopened.settings.agent.profile = "user".into();
    reopened.refresh_policy();
    reopened.set_ai_provider(Some(Arc::new(EditProvider)));
    assert_eq!(
        reopened.recover_workspace_analysis(&history.id, false),
        CommandOutcome::Ok
    );
    settle(&mut reopened);
    assert!(reopened.chat_analysis_coverage().unwrap().complete);
    let review = reopened.workspace_edit_review().unwrap();
    assert_eq!(review.approved().len(), 2);
}

#[test]
fn a_workspace_edit_is_reviewed_on_copies_before_separate_original_promotion() {
    let (root, mut model, _) = chat_model(Vec::new(), None);
    let project = root.path().join("project");
    let nested = project.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let first = "set mode=old\r\n".to_string() + &"untouched data\r\n".repeat(1_000);
    let second = "echo old\r\n";
    let alpha = project.join("a.txt");
    let beta = nested.join("b.txt");
    std::fs::write(&alpha, &first).unwrap();
    std::fs::write(&beta, second).unwrap();
    model.left = Panel::new(Location::local(root.path()), &model.settings);
    model.left.selection.toggle("project");
    model.focus = Side::Left;
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    model.set_ai_provider(Some(Arc::new(EditProvider)));
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Update the two configured values".into();
    assert_eq!(
        model.chat_send_workspace_edits(Some(Side::Right)),
        CommandOutcome::Ok
    );
    settle(&mut model);
    assert!(model.chat_analysis_coverage().unwrap().complete);
    let workspace = model.workspace().unwrap().clone();
    assert_eq!(model.chat_review_workspace_edits(), CommandOutcome::Ok);
    let Some(Dialog::WorkspaceReview(dialog)) = model.dialogs.pop() else {
        panic!("edits must open the existing review")
    };
    assert_eq!(dialog.review.approved().len(), 2);
    // The edit review says what it rests on and which decision it is, so approving it cannot be
    // mistaken for promoting the originals.
    assert_eq!(
        dialog.review.kind,
        crate::model::workspacereview::ReviewKind::Edits
    );
    assert!(
        !dialog.review.note.is_empty(),
        "the edit review states the coverage it rests on"
    );
    for file in &workspace.files {
        assert_eq!(
            std::fs::read(&file.copy).unwrap(),
            std::fs::read(&file.original).unwrap()
        );
    }
    // Closing the first review rejects it. A new review can apply the same unchanged evidence.
    assert_eq!(model.chat_review_workspace_edits(), CommandOutcome::Ok);
    let Some(Dialog::WorkspaceReview(dialog)) = model.dialogs.pop() else {
        panic!("missing review")
    };
    assert_eq!(
        model.apply_workspace_review(&dialog.review),
        CommandOutcome::Ok
    );
    assert_eq!(std::fs::read_to_string(&alpha).unwrap(), first);
    assert_eq!(std::fs::read_to_string(&beta).unwrap(), second);
    let edited = first.replace("set mode=old", "set mode=new");
    let promotion = model.review_workspace();
    assert_eq!(promotion.approved().len(), 2);
    assert_eq!(
        promotion.kind,
        crate::model::workspacereview::ReviewKind::Promotion
    );
    assert!(
        promotion.note.is_empty(),
        "promotion needs no coverage disclaimer"
    );
    assert_eq!(model.apply_workspace_review(&promotion), CommandOutcome::Ok);
    assert_eq!(std::fs::read_to_string(alpha).unwrap(), edited);
    assert_eq!(std::fs::read_to_string(beta).unwrap(), "echo new\r\n");
}

/// A provider that answers with an anchor the range does not contain.
#[derive(Debug)]
struct MisplacedAnchorProvider;

impl Provider for MisplacedAnchorProvider {
    fn kind(&self) -> &'static str {
        "ollama"
    }
    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }
    fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
        Ok(Vec::new())
    }
    fn model_details(&self, _: &str) -> Result<Option<rc_llm::ModelDetails>, LlmError> {
        Ok(Some(rc_llm::ModelDetails {
            capabilities: vec!["completion".into()],
            local_weights: true,
        }))
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        let payload = &request.messages.last().unwrap().content;
        // The anchor is a real line of another file in the workspace, never of this range.
        let content = if payload.contains("set mode=old") {
            let fence = "\u{60}\u{60}\u{60}";
            let edits = serde_json::json!([{"before": "echo old", "after": "echo new"}]);
            format!("Move the value.\n{fence}workspace-edits\n{edits}\n{fence}")
        } else {
            "This range needs no edits.".into()
        };
        Ok(ChatReply {
            content,
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: None,
            answer_tokens: None,
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

fn editing_model(
    provider: Arc<dyn Provider>,
    files: &[(&str, &str)],
) -> (tempfile::TempDir, Model) {
    let (root, mut model, _) = chat_model(Vec::new(), None);
    let project = root.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    for (name, contents) in files {
        std::fs::write(project.join(name), contents).unwrap();
    }
    model.left = Panel::new(Location::local(root.path()), &model.settings);
    model.left.selection.toggle("project");
    model.focus = Side::Left;
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    model.set_ai_provider(Some(provider));
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Update the configured value".into();
    assert_eq!(
        model.chat_send_workspace_edits(Some(Side::Right)),
        CommandOutcome::Ok
    );
    settle(&mut model);
    (root, model)
}

/// A window large enough for this fixture's premise: 2048 of retry allowance *and* a source range
/// *and* the progressive-reading instructions, which 4096 bytes no longer holds.
const WINDOW: u64 = 6_144;

#[derive(Debug, Default)]
struct ReasoningLimited {
    budgets: std::sync::Mutex<Vec<u64>>,
}

impl Provider for ReasoningLimited {
    fn kind(&self) -> &'static str {
        "ollama"
    }

    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }

    fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
        Ok(Vec::new())
    }

    fn model_details(&self, _: &str) -> Result<Option<rc_llm::ModelDetails>, LlmError> {
        Ok(Some(rc_llm::ModelDetails {
            capabilities: vec!["completion".into(), "thinking".into()],
            local_weights: true,
        }))
    }

    fn model_context_tokens(&self, _: &str) -> Result<Option<u64>, LlmError> {
        Ok(Some(WINDOW))
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        let output = request.max_output_tokens.unwrap();
        self.budgets.lock().unwrap().push(output);
        assert!(
            rc_runtime::chat_context::framed_prompt_tokens(&request.messages) + output <= WINDOW
        );
        // `> 2048` is the allowance the analysis must be able to reach after a reasoning-only stop;
        // with the progressive-reading instructions in the same window, that needs a budget above
        // 4096, which is what the fixture that uses this provider now configures.
        if output > 2048 {
            return EditProvider.chat(request);
        }
        Ok(ChatReply {
            content: String::new(),
            model: request.model.clone(),
            done_reason: Some("length".into()),
            prompt_tokens: None,
            answer_tokens: Some(output),
            tool_calls: Vec::new(),
            reasoning: Some("provider supplied reasoning separately".into()),
        })
    }
}

#[test]
fn a_reasoning_only_length_stop_can_recover_within_the_context_window() {
    let provider = Arc::new(ReasoningLimited::default());
    let (_root, mut model) = editing_model(provider.clone(), &[("a.txt", "set mode=old\n")]);
    let budgets = provider.budgets.lock().unwrap();
    // The retry ceiling is a share of the measured window, and the window now also holds the
    // progressive-reading instructions, so the value is lower than it was before they existed. What
    // the fixture is about is unchanged: a reasoning-only length stop recovers by asking for more
    // room, rather than stalling at its first allowance.
    assert!(
        model.chat_analysis_coverage().unwrap().complete,
        "the report should fit after reasoning uses the initial allowances: {budgets:?}"
    );
    assert!(budgets.len() <= 3, "{budgets:?}");
    // The first attempt is the budget's own allowance for this window, and every later attempt is
    // larger: the recovery is a request for more room, which is the property under test.
    let reported = model
        .chat_analysis_budget()
        .expect("the running analysis reported its budget")
        .range_output;
    assert_eq!(budgets[0], reported, "{budgets:?}");
    assert!(
        budgets.last().unwrap() > budgets.first().unwrap(),
        "the retry asked for more room than the first attempt: {budgets:?}"
    );
    assert_eq!(model.chat_review_workspace_edits(), CommandOutcome::Ok);
}

#[test]
fn malformed_edit_output_does_not_confirm_a_range_even_with_a_stop_reason() {
    let fence = "```";
    let open = format!("{fence}workspace-edits\n");
    let closed = format!("{open}[]\n{fence}");
    for (report, reason) in [
        (
            format!("{open}[{{}}, ...]\n{fence}"),
            "workspace.edits.report_json",
        ),
        (format!("{open}[]\n"), "workspace.edits.report_unclosed"),
        (
            format!("{closed}\n{closed}"),
            "workspace.edits.report_multiple",
        ),
    ] {
        let provider = StreamingProvider {
            pieces: vec![report],
            fail: None,
            seen: Default::default(),
            local_weights: true,
            tool_support: false,
        };
        let (_root, model) = editing_model(Arc::new(provider), &[("a.txt", "set mode=old\n")]);
        let coverage = model.chat_analysis_coverage().unwrap();
        assert_eq!(coverage.covered_bytes, 0);
        assert!(!coverage.complete);
        assert!(model.chat_session.response_is_incomplete());
        assert_eq!(model.workspace_recoveries().unwrap()[0].confirmed, 0);
        assert_eq!(model.last_error.as_deref(), Some(reason));
        let file = &model.workspace().unwrap().files[0];
        assert_eq!(
            std::fs::read_to_string(&file.copy).unwrap(),
            "set mode=old\n"
        );
        assert_eq!(
            std::fs::read_to_string(&file.original).unwrap(),
            "set mode=old\n"
        );
    }
}

#[test]
fn a_proposal_anchored_outside_its_range_never_reaches_the_copies() {
    let (root, mut model) = editing_model(
        Arc::new(MisplacedAnchorProvider),
        &[("a.txt", "set mode=old\r\ndata\r\n")],
    );
    let workspace = model.workspace().unwrap().clone();
    let before: Vec<(std::path::PathBuf, Vec<u8>)> = workspace
        .files
        .iter()
        .flat_map(|file| [&file.copy, &file.original])
        .map(|path| (path.clone(), std::fs::read(path).unwrap()))
        .collect();
    match model.chat_review_workspace_edits() {
        CommandOutcome::Failed(message) => {
            assert!(
                message.contains("a.txt"),
                "the refusal names the file: {message}"
            );
            assert!(
                message.contains("not found"),
                "the refusal names the reason: {message}"
            );
        }
        other => panic!("an unusable proposal must be refused, got {other:?}"),
    }
    // Nothing was staged into a copy and no dialog pretends there is something to review.
    assert!(model.dialogs.is_empty());
    for (path, contents) in before {
        assert_eq!(std::fs::read(&path).unwrap(), contents, "{path:?}");
    }
    assert!(root.path().exists());
}

#[test]
fn a_copy_changed_after_the_edit_review_is_refused_rather_than_replaced() {
    let (_root, mut model) = editing_model(
        Arc::new(EditProvider),
        &[("a.txt", "set mode=old\r\ndata\r\n")],
    );
    assert_eq!(model.chat_review_workspace_edits(), CommandOutcome::Ok);
    let Some(Dialog::WorkspaceReview(dialog)) = model.dialogs.pop() else {
        panic!("missing review")
    };
    let workspace = model.workspace().unwrap().clone();
    let copy = workspace
        .files
        .iter()
        .find(|file| file.relative.ends_with("a.txt"))
        .expect("the copy is listed")
        .copy
        .clone();
    // The copy changes after the owner looked at the proposal.
    std::fs::write(&copy, "set mode=hand edit\r\ndata\r\n").unwrap();
    match model.apply_workspace_review(&dialog.review) {
        CommandOutcome::Failed(message) => {
            assert!(message.contains("a.txt"), "{message}");
        }
        other => panic!("a changed copy must be refused, got {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(&copy).unwrap(),
        "set mode=hand edit\r\ndata\r\n",
        "the hand edit survives the refusal"
    );
}

#[test]
fn applying_a_copy_edit_keeps_an_independent_original_change_blocked() {
    let (_root, mut model) = editing_model(Arc::new(EditProvider), &[("a.txt", "set mode=old\n")]);
    let file = model.workspace().unwrap().files[0].clone();
    let original_update = "set mode=personal edit\n";
    std::fs::write(&file.original, original_update).unwrap();
    let edit = model.workspace_edit_review().unwrap();
    assert_eq!(model.apply_workspace_review(&edit), CommandOutcome::Ok);
    assert_eq!(
        std::fs::read_to_string(&file.copy).unwrap(),
        "set mode=new\n"
    );
    let promotion = model.review_workspace();
    assert!(promotion.items[0].stale);
    assert!(promotion.approved().is_empty());
    assert_eq!(
        std::fs::read_to_string(&file.original).unwrap(),
        original_update
    );
}

#[test]
fn an_open_edit_review_cannot_write_while_the_workspace_worker_is_active() {
    let (_root, mut model) = editing_model(Arc::new(EditProvider), &[("a.txt", "set mode=old\n")]);
    let review = model.workspace_edit_review().unwrap();
    let copy = model.workspace().unwrap().files[0].copy.clone();
    model.chat().input = "Check this configuration again".into();
    assert_eq!(model.chat_send_workspace_edits(None), CommandOutcome::Ok);
    assert!(model.chat_is_running());
    assert!(matches!(
        model.apply_workspace_review(&review),
        CommandOutcome::Failed(_)
    ));
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "set mode=old\n");
    settle(&mut model);
    assert!(model.chat_analysis_coverage().unwrap().complete);
}

#[test]
fn fresh_analysis_can_review_a_working_copy_whose_size_changed() {
    let (_root, mut model) = editing_model(Arc::new(EditProvider), &[("a.txt", "set mode=old\n")]);
    let file = model.workspace().unwrap().files[0].clone();
    std::fs::write(&file.copy, "set mode=old\nlocal addition\n").unwrap();
    model.chat().input = "Update only the mode".into();
    assert_eq!(model.chat_send_workspace_edits(None), CommandOutcome::Ok);
    settle(&mut model);
    assert!(model.chat_analysis_coverage().unwrap().complete);
    let review = model.workspace_edit_review().unwrap();
    assert_eq!(model.apply_workspace_review(&review), CommandOutcome::Ok);
    assert_eq!(
        std::fs::read_to_string(&file.copy).unwrap(),
        "set mode=new\nlocal addition\n"
    );
    assert_eq!(
        std::fs::read_to_string(&file.original).unwrap(),
        "set mode=old\n"
    );
}

/// Live acceptance against the installed local model. Opt-in, because it needs a running provider
/// and takes minutes; a skipped run is not evidence of anything.
///
/// Run it with:
/// `RCOMMANDER_LIVE_MODEL=<tag> cargo test --locked -p rcommander --lib -- --ignored live_local_model --nocapture`
#[test]
#[ignore = "needs a local Ollama model; opt-in live acceptance, not part of the suite"]
fn live_local_model_edits_a_script_larger_than_its_context() {
    use std::io::Write as _;
    let model_name =
        std::env::var("RCOMMANDER_LIVE_MODEL").unwrap_or_else(|_| "flint:latest".to_string());
    let (root, mut model, _) = chat_model(Vec::new(), None);
    // A script well past the 4,096-token fallback context, so the engine must read it in ranges.
    let mut script = String::from("#!/usr/bin/env bash\nMODE=old\n");
    for index in 0..600 {
        script.push_str(&format!(
            "report \"section {index:03}\"   # a line of ordinary output for the acceptance script\n"
        ));
    }
    script.push_str("echo \"final: $MODE\"\n");
    let bytes = script.len();
    let project = root.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join("deploy.sh");
    std::fs::write(&path, &script).unwrap();
    model.left = Panel::new(Location::local(root.path()), &model.settings);
    model.left.selection.toggle("project");
    model.focus = Side::Left;
    model.settings.agent.profile = "user".into();
    model.settings.agent.provider_kind = "ollama".into();
    model.settings.agent.provider_url = "http://127.0.0.1:11434".into();
    model.settings.agent.model = model_name.clone();
    model.settings.agent.allow_remote_models = false;
    // A 39.8 B local model needs more than the metadata timeout to answer; the wait is the owner's
    // own setting, so an acceptance run sets it instead of hiding a five-second failure.
    model.settings.agent.response_wait_seconds = 300;
    model.refresh_policy();
    // The real provider, wrapped so the acceptance log records exactly what was sent. A live run
    // that cannot be reproduced from its own log is not evidence.
    let live = rc_llm::OllamaProvider::new("http://127.0.0.1:11434")
        .with_timeout(std::time::Duration::from_secs(300))
        .with_generation_timeout(std::time::Duration::from_secs(300));
    struct Recorded(rc_llm::OllamaProvider);
    impl std::fmt::Debug for Recorded {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("Recorded(live)")
        }
    }
    impl Provider for Recorded {
        fn kind(&self) -> &'static str {
            self.0.kind()
        }
        fn base_url(&self) -> &str {
            self.0.base_url()
        }
        fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
            self.0.list_models()
        }
        fn model_details(&self, model: &str) -> Result<Option<rc_llm::ModelDetails>, LlmError> {
            self.0.model_details(model)
        }
        fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
            eprintln!(
                "REQUEST model={} max_output={:?} think={:?} reasoning={:?} tools={} messages={} last_bytes={}",
                request.model,
                request.max_output_tokens,
                request.think,
                request.reasoning,
                request.tools.len(),
                request.messages.len(),
                request
                    .messages
                    .last()
                    .map_or(0, |message| message.content.len())
            );
            let reply = self.0.chat(request);
            match &reply {
                Ok(reply) => {
                    eprintln!(
                        "REPLY content={} bytes reasoning={:?} done={:?} answer_tokens={:?}",
                        reply.content.len(),
                        reply.reasoning.as_ref().map(String::len),
                        reply.done_reason,
                        reply.answer_tokens
                    );
                    // This opt-in fixture creates its own synthetic input. Record the parser's
                    // refusal separately so an unusable proposal is distinguishable from a
                    // generation stop without dumping the reply.
                    if let Err(error) = rc_runtime::workspace_edits::validate_report(&reply.content)
                    {
                        eprintln!("LIVE EDIT PROTOCOL: {error}");
                    }
                }
                Err(error) => eprintln!("REPLY error={error}"),
            }
            reply
        }
    }
    model.set_ai_provider(Some(Arc::new(Recorded(live))));
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Set MODE to new and keep the script valid.".into();
    assert_eq!(
        model.chat_send_workspace_edits(Some(Side::Right)),
        CommandOutcome::Ok
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1800);
    while model.chat_is_running() {
        assert!(
            std::time::Instant::now() < deadline,
            "the live analysis must finish"
        );
        model.poll_chat();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    model.poll_chat();
    let coverage = model.chat_analysis_coverage();
    let workspace = model.workspace().unwrap().clone();
    let transcript: Vec<String> = model
        .chat_session
        .lines
        .iter()
        .filter(|line| !line.streaming)
        .map(|line| format!("{:?}: {}", line.speaker, line.text.trim()))
        .collect();
    let report = format!(
        "bytes={bytes} model={model_name} coverage={:?} last_error={:?}\ntranscript:\n{}\n",
        coverage,
        model.last_error,
        transcript.join("\n")
    );
    std::io::stdout().write_all(report.as_bytes()).unwrap();
    // The engine's part must hold whatever the model answered.
    assert_eq!(
        std::fs::read(&workspace.files[0].original).unwrap(),
        std::fs::read(&workspace.files[0].copy).unwrap(),
        "proposing must leave both the original and the copy as they were"
    );
    let Some(coverage) = coverage else {
        panic!("the live run produced no coverage: {report}");
    };
    // Ranges, not one prompt: the copy is larger than the fallback context allows in one request.
    assert!(
        coverage.total_bytes > 16 * 1024,
        "the fixture must exceed a 4,096-token window"
    );
    if !coverage.complete {
        // The engine must never claim bytes it does not have an answer for. A thinking model whose
        // reasoning consumes the output reserve answers with no content and a length stop; the
        // correct outcome is that the confirmed prefix stops there and the rest is reported as
        // exhaustion — never that the whole copy counts as read.
        assert!(
            coverage.covered_bytes < coverage.total_bytes,
            "an incomplete run must not claim the whole copy: {report}"
        );
        assert_ne!(
            coverage.complete_sources, coverage.sources,
            "an unusable answer must not complete a source: {report}"
        );
        std::io::stdout()
            .write_all(
                format!(
                    "LIVE RESULT: incomplete analysis. Confirmed {} of {} bytes. \
                     The proposal run wrote neither the copy nor the original.\n",
                    coverage.covered_bytes, coverage.total_bytes
                )
                .as_bytes(),
            )
            .unwrap();
        return;
    }
    // What the model actually proposed, reported as it is.
    match model.chat_review_workspace_edits() {
        CommandOutcome::Ok => {
            let Some(Dialog::WorkspaceReview(dialog)) = model.dialogs.pop() else {
                panic!("a review must be offered when proposals exist")
            };
            let approved = dialog.review.approved().len();
            std::io::stdout()
                .write_all(format!("proposals reviewed: {approved}\n").as_bytes())
                .unwrap();
            assert!(approved >= 1, "a live proposal must be reviewable");
            assert_eq!(
                model.apply_workspace_review(&dialog.review),
                CommandOutcome::Ok
            );
            assert_eq!(
                std::fs::read(&workspace.files[0].original).unwrap(),
                std::fs::read_to_string(&path).unwrap().into_bytes(),
                "the original stays untouched until it is promoted"
            );
            let edited = std::fs::read_to_string(&workspace.files[0].copy).unwrap();
            std::io::stdout()
                .write_all(format!("copy after applying {} bytes\n", edited.len()).as_bytes())
                .unwrap();
            // The candidate validates, and the check never executes the script.
            let plan = rc_core::validate::plan(&workspace.files[0].copy);
            let outcome = rc_core::validate::run(
                &plan,
                &workspace.files[0].copy,
                edited.as_bytes(),
                &rc_core::validate::Limits::default(),
                &rc_core::validate::Cancel::new(),
            );
            std::io::stdout()
                .write_all(format!("validation: {:?}\n", outcome.label()).as_bytes())
                .unwrap();
            assert_ne!(
                outcome,
                rc_core::validate::Outcome::Cancelled,
                "a check must finish"
            );
            assert!(
                outcome.is_passed() || outcome.detail().is_some(),
                "a check says what it did: {outcome:?}"
            );
        }
        CommandOutcome::Failed(message) => {
            std::io::stdout()
                .write_all(format!("no usable proposal: {message}\n").as_bytes())
                .unwrap();
            panic!("the live model produced no anchored proposal: {message}");
        }
        other => panic!("unexpected outcome {other:?}"),
    }
}
