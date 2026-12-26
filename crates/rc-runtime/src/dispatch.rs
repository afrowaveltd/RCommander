//! Admitted, ledger-backed model dispatch.
//!
//! This is the first vertical of the headless runtime: one request, checked against the owner's
//! catalogue, admitted against the owner's budget, reserved in the durable ledger, dispatched
//! through a [`Backend`], and reconciled against what the provider reported. The backend is a
//! trait so the whole path is testable with no socket, and `rc-llm` supplies the real one.

use rc_core::admission::{self, Admission, Refusal, Requirement};
use rc_core::generation::{GenerationCapabilities, GenerationError, ResolvedGeneration};
use rc_core::model_catalog::{Capability, ModelCatalog};
use rc_core::providers::{self, ProviderKind, ResolveError, ResolvedModel};
use rc_core::quota::{LedgerError, QuotaLedger};
use rc_llm::{ChatReply, ChatRequest, LlmError, Message, ProviderNotice};
use std::collections::BTreeSet;
use std::num::NonZeroU64;

/// Output reserve used when the catalogue does not state one for the model.
///
/// A reservation is estimated input plus *the whole possible output*, and a client that does not
/// know the limit has to name something; this is the documented default rather than a promise
/// about any provider.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 1024;

/// One request for a model, before anything has been decided about it.
#[derive(Clone, Debug, PartialEq)]
pub struct DispatchRequest {
    /// Stable id of this attempt; it names the reservation and therefore the receipt. A retry uses
    /// a new id, because the ledger must not confuse two attempts.
    pub request_id: String,
    /// Catalogue model id, never a provider model name.
    pub model_id: String,
    pub messages: Vec<Message>,
    /// The caller's estimate of the prompt; an estimate is all a client can honestly claim.
    pub prompt_tokens: u64,
    /// Maximum output the answer may use, reserved in full before dispatch.
    pub max_output_tokens: u64,
    pub temperature: Option<f32>,
    /// Optional native thinking preference, passed through without changing
    /// the routing decision or the reserved generation allowance.
    pub think: Option<bool>,
    generation: Option<ResolvedGeneration>,
    /// Workload/role the owner's routing preferences are keyed by.
    pub task: String,
    /// Capabilities the workload requires.
    pub requires: BTreeSet<Capability>,
    /// Whether this request's data may be sent to a provider the device does not host.
    pub allow_remote: bool,
    /// Tools the model may ask for. Offered to every round of one answer, so a tool result can be
    /// followed by another call.
    pub tools: Vec<rc_llm::ToolSpec>,
}

impl DispatchRequest {
    /// A plain text request. Local data stays local until the caller says otherwise.
    pub fn new(
        request_id: impl Into<String>,
        model_id: impl Into<String>,
        messages: Vec<Message>,
        prompt_tokens: u64,
        max_output_tokens: u64,
    ) -> DispatchRequest {
        DispatchRequest {
            request_id: request_id.into(),
            model_id: model_id.into(),
            messages,
            prompt_tokens,
            max_output_tokens,
            temperature: None,
            think: None,
            generation: None,
            task: "default".into(),
            requires: [Capability::Text].into_iter().collect(),
            allow_remote: false,
            tools: Vec::new(),
        }
    }

    pub fn with_generation(mut self, generation: ResolvedGeneration) -> Self {
        self.generation = Some(generation);
        self
    }

    fn output_limit(&self) -> u64 {
        self.generation
            .as_ref()
            .and_then(|generation| generation.max_generated)
            .map_or(self.max_output_tokens, |limit| {
                self.max_output_tokens.min(limit.get())
            })
    }

    /// The tokens this request may consume: the estimate plus the whole output reserve.
    pub fn reservation_tokens(&self) -> u64 {
        self.prompt_tokens.saturating_add(self.output_limit())
    }
}

/// What happened to the allowance and where the answer came from.
///
/// This is the evidence the status line, the audit trail and the review show: which connection
/// answered, whether that was somebody else's machine, how much was held and what was booked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub request_id: String,
    pub model_id: String,
    pub connection_id: String,
    pub provider_model: String,
    /// True when the connection is not the device itself, so the data left the machine.
    pub remote: bool,
    /// Tokens held before dispatch.
    pub reserved: u64,
    /// Tokens booked afterwards; `None` when nothing was written to the ledger.
    pub charged: Option<u64>,
    /// True when the provider reported no usable usage and the reservation was charged in full.
    pub usage_missing: bool,
    /// Usage the provider reported, when it reported all of it.
    pub reported_tokens: Option<u64>,
    /// Set when the ledger could not be written after the call: the answer is real, the accounting
    /// of it is not durable yet.
    pub save_error: Option<String>,
}

impl Receipt {
    fn new(request: &DispatchRequest, resolved: &ResolvedModel, reserved: u64) -> Receipt {
        Receipt {
            request_id: request.request_id.clone(),
            model_id: resolved.model_id.clone(),
            connection_id: resolved.connection_id.clone(),
            provider_model: resolved.provider_model.clone(),
            remote: !resolved.local,
            reserved,
            charged: None,
            usage_missing: false,
            reported_tokens: None,
            save_error: None,
        }
    }

    /// Fold one more request of the same answer into this receipt.
    ///
    /// A continued answer is several requests, so the note that reports what it cost has to report
    /// all of them. Summing is only honest for the fields that are counts: the provider, connection
    /// and model are the ones the first round established, and the request identity stays the first
    /// round's, which is what the dispatch intent was persisted under.
    pub fn absorb(&mut self, other: &Receipt) {
        self.reserved = self.reserved.saturating_add(other.reserved);
        self.charged = match (self.charged, other.charged) {
            (Some(mine), Some(theirs)) => Some(mine.saturating_add(theirs)),
            _ => None,
        };
        self.reported_tokens = match (self.reported_tokens, other.reported_tokens) {
            (Some(mine), Some(theirs)) => Some(mine.saturating_add(theirs)),
            _ => None,
        };
        // One request whose usage the provider did not state makes the whole sum an estimate, and
        // the note must say so rather than present a mixed total as measured.
        self.usage_missing |= other.usage_missing;
        if self.save_error.is_none() {
            self.save_error.clone_from(&other.save_error);
        }
    }
}

/// The answer of [`Dispatcher::dispatch`].
#[derive(Clone, Debug, PartialEq)]
pub enum DispatchOutcome {
    /// The model answered. `receipt` says what it cost and which connection produced it.
    Answered { reply: ChatReply, receipt: Receipt },
    /// Admission refused, so nothing was reserved and no backend was called.
    Refused { refusal: Refusal },
    /// The catalogue model could not be turned into a dialable connection.
    Unresolvable { error: ResolveError },
    /// A resolved preference no longer fits the dispatch ceiling.
    InvalidGeneration { error: GenerationError },
    /// A limit refused the reservation itself. Admission normally catches this first; the variant
    /// exists so a race can never be silently ignored.
    NotReserved { error: LedgerError },
    /// The dispatch intent could not be persisted, so the request was never sent.
    NotPersisted { error: String },
    /// The provider said "later". Nothing was generated, so nothing is charged, and the announced
    /// delay is recorded per scope so the next attempt waits instead of retrying into the wall.
    RateLimited {
        scope: String,
        until: i64,
        notice: ProviderNotice,
        receipt: Receipt,
    },
    /// The request may have been processed: the reservation is charged in full.
    Failed {
        error: String,
        notice: Option<ProviderNotice>,
        transport: Option<rc_llm::http::HttpErrorKind>,
        receipt: Receipt,
    },
}

impl DispatchOutcome {
    pub fn is_answered(&self) -> bool {
        matches!(self, DispatchOutcome::Answered { .. })
    }

    /// The answer text, when there is one.
    pub fn content(&self) -> Option<&str> {
        match self {
            DispatchOutcome::Answered { reply, .. } => Some(&reply.content),
            _ => None,
        }
    }

    /// The evidence, whenever a model was resolved.
    pub fn receipt(&self) -> Option<&Receipt> {
        match self {
            DispatchOutcome::Answered { receipt, .. }
            | DispatchOutcome::RateLimited { receipt, .. }
            | DispatchOutcome::Failed { receipt, .. } => Some(receipt),
            _ => None,
        }
    }
}

/// The only thing the dispatcher needs from a model client.
///
/// A trait rather than a concrete provider, so the whole path — refusal, reservation, crash
/// reconciliation, rate-limit handling — is testable without a socket, and so a future transport
/// (a different provider family, an external runtime) plugs in here.
pub trait Backend: Send + Sync {
    /// Ask `resolved` for an answer. The provider model name is already in `request`.
    fn chat(&self, resolved: &ResolvedModel, request: &ChatRequest) -> Result<ChatReply, LlmError>;

    /// Positive evidence that this binding loads its weights on the provider's host.
    fn has_local_weights(&self, _resolved: &ResolvedModel) -> bool {
        false
    }

    /// Preserve connection failures for callers that can offer a reviewed local-engine start.
    fn verify_local_weights(&self, resolved: &ResolvedModel) -> Result<bool, LlmError> {
        Ok(self.has_local_weights(resolved))
    }

    /// Query capability evidence for a resolved binding on an already permitted transport.
    fn generation_capabilities(
        &self,
        _resolved: &ResolvedModel,
    ) -> Result<GenerationCapabilities, LlmError> {
        Ok(GenerationCapabilities::default())
    }

    fn legacy_analysis_hint(&self, _resolved: &ResolvedModel) -> bool {
        false
    }

    /// Runtime context of an already loaded model, when known.
    fn model_context_tokens(&self, _resolved: &ResolvedModel) -> Option<u64> {
        None
    }

    /// Ask for an answer and hand every piece of it to `on_event` as it arrives.
    ///
    /// The default falls back to [`Self::chat`] and reports the whole answer as one chunk, so a
    /// backend that cannot stream still works — the caller just sees one big update. A cancelled
    /// `control` must stop the work and report a failure: the request is already on the wire, so
    /// the dispatcher charges it as it would charge any failure.
    fn chat_stream(
        &self,
        resolved: &ResolvedModel,
        request: &ChatRequest,
        control: &rc_llm::StreamControl,
        on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        if control.is_cancelled() {
            return Err(LlmError::new("request cancelled"));
        }
        let reply = self.chat(resolved, request)?;
        on_event(rc_llm::StreamEvent::Activity);
        on_event(rc_llm::StreamEvent::Text(&reply.content));
        Ok(reply)
    }
}

/// A backend shared by several workers: the app keeps one handle and hands clones to threads.
impl Backend for std::sync::Arc<dyn Backend> {
    fn chat(&self, resolved: &ResolvedModel, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        (**self).chat(resolved, request)
    }

    fn has_local_weights(&self, resolved: &ResolvedModel) -> bool {
        (**self).has_local_weights(resolved)
    }

    fn verify_local_weights(&self, resolved: &ResolvedModel) -> Result<bool, LlmError> {
        (**self).verify_local_weights(resolved)
    }

    fn generation_capabilities(
        &self,
        resolved: &ResolvedModel,
    ) -> Result<GenerationCapabilities, LlmError> {
        (**self).generation_capabilities(resolved)
    }

    fn legacy_analysis_hint(&self, resolved: &ResolvedModel) -> bool {
        (**self).legacy_analysis_hint(resolved)
    }

    fn model_context_tokens(&self, resolved: &ResolvedModel) -> Option<u64> {
        (**self).model_context_tokens(resolved)
    }

    fn chat_stream(
        &self,
        resolved: &ResolvedModel,
        request: &ChatRequest,
        control: &rc_llm::StreamControl,
        on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        (**self).chat_stream(resolved, request, control, on_event)
    }
}

#[derive(Clone, Default)]
pub struct ProviderCredentials(std::collections::BTreeMap<String, String>);

impl ProviderCredentials {
    pub fn insert(&mut self, slot: String, key: String) {
        self.0.insert(slot, key);
    }
}

impl std::fmt::Debug for ProviderCredentials {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.debug_struct("ProviderCredentials")
            .finish_non_exhaustive()
    }
}

/// The real backend, selected by the connection's provider kind.
#[derive(Clone, Debug, Default)]
pub struct LlmBackend {
    pub timeout: Option<std::time::Duration>,
    pub generation_timeout: Option<std::time::Duration>,
    pub proxy: rc_core::network::ProxySettings,
    pub credentials: ProviderCredentials,
    /// Last `stream_options` outcome reported by an adapter during a streaming call. This is
    /// host-side observation for capability verification, never a credential or prompt.
    pub last_stream_options:
        std::sync::Arc<std::sync::Mutex<Option<rc_core::provider_evidence::StreamOptionsOutcome>>>,
}

impl LlmBackend {
    /// Take the last streaming `stream_options` observation, leaving the slot empty.
    pub fn take_last_stream_options(
        &self,
    ) -> Option<rc_core::provider_evidence::StreamOptionsOutcome> {
        self.last_stream_options
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    pub fn provider(&self, resolved: &ResolvedModel) -> Box<dyn rc_llm::Provider> {
        if resolved.kind == ProviderKind::LocalMaxxer {
            return rc_llm::localmaxxer::shared_provider(
                &resolved.base_url,
                resolved.models_dir.as_deref().map(std::path::Path::new),
            );
        }
        let timeout = resolved
            .timeout_seconds
            .map(std::time::Duration::from_secs)
            .or(self.timeout);
        let generation_timeout = resolved
            .generation_timeout_seconds
            .map(std::time::Duration::from_secs)
            .or(self.generation_timeout);
        if resolved.kind == ProviderKind::OpenAiCompatible {
            let mut provider = rc_llm::OpenAiCompatibleProvider::new(&resolved.base_url)
                .with_proxy(self.proxy.clone())
                .with_streaming(resolved.streaming)
                // Inference never needs discovery or manual lists; those belong to connection
                // management. The connection identity and credential slot are unchanged.
                .with_dynamic_models(false);
            if let Some(timeout) = timeout {
                provider = provider.with_timeout(timeout);
            }
            if let Some(timeout) = generation_timeout {
                provider = provider.with_generation_timeout(timeout);
            }
            if let Some(key) = self.credentials.0.get(&providers::provider_secret_id(
                resolved.kind,
                &resolved.connection_id,
                &resolved.base_url,
            )) {
                provider = provider.with_api_key(key);
            }
            return Box::new(provider);
        }
        self.build_provider(
            resolved.kind,
            &resolved.connection_id,
            &resolved.base_url,
            timeout,
            generation_timeout,
        )
    }

    pub fn provider_for_connection(
        &self,
        connection: &rc_core::providers::ProviderConnection,
    ) -> Box<dyn rc_llm::Provider> {
        if connection.kind == ProviderKind::LocalMaxxer {
            return rc_llm::localmaxxer::shared_provider(
                connection.executable_path().unwrap_or(""),
                connection.models_directory().map(std::path::Path::new),
            );
        }
        let endpoint = providers::normalize_base_url(&connection.base_url)
            .unwrap_or_else(|_| connection.base_url.clone());
        if connection.kind == ProviderKind::OpenAiCompatible {
            let timeout = connection
                .timeout_seconds
                .filter(|seconds| *seconds > 0)
                .map(std::time::Duration::from_secs)
                .or(self.timeout);
            let generation_timeout = connection
                .generation_timeout_seconds
                .filter(|seconds| *seconds > 0)
                .map(std::time::Duration::from_secs)
                .or(self.generation_timeout);
            let mut provider = rc_llm::OpenAiCompatibleProvider::new(&endpoint)
                .with_proxy(self.proxy.clone())
                .with_dynamic_models(connection.dynamic_model_discovery())
                .with_manual_models(connection.manual_model_ids())
                .with_streaming(connection.streaming_enabled());
            if let Some(timeout) = timeout {
                provider = provider.with_timeout(timeout);
            }
            if let Some(timeout) = generation_timeout {
                provider = provider.with_generation_timeout(timeout);
            }
            if let Some(key) = self.credentials.0.get(&providers::provider_secret_id(
                connection.kind,
                &connection.id,
                &endpoint,
            )) {
                provider = provider.with_api_key(key);
            }
            return Box::new(provider);
        }
        self.build_provider(
            connection.kind,
            &connection.id,
            &endpoint,
            self.timeout,
            self.generation_timeout,
        )
    }

    fn build_provider(
        &self,
        kind: ProviderKind,
        id: &str,
        base_url: &str,
        timeout: Option<std::time::Duration>,
        generation_timeout: Option<std::time::Duration>,
    ) -> Box<dyn rc_llm::Provider> {
        match kind {
            ProviderKind::Ollama => {
                let mut provider =
                    rc_llm::OllamaProvider::new(base_url).with_proxy(self.proxy.clone());
                if let Some(timeout) = timeout {
                    provider = provider.with_timeout(timeout);
                }
                if let Some(timeout) = generation_timeout {
                    provider = provider.with_generation_timeout(timeout);
                }
                Box::new(provider)
            }
            ProviderKind::LlamaCpp => {
                let mut provider =
                    rc_llm::LlamaCppProvider::new(base_url).with_proxy(self.proxy.clone());
                if let Some(timeout) = timeout {
                    provider = provider.with_timeout(timeout);
                }
                if let Some(timeout) = generation_timeout {
                    provider = provider.with_generation_timeout(timeout);
                }
                Box::new(provider)
            }
            ProviderKind::Strata => {
                let mut provider =
                    rc_llm::StrataProvider::new(base_url).with_proxy(self.proxy.clone());
                if let Some(timeout) = timeout {
                    provider = provider.with_timeout(timeout);
                }
                if let Some(timeout) = generation_timeout {
                    provider = provider.with_generation_timeout(timeout);
                }
                if let Some(key) = self
                    .credentials
                    .0
                    .get(&providers::provider_secret_id(kind, id, base_url))
                {
                    provider = provider.with_api_key(key);
                }
                Box::new(provider)
            }
            ProviderKind::OpenAiCompatible => {
                let mut provider =
                    rc_llm::OpenAiCompatibleProvider::new(base_url).with_proxy(self.proxy.clone());
                if let Some(timeout) = timeout {
                    provider = provider.with_timeout(timeout);
                }
                if let Some(timeout) = generation_timeout {
                    provider = provider.with_generation_timeout(timeout);
                }
                if let Some(key) = self
                    .credentials
                    .0
                    .get(&providers::provider_secret_id(kind, id, base_url))
                {
                    provider = provider.with_api_key(key);
                }
                Box::new(provider)
            }
            ProviderKind::OllamaCloud => {
                // The hosted service speaks the native protocol, so the same client is used with a
                // credential and a hosted endpoint instead of a second implementation.
                let mut provider =
                    rc_llm::OllamaProvider::new(base_url).with_proxy(self.proxy.clone());
                if let Some(timeout) = timeout {
                    provider = provider.with_timeout(timeout);
                }
                if let Some(timeout) = generation_timeout {
                    provider = provider.with_generation_timeout(timeout);
                }
                if let Some(key) = self
                    .credentials
                    .0
                    .get(&providers::provider_secret_id(kind, id, base_url))
                {
                    provider = provider.with_api_key(key);
                }
                Box::new(provider)
            }
            ProviderKind::LocalMaxxer => {
                // Native IPC provider: it has no HTTP endpoint; the executable is the identity.
                rc_llm::localmaxxer::shared_provider(base_url, None)
            }
            ProviderKind::DeepSeek => {
                let mut provider =
                    rc_llm::DeepSeekProvider::new(base_url).with_proxy(self.proxy.clone());
                if let Some(timeout) = timeout {
                    provider = provider.with_timeout(timeout);
                }
                if let Some(timeout) = generation_timeout {
                    provider = provider.with_generation_timeout(timeout);
                }
                // The credential comes from the owner's encrypted store, keyed by kind, connection
                // and endpoint, so a key for one endpoint is never offered to another.
                if let Some(key) = self
                    .credentials
                    .0
                    .get(&providers::provider_secret_id(kind, id, base_url))
                {
                    provider = provider.with_api_key(key);
                }
                Box::new(provider)
            }
        }
    }

    /// Read one hosted connection's documented account readings.
    ///
    /// Both hosted kinds are read through their provider's own documented endpoint: DeepSeek's
    /// `/user/balance` and Ollama Cloud's `/api/balance`. Nothing is written, nothing is bought and
    /// nothing is reset: these are reads.
    pub fn hosted_balance(
        &self,
        connection: &providers::ProviderConnection,
        control: &rc_llm::StreamControl,
    ) -> Result<rc_llm::CloudBalance, String> {
        if connection.kind != ProviderKind::OllamaCloud {
            return Err("this connection is not an Ollama Cloud connection".to_string());
        }
        let endpoint = providers::normalize_base_url(&connection.base_url)
            .unwrap_or_else(|_| connection.base_url.clone());
        let mut provider = rc_llm::OllamaProvider::new(&endpoint).with_proxy(self.proxy.clone());
        if let Some(timeout) = self.timeout {
            provider = provider.with_timeout(timeout);
        }
        if let Some(key) = self.credentials.0.get(&providers::provider_secret_id(
            connection.kind,
            &connection.id,
            &endpoint,
        )) {
            provider = provider.with_api_key(key);
        }
        let client = provider.balance().map_err(|error| error.to_string())?;
        let _ = control;
        Ok(client)
    }

    /// A DeepSeek balance reader for one connection, when that connection is one.
    ///
    /// The balance is monetary evidence and nothing else: it is never converted into a token
    /// allowance, and this build never tops it up, resets it or buys credit.
    pub fn deepseek_balance(
        &self,
        connection: &providers::ProviderConnection,
        control: &rc_llm::StreamControl,
    ) -> Result<rc_llm::Balance, rc_llm::LlmError> {
        if connection.kind != ProviderKind::DeepSeek {
            return Err(rc_llm::LlmError::new(
                "this connection is not a DeepSeek connection",
            ));
        }
        let endpoint = providers::normalize_base_url(&connection.base_url)
            .unwrap_or_else(|_| connection.base_url.clone());
        let mut provider = rc_llm::DeepSeekProvider::new(&endpoint).with_proxy(self.proxy.clone());
        if let Some(timeout) = self.timeout {
            provider = provider.with_timeout(timeout);
        }
        if let Some(key) = self.credentials.0.get(&providers::provider_secret_id(
            connection.kind,
            &connection.id,
            &endpoint,
        )) {
            provider = provider.with_api_key(key);
        }
        provider.balance(control)
    }
}

impl Backend for LlmBackend {
    fn chat(&self, resolved: &ResolvedModel, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        self.provider(resolved).chat(request)
    }

    fn has_local_weights(&self, resolved: &ResolvedModel) -> bool {
        self.verify_local_weights(resolved).unwrap_or(false)
    }

    fn verify_local_weights(&self, resolved: &ResolvedModel) -> Result<bool, LlmError> {
        Self {
            timeout: Some(std::time::Duration::from_secs(3)),
            ..self.clone()
        }
        .provider(resolved)
        .model_details(&resolved.provider_model)
        .map(|details| details.is_some_and(|details| details.local_weights))
    }

    fn generation_capabilities(
        &self,
        resolved: &ResolvedModel,
    ) -> Result<GenerationCapabilities, LlmError> {
        Self {
            timeout: Some(std::time::Duration::from_secs(3)),
            ..self.clone()
        }
        .provider(resolved)
        .generation_capabilities(&resolved.provider_model)
    }

    fn legacy_analysis_hint(&self, resolved: &ResolvedModel) -> bool {
        self.provider(resolved).legacy_analysis_hint()
    }

    fn model_context_tokens(&self, resolved: &ResolvedModel) -> Option<u64> {
        Self {
            timeout: Some(std::time::Duration::from_secs(3)),
            ..self.clone()
        }
        .provider(resolved)
        .model_context_tokens(&resolved.provider_model)
        .ok()
        .flatten()
    }

    fn chat_stream(
        &self,
        resolved: &ResolvedModel,
        request: &ChatRequest,
        control: &rc_llm::StreamControl,
        on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        let provider = self.provider(resolved);
        let result = provider.chat_stream_controlled(request, control, on_event);
        if let Some(outcome) = provider.last_stream_options()
            && let Ok(mut slot) = self.last_stream_options.lock()
        {
            *slot = Some(outcome);
        }
        result
    }
}

/// Runs one request through resolve → admit → reserve → persist → call → reconcile.
#[derive(Clone, Debug)]
pub struct Dispatcher<B: Backend> {
    backend: B,
}

impl<B: Backend> Dispatcher<B> {
    pub fn new(backend: B) -> Dispatcher<B> {
        Dispatcher { backend }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Dispatch one request.
    ///
    /// `now` is Unix seconds, supplied by the caller so the whole path is deterministic. The ledger
    /// must have a path: its dispatch intent is persisted **before** the call, because an
    /// allowance that was taken and then lost to a crash must remain visible.
    ///
    /// This convenience holds `ledger` for the whole call. A caller that shares the ledger with
    /// another thread — the application's chat worker does, and the configuration window reads it —
    /// uses [`Self::admit`], [`Self::execute`] and [`Self::settle`] instead, so no mutex is held while
    /// a provider is generating.
    pub fn dispatch(
        &self,
        catalog: &ModelCatalog,
        ledger: &mut QuotaLedger,
        request: &DispatchRequest,
        now: i64,
    ) -> DispatchOutcome {
        self.run(catalog, ledger, request, now, &mut |resolved, chat| {
            self.backend.chat(resolved, chat)
        })
    }

    /// Dispatch one request and forward the answer as it arrives.
    ///
    /// Everything except the transport is identical to [`Self::dispatch`]: the same admission, the
    /// same reservation, the same conservative reconciliation. A cancelled stream is a failure for
    /// accounting purposes, because the request was already on the wire and may have produced
    /// output the provider will still bill.
    pub fn dispatch_stream(
        &self,
        catalog: &ModelCatalog,
        ledger: &mut QuotaLedger,
        request: &DispatchRequest,
        control: &rc_llm::StreamControl,
        on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
        now: i64,
    ) -> DispatchOutcome {
        let backend = &self.backend;
        self.run(catalog, ledger, request, now, &mut |resolved, chat| {
            backend.chat_stream(resolved, chat, control, on_event)
        })
    }

    /// The shared path: resolve, admit, reserve, persist, call, reconcile.
    fn run(
        &self,
        catalog: &ModelCatalog,
        ledger: &mut QuotaLedger,
        request: &DispatchRequest,
        now: i64,
        call: &mut dyn FnMut(&ResolvedModel, &ChatRequest) -> Result<ChatReply, LlmError>,
    ) -> DispatchOutcome {
        match self.admit(catalog, ledger, request, now) {
            Ok(admitted) => {
                let executed = self.execute(&admitted, call);
                self.settle(ledger, admitted, executed)
            }
            Err(outcome) => *outcome,
        }
    }

    /// **Stage A** — resolve, admit, reserve and record the intent, then let go of the ledger.
    ///
    /// Every durable fact a request needs is established here, before anything leaves the machine:
    /// the admission decision, the reservation and the persisted intent. Once this returns `Ok` the
    /// request is paid for on paper, so nothing that follows may skip settlement — and nothing that
    /// follows needs the ledger.
    ///
    /// The refusal is boxed because [`DispatchOutcome`] carries a receipt and an answer: a caller that
    /// refuses pays for one allocation, and a caller that succeeds does not pay for the shape of a
    /// variant it will never see.
    pub fn admit(
        &self,
        catalog: &ModelCatalog,
        ledger: &mut QuotaLedger,
        request: &DispatchRequest,
        now: i64,
    ) -> Result<Admitted, Box<DispatchOutcome>> {
        let resolved = match providers::resolve(catalog, &request.model_id) {
            Ok(resolved) => resolved,
            Err(error) => return Err(Box::new(DispatchOutcome::Unresolvable { error })),
        };
        let output_limit = request.output_limit();
        if let Some(generation) = &request.generation {
            let Some(limit) = NonZeroU64::new(output_limit) else {
                return Err(Box::new(DispatchOutcome::InvalidGeneration {
                    error: GenerationError::InvalidOutputLimit,
                }));
            };
            if let Some(context) = generation.working_context
                && request.reservation_tokens() > context.get()
            {
                return Err(Box::new(DispatchOutcome::Refused {
                    refusal: Refusal::ContextTooSmall {
                        needed: request.reservation_tokens(),
                        available: context.get(),
                    },
                }));
            }
            if let Err(error) = generation.validate_output_limit(Some(limit)) {
                return Err(Box::new(DispatchOutcome::InvalidGeneration { error }));
            }
        }
        let requirement = Requirement {
            model_id: request.model_id.clone(),
            task: request.task.clone(),
            prompt_tokens: request.prompt_tokens,
            max_output_tokens: output_limit,
            requires: request.requires.clone(),
            allow_remote: request.allow_remote,
            // The window the projection actually used, when this turn resolved one. Admission
            // otherwise reads the catalogue, which may hold an older provider measurement.
            context_tokens: request
                .generation
                .as_ref()
                .and_then(|generation| generation.working_context)
                .map(|tokens| tokens.get()),
        };
        let grant = match admission::admit(catalog, ledger, &requirement, now) {
            Admission::Admitted(grant) => grant,
            Admission::Refused(refusal) => {
                return Err(Box::new(DispatchOutcome::Refused { refusal }));
            }
        };
        let reserved = grant.reservation_tokens;
        let receipt = Receipt::new(request, &resolved, reserved);
        if let Err(error) = ledger.reserve(&request.request_id, &grant.quota_ids, reserved, now) {
            return Err(Box::new(DispatchOutcome::NotReserved { error }));
        }
        // Persist the intent before anything leaves the machine. If that fails, nothing is sent:
        // a request whose cost cannot be recorded is not worth sending.
        let persisted = ledger
            .mark_dispatched(&request.request_id)
            .map_err(|error| error.to_string())
            .and_then(|()| ledger.save().map_err(|error| error.to_string()));
        if let Err(error) = persisted {
            // Nothing was sent, and we know it: the intent itself could not be recorded.
            let _ = ledger.abandon(&request.request_id);
            return Err(Box::new(DispatchOutcome::NotPersisted { error }));
        }
        Ok(Admitted {
            resolved,
            request: request.clone(),
            receipt,
            quota_ids: grant.quota_ids,
            now,
        })
    }

    /// **Stage B** — call the provider. Nothing here touches the ledger.
    pub fn execute(
        &self,
        admitted: &Admitted,
        call: &mut dyn FnMut(&ResolvedModel, &ChatRequest) -> Result<ChatReply, LlmError>,
    ) -> Executed {
        Executed {
            result: call(&admitted.resolved, &admitted.chat_request()),
        }
    }

    /// **Stage B**, streaming.
    pub fn execute_stream(
        &self,
        admitted: &Admitted,
        control: &rc_llm::StreamControl,
        on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
    ) -> Executed {
        Executed {
            result: self.backend.chat_stream(
                &admitted.resolved,
                &admitted.chat_request(),
                control,
                on_event,
            ),
        }
    }

    /// **Stage C** — settle, abandon or record a wait, and persist.
    ///
    /// The bookkeeping that used to happen at the end of one long function, with the same rules: a
    /// rate limit is not usage, a refused connection never generated anything, and anything else may
    /// have been processed so it is charged conservatively.
    pub fn settle(
        &self,
        ledger: &mut QuotaLedger,
        admitted: Admitted,
        executed: Executed,
    ) -> DispatchOutcome {
        let request_id = admitted.request.request_id.clone();
        let quota_ids = admitted.quota_ids.clone();
        let mut receipt = admitted.receipt;
        let now = admitted.now;
        match executed.result {
            Ok(reply) => {
                // Verified metadata only: both counts, or none. The split is what makes an estimate
                // of cost possible later; a provider that reports only one side leaves both absent.
                let split = match (reply.prompt_tokens, reply.answer_tokens) {
                    (Some(input), Some(output)) => {
                        Some(rc_core::quota::UsageSplit { input, output })
                    }
                    _ => None,
                };
                let reported = split.map(|split| split.input.saturating_add(split.output));
                settle_and_save(ledger, &request_id, reported, split, &mut receipt);
                DispatchOutcome::Answered { reply, receipt }
            }
            Err(error) => {
                // A rate limit is an answer, not usage: the provider generated nothing, so the
                // allowance goes back and only the delay is recorded.
                if let Some(notice) = error
                    .notice
                    .clone()
                    .filter(|notice| notice.is_rate_limited())
                {
                    // The provider refused the request, which is evidence that it generated
                    // nothing; charging for a rejection would burn the allowance on every 429.
                    let _ = ledger.abandon(&request_id);
                    let scope = admission::model_scope(&admitted.request.model_id);
                    ledger.record_rate_limit(&scope, notice.retry_after_seconds, now);
                    for quota_id in &quota_ids {
                        // A 429 does not prove a token quota is spent, but blocking the shared pool
                        // for the announced delay is the conservative reading and costs nothing
                        // except patience.
                        ledger.record_rate_limit(quota_id, notice.retry_after_seconds, now);
                    }
                    if let Err(save) = ledger.save() {
                        receipt.save_error = Some(save.to_string());
                    }
                    let until = ledger.wait_until(&scope, now).unwrap_or(now);
                    receipt.charged = Some(0);
                    return DispatchOutcome::RateLimited {
                        scope,
                        until,
                        notice,
                        receipt,
                    };
                }
                // A connection that was never established proves nothing was generated: the request
                // did not reach the provider at all. The allowance goes back for the same reason a
                // rate limit's does, and it is what lets a failed turn be retried on another provider
                // without charging the owner twice for one answer.
                if error.transport == Some(rc_llm::http::HttpErrorKind::Connection) {
                    let _ = ledger.abandon(&request_id);
                    if let Err(save) = ledger.save() {
                        receipt.save_error = Some(save.to_string());
                    }
                    receipt.charged = Some(0);
                    return DispatchOutcome::Failed {
                        error: error.to_string(),
                        notice: error.notice,
                        transport: error.transport,
                        receipt,
                    };
                }
                // Anything else may have been processed before it failed; charge the reservation.
                settle_and_save(ledger, &request_id, None, None, &mut receipt);
                DispatchOutcome::Failed {
                    error: error.to_string(),
                    notice: error.notice,
                    transport: error.transport,
                    receipt,
                }
            }
        }
    }
}

/// A request that has been admitted, reserved and recorded, and is ready to be sent.
///
/// It holds no ledger and no guard: everything Stage B needs is here, and everything Stage C must
/// settle is here too. That is what lets a provider take minutes without anything else waiting.
#[derive(Clone, Debug)]
pub struct Admitted {
    resolved: ResolvedModel,
    request: DispatchRequest,
    receipt: Receipt,
    quota_ids: Vec<String>,
    now: i64,
}

impl Admitted {
    /// What will be sent: the provider model, messages and generation settings.
    pub fn chat_request(&self) -> ChatRequest {
        let output_limit = self.request.output_limit();
        let mut chat = ChatRequest::new(
            self.resolved.provider_model.clone(),
            self.request.messages.clone(),
        )
        .max_output_tokens(output_limit);
        if let Some(temperature) = self.request.temperature {
            chat = chat.temperature(temperature);
        }
        if let Some(generation) = &self.request.generation {
            chat = chat
                .with_generation(generation)
                .max_output_tokens(output_limit);
        }
        if let Some(think) = self.request.think {
            chat = chat.think(think);
        }
        if !self.request.tools.is_empty() {
            chat = chat.tools(self.request.tools.clone());
        }
        chat
    }

    /// The catalogue model and connection this request was admitted for.
    pub fn resolved(&self) -> &ResolvedModel {
        &self.resolved
    }

    /// What is held until settlement.
    pub fn receipt(&self) -> &Receipt {
        &self.receipt
    }

    /// The request id the ledger knows this reservation by.
    pub fn request_id(&self) -> &str {
        &self.request.request_id
    }
}

/// What the provider did, before the ledger has been told about it.
#[derive(Clone, Debug)]
pub struct Executed {
    result: Result<ChatReply, LlmError>,
}

impl Executed {
    /// The answer, when there was one.
    pub fn reply(&self) -> Option<&ChatReply> {
        self.result.as_ref().ok()
    }

    /// The transport error, when there was one.
    pub fn error(&self) -> Option<&LlmError> {
        self.result.as_ref().err()
    }
}

/// Reconcile the reservation, persisting the result, and fill in the receipt.
fn settle_and_save(
    ledger: &mut QuotaLedger,
    request_id: &str,
    reported: Option<u64>,
    usage: Option<rc_core::quota::UsageSplit>,
    receipt: &mut Receipt,
) {
    match ledger.settle_with(request_id, reported, usage) {
        Ok(report) => {
            receipt.charged = Some(report.charged);
            receipt.usage_missing = report.usage_missing;
            receipt.reported_tokens = reported;
        }
        Err(error) => {
            // Reconciliation failed; the reservation is gone from the ledger's point of view, so
            // say so rather than pretending the cost is known.
            receipt.charged = None;
            receipt.save_error = Some(error.to_string());
            return;
        }
    }
    if let Err(error) = ledger.save() {
        receipt.save_error = Some(error.to_string());
    }
}

#[cfg(test)]
mod tests;
