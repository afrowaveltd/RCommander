//! Opt-in live acceptance against the real Craft suite (TR.3).
//!
//! The fixture tests in `toolchat_stdio_tests.rs` reproduce the gateway's contract with a shell
//! peer. This module is the other half: the **real** `craft-ai-mcp` gateway, the **real**
//! installed Craft apps, and real documents, driven through RCommander's own discovery, review,
//! approval, broker and transport code.
//!
//! It is opt-in twice over, like the live GitHub test:
//!
//! ```sh
//! RCOMMANDER_LIVE_CRAFT=1 cargo test --locked -p rcommander --lib live_craft -- --ignored --nocapture
//! ```
//!
//! It never touches the owner's launcher state: the gateway reads its app list from
//! `CRAFT_MCP_DIR`, and this module writes a temporary list naming the installed CLIs with
//! automation roots inside its own temporary directory. The app's own path checks still apply, and
//! are exercised: a path outside those roots is expected to be refused by the app.
//!
//! Everything the app's tools write stays inside the temporary directory. Nothing is sent off this
//! machine, and no model provider is contacted: the "model" is scripted here, exactly as in the
//! fixture tests.

use super::*;
use crate::model::CommandOutcome;
use rc_core::config::Settings;
use rc_core::location::Location;
use std::path::{Path, PathBuf};

/// The gateway binary: `RCOMMANDER_CRAFT_GATEWAY`, or the packaged location.
fn gateway_path() -> Option<PathBuf> {
    let candidate = std::env::var_os("RCOMMANDER_CRAFT_GATEWAY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/bin/craft-ai-mcp"));
    candidate.is_file().then_some(candidate)
}

/// An installed app CLI, when present.
fn app_cli(id: &str) -> Option<PathBuf> {
    let candidate = PathBuf::from(format!("/usr/bin/{id}-cli"));
    candidate.is_file().then_some(candidate)
}

fn enabled() -> bool {
    std::env::var("RCOMMANDER_LIVE_CRAFT").as_deref() == Ok("1")
}

/// The live workspace: a temporary directory, a real gateway configuration, and a discovered
/// catalogue. `None` when the machine cannot run it, with the reason printed.
struct LiveCraft {
    dir: tempfile::TempDir,
    model: Model,
}

impl LiveCraft {
    fn roots(&self) -> PathBuf {
        self.dir.path().join("roots")
    }

    fn input(&self) -> PathBuf {
        self.roots().join("in")
    }

    /// The app list one configured gateway reads — its own, because each gateway is its own peer.
    fn registration(&self, gateway: &str) -> PathBuf {
        self.dir
            .path()
            .join(format!("mcp-{gateway}"))
            .join("apps.json")
    }

    fn output(&self) -> PathBuf {
        self.roots().join("out")
    }

    /// Start with a gateway offering every installed app named in `apps`.
    fn start(apps: &[&str]) -> Option<LiveCraft> {
        Self::start_with_gateways(apps, &["craft"])
    }

    /// Start with one gateway per name, each its own real `craft-ai-mcp` process and its own app
    /// list. Two names are two peers: a test that offers the *same* app through both is how a
    /// per-gateway decision is measured against the real gateway rather than a fixture.
    fn start_with_gateways(apps: &[&str], gateways: &[&str]) -> Option<LiveCraft> {
        let gateway = gateway_path()?;
        let dir = tempfile::tempdir().expect("a temporary directory");
        let roots = dir.path().join("roots");
        std::fs::create_dir_all(roots.join("in")).expect("input root");
        std::fs::create_dir_all(roots.join("out")).expect("output root");
        let mut entries = Vec::new();
        for id in apps {
            let Some(cli) = app_cli(id) else {
                eprintln!("skipped: {id}-cli is not installed");
                return None;
            };
            let mut args = vec!["mcp".to_string()];
            // Only the apps that document automation roots take them; the others run headless.
            if matches!(*id, "pdfcraft" | "wordcraft" | "deckcraft") {
                args.push("--automation-read-root".into());
                args.push(roots.to_string_lossy().into_owned());
                args.push("--automation-write-root".into());
                args.push(roots.to_string_lossy().into_owned());
            }
            entries.push(serde_json::json!({
                "id": id,
                "name": id,
                "command": cli.to_string_lossy(),
                "args": args,
            }));
        }
        let mut settings = Settings::default();
        for name in gateways {
            // Each gateway reads its own app list, so the same installed app is offered twice by
            // two independent processes — the situation the approval key has to tell apart.
            let mcp_dir = dir.path().join(format!("mcp-{name}"));
            std::fs::create_dir_all(&mcp_dir).expect("mcp directory");
            std::fs::write(
                mcp_dir.join("apps.json"),
                serde_json::json!({ "version": 1, "apps": entries }).to_string(),
            )
            .expect("the app list");
            settings
                .agent
                .clients
                .push(rc_core::config::McpServerConfig {
                    name: (*name).to_string(),
                    transport: "stdio".into(),
                    command: gateway.to_string_lossy().into_owned(),
                    args: vec!["--stdio".into()],
                    env: std::collections::BTreeMap::from([(
                        "CRAFT_MCP_DIR".to_string(),
                        mcp_dir.to_string_lossy().into_owned(),
                    )]),
                    ..Default::default()
                });
        }
        let mut model = Model::for_test(settings, Location::local(&roots), Location::local(&roots));
        model.set_audit(rc_core::audit::AuditLog::new(
            dir.path().join("audit.log"),
            true,
        ));
        model.policy = rc_core::policy::Policy::for_user_profile(None);
        for name in gateways {
            match model.discover_mcp_server(name) {
                CommandOutcome::Ok => {}
                other => {
                    eprintln!("skipped: the real gateway did not answer discovery: {other:?}");
                    return None;
                }
            }
        }
        Some(LiveCraft { dir, model })
    }

    /// Write a text file into the input root and return its path.
    fn write_text(&self, name: &str, text: &str) -> PathBuf {
        let path = self.input().join(name);
        std::fs::write(&path, text).expect("the test document");
        path
    }

    /// Turn a text file into a real PDF with WordCraft when it is installed.
    fn text_pdf(&self, text_name: &str, pdf_name: &str) -> Option<PathBuf> {
        let wordcraft = app_cli("wordcraft")?;
        let out = self.input().join(pdf_name);
        let status = std::process::Command::new(wordcraft)
            .arg("convert")
            .arg(self.input().join(text_name))
            .arg(&out)
            .status()
            .ok()?;
        (status.success() && out.is_file()).then_some(out)
    }

    /// Rasterise a PDF into an image-only PDF with Ghostscript, so a real OCR has something to read.
    fn image_only_pdf(&self, pdf: &Path, name: &str) -> Option<PathBuf> {
        let out = self.input().join(name);
        let status = std::process::Command::new("gs")
            .args([
                "-q",
                "-dNOPAUSE",
                "-dBATCH",
                "-sDEVICE=pdfimage24",
                "-r150",
                "-dFirstPage=1",
                "-dLastPage=1",
            ])
            .arg(format!("-sOutputFile={}", out.display()))
            .arg(pdf)
            .status()
            .ok()?;
        (status.success() && out.is_file()).then_some(out)
    }
}

/// One scripted answer: the calls a "model" proposes and how each question is answered.
struct Scripted {
    questions: Vec<String>,
    events: Vec<ChatEvent>,
}

fn run_live(model: &mut Model, rounds: Vec<Vec<rc_llm::ToolCall>>) -> Scripted {
    run_live_answering(model, rounds, &[ApprovalDecision::Once])
}

/// The same, with one decision per question in order, and the approval applied where the window
/// applies it.
///
/// The policy is not reset, so a test can answer one answer *for the session* and run the next one on
/// the real approvals the owner gave — which is what makes a later answer comparable to a real one.
fn run_live_answering(
    model: &mut Model,
    rounds: Vec<Vec<rc_llm::ToolCall>>,
    decisions: &[ApprovalDecision],
) -> Scripted {
    let round = model.tool_round();
    let mut next = rounds.into_iter();
    let mut questions = Vec::new();
    let mut events = Vec::new();
    run_tool_loop(
        &round,
        &mut Vec::new(),
        &StreamControl::default(),
        &mut |event| match event {
            ChatEvent::ToolQuestion {
                offered,
                arguments,
                question,
                origin,
                reply,
            } => {
                let asked = questions.len();
                questions.push(question.clone());
                assert!(model.ask_tool_question(offered, arguments, question, origin, reply));
                let Some(crate::model::Dialog::AgentApproval(dialog)) = model.top_dialog() else {
                    panic!("expected the approval dialog");
                };
                let id = dialog.chat_tool.expect("a question the owner answers");
                let decision = decisions
                    .get(asked)
                    .or(decisions.last())
                    .copied()
                    .unwrap_or(ApprovalDecision::Once);
                assert!(model.answer_tool_question(
                    id,
                    decision,
                    crate::model::policy::CONFIRM_WORD
                ));
                model.prune_tool_dialogs();
            }
            ChatEvent::ScopeApproved {
                server,
                scope,
                reviewed,
            } => {
                // `poll_chat`'s job: the approval outlives the answer, with the definition the
                // owner read when the answer covered one.
                match &reviewed {
                    Some(reviewed) => {
                        model
                            .policy
                            .approve_target_for_session((**reviewed).clone());
                    }
                    None => {
                        model
                            .policy
                            .approve_scope_for_session(server.as_str(), scope.as_str());
                    }
                }
                events.push(ChatEvent::ScopeApproved {
                    server,
                    scope,
                    reviewed,
                });
            }
            event => events.push(event),
        },
        |_, _| {
            Ok(ChatReply {
                content: String::new(),
                model: "live-fixture".into(),
                done_reason: None,
                prompt_tokens: None,
                answer_tokens: None,
                reasoning: None,
                tool_calls: next.next().unwrap_or_default(),
            })
        },
    )
    .expect("the tool loop reaches its final answer");
    model.drain_chat_audit();
    Scripted { questions, events }
}

fn describe(app: &str, tool: &str) -> rc_llm::ToolCall {
    rc_llm::ToolCall::new(
        "craft__craft_describe_tool",
        serde_json::json!({"app": app, "tool": tool}),
    )
}

fn call(app: &str, tool: &str, arguments: Value) -> rc_llm::ToolCall {
    rc_llm::ToolCall::new(
        "craft__craft_call_tool",
        serde_json::json!({"app": app, "tool": tool, "arguments": arguments}),
    )
}

/// The JSON one nested call returned, found by a member only that answer has.
///
/// The transcript labels every nested result with the gateway tool that ran it, so the app's own
/// answer is identified by its shape instead.
fn ran_with(run: &Scripted, member: &str) -> Value {
    for event in run.events.iter().rev() {
        if let ChatEvent::Tool(ToolNote::Ran { text, .. }) = event {
            let value: Value =
                serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.clone()));
            if value.get(member).is_some() {
                return value;
            }
        }
    }
    panic!(
        "no result with `{member}`; events: {:?}",
        describe_events(run)
    );
}

/// Every page's text from an extraction result.
fn extracted_text(value: &Value) -> String {
    value
        .get("pages")
        .and_then(Value::as_array)
        .map(|pages| {
            pages
                .iter()
                .map(|page| {
                    page.get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn describe_events(run: &Scripted) -> Vec<String> {
    run.events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Tool(note) => Some(note.summary()),
            ChatEvent::ToolDefinitionStale(offered) => Some(format!("stale {}", offered.label())),
            _ => None,
        })
        .collect()
}

fn refused_reasons(run: &Scripted) -> Vec<String> {
    run.events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Tool(ToolNote::Refused { reason, .. }) => Some(reason.clone()),
            _ => None,
        })
        .collect()
}

#[test]
#[ignore = "opt-in: runs the real Craft gateway and the installed Craft apps"]
fn live_craft_opens_and_reads_a_real_pdf_through_the_reviewed_route() {
    if !enabled() {
        eprintln!("skipped: set RCOMMANDER_LIVE_CRAFT=1 to run the live Craft acceptance");
        return;
    }
    let Some(mut live) = LiveCraft::start(&["pdfcraft"]) else {
        return;
    };
    let sentinel = "RCommander live acceptance sentence";
    live.write_text("note.txt", &format!("{sentinel}.\nA second line.\n"));
    let Some(pdf) = live.text_pdf("note.txt", "note.pdf") else {
        eprintln!("skipped: WordCraft is not installed, so no text PDF could be made");
        return;
    };
    let run = run_live(
        &mut live.model,
        vec![
            vec![
                describe("pdfcraft", "doc_open"),
                describe("pdfcraft", "text_extract"),
            ],
            vec![
                call(
                    "pdfcraft",
                    "doc_open",
                    serde_json::json!({"path": pdf.to_string_lossy()}),
                ),
                call("pdfcraft", "text_extract", serde_json::json!({"doc": 1})),
            ],
        ],
    );
    // Two descriptions and, separately, two nested calls: four questions, and the two calls each
    // say how far their answer reaches.
    assert_eq!(run.questions.len(), 4, "{:?}", run.questions);
    let asked_about = |needle: &str| {
        run.questions
            .iter()
            .any(|question| question.contains(needle))
    };
    assert!(asked_about("pdfcraft/doc_open"), "{:?}", run.questions);
    assert!(asked_about("pdfcraft/text_extract"), "{:?}", run.questions);
    assert_eq!(
        run.questions
            .iter()
            .filter(|question| question.contains("this call only"))
            .count(),
        2,
        "each nested call says that its answer covers that call: {:?}",
        run.questions
    );
    let page_text = extracted_text(&ran_with(&run, "pages"));
    assert!(
        page_text.contains(sentinel),
        "the real app returned the document's text: {page_text:?}"
    );
    let audit = live.model.audit().read();
    let nested: Vec<&str> = audit
        .iter()
        .filter(|event| event.operation == "tool:craft_call_tool")
        .map(|event| event.note.as_str())
        .collect();
    assert!(
        nested
            .iter()
            .any(|note| note.contains("Craft nested target")),
        "each real nested decision is correlated with its reviewed definition: {nested:?}"
    );
    eprintln!(
        "live evidence: {} questions, extracted {} characters from the real PdfCraft",
        run.questions.len(),
        page_text.len()
    );
}

#[test]
#[ignore = "opt-in: runs the real Craft gateway and the installed Craft apps"]
fn live_craft_an_approved_definition_runs_in_the_next_answer_without_a_description() {
    // The fixture proves this against a scripted peer; this is the same claim against the real
    // gateway and the real PdfCraft, which is the only place the re-description before a dispatch
    // (the check that makes reuse safe) is exercised on the app's own wire answers.
    if !enabled() {
        eprintln!("skipped: set RCOMMANDER_LIVE_CRAFT=1 to run the live Craft acceptance");
        return;
    }
    let Some(mut live) = LiveCraft::start(&["pdfcraft"]) else {
        return;
    };
    let sentinel = "RCommander live reuse sentence";
    live.write_text("reuse.txt", &format!("{sentinel}.\n"));
    let Some(pdf) = live.text_pdf("reuse.txt", "reuse.pdf") else {
        eprintln!("skipped: WordCraft is not installed, so no text PDF could be made");
        return;
    };
    let first = run_live_answering(
        &mut live.model,
        vec![
            vec![
                describe("pdfcraft", "doc_open"),
                describe("pdfcraft", "text_extract"),
            ],
            vec![
                call(
                    "pdfcraft",
                    "doc_open",
                    serde_json::json!({"path": pdf.to_string_lossy()}),
                ),
                call("pdfcraft", "text_extract", serde_json::json!({"doc": 1})),
            ],
        ],
        // The two descriptions reach the app and start it, so they are answered once. Both calls are
        // approved for the session: that is the answer this test is about.
        &[
            ApprovalDecision::Once,
            ApprovalDecision::Once,
            ApprovalDecision::Always,
            ApprovalDecision::Always,
        ],
    );
    assert_eq!(first.questions.len(), 4, "{:?}", first.questions);
    let held: Vec<String> = live
        .model
        .policy
        .scope_approvals()
        .map(|key| key.to_string())
        .collect();
    assert_eq!(held.len(), 2, "{held:?}");
    assert_eq!(
        live.model.policy.reviewed_targets().count(),
        2,
        "both definitions are kept beside their approvals"
    );

    // The next message asks for the same read again and describes nothing.
    let second = run_live_answering(
        &mut live.model,
        vec![vec![call(
            "pdfcraft",
            "text_extract",
            serde_json::json!({"doc": 1}),
        )]],
        &[],
    );
    assert!(
        second.questions.is_empty(),
        "the approved definition is not a question again: {:?}",
        second.questions
    );
    assert!(
        refused_reasons(&second).is_empty(),
        "the real app accepted the held definition: {:?}",
        refused_reasons(&second)
    );
    let page_text = extracted_text(&ran_with(&second, "pages"));
    assert!(
        page_text.contains(sentinel),
        "the real app returned the document's text without a fresh description: {page_text:?}"
    );
    // The audit says which answer this ran on, so reuse is visible rather than inferred.
    let audit = live.model.audit().read();
    let notes: Vec<&str> = audit
        .iter()
        .filter(|event| event.operation == "tool:craft_call_tool")
        .map(|event| event.note.as_str())
        .collect();
    assert!(
        notes
            .last()
            .is_some_and(|note| note.contains("approved for this task")),
        "the second answer runs on the task approval: {notes:?}"
    );
    eprintln!(
        "live reuse evidence: {} questions in the first answer, none in the second, {} characters extracted",
        first.questions.len(),
        page_text.len()
    );
}

#[test]
#[ignore = "opt-in: runs the real Craft gateway and the installed Craft apps"]
fn live_craft_two_real_gateways_are_two_decisions() {
    // The fixture at the stdio level proves the rule; this measures it against two real
    // `craft-ai-mcp` processes that each offer the same installed PdfCraft. Approving one of them
    // for the session must leave the other a question — the definition is identical, the peer is
    // not, and only the peer decides whose data and effects a call reaches.
    if !enabled() {
        eprintln!("skipped: set RCOMMANDER_LIVE_CRAFT=1 to run the live Craft acceptance");
        return;
    }
    let Some(mut live) = LiveCraft::start_with_gateways(&["pdfcraft"], &["craft", "craft-scratch"])
    else {
        return;
    };
    let sentinel = "RCommander live two-gateway sentence";
    live.write_text("twins.txt", &format!("{sentinel}.\n"));
    let Some(pdf) = live.text_pdf("twins.txt", "twins.pdf") else {
        eprintln!("skipped: WordCraft is not installed, so no text PDF could be made");
        return;
    };
    let call = |server: &str| {
        rc_llm::ToolCall::new(
            format!("{server}__craft_call_tool"),
            serde_json::json!({
                "app": "pdfcraft",
                "tool": "doc_open",
                "arguments": {"path": pdf.to_string_lossy()},
            }),
        )
    };
    let describe = |server: &str| {
        rc_llm::ToolCall::new(
            format!("{server}__craft_describe_tool"),
            serde_json::json!({"app": "pdfcraft", "tool": "doc_open"}),
        )
    };

    let first = run_live_answering(
        &mut live.model,
        vec![vec![describe("craft")], vec![call("craft")]],
        &[ApprovalDecision::Once, ApprovalDecision::Always],
    );
    assert_eq!(first.questions.len(), 2, "{:?}", first.questions);
    let held: Vec<String> = live
        .model
        .policy
        .scope_approvals()
        .map(|key| key.to_string())
        .collect();
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(
        held[0].starts_with("craft · pdfcraft/doc_open@"),
        "{held:?}"
    );

    // The same target through the other real gateway: the definition matches, the peer does not.
    let second = run_live_answering(
        &mut live.model,
        vec![vec![describe("craft-scratch")], vec![call("craft-scratch")]],
        &[ApprovalDecision::Once],
    );
    assert_eq!(
        second.questions.len(),
        2,
        "the second gateway is asked even though the definition is identical: {:?}",
        second.questions
    );
    assert!(
        refused_reasons(&second).is_empty(),
        "the second gateway really ran it: {:?}",
        refused_reasons(&second)
    );
    let opened = ran_with(&second, "doc");
    assert!(
        opened.get("doc").is_some(),
        "the real app answered through the second gateway: {opened}"
    );
    let held: Vec<String> = live
        .model
        .policy
        .scope_approvals()
        .map(|key| key.to_string())
        .collect();
    assert_eq!(
        held.len(),
        1,
        "the second answer was “once”, so it added no approval: {held:?}"
    );
    eprintln!(
        "live two-gateway evidence: first answer {} questions, second answer {} questions (both asked)",
        first.questions.len(),
        second.questions.len()
    );
}

#[test]
#[ignore = "opt-in: runs the real Craft gateway and the installed Craft apps"]
fn live_craft_ocr_makes_a_real_image_only_pdf_searchable() {
    if !enabled() {
        eprintln!("skipped: set RCOMMANDER_LIVE_CRAFT=1 to run the live Craft acceptance");
        return;
    }
    let Some(mut live) = LiveCraft::start(&["pdfcraft"]) else {
        return;
    };
    let sentinel = "RCommander live OCR sentence";
    live.write_text("ocr.txt", &format!("{sentinel}.\n"));
    let Some(pdf) = live.text_pdf("ocr.txt", "ocr.pdf") else {
        eprintln!("skipped: WordCraft is not installed, so no text PDF could be made");
        return;
    };
    let Some(scan) = live.image_only_pdf(&pdf, "scan.pdf") else {
        eprintln!("skipped: Ghostscript could not rasterise the page");
        return;
    };
    // The app's configured output root: a real write lands here, inside the temporary directory.
    let saved = live.output().join("scan-searchable.pdf");
    // The scan must really have no text layer, or this would prove nothing about OCR.
    assert_eq!(
        std::process::Command::new("pdftotext")
            .arg(&scan)
            .arg("-")
            .output()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string()),
        Some(String::new()),
        "the fixture PDF must be image-only before OCR"
    );
    let run = run_live(
        &mut live.model,
        vec![
            vec![
                describe("pdfcraft", "ocr_status"),
                describe("pdfcraft", "doc_open"),
                describe("pdfcraft", "ocr_recognize"),
                describe("pdfcraft", "text_extract"),
                describe("pdfcraft", "doc_save"),
            ],
            vec![
                call("pdfcraft", "ocr_status", serde_json::json!({})),
                call(
                    "pdfcraft",
                    "doc_open",
                    serde_json::json!({"path": scan.to_string_lossy()}),
                ),
            ],
            vec![
                call(
                    "pdfcraft",
                    "ocr_recognize",
                    serde_json::json!({"doc": 1, "dpi": 200}),
                ),
                call("pdfcraft", "text_extract", serde_json::json!({"doc": 1})),
                // The save belongs to this answer: the next answer starts a new session, and with
                // it a new app process in which this document is not open.
                call(
                    "pdfcraft",
                    "doc_save",
                    serde_json::json!({"doc": 1, "path": saved.to_string_lossy()}),
                ),
            ],
        ],
    );
    let page_text = extracted_text(&ran_with(&run, "pages"));
    assert!(
        page_text.contains(sentinel),
        "real OCR of an image-only page produced searchable text: {page_text:?}"
    );
    assert!(
        saved.is_file(),
        "the app wrote the searchable copy it was asked for, inside its configured output root"
    );
    // Independent of the app: poppler reads the text layer out of the file it wrote.
    let independent = std::process::Command::new("pdftotext")
        .arg(&saved)
        .arg("-")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).to_string())
        .unwrap_or_default();
    assert!(
        independent.contains(sentinel),
        "another program finds the OCR text in the saved file: {independent:?}"
    );
    eprintln!(
        "live evidence: real OCR of {} characters, verified independently in {}",
        page_text.len(),
        saved.display()
    );
}

#[test]
#[ignore = "opt-in: runs the real Craft gateway and the installed Craft apps"]
fn live_craft_refuses_calls_it_never_reviewed_and_arguments_the_app_never_sees() {
    if !enabled() {
        eprintln!("skipped: set RCOMMANDER_LIVE_CRAFT=1 to run the live Craft acceptance");
        return;
    }
    let Some(mut live) = LiveCraft::start(&["pdfcraft"]) else {
        return;
    };
    let path = live.write_text("doc.txt", "content\n");
    // Nothing described: the broker refuses before the gateway is asked anything.
    let undescribed = run_live(
        &mut live.model,
        vec![vec![call(
            "pdfcraft",
            "doc_open",
            serde_json::json!({"path": path.to_string_lossy()}),
        )]],
    );
    let reasons = refused_reasons(&undescribed);
    assert!(
        reasons
            .iter()
            .any(|reason| reason.contains("craft_describe_tool")),
        "{reasons:?}"
    );
    assert!(undescribed.questions.is_empty(), "nothing to approve yet");
    // Described, approved, but the arguments do not match the reviewed schema: refused by us, so
    // the app never has to answer for a call it never understood.
    let wrong = run_live(
        &mut live.model,
        vec![
            vec![describe("pdfcraft", "doc_open")],
            vec![call(
                "pdfcraft",
                "doc_open",
                serde_json::json!({"nonsense": path.to_string_lossy()}),
            )],
        ],
    );
    let reasons = refused_reasons(&wrong);
    assert!(
        reasons.iter().any(|reason| reason.contains("schema")),
        "{reasons:?}"
    );
    eprintln!("live evidence: refusals {reasons:?}");
}

#[test]
#[ignore = "opt-in: runs the real Craft gateway and the installed Craft apps"]
fn live_craft_offers_a_missing_app_and_checks_access_after_registration() {
    if !enabled() {
        return;
    }
    let Some(mut live) = LiveCraft::start(&["gridcraft"]) else {
        return;
    };
    let Some(pdfcraft) = app_cli("pdfcraft") else {
        eprintln!("skipped: PdfCraft is required to verify the later registration");
        return;
    };
    let lookup = || vec![vec![describe("pdfcraft", "doc_open")]];
    let missing = run_live(&mut live.model, lookup());
    let offer = missing
        .events
        .into_iter()
        .find_map(|event| match event {
            ChatEvent::CraftAppMissing(offer) => Some(offer),
            _ => None,
        })
        .expect("a real missing-app result offers PdfCraft");
    assert_eq!(offer.app.id, "pdfcraft");
    live.model.offer_craft_app(offer.clone());
    assert_eq!(live.model.craft_offer(), Some(&offer));
    let registration = live.registration("craft");
    let before = std::fs::read(&registration).unwrap();
    let config_dirty = live.model.settings_dirty;
    live.model.decline_craft_offer(&offer);
    live.model.offer_craft_app(offer.clone());
    assert!(live.model.craft_offer().is_none());
    assert_eq!(std::fs::read(&registration).unwrap(), before);
    assert_eq!(live.model.settings_dirty, config_dirty);
    assert!(!live.model.craft_check_running());

    // A clean RCommander context may offer the application again.
    live.model.craft_acquisition = Default::default();
    live.model.offer_craft_app(offer.clone());
    let mut list: Value = serde_json::from_slice(&before).unwrap();
    list["apps"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "id": "pdfcraft", "name": "PdfCraft", "command": pdfcraft,
            "args": ["mcp", "--automation-read-root", live.input().to_str().unwrap(),
                "--automation-write-root", live.output().to_str().unwrap()],
        }));
    std::fs::write(&registration, list.to_string()).unwrap();
    assert_eq!(live.model.request_craft_check(&offer), CommandOutcome::Ok);
    assert_eq!(live.model.confirm_mcp_session_end(), CommandOutcome::Ok);
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    while live.model.craft_check_running() {
        assert!(Instant::now() < deadline, "the live check did not finish");
        live.model.poll_craft_check();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        live.model.craft_offer().is_none(),
        "{:?}",
        live.model.last_error
    );
    let described = run_live(&mut live.model, lookup());
    assert_eq!(ran_with(&described, "name")["name"], "doc_open");
    eprintln!(
        "live evidence: declined PdfCraft once, then verified it through the refreshed gateway"
    );
}

#[test]
#[ignore = "opt-in: runs the real Craft gateway and the installed Craft apps"]
fn live_craft_validates_pdfcraft_command_params_for_the_open_document() {
    if !enabled() {
        eprintln!("skipped: set RCOMMANDER_LIVE_CRAFT=1 to run the live Craft acceptance");
        return;
    }
    let Some(mut live) = LiveCraft::start(&["pdfcraft"]) else {
        return;
    };
    live.write_text("command.txt", "RCommander command schema evidence.\n");
    let Some(pdf) = live.text_pdf("command.txt", "command.pdf") else {
        eprintln!("skipped: could not create the fixture PDF using WordCraft");
        return;
    };
    let saved = live.output().join("inserted-page.pdf");
    let insert = |params| {
        call(
            "pdfcraft",
            "command_run",
            serde_json::json!({"id": "page.insert_blank", "params": params}),
        )
    };
    let run = run_live(
        &mut live.model,
        vec![
            vec![
                describe("pdfcraft", "doc_open"),
                describe("pdfcraft", "command_list"),
                describe("pdfcraft", "doc_save"),
            ],
            vec![
                call("pdfcraft", "doc_open", serde_json::json!({"path": pdf})),
                call(
                    "pdfcraft",
                    "command_list",
                    serde_json::json!({"doc": 1, "filter": "page.insert_blank"}),
                ),
                describe("pdfcraft", "command_run"),
            ],
            vec![
                insert(serde_json::json!({"doc": 1})),
                insert(serde_json::json!({"doc": 1, "at": "2"})),
                insert(serde_json::json!({"doc": 1, "at": 0})),
                insert(serde_json::json!({"doc": 2, "at": 2})),
                insert(serde_json::json!({"doc": 1, "at": 2, "extra": true})),
            ],
            vec![call(
                "pdfcraft",
                "doc_save",
                serde_json::json!({"doc": 1, "path": saved}),
            )],
        ],
    );
    let refusals = refused_reasons(&run);
    assert_eq!(refusals.len(), 4, "{refusals:?}");
    assert!(
        refusals[..3]
            .iter()
            .all(|reason| reason.contains("page.insert_blank") && reason.contains("schema")),
        "{refusals:?}"
    );
    assert!(refusals[3].contains("command list for the requested document"));
    let applied = ran_with(&run, "warnings");
    assert_eq!(applied["pages"], 2);
    assert!(applied["warnings"][0].as_str().unwrap().contains("extra"));
    let info = std::process::Command::new("pdfinfo")
        .arg(&saved)
        .output()
        .expect("poppler pdfinfo checks the saved artifact");
    assert!(info.status.success());
    let info = String::from_utf8_lossy(&info.stdout);
    assert!(
        info.lines()
            .any(|line| line.split_whitespace().eq(["Pages:", "2"])),
        "{info}"
    );
    eprintln!(
        "live evidence: four invalid PdfCraft commands refused and two saved pages verified by poppler"
    );
}

#[test]
#[ignore = "opt-in: runs the real Craft gateway and the installed Craft apps"]
fn live_craft_checks_a_real_dispatcher_command_against_the_apps_own_list() {
    if !enabled() {
        eprintln!("skipped: set RCOMMANDER_LIVE_CRAFT=1 to run the live Craft acceptance");
        return;
    }
    let Some(mut live) = LiveCraft::start(&["gridcraft"]) else {
        return;
    };
    let saved = live.output().join("live-workbook.xlsx");
    let run = run_live(
        &mut live.model,
        vec![
            vec![
                describe("gridcraft", "execute_command"),
                describe("gridcraft", "list_commands"),
            ],
            vec![
                // The app's own command list, through the same reviewed route.
                call("gridcraft", "list_commands", serde_json::json!({})),
                // A command that list publishes: create a workbook and save it.
                call(
                    "gridcraft",
                    "execute_command",
                    serde_json::json!({"command": "file.new"}),
                ),
                call(
                    "gridcraft",
                    "execute_command",
                    serde_json::json!({
                        "command": "file.save",
                        "params": {"path": saved.to_string_lossy()},
                    }),
                ),
                // A command the app does not publish: refused before anything is sent.
                call(
                    "gridcraft",
                    "execute_command",
                    serde_json::json!({"command": "sheet.deleteEverything"}),
                ),
            ],
        ],
    );
    // A description and a command each ask; the command question names the command it runs and
    // says the app's own list is checked again before it runs.
    let command_questions: Vec<&String> = run
        .questions
        .iter()
        .filter(|question| question.contains("command"))
        .collect();
    assert!(
        command_questions.iter().any(|q| q.contains("file.new")),
        "{:?}",
        run.questions
    );
    assert!(
        command_questions
            .iter()
            .any(|q| q.contains("checked again just before the call")),
        "{:?}",
        run.questions
    );
    assert!(
        saved.is_file(),
        "the real app ran the two commands it published, and the workbook is at {}",
        saved.display()
    );
    let refused = refused_reasons(&run);
    assert!(
        refused
            .iter()
            .any(|reason| reason.contains("sheet.deleteEverything")),
        "{refused:?}"
    );
    eprintln!(
        "live evidence: {} questions against the real GridCraft catalogue; workbook {} bytes",
        run.questions.len(),
        std::fs::metadata(&saved)
            .map(|meta| meta.len())
            .unwrap_or(0)
    );
}

#[test]
#[ignore = "opt-in: runs the real Craft gateway and the installed Craft apps"]
fn live_craft_reports_an_app_that_will_not_start_and_keeps_the_answer_going() {
    if !enabled() {
        eprintln!("skipped: set RCOMMANDER_LIVE_CRAFT=1 to run the live Craft acceptance");
        return;
    }
    // WordCraft refuses to run an agent's tools unless it is told both automation roots; that is a
    // configuration problem a person has to fix, and the chat has to report it without dying.
    let gateway = match gateway_path() {
        Some(gateway) => gateway,
        None => return,
    };
    let Some(wordcraft) = app_cli("wordcraft") else {
        eprintln!("skipped: wordcraft-cli is not installed");
        return;
    };
    let dir = tempfile::tempdir().expect("a temporary directory");
    let mcp_dir = dir.path().join("mcp");
    std::fs::create_dir_all(&mcp_dir).expect("mcp directory");
    std::fs::write(
        mcp_dir.join("apps.json"),
        serde_json::json!({
            "version": 1,
            "apps": [{
                "id": "wordcraft",
                "name": "WordCraft",
                "command": wordcraft.to_string_lossy(),
                "args": ["mcp"],
            }],
        })
        .to_string(),
    )
    .expect("the app list");
    let mut settings = Settings::default();
    settings
        .agent
        .clients
        .push(rc_core::config::McpServerConfig {
            name: "craft".into(),
            transport: "stdio".into(),
            command: gateway.to_string_lossy().into_owned(),
            args: vec!["--stdio".into()],
            env: std::collections::BTreeMap::from([(
                "CRAFT_MCP_DIR".to_string(),
                mcp_dir.to_string_lossy().into_owned(),
            )]),
            ..Default::default()
        });
    let mut model = Model::for_test(
        settings,
        Location::local(dir.path()),
        Location::local(dir.path()),
    );
    model.set_audit(rc_core::audit::AuditLog::new(
        dir.path().join("audit.log"),
        true,
    ));
    model.policy = rc_core::policy::Policy::for_user_profile(None);
    assert!(matches!(
        model.discover_mcp_server("craft"),
        CommandOutcome::Ok
    ));
    let run = run_live(
        &mut model,
        vec![
            vec![describe("wordcraft", "list_commands")],
            vec![call("wordcraft", "list_commands", serde_json::json!({}))],
        ],
    );
    let failures: Vec<String> = run
        .events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Tool(ToolNote::Failed { error, .. }) => Some(error.clone()),
            _ => None,
        })
        .collect();
    assert!(
        failures.iter().any(|error| error.contains("WordCraft")),
        "the app's own words reach the person: {failures:?}"
    );
    eprintln!(
        "live evidence: app-unavailable failure surfaced as {}",
        failures.join(" | ")
    );
}

#[test]
#[ignore = "opt-in: runs the real Craft gateway and the installed Craft apps"]
fn live_craft_keeps_a_workbook_open_across_messages() {
    if !enabled() {
        eprintln!("skipped: set RCOMMANDER_LIVE_CRAFT=1 to run the live Craft acceptance");
        return;
    }
    let Some(mut live) = LiveCraft::start(&["gridcraft"]) else {
        return;
    };
    let saved = live.output().join("session-workbook.xlsx");

    // Message 1: a model asks for a table; the person then looks at what is there.
    let first = run_live(
        &mut live.model,
        vec![
            vec![
                describe("gridcraft", "execute_command"),
                describe("gridcraft", "write_range"),
                describe("gridcraft", "read_range"),
                describe("gridcraft", "inspect_workbook"),
            ],
            vec![
                call(
                    "gridcraft",
                    "execute_command",
                    serde_json::json!({"command": "file.new"}),
                ),
                call(
                    "gridcraft",
                    "write_range",
                    serde_json::json!({
                        "range": "A1:B3",
                        "values": [["Item", "Qty"], ["Pens", 4], ["Paper", 7]],
                    }),
                ),
                call(
                    "gridcraft",
                    "read_range",
                    serde_json::json!({"range": "A1:B3"}),
                ),
            ],
            vec![call("gridcraft", "inspect_workbook", serde_json::json!({}))],
        ],
    );
    let read = ran_with(&first, "values");
    assert_eq!(
        read["values"],
        // The app answers numbers as numbers; a workbook cell does not keep an integer type.
        serde_json::json!([["Item", "Qty"], ["Pens", 4.0], ["Paper", 7.0]]),
        "the table really is in the open workbook"
    );
    assert_eq!(live.model.mcp_sessions().len(), 1, "one live session");
    // Keep working through the same session when clearing the chat would lose this workbook.
    assert_eq!(live.model.chat_clear(), CommandOutcome::Ok);
    assert!(matches!(
        live.model.close_top_dialog(),
        Some(crate::model::Dialog::McpSessionEnd(_))
    ));
    assert_eq!(live.model.mcp_sessions().len(), 1);

    // Message 2: the same document, without reopening it — the point of the session. Each message
    // is still its own decision, so the tools it uses are described again; what is *not* repeated is
    // the app starting up with an empty workbook.
    let second = run_live(
        &mut live.model,
        vec![
            vec![
                describe("gridcraft", "write_range"),
                describe("gridcraft", "read_range"),
            ],
            vec![
                call(
                    "gridcraft",
                    "write_range",
                    serde_json::json!({
                        "range": "C1:C3",
                        "values": [["Note"], ["blue"], ["white"]],
                    }),
                ),
                call(
                    "gridcraft",
                    "read_range",
                    serde_json::json!({"range": "A1:C3"}),
                ),
            ],
        ],
    );
    let read = ran_with(&second, "values");
    assert_eq!(
        read["values"][0][2],
        serde_json::json!("Note"),
        "the added column is in the same document: {read}"
    );
    assert_eq!(
        read["values"].as_array().map(Vec::len),
        Some(3),
        "all three rows are still there"
    );

    // Message 3: save once the work is finished — through the app's own dispatcher, whose command
    // list has to be read again in this message because a review authorizes one answer.
    let third = run_live(
        &mut live.model,
        vec![
            vec![
                describe("gridcraft", "execute_command"),
                describe("gridcraft", "list_commands"),
            ],
            vec![
                call("gridcraft", "list_commands", serde_json::json!({})),
                call(
                    "gridcraft",
                    "execute_command",
                    serde_json::json!({
                        "command": "file.save",
                        "params": {"path": saved.to_string_lossy()},
                    }),
                ),
            ],
        ],
    );
    assert!(
        saved.is_file(),
        "the save command wrote the workbook to {}",
        saved.display()
    );
    // Two descriptions, the command list, and the command: each is its own decision, in this
    // message — which is the cost the task-scoped grant in the plan is meant to remove.
    assert_eq!(third.questions.len(), 4, "{:?}", third.questions);

    // Independent of the app: GridCraft's own CLI reads the file back.
    let readback = std::process::Command::new(app_cli("gridcraft").unwrap_or_default())
        .arg("cat")
        .arg(&saved)
        .arg("--range")
        .arg("A1:C3")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).to_string())
        .unwrap_or_default();
    assert!(
        readback.contains("Pens") && readback.contains("blue"),
        "another program finds the saved table: {readback}"
    );
    eprintln!(
        "live evidence: three messages, one session, {} approvals, workbook {} bytes; read back: {}",
        first.questions.len() + second.questions.len() + third.questions.len(),
        std::fs::metadata(&saved)
            .map(|meta| meta.len())
            .unwrap_or(0),
        readback.trim().replace('\n', " | ")
    );
}
