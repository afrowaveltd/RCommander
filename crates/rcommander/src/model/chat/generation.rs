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
use rc_runtime::chat_context::{
    ProjectionError, TechnicalCompressionReport, WindowShare, WindowShortfall,
};
use rc_runtime::original_analysis::{AnalysisError, AnalysisRangeBudget, RangeRefusal};
use rc_runtime::workspace_synthesis::SynthesisRequestBudget;
use rc_runtime::{Backend, DispatchRequest, LlmBackend};
use std::num::NonZeroU64;
use std::sync::{Arc, mpsc::Sender};
use std::time::Duration;

pub(super) fn deepseek_defaults(binding: &GenerationBinding) -> Option<(u64, u64)> {
    rc_core::ai_configuration::deepseek_defaults(binding)
}

/// A reviewed DeepSeek send cannot probe /models. Reuse this binding's checked limits.
/// The provider may spend the entire completion on thinking even on older catalogue
/// entries without a reasoning flag. Never advertise capabilities based on that fallback.
pub(super) fn deepseek_chat_output(
    entry: &rc_core::model_catalog::ModelProfile,
    window: u64,
    history: &[Message],
    owner: Option<u64>,
    checked: Option<u64>,
    ledger: &std::sync::Mutex<rc_core::quota::QuotaLedger>,
) -> u64 {
    let ceiling = entry.max_output_tokens.into_iter().chain(checked).min();
    if let Some(requested) = owner {
        return requested.min(ceiling.unwrap_or(u64::MAX));
    }

    // Leave room for the transcript. When it already fills the window, the usual
    // projection can shorten older turns. Admission still enforces every quota.
    let prompt = rc_runtime::chat_context::framed_prompt_tokens(history);
    let fallback = REASONING_DEFAULT_OUTPUT_TOKENS.min((window / 4).max(1));
    let mut output = checked
        .unwrap_or(fallback)
        .min(ceiling.unwrap_or(u64::MAX))
        .min(window.saturating_sub(prompt).max(fallback));
    if let Ok(guard) = ledger.try_lock() {
        let now = chrono::Utc::now().timestamp();
        for id in &entry.quota_ids {
            if let rc_core::quota::Remaining::Known { tokens, .. } = guard.remaining(id, now) {
                output = output.min(tokens.saturating_sub(prompt).max(1));
            }
        }
    }
    output
}

/// Application default output allowance for a reasoning-capable routed chat when the
/// owner has not set a generation ceiling. Sixteen times the old 1,024 reserve, capped by a
/// quarter of the working window. Explicit owner limits still win and are never raised.
pub(super) const REASONING_DEFAULT_OUTPUT_TOKENS: u64 = 16_384;

/// Default output allowance for an ordinary chat when the owner did not choose one.
/// Reasoning-capable catalogue entries get a scaled reserve, capped at a quarter of the
/// known working window so small local windows still leave room for the prompt.
pub(super) fn chat_default_output(
    entry: &rc_core::model_catalog::ModelProfile,
    window: Option<u64>,
    baseline: u64,
) -> u64 {
    if !entry
        .effective_capabilities()
        .contains(&rc_core::model_catalog::Capability::Reasoning)
    {
        return baseline;
    }
    let window = window.unwrap_or(REASONING_DEFAULT_OUTPUT_TOKENS);
    REASONING_DEFAULT_OUTPUT_TOKENS.min((window / 4).max(1))
}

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
    /// What the application recommended for this turn, and why, when it made a recommendation.
    pub recommendation: Option<rc_core::generation::ContextRecommendation>,
    /// Owner-configured technical history-compression policy for this binding.
    pub technical: rc_core::compression::TechnicalCompressionSettings,
}

/// What the catalogue states about one binding's window, in two different kinds of statement.
///
/// The owner's own `context_tokens` is a ceiling they chose. A provider's recorded capacity is
/// evidence from an earlier observation, which a fresher live report may supersede. Keeping them
/// apart is what stops an old provider measurement from permanently capping a model.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CatalogueContext {
    pub owner: Option<NonZeroU64>,
    pub recorded: Option<NonZeroU64>,
}

pub(crate) struct GenerationPlan {
    binding: GenerationBinding,
    provider_managed: bool,
    task: GenerationTask,
    model: Option<GenerationPreferences>,
    model_task: Option<GenerationPreferences>,
    next: Option<GenerationPreferences>,
    /// The owner's own working window for this binding, when they stated one: a ceiling.
    configured_context: Option<NonZeroU64>,
    configured_context_source: Option<WorkingContextSource>,
    /// A window a provider reported earlier for this binding.
    ///
    /// Evidence, not a ceiling: a fresh report from the live binding supersedes it, which is what
    /// stops an old 4,096-token measurement from keeping a model in it forever.
    recorded_context: Option<NonZeroU64>,
    hard_output: Option<NonZeroU64>,
    /// The model's own file size, when the catalogue was told it: what a recommendation spends on
    /// weights before it spends anything on cache.
    weights_bytes: Option<u64>,
    /// Source bytes this turn expects to read, when the workspace knows them.
    data_bytes: Option<u64>,
    /// Owner-configured technical history-compression policy.
    technical: rc_core::compression::TechnicalCompressionSettings,
}

impl GenerationPlan {
    pub fn new(
        app: &Model,
        binding: GenerationBinding,
        task: GenerationTask,
        context: Option<CatalogueContext>,
        hard_output: Option<u64>,
    ) -> Self {
        // The catalogue is the one place that knows what a model's files occupy; a direct provider
        // may have no catalogue entry, and then the adapter's own evidence (or nothing) decides.
        let weights_bytes =
            catalogue_model(app, &binding).and_then(|model| model.observed.as_ref()?.size_bytes);
        let profiles = &app.settings.agent.generation_profiles;
        let managed = app.chat_provider_window(&binding);
        let model = profiles.get(&binding, None).cloned();
        let model_task = profiles.get(&binding, Some(task)).cloned();
        let next = app
            .chat_generation_override()
            .filter(|next| next.task == task && next.binding == binding)
            .map(|next| next.preferences.clone());
        // A recorded provider capacity is evidence about the binding, not an owner decision:
        // resolve() may use it when no live report exists, but never as a hard ceiling.
        let configured_context = context.and_then(|context| context.owner);
        let recorded_context = context.and_then(|context| context.recorded).or_else(|| {
            deepseek_defaults(&binding).and_then(|(window, _)| NonZeroU64::new(window))
        });
        let mut plan = Self {
            binding,
            provider_managed: false,
            task,
            model,
            model_task,
            next,
            configured_context,
            configured_context_source: configured_context.map(|_| WorkingContextSource::Owner),
            recorded_context,
            hard_output: hard_output.and_then(NonZeroU64::new),
            weights_bytes,
            data_bytes: None,
            technical: app.settings.agent.technical_compression,
        };
        if let Some(window) = managed.and_then(NonZeroU64::new) {
            plan.use_provider_window(window);
        }
        plan
    }

    fn use_provider_window(&mut self, window: NonZeroU64) {
        self.provider_managed = true;
        self.configured_context = None;
        self.recorded_context = Some(window);
        for prefs in [&mut self.next, &mut self.model_task, &mut self.model]
            .into_iter()
            .flatten()
        {
            prefs.working_context = None;
            prefs.runtime_context = None;
        }
    }

    /// Tell the plan how much source this turn expects to read.
    ///
    /// A progressive analysis reads ranges, so it does not need a window for the whole file; it needs
    /// one for a range plus its notes and the answer. This is the figure the recommendation turns
    /// into that, and `None` means the volume is unknown and only memory and the ceiling decide.
    pub fn reading(mut self, bytes: Option<u64>) -> Self {
        self.data_bytes = bytes;
        self
    }

    pub fn requested_output(&self) -> Option<u64> {
        self.preferred_number(|prefs| prefs.max_generated)
    }

    pub fn requested_working_context(&self) -> Option<u64> {
        self.preferred_number(|prefs| prefs.working_context)
    }

    /// Whether this turn's generation preference explicitly asks for reasoning. Unknown
    /// or provider-default values are not turned into a fixed requirement.
    pub fn requested_reasoning(&self) -> bool {
        let setting = self
            .next
            .as_ref()
            .and_then(|prefs| prefs.reasoning.as_ref())
            .or_else(|| {
                self.model_task
                    .as_ref()
                    .and_then(|prefs| prefs.reasoning.as_ref())
            })
            .or_else(|| {
                self.model
                    .as_ref()
                    .and_then(|prefs| prefs.reasoning.as_ref())
            });
        matches!(
            setting,
            Some(rc_core::generation::ReasoningSetting::Automatic)
                | Some(rc_core::generation::ReasoningSetting::On)
                | Some(rc_core::generation::ReasoningSetting::Effort(_))
                | Some(rc_core::generation::ReasoningSetting::Budget(_))
        )
    }

    /// Budget that can be used without querying the provider or changing its runtime.
    ///
    /// This is what a reviewed send uses: a review covers exactly one destination and its request,
    /// so discovery must not add an unreviewed exchange. The answer may therefore rest on the
    /// owner's own window, the catalogue's recorded provider capacity, or neither — never on a
    /// fresh probe. The owner's explicit number wins; otherwise the recorded evidence is the best
    /// statement available.
    pub fn working_context_limit(&self) -> Option<(u64, WorkingContextSource)> {
        let requested = self
            .requested_working_context()
            .and_then(NonZeroU64::new)
            .map(|tokens| (tokens.get(), WorkingContextSource::Owner));
        let stated = self
            .configured_context
            .map(|tokens| {
                (
                    tokens.get(),
                    self.configured_context_source
                        .unwrap_or(WorkingContextSource::Owner),
                )
            })
            .or_else(|| {
                self.recorded_context
                    .map(|tokens| (tokens.get(), WorkingContextSource::Provider))
            });
        match (requested, stated) {
            // An owner's own number is their statement; a stated ceiling still caps it.
            (Some((requested, _)), Some((ceiling, source))) if requested > ceiling => {
                Some((ceiling, source))
            }
            (Some(requested), _) => Some(requested),
            (None, stated) => stated,
        }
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
        // An ordinary chat has no preferences to apply only when the catalogue already states the
        // window it runs in; otherwise the plan is resolved so a live report can supply it, or so
        // the owner can be asked. A routed binding with a stated window keeps the cheaper path and
        // gets its projection from `working_context_limit`.
        if !original
            && self.model.is_none()
            && self.model_task.is_none()
            && self.next.is_none()
            && self.configured_context.is_some()
        {
            return Ok(None);
        }
        let requested_output_cap = self.requested_output();
        let mut capabilities = discover().unwrap_or_default();
        // One recommendation per turn, from the model's own cost, this machine's memory in both
        // tiers and the source the turn expects to read. It is only ever used when the owner stated
        // no window, and it is bounded by the architecture inside the resolver. An ordinary chat
        // uses it to make the unknown-window question informed.
        let recommendation_input = rc_core::generation::RecommendationInput {
            architecture: capabilities.architecture_context,
            memory: rc_core::generation::ModelMemory {
                weights_bytes: self.weights_bytes.or(capabilities.memory.weights_bytes),
                kv_bytes_per_token: capabilities.memory.kv_bytes_per_token,
            },
            system: &rc_core::hardware::MemoryFacts::now(),
            device: &rc_core::hardware::DeviceMemoryFacts::now(),
            data_bytes: self.data_bytes,
            can_request: matches!(capabilities.runtime_context, Support::Available(_)),
        };
        // A document operation sizes its window from the source it reads; an ordinary chat has no
        // source, so it aims at the model's own ceiling instead of inheriting the engine's 4,096
        // default.
        let recommendation = Some(if original {
            rc_core::generation::recommend_window(recommendation_input)
        } else {
            rc_core::generation::recommend_chat_window(recommendation_input)
        });
        if capabilities.effective_context.is_none() {
            capabilities.effective_context = measured()
                .and_then(NonZeroU64::new)
                .map(|tokens| ContextCapacity {
                    tokens,
                    source: ContextSource::ProviderReported,
                })
                // A recorded provider measurement is the best evidence left when the live binding
                // reports nothing. It is not a ceiling: a fresh report above it wins.
                .or_else(|| {
                    self.recorded_context.map(|tokens| ContextCapacity {
                        tokens,
                        source: ContextSource::ProviderReported,
                    })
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
            //
            // A thinking model spends output tokens on hidden reasoning before it can
            // write a visible answer. A fixed 1,024-token reserve is exhausted by that
            // reasoning after a few turns (DeepSeek through an Ollama Cloud alias is one
            // observed case), leaving an empty answer with `done_reason = length`. Scale
            // the application default with the working window, but never take more than
            // a quarter of it, so a small local window keeps room for the prompt.
            default_max_generated: (!original && self.binding.connection().is_some()).then(|| {
                let default = if matches!(capabilities.reasoning, Support::Available(_)) {
                    let window = self
                        .requested_working_context()
                        .or_else(|| self.configured_context.map(NonZeroU64::get))
                        .or_else(|| capabilities.effective_context.map(|c| c.tokens.get()))
                        .or_else(|| capabilities.architecture_context.map(NonZeroU64::get))
                        .or_else(|| self.recorded_context.map(NonZeroU64::get))
                        .unwrap_or(REASONING_DEFAULT_OUTPUT_TOKENS);
                    REASONING_DEFAULT_OUTPUT_TOKENS.min((window / 4).max(1))
                } else {
                    rc_runtime::dispatch::DEFAULT_MAX_OUTPUT_TOKENS
                };
                NonZeroU64::new(default).unwrap()
            }),
            direct_answers: original,
            // A document operation decides how much window it needs and asks the engine for it. The
            // capability is what authorises the question: a hosted alias reports no per-request
            // control, so nothing is requested there. See `requested_allocation` in rc-core for the
            // three rules (only when asked, only where supported, never above the architecture).
            // An ordinary chat may now ask for a window too: when the engine offers per-request
            // control (local Ollama/Strata), it asks for the chat recommendation (architecture
            // ceiling bounded by memory and the 65,536 floor); a provider without that control
            // resolves to no request, unchanged.
            request_runtime_context: if self.provider_managed {
                RuntimeContextRequest::Never
            } else {
                RuntimeContextRequest::Recommended
            },
            recommended_runtime_context: recommendation.as_ref().map(|advice| advice.tokens),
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
            recommendation,
            technical: self.technical,
        }))
    }
}

impl GenerationDiagnostics {
    /// The window question an ordinary chat must ask before it spends an unknown one.
    ///
    /// A resolved window is a fact about this binding — reported live, stated by the owner or
    /// recorded earlier — and needs no question. Only a genuine absence of all three produces this,
    /// and the choice names the exact binding so the answer is saved where the next turn will find
    /// it.
    pub(super) fn unknown_chat_window(&self) -> Option<super::ContextChoice> {
        if self.resolved.working_context.is_some() {
            return None;
        }
        Some(super::ContextChoice {
            binding: self.binding.clone(),
            task: GenerationTask::Chat,
            fallback: None,
            recommendation: self
                .recommendation
                .as_ref()
                .map(|advice| advice.tokens.get()),
            architecture: self.capabilities.architecture_context.map(NonZeroU64::get),
            source_bytes: None,
        })
    }

    pub(crate) fn projection_budget(&self) -> Option<ProjectionBudget> {
        let window = self.resolved.working_context?.get();
        let source = self.resolved.working_context_source?;
        // Even when generation is entirely provider-managed, keep the prompt
        // inside the chosen context and leave room for an answer.
        let reserved = self
            .resolved
            .max_generated
            .or(self.resolved.answer_reserve)
            .map_or(1, NonZeroU64::get);
        Some(ProjectionBudget::new((window, source), reserved).with_technical(self.technical))
    }

    pub(crate) fn direct(&self, mut request: ChatRequest) -> ChatRequest {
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
        pass.recommendation = self.recommendation.clone();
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
) -> Option<CatalogueContext> {
    let owner = entry.context_tokens.and_then(NonZeroU64::new);
    let recorded = entry.reported_context_tokens().and_then(NonZeroU64::new);
    (owner.is_some() || recorded.is_some()).then_some(CatalogueContext { owner, recorded })
}

/// Build the same generation plan an ordinary chat uses, for one binding and task.
///
/// A room participant resolves its own window and generation preferences here, so one
/// participant's smaller window can never rewrite another participant's working view.
pub(crate) fn plan_for_binding(
    app: &Model,
    binding: GenerationBinding,
    task: GenerationTask,
) -> GenerationPlan {
    let entry = catalogue_model(app, &binding);
    let context = entry.as_ref().and_then(catalogue_context);
    let hard_output = entry.as_ref().and_then(|entry| entry.max_output_tokens);
    GenerationPlan::new(app, binding, task, context, hard_output)
}

/// Numeric evidence from the most recent request projection. It carries no prompt text.
#[derive(Clone, Debug)]
pub(crate) struct RequestContextDiagnostics {
    pub model: String,
    pub source: WorkingContextSource,
    pub share: WindowShare,
    pub shortfall: Option<WindowShortfall>,
    /// What technical compression changed for this request, when the policy evaluated it.
    pub technical: Option<TechnicalCompressionReport>,
}

#[derive(Debug)]
pub(crate) struct AnalysisContextDiagnostics {
    pub model: String,
    pub source: WorkingContextSource,
    pub budget: AnalysisBudget,
    /// What the application recommended for this turn, and why — beside the window that was resolved,
    /// because the two are different facts and a reader needs both to judge the result.
    pub recommendation: Option<rc_core::generation::ContextRecommendation>,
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
pub(crate) struct ProjectionBudget {
    window: u64,
    source: WorkingContextSource,
    reserved: u64,
    technical: rc_core::compression::TechnicalCompressionSettings,
}

impl ProjectionBudget {
    pub fn new((window, source): (u64, WorkingContextSource), reserved: u64) -> Self {
        Self {
            window,
            source,
            reserved,
            // Callers wire the owner's saved policy explicitly; low-level callers keep the
            // historical fit-only behaviour unless they opt in.
            technical: rc_core::compression::TechnicalCompressionSettings {
                enabled: false,
                ..Default::default()
            },
        }
    }

    pub fn with_technical(
        mut self,
        technical: rc_core::compression::TechnicalCompressionSettings,
    ) -> Self {
        self.technical = technical;
        self
    }

    /// Fit one room request into this binding's window without tools.
    pub(crate) fn project(
        &self,
        messages: &[Message],
        current: usize,
    ) -> Result<rc_runtime::chat_context::Projection, ProjectionError> {
        rc_runtime::chat_context::project_with_technical(
            messages,
            current,
            self.window,
            self.reserved,
            &[],
            &self.technical,
        )
    }

    /// Project a request and enforce the configured technical target even if the trigger
    /// threshold is no longer crossed after another compaction step.
    pub(crate) fn project_to_target(
        &self,
        messages: &[Message],
        current: usize,
    ) -> Result<rc_runtime::chat_context::Projection, ProjectionError> {
        rc_runtime::chat_context::project_within_technical_target(
            messages,
            current,
            self.window,
            self.reserved,
            &[],
            &self.technical,
        )
    }

    /// The binding's resolved working window, in tokens.
    pub(crate) fn window_tokens(&self) -> u64 {
        self.window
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
    let report = |share, shortfall, technical| {
        let _ = sender.send(ChatEvent::RequestContext(Box::new(
            RequestContextDiagnostics {
                model: model.to_owned(),
                source: budget.source,
                share,
                shortfall,
                technical,
            },
        )));
    };
    match rc_runtime::chat_context::project_with_technical(
        messages,
        current,
        budget.window,
        budget.reserved,
        tools,
        &budget.technical,
    ) {
        Ok(projection) => {
            report(projection.share, None, projection.technical);
            Ok(projection.messages)
        }
        Err(error) => {
            if let ProjectionError::TooSmall { share, shortfall } = error {
                report(share, Some(shortfall), None);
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

/// The catalogue entry this binding names, when the owner configured one.
///
/// A direct provider bound by endpoint has no connection id; it is matched by the model it names, which
/// is the only identity such a binding has.
fn catalogue_model(
    app: &Model,
    binding: &GenerationBinding,
) -> Option<rc_core::model_catalog::ModelProfile> {
    let agent = &app.settings.agent;
    let catalogue =
        rc_core::ai_configuration::effective_chat_catalogue(agent, &agent.model_catalog);
    catalogue
        .models
        .iter()
        .find(|model| {
            model.model_id == binding.name()
                && binding
                    .connection()
                    .is_none_or(|connection| model.connection_id == connection)
        })
        .cloned()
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
    resolved.kind == rc_core::providers::ProviderKind::LocalMaxxer
        || ProviderConnection::new("context", &resolved.base_url).looks_local()
}

impl Model {
    pub(crate) fn chat_provider_window(&self, binding: &GenerationBinding) -> Option<u64> {
        let catalog = &self.settings.agent.model_catalog;
        let known = catalog.models.iter().find(|entry| {
            entry.model_id == binding.name()
                && catalog.connections.iter().any(|connection| {
                    connection.id == entry.connection_id
                        && binding.connection().is_none_or(|id| id == connection.id)
                        && connection.kind.label() == binding.provider()
                        && normalize_base_url(&connection.base_url).as_deref()
                            == Ok(binding.endpoint())
                })
        });
        known
            .and_then(|entry| rc_core::ai_configuration::remote_chat_window(catalog, entry))
            .or_else(|| deepseek_defaults(binding).map(|(window, _)| window))
    }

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

pub(crate) fn failure_key(error: &GenerationError) -> &'static str {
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
pub(crate) fn context_refusal_key(error: &ProjectionError) -> &'static str {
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
pub(crate) struct ContextRefusalWords {
    turn: String,
    answer_reserve: String,
    tool_schema: String,
    unusable_request: String,
}

impl ContextRefusalWords {
    pub(crate) fn new(model: &Model) -> Self {
        Self {
            turn: model.t("ai.chat.context_turn_too_large"),
            answer_reserve: model.t("ai.chat.context_reserve_too_large"),
            tool_schema: model.t("ai.chat.context_tools_too_large"),
            unusable_request: model.t("ai.chat.context_too_small"),
        }
    }

    pub(crate) fn for_error(&self, error: &ProjectionError) -> String {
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
            let loopback = rc_core::providers::provider_endpoint_is_local(
                provider.kind(),
                provider.base_url(),
            );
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
