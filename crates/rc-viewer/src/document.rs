//! One shared description of a document's *structure*, for preview and for reading.
//!
//! The viewer already answers "what is this file?" and "what should be rendered?". A model reading
//! the same file needs a third answer that the preview cannot give it: *where* the text came from,
//! so a finding can be attributed to a place a person can find — page 12, sheet `Sheet2` cells
//! `A1:F50`, slide 7 — rather than to a byte offset inside a container nobody can see into.
//!
//! That description is what this module owns, and it is deliberately provider-independent and
//! format-independent: the location model, the coverage model and the unsupported-content model are
//! the same whether a PDF page, a Word section or a spreadsheet range produced them. A second parser
//! for the same format is exactly what must not happen, and a shared contract is how that is
//! prevented — the preview and the analysis read the same extraction.
//!
//! Three rules keep the description honest.
//!
//! * **A location is a place, not an offset.** [`LogicalLocation`] is a page, a slide, a section or
//!   a sheet range, and its numbers are the ones the owning application shows.
//! * **Coverage is measured, never assumed.** [`Coverage`] counts the locations a run actually
//!   produced against the locations the format declared, so a partial read says it is partial.
//! * **Absence of text is a finding, not an empty document.** [`Unsupported::OcrRequired`] is
//!   reported when a document has no text layer at all, because "the page is blank" and "the page
//!   is a picture of a page" are different facts and only one of them is the owner's answer.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// The container a document was extracted from.
///
/// Preview support and extraction support are separate facts, so this is the *format*, not a claim
/// that a format can be read: a format the viewer can render may still have no extractor, and the
/// caller must ask the extractor rather than infer from [`Self`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentFormat {
    /// Portable Document Format.
    Pdf,
    /// Office Open XML word processing.
    Docx,
    /// OpenDocument text.
    Odt,
    /// Office Open XML workbook.
    Xlsx,
    /// OpenDocument spreadsheet.
    Ods,
    /// Office Open XML presentation.
    Pptx,
    /// OpenDocument presentation.
    Odp,
}

impl DocumentFormat {
    /// Localisation key naming the format.
    pub fn key(self) -> &'static str {
        match self {
            DocumentFormat::Pdf => "viewer.format.pdf",
            DocumentFormat::Docx => "viewer.format.docx",
            DocumentFormat::Odt => "viewer.format.odt",
            DocumentFormat::Xlsx => "viewer.format.xlsx",
            DocumentFormat::Ods => "viewer.format.ods",
            DocumentFormat::Pptx => "viewer.format.pptx",
            DocumentFormat::Odp => "viewer.format.odp",
        }
    }

    /// The file-name suffix that names this format.
    ///
    /// This is the format *this crate detected*, never the suffix on the owner's selected file: a
    /// mislabelled document must not be able to choose its own parser. It is also the tag a caller
    /// puts in a model-facing result, so a reader is told which format a range came from.
    pub fn suffix(self) -> &'static str {
        match self {
            DocumentFormat::Pdf => "pdf",
            DocumentFormat::Docx => "docx",
            DocumentFormat::Odt => "odt",
            DocumentFormat::Xlsx => "xlsx",
            DocumentFormat::Ods => "ods",
            DocumentFormat::Pptx => "pptx",
            DocumentFormat::Odp => "odp",
        }
    }
}

/// The unit a document is divided into, which decides how a location is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationUnit {
    /// One page of a paginated document.
    Page,
    /// One heading-delimited section of a word-processing document.
    Section,
    /// A rectangle of cells in one worksheet.
    SheetRange,
    /// One slide of a presentation.
    Slide,
}

impl DocumentFormat {
    /// The format a suffix names, for reading one of this crate's own results back.
    pub fn from_suffix(suffix: &str) -> Option<Self> {
        match suffix.to_ascii_lowercase().as_str() {
            "pdf" => Some(DocumentFormat::Pdf),
            "docx" => Some(DocumentFormat::Docx),
            "odt" => Some(DocumentFormat::Odt),
            "xlsx" => Some(DocumentFormat::Xlsx),
            "ods" => Some(DocumentFormat::Ods),
            "pptx" => Some(DocumentFormat::Pptx),
            "odp" => Some(DocumentFormat::Odp),
            _ => None,
        }
    }
}

impl LocationUnit {
    /// Localisation key naming the unit.
    pub fn key(self) -> &'static str {
        match self {
            LocationUnit::Page => "viewer.unit.page",
            LocationUnit::Section => "viewer.unit.section",
            LocationUnit::SheetRange => "viewer.unit.sheet_range",
            LocationUnit::Slide => "viewer.unit.slide",
        }
    }
}

/// Where one piece of extracted text came from, in the owning format's own terms.
///
/// `Page` and `Slide` are 1-based because that is how every reader numbers them; a zero is refused
/// by the extractors rather than rendered as "page 0".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogicalLocation {
    /// One page of a paginated document.
    Page {
        /// The page's number, counting from 1.
        number: u32,
        /// How many pages the document declares in total.
        pages: u32,
    },
    /// One slide of a presentation.
    Slide {
        /// The slide's number, counting from 1.
        number: u32,
        /// How many slides the presentation declares in total.
        slides: u32,
    },
    /// One heading-delimited section of a word-processing document.
    Section {
        /// The section's number, counting from 1.
        number: u32,
        /// How many sections the document declares in total.
        sections: u32,
        /// The heading the section opens with, when the document supplies one.
        heading: Option<String>,
    },
    /// A rectangle of cells in one worksheet.
    SheetRange {
        /// The worksheet's own name, as the spreadsheet shows it.
        sheet: String,
        /// First cell of the range, as the spreadsheet names it (`A1`).
        first_cell: String,
        /// Last cell of the range, as the spreadsheet names it (`F50`).
        last_cell: String,
    },
}

impl LogicalLocation {
    /// The unit this location belongs to.
    pub fn unit(&self) -> LocationUnit {
        match self {
            LogicalLocation::Page { .. } => LocationUnit::Page,
            LogicalLocation::Slide { .. } => LocationUnit::Slide,
            LogicalLocation::Section { .. } => LocationUnit::Section,
            LogicalLocation::SheetRange { .. } => LocationUnit::SheetRange,
        }
    }

    /// The number of this location within its document, when it has one.
    pub fn number(&self) -> Option<u32> {
        match self {
            LogicalLocation::Page { number, .. }
            | LogicalLocation::Slide { number, .. }
            | LogicalLocation::Section { number, .. } => Some(*number),
            LogicalLocation::SheetRange { .. } => None,
        }
    }

    /// A stable identity for this location, so evidence can be keyed on it.
    ///
    /// Stable across runs and independent of any rendered text, which is what a source-versioned
    /// finding needs: the same page of the same revision always produces the same id.
    /// The document's own name for this place, when it has one.
    ///
    /// A section carries the heading it was found under and a sheet range carries its cell range; a
    /// page and a slide are positions and have no name of their own — for those this returns `None`,
    /// and a caller presents the position instead of inventing a name.
    pub fn name(&self) -> Option<String> {
        match self {
            LogicalLocation::Section { heading, .. } => heading
                .as_deref()
                .filter(|heading| !heading.trim().is_empty())
                .map(str::to_string),
            LogicalLocation::SheetRange { .. } => Some(self.id()),
            LogicalLocation::Page { .. } | LogicalLocation::Slide { .. } => None,
        }
    }

    /// The stable identifier of this place, used when a finding cites it.
    ///
    /// It is derived from the location itself and never from the owner's path, so the same page of
    /// the same revision always produces the same id.
    pub fn id(&self) -> String {
        match self {
            LogicalLocation::Page { number, .. } => format!("page-{number}"),
            LogicalLocation::Slide { number, .. } => format!("slide-{number}"),
            LogicalLocation::Section { number, .. } => format!("section-{number}"),
            LogicalLocation::SheetRange {
                sheet,
                first_cell,
                last_cell,
            } => format!("{sheet}!{first_cell}:{last_cell}"),
        }
    }
}

/// What one extracted location actually contained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    /// Text was found and is carried.
    Text,
    /// The location exists and carries no text of its own.
    ///
    /// This is not "the location is empty of content": a page that is a scan produces no text
    /// either, which is why the document-level [`Unsupported::OcrRequired`] exists and why this
    /// variant never implies more than it says.
    NoText,
}

/// The identity and revision of the document that produced an extraction.
///
/// The revision is a digest of the bytes, so it names the exact file the extraction describes: a
/// finding attributed to `page-12` is a finding about a page of *this* revision, and a document that
/// changed underneath a run produces a different revision instead of silently re-attributing old
/// evidence to new content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// The document this describes.
    pub path: PathBuf,
    /// Its size in bytes when the revision was taken.
    pub bytes: u64,
    /// Its format.
    pub format: DocumentFormat,
    /// A digest of its bytes, of the form `sha256:<hex>`.
    pub revision: String,
}

/// A document whose exact bytes are pinned for an extractor to read.
///
/// Two facts that must not be separated: the identity and revision of a document, and the private
/// copy whose bytes that revision names. [`Source::read`] alone describes a path, and a path can be
/// replaced between being hashed and being read — including by a replacement that restores the
/// original length and modification time, and by a transient one that is swapped back before
/// anything looks again. An extractor given the path therefore reads *some* document and reports it
/// under a revision taken from *another*. This type is what makes the report true: the extractor
/// reads [`Self::snapshot`], and [`Self::source`] hashes exactly that copy.
pub(crate) struct Pinned {
    /// The document's identity, with the digest of the copy.
    pub(crate) source: Source,
    /// The private copy the extractor reads.
    pub(crate) snapshot: crate::snapshot::Snapshot,
    /// The selected document's identity before the copy was made.
    ///
    /// A reader compares this before serving anything, so a document that was replaced while or
    /// after it was copied is reported instead of being served from a superseded copy.
    pub(crate) stamp: Stamp,
}

impl Source {
    /// Validate one selected path without reading it.
    ///
    /// This is the cheap half of [`Self::read`] and [`Self::pin`]: a caller that has something
    /// expensive to do next — resolving an optional program, making a working copy — can refuse an
    /// unavailable or oversized document first.
    pub(crate) fn check(path: &Path, max_bytes: u64) -> Result<(), DocumentError> {
        Self::checked_path(path, max_bytes).map(|_| ())
    }

    fn checked_path(
        path: &Path,
        max_bytes: u64,
    ) -> Result<(PathBuf, std::fs::Metadata), DocumentError> {
        let path = path.canonicalize().map_err(|_| DocumentError::Input)?;
        let meta = path.metadata().map_err(|_| DocumentError::Input)?;
        if !meta.is_file() {
            return Err(DocumentError::Input);
        }
        if meta.len() > max_bytes {
            return Err(DocumentError::TooLarge);
        }
        Ok((path, meta))
    }

    /// Take the identity and revision of one local document.
    ///
    /// The digest is a streaming bounded read, so a large document is hashed without being loaded
    /// and a cancellation stops it. `max_bytes` bounds what may be read at all.
    ///
    /// This describes a file; it does not tie a later read to those bytes. A caller that hands the
    /// path to another program must use [`Self::pin`] instead, or the extraction may describe a
    /// document the revision does not name.
    pub fn read(
        path: &Path,
        format: DocumentFormat,
        max_bytes: u64,
        cancel: &AtomicBool,
    ) -> Result<Self, DocumentError> {
        let (path, meta) = Self::checked_path(path, max_bytes)?;
        // The digest streams the file once in bounded chunks, so a large document is never loaded
        // to name it, and the work is bounded by `max_bytes`. The caller's flag is checked before
        // and after: a cancellation that arrives during the digest costs the remainder of one
        // bounded read and its result is discarded, which is cheaper than loading the file to avoid
        // it.
        if cancel.load(Ordering::Relaxed) {
            return Err(DocumentError::Cancelled);
        }
        let token = rc_core::ops::CancelToken::new();
        let revision =
            rc_core::checksum::hash_file(&path, rc_core::checksum::Algorithm::Sha256, &token)
                .map_err(|_| DocumentError::Input)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(DocumentError::Cancelled);
        }
        Ok(Self {
            path,
            bytes: meta.len(),
            format,
            revision: format!("sha256:{revision}"),
        })
    }

    /// Pin one local document: its identity, plus a private copy the extractor reads.
    ///
    /// The revision in the returned [`Source`] is the digest of the copy, which is why it can be
    /// stated as a fact about the bytes an extraction produced. See [`crate::snapshot`] for what
    /// that costs and what it refuses.
    pub(crate) fn pin(
        path: &Path,
        format: DocumentFormat,
        max_bytes: u64,
        cancel: &AtomicBool,
    ) -> Result<Pinned, DocumentError> {
        let (path, _meta) = Self::checked_path(path, max_bytes)?;
        let taken = crate::snapshot::Snapshot::take(&path, format.suffix(), max_bytes, cancel)?;
        Ok(Pinned {
            source: Self {
                path,
                bytes: taken.bytes,
                format,
                revision: format!("sha256:{}", taken.digest),
            },
            snapshot: taken.snapshot,
            stamp: taken.stamp,
        })
    }
}

/// Largest text one unit of any format may occupy.
///
/// Extractors apply this safety bound before a caller can divide text into request-sized fragments.
/// The PDF reader's `MAX_PAGE_TEXT_BYTES` and the Word reader's `MAX_SECTION_TEXT_BYTES` apply the
/// same bound to their own units.
pub const MAX_UNIT_TEXT_BYTES: usize = 1024 * 1024;

/// One open document, whichever format it is.
///
/// The application reads documents through this type and not through a format's own reader, so a
/// surface that offers "read the next section" does not have to know whether it is holding a PDF or
/// a word-processing file. What the two readers share is the contract this module defines — identity,
/// revision, coverage, locations and refusals — and what this enum adds is the one question the
/// caller must ask of a document rather than of a reader: which unit is it divided into.
///
/// A format this build cannot read is not opened at all: [`Self::open`] refuses it with the missing
/// component's own name, so a Word file on a machine that cannot read Word files is told what is
/// missing instead of being offered a hexdump.
#[derive(Debug)]
pub enum Document {
    /// A PDF, read page by page through Poppler.
    Pdf(crate::PdfText),
    /// A `.docx`, read section by section from its own XML.
    Docx(crate::DocxText),
    /// A `.xlsx`, read as the ranges of rows each sheet holds.
    Xlsx(crate::XlsxText),
    /// A `.pptx`, read slide by slide.
    Pptx(crate::PptxText),
    /// A native OpenDocument text, spreadsheet or presentation.
    Odf(crate::OdfText),
}

impl Document {
    /// Open one local document of a known format.
    pub fn open(
        path: &Path,
        format: DocumentFormat,
        cancel: &AtomicBool,
    ) -> Result<Self, DocumentError> {
        match format {
            DocumentFormat::Pdf => crate::PdfText::open(path, cancel).map(Self::Pdf),
            DocumentFormat::Docx => crate::DocxText::open(path, cancel).map(Self::Docx),
            DocumentFormat::Xlsx => crate::XlsxText::open(path, cancel).map(Self::Xlsx),
            DocumentFormat::Pptx => crate::PptxText::open(path, cancel).map(Self::Pptx),
            DocumentFormat::Odt | DocumentFormat::Ods | DocumentFormat::Odp => {
                crate::OdfText::open(path, format, cancel).map(Self::Odf)
            }
        }
    }

    /// True when this build can read this format at all.
    pub fn readable(format: DocumentFormat) -> bool {
        matches!(
            format,
            DocumentFormat::Pdf
                | DocumentFormat::Docx
                | DocumentFormat::Xlsx
                | DocumentFormat::Pptx
                | DocumentFormat::Odt
                | DocumentFormat::Ods
                | DocumentFormat::Odp
        )
    }

    /// The document this describes, with its revision.
    pub fn source(&self) -> &Source {
        match self {
            Self::Pdf(document) => document.source(),
            Self::Docx(document) => document.source(),
            Self::Xlsx(document) => document.source(),
            Self::Pptx(document) => document.source(),
            Self::Odf(document) => document.source(),
        }
    }

    /// What this document is divided into.
    pub fn unit(&self) -> LocationUnit {
        match self {
            Self::Pdf(_) => LocationUnit::Page,
            Self::Docx(_) => LocationUnit::Section,
            Self::Xlsx(_) => LocationUnit::SheetRange,
            Self::Pptx(_) => LocationUnit::Slide,
            Self::Odf(document) => document.unit(),
        }
    }

    /// How many units the document declares.
    pub fn units(&self) -> u32 {
        match self {
            Self::Pdf(document) => document.pages(),
            Self::Docx(document) => document.sections(),
            Self::Xlsx(document) => document.units(),
            Self::Pptx(document) => document.slides(),
            Self::Odf(document) => document.units(),
        }
    }

    /// Read one unit (1-based).
    pub fn unit_at(&self, number: u32, cancel: &AtomicBool) -> Result<Block, DocumentError> {
        match self {
            Self::Pdf(document) => document.page(number, cancel),
            Self::Docx(document) => document.section(number, cancel),
            Self::Xlsx(document) => document.unit(number, cancel),
            Self::Pptx(document) => document.slide(number, cancel),
            Self::Odf(document) => document.unit_at(number, cancel),
        }
    }

    /// Read a contiguous unit range and describe what was covered.
    pub fn extract(
        &self,
        first: u32,
        last: u32,
        cancel: &AtomicBool,
    ) -> Result<Extraction, DocumentError> {
        match self {
            Self::Pdf(document) => document.extract(first, last, cancel),
            Self::Docx(document) => document.extract(first, last, cancel),
            Self::Xlsx(document) => document.extract(first, last, cancel),
            Self::Pptx(document) => document.extract(first, last, cancel),
            Self::Odf(document) => document.extract(first, last, cancel),
        }
    }

    /// Bytes of text this document would deliver across all its units, when already extracted.
    ///
    /// A PDF extracts its pages on demand, so its text volume is unknown until each page has been
    /// read; saying so is more honest than reporting the container's size as if it were text.
    pub fn text_bytes(&self) -> Option<u64> {
        match self {
            Self::Pdf(_) => None,
            Self::Docx(document) => Some(document.text_bytes()),
            Self::Xlsx(document) => Some(document.text_bytes()),
            Self::Pptx(document) => Some(document.text_bytes()),
            Self::Odf(document) => Some(document.text_bytes()),
        }
    }
}

/// How much of a document one extraction actually covered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Coverage {
    /// Locations the run produced.
    pub extracted: u32,
    /// Locations the format declared, when it declared one.
    pub total: Option<u32>,
}

impl Coverage {
    /// True only when every declared location was extracted.
    ///
    /// A document with no declared total is never complete: an incomplete extraction must not
    /// become a complete-looking one because the total was unknown.
    pub fn complete(&self) -> bool {
        self.total.is_some_and(|total| total == self.extracted)
    }
}

/// A fact about the document that limits what any reader can conclude from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unsupported {
    /// No text layer was found anywhere in the document.
    ///
    /// The document very likely has content; it is not text this application can read without
    /// optical character recognition, which is deliberately a separate optional capability.
    OcrRequired,
    /// The document is encrypted, so nothing was read.
    Encrypted,
    /// A part of the document a reader would expect to see was not extracted.
    NotExtracted {
        /// What a reader would expect and did not receive.
        what: String,
    },
}

impl Unsupported {
    /// Localisation key naming the limitation.
    pub fn key(&self) -> &'static str {
        match self {
            Unsupported::OcrRequired => "viewer.document.ocr_required",
            Unsupported::Encrypted => "viewer.document.encrypted",
            Unsupported::NotExtracted { .. } => "viewer.document.not_extracted",
        }
    }
}

/// One contiguous piece of extracted content, with the place it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// Where in the document this came from.
    pub location: LogicalLocation,
    /// The text, exactly as the format's own reader produced it.
    pub text: String,
    /// Whether text was found.
    pub content: Content,
}

/// Everything one extraction produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extraction {
    /// The document and revision this describes.
    pub source: Source,
    /// The extracted pieces, in document order.
    pub blocks: Vec<Block>,
    /// How much of the document was covered.
    pub coverage: Coverage,
    /// What limits a reader's conclusions about this document.
    pub unsupported: Vec<Unsupported>,
}

impl Extraction {
    /// The whole extracted text, in document order.
    ///
    /// Blocks are separated by a blank line so a reader — and a model — can see where one location
    /// ends, which is the only structure this representation imposes on the text itself.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for block in &self.blocks {
            if block.content != Content::Text {
                continue;
            }
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(block.text.trim_end());
        }
        text
    }

    /// True when every declared location was extracted.
    pub fn complete(&self) -> bool {
        self.coverage.complete()
    }

    /// True when the document has no text this application can read without OCR.
    pub fn needs_ocr(&self) -> bool {
        self.unsupported.contains(&Unsupported::OcrRequired)
    }
}

/// Why a document could not be described or read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentError {
    /// A required optional program was not found on this machine.
    ///
    /// The program is named because a capability gap that does not say *what* is missing cannot be
    /// acted on: "reading this document is unavailable" is a dead end, while "the optional PDF text
    /// reader (poppler-utils) is not installed" tells the owner what to obtain.
    MissingTool {
        /// What is absent, which is what a surface reports and what a person has to obtain.
        component: Component,
    },
    /// The file was unavailable, not a regular file, or not this format.
    Input,
    /// The document exceeds the bounded input size.
    TooLarge,
    /// The document is encrypted.
    Encrypted,
    /// The document is malformed, or its reader rejected it.
    Malformed,
    /// The reader exceeded its deadline.
    Timeout,
    /// The caller cancelled the work.
    Cancelled,
    /// The document changed while it was being read.
    Changed,
    /// A private working copy of the document could not be made.
    ///
    /// This is the application's own environment failing — temporary storage unavailable, full or
    /// unwritable — and not a property of the document, which is why it is a different failure from
    /// [`Self::Input`]: the remedy is free space, not another file.
    WorkingCopy,
}

impl DocumentError {
    /// Localisation key naming the failure.
    pub fn key(&self) -> &'static str {
        match self {
            DocumentError::MissingTool { .. } => "viewer.document.missing_tool",
            DocumentError::Input => "viewer.document.input",
            DocumentError::TooLarge => "viewer.document.too_large",
            DocumentError::Encrypted => "viewer.document.encrypted",
            DocumentError::Malformed => "viewer.document.malformed",
            DocumentError::Timeout => "viewer.document.timeout",
            DocumentError::Cancelled => "viewer.document.cancelled",
            DocumentError::Changed => "viewer.document.changed",
            DocumentError::WorkingCopy => "viewer.document.working_copy",
        }
    }
}

/// A capability the document path needs and this machine does not have.
///
/// The distinction from [`DocumentError`] is what a surface does with it. An error explains one
/// failed run; a gap explains *what is missing from the installation*, which is a different
/// question and the only one the owner can act on. It is reported as a resolved fact — this
/// component, for this capability, with this remedy — rather than as an unexplained failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityGap {
    /// What is absent.
    pub component: Component,
    /// What cannot be done without it, in a form a surface localizes.
    pub capability: &'static str,
}

/// A component the document path can be missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Component {
    /// Poppler's text extractor and page lister, shipped together as `poppler-utils` on most
    /// distributions. It is optional: RCommander deliberately does not ship or link it.
    Poppler,
    /// An Office extraction capability gap reported by a caller.
    OfficeExtractor,
    /// Optical character recognition, needed only for documents with no text layer.
    Ocr,
}

impl Component {
    /// Localisation key naming the missing component.
    pub fn key(self) -> &'static str {
        match self {
            Component::Poppler => "viewer.gap.poppler",
            Component::OfficeExtractor => "viewer.gap.office",
            Component::Ocr => "viewer.gap.ocr",
        }
    }

    /// The package a person installs to obtain this component on each platform family.
    ///
    /// Advice, not an action: nothing here installs anything, and an install stays the owner's
    /// decision through whatever package manager they already use.
    pub fn obtain(self) -> &'static str {
        match (self, cfg!(windows)) {
            (Component::Poppler, true) => "viewer.gap.poppler.obtain.windows",
            (Component::Poppler, false) => "viewer.gap.poppler.obtain.unix",
            (Component::OfficeExtractor, _) => "viewer.gap.office.obtain",
            (Component::Ocr, _) => "viewer.gap.ocr.obtain",
        }
    }

    /// The package that provides this component, where there is one to name.
    ///
    /// Advice, never an action: nothing here installs anything.
    pub fn package(self) -> &'static str {
        match self {
            Component::Poppler => "poppler-utils",
            Component::OfficeExtractor => "office-extractor",
            Component::Ocr => "ocr-engine",
        }
    }
}

impl CapabilityGap {
    /// The gap a failed document operation implies, when it implies one.
    ///
    /// A missing program is a gap; an encrypted file is not, because nothing is missing from the
    /// installation and installing something would not help. Keeping that distinction here means a
    /// surface never offers to install software to solve a problem software cannot solve.
    pub fn of(error: &DocumentError) -> Option<Self> {
        match error {
            DocumentError::MissingTool { component } => Some(Self {
                component: *component,
                capability: "viewer.gap.capability.document_text",
            }),
            _ => None,
        }
    }
}

/// A document's identity plus cheap facts that detect it changing under a running extraction.
///
/// Metadata, not a second digest: comparing the length and modification time before and after each
/// location costs nothing and catches the case a re-read would otherwise attribute to the previous
/// revision. The digest in [`Source`] is what names the revision; this is what detects the change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    bytes: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    pub(crate) fn of(path: &Path) -> Result<Self, DocumentError> {
        let meta = path.metadata().map_err(|_| DocumentError::Input)?;
        Ok(Self {
            bytes: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    /// True when the file still looks exactly as it did when this stamp was taken.
    pub(crate) fn unchanged(&self, path: &Path) -> bool {
        match path.metadata() {
            Ok(meta) => meta.len() == self.bytes && meta.modified().ok() == self.modified,
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_location_is_a_place_and_carries_a_stable_identity() {
        let page = LogicalLocation::Page {
            number: 12,
            pages: 40,
        };
        assert_eq!(page.unit(), LocationUnit::Page);
        assert_eq!(page.number(), Some(12));
        assert_eq!(page.id(), "page-12");

        let sheet = LogicalLocation::SheetRange {
            sheet: "Sheet2".into(),
            first_cell: "A1".into(),
            last_cell: "F50".into(),
        };
        assert_eq!(sheet.unit(), LocationUnit::SheetRange);
        assert_eq!(sheet.number(), None);
        assert_eq!(sheet.id(), "Sheet2!A1:F50");

        let slide = LogicalLocation::Slide {
            number: 7,
            slides: 20,
        };
        assert_eq!(slide.unit(), LocationUnit::Slide);
        assert_eq!(slide.id(), "slide-7");

        let section = LogicalLocation::Section {
            number: 3,
            sections: 9,
            heading: Some("Methods".into()),
        };
        assert_eq!(section.unit(), LocationUnit::Section);
        assert_eq!(section.id(), "section-3");
    }

    /// Every location unit, format and failure has its own localisation key, so no surface has to
    /// invent a label and none of them can collide.
    #[test]
    fn every_vocabulary_has_its_own_key() {
        let keys = [
            LocationUnit::Page.key(),
            LocationUnit::Section.key(),
            LocationUnit::SheetRange.key(),
            LocationUnit::Slide.key(),
        ];
        assert_eq!(
            keys.len(),
            keys.iter().collect::<std::collections::BTreeSet<_>>().len()
        );
        for key in keys {
            assert!(key.starts_with("viewer.unit."), "{key}");
        }
        let formats = [
            DocumentFormat::Pdf,
            DocumentFormat::Docx,
            DocumentFormat::Odt,
            DocumentFormat::Xlsx,
            DocumentFormat::Ods,
            DocumentFormat::Pptx,
            DocumentFormat::Odp,
        ];
        let format_keys: std::collections::BTreeSet<_> =
            formats.iter().map(|format| format.key()).collect();
        assert_eq!(format_keys.len(), formats.len());
        let errors = [
            DocumentError::MissingTool {
                component: Component::Poppler,
            },
            DocumentError::Input,
            DocumentError::TooLarge,
            DocumentError::Encrypted,
            DocumentError::Malformed,
            DocumentError::Timeout,
            DocumentError::Cancelled,
            DocumentError::Changed,
            DocumentError::WorkingCopy,
        ];
        let error_keys: std::collections::BTreeSet<_> =
            errors.iter().map(|error| error.key()).collect();
        assert_eq!(error_keys.len(), errors.len());
        assert_eq!(
            Unsupported::OcrRequired.key(),
            "viewer.document.ocr_required"
        );
        // Encrypted is one word for one fact in both vocabularies.
        assert_eq!(Unsupported::Encrypted.key(), DocumentError::Encrypted.key());
    }

    /// Coverage is measured. A document whose total is unknown is never complete, and neither is one
    /// that produced fewer locations than it declared.
    #[test]
    fn coverage_is_never_assumed() {
        assert!(
            Coverage {
                extracted: 3,
                total: Some(3)
            }
            .complete()
        );
        assert!(
            !Coverage {
                extracted: 2,
                total: Some(3)
            }
            .complete()
        );
        assert!(
            !Coverage {
                extracted: 3,
                total: None
            }
            .complete(),
            "an unknown total is not a complete one"
        );
    }

    fn one_page_document(blocks: Vec<Block>, unsupported: Vec<Unsupported>) -> Extraction {
        Extraction {
            source: Source {
                path: PathBuf::from("doc.pdf"),
                bytes: 10,
                format: DocumentFormat::Pdf,
                revision: "sha256:00".into(),
            },
            blocks,
            coverage: Coverage {
                extracted: 1,
                total: Some(1),
            },
            unsupported,
        }
    }

    fn page(number: u32, text: &str, content: Content) -> Block {
        Block {
            location: LogicalLocation::Page { number, pages: 2 },
            text: text.into(),
            content,
        }
    }

    /// The joined text is the locations in order, separated so a reader can see the boundaries, and
    /// a location without text contributes nothing rather than a blank paragraph.
    #[test]
    fn the_whole_text_keeps_the_boundaries_between_locations() {
        let extraction = one_page_document(
            vec![
                page(1, "First page.\n", Content::Text),
                page(2, "", Content::NoText),
            ],
            Vec::new(),
        );
        assert_eq!(extraction.text(), "First page.");
        let both = one_page_document(
            vec![
                page(1, "First page.", Content::Text),
                page(2, "Second page.", Content::Text),
            ],
            Vec::new(),
        );
        assert_eq!(both.text(), "First page.\n\nSecond page.");
    }

    /// A document with no text layer is reported as needing OCR, not as an empty document.
    #[test]
    fn a_document_without_a_text_layer_says_ocr_is_required() {
        let scanned = one_page_document(
            vec![page(1, "", Content::NoText), page(2, "", Content::NoText)],
            vec![Unsupported::OcrRequired],
        );
        assert!(scanned.needs_ocr());
        assert_eq!(scanned.text(), "");
        // The locations still exist: the reader knows how long the document is even though it
        // cannot read it, which is the difference this variant exists for.
        assert_eq!(scanned.blocks.len(), 2);
        assert_eq!(
            scanned.blocks[0].location.id(),
            "page-1",
            "a page that produced no text is still a page"
        );
    }

    #[test]
    fn a_source_revision_names_the_exact_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, b"%PDF-1.4 content").unwrap();
        // "%PDF-1.4 content" is 16 bytes.
        let cancel = AtomicBool::new(false);
        let source =
            Source::read(&path, DocumentFormat::Pdf, 1024, &cancel).expect("a readable document");
        assert_eq!(source.bytes, 16);
        assert_eq!(source.format, DocumentFormat::Pdf);
        assert!(
            source.revision.starts_with("sha256:"),
            "{}",
            source.revision
        );
        // The same bytes produce the same revision; different bytes do not.
        let again = Source::read(&path, DocumentFormat::Pdf, 1024, &cancel).unwrap();
        assert_eq!(source.revision, again.revision);
        std::fs::write(&path, b"%PDF-1.4 differen").unwrap();
        let changed = Source::read(&path, DocumentFormat::Pdf, 1024, &cancel).unwrap();
        assert_ne!(source.revision, changed.revision);
    }

    #[test]
    fn a_document_over_the_bounded_size_is_refused_and_cancellation_stops_the_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.pdf");
        std::fs::write(&path, vec![b'x'; 4096]).unwrap();
        assert_eq!(
            Source::read(&path, DocumentFormat::Pdf, 1024, &AtomicBool::new(false)),
            Err(DocumentError::TooLarge)
        );
        assert_eq!(
            Source::read(&path, DocumentFormat::Pdf, 8192, &AtomicBool::new(true)),
            Err(DocumentError::Cancelled)
        );
        assert_eq!(
            Source::read(
                &dir.path().join("missing.pdf"),
                DocumentFormat::Pdf,
                8192,
                &AtomicBool::new(false)
            ),
            Err(DocumentError::Input)
        );
    }

    /// A missing component is a gap in the installation; a damaged or encrypted document is not.
    ///
    /// Offering to install software to solve a problem software cannot solve is the failure this
    /// distinction prevents.
    #[test]
    fn only_a_missing_component_is_reported_as_a_capability_gap() {
        let gap = CapabilityGap::of(&DocumentError::MissingTool {
            component: Component::Poppler,
        })
        .expect("a missing program is a gap");
        assert_eq!(gap.component, Component::Poppler);
        // The component travels with the error, so a zipped Office format is never reported as a
        // missing PDF reader: that would send the owner to install the wrong thing.
        let office = CapabilityGap::of(&DocumentError::MissingTool {
            component: Component::OfficeExtractor,
        })
        .expect("a gap");
        assert_eq!(office.component, Component::OfficeExtractor);
        assert_ne!(office.component.key(), gap.component.key());
        assert!(gap.capability.starts_with("viewer.gap.capability."));
        for error in [
            DocumentError::Encrypted,
            DocumentError::Malformed,
            DocumentError::TooLarge,
            DocumentError::Changed,
            DocumentError::Cancelled,
            DocumentError::Timeout,
            DocumentError::Input,
            DocumentError::WorkingCopy,
        ] {
            assert!(
                CapabilityGap::of(&error).is_none(),
                "{error:?} names no missing component"
            );
        }
        // Every component offers a remedy for this platform, and each names its own key.
        for component in [
            Component::Poppler,
            Component::OfficeExtractor,
            Component::Ocr,
        ] {
            assert!(component.key().starts_with("viewer.gap."));
            assert!(component.obtain().starts_with("viewer.gap."));
            assert_ne!(component.key(), component.obtain());
        }
        assert_ne!(Component::Poppler.key(), Component::Ocr.key());
    }

    /// A change to the file is detected from metadata, without re-reading it.
    #[test]
    fn a_stamp_detects_the_document_changing_under_a_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, b"%PDF-1.4").unwrap();
        let stamp = Stamp::of(&path).unwrap();
        assert!(stamp.unchanged(&path));
        std::fs::write(&path, b"%PDF-1.4 and more").unwrap();
        assert!(!stamp.unchanged(&path), "a longer file is a changed file");
        assert!(!stamp.unchanged(&dir.path().join("gone.pdf")));
    }
}
