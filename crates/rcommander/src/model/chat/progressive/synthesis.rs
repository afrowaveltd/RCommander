use super::{ProgressivePass, ProgressiveSession};
use crate::model::{
    chat::ChatEvent,
    toolchat::{RoundError, RoundReply, ToolRound},
};
use rc_llm::{ChatReply, LlmError, Message, StreamControl, ToolSpec};
use rc_runtime::{
    analysis_budget::AnalysisBudget,
    document_draft::{DocumentDraft, DraftSource},
    workspace_synthesis::{
        SynthesisFailure, SynthesisRequest, SynthesisStage, SynthesisStages, WorkspaceSynthesis,
    },
};

pub(super) fn needs_synthesis(session: &ProgressiveSession) -> bool {
    session.workspace.is_none()
        && !session.pending()
        && session
            .sources
            .iter()
            .any(|source| !source.findings.is_empty())
        && !matches!(session.sources.as_slice(), [source] if source.completed && source.findings.len() == 1)
}

/// What one consolidation stage asked for and what came back.
///
/// A `length` finish is a fact about the request, not only about the answer: the same provider
/// reason means a different thing at 4 096 tokens than at 16 384, and an owner looking at a failed
/// synthesis needs the numbers before deciding whether to retry. This record is what turns
/// "the provider said length" into a statement about the budget that was actually in force.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StageFailure {
    pub stage: SynthesisStage,
    /// The allowance the stage asked for, in tokens.
    pub requested: u64,
    /// The allowance after every applicable limit, in tokens.
    pub effective: u64,
    /// Tokens the provider reported generating, when it reported any.
    pub generated: Option<u64>,
    /// Reasoning tokens the provider counted inside the same allowance.
    pub reasoning: Option<u64>,
    /// The provider's own finish reason, when it gave one.
    pub reason: Option<String>,
}

impl ProgressivePass {
    /// Compose an answer from worker-owned evidence through the same dispatch as the reader.
    pub(super) fn synthesise<F, R>(
        &mut self,
        round: &ToolRound,
        instructions: &str,
        control: &StreamControl,
        emit: &mut dyn FnMut(ChatEvent),
        call_once: &mut F,
    ) -> Result<ChatReply, RoundError>
    where
        F: FnMut(&[Message], &[ToolSpec], Option<u64>) -> Result<R, RoundError>,
        R: Into<RoundReply>,
    {
        emit(ChatEvent::SynthesisStarted);
        self.verify_synthesis_evidence(round, control, emit)?;
        // A manual retry after a stage ran out of room starts from more room, and the automatic
        // retry inside the composer may grow it again from there. Both are bounded by the same caps.
        let budget = match self.session.synthesis_floor {
            Some(floor) => self.budget().raised_for_retry(floor),
            None => self.budget(),
        };
        self.report_budget(round, budget, emit);
        let draft = DocumentDraft {
            objective: self.session.objective.clone(),
            suggested_name: String::new(),
            sources: self
                .session
                .sources
                .iter()
                .map(|source| DraftSource {
                    index: source.index,
                    name: source.name.clone(),
                    path: source.path.display().to_string(),
                    reports: source
                        .findings
                        .iter()
                        .map(|finding| finding.report.clone())
                        .collect(),
                    unit: source.unit(),
                    covered: source.covered_units(),
                    total: source.total_units(),
                    encoding: None,
                })
                .collect(),
        };
        let ranges = self
            .session
            .sources
            .iter()
            .map(|source| source.findings.iter().map(|finding| finding.span).collect())
            .collect();
        let synthesis = WorkspaceSynthesis::new(draft, ranges)
            .map_err(|error| RoundError::Message(error.to_string()))?;
        let mut last_reply = None;
        let mut dispatch_error = None;
        let mut stage_failure: Option<StageFailure> = None;
        // The measurement of the most recent consolidation request. It can only be known once the
        // composer has built one, so it is recorded by the inference closure and reported after the
        // stages run, beside the budget they were assembled within.
        let measured = std::cell::Cell::new(None);
        // A Continue action finishes the answer the owner already has. Read before the inference
        // closure takes its borrow of the session.
        let prior = self.session.synthesis_partial.take();
        let mut infer = |request: SynthesisRequest| {
            measured.set(Some(request.budget));
            if control.is_cancelled() {
                return Err(SynthesisFailure::other(LlmError::new(
                    "Synthesis was cancelled.",
                )));
            }
            // A previous stage can have been in flight while a PDF was rewritten.
            // Check the revision again before passing any evidence to the next stage.
            let now = chrono::Utc::now().timestamp();
            if let Some(source) = self.session.sources.iter_mut().find(|source| {
                !source.findings.is_empty() && !source.still_current(&round.policy, now)
            }) {
                source.invalidate(emit);
                return Err(SynthesisFailure::other(LlmError::new(
                    "A source changed during synthesis.",
                )));
            }
            // Every ceiling that applies to this stage, in one place: the stage's own
            // allowance, the analysis ceiling the owner authorized, and the window.
            let effective = request.output_tokens.min(self.retry_output_tokens);
            if effective < self.minimum_output_tokens {
                stage_failure = Some(StageFailure {
                    stage: request.stage,
                    requested: request.output_tokens,
                    effective,
                    generated: None,
                    reasoning: None,
                    reason: None,
                });
                return Err(SynthesisFailure::other(LlmError::new(
                    "The synthesis output budget cannot fit the configured generation settings.",
                )));
            }
            let RoundReply { reply, metrics, .. } =
                match call_once(&request.messages, &[], Some(effective)) {
                    Ok(round) => round.into(),
                    Err(error) => {
                        dispatch_error = Some(error);
                        return Err(SynthesisFailure::other(LlmError::new(
                            "Synthesis dispatch failed.",
                        )));
                    }
                };
            if control.is_cancelled() {
                return Err(SynthesisFailure::other(LlmError::new(
                    "Synthesis was cancelled.",
                )));
            }
            if let Some(rejection) = stage_rejection(&reply, effective) {
                // Recorded before the error leaves this closure: the composer reports one
                // failure, and the owner needs to know which stage produced it.
                stage_failure = Some(StageFailure {
                    stage: request.stage,
                    requested: request.output_tokens,
                    effective,
                    generated: reply.answer_tokens,
                    reasoning: metrics.reasoning_tokens,
                    reason: reply.done_reason.clone(),
                });
                return Err(if rejection.output_limited {
                    // The text this stage did produce is handed over with the failure. PA.3a
                    // continues that text rather than paying to write it again, so the words
                    // the owner is about to read are the words the model already wrote.
                    SynthesisFailure::output_limited_with(rejection.error, reply.content.clone())
                } else {
                    SynthesisFailure::other(rejection.error)
                });
            }
            let content = reply.content.clone();
            last_reply = Some(reply);
            Ok(content)
        };
        // The accepted findings are not reduced again and the text already read is not written a
        // second time, whether this answer is composed fresh or continued.
        let answer = match prior.as_deref() {
            Some(prior) => synthesis.continue_in_stages(
                instructions,
                &budget,
                SynthesisStages::ANSWER,
                prior,
                &mut infer,
            ),
            None => synthesis.compose_in_stages(
                instructions,
                &budget,
                SynthesisStages::ANSWER,
                &mut infer,
            ),
        };
        // Reported before anything can return: a refusal, a failed stage and a completed answer all
        // describe the same request, and the numbers must not depend on which way it ended.
        self.report_measured_budget(round, budget, measured.get(), emit);
        if control.is_cancelled() {
            return Err(RoundError::Message("Synthesis was cancelled.".into()));
        }
        let verification = self.verify_synthesis_evidence(round, control, emit);
        let answer = match answer {
            Ok(answer) => answer,
            Err(error) => {
                // The findings stay exactly as they were; this only says what stopped and what the
                // application measured while it did.
                if let Some(failure) = stage_failure {
                    emit(ChatEvent::SynthesisOutputLimit(Box::new(failure_view(
                        &failure, &budget,
                    ))));
                }
                return Err(
                    dispatch_error.unwrap_or_else(|| RoundError::Message(error.to_string()))
                );
            }
        };
        verification?;
        // A stage that reached its allowance and could not be continued leaves an answer that is
        // visibly short. Reporting the stage and the limits is still what the owner needs, and it is
        // now reported *beside* the answer rather than instead of it.
        if answer.incomplete()
            && let Some(failure) = stage_failure
        {
            emit(ChatEvent::SynthesisOutputLimit(Box::new(failure_view(
                &failure, &budget,
            ))));
        }
        // The answer itself is what a later Continue resumes from, and the owner of the session
        // records it from the event below: this pass is a worker copy whose mutations reach the
        // session only through what it emits.
        emit(ChatEvent::SynthesisCompleted {
            text: answer.text,
            partial: synthesis.partial(),
            continued: answer.continuation,
        });
        last_reply.ok_or_else(|| RoundError::Message("Synthesis produced no answer.".into()))
    }

    fn verify_synthesis_evidence(
        &mut self,
        round: &ToolRound,
        control: &StreamControl,
        emit: &mut dyn FnMut(ChatEvent),
    ) -> Result<(), RoundError> {
        let mut changed = false;
        self.verify_checkpoints(round, control, &mut |event| match event {
            ChatEvent::AnalysisVerified { .. } => {}
            event => {
                changed |= matches!(event, ChatEvent::AnalysisSourceFailed { .. });
                emit(event);
            }
        })?;
        if changed {
            return Err(RoundError::Message(
                "A source changed during synthesis.".into(),
            ));
        }
        if control.is_cancelled() {
            return Err(RoundError::Message("Synthesis was cancelled.".into()));
        }
        Ok(())
    }
}

/// The owner-facing numbers behind a stage that did not finish.
///
/// The stage's own attempt is paired with the turn's budget here rather than in the surface that
/// renders it, so a message can never quote an allowance the request did not use.
fn failure_view(
    failure: &StageFailure,
    budget: &AnalysisBudget,
) -> crate::model::chat::SynthesisLimit {
    crate::model::chat::SynthesisLimit {
        stage: failure.stage,
        requested: failure.requested,
        effective: failure.effective,
        generated: failure.generated,
        reasoning: failure.reasoning,
        reason: failure.reason.clone(),
        context: budget.context,
        provider_output_cap: budget.provider_output_cap,
        user_output_cap: budget.user_output_cap,
        next_allowance: crate::model::chat::Model::next_synthesis_allowance(
            failure.effective,
            budget.output_cap,
            budget.context,
        ),
    }
}

/// Why a stage's reply may not be used, and whether more room could change that.
pub(super) struct StageRejection {
    pub error: LlmError,
    /// True when the stage stopped at its allowance rather than for any other reason.
    ///
    /// This is what makes a bounded retry possible. It is decided from the provider's own finish
    /// reason and its reported usage — the reason is never reinterpreted as success, and a reply
    /// that merely looks complete is never promoted because the allowance ran out.
    pub output_limited: bool,
}

/// Reject anything that is not a complete text answer, naming the provider's own reason.
pub(super) fn stage_rejection(reply: &ChatReply, output: u64) -> Option<StageRejection> {
    let limited = |error: LlmError| {
        Some(StageRejection {
            error,
            output_limited: true,
        })
    };
    let other = |error: LlmError| {
        Some(StageRejection {
            error,
            output_limited: false,
        })
    };
    // Ollama can finish its stream with done=true and no reason. The OpenAI-style
    // adapters require a finish reason for a completed stream and pass it through.
    match reply.done_reason.as_deref() {
        Some("stop") => {}
        Some(reason @ ("length" | "max_tokens" | "max_output_tokens")) => {
            return limited(LlmError::new(format!(
                "Synthesis stopped with the provider reason {reason}."
            )));
        }
        Some(reason) => {
            return other(LlmError::new(format!(
                "Synthesis stopped with the provider reason {reason}."
            )));
        }
        // No reason at all, but the whole allowance was used: the adapter could not tell us why,
        // and the one explanation the numbers support is the allowance.
        None if reply.answer_tokens.is_some_and(|tokens| tokens >= output) => {
            return limited(LlmError::new("Synthesis reached its output limit."));
        }
        None => {}
    }
    if reply.wants_tools() {
        return other(LlmError::new(
            "Synthesis requested an unexpected tool call.",
        ));
    }
    if reply.content.trim().is_empty() {
        return other(LlmError::new("The model returned an empty synthesis."));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(reason: Option<&str>) -> ChatReply {
        ChatReply {
            content: "a synthesis stage".into(),
            model: "fixture".into(),
            done_reason: reason.map(str::to_owned),
            prompt_tokens: None,
            answer_tokens: None,
            tool_calls: Vec::new(),
            reasoning: None,
        }
    }

    #[test]
    fn only_a_complete_text_stage_can_feed_the_next_stage() {
        for reason in [None, Some("stop")] {
            assert!(stage_rejection(&reply(reason), 300).is_none());
        }
        for reason in [
            "length",
            "max_tokens",
            "max_output_tokens",
            "content_filter",
            "error",
            "cancelled",
            "tool_calls",
            "incomplete",
            "unknown",
        ] {
            let rejection = stage_rejection(&reply(Some(reason)), 300).expect(reason);
            assert!(rejection.error.message.contains(reason));
            // Only the allowance reasons may be retried with more room; the rest would fail the
            // same way however much room they were given.
            let limited = matches!(reason, "length" | "max_tokens" | "max_output_tokens");
            assert_eq!(rejection.output_limited, limited, "{reason}");
        }

        let mut exhausted = reply(None);
        exhausted.answer_tokens = Some(300);
        let rejection = stage_rejection(&exhausted, 300).expect("an unreported stop at the limit");
        assert!(rejection.output_limited);
        exhausted.answer_tokens = Some(299);
        assert!(stage_rejection(&exhausted, 300).is_none());

        let mut empty = reply(Some("stop"));
        empty.content = " \n".into();
        let rejection = stage_rejection(&empty, 300).expect("an empty answer is not an answer");
        assert!(!rejection.output_limited);

        let mut tool = reply(Some("stop"));
        tool.tool_calls
            .push(rc_llm::ToolCall::new("unexpected", serde_json::json!({})));
        let rejection = stage_rejection(&tool, 300).expect("an unexpected tool call is refused");
        assert!(!rejection.output_limited);

        // A reasoning-only stop is still a length stop: it is the case a bigger allowance fixes.
        let mut reasoning_only = reply(Some("length"));
        reasoning_only.content.clear();
        assert!(
            stage_rejection(&reasoning_only, 300)
                .expect("a reasoning-only stop")
                .output_limited
        );
    }
}
