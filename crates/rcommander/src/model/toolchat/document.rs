//! Read an approved *document* by its own structure, not its bytes.
//!
//! This is the sibling of [`super::original`], and it exists because a PDF is not text. The byte
//! reader returns decoded bytes for any approved file, which for a PDF means a model receives a
//! stream of compressed object syntax and is invited to reason about it. That is both useless and
//! dishonest: the model was never shown the document, only its container.
//!
//! So a document is read through [`rc_viewer::PdfText`], the same extraction the preview uses, and
//! the tool answers in the vocabulary the document actually has: pages. Every result carries the
//! document's revision, the page numbers it covers, whether each page had a text layer, and an
//! explicit next page, so a finding is attributed to "page 12" of a named revision rather than to an
//! offset nobody can check.
//!
//! Three properties this module keeps:
//!
//! * **Only the documents the turn approved can be read.** The argument is an enum of the approved
//!   spellings, exactly as `read_selected_text` does, and anything else is refused.
//! * **A document is opened once per turn.** Page reads reuse the opened [`PdfText`], so reading ten
//!   pages hashes the file once rather than ten times — and every page of one turn belongs to one
//!   revision or the read fails rather than silently re-attributing.
//! * **Nothing is fabricated.** A page with no text layer says so; a range with no text anywhere
//!   says the document needs OCR; a missing optional component is reported as a capability gap
//!   naming the package that provides it, never as an unexplained failure.

use super::OfferedTool;
use rc_core::mcptools::{Danger, ToolDefinition, ToolTrust};
use rc_viewer::{Content, DocumentError, DocumentFormat, PdfText};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub(super) const SERVER: &str = rc_runtime::native::BUILTIN_SERVER;
pub(super) const TOOL: &str = "read_document_pages";

/// Largest page range one call may ask for.
///
/// A range is bounded by pages as well as by bytes: a model that asks for "the whole document" of a
/// nine-hundred-page manual is not making a request this application serves in one payload.
const MAX_PAGES_PER_CALL: u32 = 32;

/// Bytes of document text one call may return.
///
/// The same order as an ordinary bounded tool read: this is one payload the owner asked to see, not
/// a schedule of requests. A progressive reader raises its own ceiling when it owns the schedule.
pub(super) const MAX_CALL_BYTES: usize = 8 * 1024;

/// What a path's own bytes say it is, which is the only reliable answer.
///
/// The extension is consulted only to name a container the application recognizes but cannot yet
/// read: "this is a Word document and there is no extractor yet" is honest, while handing it to the
/// text reader is not. Magic wins over the name for the formats that do have an extractor.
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
    // A zip container: the Office and OpenDocument families. Their structure needs the extractor
    // that does not exist yet, so the extension names the format and the gap is reported honestly.
    if head.starts_with(b"PK\x03\x04") {
        return match path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("docx") => Some(DocumentFormat::Docx),
            Some("xlsx") => Some(DocumentFormat::Xlsx),
            Some("pptx") => Some(DocumentFormat::Pptx),
            Some("odt") => Some(DocumentFormat::Odt),
            Some("ods") => Some(DocumentFormat::Ods),
            Some("odp") => Some(DocumentFormat::Odp),
            _ => None,
        };
    }
    None
}

/// One approved document, opened once so page reads do not re-hash it.
struct Approved {
    /// The spelling the model was given.
    spelling: String,
    /// Shared with the application's own schedule when it opened the document itself, so the two
    /// readers are the same extraction and not two of them.
    pdf: Arc<PdfText>,
}

impl std::fmt::Debug for Approved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Approved")
            .field("spelling", &self.spelling)
            .field("pages", &self.pdf.pages())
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
        };
        for (spelling, path) in targets {
            match document_format(path) {
                Some(DocumentFormat::Pdf) => match PdfText::open(path, &cancel) {
                    Ok(pdf) => {
                        documents.open.insert(
                            spelling.clone(),
                            Arc::new(Approved {
                                spelling: spelling.clone(),
                                pdf: Arc::new(pdf),
                            }),
                        );
                    }
                    Err(error) => {
                        documents.unopenable.insert(spelling.clone(), error);
                    }
                },
                // Recognised as a document, but nothing in this build reads its structure yet.
                Some(_) => {
                    documents.unopenable.insert(
                        spelling.clone(),
                        DocumentError::MissingTool {
                            component: rc_viewer::Component::OfficeExtractor,
                        },
                    );
                }
                None => {}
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
    pub(super) fn from_open(spelling: String, pdf: Arc<PdfText>, max_bytes: usize) -> Self {
        let mut open = BTreeMap::new();
        open.insert(spelling.clone(), Arc::new(Approved { spelling, pdf }));
        Self {
            open,
            unopenable: BTreeMap::new(),
            max_bytes,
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

    /// The tool offered for these documents, or `None` when the turn approved none.
    pub(super) fn offered(&self) -> Option<OfferedTool> {
        if self.is_empty() {
            return None;
        }
        let single = self.spellings().len() == 1;
        let description = if single {
            "Read pages of the selected document (PDF) through its own text layer. Pages are 1-based. \
             Omit last_page for one page; one call returns at most 32 pages and 8192 bytes of text. \
             Continue at next_page until eof. Cite the page number and the revision with every \
             finding. A page with has_text=false has no text layer, which is not the same as being \
             empty; never claim a page was read when it was not returned. Read-only, local only."
        } else {
            "Read pages of one of the selected documents (PDF), named by `path`. Pages are 1-based. \
             Omit last_page for one page; one call returns at most 32 pages and 8192 bytes of text. \
             Continue at next_page until eof, per document. Cite the page number and the revision \
             with every finding. A page with has_text=false has no text layer, which is not the same \
             as being empty; never claim a page was read when it was not returned. Read-only, local \
             only."
        };
        Some(OfferedTool {
            offered_name: format!("{SERVER}__{TOOL}"),
            server: SERVER.into(),
            tool: TOOL.into(),
            // The user selected this document. The transport still checks the exact spelling and
            // the extraction still checks the revision, and the result stays in this conversation.
            trust: ToolTrust::Allow,
            danger: Some(Danger::ReadOnly),
            reaches_network: false,
            description: description.into(),
            definition: ToolDefinition {
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "enum": self.spellings()
                        },
                        "first_page": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "First page of the range, 1-based. Omit on the first call."
                        },
                        "last_page": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Last page of the range; omit for a single page. Capped at 32 pages and 8192 bytes."
                        }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                })
                .to_string(),
                fingerprint: "builtin-document-text-v1".into(),
            },
            configuration: None,
        })
    }

    /// Answer one `read_document_pages` call.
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
        if args
            .keys()
            .any(|key| !matches!(key.as_str(), "path" | "first_page" | "last_page"))
        {
            return Err("Unsupported document-reading argument.".into());
        }
        let first = page_argument(args.get("first_page"), 1)?;
        let wanted = page_argument(args.get("last_page"), first)?;
        let read = self.read(spelling, first, wanted)?;
        Ok(read.to_json())
    }

    /// Read a page range, in the vocabulary a caller can act on.
    ///
    /// This is the one reader behind both callers: the model-facing tool that answers in JSON, and
    /// the application's own progressive schedule, which needs the page blocks themselves so it can
    /// choose the largest range that fits its request. Extraction, the page cap, the byte bound and
    /// the revision check live here so neither caller can be more permissive than the other.
    pub(super) fn read(&self, spelling: &str, first: u32, wanted: u32) -> Result<PageRead, String> {
        let Some(document) = self.open.get(spelling) else {
            return match self.unopenable.get(spelling) {
                Some(error) => Err(describe(error)),
                // Not an approved spelling at all: the model named a document it was not given.
                None => Err("Only the exact approved documents may be read.".into()),
            };
        };
        let total = document.pdf.pages();
        if first > total {
            return Err(format!(
                "First page must be between 1 and {total}, the document's page count."
            ));
        }
        if wanted < first {
            return Err("Last page cannot be before the first page.".into());
        }
        let ceiling = wanted.min(first.saturating_add(MAX_PAGES_PER_CALL - 1));
        let cancel = AtomicBool::new(false);
        let mut pages = Vec::new();
        let mut bytes = 0usize;
        let mut next_page = None;
        for number in first..=ceiling.min(total) {
            let block = document
                .pdf
                .page(number, &cancel)
                .map_err(|error| describe(&error))?;
            if block.text.len() > self.max_bytes {
                // One page bigger than the whole payload. Returning it would break the bound the
                // caller was promised; returning part of it would present a fragment as a page.
                return Err(format!(
                    "Page {number} carries {} bytes of text, more than one read may return ({}).",
                    block.text.len(),
                    self.max_bytes
                ));
            }
            if !pages.is_empty() && bytes + block.text.len() > self.max_bytes {
                next_page = Some(number);
                break;
            }
            bytes += block.text.len();
            pages.push(crate::model::toolchat::document::PageText {
                number,
                text: block.text,
                has_text: block.content == Content::Text,
            });
        }
        // A range cut short by the page cap still has a next page even when the bytes fitted.
        let covered_to = pages.last().map_or(first, |page| page.number);
        // A call that stopped before the end always says where the next one starts, whatever stopped
        // it: the model asked for a bounded reader, and a reader with no next pointer cannot be
        // continued.
        let next_page = next_page.or(if covered_to < total {
            Some(covered_to + 1)
        } else {
            None
        });
        // A range that produced no text at all is the one case where the model must be told the
        // *document* may not be text at all, rather than concluding from silence that it is empty.
        let no_text_layer = pages.iter().all(|page| !page.has_text);
        Ok(PageRead {
            path: document.spelling.clone(),
            revision: document.pdf.source().revision.clone(),
            total,
            first,
            last: covered_to,
            pages,
            text_bytes: bytes,
            maximum_bytes: self.max_bytes,
            truncated: covered_to < wanted.min(total),
            next_page,
            no_text_layer,
        })
    }
}

/// One page of a read range: its number, its text, and whether it had a text layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PageText {
    pub number: u32,
    pub text: String,
    pub has_text: bool,
}

impl PageText {
    /// Bytes of text this page carries.
    pub(crate) fn bytes(&self) -> usize {
        self.text.len()
    }
}

/// A page range as it was actually read, with everything a schedule needs to continue.
///
/// The typed form exists so the application's own reader never has to parse the model-facing JSON to
/// find out which pages it received: a caller that re-reads its own answer through a second
/// representation can disagree with itself, and here that would mean committing a range it did not
/// read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PageRead {
    pub path: String,
    /// The document revision these pages came from.
    pub revision: String,
    pub total: u32,
    pub first: u32,
    pub last: u32,
    pub pages: Vec<PageText>,
    pub text_bytes: usize,
    pub maximum_bytes: usize,
    pub truncated: bool,
    pub next_page: Option<u32>,
    pub no_text_layer: bool,
}

impl PageRead {
    /// The same facts in the shape the model-facing tool returns.
    pub(crate) fn to_json(&self) -> Value {
        let unsupported: Vec<&'static str> = if self.no_text_layer {
            vec!["viewer.document.ocr_required"]
        } else {
            Vec::new()
        };
        json!({
            "path": self.path,
            "format": "pdf",
            "revision": self.revision,
            "pages_total": self.total,
            "first_page": self.first,
            "last_page": self.last,
            "pages": self
                .pages
                .iter()
                .map(|page| json!({
                    "page": page.number,
                    "text": page.text,
                    "has_text": page.has_text,
                }))
                .collect::<Vec<_>>(),
            "text_bytes": self.text_bytes,
            "maximum_bytes": self.maximum_bytes,
            // True when the call returned less than the range it was asked for, which is the only
            // reading a caller can act on: pages remaining past the asked range is `next_page`'s
            // business, not a truncation of this call.
            "truncated": self.truncated,
            "next_page": self.next_page,
            "eof": self.last >= self.total,
            "no_text_layer": self.no_text_layer,
            "unsupported": unsupported,
        })
    }

    /// Read back from the tool's own JSON, for the application's broker-routed call.
    pub(crate) fn from_json(value: &Value) -> Result<Self, String> {
        let page_list = value
            .get("pages")
            .and_then(Value::as_array)
            .ok_or("The document reader returned no page list.")?;
        let mut pages = Vec::with_capacity(page_list.len());
        for page in page_list {
            let number = page
                .get("page")
                .and_then(Value::as_u64)
                .and_then(|number| u32::try_from(number).ok())
                .ok_or("The document reader returned a page without a number.")?;
            let text = page
                .get("text")
                .and_then(Value::as_str)
                .ok_or("The document reader returned a page without text.")?;
            let has_text = page
                .get("has_text")
                .and_then(Value::as_bool)
                .unwrap_or(!text.is_empty());
            pages.push(PageText {
                number,
                text: text.to_owned(),
                has_text,
            });
        }
        let page = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_u64)
                .and_then(|number| u32::try_from(number).ok())
        };
        Ok(Self {
            path: value
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            revision: value
                .get("revision")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            total: page("pages_total").ok_or("The document reader returned no page count.")?,
            first: page("first_page").ok_or("The document reader returned no first page.")?,
            last: page("last_page").ok_or("The document reader returned no last page.")?,
            pages,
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
            next_page: value
                .get("next_page")
                .and_then(Value::as_u64)
                .and_then(|number| u32::try_from(number).ok()),
            no_text_layer: value
                .get("no_text_layer")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

/// One 1-based page argument, or the stated default.
fn page_argument(value: Option<&Value>, default: u32) -> Result<u32, String> {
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

    /// Poppler is an optional program, so the tests that need it state that precondition.
    fn poppler() -> bool {
        ["pdftotext", "pdfinfo"].iter().all(|program| {
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .any(|dir| dir.join(program).is_file())
        })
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
            "rcommander_builtin__read_document_pages"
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
        if !poppler() {
            return;
        }
        let (dir, documents) = approved(3, Some("Hello from page one"));
        let path = dir.path().join("doc.pdf").to_string_lossy().into_owned();
        let result = documents
            .call(TOOL, &json!({"path": path, "first_page": 1}))
            .expect("page one reads");
        assert_eq!(result["format"], "pdf");
        assert_eq!(result["pages_total"], 3);
        assert_eq!(result["first_page"], 1);
        assert_eq!(result["last_page"], 1);
        assert_eq!(result["eof"], false);
        assert_eq!(result["truncated"], false, "one page was asked for");
        assert_eq!(
            result["next_page"], 2,
            "pages remain, so the read says where to continue"
        );
        let revision = result["revision"].as_str().unwrap();
        assert!(revision.starts_with("sha256:"), "{revision}");
        let pages = result["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0]["page"], 1);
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
    }

    /// A page with no text layer says so, and a range of only such pages says the document needs
    /// OCR rather than reporting an empty document.
    #[test]
    fn a_page_without_a_text_layer_is_not_an_empty_page() {
        if !poppler() {
            return;
        }
        let (dir, documents) = approved(3, Some("text on page one only"));
        let path = dir.path().join("doc.pdf").to_string_lossy().into_owned();
        let blank = documents
            .call(
                TOOL,
                &json!({"path": path, "first_page": 2, "last_page": 3}),
            )
            .expect("pages two and three read");
        let pages = blank["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 2);
        for page in pages {
            assert_eq!(page["has_text"], false);
            assert_eq!(page["text"], "");
        }
        assert_eq!(blank["no_text_layer"], true);
        assert_eq!(blank["unsupported"][0], "viewer.document.ocr_required");
        // The pages still exist: the model knows how long the document is and which pages it
        // could not read as text.
        assert_eq!(blank["pages_total"], 3);
        assert_eq!(blank["last_page"], 3);
    }

    /// A range is bounded by bytes and by pages, and says where to continue.
    #[test]
    fn a_range_is_bounded_and_reports_where_to_continue() {
        if !poppler() {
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
                &json!({"path": path, "first_page": 1, "last_page": 4}),
            )
            .expect("the range reads");
        let pages = result["pages"].as_array().unwrap();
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
            result["next_page"]
        );
        assert_eq!(
            result["next_page"].as_u64().unwrap(),
            pages.last().unwrap()["page"].as_u64().unwrap() + 1,
            "the next page continues immediately after the last one returned"
        );
        // The page cap bounds the ask even when the bytes would have fitted.
        let (dir, documents) = approved(40, Some("words"));
        let path = dir.path().join("doc.pdf").to_string_lossy().into_owned();
        let capped = documents
            .call(
                TOOL,
                &json!({"path": path, "first_page": 1, "last_page": 900}),
            )
            .expect("a large range is capped, not refused");
        assert_eq!(
            capped["pages"].as_array().unwrap().len(),
            MAX_PAGES_PER_CALL as usize,
            "{capped}"
        );
        assert_eq!(capped["truncated"], true);
        assert_eq!(capped["next_page"], u64::from(MAX_PAGES_PER_CALL) + 1);
    }

    /// Pages come back in document order, one entry each, with no gaps invented or filled.
    #[test]
    fn pages_are_returned_in_order_and_none_are_invented() {
        if !poppler() {
            return;
        }
        let (dir, documents) = approved(5, Some("words"));
        let path = dir.path().join("doc.pdf").to_string_lossy().into_owned();
        let result = documents
            .call(
                TOOL,
                &json!({"path": path, "first_page": 2, "last_page": 4}),
            )
            .expect("the range reads");
        let numbers: Vec<u64> = result["pages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|page| page["page"].as_u64().unwrap())
            .collect();
        assert_eq!(numbers, vec![2, 3, 4]);
        assert_eq!(result["first_page"], 2);
        assert_eq!(result["last_page"], 4);
        assert_eq!(result["pages_total"], 5);
        assert_eq!(result["eof"], false, "pages remain after the range");
    }

    /// Every way of naming something the turn did not approve is refused, and no read happens.
    #[test]
    fn an_unapproved_spelling_argument_or_page_is_refused() {
        if !poppler() {
            return;
        }
        let (dir, documents) = approved(2, Some("text"));
        let path = dir.path().join("doc.pdf").to_string_lossy().into_owned();
        for arguments in [
            json!({"path": "/etc/passwd"}),
            json!({"path": path, "first_page": 0}),
            json!({"path": path, "first_page": 3}),
            json!({"path": path, "first_page": 2, "last_page": 1}),
            json!({"path": path, "offset": 0}),
            json!({"first_page": 1}),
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
    #[test]
    fn an_unopenable_document_reports_its_reason() {
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("broken.pdf");
        std::fs::write(&broken, b"%PDF-1.4\nnot a document\n").unwrap();
        let docx = dir.path().join("report.docx");
        std::fs::write(&docx, b"PK\x03\x04 zipped").unwrap();
        let targets = vec![
            (broken.to_string_lossy().into_owned(), broken.clone()),
            (docx.to_string_lossy().into_owned(), docx.clone()),
        ];
        let documents = ApprovedDocuments::classify(&targets);
        assert!(!documents.is_empty());
        // Both are offered, because both were approved, and each refusal names its own reason.
        let offered = documents.offered().expect("approved documents are offered");
        let schema: Value = serde_json::from_str(&offered.definition.input_schema).unwrap();
        assert_eq!(
            schema["properties"]["path"]["enum"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let broken_error = documents
            .call(TOOL, &json!({"path": broken.to_string_lossy()}))
            .expect_err("a broken document cannot be read");
        assert!(
            broken_error.contains("viewer.document.malformed"),
            "{broken_error}"
        );
        let docx_error = documents
            .call(TOOL, &json!({"path": docx.to_string_lossy()}))
            .expect_err("an unreadable format cannot be read");
        assert!(docx_error.contains("viewer.gap.office"), "{docx_error}");
        assert!(
            !docx_error.contains("viewer.gap.poppler"),
            "a Word document must not be reported as a missing PDF reader: {docx_error}"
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
        if !poppler() {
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
