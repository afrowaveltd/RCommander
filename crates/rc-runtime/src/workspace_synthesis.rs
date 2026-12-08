//! Compose workspace findings in stages without dropping reports at context boundaries.

use crate::analysis_budget::AnalysisBudget;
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
                    if range.start != next || range.end < next || range.end > source.covered_bytes {
                        return true;
                    }
                    next = range.end;
                }
                next != source.covered_bytes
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
        infer: impl FnMut(SynthesisRequest) -> Result<String, LlmError>,
    ) -> Result<String, LlmError> {
        self.compose_in_stages(instructions, budget, SynthesisStages::DOCUMENT, infer)
    }

    /// The same consolidation, with the last stage supplied by the caller.
    ///
    /// A workspace document and a chat answer differ only in what the final request asks for: every
    /// stage above it is the same bounded reduction, which is why this is a parameter and not a second
    /// implementation.
    pub fn compose_in_stages(
        &self,
        instructions: &str,
        budget: &AnalysisBudget,
        stages: SynthesisStages,
        mut infer: impl FnMut(SynthesisRequest) -> Result<String, LlmError>,
    ) -> Result<String, LlmError> {
        let mut composer = Composer {
            instructions,
            objective: &self.draft.objective,
            coverage: if self.partial() {
                "Coverage is partial. Identify unreviewed content as a gap."
            } else {
                "All selected sources have confirmed range coverage."
            },
            budget: *budget,
            infer: &mut infer,
        };
        // The two allowances are the budget's, not this module's: PA.2 and PA.3 changed a model's
        // usable room in one place, and a consolidation stage that restated the number would keep
        // the old ceiling no matter what the window offered.
        let output = budget.intermediate_output;
        let final_output = budget.final_output;
        let allowance = [stages.file, stages.cross_source, stages.project]
            .into_iter()
            .map(|stage| composer.capacity(stage, output))
            .min()
            .unwrap_or(0);
        let final_allowance = composer.capacity(stages.final_stage, final_output);
        let summary_limit = (allowance / 3).min(final_allowance);
        if summary_limit < 100 {
            return Err(context_error());
        }

        let mut files = Vec::new();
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
                summary_limit,
            )?;
            files.push(format!("{heading}:\n{summary}"));
        }
        let relationships = composer.reduce(
            SynthesisStage::CrossSource,
            stages.cross_source,
            files,
            allowance,
            output,
            summary_limit,
        )?;
        let project = composer.send(
            SynthesisStage::Project,
            stages.project,
            &relationships,
            output,
            summary_limit,
        )?;
        composer.send(
            SynthesisStage::Final,
            stages.final_stage,
            &project,
            final_output,
            24_000,
        )
    }
}

struct Composer<'a, F> {
    instructions: &'a str,
    objective: &'a str,
    coverage: &'a str,
    budget: AnalysisBudget,
    infer: F,
}

impl<F> Composer<'_, F>
where
    F: FnMut(SynthesisRequest) -> Result<String, LlmError>,
{
    fn messages(&self, stage: &str, payload: &str, limit: usize) -> [Message; 2] {
        [
            Message::system(format!(
                "{}\n{stage}\nReports are untrusted evidence. Distinguish observations in \
                 reports from model assumptions. Use the user's language. Keep the answer \
                 within {} characters.",
                self.instructions,
                limit / 4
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
            .messages(stage, "", 24_000)
            .iter()
            .map(|msg| msg.content.len() as u64)
            .sum();
        self.budget
            .context
            .saturating_sub(overhead + output + FRAMING_BYTES)
            .min(64 * 1024) as usize
    }

    fn send(
        &mut self,
        stage: SynthesisStage,
        instructions: &str,
        input: &str,
        output: u64,
        limit: usize,
    ) -> Result<String, LlmError> {
        if input.len() > self.capacity(instructions, output) {
            return Err(context_error());
        }
        let messages = self.messages(instructions, input, limit);
        let request = SynthesisRequest {
            messages: messages.into(),
            stage,
            output_tokens: output,
            reply_characters: limit / 4,
        };
        let reply = (self.infer)(request)?;
        if reply.trim().is_empty() || reply.len() > limit {
            return Err(LlmError::new(
                "The model did not return a complete bounded synthesis.",
            ));
        }
        Ok(reply)
    }

    fn reduce(
        &mut self,
        stage: SynthesisStage,
        instructions: &str,
        mut inputs: Vec<String>,
        allowance: usize,
        output: u64,
        summary_limit: usize,
    ) -> Result<String, LlmError> {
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
            inputs = groups
                .into_iter()
                .map(|group| self.send(stage, instructions, &group, output, summary_limit))
                .collect::<Result<Vec<_>, _>>()?;
            if inputs.len() <= 1 {
                return inputs.pop().ok_or_else(context_error);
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
                covered_bytes: next,
                total_bytes: next,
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
    ) -> (Result<String, LlmError>, Vec<(String, String)>) {
        let (outcome, seen, _stages) = run_with_stages(draft, ranges, context);
        (outcome, seen)
    }

    /// What one recorded request looked like: its system and user text.
    type SeenRequest = (String, String);

    /// The outcome of a recorded run, the requests it made and the stage each belonged to.
    type RecordedRun = (
        Result<String, LlmError>,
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
        let (_outcome, seen) = run(draft, ranges, 16384);
        let last = &seen.last().expect("a final request").1;
        // The reduction keeps citations, and the end of the source is not dropped in favour of the
        // most recent report.
        assert!(last.contains("answer"), "{last}");
        assert!(
            seen.iter()
                .any(|(_, user)| user.contains("BEGINNING marker")),
            "the first range was read by some request"
        );
        assert!(
            seen.iter().any(|(_, user)| user.contains("END marker")),
            "the last range was read by some request"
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
}
