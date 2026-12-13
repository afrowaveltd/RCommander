//! Provider-independent generation preferences and admission bounds.

use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;
use std::ops::RangeInclusive;

pub const PREFERRED_WORKING_CONTEXT: u64 = 16_384;

/// The window a document operation asks a local engine for when the owner stated none.
///
/// A runner allocates a context per request and otherwise keeps whatever a previous request left
/// behind — for Ollama that default is 4,096 tokens, which turns a 100 KB file into hundreds of
/// separate calls. This is the recommendation for an operation that reads documents: large enough to
/// make a range a real range, small enough to be safe on an ordinary machine, and always bounded by
/// the model's own architecture and by the owner's configured value when they set one.
pub const RECOMMENDED_WORKING_CONTEXT: u64 = 32_768;

/// Whether a workload may ask the engine to allocate a window of its own.
///
/// The policy exists because requesting a window has a cost — a larger KV cache, more memory, slower
/// prefill — so it is something an operation decides for the work it does, not a global default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RuntimeContextRequest {
    /// Use what the engine reports and the owner configures; ask for nothing.
    #[default]
    Never,
    /// Ask for the owner's configured window when they set one, and for the recommendation when
    /// they did not. Always bounded by the model's architecture and by the workload's ceiling.
    Recommended,
}

/// Context size the provider reports or the owner has configured for this binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextCapacity {
    pub tokens: NonZeroU64,
    pub source: ContextSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextSource {
    ProviderReported,
    Configured,
}

/// What set the working budget after applying the limits for this request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkingContextSource {
    Provider,
    Owner,
    TaskDefault,
    Fallback,
    RuntimeAllocation,
    Architecture,
}

/// Whether the adapter can prove that a capability is supported for this model.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Support<T> {
    #[default]
    Unknown,
    Unavailable,
    Available(T),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GenerationCapabilities {
    /// Architecture maximum, which alone cannot establish effective capacity.
    pub architecture_context: Option<NonZeroU64>,
    pub effective_context: Option<ContextCapacity>,
    /// Allowed range for a native per-request allocation control, if implemented.
    pub runtime_context: Support<RangeInclusive<NonZeroU64>>,
    pub max_generated: Option<NonZeroU64>,
    pub reasoning: Support<ReasoningOptions>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReasoningOptions {
    /// Whether reasoning can actually be disabled.
    pub off: bool,
    pub on: bool,
    /// Exact provider-defined values.
    pub efforts: Vec<String>,
    /// Level the adapter has verified to be the lowest, when known.
    pub lowest_effort: Option<String>,
    pub budget: Option<RangeInclusive<NonZeroU64>>,
    /// The provider's advertised default, when known. Leaving the setting
    /// absent still asks the provider to choose its own default.
    pub default: Option<ReasoningControl>,
}

/// A user selection. Missing settings inherit the next preference layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningSetting {
    ProviderDefault,
    Automatic,
    Off,
    On,
    Effort(String),
    Budget(NonZeroU64),
}

/// An exact supported choice for the provider adapter to translate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReasoningControl {
    Off,
    On,
    Effort(String),
    Budget(NonZeroU64),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GenerationPreferences {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_context: Option<NonZeroU64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_context: Option<NonZeroU64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_generated: Option<NonZeroU64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer_reserve: Option<NonZeroU64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningSetting>,
}

/// Settings are resolved field by field from the most specific applicable layer.
#[derive(Clone, Copy, Default)]
pub struct Preferences<'a> {
    pub request: Option<&'a GenerationPreferences>,
    pub model_task: Option<&'a GenerationPreferences>,
    pub model: Option<&'a GenerationPreferences>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningSource {
    Request,
    ModelTask,
    Model,
    TaskDefault,
    ProviderDefault,
}

/// Limits and defaults supplied by the workload that admits the request.
/// A default sets a starting preference. A maximum always applies.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GenerationLimits {
    pub max_working_context: Option<NonZeroU64>,
    /// Origin of the configured maximum, when recorded separately from an owner setting.
    pub max_working_context_source: Option<WorkingContextSource>,
    pub max_runtime_context: Option<NonZeroU64>,
    pub max_generated: Option<NonZeroU64>,
    pub default_working_context: Option<NonZeroU64>,
    /// Conservative workload budget for an unknown effective context.
    pub unknown_context_budget: Option<NonZeroU64>,
    pub default_max_generated: Option<NonZeroU64>,
    pub default_answer_reserve: Option<NonZeroU64>,
    /// Prefer a direct answer for a bounded task such as routine file analysis.
    pub direct_answers: bool,
    /// Whether this operation may ask the engine for a window of its own.
    pub request_runtime_context: RuntimeContextRequest,
}

impl GenerationLimits {
    /// Resolve a request's working budget. An explicit setting can stand in for an unknown
    /// window, bounded by the facts available for this binding. The fallback is for Auto.
    pub fn working_context(
        &self,
        capabilities: &GenerationCapabilities,
        requested: Option<NonZeroU64>,
        runtime: Option<NonZeroU64>,
    ) -> Option<NonZeroU64> {
        self.working_context_with_source(capabilities, requested, runtime)
            .map(|(tokens, _)| tokens)
    }

    /// Resolve the same working budget and retain the source of the limiting value.
    pub fn working_context_with_source(
        &self,
        capabilities: &GenerationCapabilities,
        requested: Option<NonZeroU64>,
        runtime: Option<NonZeroU64>,
    ) -> Option<(NonZeroU64, WorkingContextSource)> {
        use WorkingContextSource::*;
        // Facts about the model and the workload that cap any window, whichever came first.
        let ceiling = [
            capabilities
                .architecture_context
                .map(|tokens| (tokens, Architecture)),
            self.max_working_context
                .map(|tokens| (tokens, self.max_working_context_source.unwrap_or(Owner))),
        ]
        .into_iter()
        .flatten()
        .min_by_key(|(tokens, _)| tokens.get());
        let cap = |window: (NonZeroU64, WorkingContextSource)| match ceiling {
            Some((limit, source)) if limit < window.0 => (limit, source),
            _ => window,
        };

        // The window this request will run in, from the strongest available statement. An allocation
        // this operation asked for *is* that window: a figure a previous request left in the runner is
        // not evidence about this one, and letting it cap the budget is what made a large-window model
        // read documents in 2 KiB ranges. A capacity recorded for the binding counts as evidence too —
        // it is a statement about this model, not merely a ceiling.
        let window = runtime
            .map(|tokens| (tokens, RuntimeAllocation))
            .or_else(|| {
                capabilities.effective_context.map(|capacity| {
                    let source = match capacity.source {
                        ContextSource::ProviderReported => Provider,
                        ContextSource::Configured => Owner,
                    };
                    (capacity.tokens, source)
                })
            })
            .or_else(|| {
                self.max_working_context
                    .map(|tokens| (tokens, self.max_working_context_source.unwrap_or(Owner)))
            })
            .map(cap);

        // What the operation would prefer to work in. An owner's own number is their statement and
        // always applies; a task default is a starting point only where a window is actually known.
        let preferred = requested
            .map(|tokens| (tokens, Owner))
            .or_else(|| {
                // A task default is a starting point for work that has no window of its own. When
                // the operation asked the engine for a window, that window *is* the budget: a
                // conversational default of 16,384 must not shrink a 32,768-token allocation back
                // to half of itself, which is what made the same file cost twice the calls.
                self.default_working_context
                    .filter(|_| window.is_some() && !matches!(window, Some((_, RuntimeAllocation))))
                    .map(|tokens| (tokens, TaskDefault))
            })
            .map(cap);

        // The owner's statement is listed first so an equal value is credited to them rather than to
        // whichever fact happened to agree with it.
        [preferred, window]
            .into_iter()
            .flatten()
            .min_by_key(|(tokens, _)| tokens.get())
            .or_else(|| {
                self.unknown_context_budget.map(|fallback| {
                    (
                        fallback.min(self.default_working_context.unwrap_or(fallback)),
                        Fallback,
                    )
                })
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedGeneration {
    pub effective_context: Option<ContextCapacity>,
    pub working_context: Option<NonZeroU64>,
    pub working_context_source: Option<WorkingContextSource>,
    pub requested_runtime_context: Option<NonZeroU64>,
    /// Maximum total generation, including reasoning if the provider counts it.
    pub max_generated: Option<NonZeroU64>,
    pub answer_reserve: Option<NonZeroU64>,
    pub reasoning: Option<ReasoningControl>,
    pub reasoning_source: ReasoningSource,
}

impl ResolvedGeneration {
    /// A caller may impose a tighter output ceiling after resolving preferences.
    pub fn validate_output_limit(&self, limit: Option<NonZeroU64>) -> Result<(), GenerationError> {
        if self
            .answer_reserve
            .is_some_and(|reserve| limit.is_some_and(|limit| reserve > limit))
        {
            return Err(GenerationError::AnswerReserveDoesNotFit);
        }
        if let Some(ReasoningControl::Budget(budget)) = self.reasoning {
            let reserve = self.answer_reserve.map_or(1, NonZeroU64::get);
            if limit.is_none_or(|maximum| maximum.get().saturating_sub(reserve) < budget.get()) {
                return Err(GenerationError::ReasoningBudgetDoesNotFit);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GenerationError {
    #[error("reasoning capability is unknown for this model")]
    UnknownReasoning,
    #[error("the model does not support the requested reasoning control")]
    UnsupportedReasoning,
    #[error("the model's runtime context control is unknown")]
    UnknownRuntimeContext,
    #[error("the requested runtime context is unavailable for this model or workload")]
    UnsupportedRuntimeContext,
    #[error("the generation limit has no room for an answer")]
    InvalidOutputLimit,
    #[error("the final answer reserve does not fit the generation limit")]
    AnswerReserveDoesNotFit,
    #[error("the reasoning budget does not fit alongside the final answer reserve")]
    ReasoningBudgetDoesNotFit,
}

pub fn resolve_generation(
    capabilities: &GenerationCapabilities,
    limits: &GenerationLimits,
    preferences: Preferences<'_>,
) -> Result<ResolvedGeneration, GenerationError> {
    let layers = [
        preferences.request,
        preferences.model_task,
        preferences.model,
    ];
    let tokens = |field: fn(&GenerationPreferences) -> Option<NonZeroU64>| {
        layers.into_iter().flatten().find_map(field)
    };
    let owner_working_context = tokens(|preferences| preferences.working_context);
    let requested_runtime_context = tokens(|preferences| preferences.runtime_context)
        .or_else(|| requested_allocation(capabilities, limits, owner_working_context));
    if let Some(requested) = requested_runtime_context {
        match &capabilities.runtime_context {
            Support::Unknown => return Err(GenerationError::UnknownRuntimeContext),
            Support::Available(range)
                if range.contains(&requested)
                    && capabilities
                        .architecture_context
                        .is_none_or(|cap| requested <= cap)
                    && limits
                        .max_runtime_context
                        .is_none_or(|cap| requested <= cap) => {}
            _ => return Err(GenerationError::UnsupportedRuntimeContext),
        }
    }

    let working_limit = limits.working_context_with_source(
        capabilities,
        tokens(|preferences| preferences.working_context),
        requested_runtime_context,
    );
    let working_context = working_limit.map(|(tokens, _)| tokens);
    let output_room = working_context.map(|context| context.get() - 1);
    let max_generation_limit = [capabilities.max_generated, limits.max_generated]
        .into_iter()
        .flatten()
        .min();
    let max_generated = tokens(|preferences| preferences.max_generated)
        .or(limits.default_max_generated)
        .or(max_generation_limit)
        .and_then(|requested| {
            let maximum = [
                Some(requested.get()),
                max_generation_limit.map(NonZeroU64::get),
                output_room,
            ]
            .into_iter()
            .flatten()
            .min()?;
            NonZeroU64::new(maximum)
        });
    let answer_reserve =
        tokens(|preferences| preferences.answer_reserve).or(limits.default_answer_reserve);
    if output_room == Some(0)
        || answer_reserve
            .is_some_and(|reserve| output_room.is_some_and(|room| reserve.get() > room))
    {
        return Err(GenerationError::AnswerReserveDoesNotFit);
    }

    let (choice, reasoning_source) = layers
        .into_iter()
        .zip([
            ReasoningSource::Request,
            ReasoningSource::ModelTask,
            ReasoningSource::Model,
        ])
        .find_map(|(layer, source)| Some((layer?.reasoning.as_ref()?, source)))
        .unwrap_or(if limits.direct_answers {
            (&ReasoningSetting::Automatic, ReasoningSource::TaskDefault)
        } else {
            (
                &ReasoningSetting::ProviderDefault,
                ReasoningSource::ProviderDefault,
            )
        });
    let reasoning = choose_reasoning(&capabilities.reasoning, choice, limits.direct_answers)?;
    let resolved = ResolvedGeneration {
        effective_context: capabilities.effective_context,
        working_context,
        working_context_source: working_limit.map(|(_, source)| source),
        requested_runtime_context,
        max_generated,
        answer_reserve,
        reasoning,
        reasoning_source,
    };
    resolved.validate_output_limit(resolved.max_generated)?;
    Ok(resolved)
}

/// The window this operation asks the engine to allocate, when it asks for one at all.
///
/// Three rules, in this order: only when the workload asked ([`RuntimeContextRequest`]); only when
/// the engine can be asked (a documented per-request control, which a hosted alias does not offer);
/// and never above the model's own architecture maximum, because a request the engine cannot satisfy
/// must not become a promise. The owner's configured value wins over the recommendation, and is
/// passed through unchanged when it fits.
fn requested_allocation(
    capabilities: &GenerationCapabilities,
    limits: &GenerationLimits,
    owner_working_context: Option<NonZeroU64>,
) -> Option<NonZeroU64> {
    if limits.request_runtime_context != RuntimeContextRequest::Recommended {
        return None;
    }
    let Support::Available(range) = &capabilities.runtime_context else {
        return None;
    };
    let wanted = owner_working_context
        .map(NonZeroU64::get)
        .unwrap_or(RECOMMENDED_WORKING_CONTEXT);
    let ceiling = [
        capabilities.architecture_context.map(NonZeroU64::get),
        limits.max_runtime_context.map(NonZeroU64::get),
        Some(range.end().get()),
    ]
    .into_iter()
    .flatten()
    .min()?;
    NonZeroU64::new(wanted.min(ceiling)).filter(|tokens| range.contains(tokens))
}

fn choose_reasoning(
    support: &Support<ReasoningOptions>,
    choice: &ReasoningSetting,
    direct_answers: bool,
) -> Result<Option<ReasoningControl>, GenerationError> {
    match choice {
        ReasoningSetting::ProviderDefault => return Ok(None),
        ReasoningSetting::Automatic => {
            if let Support::Available(options) = support
                && direct_answers
            {
                if options.off {
                    return Ok(Some(ReasoningControl::Off));
                }
                return Ok(options
                    .lowest_effort
                    .as_ref()
                    .filter(|level| options.efforts.contains(level))
                    .map(|level| ReasoningControl::Effort(level.clone())));
            }
            return Ok(None);
        }
        _ => {}
    }
    let options = match support {
        Support::Available(options) => options,
        Support::Unknown => return Err(GenerationError::UnknownReasoning),
        Support::Unavailable => return Err(GenerationError::UnsupportedReasoning),
    };
    let control = match choice {
        ReasoningSetting::Off if options.off => ReasoningControl::Off,
        ReasoningSetting::On if options.on => ReasoningControl::On,
        ReasoningSetting::Effort(level) if options.efforts.contains(level) => {
            ReasoningControl::Effort(level.clone())
        }
        ReasoningSetting::Budget(amount)
            if options
                .budget
                .as_ref()
                .is_some_and(|range| range.contains(amount)) =>
        {
            ReasoningControl::Budget(*amount)
        }
        _ => return Err(GenerationError::UnsupportedReasoning),
    };
    Ok(Some(control))
}

/// Tasks with separate generation preferences in conversational use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GenerationTask {
    Chat,
    Original,
}

/// Preference identity includes the transport target so a reused connection ID
/// cannot apply a setting to a newly configured server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationBinding {
    connection: Option<String>,
    provider: String,
    endpoint: String,
    model: String,
}

impl GenerationBinding {
    pub fn new(
        connection: Option<&str>,
        provider: &str,
        endpoint: &str,
        model: &str,
    ) -> Result<Self, crate::providers::ConnectionError> {
        Ok(Self {
            connection: connection.map(str::to_string),
            provider: provider.to_string(),
            endpoint: crate::providers::normalize_base_url(endpoint)?,
            model: model.to_string(),
        })
    }

    pub fn routed(model: &crate::providers::ResolvedModel) -> Self {
        Self {
            connection: Some(model.connection_id.clone()),
            provider: model.kind.label().into(),
            endpoint: model.base_url.clone(),
            model: model.provider_model.clone(),
        }
    }

    pub fn name(&self) -> &str {
        &self.model
    }

    pub fn connection(&self) -> Option<&str> {
        self.connection.as_deref()
    }

    pub fn provider(&self) -> &str {
        &self.provider
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct GenerationProfile {
    binding: GenerationBinding,
    task: Option<GenerationTask>,
    preferences: GenerationPreferences,
}

/// Owner-selected preferences persist independently of transient metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GenerationProfiles(Vec<GenerationProfile>);

impl GenerationProfiles {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(
        &self,
        binding: &GenerationBinding,
        task: Option<GenerationTask>,
    ) -> Option<&GenerationPreferences> {
        self.0
            .iter()
            .find(|profile| &profile.binding == binding && profile.task == task)
            .map(|profile| &profile.preferences)
    }

    pub fn set(
        &mut self,
        binding: GenerationBinding,
        task: Option<GenerationTask>,
        preferences: GenerationPreferences,
    ) {
        self.0
            .retain(|profile| profile.binding != binding || profile.task != task);
        if !preferences.is_empty() {
            self.0.push(GenerationProfile {
                binding,
                task,
                preferences,
            });
        }
    }
}

impl GenerationPreferences {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}
