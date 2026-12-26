//! Language-model providers (Phase 16.2).
//!
//! The provider is *not* an MCP server: MCP supplies tools, a provider supplies conversation.
//! This crate therefore only knows how to ask a model something and how to list what is
//! available — nothing here can touch the file system.
//!
//! Ollama comes first because it needs no account, no key and no network beyond the loopback
//! interface, which also makes it the provider the tests use. OpenAI-compatible endpoints share
//! the request shape, so they slot in behind the same trait.

pub use http::StreamControl;
pub use rc_network::http;

mod deepseek;
mod live_acceptance;
mod llama_cpp;
pub mod localmaxxer;
mod ollama_cloud;
mod ollama_generation;
mod openai_chat;
pub mod openai_compatible;
mod strata;
pub use deepseek::{Balance, BalanceLine, DeepSeekProvider};
pub use llama_cpp::LlamaCppProvider;
pub use localmaxxer::{LocalMaxxerProvider, PROTOCOL as LOCALMAXXER_PROTOCOL};
pub use ollama_cloud::{Balance as CloudBalance, Usage as CloudUsage};
pub use openai_compatible::OpenAiCompatibleProvider;
pub use strata::StrataProvider;
#[cfg(test)]
mod strata_tests;

use rc_core::generation::{
    ContextCapacity, ContextSource, GenerationCapabilities, ReasoningControl, ResolvedGeneration,
};
use rc_core::providers::ProviderKind;
use rc_network::egress::{EgressResponse, InferenceAccess, LogicalDestination};
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Timeout for one request; a local model can be slow to start, a hung one must not hang us.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// Untrusted provider error evidence, not an instruction or an authorization.
/// A 429 can mean quota exhaustion or transient rate limiting; not all 429s
/// have a known reset. Numeric Retry-After is a delay, not a wall-clock time.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderNotice {
    pub status: u16,
    pub retry_after_seconds: Option<u64>,
    message: String,
}

impl ProviderNotice {
    /// Build evidence from one failed answer.
    ///
    /// `body` is untrusted: it is bounded, and only the `error` field (or a `message` inside it) is
    /// kept as text. Nothing here interprets it, and a caller must not either; a numeric
    /// `Retry-After` is a delay relative to receipt, not a wall-clock time.
    pub fn new(status: u16, retry_after_seconds: Option<u64>, body: &str) -> Self {
        let mut end = body.len().min(8192);
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        let sample = &body[..end];
        let json = serde_json::from_str::<serde_json::Value>(sample).ok();
        let message = json
            .as_ref()
            .and_then(|value| {
                value.get("error").and_then(|error| {
                    error
                        .as_str()
                        .or_else(|| error.get("message").and_then(|m| m.as_str()))
                })
            })
            .unwrap_or(sample);
        Self {
            status,
            retry_after_seconds,
            message: message.to_owned(),
        }
    }

    pub fn is_rate_limited(&self) -> bool {
        self.status == 429
    }

    /// Only a trusted consumer may interpret this bounded, untrusted text.
    pub fn provider_message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Debug for ProviderNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderNotice")
            .field("status", &self.status)
            .field("retry_after_seconds", &self.retry_after_seconds)
            .field("message", &"[UNTRUSTED PROVIDER TEXT OMITTED]")
            .finish()
    }
}

/// A failure of either the transport or the provider's protocol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LlmError {
    pub message: String,
    pub notice: Option<ProviderNotice>,
    pub transport: Option<http::HttpErrorKind>,
}

impl LlmError {
    pub fn new(message: impl Into<String>) -> Self {
        LlmError {
            message: message.into(),
            notice: None,
            transport: None,
        }
    }

    fn from_http(error: http::HttpError) -> Self {
        Self {
            message: error.to_string(),
            transport: Some(error.kind),
            notice: error.notice.map(|notice| {
                ProviderNotice::new(
                    notice.status,
                    notice.retry_after_seconds,
                    notice.body_sample(),
                )
            }),
        }
    }

    fn from_response(response: http::Response, path: &str) -> Self {
        Self {
            message: format!("the server answered {} for {path}", response.status),
            transport: None,
            notice: Some(ProviderNotice::new(
                response.status,
                response.retry_after_seconds,
                &response.body,
            )),
        }
    }
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LlmError {}

/// One model a provider offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    /// Identifier used in requests (`qwen2.5-coder:7b`).
    pub id: String,
    /// Size on disk in bytes, when the provider reports it.
    pub size: Option<u64>,
    /// The artifact's own revision digest, when the provider reports one.
    ///
    /// This is what makes "is this the same model I measured?" answerable: an update that changes the
    /// artifact changes this, and evidence recorded against the old digest must not be presented as
    /// evidence about the new one.
    pub digest: Option<String>,
    /// Parameter count as text (`7B`), when known.
    pub parameters: Option<String>,
    /// What the model can do (`completion`, `tools`, `vision`, `thinking`).
    pub capabilities: Vec<String>,
    /// Effective context reported by the provider's listing for this exact model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<NonZeroU64>,
}

/// Advertised capabilities and evidence that the model has local weights.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelDetails {
    pub capabilities: Vec<String>,
    pub local_weights: bool,
}

impl Model {
    /// True when the model can call tools, which the agent panel needs.
    pub fn supports_tools(&self) -> bool {
        self.capabilities
            .iter()
            .any(|capability| capability == "tools")
    }

    /// `name (7B, tools)` — one line for a picker.
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(parameters) = &self.parameters {
            parts.push(parameters.clone());
        }
        if let Some(size) = self.size
            && size > 0
        {
            parts.push(format_size(size));
        }
        if !self.capabilities.is_empty() {
            parts.push(self.capabilities.join("/"));
        }
        if parts.is_empty() {
            self.id.clone()
        } else {
            format!("{}  ({})", self.id, parts.join(", "))
        }
    }
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Who said what.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    /// The answer of a tool the model called. It is data: the conversation carries it so the model
    /// can continue, and nothing here makes it an instruction.
    Tool,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}

/// One message of a conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    fn new(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            content: text.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn system(text: impl Into<String>) -> Self {
        Self::new(Role::System, text)
    }

    pub fn user(text: impl Into<String>) -> Self {
        Self::new(Role::User, text)
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self::new(Role::Assistant, text)
    }

    /// A tool result. The text is data the model may read; it grants nothing.
    pub fn tool(text: impl Into<String>) -> Self {
        Self::new(Role::Tool, text)
    }

    pub fn with_tool_calls(mut self, calls: Vec<ToolCall>) -> Self {
        self.tool_calls = calls;
        self
    }

    pub fn for_tool_call(mut self, call: &ToolCall) -> Self {
        self.tool_call_id.clone_from(&call.id);
        self
    }
}

/// One tool the model may ask us to run, in the shape a provider expects.
///
/// The schema comes from the tool catalogue; nothing here decides whether the tool may run. A
/// model naming a tool is a *request*, and the broker in the caller decides what happens to it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments, passed through unchanged.
    pub parameters: serde_json::Value,
}

impl ToolSpec {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: serde_json::Value,
    ) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: description.into(),
            parameters,
        }
    }
}

/// A tool call the model proposed. Untrusted: it names a tool and supplies arguments.
///
/// Nothing in this type implies permission: an argument can say `"recursive": true` and it means
/// only that the model asked for it. The caller validates, authorizes and audits before running
/// anything.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    /// Arguments as JSON. A provider that sends them as a string has them parsed here, and text
    /// that is not JSON is kept as a string rather than silently dropped.
    pub arguments: serde_json::Value,
}

impl ToolCall {
    pub fn new(name: impl Into<String>, arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            id: None,
            name: name.into(),
            arguments,
        }
    }

    /// The argument map, when the call has one.
    pub fn arguments_object(&self) -> Option<&serde_json::Map<String, serde_json::Value>> {
        self.arguments.as_object()
    }
}

/// What to ask the model.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    /// Ask for a lower temperature for code work, higher for prose.
    pub temperature: Option<f32>,
    /// Requested generation ceiling; None preserves legacy unbudgeted chat.
    pub max_output_tokens: Option<u64>,
    /// Native provider thinking preference. None keeps the model's normal
    /// behavior; false requests no thinking (or the lowest supported level).
    pub think: Option<bool>,
    /// Resolved provider-neutral setting, validated against capability evidence.
    pub reasoning: Option<ReasoningControl>,
    pub requested_runtime_context: Option<NonZeroU64>,
    /// Tools the model may ask for. Empty keeps the request exactly as it was before tools.
    pub tools: Vec<ToolSpec>,
}

impl ChatRequest {
    pub fn new(model: impl Into<String>, messages: Vec<Message>) -> ChatRequest {
        ChatRequest {
            model: model.into(),
            messages,
            temperature: None,
            max_output_tokens: None,
            think: None,
            reasoning: None,
            requested_runtime_context: None,
            tools: Vec::new(),
        }
    }

    /// Offer the model a tool catalogue.
    pub fn tools(mut self, tools: Vec<ToolSpec>) -> Self {
        self.tools = tools;
        self
    }

    pub fn max_output_tokens(mut self, value: u64) -> Self {
        self.max_output_tokens = Some(value);
        self
    }

    pub fn think(mut self, value: bool) -> Self {
        self.think = Some(value);
        self
    }

    pub fn with_generation(mut self, generation: &ResolvedGeneration) -> Self {
        self.max_output_tokens = [
            self.max_output_tokens,
            generation.max_generated.map(NonZeroU64::get),
        ]
        .into_iter()
        .flatten()
        .min();
        self.reasoning.clone_from(&generation.reasoning);
        self.requested_runtime_context = generation.requested_runtime_context;
        self.think = None;
        self
    }

    pub fn temperature(mut self, value: f32) -> Self {
        self.temperature = Some(value);
        self
    }
}

/// What the model answered.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatReply {
    pub content: String,
    /// Answering model. Ollama leaves this empty when no identity was reported.
    pub model: String,
    /// Why generation stopped (`stop`, `length`, …), when the provider says.
    pub done_reason: Option<String>,
    /// Tokens the provider counted, when it reports them.
    pub prompt_tokens: Option<u64>,
    pub answer_tokens: Option<u64>,
    /// Tool calls the model proposed, in the order it proposed them.
    ///
    /// A reply carrying tool calls is not an answer yet: the caller still has to decide what runs.
    pub tool_calls: Vec<ToolCall>,
    /// A separate reasoning field the *provider* sent, when it sent one.
    ///
    /// This is never derived, guessed or reconstructed: it is filled only from a distinct
    /// reasoning field on the wire. `None` means the provider supplied none, which is not
    /// the same as "the model did not think".
    pub reasoning: Option<String>,
}

impl ChatReply {
    /// True when the model asked for a tool instead of answering.
    pub fn wants_tools(&self) -> bool {
        !self.tool_calls.is_empty()
    }
}

/// What a streaming answer reports while it happens.
///
/// The distinction between "silence" and "activity" is the whole point: a cold model can take a
/// minute to load and produces no text at all, so the caller needs to know that something is
/// happening without being told there is an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamEvent<'a> {
    /// The server said something, even if it was not text yet (a keep-alive, a metadata line).
    Activity,
    /// A piece of the answer.
    Text(&'a str),
    /// A piece of a separate reasoning field the provider supplied.
    ///
    /// Emitted only when the provider sends reasoning as its own field or event; an
    /// inline reasoning trace inside the answer is not this, and nothing here derives one.
    Reasoning(&'a str),
    /// How long the model needed before the first token, as the server reported it.
    LoadDuration(Duration),
    Metrics(GenerationMetrics),
}

/// Native measurements for one model call, when the provider supplies them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GenerationMetrics {
    pub prompt_duration: Option<Duration>,
    pub generation_duration: Option<Duration>,
    pub reasoning_tokens: Option<u64>,
    /// Cached prompt tokens the provider reports, when it exposes them.
    pub cached_input_tokens: Option<u64>,
}

impl GenerationMetrics {
    pub fn merge(&mut self, measured: Self) {
        self.prompt_duration = measured.prompt_duration.or(self.prompt_duration);
        self.generation_duration = measured.generation_duration.or(self.generation_duration);
        self.reasoning_tokens = measured.reasoning_tokens.or(self.reasoning_tokens);
        self.cached_input_tokens = measured.cached_input_tokens.or(self.cached_input_tokens);
    }
}

/// What a provider can be asked to do about its own models.
///
/// The adapter-level twin of `rc_core::providers::ProviderKind::model_management`: a kind declares it and
/// an adapter answers with the same value, so a management surface can decide from a *kind* (no network)
/// while the execution path still goes through the adapter that implements it. `none` is the default,
/// which is why a provider that predates this contract simply offers nothing.
pub use rc_core::providers::ModelManagement;

/// One instruction to install a model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequest {
    /// The provider's own model identifier, exactly as it must be requested.
    pub model: String,
}

/// A frame of a model download, as far as this build understands it.
///
/// Ollama's documented pull stream is newline-delimited JSON: a `status` string on every event, and on a
/// layer-progress event additionally `digest`, `total` and `completed`. Fields are optional here because
/// a frame without them is legal — and a percentage derived from an unknown total would be the kind of
/// invented figure this project refuses to show. Failures arrive as `{"error": "..."}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullEvent {
    /// A named step with no byte counts, such as the manifest or the final verification.
    Status { operation: String },
    /// Byte progress for one layer, when the server reports it.
    Progress {
        operation: String,
        digest: Option<String>,
        total: Option<u64>,
        completed: Option<u64>,
    },
    /// The server reported a failure in the stream.
    Failed { message: String },
}

/// Parse one line of a provider's pull stream.
///
/// `Ok(None)` means a line that carries nothing this build understands — a blank keep-alive line, or a
/// status name from a newer engine. Unknown is tolerated rather than treated as failure: refusing a
/// download because a server renamed a step would be a self-inflicted outage. `Err` means the line was
/// not JSON at all, which is a real error worth reporting.
pub fn parse_pull_line(line: &str) -> Result<Option<PullEvent>, LlmError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value: serde_json::Value = serde_json::from_str(trimmed).map_err(|error| {
        LlmError::new(format!(
            "the pull stream sent a line that is not JSON: {error}"
        ))
    })?;
    let Some(object) = value.as_object() else {
        return Err(LlmError::new(
            "the pull stream sent a value that is not an object",
        ));
    };
    if let Some(error) = object.get("error").and_then(|value| value.as_str()) {
        return Ok(Some(PullEvent::Failed {
            message: bounded(error),
        }));
    }
    let operation = object
        .get("status")
        .and_then(|value| value.as_str())
        .map(bounded)
        .unwrap_or_default();
    let number = |key: &str| object.get(key).and_then(|value| value.as_u64());
    let total = number("total");
    let completed = number("completed");
    if total.is_some() || completed.is_some() {
        return Ok(Some(PullEvent::Progress {
            operation: if operation.is_empty() {
                "downloading".to_string()
            } else {
                operation
            },
            digest: object
                .get("digest")
                .and_then(|value| value.as_str())
                .map(|digest| bounded(&digest.chars().take(19).collect::<String>())),
            total,
            completed,
        }));
    }
    if operation.is_empty() {
        return Ok(None);
    }
    Ok(Some(PullEvent::Status { operation }))
}

/// Keep provider text to a readable length before it reaches a person.
fn bounded(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= 200 {
        return trimmed.to_string();
    }
    let kept: String = trimmed.chars().take(200).collect();
    format!("{kept}…")
}

/// A connection to one model server.
/// Which surface of a provider actually answered, established from real observations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderSurface {
    /// The provider's direct engine API answered.
    DirectEngine,
    /// A desktop host's compatible proxy surface answered (for example Strata desktop).
    DesktopHost,
}

pub trait Provider: std::fmt::Debug + Send + Sync {
    /// Provider name used in the settings (`ollama`).
    fn kind(&self) -> &'static str;
    /// Base URL this provider talks to.
    fn base_url(&self) -> &str;
    /// Models the server currently offers.
    fn list_models(&self) -> Result<Vec<Model>, LlmError>;
    /// Inspect a model without generating an answer.
    fn model_details(&self, _model: &str) -> Result<Option<ModelDetails>, LlmError> {
        Ok(None)
    }
    /// Model-specific generation controls and separately reported context sizes.
    fn generation_capabilities(&self, _model: &str) -> Result<GenerationCapabilities, LlmError> {
        Ok(GenerationCapabilities::default())
    }
    /// Compatibility hint for older servers whose model metadata predates reasoning controls.
    fn legacy_analysis_hint(&self) -> bool {
        false
    }
    /// Effective context of an already loaded model, not the architecture maximum.
    fn model_context_tokens(&self, _model: &str) -> Result<Option<u64>, LlmError> {
        Ok(None)
    }
    /// Ask one question.
    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError>;

    /// Which model-management operations this adapter implements.
    ///
    /// The default is none: an adapter written before this contract existed offers nothing rather than
    /// claiming something it cannot do.
    fn model_management(&self) -> ModelManagement {
        ModelManagement::none()
    }

    /// Remove one model through the provider's own interface.
    ///
    /// Deliberately not "delete these files": the store belongs to the provider, layers may be shared with
    /// models that stay, and a build that removed a directory would corrupt both. The default refuses,
    /// so a provider that has no supported removal simply does not offer one.
    fn remove_model(&self, _model: &str) -> Result<(), LlmError> {
        Err(LlmError::new(
            "this provider does not implement model removal",
        ))
    }

    /// Install one model, reporting every frame the provider sends.
    ///
    /// `control` carries cancellation through the shared transport, and cancelling closes the connection:
    /// nothing is deleted, so whatever the provider already stored stays exactly as it is. The caller is
    /// responsible for verifying the result — a 200 and a `success` frame are not proof that the model is
    /// installed, which is why `rc_runtime::model_install` asks the listing afterwards.
    fn pull_model(
        &self,
        _request: &PullRequest,
        _control: &StreamControl,
        _on_event: &mut dyn FnMut(PullEvent),
    ) -> Result<(), LlmError> {
        Err(LlmError::new(
            "this provider does not implement model installation",
        ))
    }

    /// Ask the explicitly reviewed provider using only the brokered inference exchange.
    fn chat_reviewed(
        &self,
        _access: &InferenceAccess,
        _request: &ChatRequest,
        _control: &StreamControl,
        _on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        Err(LlmError::new(
            "this adapter does not support reviewed inference",
        ))
    }

    /// Ask one question and hand every piece of the answer to `on_chunk` as it arrives.
    ///
    /// The default implementation falls back to a non-streaming call, so a provider that cannot
    /// stream still works — the caller just sees one big chunk.
    fn chat_stream(
        &self,
        request: &ChatRequest,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<ChatReply, LlmError> {
        let reply = self.chat(request)?;
        on_chunk(&reply.content);
        Ok(reply)
    }
    /// True when the model is already in memory, `None` when the provider cannot say.
    ///
    /// The answer is what lets the chat say "loading a cold model" instead of showing a spinner
    /// with no explanation. A provider that does not know simply returns `None`, and the caller
    /// stops asking.
    fn model_loaded(&self, _model: &str) -> Result<Option<bool>, LlmError> {
        Ok(None)
    }

    fn chat_stream_controlled(
        &self,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        if control.is_cancelled() {
            return Err(LlmError::new("request cancelled"));
        }
        self.chat_stream(request, &mut |text| {
            if !control.is_cancelled() {
                on_event(StreamEvent::Activity);
                on_event(StreamEvent::Text(text));
            }
        })
    }

    /// What the last model-list call actually established, when the adapter can say.
    ///
    /// `None` means the adapter does not distinguish remote listing from a configured/static
    /// list; callers must not treat an unqualified success as proof of remote discovery support.
    fn last_model_listing(&self) -> Option<rc_core::provider_evidence::ModelListingSource> {
        None
    }

    /// Surface mode observed by the last successful listing/details call, when the adapter
    /// distinguishes it (for example Strata direct engine vs desktop host).
    fn last_surface(&self) -> Option<ProviderSurface> {
        None
    }

    /// What happened to `stream_options.include_usage` on the last streaming request, when the
    /// adapter implements the option.
    fn last_stream_options(&self) -> Option<rc_core::provider_evidence::StreamOptionsOutcome> {
        None
    }

    /// True when the server answers at all (used to enable the UI).
    fn is_available(&self) -> bool {
        self.list_models().is_ok()
    }
}

/// The exact data-bearing route used by the adapter. Metadata requests are separate.
pub fn inference_destination(
    kind: ProviderKind,
    base: &str,
) -> Result<LogicalDestination, LlmError> {
    let base = base.trim_end_matches('/');
    let url = match kind {
        ProviderKind::Ollama => format!("{base}/api/chat"),
        ProviderKind::Strata | ProviderKind::LlamaCpp => format!(
            "{}/v1/chat/completions",
            base.strip_suffix("/v1").unwrap_or(base)
        ),
        // The documented path carries no version segment, and a configured `/v1` suffix is dropped
        // rather than doubled.
        ProviderKind::DeepSeek => format!(
            "{}/chat/completions",
            base.strip_suffix("/v1").unwrap_or(base)
        ),
        // The cloud endpoint speaks the same native protocol as a local server.
        ProviderKind::OllamaCloud => format!("{base}/api/chat"),
        // Generic OpenAI-compatible Chat Completions; the API base is normalised so a
        // configured `/v1`, `/v1/chat/completions` or bare host all name the same destination.
        ProviderKind::OpenAiCompatible => openai_compatible::chat_destination(base),
        // LocalMaxxer speaks framed stdio IPC, not HTTP; a network destination would be a lie.
        ProviderKind::LocalMaxxer => {
            return Err(LlmError::new(
                "LocalMaxxer is a local IPC provider and has no HTTP inference destination",
            ));
        }
    };
    LogicalDestination::parse(&url).map_err(|error| LlmError::new(error.to_string()))
}

fn reviewed_stream<'a>(
    access: &InferenceAccess,
    provider: &dyn Provider,
    request: &ChatRequest,
    body: &str,
    proxy: http::ProxySettings,
    options: &http::RequestOptions,
    control: &'a StreamControl,
) -> Result<EgressResponse<'a>, LlmError> {
    let kind = ProviderKind::parse(provider.kind())
        .ok_or_else(|| LlmError::new("unknown inference provider"))?;
    if request.model != access.model()
        || &inference_destination(kind, provider.base_url())? != access.destination()
        || !request.tools.is_empty()
    {
        return Err(LlmError::new(
            "request differs from the reviewed inference scope",
        ));
    }
    let response = access
        .post(proxy, control, body, options)
        .map_err(|error| LlmError::new(error.to_string()))?;
    if !(200..300).contains(&response.head().status) {
        let response = response
            .complete_limited(8192)
            .map_err(|error| LlmError::new(error.to_string()))?;
        return Err(LlmError::from_response(
            response,
            access.destination().path(),
        ));
    }
    Ok(response)
}

fn reviewed_reply(
    kind: ProviderKind,
    request: &ChatRequest,
    reply: ChatReply,
) -> Result<ChatReply, LlmError> {
    if kind.matches_model_id(&request.model, &reply.model) {
        Ok(reply)
    } else {
        Err(LlmError::new(
            "the provider reported a different model from the reviewed selection",
        ))
    }
}

fn provider_client(base_url: &str, proxy: &http::ProxySettings) -> Result<http::Client, LlmError> {
    let target = http::Target::parse(base_url).map_err(LlmError::from_http)?;
    let addresses = if target.is_loopback() {
        http::AddressScope::Loopback
    } else {
        http::AddressScope::Configured
    };
    let scope = http::Scope::authorize(target, addresses, |_| true).map_err(LlmError::from_http)?;
    Ok(http::Client::new(scope, proxy.clone()))
}

/// The Ollama provider (plain HTTP on the loopback interface by default).
#[derive(Clone, Debug)]
pub struct OllamaProvider {
    base_url: String,
    timeout: Duration,
    generation_timeout: Option<Duration>,
    proxy: http::ProxySettings,
    /// A credential, when this client talks to the hosted service rather than a local server.
    ///
    /// The local API needs none; the cloud endpoint requires it. Keeping it on the same client means
    /// the cloud connection reuses the native protocol instead of a second implementation of it.
    api_key: Option<String>,
}

impl Default for OllamaProvider {
    fn default() -> Self {
        OllamaProvider::new("http://127.0.0.1:11434")
    }
}

impl OllamaProvider {
    pub fn new(base_url: impl Into<String>) -> OllamaProvider {
        OllamaProvider {
            base_url: base_url.into(),
            timeout: DEFAULT_TIMEOUT,
            generation_timeout: None,
            proxy: http::ProxySettings::default(),
            api_key: None,
        }
    }

    /// Attach a credential for the hosted service.
    ///
    /// The credential is only ever sent over TLS or to this machine: a bearer token on a plaintext
    /// remote address would be a downgrade this adapter refuses, whatever the owner typed.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// The request options, including the credential when one applies.
    fn options(&self) -> Result<http::RequestOptions, LlmError> {
        let mut options = http::RequestOptions::new();
        if let Some(key) = &self.api_key {
            let target = http::Target::parse(&self.base_url).map_err(LlmError::from_http)?;
            if !target.is_loopback() && !target.is_tls() {
                return Err(LlmError::new(
                    "an Ollama credential needs HTTPS, or a loopback fixture",
                ));
            }
            options = options
                .header("Authorization", &format!("Bearer {key}"))
                .map_err(LlmError::from_http)?;
        }
        Ok(options)
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Separate generation connection and write timeouts from metadata.
    /// Controlled streaming leaves response deadlines to the caller.
    pub fn with_generation_timeout(mut self, timeout: Duration) -> Self {
        self.generation_timeout = Some(timeout);
        self
    }

    pub fn with_proxy(mut self, proxy: http::ProxySettings) -> Self {
        self.proxy = proxy;
        self
    }

    fn client(&self) -> Result<http::Client, LlmError> {
        provider_client(&self.base_url, &self.proxy)
    }

    /// Read the hosted account's documented balance and quota windows.
    ///
    /// The local API has no such endpoint, so this is meaningful only for a cloud connection; a local
    /// server answers 404 and that becomes a structured error rather than a fabricated reading.
    pub fn balance(&self) -> Result<crate::CloudBalance, LlmError> {
        let response = self.get("/api/balance")?;
        if !response.is_success() {
            return Err(LlmError::from_response(response, "/api/balance"));
        }
        let value: serde_json::Value = serde_json::from_str(&response.body)
            .map_err(|_| LlmError::new("the balance answer is not JSON"))?;
        ollama_cloud::parse_balance(&value).map_err(|error| LlmError::new(error.reason()))
    }

    /// Read the hosted account's documented usage statistics for one range.
    pub fn usage(&self, range: &str) -> Result<crate::CloudUsage, LlmError> {
        let path = format!("/api/usage?range={range}");
        let response = self.get(&path)?;
        if !response.is_success() {
            return Err(LlmError::from_response(response, &path));
        }
        let value: serde_json::Value = serde_json::from_str(&response.body)
            .map_err(|_| LlmError::new("the usage answer is not JSON"))?;
        ollama_cloud::parse_usage(&value).map_err(|error| LlmError::new(error.reason()))
    }

    fn get(&self, path: &str) -> Result<http::Response, LlmError> {
        let options = self.options()?;
        let budget = http::Budget::new(self.timeout);
        let limit = budget.response_bytes;
        self.client()?
            .send(
                "GET",
                path,
                None,
                &options,
                budget,
                &StreamControl::default(),
            )
            .map_err(LlmError::from_http)?
            .complete(limit)
            .map_err(LlmError::from_http)
    }

    /// One request with a body, for the verbs the engine documents beyond GET and POST.
    fn delete(&self, path: &str, body: &str) -> Result<http::Response, LlmError> {
        let options = self.options()?;
        let budget = http::Budget::new(self.timeout);
        let limit = budget.response_bytes;
        self.client()?
            .send(
                "DELETE",
                path,
                Some(body),
                &options,
                budget,
                &StreamControl::default(),
            )
            .map_err(LlmError::from_http)?
            .complete(limit)
            .map_err(LlmError::from_http)
    }

    fn post(&self, path: &str, body: &str) -> Result<http::Response, LlmError> {
        let options = self.options()?;
        let budget = http::Budget::new(self.timeout);
        let limit = budget.response_bytes;
        self.client()?
            .send(
                "POST",
                path,
                Some(body),
                &options,
                budget,
                &StreamControl::default(),
            )
            .map_err(LlmError::from_http)?
            .complete(limit)
            .map_err(LlmError::from_http)
    }
}

/// The `/api/tags` answer, reduced to what we use.
#[derive(Debug, Deserialize)]
struct TagsResponse {
    #[serde(default)]
    models: Vec<TagEntry>,
}

#[derive(Debug, Deserialize)]
struct TagEntry {
    #[serde(default)]
    name: String,
    #[serde(default)]
    size: u64,
    /// The manifest digest, documented and observed on `/api/tags` for the installed engine.
    #[serde(default)]
    digest: String,
    #[serde(default)]
    details: TagDetails,
    #[serde(default)]
    capabilities: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct TagDetails {
    #[serde(default)]
    parameter_size: String,
}

/// The `/api/chat` answer (non-streaming).
#[derive(Debug, Deserialize)]
struct ChatResponse {
    #[serde(default)]
    model: String,
    #[serde(default)]
    message: Option<ChatMessageBody>,
    #[serde(default)]
    done_reason: Option<String>,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ChatMessageBody {
    #[serde(default)]
    content: String,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    tool_calls: Vec<RawToolCall>,
}

/// One `message.tool_calls` entry as a provider sends it.
#[derive(Debug, Deserialize)]
struct RawToolCall {
    #[serde(default)]
    function: RawFunction,
}

#[derive(Debug, Default, Deserialize)]
struct RawFunction {
    #[serde(default)]
    name: String,
    /// A map in Ollama's own answers; some providers send a JSON string instead.
    #[serde(default)]
    arguments: serde_json::Value,
}

/// Parse the bodies separately, so the parsing is testable without a server.
pub fn parse_models(body: &str) -> Result<Vec<Model>, LlmError> {
    let tags: TagsResponse = serde_json::from_str(body)
        .map_err(|error| LlmError::new(format!("the model list is not valid JSON: {error}")))?;
    Ok(tags
        .models
        .into_iter()
        .filter(|entry| !entry.name.is_empty())
        .map(|entry| Model {
            id: entry.name,
            size: Some(entry.size).filter(|size| *size > 0),
            digest: Some(entry.digest.trim().to_string()).filter(|digest| !digest.is_empty()),
            parameters: Some(entry.details.parameter_size).filter(|text| !text.is_empty()),
            capabilities: entry.capabilities,
            context_tokens: None,
        })
        .collect())
}

/// Parse a `/api/chat` body.
pub fn parse_chat(body: &str) -> Result<ChatReply, LlmError> {
    let response: ChatResponse = serde_json::from_str(body)
        .map_err(|error| LlmError::new(format!("the answer is not valid JSON: {error}")))?;
    if let Some(error) = response.error {
        return Err(LlmError::new(error));
    }
    let message = response.message.unwrap_or_default();
    Ok(ChatReply {
        content: message.content,
        model: response.model,
        done_reason: response.done_reason,
        prompt_tokens: response.prompt_eval_count,
        answer_tokens: response.eval_count,
        reasoning: message.thinking.filter(|text| !text.is_empty()),
        tool_calls: message
            .tool_calls
            .into_iter()
            .filter_map(parse_tool_call)
            .collect(),
    })
}

/// Build the `/api/chat` request body.
pub fn chat_body(request: &ChatRequest) -> String {
    let messages: Vec<serde_json::Value> = request
        .messages
        .iter()
        .map(|message| {
            serde_json::json!({
                "role": message.role.as_str(),
                "content": message.content,
            })
        })
        .collect();
    let mut body = serde_json::json!({
        "model": request.model,
        "messages": messages,
        "stream": false,
    });
    if let Some(temperature) = request.temperature {
        body["options"] = serde_json::json!({ "temperature": temperature });
    }
    if let Some(limit) = request.max_output_tokens {
        body["options"]["num_predict"] = serde_json::json!(limit);
    }
    if let Some(context) = request.requested_runtime_context {
        body["options"]["num_ctx"] = serde_json::json!(context);
    }
    match &request.reasoning {
        Some(ReasoningControl::Off) => body["think"] = serde_json::json!(false),
        Some(ReasoningControl::On) => body["think"] = serde_json::json!(true),
        Some(ReasoningControl::Effort(level)) => body["think"] = serde_json::json!(level),
        Some(ReasoningControl::Budget(_)) => {}
        None => {
            if let Some(think) = request.think {
                body["think"] = serde_json::json!(think);
            }
        }
    }
    if !request.tools.is_empty() {
        let tools: Vec<serde_json::Value> = request
            .tools
            .iter()
            .map(|tool| {
                serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    },
                })
            })
            .collect();
        body["tools"] = serde_json::Value::Array(tools);
    }
    body.to_string()
}

/// Turn one provider tool call into a [`ToolCall`], or `None` when it names no tool.
///
/// Arguments may arrive as a JSON object (Ollama's own shape) or as a string containing JSON
/// (several other providers). Text that does not parse is kept as a string: the broker reports it
/// rather than the transport quietly dropping what the model asked for.
fn parse_tool_call(raw: RawToolCall) -> Option<ToolCall> {
    let name = raw.function.name.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let arguments = match raw.function.arguments {
        serde_json::Value::String(text) => serde_json::from_str::<serde_json::Value>(&text)
            .unwrap_or(serde_json::Value::String(text)),
        other => other,
    };
    Some(ToolCall::new(name, arguments))
}

// Ollama's num_predict is a positive signed integer. In particular, do not let
// zero or a wrapped negative value mean "generate without a limit".
fn validate_generation(request: &ChatRequest) -> Result<(), LlmError> {
    if request
        .max_output_tokens
        .is_some_and(|n| n == 0 || n > i32::MAX as u64)
    {
        return Err(LlmError::new("invalid output token limit"));
    }
    if request
        .requested_runtime_context
        .is_some_and(|tokens| tokens.get() > i32::MAX as u64)
    {
        return Err(LlmError::new("invalid requested runtime context"));
    }
    if matches!(request.reasoning, Some(ReasoningControl::Budget(_))) {
        return Err(LlmError::new(
            "the provider does not support a separate reasoning budget",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct OllamaModelDetails {
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    details: OllamaModelFormat,
    #[serde(default)]
    remote_host: String,
    #[serde(default)]
    remote_model: String,
    #[serde(default)]
    model_info: serde_json::Value,
    #[serde(default)]
    thinking: serde_json::Value,
}

#[derive(Default, Deserialize)]
struct OllamaModelFormat {
    #[serde(default)]
    format: String,
}

impl OllamaModelDetails {
    fn has_local_weights(&self) -> bool {
        matches!(self.details.format.as_str(), "gguf" | "safetensors")
            && self.remote_host.is_empty()
            && self.remote_model.is_empty()
    }
}

impl OllamaProvider {
    fn show_model(&self, model: &str) -> Result<OllamaModelDetails, LlmError> {
        let body = serde_json::json!({ "model": model }).to_string();
        let response = self.post("/api/show", &body)?;
        if !response.is_success() {
            return Err(LlmError::from_response(response, "/api/show"));
        }
        serde_json::from_str(&response.body).map_err(|error| LlmError::new(error.to_string()))
    }

    fn loaded_local_context(
        &self,
        model: &str,
        details: &OllamaModelDetails,
    ) -> Result<Option<u64>, LlmError> {
        // A proxy can know a cloud model's name and architecture without knowing the
        // context allocated by the remote runner. /api/ps is evidence for local weights.
        if !details.has_local_weights() {
            return Ok(None);
        }
        let response = self.get("/api/ps")?;
        if !response.is_success() {
            return Err(LlmError::new(format!(
                "model status returned {}",
                response.status
            )));
        }
        loaded_context_tokens(&response.body, model)
    }
}

impl Provider for OllamaProvider {
    fn legacy_analysis_hint(&self) -> bool {
        true
    }

    fn kind(&self) -> &'static str {
        "ollama"
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn model_management(&self) -> ModelManagement {
        // One source for the declaration: an adapter cannot claim more than its kind does, because the
        // management surfaces decide from the kind before any adapter exists.
        rc_core::providers::ProviderKind::Ollama.model_management()
    }

    fn remove_model(&self, model: &str) -> Result<(), LlmError> {
        let model = model.trim();
        if model.is_empty() {
            return Err(LlmError::new("a model identifier is required"));
        }
        if self.api_key.is_some() {
            // The same honesty as the download path: the shared request builder applies no per-request
            // credentials, so a removal over an authenticated connection would fail confusingly.
            return Err(LlmError::new(
                "removing a model over an authenticated Ollama connection is not implemented",
            ));
        }
        let body = serde_json::json!({ "model": model }).to_string();
        let response = self.delete("/api/delete", &body)?;
        if !response.is_success() {
            return Err(LlmError::from_response(response, "/api/delete"));
        }
        Ok(())
    }

    fn pull_model(
        &self,
        request: &PullRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(PullEvent),
    ) -> Result<(), LlmError> {
        let model = request.model.trim();
        if model.is_empty() {
            return Err(LlmError::new("a model identifier is required"));
        }
        if self.api_key.is_some() {
            // The streaming transport applies no per-request headers, so a configured key would silently
            // not be sent. Refusing is better than a download that fails on authorization and reports it
            // as a network error the owner cannot act on.
            return Err(LlmError::new(
                "installing a model over an authenticated Ollama connection is not implemented",
            ));
        }
        let body = serde_json::json!({ "model": model, "stream": true }).to_string();
        // A download's *total* duration is the provider's business, not an inference budget: the connect
        // timeout still applies, and the caller cancels through `control` rather than through a deadline.
        let mut budget = http::Budget::new(Duration::from_secs(7200));
        budget.connect_timeout = self.timeout.min(Duration::from_secs(10));
        let mut failure: Option<String> = None;
        self.client()?
            .post_json_stream("/api/pull", &body, budget, control, &mut |line| {
                match parse_pull_line(line) {
                    Ok(Some(PullEvent::Failed { message })) => {
                        // Reported through the callback and kept, because the transport will otherwise
                        // finish normally: a failed pull is not a successful response.
                        failure = Some(message.clone());
                        on_event(PullEvent::Failed { message });
                    }
                    Ok(Some(event)) => on_event(event),
                    // A frame this build does not understand is not a reason to stop a download.
                    Ok(None) => {}
                    Err(error) => {
                        failure = Some(error.to_string());
                        on_event(PullEvent::Failed {
                            message: error.to_string(),
                        });
                    }
                }
            })
            .map_err(LlmError::from_http)?;
        match failure {
            Some(message) => Err(LlmError::new(message)),
            None => Ok(()),
        }
    }

    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        let response = self.get("/api/tags")?;
        if !response.is_success() {
            return Err(LlmError::new(format!(
                "the server answered {} for /api/tags",
                response.status
            )));
        }
        parse_models(&response.body)
    }

    fn model_details(&self, model: &str) -> Result<Option<ModelDetails>, LlmError> {
        let details = self.show_model(model)?;
        let local_weights = details.has_local_weights();
        Ok(Some(ModelDetails {
            capabilities: details.capabilities,
            local_weights,
        }))
    }

    fn generation_capabilities(&self, model: &str) -> Result<GenerationCapabilities, LlmError> {
        let details = self.show_model(model)?;
        let mut capabilities = ollama_generation::capabilities(
            &details.model_info,
            &details.thinking,
            details.has_local_weights(),
        );
        // `/api/show` describes the architecture but not the files; the listing states the size the
        // engine holds. A recommendation that has to guess what the weights occupy is worse than one
        // that reads it, and this is the same read-only listing the model picker already uses.
        if capabilities.memory.weights_bytes.is_none()
            && capabilities.memory.kv_bytes_per_token.is_some()
            && let Ok(models) = self.list_models()
            && let Some(found) = models.iter().find(|candidate| {
                candidate.id == model || format!("{}:latest", candidate.id) == model
            })
        {
            capabilities.memory.weights_bytes = found.size;
        }
        capabilities.effective_context = self
            .loaded_local_context(model, &details)
            .ok()
            .flatten()
            .and_then(NonZeroU64::new)
            .map(|tokens| ContextCapacity {
                tokens,
                source: ContextSource::ProviderReported,
            });
        Ok(capabilities)
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        validate_generation(request)?;
        let body = chat_body(request);
        let budget = http::Budget::new(self.generation_timeout.unwrap_or(self.timeout));
        let options = self.options()?;
        let limit = budget.response_bytes;
        let response = self
            .client()?
            .send(
                "POST",
                "/api/chat",
                Some(&body),
                &options,
                budget,
                &StreamControl::default(),
            )
            .map_err(LlmError::from_http)?
            .complete(limit)
            .map_err(LlmError::from_http)?;
        if !response.is_success() {
            return Err(LlmError::from_response(response, "/api/chat"));
        }
        parse_chat(&response.body)
    }

    fn model_context_tokens(&self, model: &str) -> Result<Option<u64>, LlmError> {
        let details = self.show_model(model)?;
        self.loaded_local_context(model, &details)
    }

    fn model_loaded(&self, model: &str) -> Result<Option<bool>, LlmError> {
        let response = self.get("/api/ps")?;
        if !response.is_success() {
            return Err(LlmError::new(format!(
                "model status returned {}",
                response.status
            )));
        }
        let value: serde_json::Value =
            serde_json::from_str(&response.body).map_err(|e| LlmError::new(e.to_string()))?;
        let models = value
            .get("models")
            .and_then(|v| v.as_array())
            .ok_or_else(|| LlmError::new("invalid model status response"))?;
        Ok(Some(models.iter().any(|entry| {
            ["name", "model"].iter().any(|key| {
                entry
                    .get(*key)
                    .and_then(|v| v.as_str())
                    .is_some_and(|name| {
                        name == model
                            || format!("{name}:latest") == model
                            || format!("{model}:latest") == name
                    })
            })
        })))
    }

    fn chat_stream(
        &self,
        request: &ChatRequest,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<ChatReply, LlmError> {
        self.stream_chat(request, None, None, &mut |event| {
            if let StreamEvent::Text(text) = event {
                on_chunk(text);
            }
        })
    }

    fn chat_stream_controlled(
        &self,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        self.stream_chat(request, Some(control), None, on_event)
    }

    fn chat_reviewed(
        &self,
        access: &InferenceAccess,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        // The broker checks the exact outbound model. Ollama can report a
        // different identifier for the completed request.
        self.stream_chat(request, Some(control), Some(access), on_event)
    }
}

// A loaded context is different from the architecture maximum in /api/show.
fn loaded_context_tokens(body: &str, model: &str) -> Result<Option<u64>, LlmError> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|error| LlmError::new(error.to_string()))?;
    let models = value
        .get("models")
        .and_then(|value| value.as_array())
        .ok_or_else(|| LlmError::new("invalid model status response"))?;
    Ok(models
        .iter()
        .filter(|entry| {
            ["name", "model"].iter().any(|key| {
                entry
                    .get(*key)
                    .and_then(|value| value.as_str())
                    .is_some_and(|name| {
                        name == model
                            || format!("{name}:latest") == model
                            || format!("{model}:latest") == name
                    })
            })
        })
        .filter_map(|entry| entry.get("context_length").and_then(|value| value.as_u64()))
        .filter(|context| *context > 0)
        .min())
}

#[cfg(test)]
mod loaded_context_tests {
    use super::loaded_context_tokens;

    #[test]
    fn loaded_context_is_model_specific_and_unknown_is_not_a_maximum() {
        let body = r#"{"models":[{"name":"small:latest","context_length":2048},{"model":"big:7b","context_length":32768},{"name":"old:latest"},{"name":"zero:latest","context_length":0}]}"#;
        assert_eq!(loaded_context_tokens(body, "small").unwrap(), Some(2048));
        assert_eq!(loaded_context_tokens(body, "big:7b").unwrap(), Some(32768));
        assert_eq!(loaded_context_tokens(body, "old").unwrap(), None);
        assert_eq!(loaded_context_tokens(body, "zero").unwrap(), None);
        assert_eq!(loaded_context_tokens(body, "missing").unwrap(), None);
        assert!(loaded_context_tokens("{}", "small").is_err());
    }
}

impl OllamaProvider {
    fn stream_chat(
        &self,
        request: &ChatRequest,
        control: Option<&StreamControl>,
        access: Option<&InferenceAccess>,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        validate_generation(request)?;
        let body = chat_body_streaming(request);
        let mut reply = ChatReply {
            content: String::new(),
            model: String::new(),
            done_reason: None,
            prompt_tokens: None,
            answer_tokens: None,
            tool_calls: Vec::new(),
            reasoning: None,
        };
        let mut failure = None;
        let mut complete = false;
        let mut on_line = |line: &str| {
            if control.is_some_and(StreamControl::is_cancelled) {
                return Ok(http::LineAction::Stop);
            }
            match parse_stream_value(line) {
                Ok(Some(value)) => {
                    on_event(StreamEvent::Activity);
                    complete |= value["done"].as_bool() == Some(true);
                    if let Some(ns) = value["load_duration"].as_u64() {
                        on_event(StreamEvent::LoadDuration(Duration::from_nanos(ns)));
                    }
                    let metrics = GenerationMetrics {
                        prompt_duration: value["prompt_eval_duration"]
                            .as_u64()
                            .map(Duration::from_nanos),
                        generation_duration: value["eval_duration"]
                            .as_u64()
                            .map(Duration::from_nanos),
                        reasoning_tokens: None,
                        cached_input_tokens: None,
                    };
                    if metrics != GenerationMetrics::default() {
                        on_event(StreamEvent::Metrics(metrics));
                    }
                    if let Some(chunk) = stream_chunk(&value) {
                        reply.content.push_str(&chunk.text);
                        reply.tool_calls.extend(chunk.tool_calls);
                        if let Some(model) = chunk.model {
                            reply.model = model;
                        }
                        if let Some(reason) = chunk.done_reason {
                            reply.done_reason = Some(reason);
                        }
                        if chunk.prompt_tokens.is_some() {
                            reply.prompt_tokens = chunk.prompt_tokens;
                        }
                        if chunk.answer_tokens.is_some() {
                            reply.answer_tokens = chunk.answer_tokens;
                        }
                        if !chunk.text.is_empty() {
                            if let Some(control) = control {
                                control.set_phase(http::TransportPhase::Generating);
                            }
                            on_event(StreamEvent::Text(&chunk.text));
                        }
                        if !chunk.reasoning.is_empty() {
                            if let Some(control) = control {
                                control.set_phase(http::TransportPhase::Reasoning);
                            }
                            on_event(StreamEvent::Reasoning(&chunk.reasoning));
                            reply
                                .reasoning
                                .get_or_insert_with(String::new)
                                .push_str(&chunk.reasoning);
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    failure = Some(error);
                    return Ok(http::LineAction::Stop);
                }
            }
            Ok(http::LineAction::Continue)
        };
        let timeout = self.generation_timeout.unwrap_or(self.timeout);
        let mut budget = http::Budget::new(timeout);
        let default_control = StreamControl::default();
        if control.is_some() {
            // The controlled caller enforces its configured silence and response deadlines.
            budget.timeout = Duration::from_secs(7200);
        }
        let control = control.unwrap_or(&default_control);
        let options = self.options()?;
        if let Some(access) = access {
            let options = options
                .content_type("application/json")
                .map_err(LlmError::from_http)?;
            reviewed_stream(
                access,
                self,
                request,
                &body,
                self.proxy.clone(),
                &options,
                control,
            )?
            .for_each_line(&mut on_line)
            .map_err(|error| LlmError::new(error.to_string()))?;
        } else {
            // The same streaming transport as before, now carrying this client's options so a cloud
            // connection uses its credential on every path and not only on the unary one.
            let limit = budget.response_bytes;
            let mut response = self
                .client()?
                .send("POST", "/api/chat", Some(&body), &options, budget, control)
                .map_err(LlmError::from_http)?;
            if !response.is_success() {
                let error = response.complete(limit).map_err(LlmError::from_http)?;
                return Err(LlmError::from_response(error, "/api/chat"));
            }
            response
                .for_each_line(limit, &mut on_line)
                .map_err(LlmError::from_http)?;
        }
        if control.is_cancelled() {
            return Err(LlmError::new("request cancelled"));
        }
        if let Some(error) = failure {
            return Err(error);
        }
        if !complete {
            return Err(LlmError::new("model response ended before completion"));
        }
        Ok(reply)
    }
}

/// One piece of a streamed answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamChunk {
    pub text: String,
    pub reasoning: String,
    pub model: Option<String>,
    pub done_reason: Option<String>,
    pub prompt_tokens: Option<u64>,
    pub answer_tokens: Option<u64>,
    /// Tool calls announced in this line; a streamed answer may carry them without text.
    pub tool_calls: Vec<ToolCall>,
}

/// Parse one NDJSON line of a `/api/chat` stream.
///
/// Returns `Ok(None)` for a line with no answer data, such as a bare `done`.
pub fn parse_stream_line(line: &str) -> Result<Option<StreamChunk>, LlmError> {
    Ok(parse_stream_value(line)?.as_ref().and_then(stream_chunk))
}

fn parse_stream_value(line: &str) -> Result<Option<serde_json::Value>, LlmError> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let value: serde_json::Value = serde_json::from_str(line)
        .map_err(|error| LlmError::new(format!("a streamed line is not JSON: {error}")))?;
    if let Some(error) = value.get("error").and_then(|error| error.as_str()) {
        return Err(LlmError::new(error.to_string()));
    }
    Ok(Some(value))
}

fn stream_chunk(value: &serde_json::Value) -> Option<StreamChunk> {
    let text = value
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(|content| content.as_str())
        .unwrap_or_default()
        .to_string();
    let tool_calls: Vec<ToolCall> = value
        .get("message")
        .and_then(|message| message.get("tool_calls"))
        .and_then(|calls| calls.as_array())
        .map(|calls| {
            calls
                .iter()
                .filter_map(|call| {
                    serde_json::from_value::<RawToolCall>(call.clone())
                        .ok()
                        .and_then(parse_tool_call)
                })
                .collect()
        })
        .unwrap_or_default();
    let chunk = StreamChunk {
        text,
        reasoning: value["message"]["thinking"]
            .as_str()
            .unwrap_or_default()
            .into(),
        model: value
            .get("model")
            .and_then(|model| model.as_str())
            .filter(|model| !model.trim().is_empty())
            .map(|model| model.to_string()),
        done_reason: value
            .get("done_reason")
            .and_then(|reason| reason.as_str())
            .map(|reason| reason.to_string()),
        prompt_tokens: value
            .get("prompt_eval_count")
            .and_then(|count| count.as_u64()),
        answer_tokens: value.get("eval_count").and_then(|count| count.as_u64()),
        tool_calls,
    };
    if chunk.text.is_empty()
        && chunk.reasoning.is_empty()
        && chunk.model.is_none()
        && chunk.done_reason.is_none()
        && chunk.prompt_tokens.is_none()
        && chunk.answer_tokens.is_none()
        && chunk.tool_calls.is_empty()
    {
        return None;
    }
    Some(chunk)
}

fn validate_reviewed_generic(request: &ChatRequest) -> Result<(), LlmError> {
    if request.requested_runtime_context.is_some()
        || request.max_output_tokens == Some(0)
        || !request.tools.is_empty()
        || request.reasoning.is_some()
    {
        return Err(LlmError::new(
            "reviewed generic inference supports plain chat only (no tools, reasoning controls or runtime context override)",
        ));
    }
    Ok(())
}

/// Build the UTF-8 JSON approval ceiling for a reviewed request of one provider kind.
///
/// The reviewed transport approves a serialized request byte limit before owner confirmation.
/// This function returns a valid body whose length is the maximum over the wire forms the
/// adapter may select (for the generic adapter, the non-streaming form is one byte longer than
/// the streaming form). The actual outbound body is built by [`prepare_reviewed_request_body`]
/// and is never larger, so approval stays conservative without whitespace padding or a second
/// unapproved wire shape. Non-generic adapters remain streaming-only.
pub fn reviewed_request_body(
    kind: ProviderKind,
    request: &ChatRequest,
) -> Result<String, LlmError> {
    match kind {
        ProviderKind::Ollama | ProviderKind::OllamaCloud => {
            validate_generation(request)?;
            Ok(chat_body_streaming(request))
        }
        ProviderKind::DeepSeek => {
            if request.requested_runtime_context.is_some() || request.max_output_tokens == Some(0) {
                return Err(LlmError::new(
                    "invalid DeepSeek generation limit or runtime context",
                ));
            }
            let mut body = openai_chat::request_body(request, true);
            body["stream_options"] = serde_json::json!({"include_usage": true});
            Ok(body.to_string())
        }
        ProviderKind::Strata | ProviderKind::LlamaCpp => {
            if request.requested_runtime_context.is_some()
                || request.max_output_tokens == Some(0)
                || request.reasoning.is_some()
            {
                return Err(LlmError::new(
                    "reviewed local inference requires provider-default reasoning and context",
                ));
            }
            let mut body = openai_chat::request_body(request, true);
            body["stream_options"] = serde_json::json!({"include_usage": true});
            Ok(body.to_string())
        }
        ProviderKind::OpenAiCompatible => {
            validate_reviewed_generic(request)?;
            // No `stream_options` here: reviewed remote servers vary in accepting it, and a
            // rejected option would fail the whole turn. Missing usage is settled conservatively
            // and marked as such on the receipt instead of being invented.
            //
            // `"stream":false` is one byte longer than `"stream":true`, so the plain form is the
            // conservative approval ceiling for either selection.
            Ok(openai_chat::request_body(request, false).to_string())
        }
        ProviderKind::LocalMaxxer => Err(LlmError::new(
            "LocalMaxxer's native IPC engine does not use the reviewed HTTP transport",
        )),
    }
}

/// Build the exact serialized body a reviewed adapter sends for the selected `stream` option.
///
/// The body is canonical JSON with no padding. Callers must validate destination/model against
/// the reviewed scope and the transport enforces `body.len() <= reviewed_request_bytes(...)`.
/// Non-generic reviewed adapters are streaming-only; selecting plain JSON for them is refused
/// rather than silently changing the wire shape.
pub fn prepare_reviewed_request_body(
    kind: ProviderKind,
    request: &ChatRequest,
    stream: bool,
) -> Result<String, LlmError> {
    match kind {
        ProviderKind::OpenAiCompatible => {
            validate_reviewed_generic(request)?;
            Ok(openai_chat::request_body(request, stream).to_string())
        }
        ProviderKind::LocalMaxxer => Err(LlmError::new(
            "LocalMaxxer's native IPC engine does not use the reviewed HTTP transport",
        )),
        _ if stream => reviewed_request_body(kind, request),
        _ => Err(LlmError::new(
            "this reviewed provider supports streaming requests only",
        )),
    }
}

/// Exact byte length of [`reviewed_request_body`] without retaining the body buffer.
pub fn reviewed_request_bytes(
    kind: ProviderKind,
    request: &ChatRequest,
) -> Result<usize, LlmError> {
    reviewed_request_body(kind, request).map(|body| body.len())
}

/// The `/api/chat` body asking for a stream.
pub fn chat_body_streaming(request: &ChatRequest) -> String {
    let mut body: serde_json::Value =
        serde_json::from_str(&chat_body(request)).unwrap_or_else(|_| serde_json::json!({}));
    body["stream"] = serde_json::Value::Bool(true);
    body.to_string()
}

#[cfg(test)]
mod tests;
