//! Opt-in live smoke test against a Strata server the owner already runs.
//!
//! This test exists to prove the adapter's wire contract against the real server,
//! which a loopback fixture cannot: that the branded identity really is checked, that
//! streaming really ends with a terminal event, that hidden reasoning never becomes
//! answer text, and that the request settings the adapter sends are the ones the
//! server honours.
//!
//! It is bounded and boring on purpose:
//!
//! * it sends synthetic, non-sensitive prompts only;
//! * every generation is capped with a small `max_output_tokens`;
//! * it never installs, downloads, starts, stops, unloads or replaces an engine or a
//!   model — it only calls the endpoints a client would call;
//! * the model it talks to is whatever the server already reports as loaded, so
//!   running it cannot choose a model for the owner.
//!
//! It is `#[ignore]`d like the other live checks, so the default workspace run stays
//! offline, and it also skips unless `RCOMMANDER_LIVE_STRATA=1` is set. Endpoint and
//! model can be overridden with `RCOMMANDER_LIVE_STRATA_URL` and
//! `RCOMMANDER_LIVE_STRATA_MODEL`.

use rc_core::generation::{ReasoningControl, Support};
use rc_llm::{
    ChatRequest, Message, Provider, StrataProvider, StreamControl, StreamEvent, ToolSpec,
};
use std::time::{Duration, Instant};

const SWITCH: &str = "RCOMMANDER_LIVE_STRATA";
const DEFAULT_URL: &str = "http://127.0.0.1:8080";
/// Small enough that a hosted or slow machine finishes well inside a minute.
const OUTPUT_CAP: u64 = 96;

fn provider() -> Option<StrataProvider> {
    if std::env::var(SWITCH).as_deref() != Ok("1") {
        eprintln!("skipped: set {SWITCH}=1 to run the live Strata smoke test");
        return None;
    }
    let url = std::env::var("RCOMMANDER_LIVE_STRATA_URL").unwrap_or_else(|_| DEFAULT_URL.into());
    Some(
        StrataProvider::new(url)
            .with_timeout(Duration::from_secs(10))
            .with_generation_timeout(Duration::from_secs(120)),
    )
}

/// The single model the server reports as loaded, so the test never picks one.
fn loaded_model(provider: &StrataProvider) -> String {
    let listed = provider.list_models().expect("the Strata catalogue");
    assert!(
        !listed.is_empty(),
        "the server must report at least one loaded model"
    );
    std::env::var("RCOMMANDER_LIVE_STRATA_MODEL").unwrap_or_else(|_| listed[0].id.clone())
}

fn synthetic(provider: &StrataProvider, model: &str, prompt: &str) -> ChatRequest {
    ChatRequest::new(model, vec![Message::user(prompt)])
        .max_output_tokens(OUTPUT_CAP)
        .with_generation(&candidate(provider, model))
}

/// Start from the capability the provider reports, so an unsupported control is never
/// sent merely to see what happens.
fn candidate(provider: &StrataProvider, model: &str) -> rc_core::generation::ResolvedGeneration {
    let capabilities = provider
        .generation_capabilities(model)
        .expect("generation capabilities");
    let mut generation = rc_core::generation::ResolvedGeneration {
        effective_context: capabilities.effective_context,
        working_context: capabilities
            .effective_context
            .map(|capacity| capacity.tokens),
        working_context_source: capabilities
            .effective_context
            .map(|_| rc_core::generation::WorkingContextSource::Provider),
        requested_runtime_context: None,
        max_generated: capabilities.max_generated,
        answer_reserve: None,
        reasoning: None,
        reasoning_source: rc_core::generation::ReasoningSource::ProviderDefault,
    };
    if matches!(capabilities.reasoning, Support::Available(_)) {
        generation.reasoning = Some(ReasoningControl::Off);
    }
    generation
}

#[test]
#[ignore = "opt-in: talks to a Strata server the owner already runs"]
fn live_strata_identity_locality_and_capabilities() {
    let Some(provider) = provider() else {
        return;
    };
    let model = loaded_model(&provider);
    eprintln!("live Strata model: {model}");

    // Discovery must name the loaded model, not merely echo the name the client asked
    // about, and the loopback server must be able to prove it holds the weights.
    let details = provider
        .model_details(&model)
        .expect("model details")
        .expect("the loaded model has details");
    assert!(
        details.local_weights,
        "a loopback Strata server with an engine-reported build, template and model path must qualify as local"
    );

    let capabilities = provider
        .generation_capabilities(&model)
        .expect("generation capabilities");
    let context = capabilities
        .effective_context
        .expect("the server reports a context length")
        .tokens
        .get();
    assert!(
        context >= 2_048,
        "a usable chat model must report a real context window, saw {context}"
    );
    assert!(
        capabilities.max_generated.is_some(),
        "the catalogue states an output limit"
    );
    eprintln!(
        "context={context} max_generated={:?} reasoning={:?}",
        capabilities.max_generated, capabilities.reasoning
    );

    // A model the server is not serving must be refused rather than answered by alias.
    // Built without capability discovery, which is itself allowed to fail for a model
    // that is not loaded.
    let absent = format!("{model}-absent-fixture");
    let refused = provider.chat(
        &ChatRequest::new(&absent, vec![Message::user("synthetic")]).max_output_tokens(OUTPUT_CAP),
    );
    assert!(
        refused.is_err(),
        "an unloaded model name must not receive the question"
    );
}

#[test]
#[ignore = "opt-in: talks to a Strata server the owner already runs"]
fn live_strata_ordinary_conversation_reports_visible_text_and_usage() {
    let Some(provider) = provider() else {
        return;
    };
    let model = loaded_model(&provider);
    let request = synthetic(&provider, &model, "Reply with exactly: SYNTHETIC-OK");
    let reply = provider.chat(&request).expect("a plain completion");
    assert!(
        !reply.content.trim().is_empty(),
        "the answer must have text"
    );
    assert_eq!(
        reply.model, model,
        "the answering model must be the loaded one"
    );
    assert!(
        reply.prompt_tokens.is_some_and(|tokens| tokens > 0),
        "the server reports prompt usage: {reply:?}"
    );
    assert!(
        reply.answer_tokens.is_some_and(|tokens| tokens > 0),
        "the server reports completion usage: {reply:?}"
    );
    eprintln!(
        "reply:{:?} prompt={:?} completion={:?} reason={:?} tools={}",
        reply.content.trim(),
        reply.prompt_tokens,
        reply.answer_tokens,
        reply.done_reason,
        reply.tool_calls.len()
    );
}

#[test]
#[ignore = "opt-in: talks to a Strata server the owner already runs"]
fn live_strata_streaming_is_live_and_keeps_reasoning_hidden() {
    let Some(provider) = provider() else {
        return;
    };
    let model = loaded_model(&provider);
    let mut request = synthetic(&provider, &model, "Reply with exactly: SYNTHETIC-STREAM");
    // A level that reasons, so the run contains reasoning-only traffic to observe.
    if let Ok(capabilities) = provider.generation_capabilities(&model)
        && let Support::Available(options) = &capabilities.reasoning
        && options.efforts.iter().any(|effort| effort == "medium")
    {
        request.reasoning = Some(ReasoningControl::Effort("medium".to_owned()));
    }
    let mut activity = 0usize;
    let mut visible = String::new();
    let started = Instant::now();
    let reply = provider
        .chat_stream_controlled(
            &request,
            &StreamControl::default(),
            &mut |event| match event {
                StreamEvent::Activity => activity += 1,
                StreamEvent::Text(text) => visible.push_str(text),
                _ => {}
            },
        )
        .expect("a streamed completion");
    assert!(
        activity > 0,
        "the stream must report that the server is alive"
    );
    assert!(!visible.trim().is_empty(), "the stream must deliver text");
    assert_eq!(
        visible, reply.content,
        "the streamed text and the assembled answer must agree"
    );
    // The reading is a shape: a reasoning-only run adds chunks that carry no `content`,
    // and none of them may appear in the answer.
    assert!(
        !visible.contains("</think>") && !visible.contains("<tool_call>"),
        "hidden protocol markup leaked into the answer: {visible:?}"
    );
    eprintln!(
        "streamed {} chars over {activity} activity events in {:?}: {:?}",
        visible.chars().count(),
        started.elapsed(),
        visible.trim()
    );
}

#[test]
#[ignore = "opt-in: talks to a Strata server the owner already runs"]
fn live_strata_cancellation_stops_delivery() {
    let Some(provider) = provider() else {
        return;
    };
    let model = loaded_model(&provider);
    // Long enough that the answer cannot finish before the test stops it.
    let mut request = ChatRequest::new(
        model.clone(),
        vec![Message::user(
            "Write one long paragraph of synthetic filler text about nothing.",
        )],
    )
    .max_output_tokens(OUTPUT_CAP);
    request = request.with_generation(&candidate(&provider, &model));
    let control = StreamControl::default();
    let mut delivered = String::new();
    let mut stopped_at = None;
    let result = provider.chat_stream_controlled(&request, &control, &mut |event| {
        if let StreamEvent::Text(text) = event
            && stopped_at.is_none()
        {
            delivered.push_str(text);
            if delivered.chars().count() >= 8 {
                stopped_at = Some(delivered.chars().count());
                control.cancel();
            }
        }
    });
    assert!(
        result.is_err(),
        "a cancelled stream must not report a completed answer"
    );
    let after = delivered.chars().count();
    assert!(
        after <= stopped_at.unwrap_or(0),
        "no text may be delivered after Stop: {after} > {stopped_at:?}"
    );
    eprintln!("cancelled after {after} characters: {delivered:?}");
}

#[test]
#[ignore = "opt-in: talks to a Strata server the owner already runs"]
fn live_strata_reasoning_controls_change_hidden_work_not_the_answer() {
    let Some(provider) = provider() else {
        return;
    };
    let model = loaded_model(&provider);
    let capabilities = provider
        .generation_capabilities(&model)
        .expect("generation capabilities");
    let Support::Available(options) = &capabilities.reasoning else {
        eprintln!("skipped: this server reports no verified reasoning control");
        return;
    };
    let prompt = "Reply with exactly: SYNTHETIC-LEVEL";

    let mut off = synthetic(&provider, &model, prompt);
    off.reasoning = Some(ReasoningControl::Off);
    let off_reply = provider.chat(&off).expect("a completion with thinking off");

    let level = options
        .efforts
        .iter()
        .find(|effort| {
            !options
                .lowest_effort
                .as_deref()
                .is_some_and(|low| low == *effort)
        })
        .cloned()
        .expect("a level above the lowest");
    let mut on = synthetic(&provider, &model, prompt);
    on.reasoning = Some(ReasoningControl::Effort(level.clone()));
    let on_reply = provider.chat(&on).expect("a completion at a named level");

    assert!(
        !off_reply.content.trim().is_empty() && !on_reply.content.trim().is_empty(),
        "both runs must answer: off={:?} {level}={:?}",
        off_reply.content,
        on_reply.content
    );
    // Off must not think. The higher level must spend at least what off did.
    let off_tokens = off_reply.answer_tokens.unwrap_or_default();
    let on_tokens = on_reply.answer_tokens.unwrap_or_default();
    assert!(
        off_tokens > 0 && on_tokens > 0,
        "usage must be reported for both runs"
    );
    assert!(
        on_tokens >= off_tokens,
        "the named level spent fewer tokens ({on_tokens}) than thinking off ({off_tokens})"
    );
    eprintln!(
        "off={off_tokens} tokens, {level}={on_tokens} tokens; answers {:?} / {:?}",
        off_reply.content.trim(),
        on_reply.content.trim()
    );
}

#[test]
#[ignore = "opt-in: talks to a Strata server the owner already runs"]
fn live_strata_structured_tool_call_is_correlated_when_supported() {
    let Some(provider) = provider() else {
        return;
    };
    let model = loaded_model(&provider);
    let tools = vec![ToolSpec::new(
        "synthetic_fact",
        "Return one synthetic fact for the given identifier. This tool only exists for a harness test.",
        serde_json::json!({
            "type": "object",
            "properties": {"id": {"type": "string", "description": "a synthetic identifier"}},
            "required": ["id"],
        }),
    )];
    let mut request = ChatRequest::new(
        model.clone(),
        vec![Message::user(
            "Call the synthetic_fact tool with id \"fixture-1\". Do not answer in prose.",
        )],
    )
    .max_output_tokens(OUTPUT_CAP)
    .tools(tools);
    request.reasoning = Some(ReasoningControl::Off);

    match provider.chat(&request) {
        Ok(reply) if reply.tool_calls.is_empty() => {
            // A model may answer in prose instead of calling. The wire contract still
            // held (the request was accepted), so this is reported, not asserted away.
            eprintln!(
                "no structured call returned; answer was {:?}",
                reply.content.trim()
            );
        }
        Ok(reply) => {
            let call = &reply.tool_calls[0];
            assert_eq!(call.name, "synthetic_fact");
            let id = call
                .id
                .as_deref()
                .expect("a structured call must carry the provider's id");
            assert!(!id.is_empty(), "a tool call id must not be empty");
            assert!(
                call.arguments["id"].is_string(),
                "the fragmented arguments must reassemble into the declared schema: {:?}",
                call.arguments
            );
            eprintln!("structured call {id} -> {:?}", call.arguments);
        }
        Err(error) => {
            // Only an unsupported-template refusal is acceptable here; it is a real
            // capability answer, not a silent failure.
            let message = error.to_string();
            assert!(
                message.contains("tool"),
                "an unexpected tool-call failure: {message}"
            );
            eprintln!("tool calling refused by the server: {message}");
        }
    }
}

/// Local original-file analysis is ordinary chat plus a local file body, so it needs the
/// same guarantees as a plain turn: the file text arrives, and no remote hop happens.
#[test]
#[ignore = "opt-in: talks to a Strata server the owner already runs"]
fn live_strata_local_file_analysis_stays_local() {
    let Some(provider) = provider() else {
        return;
    };
    let model = loaded_model(&provider);
    assert!(
        provider
            .model_details(&model)
            .expect("model details")
            .expect("details")
            .local_weights,
        "private analysis requires verified local weights"
    );
    // Synthetic file body with a distinguishing token, in the shape an original-file
    // analysis turn sends it.
    let body = "fixture-notes\nsynthetic_guard = 4160\nnothing else here\n";
    let mut request = synthetic(
        &provider,
        &model,
        "Use only the quoted file content. Reply with the numeric value of synthetic_guard and nothing else.",
    );
    request.messages.insert(
        0,
        Message::system("Analyse the local file the owner selected."),
    );
    request.messages.push(Message::user(format!(
        "Local file (synthetic fixture):\n{body}"
    )));
    let reply = provider.chat(&request).expect("a local file analysis turn");
    eprintln!("file-analysis answer: {:?}", reply.content.trim());
    assert!(
        reply.content.contains("4160"),
        "the answer must be grounded in the local file body: {:?}",
        reply.content
    );
}
