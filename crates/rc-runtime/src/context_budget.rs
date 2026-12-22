//! Shared measurement and planning facts for model context (CHAT.3b).
//!
//! The service is deliberately headless and pure: callers supply the live capacity,
//! the components of the request they are about to build and any transport/usage
//! evidence. It never mixes cumulative billed tokens with the occupancy of the next
//! request, never counts a reasoning allowance twice, and keeps the accuracy and
//! source of every number explicit.

use rc_llm::{Message, ToolCall};
use serde::{Deserialize, Serialize};

/// Where the context capacity came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapacitySource {
    /// The owner explicitly configured this working context.
    OwnerConfigured,
    /// The provider or an observed provider probe reported this capacity.
    ProviderReported,
    /// A catalogue entry stated this capacity.
    ModelCatalogue,
    /// A calibrated estimate from earlier same-binding measurements.
    CalibratedEstimate,
    /// A conservative fallback rather than an unlimited window.
    ConservativeFallback,
    #[default]
    Unknown,
}

impl CapacitySource {
    pub fn code(self) -> &'static str {
        match self {
            Self::OwnerConfigured => "context.source.owner",
            Self::ProviderReported => "context.source.provider",
            Self::ModelCatalogue => "context.source.catalogue",
            Self::CalibratedEstimate => "context.source.calibrated",
            Self::ConservativeFallback => "context.source.fallback",
            Self::Unknown => "context.source.unknown",
        }
    }
}

/// How the token numbers for this request were obtained.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementAccuracy {
    /// Values returned with a completed provider request.
    ProviderReported,
    /// A compatible tokenizer or provider-supported token count for a new request.
    TokenizerMeasured,
    /// Estimate calibrated against earlier provider usage for the same model/binding.
    CalibratedEstimate,
    /// Deterministic conservative estimate.
    #[default]
    Estimated,
    /// No measurement is available.
    Unknown,
}

impl MeasurementAccuracy {
    pub fn code(self) -> &'static str {
        match self {
            Self::ProviderReported => "context.accuracy.provider",
            Self::TokenizerMeasured => "context.accuracy.tokenizer",
            Self::CalibratedEstimate => "context.accuracy.calibrated",
            Self::Estimated => "context.accuracy.estimated",
            Self::Unknown => "context.accuracy.unknown",
        }
    }
}

/// All components of one request and the separate cumulative usage figure.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextBudgetFacts {
    /// Maximum working context window in tokens, when known.
    pub max_context_tokens: Option<u64>,
    /// Maximum input tokens when the provider states a separate limit.
    pub max_input_tokens: Option<u64>,
    /// Maximum generated tokens when the provider states one.
    pub max_output_tokens: Option<u64>,
    pub capacity_source: CapacitySource,
    pub accuracy: MeasurementAccuracy,
    pub instructions_tokens: u64,
    pub history_tokens: u64,
    pub document_tokens: u64,
    pub tool_schema_tokens: u64,
    pub tool_result_tokens: u64,
    pub active_turn_tokens: u64,
    pub other_overhead_tokens: u64,
    /// Allowance for the answer (and, when shared, its reasoning).
    pub output_reserve_tokens: u64,
    /// Reasoning tokens that are part of the shared generation allowance.
    pub reasoning_reserve_tokens: u64,
    /// True when the provider counts reasoning inside `output_reserve_tokens`.
    pub reasoning_inside_output_budget: bool,
    /// Maximum serialized request body in bytes, when a transport states one.
    pub transport_limit_bytes: Option<usize>,
    /// Actual serialized request body bytes for the next request, when measured.
    pub request_bytes: Option<usize>,
    /// Cumulative billed tokens from past requests. Never used as occupancy.
    pub cumulative_billed_tokens: Option<u64>,
}

impl ContextBudgetFacts {
    pub fn total_input_tokens(&self) -> u64 {
        self.instructions_tokens
            .saturating_add(self.history_tokens)
            .saturating_add(self.document_tokens)
            .saturating_add(self.tool_schema_tokens)
            .saturating_add(self.tool_result_tokens)
            .saturating_add(self.active_turn_tokens)
            .saturating_add(self.other_overhead_tokens)
    }

    pub fn shared_reasoning_included(&self) -> bool {
        self.reasoning_inside_output_budget && self.reasoning_reserve_tokens > 0
    }

    /// Generation allowance counted once, with shared reasoning not added twice.
    pub fn generation_reserve_tokens(&self) -> u64 {
        if self.reasoning_inside_output_budget {
            self.output_reserve_tokens
                .max(self.reasoning_reserve_tokens)
        } else {
            self.output_reserve_tokens
                .saturating_add(self.reasoning_reserve_tokens)
        }
    }

    pub fn total_context_tokens(&self) -> u64 {
        self.total_input_tokens()
            .saturating_add(self.generation_reserve_tokens())
    }
}

/// Measured state of one context window and the next request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextMeasurement {
    pub max_context_tokens: Option<u64>,
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub capacity_source: CapacitySource,
    pub accuracy: MeasurementAccuracy,
    pub instructions_tokens: u64,
    pub history_tokens: u64,
    pub document_tokens: u64,
    pub tool_schema_tokens: u64,
    pub tool_result_tokens: u64,
    pub active_turn_tokens: u64,
    pub other_overhead_tokens: u64,
    pub output_reserve_tokens: u64,
    pub reasoning_reserve_tokens: u64,
    pub reasoning_inside_output_budget: bool,
    pub generation_reserve_tokens: u64,
    pub input_tokens: u64,
    pub total_tokens: u64,
    /// Usable capacity for this request: max_input if stated, otherwise max_context.
    pub usable_capacity_tokens: Option<u64>,
    pub remaining_tokens: Option<u64>,
    /// Occupancy of the usable capacity in whole percent, rounded up so exact
    /// thresholds are never missed (same arithmetic as the economic policy).
    pub occupancy_percent: Option<u8>,
    pub fits_window: Option<bool>,
    pub transport_limit_bytes: Option<usize>,
    pub request_bytes: Option<usize>,
    pub transport_fits: Option<bool>,
    pub remaining_transport_bytes: Option<usize>,
    /// Separate from occupancy: cumulative billed usage across requests.
    pub cumulative_billed_tokens: Option<u64>,
}

impl ContextMeasurement {
    pub fn available_tokens(&self) -> Option<u64> {
        self.remaining_tokens
    }

    /// True only when the capacity is known and the complete request (including
    /// its reserves) fits with zero or more tokens left and its transport fits.
    pub fn whole_request_fits(&self) -> bool {
        self.fits_window == Some(true) && self.transport_fits != Some(false)
    }
}

/// Privacy-preserving token calibration for one model/provider binding.
///
/// Only aggregate counts are stored; no user document text or identifiers are kept.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCalibration {
    pub samples: u64,
    pub measured_chars: u64,
    pub measured_tokens: u64,
}

impl TokenCalibration {
    /// Record one completed request's character count and provider-reported prompt
    /// tokens. Content is never passed here or stored.
    pub fn record(&mut self, character_count: u64, provider_prompt_tokens: u64) {
        if character_count == 0 || provider_prompt_tokens == 0 {
            return;
        }
        self.samples = self.samples.saturating_add(1);
        self.measured_chars = self.measured_chars.saturating_add(character_count);
        self.measured_tokens = self.measured_tokens.saturating_add(provider_prompt_tokens);
    }

    pub fn is_usable(&self) -> bool {
        self.samples > 0 && self.measured_chars > 0 && self.measured_tokens > 0
    }

    /// Estimate tokens for text using only the aggregate character/token ratio.
    pub fn estimate_tokens(&self, text: &str) -> Option<u64> {
        if !self.is_usable() {
            return None;
        }
        let chars = text.chars().count() as u64;
        if chars == 0 {
            return Some(0);
        }
        let tokens = (u128::from(chars) * u128::from(self.measured_tokens))
            .div_ceil(u128::from(self.measured_chars));
        Some(tokens.min(u128::from(u64::MAX)) as u64)
    }
}

/// Heuristic token estimator used when no provider/tokenizer measurement exists.
///
/// It accounts for script classes instead of applying one bytes-per-token ratio to
/// every language: ASCII/source text averages four characters per token, non-ASCII
/// Latin/other scripts two, and Arabic/Hebrew/Indic plus CJK/Hangul one to two
/// characters per token. It is deliberately deterministic and conservative enough
/// for capacity planning while letting a 1.2 MB ASCII source pass as ~300k tokens.
pub fn estimate_text_tokens(text: &str) -> u64 {
    let mut quarter_units: u64 = 0;
    for character in text.chars() {
        let code = character as u32;
        if character.is_ascii() {
            quarter_units = quarter_units.saturating_add(1); // 0.25 token / ASCII char
        } else if (0x2E80..=0x9FFF).contains(&code)
            || (0xAC00..=0xD7AF).contains(&code)
            || (0xF900..=0xFAFF).contains(&code)
            || (0x3040..=0x30FF).contains(&code)
        {
            quarter_units = quarter_units.saturating_add(4); // 1 token / CJK char
        } else if (0x0590..=0x08FF).contains(&code)
            || (0x0900..=0x0DFF).contains(&code)
            || (0x0E00..=0x0E7F).contains(&code)
        {
            quarter_units = quarter_units.saturating_add(2); // 0.5 token / Arabic etc.
        } else {
            quarter_units = quarter_units.saturating_add(2); // accented Latin / other
        }
    }
    quarter_units.div_ceil(4)
}

/// Estimate tokens for a message including framing and structured tool fields.
pub fn estimate_message_tokens(message: &Message) -> u64 {
    let mut tokens = estimate_text_tokens(&message.content).saturating_add(4);
    for call in &message.tool_calls {
        tokens = tokens.saturating_add(tool_call_tokens(call));
    }
    if message.tool_call_id.is_some() {
        tokens = tokens.saturating_add(4);
    }
    tokens.max(1)
}

fn tool_call_tokens(call: &ToolCall) -> u64 {
    let id = call.id.as_ref().map_or(0, |id| estimate_text_tokens(id));
    let name = estimate_text_tokens(&call.name);
    let arguments = estimate_text_tokens(&call.arguments.to_string());
    id.saturating_add(name)
        .saturating_add(arguments)
        .saturating_add(8)
}

pub fn estimate_messages_tokens(messages: &[Message]) -> u64 {
    messages
        .iter()
        .map(estimate_message_tokens)
        .fold(0u64, u64::saturating_add)
}

/// Actual JSON serialized size of a request-like value when it can be serialized.
pub fn serialized_request_bytes<T: Serialize>(value: &T) -> Option<usize> {
    serde_json::to_vec(value).ok().map(|bytes| bytes.len())
}

/// The headless context measurement/planning owner.
#[derive(Clone, Copy, Debug, Default)]
pub struct ContextBudgetService;

impl ContextBudgetService {
    pub fn measure(facts: &ContextBudgetFacts) -> ContextMeasurement {
        let input_tokens = facts.total_input_tokens();
        let generation_reserve_tokens = facts.generation_reserve_tokens();
        let total_tokens = input_tokens.saturating_add(generation_reserve_tokens);
        let usable_capacity_tokens = facts.max_input_tokens.or(facts.max_context_tokens);
        let remaining_tokens = usable_capacity_tokens.map(|cap| cap.saturating_sub(total_tokens));
        let fits_window = usable_capacity_tokens.map(|cap| total_tokens <= cap);
        let occupancy_percent = usable_capacity_tokens
            .map(|cap| rc_core::compression::occupancy_percent(total_tokens, cap));
        let transport_fits = match (facts.transport_limit_bytes, facts.request_bytes) {
            (Some(limit), Some(bytes)) => Some(bytes <= limit),
            _ => None,
        };
        let remaining_transport_bytes = match (facts.transport_limit_bytes, facts.request_bytes) {
            (Some(limit), Some(bytes)) => Some(limit.saturating_sub(bytes)),
            _ => None,
        };
        ContextMeasurement {
            max_context_tokens: facts.max_context_tokens,
            max_input_tokens: facts.max_input_tokens,
            max_output_tokens: facts.max_output_tokens,
            capacity_source: facts.capacity_source,
            accuracy: facts.accuracy,
            instructions_tokens: facts.instructions_tokens,
            history_tokens: facts.history_tokens,
            document_tokens: facts.document_tokens,
            tool_schema_tokens: facts.tool_schema_tokens,
            tool_result_tokens: facts.tool_result_tokens,
            active_turn_tokens: facts.active_turn_tokens,
            other_overhead_tokens: facts.other_overhead_tokens,
            output_reserve_tokens: facts.output_reserve_tokens,
            reasoning_reserve_tokens: facts.reasoning_reserve_tokens,
            reasoning_inside_output_budget: facts.reasoning_inside_output_budget,
            generation_reserve_tokens,
            input_tokens,
            total_tokens,
            usable_capacity_tokens,
            remaining_tokens,
            occupancy_percent,
            fits_window,
            transport_limit_bytes: facts.transport_limit_bytes,
            request_bytes: facts.request_bytes,
            transport_fits,
            remaining_transport_bytes,
            cumulative_billed_tokens: facts.cumulative_billed_tokens,
        }
    }

    /// Measure a concrete text/component set with the best estimator available.
    /// Provider-reported exact usage is represented by the caller setting
    /// `accuracy = ProviderReported`; a compatible tokenizer by
    /// `TokenizerMeasured`; otherwise calibration then the deterministic estimate.
    pub fn measure_text(
        facts: &ContextBudgetFacts,
        calibration: Option<&TokenCalibration>,
        text: &str,
    ) -> (u64, MeasurementAccuracy) {
        if facts.accuracy == MeasurementAccuracy::TokenizerMeasured {
            return (
                estimate_text_tokens(text),
                MeasurementAccuracy::TokenizerMeasured,
            );
        }
        if let Some(calibration) = calibration
            && let Some(tokens) = calibration.estimate_tokens(text)
        {
            return (tokens, MeasurementAccuracy::CalibratedEstimate);
        }
        (estimate_text_tokens(text), MeasurementAccuracy::Estimated)
    }
}

/// What a source analysis planner should do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WholeSourcePlan {
    /// Send the complete authorized source(s) in one request.
    WholeRequest,
    /// The source fits after safe compression of older history.
    CompressHistoryThenWhole,
    /// The source genuinely does not fit even after allowed compression.
    Progressive,
    /// Another demonstrated limit (for example transport) prevents the request.
    CapacityUnavailable,
}

impl WholeSourcePlan {
    pub fn code(self) -> &'static str {
        match self {
            Self::WholeRequest => "context.plan.whole",
            Self::CompressHistoryThenWhole => "context.plan.compress_then_whole",
            Self::Progressive => "context.plan.progressive",
            Self::CapacityUnavailable => "context.plan.capacity_unavailable",
        }
    }
}

/// Plan whole-source-first analysis from a measured whole request and the
/// technical compression policy. The 90% threshold never splits a source that
/// fits with its required reserves: it may only propose compressing old history.
pub fn plan_whole_source(
    whole: &ContextMeasurement,
    without_history: &ContextMeasurement,
    policy: &rc_core::compression::TechnicalCompressionSettings,
) -> WholeSourcePlan {
    if whole.max_context_tokens.is_none() && whole.usable_capacity_tokens.is_none() {
        return WholeSourcePlan::CapacityUnavailable;
    }
    if whole.transport_fits == Some(false) && without_history.transport_fits != Some(true) {
        return WholeSourcePlan::CapacityUnavailable;
    }
    if whole.whole_request_fits() {
        // Priority A: the complete authorized request fits with its reserve. The
        // technical-compression threshold is not a provider maximum and must not
        // split the source; it only matters to older history on later requests.
        return WholeSourcePlan::WholeRequest;
    }
    if without_history.whole_request_fits() && policy.enabled {
        return WholeSourcePlan::CompressHistoryThenWhole;
    }
    WholeSourcePlan::Progressive
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(window: Option<u64>, tokens: u64) -> ContextBudgetFacts {
        ContextBudgetFacts {
            max_context_tokens: window,
            capacity_source: if window.is_some() {
                CapacitySource::ModelCatalogue
            } else {
                CapacitySource::Unknown
            },
            instructions_tokens: 100,
            history_tokens: tokens.saturating_sub(100),
            output_reserve_tokens: 128,
            ..ContextBudgetFacts::default()
        }
    }

    #[test]
    fn scripts_and_languages_have_distinct_estimates_without_content_storage() {
        let ascii = estimate_text_tokens(&"a".repeat(4_000));
        let czech = estimate_text_tokens(&"č".repeat(4_000));
        let arabic = estimate_text_tokens(&"س".repeat(4_000));
        let cjk = estimate_text_tokens(&"漢".repeat(4_000));
        assert_eq!(ascii, 1_000);
        assert_eq!(czech, 2_000);
        assert_eq!(arabic, 2_000);
        assert_eq!(cjk, 4_000);
        let mut calibration = TokenCalibration::default();
        calibration.record(400, 150);
        assert!(calibration.is_usable());
        assert_eq!(calibration.estimate_tokens(&"x".repeat(800)), Some(300));
        let encoded = serde_json::to_string(&calibration).unwrap();
        assert!(!encoded.contains("private"));
        assert!(encoded.contains("\"measured_chars\":400"));
    }

    #[test]
    fn capacity_matrix_reports_unknown_exact_boundary_and_one_token_over() {
        for window in [4_096u64, 32_768, 131_072, 1_048_576] {
            let measurement = ContextBudgetService::measure(&facts(Some(window), 20));
            assert_eq!(measurement.usable_capacity_tokens, Some(window));
            assert!(measurement.whole_request_fits());
            let exact = ContextBudgetService::measure(&facts(Some(window), window - 128));
            assert_eq!(exact.remaining_tokens, Some(0));
            assert!(exact.whole_request_fits());
            let over = ContextBudgetService::measure(&facts(Some(window), window - 127));
            assert_eq!(over.remaining_tokens, Some(0));
            assert!(!over.whole_request_fits());
        }
        let unknown = ContextBudgetService::measure(&facts(None, 100));
        assert_eq!(unknown.max_context_tokens, None);
        assert_eq!(unknown.remaining_tokens, None);
        assert_eq!(unknown.fits_window, None);
        assert!(!unknown.whole_request_fits());
    }

    #[test]
    fn cumulative_billed_usage_is_never_mixed_with_current_occupancy() {
        let mut input = facts(Some(1_000), 500);
        input.cumulative_billed_tokens = Some(9_999_999);
        let measurement = ContextBudgetService::measure(&input);
        assert_eq!(measurement.occupancy_percent, Some(63));
        assert_eq!(measurement.remaining_tokens, Some(372));
        assert_eq!(measurement.cumulative_billed_tokens, Some(9_999_999));
    }

    #[test]
    fn reasoning_inside_the_shared_output_budget_is_counted_once() {
        let shared = ContextBudgetFacts {
            instructions_tokens: 100,
            output_reserve_tokens: 1_000,
            reasoning_reserve_tokens: 600,
            reasoning_inside_output_budget: true,
            ..ContextBudgetFacts::default()
        };
        assert_eq!(shared.generation_reserve_tokens(), 1_000);
        let separate = ContextBudgetFacts {
            reasoning_inside_output_budget: false,
            ..shared.clone()
        };
        assert_eq!(separate.generation_reserve_tokens(), 1_600);
        let measured = ContextBudgetService::measure(&shared);
        assert_eq!(measured.total_tokens, 1_100);
    }

    #[test]
    fn transport_limit_uses_actual_serialized_bytes_when_available() {
        let mut input = facts(Some(1_000_000), 1_000);
        input.transport_limit_bytes = Some(64 * 1024);
        input.request_bytes = Some(64 * 1024);
        let fits = ContextBudgetService::measure(&input);
        assert_eq!(fits.transport_fits, Some(true));
        assert_eq!(fits.remaining_transport_bytes, Some(0));
        input.request_bytes = Some(64 * 1024 + 1);
        let over = ContextBudgetService::measure(&input);
        assert_eq!(over.transport_fits, Some(false));
        assert!(!over.whole_request_fits());
    }

    #[test]
    fn technical_policy_defaults_are_90_to_60_and_do_not_split_a_fitting_source() {
        let policy = rc_core::compression::TechnicalCompressionSettings::default();
        assert!(policy.enabled);
        assert_eq!(policy.trigger_percent, 90);
        assert_eq!(policy.target_percent, 60);
        // 89%, exactly 90% and above 90% occupancy.
        for (tokens, expected) in [(890u64, false), (900, true), (901, true)] {
            let mut input = facts(Some(1_000), tokens);
            input.output_reserve_tokens = 0;
            let measurement = ContextBudgetService::measure(&input);
            let result =
                rc_core::compression::evaluate_technical_compression(&policy, tokens, 0, 1_000);
            let expected_percent = if tokens <= 890 {
                89
            } else if tokens == 900 {
                90
            } else {
                91
            };
            assert_eq!(measurement.occupancy_percent, Some(expected_percent));
            if expected {
                assert!(matches!(
                    result,
                    rc_core::compression::TechnicalCompressionOutcome::Compress { .. }
                ));
            } else {
                assert_eq!(
                    result,
                    rc_core::compression::TechnicalCompressionOutcome::BelowThreshold
                );
            }
        }
        // Whole source with history at 65% + document 20% = 85% is sent whole
        // even if a configured threshold were 50%; threshold is not a hard max.
        let whole = ContextBudgetService::measure(&facts(Some(1_000), 650 + 200));
        let mut low_trigger = policy.clone();
        low_trigger.trigger_percent = 50;
        assert_eq!(
            plan_whole_source(&whole, &whole, &low_trigger),
            WholeSourcePlan::WholeRequest
        );
        // Current 65% + document 40% > window: compress older history, keep the source whole.
        let without_history = ContextBudgetService::measure(&ContextBudgetFacts {
            max_context_tokens: Some(1_000),
            instructions_tokens: 50,
            document_tokens: 400,
            output_reserve_tokens: 128,
            ..ContextBudgetFacts::default()
        });
        let overflow = ContextBudgetService::measure(&facts(Some(1_000), 650 + 400));
        assert_eq!(
            plan_whole_source(&overflow, &without_history, &policy),
            WholeSourcePlan::CompressHistoryThenWhole
        );
    }
}
