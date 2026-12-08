use super::{ProgressivePass, ProgressiveSession};
use crate::model::{
    chat::ChatEvent,
    toolchat::{RoundError, RoundReply, ToolRound},
};
use rc_llm::{ChatReply, LlmError, Message, StreamControl, ToolSpec};
use rc_runtime::{
    analysis_budget::AnalysisBudget,
    document_draft::{DocumentDraft, DraftSource},
    workspace_synthesis::{SynthesisRequest, SynthesisStage, SynthesisStages, WorkspaceSynthesis},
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
        let budget = self.budget();
        emit(ChatEvent::AnalysisBudget(budget));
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
                    covered_bytes: source.checkpoint.next_offset(),
                    total_bytes: source.target.total_bytes(),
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
        let answer = synthesis.compose_in_stages(
            instructions,
            &budget,
            SynthesisStages::ANSWER,
            |request: SynthesisRequest| {
                if control.is_cancelled() {
                    return Err(LlmError::new("Synthesis was cancelled."));
                }
                // Recheck identity and access between stages. The surrounding
                // fingerprint checks also cover rewrites that metadata can miss.
                let now = chrono::Utc::now().timestamp();
                if let Some(source) = self.session.sources.iter_mut().find(|source| {
                    !source.findings.is_empty()
                        && source.target.validate(&round.policy, now).is_err()
                }) {
                    source.invalidate(emit);
                    return Err(LlmError::new("A source changed during synthesis."));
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
                    return Err(LlmError::new(
                        "The synthesis output budget cannot fit the configured generation settings.",
                    ));
                }
                let RoundReply { reply, metrics, .. } =
                    match call_once(&request.messages, &[], Some(effective)) {
                        Ok(round) => round.into(),
                        Err(error) => {
                            dispatch_error = Some(error);
                            return Err(LlmError::new("Synthesis dispatch failed."));
                        }
                    };
                if control.is_cancelled() {
                    return Err(LlmError::new("Synthesis was cancelled."));
                }
                if let Err(error) = validate_stage(&reply, effective) {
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
                    return Err(error);
                }
                let content = reply.content.clone();
                last_reply = Some(reply);
                Ok(content)
            },
        );
        if control.is_cancelled() {
            return Err(RoundError::Message("Synthesis was cancelled.".into()));
        }
        let verification = self.verify_synthesis_evidence(round, control, emit);
        if let Some(failure) = stage_failure {
            // The findings stay exactly as they were; this only says what stopped and what the
            // application measured while it did.
            emit(ChatEvent::SynthesisOutputLimit(Box::new(failure_view(
                &failure, &budget,
            ))));
        }
        let content = answer.map_err(|error| {
            dispatch_error.unwrap_or_else(|| RoundError::Message(error.to_string()))
        })?;
        verification?;
        let reply = last_reply
            .ok_or_else(|| RoundError::Message("Synthesis produced no answer.".into()))?;
        emit(ChatEvent::SynthesisCompleted {
            text: content,
            partial: synthesis.partial(),
        });
        Ok(reply)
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
    }
}

fn validate_stage(reply: &ChatReply, output: u64) -> Result<(), LlmError> {
    // Ollama can finish its stream with done=true and no reason. The OpenAI-style
    // adapters require a finish reason for a completed stream and pass it through.
    match reply.done_reason.as_deref() {
        Some("stop") => {}
        Some(reason) => {
            return Err(LlmError::new(format!(
                "Synthesis stopped with the provider reason {reason}."
            )));
        }
        None if reply.answer_tokens.is_some_and(|tokens| tokens >= output) => {
            return Err(LlmError::new("Synthesis reached its output limit."));
        }
        None => {}
    }
    if reply.wants_tools() {
        return Err(LlmError::new(
            "Synthesis requested an unexpected tool call.",
        ));
    }
    if reply.content.trim().is_empty() {
        return Err(LlmError::new("The model returned an empty synthesis."));
    }
    Ok(())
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
            assert!(validate_stage(&reply(reason), 300).is_ok());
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
            let error = validate_stage(&reply(Some(reason)), 300).unwrap_err();
            assert!(error.message.contains(reason));
        }

        let mut exhausted = reply(None);
        exhausted.answer_tokens = Some(300);
        assert!(validate_stage(&exhausted, 300).is_err());
        exhausted.answer_tokens = Some(299);
        assert!(validate_stage(&exhausted, 300).is_ok());

        let mut empty = reply(Some("stop"));
        empty.content = " \n".into();
        assert!(validate_stage(&empty, 300).is_err());

        let mut tool = reply(Some("stop"));
        tool.tool_calls
            .push(rc_llm::ToolCall::new("unexpected", serde_json::json!({})));
        assert!(validate_stage(&tool, 300).is_err());
    }
}
