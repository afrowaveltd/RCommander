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
use super::{ChatEvent, RangeCommit, RangeCoverage};
use crate::model::toolchat::{
    DocumentRangeError, RoundError, RoundReply, ToolRound, captured_document_format, run_tool_loop,
};
use rc_core::generation::WorkingContextSource;
use rc_core::original_text::{MAX_ANALYSIS_SOURCE_BYTES, TextRead, TextTarget};
use rc_llm::{ChatReply, Message, StreamControl, ToolSpec};
use rc_runtime::analysis_budget::{AnalysisBudget, AnalysisBudgetRequest};
use rc_runtime::analysis_sources::{SourceId, SourceSnapshot, SourceUnit};
use rc_runtime::context_budget::{
    CapacitySource, ContextBudgetFacts, ContextBudgetService, MeasurementAccuracy,
    estimate_message_tokens, estimate_messages_tokens, estimate_text_tokens,
};
use rc_runtime::document_analysis::{UnitCheckpoint, UnitText, UnitTextSpan};
use rc_runtime::original_analysis::{
    AnalysisCheckpoint, AnalysisError, RANGES_PER_PASS, SourceRef,
};
use rc_runtime::workspace_synthesis::SynthesisRequestBudget;
use rc_viewer::Document;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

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

/// How one source is read, and everything that source's own progress depends on.
///
/// The two variants are two vocabularies, not two engines: a text file is read in bounded byte
/// ranges and a document in ranges of its own units — pages of a PDF, sections of a word-processing
/// file — and each keeps the checkpoint of the schedule it belongs to. Keeping them in one enum is what stops a PDF from being offered to the byte reader,
/// which would decode its container and invite the model to reason about object syntax instead of
/// the document.
#[derive(Clone)]
pub(super) enum SourceReader {
    Bytes(AnalysisCheckpoint),
    Document(Box<DocumentSource>),
}

/// A document being read in the units its own format declares.
#[derive(Clone)]
pub(super) struct DocumentSource {
    /// Units the document declares, once it has been opened.
    ///
    /// `None` until the worker opens it: opening runs the extractor and hashes the file, which must
    /// not happen on the thread drawing the window.
    pub total: Option<u32>,
    /// The schedule for this document, which exists only once the document has been opened.
    ///
    /// The unit belongs to the document — pages of a PDF, sections of a Word file — so a schedule
    /// cannot be built before the document says which unit it is divided into. A source this build
    /// cannot read never gets one, and no surface has to invent a unit for it.
    pub checkpoint: Option<UnitCheckpoint>,
    /// The digest of the document's source, retained when the worker handle closes.
    revision: Option<Arc<str>>,
    /// The opened document, shared by every clone of this session so one turn opens it once.
    pub document: Option<Arc<Document>>,
    /// Set when the document cannot be read at all. The reason is a key in the viewer's own
    /// vocabulary: a missing extractor is a gap in the installation and an encrypted file is not.
    pub unreadable: Option<Unreadable>,
}

/// Why a document cannot take part in this analysis, in the words a surface localizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Unreadable {
    /// What happened, e.g. `viewer.document.encrypted`.
    pub key: &'static str,
    /// The missing component, when something is missing from the installation.
    pub component: Option<&'static str>,
    /// How to obtain it, when there is something to obtain.
    pub obtain: Option<&'static str>,
}

impl Unreadable {
    /// True when obtaining a missing component and trying again can change the outcome.
    ///
    /// An encrypted file or a container this build does not support stays unreadable whatever
    /// the owner installs, so those are not offered as a retry.
    pub(super) fn is_retryable(self) -> bool {
        self.component.is_some()
    }
}

pub(super) const WORKSPACE_DOCUMENT: Unreadable = Unreadable {
    key: "workspace.read_document_pending",
    component: None,
    obtain: None,
};

impl SourceReader {
    /// What this source's progress is counted in, when it is known.
    ///
    /// A text source is bytes from the moment it is captured. A document's unit belongs to the
    /// document, and is only known once it has been opened — so a document this build cannot read
    /// has no unit at all, and no surface has to invent one for it.
    fn unit(&self) -> Option<SourceUnit> {
        match self {
            SourceReader::Bytes(_) => Some(SourceUnit::Bytes),
            SourceReader::Document(document) => document
                .checkpoint
                .as_ref()
                .map(|checkpoint| checkpoint.unit()),
        }
    }
}

/// One committed finding: the model's report and the verified span it was produced from.
///
/// They are one record because they are one fact. Kept as two parallel collections — reports here,
/// spans there — they can drift, and a drift is not cosmetic: `WorkspaceSynthesis` refuses a source
/// whose reports and spans do not match, so a drifted analysis silently loses its answer.
///
/// The span is half-open and counted in the source's own unit: byte offsets of a text file, or
/// zero-based pages (`start = 0` is page 1). It is zero-based for pages because contiguity is what
/// the synthesis checks, and a schedule that starts at `1` would look like a gap.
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
    pub reader: SourceReader,
    /// Set when this source stopped contributing, so the set can say which one and why
    /// while the remaining sources keep being read.
    pub failed: Option<AnalysisError>,
    /// True once every unit of this source has a committed report.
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
        if self.failed.is_some() {
            return false;
        }
        match &self.reader {
            SourceReader::Bytes(checkpoint) => {
                self.reads == 0 || checkpoint.next_offset() < self.target.total_bytes()
            }
            SourceReader::Document(pages) => match pages.total {
                // Not opened yet is exactly "there is reading to do". A missing component is
                // still pending because the owner can supply it and retry this same request.
                None => pages.unreadable.is_none_or(Unreadable::is_retryable),
                Some(total) => {
                    self.reads == 0
                        || !pages
                            .checkpoint
                            .as_ref()
                            .is_some_and(|checkpoint| checkpoint.complete(total))
                }
            },
        }
    }

    /// What this source's progress is counted in.
    pub(super) fn unit(&self) -> Option<SourceUnit> {
        self.reader.unit()
    }

    /// The part of the next unit already read, when the document is being read in fragments.
    pub(super) fn document_fragment(&self) -> Option<UnitTextSpan> {
        match &self.reader {
            SourceReader::Document(document) => document.checkpoint.as_ref()?.fragment(),
            SourceReader::Bytes(_) => None,
        }
    }

    pub(super) fn document_revision(&self) -> Option<&str> {
        match &self.reader {
            SourceReader::Document(document) => {
                document.revision.as_deref()?.strip_prefix("sha256:")
            }
            SourceReader::Bytes(_) => None,
        }
    }

    fn document_attempt(&self) -> Option<super::workspace_checkpoint::DocumentAttempt> {
        let SourceReader::Document(document) = &self.reader else {
            return None;
        };
        Some(super::workspace_checkpoint::DocumentAttempt {
            unit: document.checkpoint.as_ref()?.unit(),
            total: document.total?,
            revision: document.revision.clone()?,
        })
    }

    /// How much of this source has a committed report, in its own unit.
    pub(super) fn covered_units(&self) -> u64 {
        match &self.reader {
            SourceReader::Bytes(checkpoint) => {
                checkpoint.next_offset().min(self.target.total_bytes())
            }
            SourceReader::Document(pages) => u64::from(
                pages
                    .checkpoint
                    .as_ref()
                    .map_or(0, |checkpoint| checkpoint.covered_units()),
            ),
        }
    }

    /// How much of this source exists, in its own unit.
    ///
    /// A document that has not been opened yet reports the pages it was last known to have, which is
    /// none: claiming a page count before the document was read would be a guess presented as a
    /// measurement.
    pub(super) fn total_units(&self) -> u64 {
        match &self.reader {
            SourceReader::Bytes(_) => self.target.total_bytes(),
            SourceReader::Document(pages) => u64::from(pages.total.unwrap_or(0)),
        }
    }

    /// Revalidate the guarded source against the evidence this pass can use.
    pub(super) fn still_current(&self, policy: &rc_core::policy::Policy, now: i64) -> bool {
        match &self.reader {
            SourceReader::Bytes(_) => self.target.validate(policy, now).is_ok(),
            SourceReader::Document(pages) => pages
                .revision
                .as_deref()
                .and_then(|revision| revision.strip_prefix("sha256:"))
                .is_some_and(|expected| {
                    self.target
                        .checkpoint_identity(policy, now, 0)
                        .is_ok_and(|(digest, _)| digest == expected)
                }),
        }
    }

    fn invalidate(&mut self, emit: &mut dyn FnMut(ChatEvent)) {
        self.clear_reader();
        self.findings.clear();
        self.completed = false;
        self.failed = Some(AnalysisError::SourceChanged);
        emit(ChatEvent::AnalysisSourceFailed {
            source: self.id,
            name: self.name.clone(),
            error: AnalysisError::SourceChanged,
        });
    }

    /// Commit one accepted report to this source's own schedule.
    ///
    /// The checkpoint validates the range it is given: a page or byte range that does not continue
    /// where coverage ended is refused here rather than stored, so the next request cannot be built
    /// on a span nothing read.
    fn commit(
        &mut self,
        commit: &AttemptCommit,
        report: &str,
        budget: &AnalysisBudget,
    ) -> Result<(), AnalysisError> {
        match (commit, &mut self.reader) {
            (AttemptCommit::Bytes { range, total }, SourceReader::Bytes(checkpoint)) => {
                checkpoint.accept(range, *total, report, budget)
            }
            (
                AttemptCommit::Pages {
                    pages,
                    range,
                    total,
                },
                SourceReader::Document(source),
            ) => match source.checkpoint.as_mut() {
                Some(checkpoint) => checkpoint.accept(range, pages, *total, report, budget),
                // Nothing commits to a document that has no schedule: there is no coverage to
                // advance, and pretending otherwise would report a progress that does not exist.
                None => Err(AnalysisError::InvalidRange),
            },
            _ => Err(AnalysisError::InvalidRange),
        }
    }

    /// The coverage this commit established, for the window's own copy of the session.
    ///
    /// It is read back from the checkpoint after the commit rather than constructed from the range,
    /// so the number the window shows is the number the reader will resume from.
    fn coverage(&self, commit: &AttemptCommit) -> RangeCoverage {
        match (&self.reader, commit) {
            (SourceReader::Bytes(checkpoint), _) => RangeCoverage::Bytes(checkpoint.clone()),
            (SourceReader::Document(source), AttemptCommit::Pages { range, total, .. }) => {
                RangeCoverage::Document {
                    checkpoint: source.checkpoint.clone(),
                    revision: source.revision.clone(),
                    first: range.first_unit,
                    last: range.last_unit,
                    total: *total,
                }
            }
            // A byte commit cannot describe a document source. Reporting no checkpoint is the only
            // answer that claims nothing.
            (SourceReader::Document(_), _) => RangeCoverage::Document {
                checkpoint: None,
                revision: None,
                first: 1,
                last: 0,
                total: 0,
            },
        }
    }

    /// True when this source is a document that cannot be read at all.
    pub(super) fn is_unreadable(&self) -> bool {
        match &self.reader {
            SourceReader::Document(pages) => pages.unreadable.is_some(),
            SourceReader::Bytes(_) => false,
        }
    }

    /// The reason this source is unreadable, when it is a document that was not opened.
    pub(super) fn unreadable_reason(&self) -> Option<Unreadable> {
        match &self.reader {
            SourceReader::Document(pages) => pages.unreadable,
            SourceReader::Bytes(_) => None,
        }
    }

    pub(super) fn mark_unreadable(&mut self, reason: Unreadable) {
        self.clear_reader();
        if let SourceReader::Document(pages) = &mut self.reader {
            pages.unreadable = Some(reason);
        }
        self.findings.clear();
        self.completed = false;
    }

    fn report_unreadable(&mut self, reason: Unreadable, emit: &mut dyn FnMut(ChatEvent)) {
        self.mark_unreadable(reason);
        emit(ChatEvent::AnalysisSourceUnreadable {
            source: self.id,
            name: self.name.clone(),
            reason,
        });
    }

    /// The byte checkpoint, when this source is read as text.
    pub(super) fn byte_checkpoint(&self) -> Option<&AnalysisCheckpoint> {
        match &self.reader {
            SourceReader::Bytes(checkpoint) => Some(checkpoint),
            SourceReader::Document(_) => None,
        }
    }

    pub(super) fn restore_byte_checkpoint(&mut self, checkpoint: AnalysisCheckpoint) {
        if let SourceReader::Bytes(current) = &mut self.reader {
            *current = checkpoint;
        }
    }

    pub(super) fn restore_document_checkpoint(
        &mut self,
        checkpoint: UnitCheckpoint,
        total: u32,
        digest: &str,
    ) {
        if let SourceReader::Document(document) = &mut self.reader {
            document.checkpoint = Some(checkpoint);
            document.total = Some(total);
            document.revision = Some(Arc::from(format!("sha256:{digest}")));
        }
    }

    /// Discard this source's own progress without emitting anything.
    ///
    /// Used by the window when the failure has already been reported: the checkpoint must go, but a
    /// second `AnalysisSourceFailed` for the same source would be a duplicate line in the transcript.
    pub(super) fn clear_reader(&mut self) {
        match &mut self.reader {
            SourceReader::Bytes(checkpoint) => checkpoint.invalidate(),
            SourceReader::Document(pages) => {
                if let Some(checkpoint) = &mut pages.checkpoint {
                    checkpoint.restart();
                }
                pages.revision = None;
                pages.document = None;
                pages.total = None;
            }
        }
    }

    /// Adopt a checkpoint the worker committed for this source.
    pub(super) fn adopt(&mut self, coverage: RangeCoverage) {
        match (coverage, &mut self.reader) {
            (RangeCoverage::Bytes(checkpoint), SourceReader::Bytes(current)) => {
                *current = checkpoint;
            }
            (
                RangeCoverage::Document {
                    checkpoint,
                    revision,
                    total,
                    ..
                },
                SourceReader::Document(pages),
            ) => {
                pages.checkpoint = checkpoint;
                pages.revision = revision;
                pages.total = Some(total);
            }
            // A worker and a session that disagree about the reader is a defect, not a state to
            // paper over: the checkpoint is dropped rather than applied to the wrong schedule.
            (_, reader) => *reader = SourceReader::Bytes(AnalysisCheckpoint::default()),
        }
    }
}

/// The reader a selected path gets: its own units for a document, byte ranges for text.
///
/// The decision is made from the file's own bytes rather than its name, and it is made once, when the
/// turn is frozen, so no later request can change how a source is read.
fn reader_for(
    target: &TextTarget,
    policy: &rc_core::policy::Policy,
    now: i64,
) -> Result<SourceReader, String> {
    if captured_document_format(target, policy, now)?.is_none() {
        return Ok(SourceReader::Bytes(AnalysisCheckpoint::default()));
    }
    Ok(SourceReader::Document(Box::new(DocumentSource {
        total: None,
        checkpoint: None,
        revision: None,
        document: None,
        unreadable: None,
    })))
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
    /// True while an unreported window must be asked about instead of spent (STAB.1a).
    ///
    /// It is cleared only by an explicit *Not now* for this task; a confirmed owner window needs no
    /// flag because it resolves to a decided source.
    pub ask_unknown_context: bool,
    /// Authorized local conversation history carried into a whole-source-first request (CHAT.3b).
    /// Empty for reviewed/remote runs, where the existing reviewed source scope applies.
    pub history: Vec<Message>,
}

impl ProgressiveSession {
    /// Bytes this turn expects to read, when every source states its own volume.
    ///
    /// The recommendation turns this into a window big enough for a range, its notes and the answer —
    /// not for the whole file, because progressive reading does not hold a file at once. A text
    /// source states its size directly. A document states the text its format extracted, once the
    /// worker has opened it; a PDF extracts pages on demand and states nothing, and an unopened
    /// document states nothing either, so a set containing one reports `None` and the recommendation
    /// rests on memory and the ceiling alone.
    pub(super) fn source_bytes(&self) -> Option<u64> {
        let mut total = 0u64;
        for source in &self.sources {
            match &source.reader {
                SourceReader::Bytes(_) => {
                    total = total.saturating_add(source.target.total_bytes());
                }
                SourceReader::Document(document) => {
                    let opened = document.document.as_ref()?;
                    total = total.saturating_add(opened.text_bytes()?);
                }
            }
        }
        Some(total)
    }
}

impl ProgressiveSession {
    pub fn new(
        snapshot: SourceSnapshot,
        objective: String,
        response_id: u64,
        remote: Option<Arc<super::remote::RemoteRun>>,
        workspace: Option<rc_core::workspace::Workspace>,
        policy: &rc_core::policy::Policy,
        now: i64,
    ) -> Result<Self, String> {
        let count = snapshot.len();
        let sources = snapshot
            .sources()
            .iter()
            .map(|frozen| {
                Ok(ProgressiveSource {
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
                    reader: reader_for(&frozen.handle, policy, now)?,
                    failed: None,
                    completed: false,
                    reads: 0,
                    findings: Vec::new(),
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Self {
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
            ask_unknown_context: true,
            history: Vec::new(),
        })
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
    /// What the application recommended for this turn, when it made a recommendation.
    ///
    /// Carried to the budget diagnostic so the reader can see the advice, the reason it was given and
    /// what was actually resolved — three different facts, which is the whole point of distinguishing
    /// them.
    pub recommendation: Option<rc_core::generation::ContextRecommendation>,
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

/// How many local candidate shrinks a single attempt may perform before admitting that
/// the mandatory prompt/instructions do not fit the approved transport budget.
const MAX_ADAPTIVE_STEPS: usize = 8;

/// Shrink the prompt budget for a candidate whose exact reviewed body exceeded the
/// approved transport limit. The returned budget is strictly smaller and always keeps
/// a small finite floor; the caller re-measures the rebuilt serialized request locally.
fn shrink_remote_prompt_budget(
    budget: &AnalysisBudget,
    body_bytes: usize,
    raw_prompt_bytes: usize,
    limit_bytes: usize,
) -> Option<AnalysisBudget> {
    let limit = limit_bytes.max(1);
    let current = budget.prompt_byte_limit().unwrap_or(limit as u64).max(1);
    // Scale from the smaller of the configured prompt limit and the raw candidate
    // text: a token-window-limited range may be far smaller than the configured
    // prompt limit, yet its JSON escaping can still exceed the wire limit. Reserving
    // a small envelope allowance and scaling by the actual body ratio converges in one
    // proportional step for multiplicative escaping; the loop and final exact check
    // handle non-monotonic text safely.
    let baseline = current.min(raw_prompt_bytes.max(1) as u64).max(1);
    let usable = limit.saturating_sub(1024).max(256) as u64;
    let scaled = baseline.saturating_mul(usable) / body_bytes.max(1) as u64;
    let next = scaled.saturating_sub(512).max(256);
    if next >= current {
        let fallback = current.saturating_sub((current / 8).max(256));
        if fallback >= current || fallback < 256 {
            return None;
        }
        return Some(budget.with_prompt_byte_limit(fallback));
    }
    Some(budget.with_prompt_byte_limit(next))
}

fn raw_prompt_bytes(messages: &[rc_llm::Message]) -> usize {
    messages
        .iter()
        .map(|message| message.content.len())
        .fold(0usize, usize::saturating_add)
}

/// Verify one built candidate's exact provider body locally before a send.
fn candidate_within_remote_limit(
    remote: &Option<std::sync::Arc<super::remote::RemoteRun>>,
    messages: &[rc_llm::Message],
    output_tokens: u64,
) -> Result<Option<usize>, ()> {
    let Some(run) = remote.as_ref() else {
        return Ok(None);
    };
    let request = rc_llm::ChatRequest::new(run.target.model.clone(), messages.to_vec())
        .max_output_tokens(output_tokens);
    let bytes =
        rc_llm::reviewed_request_bytes(run.target.connection.kind, &request).map_err(|_| ())?;
    Ok(Some(bytes))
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
        if let Some(run) = self.session.remote.as_ref() {
            // The approved reviewed body budget is the transport ceiling. The exact
            // serialized body is measured locally before every send; adaptive range
            // preparation shrinks a candidate when JSON escaping makes it exceed this,
            // so there is no need to reserve for the worst six-byte expansion upfront.
            budget.with_prompt_byte_limit(run.access.request_bytes_limit() as u64)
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

    /// The window question this analysis must ask before it spends the conservative stand-in.
    ///
    /// Only a fresh range-reading pass of ordinary original analysis asks. A synthesis pass already
    /// works within the window its ranges used, and a workspace pass has its own reviewed limits.
    /// The question is about an assumption, not a provider fact, so the panel names the stand-in and
    /// the recommendation instead of pretending a maximum is known. A reviewed remote run has no
    /// generation diagnostics (it does not probe), so `context_limit` is `None` there and the same
    /// question applies with the shared stand-in.
    pub fn unknown_context_question(
        &self,
        binding: super::GenerationBinding,
        architecture: Option<u64>,
    ) -> Option<super::ContextChoice> {
        if !self.session.ask_unknown_context
            || self.operation != AnalysisOperation::Read
            || self.session.workspace.is_some()
        {
            return None;
        }
        let fallback = match self.context_limit {
            Some((tokens, WorkingContextSource::Fallback)) => tokens,
            None => rc_runtime::original_analysis::FALLBACK_CONTEXT,
            Some(_) => return None,
        };
        Some(super::ContextChoice {
            binding,
            task: rc_core::generation::GenerationTask::Original,
            fallback: Some(fallback),
            recommendation: self
                .recommendation
                .as_ref()
                .map(|advice| advice.tokens.get())
                .filter(|tokens| *tokens != fallback),
            architecture,
            source_bytes: self
                .recommendation
                .as_ref()
                .and_then(|advice| advice.source_bytes),
        })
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
                recommendation: self.recommendation.clone(),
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
    /// The session is returned because what it accumulated — every report, with the span it covers —
    /// is the input of the consolidation that follows; the caller owns both halves of the lifecycle.
    ///
    /// One loop serves both readers. What differs between a text file and a document is how a
    /// request is prepared and committed, not how a turn is run: the retry policy, the length-stop
    /// handling, the admission checks and the cancellation path are the same facts for both, and
    /// stating them twice is how one of the two readers ends up with a weaker guarantee than the
    /// other.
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
        // A document is opened once, here, and every page range of this pass reuses it.
        self.open_documents(round, control, emit)?;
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
                let attempt = match self.prepare_attempt(
                    position,
                    round,
                    instructions,
                    control,
                    emit,
                    &budget,
                    output_tokens,
                    retries,
                    reduced_to_fit,
                ) {
                    Ok(attempt) => attempt,
                    Err(AttemptRefusal::RetryBelow(smaller)) => {
                        output_tokens = smaller;
                        reduced_to_fit = true;
                        continue;
                    }
                    Err(AttemptRefusal::SourceStopped) => break,
                    Err(AttemptRefusal::Stop) => return Err(RoundError::Reported),
                    Err(AttemptRefusal::Message(message)) => {
                        return Err(RoundError::Message(message));
                    }
                };
                let source = &self.session.sources[position];
                let name = source.name.clone();
                round
                    .admit(control)
                    .map_err(|denial| RoundError::Message(denial.message))?;
                if automatic {
                    let (recorded, durable) = std::sync::mpsc::channel();
                    emit(ChatEvent::WorkspaceRangeStarted {
                        source_index: position,
                        name: name.clone(),
                        span: attempt.commit.span(),
                        document: source.document_attempt(),
                        recorded,
                    });
                    wait_for_checkpoint(durable, control)?;
                }
                emit(ChatEvent::AnalysisRangeBudget(attempt.range_budget));
                let RoundReply { reply, metrics, .. } =
                    call_once(&attempt.messages, &[], Some(output_tokens))?.into();
                round
                    .admit(control)
                    .map_err(|denial| RoundError::Message(denial.message))?;
                let source = &mut self.session.sources[position];
                if !source.still_current(&round.policy, chrono::Utc::now().timestamp()) {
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
                        let ordinary = ordinary_ceiling.min(attempt.output_ceiling);
                        let next = if retries == 0 && ordinary > output_tokens {
                            ordinary
                        } else if extend {
                            attempt.output_ceiling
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
                            range: attempt.range_budget,
                            generated: reply.answer_tokens,
                            reasoning: metrics.reasoning_tokens,
                            visible: reply.content.chars().count(),
                            context: budget.context,
                        });
                        return Err(RoundError::Reported);
                    }
                    emit(ChatEvent::AnalysisError(AnalysisError::InvalidReport));
                    return Err(RoundError::Reported);
                }
                if reply.wants_tools()
                    || matches!(
                        reply.done_reason.as_deref(),
                        Some(
                            "content_filter" | "error" | "cancelled" | "tool_calls" | "incomplete"
                        )
                    )
                {
                    emit(ChatEvent::AnalysisError(AnalysisError::InvalidReport));
                    return Err(RoundError::Reported);
                }
                if self.session.edits
                    && let Err(error) = rc_runtime::workspace_edits::validate_report(&reply.content)
                {
                    emit(ChatEvent::AnalysisError(AnalysisError::InvalidEditReport(
                        error,
                    )));
                    return Err(RoundError::Reported);
                }
                if let Err(error) = source.commit(&attempt.commit, &reply.content, &budget) {
                    emit(ChatEvent::AnalysisError(error));
                    return Err(RoundError::Reported);
                }
                // The worker keeps the finding so a pass can consolidate what it read, and hands the
                // same record to the window so the session's copy says exactly the same thing.
                let finding = RangeFinding {
                    span: attempt.commit.span(),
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
                let coverage = source.coverage(&attempt.commit);
                let source_id = source.id;
                let source_index = source.index;
                let source_count = source.count;
                let source_name = source.name.clone();
                let path = source.path.clone();
                emit(ChatEvent::AnalysisRange {
                    source: source_id,
                    source_index,
                    source_count,
                    source_name,
                    path,
                    coverage,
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
                completed += 1;
                self.session.preferred_output_tokens = Some(output_tokens);
                // Move on whether or not this source is finished: fairness comes from
                // visiting the next source rather than continuing with this one.
                let count = self.session.sources.len();
                self.session.cursor = (position + 1) % count;
                if exhausted {
                    emit(ChatEvent::AnalysisSourceComplete { source: source_id });
                }
                break;
            }
        }
        if self
            .session
            .sources
            .iter()
            .all(|source| source.failed.is_some() || source.is_unreadable())
        {
            // A document that could not be read at all has already been reported in its own words.
            // Adding "the source changed" beside it would name a cause the extractor never gave, so
            // the extra sentence is reserved for a set that stopped because a file changed.
            if self
                .session
                .sources
                .iter()
                .any(|source| source.failed.is_some())
            {
                emit(ChatEvent::AnalysisError(AnalysisError::SourceChanged));
            } else if let Some(reason) = self
                .session
                .sources
                .iter()
                .find_map(ProgressiveSource::unreadable_reason)
            {
                // No source could be read, so there is no answer to write. Saying that explicitly
                // keeps the turn recoverable: the worker is not disconnected, the prompt and the
                // evidence are still here, and a missing component can be supplied and retried.
                emit(ChatEvent::AnalysisUnavailable(reason));
            }
            return Err(RoundError::Reported);
        }
        Ok(last_reply)
    }

    /// Open every document this pass has to read, once.
    ///
    /// The opening runs an extractor and hashes the file, so it happens on the worker thread and
    /// never on the thread drawing the window. A document that cannot be opened is reported in the
    /// viewer's own vocabulary — a missing extractor is a gap in the installation and an encrypted
    /// file is not — and stops contributing instead of failing the whole turn.
    pub(super) fn open_documents(
        &mut self,
        round: &ToolRound,
        control: &StreamControl,
        emit: &mut dyn FnMut(ChatEvent),
    ) -> Result<(), RoundError> {
        for source in &mut self.session.sources {
            let SourceReader::Document(pages) = &mut source.reader else {
                continue;
            };
            if source.failed.is_some() || pages.document.is_some() {
                continue;
            }
            // A missing component may have been supplied since the last attempt. Retrying is
            // explicit: this runs when the owner continues the paused analysis, so a file that
            // stays unreadable is not reopened behind their back.
            if !clear_retryable_unreadable(pages) {
                continue;
            }
            emit(ChatEvent::AnalysisDocumentClassified { source: source.id });
            if self.session.workspace.is_some()
                && (self.session.edits || !super::workspace_checkpoint::supported())
            {
                source.report_unreadable(WORKSPACE_DOCUMENT, emit);
                continue;
            }
            // The same policy revalidation a byte read goes through before it is allowed to look at
            // the file: a source the owner removed or a policy that changed since approval must not
            // be read because it was approved a minute ago.
            let now = chrono::Utc::now().timestamp();
            if source.target.validate(&round.policy, now).is_err() {
                source.invalidate(emit);
                continue;
            }
            round
                .admit(control)
                .map_err(|denial| RoundError::Message(denial.message))?;
            // The extractor has its own deadline; this flag makes an already-cancelled turn read
            // nothing at all rather than start an extraction it will discard.
            let cancel = AtomicBool::new(control.is_cancelled());
            let Some(format) = captured_document_format(&source.target, &round.policy, now)
                .map_err(RoundError::Message)?
            else {
                // The file stopped being a container between being frozen and being opened.
                source.invalidate(emit);
                continue;
            };
            match Document::open(source.target.path(), format, &cancel) {
                Ok(document) => {
                    let total = document.units();
                    // The unit is the document's own, decided when it is opened: a Word file is read
                    // in sections because the document says so, not because a caller assumed pages.
                    let unit = match document.unit() {
                        rc_viewer::LocationUnit::Page => SourceUnit::Pages,
                        rc_viewer::LocationUnit::Section => SourceUnit::Sections,
                        rc_viewer::LocationUnit::SheetRange => SourceUnit::SheetRanges,
                        rc_viewer::LocationUnit::Slide => SourceUnit::Slides,
                    };
                    let revision = document.source().revision.as_str();
                    // A continuation keeps its checkpoint but opens a fresh worker handle. An
                    // unchanged unit count can still describe a different revision, and a document
                    // whose unit changed is not the document that was being read.
                    let resumed = pages
                        .checkpoint
                        .as_ref()
                        .is_some_and(|checkpoint| checkpoint.unit() == unit);
                    if pages.revision.as_deref().is_some_and(|old| old != revision)
                        || pages.total.is_some_and(|old| old != total)
                        || (pages.checkpoint.is_some() && !resumed)
                    {
                        source.invalidate(emit);
                    } else {
                        pages.total = Some(total);
                        pages.revision = Some(Arc::from(revision));
                        pages.checkpoint = Some(match pages.checkpoint.take() {
                            Some(checkpoint) => checkpoint,
                            None => UnitCheckpoint::new(unit),
                        });
                        pages.document = Some(Arc::new(document));
                    }
                }
                Err(rc_viewer::DocumentError::Changed) => source.invalidate(emit),
                Err(error) => source.report_unreadable(unreadable_of(&error), emit),
            }
        }
        Ok(())
    }

    /// Assemble one request for the source at `position`.
    ///
    /// The two readers meet here and nowhere else: a byte range asks the checkpoint for the next
    /// offset, a page range asks the document for the next pages, and both end as the same
    /// [`Attempt`] so the loop around them cannot tell them apart.
    #[allow(clippy::too_many_arguments)]
    fn prepare_attempt(
        &mut self,
        position: usize,
        round: &ToolRound,
        instructions: &str,
        control: &StreamControl,
        emit: &mut dyn FnMut(ChatEvent),
        budget: &AnalysisBudget,
        output_tokens: u64,
        retries: u32,
        reduced_to_fit: bool,
    ) -> Result<Attempt, AttemptRefusal> {
        // Read before the source is borrowed mutably: the objective belongs to the session and the
        // source is a field of it.
        let objective = self.session.objective.clone();
        let history = self.session.history.clone();
        let remote = self.session.remote.clone();
        let source = &mut self.session.sources[position];
        // A name of its own: the prompt reference borrows it for the duration of the preparation,
        // and the source is borrowed mutably for the checkpoint behind it.
        let name = source.name.clone();
        let prompt_ref = SourceRef {
            index: source.index,
            count: source.count,
            name: &name,
        };
        let target = source.target.clone();
        let total_bytes = target.total_bytes();
        match &mut source.reader {
            SourceReader::Bytes(checkpoint) => {
                // CHAT.3b: whole-source-first for any source size that fits the real target
                // window together with its mandatory history and reserves. Small sources are no
                // longer forced through the progressive range schedule; a source that does not
                // fit falls through to adaptive ranges below.
                if checkpoint.next_offset() == 0
                    && source.findings.is_empty()
                    && total_bytes <= MAX_ANALYSIS_SOURCE_BYTES as u64
                    && let Ok(whole) =
                        round.read_original_source(&target, self.connection.as_deref(), control)
                    && whole.eof
                    && !whole.truncated
                    && whole.total_bytes == total_bytes
                    && whole.start_offset == 0
                    && whole.next_offset == total_bytes
                {
                    let request = rc_runtime::original_analysis::whole_source_request(
                        prompt_ref,
                        instructions,
                        &objective,
                        total_bytes,
                        budget,
                        output_tokens,
                        &history,
                        &whole,
                    );
                    let messages = request.messages().to_vec();
                    let input_tokens = estimate_messages_tokens(&messages);
                    let history_tokens = estimate_messages_tokens(&history);
                    let instructions_tokens =
                        messages.first().map(estimate_message_tokens).unwrap_or(0);
                    let document_tokens = estimate_text_tokens(&whole.text);
                    let active_turn_tokens = input_tokens
                        .saturating_sub(
                            instructions_tokens
                                .saturating_add(history_tokens)
                                .saturating_add(document_tokens),
                        )
                        .max(4);
                    let remote_transport = self.session.remote.as_ref();
                    let exact_body_bytes = remote_transport.and_then(|run| {
                        let request =
                            rc_llm::ChatRequest::new(run.target.model.clone(), messages.clone())
                                .max_output_tokens(output_tokens);
                        rc_llm::reviewed_request_bytes(run.target.connection.kind, &request).ok()
                    });
                    if remote_transport.is_some() && exact_body_bytes.is_none() {
                        // A reviewed body that cannot be serialized with a known provider
                        // envelope cannot be measured honestly; fall through to the range
                        // path, which handles the provider error.
                    } else {
                        let facts = ContextBudgetFacts {
                            max_context_tokens: Some(budget.context),
                            capacity_source: if self.context_limit.is_some() {
                                CapacitySource::ModelCatalogue
                            } else {
                                CapacitySource::ConservativeFallback
                            },
                            accuracy: MeasurementAccuracy::Estimated,
                            instructions_tokens,
                            history_tokens,
                            document_tokens,
                            active_turn_tokens,
                            output_reserve_tokens: output_tokens,
                            reasoning_reserve_tokens: budget.reasoning_reserve,
                            reasoning_inside_output_budget: true,
                            transport_limit_bytes: remote_transport
                                .map(|run| run.access.request_bytes_limit()),
                            request_bytes: if remote_transport.is_some() {
                                exact_body_bytes
                            } else {
                                None
                            },
                            ..ContextBudgetFacts::default()
                        };
                        let measured = ContextBudgetService::measure(&facts);
                        if measured.whole_request_fits() {
                            let range_budget = request.range_budget();
                            return Ok(Attempt {
                                messages: request.into_messages(),
                                range_budget,
                                output_ceiling: budget.output_cap,
                                commit: AttemptCommit::Bytes {
                                    range: whole,
                                    total: total_bytes,
                                },
                            });
                        }
                    }
                }
                let mut adaptive_budget = *budget;
                let mut adaptive_steps = 0usize;
                loop {
                    let budget = &adaptive_budget;
                    let input = match checkpoint.prepare_measured(
                        prompt_ref,
                        instructions,
                        &objective,
                        total_bytes,
                        budget,
                        output_tokens,
                    ) {
                        Ok(input) => input,
                        Err((error, refusal)) => {
                            emit(ChatEvent::AnalysisRangeRefused(refusal));
                            // A window too small for the instructions is a refusal, never an
                            // over-budget request. Try the smallest output reserve that still
                            // has room before giving up.
                            if error == AnalysisError::InputTransportLimit
                                || reduced_to_fit
                                || retries != 0
                            {
                                return Err(AttemptRefusal::report(emit, error));
                            }
                            let smaller = output_tokens.min(384).max(self.minimum_output_tokens);
                            if smaller >= output_tokens {
                                return Err(AttemptRefusal::report(emit, error));
                            }
                            return Err(AttemptRefusal::RetryBelow(smaller));
                        }
                    };
                    let range = match round.read_original_range(
                        &target,
                        checkpoint.next_offset(),
                        input.maximum_bytes,
                        budget.range_bytes,
                        self.connection.as_deref(),
                        control,
                    ) {
                        Ok(range) => range,
                        Err(_)
                            if target
                                .validate(&round.policy, chrono::Utc::now().timestamp())
                                .is_err() =>
                        {
                            source.invalidate(emit);
                            if let Some(run) = &self.session.remote
                                && run.workspace_versions.is_some()
                            {
                                run.access.revoke();
                                return Err(AttemptRefusal::Stop);
                            }
                            return Err(AttemptRefusal::SourceStopped);
                        }
                        Err(error) => return Err(AttemptRefusal::Message(error)),
                    };
                    if let Some(run) = &self.session.remote
                        && run.workspace_versions.is_some()
                    {
                        let version = run
                            .workspace_versions
                            .as_ref()
                            .and_then(|versions| versions.get(position));
                        if !version.is_some_and(|version| {
                            target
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
                            return Err(AttemptRefusal::Stop);
                        }
                    }
                    // The ceiling a retry may grow to, bounded by what this turn may spend at all.
                    let output_ceiling = input.output_ceiling.min(budget.output_cap);
                    let request = input.with_range(&range);
                    let range_budget = request.range_budget();
                    let messages = request.into_messages();
                    if let Some(run) = self.session.remote.as_ref() {
                        match candidate_within_remote_limit(
                            &self.session.remote,
                            &messages,
                            output_tokens,
                        ) {
                            Ok(Some(body)) if body > run.access.request_bytes_limit() => {
                                if adaptive_steps >= MAX_ADAPTIVE_STEPS {
                                    return Err(AttemptRefusal::report(
                                        emit,
                                        AnalysisError::InputTransportLimit,
                                    ));
                                }
                                let Some(next) = shrink_remote_prompt_budget(
                                    budget,
                                    body,
                                    raw_prompt_bytes(&messages),
                                    run.access.request_bytes_limit(),
                                ) else {
                                    return Err(AttemptRefusal::report(
                                        emit,
                                        AnalysisError::InputTransportLimit,
                                    ));
                                };
                                adaptive_budget = next;
                                adaptive_steps += 1;
                                continue;
                            }
                            Ok(_) => {}
                            Err(()) => {
                                return Err(AttemptRefusal::report(
                                    emit,
                                    AnalysisError::InputTransportLimit,
                                ));
                            }
                        }
                    }
                    return Ok(Attempt {
                        messages,
                        range_budget,
                        // The ceiling a retry may grow to; never the one already refused.
                        output_ceiling,
                        commit: AttemptCommit::Bytes {
                            range,
                            total: total_bytes,
                        },
                    });
                }
            }
            SourceReader::Document(pages) => {
                let revision_identity = pages.revision.clone();
                let (Some(document), Some(total), Some(checkpoint)) = (
                    pages.document.clone(),
                    pages.total,
                    pages.checkpoint.as_ref(),
                ) else {
                    // Not opened, opened and refused, or never readable: either way there is
                    // nothing to read.
                    return Err(AttemptRefusal::SourceStopped);
                };
                // CHAT.3b / P1.2: whole-document-first when the extracted content actually fits
                // the measured target window, mandatory history and output reserve. The small fixed
                // page-range band is not a reason to split a short document across many requests.
                if checkpoint.is_fresh()
                    && total > 0
                    && let Ok(whole) = round.read_document_whole(
                        &document,
                        &target.path().to_string_lossy(),
                        self.connection.as_deref(),
                        control,
                    )
                    && whole.total == total
                    && !whole.truncated
                    && whole.units.len() == total as usize
                    && whole.revision == document.source().revision
                {
                    let unit = match whole.unit {
                        rc_viewer::LocationUnit::Page => {
                            rc_runtime::analysis_sources::SourceUnit::Pages
                        }
                        rc_viewer::LocationUnit::Section => {
                            rc_runtime::analysis_sources::SourceUnit::Sections
                        }
                        rc_viewer::LocationUnit::SheetRange => {
                            rc_runtime::analysis_sources::SourceUnit::SheetRanges
                        }
                        rc_viewer::LocationUnit::Slide => {
                            rc_runtime::analysis_sources::SourceUnit::Slides
                        }
                    };
                    let unit_texts: Vec<UnitText> = whole
                        .units
                        .iter()
                        .map(|unit| match &unit.name {
                            Some(name) => {
                                UnitText::named(unit.number, name.clone(), unit.text.clone())
                            }
                            None => UnitText::new(unit.number, unit.text.clone()),
                        })
                        .collect();
                    let request = rc_runtime::document_analysis::whole_document_request(
                        prompt_ref,
                        instructions,
                        &objective,
                        unit,
                        total,
                        budget,
                        output_tokens,
                        &history,
                        &unit_texts,
                    );
                    let messages = request.messages().to_vec();
                    let input_tokens = estimate_messages_tokens(&messages);
                    let history_tokens = estimate_messages_tokens(&history);
                    let instructions_tokens =
                        messages.first().map(estimate_message_tokens).unwrap_or(0);
                    let document_tokens = unit_texts
                        .iter()
                        .map(|unit| estimate_text_tokens(&unit.text))
                        .fold(0u64, u64::saturating_add);
                    let active_turn_tokens = input_tokens
                        .saturating_sub(
                            instructions_tokens
                                .saturating_add(history_tokens)
                                .saturating_add(document_tokens),
                        )
                        .max(4);
                    let exact_body_bytes = remote.as_ref().and_then(|run| {
                        let request =
                            rc_llm::ChatRequest::new(run.target.model.clone(), messages.clone())
                                .max_output_tokens(output_tokens);
                        rc_llm::reviewed_request_bytes(run.target.connection.kind, &request).ok()
                    });
                    if remote.is_some() && exact_body_bytes.is_none() {
                        // Fall through to the range schedule, which handles provider errors.
                    } else {
                        let facts = ContextBudgetFacts {
                            max_context_tokens: Some(budget.context),
                            capacity_source: if self.context_limit.is_some() {
                                CapacitySource::ModelCatalogue
                            } else {
                                CapacitySource::ConservativeFallback
                            },
                            accuracy: MeasurementAccuracy::Estimated,
                            instructions_tokens,
                            history_tokens,
                            document_tokens,
                            active_turn_tokens,
                            output_reserve_tokens: output_tokens,
                            reasoning_reserve_tokens: budget.reasoning_reserve,
                            reasoning_inside_output_budget: true,
                            transport_limit_bytes: remote
                                .as_ref()
                                .map(|run| run.access.request_bytes_limit()),
                            request_bytes: if remote.is_some() {
                                exact_body_bytes
                            } else {
                                None
                            },
                            ..ContextBudgetFacts::default()
                        };
                        if ContextBudgetService::measure(&facts).whole_request_fits() {
                            let range = request.range();
                            let range_budget = request.range_budget();
                            return Ok(Attempt {
                                messages,
                                range_budget,
                                output_ceiling: budget.output_cap,
                                commit: AttemptCommit::Pages {
                                    pages: unit_texts,
                                    range,
                                    total,
                                },
                            });
                        }
                    }
                }
                let mut adaptive_budget = *budget;
                let mut adaptive_steps = 0usize;
                loop {
                    let budget = &adaptive_budget;
                    // The cursor the previous fragment committed, before this request replaces it.
                    let pending = checkpoint.fragment();
                    let input = match checkpoint.prepare(
                        prompt_ref,
                        instructions,
                        &objective,
                        total,
                        budget,
                        output_tokens,
                    ) {
                        Ok(input) => input,
                        Err((error, refusal)) => {
                            emit(ChatEvent::AnalysisRangeRefused(refusal));
                            if error == AnalysisError::InputTransportLimit
                                || reduced_to_fit
                                || retries != 0
                            {
                                return Err(AttemptRefusal::report(emit, error));
                            }
                            let smaller = output_tokens.min(384).max(self.minimum_output_tokens);
                            if smaller >= output_tokens {
                                return Err(AttemptRefusal::report(emit, error));
                            }
                            return Err(AttemptRefusal::RetryBelow(smaller));
                        }
                    };
                    let first = input.first_unit();
                    if first > total {
                        return Err(AttemptRefusal::report(emit, AnalysisError::InvalidRange));
                    }
                    // One unit of slack over the room: a unit that does not fit is still returned, so
                    // the refusal that names its size comes from the schedule and not from the reader.
                    // A unit larger than the slack itself is refused by the reader, which names the unit
                    // and the bound.
                    let max_bytes = input.available_for_units().saturating_add(PAGE_SLACK_BYTES);
                    if target
                        .validate(&round.policy, chrono::Utc::now().timestamp())
                        .is_err()
                    {
                        source.invalidate(emit);
                        return Err(AttemptRefusal::SourceStopped);
                    }
                    let read = round.read_document_range(
                        &document,
                        &target.path().to_string_lossy(),
                        first,
                        first.saturating_add(PAGES_PER_REQUEST - 1).min(total),
                        max_bytes,
                        self.connection.as_deref(),
                        control,
                    );
                    // Poppler reads through the original path. Compare the pinned file's digest
                    // after the extraction and before any of the extracted text can reach inference.
                    let current = !matches!(read, Err(DocumentRangeError::Changed))
                        && revision_identity
                            .as_deref()
                            .and_then(|revision| revision.strip_prefix("sha256:"))
                            .is_some_and(|expected| {
                                target
                                    .checkpoint_identity(
                                        &round.policy,
                                        chrono::Utc::now().timestamp(),
                                        0,
                                    )
                                    .is_ok_and(|(digest, _)| digest == expected)
                            });
                    let read = match read {
                        Ok(read) if current => read,
                        Err(DocumentRangeError::Message(message)) if current => {
                            return Err(AttemptRefusal::Message(message));
                        }
                        _ => {
                            source.invalidate(emit);
                            return Err(AttemptRefusal::SourceStopped);
                        }
                    };
                    if read.units.is_empty() {
                        return Err(AttemptRefusal::report(emit, AnalysisError::InvalidRange));
                    }
                    let room = input.available_for_units();
                    let cursor = pending.map_or(0, |span| span.end);
                    let mut chosen = Vec::new();
                    let mut used = 0usize;
                    let mut first_span = None;
                    for (position, unit) in read.units.into_iter().enumerate() {
                        let bytes = unit.bytes();
                        // A section carries the heading it was found under, so the request labels it the
                        // way the owner's document does; a page has only its number.
                        let named = |text: String| match unit.name {
                            Some(name) => UnitText::named(unit.number, name, text),
                            None => UnitText::new(unit.number, text),
                        };
                        if position == 0 {
                            if let Some(pending) = pending
                                && pending.total != bytes
                            {
                                // The extractor no longer produces the text the cursor was measured
                                // against, although the source revision is unchanged. Continuing would
                                // attribute the rest of the unit to offsets that moved.
                                source.invalidate(emit);
                                return Err(AttemptRefusal::SourceStopped);
                            }
                            if cursor == 0 && bytes <= room {
                                used += bytes;
                                chosen.push(named(unit.text));
                                continue;
                            }
                            let available = room.saturating_sub(used);
                            let Some(span) = UnitTextSpan::bounded(&unit.text, cursor, available)
                            else {
                                // The room is smaller than one addressable character of this unit.
                                return Err(AttemptRefusal::report(
                                    emit,
                                    AnalysisError::ContextTooSmall,
                                ));
                            };
                            chosen.push(named(unit.text[span.start..span.end].to_owned()));
                            used += span.end - span.start;
                            first_span = Some(span);
                            if span.end < span.total {
                                // The rest of this unit is the next request's first business.
                                break;
                            }
                            continue;
                        }
                        if used + bytes > room {
                            break;
                        }
                        used += bytes;
                        chosen.push(named(unit.text));
                    }
                    let request = match first_span {
                        Some(span) => input.with_fragment(&chosen, span),
                        None => input.with_units(&chosen),
                    };
                    let request = match request {
                        Ok(request) => request,
                        Err((error, refusal)) => {
                            emit(ChatEvent::AnalysisRangeRefused(refusal));
                            return Err(AttemptRefusal::report(emit, error));
                        }
                    };
                    let range = request.range();
                    let range_budget = request.range_budget();
                    let messages = request.messages().to_vec();
                    if let Some(run) = remote.as_ref() {
                        match candidate_within_remote_limit(&remote, &messages, output_tokens) {
                            Ok(Some(body)) if body > run.access.request_bytes_limit() => {
                                if adaptive_steps >= MAX_ADAPTIVE_STEPS {
                                    return Err(AttemptRefusal::report(
                                        emit,
                                        AnalysisError::InputTransportLimit,
                                    ));
                                }
                                let Some(next) = shrink_remote_prompt_budget(
                                    budget,
                                    body,
                                    raw_prompt_bytes(&messages),
                                    run.access.request_bytes_limit(),
                                ) else {
                                    return Err(AttemptRefusal::report(
                                        emit,
                                        AnalysisError::InputTransportLimit,
                                    ));
                                };
                                adaptive_budget = next;
                                adaptive_steps += 1;
                                continue;
                            }
                            Ok(_) => {}
                            Err(()) => {
                                return Err(AttemptRefusal::report(
                                    emit,
                                    AnalysisError::InputTransportLimit,
                                ));
                            }
                        }
                    }
                    return Ok(Attempt {
                        messages,
                        range_budget,
                        output_ceiling: budget.output_cap,
                        commit: AttemptCommit::Pages {
                            pages: chosen,
                            range,
                            total,
                        },
                    });
                }
            }
        }
    }

    /// Re-read what every checkpoint covers and refuse to continue if a file changed.
    ///
    /// A stale checkpoint is discarded entirely, because its carried summary and its reports
    /// describe bytes that are no longer there. `Coverage` is reported so a caller can say how much
    /// was actually compared: a very large prefix is checked by window, and claiming otherwise
    /// would be false.
    ///
    /// A page checkpoint uses the full digest of its PDF, since metadata can survive a rewrite
    /// and a page number cannot establish the identity of the source.
    fn verify_checkpoints(
        &mut self,
        round: &ToolRound,
        control: &StreamControl,
        emit: &mut dyn FnMut(ChatEvent),
    ) -> Result<(), RoundError> {
        let resume_fingerprints = self.session.resume_fingerprints.take();
        for (index, source) in self.session.sources.iter_mut().enumerate() {
            let expected = resume_fingerprints.as_ref().map(|digests| &digests[index]);
            let checkpoint = match &source.reader {
                SourceReader::Bytes(checkpoint) => Some(checkpoint),
                SourceReader::Document(_) => None,
            };
            let Some(checkpoint) = checkpoint else {
                if source.failed.is_none() && (expected.is_some() || !source.findings.is_empty()) {
                    round
                        .admit(control)
                        .map_err(|denial| RoundError::Message(denial.message))?;
                    let now = chrono::Utc::now().timestamp();
                    let current = match expected {
                        Some(expected) => {
                            source
                                .document_revision()
                                .is_none_or(|revision| revision == expected)
                                && source
                                    .target
                                    .checkpoint_identity(&round.policy, now, 0)
                                    .is_ok_and(|(digest, _)| &digest == expected)
                        }
                        None => source.still_current(&round.policy, now),
                    };
                    if !current {
                        source.invalidate(emit);
                        if let Some(run) = &self.session.remote
                            && run.workspace_versions.is_some()
                        {
                            run.access.revoke();
                            return Err(RoundError::Reported);
                        }
                    }
                }
                continue;
            };
            if source.failed.is_some()
                || (expected.is_none() && !checkpoint.has_coverage() && source.findings.is_empty())
            {
                continue;
            }
            round
                .admit(control)
                .map_err(|denial| RoundError::Message(denial.message))?;
            let now = chrono::Utc::now().timestamp();
            if let Some(expected) = expected {
                let delivered = checkpoint.next_offset();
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
            let fingerprint = checkpoint.fingerprint();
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

/// One prepared request, before it is sent.
struct Attempt {
    messages: Vec<Message>,
    range_budget: rc_runtime::original_analysis::AnalysisRangeBudget,
    /// The largest reserve this request could grow to on a retry.
    output_ceiling: u64,
    commit: AttemptCommit,
}

/// What a committed request covered, so it can be committed to the right checkpoint.
enum AttemptCommit {
    Bytes {
        range: TextRead,
        total: u64,
    },
    Pages {
        pages: Vec<UnitText>,
        range: rc_runtime::document_analysis::UnitRange,
        total: u32,
    },
}

impl AttemptCommit {
    /// The verified span this attempt covers, in its source's own unit.
    ///
    /// A page span is zero-based and half-open so that contiguity — which is what the synthesis
    /// checks — is the same arithmetic for both readers: page 1 is `0..1`.
    fn span(&self) -> rc_runtime::workspace_synthesis::RangeSpan {
        match self {
            AttemptCommit::Bytes { range, .. } => rc_runtime::workspace_synthesis::RangeSpan {
                start: range.start_offset,
                end: range.next_offset,
            },
            AttemptCommit::Pages { range, .. } => {
                let start = u64::from(range.first_unit.saturating_sub(1));
                // A partial fragment covers no whole unit, so its span begins and ends where the
                // confirmed coverage already is. Only a fragment that reached the end of its unit
                // advances the span, exactly as the checkpoint advances.
                let end = match range.first_span {
                    Some(span) if span.end < span.total => start,
                    _ => u64::from(range.last_unit),
                };
                rc_runtime::workspace_synthesis::RangeSpan { start, end }
            }
        }
    }
}

/// Why one attempt did not become a request.
enum AttemptRefusal {
    /// The same source may be tried again with this smaller output allowance; the refusal was
    /// already reported with its measurements.
    RetryBelow(u64),
    /// The source stopped contributing. The rest of the set keeps being read.
    SourceStopped,
    /// The turn is over; the reason has already been emitted.
    Stop,
    /// A transport or broker failure, which the round reports as its own message.
    Message(String),
}

impl AttemptRefusal {
    /// Report a typed refusal and end the turn: the numbers were already shown beside it.
    fn report(emit: &mut dyn FnMut(ChatEvent), error: AnalysisError) -> Self {
        emit(ChatEvent::AnalysisError(error));
        AttemptRefusal::Stop
    }
}

/// Most pages one request may ask the reader for.
///
/// The room decides how many actually fit; this bounds the work a request can cause when the pages
/// are small. Extraction costs one program run per page, so asking for a hundred pages to use four
/// is a cost the owner pays in wall time for nothing.
const PAGES_PER_REQUEST: u32 = 16;

/// Extra text a page read may carry beyond the request's room.
///
/// It buys the measurement rather than the text: a page that overflows the room is still extracted,
/// so the refusal that follows can name the page's size instead of the reader's payload bound. One
/// page of slack, not a second budget: anything larger would extract pages this request cannot use.
const PAGE_SLACK_BYTES: usize = 16 * 1024;

/// Clear a pause a supplied component could repair, and say whether opening may proceed.
///
/// A damaged, encrypted or unsupported file stays unreadable whatever is installed, so it is not
/// reopened; only a missing component is worth another attempt.
pub(super) fn clear_retryable_unreadable(pages: &mut DocumentSource) -> bool {
    match pages.unreadable {
        Some(reason) if !reason.is_retryable() => false,
        Some(_) => {
            pages.unreadable = None;
            pages.total = None;
            pages.revision = None;
            true
        }
        None => true,
    }
}

/// The reader's own vocabulary for a document it could not open.
fn unreadable_of(error: &rc_viewer::DocumentError) -> Unreadable {
    match rc_viewer::CapabilityGap::of(error) {
        Some(gap) => Unreadable {
            key: error.key(),
            component: Some(gap.component.key()),
            obtain: Some(gap.component.obtain()),
        },
        None => Unreadable {
            key: error.key(),
            component: None,
            obtain: None,
        },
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
            let mut evidence_changed = false;
            let reading = pass.run(
                round,
                &instructions,
                control,
                &mut |event| {
                    evidence_changed |= matches!(event, ChatEvent::AnalysisSourceFailed { .. });
                    emit(event);
                },
                &mut call_once,
            )?;
            if evidence_changed {
                pass.session.synthesis_partial = None;
            }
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
