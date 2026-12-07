use super::{ProgressivePass, ProgressiveSession};
use crate::model::{
    chat::ChatEvent,
    toolchat::{RoundError, RoundReply, ToolRound},
};
use rc_llm::{ChatReply, LlmError, Message, StreamControl, ToolSpec};
use rc_runtime::{
    document_draft::{DocumentDraft, DraftSource},
    original_analysis::FALLBACK_CONTEXT,
    workspace_synthesis::{SynthesisStages, WorkspaceSynthesis},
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
        let answer = synthesis.compose_in_stages(
            instructions,
            self.context_tokens.unwrap_or(FALLBACK_CONTEXT),
            SynthesisStages::ANSWER,
            |messages, output| {
                if control.is_cancelled() {
                    return Err(LlmError::new("Synthesis was cancelled."));
                }
                let output = output.min(self.retry_output_tokens);
                if output < self.minimum_output_tokens {
                    return Err(LlmError::new("The synthesis output budget cannot fit the configured generation settings."));
                }
                let reply = match call_once(&messages, &[], Some(output)) {
                    Ok(round) => round.into().reply,
                    Err(error) => {
                        dispatch_error = Some(error);
                        return Err(LlmError::new("Synthesis dispatch failed."));
                    }
                };
                if control.is_cancelled() {
                    return Err(LlmError::new("Synthesis was cancelled."));
                }
                validate_stage(&reply, output)?;
                let content = reply.content.clone();
                last_reply = Some(reply);
                Ok(content)
            },
        );
        if control.is_cancelled() {
            return Err(RoundError::Message("Synthesis was cancelled.".into()));
        }
        let verification = self.verify_synthesis_evidence(round, control, emit);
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

fn validate_stage(reply: &ChatReply, output: u64) -> Result<(), LlmError> {
    match reply.done_reason.as_deref() {
        Some("stop") => {}
        Some(reason) => return Err(LlmError::new(format!("Synthesis stopped: {reason}."))),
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
