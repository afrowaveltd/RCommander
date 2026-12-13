//! Translate chat workloads and persisted preferences into request snapshots.

use super::{ChatEvent, MAX_RETRY_OUTPUT};
use crate::model::Model;
use rc_core::generation::{
    ContextCapacity, ContextSource, GenerationBinding, GenerationCapabilities, GenerationError,
    GenerationLimits, GenerationPreferences, GenerationTask, PREFERRED_WORKING_CONTEXT,
    Preferences, ReasoningControl, ReasoningSource, ResolvedGeneration, RuntimeContextRequest,
    Support, WorkingContextSource, resolve_generation,
};
use rc_core::model_catalog::ProbedCapacity;
use rc_core::providers::{ProviderConnection, ResolvedModel, normalize_base_url};
use rc_llm::{ChatRequest, LlmError, Message, Provider, ToolSpec};
use rc_runtime::analysis_budget::AnalysisBudget;
use rc_runtime::chat_context::{ProjectionError, WindowShare, WindowShortfall};
use rc_runtime::original_analysis::{AnalysisError, AnalysisRangeBudget, RangeRefusal};
use rc_runtime::workspace_synthesis::SynthesisRequestBudget;
use rc_runtime::{Backend, DispatchRequest, LlmBackend};
use std::num::NonZeroU64;
use std::sync::{Arc, mpsc::Sender};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GenerationOverride {
    pub binding: GenerationBinding,
    pub task: GenerationTask,
    pub preferences: GenerationPreferences,
}

#[derive(Clone, Debug)]
pub(crate) struct GenerationDiagnostics {
    pub binding: GenerationBinding,
    pub capabilities: GenerationCapabilities,
    pub resolved: ResolvedGeneration,
    pub requested_output: Option<u64>,
    /// The owner's configured generation ceiling, before any provider or workload limit applied.
    ///
    /// Kept separately from [`Self::resolved`] because a diagnostic that reports one number for
    /// "the limit" cannot say which limit stopped the request.
    pub requested_output_cap: Option<u64>,
    pub legacy_direct: bool,
}

pub(super) struct GenerationPlan {
    binding: GenerationBinding,
    task: GenerationTask,
    model: Option<GenerationPreferences>,
    model_task: Option<GenerationPreferences>,
    next: Option<GenerationPreferences>,
    configured_context: Option<NonZeroU64>,
    configured_context_source: Option<WorkingContextSource>,
    hard_output: Option<NonZeroU64>,
}

impl GenerationPlan {
    pub fn new(
        app: &Model,
        binding: GenerationBinding,
        task: GenerationTask,
        context: Option<(u64, WorkingContextSource)>,
        hard_output: Option<u64>,
    ) -> Self {
        let profiles = &app.settings.agent.generation_profiles;
        let model = profiles.get(&binding, None).cloned();
        let model_task = profiles.get(&binding, Some(task)).cloned();
        let next = app
            .chat_generation_override()
            .filter(|next| next.task == task && next.binding == binding)
            .map(|next| next.preferences.clone());
        Self {
            binding,
            task,
            model,
            model_task,
            next,
            configured_context: context.and_then(|(tokens, _)| NonZeroU64::new(tokens)),
            configured_context_source: context.map(|(_, source)| source),
            hard_output: hard_output.and_then(NonZeroU64::new),
        }
    }

    pub fn requested_output(&self) -> Option<u64> {
        self.preferred_number(|prefs| prefs.max_generated)
    }

    pub fn requested_working_context(&self) -> Option<u64> {
        self.preferred_number(|prefs| prefs.working_context)
    }

    /// Budget that can be used without querying the provider or changing its runtime.
    pub fn working_context_limit(&self) -> Option<(u64, WorkingContextSource)> {
        GenerationLimits {
            max_working_context: self.configured_context,
            max_working_context_source: self.configured_context_source,
            ..GenerationLimits::default()
        }
        .working_context_with_source(
            &GenerationCapabilities::default(),
            self.requested_working_context().and_then(NonZeroU64::new),
            None,
        )
        .map(|(tokens, source)| (tokens.get(), source))
    }

    fn preferred_number(
        &self,
        field: fn(&GenerationPreferences) -> Option<NonZeroU64>,
    ) -> Option<u64> {
        [&self.next, &self.model_task, &self.model]
            .into_iter()
            .flatten()
            .find_map(field)
            .map(NonZeroU64::get)
    }

    pub fn resolve(
        self,
        discover: impl FnOnce() -> Result<GenerationCapabilities, LlmError>,
        measured: impl FnOnce() -> Option<u64>,
        legacy_hint: bool,
    ) -> Result<Option<GenerationDiagnostics>, GenerationError> {
        let original = self.task == GenerationTask::Original;
        if !original && self.model.is_none() && self.model_task.is_none() && self.next.is_none() {
            return Ok(None);
        }
        let requested_output_cap = self.requested_output();
        let mut capabilities = discover().unwrap_or_default();
        if capabilities.effective_context.is_none() {
            capabilities.effective_context = measured()
                .and_then(NonZeroU64::new)
                .map(|tokens| ContextCapacity {
                    tokens,
                    source: ContextSource::ProviderReported,
                })
                .or_else(|| {
                    self.configured_context.map(|tokens| ContextCapacity {
                        tokens,
                        source: match self.configured_context_source {
                            Some(WorkingContextSource::Provider) => ContextSource::ProviderReported,
                            _ => ContextSource::Configured,
                        },
                    })
                });
        }
        let limits = GenerationLimits {
            max_working_context: self.configured_context,
            max_working_context_source: self.configured_context_source,
            max_generated: self.hard_output,
            // An analysis gets the window the model actually has. `PREFERRED_WORKING_CONTEXT` is
            // the chat default, where a larger window buys nothing but cost; for a progressive
            // analysis it decided how many 8 KiB fragments a document was cut into, and a model
            // with a large usable window was being made to work in the smallest one. An owner's
            // explicit `working_context` still wins, and an unreported window still falls back to
            // the conservative preferred value.
            default_working_context: original.then(|| {
                capabilities.effective_context.map_or_else(
                    || NonZeroU64::new(PREFERRED_WORKING_CONTEXT).unwrap(),
                    |cap| cap.tokens,
                )
            }),
            unknown_context_budget: (original || self.requested_working_context().is_some())
                .then(|| NonZeroU64::new(rc_runtime::original_analysis::FALLBACK_CONTEXT).unwrap()),
            // Routed chat has a reserved allowance. Direct chat can use the
            // provider default when there is no configured or reported cap.
            default_max_generated: (!original && self.binding.connection().is_some())
                .then(|| NonZeroU64::new(rc_runtime::dispatch::DEFAULT_MAX_OUTPUT_TOKENS).unwrap()),
            direct_answers: original,
            // A document operation decides how much window it needs and asks the engine for it. The
            // capability is what authorises the question: a hosted alias reports no per-request
            // control, so nothing is requested there. See `requested_allocation` in rc-core for the
            // three rules (only when asked, only where supported, never above the architecture).
            request_runtime_context: if original {
                RuntimeContextRequest::Recommended
            } else {
                RuntimeContextRequest::Never
            },
            ..GenerationLimits::default()
        };
        let resolved = resolve_generation(
            &capabilities,
            &limits,
            Preferences {
                request: self.next.as_ref(),
                model_task: self.model_task.as_ref(),
                model: self.model.as_ref(),
            },
        )?;
        let legacy_direct = legacy_hint
            && original
            && matches!(capabilities.reasoning, Support::Unknown)
            && resolved.reasoning_source == ReasoningSource::TaskDefault;
        Ok(Some(GenerationDiagnostics {
            binding: self.binding,
            capabilities,
            resolved,
            requested_output: None,
            requested_output_cap,
            legacy_direct,
        }))
    }
}

impl GenerationDiagnostics {
    pub(super) fn projection_budget(&self) -> Option<ProjectionBudget> {
        let window = self.resolved.working_context?.get();
        let source = self.resolved.working_context_source?;
        // Even when generation is entirely provider-managed, keep the prompt
        // inside the chosen context and leave room for an answer.
        let reserved = self
            .resolved
            .max_generated
            .or(self.resolved.answer_reserve)
            .map_or(1, NonZeroU64::get);
        Some(ProjectionBudget::new((window, source), reserved))
    }

    pub(super) fn direct(&self, mut request: ChatRequest) -> ChatRequest {
        request = request.with_generation(&self.resolved);
        if self.legacy_direct {
            request = request.think(false);
        }
        request
    }

    pub(super) fn routed(&self, mut request: DispatchRequest) -> DispatchRequest {
        request.think = self.legacy_direct.then_some(false);
        request.with_generation(self.resolved.clone())
    }

    pub(super) fn emit(&self, sender: &Sender<ChatEvent>, output: Option<u64>) {
        let mut event = self.clone();
        event.requested_output = output;
        let _ = sender.send(ChatEvent::Generation(Box::new(event)));
    }

    pub(super) fn constrain_pass(&self, pass: &mut super::ProgressivePass) {
        pass.constrain_context(
            self.resolved
                .working_context
                .map(NonZeroU64::get)
                .zip(self.resolved.working_context_source),
        );
        if let Some(output) = self.resolved.max_generated {
            pass.retry_output_tokens = pass.retry_output_tokens.min(output.get());
        }
        let budget = match self.resolved.reasoning {
            Some(ReasoningControl::Budget(budget)) => budget.get(),
            _ => 0,
        };
        pass.minimum_output_tokens = budget.saturating_add(
            self.resolved
                .answer_reserve
                .map_or(u64::from(budget > 0), NonZeroU64::get),
        );
        // The two caps a report has to distinguish, and the share of the allowance reasoning
        // takes before any visible answer appears.
        pass.provider_output_cap = self.capabilities.max_generated.map(NonZeroU64::get);
        pass.user_output_cap = self.requested_output_cap;
        pass.reasoning_reserve = budget;
    }
}

pub(super) fn catalogue_context(
    entry: &rc_core::model_catalog::ModelProfile,
) -> Option<(u64, WorkingContextSource)> {
    let tokens = entry.effective_context_tokens()?;
    let source = if entry.reported_context_tokens() == Some(tokens) {
        WorkingContextSource::Provider
    } else {
        WorkingContextSource::Owner
    };
    Some((tokens, source))
}

/// Numeric evidence from the most recent request projection. It carries no prompt text.
#[derive(Clone, Debug)]
pub(crate) struct RequestContextDiagnostics {
    pub model: String,
    pub source: WorkingContextSource,
    pub share: WindowShare,
    pub shortfall: Option<WindowShortfall>,
}

#[derive(Debug)]
pub(crate) struct AnalysisContextDiagnostics {
    pub model: String,
    pub source: WorkingContextSource,
    pub budget: AnalysisBudget,
    pub range: Option<AnalysisRangeBudget>,
    /// The last range this turn could not assemble, with the numbers that refused it.
    pub refusal: Option<RangeRefusal>,
    /// The last consolidation request this turn built, measured. `None` until one is made, and for
    /// a turn whose single range report is already the answer.
    pub stage: Option<SynthesisRequestBudget>,
    pub stop: Option<AnalysisStop>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AnalysisStop {
    Range(AnalysisError),
    OutputLimit,
}

#[derive(Clone, Copy)]
pub(super) struct ProjectionBudget {
    window: u64,
    source: WorkingContextSource,
    reserved: u64,
}

impl ProjectionBudget {
    pub fn new((window, source): (u64, WorkingContextSource), reserved: u64) -> Self {
        Self {
            window,
            source,
            reserved,
        }
    }
}

pub(super) fn project_request(
    budget: Option<ProjectionBudget>,
    model: &str,
    messages: &[Message],
    current: usize,
    tools: &[ToolSpec],
    sender: &Sender<ChatEvent>,
) -> Result<Vec<Message>, ProjectionError> {
    let Some(budget) = budget else {
        return Ok(messages.to_vec());
    };
    let report = |share, shortfall| {
        let _ = sender.send(ChatEvent::RequestContext(Box::new(
            RequestContextDiagnostics {
                model: model.to_owned(),
                source: budget.source,
                share,
                shortfall,
            },
        )));
    };
    match rc_runtime::chat_context::project(
        messages,
        current,
        budget.window,
        budget.reserved,
        tools,
    ) {
        Ok(projection) => {
            report(projection.share, None);
            Ok(projection.messages)
        }
        Err(error) => {
            if let ProjectionError::TooSmall { share, shortfall } = error {
                report(share, Some(shortfall));
            }
            Err(error)
        }
    }
}

pub(super) fn task(progressive: bool) -> GenerationTask {
    if progressive {
        GenerationTask::Original
    } else {
        GenerationTask::Chat
    }
}

pub(super) fn analysis_ceiling(configured: Option<u64>) -> u64 {
    configured.unwrap_or(MAX_RETRY_OUTPUT).min(MAX_RETRY_OUTPUT)
}

pub(super) fn direct_binding(provider: &dyn Provider, model: &str) -> Option<GenerationBinding> {
    GenerationBinding::new(None, provider.kind(), provider.base_url(), model).ok()
}

pub(super) fn direct_locality(provider: &dyn Provider, model: &str) -> rc_core::locality::Locality {
    let Some(kind) = rc_core::providers::ProviderKind::parse(provider.kind()) else {
        return rc_core::locality::Locality::Unknown;
    };
    rc_core::locality::classify(&rc_core::locality::Facts {
        kind,
        base_url: provider.base_url(),
        provider_model: model,
        owner: None,
        runtime: None,
    })
    .locality
}

pub(super) fn is_loopback(resolved: &ResolvedModel) -> bool {
    ProviderConnection::new("context", &resolved.base_url).looks_local()
}

impl Model {
    pub(crate) fn chat_generation_bindings(&self) -> Vec<GenerationBinding> {
        if self.routing_enabled() {
            let private = self.chat_is_private()
                || self.chat_session.read_original
                || self.chat_session.has_clipboard_draft();
            self.chat_generation_models()
                .into_iter()
                .filter(|model| !private || (model.local && is_loopback(model)))
                .map(|model| GenerationBinding::routed(&model))
                .collect()
        } else {
            self.ai_provider()
                .zip(self.ai_model())
                .and_then(|(provider, model)| direct_binding(provider.as_ref(), model))
                .into_iter()
                .collect()
        }
    }

    pub(super) fn chat_generation_models(&self) -> Vec<ResolvedModel> {
        let agent = &self.settings.agent;
        let catalogue =
            rc_core::ai_configuration::effective_chat_catalogue(agent, &agent.model_catalog);
        let route = catalogue
            .routes
            .iter()
            .find(|route| route.task == "chat")
            .or_else(|| {
                catalogue
                    .routes
                    .iter()
                    .find(|route| route.task == "default")
            });
        route
            .into_iter()
            .flat_map(|route| &route.model_ids)
            .filter_map(|id| rc_core::providers::resolve(&catalogue, id).ok())
            .filter(|model| model.local || agent.allow_remote_models)
            .collect()
    }

    /// Where the model this conversation is actually using runs, with its evidence.
    ///
    /// The *answering* binding is used when there is one — routing, handover and fallback all change it,
    /// and a status line describing the preferred model instead of the one that answered is exactly the
    /// kind of claim this work removes. With no answer yet, the configured selection is described.
    pub fn chat_locality(
        &self,
    ) -> Option<(
        rc_core::locality::Locality,
        rc_core::locality::LocalityEvidence,
        String,
    )> {
        let agent = &self.settings.agent;
        let catalogue =
            rc_core::ai_configuration::effective_chat_catalogue(agent, &agent.model_catalog);
        let receipt = self.chat_session.last_receipt.as_ref();
        let entry = receipt
            .and_then(|receipt| {
                catalogue.models.iter().find(|model| {
                    model.connection_id == receipt.connection_id
                        && model.model_id == receipt.provider_model
                })
            })
            .or_else(|| {
                let selected = self.chat_session.model.trim();
                let selected = (!selected.is_empty()).then_some(selected);
                selected
                    .and_then(|name| {
                        catalogue
                            .models
                            .iter()
                            .find(|model| model.model_id == name && model.enabled)
                    })
                    .or_else(|| {
                        // Nothing has answered yet: describe the model the owner selected, when the
                        // catalogue knows it.
                        let configured = agent.model.trim();
                        catalogue
                            .models
                            .iter()
                            .find(|model| model.model_id == configured)
                    })
            })?;
        let evidence = rc_core::providers::model_locality(&catalogue, entry);
        let provider = catalogue
            .connections
            .iter()
            .find(|connection| connection.id == entry.connection_id)
            .map(|connection| connection.kind.label().to_string())
            .unwrap_or_default();
        Some((evidence.locality, evidence, provider))
    }

    pub(crate) fn chat_generation_diagnostics(&self) -> Option<&GenerationDiagnostics> {
        self.chat_session.generation_diagnostics.as_ref()
    }

    pub(crate) fn chat_request_context(&self) -> Option<&RequestContextDiagnostics> {
        self.chat_session.request_context.as_ref()
    }

    pub(crate) fn chat_generation_override(&self) -> Option<&GenerationOverride> {
        self.chat_session.generation_override.as_ref()
    }

    pub(crate) fn chat_set_generation_override(
        &mut self,
        binding: GenerationBinding,
        task: GenerationTask,
        preferences: GenerationPreferences,
    ) {
        self.chat_session.generation_override =
            (!preferences.is_empty()).then_some(GenerationOverride {
                binding,
                task,
                preferences,
            });
    }

    pub(super) fn chat_backend(&self) -> Arc<dyn Backend> {
        self.ai_backend.clone().unwrap_or_else(|| {
            Arc::new(LlmBackend {
                timeout: Some(Duration::from_secs(
                    self.settings.agent.response_wait_seconds.clamp(3, 3600),
                )),
                proxy: self.settings.proxy.clone(),
                credentials: self
                    .provider_credentials(&self.settings.agent.model_catalog.connections),
                ..LlmBackend::default()
            })
        })
    }
}

pub(super) fn failure_key(error: &GenerationError) -> &'static str {
    match error {
        GenerationError::UnknownReasoning => "ai.generation.unknown_reasoning",
        GenerationError::UnsupportedReasoning => "ai.generation.unsupported_reasoning",
        GenerationError::UnknownRuntimeContext => "ai.generation.unknown_runtime",
        GenerationError::UnsupportedRuntimeContext => "ai.generation.unsupported_runtime",
        GenerationError::InvalidOutputLimit
        | GenerationError::AnswerReserveDoesNotFit
        | GenerationError::ReasoningBudgetDoesNotFit => "ai.generation.budget_error",
    }
}

/// Which component of a request did not fit the window, or `None` when the
/// request itself was unusable and the window is not implicated at all.
pub(super) fn context_refusal_shortfall(error: &ProjectionError) -> Option<WindowShortfall> {
    match error {
        ProjectionError::Incomplete => None,
        ProjectionError::TooSmall { shortfall, .. } => Some(*shortfall),
    }
}

/// The explanation key for a request that could not be built.
pub(super) fn context_refusal_key(error: &ProjectionError) -> &'static str {
    match context_refusal_shortfall(error) {
        None => "ai.chat.context_too_small",
        Some(WindowShortfall::Turn) => "ai.chat.context_turn_too_large",
        Some(WindowShortfall::AnswerReserve) => "ai.chat.context_reserve_too_large",
        Some(WindowShortfall::ToolSchema) => "ai.chat.context_tools_too_large",
    }
}

/// The same explanations already read in the current language.
///
/// A worker cannot translate while it holds the session, so the sentences are
/// taken before it starts, the way this module already takes its other messages.
#[derive(Clone, Debug)]
pub(super) struct ContextRefusalWords {
    turn: String,
    answer_reserve: String,
    tool_schema: String,
    unusable_request: String,
}

impl ContextRefusalWords {
    pub(super) fn new(model: &Model) -> Self {
        Self {
            turn: model.t("ai.chat.context_turn_too_large"),
            answer_reserve: model.t("ai.chat.context_reserve_too_large"),
            tool_schema: model.t("ai.chat.context_tools_too_large"),
            unusable_request: model.t("ai.chat.context_too_small"),
        }
    }

    pub(super) fn for_error(&self, error: &ProjectionError) -> String {
        match context_refusal_shortfall(error) {
            None => self.unusable_request.clone(),
            Some(WindowShortfall::Turn) => self.turn.clone(),
            Some(WindowShortfall::AnswerReserve) => self.answer_reserve.clone(),
            Some(WindowShortfall::ToolSchema) => self.tool_schema.clone(),
        }
    }
}

impl Model {
    pub(crate) fn chat_generation_task(&self) -> GenerationTask {
        task(self.chat_session.read_original && !self.chat_session.has_clipboard_draft())
    }

    pub(crate) fn chat_save_generation_preferences(
        &mut self,
        binding: GenerationBinding,
        task: Option<GenerationTask>,
        preferences: GenerationPreferences,
    ) {
        self.settings
            .agent
            .generation_profiles
            .set(binding, task, preferences);
        self.mark_settings_dirty();
    }

    /// Remember what an explicit capability check measured for the binding it checked.
    ///
    /// The record is evidence for the catalogue, not a permission: it is attached only to the
    /// catalogue entry whose connection and provider model the binding names, and a rebound
    /// connection or a changed artifact clears it elsewhere. A direct provider with no catalogue
    /// entry stores nothing; the check still answers in the dialog.
    pub(crate) fn record_generation_probe(
        &mut self,
        binding: &GenerationBinding,
        capabilities: &GenerationCapabilities,
        now: i64,
    ) -> bool {
        let connection_id = match binding.connection() {
            Some(id) => id.to_string(),
            None => {
                let endpoint = binding.endpoint();
                let Some(connection) =
                    self.settings
                        .agent
                        .model_catalog
                        .connections
                        .iter()
                        .find(|connection| {
                            normalize_base_url(&connection.base_url)
                                .is_ok_and(|url| url == endpoint)
                        })
                else {
                    return false;
                };
                connection.id.clone()
            }
        };
        let Some(entry) = self
            .settings
            .agent
            .model_catalog
            .models
            .iter_mut()
            .find(|entry| entry.connection_id == connection_id && entry.model_id == binding.name())
        else {
            return false;
        };
        entry.probed = Some(ProbedCapacity {
            architecture_context: capabilities.architecture_context.map(NonZeroU64::get),
            effective_context: capabilities
                .effective_context
                .map(|capacity| capacity.tokens.get()),
            max_generated: capabilities.max_generated.map(NonZeroU64::get),
            probed_at: now,
        });
        self.mark_settings_dirty();
        true
    }

    pub(crate) fn chat_probe_generation(
        &self,
        binding: &GenerationBinding,
    ) -> Option<std::sync::mpsc::Receiver<Option<GenerationCapabilities>>> {
        if self.chat_is_running() {
            return None;
        }
        let private = self.chat_is_private()
            || self.chat_session.read_original
            || self.chat_session.has_clipboard_draft();
        let allow_remote = self.settings.agent.allow_remote_models && !private;
        let (sender, receiver) = std::sync::mpsc::channel();
        if self.routing_enabled() {
            let model = self
                .chat_generation_models()
                .into_iter()
                .find(|model| GenerationBinding::routed(model) == *binding)?;
            let loopback = is_loopback(&model);
            if (!loopback || !model.local) && !allow_remote {
                return None;
            }
            let backend = self.chat_backend();
            std::thread::spawn(move || {
                let capabilities = (!private || backend.has_local_weights(&model))
                    .then(|| backend.generation_capabilities(&model).ok())
                    .flatten();
                let _ = sender.send(capabilities);
            });
        } else {
            let provider = self.ai_provider()?;
            let model = self.ai_model()?.to_owned();
            if direct_binding(provider.as_ref(), &model).as_ref() != Some(binding) {
                return None;
            }
            let loopback =
                ProviderConnection::new("capabilities", provider.base_url()).looks_local();
            if !loopback && !allow_remote {
                return None;
            }
            std::thread::spawn(move || {
                let local = || {
                    provider
                        .model_details(&model)
                        .is_ok_and(|details| details.is_some_and(|details| details.local_weights))
                };
                let capabilities = (!private || local())
                    .then(|| provider.generation_capabilities(&model).ok())
                    .flatten();
                let _ = sender.send(capabilities);
            });
        }
        Some(receiver)
    }
}

pub(super) fn report_runtime_context(
    generation: &Option<GenerationDiagnostics>,
    sender: &Sender<ChatEvent>,
    measure: impl FnOnce() -> Option<u64>,
) {
    if generation
        .as_ref()
        .is_some_and(|generation| generation.resolved.requested_runtime_context.is_some())
        && let Some(tokens) = measure().and_then(NonZeroU64::new)
    {
        let _ = sender.send(ChatEvent::GenerationContext(ContextCapacity {
            tokens,
            source: ContextSource::ProviderReported,
        }));
    }
}
