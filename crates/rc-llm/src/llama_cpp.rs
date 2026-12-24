//! Provider adapter for a supervised local llama.cpp server.
//!
//! The server is launched and unloaded by RCommander (`rc-runtime::llama_cpp`);
//! this adapter speaks its OpenAI-compatible `/v1/chat/completions` endpoint on
//! loopback and exposes only the capabilities the server actually reports.

use crate::{
    ChatReply, ChatRequest, LlmError, Model, Provider, StreamControl, StreamEvent, http,
    openai_chat, provider_client,
};
use rc_core::providers::ProviderKind;
use rc_network::egress::InferenceAccess;
use serde_json::json;
use std::time::Duration;

const CHAT_PATH: &str = "/v1/chat/completions";

#[derive(Clone)]
pub struct LlamaCppProvider {
    base_url: String,
    proxy: http::ProxySettings,
    timeout: Duration,
    generation_timeout: Option<Duration>,
}

impl std::fmt::Debug for LlamaCppProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LlamaCppProvider")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl LlamaCppProvider {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            proxy: http::ProxySettings::default(),
            timeout: crate::DEFAULT_TIMEOUT,
            generation_timeout: None,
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

    fn origin(&self) -> &str {
        let url = self.base_url.trim().trim_end_matches('/');
        url.strip_suffix("/v1").unwrap_or(url)
    }

    fn client(&self) -> Result<http::Client, LlmError> {
        provider_client(self.origin(), &self.proxy)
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
                "invalid llama.cpp generation limit or runtime context",
            ));
        }
        let client = self.client()?;
        let mut body = openai_chat::request_body(request, stream);
        if stream {
            body["stream_options"] = json!({"include_usage": true});
        }
        let mut options = http::RequestOptions::new();
        if stream {
            options = options
                .accept("text/event-stream")
                .map_err(LlmError::from_http)?;
        }
        options = options
            .content_type("application/json")
            .map_err(LlmError::from_http)?;
        let mut budget = http::Budget::new(self.generation_timeout.unwrap_or(self.timeout));
        if stream {
            budget.timeout = Duration::from_secs(7200);
        }
        let limit = budget.response_bytes;
        let mut response = client
            .send(
                "POST",
                CHAT_PATH,
                Some(&body.to_string()),
                &options,
                budget,
                control,
            )
            .map_err(LlmError::from_http)?;
        if !response.is_success() {
            let error = response.complete(limit).map_err(LlmError::from_http)?;
            return Err(LlmError::from_response(error, CHAT_PATH));
        }
        if !stream {
            return openai_chat::Completion::new(&request.model)
                .plain(&response.complete(limit).map_err(LlmError::from_http)?.body);
        }
        let mut completion = openai_chat::Completion::new(&request.model);
        let mut failure = None;
        response
            .for_each_line(limit, &mut |line| {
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
            })
            .map_err(LlmError::from_http)?;
        if control.is_cancelled() {
            return Err(LlmError::new("request cancelled"));
        }
        failure.map_or_else(|| completion.finish(), Err)
    }
}

impl Provider for LlamaCppProvider {
    fn kind(&self) -> &'static str {
        "llama-cpp"
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        let client = self.client()?;
        let budget = http::Budget::new(self.timeout.min(Duration::from_secs(5)));
        let response = client
            .get("/v1/models", budget, &StreamControl::default())
            .map_err(LlmError::from_http)?;
        if response.status != 200 {
            return Err(LlmError::new("llama.cpp model listing failed"));
        }
        let value: serde_json::Value = serde_json::from_str(&response.body)
            .map_err(|_| LlmError::new("invalid model list"))?;
        let mut models = Vec::new();
        if let Some(items) = value.get("data").and_then(|data| data.as_array()) {
            for item in items {
                if let Some(id) = item.get("id").and_then(|id| id.as_str())
                    && !id.is_empty()
                {
                    models.push(Model {
                        id: id.to_string(),
                        size: None,
                        digest: None,
                        parameters: None,
                        capabilities: vec!["completion".into()],
                        context_tokens: None,
                    });
                }
            }
        }
        Ok(models)
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        self.complete(request, false, &StreamControl::default(), &mut |_| {})
    }

    fn chat_stream(
        &self,
        request: &ChatRequest,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<ChatReply, LlmError> {
        self.complete(request, true, &StreamControl::default(), &mut |event| {
            if let StreamEvent::Text(text) = event {
                on_chunk(text);
            }
        })
    }

    fn chat_reviewed(
        &self,
        access: &InferenceAccess,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        let body = crate::reviewed_request_body(ProviderKind::LlamaCpp, request)?;
        let options = http::RequestOptions::new()
            .accept("text/event-stream")
            .and_then(|options| options.content_type("application/json"))
            .map_err(LlmError::from_http)?;
        let response = crate::reviewed_stream(
            access,
            self,
            request,
            &body,
            self.proxy.clone(),
            &options,
            control,
        )?;
        let mut completion = openai_chat::Completion::new(&request.model);
        let mut failure = None;
        response
            .for_each_line(&mut |line| {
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
            })
            .map_err(|error| LlmError::new(error.to_string()))?;
        if control.is_cancelled() {
            return Err(LlmError::new("request cancelled"));
        }
        let reply = failure.map_or_else(|| completion.finish(), Err)?;
        crate::reviewed_reply(ProviderKind::LlamaCpp, request, reply)
    }

    fn is_available(&self) -> bool {
        self.list_models().is_ok()
    }
}
