//! Connect the headless range checkpoint to the chat worker and tool broker.

use super::ChatEvent;
use crate::model::toolchat::{RoundError, RoundReply, ToolRound, run_tool_loop};
use rc_core::original_text::TextTarget;
use rc_llm::{ChatReply, Message, StreamControl, ToolSpec};
use rc_runtime::original_analysis::{AnalysisCheckpoint, AnalysisError, RANGES_PER_PASS};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct ProgressiveSession {
    pub target: Arc<TextTarget>,
    pub objective: String,
    pub checkpoint: AnalysisCheckpoint,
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
    pub connection: Option<String>,
}

impl ProgressivePass {
    fn run<F, R>(
        mut self,
        round: &ToolRound,
        instructions: &str,
        control: &StreamControl,
        emit: &mut dyn FnMut(ChatEvent),
        mut call_once: F,
    ) -> Result<ChatReply, RoundError>
    where
        F: FnMut(&[Message], &[ToolSpec]) -> Result<R, RoundError>,
        R: Into<RoundReply>,
    {
        let total = self.session.target.total_bytes();
        // Before a pass adds to the checkpoint, prove that the bytes it already covers are still
        // the bytes in the file. This is the check metadata cannot make: it survives a same-size
        // rewrite with a restored modification time, and on Windows it is the only content check
        // available at all.
        self.verify_checkpoint(round, control, emit)?;
        let mut last_reply = None;
        for _ in 0..RANGES_PER_PASS {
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
                    self.output_tokens,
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
            let mut reply = call_once(&messages, &[])?.into().reply;
            round
                .admit(control)
                .map_err(|denial| RoundError::Message(denial.message))?;
            self.session
                .target
                .validate(&round.policy, chrono::Utc::now().timestamp())
                .map_err(RoundError::Message)?;
            if matches!(
                reply.done_reason.as_deref(),
                Some("length" | "max_tokens" | "max_output_tokens")
            ) {
                emit(ChatEvent::AnalysisOutputLimit);
                return Err(RoundError::Reported);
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
            });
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
    call_once: F,
) -> Result<ChatReply, RoundError>
where
    F: FnMut(&[Message], &[ToolSpec]) -> Result<R, RoundError>,
    R: Into<RoundReply>,
{
    match progress {
        Some(pass) => pass.run(round, &history[0].content, control, emit, call_once),
        None => run_tool_loop(round, history, control, emit, call_once),
    }
}
