//! Read an approved *document* by its own structure, not its bytes.
//!
//! This is the sibling of [`super::original`], and it exists because a PDF is not text. The byte
//! reader returns decoded bytes for any approved file, which for a PDF means a model receives a
//! stream of compressed object syntax and is invited to reason about it. That is both useless and
//! dishonest: the model was never shown the document, only its container.
//!
//! So a document is read through [`rc_viewer::Document`], the same extraction the preview uses, and
//! the tool answers in the vocabulary the document actually has: pages. Every result carries the
//! document's revision, the page numbers it covers, whether each page had a text layer, and an
//! explicit next page, so a finding is attributed to "page 12" of a named revision rather than to an
//! offset nobody can check.
//!
//! Three properties this module keeps:
//!
//! * **Only the documents the turn approved can be read.** The argument is an enum of the approved
//!   spellings, exactly as `read_selected_text` does, and anything else is refused.
//! * **A document is opened once per turn.** Unit reads reuse the opened [`Document`], so reading ten
//!   pages hashes the file once rather than ten times — and every page of one turn belongs to one
//!   revision or the read fails rather than silently re-attributing.
//! * **Nothing is fabricated.** A page with no text layer says so; a range with no text anywhere
//!   says the document needs OCR; a missing optional component is reported as a capability gap
//!   naming the package that provides it, never as an unexplained failure.

use super::OfferedTool;
use rc_core::capabilities::acquisition::CapabilityGoal;
use rc_core::mcptools::{Danger, ToolDefinition, ToolTrust};
use rc_runtime::document_analysis::UnitTextSpan;
use rc_viewer::{Block, Content, Document, DocumentError, DocumentFormat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub(super) const SERVER: &str = rc_runtime::native::BUILTIN_SERVER;
pub(super) const TOOL: &str = "read_document_units";

/// Largest page range one call may ask for.
///
/// A range is bounded by pages as well as by bytes: a model that asks for "the whole document" of a
/// nine-hundred-page manual is not making a request this application serves in one payload.
const MAX_UNITS_PER_CALL: u32 = 32;

/// Bytes of document text one call may return.
///
/// The same order as an ordinary bounded tool read: this is one payload the owner asked to see, not
/// a schedule of requests. A progressive reader raises its own ceiling when it owns the schedule.
pub(super) const MAX_CALL_BYTES: usize = 8 * 1024;

/// What a path's own bytes say it is, which is the only reliable answer.
///
/// The ZIP signature alone cannot distinguish the Office families. The extension selects a
/// candidate and the reader checks that the package holds the expected document content.
pub(crate) fn document_format(path: &Path) -> Option<DocumentFormat> {
    let mut head = [0u8; 8];
    let read = {
        use std::io::Read as _;
        let mut file = std::fs::File::open(path).ok()?;
        file.read(&mut head).ok()?
    };
    document_format_from_header(path, &head[..read])
}

pub(crate) fn captured_document_format(
    target: &rc_core::original_text::TextTarget,
    policy: &rc_core::policy::Policy,
    now: i64,
) -> Result<Option<DocumentFormat>, String> {
    let (header, len) = target.read_header(policy, now)?;
    Ok(document_format_from_header(target.path(), &header[..len]))
}

fn document_format_from_header(path: &Path, head: &[u8]) -> Option<DocumentFormat> {
    if head.starts_with(b"%PDF-") {
        return Some(DocumentFormat::Pdf);
    }
    if head.starts_with(b"PK\x03\x04") {
        let format = DocumentFormat::from_suffix(path.extension()?.to_str()?)?;
        return (format != DocumentFormat::Pdf).then_some(format);
    }
    None
}

/// One approved document, opened once so unit reads do not re-hash it.
struct Approved {
    /// The spelling the model was given.
    spelling: String,
    /// Shared with the application's own schedule when it opened the document itself, so the two
    /// readers are the same extraction and not two of them.
    document: Arc<Document>,
}

impl std::fmt::Debug for Approved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Approved")
            .field("spelling", &self.spelling)
            .field("units", &self.document.units())
            .finish()
    }
}

/// The documents of one turn, and the ones that could not be opened.
///
/// An unopenable document is remembered with its reason rather than dropped. A model told the file
/// does not exist would try another spelling; a model told the optional component is missing can say
/// what the owner has to install.
#[derive(Debug, Default)]
pub(super) struct ApprovedDocuments {
    open: BTreeMap<String, Arc<Approved>>,
    unopenable: BTreeMap<String, DocumentError>,
    max_bytes: usize,
    /// Tool calls can name a cursor. The progressive scheduler still requests complete units.
    allow_fragments: bool,
    /// Only the application's own progressive reader may request the whole extracted document.
    allow_whole: bool,
}

impl ApprovedDocuments {
    /// Open every document among `targets`, and keep the rest out of this reader.
    ///
    /// `targets` is `(spelling, path)` for the turn's approved sources; only the ones whose own
    /// bytes are a container are opened here.
    pub(super) fn classify(targets: &[(String, PathBuf)]) -> Self {
        let cancel = AtomicBool::new(false);
        let mut documents = Self {
            open: BTreeMap::new(),
            unopenable: BTreeMap::new(),
            max_bytes: MAX_CALL_BYTES,
            allow_fragments: true,
            allow_whole: false,
        };
        for (spelling, path) in targets {
            let Some(format) = document_format(path) else {
                continue;
            };
            // `Document::open` is the one place that knows which formats this build can read, and it
            // refuses the rest with the missing component's own name instead of failing on the file.
            match Document::open(path, format, &cancel) {
                Ok(document) => {
                    documents.open.insert(
                        spelling.clone(),
                        Arc::new(Approved {
                            spelling: spelling.clone(),
                            document: Arc::new(document),
                        }),
                    );
                }
                Err(error) => {
                    documents.unopenable.insert(spelling.clone(), error);
                }
            }
        }
        documents
    }

    /// The same reader for a document the application has already opened.
    ///
    /// The progressive analysis opens a document once per turn and reuses it for every page range; a
    /// second open would hash the file again on the path the owner is waiting on. `max_bytes` is the
    /// caller's own ceiling, which is what lets a schedule of requests carry more text than the
    /// single payload the model-facing tool is bounded to.
    pub(super) fn from_open(spelling: String, document: Arc<Document>, max_bytes: usize) -> Self {
        let mut open = BTreeMap::new();
        open.insert(spelling.clone(), Arc::new(Approved { spelling, document }));
        Self {
            open,
            unopenable: BTreeMap::new(),
            max_bytes,
            allow_fragments: false,
            allow_whole: true,
        }
    }

    /// True when the turn approved at least one document, openable or not.
    pub(super) fn is_empty(&self) -> bool {
        self.open.is_empty() && self.unopenable.is_empty()
    }

    /// Every approved spelling, in a stable order.
    fn spellings(&self) -> Vec<String> {
        self.open
            .keys()
            .chain(self.unopenable.keys())
            .cloned()
            .collect()
    }

    /// What the units of this turn's documents are called, for the tool description.
    ///
    /// A model told "read pages" while holding a Word file will ask for pages. The description says
    /// which unit each format is read in, so the request it builds is the one this reader serves.
    fn units_named(&self) -> String {
        let mut nouns: Vec<&'static str> = Vec::new();
        for approved in self.open.values() {
            let noun = match approved.document.unit() {
                rc_viewer::LocationUnit::Page => "pages",
                rc_viewer::LocationUnit::Section => "sections",
                rc_viewer::LocationUnit::Slide => "slides",
                rc_viewer::LocationUnit::SheetRange => "sheet ranges",
            };
            if !nouns.contains(&noun) {
                nouns.push(noun);
            }
        }
        match nouns.as_slice() {
            [] => "a document this build cannot read".to_string(),
            [one] => format!("documents read in {one}"),
            many => format!("documents read in {}", many.join(" and ")),
        }
    }

    /// The tool offered for these documents, or `None` when the turn approved none.
    pub(super) fn offered(&self) -> Option<OfferedTool> {
        if self.is_empty() {
            return None;
        }
        // The unit is the document's, so the description names both what this turn holds and what
        // the tool returns: a PDF is read in pages, a Word file in sections, and the model is told
        // which before it asks for a range.
        let units = self.units_named();
        let description = format!(
            "Read a selected document by path. This turn holds {units}; positions are 1-based. \
             Omit last_unit for one unit. Each call returns at most 32 units and 8192 bytes of text. \
             A long unit is returned in `fragment` with UTF-8 byte offsets within its extracted \
             text. Pass next_cursor as cursor with the same path until that unit ends. Then \
             continue at next_unit. Cite the unit, any fragment offsets and the revision. Claim a \
             unit read only after receiving its entire text. A unit with has_text=false has no \
             extractable text. Read-only, local only."
        );
        Some(OfferedTool {
            offered_name: format!("{SERVER}__{TOOL}"),
            server: SERVER.into(),
            tool: TOOL.into(),
            // The user selected this document. The transport still checks the exact spelling and
            // the extraction still checks the revision, and the result stays in this conversation.
            trust: ToolTrust::Allow,
            danger: Some(Danger::ReadOnly),
            reaches_network: false,
            description,
            definition: ToolDefinition {
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "enum": self.spellings()
                        },
                        "first_unit": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "First unit of the range, 1-based. Omit on the first call."
                        },
                        "last_unit": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Last unit of the range; omit for a single unit. Capped at 32 units and 8192 bytes."
                        },
                        "cursor": {
                            "type": "object",
                            "description": "Copy next_cursor from the previous result. Omit first_unit and last_unit.",
                            "properties": {
                                "path": { "type": "string" },
                                "unit": { "type": "integer", "minimum": 1 },
                                "byte_offset": { "type": "integer", "minimum": 1 },
                                "revision": { "type": "string" }
                            },
                            "required": ["path", "unit", "byte_offset", "revision"],
                            "additionalProperties": false
                        }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                })
                .to_string(),
                fingerprint: "builtin-document-text-v3".into(),
            },
            configuration: None,
        })
    }

    /// Answer one `read_document_units` call.
    pub(super) fn call(&self, tool: &str, arguments: &Value) -> Result<Value, String> {
        if tool != TOOL {
            return Err("Only the exact approved documents may be read.".into());
        }
        let args = arguments
            .as_object()
            .ok_or("Expected an object for document reading.")?;
        let spelling = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or("Name one of the approved documents with `path`.")?;
        let whole = args.get("whole").and_then(Value::as_bool).unwrap_or(false);
        if args.keys().any(|key| {
            !matches!(
                key.as_str(),
                "path" | "first_unit" | "last_unit" | "cursor" | "whole"
            )
        }) || (whole
            && (args.contains_key("first_unit")
                || args.contains_key("last_unit")
                || args.contains_key("cursor")
                || !self.allow_whole))
        {
            return Err("Unsupported document-reading argument.".into());
        }
        if whole {
            return self.read_whole(spelling);
        }
        if let Some(cursor) = args.get("cursor") {
            if !self.allow_fragments
                || args.contains_key("first_unit")
                || args.contains_key("last_unit")
            {
                return Err(
                    "A document cursor must be used on its own with the document path.".into(),
                );
            }
            let cursor: UnitCursor = serde_json::from_value(cursor.clone())
                .map_err(|_| "Copy the continuation cursor from the document result.")?;
            if cursor.unit == 0 || cursor.byte_offset == 0 {
                return Err("A continuation must name a unit and a positive text offset.".into());
            }
            self.read(spelling, cursor.unit, cursor.unit, Some(cursor))
        } else {
            let first = unit_argument(args.get("first_unit"), 1)?;
            let wanted = unit_argument(args.get("last_unit"), first)?;
            self.read(spelling, first, wanted, None)
        }
    }

    /// Read the complete extracted text of one approved document for whole-source-first
    /// analysis. This path is never offered to a model-facing tool call (`allow_whole` is
    /// false there), keeps the document's own unit labels and revision, and still enforces
    /// the finite extracted-text safety ceiling of the application-owned reader.
    fn read_whole(&self, spelling: &str) -> Result<Value, String> {
        let Some(approved) = self.open.get(spelling) else {
            return match self.unopenable.get(spelling) {
                Some(error) => Err(describe(error)),
                None => Err("Only the exact approved documents may be read.".into()),
            };
        };
        let document = approved.document.as_ref();
        let total = document.units();
        if total == 0 {
            return Err("The document declares no units to read.".into());
        }
        let cancel = AtomicBool::new(false);
        let mut units = Vec::new();
        let mut bytes = 0usize;
        for number in 1..=total {
            let block = document
                .unit_at(number, &cancel)
                .map_err(|error| describe(&error))?;
            bytes = bytes.saturating_add(block.text.len());
            if bytes > self.max_bytes {
                return Err("THE_WHOLE_DOCUMENT_EXCEEDS_THE_APPLICATION_READ_CEILING".into());
            }
            units.push(ReadUnit {
                number,
                name: block.location.name(),
                text: block.text,
                has_text: block.content == Content::Text,
            });
        }
        let no_text_layer = units.iter().all(|unit| !unit.has_text);
        let read = UnitRead {
            path: approved.spelling.clone(),
            format: document.source().format,
            unit: document.unit(),
            revision: document.source().revision.clone(),
            total,
            first: 1,
            last: total,
            units,
            text_bytes: bytes,
            maximum_bytes: self.max_bytes,
            truncated: false,
            next_unit: None,
            no_text_layer,
        };
        Ok(read.to_json())
    }

    /// Read a unit range, in the vocabulary a caller can act on.
    ///
    /// This is the one reader behind both callers: the model-facing tool that answers in JSON, and
    /// the application's own progressive schedule, which needs the units themselves so it can choose
    /// the largest range that fits its request. Extraction, the unit cap, the byte bound and the
    /// revision check live here so neither caller can be more permissive than the other.
    fn read(
        &self,
        spelling: &str,
        first: u32,
        wanted: u32,
        cursor: Option<UnitCursor>,
    ) -> Result<Value, String> {
        let Some(approved) = self.open.get(spelling) else {
            return match self.unopenable.get(spelling) {
                Some(error) => Err(describe(error)),
                // Not an approved spelling at all: the model named a document it was not given.
                None => Err("Only the exact approved documents may be read.".into()),
            };
        };
        let document = approved.document.as_ref();
        if let Some(cursor) = &cursor {
            if cursor.path != approved.spelling {
                return Err("The continuation cursor belongs to another selected document.".into());
            }
            if cursor.revision != document.source().revision {
                return Err(describe(&DocumentError::Changed));
            }
        }
        let unit = document.unit();
        let noun = unit_noun(unit);
        let total = document.units();
        if first > total {
            return Err(format!(
                "First {noun} must be between 1 and {total}, the document's own count."
            ));
        }
        if wanted < first {
            return Err(format!("Last {noun} cannot be before the first one."));
        }
        let ceiling = wanted.min(first.saturating_add(MAX_UNITS_PER_CALL - 1));
        let cancel = AtomicBool::new(false);
        let mut units = Vec::new();
        let mut bytes = 0usize;
        let mut next_unit = None;
        for number in first..=ceiling.min(total) {
            let block = document
                .unit_at(number, &cancel)
                .map_err(|error| describe(&error))?;
            if !units.is_empty() && bytes + block.text.len() > self.max_bytes {
                next_unit = Some(number);
                break;
            }
            if let Some(cursor) = &cursor {
                return approved.fragment(
                    number,
                    wanted,
                    &block,
                    cursor.byte_offset,
                    self.max_bytes,
                );
            }
            if block.text.len() > self.max_bytes {
                if self.allow_fragments {
                    return approved.fragment(number, wanted, &block, 0, self.max_bytes);
                }
                // The application's progressive scheduler assembles its own request and slices an
                // oversized unit into bounded fragments. It needs the unit's full extracted text to
                // measure the fragments; the viewer's per-unit cap bounds it, and the request the
                // scheduler builds stays inside its own room.
                bytes += block.text.len();
                units.push(ReadUnit {
                    number,
                    name: block.location.name(),
                    text: block.text,
                    has_text: block.content == Content::Text,
                });
                next_unit = (number < total).then_some(number.saturating_add(1));
                break;
            }
            bytes += block.text.len();
            units.push(ReadUnit {
                number,
                name: block.location.name(),
                text: block.text,
                has_text: block.content == Content::Text,
            });
        }
        // A range cut short by the unit cap still has a next one even when the bytes fitted.
        let covered_to = units.last().map_or(first, |unit| unit.number);
        // A call that stopped before the end always says where the next one starts, whatever stopped
        // it: the model asked for a bounded reader, and a reader with no next pointer cannot be
        // continued.
        let next_unit = next_unit.or(if covered_to < total {
            Some(covered_to + 1)
        } else {
            None
        });
        // A range that produced no text at all is the one case where the model must be told the
        // *document* may not be text at all, rather than concluding from silence that it is empty.
        let no_text_layer = units.iter().all(|unit| !unit.has_text);
        Ok(UnitRead {
            path: approved.spelling.clone(),
            format: document.source().format,
            unit,
            revision: document.source().revision.clone(),
            total,
            first,
            last: covered_to,
            units,
            text_bytes: bytes,
            maximum_bytes: self.max_bytes,
            truncated: covered_to < wanted.min(total),
            next_unit,
            no_text_layer,
        }
        .to_json())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UnitCursor {
    path: String,
    unit: u32,
    byte_offset: usize,
    revision: String,
}

impl Approved {
    fn fragment(
        &self,
        number: u32,
        wanted: u32,
        block: &Block,
        start: usize,
        maximum: usize,
    ) -> Result<Value, String> {
        let span = UnitTextSpan::bounded(&block.text, start, maximum)
            .ok_or("The cursor must point to a UTF-8 boundary within the unit text.")?;
        let document = &self.document;
        let revision = &document.source().revision;
        let total_units = document.units();
        let remaining = span.end < span.total;
        let cursor = remaining.then(|| UnitCursor {
            path: self.spelling.clone(),
            unit: number,
            byte_offset: span.end,
            revision: revision.clone(),
        });
        Ok(json!({
            "path": self.spelling,
            "format": document.source().format.suffix(),
            "unit": unit_noun(document.unit()),
            "revision": revision,
            "units_total": total_units,
            "first_unit": number,
            "last_unit": null,
            "units": [],
            "fragment": {
                "unit": number,
                "name": block.location.name(),
                "start_byte": span.start,
                "end_byte": span.end,
                "total_bytes": span.total,
                "text": &block.text[span.start..span.end],
            },
            "text_bytes": span.end - span.start,
            "maximum_bytes": maximum,
            "truncated": remaining || number < wanted.min(total_units),
            "next_cursor": cursor,
            "next_unit": (!remaining && number < total_units).then_some(number.saturating_add(1)),
            "eof": !remaining && number == total_units,
            "no_text_layer": false,
            "unsupported": [],
        }))
    }
}

/// The noun one unit of this document is called, for the sentences a model reads.
fn unit_noun(unit: rc_viewer::LocationUnit) -> &'static str {
    match unit {
        rc_viewer::LocationUnit::Page => "page",
        rc_viewer::LocationUnit::Section => "section",
        rc_viewer::LocationUnit::SheetRange => "sheet range",
        rc_viewer::LocationUnit::Slide => "slide",
    }
}

/// One unit of a read range: its position, the document's name for it, its text, and whether it
/// carried any text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReadUnit {
    pub number: u32,
    /// The document's own name for this place — a section heading, a cell range — when it has one.
    pub name: Option<String>,
    pub text: String,
    pub has_text: bool,
}

impl ReadUnit {
    /// Bytes of text this unit carries.
    pub(crate) fn bytes(&self) -> usize {
        self.text.len()
    }
}

/// A unit range as it was actually read, with everything a schedule needs to continue.
///
/// The typed form exists so the application's own reader never has to parse the model-facing JSON to
/// find out which units it received: a caller that re-reads its own answer through a second
/// representation can disagree with itself, and here that would mean committing a range it did not
/// read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UnitRead {
    pub path: String,
    /// The format the range was read from, which decides the unit below.
    pub format: DocumentFormat,
    /// What one position in this range is: a page, a section, a slide, a sheet range.
    pub unit: rc_viewer::LocationUnit,
    /// The document revision these units came from.
    pub revision: String,
    pub total: u32,
    pub first: u32,
    pub last: u32,
    pub units: Vec<ReadUnit>,
    pub text_bytes: usize,
    pub maximum_bytes: usize,
    pub truncated: bool,
    pub next_unit: Option<u32>,
    pub no_text_layer: bool,
}

impl UnitRead {
    /// The same facts in the shape the model-facing tool returns.
    pub(crate) fn to_json(&self) -> Value {
        // OCR is advice about a *scan*: a page that is a picture of a page. A word-processing
        // document with no text is an empty document, and telling the owner to OCR it would send
        // them to install an engine for a problem they do not have.
        let needs_ocr = self.no_text_layer && self.format == DocumentFormat::Pdf;
        let unsupported: &[&str] = if needs_ocr {
            &["viewer.document.ocr_required"]
        } else {
            &[]
        };
        let mut result = json!({
            "path": self.path,
            "format": self.format.suffix(),
            "unit": unit_noun(self.unit),
            "revision": self.revision,
            "units_total": self.total,
            "first_unit": self.first,
            "last_unit": self.last,
            "units": self
                .units
                .iter()
                .map(|unit| json!({
                    "unit": unit.number,
                    "name": unit.name,
                    "text": unit.text,
                    "has_text": unit.has_text,
                }))
                .collect::<Vec<_>>(),
            "text_bytes": self.text_bytes,
            "maximum_bytes": self.maximum_bytes,
            // True when the call returned less than the range it was asked for, which is the only
            // reading a caller can act on: units remaining past the asked range is `next_unit`'s
            // business, not a truncation of this call.
            "truncated": self.truncated,
            "next_unit": self.next_unit,
            "eof": self.last >= self.total,
            "no_text_layer": self.no_text_layer,
            "unsupported": unsupported,
        });
        if needs_ocr && let Some(offer) = CapabilityGoal::PdfOcr.offer() {
            result["manual_acquisition"] = json!(offer);
        }
        result
    }

    /// Read back from the tool's own JSON, for the application's broker-routed call.
    pub(crate) fn from_json(value: &Value) -> Result<Self, String> {
        let list = value
            .get("units")
            .and_then(Value::as_array)
            .ok_or("The document reader returned no unit list.")?;
        let mut units = Vec::with_capacity(list.len());
        for unit in list {
            let number = unit
                .get("unit")
                .and_then(Value::as_u64)
                .and_then(|number| u32::try_from(number).ok())
                .ok_or("The document reader returned a unit without a position.")?;
            let text = unit
                .get("text")
                .and_then(Value::as_str)
                .ok_or("The document reader returned a unit without text.")?;
            let has_text = unit
                .get("has_text")
                .and_then(Value::as_bool)
                .unwrap_or(!text.is_empty());
            let name = unit
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map(str::to_string);
            units.push(ReadUnit {
                number,
                name,
                text: text.to_owned(),
                has_text,
            });
        }
        let number = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_u64)
                .and_then(|number| u32::try_from(number).ok())
        };
        let format = value
            .get("format")
            .and_then(Value::as_str)
            .and_then(DocumentFormat::from_suffix)
            .ok_or("The document reader returned no format.")?;
        let unit = match value.get("unit").and_then(Value::as_str) {
            Some("page") => rc_viewer::LocationUnit::Page,
            Some("section") => rc_viewer::LocationUnit::Section,
            Some("slide") => rc_viewer::LocationUnit::Slide,
            Some("sheet range") => rc_viewer::LocationUnit::SheetRange,
            other => {
                return Err(format!(
                    "The document reader returned no unit (saw {other:?})."
                ));
            }
        };
        Ok(Self {
            path: value
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            format,
            unit,
            revision: value
                .get("revision")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            total: number("units_total").ok_or("The document reader returned no unit count.")?,
            first: number("first_unit").ok_or("The document reader returned no first unit.")?,
            last: number("last_unit").ok_or("The document reader returned no last unit.")?,
            units,
            text_bytes: value
                .get("text_bytes")
                .and_then(Value::as_u64)
                .unwrap_or_default() as usize,
            maximum_bytes: value
                .get("maximum_bytes")
                .and_then(Value::as_u64)
                .unwrap_or_default() as usize,
            truncated: value
                .get("truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            next_unit: number("next_unit"),
            no_text_layer: value
                .get("no_text_layer")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

/// One 1-based unit argument, or the stated default./// One 1-based unit argument, or the stated default.
fn unit_argument(value: Option<&Value>, default: u32) -> Result<u32, String> {
    let Some(value) = value else {
        return Ok(default);
    };
    value
        .as_u64()
        .and_then(|page| u32::try_from(page).ok())
        .filter(|page| *page > 0)
        .ok_or_else(|| "Pages are whole numbers counting from 1.".to_string())
}

/// A refusal the model can act on: what would have to change, not only that something failed.
pub(super) fn describe(error: &DocumentError) -> String {
    match rc_viewer::CapabilityGap::of(error) {
        Some(gap) => format!(
            "This document cannot be read: the optional component {} is not installed, so reading \
             documents is unavailable on this computer.",
            gap.component.key()
        ),
        None => format!("The document could not be read: {}.", error.key()),
    }
}

/// The synthetic PDF the tests write, exposed to the sibling test that asserts the production offer.
#[cfg(test)]
pub(super) fn pdf_fixture_for_tests(text: Option<&str>, pages: u32) -> Vec<u8> {
    tests::synthetic_pdf(text, pages)
}

/// A multi-page document whose pages carry different text, for the analysis tests.
#[cfg(test)]
pub(crate) fn synthetic_pdf_pages(texts: &[&str]) -> Vec<u8> {
    tests::synthetic_pdf_pages(texts)
}

/// A word-processing document whose headings open sections with their own text, for the analysis
/// tests.
#[cfg(test)]
pub(crate) fn synthetic_docx_sections(sections: &[(&str, &str)]) -> Vec<u8> {
    tests::synthetic_docx_sections(sections)
}

/// A workbook whose sheets carry rows of tab-separated values, for the analysis tests.
#[cfg(test)]
pub(crate) fn synthetic_xlsx_sheets(sheets: &[(&str, &str)]) -> Vec<u8> {
    tests::synthetic_xlsx_sheets(sheets)
}

/// A presentation whose slides carry a title and a body, for the analysis tests.
#[cfg(test)]
pub(crate) fn synthetic_pptx_slides(slides: &[(Option<&str>, &str)]) -> Vec<u8> {
    tests::synthetic_pptx_slides(slides)
}

/// The spreadsheet's own name for a column number, for the workbook fixture.
#[cfg(test)]
pub(crate) fn synthetic_column_letters(mut column: u32) -> String {
    let mut letters = Vec::new();
    while column > 0 {
        letters.push(b'A' + ((column - 1) % 26) as u8);
        column = (column - 1) / 26;
    }
    letters.reverse();
    String::from_utf8(letters).unwrap_or_default()
}

#[cfg(test)]
pub(super) fn poppler_on_path() -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    ["pdftotext", "pdfinfo"].into_iter().all(|program| {
        let name = format!("{program}{}", std::env::consts::EXE_SUFFIX);
        std::env::split_paths(&path).any(|dir| dir.is_absolute() && dir.join(&name).is_file())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic PDF with `pages` pages, the first carrying `text` and the rest carrying no text
    /// layer at all. Written by hand so the fixture is readable and its cross-reference table is
    /// computed from real byte offsets rather than repaired by the reader.
    pub(super) fn synthetic_pdf(text: Option<&str>, pages: u32) -> Vec<u8> {
        synthetic_pdf_with(text, pages, false)
    }

    /// The same, with the text on every page rather than only the first.
    fn synthetic_pdf_all(text: Option<&str>, pages: u32) -> Vec<u8> {
        synthetic_pdf_with(text, pages, true)
    }

    /// A synthetic Word document: one section per `(heading, body)` pair, written through the ZIP
    /// writer so the fixture is the same shape as a real container and says what it contains.
    pub(crate) fn synthetic_docx_sections(sections: &[(&str, &str)]) -> Vec<u8> {
        use std::io::Write;
        let mut body = String::new();
        for (heading, text) in sections {
            if !heading.is_empty() {
                body.push_str(&format!(
                    "<w:p><w:pPr><w:pStyle w:val=\"Heading1\"/></w:pPr>\
                     <w:r><w:t>{heading}</w:t></w:r></w:p>"
                ));
            }
            for paragraph in text.split('\n') {
                if paragraph.is_empty() {
                    continue;
                }
                body.push_str(&format!(
                    "<w:p><w:r><w:t xml:space=\"preserve\">{paragraph}</w:t></w:r></w:p>"
                ));
            }
        }
        let document = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
             <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
             <w:body>{body}</w:body></w:document>"
        );
        let mut out = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut out);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, content) in [
                ("[Content_Types].xml", "<Types/>"),
                ("word/document.xml", document.as_str()),
            ] {
                writer.start_file(name, options).unwrap();
                writer.write_all(content.as_bytes()).unwrap();
            }
            writer.finish().unwrap();
        }
        out.into_inner()
    }

    /// A synthetic workbook: one sheet per `(name, rows)` pair, where each row is a line of
    /// tab-separated values. Values are written as inline strings, which is what a workbook saved
    /// without a shared-string table looks like.
    pub(crate) fn synthetic_xlsx_sheets(sheets: &[(&str, &str)]) -> Vec<u8> {
        use std::io::Write;
        let listed: String = sheets
            .iter()
            .enumerate()
            .map(|(index, (name, _))| {
                format!(
                    "<sheet name=\"{name}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
                    index + 1,
                    index + 1
                )
            })
            .collect();
        let rels: String = sheets
            .iter()
            .enumerate()
            .map(|(index, _)| {
                format!(
                    "<Relationship Id=\"rId{}\" Target=\"worksheets/sheet{}.xml\"/>",
                    index + 1,
                    index + 1
                )
            })
            .collect();
        let mut members: Vec<(String, String)> = vec![
            ("[Content_Types].xml".into(), "<Types/>".into()),
            (
                "xl/workbook.xml".into(),
                format!(
                    "<workbook xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\
                     <sheets>{listed}</sheets></workbook>"
                ),
            ),
            (
                "xl/_rels/workbook.xml.rels".into(),
                format!("<Relationships>{rels}</Relationships>"),
            ),
        ];
        for (index, (_, rows)) in sheets.iter().enumerate() {
            let mut data = String::new();
            for (row_index, line) in rows.lines().filter(|line| !line.is_empty()).enumerate() {
                let number = row_index + 1;
                let mut row = format!("<row r=\"{number}\">");
                for (column, value) in line.split('\t').enumerate() {
                    if value.is_empty() {
                        continue;
                    }
                    let letters = super::synthetic_column_letters(column as u32 + 1);
                    // A number stays a number; anything else is an inline string.
                    if value.parse::<f64>().is_ok() {
                        row.push_str(&format!("<c r=\"{letters}{number}\"><v>{value}</v></c>"));
                    } else {
                        row.push_str(&format!(
                            "<c r=\"{letters}{number}\" t=\"inlineStr\"><is><t>{value}</t></is></c>"
                        ));
                    }
                }
                row.push_str("</row>");
                data.push_str(&row);
            }
            members.push((
                format!("xl/worksheets/sheet{}.xml", index + 1),
                format!("<worksheet><sheetData>{data}</sheetData></worksheet>"),
            ));
        }
        let borrowed: Vec<(&str, &str)> = members
            .iter()
            .map(|(name, body)| (name.as_str(), body.as_str()))
            .collect();
        let mut out = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut out);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, body) in borrowed {
                writer.start_file(name, options).unwrap();
                writer.write_all(body.as_bytes()).unwrap();
            }
            writer.finish().unwrap();
        }
        out.into_inner()
    }

    /// A synthetic presentation: one slide per `(title, body)` pair, listed by the presentation part
    /// in that order while the members are named in reverse — so a reader that sorted by file name
    /// would report the slides backwards.
    pub(crate) fn synthetic_pptx_slides(slides: &[(Option<&str>, &str)]) -> Vec<u8> {
        use std::io::Write;
        let listed: String = slides
            .iter()
            .enumerate()
            .map(|(index, _)| {
                format!(
                    "<p:sldId id=\"{}\" r:id=\"rId{}\"/>",
                    256 + index,
                    index + 1
                )
            })
            .collect();
        let rels: String = slides
            .iter()
            .enumerate()
            .map(|(index, _)| {
                let member = slides.len() - index;
                format!(
                    "<Relationship Id=\"rId{}\" Target=\"slides/slide{member}.xml\"/>",
                    index + 1
                )
            })
            .collect();
        let mut members: Vec<(String, String)> = vec![
            ("[Content_Types].xml".into(), "<Types/>".into()),
            (
                "ppt/presentation.xml".into(),
                format!("<p:presentation><p:sldIdLst>{listed}</p:sldIdLst></p:presentation>"),
            ),
            (
                "ppt/_rels/presentation.xml.rels".into(),
                format!("<Relationships>{rels}</Relationships>"),
            ),
        ];
        for (index, (title, body)) in slides.iter().enumerate() {
            let member = slides.len() - index;
            let mut shapes = String::new();
            if let Some(title) = title {
                shapes.push_str(&format!(
                    "<p:sp><p:nvSpPr><p:nvPr><p:ph type=\"title\"/></p:nvPr></p:nvSpPr>\
                     <p:txBody><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:txBody></p:sp>"
                ));
            }
            for line in body.lines().filter(|line| !line.is_empty()) {
                shapes.push_str(&format!(
                    "<p:sp><p:nvSpPr><p:nvPr/></p:nvSpPr><p:txBody>\
                     <a:p><a:r><a:t>{line}</a:t></a:r></a:p></p:txBody></p:sp>"
                ));
            }
            members.push((
                format!("ppt/slides/slide{member}.xml"),
                format!("<p:sld>{shapes}</p:sld>"),
            ));
        }
        let borrowed: Vec<(&str, &str)> = members
            .iter()
            .map(|(name, body)| (name.as_str(), body.as_str()))
            .collect();
        let mut out = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut out);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, body) in borrowed {
                writer.start_file(name, options).unwrap();
                writer.write_all(body.as_bytes()).unwrap();
            }
            writer.finish().unwrap();
        }
        out.into_inner()
    }

    /// A document whose pages carry different text, one content stream per page.
    ///
    /// A page reader is only proved by a document in which each page says something the others do
    /// not: a fixture that repeats one string cannot show which page a finding came from.
    pub(crate) fn synthetic_pdf_pages(texts: &[&str]) -> Vec<u8> {
        let page_first = 3u32;
        let pages = texts.len() as u32;
        let first_content = page_first + pages;
        let font_id = first_content + pages;
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {pages} >>",
                (0..pages)
                    .map(|index| format!("{} 0 R", page_first + index))
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
        ];
        for index in 0..pages {
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents {} 0 R /Resources << /Font << /F1 {font_id} 0 R >> /ProcSet [/PDF /Text] >> >>",
                first_content + index
            ));
        }
        for text in texts {
            let escaped = text
                .replace('\\', "\\\\")
                .replace('(', "\\(")
                .replace(')', "\\)");
            let mut stream = String::from("BT /F1 10 Tf 12 TL 20 780 Td ");
            let mut rest = escaped.as_str();
            while !rest.is_empty() {
                let mut end = rest.len().min(64);
                while !rest.is_char_boundary(end) {
                    end -= 1;
                }
                let (line, tail) = rest.split_at(end);
                stream.push_str(&format!("({line}) Tj T* "));
                rest = tail;
            }
            stream.push_str("ET");
            objects.push(format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ));
        }
        objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());
        assemble(objects)
    }

    /// One valid PDF from a list of object bodies, with a cross-reference table computed from the
    /// real byte offsets.
    fn assemble(objects: Vec<String>) -> Vec<u8> {
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{body}\nendobj\n", index + 1));
        }
        let xref = out.len();
        out.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objects.len() + 1
        ));
        for offset in &offsets {
            out.push_str(&format!("{offset:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        ));
        out.into_bytes()
    }

    fn synthetic_pdf_with(text: Option<&str>, pages: u32, text_on_every_page: bool) -> Vec<u8> {
        let page_first = 3u32;
        // One shared content stream and one font after the pages: a page list may reference the same
        // content object, so the fixture needs no per-page stream to be a valid document.
        let content_id = page_first + pages;
        let font_id = content_id + 1;
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {pages} >>",
                (0..pages)
                    .map(|index| format!("{} 0 R", page_first + index))
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
        ];
        for index in 0..pages {
            if (index == 0 || text_on_every_page) && text.is_some() {
                objects.push(format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents {content_id} 0 R /Resources << /Font << /F1 {font_id} 0 R >> /ProcSet [/PDF /Text] >> >>"
                ));
            } else {
                objects.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] >>".to_string());
            }
        }
        // Laid out as wrapped lines inside an A4 page rather than one very long line: Poppler's text
        // output follows the page's own geometry, so a single 2 200-character line is not what a real
        // document looks like and is not what a page reader should be measured on.
        let stream = text.map_or_else(
            || "BT /F1 10 Tf 20 780 Td () Tj ET".to_string(),
            |text| {
                let escaped = text
                    .replace('\\', "\\\\")
                    .replace('(', "\\(")
                    .replace(')', "\\)");
                let mut stream = String::from("BT /F1 10 Tf 12 TL 20 780 Td ");
                let mut rest = escaped.as_str();
                while !rest.is_empty() {
                    let mut end = rest.len().min(64);
                    while !rest.is_char_boundary(end) {
                        end -= 1;
                    }
                    let (line, tail) = rest.split_at(end);
                    stream.push_str(&format!("({line}) Tj T* "));
                    rest = tail;
                }
                stream.push_str("ET");
                stream
            },
        );
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
        objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{body}\nendobj\n", index + 1));
        }
        let xref = out.len();
        out.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objects.len() + 1
        ));
        for offset in &offsets {
            out.push_str(&format!("{offset:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        ));
        out.into_bytes()
    }

    /// One approved document plus the file it came from, kept alive for the test's duration.
    fn approved(pages: u32, text: Option<&str>) -> (tempfile::TempDir, ApprovedDocuments) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, synthetic_pdf(text, pages)).unwrap();
        let spelling = path.to_string_lossy().into_owned();
        let documents = ApprovedDocuments::classify(&[(spelling, path)]);
        (dir, documents)
    }

    fn assert_fragmented_unit(path: PathBuf, noun: &str) {
        let spelling = path.to_string_lossy().into_owned();
        let documents = ApprovedDocuments::classify(&[(spelling.clone(), path)]);
        let document = &documents.open[&spelling].document;
        let expected = document.unit_at(1, &AtomicBool::new(false)).unwrap().text;
        assert!(
            expected.len() > MAX_CALL_BYTES,
            "{noun}: {}",
            expected.len()
        );
        let mut result = documents.call(TOOL, &json!({"path": spelling})).unwrap();
        let mut text = String::new();
        loop {
            assert_eq!(result["unit"], noun);
            assert_eq!(result["units"], json!([]));
            assert_eq!(result["last_unit"], Value::Null);
            let fragment = &result["fragment"];
            let piece = fragment["text"].as_str().unwrap();
            assert!(!piece.is_empty() && piece.len() <= MAX_CALL_BYTES);
            assert_eq!(fragment["start_byte"], text.len());
            text.push_str(piece);
            assert!(expected.starts_with(&text));
            assert_eq!(fragment["end_byte"], text.len());
            if result["next_cursor"].is_null() {
                assert_eq!(result["eof"], true);
                break;
            }
            assert_eq!(result["eof"], false);
            result = documents
                .call(
                    TOOL,
                    &json!({"path": spelling, "cursor": result["next_cursor"]}),
                )
                .unwrap();
        }
        assert_eq!(text, expected);
    }

    #[test]
    fn oversized_office_units_share_the_fragment_reader() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let dense = "Unicode účet تقرير 🙂 ".repeat(530);
        let deck = dir.path().join("deck.pptx");
        std::fs::write(
            &deck,
            synthetic_pptx_slides(&[(Some("Slide title"), &dense)]),
        )
        .unwrap();
        assert_fragmented_unit(deck, "slide");

        let workbook = dir.path().join("report.xlsx");
        let rows = format!("{}\n", "Unicode účet تقرير 🙂".repeat(16)).repeat(50);
        std::fs::write(&workbook, synthetic_xlsx_sheets(&[("Sheet1", &rows)])).unwrap();
        assert_fragmented_unit(workbook, "sheet range");

        let document = dir.path().join("report.odt");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&document).unwrap());
        zip.start_file("content.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        write!(
            zip,
            r#"<o:document-content xmlns:o="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
                xmlns:t="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
                <o:body><o:text><t:h>Results</t:h><t:p>{dense}</t:p></o:text></o:body>
                </o:document-content>"#
        )
        .unwrap();
        zip.finish().unwrap();
        assert_fragmented_unit(document, "section");
    }

    #[test]
    fn oversized_pdf_page_uses_the_same_fragment_cursor() {
        if !poppler_on_path() {
            eprintln!("PDF fragment extraction requires pdfinfo and pdftotext on PATH.");
            return;
        }
        let row = "PDF evidence line with enough visible text 0123456789. ".repeat(12);
        let lines: String = (0..24)
            .map(|number| format!("({number} {row}) Tj T*\n"))
            .collect();
        let stream = format!("BT /F1 2 Tf 4 TL 20 780 Td\n{lines}ET");
        let pdf = assemble(vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1000 842] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
            format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.pdf");
        std::fs::write(&path, pdf).unwrap();
        assert_fragmented_unit(path, "page");
    }

    /// A path's own bytes decide whether it is a document, not its name.
    #[test]
    fn only_a_container_is_a_document() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("notes.txt");
        std::fs::write(&plain, "just text\n").unwrap();
        assert_eq!(document_format(&plain), None);

        let pdf = dir.path().join("notes.txt");
        std::fs::write(&pdf, synthetic_pdf(None, 1)).unwrap();
        assert_eq!(
            document_format(&pdf),
            Some(DocumentFormat::Pdf),
            "a PDF named .txt is still a PDF"
        );

        let docx = dir.path().join("report.docx");
        std::fs::write(&docx, b"PK\x03\x04 and a zip body").unwrap();
        assert_eq!(document_format(&docx), Some(DocumentFormat::Docx));
        let zip = dir.path().join("archive.zip");
        std::fs::write(&zip, b"PK\x03\x04 and a zip body").unwrap();
        assert_eq!(document_format(&zip), None, "a zip is not a document");
        assert_eq!(document_format(&dir.path().join("missing")), None);
    }

    /// The tool is offered only for a turn that approved a document, and it names exactly the
    /// spellings the turn approved.
    #[test]
    fn the_tool_names_only_the_approved_documents() {
        let dir = tempfile::tempdir().unwrap();
        let one = dir.path().join("a.pdf");
        let two = dir.path().join("b.pdf");
        std::fs::write(&one, synthetic_pdf(None, 1)).unwrap();
        std::fs::write(&two, synthetic_pdf(None, 1)).unwrap();
        let text = dir.path().join("c.txt");
        std::fs::write(&text, "text").unwrap();
        let targets = vec![
            (one.to_string_lossy().into_owned(), one.clone()),
            (two.to_string_lossy().into_owned(), two.clone()),
            (text.to_string_lossy().into_owned(), text.clone()),
        ];
        let documents = ApprovedDocuments::classify(&targets);
        let offered = documents.offered().expect("a document was approved");
        assert_eq!(offered.tool, TOOL);
        assert_eq!(
            offered.offered_name,
            "rcommander_builtin__read_document_units"
        );
        assert_eq!(offered.danger, Some(Danger::ReadOnly));
        assert!(!offered.reaches_network);
        let schema: Value = serde_json::from_str(&offered.definition.input_schema).unwrap();
        let enum_paths = schema["properties"]["path"]["enum"].as_array().unwrap();
        assert_eq!(enum_paths.len(), 2, "the text file is not a document");
        assert!(
            !enum_paths
                .iter()
                .any(|path| path.as_str() == Some(&text.to_string_lossy())),
            "a text file must not be readable through the document tool"
        );
        // And a turn with no document offers no document tool at all.
        assert!(ApprovedDocuments::classify(&[]).offered().is_none());
        assert!(
            ApprovedDocuments::classify(&targets[2..])
                .offered()
                .is_none()
        );
    }

    /// A real page read carries the revision, the page number and the page's own text.
    #[test]
    fn a_page_read_carries_the_revision_and_the_page_number() {
        if !poppler_on_path() {
            return;
        }
        let (dir, documents) = approved(3, Some("Hello from page one"));
        let path = dir.path().join("doc.pdf").to_string_lossy().into_owned();
        let result = documents
            .call(TOOL, &json!({"path": path, "first_unit": 1}))
            .expect("page one reads");
        assert_eq!(result["format"], "pdf");
        assert_eq!(result["units_total"], 3);
        assert_eq!(result["first_unit"], 1);
        assert_eq!(result["last_unit"], 1);
        assert_eq!(result["eof"], false);
        assert_eq!(result["truncated"], false, "one page was asked for");
        assert_eq!(
            result["next_unit"], 2,
            "pages remain, so the read says where to continue"
        );
        let revision = result["revision"].as_str().unwrap();
        assert!(revision.starts_with("sha256:"), "{revision}");
        let pages = result["units"].as_array().unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0]["unit"], 1);
        assert_eq!(pages[0]["has_text"], true);
        assert!(
            pages[0]["text"]
                .as_str()
                .unwrap()
                .contains("Hello from page one"),
            "{}",
            pages[0]["text"]
        );
        assert_eq!(result["no_text_layer"], false);
        assert!(result.get("manual_acquisition").is_none());
    }

    /// A page with no text layer says so, and a range of only such pages says the document needs
    /// OCR rather than reporting an empty document.
    #[test]
    fn a_page_without_a_text_layer_is_not_an_empty_page() {
        if !poppler_on_path() {
            return;
        }
        let (dir, documents) = approved(3, Some("text on page one only"));
        let path = dir.path().join("doc.pdf").to_string_lossy().into_owned();
        let blank = documents
            .call(
                TOOL,
                &json!({"path": path, "first_unit": 2, "last_unit": 3}),
            )
            .expect("pages two and three read");
        let pages = blank["units"].as_array().unwrap();
        assert_eq!(pages.len(), 2);
        for page in pages {
            assert_eq!(page["has_text"], false);
            assert_eq!(page["text"], "");
        }
        assert_eq!(blank["no_text_layer"], true);
        assert_eq!(blank["unsupported"][0], "viewer.document.ocr_required");
        #[cfg(all(target_arch = "x86_64", any(target_os = "linux", windows)))]
        {
            let offer = &blank["manual_acquisition"];
            assert_eq!(offer["name"], "PdfCraft");
            assert_eq!(
                offer["release_url"],
                "https://github.com/storytold/pdfcraft/releases/tag/v0.23.2"
            );
            assert!(offer.get("command").is_none());
            assert!(offer.get("path").is_none());
        }
        // The pages still exist: the model knows how long the document is and which pages it
        // could not read as text.
        assert_eq!(blank["units_total"], 3);
        assert_eq!(blank["last_unit"], 3);
    }

    /// A range is bounded by bytes and by pages, and says where to continue.
    #[test]
    fn a_range_is_bounded_and_reports_where_to_continue() {
        if !poppler_on_path() {
            return;
        }
        // Four pages of dense text that cannot share one 8 KiB payload.
        let dense: String = "The reader validates the target before every read. ".repeat(40);
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("doc.pdf");
        std::fs::write(&pdf, synthetic_pdf_all(Some(&dense), 4)).unwrap();
        let spelling = pdf.to_string_lossy().into_owned();
        let documents = ApprovedDocuments::classify(&[(spelling, pdf.clone())]);
        let path = dir.path().join("doc.pdf").to_string_lossy().into_owned();
        let result = documents
            .call(
                TOOL,
                &json!({"path": path, "first_unit": 1, "last_unit": 4}),
            )
            .expect("the range reads");
        let pages = result["units"].as_array().unwrap();
        assert!(
            result["text_bytes"].as_u64().unwrap() <= MAX_CALL_BYTES as u64,
            "the payload bound holds"
        );
        assert_eq!(
            result["truncated"],
            true,
            "text_bytes={} pages={} next={}",
            result["text_bytes"],
            pages.len(),
            result["next_unit"]
        );
        assert_eq!(
            result["next_unit"].as_u64().unwrap(),
            pages.last().unwrap()["unit"].as_u64().unwrap() + 1,
            "the next page continues immediately after the last one returned"
        );
        // The page cap bounds the ask even when the bytes would have fitted.
        let (dir, documents) = approved(40, Some("words"));
        let path = dir.path().join("doc.pdf").to_string_lossy().into_owned();
        let capped = documents
            .call(
                TOOL,
                &json!({"path": path, "first_unit": 1, "last_unit": 900}),
            )
            .expect("a large range is capped, not refused");
        assert_eq!(
            capped["units"].as_array().unwrap().len(),
            MAX_UNITS_PER_CALL as usize,
            "{capped}"
        );
        assert_eq!(capped["truncated"], true);
        assert_eq!(capped["next_unit"], u64::from(MAX_UNITS_PER_CALL) + 1);
    }

    /// Pages come back in document order, one entry each, with no gaps invented or filled.
    #[test]
    fn pages_are_returned_in_order_and_none_are_invented() {
        if !poppler_on_path() {
            return;
        }
        let (dir, documents) = approved(5, Some("words"));
        let path = dir.path().join("doc.pdf").to_string_lossy().into_owned();
        let result = documents
            .call(
                TOOL,
                &json!({"path": path, "first_unit": 2, "last_unit": 4}),
            )
            .expect("the range reads");
        let numbers: Vec<u64> = result["units"]
            .as_array()
            .unwrap()
            .iter()
            .map(|page| page["unit"].as_u64().unwrap())
            .collect();
        assert_eq!(numbers, vec![2, 3, 4]);
        assert_eq!(result["first_unit"], 2);
        assert_eq!(result["last_unit"], 4);
        assert_eq!(result["units_total"], 5);
        assert_eq!(result["eof"], false, "pages remain after the range");
    }

    /// Every way of naming something the turn did not approve is refused, and no read happens.
    #[test]
    fn an_unapproved_spelling_argument_or_page_is_refused() {
        if !poppler_on_path() {
            return;
        }
        let (dir, documents) = approved(2, Some("text"));
        let path = dir.path().join("doc.pdf").to_string_lossy().into_owned();
        for arguments in [
            json!({"path": "/etc/passwd"}),
            json!({"path": path, "first_unit": 0}),
            json!({"path": path, "first_unit": 3}),
            json!({"path": path, "first_unit": 2, "last_unit": 1}),
            json!({"path": path, "offset": 0}),
            json!({"first_unit": 1}),
        ] {
            assert!(
                documents.call(TOOL, &arguments).is_err(),
                "{arguments} must be refused"
            );
        }
        assert!(
            documents
                .call("read_selected_text", &json!({"path": path}))
                .is_err()
        );
        assert!(documents.call(TOOL, &json!("not an object")).is_err());
    }

    /// A document that cannot be opened is remembered with its reason, so the model is told what
    /// would have to change instead of being told the file does not exist.
    ///
    /// Three failures are told apart, because they need different advice: a damaged container, a
    /// format this build does not read yet, and a format whose reader is not installed.
    #[test]
    fn an_unopenable_document_reports_its_reason() {
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("broken.pdf");
        std::fs::write(&broken, b"%PDF-1.4\nnot a document\n").unwrap();
        // A Word file that is a ZIP but not a document: this build reads Word files, so the honest
        // failure is that this one is damaged, not that the format is unsupported.
        let damaged_word = dir.path().join("damaged.docx");
        let mut zip = std::io::Cursor::new(Vec::new());
        {
            use std::io::Write;
            let mut writer = zip::ZipWriter::new(&mut zip);
            writer
                .start_file("readme.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"not a document").unwrap();
            writer.finish().unwrap();
        }
        std::fs::write(&damaged_word, zip.into_inner()).unwrap();
        // A workbook this build does read, damaged: the damage is the document's problem.
        let damaged_workbook = dir.path().join("figures.xlsx");
        std::fs::write(&damaged_workbook, b"PK\x03\x04 zipped").unwrap();
        // A presentation this build does read, damaged: the damage is the document's problem.
        let damaged_deck = dir.path().join("deck.pptx");
        std::fs::write(&damaged_deck, b"PK\x03\x04 zipped").unwrap();
        let damaged_odt = dir.path().join("notes.odt");
        std::fs::write(&damaged_odt, b"PK\x03\x04 zipped").unwrap();
        let targets = vec![
            (broken.to_string_lossy().into_owned(), broken.clone()),
            (
                damaged_word.to_string_lossy().into_owned(),
                damaged_word.clone(),
            ),
            (
                damaged_workbook.to_string_lossy().into_owned(),
                damaged_workbook.clone(),
            ),
            (
                damaged_deck.to_string_lossy().into_owned(),
                damaged_deck.clone(),
            ),
            (
                damaged_odt.to_string_lossy().into_owned(),
                damaged_odt.clone(),
            ),
        ];
        let documents = ApprovedDocuments::classify(&targets);
        assert!(!documents.is_empty());
        // All are offered, because all were approved, and each refusal names its own reason.
        let offered = documents.offered().expect("approved documents are offered");
        let schema: Value = serde_json::from_str(&offered.definition.input_schema).unwrap();
        assert_eq!(
            schema["properties"]["path"]["enum"]
                .as_array()
                .unwrap()
                .len(),
            5
        );
        let broken_error = documents
            .call(TOOL, &json!({"path": broken.to_string_lossy()}))
            .expect_err("a broken document cannot be read");
        let expected = if poppler_on_path() {
            "viewer.document.malformed"
        } else {
            "viewer.gap.poppler"
        };
        assert!(broken_error.contains(expected), "{broken_error}");
        let word_error = documents
            .call(TOOL, &json!({"path": damaged_word.to_string_lossy()}))
            .expect_err("a damaged Word file cannot be read");
        assert!(
            word_error.contains("viewer.document.malformed"),
            "{word_error}"
        );
        assert!(
            !word_error.contains("viewer.gap.poppler"),
            "a Word document must not be reported as a missing PDF reader: {word_error}"
        );
        let workbook_error = documents
            .call(TOOL, &json!({"path": damaged_workbook.to_string_lossy()}))
            .expect_err("a damaged workbook cannot be read");
        assert!(
            workbook_error.contains("viewer.document.malformed"),
            "{workbook_error}"
        );
        let deck_error = documents
            .call(TOOL, &json!({"path": damaged_deck.to_string_lossy()}))
            .expect_err("a damaged presentation cannot be read");
        assert!(
            deck_error.contains("viewer.document.malformed"),
            "{deck_error}"
        );
        let odt_error = documents
            .call(TOOL, &json!({"path": damaged_odt.to_string_lossy()}))
            .expect_err("a damaged OpenDocument text file cannot be read");
        assert!(
            odt_error.contains("viewer.document.malformed"),
            "{odt_error}"
        );
    }

    /// A Word document with no text is empty, not a scan: the reader never asks for OCR.
    #[test]
    fn an_empty_word_document_is_not_a_scan() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.docx");
        std::fs::write(
            &path,
            super::tests::synthetic_docx_sections(&[("Appendix", "")]),
        )
        .unwrap();
        let documents =
            ApprovedDocuments::classify(&[(path.to_string_lossy().into_owned(), path.clone())]);
        let result = documents
            .call(TOOL, &json!({"path": path.to_string_lossy()}))
            .expect("an empty document still reads");
        assert_eq!(result["unit"], "section");
        assert_eq!(result["units_total"], 1);
        assert_eq!(result["units"][0]["name"], "Appendix");
        assert_eq!(result["units"][0]["has_text"], false);
        assert_eq!(result["no_text_layer"], true);
        assert_eq!(
            result["unsupported"].as_array().unwrap().len(),
            0,
            "a Word file is never a scan: {result}"
        );
    }

    /// A missing optional component is a capability gap that names what to obtain, never an
    /// unexplained failure.
    #[test]
    fn a_missing_component_is_reported_as_a_gap() {
        let described = describe(&DocumentError::MissingTool {
            component: rc_viewer::Component::Poppler,
        });
        assert!(described.contains("viewer.gap.poppler"), "{described}");
        assert!(described.contains("not installed"), "{described}");
        // An encrypted document names no missing component, because installing something would not
        // help: offering an install for it would be the wrong advice.
        let encrypted = describe(&DocumentError::Encrypted);
        assert!(!encrypted.contains("viewer.gap."), "{encrypted}");
        assert!(
            encrypted.contains("viewer.document.encrypted"),
            "{encrypted}"
        );
    }

    /// A document that changes between opening and reading is refused rather than attributed to
    /// the revision the turn was told about.
    #[test]
    fn a_changed_document_is_refused() {
        if !poppler_on_path() {
            return;
        }
        let (dir, documents) = approved(2, Some("first revision"));
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, synthetic_pdf(Some("second revision and longer"), 2)).unwrap();
        let error = documents
            .call(TOOL, &json!({"path": path.to_string_lossy()}))
            .expect_err("the revision changed");
        assert!(error.contains("viewer.document.changed"), "{error}");
    }
}
