//! One ordinary chat turn reports and fits the actual binding (CHAT.1, #86).
//!
//! The owner reported a coding question through an Ollama Cloud alias that stopped during reasoning
//! with a small-context message and no visible answer. Three separate facts were missing from that
//! turn: which binding answered, which window the request was assembled for, and which component or
//! stop reason ended it.
//!
//! These are recording-provider tests: loopback only, no paid call and no execution. They drive the same
//! workers the desktop does, once as a direct local model and once as a routed hosted alias, and
//! read the emitted diagnostics rather than inferring the window from a product name.

use super::super::*;
use super::settle;
use crate::model::Model;
use rc_core::config::Settings;
use rc_core::generation::{
    ContextCapacity, ContextSource, GenerationBinding, GenerationCapabilities,
    GenerationPreferences, GenerationTask, WorkingContextSource,
};
use rc_core::location::Location;
use rc_core::model_catalog::{
    Capability, ModelCatalog, ModelProfile, QuotaPeriod, QuotaWindow, RoutingPreference, TokenQuota,
};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_llm::{ChatReply, ChatRequest, LlmError, Model as LlmModel};
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct ReplyShape {
    content: String,
    reasoning: Option<String>,
    done_reason: String,
}

/// A provider and routed backend that records what it was actually asked to send.
///
/// The same value serves both paths, because the question is whether the *binding the owner chose*
/// is described honestly, not whether two test doubles agree.
struct WindowBackend {
    calls: Arc<Mutex<Vec<ChatRequest>>>,
    capabilities: GenerationCapabilities,
    local_weights: bool,
    tools: bool,
    reply: Mutex<ReplyShape>,
}

impl WindowBackend {
    fn new(capabilities: GenerationCapabilities) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            capabilities,
            local_weights: true,
            tools: false,
            reply: Mutex::new(ReplyShape {
                content: "Visible answer.".into(),
                reasoning: None,
                done_reason: "stop".into(),
            }),
        }
    }

    fn set_reply(&self, content: &str, reasoning: Option<&str>, done_reason: &str) {
        *self.reply.lock().unwrap() = ReplyShape {
            content: content.into(),
            reasoning: reasoning.map(str::to_string),
            done_reason: done_reason.into(),
        };
    }

    fn reply(&self, request: &ChatRequest) -> ChatReply {
        self.calls.lock().unwrap().push(request.clone());
        let shape = self.reply.lock().unwrap().clone();
        ChatReply {
            content: shape.content,
            model: request.model.clone(),
            done_reason: Some(shape.done_reason),
            prompt_tokens: Some(11),
            answer_tokens: Some(3),
            tool_calls: Vec::new(),
            reasoning: shape.reasoning,
        }
    }
}

impl std::fmt::Debug for WindowBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WindowBackend")
    }
}

impl rc_llm::Provider for WindowBackend {
    fn kind(&self) -> &'static str {
        "ollama"
    }
    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }
    fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
        Ok(Vec::new())
    }
    fn model_details(&self, _model: &str) -> Result<Option<rc_llm::ModelDetails>, LlmError> {
        Ok(Some(rc_llm::ModelDetails {
            capabilities: if self.tools {
                vec!["completion".into(), "tools".into()]
            } else {
                vec!["completion".into()]
            },
            local_weights: self.local_weights,
        }))
    }
    fn generation_capabilities(&self, _model: &str) -> Result<GenerationCapabilities, LlmError> {
        Ok(self.capabilities.clone())
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        Ok(self.reply(request))
    }
}

impl rc_runtime::Backend for WindowBackend {
    fn has_local_weights(&self, _resolved: &rc_core::providers::ResolvedModel) -> bool {
        self.local_weights
    }
    fn generation_capabilities(
        &self,
        _resolved: &rc_core::providers::ResolvedModel,
    ) -> Result<GenerationCapabilities, LlmError> {
        Ok(self.capabilities.clone())
    }
    fn chat(
        &self,
        _resolved: &rc_core::providers::ResolvedModel,
        request: &ChatRequest,
    ) -> Result<ChatReply, LlmError> {
        Ok(self.reply(request))
    }
}

fn reported(tokens: u64) -> GenerationCapabilities {
    GenerationCapabilities {
        effective_context: Some(ContextCapacity {
            tokens: NonZeroU64::new(tokens).unwrap(),
            source: ContextSource::ProviderReported,
        }),
        ..GenerationCapabilities::default()
    }
}

fn unknown_window() -> GenerationCapabilities {
    GenerationCapabilities::default()
}

/// A direct model — the legacy single-provider path — with nothing stated in a catalogue.
fn direct_fixture(
    capabilities: GenerationCapabilities,
) -> (tempfile::TempDir, Model, Arc<WindowBackend>) {
    let dir = tempfile::tempdir().unwrap();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(dir.path()),
        Location::local(dir.path()),
    );
    model.config_dir_override = Some(dir.path().to_path_buf());
    let backend = Arc::new(WindowBackend::new(capabilities));
    model.set_ai_provider(Some(backend.clone()));
    model.settings.agent.model = "tiny:1b".to_string();
    (dir, model, backend)
}

/// A routed catalogue with one connection and one chat route.
///
/// `context` is what the catalogue itself states for this binding, and `provider_context` is a
/// separately recorded provider measurement, so a test can tell a live report from an older one.
fn routed_fixture(
    kind: ProviderKind,
    local: bool,
    context: Option<u64>,
    provider_context: Option<u64>,
    capabilities: GenerationCapabilities,
    url: &str,
) -> (tempfile::TempDir, Model, Arc<WindowBackend>) {
    let dir = tempfile::tempdir().unwrap();
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
    let mut model = Model::boot(
        Settings::default(),
        Box::new(strings),
        Location::local(dir.path()),
        Location::local(dir.path()),
    );
    model.config_dir_override = Some(dir.path().to_path_buf());
    model.settings.agent.model = "tiny:1b".to_string();
    model.settings.agent.allow_remote_models = true;
    // The question is about the model's window, not about the panel's local evidence: a panel
    // selection would make the turn private and refuse the remote alias for the other, correct
    // reason. An ordinary typed question is the case under test.
    model.chat_session.context_free = true;
    model.settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection {
            id: "route".into(),
            kind,
            base_url: url.into(),
            startup: None,
            account: None,
            quota_group: None,
            account_group: None,
            enabled: true,
        }],
        quotas: vec![TokenQuota {
            id: "pool".into(),
            tokens: 40_000,
            period: QuotaPeriod::Hour,
            window: QuotaWindow::Rolling,
        }],
        models: vec![ModelProfile {
            id: "tiny".into(),
            connection_id: "route".into(),
            model_id: "tiny:1b".into(),
            enabled: true,
            local,
            locality_override: (!local).then_some(rc_core::locality::OwnerLocality::Remote),
            context_tokens: context,
            provider_context_tokens: provider_context,
            max_output_tokens: Some(1_024),
            capabilities: [Capability::Text, Capability::ToolCalling]
                .into_iter()
                .collect(),
            quota_ids: vec!["pool".into()],
            ..ModelProfile::default()
        }],
        routes: vec![RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["tiny".into()],
            ..RoutingPreference::default()
        }],
    };
    let backend = Arc::new(WindowBackend::new(capabilities));
    model.ai_backend = Some(backend.clone());
    (dir, model, backend)
}

fn calls(backend: &WindowBackend) -> usize {
    backend.calls.lock().unwrap().len()
}

fn request(backend: &WindowBackend, index: usize) -> ChatRequest {
    backend.calls.lock().unwrap()[index].clone()
}

fn binding(model: &Model) -> GenerationBinding {
    let resolved = rc_core::providers::resolve(&model.effective_catalogue(), "tiny")
        .expect("the fixture model");
    GenerationBinding::routed(&resolved)
}

/// A conversation long enough that a small window has to leave something out.
fn history(model: &mut Model, turns: usize) {
    for index in 0..turns {
        model.chat().push(
            Speaker::User,
            format!(
                "Older question {index}: keep the Quartz note. {}",
                "detail ".repeat(120)
            ),
        );
        model.chat().push(
            Speaker::Model,
            format!(
                "Quartz answer {index}: the decision is recorded. {}",
                "reply ".repeat(120)
            ),
        );
    }
}

fn sent_tokens(request: &ChatRequest) -> u64 {
    rc_runtime::chat_context::framed_prompt_tokens(&request.messages)
}

/// Send one ordinary message to a routed remote alias, confirming its disclosure review.
///
/// An ordinary question is local-only until the owner explicitly selects a remote model; the
/// review is the same gate the desktop shows. Nothing here bypasses it.
fn remote_send(model: &mut Model) -> CommandOutcome {
    model.chat_session.remote_model_selected = true;
    let outcome = model.chat_send();
    if model.chat_remote_review().is_some() {
        let confirm = model.chat_confirm_remote_review();
        assert_eq!(
            confirm,
            CommandOutcome::Ok,
            "the reviewed alias is reachable: {:?}",
            model.last_error
        );
    }
    outcome
}

#[test]
fn a_reported_window_fits_a_direct_chat_even_without_a_profile() {
    // A direct model that reports its window is evidence, not a missing setting. Before this, the
    // whole history was sent because no generation profile existed, and the provider decided what
    // to do with it.
    let (_dir, mut model, backend) = direct_fixture(reported(2_048));
    history(&mut model, 6);
    model.chat_session.input = "What is the Quartz decision?".into();

    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);

    assert_eq!(
        calls(&backend),
        1,
        "one request, no retry: {:?}",
        model.last_error
    );
    let context = model
        .chat_request_context()
        .expect("a known window is reported even with no profile");
    assert_eq!(context.share.window, 2_048);
    assert_eq!(context.source, WorkingContextSource::Provider);
    assert_eq!(context.shortfall, None);
    let sent = request(&backend, 0);
    assert!(
        sent.messages.len() < 6 * 2 + 2,
        "the projection left older history out instead of sending all twelve lines"
    );
    assert!(
        sent_tokens(&sent) + context.share.reserved_output <= 2_048,
        "the request fits the window it was assembled for"
    );
    assert_eq!(
        model.chat_session.lines.last().unwrap().text,
        "Visible answer.",
        "the visible answer is what the provider returned"
    );
}

#[test]
fn a_local_ollama_chat_asks_for_the_models_window_instead_of_4096() {
    // The owner's report: ordinary chat inherited Ollama's 4,096 default while the model supports
    // far more. The capabilities report the architecture and per-request control; the chat should
    // ask for its recommendation and use it for projection.
    let capabilities = GenerationCapabilities {
        architecture_context: Some(NonZeroU64::new(65_536).unwrap()),
        effective_context: Some(ContextCapacity {
            tokens: NonZeroU64::new(4_096).unwrap(),
            source: ContextSource::ProviderReported,
        }),
        runtime_context: rc_core::generation::Support::Available(
            NonZeroU64::new(4_096).unwrap()..=NonZeroU64::new(65_536).unwrap(),
        ),
        memory: rc_core::generation::ModelMemory {
            weights_bytes: Some(1024 * 1024 * 1024),
            kv_bytes_per_token: Some(64 * 1024),
        },
        ..GenerationCapabilities::default()
    };
    let (_dir, mut model, backend) = direct_fixture(capabilities);
    history(&mut model, 3);
    model.chat_session.input = "What is the Quartz decision?".into();

    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);

    assert_eq!(calls(&backend), 1, "one request: {:?}", model.last_error);
    let request = request(&backend, 0);
    assert_eq!(
        request.requested_runtime_context,
        NonZeroU64::new(65_536),
        "the chat asks the engine for the model's own window"
    );
    let context = model.chat_request_context().expect("a projected request");
    assert_eq!(context.share.window, 65_536);
    assert_ne!(context.share.window, 4_096);
}

#[test]
fn a_fresh_report_beats_an_older_recorded_provider_window() {
    // A recorded 4,096-token measurement from an earlier state must not cap a model that now
    // reports 8,192: the older number is evidence about a run that no longer exists.
    let (_dir, mut model, backend) = routed_fixture(
        ProviderKind::Ollama,
        true,
        None,
        Some(4_096),
        reported(8_192),
        "http://127.0.0.1:11434",
    );
    history(&mut model, 8);
    model.chat_session.input = "What is the Quartz decision?".into();

    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);

    assert_eq!(calls(&backend), 1, "one request: {:?}", model.last_error);
    let context = model.chat_request_context().expect("a projected request");
    assert_eq!(
        context.share.window, 8_192,
        "the live report is the window, not the older record"
    );
    assert_eq!(context.source, WorkingContextSource::Provider);
    assert_eq!(context.shortfall, None);
}

#[test]
fn a_hosted_alias_that_reports_no_window_asks_before_it_sends() {
    // The owner's reported case: an Ollama Cloud alias that reports no runner window. Nothing may
    // reach the provider until the owner chooses a working assumption, and the question must point
    // at this exact binding. The reviewed path is a real loopback exchange, so a request that was
    // sent is counted at the wire, not at a fake backend.
    let wire = super::ReviewedWire::start_for_model(std::time::Duration::ZERO, "tiny:1b");
    let (_dir, mut model, _backend) = routed_fixture(
        ProviderKind::OllamaCloud,
        false,
        None,
        None,
        unknown_window(),
        &wire.url,
    );
    let prompt = "Napíšu ti zadání a ty připravíš skript.";
    model.chat_session.input = prompt.into();

    assert_eq!(remote_send(&mut model), CommandOutcome::Ok);
    settle(&mut model);

    assert_eq!(
        wire.count(),
        0,
        "nothing is sent while the window is unknown"
    );
    let choice = model
        .chat_context_choice()
        .expect("an unknown window is a question for this binding")
        .clone();
    assert_eq!(choice.binding, binding(&model));
    assert_eq!(choice.task, GenerationTask::Chat);
    assert_eq!(choice.fallback, None, "a chat has no conservative stand-in");
    assert_eq!(model.last_error, None, "a question is not a failure");
    assert_eq!(
        model.chat_session.input, prompt,
        "the draft survives the question instead of being spent blind"
    );
}

#[test]
fn choosing_a_chat_window_saves_it_and_sends_the_preserved_message_once() {
    let wire = super::ReviewedWire::start_for_model(std::time::Duration::ZERO, "tiny:1b");
    let (_dir, mut model, _backend) = routed_fixture(
        ProviderKind::OllamaCloud,
        false,
        None,
        None,
        unknown_window(),
        &wire.url,
    );
    let prompt = "Napíšu ti zadání a ty připravíš skript.";
    model.chat_session.input = prompt.into();
    assert_eq!(remote_send(&mut model), CommandOutcome::Ok);
    settle(&mut model);
    assert_eq!(wire.count(), 0);

    assert_eq!(model.chat_choose_context(8_192), CommandOutcome::Ok);
    if model.chat_remote_review().is_some() {
        // The paused turn never sent, and its approval was not retained, so the disclosure is
        // confirmed once more before the resumed message leaves the machine.
        assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    }
    settle(&mut model);

    assert_eq!(wire.count(), 1, "the preserved message was sent once");
    let sent: serde_json::Value = serde_json::from_str(&wire.bodies()[0]).expect("a JSON request");
    let messages = sent["messages"].as_array().expect("a message list");
    assert_eq!(
        messages
            .last()
            .and_then(|message| message["content"].as_str()),
        Some(prompt),
        "the resumed request is the question that was paused"
    );
    assert_eq!(model.last_error, None);
    let saved = model
        .settings
        .agent
        .generation_profiles
        .get(&binding(&model), Some(GenerationTask::Chat))
        .expect("the choice is saved for the Chat task of this binding");
    assert_eq!(saved.working_context, NonZeroU64::new(8_192));
    assert!(
        model.chat_context_choice().is_none(),
        "the question is answered"
    );
    let context = model.chat_request_context().expect("a projected request");
    assert_eq!(context.share.window, 8_192);
    assert_eq!(context.source, WorkingContextSource::Owner);
}

#[test]
fn declining_a_chat_window_keeps_the_draft_and_sends_nothing() {
    let wire = super::ReviewedWire::start_for_model(std::time::Duration::ZERO, "tiny:1b");
    let (_dir, mut model, _backend) = routed_fixture(
        ProviderKind::OllamaCloud,
        false,
        None,
        None,
        unknown_window(),
        &wire.url,
    );
    let prompt = "Napíšu ti zadání a ty připravíš skript.";
    model.chat_session.input = prompt.into();
    assert_eq!(remote_send(&mut model), CommandOutcome::Ok);
    settle(&mut model);
    assert!(model.chat_context_choice().is_some());

    model.chat_decline_context();

    assert_eq!(wire.count(), 0, "Not now never means send unmetered");
    assert_eq!(model.chat_session.input, prompt);
    assert!(model.chat_context_choice().is_none());
    assert!(
        model
            .settings
            .agent
            .generation_profiles
            .get(&binding(&model), Some(GenerationTask::Chat))
            .is_none(),
        "declining is not a saved setting"
    );

    // The next send asks again rather than silently spending an unknown window.
    assert_eq!(remote_send(&mut model), CommandOutcome::Ok);
    settle(&mut model);
    assert_eq!(wire.count(), 0);
    assert!(model.chat_context_choice().is_some());
}

#[test]
fn an_explicit_chat_profile_is_the_window_on_a_hosted_alias() {
    let wire = super::ReviewedWire::start_for_model(std::time::Duration::ZERO, "tiny:1b");
    let (_dir, mut model, _backend) = routed_fixture(
        ProviderKind::OllamaCloud,
        false,
        None,
        None,
        reported(8_192),
        &wire.url,
    );
    model.settings.agent.generation_profiles.set(
        binding(&model),
        Some(GenerationTask::Chat),
        GenerationPreferences {
            working_context: NonZeroU64::new(4_096),
            max_generated: NonZeroU64::new(512),
            ..GenerationPreferences::default()
        },
    );
    history(&mut model, 5);
    model.chat_session.input = "What is the Quartz decision?".into();

    assert_eq!(remote_send(&mut model), CommandOutcome::Ok);
    settle(&mut model);

    assert_eq!(wire.count(), 1);
    let context = model.chat_request_context().expect("a projected request");
    assert_eq!(
        context.share.window, 4_096,
        "the owner's window wins over a larger live report"
    );
    assert_eq!(context.share.reserved_output, 512);
    assert_eq!(context.source, WorkingContextSource::Owner);
    let sent: serde_json::Value = serde_json::from_str(&wire.bodies()[0]).expect("a JSON request");
    let prompt_chars: usize = sent["messages"]
        .as_array()
        .expect("a message list")
        .iter()
        .filter_map(|message| message["content"].as_str())
        .map(|content| content.chars().count())
        .sum();
    assert!(
        (prompt_chars as u64) / 4 <= 4_096 - 512 + 32,
        "the reviewed request fits the window it was assembled for"
    );
    assert!(
        model
            .chat_session
            .lines
            .iter()
            .any(|line| line.speaker == Speaker::Model && line.text == "reviewed"),
        "the wire's answer is in the transcript"
    );
}

#[test]
fn a_reasoning_only_stop_names_its_limit_and_is_not_sent_twice() {
    // The reported shape: the provider spent the generation allowance on reasoning and returned no
    // visible text. One request happened; recovery must not replay it behind the owner's back.
    let (_dir, mut model, backend) = direct_fixture(reported(4_096));
    backend.set_reply("", Some("thinking through the request"), "length");
    let prompt = "Napíšu ti zadání a ty připravíš skript.";
    model.chat_session.input = prompt.into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    settle(&mut model);

    assert_eq!(
        calls(&backend),
        1,
        "a reasoning-only stop is not dispatched twice"
    );
    let expected = model.t("ai.chat.reasoning_limit");
    let error = model.last_error.clone().expect("a named stop");
    assert!(error.starts_with(&expected), "{error}");
    assert!(
        error.contains(&model.tf("ai.chat.stop_reason", &[("reason", "length")])),
        "the provider's own finish reason is named: {error}"
    );
    assert_eq!(
        model.chat_session.input, prompt,
        "the question is recoverable without the model's reasoning"
    );
    assert!(
        model
            .chat_session
            .lines
            .iter()
            .all(|line| !line.text.contains("thinking through the request")),
        "private reasoning is never shown as the answer"
    );
}

#[test]
fn a_reasoning_only_stop_without_a_limit_is_a_different_outcome() {
    let (_dir, mut model, backend) = direct_fixture(reported(4_096));
    backend.set_reply("", Some("thinking"), "stop");
    model.chat_session.input = "Answer briefly.".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);

    assert_eq!(calls(&backend), 1);
    let expected = model.t("ai.chat.no_visible_answer");
    assert!(
        model
            .last_error
            .as_deref()
            .is_some_and(|error| error.starts_with(&expected))
    );
}

#[test]
fn a_window_too_small_for_the_offered_tools_refuses_before_any_send() {
    // A known window that cannot hold the offered tools is a preflight refusal: no request, no
    // charge, and the owner gets the question back instead of a misleading provider error.
    let (_dir, mut model, backend) = direct_fixture(reported(600));
    model.chat_session.context_free = true;
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    let prompt = "Create Hello.ps1";
    model.chat_session.input = prompt.into();

    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);

    assert_eq!(calls(&backend), 0, "a refused turn is never sent");
    assert_eq!(model.chat_session.input, prompt);
    let context = model
        .chat_request_context()
        .expect("the refusal is measured");
    assert_eq!(
        context.shortfall,
        Some(rc_runtime::chat_context::WindowShortfall::ToolSchema)
    );
    assert_eq!(context.share.window, 600);
}

#[test]
fn a_chosen_million_token_window_gives_a_reasoning_model_room_to_reach_a_visible_answer() {
    // The reported case: DeepSeek through an Ollama Cloud alias, owner answers the unknown
    // window question with 1M, then a few turns later the model stopped with no visible answer.
    // The provider metadata says 1M context and advertises thinking with no per-request runtime
    // control; the old routed default output reserve was 1,024 tokens, which DeepSeek spent on
    // hidden reasoning (`done_reason = length`, empty content).
    let capabilities = GenerationCapabilities {
        architecture_context: Some(NonZeroU64::new(1_048_576).unwrap()),
        reasoning: rc_core::generation::Support::Available(rc_core::generation::ReasoningOptions {
            off: false,
            on: true,
            efforts: vec!["low".into(), "high".into(), "max".into()],
            lowest_effort: Some("low".into()),
            default: Some(rc_core::generation::ReasoningControl::Effort("high".into())),
            budget: None,
        }),
        ..GenerationCapabilities::default()
    };
    let (_dir, mut model, backend) = routed_fixture(
        ProviderKind::Ollama,
        true,
        None,
        None,
        capabilities.clone(),
        "http://127.0.0.1:11434",
    );
    model.settings.agent.model_catalog.models[0].max_output_tokens = None;
    model.chat_session.context_free = true;
    model.chat_session.input = "Napíšu ti zadání a ty připravíš skript.".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    assert!(
        model.chat_context_choice().is_some(),
        "the 1M answer is asked first"
    );
    assert_eq!(model.chat_choose_context(1_048_576), CommandOutcome::Ok);
    settle(&mut model);

    assert_eq!(
        calls(&backend),
        1,
        "one answer after choosing the window: {:?}",
        model.last_error
    );
    let sent = request(&backend, 0);
    let output = sent
        .max_output_tokens
        .expect("the request reserves an answer allowance");
    assert_eq!(
        output, 16_384,
        "a 1M window gives a thinking model a usable default reserve"
    );
    assert!(
        output > 1_024,
        "the old fixed reserve is too small for hidden reasoning"
    );
    let context = model.chat_request_context().expect("a projected request");
    assert_eq!(context.share.window, 1_048_576);
    assert_eq!(context.source, WorkingContextSource::Owner);
    assert_eq!(context.share.reserved_output, 16_384);
    assert_eq!(model.last_error, None);
}

#[test]
fn a_small_reasoning_window_keeps_at_least_a_quarter_for_the_prompt() {
    let capabilities = GenerationCapabilities {
        architecture_context: Some(NonZeroU64::new(1_048_576).unwrap()),
        reasoning: rc_core::generation::Support::Available(rc_core::generation::ReasoningOptions {
            off: false,
            on: true,
            efforts: vec!["high".into()],
            lowest_effort: Some("high".into()),
            default: Some(rc_core::generation::ReasoningControl::Effort("high".into())),
            budget: None,
        }),
        ..GenerationCapabilities::default()
    };
    let (_dir, mut model, backend) = routed_fixture(
        ProviderKind::Ollama,
        true,
        None,
        None,
        capabilities,
        "http://127.0.0.1:11434",
    );
    model.settings.agent.model_catalog.models[0].max_output_tokens = None;
    model.settings.agent.generation_profiles.set(
        binding(&model),
        Some(GenerationTask::Chat),
        GenerationPreferences {
            working_context: NonZeroU64::new(4_096),
            ..GenerationPreferences::default()
        },
    );
    model.chat_session.context_free = true;
    model.chat_session.input = "Short question".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    assert_eq!(calls(&backend), 1);
    let sent = request(&backend, 0);
    assert_eq!(
        sent.max_output_tokens,
        Some(1_024),
        "the default is scaled from the window so a 4K model still has room for its prompt"
    );
}

#[test]
fn a_reviewed_remote_reasoning_chat_scales_its_default_allowance_after_a_million_token_choice() {
    // The reviewed path deliberately skips provider discovery, so it cannot see live
    // generation capabilities. The catalogue's observed Reasoning capability and the chosen
    // 1M window must still give a thinking model enough default output room.
    let wire = super::ReviewedWire::start_for_model(std::time::Duration::ZERO, "tiny:1b");
    let (_dir, mut model, _backend) = routed_fixture(
        ProviderKind::OllamaCloud,
        false,
        None,
        None,
        unknown_window(),
        &wire.url,
    );
    model.settings.agent.model_catalog.models[0]
        .capabilities
        .insert(Capability::Reasoning);
    model.settings.agent.model_catalog.models[0].max_output_tokens = None;
    model.chat_session.input = "Napíšu ti zadání a ty připravíš skript.".into();
    assert_eq!(remote_send(&mut model), CommandOutcome::Ok);
    settle(&mut model);
    assert!(model.chat_context_choice().is_some());
    assert_eq!(wire.count(), 0);

    assert_eq!(model.chat_choose_context(1_048_576), CommandOutcome::Ok);
    if model.chat_remote_review().is_some() {
        assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    }
    settle(&mut model);

    assert_eq!(
        wire.count(),
        1,
        "one reviewed request: {:?}",
        model.last_error
    );
    let sent: serde_json::Value = serde_json::from_str(&wire.bodies()[0]).expect("JSON request");
    assert_eq!(
        sent["options"]["num_predict"], 16_384,
        "the reviewed reasoning request gets the scaled default, not 1,024"
    );
    let context = model.chat_request_context().expect("a projected request");
    assert_eq!(context.share.window, 1_048_576);
    assert_eq!(context.source, WorkingContextSource::Owner);
    assert_eq!(model.last_error, None);
}

#[test]
fn reviewed_deepseek_uses_checked_limits_without_spending_an_extra_request() {
    for (checked, owner, expected) in [
        (Some(32_768), None, 32_768),
        (Some(393_216), None, 393_216_u64),
        (Some(8_192), Some(12_000), 8_192),
        (Some(32_768), Some(512), 512),
        (None, None, 16_384),
    ] {
        let wire = super::ReviewedWire::with_reply(std::time::Duration::ZERO, |_, _| {
            concat!(
                "data: {\"model\":\"tiny:1b\",\"choices\":[{\"index\":0,",
                "\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            )
            .into()
        });
        let (_dir, mut model, _backend) = routed_fixture(
            ProviderKind::DeepSeek,
            false,
            None,
            Some(1_048_576),
            unknown_window(),
            &wire.url,
        );
        let entry = &mut model.settings.agent.model_catalog.models[0];
        entry.max_output_tokens = None;
        entry.probed = Some(rc_core::model_catalog::ProbedCapacity {
            effective_context: Some(131_072),
            max_generated: checked,
            ..Default::default()
        });
        if let Some(limit) = owner {
            model.settings.agent.generation_profiles.set(
                binding(&model),
                Some(GenerationTask::Chat),
                GenerationPreferences {
                    max_generated: NonZeroU64::new(limit),
                    ..GenerationPreferences::default()
                },
            );
        }
        model.chat_session.input = "Popiš mi funkce libc s příklady.".into();
        assert_eq!(remote_send(&mut model), CommandOutcome::Ok);
        settle(&mut model);
        assert_eq!(wire.count(), 1, "{:?}", model.last_error);
        let sent: serde_json::Value = serde_json::from_str(&wire.bodies()[0]).unwrap();
        let context = model.chat_request_context().unwrap();
        // The profile shares a 40k hourly pool. Reserve the prompt first.
        let available = 40_000 - context.share.instructions - context.share.active_turn;
        let expected = expected.min(available);
        assert_eq!(sent["max_tokens"], expected);
        assert_eq!(context.share.window, 131_072);
        assert_eq!(context.share.reserved_output, expected);
        assert_eq!(model.last_error, None);
    }
}

#[test]
fn official_deepseek_defaults_do_not_apply_to_custom_or_lookalike_hosts() {
    for url in [
        "https://api.deepseek.com",
        "https://api.deepseek.com:443/v1/",
        "https://api.deepseek.com/v1",
    ] {
        let binding = GenerationBinding::new(Some("route"), "deepseek", url, "flash").unwrap();
        assert_eq!(
            generation::deepseek_defaults(&binding),
            Some((1_048_576, 393_216))
        );
    }
    for url in [
        "http://api.deepseek.com",
        "https://api.deepseek.com.example.org",
        "https://example.org",
    ] {
        let binding = GenerationBinding::new(Some("route"), "deepseek", url, "flash").unwrap();
        assert_eq!(generation::deepseek_defaults(&binding), None);
    }
}

#[test]
fn remote_capacity_supersedes_stale_window_settings_without_mutating_local_profiles() {
    for (kind, local) in [
        (ProviderKind::OllamaCloud, false),
        (ProviderKind::Ollama, true),
    ] {
        let (_dir, mut model, _) = routed_fixture(
            kind,
            local,
            Some(4_096),
            Some(131_072),
            unknown_window(),
            "http://127.0.0.1:11434",
        );
        let selected = binding(&model);
        model.settings.agent.generation_profiles.set(
            selected.clone(),
            Some(GenerationTask::Chat),
            GenerationPreferences {
                working_context: NonZeroU64::new(2_048),
                runtime_context: NonZeroU64::new(2_048),
                max_generated: NonZeroU64::new(512),
                ..Default::default()
            },
        );
        let plan = generation::plan_for_binding(&model, selected.clone(), GenerationTask::Chat);
        assert_eq!(plan.requested_output(), Some(512));
        let window = plan.working_context_limit().unwrap().0;
        if local {
            assert_eq!(model.chat_provider_window(&selected), None);
            assert_eq!(window, 2_048);
        } else {
            assert_eq!(model.chat_provider_window(&selected), Some(131_072));
            assert_eq!(window, 131_072);
            let agent = &model.settings.agent;
            let catalog =
                rc_core::ai_configuration::effective_chat_catalogue(agent, &agent.model_catalog);
            assert_eq!(catalog.models[0].effective_context_tokens(), Some(131_072));
        }
        let stored = &model.settings.agent.model_catalog.models[0];
        assert_eq!(stored.context_tokens, Some(4_096));
    }
}

#[test]
fn reviewed_transfer_rechecks_the_live_history_before_one_wire_call() {
    let wire = super::ReviewedWire::start_for_model(std::time::Duration::ZERO, "tiny:1b");
    let (_dir, mut model, _) = routed_fixture(
        ProviderKind::OllamaCloud,
        false,
        Some(8192),
        Some(8192),
        reported(8192),
        &wire.url,
    );
    let prices = &mut model.settings.agent.model_catalog.models[0].prices;
    prices.input = Some(10);
    prices.output = Some(20);
    history(&mut model, 3);
    model.chat_session.remote_model_selected = true;
    model.chat_session.input = "Navážeme na původní rozhodnutí".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    let (stale, _) = model.chat_transfer_preview().unwrap();
    model.chat_session.lines[0].text.push_str(" oprava");
    assert!(matches!(
        model.chat_transfer_send(&stale),
        CommandOutcome::Failed(_)
    ));
    assert_eq!(wire.count(), 0);
    let (approved, _) = model.chat_transfer_preview().unwrap();
    assert_eq!(model.chat_transfer_send(&approved), CommandOutcome::Ok);
    settle(&mut model);
    assert_eq!(wire.count(), 1, "{:?}", model.last_error);
    let body = &wire.bodies()[0];
    assert!(body.contains("Older question 0") && body.contains("oprava"));
    assert!(body.contains("Older question 2"));
}
