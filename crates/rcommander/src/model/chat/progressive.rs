//! Connect the headless range checkpoint to the chat worker and tool broker.

use super::ChatEvent;
use crate::model::toolchat::{RoundError, RoundReply, ToolRound, run_tool_loop};
use rc_core::original_text::TextTarget;
use rc_llm::{ChatReply, Message, StreamControl, ToolSpec};
use rc_runtime::original_analysis::{
    AnalysisCheckpoint, AnalysisError, FALLBACK_CONTEXT, RANGES_PER_PASS,
};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct ProgressiveSession {
    pub target: Arc<TextTarget>,
    pub objective: String,
    pub checkpoint: AnalysisCheckpoint,
    pub preferred_output_tokens: Option<u64>,
    pub response_id: u64,
}

impl ProgressiveSession {
    pub fn pending(&self) -> bool {
        self.checkpoint.next_offset() < self.target.total_bytes()
    }
}

pub(super) struct ProgressivePass {
    pub session: ProgressiveSession,
    pub context_tokens: Option<u64>,
    pub output_tokens: u64,
    pub retry_output_tokens: u64,
    pub minimum_output_tokens: u64,
    pub effective_context: Option<u64>,
    pub connection: Option<String>,
}

pub(super) const MAX_RETRY_OUTPUT: u64 = 4096;

impl ProgressivePass {
    pub fn constrain_context(&mut self, runtime_context: Option<u64>) {
        if let Some(runtime) = runtime_context.filter(|value| *value > 0) {
            self.context_tokens = Some(self.context_tokens.map_or(runtime, |cap| cap.min(runtime)));
        }
    }

    fn run<F, R>(
        mut self,
        round: &ToolRound,
        instructions: &str,
        control: &StreamControl,
        emit: &mut dyn FnMut(ChatEvent),
        mut call_once: F,
    ) -> Result<ChatReply, RoundError>
    where
        F: FnMut(&[Message], &[ToolSpec], Option<u64>) -> Result<R, RoundError>,
        R: Into<RoundReply>,
    {
        let total = self.session.target.total_bytes();
        // Before a pass adds to the checkpoint, prove that the bytes it already covers are still
        // the bytes in the file. This is the check metadata cannot make: it survives a same-size
        // rewrite with a restored modification time, and on Windows it is the only content check
        // available at all.
        self.verify_checkpoint(round, control, emit)?;
        let mut last_reply = None;
        let effective_context = self.context_tokens.unwrap_or(FALLBACK_CONTEXT);
        // Keep the larger default on ordinary contexts without forcing it on
        // small models or overriding a lower catalogue output allowance.
        let max_range_output = self.retry_output_tokens.min(effective_context / 2).max(1);
        if self.minimum_output_tokens > max_range_output {
            emit(ChatEvent::AnalysisError(AnalysisError::ContextTooSmall));
            return Err(RoundError::Reported);
        }
        let initial_output = self
            .output_tokens
            .min(max_range_output)
            .max(self.minimum_output_tokens);
        let initial_output = if self
            .session
            .checkpoint
            .prepare(
                instructions,
                &self.session.objective,
                total,
                self.context_tokens,
                initial_output,
            )
            .is_ok()
        {
            initial_output
        } else {
            initial_output.min(384).max(self.minimum_output_tokens)
        };
        let ceiling = self
            .retry_output_tokens
            .min(effective_context / 2)
            .max(initial_output);
        let mut output_tokens = self
            .session
            .preferred_output_tokens
            .unwrap_or(initial_output)
            .clamp(initial_output, ceiling);
        if self
            .session
            .checkpoint
            .prepare(
                instructions,
                &self.session.objective,
                total,
                self.context_tokens,
                output_tokens,
            )
            .is_err()
        {
            output_tokens = initial_output;
        }
        let mut completed = 0;
        let mut retried = false;
        while completed < RANGES_PER_PASS {
            let checkpoint = &mut self.session.checkpoint;
            let mut failed = |error| {
                emit(ChatEvent::AnalysisError(error));
                RoundError::Reported
            };
            let input = checkpoint
                .prepare(
                    instructions,
                    &self.session.objective,
                    total,
                    self.context_tokens,
                    output_tokens,
                )
                .map_err(&mut failed)?;
            let range = round
                .read_original_range(
                    &self.session.target,
                    checkpoint.next_offset(),
                    input.maximum_bytes,
                    self.connection.as_deref(),
                    control,
                )
                .map_err(RoundError::Message)?;
            let start = input.start_with_overlap;
            let messages = input.with_range(&range);
            round
                .admit(control)
                .map_err(|denial| RoundError::Message(denial.message))?;
            let mut reply = call_once(&messages, &[], Some(output_tokens))?.into().reply;
            round
                .admit(control)
                .map_err(|denial| RoundError::Message(denial.message))?;
            self.session
                .target
                .validate(&round.policy, chrono::Utc::now().timestamp())
                .map_err(RoundError::Message)?;
            let length_limited = matches!(
                reply.done_reason.as_deref(),
                Some("length" | "max_tokens" | "max_output_tokens")
            );
            let no_answer = reply.content.trim().is_empty() && !reply.wants_tools();
            if length_limited || no_answer {
                // Retry only unconfirmed bytes, with a smaller input and larger
                // output reserve. Never accept a truncated answer as coverage.
                if !retried {
                    let middle = output_tokens + (ceiling - output_tokens) / 2;
                    if let Some(next) = [ceiling, middle].into_iter().find(|candidate| {
                        *candidate > output_tokens
                            && checkpoint
                                .prepare(
                                    instructions,
                                    &self.session.objective,
                                    total,
                                    self.context_tokens,
                                    *candidate,
                                )
                                .is_ok()
                    }) {
                        output_tokens = next;
                        retried = true;
                        continue;
                    }
                }
                if length_limited || reply.answer_tokens.is_some_and(|n| n >= output_tokens) {
                    emit(ChatEvent::AnalysisOutputLimit {
                        requested: output_tokens,
                        generated: reply.answer_tokens,
                        visible: reply.content.chars().count(),
                        context: self.effective_context,
                    });
                    return Err(RoundError::Reported);
                }
                return Err(failed(AnalysisError::InvalidReport));
            }
            if reply.wants_tools() {
                return Err(failed(AnalysisError::InvalidReport));
            }
            checkpoint
                .accept(&range, total, &reply.content)
                .map_err(failed)?;
            emit(ChatEvent::AnalysisRange {
                checkpoint: checkpoint.clone(),
                start,
                report: std::mem::take(&mut reply.content),
                model: reply.model.clone(),
                output_tokens,
            });
            completed += 1;
            last_reply = Some(reply);
            if range.eof {
                break;
            }
        }
        last_reply.ok_or_else(|| RoundError::Message("No original-file range was analyzed.".into()))
    }
}

impl ProgressivePass {
    /// Re-read what the checkpoint covers and refuse to continue if the file changed.
    ///
    /// A stale checkpoint is discarded entirely, because its carried summary and its reports
    /// describe bytes that are no longer there. `Coverage` is reported so a caller can say how much
    /// was actually compared: a very large prefix is checked by window, and claiming otherwise
    /// would be false.
    fn verify_checkpoint(
        &self,
        round: &ToolRound,
        control: &StreamControl,
        emit: &mut dyn FnMut(ChatEvent),
    ) -> Result<(), RoundError> {
        let checkpoint = &self.session.checkpoint;
        if !checkpoint.has_coverage() {
            return Ok(());
        }
        round
            .admit(control)
            .map_err(|denial| RoundError::Message(denial.message))?;
        match self.session.target.verify_content(
            checkpoint.fingerprint(),
            &round.policy,
            chrono::Utc::now().timestamp(),
        ) {
            Ok(coverage) => {
                emit(ChatEvent::AnalysisVerified {
                    delivered: coverage.delivered_bytes(),
                    compared: coverage.verified_bytes(),
                    complete: coverage.is_complete(),
                });
                Ok(())
            }
            Err(message) => {
                emit(ChatEvent::AnalysisError(AnalysisError::SourceChanged));
                // The message from the reader names the changed original; report it as-is.
                Err(RoundError::Message(message))
            }
        }
    }
}

pub(super) fn run_chat<F, R>(
    progress: Option<ProgressivePass>,
    round: &ToolRound,
    history: &mut Vec<Message>,
    control: &StreamControl,
    emit: &mut dyn FnMut(ChatEvent),
    mut call_once: F,
) -> Result<ChatReply, RoundError>
where
    F: FnMut(&[Message], &[ToolSpec], Option<u64>) -> Result<R, RoundError>,
    R: Into<RoundReply>,
{
    match progress {
        Some(pass) => pass.run(round, &history[0].content, control, emit, call_once),
        None => run_tool_loop(round, history, control, emit, |messages, tools| {
            call_once(messages, tools, None)
        }),
    }
}
