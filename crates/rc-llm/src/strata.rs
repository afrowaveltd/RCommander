//! Optional Strata inference over its documented Chat Completions endpoint.

use crate::{
    ChatReply, ChatRequest, LlmError, Model, ModelDetails, Provider, StreamControl, StreamEvent,
    http, openai_chat, provider_client,
};
use rc_core::generation::{
    ContextCapacity, ContextSource, GenerationCapabilities, ReasoningControl, ReasoningOptions,
    Support,
};
use rc_network::egress::InferenceAccess;
use serde_json::{Value, json};
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

const CHAT_PATH: &str = "/v1/chat/completions";

#[derive(Clone)]
pub struct StrataProvider {
    base_url: String,
    proxy: http::ProxySettings,
    timeout: Duration,
    generation_timeout: Option<Duration>,
    api_key: Option<String>,
    last_surface: Arc<AtomicU8>,
}

impl std::fmt::Debug for StrataProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StrataProvider")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl StrataProvider {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            proxy: http::ProxySettings::default(),
            timeout: crate::DEFAULT_TIMEOUT,
            generation_timeout: None,
            api_key: None,
            last_surface: Arc::new(AtomicU8::new(0)),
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

    fn origin(&self) -> &str {
        let url = self.base_url.trim().trim_end_matches('/');
        url.strip_suffix("/v1").unwrap_or(url)
    }

    fn client(&self) -> Result<http::Client, LlmError> {
        provider_client(self.origin(), &self.proxy)
    }

    fn options(&self, authenticated: bool, stream: bool) -> Result<http::RequestOptions, LlmError> {
        let mut options = http::RequestOptions::new();
        if stream {
            options = options
                .accept("text/event-stream")
                .map_err(LlmError::from_http)?;
        }
        if authenticated && let Some(key) = &self.api_key {
            let target = http::Target::parse(self.origin()).map_err(LlmError::from_http)?;
            if !target.is_loopback() && !target.is_tls() {
                return Err(LlmError::new(
                    "Strata credentials require loopback or HTTPS",
                ));
            }
            options = options
                .header("Authorization", &format!("Bearer {key}"))
                .map_err(LlmError::from_http)?;
        }
        Ok(options)
    }

    fn metadata(
        &self,
        client: &http::Client,
        path: &str,
        control: &StreamControl,
        optional: bool,
    ) -> Result<Option<Value>, LlmError> {
        // The unprotected health check identifies the configured service before
        // a credential is attached to any request at that address.
        let opts = self.options(path != "/health", false)?;
        let budget = http::Budget::new(self.timeout.min(Duration::from_secs(5)));
        let response = client
            .send("GET", path, None, &opts, budget, control)
            .map_err(LlmError::from_http)?
            .complete(256 * 1024)
            .map_err(LlmError::from_http)?;
        if optional && response.status == 404 {
            return Ok(None);
        }
        if !response.is_success() {
            return Err(LlmError::from_response(response, path));
        }
        serde_json::from_str(&response.body)
            .map(Some)
            .map_err(|_| LlmError::new("invalid Strata metadata response"))
    }

    /// Probe `/health`. `Ok(None)` means the endpoint is not a Strata engine's health
    /// endpoint (for example a Strata desktop host, which serves `/api/health` and
    /// `/v1`); `Ok(Some(value))` is a confirmed Strata engine health document.
    fn probe_health(
        &self,
        client: &http::Client,
        control: &StreamControl,
    ) -> Result<Option<Value>, LlmError> {
        let opts = self.options(false, false)?;
        let budget = http::Budget::new(self.timeout.min(Duration::from_secs(5)));
        let response = client
            .send("GET", "/health", None, &opts, budget, control)
            .map_err(LlmError::from_http)?
            .complete(256 * 1024)
            .map_err(LlmError::from_http)?;
        if response.status == 404 || response.status == 405 {
            return Ok(None);
        }
        if !response.is_success() {
            return Err(LlmError::from_response(response, "/health"));
        }
        let Ok(value) = serde_json::from_str::<Value>(&response.body) else {
            return Ok(None);
        };
        if value["status"] != "ok" || value["service"] != "strata" {
            return Err(LlmError::new(
                "the configured endpoint did not identify itself as Strata",
            ));
        }
        Ok(Some(value))
    }

    /// Observation through a Strata desktop host's OpenAI-compatible `/v1` surface.
    /// The desktop host exposes `/v1/models` entries (`owned_by: "strata"`,
    /// `status.value: "loaded"`) and forwards chat directly to the local engine, but it
    /// does not serve the engine-only `/health` or `/props` documents. Only fields the
    /// list actually reports are used; tool calling and reasoning stay unconfirmed
    /// unless the direct engine endpoint provides `/props` evidence.
    fn host_observations(
        &self,
        client: &http::Client,
        control: &StreamControl,
    ) -> Result<Vec<Observation>, LlmError> {
        let listed = self
            .metadata(client, "/v1/models", control, false)?
            .unwrap_or(Value::Null);
        if listed["object"] != "list" {
            return Err(LlmError::new(
                "the configured endpoint did not return a Strata model list",
            ));
        }
        let loopback = http::Target::parse(self.origin()).is_ok_and(|target| target.is_loopback());
        let mut out = Vec::new();
        for entry in listed["data"].as_array().into_iter().flatten() {
            if entry["owned_by"] != "strata" || entry["status"]["value"] != "loaded" {
                continue;
            }
            let Some(name) = entry["id"].as_str().filter(|name| !name.is_empty()) else {
                continue;
            };
            if out
                .iter()
                .any(|existing: &Observation| existing.name == name)
            {
                continue;
            }
            let context = [
                entry["context_length"].as_u64(),
                entry["meta"]["n_ctx"].as_u64(),
                entry["max_context_length"].as_u64(),
            ]
            .into_iter()
            .flatten()
            .filter_map(NonZeroU64::new)
            .min();
            let max_generated = entry["limit"]["output"].as_u64().and_then(NonZeroU64::new);
            let capabilities = GenerationCapabilities {
                effective_context: context.map(|tokens| ContextCapacity {
                    tokens,
                    source: ContextSource::ProviderReported,
                }),
                runtime_context: Support::Unavailable,
                max_generated,
                ..GenerationCapabilities::default()
            };
            out.push(Observation {
                name: name.to_string(),
                tools: false,
                local_weights: loopback,
                capabilities,
            });
        }
        Ok(out)
    }

    fn engine_observations(
        &self,
        client: &http::Client,
        control: &StreamControl,
    ) -> Result<Option<Vec<Observation>>, LlmError> {
        let Some(health) = self.probe_health(client, control)? else {
            return Ok(None);
        };
        if health["loaded"] != true {
            return Ok(Some(Vec::new()));
        }
        let name = health["model"]
            .as_str()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| LlmError::new("Strata did not report a loaded model"))?;
        let listed = self.metadata(client, "/v1/models", control, true)?;
        let listed_model = if let Some(listed) = &listed {
            let item = listed["data"].as_array().and_then(|items| {
                items.iter().find(|item| {
                    item["id"] == name
                        && item["owned_by"] == "strata"
                        && item["status"]["value"] == "loaded"
                })
            });
            Some(item.ok_or_else(|| {
                LlmError::new("the loaded Strata model was not confirmed by its catalogue")
            })?)
        } else {
            None
        };
        let props = self
            .metadata(client, "/props", control, true)?
            .unwrap_or(Value::Null);
        if props["model_alias"]
            .as_str()
            .is_some_and(|alias| alias != name)
            || props["is_sleeping"] == true
        {
            return Err(LlmError::new(
                "the loaded Strata model changed during discovery",
            ));
        }
        let version = props["build_info"]
            .as_str()
            .and_then(|info| info.strip_prefix("Strata "));
        let local_weights = listed_model.is_some()
            && props["model_alias"] == name
            && props["is_sleeping"] == false
            && version.is_some()
            && props["model_path"]
                .as_str()
                .is_some_and(|path| !path.is_empty())
            && http::Target::parse(self.origin()).is_ok_and(|target| target.is_loopback());
        let context = [
            health["max_context"].as_u64(),
            listed_model.and_then(|model| model["context_length"].as_u64()),
            props["default_generation_settings"]["n_ctx"].as_u64(),
        ]
        .into_iter()
        .flatten()
        .filter_map(NonZeroU64::new)
        .min();
        let max_generated = listed_model
            .and_then(|model| model["limit"]["output"].as_u64())
            .and_then(NonZeroU64::new);
        let caps = &props["chat_template_caps"];
        let tools = caps["supports_tools"] == true && caps["supports_tool_calls"] == true;
        let capabilities = GenerationCapabilities {
            effective_context: context.map(|tokens| ContextCapacity {
                tokens,
                source: ContextSource::ProviderReported,
            }),
            runtime_context: Support::Unavailable,
            max_generated,
            reasoning: reasoning_support(
                health.get("family"),
                props["chat_template"].as_str().unwrap_or_default(),
                max_generated.or(context),
            ),
            ..GenerationCapabilities::default()
        };
        Ok(Some(vec![Observation {
            name: name.into(),
            tools,
            local_weights,
            capabilities,
        }]))
    }

    fn observations(
        &self,
        client: &http::Client,
        control: &StreamControl,
    ) -> Result<Vec<Observation>, LlmError> {
        if let Some(engine) = self.engine_observations(client, control)? {
            self.last_surface.store(1, Ordering::Release);
            return Ok(engine);
        }
        let host = self.host_observations(client, control)?;
        self.last_surface.store(2, Ordering::Release);
        Ok(host)
    }

    fn exact(
        &self,
        client: &http::Client,
        control: &StreamControl,
        wanted: &str,
    ) -> Result<Observation, LlmError> {
        self.observations(client, control)?
            .into_iter()
            .find(|observed| observed.name == wanted)
            .ok_or_else(|| LlmError::new("the selected Strata model is not loaded"))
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
                "invalid Strata generation limit or runtime context",
            ));
        }
        let client = self.client()?;
        let observation = self.exact(&client, control, &request.model)?;
        if !request.tools.is_empty() && !observation.tools {
            return Err(LlmError::new(
                "tool calling was not confirmed by the Strata template",
            ));
        }
        let mut body = openai_chat::request_body(request, stream);
        set_reasoning(
            &mut body,
            request.reasoning.as_ref(),
            &observation.capabilities.reasoning,
        )?;
        if stream {
            body["stream_options"] = json!({"include_usage":true});
        }
        let options = self
            .options(true, stream)?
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

struct Observation {
    name: String,
    tools: bool,
    local_weights: bool,
    capabilities: GenerationCapabilities,
}

impl Observation {
    fn capabilities(&self) -> Vec<String> {
        let mut result = vec!["completion".into()];
        if self.tools {
            result.push("tools".into());
        }
        if matches!(self.capabilities.reasoning, Support::Available(_)) {
            result.push("thinking".into());
        }
        result
    }
}

impl Provider for StrataProvider {
    fn kind(&self) -> &'static str {
        "strata"
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn chat_reviewed(
        &self,
        access: &InferenceAccess,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        let body = crate::reviewed_request_body(rc_core::providers::ProviderKind::Strata, request)?;
        let options = self
            .options(true, true)?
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
        let reply = Self::collect_stream(&request.model, control, on_event, |sink| {
            response
                .for_each_line(sink)
                .map_err(|error| LlmError::new(error.to_string()))
        })?;
        super::reviewed_reply(rc_core::providers::ProviderKind::Strata, request, reply)
    }

    fn last_surface(&self) -> Option<crate::ProviderSurface> {
        match self.last_surface.load(Ordering::Acquire) {
            1 => Some(crate::ProviderSurface::DirectEngine),
            2 => Some(crate::ProviderSurface::DesktopHost),
            _ => None,
        }
    }

    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        let client = self.client()?;
        let observations = self.observations(&client, &StreamControl::default())?;
        Ok(observations
            .into_iter()
            .map(|one| Model {
                digest: None,
                capabilities: one.capabilities(),
                id: one.name,
                size: None,
                parameters: None,
                context_tokens: None,
            })
            .collect())
    }

    fn model_details(&self, model: &str) -> Result<Option<ModelDetails>, LlmError> {
        let evidence = self.exact(&self.client()?, &StreamControl::default(), model)?;
        Ok(Some(ModelDetails {
            capabilities: evidence.capabilities(),
            local_weights: evidence.local_weights,
        }))
    }

    fn generation_capabilities(&self, model: &str) -> Result<GenerationCapabilities, LlmError> {
        Ok(self
            .exact(&self.client()?, &StreamControl::default(), model)?
            .capabilities)
    }

    fn model_loaded(&self, model: &str) -> Result<Option<bool>, LlmError> {
        let client = self.client()?;
        Ok(Some(
            self.observations(&client, &StreamControl::default())?
                .iter()
                .any(|observation| observation.name == model),
        ))
    }

    fn model_context_tokens(&self, model: &str) -> Result<Option<u64>, LlmError> {
        Ok(self
            .generation_capabilities(model)?
            .effective_context
            .map(|value| value.tokens.get()))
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
        self.complete(request, true, control, on_event)
    }
}

fn reasoning_support(
    family: Option<&Value>,
    template: &str,
    budget: Option<NonZeroU64>,
) -> Support<ReasoningOptions> {
    // The served template decides what a request setting means: it renders the
    // effort instructions and rejects a value it does not know. A build number is
    // not evidence about a dialect — one engine build can serve the same protocol
    // as another — so only the template is read here. Other reported families have
    // their own dialect (separate effort vocabularies) and stay unverified.
    let standard =
        matches!(family, Some(Value::Null)) || family.and_then(Value::as_str) == Some("qwen36");
    if !standard || !template.contains("reasoning_effort") {
        return Support::Unknown;
    }
    // The verified dialect accepts these names. `high` is the route's word for the
    // template's highest effort, so the levels it renders are offered by that name.
    Support::Available(ReasoningOptions {
        off: template.contains("enable_thinking"),
        efforts: ["low", "medium", "high"]
            .into_iter()
            .map(str::to_string)
            .collect(),
        lowest_effort: Some("low".into()),
        budget: budget.map(|limit| NonZeroU64::MIN..=limit),
        ..ReasoningOptions::default()
    })
}

fn set_reasoning(
    body: &mut Value,
    choice: Option<&ReasoningControl>,
    support: &Support<ReasoningOptions>,
) -> Result<(), LlmError> {
    let Some(choice) = choice else {
        return Ok(());
    };
    if let Support::Available(options) = support {
        match choice {
            ReasoningControl::Off if options.off => body["reasoning_effort"] = json!("none"),
            ReasoningControl::Effort(level) if options.efforts.contains(level) => {
                body["reasoning_effort"] = json!(level)
            }
            ReasoningControl::Budget(amount)
                if options
                    .budget
                    .as_ref()
                    .is_some_and(|range| range.contains(amount)) =>
            {
                body["reasoning_budget_tokens"] = json!(amount);
            }
            _ => {
                return Err(LlmError::new(
                    "the selected Strata model does not advertise this reasoning control",
                ));
            }
        }
        return Ok(());
    }
    Err(LlmError::new(
        "the selected Strata model does not advertise this reasoning control",
    ))
}
