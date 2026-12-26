//! Read-only model probes and explicit, cancellable generation tests.

mod task;

pub use task::{VerificationGate, VerificationTask};

use crate::{Backend, DispatchOutcome, DispatchRequest, Dispatcher, Receipt};
use rc_core::admission::Refusal;
use rc_core::config::Agent;
use rc_core::model_catalog::ModelCatalog;
use rc_core::providers::{ResolveError, ResolvedModel};
use rc_core::quota::QuotaLedger;
use rc_llm::http::{HttpErrorKind, Target};
use rc_llm::{
    ChatReply, ChatRequest, LlmError, Message, Model, ModelDetails, Provider, ProviderNotice,
    StreamControl, StreamEvent,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const METADATA_TIMEOUT: Duration = Duration::from_secs(4);
pub const DEFAULT_RESPONSE_WAIT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Inspecting,
    CheckingReadiness,
    Waiting { loaded: Option<bool> },
    Responding,
    Generating,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerificationError {
    Busy,
    UnsupportedEndpoint,
    ProviderUnavailable,
    ProxyConfiguration,
    ProxyUnavailable,
    ProxyAuthentication,
    Tls,
    ModelUnavailable,
    MetadataUnavailable,
    LocalityUnknown,
    RemoteDenied,
    AmbiguousConnection,
    AmbiguousModel,
    DisabledConnection,
    DisabledModel,
    NoTextCapability,
    ContextLimit,
    Quota,
    LedgerUnavailable,
    RateLimited,
    GenerationFailed,
    EmptyResponse,
    Cancelled,
    TimedOut,
    Interrupted,
    Stale,
}

#[derive(Debug)]
pub struct VerifiedReply {
    /// The requested model, as resolved by RCommander.
    pub model: String,
    pub reply: ChatReply,
    pub receipt: Option<Receipt>,
    /// What the provider said about *where this model's weights are*, when it answered the question.
    ///
    /// Returned rather than acted on here: recording it belongs to the caller that owns the catalogue,
    /// and a read-only test must not change settings. It is the one place in a test flow where a
    /// provider's own statement about its weights becomes available, so it is what keeps
    /// "configuration implies" and "the provider confirmed" distinguishable later without asking again.
    pub locality_evidence: Option<ModelDetails>,
}

/// The deadline starts when generation starts. Provider activity extends the
/// silence budget, subject to a total ceiling of twice the configured wait.
pub struct Run<'a> {
    pub control: &'a StreamControl,
    pub response_wait: Duration,
    pub progress: &'a mut dyn FnMut(Progress),
}

/// An empty successful listing still establishes provider reachability.
pub fn list_models(provider: &dyn Provider) -> Result<Vec<Model>, VerificationError> {
    provider.list_models().map_err(|error| {
        transport_failure(error.transport.as_ref())
            .unwrap_or(VerificationError::ProviderUnavailable)
    })
}

pub fn inspect_model(
    provider: &dyn Provider,
    model: &str,
) -> Result<Option<ModelDetails>, VerificationError> {
    provider.model_details(model).map_err(|error| {
        if let Some(failure) = transport_failure(error.transport.as_ref()) {
            return failure;
        }
        match error.notice.as_ref().map(|notice| notice.status) {
            Some(404) => VerificationError::ModelUnavailable,
            Some(429) => VerificationError::RateLimited,
            None => VerificationError::ProviderUnavailable,
            _ => VerificationError::MetadataUnavailable,
        }
    })
}

/// A model the provider reports in memory is ready to try. This proves no generation.
pub fn readiness(provider: &dyn Provider, model: &str) -> Option<bool> {
    provider.model_loaded(model).ok().flatten()
}

/// Find a binding without changing settings. A configured endpoint's disabled
/// or ambiguous state also governs tests of models missing from its catalogue.
pub fn picker_binding<'a>(
    provider: &dyn Provider,
    agent: &'a Agent,
    model: &str,
) -> Result<Option<&'a str>, VerificationError> {
    let target =
        Target::parse(provider.base_url()).map_err(|_| VerificationError::UnsupportedEndpoint)?;
    let mut connections = agent.model_catalog.connections.iter().filter(|connection| {
        connection.kind.label() == provider.kind()
            && Target::parse(&connection.base_url).is_ok_and(|saved| same_target(&target, &saved))
    });
    let Some(connection) = connections.next() else {
        return Ok(None);
    };
    if connections.next().is_some() {
        return Err(VerificationError::AmbiguousConnection);
    }
    if !connection.enabled {
        return Err(VerificationError::DisabledConnection);
    }
    connection
        .validate()
        .map_err(|_| VerificationError::UnsupportedEndpoint)?;
    let mut models = agent.model_catalog.models.iter().filter(|entry| {
        entry.connection_id == connection.id
            && connection.kind.matches_model_id(&entry.model_id, model)
    });
    let Some(binding) = models.next() else {
        return Ok(None);
    };
    if models.next().is_some() {
        return Err(VerificationError::AmbiguousModel);
    }
    if !binding.enabled {
        return Err(VerificationError::DisabledModel);
    }
    if crate::model_verification::requires_remote_authorization(&agent.model_catalog, binding)
        && !agent.allow_remote_models
    {
        return Err(VerificationError::RemoteDenied);
    }
    Ok(Some(&binding.id))
}

/// Whether using this catalogue model needs the owner's authorization to leave this computer.
///
/// The same predicate admission and the router use, so a test and a chat agree about what "local" means.
pub fn requires_remote_authorization(
    catalog: &rc_core::model_catalog::ModelCatalog,
    model: &rc_core::model_catalog::ModelProfile,
) -> bool {
    rc_core::admission::requires_remote_authorization(catalog, model)
}

/// An existing binding is metered. An unregistered legacy choice can run a
/// short, local-only probe, or an explicitly egress-authorized probe.
pub fn test_highlighted(
    provider: &dyn Provider,
    agent: &Agent,
    model: &str,
    ledger: Option<&mut QuotaLedger>,
    now: i64,
    run: &mut Run<'_>,
) -> Result<VerifiedReply, VerificationError> {
    let binding = picker_binding(provider, agent, model)?;
    let loopback =
        rc_core::providers::provider_endpoint_is_local(provider.kind(), provider.base_url());
    if !loopback && !agent.allow_remote_models {
        return Err(VerificationError::RemoteDenied);
    }
    let local_binding = binding
        .and_then(|id| {
            agent
                .model_catalog
                .models
                .iter()
                .find(|entry| entry.id == id)
        })
        // The derived answer: a genuinely on-device model earns the strong weight check even when the
        // owner never touched the old checkbox.
        .is_some_and(|entry| {
            !crate::model_verification::requires_remote_authorization(&agent.model_catalog, entry)
        });
    let require_local = !agent.allow_remote_models || (local_binding && loopback);
    (run.progress)(Progress::Inspecting);
    ensure_active(run.control)?;
    let evidence = inspect_model(provider, model)?;
    ensure_active(run.control)?;
    if require_local
        && !evidence
            .as_ref()
            .is_some_and(|details| details.local_weights)
    {
        return Err(VerificationError::LocalityUnknown);
    }
    if let Some(details) = evidence.as_ref()
        && !details.capabilities.is_empty()
        && !details
            .capabilities
            .iter()
            .any(|cap| matches!(cap.as_str(), "completion" | "text"))
    {
        return Err(VerificationError::NoTextCapability);
    }
    if let Some(id) = binding {
        let ledger = ledger.ok_or(VerificationError::LedgerUnavailable)?;
        let mut reply = test_routed(
            provider,
            &agent.model_catalog,
            ledger,
            TestRequest {
                binding: id,
                model,
                output: 1024,
                allow_remote: agent.allow_remote_models,
                now,
            },
            run,
        )?;
        reply.locality_evidence = evidence;
        return Ok(reply);
    }
    let request = ChatRequest::new(model, vec![Message::user("Reply with OK.")])
        .max_output_tokens(1024)
        .temperature(0.0);
    let reply = timed_generation(provider, model, run, |control, event| {
        provider
            .chat_stream_controlled(&request, control, event)
            .map_err(|error| provider_failure(error.notice.as_ref(), error.transport.as_ref()))
    })?;
    verified_reply(model, reply, None, evidence)
}

pub(crate) struct TestRequest<'a> {
    pub binding: &'a str,
    pub model: &'a str,
    pub output: u64,
    pub allow_remote: bool,
    pub now: i64,
}

pub(crate) fn test_routed(
    provider: &dyn Provider,
    catalogue: &ModelCatalog,
    ledger: &mut QuotaLedger,
    test: TestRequest<'_>,
    run: &mut Run<'_>,
) -> Result<VerifiedReply, VerificationError> {
    let resolved = rc_core::providers::resolve(catalogue, test.binding).map_err(resolve_failure)?;
    let provider_target =
        Target::parse(provider.base_url()).map_err(|_| VerificationError::UnsupportedEndpoint)?;
    let resolved_target =
        Target::parse(&resolved.base_url).map_err(|_| VerificationError::UnsupportedEndpoint)?;
    if !same_target(&provider_target, &resolved_target) || provider.kind() != resolved.kind.label()
    {
        return Err(VerificationError::Stale);
    }
    let output = catalogue
        .models
        .iter()
        .find(|entry| entry.id == test.binding)
        .and_then(|entry| entry.max_output_tokens)
        .map_or(test.output, |limit| limit.min(test.output));
    static ATTEMPT: AtomicU64 = AtomicU64::new(0);
    let mut request = DispatchRequest::new(
        format!(
            "verify-{}-{}-{}",
            std::process::id(),
            test.now,
            ATTEMPT.fetch_add(1, Ordering::Relaxed)
        ),
        test.binding,
        vec![Message::user("Reply with OK.")],
        4,
        output,
    );
    request.task = "chat".into();
    request.allow_remote = test.allow_remote;
    let outcome = timed_generation(provider, &resolved.provider_model, run, |control, event| {
        Ok(Dispatcher::new(ProviderBackend(provider))
            .dispatch_stream(catalogue, ledger, &request, control, event, test.now))
    })?;
    match outcome {
        DispatchOutcome::Answered { reply, receipt } if receipt.save_error.is_none() => {
            verified_reply(test.model, reply, Some(receipt), None)
        }
        DispatchOutcome::Answered { .. } | DispatchOutcome::NotPersisted { .. } => {
            Err(VerificationError::LedgerUnavailable)
        }
        DispatchOutcome::Refused { refusal } => Err(refusal_failure(&refusal)),
        DispatchOutcome::Unresolvable { error } => Err(resolve_failure(error)),
        DispatchOutcome::InvalidGeneration { .. } => Err(VerificationError::GenerationFailed),
        DispatchOutcome::NotReserved { .. } => Err(VerificationError::Quota),
        DispatchOutcome::RateLimited { .. } => Err(VerificationError::RateLimited),
        DispatchOutcome::Failed {
            notice, transport, ..
        } => Err(provider_failure(notice.as_ref(), transport.as_ref())),
    }
}

fn same_target(first: &Target, second: &Target) -> bool {
    first.is_tls() == second.is_tls()
        && first.port == second.port
        && first
            .host
            .trim_end_matches('.')
            .eq_ignore_ascii_case(second.host.trim_end_matches('.'))
        && first.prefix == second.prefix
}

fn verified_reply(
    model: &str,
    reply: ChatReply,
    receipt: Option<Receipt>,
    locality_evidence: Option<ModelDetails>,
) -> Result<VerifiedReply, VerificationError> {
    if reply.content.trim().is_empty() {
        return Err(VerificationError::EmptyResponse);
    }
    Ok(VerifiedReply {
        model: model.into(),
        reply,
        receipt,
        locality_evidence,
    })
}

pub(crate) fn ensure_active(control: &StreamControl) -> Result<(), VerificationError> {
    if control.is_cancelled() {
        Err(VerificationError::Cancelled)
    } else {
        Ok(())
    }
}

pub(crate) fn refusal_failure(reason: &Refusal) -> VerificationError {
    match reason {
        Refusal::UnknownModel(_) => VerificationError::ModelUnavailable,
        Refusal::Disabled(_) => VerificationError::DisabledModel,
        Refusal::Unresolvable(error) => resolve_failure(error.clone()),
        Refusal::MissingCapability(_) => VerificationError::NoTextCapability,
        Refusal::RemoteNotAuthorized => VerificationError::RemoteDenied,
        Refusal::ContextTooSmall { .. } => VerificationError::ContextLimit,
        Refusal::ModelWaiting { .. } | Refusal::QuotaWaiting { .. } => {
            VerificationError::RateLimited
        }
        Refusal::QuotaExceeded { .. }
        | Refusal::UnknownRemaining { .. }
        | Refusal::InsufficientCredit { .. } => VerificationError::Quota,
    }
}

fn resolve_failure(reason: ResolveError) -> VerificationError {
    match reason {
        ResolveError::ConnectionDisabled(_) => VerificationError::DisabledConnection,
        ResolveError::ModelDisabled(_) => VerificationError::DisabledModel,
        ResolveError::UnknownModel(_) => VerificationError::ModelUnavailable,
        _ => VerificationError::UnsupportedEndpoint,
    }
}

fn transport_failure(kind: Option<&HttpErrorKind>) -> Option<VerificationError> {
    match kind? {
        HttpErrorKind::ProxyConfiguration(_) => Some(VerificationError::ProxyConfiguration),
        HttpErrorKind::ProxyConnection => Some(VerificationError::ProxyUnavailable),
        HttpErrorKind::ProxyAuthentication { .. } => Some(VerificationError::ProxyAuthentication),
        HttpErrorKind::Tls => Some(VerificationError::Tls),
        _ => None,
    }
}

fn provider_failure(
    notice: Option<&ProviderNotice>,
    transport: Option<&HttpErrorKind>,
) -> VerificationError {
    if let Some(failure) = transport_failure(transport) {
        return failure;
    }
    match notice.map(|notice| notice.status) {
        Some(404) => VerificationError::ModelUnavailable,
        Some(429) => VerificationError::RateLimited,
        _ => VerificationError::GenerationFailed,
    }
}

fn timed_generation<T>(
    provider: &dyn Provider,
    model: &str,
    run: &mut Run<'_>,
    generate: impl FnOnce(
        &StreamControl,
        &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<T, VerificationError>,
) -> Result<T, VerificationError> {
    ensure_active(run.control)?;
    (run.progress)(Progress::CheckingReadiness);
    let loaded = readiness(provider, model);
    ensure_active(run.control)?;
    (run.progress)(Progress::Waiting { loaded });
    let (activity, pulses) = mpsc::channel::<Instant>();
    let control = run.control.clone();
    let wait = run
        .response_wait
        .max(Duration::from_millis(1))
        .min(Duration::from_secs(3600));
    let started = Instant::now();
    let watchdog = std::thread::spawn(move || {
        let end = started + wait * 2;
        let mut deadline = started + wait;
        loop {
            match pulses.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(at) if at < deadline && Instant::now() < end => deadline = end.min(at + wait),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Instant::now() >= deadline,
                _ => {
                    control.cancel();
                    return true;
                }
            }
        }
    });
    let mut phase = Progress::Waiting { loaded };
    let result = generate(run.control, &mut |event| {
        let _ = activity.send(Instant::now());
        let next = match event {
            StreamEvent::Text(text) if !text.trim().is_empty() => Progress::Generating,
            StreamEvent::Activity if matches!(phase, Progress::Waiting { .. }) => {
                Progress::Responding
            }
            _ => phase,
        };
        if next != phase {
            phase = next;
            (run.progress)(phase);
        }
    });
    drop(activity);
    if watchdog
        .join()
        .map_err(|_| VerificationError::Interrupted)?
    {
        return Err(VerificationError::TimedOut);
    }
    ensure_active(run.control)?;
    result
}

struct ProviderBackend<'a>(&'a dyn Provider);

impl Backend for ProviderBackend<'_> {
    fn chat(
        &self,
        _resolved: &ResolvedModel,
        request: &ChatRequest,
    ) -> Result<ChatReply, LlmError> {
        self.0.chat(request)
    }

    fn chat_stream(
        &self,
        _resolved: &ResolvedModel,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        self.0.chat_stream_controlled(request, control, on_event)
    }
}
