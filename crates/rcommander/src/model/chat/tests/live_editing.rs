//! Opt-in live acceptance for **Edit with AI** against a real local engine (STAB.1).
//!
//! The owner's report is that ordinary analysis works while an edit run reports an exhausted context,
//! even on a model with a large window. Deterministic fixtures prove the pipeline's bookkeeping; they
//! cannot prove what a real engine does with a real project, which is what this module adds. It is
//! opt-in three times over and does nothing unless all of it is named:
//!
//! ```sh
//! RCOMMANDER_LIVE_EDIT=1 \
//! RCOMMANDER_LIVE_EDIT_MODEL=qwen3.8:latest \
//! cargo test --locked -p rcommander --lib live_edit -- --ignored --nocapture --test-threads=1
//! ```
//!
//! - `RCOMMANDER_LIVE_EDIT=1` is the authorization. Without it the test prints why it did nothing.
//! - `RCOMMANDER_LIVE_EDIT_MODEL` is the model. Nothing is chosen for the owner.
//! - `RCOMMANDER_LIVE_EDIT_URL` overrides the endpoint (default `http://127.0.0.1:11434`).
//! - `RCOMMANDER_LIVE_EDIT_LARGE_LINES` sets the large file's length (default 1,500).
//!
//! Everything stays on this machine: a loopback engine named by the owner, a temporary project, the
//! real `rc_llm::OllamaProvider`, and the application's own edit path. The files it writes are copies
//! inside the temporary directory; no owner file is touched, and no provider other than the named
//! loopback endpoint is contacted.
//!
//! **What a failure means here.** A refused request is reported with the application's own typed
//! reason instead of a panic, because that refusal *is* the owner's symptom and printing it is the
//! evidence. Assertions then cover what must hold when the run got that far: the analysis reached
//! every range, the review exists, the copies differ from the originals exactly as the model proposed,
//! the originals stay untouched until promotion, and promotion writes them.

use super::*;
use crate::model::{CommandOutcome, Dialog, Panel, Side};
use rc_core::generation::GenerationCapabilities;
use rc_llm::{ChatReply, ChatRequest, LlmError, ModelDetails, OllamaProvider, Provider};

/// What the owner authorized, or `None` with the reason already printed.
fn authorized() -> Option<(String, String)> {
    let gate = std::env::var("RCOMMANDER_LIVE_EDIT").unwrap_or_default();
    if gate.trim() != "1" {
        eprintln!(
            "live edit acceptance SKIPPED: set RCOMMANDER_LIVE_EDIT=1, RCOMMANDER_LIVE_EDIT_MODEL=<model> \
             (and optionally RCOMMANDER_LIVE_EDIT_URL) to run it"
        );
        return None;
    }
    let model = std::env::var("RCOMMANDER_LIVE_EDIT_MODEL")
        .unwrap_or_default()
        .trim()
        .to_string();
    if model.is_empty() {
        eprintln!(
            "live edit acceptance SKIPPED: RCOMMANDER_LIVE_EDIT=1 is set but RCOMMANDER_LIVE_EDIT_MODEL \
             names no model"
        );
        return None;
    }
    let url = std::env::var("RCOMMANDER_LIVE_EDIT_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:11434".to_string());
    Some((url.trim().to_string(), model))
}

/// One provider call as the diagnostics read it: what the application asked for, and what came back.
#[derive(Clone, Debug, Default)]
struct Call {
    runtime_context: Option<u64>,
    max_output: Option<u64>,
    prompt_bytes: usize,
    done_reason: Option<String>,
    answer_tokens: Option<u64>,
    error: Option<String>,
}

/// A provider that records what the application asked for and refuses nothing on its own.
///
/// It is the real adapter: the log exists so the evidence can say what the application requested of a
/// real engine (a runtime context, an output cap, a prompt size) and what the engine answered — which
/// is the difference between "the model said no" and "the application sent something the runner could
/// not hold".
#[derive(Debug)]
struct CountedProvider {
    inner: OllamaProvider,
    log: std::sync::Arc<std::sync::Mutex<Vec<Call>>>,
}

impl Provider for CountedProvider {
    fn kind(&self) -> &'static str {
        self.inner.kind()
    }
    fn base_url(&self) -> &str {
        self.inner.base_url()
    }
    fn legacy_analysis_hint(&self) -> bool {
        self.inner.legacy_analysis_hint()
    }
    fn list_models(&self) -> Result<Vec<rc_llm::Model>, LlmError> {
        self.inner.list_models()
    }
    fn model_details(&self, model: &str) -> Result<Option<ModelDetails>, LlmError> {
        self.inner.model_details(model)
    }
    fn generation_capabilities(&self, model: &str) -> Result<GenerationCapabilities, LlmError> {
        self.inner.generation_capabilities(model)
    }
    fn model_context_tokens(&self, model: &str) -> Result<Option<u64>, LlmError> {
        self.inner.model_context_tokens(model)
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        let recorded = Call {
            runtime_context: request.requested_runtime_context.map(|tokens| tokens.get()),
            max_output: request.max_output_tokens,
            prompt_bytes: request
                .messages
                .iter()
                .map(|message| message.content.len())
                .sum(),
            ..Call::default()
        };
        let outcome = self.inner.chat(request);
        let mut record = recorded;
        match &outcome {
            Ok(reply) => {
                record.done_reason = reply.done_reason.clone();
                record.answer_tokens = reply.answer_tokens;
            }
            Err(error) => record.error = Some(error.to_string()),
        }
        self.log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(record);
        outcome
    }
}

/// One line that says what the engine was asked and how it answered.
fn describe_calls(calls: &[Call]) -> String {
    if calls.is_empty() {
        return "no provider call".to_string();
    }
    let contexts: std::collections::BTreeSet<Option<u64>> =
        calls.iter().map(|call| call.runtime_context).collect();
    let outputs: std::collections::BTreeSet<Option<u64>> =
        calls.iter().map(|call| call.max_output).collect();
    let mut reasons: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for call in calls {
        let reason = match (&call.done_reason, &call.error) {
            (_, Some(error)) => format!("error: {error}"),
            (Some(reason), None) => reason.clone(),
            (None, None) => "reported nothing".to_string(),
        };
        *reasons.entry(reason).or_default() += 1;
    }
    let mut prompt: Vec<usize> = calls.iter().map(|call| call.prompt_bytes).collect();
    prompt.sort_unstable();
    let reasons = reasons
        .iter()
        .map(|(reason, count)| format!("{count}× {reason}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{} call(s); runtime context requested {:?}; output cap {:?}; prompt bytes {}…{}; stops: {reasons}",
        calls.len(),
        contexts,
        outputs,
        prompt.first().copied().unwrap_or(0),
        prompt.last().copied().unwrap_or(0),
    )
}

/// Wait for the worker, but for as long as a real engine needs rather than a fixture's budget.
///
/// The deadline is the bound: a real 27B model loading and reading a few thousand lines is slow, and
/// a wait that expires early would report "still streaming" as if it were a defect.
fn settle_live(model: &mut Model, budget: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + budget;
    while std::time::Instant::now() < deadline && model.chat_is_running() {
        model.poll_chat();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    model.poll_chat();
    !model.chat_is_running()
}

/// One file body with a line to change and plenty of lines to leave alone.
fn file_body(marker_old: &str, untouched: usize) -> String {
    let mut body = format!("set mode={marker_old}\n");
    for index in 0..untouched {
        body.push_str(&format!("row {index}: value {index}\n"));
    }
    body
}

#[test]
#[ignore = "live: contacts the owner's loopback engine; authorized only by RCOMMANDER_LIVE_EDIT=1"]
fn live_edit_small_and_large_files_are_reviewed_before_promotion() {
    let Some((url, model_name)) = authorized() else {
        return;
    };
    let large_lines = std::env::var("RCOMMANDER_LIVE_EDIT_LARGE_LINES")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(1_500);

    let (root, mut model, _seen) = chat_model(Vec::new(), None);
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let small = file_body("old", 3);
    let large = file_body("old", large_lines);
    let small_path = project.join("small.txt");
    let large_path = project.join("large.txt");
    std::fs::write(&small_path, &small).unwrap();
    std::fs::write(&large_path, &large).unwrap();

    model.settings.agent.model = model_name.clone();
    model.left = Panel::new(Location::local(root.path()), &model.settings);
    model.left.selection.toggle("project");
    model.focus = Side::Left;
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    model.set_ai_provider(Some(std::sync::Arc::new(CountedProvider {
        inner: OllamaProvider::new(url.clone()).with_timeout(std::time::Duration::from_secs(600)),
        log: calls.clone(),
    })));
    // A working context makes the run representative of an owner whose profile states one. Left
    // unset, the run is the honest "nothing states a window" case, which falls back to the analysis
    // fallback and reads in very small ranges — the call log says which of the two happened.
    if let Some(context) = std::env::var("RCOMMANDER_LIVE_EDIT_WORKING_CONTEXT")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|tokens| *tokens > 0)
    {
        let output = std::env::var("RCOMMANDER_LIVE_EDIT_MAX_GENERATED")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|tokens| *tokens > 0);
        for binding in model.chat_generation_bindings() {
            model.settings.agent.generation_profiles.set(
                binding,
                None,
                rc_core::generation::GenerationPreferences {
                    working_context: std::num::NonZeroU64::new(context),
                    max_generated: output.and_then(std::num::NonZeroU64::new),
                    ..Default::default()
                },
            );
        }
        let bindings = model.chat_generation_bindings();
        for binding in &bindings {
            eprintln!(
                "live edit configuration: profile set for {}/{} at {}",
                binding.provider(),
                binding.name(),
                binding.endpoint()
            );
        }
        eprintln!(
            "live edit configuration: working context {context} tokens, output cap {:?}, {} binding(s)",
            output,
            bindings.len()
        );
    }
    assert_eq!(
        model.process_with_agent(),
        CommandOutcome::Ok,
        "the workspace is prepared: {:?}",
        model.last_error
    );
    model.chat().input =
        "Change the line that reads `set mode=old` so it reads `set mode=new`. Change nothing else."
            .into();
    let started = std::time::Instant::now();
    assert_eq!(
        model.chat_send_workspace_edits(Some(Side::Right)),
        CommandOutcome::Ok,
        "the edit run starts: {:?}",
        model.last_error
    );
    let budget = std::env::var("RCOMMANDER_LIVE_EDIT_BUDGET_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(1_800);
    let finished = settle_live(&mut model, std::time::Duration::from_secs(budget));
    let elapsed = started.elapsed();

    // The application's own words for what happened, in the order a person would read them.
    let answer: String = model
        .chat_session
        .lines
        .last()
        .map(|line| line.text.clone())
        .unwrap_or_default();
    let refusal = model.last_error.clone().unwrap_or_default();
    let usage = model.chat_usage().map(|usage| {
        format!(
            "{} input tokens, {} output tokens{}",
            usage.input,
            usage
                .output
                .map(|output| output.to_string())
                .unwrap_or_else(|| "no".to_string()),
            if usage.input_estimated || usage.output_estimated {
                " (some estimated)"
            } else {
                ""
            }
        )
    });
    eprintln!(
        "live edit evidence: model {model_name} at {url}; files {} B and {} B ({large_lines} untouched \
         lines); {} provider calls; {:.1}s; {}; finished={finished}",
        small.len(),
        large.len(),
        calls.lock().map(|log| log.len()).unwrap_or(0),
        elapsed.as_secs_f32(),
        usage.unwrap_or_else(|| "no usage reported".to_string()),
    );
    if let Ok(log) = calls.lock() {
        eprintln!("live edit calls: {}", describe_calls(&log));
    }
    if !refusal.is_empty() {
        eprintln!("live edit refusal: {refusal}");
    }
    if !answer.is_empty() {
        let head: String = answer.chars().take(400).collect();
        eprintln!("live edit answer: {head}");
    }
    // What the engine actually allocated, read back from the runner: the request asked for a
    // window, and a figure that never reached the runtime would be a promise the run did not keep.
    if let Some(provider) = model.ai_provider()
        && let Ok(allocated) = provider.model_context_tokens(&model_name)
    {
        eprintln!("live edit allocation: the runner reports {allocated:?} tokens allocated");
    }
    if let Some(context) = model.chat_analysis_context()
        && let Some(advice) = &context.recommendation
    {
        let reasons: Vec<&str> = advice.reasons.iter().map(|reason| reason.code()).collect();
        eprintln!(
            "live edit recommendation: {} tokens ({:?}); reasons {:?}; estimated {} bytes, \
             available {:?} bytes, model {} B/token",
            advice.tokens,
            advice.basis,
            reasons,
            advice
                .estimated_bytes
                .map(|bytes| bytes.to_string())
                .unwrap_or_else(|| "unknown".into()),
            advice.available_bytes,
            advice
                .kv_bytes_per_token
                .map(|bytes| bytes.to_string())
                .unwrap_or_else(|| "unknown".into()),
        );
    }
    if let Some(budget) = model.chat_analysis_budget() {
        eprintln!(
            "live edit budget: window {} tokens, output cap {} tokens, range {} B, overlap {} B, \
             report {} characters",
            budget.context,
            budget.output_cap,
            budget.range_bytes,
            budget.overlap_bytes,
            budget.report_characters,
        );
    }
    if let Some(coverage) = model.chat_analysis_coverage() {
        eprintln!(
            "live edit progress: {} of {} unit(s) read, {} of {} bytes, {} of {} source(s) complete",
            coverage.covered_units,
            coverage.total_units,
            coverage.covered_bytes,
            coverage.total_bytes,
            coverage.complete_sources,
            coverage.sources,
        );
    }
    assert!(
        finished,
        "the run has to finish within its {budget}s budget; it was still working{}{}",
        if refusal.is_empty() {
            ""
        } else {
            "; reported: "
        },
        refusal
    );

    // Coverage first: an edit is only allowed on a range that was actually read. A failure here is
    // the honest form of "the engine could not get through the file", not a broken proposal.
    let coverage = model.chat_analysis_coverage();
    match coverage {
        Some(coverage) => assert!(
            coverage.complete,
            "every range must be read before an edit is proposed: {coverage:?}{}",
            refusal_more(&refusal)
        ),
        None => panic!(
            "an edit run keeps a coverage record{}",
            refusal_more(&refusal)
        ),
    }

    // The review is the decision point, and it must exist whether or not the model proposed changes.
    let outcome = model.chat_review_workspace_edits();
    if !matches!(outcome, CommandOutcome::Ok) {
        eprintln!(
            "live edit evidence: no edit review was offered ({outcome:?}); the engine proposed nothing \
             usable. This is a real result about this engine, recorded rather than asserted away."
        );
        return;
    }
    let Some(Dialog::WorkspaceReview(dialog)) = model.dialogs.pop() else {
        panic!("the edit review is a review dialog");
    };
    assert_eq!(
        dialog.review.kind,
        crate::model::workspacereview::ReviewKind::Edits,
        "the review says which decision it is"
    );
    // Applying the review writes the copies only; the originals are the owner's until promotion.
    assert_eq!(
        model.apply_workspace_review(&dialog.review),
        CommandOutcome::Ok
    );
    assert_eq!(
        std::fs::read_to_string(&small_path).unwrap(),
        small,
        "an approved edit changes a copy, never the original"
    );
    assert_eq!(
        std::fs::read_to_string(&large_path).unwrap(),
        large,
        "the large original is untouched too"
    );
    let workspace = model.workspace().unwrap().clone();
    let edited: Vec<(String, String)> = workspace
        .files
        .iter()
        .map(|file| {
            let copy = std::fs::read_to_string(&file.copy).unwrap_or_default();
            let original = std::fs::read_to_string(&file.original).unwrap_or_default();
            (original, copy)
        })
        .collect();
    assert!(
        edited.iter().any(|(original, copy)| original != copy),
        "an approved edit leaves at least one copy different from its original"
    );
    for (original, copy) in &edited {
        if original != copy {
            // The instruction named one line; a real engine that rewrote the rest is a real finding,
            // not something to assert away, so the difference is reported before it is judged.
            eprintln!(
                "live edit evidence: a copy differs ({} B → {} B)",
                original.len(),
                copy.len()
            );
        }
    }
    // Promotion is a separate decision and it is what reaches the owner's files.
    let promotion = model.review_workspace();
    assert_eq!(model.apply_workspace_review(&promotion), CommandOutcome::Ok);
    let promoted_small = std::fs::read_to_string(&small_path).unwrap();
    let promoted_large = std::fs::read_to_string(&large_path).unwrap();
    assert_eq!(
        promoted_small,
        small.replace("set mode=old", "set mode=new"),
        "promotion writes what the model proposed for the small file"
    );
    assert_eq!(
        promoted_large,
        large.replace("set mode=old", "set mode=new"),
        "promotion writes what the model proposed for the large file"
    );
    eprintln!(
        "live edit evidence: promoted {} file(s); small file {} B, large file {} B",
        edited.len(),
        promoted_small.len(),
        promoted_large.len()
    );
}

/// The refusal, appended to an assertion message when there is one.
fn refusal_more(refusal: &str) -> String {
    if refusal.is_empty() {
        String::new()
    } else {
        format!(" — the application reported: {refusal}")
    }
}
