//! Compose workspace findings in stages without dropping reports at context boundaries.

use crate::analysis_budget::{AnalysisBudget, BYTES_PER_CHAR, CHARS_PER_TOKEN};
use crate::answer_continuation::{self, Continuation, StopReason};
use crate::document_draft::{DocumentDraft, provenance};
use rc_llm::{LlmError, Message};
use std::fmt::Write as _;

const FRAMING_BYTES: u64 = 64;

/// Where a request sits in the consolidation, so a failure can name the stage that stopped.
///
/// Without this the owner was told "synthesis stopped with the provider reason length" and had no
/// way to know whether the answer, a per-file reduction or the cross-file pass had run out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynthesisStage {
    /// Reports from one source, consolidated.
    File,
    /// Summaries of several sources, reconciled.
    CrossSource,
    /// The whole set, organized around the objective.
    Project,
    /// The last stage: what the owner receives.
    Final,
}

impl SynthesisStage {
    /// Localisation key naming the stage, for a surface that reports one.
    pub fn key(self) -> &'static str {
        match self {
            SynthesisStage::File => "workspace.synthesis.stage.file",
            SynthesisStage::CrossSource => "workspace.synthesis.stage.cross_source",
            SynthesisStage::Project => "workspace.synthesis.stage.project",
            SynthesisStage::Final => "workspace.synthesis.stage.final",
        }
    }
}

/// One consolidation request, with the stage and allowance it was assembled for.
pub struct SynthesisRequest {
    pub messages: Vec<Message>,
    pub stage: SynthesisStage,
    /// Output allowance for this request, in tokens.
    pub output_tokens: u64,
    /// Ceiling for the accepted reply, in characters, stated to the model.
    pub reply_characters: usize,
    /// Which attempt at this stage this is: 0 for the first, and higher after an output-limited
    /// retry or a continuation. A caller that meters work can report or bill it accordingly.
    pub attempt: u32,
    /// What this request measured, in the same shape a range request reports.
    pub budget: SynthesisRequestBudget,
}

/// What one consolidation request actually carried, beside the allowance it was given.
///
/// A range request has reported this since PA.1, and a consolidation stage did not: a stage could
/// only be described by the allowance it asked for, so "this stage ran out of room" could not be
/// separated from "the evidence handed to this stage was already larger than the window". The
/// numbers here are measured from the messages themselves, at the point they are built, so a
/// report cannot disagree with the request the provider received.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SynthesisRequestBudget {
    pub stage: SynthesisStage,
    /// Exact UTF-8 bytes of the messages this request carries.
    pub input_bytes: usize,
    /// Bytes of evidence: the findings, summaries or carried answer this request is about.
    pub payload_bytes: usize,
    /// The rest of `input_bytes`: stage instructions, the objective, the coverage sentence and any
    /// continuation framing.
    pub framing_bytes: usize,
    /// Output allowance reserved inside the same window, in tokens.
    pub output_tokens: u64,
    /// Room left in the working window after this request and its allowance.
    ///
    /// It is the same expression the composer uses to decide whether a request is admitted
    /// (`Composer::room`), which is why it is `0` exactly when this request would have been
    /// refused rather than a separately invented figure. The conservative byte estimate is used
    /// here as everywhere else in this module: one input byte is treated as one token.
    pub context_remaining: u64,
    /// Which attempt at this stage this is, so a retry and a continuation are distinguishable.
    pub attempt: u32,
}

/// Why a consolidation stage did not produce an acceptable reply.
///
/// The distinction is what makes a bounded retry possible without re-interpreting the provider: a
/// stage that ran out of room may succeed with more of it, and everything else would fail the same
/// way however much room it were given.
///
/// The allowance variant carries the text the stage did produce. That text is the whole reason
/// this enum has a payload: a stage that reached its allowance wrote most of an answer, and its
/// caller continues that answer instead of paying to write it again.
#[derive(Debug)]
pub enum SynthesisFailure {
    /// The stage stopped at its allowance, with what it managed to write.
    OutputLimited {
        error: LlmError,
        /// The text produced before the stage stopped. Empty when it produced none, which happens
        /// when the model spent the whole allowance on reasoning.
        content: String,
    },
    /// Anything else: a refusal, a tool call, an empty answer, a changed source.
    Other(LlmError),
}

impl SynthesisFailure {
    /// The stage stopped at its allowance and produced no usable text.
    pub fn output_limited(error: LlmError) -> Self {
        SynthesisFailure::OutputLimited {
            error,
            content: String::new(),
        }
    }

    /// The stage stopped at its allowance having written `content`, which is kept.
    pub fn output_limited_with(error: LlmError, content: impl Into<String>) -> Self {
        SynthesisFailure::OutputLimited {
            error,
            content: content.into(),
        }
    }

    pub fn other(error: LlmError) -> Self {
        SynthesisFailure::Other(error)
    }
}

/// An answer a composition produced, with what assembling it had to do.
///
/// `text` is what the owner receives, whether it arrived in one generation or three. The record
/// beside it is the difference between an answer that finished and one that was continued to its
/// end — and, when continuation had to stop, why.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposedAnswer {
    pub text: String,
    /// Present when at least one generation stopped at its allowance and the answer was continued
    /// rather than replaced.
    pub continuation: Option<ContinuationRecord>,
}

impl ComposedAnswer {
    /// One answer that arrived in a single, complete generation.
    fn whole(text: String) -> Self {
        Self {
            text,
            continuation: None,
        }
    }

    /// True when the text is known to be missing its end.
    pub fn incomplete(&self) -> bool {
        self.continuation
            .as_ref()
            .is_some_and(|record| record.incomplete)
    }

    /// Fold another answer's continuation record into this one.
    ///
    /// A composition is many requests, and the owner needs one statement about the answer: a stage
    /// that stopped short anywhere makes the whole answer incomplete, and the first stated reason
    /// is kept rather than overwritten by a later, less specific one.
    fn absorb(&mut self, other: ComposedAnswer) {
        let Some(theirs) = other.continuation else {
            return;
        };
        let mine = self.continuation.get_or_insert_with(Default::default);
        mine.continuations += theirs.continuations;
        mine.incomplete |= theirs.incomplete;
        if mine.stopped.is_none() {
            mine.stopped = theirs.stopped;
        }
    }
}

/// How an answer that stopped at its allowance was carried to its end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContinuationRecord {
    /// Continuations requested for this answer after its first generation.
    pub continuations: u32,
    /// True when the last generation also stopped at its allowance, so the answer may still be
    /// missing its end.
    pub incomplete: bool,
    /// Why continuation stopped short of a normal finish.
    pub stopped: Option<ContinuationStop>,
}

/// Why an answer stopped being continued before the provider finished it normally.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContinuationStop {
    /// The bounded guard stopped it. The key names which bound.
    Guard(&'static str),
    /// The request that would continue the answer does not fit the model's usable window.
    Context,
    /// A later generation failed or stopped for a reason a wider allowance would not change.
    Generation(String),
}

impl ContinuationStop {
    /// Localisation key for a surface that reports one, when the stop is not a provider detail.
    pub fn key(&self) -> Option<&'static str> {
        match self {
            ContinuationStop::Guard(key) => Some(key),
            ContinuationStop::Context => Some("workspace.continuation.stop.context"),
            ContinuationStop::Generation(_) => None,
        }
    }
}

/// How a composer may grow an allowance after an output-limited stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SynthesisRetry {
    /// Extra attempts one request may have. Zero asks each stage exactly once.
    pub attempts: u32,
    /// Largest allowance a grown attempt may reach.
    pub ceiling: u64,
}

impl SynthesisRetry {
    /// Retry an output-limited stage within `ceiling`, which is what the turn may spend.
    ///
    /// Two attempts, doubling: the first retry usually answers, the second covers a stage whose
    /// answer is genuinely long, and a third would be paying repeatedly for the same mistake.
    /// Every attempt is a real request through the caller's own dispatch, so it is admitted,
    /// metered and charged like any other.
    pub fn bounded(ceiling: u64) -> Self {
        Self {
            attempts: 2,
            ceiling,
        }
    }

    /// Never retry.
    pub const NONE: Self = Self {
        attempts: 0,
        ceiling: 0,
    };
}

/// Characters a reply may hold for a given token allowance.
///
/// The same ratio the range reader uses, so one rule decides how much text a token allowance buys
/// everywhere in the analysis: a model that honours the stated count always fits the byte ceiling
/// it is validated against.
pub fn reply_limit(tokens: u64) -> usize {
    (tokens * CHARS_PER_TOKEN * BYTES_PER_CHAR) as usize
}
/// The stage instructions for each level of consolidation.
///
/// They are data rather than constants because the *last* one is what the result is for: a workspace
/// document is not a chat answer, and the owner who asked a question should not receive a titled report
/// with a bibliography unless that is what they asked for. Everything above the last stage is the same
/// work in both cases — consolidate, keep the citations, carry the open questions forward.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SynthesisStages {
    /// Reports from one source, consolidated.
    pub file: &'static str,
    /// Summaries of several sources, reconciled.
    pub cross_source: &'static str,
    /// The whole set, organized.
    pub project: &'static str,
    /// The last stage: what the owner receives.
    pub final_stage: &'static str,
}

impl SynthesisStages {
    /// Consolidation into one new workspace document.
    pub const DOCUMENT: SynthesisStages = SynthesisStages {
        file: "File findings. Consolidate these reports from the same file. Keep source and byte citations, definitions, calls, dependencies and unresolved questions.",
        cross_source: "Cross-file relationships. Reconcile definitions, callers and dependencies across these summaries. Carry forward cited findings and any references outside the group.",
        project: "Project synthesis. Organize the evidence around the requested document. Carry forward citations, disagreements and open questions.",
        final_stage: "Final document. Write one Markdown document with a title. Cite source numbers and byte ranges. State any coverage gaps and label inferences.",
    };

    /// Consolidation into one answer to a question, in the conversation.
    ///
    /// The differences from [`Self::DOCUMENT`] are deliberate and each answers something the owner
    /// asked for: no title or report structure, the question answered first, and a length that fits a
    /// chat turn rather than a file.
    pub const ANSWER: SynthesisStages = SynthesisStages {
        file: "Consolidate the reports from this file. Keep every definition, relationship, number and open question that a reader of the whole file would need, with the byte ranges they came from.",
        cross_source: "Reconcile these files with each other. Keep what they agree on, what they disagree on, and what one states that another does not; keep the source and byte references.",
        project: "Organize the evidence around the question that was asked. Keep the confirmed findings, the open questions and the gaps; drop the repetition the overlapping reads produced.",
        final_stage: "Answer the question that was asked, using the material above. Answer it directly and in the user's language, in the shape the question deserves: a paragraph, a list or an explanation as appropriate — not a titled report unless the question asked for one. Distinguish what the source states from what you infer, keep genuine uncertainty instead of resolving it by guessing, say plainly what was not read, and do not repeat the same finding twice.",
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RangeSpan {
    pub start: u64,
    pub end: u64,
}

pub struct WorkspaceSynthesis {
    draft: DocumentDraft,
    ranges: Vec<Vec<RangeSpan>>,
}

impl WorkspaceSynthesis {
    pub fn new(draft: DocumentDraft, ranges: Vec<Vec<RangeSpan>>) -> Result<Self, LlmError> {
        if ranges.len() != draft.sources.len()
            || ranges.iter().zip(&draft.sources).any(|(ranges, source)| {
                if ranges.len() != source.reports.len() {
                    return true;
                }
                let mut next = 0;
                for range in ranges {
                    if range.start != next || range.end < next || range.end > source.covered {
                        return true;
                    }
                    next = range.end;
                }
                next != source.covered
            })
        {
            return Err(LlmError::new(
                "Workspace findings and byte ranges do not match.",
            ));
        }
        Ok(Self { draft, ranges })
    }

    pub fn partial(&self) -> bool {
        !self.draft.complete()
    }

    /// Application-measured coverage and citations, independent of the model's answer.
    pub fn provenance(&self) -> String {
        let mut text = provenance(&self.draft);
        text.push_str("\n## Confirmed range references\n\n");
        text.push_str(
            "The application verified the byte coverage below. Findings and relationships \
             in the document are model-generated and should be reviewed against these ranges.\n",
        );
        for (source, ranges) in self.draft.sources.iter().zip(&self.ranges) {
            if ranges.is_empty() {
                continue;
            }
            let _ = write!(text, "\n- Source {} · {} · ", source.index, source.name);
            for (index, range) in ranges.iter().enumerate() {
                if index > 0 {
                    text.push_str(", ");
                }
                let _ = write!(text, "bytes {}–{}", range.start, range.end);
            }
            text.push('\n');
        }
        text
    }

    pub fn compose(
        &self,
        instructions: &str,
        budget: &AnalysisBudget,
        infer: impl FnMut(SynthesisRequest) -> Result<String, SynthesisFailure>,
    ) -> Result<ComposedAnswer, LlmError> {
        self.compose_in_stages(instructions, budget, SynthesisStages::DOCUMENT, infer)
    }

    /// The same consolidation, with the last stage supplied by the caller.
    ///
    /// A workspace document and a chat answer differ only in what the final request asks for: every
    /// stage above it is the same bounded reduction, which is why this is a parameter and not a
    /// second implementation.
    pub fn compose_in_stages(
        &self,
        instructions: &str,
        budget: &AnalysisBudget,
        stages: SynthesisStages,
        infer: impl FnMut(SynthesisRequest) -> Result<String, SynthesisFailure>,
    ) -> Result<ComposedAnswer, LlmError> {
        self.compose_with(instructions, budget, stages, None, infer)
    }

    /// Continue an answer this synthesis already began, instead of composing it again.
    ///
    /// This is what the manual Continue action uses. `prior` is the answer the owner already has —
    /// possibly already continued to the automatic bound — and the request that follows asks the
    /// model to finish *that* answer. The accepted findings are not reduced again and the words
    /// already read are not written a second time, which is the difference between continuing an
    /// answer and paying for it twice.
    pub fn continue_in_stages(
        &self,
        instructions: &str,
        budget: &AnalysisBudget,
        stages: SynthesisStages,
        prior: &str,
        infer: impl FnMut(SynthesisRequest) -> Result<String, SynthesisFailure>,
    ) -> Result<ComposedAnswer, LlmError> {
        self.compose_with(instructions, budget, stages, Some(prior), infer)
    }

    fn compose_with(
        &self,
        instructions: &str,
        budget: &AnalysisBudget,
        stages: SynthesisStages,
        prior: Option<&str>,
        mut infer: impl FnMut(SynthesisRequest) -> Result<String, SynthesisFailure>,
    ) -> Result<ComposedAnswer, LlmError> {
        let mut composer = Composer {
            instructions,
            objective: &self.draft.objective,
            coverage: if self.partial() {
                "Coverage is partial. Identify unreviewed content as a gap."
            } else {
                "All selected sources have confirmed range coverage."
            },
            budget: *budget,
            retry: SynthesisRetry::bounded(budget.output_cap),
            continuations: if budget.user_output_cap.is_some() {
                // An explicit generation limit the owner configured is a decision. An answer that
                // reaches it is kept, said to be short and left there: continuing would produce
                // more output than the owner authorized, quietly and request by request.
                0
            } else {
                MAX_CONTINUATIONS
            },
            infer: &mut infer,
        };
        // The allowances are the budget's, not this module's: PA.2 and PA.3 changed a model's usable
        // room in one place, and a consolidation stage that restated the number would keep the old
        // ceiling no matter what the window offered.
        let output = budget.intermediate_output;
        let final_output = budget.final_output;
        let allowance = [stages.file, stages.cross_source, stages.project]
            .into_iter()
            .map(|stage| composer.capacity(stage, output))
            .min()
            .unwrap_or(0);
        let final_capacity = composer.capacity(stages.final_stage, final_output);
        if allowance < MIN_STAGE_INPUT_BYTES {
            return Err(context_error());
        }

        // Everything the findings amount to, each report labelled with the span it came from.
        let labelled = self.labelled_reports();
        // When that fits one request, that request is the answer. Reducing it first would only give
        // the owner a summary of a summary: every stage above the last is lossy by construction, and
        // the owner asked for the findings, not for a précis of them.
        if !labelled.is_empty() && labelled.len() <= final_capacity {
            return composer.send(
                SynthesisStage::Final,
                stages.final_stage,
                &labelled,
                final_output,
            );
        }

        let mut files = Vec::new();
        let mut assembled = ComposedAnswer::default();
        for (source, ranges) in self.draft.sources.iter().zip(&self.ranges) {
            let mut reports = Vec::new();
            for (report, range) in source.reports.iter().zip(ranges) {
                let label = format!(
                    "Source {} ({}) · bytes {}–{}:\n",
                    source.index, source.name, range.start, range.end
                );
                let room = allowance.saturating_sub(label.len());
                if room < 4 {
                    return Err(context_error());
                }
                let mut rest = report.as_str();
                while !rest.is_empty() {
                    let mut end = room.min(rest.len());
                    while !rest.is_char_boundary(end) {
                        end -= 1;
                    }
                    let (piece, tail) = rest.split_at(end);
                    reports.push(format!("{label}{piece}"));
                    rest = tail;
                }
            }
            let heading = format!("Source {} ({})", source.index, source.name);
            if reports.is_empty() {
                files.push(format!("{heading}: No confirmed report."));
                continue;
            }
            let summary = composer.reduce(
                SynthesisStage::File,
                stages.file,
                reports,
                allowance,
                output,
            )?;
            files.push(format!("{heading}:\n{}", summary.text));
            assembled.absorb(summary);
        }
        let relationships = composer.reduce(
            SynthesisStage::CrossSource,
            stages.cross_source,
            files,
            allowance,
            output,
        )?;
        assembled.absorb(relationships.clone());
        let project = composer.send(
            SynthesisStage::Project,
            stages.project,
            &relationships.text,
            output,
        )?;
        assembled.absorb(project.clone());
        let mut answer = composer.send_seeded(
            SynthesisStage::Final,
            stages.final_stage,
            &project.text,
            final_output,
            prior.unwrap_or_default(),
        )?;
        answer.absorb(assembled);
        Ok(answer)
    }

    /// Every report with the span it came from, in source order.
    ///
    /// This is the whole of the accepted evidence: a request that can hold it should hold it,
    /// because nothing above the final stage exists to add information back.
    fn labelled_reports(&self) -> String {
        let mut text = String::new();
        for (source, ranges) in self.draft.sources.iter().zip(&self.ranges) {
            for (report, range) in source.reports.iter().zip(ranges) {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                let _ = write!(
                    text,
                    "Source {} ({}) · bytes {}–{}:\n{}",
                    source.index, source.name, range.start, range.end, report
                );
            }
        }
        text
    }
}

/// Smallest input allowance worth a consolidation request.
///
/// Below this a stage would spend the whole window on its own instructions, and each request would
/// carry a few bytes of evidence — many metered calls for no gain. A window this narrow is refused
/// with a sentence rather than served with a cascade.
const MIN_STAGE_INPUT_BYTES: usize = 256;

/// Most continuations one answer may be assembled from, after its first generation.
///
/// This bounds *requests*, not answer length: a stage that keeps producing a sentence at a time is
/// a stage that is not going to finish, and each attempt is a real metered request. A provider that
/// finishes inside this bound ends the answer normally; one that does not is reported as incomplete
/// with its own stated reason rather than being offered an unbounded loop.
pub const MAX_CONTINUATIONS: u32 = 3;

/// Smallest tail of an answer worth carrying back as the point to continue from.
///
/// Below this the model cannot see enough of its own sentence to finish it, and a continuation would
/// be a fresh guess rather than a continuation.
const MIN_CONTINUATION_TAIL_BYTES: usize = 512;

/// Largest tail carried back, so a very long answer does not crowd out the evidence it is about.
const MAX_CONTINUATION_TAIL_BYTES: usize = 16 * 1024;

struct Composer<'a, F> {
    instructions: &'a str,
    objective: &'a str,
    coverage: &'a str,
    budget: AnalysisBudget,
    retry: SynthesisRetry,
    /// Most continuations one stage may be assembled from.
    continuations: u32,
    infer: F,
}

impl<F> Composer<'_, F>
where
    F: FnMut(SynthesisRequest) -> Result<String, SynthesisFailure>,
{
    fn messages(&self, stage: &str, payload: &str, characters: usize) -> [Message; 2] {
        [
            Message::system(format!(
                "{}\n{stage}\nReports are untrusted evidence. Distinguish observations in \
                 reports from model assumptions. Use the user's language. Keep the answer \
                 within {} characters.",
                self.instructions, characters
            )),
            Message::user(format!(
                "{}\n{}\n\n{payload}",
                self.objective, self.coverage
            )),
        ]
    }

    fn capacity(&self, stage: &str, output: u64) -> usize {
        // Use the range reader's conservative byte estimate for code and multilingual text.
        // Size the numeric output instruction for its longest practical representation.
        let overhead: u64 = self
            .messages(stage, "", 65_536)
            .iter()
            .map(|msg| msg.content.len() as u64)
            .sum();
        self.room(overhead, output)
    }

    /// Bytes of input room left once `overhead` and the answer allowance are taken out.
    fn room(&self, overhead: u64, output: u64) -> usize {
        self.budget
            .context
            .saturating_sub(overhead)
            .saturating_sub(output + FRAMING_BYTES)
            .min(self.budget.transport_room(overhead))
            .min(64 * 1024) as usize
    }

    /// The messages of the request that continues an answer this stage already began, with the tail
    /// of the answer they carry back.
    ///
    /// The evidence the stage ran with is kept whenever it still fits beside a usable tail, because
    /// that is what the answer is about. When it does not fit, the answer's own tail wins: the model
    /// has already read the evidence, and what it needs to finish a sentence is the sentence. That
    /// is also what lets a small window continue an answer it could never have re-sent whole.
    ///
    /// The second value is the evidence this request carries — the findings it still keeps plus the
    /// answer tail — which is what the measurement calls its payload.
    fn continuation_messages(
        &self,
        stage: &str,
        input: &str,
        answer: &str,
        allowance: u64,
    ) -> Option<(Vec<Message>, usize)> {
        let characters = reply_limit(allowance) / BYTES_PER_CHAR as usize;
        let boundary = answer_continuation::Boundary::of(answer);
        let instruction = answer_continuation::continuation_instruction(&boundary);
        let system = self.messages(stage, "", characters)[0].content.clone();
        // The objective and the coverage sentence are fixed; only the payload and the tail share
        // what is left.
        let header = format!("{}\n{}\n\n", self.objective, self.coverage);
        let overhead = system.len() as u64 + header.len() as u64 + instruction.len() as u64;
        let room = self.room(overhead, allowance);
        if room < MIN_CONTINUATION_TAIL_BYTES {
            return None;
        }
        let room_for_input = room.saturating_sub(MIN_CONTINUATION_TAIL_BYTES);
        let carried_input = if input.len() <= room_for_input {
            input
        } else {
            ""
        };
        let tail_budget = room
            .saturating_sub(carried_input.len())
            .min(MAX_CONTINUATION_TAIL_BYTES);
        let tail = answer_continuation::tail(answer, tail_budget);
        let messages = answer_continuation::continuation_messages(
            system,
            format!("{header}{carried_input}"),
            tail,
            &boundary,
        );
        Some((messages, carried_input.len() + tail.len()))
    }

    /// Ask one stage, preserving and continuing an answer that stops at its allowance.
    ///
    /// The order matters and is the point of this function:
    ///
    /// 1. a complete answer is accepted as it is;
    /// 2. a stage that stopped at its allowance *having written something* keeps that text and is
    ///    asked to continue it, because regenerating it would pay twice for the same words;
    /// 3. a stage that stopped at its allowance having written nothing — the allowance went to
    ///    reasoning, or the model answered with silence — is retried with a wider allowance within
    ///    [`SynthesisRetry::attempts`], because there is nothing to preserve.
    ///
    /// Growth is only attempted when the larger allowance still leaves the request's own input room,
    /// because asking for more output by evicting the evidence is how a stage "succeeds" with an
    /// answer about nothing. When it cannot grow, the output-limited failure is returned exactly as
    /// the provider described it.
    fn send(
        &mut self,
        stage: SynthesisStage,
        instructions: &str,
        input: &str,
        output: u64,
    ) -> Result<ComposedAnswer, LlmError> {
        self.send_seeded(stage, instructions, input, output, "")
    }

    /// The same, beginning from an answer that already exists, so the first request continues it.
    ///
    /// An empty `seed` is exactly [`Self::send`]: there is nothing to continue and the stage asks
    /// for its answer in the ordinary way.
    fn send_seeded(
        &mut self,
        stage: SynthesisStage,
        instructions: &str,
        input: &str,
        output: u64,
        seed: &str,
    ) -> Result<ComposedAnswer, LlmError> {
        let mut allowance = output;
        let mut attempt = 0u32;
        let mut answer = seed.to_string();
        let mut record = ContinuationRecord::default();
        let mut guard = Continuation::new(self.continuations);
        if !answer.is_empty() {
            // The owner is looking at this text already, so the record says so from the start.
            record.continuations = 1;
        }
        loop {
            let continuing = !answer.is_empty();
            let (messages, payload_bytes) = if continuing {
                let Some((messages, payload)) =
                    self.continuation_messages(instructions, input, &answer, allowance)
                else {
                    // The answer so far is still the owner's: it is returned, and said to be short.
                    record.incomplete = true;
                    record.stopped = Some(ContinuationStop::Context);
                    return Ok(ComposedAnswer {
                        text: answer,
                        continuation: Some(record),
                    });
                };
                (messages, payload)
            } else {
                if input.len() > self.capacity(instructions, allowance) {
                    return Err(context_error());
                }
                let characters = reply_limit(allowance) / BYTES_PER_CHAR as usize;
                (
                    self.messages(instructions, input, characters).to_vec(),
                    input.len(),
                )
            };
            let characters = reply_limit(allowance) / BYTES_PER_CHAR as usize;
            // Measured from the messages the provider will receive, so the breakdown and the
            // request cannot disagree: framing is whatever the evidence does not account for.
            let input_bytes: usize = messages.iter().map(|message| message.content.len()).sum();
            let payload_bytes = payload_bytes.min(input_bytes);
            let request = SynthesisRequest {
                messages,
                stage,
                output_tokens: allowance,
                reply_characters: characters,
                attempt,
                budget: SynthesisRequestBudget {
                    stage,
                    input_bytes,
                    payload_bytes,
                    framing_bytes: input_bytes - payload_bytes,
                    output_tokens: allowance,
                    context_remaining: self.room(input_bytes as u64, allowance) as u64,
                    attempt,
                },
            };
            attempt += 1;
            match (self.infer)(request) {
                Ok(reply) => {
                    if continuing {
                        let joined = answer_continuation::append(&mut answer, &reply);
                        record.continuations += 1;
                        // A provider that finished normally ended the answer, whatever the guard
                        // would have permitted next. The guard only judges whether to ask again.
                        if joined.repeated > 0 && joined.appended == 0 {
                            record.incomplete = true;
                            record.stopped =
                                Some(ContinuationStop::Guard(StopReason::NoProgress.key()));
                        }
                        return Ok(ComposedAnswer {
                            text: answer,
                            continuation: Some(record),
                        });
                    }
                    if reply.trim().is_empty() || reply.len() > reply_limit(allowance) {
                        return Err(LlmError::new(
                            "The model did not return a complete bounded synthesis.",
                        ));
                    }
                    return Ok(ComposedAnswer::whole(reply));
                }
                Err(SynthesisFailure::OutputLimited { error, content }) => {
                    if continuing {
                        if guard.repeats(&content) {
                            // A repeat must not reach the answer at all: detecting it after the
                            // join would leave the owner reading the same sentence twice.
                            record.incomplete = true;
                            record.stopped =
                                Some(ContinuationStop::Guard(StopReason::Repeated.key()));
                            return Ok(ComposedAnswer {
                                text: answer,
                                continuation: Some(record),
                            });
                        }
                        let joined = answer_continuation::append(&mut answer, &content);
                        record.continuations += 1;
                        match guard.observe(joined, &content) {
                            Ok(()) => continue,
                            Err(stop) => {
                                record.incomplete = true;
                                record.stopped = Some(ContinuationStop::Guard(stop.key()));
                                return Ok(ComposedAnswer {
                                    text: answer,
                                    continuation: Some(record),
                                });
                            }
                        }
                    }
                    if content.trim().is_empty() {
                        // Nothing to preserve, so the only way forward is a wider allowance.
                        if attempt > self.retry.attempts {
                            return Err(error);
                        }
                        let grown = allowance
                            .saturating_mul(2)
                            .min(self.retry.ceiling)
                            .max(allowance);
                        if grown == allowance || input.len() > self.capacity(instructions, grown) {
                            return Err(error);
                        }
                        allowance = grown;
                        continue;
                    }
                    // The stage wrote most of an answer before it stopped: keep it and continue.
                    answer = content;
                    if !guard.may_continue() {
                        record.incomplete = true;
                        record.stopped =
                            Some(ContinuationStop::Guard(StopReason::AttemptsUsed.key()));
                        return Ok(ComposedAnswer {
                            text: answer,
                            continuation: Some(record),
                        });
                    }
                }
                Err(SynthesisFailure::Other(error)) => {
                    if continuing {
                        // A real failure during a continuation does not discard the answer: the
                        // owner keeps what arrived, and the reason it stopped is stated.
                        record.incomplete = true;
                        record.stopped = Some(ContinuationStop::Generation(error.message));
                        return Ok(ComposedAnswer {
                            text: answer,
                            continuation: Some(record),
                        });
                    }
                    return Err(error);
                }
            }
        }
    }

    fn reduce(
        &mut self,
        stage: SynthesisStage,
        instructions: &str,
        mut inputs: Vec<String>,
        allowance: usize,
        output: u64,
    ) -> Result<ComposedAnswer, LlmError> {
        let mut assembled = ComposedAnswer::default();
        loop {
            let mut groups = Vec::new();
            let mut group = String::new();
            for input in inputs {
                if !group.is_empty() && group.len() + 2 + input.len() > allowance {
                    groups.push(std::mem::take(&mut group));
                }
                if !group.is_empty() {
                    group.push_str("\n\n");
                }
                group.push_str(&input);
            }
            if !group.is_empty() {
                groups.push(group);
            }
            let answers = groups
                .into_iter()
                .map(|group| self.send(stage, instructions, &group, output))
                .collect::<Result<Vec<_>, _>>()?;
            let mut texts = Vec::with_capacity(answers.len());
            for answer in answers {
                texts.push(answer.text.clone());
                assembled.absorb(answer);
            }
            inputs = texts;
            if inputs.len() <= 1 {
                let text = inputs.pop().ok_or_else(context_error)?;
                assembled.text = text;
                return Ok(assembled);
            }
            // After one level, any two summaries fit in the next request.
        }
    }
}

fn context_error() -> LlmError {
    LlmError::new(
        "The selected model's context is too small for this stage of workspace synthesis.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document_draft::{DocumentDraft, DraftSource};

    /// One source of `reports`, each covering `span` bytes, all of them read.
    fn draft(reports: &[&str], span: u64) -> (DocumentDraft, Vec<Vec<RangeSpan>>) {
        let mut ranges = Vec::new();
        let mut next = 0;
        let mut spans = Vec::new();
        for _ in reports {
            spans.push(RangeSpan {
                start: next,
                end: next + span,
            });
            next += span;
        }
        ranges.push(spans);
        let draft = DocumentDraft {
            objective: "Explain how the reader works".into(),
            suggested_name: String::new(),
            sources: vec![DraftSource {
                index: 1,
                name: "reader.rs".into(),
                path: "/tmp/reader.rs".into(),
                reports: reports.iter().map(|report| (*report).to_string()).collect(),
                unit: Some(crate::analysis_sources::SourceUnit::Bytes),
                covered: next,
                total: next,
                encoding: None,
            }],
        };
        (draft, ranges)
    }

    /// The conservative budget a test means when it says nothing about the window.
    fn budget(context: u64) -> AnalysisBudget {
        AnalysisBudget::new(crate::analysis_budget::AnalysisBudgetRequest {
            context: Some(context),
            ..crate::analysis_budget::AnalysisBudgetRequest::default()
        })
    }

    /// Every request a composer makes, as `(system, user)` pairs.
    fn run(
        draft: DocumentDraft,
        ranges: Vec<Vec<RangeSpan>>,
        context: u64,
    ) -> (Result<ComposedAnswer, LlmError>, Vec<(String, String)>) {
        let (outcome, seen, _stages) = run_with_stages(draft, ranges, context);
        (outcome, seen)
    }

    /// What one recorded request looked like: its system and user text.
    type SeenRequest = (String, String);

    /// The outcome of a recorded run, the requests it made and the stage each belonged to.
    type RecordedRun = (
        Result<ComposedAnswer, LlmError>,
        Vec<SeenRequest>,
        Vec<(SynthesisStage, u64)>,
    );

    /// The same, keeping each request's stage so a test can assert which stage asked what.
    fn run_with_stages(
        draft: DocumentDraft,
        ranges: Vec<Vec<RangeSpan>>,
        context: u64,
    ) -> RecordedRun {
        let synthesis = WorkspaceSynthesis::new(draft, ranges).unwrap();
        let mut seen = Vec::new();
        let mut stages = Vec::new();
        let outcome = synthesis.compose_in_stages(
            "You assist in RCommander.",
            &budget(context),
            SynthesisStages::ANSWER,
            |request| {
                seen.push((
                    request.messages[0].content.clone(),
                    request.messages[1].content.clone(),
                ));
                stages.push((request.stage, request.output_tokens));
                Ok(format!("answer {}", seen.len()))
            },
        );
        (outcome, seen, stages)
    }

    /// One request as the composer measured it, beside the messages it actually built.
    struct Measured {
        budget: SynthesisRequestBudget,
        messages: Vec<rc_llm::Message>,
    }

    /// The same run, keeping each request's own measurement so a test can hold it against the
    /// messages the provider would have received.
    fn measured(
        reports: &[&str],
        span: u64,
        context: u64,
        scripts: Vec<Result<&str, SynthesisFailure>>,
    ) -> Vec<Measured> {
        let (draft, ranges) = draft(reports, span);
        let synthesis = WorkspaceSynthesis::new(draft, ranges).unwrap();
        let mut kept = Vec::new();
        let mut scripts = scripts.into_iter();
        let _ = synthesis.compose_in_stages(
            "You assist in RCommander.",
            &budget(context),
            SynthesisStages::ANSWER,
            |request| {
                kept.push(Measured {
                    budget: request.budget,
                    messages: request.messages.clone(),
                });
                scripts
                    .next()
                    .unwrap_or(Ok("the rest of the answer."))
                    .map(str::to_string)
            },
        );
        kept
    }

    /// Every consolidation request states what it carried, where those bytes went, and what room
    /// it left — the numbers an owner needs to decide whether to retry, and the ones no stage
    /// reported before. A range request has had this since PA.1; a consolidation had only its
    /// allowance, so "the stage ran out of room" could not be separated from "the evidence it was
    /// given was already too large".
    #[test]
    fn a_consolidation_request_reports_the_bytes_it_carried_and_the_room_it_left() {
        // Findings too large to consolidate in one request at this window, so the per-file stage is
        // a real reduction rather than the single answer-stage passthrough.
        let reports: Vec<String> = (0..3)
            .map(|index| format!("{index}{}", "y".repeat(2_000)))
            .collect();
        let borrowed: Vec<&str> = reports.iter().map(String::as_str).collect();
        let requests = measured(&borrowed, 2_000, 8_192, Vec::new());
        assert!(
            requests.len() >= 2,
            "the staged reduction is the subject: {} request(s)",
            requests.len()
        );
        for (index, request) in requests.iter().enumerate() {
            let bytes: usize = request
                .messages
                .iter()
                .map(|message| message.content.len())
                .sum();
            // The measurement is the request's own bytes, not an estimate of them.
            assert_eq!(request.budget.input_bytes, bytes, "request {index}");
            // And the breakdown adds up: framing plus evidence is everything the provider sees.
            assert_eq!(
                request.budget.framing_bytes + request.budget.payload_bytes,
                request.budget.input_bytes,
                "request {index}"
            );
            // It carried evidence, and it named the allowance it carried it against.
            assert!(
                request.budget.payload_bytes > 0,
                "request {index} carried no evidence"
            );
            assert!(
                request.budget.framing_bytes > 0,
                "request {index} carried no instructions"
            );
        }
        // The last request of this composition is the answer, and it consolidates the reduction.
        let last = requests.last().unwrap();
        assert_eq!(last.budget.stage, SynthesisStage::Final);
        assert_eq!(last.budget.attempt, 0, "the first attempt at that stage");

        // The room it left is measured by the same expression that decides admission, so a request
        // that was admitted cannot report a negative or invented slack.
        let budget = budget(8_192);
        for request in &requests {
            let overhead = request.budget.input_bytes as u64;
            assert!(
                overhead <= request.budget.context_remaining + 8_192,
                "the request cannot have consumed more than the window"
            );
            let slack = budget
                .context
                .saturating_sub(overhead)
                .saturating_sub(request.budget.output_tokens + FRAMING_BYTES);
            assert_eq!(request.budget.context_remaining, slack);
        }
    }

    /// A continuation is its own request with its own measurement, and it says which attempt at the
    /// stage it was: the evidence it carries is the answer so far plus whatever evidence still fits.
    #[test]
    fn a_continued_stage_reports_the_tail_it_carried_as_evidence() {
        let requests = measured(
            &["first findings", "second findings"],
            512,
            16_384,
            vec![
                Err(SynthesisFailure::output_limited_with(
                    LlmError::new("the provider reported length"),
                    "The reader validates the target before every read",
                )),
                Ok(", and commits the finding afterward."),
            ],
        );
        assert_eq!(requests.len(), 2, "one continuation");
        assert_eq!(requests[0].budget.attempt, 0);
        assert_eq!(
            requests[1].budget.attempt, 1,
            "the continuation is attempt 1"
        );
        // The continuation carries the answer so far, so its evidence is not empty even though the
        // findings themselves may no longer fit beside the tail.
        assert!(requests[1].budget.payload_bytes > 0);
        let tail = "The reader validates the target before every read";
        let payload: String = requests[1]
            .messages
            .iter()
            .map(|message| message.content.as_str())
            .collect();
        assert!(
            payload.contains(tail),
            "the measurement's evidence includes the carried answer"
        );
        assert_eq!(
            requests[1].budget.framing_bytes + requests[1].budget.payload_bytes,
            requests[1].budget.input_bytes
        );
    }

    #[test]
    fn the_answer_stage_asks_for_an_answer_and_not_for_a_document() {
        let (draft, ranges) = draft(&["first findings", "second findings"], 512);
        let (_outcome, seen) = run(draft, ranges, 8192);
        let last = seen.last().expect("a final request");
        assert!(
            last.0.contains("Answer the question that was asked"),
            "{}",
            last.0
        );
        assert!(
            !last.0.contains("Write one Markdown document with a title"),
            "a chat answer must not be asked for as a document: {}",
            last.0
        );
        // And the owner's own question is in every request, including the last.
        assert!(
            last.1.contains("Explain how the reader works"),
            "{}",
            last.1
        );
    }

    #[test]
    fn findings_from_the_beginning_and_the_end_reach_the_final_request() {
        let (draft, ranges) = draft(&["BEGINNING marker", "middle marker", "END marker"], 512);
        let (_outcome, seen, stages) = run_with_stages(draft, ranges, 16_384);
        // The findings fit one request, so there is exactly one: the final answer is composed from
        // the reports themselves, not from a reduction that could drop one of them.
        assert_eq!(stages.len(), 1, "{stages:?}");
        assert_eq!(stages[0].0, SynthesisStage::Final);
        let last = &seen.last().expect("a final request").1;
        for marker in ["BEGINNING marker", "middle marker", "END marker"] {
            assert!(
                last.contains(marker),
                "the final request lost {marker}: {last}"
            );
        }
        assert!(last.contains("Explain how the reader works"), "{last}");
    }

    /// A reduction that is unnecessary is not performed: the owner asked for the findings, and every
    /// intermediate stage is lossy by construction.
    #[test]
    fn findings_that_fit_one_request_are_not_reduced_first() {
        let (draft, ranges) = draft(&["first findings", "second findings"], 512);
        let (_outcome, _seen, stages) = run_with_stages(draft, ranges, 65_536);
        assert_eq!(stages.len(), 1, "one final request: {stages:?}");
        assert_eq!(stages[0].0, SynthesisStage::Final);
        // And the final allowance is the budget's, not the old 4,096 ceiling.
        assert!(
            stages[0].1 >= 8_192,
            "a 64K window asks for a detailed answer: {}",
            stages[0].1
        );
    }

    /// The owner's observed failure, with a provider that recovers: a final stage that runs out of
    /// room at 1,024 tokens is asked once more with 2,048 and answers.
    #[test]
    fn an_output_limited_stage_is_retried_with_more_room_and_succeeds() {
        let (draft, ranges) = draft(&["first findings", "second findings"], 512);
        let synthesis = WorkspaceSynthesis::new(draft, ranges).unwrap();
        let mut asked = Vec::new();
        let outcome = synthesis.compose_in_stages(
            "instructions",
            &budget(4_096),
            SynthesisStages::ANSWER,
            |request| {
                asked.push(request.output_tokens);
                if request.attempt == 0 {
                    return Err(SynthesisFailure::output_limited(LlmError::new(
                        "the provider stopped at its output limit",
                    )));
                }
                Ok("the detailed answer".into())
            },
        );
        assert!(outcome.is_ok(), "{outcome:?}");
        assert_eq!(asked.len(), 2, "one retry, not a cascade: {asked:?}");
        assert!(
            asked[1] > asked[0],
            "the retry asked for more room: {asked:?}"
        );
    }

    /// The retry is bounded: a stage that cannot finish is reported with the provider's own reason,
    /// never accepted as a truncated answer.
    #[test]
    fn an_output_limited_stage_that_never_fits_stops_after_bounded_retries() {
        let (draft, ranges) = draft(&["first findings", "second findings"], 512);
        let synthesis = WorkspaceSynthesis::new(draft, ranges).unwrap();
        let mut asked = Vec::new();
        let outcome: Result<ComposedAnswer, LlmError> = synthesis.compose_in_stages(
            "instructions",
            &budget(4_096),
            SynthesisStages::ANSWER,
            |request| {
                asked.push(request.output_tokens);
                Err(SynthesisFailure::output_limited(LlmError::new(
                    "Synthesis stopped with the provider reason length.",
                )))
            },
        );
        let error = outcome.expect_err("a stage that never fits must be reported");
        assert!(error.message.contains("length"), "{}", error.message);
        let budget = budget(4_096);
        assert!(!asked.is_empty());
        assert!(
            asked.len() <= 1 + SynthesisRetry::bounded(budget.output_cap).attempts as usize,
            "{asked:?}"
        );
        // Every attempt stayed inside the turned ceiling.
        assert!(asked.iter().all(|value| *value <= budget.output_cap));
    }

    /// A failure that is not about room is not retried: asking again would pay for the same answer.
    #[test]
    fn a_failure_that_is_not_about_room_is_not_retried() {
        let (draft, ranges) = draft(&["first findings", "second findings"], 512);
        let synthesis = WorkspaceSynthesis::new(draft, ranges).unwrap();
        let mut asked = Vec::new();
        let outcome = synthesis.compose_in_stages(
            "instructions",
            &budget(4_096),
            SynthesisStages::ANSWER,
            |request| {
                asked.push(request.output_tokens);
                Err(SynthesisFailure::other(LlmError::new(
                    "the model requested an unexpected tool call",
                )))
            },
        );
        assert!(outcome.is_err());
        assert_eq!(
            asked.len(),
            1,
            "no retry for a non-limit failure: {asked:?}"
        );
    }

    #[test]
    fn a_report_too_large_for_one_request_is_reduced_in_bounded_steps() {
        // Eight reports of ~2 000 bytes each cannot fit one 4 096-byte request; the composer must
        // reduce them in groups rather than truncating or dropping them.
        let reports: Vec<String> = (0..8)
            .map(|index| format!("{index}{}", "x".repeat(2_000)))
            .collect();
        let borrowed: Vec<&str> = reports.iter().map(String::as_str).collect();
        let (draft, ranges) = draft(&borrowed, 2_000);
        let (outcome, seen) = run(draft, ranges, 4_096);
        assert!(outcome.is_ok(), "{outcome:?}");
        assert!(
            seen.len() > 2,
            "a hierarchical reduction takes more than one request: {}",
            seen.len()
        );
        // Every request stayed inside its window, which is the property that makes a small model
        // able to read a document larger than itself.
        for (system, user) in &seen {
            assert!(
                system.len() + user.len() < 4_096,
                "a request was larger than the window: {}",
                system.len() + user.len()
            );
        }
    }

    #[test]
    fn a_window_that_cannot_hold_the_findings_is_refused_rather_than_flattened() {
        let reports: Vec<String> = (0..4)
            .map(|i| format!("{i}{}", "y".repeat(4_000)))
            .collect();
        let borrowed: Vec<&str> = reports.iter().map(String::as_str).collect();
        let (draft, ranges) = draft(&borrowed, 4_000);
        let (outcome, _seen) = run(draft, ranges, 1_024);
        let error = outcome.expect_err("a window this small cannot consolidate");
        assert!(
            error.message.contains("too small"),
            "the refusal must say what is wrong: {}",
            error.message
        );
    }

    /// Every request one composed answer made, in order.
    struct Recorded {
        /// The system instruction of each request.
        system: Vec<String>,
        /// The whole conversation of each request.
        messages: Vec<Vec<rc_llm::Message>>,
        /// The allowance each request asked for.
        allowances: Vec<u64>,
        /// The resolved answer.
        answer: ComposedAnswer,
    }

    /// Compose one final answer from one source through a scripted provider.
    ///
    /// `scripts` is what the provider answers, request by request: `Ok` is a normal finish with that
    /// text, `Err` is the failure this stage hands back. A script that runs out answers normally.
    fn scripted(
        reports: &[&str],
        context: u64,
        scripts: Vec<Result<&str, SynthesisFailure>>,
    ) -> Recorded {
        let (draft, ranges) = draft(reports, 512);
        let synthesis = WorkspaceSynthesis::new(draft, ranges).unwrap();
        let mut recorded = Recorded {
            system: Vec::new(),
            messages: Vec::new(),
            allowances: Vec::new(),
            answer: ComposedAnswer::default(),
        };
        let mut scripts = scripts.into_iter();
        let outcome = synthesis.compose_in_stages(
            "instructions",
            &budget(context),
            SynthesisStages::ANSWER,
            |request| {
                recorded.system.push(request.messages[0].content.clone());
                recorded.messages.push(request.messages.clone());
                recorded.allowances.push(request.output_tokens);
                scripts
                    .next()
                    .unwrap_or(Ok("the rest of the answer."))
                    .map(str::to_string)
            },
        );
        recorded.answer = outcome.expect("the composition produced an answer");
        recorded
    }

    /// The owner's own failure: a detailed answer cut off by the provider's allowance.
    ///
    /// The text that did arrive is kept and continued, not thrown away and paid for twice.
    #[test]
    fn a_length_limited_answer_is_kept_and_continued_instead_of_regenerated() {
        let recorded = scripted(
            &["first findings", "second findings"],
            16_384,
            vec![
                // The provider wrote most of an answer and stopped at its allowance.
                Err(SynthesisFailure::output_limited_with(
                    LlmError::new("the provider reported length"),
                    "The reader validates the target before every read",
                )),
                // The continuation finishes the sentence.
                Ok(", and commits the finding afterward."),
            ],
        );
        assert_eq!(
            recorded.messages.len(),
            2,
            "one continuation, not a regeneration: {:?}",
            recorded.allowances
        );
        assert_eq!(
            recorded.answer.text,
            "The reader validates the target before every read, and commits the finding afterward."
        );
        let record = recorded
            .answer
            .continuation
            .as_ref()
            .expect("the answer was continued");
        assert_eq!(record.continuations, 1);
        // The continuation finished normally, so the answer is whole.
        assert!(!record.incomplete, "{record:?}");
        assert_eq!(record.stopped, None);
        // The second request carries the answer so far as an assistant turn, which is what makes it
        // a continuation of that answer rather than a second attempt at the same question.
        let second = &recorded.messages[1];
        assert_eq!(second.len(), 4, "system, payload, answer, instruction");
        assert_eq!(second[2].role, rc_llm::Role::Assistant);
        assert_eq!(
            second[2].content,
            "The reader validates the target before every read"
        );
        assert_eq!(second[3].role, rc_llm::Role::User);
        assert!(
            second[3]
                .content
                .contains("Continue it from exactly the character"),
            "{}",
            second[3].content
        );
    }

    /// A continuation is not a regeneration: the original evidence is not asked for again in the
    /// same words, the allowance is not reduced, and no completed request is repeated unchanged.
    #[test]
    fn a_continuation_neither_raises_the_allowance_nor_repeats_the_first_request() {
        let recorded = scripted(
            &["first findings", "second findings"],
            16_384,
            vec![
                Err(SynthesisFailure::output_limited_with(
                    LlmError::new("length"),
                    "An answer that stopped",
                )),
                Ok(" and finished."),
            ],
        );
        assert_eq!(
            recorded.allowances[0], recorded.allowances[1],
            "a continuation continues the same answer at the same allowance: {:?}",
            recorded.allowances
        );
        assert_ne!(
            recorded.messages[0], recorded.messages[1],
            "the continuation is a different request, not a replay"
        );
    }

    /// A stage that stopped at its allowance having written nothing has nothing to preserve, so the
    /// established behaviour stands: a wider allowance, once, and then the provider's own reason.
    #[test]
    fn a_length_finish_with_no_text_is_still_grown_and_retried() {
        let recorded = scripted(
            &["first findings", "second findings"],
            16_384,
            vec![
                Err(SynthesisFailure::output_limited(LlmError::new(
                    "Synthesis stopped with the provider reason length.",
                ))),
                Ok("the detailed answer"),
            ],
        );
        assert_eq!(recorded.answer.text, "the detailed answer");
        assert!(
            recorded.allowances[1] > recorded.allowances[0],
            "the retry asked for more room: {:?}",
            recorded.allowances
        );
        assert_eq!(
            recorded.answer.continuation, None,
            "nothing was preserved, so there is no continuation record"
        );
    }

    /// A continuation that keeps stopping is bounded, and the owner is told what stopped it.
    #[test]
    fn a_continuation_that_never_finishes_is_bounded_and_reported_incomplete() {
        let mut scripts = Vec::new();
        for index in 0..MAX_CONTINUATIONS + 4 {
            scripts.push(Err(SynthesisFailure::output_limited_with(
                LlmError::new("the provider reported length"),
                format!(" sentence {index} that keeps going"),
            )));
        }
        let recorded = scripted(&["first findings"], 16_384, scripts);
        let record = recorded
            .answer
            .continuation
            .as_ref()
            .expect("a continuation record");
        assert!(record.incomplete, "the answer is short and says so");
        assert_eq!(
            record.continuations, MAX_CONTINUATIONS,
            "the bound is a number of continuations, not a length"
        );
        assert!(
            matches!(
                record.stopped,
                Some(ContinuationStop::Guard(key)) if key == StopReason::AttemptsUsed.key()
            ),
            "{:?}",
            record.stopped
        );
        // Every preserved sentence is still in the answer: the bound stops requests, not text.
        for index in 0..MAX_CONTINUATIONS as usize {
            assert!(
                recorded.answer.text.contains(&format!("sentence {index}")),
                "{}",
                recorded.answer.text
            );
        }
    }

    /// A model that repeats itself is not paid for indefinitely.
    #[test]
    fn a_repeating_continuation_stops_on_repetition() {
        let repeat = "the same sentence, verbatim, again";
        let recorded = scripted(
            &["first findings"],
            16_384,
            vec![
                Err(SynthesisFailure::output_limited_with(
                    LlmError::new("length"),
                    repeat,
                )),
                Err(SynthesisFailure::output_limited_with(
                    LlmError::new("length"),
                    repeat,
                )),
                Err(SynthesisFailure::output_limited_with(
                    LlmError::new("length"),
                    repeat,
                )),
            ],
        );
        let record = recorded.answer.continuation.as_ref().expect("a record");
        assert!(record.incomplete);
        assert_eq!(
            record.stopped,
            Some(ContinuationStop::Guard(StopReason::Repeated.key())),
            "{record:?}"
        );
        assert_eq!(
            recorded.answer.text, repeat,
            "the repeated text is not concatenated again"
        );
        assert_eq!(
            record.continuations, 1,
            "the repeat is detected before it is joined, so it is not a continuation at all"
        );
    }

    /// A provider failure during a continuation keeps the answer that did arrive.
    #[test]
    fn a_provider_failure_during_a_continuation_keeps_the_partial_answer() {
        let recorded = scripted(
            &["first findings"],
            16_384,
            vec![
                Err(SynthesisFailure::output_limited_with(
                    LlmError::new("length"),
                    "The answer so far, which is worth keeping",
                )),
                Err(SynthesisFailure::other(LlmError::new(
                    "the connection closed",
                ))),
            ],
        );
        assert_eq!(
            recorded.answer.text,
            "The answer so far, which is worth keeping"
        );
        let record = recorded.answer.continuation.as_ref().expect("a record");
        assert!(record.incomplete);
        assert_eq!(
            record.stopped,
            Some(ContinuationStop::Generation(
                "the connection closed".to_string()
            ))
        );
    }

    /// The join across a Markdown table boundary keeps exactly one header.
    #[test]
    fn a_continuation_in_the_middle_of_a_table_keeps_one_header_and_copies_coherently() {
        let recorded = scripted(
            &["first findings"],
            16_384,
            vec![
                Err(SynthesisFailure::output_limited_with(
                    LlmError::new("length"),
                    "| Risk | Evidence |\n| --- | --- |\n| Silent truncation | The provider reported",
                )),
                Ok(" the finish reason length. |\n| Lost findings | None observed. |"),
            ],
        );
        let text = &recorded.answer.text;
        assert_eq!(text.matches("| Risk |").count(), 1, "{text}");
        assert_eq!(text.matches("| --- | --- |").count(), 1, "{text}");
        assert!(text.contains("the finish reason length. |"), "{text}");
        // Every line of the table is a row, so the joined answer is still one table.
        for line in text.lines().skip(2) {
            assert!(line.starts_with('|'), "{line}");
        }
        // The copied answer is the text, so a copy of it is one coherent table.
        assert_eq!(text.lines().count(), 4, "{text}");
    }

    /// An explicit owner generation limit is a decision: the answer is kept, said to be short, and
    /// not continued past what the owner authorized.
    #[test]
    fn an_owner_output_limit_is_not_continued_past() {
        let (draft, ranges) = draft(&["first findings"], 512);
        let synthesis = WorkspaceSynthesis::new(draft, ranges).unwrap();
        let mut asked = 0u32;
        let outcome = synthesis.compose_in_stages(
            "instructions",
            &AnalysisBudget::new(crate::analysis_budget::AnalysisBudgetRequest {
                context: Some(16_384),
                user_output_cap: Some(256),
                ..crate::analysis_budget::AnalysisBudgetRequest::default()
            }),
            SynthesisStages::ANSWER,
            |_request| {
                asked += 1;
                Err(SynthesisFailure::output_limited_with(
                    LlmError::new("length"),
                    "Everything the owner's limit allowed",
                ))
            },
        );
        let answer = outcome.expect("the text within the limit is still the answer");
        assert_eq!(
            asked, 1,
            "the owner's limit is not extended request by request"
        );
        assert_eq!(answer.text, "Everything the owner's limit allowed");
        let record = answer.continuation.as_ref().expect("a record");
        assert!(record.incomplete);
        assert_eq!(
            record.stopped,
            Some(ContinuationStop::Guard(StopReason::AttemptsUsed.key()))
        );
    }

    /// A stage that stopped inside a fenced code block is continued inside it, and the joined answer
    /// is still one block that ends where the model ended it.
    #[test]
    fn a_continuation_inside_a_code_block_stays_in_that_block() {
        let recorded = scripted(
            &["first findings"],
            16_384,
            vec![
                Err(SynthesisFailure::output_limited_with(
                    LlmError::new("length"),
                    "```rust\nfn total(a: u64, b: u64) -> u64 {\n    a +",
                )),
                Ok("b\n}\n```\nThe function returns the sum."),
            ],
        );
        let text = &recorded.answer.text;
        assert_eq!(text.matches("```").count(), 2, "{text}");
        assert!(text.contains("a +b"), "the code is joined verbatim: {text}");
        assert!(text.ends_with("The function returns the sum."), "{text}");
        // The continuation was told it was inside an open block, so it neither restarted nor
        // closed the block early.
        let instruction = &recorded.messages[1][3].content;
        assert!(instruction.contains("open code block"), "{instruction}");
        assert!(instruction.contains("rust"), "{instruction}");
    }

    /// A cancelled continuation stops where it is and keeps the text it already has.
    #[test]
    fn a_cancelled_continuation_keeps_what_arrived() {
        let (draft, ranges) = draft(&["first findings"], 512);
        let synthesis = WorkspaceSynthesis::new(draft, ranges).unwrap();
        let control = rc_llm::StreamControl::default();
        let mut asked = 0u32;
        let outcome = synthesis.compose_in_stages(
            "instructions",
            &budget(16_384),
            SynthesisStages::ANSWER,
            |_request| {
                asked += 1;
                if asked == 1 {
                    return Err(SynthesisFailure::output_limited_with(
                        LlmError::new("length"),
                        "The answer before the owner cancelled",
                    ));
                }
                control.cancel();
                Err(SynthesisFailure::other(LlmError::new(
                    "Synthesis was cancelled.",
                )))
            },
        );
        let answer = outcome.expect("the cancelled answer is still returned");
        assert_eq!(answer.text, "The answer before the owner cancelled");
        let record = answer.continuation.as_ref().expect("a record");
        assert!(record.incomplete);
        assert_eq!(
            record.stopped,
            Some(ContinuationStop::Generation(
                "Synthesis was cancelled.".to_string()
            ))
        );
    }

    /// A detailed answer longer than the old 4,096-token ceiling is not shortened to fit it: it is
    /// assembled from bounded requests and every sentence the model wrote is still there.
    ///
    /// The bound is on requests, so this fixture supplies exactly as many segments as
    /// [`MAX_CONTINUATIONS`] permits after the first. What it proves is the property that matters:
    /// the total answer is far larger than any one request's allowance and nothing in it was
    /// truncated, reflowed or regenerated.
    #[test]
    fn a_detailed_answer_above_the_old_ceiling_is_assembled_not_truncated() {
        // Fourteen thousand characters per generation, so the assembled answer is several times
        // the 12,288 characters a 4,096-token allowance could ever express.
        let segments: Vec<String> = (0..=MAX_CONTINUATIONS as usize)
            .map(|index| {
                format!(
                    "Section {index}. {}",
                    "The reader validates the target, then commits the finding. ".repeat(235)
                )
            })
            .collect();
        let mut scripts: Vec<Result<&str, SynthesisFailure>> = Vec::new();
        for (index, segment) in segments.iter().enumerate() {
            if index + 1 == segments.len() {
                // The last generation finishes the answer.
                scripts.push(Ok(segment.as_str()));
            } else {
                scripts.push(Err(SynthesisFailure::output_limited_with(
                    LlmError::new("length"),
                    segment.clone(),
                )));
            }
        }
        let recorded = scripted(&["first findings"], 65_536, scripts);
        assert_eq!(
            recorded.messages.len(),
            segments.len(),
            "one request per generation: {:?}",
            recorded.allowances
        );
        for (index, segment) in segments.iter().enumerate() {
            assert!(
                recorded.answer.text.contains(segment.trim()),
                "section {index} was dropped from the answer"
            );
        }
        let record = recorded.answer.continuation.as_ref().expect("a record");
        assert!(!record.incomplete, "the answer reached its end: {record:?}");
        assert_eq!(record.continuations, MAX_CONTINUATIONS);
        assert_eq!(record.stopped, None);
        // Nothing was shortened: the answer is the segments themselves, in order, and it is far
        // larger than the allowance of any single request that produced it.
        let ceiling = reply_limit(4_096) / BYTES_PER_CHAR as usize;
        let answer = recorded.answer.text.chars().count();
        assert!(
            answer > ceiling * 3,
            "the answer is {answer} characters, the old 4,096-token ceiling was {ceiling}"
        );
        assert!(
            recorded
                .allowances
                .iter()
                .all(|allowance| *allowance < answer as u64),
            "no single request could have written this answer: {:?}",
            recorded.allowances
        );
    }

    /// A continuation request has to fit the window it is sent to, whatever the answer's length.
    #[test]
    fn every_continuation_request_fits_the_model_window() {
        let long = "z".repeat(9_000);
        let recorded = scripted(
            &["first findings"],
            4_096,
            vec![
                Err(SynthesisFailure::output_limited_with(
                    LlmError::new("length"),
                    long.clone(),
                )),
                Ok(" and the answer ends."),
            ],
        );
        for (system, messages) in recorded.system.iter().zip(&recorded.messages) {
            let bytes: usize = messages.iter().map(|message| message.content.len()).sum();
            assert!(
                bytes < 4_096,
                "a continuation outgrew the window: {bytes} bytes with {system}"
            );
        }
        // The answer itself is kept whole even though the request could not carry all of it.
        assert!(recorded.answer.text.starts_with(&long));
    }
}
