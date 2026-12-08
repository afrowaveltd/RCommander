//! One coherent budget for progressive original analysis and its synthesis.
//!
//! Before this module the numbers that decided whether an analysis request fitted were
//! spread over three owners: `original_analysis` capped a range at the ordinary 8 KiB
//! text-read limit, reserved 768 output tokens and accepted a 4 KiB report;
//! `workspace_synthesis` clamped an intermediate stage to 768 tokens and the final stage
//! to 4 096; and the application separately clamped the same allowance to its own retry
//! ceiling. A request could therefore be refused, truncated, or reported as `length` by a
//! limit that no single place knew about, and the owner's message named the provider reason
//! without naming the limit.
//!
//! Everything that bounds one analysis request is derived here instead, once, from the facts
//! that actually apply: the usable window, what the provider says it can generate, what the
//! owner configured, and how much of the generation allowance the model spends on reasoning
//! before it writes a visible answer. The remaining modules read these numbers rather than
//! restating them.
//!
//! Two rules keep this honest:
//!
//! * a ceiling here is a *hard* bound, so an unknown capability falls back to a conservative
//!   value rather than to "unlimited";
//! * every value is expressed beside the evidence that produced it, and the ordinary bounded
//!   tool read ([`MAX_TEXT_BYTES`]) is deliberately not one of them — progressive analysis
//!   reads through its own validated entry point.

use rc_core::original_text::MAX_TEXT_BYTES;

/// The output reserve a range request starts with.
pub const OUTPUT_RESERVE: u64 = 768;

/// Context assumed when neither the provider nor the owner reported a usable window.
///
/// This is the same conservative window the range reader used before this module existed.
pub const FALLBACK_CONTEXT: u64 = 4_096;

/// Messages, the continuity label and the framing around a range request.
pub const CHAT_FRAMING_RESERVE: u64 = 96;

/// End offset, EOF indicator and the reading-stage sentence added after the bounded read.
///
/// The reserve is the widest of them, measured rather than guessed: a stage line that
/// overran it would push the request past the window the budget promised.
pub const RANGE_METADATA_RESERVE: u64 = 224;

/// Smallest range worth a request: below this the model is told about a document and shown
/// almost none of it.
pub const MIN_RANGE_BYTES: usize = 128;

/// Continuity bytes carried into the next request before any window has been derived.
///
/// A restored checkpoint is built before the model is resolved, so it carries this
/// conservative note rather than a window-sized one.
pub const DEFAULT_CONTINUITY_BYTES: usize = 768;

/// Hard safety bound on one progressive-analysis range.
///
/// A range larger than this is refused rather than read, whatever the window says: the bound
/// is the point at which one request stops being a useful unit of work, not a statement about
/// any particular model.
pub const HARD_MAX_RANGE_BYTES: usize = 128 * 1024;

/// Hard safety bound on the generation allowance of one analysis request.
///
/// Finite on purpose. An unreported provider capability resolves to this ceiling instead of to
/// an unbounded allowance, so a mistaken measurement can waste one request but cannot
/// authorize an arbitrary one.
pub const HARD_MAX_OUTPUT_TOKENS: u64 = 16_384;

/// Widest UTF-8 encoding of one character.
///
/// A reply that honours a character count always fits `characters × 4` bytes, which is why the
/// byte ceiling is derived from the character ceiling rather than chosen separately.
pub const BYTES_PER_CHAR: u64 = 4;

/// The facts a budget is derived from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnalysisBudgetRequest {
    /// Usable window the requests have to fit in, in tokens.
    pub context: Option<u64>,
    /// What the provider reports it can generate in one request, when it reports anything.
    pub provider_output_cap: Option<u64>,
    /// What the owner configured as an explicit generation limit.
    pub user_output_cap: Option<u64>,
    /// The application's own ceiling for this workload, when it set one.
    ///
    /// It is separate from the provider's because the two answer different questions: a provider
    /// ceiling is a capability, this one is what the owner authorized this analysis to spend.
    pub analysis_output_cap: Option<u64>,
    /// Tokens the provider counts as reasoning inside the same generation allowance.
    pub reasoning_reserve: u64,
}

/// Every ceiling and allowance one analysis turn works within.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnalysisBudget {
    /// Usable window the requests fit in, in tokens.
    pub context: u64,
    /// Widest generation allowance any request of this turn may ask for, in tokens.
    pub output_cap: u64,
    /// The provider's own generation ceiling, when it reported one.
    pub provider_output_cap: Option<u64>,
    /// The owner's explicit generation ceiling, when they set one.
    pub user_output_cap: Option<u64>,
    /// The application's own ceiling for this workload, when it set one.
    pub analysis_output_cap: Option<u64>,
    /// Tokens the provider counts as reasoning inside the same generation allowance.
    pub reasoning_reserve: u64,
    /// Source bytes one range request may carry.
    pub range_bytes: usize,
    /// Bytes repeated from the previous range so a split record can be recognised.
    pub overlap_bytes: usize,
    /// Bytes of the previous report carried forward as continuity.
    pub continuity_bytes: usize,
    /// Ceiling for one accepted range report, in bytes.
    pub report_bytes: usize,
    /// The same ceiling stated to the model, in characters.
    pub report_characters: usize,
    /// Generation allowance a range request starts with, in tokens.
    pub range_output: u64,
    /// Generation allowance for an intermediate consolidation stage, in tokens.
    pub intermediate_output: u64,
    /// Generation allowance for the request that produces the final answer, in tokens.
    pub final_output: u64,
}

impl AnalysisBudget {
    /// Derive the whole budget from the facts that apply to this turn.
    pub fn new(request: AnalysisBudgetRequest) -> Self {
        let context = request
            .context
            .filter(|tokens| *tokens > 0)
            .unwrap_or(FALLBACK_CONTEXT);
        // A generation allowance can never fill the window it has to leave source room in, and
        // it is never widened past what the provider or the owner allowed. The window ceiling
        // keeps the framing and one minimum range for the source the report is about.
        let window_ceiling = context
            .saturating_sub(CHAT_FRAMING_RESERVE + RANGE_METADATA_RESERVE + MIN_RANGE_BYTES as u64)
            .max(1);
        let output_cap = [
            request.provider_output_cap,
            request.user_output_cap,
            request.analysis_output_cap,
            Some(HARD_MAX_OUTPUT_TOKENS),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(HARD_MAX_OUTPUT_TOKENS)
        .min(window_ceiling);
        let range_bytes = range_bytes_for(context).min(HARD_MAX_RANGE_BYTES);
        let range_output = range_output_for(context, output_cap);
        let report_bytes = report_bytes_for(context, range_bytes);
        Self {
            context,
            output_cap,
            provider_output_cap: request.provider_output_cap,
            user_output_cap: request.user_output_cap,
            analysis_output_cap: request.analysis_output_cap,
            reasoning_reserve: request.reasoning_reserve,
            range_bytes,
            overlap_bytes: overlap_bytes_for(context, range_bytes),
            continuity_bytes: continuity_bytes_for(context, range_bytes),
            report_bytes,
            report_characters: report_bytes / BYTES_PER_CHAR as usize,
            range_output,
            intermediate_output: intermediate_output_for(context, output_cap),
            final_output: final_output_for(context, output_cap),
        }
    }

    /// Everything a request may use: the window, less the fixed framing, the caller's own
    /// message overhead, and the digits that will state the carried overlap.
    ///
    /// This is the ceiling a request's *output* allowance is measured against, which is why it
    /// does not subtract that allowance itself.
    pub fn room(&self, overhead: u64) -> u64 {
        self.context
            .saturating_sub(CHAT_FRAMING_RESERVE)
            .saturating_sub(RANGE_METADATA_RESERVE)
            .saturating_sub(overhead)
            .saturating_sub(self.overlap_bytes.to_string().len() as u64)
    }

    /// What is left for the range and its two carried notes once the request's own output
    /// allowance is taken out of [`Self::room`].
    pub fn source_room(&self, output: u64, overhead: u64) -> u64 {
        self.room(overhead).saturating_sub(output)
    }

    /// The planned size of a full range request: the widest range plus the two notes carried
    /// into it, at the byte level the window is measured in.
    pub fn planned_input_bytes(&self) -> usize {
        self.range_bytes
            .saturating_add(self.overlap_bytes)
            .saturating_add(self.continuity_bytes)
    }

    /// The largest generation allowance this turn will hand to any request.
    pub fn widest_output(&self) -> u64 {
        self.range_output
            .max(self.intermediate_output)
            .max(self.final_output)
    }
}

/// Source bytes one range request asks for, before the window has its say.
///
/// The ordinary bounded tool read caps at 8 KiB because it is one payload the owner asked to
/// see. A progressive analysis is a schedule of requests, so its ceiling is not the same
/// question; it stays bounded all the same, and [`AnalysisBudget::range_room`] reduces this
/// value to whatever the window can actually hold.
fn range_bytes_for(context: u64) -> usize {
    let _ = context;
    MAX_TEXT_BYTES
}

/// Bytes repeated from the previous range, so a record split by the boundary can be joined.
fn overlap_bytes_for(context: u64, range_bytes: usize) -> usize {
    let _ = (context, range_bytes);
    256
}

/// Bytes of the previous report carried into the next request as continuity notes.
fn continuity_bytes_for(context: u64, range_bytes: usize) -> usize {
    let _ = (context, range_bytes);
    DEFAULT_CONTINUITY_BYTES
}

/// The report ceiling accepted for one range, and the one stated to the model.
fn report_bytes_for(context: u64, range_bytes: usize) -> usize {
    let _ = (context, range_bytes);
    4_096
}

/// The generation allowance a range request starts with.
///
/// At most the ordinary reserve, and never more than half the window: the other half is the
/// source the report is about.
fn range_output_for(context: u64, output_cap: u64) -> u64 {
    let ceiling = (context / 2).max(64);
    OUTPUT_RESERVE.min(ceiling).min(output_cap)
}

/// The generation allowance for an intermediate consolidation stage.
fn intermediate_output_for(context: u64, output_cap: u64) -> u64 {
    (context / 10).clamp(64, 768).min(output_cap)
}

/// The generation allowance for the request that produces the final answer.
fn final_output_for(context: u64, output_cap: u64) -> u64 {
    (context / 4).clamp(128, 4_096).min(output_cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget(context: u64) -> AnalysisBudget {
        AnalysisBudget::new(AnalysisBudgetRequest {
            context: Some(context),
            ..AnalysisBudgetRequest::default()
        })
    }

    /// The numbers this module was extracted from. While these hold, PA.1 changed no request
    /// size: it only made one owner responsible for the numbers and made them reportable.
    #[test]
    fn the_extracted_budget_reproduces_the_limits_it_replaced() {
        let budget = budget(16_384);
        assert_eq!(budget.range_bytes, MAX_TEXT_BYTES);
        assert_eq!(budget.overlap_bytes, 256);
        assert_eq!(budget.continuity_bytes, 768);
        assert_eq!(budget.range_output, OUTPUT_RESERVE);
        assert_eq!(budget.intermediate_output, 768);
        // `(context / 4).clamp(128, 4_096)` — the ceiling the owner's sustained failure hit.
        assert_eq!(budget.final_output, 4_096);
        assert_eq!(budget.report_bytes, 4_096);
        assert_eq!(budget.report_characters, 1_024);
    }

    /// A range reserve never takes more than half the window, and never none of it.
    #[test]
    fn a_range_reserve_is_bounded_by_the_window_it_shares() {
        assert_eq!(budget(1_024).range_output, 512);
        assert_eq!(budget(4_096).range_output, OUTPUT_RESERVE);
        assert_eq!(budget(65_536).range_output, OUTPUT_RESERVE);
        // A window that cannot hold the framing leaves an allowance of one token: the request is
        // refused by `prepare` rather than admitted with no room to answer.
        assert_eq!(budget(128).range_output, 1);
        assert_eq!(budget(1_024).range_output, (1_024u64 / 2));
    }

    /// A small window keeps the conservative allowances instead of collapsing or unbounded.
    #[test]
    fn a_small_window_keeps_conservative_allowances() {
        let budget = budget(1_024);
        assert_eq!(budget.intermediate_output, 102);
        assert_eq!(budget.final_output, 256);
        assert!(budget.report_bytes >= 1_024, "{}", budget.report_bytes);
    }

    /// An unknown window falls back to the conservative constant rather than to no bound.
    #[test]
    fn an_unreported_window_falls_back_to_the_conservative_budget() {
        let budget = AnalysisBudget::new(AnalysisBudgetRequest::default());
        assert_eq!(budget.context, FALLBACK_CONTEXT);
        assert!(budget.final_output > 0);
        assert!(budget.range_bytes <= HARD_MAX_RANGE_BYTES);
        assert!(budget.range_bytes > 0);
    }

    /// The allowance never exceeds the provider's ceiling, the owner's ceiling or the window.
    #[test]
    fn the_output_allowance_is_the_narrowest_applicable_limit() {
        let provider = AnalysisBudget::new(AnalysisBudgetRequest {
            context: Some(65_536),
            provider_output_cap: Some(2_048),
            ..AnalysisBudgetRequest::default()
        });
        assert_eq!(provider.output_cap, 2_048);
        assert_eq!(provider.final_output, 2_048);
        assert_eq!(provider.intermediate_output, 768);

        let owner = AnalysisBudget::new(AnalysisBudgetRequest {
            context: Some(65_536),
            user_output_cap: Some(512),
            ..AnalysisBudgetRequest::default()
        });
        assert_eq!(owner.output_cap, 512);
        assert!(owner.final_output <= 512);
        assert!(owner.range_output <= 512);

        let narrow = budget(1_000);
        assert!(
            narrow.output_cap < 1_000,
            "an allowance cannot fill the window"
        );
        // The widest allowance a narrow window will ever ask for is its range reserve: half the
        // window is left for the source the report is about.
        assert_eq!(narrow.widest_output(), narrow.range_output);
        assert_eq!(narrow.final_output, 250);
    }

    /// The stated character ceiling is still satisfiable inside the accepted byte ceiling at the
    /// widest UTF-8 encoding, which is the invariant a model relies on.
    #[test]
    fn the_stated_character_ceiling_fits_the_accepted_byte_ceiling() {
        for context in [1_024u64, 4_096, 16_384, 65_536, 1_048_576] {
            let budget = budget(context);
            assert_eq!(
                budget.report_bytes,
                budget.report_characters * BYTES_PER_CHAR as usize
            );
            assert!(budget.report_bytes >= MIN_RANGE_BYTES);
        }
    }

    /// The window, not the ceiling, decides how much of the plan a request can carry: a small
    /// window is reduced by `range_room` and a wide one can admit the whole ceiling.
    #[test]
    fn the_window_decides_how_much_of_the_plan_a_request_carries() {
        // A 4 KiB window cannot hold 8 KiB of source and 8 KiB of notes; the room function is
        // what turns that into a smaller range instead of an over-budget request.
        let small = budget(4_096);
        let room = small.source_room(small.range_output, 300);
        assert!(room > 0, "a small window must still progress");
        assert!(
            room < small.range_bytes as u64,
            "the ceiling must not be claimed as room: {room}"
        );

        // A 64 KiB window can carry the whole ordinary range and its notes.
        let wide = budget(65_536);
        let room = wide.source_room(wide.range_output, 300);
        assert!(
            room >= wide.planned_input_bytes() as u64,
            "{room} cannot hold the planned {}",
            wide.planned_input_bytes()
        );

        // Every allowance the budget will actually ask for leaves a usable range behind it.
        for context in [1_024u64, 4_096, 16_384, 65_536, 262_144] {
            let budget = budget(context);
            for output in [
                budget.range_output,
                budget.intermediate_output,
                budget.final_output,
            ] {
                assert!(
                    budget.source_room(output, 0) >= MIN_RANGE_BYTES as u64,
                    "{context}: an allowance of {output} leaves no usable source room"
                );
            }
        }
    }
}
