//! The conversation-owned source set for multi-file original analysis (#57).
//!
//! Three distinct things exist here, and keeping them apart is the whole point:
//!
//! 1. **The live panel selection.** What the owner has marked, or where the cursor
//!    is. It changes constantly, grants nothing, and is never read by this module.
//! 2. **The conversation source set** ([`AnalysisSourceSet`]). Ordered, deduplicated,
//!    explicitly approved, and owned by the conversation rather than by a panel. A
//!    source in it holds a guarded [`TextTarget`] handle and its own coverage
//!    checkpoint.
//! 3. **A per-request snapshot.** What one turn is allowed to read. The caller takes
//!    it once, at an explicit action, and the running turn keeps that snapshot even
//!    if the owner moves the cursor or changes marks.
//!
//! Every source carries its own identity, encoding, byte coverage, content
//! fingerprint and checkpoint, so a set never has to pretend that one file's progress
//! describes another's. Coverage is reported per source and in aggregate, and the
//! aggregate claims completeness only when *every* source has committed every byte —
//! a pending, denied, changed, unsupported or partially read source always makes the
//! answer partial, and says which one.
//!
//! Removing or replacing a source releases its handle and drops its checkpoint, so
//! its bytes and the reports derived from them cannot reach a later request unless the
//! owner deliberately adds the path again. A path the owner dismissed is remembered as
//! dismissed: the same selection will not re-appear as a new source on its own.

use crate::original_analysis::AnalysisCheckpoint;
use rc_core::original_text::TextTarget;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The unit a source's coverage is counted in.
///
/// A text file is read in bytes and a paginated document in pages, and the two are not
/// interchangeable: `covered = 4, total = 10` means four of ten pages *or* four of ten bytes, and a
/// sentence that says "4 of 10 bytes" about a document is wrong in the way that matters — it tells
/// the owner the reader stopped almost immediately when it read four whole pages. The unit travels
/// with the numbers so no surface has to guess it from the reader that produced them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceUnit {
    #[default]
    Bytes,
    Pages,
    /// Heading-delimited sections of a word-processing document (DOCX, ODT).
    Sections,
    /// A rectangle of rows of one sheet of a workbook (XLSX, ODS).
    SheetRanges,
    /// One slide of a presentation (PPTX, ODP).
    Slides,
}

impl SourceUnit {
    /// The noun this unit's counts are measured in, plural.
    pub fn noun(self) -> &'static str {
        match self {
            SourceUnit::Bytes => "bytes",
            SourceUnit::Pages => "pages",
            SourceUnit::Sections => "sections",
            SourceUnit::SheetRanges => "sheet ranges",
            SourceUnit::Slides => "slides",
        }
    }

    /// The same noun for one unit, as it appears beside a number.
    pub fn one(self) -> &'static str {
        match self {
            SourceUnit::Bytes => "byte",
            SourceUnit::Pages => "page",
            SourceUnit::Sections => "section",
            SourceUnit::SheetRanges => "sheet range",
            SourceUnit::Slides => "slide",
        }
    }

    /// The singular noun as the first word of a sentence ("Page boundaries are real").
    pub fn one_at_start_of_sentence(self) -> &'static str {
        match self {
            SourceUnit::Bytes => "Byte",
            SourceUnit::Pages => "Page",
            SourceUnit::Sections => "Section",
            SourceUnit::SheetRanges => "Sheet range",
            SourceUnit::Slides => "Slide",
        }
    }

    /// The plural noun as the first word of a sentence.
    pub fn noun_at_start_of_sentence(self) -> &'static str {
        match self {
            SourceUnit::Bytes => "Bytes",
            SourceUnit::Pages => "Pages",
            SourceUnit::Sections => "Sections",
            SourceUnit::SheetRanges => "Sheet ranges",
            SourceUnit::Slides => "Slides",
        }
    }

    /// The noun used where the source itself is described rather than its progress.
    pub fn original(self) -> &'static str {
        match self {
            SourceUnit::Bytes => "original bytes",
            SourceUnit::Pages => "pages",
            SourceUnit::Sections => "sections",
            SourceUnit::SheetRanges => "sheet ranges",
            SourceUnit::Slides => "slides",
        }
    }

    /// How an empty unit of this kind is said in words.
    ///
    /// The note matters more than it looks: an empty label is what a model fills in with an
    /// assumption, and "this page has no text layer" is a different fact from "this section is
    /// empty" — only one of them is about a scan.
    pub fn textless_note(self) -> &'static str {
        match self {
            SourceUnit::Bytes => "(no text in this byte range)",
            SourceUnit::Pages => "(no text layer on this page)",
            SourceUnit::Sections => "(no text in this section)",
            SourceUnit::SheetRanges => "(no text in this sheet range)",
            SourceUnit::Slides => "(no text on this slide)",
        }
    }
}

/// Coverage of one document source, in that document's own unit.
///
/// A document's units are not derived from bytes and never converted to them: the document declares
/// how many pages, sections or slides it has, and the reader commits one contiguous range at a time.
/// A source that has no text layer still has its units, which is why this is progress rather than an
/// estimate. [`SourceUnit`] decides which noun these two numbers are counted in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitCoverage {
    /// What this document is divided into.
    pub unit: SourceUnit,
    /// Units with a committed report.
    pub covered: u32,
    /// Units the document declares.
    pub total: u32,
}

/// How many sources one conversation may hold at once.
pub const MAX_SOURCES: usize = 16;
/// The aggregate original bytes one conversation may hold at once.
pub const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Stable identity of one source inside one conversation.
///
/// It is deliberately an opaque counter, not the path: a source that is removed and
/// added again is a different source, and a report written for the earlier one must
/// not attach itself to the later one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceId(pub u64);

/// Why a source cannot be used. The UI turns each into an actionable sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceProblem {
    /// The policy broker refused read access.
    Denied,
    /// The original no longer matches the bytes that were pinned.
    Changed,
    /// The original disappeared.
    Missing,
    /// The file is not something this reader may analyse as text.
    Unsupported,
    /// The conversation's aggregate limits left no room for this source.
    LimitReached,
}

/// Where one source stands in this conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceState {
    /// Captured and authorized; no original byte has a committed report yet.
    Pending,
    /// Being analysed. `covered` of the source's bytes have committed reports.
    Reading,
    /// Every original byte of this source has a committed report.
    Complete,
    /// Stopped or budget-limited before the end. The bytes that were read stay valid.
    Partial,
    /// Unusable for the stated reason.
    Unavailable(SourceProblem),
}

impl SourceState {
    /// True when this source contributes findings, in whole or in part.
    pub fn is_readable(self) -> bool {
        matches!(
            self,
            SourceState::Reading | SourceState::Complete | SourceState::Partial
        )
    }

    /// True when the whole original has been analysed.
    pub fn is_complete(self) -> bool {
        self == SourceState::Complete
    }
}

#[derive(Clone, Copy)]
enum SourceKind {
    Bytes,
    Document(Option<UnitCoverage>),
}

/// One approved source: the guarded handle plus everything known about its coverage.
pub struct AnalysisSource {
    id: SourceId,
    /// The path as the owner selected it, for display.
    path: PathBuf,
    /// The resolved identity, used for de-duplication.
    canonical: PathBuf,
    /// The pinned, policy-checked reader. `None` once the handle is released.
    target: Option<Arc<TextTarget>>,
    /// Byte coverage of a text source. A document's progress is [`Self::pages`] instead; its byte
    /// checkpoint stays empty because no byte of its container was ever read as text.
    checkpoint: AnalysisCheckpoint,
    /// Document identity is known before extraction has measured its layout.
    kind: SourceKind,
    state: SourceState,
    total_bytes: u64,
}

impl std::fmt::Debug for AnalysisSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnalysisSource")
            .field("id", &self.id)
            .field("path", &self.path)
            .field("state", &self.state)
            .field("total_bytes", &self.total_bytes)
            .field("covered_bytes", &self.covered_bytes())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for AnalysisSourceSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnalysisSourceSet")
            .field("sources", &self.sources)
            .field("limits", &self.limits)
            .field("acknowledged", &self.acknowledged)
            .field("dismissed", &self.dismissed)
            .finish_non_exhaustive()
    }
}

impl AnalysisSource {
    pub fn id(&self) -> SourceId {
        self.id
    }

    /// The owner-facing name: the selected path, not the resolved one.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The resolved identity used for de-duplication and disclosure.
    pub fn canonical(&self) -> &Path {
        &self.canonical
    }

    pub fn state(&self) -> SourceState {
        self.state
    }

    /// The encoding this source is being read with, once it has been sniffed.
    pub fn encoding(&self) -> Option<&'static str> {
        self.target.as_ref()?.detected_encoding()
    }

    /// Original bytes, not decoded characters.
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Original bytes with a committed report. This is coverage, not a guess.
    ///
    /// Zero for a document source: its container was never read as text, so claiming byte coverage
    /// for it would be a number nobody measured.
    pub fn covered_bytes(&self) -> u64 {
        match self.kind {
            SourceKind::Bytes => self.checkpoint.next_offset().min(self.total_bytes),
            SourceKind::Document(_) => 0,
        }
    }

    /// What this source's progress is counted in.
    pub fn unit(&self) -> SourceUnit {
        self.document_coverage()
            .map_or(SourceUnit::Bytes, |coverage| coverage.unit)
    }

    /// The document's own coverage, when this source is a document.
    pub fn document_coverage(&self) -> Option<UnitCoverage> {
        match self.kind {
            SourceKind::Bytes => None,
            SourceKind::Document(coverage) => coverage,
        }
    }

    /// How much of this source is covered, in its own unit.
    pub fn covered_units(&self) -> u64 {
        match self.kind {
            SourceKind::Bytes => self.covered_bytes(),
            SourceKind::Document(coverage) => coverage.map_or(0, |units| u64::from(units.covered)),
        }
    }

    /// How much of this source exists, in its own unit.
    pub fn total_units(&self) -> u64 {
        match self.kind {
            SourceKind::Bytes => self.total_bytes,
            SourceKind::Document(coverage) => coverage.map_or(0, |units| u64::from(units.total)),
        }
    }

    pub fn checkpoint(&self) -> &AnalysisCheckpoint {
        &self.checkpoint
    }

    fn checkpoint_mut(&mut self) -> &mut AnalysisCheckpoint {
        &mut self.checkpoint
    }

    /// The guarded reader, or `None` when this source can no longer be read.
    pub fn target(&self) -> Option<&TextTarget> {
        self.target.as_deref()
    }

    /// A shareable handle for a request that must keep reading this source after the
    /// set changes. Releasing the source here does not interrupt such a request: a turn
    /// that already started keeps its own snapshot, which is what stops a selection
    /// change from altering work in flight.
    pub fn handle(&self) -> Option<Arc<TextTarget>> {
        self.target.clone()
    }

    /// Release the pinned handle and forget the coverage. The source keeps its place
    /// in the list so the owner can see that it was dropped and why.
    fn release(&mut self, state: SourceState) {
        self.target = None;
        self.checkpoint.invalidate();
        if matches!(self.kind, SourceKind::Document(_)) {
            self.kind = SourceKind::Document(None);
        }
        self.state = state;
    }
}

/// What a source set is allowed to hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceLimits {
    pub max_sources: usize,
    pub max_total_bytes: u64,
}

impl Default for SourceLimits {
    fn default() -> Self {
        Self {
            max_sources: MAX_SOURCES,
            max_total_bytes: MAX_TOTAL_BYTES,
        }
    }
}

/// What the live selection means for the conversation, decided without reading anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reconcile {
    /// The selection offers nothing this conversation has not already approved, or it
    /// offers nothing usable at all. No question is asked and no access changes.
    Unchanged,
    /// The owner has selected paths the conversation does not own yet. The caller asks
    /// once, before dispatch, and keeps the draft until an answer arrives.
    NeedsConsent {
        /// Paths that would be added.
        added: Vec<PathBuf>,
        /// Paths the conversation already owns that the selection still contains.
        kept: Vec<PathBuf>,
        /// Paths the conversation owns that the selection no longer contains, and that
        /// "Replace" would therefore drop.
        dropped: Vec<PathBuf>,
    },
}

impl Reconcile {
    pub fn needs_consent(&self) -> bool {
        matches!(self, Reconcile::NeedsConsent { .. })
    }
}

/// Per-source and aggregate progress, so a partial answer can say what is missing.
///
/// Byte and page totals are reported separately rather than added: a set can hold a text file and a
/// document, and a single number that mixed them would describe neither. A surface shows the unit
/// the open turn is actually reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetCoverage {
    pub sources: usize,
    pub complete_sources: usize,
    pub covered_bytes: u64,
    pub total_bytes: u64,
    /// Units with committed reports when every document shares one measured unit.
    pub covered_units: u64,
    /// Units declared across the documents when they all share one measured unit.
    pub total_units: u64,
    /// How many sources in this set are documents, including unopened ones.
    pub document_sources: usize,
    /// The unit every document source of this set shares.
    ///
    /// `None` when a document's unit is unknown, the set mixes units or there are no documents. A mixed set has no single honest document unit, and a surface that printed
    /// one would be describing half the set with the other half's noun.
    pub document_unit: Option<SourceUnit>,
    /// True only when every source has analysed every unit it holds.
    pub complete: bool,
}

/// One source inside a frozen snapshot.
#[derive(Clone)]
pub struct FrozenSource {
    pub id: SourceId,
    /// 1-based position in the snapshot, used when a prompt names its source.
    pub index: usize,
    /// The owner-facing name to put in a prompt, bounded so a long path cannot crowd
    /// out the source bytes it is supposed to describe.
    pub name: String,
    pub path: PathBuf,
    /// The pinned handle this snapshot keeps alive for its own turn.
    pub handle: Arc<TextTarget>,
}

impl std::fmt::Debug for FrozenSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrozenSource")
            .field("id", &self.id)
            .field("index", &self.index)
            .field("name", &self.name)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Which sources a snapshot exposes, in order, with their handles.
#[derive(Clone, Debug, Default)]
pub struct SourceSnapshot {
    sources: Vec<FrozenSource>,
}

impl SourceSnapshot {
    pub fn ids(&self) -> Vec<SourceId> {
        self.sources.iter().map(|source| source.id).collect()
    }

    /// The frozen sources, in set order.
    pub fn sources(&self) -> &[FrozenSource] {
        &self.sources
    }

    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    pub fn len(&self) -> usize {
        self.sources.len()
    }
}

/// The conversation's approved sources.
#[derive(Default)]
pub struct AnalysisSourceSet {
    sources: Vec<AnalysisSource>,
    limits: SourceLimits,
    next_id: u64,
    /// Selections the owner has already been asked about, so the same paths do not ask
    /// again while the request is retried or the answer streams.
    acknowledged: Vec<PathBuf>,
    /// Paths the owner deliberately dropped. They are never re-added on their own.
    dismissed: Vec<PathBuf>,
}

impl AnalysisSourceSet {
    pub fn new(limits: SourceLimits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }

    pub fn sources(&self) -> &[AnalysisSource] {
        &self.sources
    }

    pub fn source(&self, id: SourceId) -> Option<&AnalysisSource> {
        self.sources.iter().find(|source| source.id == id)
    }

    pub fn source_mut(&mut self, id: SourceId) -> Option<&mut AnalysisSource> {
        self.sources.iter_mut().find(|source| source.id == id)
    }

    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    pub fn len(&self) -> usize {
        self.sources.len()
    }

    /// Approve `targets` in order, keeping the sources already owned.
    ///
    /// A path that is already owned is not duplicated, and a path the owner dismissed
    /// earlier is re-admitted here because adding is itself the deliberate act.
    /// Returns the ids of every source that now contributes.
    pub fn add(&mut self, targets: Vec<TextTarget>) -> Vec<SourceId> {
        for target in targets {
            let canonical = resolve(&target);
            if let Some(index) = self
                .sources
                .iter()
                .position(|source| source.canonical == canonical)
            {
                // Re-adding an owned path refreshes a refused entry rather than creating
                // a second entry for the same bytes, and re-checks the limits because
                // other sources may have been dropped since.
                let bytes = target.total_bytes();
                let fits = self.fits_excluding(Some(&canonical), bytes);
                let existing = &mut self.sources[index];
                existing.total_bytes = bytes;
                if fits {
                    existing.target = Some(Arc::new(target));
                    existing.state = SourceState::Pending;
                } else {
                    existing.release(SourceState::Unavailable(SourceProblem::LimitReached));
                }
                continue;
            }
            self.dismissed.retain(|path| path != &canonical);
            let id = SourceId(self.next_id);
            self.next_id += 1;
            let total_bytes = target.total_bytes();
            let mut source = AnalysisSource {
                id,
                path: target.path().to_path_buf(),
                canonical,
                target: Some(Arc::new(target)),
                checkpoint: AnalysisCheckpoint::default(),
                kind: SourceKind::Bytes,
                state: SourceState::Pending,
                total_bytes,
            };
            // Aggregate limits are reported per source rather than silently truncating
            // the set: the owner sees which file did not fit and why.
            if !self.fits_excluding(None, total_bytes) {
                source.release(SourceState::Unavailable(SourceProblem::LimitReached));
            }
            self.sources.push(source);
        }
        self.acknowledge_current();
        self.active_ids()
    }

    /// Whether one more source of `bytes` fits, counting the sources that still hold a
    /// handle. `exclude` is the source being re-admitted, which must not count itself.
    fn fits_excluding(&self, exclude: Option<&Path>, bytes: u64) -> bool {
        let counting = self
            .sources
            .iter()
            .filter(|source| Some(source.canonical.as_path()) != exclude)
            .filter(|source| source.target.is_some());
        let count = counting.clone().count();
        let total = counting.map(AnalysisSource::total_bytes).sum::<u64>();
        count < self.limits.max_sources
            && total.saturating_add(bytes) <= self.limits.max_total_bytes
    }

    /// Replace the source set with `targets`. Everything already owned is revoked:
    /// its handle is released, its checkpoint dropped, and its path remembered as
    /// dismissed so it is not silently re-added later.
    pub fn replace(&mut self, targets: Vec<TextTarget>) -> Vec<SourceId> {
        self.release_all();
        self.add(targets)
    }

    /// Start a new question with fresh handles for the same approved set.
    /// Prior selection answers still apply even though each source starts at byte zero.
    pub fn restart(&mut self, targets: Vec<TextTarget>) {
        self.sources.clear();
        self.add(targets);
    }

    /// Begin a fresh question without recapturing any reviewed file handle.
    pub fn reset_coverage(&mut self) {
        for source in &mut self.sources {
            if source.target.is_some() {
                source.checkpoint = AnalysisCheckpoint::default();
                if let SourceKind::Document(Some(units)) = &mut source.kind {
                    units.covered = 0;
                }
                source.state = SourceState::Pending;
            }
        }
    }

    /// Keep the current set and record the live selection as seen.
    ///
    /// Paths already seen stay seen: answering "Keep existing sources" for one selection
    /// must not make an earlier, still-approved path ask again on the next question.
    pub fn keep(&mut self, live: &[PathBuf]) {
        for path in live {
            if !self.acknowledged.contains(path) {
                self.acknowledged.push(path.clone());
            }
        }
    }

    /// Drop one source, revoking access to its bytes and its derived reports.
    pub fn remove(&mut self, id: SourceId) -> bool {
        let Some(index) = self.sources.iter().position(|source| source.id == id) else {
            return false;
        };
        let source = &mut self.sources[index];
        source.release(SourceState::Unavailable(SourceProblem::Changed));
        let canonical = source.canonical.clone();
        let path = source.path.clone();
        self.sources.remove(index);
        if !self.dismissed.contains(&canonical) {
            self.dismissed.push(canonical);
        }
        self.acknowledged.retain(|seen| seen != &path);
        true
    }

    /// Drop every source and release every handle. A new or cleared conversation ends
    /// with this.
    pub fn clear(&mut self) {
        self.release_all();
        self.acknowledged.clear();
    }

    fn release_all(&mut self) {
        for source in &mut self.sources {
            if !self.dismissed.contains(&source.canonical) {
                self.dismissed.push(source.canonical.clone());
            }
            source.release(SourceState::Unavailable(SourceProblem::Changed));
        }
        self.sources.clear();
        // A path the owner dropped is no longer something they have answered for: if
        // they select it again that is a new selection and it asks again. "Dismissed"
        // only stops this module from adding it on its own.
        self.acknowledged.clear();
    }

    /// True when `path` was explicitly dropped and must not come back on its own.
    pub fn is_dismissed(&self, path: &Path) -> bool {
        self.dismissed.iter().any(|seen| seen == path)
    }

    /// Compare a live selection with what this conversation owns, without reading,
    /// capturing or granting anything.
    ///
    /// Cursor movement alone therefore cannot read a file or interrupt a turn: nothing
    /// in this function touches the file system. An empty selection — no marks, a
    /// directory under the cursor, a hidden or detached panel the caller cannot see —
    /// is passed as an empty slice and is always `Unchanged`.
    pub fn reconcile(&self, live: &[PathBuf]) -> Reconcile {
        if live.is_empty() {
            return Reconcile::Unchanged;
        }
        let owned: Vec<&PathBuf> = self.sources.iter().map(|source| &source.path).collect();
        let added: Vec<PathBuf> = live
            .iter()
            .filter(|path| !owned.contains(path))
            .cloned()
            .collect();
        if added.iter().all(|path| self.acknowledged.contains(path)) {
            return Reconcile::Unchanged;
        }
        let kept = live
            .iter()
            .filter(|path| owned.contains(path))
            .cloned()
            .collect();
        let dropped = self
            .sources
            .iter()
            .filter(|source| !live.contains(&source.path))
            .map(|source| source.path.clone())
            .collect();
        Reconcile::NeedsConsent {
            added,
            kept,
            dropped,
        }
    }

    /// The ids that may contribute findings, in set order.
    pub fn active_ids(&self) -> Vec<SourceId> {
        self.sources
            .iter()
            .filter(|source| source.state.is_readable() || source.state == SourceState::Pending)
            .filter(|source| source.target.is_some())
            .map(|source| source.id)
            .collect()
    }

    /// Freeze what this turn may read. The running request keeps this snapshot; a later
    /// selection change cannot rebind it.
    pub fn snapshot(&self) -> SourceSnapshot {
        let mut sources: Vec<FrozenSource> = Vec::new();
        for source in &self.sources {
            let Some(handle) = source.handle() else {
                continue;
            };
            if !(source.state.is_readable() || source.state == SourceState::Pending) {
                continue;
            }
            let index = sources.len() + 1;
            sources.push(FrozenSource {
                id: source.id,
                index,
                name: prompt_name(&source.path, sources.len() + 1),
                path: source.path.clone(),
                handle,
            });
        }
        SourceSnapshot { sources }
    }

    /// Coverage across the whole set.
    ///
    /// `complete` is true only when every source in the set has analysed every byte. A
    /// source that is pending, denied, changed, unsupported, limit-reached or only
    /// partially read always makes this false, which is what stops a report from
    /// claiming coverage it does not have.
    pub fn coverage(&self) -> SetCoverage {
        let mut covered: u64 = 0;
        let mut total: u64 = 0;
        let mut covered_units: u64 = 0;
        let mut total_units: u64 = 0;
        let mut document_sources = 0usize;
        let mut document_unit: Option<SourceUnit> = None;
        let mut complete_sources = 0usize;
        for source in &self.sources {
            match source.kind {
                SourceKind::Bytes => {
                    covered = covered.saturating_add(source.covered_bytes());
                    total = total.saturating_add(source.total_bytes());
                }
                SourceKind::Document(layout) => {
                    document_sources += 1;
                    if let Some(units) = layout {
                        covered_units = covered_units.saturating_add(u64::from(units.covered));
                        total_units = total_units.saturating_add(u64::from(units.total));
                        if document_sources == 1 {
                            document_unit = Some(units.unit);
                        } else if document_unit != Some(units.unit) {
                            document_unit = None;
                        }
                    } else {
                        document_unit = None;
                    }
                }
            }
            if source.state.is_complete() {
                complete_sources += 1;
            }
        }
        SetCoverage {
            sources: self.sources.len(),
            complete_sources,
            covered_bytes: covered,
            total_bytes: total,
            covered_units: if document_unit.is_some() {
                covered_units
            } else {
                0
            },
            total_units: if document_unit.is_some() {
                total_units
            } else {
                0
            },
            document_sources,
            document_unit,
            complete: !self.sources.is_empty()
                && self.sources.iter().all(|source| source.state.is_complete()),
        }
    }

    /// Sources that cannot contribute right now, with the reason, so the UI can name
    /// them instead of quietly answering from the rest.
    pub fn problems(&self) -> Vec<(SourceId, PathBuf, SourceProblem)> {
        self.sources
            .iter()
            .filter_map(|source| match source.state {
                SourceState::Unavailable(problem) => {
                    Some((source.id, source.path.clone(), problem))
                }
                _ => None,
            })
            .collect()
    }

    /// Commit one analysed range to a source, so its coverage advances per source
    /// rather than per conversation.
    pub fn commit(
        &mut self,
        id: SourceId,
        range: &rc_core::original_text::TextRead,
        report: &str,
        budget: &crate::analysis_budget::AnalysisBudget,
    ) -> Result<(), crate::original_analysis::AnalysisError> {
        let source = self
            .source_mut(id)
            .ok_or(crate::original_analysis::AnalysisError::InvalidRange)?;
        let total = source.total_bytes;
        source
            .checkpoint_mut()
            .accept(range, total, report, budget)?;
        source.kind = SourceKind::Bytes;
        source.state = if source.covered_bytes() >= total {
            SourceState::Complete
        } else {
            SourceState::Reading
        };
        Ok(())
    }

    /// Adopt a checkpoint the analysis pipeline has already validated and committed.
    ///
    /// The worker owns the reading; this keeps the conversation's own view of the set in
    /// step, so the panel can show per-source progress without a second reader.
    pub fn record_checkpoint(&mut self, id: SourceId, checkpoint: AnalysisCheckpoint) {
        if let Some(source) = self.source_mut(id) {
            let total = source.total_bytes;
            source.checkpoint = checkpoint;
            source.kind = SourceKind::Bytes;
            source.state = if source.covered_bytes() >= total {
                SourceState::Complete
            } else {
                SourceState::Reading
            };
        }
    }

    /// Exclude a recognized container from text byte totals before its units have been measured.
    pub fn mark_document(&mut self, id: SourceId) {
        if let Some(source) = self.source_mut(id)
            && matches!(source.kind, SourceKind::Bytes)
        {
            source.kind = SourceKind::Document(None);
        }
    }

    /// Record how far a document has been read, in the units its own format declares.
    pub fn record_document_progress(
        &mut self,
        id: SourceId,
        unit: SourceUnit,
        covered: u32,
        total: u32,
    ) {
        if let Some(source) = self.source_mut(id) {
            let covered = covered.min(total);
            source.kind = SourceKind::Document(Some(UnitCoverage {
                unit,
                covered,
                total,
            }));
            source.state = if covered >= total && total > 0 {
                SourceState::Complete
            } else {
                SourceState::Reading
            };
        }
    }

    /// Mark a source as stopped before its end. The bytes already committed stay valid.
    pub fn mark_partial(&mut self, id: SourceId) {
        if let Some(source) = self.source_mut(id)
            && source.state == SourceState::Reading
        {
            source.state = SourceState::Partial;
        }
    }

    /// Mark a source unusable, releasing its handle. Used when a revalidation before a
    /// retry or a Continue finds that the original changed or disappeared.
    pub fn mark_unavailable(&mut self, id: SourceId, problem: SourceProblem) {
        if let Some(source) = self.source_mut(id) {
            source.release(SourceState::Unavailable(problem));
        }
    }

    fn acknowledge_current(&mut self) {
        for source in &self.sources {
            if !self.acknowledged.contains(&source.path) {
                self.acknowledged.push(source.path.clone());
            }
        }
    }
}

/// The name a prompt uses for one source: its file name when that is distinctive, and
/// its position otherwise, always short enough to leave room for the bytes.
fn prompt_name(path: &Path, index: usize) -> String {
    const LONGEST: usize = 96;
    let name = path.file_name().map_or_else(
        || path.to_string_lossy().into_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let mut bounded: String = name.chars().take(LONGEST).collect();
    if bounded.trim().is_empty() {
        bounded = format!("source {index}");
    }
    bounded
}

/// The identity used for de-duplication.
///
/// The pinned reader exposes the resolved path it validated; using it means two marks
/// that reach the same file through different names are one source, not two.
fn resolve(target: &TextTarget) -> PathBuf {
    target.canonical_path().to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::policy::Policy;
    use std::io::Write;

    /// The fallback budget: these tests are about coverage accounting, not window sizing.
    fn budget() -> crate::analysis_budget::AnalysisBudget {
        crate::analysis_budget::AnalysisBudget::new(Default::default())
    }

    /// One synthetic source file in a temporary directory.
    struct Fixture {
        dir: tempfile::TempDir,
        policy: Policy,
        now: i64,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                policy: Policy::for_user_profile(None),
                now: 1_700_000_000,
            }
        }

        fn write(&self, name: &str, body: &str) -> PathBuf {
            let path = self.dir.path().join(name);
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(body.as_bytes()).unwrap();
            path
        }

        fn target(&self, name: &str, body: &str) -> (PathBuf, TextTarget) {
            let path = self.write(name, body);
            let target = TextTarget::capture(&path, &self.policy, self.now).unwrap();
            (path, target)
        }

        /// Read the next range of a source exactly as the caller would.
        fn range(
            &self,
            source: &AnalysisSource,
            maximum: usize,
        ) -> rc_core::original_text::TextRead {
            source
                .target()
                .expect("an active handle")
                .read_range(&self.policy, self.now, source.covered_bytes(), maximum)
                .expect("a permitted range")
        }
    }

    #[test]
    fn several_marked_files_are_kept_as_separate_sources() {
        let fixture = Fixture::new();
        let (left, left_target) = fixture.target("a.txt", "alpha body\n");
        let (right, right_target) = fixture.target("b.txt", "beta body\n");
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        let ids = set.add(vec![left_target, right_target]);
        assert_eq!(ids.len(), 2);
        assert_eq!(set.len(), 2);
        let a = set.source(ids[0]).unwrap();
        let b = set.source(ids[1]).unwrap();
        assert_eq!(a.path(), left.as_path());
        assert_eq!(b.path(), right.as_path());
        // Each source owns its own coverage, not a shared conversation counter.
        assert_eq!(a.covered_bytes(), 0);
        assert_eq!(b.covered_bytes(), 0);
        assert_eq!(a.total_bytes(), "alpha body\n".len() as u64);
        assert_eq!(b.total_bytes(), "beta body\n".len() as u64);
        assert_ne!(a.id(), b.id());
        // Nothing has been read merely by capturing.
        assert!(!a.state().is_complete());
        assert!(!set.coverage().complete);
    }

    #[test]
    fn the_same_file_through_two_names_is_one_source() {
        let fixture = Fixture::new();
        let (path, first) = fixture.target("same.txt", "one body\n");
        let second = TextTarget::capture(&path, &fixture.policy, fixture.now).unwrap();
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        let ids = set.add(vec![first, second]);
        assert_eq!(ids.len(), 1, "a repeated path must not become two sources");
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn coverage_advances_per_source_and_never_allows_a_second_read_of_one_range() {
        let fixture = Fixture::new();
        let body = "x".repeat(4096);
        let (_, a) = fixture.target("a.txt", &body);
        let (_, b) = fixture.target("b.txt", "short\n");
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        let ids = set.add(vec![a, b]);

        // Read exactly one bounded range of the first source and commit it.
        let range = {
            let source = set.source(ids[0]).unwrap();
            fixture.range(source, 1024)
        };
        let covered = range.next_offset;
        set.commit(ids[0], &range, "first batch finding", &budget())
            .unwrap();
        let first = set.source(ids[0]).unwrap();
        assert_eq!(first.covered_bytes(), covered);
        assert_eq!(first.state(), SourceState::Reading);
        // The second source did not move.
        assert_eq!(set.source(ids[1]).unwrap().covered_bytes(), 0);
        let coverage = set.coverage();
        assert_eq!(coverage.sources, 2);
        assert_eq!(coverage.covered_bytes, covered);
        assert_eq!(coverage.complete_sources, 0);
        assert!(
            !coverage.complete,
            "one unread source means a partial answer"
        );

        // The same range cannot be booked twice: coverage is monotonic per source.
        assert!(set.commit(ids[0], &range, "duplicate", &budget()).is_err());
    }

    #[test]
    fn replacing_sources_revokes_access_and_forgets_their_coverage() {
        let fixture = Fixture::new();
        let (old_path, a) = fixture.target("old.txt", "old body\n");
        let (_, b) = fixture.target("new.txt", "new body\n");
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        let ids = set.add(vec![a]);
        let range = {
            let source = set.source(ids[0]).unwrap();
            fixture.range(source, 256)
        };
        set.commit(ids[0], &range, "finding about the old file", &budget())
            .unwrap();
        assert!(set.source(ids[0]).unwrap().covered_bytes() > 0);

        let replaced = set.replace(vec![b]);
        assert_eq!(replaced.len(), 1);
        assert_eq!(set.len(), 1);
        // The dropped source is gone: no handle, no checkpoint, no bytes.
        assert!(set.source(ids[0]).is_none());
        assert_eq!(set.coverage().covered_bytes, 0);
        // Its path is remembered as dismissed, so it cannot return on its own.
        assert!(set.is_dismissed(&std::fs::canonicalize(&old_path).unwrap()));
        assert!(set.reconcile(&[old_path]).needs_consent());
    }

    #[test]
    fn a_selection_is_reported_as_add_keep_or_drop_before_anything_is_read() {
        let fixture = Fixture::new();
        let (a_path, a) = fixture.target("a.txt", "a body\n");
        let (b_path, b) = fixture.target("b.txt", "b body\n");
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        set.add(vec![a]);
        set.replace(vec![b]);

        // Selecting nothing usable asks nothing, however the cursor moved.
        assert_eq!(set.reconcile(&[]), Reconcile::Unchanged);

        // Selecting the replaced-away path again is a genuinely new selection: the
        // module never re-adds a dismissed path on its own, but the owner can ask for
        // it back, and the question says what would change.
        let Reconcile::NeedsConsent {
            added,
            kept,
            dropped,
        } = set.reconcile(std::slice::from_ref(&a_path))
        else {
            panic!("re-selecting a dropped path must ask for consent");
        };
        assert_eq!(added, vec![a_path.clone()]);
        assert!(kept.is_empty());
        assert_eq!(dropped, vec![b_path.clone()], "B would be replaced");
        // Asking is a query: nothing has been granted or dropped yet.
        assert_eq!(set.len(), 1);
        assert_eq!(set.sources()[0].path(), b_path.as_path());

        // A selection that keeps B and adds A reports both halves.
        let Reconcile::NeedsConsent {
            added,
            kept,
            dropped,
        } = set.reconcile(&[a_path.clone(), b_path.clone()])
        else {
            panic!("a new path must ask for consent");
        };
        assert_eq!(added, vec![a_path.clone()]);
        assert_eq!(kept, vec![b_path.clone()]);
        assert!(
            dropped.is_empty(),
            "the only owned source is still selected"
        );

        // "Add" merges without duplicating, and afterwards the same selection is quiet.
        set.add(vec![
            TextTarget::capture(set.sources()[0].path(), &fixture.policy, fixture.now).unwrap(),
            TextTarget::capture(
                &new_target_path(&fixture, "a.txt"),
                &fixture.policy,
                fixture.now,
            )
            .unwrap(),
        ]);
        assert_eq!(set.len(), 2, "Add merges rather than replacing");
        assert_eq!(set.reconcile(&[a_path, b_path]), Reconcile::Unchanged);
    }

    fn new_target_path(fixture: &Fixture, name: &str) -> PathBuf {
        fixture.dir.path().join(name)
    }

    #[test]
    fn a_new_selection_lists_previously_kept_unapproved_paths_for_review() {
        let fixture = Fixture::new();
        let (_, original) = fixture.target("a.txt", "a body\n");
        let previously_seen = new_target_path(&fixture, "b.txt");
        let newly_selected = new_target_path(&fixture, "c.txt");
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        set.add(vec![original]);
        set.keep(std::slice::from_ref(&previously_seen));
        assert_eq!(
            set.reconcile(std::slice::from_ref(&previously_seen)),
            Reconcile::Unchanged
        );
        let live = [previously_seen, newly_selected];
        let Reconcile::NeedsConsent { added, .. } = set.reconcile(&live) else {
            panic!("a new selection needs review");
        };
        assert_eq!(
            added, live,
            "every unapproved path must be shown before it can be included"
        );
    }

    #[test]
    fn an_empty_selection_never_asks_and_never_reads() {
        let fixture = Fixture::new();
        let (_, a) = fixture.target("a.txt", "a body\n");
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        set.add(vec![a]);
        // No marks, a directory under the cursor, a hidden panel: all arrive as empty.
        assert_eq!(set.reconcile(&[]), Reconcile::Unchanged);
        assert_eq!(set.coverage().covered_bytes, 0);
    }

    #[test]
    fn aggregate_limits_are_reported_per_source_instead_of_truncating_silently() {
        let fixture = Fixture::new();
        let (_, a) = fixture.target("a.txt", &"a".repeat(64));
        let (_, b) = fixture.target("b.txt", &"b".repeat(64));
        let (_, c) = fixture.target("c.txt", &"c".repeat(64));
        let mut set = AnalysisSourceSet::new(SourceLimits {
            max_sources: 2,
            max_total_bytes: 1024,
        });
        let ids = set.add(vec![a, b, c]);
        assert_eq!(set.len(), 3, "the refused source is listed, not dropped");
        assert_eq!(ids.len(), 2, "only sources that can contribute are active");
        let refused = set.sources().last().unwrap();
        assert_eq!(
            refused.state(),
            SourceState::Unavailable(SourceProblem::LimitReached)
        );
        assert!(
            refused.target().is_none(),
            "a refused source holds no handle"
        );
        let problems = set.problems();
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].2, SourceProblem::LimitReached);
        assert!(!set.coverage().complete);
    }

    #[test]
    fn a_source_that_changed_is_named_and_cannot_contribute() {
        let fixture = Fixture::new();
        let body = "y".repeat(2048);
        let (_, a) = fixture.target("a.txt", &body);
        let (_, b) = fixture.target("b.txt", "b body\n");
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        let ids = set.add(vec![a, b]);
        // Revalidation before a retry finds the original gone.
        set.mark_unavailable(ids[0], SourceProblem::Missing);
        assert_eq!(set.active_ids(), vec![ids[1]]);
        let problems = set.problems();
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].0, ids[0]);
        assert_eq!(problems[0].2, SourceProblem::Missing);
        assert!(!set.coverage().complete);
    }

    #[test]
    fn a_document_source_is_measured_in_pages_and_never_in_container_bytes() {
        let fixture = Fixture::new();
        // A document's container is only a few hundred bytes; its page count is what progress means.
        let (_, a) = fixture.target("report.pdf", "a small container\n");
        let (_, b) = fixture.target("notes.txt", "a text body\n");
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        let ids = set.add(vec![a, b]);
        assert_eq!(set.source(ids[0]).unwrap().unit(), SourceUnit::Bytes);

        // The reader reports two of five pages covered.
        set.record_document_progress(ids[0], SourceUnit::Pages, 2, 5);
        let document = set.source(ids[0]).unwrap();
        assert_eq!(document.unit(), SourceUnit::Pages);
        assert_eq!(
            document.document_coverage(),
            Some(UnitCoverage {
                unit: SourceUnit::Pages,
                covered: 2,
                total: 5
            })
        );
        assert_eq!(document.covered_units(), 2);
        assert_eq!(document.total_units(), 5);
        assert_eq!(
            document.covered_bytes(),
            0,
            "no byte of the container was read as text"
        );
        assert_eq!(document.state(), SourceState::Reading);

        let coverage = set.coverage();
        // The two units are reported beside each other, not added together.
        assert_eq!(coverage.document_sources, 1);
        assert_eq!(coverage.document_unit, Some(SourceUnit::Pages));
        assert_eq!(coverage.covered_units, 2);
        assert_eq!(coverage.total_units, 5);
        assert_eq!(coverage.covered_bytes, 0);
        assert_eq!(coverage.total_bytes, "a text body\n".len() as u64);
        assert_eq!(coverage.complete_sources, 0);
        assert!(!coverage.complete);

        // The last page finishes the document and the set.
        set.record_document_progress(ids[0], SourceUnit::Pages, 5, 5);
        assert_eq!(set.source(ids[0]).unwrap().state(), SourceState::Complete);
        assert!(!set.coverage().complete, "the text source is still unread");
        assert_eq!(set.coverage().complete_sources, 1);
        // The text source's own progress is still bytes, and record_pages never touched it.
        assert_eq!(set.source(ids[1]).unwrap().unit(), SourceUnit::Bytes);
    }

    #[test]
    fn three_mixed_document_sources_never_report_a_shared_unit() {
        let fixture = Fixture::new();
        let (_, first) = fixture.target("report.pdf", "first");
        let (_, second) = fixture.target("draft.odt", "second");
        let (_, third) = fixture.target("deck.odp", "third");
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        let ids = set.add(vec![first, second, third]);
        for (id, unit) in
            ids.into_iter()
                .zip([SourceUnit::Pages, SourceUnit::Sections, SourceUnit::Slides])
        {
            set.record_document_progress(id, unit, 1, 1);
        }
        let coverage = set.coverage();
        assert_eq!(coverage.document_sources, 3);
        assert!(coverage.complete);
        assert_eq!(coverage.document_unit, None);
        assert_eq!((coverage.covered_units, coverage.total_units), (0, 0));
        assert_eq!(coverage.total_bytes, 0);
    }

    #[test]
    fn stopping_before_the_end_keeps_what_was_read_and_reports_partial() {
        let fixture = Fixture::new();
        let (_, a) = fixture.target("a.txt", &"z".repeat(4096));
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        let ids = set.add(vec![a]);
        let range = {
            let source = set.source(ids[0]).unwrap();
            fixture.range(source, 512)
        };
        set.commit(ids[0], &range, "partial finding", &budget())
            .unwrap();
        set.mark_partial(ids[0]);
        let source = set.source(ids[0]).unwrap();
        assert_eq!(source.state(), SourceState::Partial);
        assert_eq!(source.covered_bytes(), range.next_offset);
        let coverage = set.coverage();
        assert!(
            !coverage.complete,
            "a partially read source is not coverage"
        );
        assert_eq!(coverage.covered_bytes, range.next_offset);
    }

    #[test]
    fn a_snapshot_keeps_the_turn_bound_to_the_sources_it_started_with() {
        let fixture = Fixture::new();
        let (_, a) = fixture.target("a.txt", "a body\n");
        let (_, b) = fixture.target("b.txt", "b body\n");
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        let ids = set.add(vec![a]);
        let snapshot = set.snapshot();
        assert_eq!(snapshot.ids(), ids);
        // The snapshot carries a usable handle and a prompt-safe name per source, so the
        // worker owns everything it needs without reaching back into the set.
        assert_eq!(snapshot.len(), 1);
        let frozen = &snapshot.sources()[0];
        assert_eq!(frozen.index, 1);
        assert_eq!(frozen.name, "a.txt");
        assert!(frozen.handle.canonical_path().ends_with("a.txt"));

        // A later replacement does not rebind the running turn's snapshot, and the
        // handle it froze still reads the source it was given.
        set.replace(vec![b]);
        assert_eq!(snapshot.ids(), ids);
        assert_ne!(set.snapshot().ids(), snapshot.ids());
        let range = snapshot.sources()[0]
            .handle
            .read_range(&fixture.policy, fixture.now, 0, 64)
            .expect("the frozen handle still reads");
        assert!(range.text.starts_with("a body"));
        // The live set no longer offers that source at all.
        assert!(
            set.sources()
                .iter()
                .all(|source| source.path().ends_with("b.txt"))
        );
    }

    #[test]
    fn a_snapshot_names_sources_by_position_and_skips_refused_ones() {
        let fixture = Fixture::new();
        let (_, a) = fixture.target("a.txt", &"a".repeat(32));
        let (_, b) = fixture.target("b.txt", &"b".repeat(32));
        let (_, c) = fixture.target("c.txt", &"c".repeat(32));
        let mut set = AnalysisSourceSet::new(SourceLimits {
            max_sources: 2,
            max_total_bytes: 1024,
        });
        let ids = set.add(vec![a, b, c]);
        let snapshot = set.snapshot();
        assert_eq!(snapshot.ids(), ids);
        assert_eq!(
            snapshot.len(),
            2,
            "a limit-refused source is not in a snapshot"
        );
        // Indexes are positions in the snapshot, so a prompt can say "2 of 2".
        let names: Vec<&str> = snapshot
            .sources()
            .iter()
            .map(|frozen| frozen.name.as_str())
            .collect();
        assert_eq!(names, ["a.txt", "b.txt"]);
        assert_eq!(snapshot.sources()[1].index, 2);
    }

    #[test]
    fn keeping_the_existing_sources_does_not_ask_about_the_same_selection_again() {
        let fixture = Fixture::new();
        let (a_path, a) = fixture.target("a.txt", "a body\n");
        let mut set = AnalysisSourceSet::new(SourceLimits::default());
        set.add(vec![a]);
        // The owner moved the cursor to an unmarked file; nothing is asked.
        assert_eq!(set.reconcile(&[]), Reconcile::Unchanged);
        set.keep(&[]);
        // Clearing releases the handles.
        set.clear();
        assert!(set.is_empty());
        assert!(set.is_dismissed(&std::fs::canonicalize(&a_path).unwrap()));
    }
}
