//! DeepSeek over its documented API: discovery, chat, streaming, usage and a balance reading.
//!
//! The protocol is the one DeepSeek publishes, verified against the current documentation
//! (`https://api-docs.deepseek.com`): `GET /models` for discovery, `POST /chat/completions` for
//! inference over the OpenAI-compatible framing this crate already shares, and `GET /user/balance`
//! for the read-only monetary balance. Nothing here uses an undocumented endpoint, buys credit,
//! consumes anything, or asks for a capability the response did not state.
//!
//! Four decisions are worth naming.
//!
//! **The endpoint is validated, not assumed.** The credential is sent to an HTTPS address or to a
//! loopback one; anything else is refused rather than downgrading the transport to a plaintext
//! bearer token.
//!
//! **Reasoning is separated, never merged.** The provider's own `reasoning_content` field becomes
//! [`rc_llm::ChatReply::reasoning`]; the answer text stays the answer text. Nothing is inferred from
//! an inline trace.
//!
//! **Usage is what the provider reported.** Prompt and completion tokens come from `usage`, and the
//! cached and reasoning parts are kept when they are stated. A missing `usage` stays missing: this
//! adapter never estimates a cost.
//!
//! **Money is money.** The balance is a currency amount with the provider's own currency code. It is
//! never converted into a token allowance, and a percentage of an allowance is never derived from it.

use crate::{
    ChatReply, ChatRequest, LlmError, Model, Provider, StreamControl, StreamEvent, http,
    openai_chat, provider_client,
};
use rc_core::generation::{
    ContextCapacity, ContextSource, GenerationCapabilities, ReasoningControl, ReasoningOptions,
    Support,
};
use serde_json::Value;
use std::num::NonZeroU64;
use std::time::Duration;

/// The documented chat path, relative to the configured base URL.
const CHAT_PATH: &str = "/chat/completions";

/// The documented discovery path.
const MODELS_PATH: &str = "/models";

/// The documented read-only balance path.
const BALANCE_PATH: &str = "/user/balance";

/// DeepSeek's inference client over the shared scoped transport.
#[derive(Clone)]
pub struct DeepSeekProvider {
    base_url: String,
    proxy: http::ProxySettings,
    timeout: Duration,
    generation_timeout: Option<Duration>,
    api_key: Option<String>,
}

impl std::fmt::Debug for DeepSeekProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The credential is never printed, and neither is the endpoint's user info.
        formatter
            .debug_struct("DeepSeekProvider")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// One currency's balance, exactly as the provider stated it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BalanceLine {
    /// The provider's own currency code (`CNY`, `USD`, …). Never converted.
    pub currency: String,
    /// The provider's own total, as text: it is evidence, not a number this build recomputes.
    pub total: String,
    pub granted: Option<String>,
    pub topped_up: Option<String>,
}

/// The provider's own answer about this account's balance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Balance {
    /// Whether the account may use the API at all, as the provider stated it.
    pub available: bool,
    /// One line per currency the provider reports.
    pub lines: Vec<BalanceLine>,
}

impl Balance {
    /// A bounded, non-secret description for a status surface.
    pub fn describe(&self) -> String {
        if self.lines.is_empty() {
            return if self.available {
                "available; the provider stated no balance".to_string()
            } else {
                "not available for ordinary use".to_string()
            };
        }
        let lines: Vec<String> = self
            .lines
            .iter()
            .map(|line| format!("{} {}", line.total, line.currency))
            .collect();
        format!(
            "{} ({})",
            lines.join(", "),
            if self.available {
                "available"
            } else {
                "blocked"
            }
        )
    }
}

impl DeepSeekProvider {
    /// A client for the documented endpoint.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            proxy: http::ProxySettings::default(),
            timeout: crate::DEFAULT_TIMEOUT,
            generation_timeout: None,
            api_key: None,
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

    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// The origin the requests go to, without a trailing slash or an API version suffix.
    ///
    /// The documented server address is `https://api.deepseek.com`, and the paths already carry no
    /// version, so a configured `/v1` suffix is accepted and dropped rather than added back.
    fn origin(&self) -> &str {
        let url = self.base_url.trim().trim_end_matches('/');
        url.strip_suffix("/v1").unwrap_or(url)
    }

    fn client(&self) -> Result<http::Client, LlmError> {
        provider_client(self.origin(), &self.proxy)
    }

    /// The request options, including the credential when one is configured.
    ///
    /// A bearer token is only ever sent over TLS or to this machine. Sending it to a plaintext remote
    /// address would be a downgrade this adapter refuses, whatever the owner typed.
    fn options(&self, stream: bool) -> Result<http::RequestOptions, LlmError> {
        let mut options = http::RequestOptions::new();
        if stream {
            options = options
                .accept("text/event-stream")
                .map_err(LlmError::from_http)?;
        }
        if let Some(key) = &self.api_key {
            let target = http::Target::parse(self.origin()).map_err(LlmError::from_http)?;
            if !target.is_loopback() && !target.is_tls() {
                return Err(LlmError::new(
                    "a DeepSeek credential needs HTTPS, or a loopback fixture",
                ));
            }
            options = options
                .header("Authorization", &format!("Bearer {key}"))
                .map_err(LlmError::from_http)?;
        }
        Ok(options)
    }

    /// One read-only GET, bounded and cancellable.
    fn get(&self, path: &str, control: &StreamControl) -> Result<Value, LlmError> {
        let client = self.client()?;
        let options = self
            .options(false)?
            .content_type("application/json")
            .map_err(LlmError::from_http)?;
        let budget = http::Budget::new(self.timeout.min(Duration::from_secs(10)));
        let response = client
            .send("GET", path, None, &options, budget, control)
            .map_err(LlmError::from_http)?
            .complete(1024 * 1024)
            .map_err(LlmError::from_http)?;
        if !response.is_success() {
            return Err(LlmError::from_response(response, path));
        }
        serde_json::from_str(&response.body)
            .map_err(|_| LlmError::new("the provider answered with something that is not JSON"))
    }

    /// Read the account's balance. Read-only: nothing is topped up, consumed or reset.
    pub fn balance(&self, control: &StreamControl) -> Result<Balance, LlmError> {
        let value = self.get(BALANCE_PATH, control)?;
        Ok(parse_balance(&value))
    }

    fn chat_payload(
        &self,
        request: &ChatRequest,
        stream: bool,
    ) -> Result<(String, http::RequestOptions), LlmError> {
        if request.requested_runtime_context.is_some() || request.max_output_tokens == Some(0) {
            return Err(LlmError::new(
                "invalid DeepSeek generation limit or runtime context",
            ));
        }
        let mut body = openai_chat::request_body(request, stream);
        if stream {
            // The documented streaming shape reports usage in a final chunk when asked for it.
            body["stream_options"] = serde_json::json!({"include_usage": true});
        }
        let options = self
            .options(stream)?
            .content_type("application/json")
            .map_err(LlmError::from_http)?;
        Ok((body.to_string(), options))
    }

    /// Complete one chat request, streaming or not.
    fn complete(
        &self,
        request: &ChatRequest,
        stream: bool,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        let (body, options) = self.chat_payload(request, stream)?;
        let mut budget = http::Budget::new(self.generation_timeout.unwrap_or(self.timeout));
        if stream {
            budget.timeout = Duration::from_secs(3_600);
        }
        let limit = budget.response_bytes;
        let mut response = self
            .client()?
            .send("POST", CHAT_PATH, Some(&body), &options, budget, control)
            .map_err(LlmError::from_http)?;
        if !response.is_success() {
            let error = response.complete(limit).map_err(LlmError::from_http)?;
            return Err(LlmError::from_response(error, CHAT_PATH));
        }
        if !stream {
            let body = response.complete(limit).map_err(LlmError::from_http)?.body;
            return openai_chat::Completion::new(&request.model).plain(&body);
        }
        Self::collect_stream(&request.model, control, on_event, |sink| {
            response
                .for_each_line(limit, sink)
                .map_err(LlmError::from_http)
        })
    }

    fn collect_stream(
        model: &str,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
        read: impl FnOnce(
            &mut dyn FnMut(&str) -> Result<http::LineAction, http::HttpError>,
        ) -> Result<(), LlmError>,
    ) -> Result<ChatReply, LlmError> {
        let mut completion = openai_chat::Completion::new(model);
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
        failure.map_or_else(|| completion.finish(), Err)
    }
}

impl Provider for DeepSeekProvider {
    fn kind(&self) -> &'static str {
        "deepseek"
    }

    fn base_url(&self) -> &str {
        self.origin()
    }

    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        let value = self.get(MODELS_PATH, &StreamControl::default())?;
        Ok(parse_models(&value))
    }

    fn model_details(&self, model: &str) -> Result<Option<crate::ModelDetails>, LlmError> {
        // A hosted model never has local weights, and this adapter does not claim to know more than
        // its discovery answer states.
        let Some(listed) = self
            .list_models()?
            .into_iter()
            .find(|candidate| candidate.id == model)
        else {
            return Ok(None);
        };
        Ok(Some(crate::ModelDetails {
            capabilities: listed.capabilities,
            local_weights: false,
        }))
    }

    fn generation_capabilities(&self, model: &str) -> Result<GenerationCapabilities, LlmError> {
        let value = self.get(MODELS_PATH, &StreamControl::default())?;
        Ok(parse_generation(&value, model))
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        let control = StreamControl::default();
        self.complete(request, false, &control, &mut |_| {})
    }

    fn chat_stream(
        &self,
        request: &ChatRequest,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<ChatReply, LlmError> {
        let control = StreamControl::default();
        self.complete(request, true, &control, &mut |event| {
            if let StreamEvent::Text(piece) = event {
                on_chunk(piece);
            }
        })
    }

    fn chat_stream_controlled(
        &self,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        self.complete(request, true, control, on_event)
    }

    fn chat_reviewed(
        &self,
        access: &rc_network::egress::InferenceAccess,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        let body =
            crate::reviewed_request_body(rc_core::providers::ProviderKind::DeepSeek, request)?;
        let options = self
            .options(true)?
            .content_type("application/json")
            .map_err(LlmError::from_http)?;
        let response = super::reviewed_stream(
            access,
            self,
            request,
            &body,
            self.proxy.clone(),
            &options,
            control,
        )?;
        Self::collect_stream(&request.model, control, on_event, |sink| {
            response
                .for_each_line(sink)
                .map_err(|error| LlmError::new(error.to_string()))
        })
    }

    fn is_available(&self) -> bool {
        // A read-only discovery request is the only honest check: it costs nothing and it answers
        // the question the caller is asking.
        self.list_models().is_ok()
    }
}

/// Read `/models` into the crate's model shape.
///
/// Only documented fields are read. A model the provider does not name is dropped rather than
/// invented, and a capability is reported only when the provider's own metadata states it.
pub fn parse_models(value: &Value) -> Vec<Model> {
    let Some(items) = value["data"].as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let id = item["id"].as_str().filter(|id| !id.is_empty())?.to_string();
            let mut capabilities = vec!["completion".to_string()];
            let text = item.to_string().to_ascii_lowercase();
            if text.contains("\"tools\"") || text.contains("\"tool_calls\"") {
                capabilities.push("tools".to_string());
            }
            if matches!(reasoning_support(item), Support::Available(_))
                || text.contains("\"thinking\"")
                || text.contains("\"reasoning\"")
            {
                capabilities.push("thinking".to_string());
            }
            Some(Model {
                digest: None,
                id,
                // A hosted model occupies no local disk, and the provider does not state a size.
                size: None,
                parameters: item["parameters"].as_str().map(str::to_string),
                capabilities,
                context_tokens: advertised_context(item),
            })
        })
        .collect()
}

/// Read the context and output limits the provider states for one model.
///
/// A limit the provider did not state stays unknown: nothing is inferred from a model name.
pub fn parse_generation(value: &Value, model: &str) -> GenerationCapabilities {
    let Some(items) = value["data"].as_array() else {
        return GenerationCapabilities::default();
    };
    let Some(item) = items.iter().find(|item| item["id"] == model) else {
        return GenerationCapabilities::default();
    };
    let max_generated = [
        item["max_output_tokens"].as_u64(),
        item["limits"]["output"].as_u64(),
        item["output_limit"].as_u64(),
    ]
    .into_iter()
    .flatten()
    .filter_map(NonZeroU64::new)
    .min();
    GenerationCapabilities {
        effective_context: advertised_context(item).map(|tokens| ContextCapacity {
            tokens,
            source: ContextSource::ProviderReported,
        }),
        runtime_context: Support::Unavailable,
        max_generated,
        // Whether thinking can be steered is a per-deployment fact; the adapter reports what the
        // metadata states and nothing else.
        reasoning: reasoning_support(item),
        ..GenerationCapabilities::default()
    }
}

/// The documented `effort` object, which is where this provider states its thinking controls.
///
/// `supported_levels` lists the values `reasoning_effort` accepts, and documents that `none` — which
/// turns thinking off — is deliberately *not* among them. Its presence is therefore the statement
/// that reasoning can be disabled, which is why [`ReasoningOptions::off`] is set from the documented
/// parameter rather than from a guess.
///
/// Two things are deliberately not invented. The list is a *display order*, not an effort ranking,
/// so no `lowest_effort` is derived from it. And `default_level` is documented to be one of the
/// supported levels; a server that names a level outside its own list is not trusted with it, since
/// offering a level the model may reject would turn a server bug into an apparent bug here.
///
/// The older `reasoning_effort` and `thinking` fields are still honoured when present and empty:
/// they say that reasoning exists without saying which levels it has, which is a different statement
/// from "there is no reasoning".
fn reasoning_support(item: &Value) -> Support<ReasoningOptions> {
    let effort = &item["effort"];
    let levels: Vec<String> = effort["supported_levels"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|level| level.as_str())
                .filter(|level| !level.trim().is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if !levels.is_empty() {
        let default = effort["default_level"]
            .as_str()
            .filter(|level| levels.iter().any(|supported| supported == level))
            .map(|level| ReasoningControl::Effort(level.to_owned()));
        return Support::Available(ReasoningOptions {
            // `reasoning_effort: none` is documented as turning thinking mode off.
            off: true,
            on: true,
            efforts: levels,
            lowest_effort: None,
            budget: None,
            default,
        });
    }
    if item["reasoning_effort"].is_null() && item["thinking"].is_null() {
        Support::Unavailable
    } else {
        Support::Available(ReasoningOptions::default())
    }
}

fn advertised_context(item: &Value) -> Option<NonZeroU64> {
    [
        item["context_window"].as_u64(),
        item["context_length"].as_u64(),
        item["max_context_tokens"].as_u64(),
        item["limits"]["context"].as_u64(),
    ]
    .into_iter()
    .flatten()
    .filter_map(NonZeroU64::new)
    .min()
}

/// Read `/user/balance` into the balance shape.
pub fn parse_balance(value: &Value) -> Balance {
    let lines = value["balance_infos"]
        .as_array()
        .map(|lines| {
            lines
                .iter()
                .filter_map(|line| {
                    let currency = line["currency"].as_str().filter(|text| !text.is_empty())?;
                    let total = line["total_balance"].as_str().unwrap_or_default();
                    Some(BalanceLine {
                        currency: currency.to_string(),
                        total: total.to_string(),
                        granted: line["granted_balance"].as_str().map(str::to_string),
                        topped_up: line["topped_up_balance"].as_str().map(str::to_string),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Balance {
        // An answer that does not state availability is not read as available.
        available: value["is_available"].as_bool().unwrap_or(false),
        lines,
    }
}

#[cfg(test)]
mod tests;
