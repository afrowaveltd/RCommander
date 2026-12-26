//! Generic OpenAI-compatible Chat Completions provider.
//!
//! This is a protocol adapter, not a vendor integration: any server that implements
//! `GET /v1/models` (optionally) and `POST /v1/chat/completions` can be reached with a
//! declarative definition, a built-in preset, or an owner-entered base URL.
//!
//! What is deliberately *not* assumed:
//!
//! * Streaming may be switched off per connection; the adapter then uses a non-streaming
//!   request and delivers the answer as one event.
//! * `/v1/models` may be missing; when static or manually entered models exist, the adapter
//!   never requires discovery and simply lists those identifiers.
//! * Tool calling, reasoning controls and structured output are refused until a future
//!   capability probe confirms them, rather than being forwarded speculatively.
//! * Token usage may be absent; the dispatcher then settles the conservative reservation and
//!   marks the receipt as usage-missing instead of inventing exact numbers.
//! * A response `model` field may be an alias or path; the generic adapter keeps the requested
//!   model id as the accounting identity and does not reject a differing server alias.

use crate::{
    ChatReply, ChatRequest, LlmError, Model, Provider, StreamControl, StreamEvent, http,
    openai_chat, provider_client,
};
use rc_core::generation::GenerationCapabilities;
use rc_core::provider_evidence::{ModelListingSource, StreamOptionsOutcome};
use rc_core::providers::ModelManagement;
use rc_network::egress::InferenceAccess;
use serde_json::Value;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

const MODELS_PATH: &str = "/models";
const CHAT_PATH: &str = "/chat/completions";

/// Canonical OpenAI-compatible API root (`.../v1`) derived from an owner-entered base URL.
///
/// Accepts every common shape:
///
/// * `http://host:port` → `http://host:port/v1`
/// * `http://host:port/v1` → unchanged
/// * `http://host:port/v1/chat/completions` → `http://host:port/v1`
/// * a custom prefix ending in `/v1` (for example `/api/v1`) → unchanged
///
/// The adapter and `inference_destination` share this one derivation so the reviewed egress
/// scope and the actual request always name the same logical destination.
pub fn api_base(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let without_chat = trimmed.strip_suffix("/chat/completions").unwrap_or(trimmed);
    if without_chat.ends_with("/v1") {
        without_chat.to_string()
    } else {
        format!("{without_chat}/v1")
    }
}

/// The full Chat Completions destination for `base_url`.
pub fn chat_destination(base_url: &str) -> String {
    format!("{}{CHAT_PATH}", api_base(base_url))
}

#[derive(Clone)]
pub struct OpenAiCompatibleProvider {
    base_url: String,
    proxy: http::ProxySettings,
    timeout: Duration,
    generation_timeout: Option<Duration>,
    api_key: Option<String>,
    dynamic_models: bool,
    manual_models: Vec<String>,
    streaming: bool,
    last_listing: Arc<AtomicU8>,
    last_stream_options: Arc<AtomicU8>,
}

impl std::fmt::Debug for OpenAiCompatibleProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiCompatibleProvider")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("dynamic_models", &self.dynamic_models)
            .field("manual_models", &self.manual_models)
            .field("streaming", &self.streaming)
            .finish_non_exhaustive()
    }
}

impl OpenAiCompatibleProvider {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            proxy: http::ProxySettings::default(),
            timeout: crate::DEFAULT_TIMEOUT,
            generation_timeout: None,
            api_key: None,
            dynamic_models: true,
            manual_models: Vec::new(),
            streaming: true,
            last_listing: Arc::new(AtomicU8::new(listing_code(ModelListingSource::Unavailable))),
            last_stream_options: Arc::new(AtomicU8::new(stream_options_code(
                StreamOptionsOutcome::NotRequested,
            ))),
        }
    }

    pub fn with_proxy(mut self, proxy: http::ProxySettings) -> Self {
        self.proxy = proxy;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_generation_timeout(mut self, timeout: Duration) -> Self {
        self.generation_timeout = Some(timeout);
        self
    }

    /// Attach the connection's stored credential.
    ///
    /// Sending it is refused unless the endpoint is loopback or HTTPS; redirects are refused
    /// by the shared HTTP transport, so an authorization header can never follow a redirect.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Use `/v1/models` discovery (`true`) or only static/manual identifiers (`false`).
    pub fn with_dynamic_models(mut self, dynamic: bool) -> Self {
        self.dynamic_models = dynamic;
        self
    }

    /// Model identifiers available without server-side discovery.
    pub fn with_manual_models(mut self, models: Vec<String>) -> Self {
        self.manual_models = clean_models(models);
        self
    }

    /// Whether streaming Chat Completions should be attempted.
    pub fn with_streaming(mut self, streaming: bool) -> Self {
        self.streaming = streaming;
        self
    }

    fn client(&self) -> Result<http::Client, LlmError> {
        provider_client(&api_base(&self.base_url), &self.proxy)
    }

    fn options(&self, stream: bool) -> Result<http::RequestOptions, LlmError> {
        let mut options = http::RequestOptions::new();
        if stream {
            options = options
                .accept("text/event-stream")
                .map_err(LlmError::from_http)?;
        }
        if let Some(key) = &self.api_key {
            let target = http::Target::parse(&api_base(&self.base_url)).map_err(|error| {
                map_transport(LlmError::from_http(error), "the server address is invalid")
            })?;
            if !target.is_loopback() && !target.is_tls() {
                return Err(LlmError::new(
                    "an OpenAI-compatible credential needs HTTPS, or a loopback server",
                ));
            }
            options = options
                .header("Authorization", &format!("Bearer {key}"))
                .map_err(|error| {
                    map_transport(
                        LlmError::from_http(error),
                        "the request could not be prepared",
                    )
                })?;
        }
        Ok(options)
    }

    fn metadata(
        &self,
        client: &http::Client,
        control: &StreamControl,
    ) -> Result<http::Response, LlmError> {
        let options = self.options(false)?;
        let budget = http::Budget::new(self.timeout.min(Duration::from_secs(10)));
        client
            .send("GET", MODELS_PATH, None, &options, budget, control)
            .map_err(|error| {
                map_transport(LlmError::from_http(error), "the model list request failed")
            })
            .and_then(|pending| {
                pending.complete(4 * 1024 * 1024).map_err(|error| {
                    map_transport(LlmError::from_http(error), "the model list response failed")
                })
            })
    }

    fn complete(
        &self,
        request: &ChatRequest,
        stream: bool,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        if request.requested_runtime_context.is_some() || request.max_output_tokens == Some(0) {
            return Err(LlmError::new(
                "invalid generation limit or runtime context for an OpenAI-compatible provider",
            ));
        }
        if !request.tools.is_empty() {
            return Err(LlmError::new(
                "tool calling has not been verified for this OpenAI-compatible connection",
            ));
        }
        if request.reasoning.is_some() {
            return Err(LlmError::new(
                "reasoning controls have not been verified for this OpenAI-compatible connection",
            ));
        }
        let client = self.client()?;
        let options = self
            .options(stream)?
            .content_type("application/json")
            .map_err(|error| {
                map_transport(
                    LlmError::from_http(error),
                    "the request could not be prepared",
                )
            })?;
        let mut body = openai_chat::request_body(request, stream);
        if stream {
            // Ask for a final usage chunk; servers that reject the parameter are retried without
            // it once, never guessing usage locally as if it came from the provider.
            body["stream_options"] = serde_json::json!({"include_usage": true});
        }
        let mut budget = http::Budget::new(self.generation_timeout.unwrap_or(self.timeout));
        if stream {
            budget.timeout = self
                .generation_timeout
                .unwrap_or_else(|| Duration::from_secs(7200));
        }
        let limit = budget.response_bytes;
        self.last_stream_options.store(
            stream_options_code(StreamOptionsOutcome::NotRequested),
            Ordering::Release,
        );
        let payload = body.to_string();
        let response = client
            .send("POST", CHAT_PATH, Some(&payload), &options, budget, control)
            .map_err(|error| {
                map_transport(LlmError::from_http(error), "the chat request failed")
            })?;
        if !response.is_success() && stream && matches!(response.status(), 400 | 422) {
            let rejected = response.complete(limit).map_err(|error| {
                map_transport(LlmError::from_http(error), "the chat response failed")
            })?;
            if rejected.body.contains("stream_options") {
                self.last_stream_options.store(
                    stream_options_code(StreamOptionsOutcome::RejectedFallback),
                    Ordering::Release,
                );
                body.as_object_mut()
                    .map(|object| object.remove("stream_options"));
                let response = client
                    .send(
                        "POST",
                        CHAT_PATH,
                        Some(&body.to_string()),
                        &options,
                        budget,
                        control,
                    )
                    .map_err(|error| {
                        map_transport(LlmError::from_http(error), "the chat request failed")
                    })?;
                return self.finish_response(request, stream, control, on_event, response, limit);
            }
            return Err(chat_status_error(rejected, CHAT_PATH));
        }
        if stream && response.is_success() {
            self.last_stream_options.store(
                stream_options_code(StreamOptionsOutcome::Accepted),
                Ordering::Release,
            );
        }
        self.finish_response(request, stream, control, on_event, response, limit)
    }

    fn finish_response(
        &self,
        request: &ChatRequest,
        stream: bool,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
        mut response: http::ResponseStream<'_>,
        limit: usize,
    ) -> Result<ChatReply, LlmError> {
        if !response.is_success() {
            let failure = response.complete(limit).map_err(|error| {
                map_transport(LlmError::from_http(error), "the chat response failed")
            })?;
            return Err(chat_status_error(failure, CHAT_PATH));
        }
        if !stream {
            let completed = response.complete(limit).map_err(|error| {
                map_transport(LlmError::from_http(error), "the chat response failed")
            })?;
            return openai_chat::Completion::new_lenient(&request.model)
                .plain(&completed.body)
                .map_err(incompatible_reply);
        }
        let reply = Self::collect_stream(&request.model, control, on_event, |sink| {
            response.for_each_line(limit, sink).map_err(|error| {
                map_transport(LlmError::from_http(error), "the stream was interrupted")
            })
        })?;
        Ok(reply)
    }

    fn collect_stream(
        model: &str,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
        read: impl FnOnce(
            &mut dyn FnMut(&str) -> Result<http::LineAction, http::HttpError>,
        ) -> Result<(), LlmError>,
    ) -> Result<ChatReply, LlmError> {
        let mut completion = openai_chat::Completion::new_lenient(model);
        let mut failure = None;
        read(&mut |line| {
            if control.is_cancelled() {
                return Ok(http::LineAction::Stop);
            }
            match completion.line(line, on_event) {
                Ok(false) => Ok(http::LineAction::Continue),
                Ok(true) => Ok(http::LineAction::Stop),
                Err(error) => {
                    failure = Some(error);
                    Ok(http::LineAction::Stop)
                }
            }
        })?;
        if control.is_cancelled() {
            return Err(LlmError::new("request cancelled"));
        }
        failure.map_or_else(|| completion.finish().map_err(incompatible_reply), Err)
    }

    fn manual_entry(&self, id: &str) -> Model {
        Model {
            id: id.to_string(),
            size: None,
            digest: None,
            parameters: None,
            capabilities: vec!["completion".into()],
            context_tokens: None,
        }
    }
}

fn listing_code(source: ModelListingSource) -> u8 {
    match source {
        ModelListingSource::RemoteDiscovery => 1,
        ModelListingSource::StaticConfiguration => 2,
        ModelListingSource::ManualFallback => 3,
        ModelListingSource::UnsupportedEndpoint => 4,
        ModelListingSource::Unavailable => 0,
    }
}

fn listing_from_code(code: u8) -> ModelListingSource {
    match code {
        1 => ModelListingSource::RemoteDiscovery,
        2 => ModelListingSource::StaticConfiguration,
        3 => ModelListingSource::ManualFallback,
        4 => ModelListingSource::UnsupportedEndpoint,
        _ => ModelListingSource::Unavailable,
    }
}

fn stream_options_code(outcome: StreamOptionsOutcome) -> u8 {
    match outcome {
        StreamOptionsOutcome::NotRequested => 0,
        StreamOptionsOutcome::Accepted => 1,
        StreamOptionsOutcome::RejectedFallback => 2,
    }
}

fn stream_options_from_code(code: u8) -> StreamOptionsOutcome {
    match code {
        1 => StreamOptionsOutcome::Accepted,
        2 => StreamOptionsOutcome::RejectedFallback,
        _ => StreamOptionsOutcome::NotRequested,
    }
}

impl Provider for OpenAiCompatibleProvider {
    fn kind(&self) -> &'static str {
        "openai-compatible"
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn model_management(&self) -> ModelManagement {
        ModelManagement {
            discover: true,
            ..ModelManagement::none()
        }
    }

    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        let manual = &self.manual_models;
        if !self.dynamic_models {
            self.last_listing.store(
                listing_code(ModelListingSource::StaticConfiguration),
                Ordering::Release,
            );
            return Ok(manual.iter().map(|id| self.manual_entry(id)).collect());
        }
        self.last_listing.store(
            listing_code(ModelListingSource::Unavailable),
            Ordering::Release,
        );
        let client = self.client()?;
        let response = self.metadata(&client, &StreamControl::default())?;
        if matches!(response.status, 404 | 405 | 501) {
            if !manual.is_empty() {
                // The server has no model listing but the owner supplied identifiers that can
                // still be used directly; no error is surfaced for a supported mode of operation.
                self.last_listing.store(
                    listing_code(ModelListingSource::ManualFallback),
                    Ordering::Release,
                );
                return Ok(manual.iter().map(|id| self.manual_entry(id)).collect());
            }
            self.last_listing.store(
                listing_code(ModelListingSource::UnsupportedEndpoint),
                Ordering::Release,
            );
            return Err(LlmError::new(
                "this server does not support model discovery (no /v1/models endpoint); enter a model identifier manually",
            ));
        }
        if !response.is_success() {
            return Err(chat_status_error(response, MODELS_PATH));
        }
        let parsed = parse_model_list(&response.body, manual).map_err(incompatible_reply)?;
        self.last_listing.store(
            listing_code(ModelListingSource::RemoteDiscovery),
            Ordering::Release,
        );
        Ok(parsed)
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        self.complete(request, false, &StreamControl::default(), &mut |_| {})
    }

    fn chat_stream(
        &self,
        request: &ChatRequest,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<ChatReply, LlmError> {
        self.chat_stream_controlled(request, &StreamControl::default(), &mut |event| {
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
        if !self.streaming {
            // Streaming is switched off for this connection: one non-streaming request, then
            // deliver the complete answer as one event so the caller's progress contract holds.
            let reply = self.complete(request, false, control, &mut |_| {})?;
            if control.is_cancelled() {
                return Err(LlmError::new("request cancelled"));
            }
            on_event(StreamEvent::Activity);
            if let Some(reasoning) = &reply.reasoning {
                on_event(StreamEvent::Reasoning(reasoning));
            }
            if !reply.content.is_empty() {
                on_event(StreamEvent::Text(&reply.content));
            }
            return Ok(reply);
        }
        self.complete(request, true, control, on_event)
    }

    fn chat_reviewed(
        &self,
        access: &InferenceAccess,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        if !request.tools.is_empty() || request.reasoning.is_some() {
            return Err(LlmError::new(
                "tools and reasoning controls have not been verified for this OpenAI-compatible connection",
            ));
        }
        if !self.streaming {
            let kind = rc_core::providers::ProviderKind::OpenAiCompatible;
            if request.model.as_str() != access.model()
                || crate::inference_destination(kind, &self.base_url)? != *access.destination()
            {
                return Err(LlmError::new(
                    "request differs from the reviewed inference scope",
                ));
            }
            let body = crate::prepare_reviewed_request_body(kind, request, false)?;
            let options = self
                .options(false)?
                .content_type("application/json")
                .map_err(|error| {
                    map_transport(
                        LlmError::from_http(error),
                        "the request could not be prepared",
                    )
                })?;
            let response = access
                .post(self.proxy.clone(), control, &body, &options)
                .map_err(|error| LlmError::new(error.to_string()))?;
            if !(200..300).contains(&response.head().status) {
                let failed = response
                    .complete_limited(8192)
                    .map_err(|error| LlmError::new(error.to_string()))?;
                return Err(LlmError::from_response(failed, access.destination().path()));
            }
            let completed = response
                .complete_limited(2 * 1024 * 1024)
                .map_err(|error| LlmError::new(error.to_string()))?;
            let reply = openai_chat::Completion::new_lenient(&request.model)
                .plain(&completed.body)
                .map_err(incompatible_reply)?;
            return crate::reviewed_reply(kind, request, reply);
        }
        let kind = rc_core::providers::ProviderKind::OpenAiCompatible;
        let body = crate::prepare_reviewed_request_body(kind, request, true)?;
        let options = self
            .options(true)?
            .content_type("application/json")
            .map_err(|error| {
                map_transport(
                    LlmError::from_http(error),
                    "the request could not be prepared",
                )
            })?;
        let response = super::reviewed_stream(
            access,
            self,
            request,
            &body,
            self.proxy.clone(),
            &options,
            control,
        )?;
        let reply = Self::collect_stream(&request.model, control, on_event, |sink| {
            response
                .for_each_line(sink)
                .map_err(|error| LlmError::new(error.to_string()))
        })?;
        crate::reviewed_reply(kind, request, reply)
    }

    fn last_model_listing(&self) -> Option<ModelListingSource> {
        Some(listing_from_code(self.last_listing.load(Ordering::Acquire)))
    }

    fn last_stream_options(&self) -> Option<StreamOptionsOutcome> {
        Some(stream_options_from_code(
            self.last_stream_options.load(Ordering::Acquire),
        ))
    }

    fn generation_capabilities(&self, _model: &str) -> Result<GenerationCapabilities, LlmError> {
        // No universal context length, parameter set or reasoning dialect exists across
        // OpenAI-compatible servers. The owner configures context; the listing's explicit
        // context field (when present) is recorded as an observation at discovery time.
        Ok(GenerationCapabilities::default())
    }
}

/// Parse an OpenAI-compatible `/models` document and merge configured manual identifiers.
fn parse_model_list(body: &str, manual: &[String]) -> Result<Vec<Model>, LlmError> {
    let value: Value = serde_json::from_str(body).map_err(|_| {
        LlmError::new("incompatible response format from /v1/models (expected JSON)")
    })?;
    let entries: &[Value] = match &value {
        Value::Array(items) => items.as_slice(),
        Value::Object(object) => object
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .ok_or_else(|| {
                LlmError::new(
                    "incompatible response format from /v1/models (expected an object with a data array)",
                )
            })?,
        _ => {
            return Err(LlmError::new(
                "incompatible response format from /v1/models (expected an object with a data array)",
            ));
        }
    };
    let mut models: Vec<Model> = Vec::new();
    for entry in entries {
        let (id, context) = match entry {
            Value::String(id) => (id.as_str(), None),
            Value::Object(object) => {
                let Some(id) = object
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.trim().is_empty())
                else {
                    continue;
                };
                let context = [
                    object.get("context_length").and_then(Value::as_u64),
                    object.get("max_context_length").and_then(Value::as_u64),
                    object.get("max_model_len").and_then(Value::as_u64),
                    object.get("context_window").and_then(Value::as_u64),
                    object
                        .get("meta")
                        .and_then(|meta| meta.get("n_ctx"))
                        .and_then(Value::as_u64),
                ]
                .into_iter()
                .flatten()
                .filter_map(NonZeroU64::new)
                .min();
                (id, context)
            }
            _ => continue,
        };
        if models.iter().any(|existing| existing.id == id) {
            continue;
        }
        models.push(Model {
            id: id.to_string(),
            size: None,
            digest: None,
            parameters: None,
            capabilities: vec!["completion".into()],
            context_tokens: context,
        });
    }
    for id in manual {
        if !models.iter().any(|existing| existing.id == *id) {
            models.push(Model {
                id: id.clone(),
                size: None,
                digest: None,
                parameters: None,
                capabilities: vec!["completion".into()],
                context_tokens: None,
            });
        }
    }
    Ok(models)
}

fn clean_models(models: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in models {
        for piece in raw.split([',', '\n']) {
            let id = piece.trim();
            if !id.is_empty() && !out.iter().any(|known: &String| known == id) {
                out.push(id.to_string());
            }
        }
    }
    out
}

fn map_transport(mut error: LlmError, fallback: &str) -> LlmError {
    if let Some(kind) = &error.transport {
        error.message = match kind {
            http::HttpErrorKind::Connection => {
                "the server is not running or the address is unreachable".to_string()
            }
            http::HttpErrorKind::Dns => "the server name could not be resolved".to_string(),
            http::HttpErrorKind::TimedOut | http::HttpErrorKind::Budget => {
                "the server did not answer before the timeout".to_string()
            }
            http::HttpErrorKind::Redirect => {
                "the server redirected the request; enter the final endpoint address directly (redirects are not followed so credentials cannot be forwarded)".to_string()
            }
            http::HttpErrorKind::Tls => "the TLS connection failed".to_string(),
            http::HttpErrorKind::Denied => {
                "the network policy denied the request to this endpoint".to_string()
            }
            http::HttpErrorKind::Cancelled => "request cancelled".to_string(),
            http::HttpErrorKind::ProxyConfiguration(_)
            | http::HttpErrorKind::ProxyConnection
            | http::HttpErrorKind::ProxyAuthentication { .. } => {
                "the configured proxy could not complete the request".to_string()
            }
            http::HttpErrorKind::Protocol => {
                "the server answered with an invalid HTTP response".to_string()
            }
        };
    } else if error.message.is_empty() {
        error.message = fallback.to_string();
    }
    error
}

fn chat_status_error(response: http::Response, path: &str) -> LlmError {
    let mut error = LlmError::from_response(response, path);
    let status = error
        .notice
        .as_ref()
        .map(|notice| notice.status)
        .unwrap_or(0);
    error.message = match (path, status) {
        (_, 401 | 403) => format!("the server rejected the credentials (HTTP {status})"),
        (MODELS_PATH, 404) => {
            "this server does not support model discovery at /v1/models (HTTP 404); enter a model identifier manually".to_string()
        }
        (CHAT_PATH, 404) => {
            "the model or chat endpoint was not found (HTTP 404); check the model identifier and that the base URL points to the OpenAI-compatible API".to_string()
        }
        (_, 400 | 422) => format!(
            "the server rejected the request (HTTP {status}); the model may be unavailable or the response format may be incompatible"
        ),
        (_, 429) => "the server rate-limited the request (HTTP 429)".to_string(),
        (_, 500..=599) => format!("the server failed to complete the request (HTTP {status})"),
        _ => format!("the server answered {status} for {path}"),
    };
    error
}

fn incompatible_reply(mut error: LlmError) -> LlmError {
    if error.transport.is_none() {
        let message = error.message.to_ascii_lowercase();
        if message.contains("invalid chat completions json")
            || message.contains("ended before completion")
        {
            error.message = format!("incompatible OpenAI-compatible response: {}", error.message);
        }
    }
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_base_normalises_common_openai_compatible_base_urls() {
        assert_eq!(
            api_base("http://127.0.0.1:1234"),
            "http://127.0.0.1:1234/v1"
        );
        assert_eq!(
            api_base("http://127.0.0.1:1234/"),
            "http://127.0.0.1:1234/v1"
        );
        assert_eq!(
            api_base("http://127.0.0.1:1234/v1"),
            "http://127.0.0.1:1234/v1"
        );
        assert_eq!(
            api_base("http://127.0.0.1:1234/v1/chat/completions"),
            "http://127.0.0.1:1234/v1"
        );
        assert_eq!(
            api_base("https://example.test/api/v1"),
            "https://example.test/api/v1"
        );
        assert_eq!(
            chat_destination("http://127.0.0.1:1234"),
            "http://127.0.0.1:1234/v1/chat/completions"
        );
    }

    #[test]
    fn model_list_parsing_uses_only_explicit_context_fields_and_merges_manual_ids() {
        let body = r#"{"object":"list","data":[
            {"id":"tiny","context_length":4096},
            {"id":"alias-model","max_model_len":8192},
            {"id":"no-context"}
        ]}"#;
        let models = parse_model_list(body, &["manual-one".to_string(), "tiny".to_string()])
            .expect("valid list");
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, ["tiny", "alias-model", "no-context", "manual-one"]);
        assert_eq!(models[0].context_tokens, NonZeroU64::new(4096));
        assert_eq!(models[1].context_tokens, NonZeroU64::new(8192));
        assert_eq!(models[2].context_tokens, None);
        assert_eq!(models[3].context_tokens, None);
        assert!(
            models
                .iter()
                .all(|model| model.capabilities == ["completion"])
        );
    }

    #[test]
    fn reviewed_generic_body_length_covers_streaming_and_non_streaming_wire_forms() {
        let request = crate::ChatRequest::new("model-a", vec![crate::Message::user("hello")]);
        let kind = rc_core::providers::ProviderKind::OpenAiCompatible;
        let approved = crate::reviewed_request_body(kind, &request).expect("reviewed body");
        let streamed =
            crate::prepare_reviewed_request_body(kind, &request, true).expect("streaming body");
        let plain =
            crate::prepare_reviewed_request_body(kind, &request, false).expect("plain body");
        assert_eq!(approved.len(), plain.len());
        assert!(approved.len() >= streamed.len());
        assert_eq!(plain.trim_end().len(), plain.len(), "no whitespace padding");
        assert_eq!(
            streamed.trim_end().len(),
            streamed.len(),
            "no whitespace padding"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&plain).unwrap()["stream"],
            Value::Bool(false)
        );
        assert_eq!(
            serde_json::from_str::<Value>(&streamed).unwrap()["stream"],
            Value::Bool(true)
        );
        assert_eq!(plain.len(), streamed.len() + 1);
        assert!(serde_json::from_str::<Value>(&approved).is_ok());
        // Other reviewed providers are streaming-only and refuse a plain selection explicitly.
        let local = crate::ChatRequest::new("model-a", vec![crate::Message::user("hello")]);
        assert!(
            crate::prepare_reviewed_request_body(
                rc_core::providers::ProviderKind::Strata,
                &local,
                false,
            )
            .is_err()
        );
        assert!(
            crate::prepare_reviewed_request_body(
                rc_core::providers::ProviderKind::Strata,
                &local,
                true,
            )
            .is_ok()
        );
    }

    #[test]
    fn malformed_model_documents_are_refused_clearly() {
        let error = parse_model_list("not json", &[]).unwrap_err();
        assert!(error.message.contains("incompatible response format"));
        let error = parse_model_list(r#"{"models":["x"]}"#, &[]).unwrap_err();
        assert!(error.message.contains("incompatible response format"));
    }
}
