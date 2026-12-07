//! Connect the headless range checkpoints to the chat worker and tool broker.
//!
//! One turn can read several sources. Each source keeps its own offset, encoding,
//! content fingerprint and rolling summary, so a fact read from one file can never
//! advance another file's coverage or be described with another file's span. The
//! scheduler visits sources in turn rather than draining one to its end: a set of
//! files is supposed to be cross-referenced, and finishing the first file completely
//! before opening the second makes that impossible for a model that only ever sees one
//! source at a time.

use super::{ChatEvent, RangeCommit};
use crate::model::toolchat::{RoundError, RoundReply, ToolRound, run_tool_loop};
use rc_core::original_text::TextTarget;
use rc_llm::{ChatReply, Message, StreamControl, ToolSpec};
use rc_runtime::analysis_sources::{SourceId, SourceSnapshot};
use rc_runtime::original_analysis::{
    AnalysisCheckpoint, AnalysisError, FALLBACK_CONTEXT, RANGES_PER_PASS, SourceRef,
};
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
    /// Every committed report for this source, in reading order.
    ///
    /// They are the source's derived evidence: a later synthesis reads them instead of the
    /// original bytes, and dropping the source drops them with it.
    pub reports: Vec<String>,
    /// The verified byte span each report covers, so a synthesis can cite where a finding came from.
    pub ranges: Vec<rc_runtime::workspace_synthesis::RangeSpan>,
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
        self.reports.clear();
        self.ranges.clear();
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
    /// Full saved versions to recheck before a continued workspace pass.
    pub resume_fingerprints: Option<Vec<String>>,
    /// True while the findings are being consolidated into the answer.
    pub synthesising: bool,
    /// Consolidation stages completed so far. The total is not known in advance, so this is a count.
    pub stages_completed: u32,
    /// The consolidated answer, once one exists. When it does, the transcript's response is this and
    /// the range reports are its evidence rather than the answer itself.
    pub answer: Option<String>,
    /// True when the answer was produced from findings that do not cover every selected byte.
    pub answer_partial: bool,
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
                reports: Vec::new(),
                ranges: Vec::new(),
            })
            .collect();
        Self {
            remote,
            workspace,
            sources,
            cursor: 0,
            objective,
            edits: false,
            preferred_output_tokens: None,
            response_id,
            resume_fingerprints: None,
            synthesising: false,
            stages_completed: 0,
            answer: None,
            answer_partial: false,
        }
    }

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

pub(super) struct ProgressivePass {
    pub session: ProgressiveSession,
    pub context_tokens: Option<u64>,
    pub output_tokens: u64,
    pub retry_output_tokens: u64,
    pub minimum_output_tokens: u64,
    pub effective_context: Option<u64>,
    pub connection: Option<String>,
}

pub(super) const MAX_RETRY_OUTPUT: u64 = 8192;
const ORDINARY_RETRY_OUTPUT: u64 = 4096;

impl ProgressivePass {
    pub fn constrain_context(&mut self, runtime_context: Option<u64>) {
        if let Some(runtime) = runtime_context.filter(|value| *value > 0) {
            self.context_tokens = Some(self.context_tokens.map_or(runtime, |cap| cap.min(runtime)));
        }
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
    ) -> Result<ChatReply, RoundError>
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
        let effective_context = self.context_tokens.unwrap_or(FALLBACK_CONTEXT);
        let max_range_output = self
            .retry_output_tokens
            .min(effective_context.saturating_sub(1));
        let ordinary_ceiling = max_range_output
            .min(ORDINARY_RETRY_OUTPUT)
            .min(effective_context / 2);
        if self.minimum_output_tokens > max_range_output {
            emit(ChatEvent::AnalysisError(AnalysisError::ContextTooSmall));
            return Err(RoundError::Reported);
        }
        let initial_output = self
            .output_tokens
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
                let input = match source.checkpoint.prepare(
                    prompt_ref,
                    instructions,
                    &self.session.objective,
                    total,
                    self.context_tokens,
                    output_tokens,
                ) {
                    Ok(input) => input,
                    Err(error) => {
                        // A window too small for the instructions is a refusal, never an
                        // over-budget request. Try the smallest output reserve that still
                        // has room before giving up.
                        if reduced_to_fit || retries != 0 {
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
                let start = input.start_with_overlap;
                let fit_ceiling = input.output_ceiling.min(max_range_output);
                let messages = input.with_range(&range);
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
                let RoundReply {
                    mut reply, metrics, ..
                } = call_once(&messages, &[], Some(output_tokens))?.into();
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
                    // A reviewed remote grant continues on its original request budget.
                    if reviewed.is_none() && retries < 2 {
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
                            requested: output_tokens,
                            generated: reply.answer_tokens,
                            reasoning: metrics.reasoning_tokens,
                            visible: reply.content.chars().count(),
                            context: self.effective_context,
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
                    && rc_runtime::workspace_edits::validate_report(&reply.content).is_err()
                {
                    return Err(failed(emit, AnalysisError::InvalidReport));
                }
                source
                    .checkpoint
                    .accept(&range, total, &reply.content)
                    .map_err(|error| failed(emit, error))?;
                source
                    .ranges
                    .push(rc_runtime::workspace_synthesis::RangeSpan {
                        start: range.start_offset,
                        end: range.next_offset,
                    });
                let end = source.checkpoint.next_offset();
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
                    start,
                    end,
                    report: std::mem::take(&mut reply.content),
                    model: reply.model.clone(),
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
        last_reply.ok_or(RoundError::Reported)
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
            if source.failed.is_some() || (expected.is_none() && !source.checkpoint.has_coverage())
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
            match source
                .target
                .verify_content(source.checkpoint.fingerprint(), &round.policy, now)
            {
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

/// Whether a finished reading needs its own consolidation pass (Phase 43.4).
///
/// One range of one source that already answered the question is the answer: asking a model to
/// summarize a single report it has just written buys nothing and risks losing the detail the owner
/// asked for. Everything else — several ranges, several sources, or a source that was only partly
/// read — is consolidated, because the last range is not a summary of the earlier ones and a report
/// per range is not an answer to the question.
/// True when the findings do not cover every selected byte.
fn passes_partial(session: &ProgressiveSession) -> bool {
    session.sources.iter().any(|source| source.failed.is_some())
        || session
            .sources
            .iter()
            .any(|source| source.checkpoint.next_offset() < source.target.total_bytes())
}

pub(super) fn needs_synthesis(session: &ProgressiveSession) -> bool {
    let contributing: Vec<&ProgressiveSource> = session
        .sources
        .iter()
        .filter(|source| !source.reports.is_empty())
        .collect();
    if contributing.is_empty() {
        return false;
    }
    if contributing.len() > 1 || contributing[0].reports.len() > 1 {
        return true;
    }
    // One report: it answers the question only if it is the whole source.
    let single = contributing[0];
    !(single.completed && single.checkpoint.next_offset() >= single.target.total_bytes())
}

/// Consolidate the committed findings into one answer for the owner's question.
///
/// This is the same bounded, hierarchical composition a workspace document uses —
/// [`rc_runtime::workspace_synthesis::WorkspaceSynthesis`] — with the last stage asking for an answer
/// to the question rather than for a titled document. Every request it makes goes through `call_once`,
/// which is the metered dispatch: each stage is admitted, reserved and settled like any other round, so
/// a local analysis cannot become remote synthesis by accident and cannot spend unmetered tokens.
///
/// The findings are untrusted data throughout. `call_once` is handed the messages the composer built,
/// and nothing from a report is ever placed in the system position.
pub(super) fn synthesise<F, R>(
    session: &ProgressiveSession,
    instructions: &str,
    context: u64,
    control: &StreamControl,
    emit: &mut dyn FnMut(ChatEvent),
    call_once: &mut F,
) -> Result<ChatReply, RoundError>
where
    F: FnMut(&[Message], &[ToolSpec], Option<u64>) -> Result<R, RoundError>,
    R: Into<RoundReply>,
{
    use rc_runtime::document_draft::{DocumentDraft, DraftSource};
    use rc_runtime::workspace_synthesis::{SynthesisStages, WorkspaceSynthesis};

    let draft = DocumentDraft {
        objective: session.objective.clone(),
        suggested_name: String::new(),
        sources: session
            .sources
            .iter()
            .map(|source| DraftSource {
                index: source.index,
                name: source.name.clone(),
                path: source.path.display().to_string(),
                reports: source.reports.clone(),
                covered_bytes: source.checkpoint.next_offset(),
                total_bytes: source.target.total_bytes(),
                encoding: None,
            })
            .collect(),
    };
    let ranges = session
        .sources
        .iter()
        .map(|source| source.ranges.clone())
        .collect::<Vec<_>>();
    let synthesis = WorkspaceSynthesis::new(draft, ranges)
        .map_err(|error| RoundError::Message(error.to_string()))?;
    // Whether the answer covers everything is the application's fact, not the model's claim.
    emit(ChatEvent::SynthesisStarted {
        partial: synthesis.partial(),
    });
    let mut completed = 0u32;
    let mut answered_by = String::new();
    let answer = synthesis
        .compose_in_stages(
            instructions,
            context,
            SynthesisStages::ANSWER,
            |messages, output| {
                if control.is_cancelled() {
                    return Err(rc_llm::LlmError::new("synthesis cancelled"));
                }
                let reply = call_once(&messages, &[], Some(output))
                    .map_err(|_| rc_llm::LlmError::new("a synthesis stage failed"))?
                    .into()
                    .reply;
                if reply.content.trim().is_empty() {
                    return Err(rc_llm::LlmError::new("the model returned no synthesis"));
                }
                if reply.wants_tools() {
                    return Err(rc_llm::LlmError::new(
                        "the model asked for tools during synthesis",
                    ));
                }
                answered_by.clone_from(&reply.model);
                completed += 1;
                emit(ChatEvent::SynthesisStage { completed });
                Ok(reply.content)
            },
        )
        .map_err(|error| RoundError::Message(error.to_string()))?;
    Ok(ChatReply {
        content: answer,
        model: answered_by,
        done_reason: Some("stop".into()),
        prompt_tokens: None,
        answer_tokens: None,
        tool_calls: Vec::new(),
        reasoning: None,
    })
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
            let outcome = pass.run(round, &instructions, control, emit, &mut call_once);
            match outcome {
                // The reading is finished: the findings become one answer, through the same metered
                // path. A pass that failed or was cancelled leaves the findings exactly as they were.
                Ok(mut reply) if !control.is_cancelled() && needs_synthesis(&pass.session) => {
                    let context = pass.context_tokens.unwrap_or(FALLBACK_CONTEXT);
                    match synthesise(
                        &pass.session,
                        &instructions,
                        context,
                        control,
                        emit,
                        &mut call_once,
                    ) {
                        Ok(answer) => {
                            emit(ChatEvent::SynthesisAnswer {
                                text: answer.content.clone(),
                                model: answer.model.clone(),
                                partial: passes_partial(&pass.session),
                            });
                            reply = answer;
                        }
                        // A consolidation that could not finish does not take the reading with it:
                        // the range reports stay the response, and the window says that the answer
                        // could not be consolidated and why. That is the honest outcome for a window
                        // too small to hold the findings — the analysis still produced them.
                        Err(_) => {
                            emit(ChatEvent::AnalysisSynthesisFailed);
                        }
                    }
                    Ok(reply)
                }
                other => other,
            }
        }
        None => run_tool_loop(round, history, control, emit, |messages, tools| {
            call_once(messages, tools, None)
        }),
    }
}
