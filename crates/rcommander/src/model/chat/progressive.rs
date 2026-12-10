//! Connect the headless range checkpoints to the chat worker and tool broker.
//!
//! One turn can read several sources. Each source keeps its own offset, encoding,
//! content fingerprint and rolling summary, so a fact read from one file can never
//! advance another file's coverage or be described with another file's span. The
//! scheduler visits sources in turn rather than draining one to its end: a set of
//! files is supposed to be cross-referenced, and finishing the first file completely
//! before opening the second makes that impossible for a model that only ever sees one
//! source at a time.

mod synthesis;

use super::generation::AnalysisContextDiagnostics;
use super::{ChatEvent, RangeCommit};
use crate::model::toolchat::{RoundError, RoundReply, ToolRound, run_tool_loop};
use rc_core::generation::WorkingContextSource;
use rc_core::original_text::TextTarget;
use rc_llm::{ChatReply, Message, StreamControl, ToolSpec};
use rc_runtime::analysis_budget::{AnalysisBudget, AnalysisBudgetRequest};
use rc_runtime::analysis_sources::{SourceId, SourceSnapshot};
use rc_runtime::original_analysis::{
    AnalysisCheckpoint, AnalysisError, RANGES_PER_PASS, SourceRef,
};
use rc_runtime::workspace_synthesis::SynthesisRequestBudget;
use std::path::PathBuf;
use std::sync::Arc;

/// A workspace-relative name with `/` separators, as the manifest writes them.
///
/// Built from components rather than by replacing characters, so a Unix name that contains a
/// backslash stays the name it is.
fn portable_relative(path: &std::path::Path) -> String {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::Normal(name) => Some(name.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// One committed finding: the model's report and the verified byte span it was produced from.
///
/// They are one record because they are one fact. Kept as two parallel collections — reports here,
/// spans there — they can drift, and a drift is not cosmetic: `WorkspaceSynthesis` refuses a source
/// whose reports and spans do not match, so a drifted analysis silently loses its answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeFinding {
    /// The verified span this finding covers, within its own source.
    pub span: rc_runtime::workspace_synthesis::RangeSpan,
    /// The model's report for that span, verbatim.
    pub report: String,
    /// Which model produced it, for the provenance of a final answer.
    pub model: String,
}

/// One source inside a running turn, with the state that belongs to it alone.
#[derive(Clone)]
pub(super) struct ProgressiveSource {
    pub id: SourceId,
    /// 1-based position in this turn's set, used when a prompt names its source.
    pub index: usize,
    pub count: usize,
    pub name: String,
    pub path: PathBuf,
    pub target: Arc<TextTarget>,
    pub checkpoint: AnalysisCheckpoint,
    /// Set when this source stopped contributing, so the set can say which one and why
    /// while the remaining sources keep being read.
    pub failed: Option<AnalysisError>,
    /// True once every byte of this source has a committed report.
    pub completed: bool,
    /// How many ranges this source has committed. A verified empty original is a real
    /// result, so "no bytes left" alone would schedule it forever without ever asking
    /// the model for its one report.
    pub reads: u64,
    /// Every committed finding for this source, in reading order.
    ///
    /// They are the source's derived evidence: a later synthesis reads them instead of the
    /// original bytes, and dropping the source drops them with it. Each record carries its own
    /// span, so the two can never disagree about which bytes a report describes.
    pub findings: Vec<RangeFinding>,
}

impl ProgressiveSource {
    fn pending(&self) -> bool {
        self.failed.is_none()
            && (self.reads == 0 || self.checkpoint.next_offset() < self.target.total_bytes())
    }

    fn prompt_ref(&self) -> SourceRef<'_> {
        SourceRef {
            index: self.index,
            count: self.count,
            name: &self.name,
        }
    }

    fn invalidate(&mut self, emit: &mut dyn FnMut(ChatEvent)) {
        self.checkpoint.invalidate();
        self.findings.clear();
        self.completed = false;
        self.failed = Some(AnalysisError::SourceChanged);
        emit(ChatEvent::AnalysisSourceFailed {
            source: self.id,
            name: self.name.clone(),
            error: AnalysisError::SourceChanged,
        });
    }
}

#[derive(Clone)]
pub(super) struct ProgressiveSession {
    pub pin: Option<super::Pin>,
    pub local_only: bool,
    pub remote: Option<Arc<super::remote::RemoteRun>>,
    pub workspace: Option<rc_core::workspace::Workspace>,
    /// Frozen at the explicit action that started this turn. A later selection change
    /// never rebinds it, which is why a running turn cannot start reading a new file.
    pub sources: Vec<ProgressiveSource>,
    /// Next source to visit, so consecutive passes interleave the set.
    pub cursor: usize,
    pub objective: String,
    pub edits: bool,
    pub preferred_output_tokens: Option<u64>,
    pub response_id: u64,
    /// Ending the analysis releases further inference while retaining the accepted checkpoint.
    pub ended: bool,
    pub synthesis_failed: bool,
    /// The allowance a manual retry must reach after a consolidation ran out of room.
    ///
    /// The Retry synthesis action reuses the accepted evidence; without this it would also reuse
    /// the allowance that was already proved insufficient and fail in exactly the same place.
    pub synthesis_floor: Option<u64>,
    /// The answer a continuation stopped in, kept so Continue finishes it instead of rewriting it.
    ///
    /// Only set when the composition returned an answer that is still short. The text the owner is
    /// already reading survives the turn, so continuing costs the continuation and not the answer.
    pub synthesis_partial: Option<String>,
    /// Full saved versions to recheck before a continued workspace pass.
    pub resume_fingerprints: Option<Vec<String>>,
}

impl ProgressiveSession {
    pub fn new(
        snapshot: SourceSnapshot,
        objective: String,
        response_id: u64,
        remote: Option<Arc<super::remote::RemoteRun>>,
        workspace: Option<rc_core::workspace::Workspace>,
    ) -> Self {
        let count = snapshot.len();
        let sources = snapshot
            .sources()
            .iter()
            .map(|frozen| ProgressiveSource {
                id: frozen.id,
                index: frozen.index,
                count,
                name: workspace
                    .as_ref()
                    .and_then(|workspace| frozen.path.strip_prefix(&workspace.directory).ok())
                    .map_or_else(
                        || frozen.name.clone(),
                        // The manifest names copies with `/` on every platform, so the session does
                        // too: a Windows path rendered with `\` would not match the manifest and
                        // the owner would read `project\a.txt` where the workspace is `a.txt`.
                        portable_relative,
                    ),
                path: frozen.path.clone(),
                target: frozen.handle.clone(),
                checkpoint: AnalysisCheckpoint::default(),
                failed: None,
                completed: false,
                reads: 0,
                findings: Vec::new(),
            })
            .collect();
        Self {
            pin: None,
            local_only: false,
            remote,
            workspace,
            sources,
            cursor: 0,
            objective,
            edits: false,
            preferred_output_tokens: None,
            response_id,
            ended: false,
            synthesis_failed: false,
            synthesis_floor: None,
            synthesis_partial: None,
            resume_fingerprints: None,
        }
    }

    /// True while any selected source still has ordinary reading to do.
    ///
    /// A failed source is settled — it will not read again — so it does not keep the set pending; what
    /// it does is make the answer partial, which is a different fact.
    pub fn pending(&self) -> bool {
        self.sources.iter().any(ProgressiveSource::pending)
    }

    pub fn remove(&mut self, id: SourceId) {
        self.sources.retain(|source| source.id != id);
        let count = self.sources.len();
        for (index, source) in self.sources.iter_mut().enumerate() {
            source.index = index + 1;
            source.count = count;
        }
        self.cursor = 0;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AnalysisOperation {
    Read,
    Synthesise,
}

pub(super) struct ProgressivePass {
    pub operation: AnalysisOperation,
    pub session: ProgressiveSession,
    pub context_limit: Option<(u64, WorkingContextSource)>,
    pub retry_output_tokens: u64,
    pub minimum_output_tokens: u64,
    pub connection: Option<String>,
    /// What the provider reported it can generate, when it reported anything.
    pub provider_output_cap: Option<u64>,
    /// The owner's configured generation ceiling, when they set one.
    pub user_output_cap: Option<u64>,
    /// Tokens the provider counts as reasoning inside the same generation allowance.
    pub reasoning_reserve: u64,
}

impl ProgressivePass {
    /// Every ceiling and allowance this turn's requests are assembled within.
    ///
    /// Derived on demand from the facts the pass already holds, so the reader, the consolidation
    /// and the report a failure shows all describe the same numbers. The application's own
    /// analysis ceiling ([`Self::retry_output_tokens`]) is one of those facts: it is what the owner
    /// authorized this analysis to spend, and a window that offered more must not overrule it.
    pub fn budget(&self) -> AnalysisBudget {
        let budget = AnalysisBudget::new(AnalysisBudgetRequest {
            context: self.context_limit.map(|(tokens, _)| tokens),
            provider_output_cap: self.provider_output_cap,
            user_output_cap: self.user_output_cap,
            analysis_output_cap: Some(self.retry_output_tokens),
            reasoning_reserve: self.reasoning_reserve,
        });
        if self.session.remote.is_some() {
            // JSON can encode one input byte as six bytes (a control escape).
            // Leave room for the enclosing request, the model and generation fields.
            let bytes = (rc_network::egress::INFERENCE_REQUEST_BYTES - 1024) / 6;
            budget.with_prompt_byte_limit(bytes as u64)
        } else {
            budget
        }
    }
}

/// The widest generation allowance one analysis request may ask for.
///
/// It is the analysis budget's own hard bound rather than a second, smaller number: PA.1 found a
/// 4,096-token final stage failing on a model that could generate four times that, and a ceiling
/// tuned for a retry of an 8 KiB range is not a ceiling for a detailed answer.
pub(super) const MAX_RETRY_OUTPUT: u64 = rc_runtime::analysis_budget::HARD_MAX_OUTPUT_TOKENS;

impl ProgressivePass {
    pub fn constrain_context(&mut self, runtime_context: Option<(u64, WorkingContextSource)>) {
        if let Some(runtime) = runtime_context
            && self.context_limit.is_none_or(|(cap, _)| runtime.0 <= cap)
        {
            self.context_limit = Some(runtime);
        }
    }

    fn report_budget(
        &self,
        round: &ToolRound,
        budget: AnalysisBudget,
        emit: &mut dyn FnMut(ChatEvent),
    ) {
        self.report_measured_budget(round, budget, None, emit);
    }

    /// The same report, carrying the last consolidation request this turn built.
    ///
    /// The range half of the turn is measured before the first request; a consolidation request
    /// only exists once the composer has built one, so the diagnostics are reported again with the
    /// measurement rather than guessed in advance.
    fn report_measured_budget(
        &self,
        round: &ToolRound,
        budget: AnalysisBudget,
        stage: Option<SynthesisRequestBudget>,
        emit: &mut dyn FnMut(ChatEvent),
    ) {
        emit(ChatEvent::AnalysisBudget(Box::new(
            AnalysisContextDiagnostics {
                model: round.model.clone(),
                source: self
                    .context_limit
                    .map_or(WorkingContextSource::Fallback, |(_, source)| source),
                budget,
                range: None,
                refusal: None,
                stage,
                stop: None,
            },
        )));
    }

    /// The source this pass should read next, or `None` when every source is done.
    ///
    /// Scanning from the cursor is what makes the schedule fair across a set: after one
    /// range of source 1, the cursor moves on, so source 2 is visited before source 1 is
    /// drained.
    fn next_pending(&self) -> Option<usize> {
        let count = self.session.sources.len();
        if count == 0 {
            return None;
        }
        (0..count)
            .map(|offset| (self.session.cursor + offset) % count)
            .find(|&position| self.session.sources[position].pending())
    }

    /// Read up to one pass worth of ranges and hand the session back.
    ///
    /// The session is returned because what it accumulated — every report, with the byte span it
    /// covers — is the input of the consolidation that follows; the caller owns both halves of the
    /// lifecycle.
    fn run<F, R>(
        &mut self,
        round: &ToolRound,
        instructions: &str,
        control: &StreamControl,
        emit: &mut dyn FnMut(ChatEvent),
        mut call_once: F,
    ) -> Result<Option<ChatReply>, RoundError>
    where
        F: FnMut(&[Message], &[ToolSpec], Option<u64>) -> Result<R, RoundError>,
        R: Into<RoundReply>,
    {
        // Before a pass adds to any checkpoint, prove that the bytes each one already
        // covers are still the bytes in that file. This is the check metadata cannot
        // make: it survives a same-size rewrite with a restored modification time, and
        // on Windows it is the only content check available at all.
        self.verify_checkpoints(round, control, emit)?;
        let mut last_reply = None;
        let budget = self.budget();
        // The turn's numbers, before any request is built: what a failure reports later is then
        // measured against the same budget the request was assembled within.
        self.report_budget(round, budget, emit);
        // Every allowance this pass may ask for, from the budget: the widest is what the provider,
        // the owner and this workload's ceiling leave, and half the window is kept for the source
        // the report is about.
        let max_range_output = budget.output_cap;
        let ordinary_ceiling = max_range_output.min((budget.context / 2).max(64));
        if self.minimum_output_tokens > max_range_output {
            emit(ChatEvent::AnalysisError(AnalysisError::ContextTooSmall));
            return Err(RoundError::Reported);
        }
        // The first range starts at the budget's own allowance, so a capable model reads a large
        // range and writes a proportionate report on the first attempt instead of being capped at
        // the reserve that was tuned for the 8 KiB tool payload.
        let initial_output = budget
            .range_output
            .min(ordinary_ceiling)
            .max(self.minimum_output_tokens);
        let mut output_tokens = self
            .session
            .preferred_output_tokens
            .unwrap_or(initial_output)
            .clamp(initial_output, max_range_output);
        let mut completed: usize = 0;
        let automatic =
            self.session.workspace.is_some() && super::workspace_checkpoint::supported();
        let reviewed = self
            .session
            .remote
            .as_ref()
            .filter(|run| run.workspace_versions.is_some())
            .cloned();
        let mut paused = false;
        while !paused && (automatic || completed < RANGES_PER_PASS) {
            if automatic && completed != 0 && completed.is_multiple_of(RANGES_PER_PASS) {
                self.verify_checkpoints(round, control, emit)?;
            }
            let Some(position) = self.next_pending() else {
                break;
            };
            let mut retries = 0;
            let mut reduced_to_fit = false;
            loop {
                let source = &mut self.session.sources[position];
                let total = source.target.total_bytes();
                let prompt_ref = source.prompt_ref();
                let failed = |emit: &mut dyn FnMut(ChatEvent), error| {
                    emit(ChatEvent::AnalysisError(error));
                    RoundError::Reported
                };
                let input = match source.checkpoint.prepare_measured(
                    prompt_ref,
                    instructions,
                    &self.session.objective,
                    total,
                    &budget,
                    output_tokens,
                ) {
                    Ok(input) => input,
                    Err((error, refusal)) => {
                        // What the attempt measured travels with the refusal, so the surface can say
                        // which bytes were already spent on instructions and how little was left for
                        // source text. The typed error alone says only which kind of limit it was.
                        emit(ChatEvent::AnalysisRangeRefused(refusal));
                        // A window too small for the instructions is a refusal, never an
                        // over-budget request. Try the smallest output reserve that still
                        // has room before giving up.
                        if error == AnalysisError::InputTransportLimit
                            || reduced_to_fit
                            || retries != 0
                        {
                            return Err(failed(emit, error));
                        }
                        let smaller = output_tokens.min(384).max(self.minimum_output_tokens);
                        if smaller >= output_tokens {
                            return Err(failed(emit, error));
                        }
                        output_tokens = smaller;
                        reduced_to_fit = true;
                        continue;
                    }
                };
                let validate = |target: &TextTarget| {
                    target.validate(&round.policy, chrono::Utc::now().timestamp())
                };
                let range = match round.read_original_range(
                    &source.target,
                    source.checkpoint.next_offset(),
                    input.maximum_bytes,
                    budget.range_bytes,
                    self.connection.as_deref(),
                    control,
                ) {
                    Ok(range) => range,
                    Err(_) if validate(&source.target).is_err() => {
                        source.invalidate(emit);
                        if let Some(run) = &reviewed {
                            run.access.revoke();
                            return Err(RoundError::Reported);
                        }
                        break;
                    }
                    Err(error) => return Err(RoundError::Message(error)),
                };
                if let Some(run) = &reviewed {
                    let version = run
                        .workspace_versions
                        .as_ref()
                        .and_then(|versions| versions.get(position));
                    if !version.is_some_and(|version| {
                        source
                            .target
                            .verify_reviewed_range(
                                &version.fingerprint,
                                &range,
                                &round.policy,
                                chrono::Utc::now().timestamp(),
                            )
                            .is_ok()
                    }) {
                        run.access.revoke();
                        source.invalidate(emit);
                        return Err(RoundError::Reported);
                    }
                }
                let fit_ceiling = input.output_ceiling.min(max_range_output);
                let request = input.with_range(&range);
                let range_budget = request.range_budget();
                let messages = request.into_messages();
                round
                    .admit(control)
                    .map_err(|denial| RoundError::Message(denial.message))?;
                if automatic {
                    let (recorded, durable) = std::sync::mpsc::channel();
                    emit(ChatEvent::WorkspaceRangeStarted {
                        source_index: position,
                        name: source.name.clone(),
                        start: range.start_offset,
                        end: range.next_offset,
                        recorded,
                    });
                    wait_for_checkpoint(durable, control)?;
                }
                emit(ChatEvent::AnalysisRangeBudget(range_budget));
                let RoundReply { reply, metrics, .. } =
                    call_once(&messages, &[], Some(output_tokens))?.into();
                round
                    .admit(control)
                    .map_err(|denial| RoundError::Message(denial.message))?;
                if validate(&source.target).is_err() {
                    source.invalidate(emit);
                    if let Some(run) = &reviewed {
                        run.access.revoke();
                        return Err(RoundError::Reported);
                    }
                    break;
                }
                let length_limited = matches!(
                    reply.done_reason.as_deref(),
                    Some("length" | "max_tokens" | "max_output_tokens")
                ) || (reply.done_reason.is_none()
                    && reply.answer_tokens.is_some_and(|n| n >= output_tokens));
                let no_answer = reply.content.trim().is_empty() && !reply.wants_tools();
                if length_limited || no_answer {
                    // A length stop with no answer can indicate hidden reasoning even if the
                    // adapter reports only total generation. A visible truncated report without
                    // reasoning evidence gets the ordinary retry.
                    let reported_reasoning = metrics.reasoning_tokens.is_some_and(|n| n > 0)
                        || reply
                            .reasoning
                            .as_ref()
                            .is_some_and(|text| !text.trim().is_empty());
                    let extend = length_limited
                        && (reported_reasoning || (self.session.workspace.is_some() && no_answer));
                    // The edit review covers bounded retries on the same files and objective.
                    // Each attempt still has to fit the budget and pass the broker again.
                    if retries < 2
                        && reviewed.as_ref().is_none_or(|run| {
                            self.session.edits && length_limited && run.access.can_continue()
                        })
                    {
                        let ordinary = ordinary_ceiling.min(fit_ceiling);
                        let next = if retries == 0 && ordinary > output_tokens {
                            ordinary
                        } else if extend {
                            fit_ceiling
                        } else {
                            0
                        };
                        if next > output_tokens {
                            emit(ChatEvent::AnalysisRetry {
                                output_tokens: next,
                            });
                            output_tokens = next;
                            retries += 1;
                            continue;
                        }
                    }
                    if length_limited || reply.answer_tokens.is_some_and(|n| n >= output_tokens) {
                        emit(ChatEvent::AnalysisOutputLimit {
                            range: range_budget,
                            generated: reply.answer_tokens,
                            reasoning: metrics.reasoning_tokens,
                            visible: reply.content.chars().count(),
                            context: budget.context,
                        });
                        return Err(RoundError::Reported);
                    }
                    return Err(failed(emit, AnalysisError::InvalidReport));
                }
                if reply.wants_tools()
                    || matches!(
                        reply.done_reason.as_deref(),
                        Some(
                            "content_filter" | "error" | "cancelled" | "tool_calls" | "incomplete"
                        )
                    )
                {
                    return Err(failed(emit, AnalysisError::InvalidReport));
                }
                if self.session.edits
                    && let Err(error) = rc_runtime::workspace_edits::validate_report(&reply.content)
                {
                    return Err(failed(emit, AnalysisError::InvalidEditReport(error)));
                }
                source
                    .checkpoint
                    .accept(&range, total, &reply.content, &budget)
                    .map_err(|error| failed(emit, error))?;
                // The worker keeps the finding so a pass can consolidate what it read, and hands the
                // same record to the window so the session's copy says exactly the same thing.
                let finding = RangeFinding {
                    span: rc_runtime::workspace_synthesis::RangeSpan {
                        start: range.start_offset,
                        end: range.next_offset,
                    },
                    report: reply.content.clone(),
                    model: reply.model.clone(),
                };
                source.findings.push(finding.clone());
                // A workspace range is confirmed only when its journal write succeeds.
                // Do not bill another range while the application still owes this one a commit.
                let (commit, committed) = if automatic {
                    let (send, receive) = std::sync::mpsc::channel();
                    (Some(send), Some(receive))
                } else {
                    (None, None)
                };
                emit(ChatEvent::AnalysisRange {
                    source: source.id,
                    source_index: source.index,
                    source_count: source.count,
                    source_name: source.name.clone(),
                    path: source.path.clone(),
                    checkpoint: source.checkpoint.clone(),
                    finding,
                    output_tokens,
                    commit,
                });
                if let Some(committed) = committed {
                    paused = matches!(wait_for_checkpoint(committed, control)?, RangeCommit::Pause);
                }
                last_reply = Some(reply);
                source.reads += 1;
                let exhausted = !source.pending();
                source.completed = exhausted;
                let finished_id = source.id;
                completed += 1;
                self.session.preferred_output_tokens = Some(output_tokens);
                // Move on whether or not this source is finished: fairness comes from
                // visiting the next source rather than continuing with this one.
                let count = self.session.sources.len();
                self.session.cursor = (position + 1) % count;
                if exhausted {
                    emit(ChatEvent::AnalysisSourceComplete {
                        source: finished_id,
                    });
                }
                break;
            }
        }
        if self
            .session
            .sources
            .iter()
            .all(|source| source.failed.is_some())
        {
            emit(ChatEvent::AnalysisError(AnalysisError::SourceChanged));
            return Err(RoundError::Reported);
        }
        Ok(last_reply)
    }

    /// Re-read what every checkpoint covers and refuse to continue if a file changed.
    ///
    /// A stale checkpoint is discarded entirely, because its carried summary and its reports
    /// describe bytes that are no longer there. `Coverage` is reported so a caller can say how much
    /// was actually compared: a very large prefix is checked by window, and claiming otherwise
    /// would be false.
    fn verify_checkpoints(
        &mut self,
        round: &ToolRound,
        control: &StreamControl,
        emit: &mut dyn FnMut(ChatEvent),
    ) -> Result<(), RoundError> {
        let resume_fingerprints = self.session.resume_fingerprints.take();
        for (index, source) in self.session.sources.iter_mut().enumerate() {
            let expected = resume_fingerprints.as_ref().map(|digests| &digests[index]);
            if source.failed.is_some()
                || (expected.is_none()
                    && !source.checkpoint.has_coverage()
                    && source.findings.is_empty())
            {
                continue;
            }
            round
                .admit(control)
                .map_err(|denial| RoundError::Message(denial.message))?;
            let now = chrono::Utc::now().timestamp();
            if let Some(expected) = expected {
                let delivered = source.checkpoint.next_offset();
                let verified = source
                    .target
                    .checkpoint_identity(&round.policy, now, delivered);
                if !verified.is_ok_and(|(digest, _)| &digest == expected) {
                    source.invalidate(emit);
                    if let Some(run) = &self.session.remote
                        && run.workspace_versions.is_some()
                    {
                        run.access.revoke();
                        return Err(RoundError::Reported);
                    }
                } else if delivered > 0 {
                    emit(ChatEvent::AnalysisVerified {
                        source: source.id,
                        path: source.path.clone(),
                        delivered,
                        compared: delivered,
                        complete: true,
                    });
                }
                continue;
            }
            let fingerprint = source.checkpoint.fingerprint();
            let verified = if fingerprint.is_empty() {
                source
                    .target
                    .validate(&round.policy, now)
                    .map(|()| rc_core::content_identity::Coverage::Full { bytes: 0 })
            } else {
                source
                    .target
                    .verify_content(fingerprint, &round.policy, now)
            };
            match verified {
                Ok(coverage) => {
                    emit(ChatEvent::AnalysisVerified {
                        source: source.id,
                        path: source.path.clone(),
                        delivered: coverage.delivered_bytes(),
                        compared: coverage.verified_bytes(),
                        complete: coverage.is_complete(),
                    });
                }
                Err(_) => {
                    // This source's carried summary describes bytes it no longer holds, so
                    // its checkpoint is discarded rather than reused. Any other source keeps
                    // its own progress: one changed file must not silently discard the
                    // reports already committed for the rest.
                    source.invalidate(emit);
                    if let Some(run) = &self.session.remote
                        && run.workspace_versions.is_some()
                    {
                        run.access.revoke();
                        return Err(RoundError::Reported);
                    }
                }
            }
        }
        Ok(())
    }
}

fn wait_for_checkpoint<T>(
    receiver: std::sync::mpsc::Receiver<T>,
    control: &StreamControl,
) -> Result<T, RoundError> {
    use std::sync::mpsc::RecvTimeoutError;
    while !control.is_cancelled() {
        match receiver.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(value) if !control.is_cancelled() => return Ok(value),
            Err(RecvTimeoutError::Timeout) => {}
            _ => break,
        }
    }
    Err(RoundError::Reported)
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
        Some(mut pass) => {
            let instructions = history[0].content.clone();
            if pass.operation == AnalysisOperation::Synthesise {
                return pass.synthesise(round, &instructions, control, emit, &mut call_once);
            }
            let reading = pass.run(round, &instructions, control, emit, &mut call_once)?;
            if !control.is_cancelled() && synthesis::needs_synthesis(&pass.session) {
                return pass.synthesise(round, &instructions, control, emit, &mut call_once);
            }
            reading.ok_or(RoundError::Reported)
        }
        None => run_tool_loop(round, history, control, emit, |messages, tools| {
            call_once(messages, tools, None)
        }),
    }
}
