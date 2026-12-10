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

use rc_core::original_text::MAX_ANALYSIS_RANGE_BYTES;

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
pub const HARD_MAX_RANGE_BYTES: usize = MAX_ANALYSIS_RANGE_BYTES;

/// Largest generation allowance one range report may ask for.
///
/// A range report is durable evidence rather than an answer, so its allowance is bounded well below
/// the synthesis allowances below: above this a range is better split than described at greater
/// length.
pub const MAX_RANGE_OUTPUT_TOKENS: u64 = 4_096;

/// Largest generation allowance one intermediate consolidation stage may ask for.
pub const MAX_CONSOLIDATION_OUTPUT_TOKENS: u64 = 4_096;

/// Smallest final-answer allowance, before any cap: even a narrow window is asked for a real answer.
pub const MIN_FINAL_OUTPUT_TOKENS: u64 = 1_024;

/// Hard safety bound on the generation allowance of one analysis request.
///
/// Finite on purpose. An unreported provider capability resolves to this ceiling instead of to
/// an unbounded allowance, so a mistaken measurement can waste one request but cannot
/// authorize an arbitrary one.
pub const HARD_MAX_OUTPUT_TOKENS: u64 = 16_384;

/// Characters a detailed technical answer reaches per generated token.
///
/// Measured conservatively over English, Czech, Arabic and source code: an answer that stays under
/// `tokens × 3` characters is satisfiable inside that many tokens. The instruction the model
/// receives and the ceiling its report is validated against are both derived from this one number,
/// so they cannot disagree.
pub const CHARS_PER_TOKEN: u64 = 3;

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
    /// Limit on message text before encoding it for a bounded transport.
    prompt_bytes: Option<u64>,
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
        let range_output = range_output_for(context, range_bytes, output_cap);
        let report_bytes = report_bytes_for(range_output);
        Self {
            prompt_bytes: None,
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

    pub fn with_prompt_byte_limit(mut self, bytes: u64) -> Self {
        self.prompt_bytes = Some(bytes);
        self.range_bytes = self.range_bytes.min(bytes as usize);
        self.overlap_bytes = overlap_bytes_for(self.context, self.range_bytes);
        self.continuity_bytes = continuity_bytes_for(self.context, self.range_bytes);
        self
    }

    /// Conservative limit on prompt text bytes, before encoding for transport.
    pub fn prompt_byte_limit(&self) -> Option<u64> {
        self.prompt_bytes
    }

    /// Room for source text after the fixed messages of a transport-bound request.
    pub(crate) fn transport_room(&self, overhead: u64) -> u64 {
        self.prompt_bytes
            .map_or(u64::MAX, |limit| limit.saturating_sub(overhead))
    }

    /// Everything a request may use: the window, less the fixed framing, the caller's own
    /// message overhead, and the digits that will state the carried overlap.
    ///
    /// This is the ceiling a request's *output* allowance is measured against, which is why it
    /// does not subtract that allowance itself.
    pub fn room(&self, overhead: u64) -> u64 {
        self.context_after_prompt(overhead)
            .saturating_sub(RANGE_METADATA_RESERVE)
            .saturating_sub(self.overlap_bytes.to_string().len() as u64)
    }

    /// Estimated context after the text bytes and the range message framing.
    pub(crate) fn context_after_prompt(&self, text_bytes: u64) -> u64 {
        self.context
            .saturating_sub(CHAT_FRAMING_RESERVE)
            .saturating_sub(text_bytes)
    }

    /// What is left for the range and its two carried notes once the request's own output
    /// allowance is taken out of [`Self::room`].
    pub fn source_room(&self, output: u64, overhead: u64) -> u64 {
        self.room(overhead)
            .saturating_sub(output)
            .min(self.transport_room(overhead.saturating_add(RANGE_METADATA_RESERVE)))
    }

    /// The planned size of a full range request: the widest range plus the two notes carried
    /// into it, at the byte level the window is measured in.
    pub fn planned_input_bytes(&self) -> usize {
        self.range_bytes
            .saturating_add(self.overlap_bytes)
            .saturating_add(self.continuity_bytes)
    }

    /// The same budget with more room for one more attempt at the answer.
    ///
    /// Used after a consolidation ran out of output room: the retry reuses the accepted evidence, and
    /// this is what stops it reusing the allowance that was already proved insufficient. Every cap
    /// that applied the first time still applies — provider, owner, workload and window — so the
    /// retry asks for room that exists rather than room it wishes existed.
    pub fn raised_for_retry(&self, floor: u64) -> Self {
        let mut raised = *self;
        raised.final_output = self.final_output.max(floor.min(self.output_cap));
        raised.intermediate_output = self.intermediate_output.max(
            floor
                .min(self.output_cap)
                .min(MAX_CONSOLIDATION_OUTPUT_TOKENS),
        );
        raised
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
/// The ordinary bounded tool read caps at 8 KiB because it is one payload the owner asked to see.
/// A progressive analysis is a schedule of requests, so the same number is the wrong question: a
/// model with a large usable window should not be made to re-read its own instructions once per
/// 8 KiB merely because that is what a single tool payload may carry.
///
/// These are starting ceilings from the plan's tuning table, not a promise that the window fills:
/// [`AnalysisBudget::source_room`] reduces them to what actually fits, and a smaller window keeps a
/// smaller range. The 8 KiB band deliberately survives at the 8–16K window sizes, where the fixed
/// instructions and the carried notes are a real fraction of the window.
fn range_bytes_for(context: u64) -> usize {
    // The 8 KiB band is the ordinary tool read's own ceiling
    // (`rc_core::original_text::MAX_TEXT_BYTES`, pinned by a test below).
    match context {
        0..=4_096 => 2 * 1024,
        4_097..=16_384 => 8 * 1024,
        16_385..=32_768 => 16 * 1024,
        32_769..=65_536 => 32 * 1024,
        65_537..=262_144 => 64 * 1024,
        _ => HARD_MAX_RANGE_BYTES,
    }
}

/// Bytes repeated from the previous range, so a record split by the boundary can be joined.
///
/// Scaled from a sixteenth of the range up to 2 KiB: a bigger range needs a bigger bridge to
/// recognise a function or sentence that continues past the boundary, and a small one cannot afford
/// the 8 KiB range becoming mostly repeated text.
fn overlap_bytes_for(context: u64, range_bytes: usize) -> usize {
    let _ = context;
    (range_bytes / 16).clamp(256, 2 * 1024)
}

/// Bytes of the previous report carried into the next request as continuity notes.
///
/// A quarter of the range, so a range that grew eightfold also carries eight times the note that
/// keeps the earlier findings in view, bounded at 4 KiB: the note is a reminder of what was already
/// established, not a second copy of the evidence.
fn continuity_bytes_for(context: u64, range_bytes: usize) -> usize {
    let _ = context;
    (range_bytes / 4).clamp(DEFAULT_CONTINUITY_BYTES, 4 * 1024)
}

/// The report ceiling accepted for one range, and the one stated to the model.
///
/// Derived from the allowance that has to produce the report rather than chosen separately, so the
/// instruction the model reads and the ceiling it is validated against cannot disagree: a model told
/// to keep under N characters always fits the N x 4 byte ceiling it is checked against, and a model
/// given a wider allowance is not told to write less than it could.
///
/// The clamp is a runaway guard, not a working limit. A model that ignores the instruction cannot
/// flood the evidence carried forward, but a model that follows it is never refused.
fn report_bytes_for(range_output: u64) -> usize {
    let bytes = (range_output * CHARS_PER_TOKEN * BYTES_PER_CHAR) as usize;
    bytes.clamp(4 * 1024, 64 * 1024)
}

/// The generation allowance a range request starts with.
///
/// At least the ordinary reserve, growing with the range so that a report about 32 KiB of source is
/// not squeezed into the same 768 tokens as a report about 8 KiB. Never more than half the window:
/// the other half is the source the report is about.
fn range_output_for(context: u64, range_bytes: usize, output_cap: u64) -> u64 {
    let scaled = (range_bytes as u64 / 8).max(OUTPUT_RESERVE);
    scaled
        .min(MAX_RANGE_OUTPUT_TOKENS)
        .min((context / 2).max(64))
        .min(output_cap)
}

/// The generation allowance for an intermediate consolidation stage.
///
/// A consolidation that is allowed only 768 tokens has to *lose* the detail it was asked to
/// consolidate, which is how a capable model produced an over-compressed summary. An eighth of the
/// window, floored at the previous allowance and bounded at 4,096 tokens, gives a reduction stage
/// room to keep what it reduces.
fn intermediate_output_for(context: u64, output_cap: u64) -> u64 {
    (context / 8)
        .clamp(OUTPUT_RESERVE, MAX_CONSOLIDATION_OUTPUT_TOKENS)
        .min(output_cap)
}

/// The generation allowance for the request that produces the final answer.
///
/// This is the request the owner actually reads, so it is the most generous one: a quarter of the
/// window from 8,192 tokens upward, which is what a detailed analysis of a large source needs. A
/// small window still keeps a proportionate allowance rather than being refused, and every
/// applicable cap — provider, owner, analysis ceiling — still applies.
fn final_output_for(context: u64, output_cap: u64) -> u64 {
    (context / 4)
        .clamp(MIN_FINAL_OUTPUT_TOKENS, HARD_MAX_OUTPUT_TOKENS)
        .min(output_cap)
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

    /// The 8 KiB band is the ordinary tool read's own ceiling: an analysis at these window sizes
    /// asks for exactly the payload a single tool read may carry, and no more.
    #[test]
    fn the_middle_band_is_the_ordinary_tool_read_ceiling() {
        let ordinary = rc_core::original_text::MAX_TEXT_BYTES;
        assert_eq!(budget(8_192).range_bytes, ordinary);
        assert_eq!(budget(16_384).range_bytes, ordinary);
    }

    /// A small window keeps the conservative shape the reader was verified with: an 8 KiB cap that
    /// the window then reduces, 256-byte overlap, a 768-byte continuity note and the 768-token reserve.
    #[test]
    fn a_small_window_keeps_the_conservative_shape() {
        let budget = budget(4_096);
        assert_eq!(budget.range_bytes, 2 * 1024);
        assert_eq!(budget.overlap_bytes, 256);
        assert_eq!(budget.continuity_bytes, DEFAULT_CONTINUITY_BYTES);
        assert_eq!(budget.range_output, OUTPUT_RESERVE);
        // And the window, not the ceiling, decides what a 4K model can actually carry: the range
        // plus its two carried notes do not fit, so the room function reduces the range.
        assert!(
            budget.source_room(budget.range_output, 300) < budget.planned_input_bytes() as u64,
            "a 4 KiB window cannot hold the whole plan"
        );
    }

    /// PA.2's point: a larger usable window buys a larger range, more overlap, a longer continuity
    /// note and a bigger report, together. A model with room to work is not made to re-read every
    /// 8 KiB merely because that is what one tool payload may carry.
    #[test]
    fn a_capable_window_scales_every_reader_allowance_together() {
        let long = budget(32_768);
        let short = budget(8_192);
        assert!(
            long.range_bytes > short.range_bytes,
            "{} is not larger than {}",
            long.range_bytes,
            short.range_bytes
        );
        assert!(long.overlap_bytes > short.overlap_bytes);
        assert!(long.continuity_bytes > short.continuity_bytes);
        assert!(long.report_bytes > short.report_bytes);
        assert!(long.range_output > short.range_output);

        // The plan's tuning table, band by band, so a future change is a deliberate one.
        for (context, range) in [
            (4_096u64, 2 * 1024),
            (8_192, 8 * 1024),
            (16_384, 8 * 1024),
            (32_768, 16 * 1024),
            (65_536, 32 * 1024),
            (131_072, 64 * 1024),
            (262_144, 64 * 1024),
            (1_048_576, 128 * 1024),
        ] {
            assert_eq!(budget(context).range_bytes, range, "context {context}");
        }

        // Each allowance stays inside the band the plan set.
        for context in [1_024u64, 8_192, 32_768, 262_144, 1_048_576] {
            let budget = budget(context);
            assert!((256..=2 * 1024).contains(&budget.overlap_bytes));
            assert!((768..=4 * 1024).contains(&budget.continuity_bytes));
            assert!(
                (4 * 1024..=64 * 1024).contains(&budget.report_bytes),
                "{}",
                budget.report_bytes
            );
            assert!(budget.report_bytes >= budget.report_characters);
        }
    }

    /// The report ceiling follows the allowance that has to produce it, in both directions: a model
    /// told 1,024 characters for a 768-token allowance was being asked to compress itself, and one
    /// told 49,152 characters could not possibly fill them.
    #[test]
    fn the_report_ceiling_follows_the_allowance_that_produces_it() {
        for context in [4_096u64, 8_192, 32_768, 1_048_576] {
            let budget = budget(context);
            let writable = budget.range_output * CHARS_PER_TOKEN * BYTES_PER_CHAR;
            assert!(
                budget.report_bytes as u64 == writable.clamp(4 * 1024, 64 * 1024),
                "context {context}: {} for an allowance of {} tokens",
                budget.report_bytes,
                budget.range_output
            );
            // A model that writes at the stated character count is always accepted.
            assert_eq!(
                budget.report_bytes,
                budget.report_characters * BYTES_PER_CHAR as usize
            );
        }
    }

    /// A range reserve grows with the range it has to report on, and never takes more than half the
    /// window it shares with the source.
    #[test]
    fn a_range_reserve_is_bounded_by_the_window_it_shares() {
        // A 2 KiB range keeps the ordinary reserve: 768 tokens already covers it.
        assert_eq!(
            budget(1_024).range_output,
            512,
            "half the window, not the reserve"
        );
        assert_eq!(budget(4_096).range_output, OUTPUT_RESERVE);
        // An 8 KiB range gets an eighth of its own size as allowance: 1,024 tokens.
        assert_eq!(budget(8_192).range_output, 1_024);
        // A 32 KiB range gets a bigger report allowance, without exceeding half the window, and no
        // range asks for more than the report ceiling can express.
        assert_eq!(budget(65_536).range_output, MAX_RANGE_OUTPUT_TOKENS);
        assert_eq!(budget(1_048_576).range_output, MAX_RANGE_OUTPUT_TOKENS);
        assert!(budget(65_536).range_output <= 65_536 / 2);
        // A window that cannot hold the framing leaves an allowance of one token: the request is
        // refused by `prepare` rather than admitted with no room to answer.
        assert_eq!(budget(128).range_output, 1);
    }

    /// An explicit cap still wins over the range scaling: a provider or owner ceiling is not
    /// something a bigger window may overrule.
    #[test]
    fn a_range_reserve_never_exceeds_an_explicit_cap() {
        let capped = AnalysisBudget::new(AnalysisBudgetRequest {
            context: Some(1_048_576),
            user_output_cap: Some(300),
            ..AnalysisBudgetRequest::default()
        });
        assert_eq!(capped.range_output, 300);
        assert_eq!(capped.output_cap, 300);
    }

    /// A small window keeps proportionate allowances instead of collapsing or going unbounded.
    #[test]
    fn a_small_window_keeps_proportionate_allowances() {
        // The window ceiling (`context - framing - one minimum range`) is what binds here, not any
        // stage's own preference: a 1 KiB window cannot give a stage 768 tokens and still hold the
        // instructions that stage reads.
        let budget = budget(1_024);
        assert_eq!(budget.output_cap, 576);
        assert_eq!(budget.intermediate_output, 576);
        assert_eq!(budget.final_output, 576);
        assert!(budget.range_output > 0 && budget.range_output <= 512);
        assert!(budget.report_bytes >= 1_024, "{}", budget.report_bytes);
    }

    /// The synthesis allowances the owner actually reads, at the window sizes the plan names.
    #[test]
    fn the_synthesis_allowances_reach_the_plan_targets_on_a_capable_model() {
        for (context, intermediate, answer) in [
            (8_192u64, 1_024, 2_048),
            (16_384, 2_048, 4_096),
            (32_768, 4_096, 8_192),
            (65_536, 4_096, 16_384),
            (1_048_576, 4_096, 16_384),
        ] {
            let budget = budget(context);
            assert_eq!(
                budget.intermediate_output, intermediate,
                "context {context}"
            );
            assert_eq!(budget.final_output, answer, "context {context}");
        }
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
        // The intermediate stage wants more than this provider allows; the cap wins.
        assert_eq!(provider.intermediate_output, 2_048);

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
        // A narrow window's range reserve keeps half the window for the source it describes; the
        // consolidation allowances are bounded by the same window ceiling, which is what binds.
        assert_eq!(narrow.widest_output(), narrow.output_cap);
        assert!(narrow.range_output <= narrow.output_cap);
        assert_eq!(narrow.final_output, narrow.output_cap);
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
            room < small.planned_input_bytes() as u64,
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

        // A range allowance always leaves a usable range behind it: that request carries the
        // source. A consolidation allowance carries no source, so it only has to leave room for
        // the material it consolidates and for its own instructions.
        for context in [1_024u64, 4_096, 16_384, 65_536, 262_144] {
            let budget = budget(context);
            assert!(
                budget.source_room(budget.range_output, 0) >= MIN_RANGE_BYTES as u64,
                "{context}: a range allowance leaves no usable source room"
            );
            for output in [budget.intermediate_output, budget.final_output] {
                assert!(output > 0 && output < context, "{context}: {output}");
                assert!(
                    budget.room(0) > output,
                    "{context}: a consolidation allowance of {output} leaves no input room"
                );
            }
        }
    }
}
