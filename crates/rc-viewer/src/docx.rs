//! Word-processing documents read through the shared document contract.
//!
//! A `.docx` is a ZIP container of XML members. There is no page in it: pagination happens when a
//! word processor lays the document out, and nothing here can know where a page would break. What
//! the container does carry is the structure a person navigates by — headings and the paragraphs
//! under them — so those are the units this reader offers, and every sentence about the document is
//! counted in them. A Word file reported in pages would be a number this application invented.
//!
//! Three refusals are deliberate:
//!
//! * **Nothing is inflated without a bound.** The container is bounded by
//!   [`crate::MAX_DOCUMENT_BYTES`], the member is bounded before it is decompressed and again while
//!   it is read, and the extracted text is bounded overall. A ZIP whose member claims to expand past
//!   the bound is refused rather than paid for.
//! * **No DTD, no external entity, no resolver.** A member that declares a document type is
//!   refused as malformed instead of parsed, and only the predefined XML entities are decoded.
//! * **An empty section is a finding.** A heading with no text under it is a real section with no
//!   text; it is covered and said so, not dropped and not mistaken for a document that has nothing
//!   in it.
//!
//! The member is read through [`Source::pin`], so the revision this reports is the digest of the
//! bytes that were actually parsed — the guarantee the PDF reader gets from its working copy.

use crate::document::{
    Block, Content, Coverage, DocumentError, DocumentFormat, Extraction, LogicalLocation, Source,
    Unsupported,
};
use quick_xml::events::Event;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// Largest `word/document.xml` this reader will parse, uncompressed.
///
/// The container bound alone is not enough: a small ZIP can declare a very large member. A document
/// whose main part is past this is not one this reader is going to hold in memory.
pub const MAX_PART_BYTES: u64 = 64 * 1024 * 1024;

/// Bytes one section's text may occupy.
///
/// This is [`crate::MAX_UNIT_TEXT_BYTES`], the bound every format applies to one unit. A section
/// above it is refused rather than truncated, because half a section presented as a section is a
/// report about text nobody read whole.
pub const MAX_SECTION_TEXT_BYTES: usize = crate::MAX_UNIT_TEXT_BYTES;

/// The member that carries the body text of a word-processing document.
const MAIN_PART: &str = "word/document.xml";

/// The relationship part that is *not* the main document, listed so a diagnostic can say what was
/// looked for.
const CONTENT_TYPES: &str = "[Content_Types].xml";

/// An open word-processing document, divided into sections.
#[derive(Debug)]
pub struct DocxText {
    source: Source,
    /// The private copy the members were read from, so the identity above stays true.
    _snapshot: crate::snapshot::Snapshot,
    /// The document's sections in order, with the heading each was found under.
    sections: Vec<Section>,
}

#[derive(Debug)]
struct Section {
    /// The heading that opened this section, when the document has one.
    heading: Option<String>,
    text: String,
}

impl DocxText {
    /// Open a local word-processing document and read its sections.
    ///
    /// The main part is parsed once, in one pass, with every bound applied as it goes. A container
    /// that is not a document, a document with no main part, and a main part this reader cannot
    /// parse are three different failures, because they need different advice.
    pub fn open(path: &Path, cancel: &AtomicBool) -> Result<Self, DocumentError> {
        Source::check(path, crate::MAX_DOCUMENT_BYTES)?;
        let pinned = Source::pin(
            path,
            DocumentFormat::Docx,
            crate::MAX_DOCUMENT_BYTES,
            cancel,
        )?;
        let mut archive = zip::ZipArchive::new(std::io::BufReader::new(
            std::fs::File::open(pinned.snapshot.path()).map_err(|_| DocumentError::Input)?,
        ))
        .map_err(classify_archive)?;
        if archive.by_name(CONTENT_TYPES).is_err() && archive.by_name(MAIN_PART).is_err() {
            // Not a word-processing container at all: whatever it is, it is not this format.
            return Err(DocumentError::Malformed);
        }
        let part = archive
            .by_name(MAIN_PART)
            .map_err(|_| DocumentError::Malformed)?;
        // Checked before decompressing: `size()` is the declared uncompressed length, and a member
        // that declares more than the bound would be paid for in memory before it was noticed.
        if part.size() > MAX_PART_BYTES {
            return Err(DocumentError::TooLarge);
        }
        let mut xml = Vec::new();
        let mut bounded = part.take(MAX_PART_BYTES + 1);
        bounded
            .read_to_end(&mut xml)
            .map_err(|_| DocumentError::Malformed)?;
        drop(bounded);
        if xml.len() as u64 > MAX_PART_BYTES {
            return Err(DocumentError::TooLarge);
        }
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(DocumentError::Cancelled);
        }
        let sections = parse_sections(&xml)?;
        Ok(Self {
            source: pinned.source,
            _snapshot: pinned.snapshot,
            sections,
        })
    }

    /// The document this describes, with its revision.
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// How many sections the document has.
    pub fn sections(&self) -> u32 {
        self.sections.len() as u32
    }

    /// Bytes of text this document delivers through [`Self::section`], in all sections.
    ///
    /// The reader trims trailing whitespace when it hands a section over, so the total is measured
    /// the same way. It is what an analysis expects to read, not the container's size.
    pub fn text_bytes(&self) -> u64 {
        self.sections
            .iter()
            .map(|section| section.text.trim_end().len() as u64)
            .sum()
    }

    /// Read one section (1-based).
    pub fn section(&self, number: u32, cancel: &AtomicBool) -> Result<Block, DocumentError> {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(DocumentError::Cancelled);
        }
        let section = self.unit(number)?;
        if section.text.len() > MAX_SECTION_TEXT_BYTES {
            return Err(DocumentError::TooLarge);
        }
        let text = section.text.trim_end().to_string();
        let content = if text.trim().is_empty() {
            Content::NoText
        } else {
            Content::Text
        };
        Ok(Block {
            location: LogicalLocation::Section {
                number,
                sections: self.sections(),
                heading: section.heading.clone(),
            },
            text,
            content,
        })
    }

    /// Read a section range and describe what was covered.
    ///
    /// A range that names sections the document does not have is refused, not clamped: reading fewer
    /// sections than asked for is how an extraction claims coverage it does not have.
    pub fn extract(
        &self,
        first: u32,
        last: u32,
        cancel: &AtomicBool,
    ) -> Result<Extraction, DocumentError> {
        if first == 0 || last < first || last > self.sections() {
            return Err(DocumentError::Input);
        }
        let mut blocks = Vec::with_capacity((last - first + 1) as usize);
        for number in first..=last {
            blocks.push(self.section(number, cancel)?);
        }
        Ok(Extraction {
            source: self.source.clone(),
            blocks,
            coverage: Coverage {
                extracted: last - first + 1,
                total: Some(self.sections()),
            },
            // A word-processing document has no text layer to be missing: a section with no text is
            // an empty section, and a container this reader could not parse never reaches here.
            unsupported: Vec::<Unsupported>::new(),
        })
    }

    fn unit(&self, number: u32) -> Result<&Section, DocumentError> {
        if number == 0 {
            return Err(DocumentError::Input);
        }
        self.sections
            .get(number as usize - 1)
            .ok_or(DocumentError::Input)
    }
}

/// A ZIP reader failure, told apart the way the advice differs.
fn classify_archive(error: zip::result::ZipError) -> DocumentError {
    match error {
        // A malformed or truncated container is the document's problem.
        zip::result::ZipError::InvalidArchive(_) | zip::result::ZipError::UnsupportedArchive(_) => {
            DocumentError::Malformed
        }
        zip::result::ZipError::FileNotFound => DocumentError::Malformed,
        zip::result::ZipError::Io(_) => DocumentError::Input,
        _ => DocumentError::Malformed,
    }
}

/// Split the document body into sections at its headings.
///
/// Word's own vocabulary has two things called a section: a page-layout section (`w:sectPr`) and the
/// headings a reader navigates by. Only the second is structure a person sees, so only the second
/// divides this reader's units. Text before the first heading belongs to a section with no heading,
/// which is what a reader would call "the beginning".
fn parse_sections(xml: &[u8]) -> Result<Vec<Section>, DocumentError> {
    let text = std::str::from_utf8(xml).map_err(|_| DocumentError::Malformed)?;
    let mut reader = quick_xml::Reader::from_str(text);
    let mut sections: Vec<Section> = Vec::new();
    let mut current = Section {
        heading: None,
        text: String::new(),
    };
    // The paragraph being read, and the heading level its style declares.
    let mut paragraph = String::new();
    let mut paragraph_style: Option<String> = None;
    let mut in_paragraph = false;
    // Table depth: inside a table a paragraph is a cell, so cells are separated by a tab and rows
    // by a newline instead of every cell becoming its own line.
    let mut table_depth = 0usize;
    let mut total = 0usize;

    loop {
        let event = reader.read_event().map_err(|_| DocumentError::Malformed)?;
        match event {
            Event::Start(tag) => match tag.name().as_ref() {
                b"w:p" => {
                    in_paragraph = true;
                    paragraph.clear();
                    paragraph_style = None;
                }
                b"w:pStyle" => {
                    paragraph_style = attribute(&tag, b"w:val");
                }
                b"w:tbl" => table_depth += 1,
                // A row ends a line inside a table; outside one there is no row to end.
                b"w:tr" if table_depth > 0 => current.text.push('\n'),
                _ => {}
            },
            Event::Empty(tag) => match tag.name().as_ref() {
                // An empty style element still states the paragraph's style.
                b"w:pStyle" => paragraph_style = attribute(&tag, b"w:val"),
                b"w:tab" => paragraph.push('\t'),
                b"w:br" | b"w:cr" => paragraph.push('\n'),
                _ => {}
            },
            Event::Text(node) => {
                let value = node.decode().map_err(|_| DocumentError::Malformed)?;
                if in_paragraph {
                    paragraph.push_str(value.as_ref());
                }
            }
            Event::GeneralRef(reference) => {
                let name = std::str::from_utf8(reference.as_ref())
                    .map_err(|_| DocumentError::Malformed)?;
                // Only the predefined XML entities and character references; never a DTD.
                let escaped = format!("&{name};");
                let value =
                    quick_xml::escape::unescape(&escaped).map_err(|_| DocumentError::Malformed)?;
                if in_paragraph {
                    paragraph.push_str(value.as_ref());
                }
            }
            Event::End(tag) => match tag.name().as_ref() {
                b"w:p" => {
                    in_paragraph = false;
                    let heading_level = paragraph_style.as_deref().and_then(heading_level);
                    let text_line = paragraph.trim();
                    if let Some(level) = heading_level {
                        let _ = level;
                        // A heading opens a section. The previous one is complete, including a
                        // document that begins with one (an empty leading section is not a section).
                        if !current.text.trim().is_empty() || current.heading.is_some() {
                            sections.push(current);
                        }
                        current = Section {
                            heading: Some(if text_line.is_empty() {
                                String::new()
                            } else {
                                text_line.to_string()
                            }),
                            text: String::new(),
                        };
                    } else if table_depth > 0 {
                        // A cell: its paragraphs are separated by a space, cells by a tab.
                        current.text.push_str(text_line);
                        current.text.push('\t');
                    } else if !text_line.is_empty() {
                        current.text.push_str(text_line);
                        current.text.push('\n');
                        total += text_line.len();
                        if total > MAX_PART_BYTES as usize {
                            return Err(DocumentError::TooLarge);
                        }
                    }
                }
                b"w:tbl" => {
                    table_depth = table_depth.saturating_sub(1);
                }
                b"w:sectPr" => {
                    // A page-layout break is not a section a reader navigates by.
                }
                _ => {}
            },
            Event::DocType(_) => {
                // A document type declaration may define entities this reader will not expand, and
                // a Word document never carries one. Refused rather than parsed.
                return Err(DocumentError::Malformed);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !current.text.trim().is_empty() || current.heading.is_some() {
        sections.push(current);
    }
    if sections.is_empty() {
        // A document with no text at all is still a document: one section, empty.
        sections.push(Section {
            heading: None,
            text: String::new(),
        });
    }
    Ok(sections)
}

/// The heading level a paragraph style declares, when it is a heading style.
///
/// Word names them `Heading1`…`Heading9` (and localised versions exist in the file, but the style id
/// stays English in practice for documents produced by Word itself). A style that is not a heading
/// returns `None`, so an ordinary paragraph never starts a new section.
fn heading_level(style: &str) -> Option<u8> {
    let lower = style.to_ascii_lowercase();
    let rest = lower.strip_prefix("heading")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok().filter(|level| (1..=9).contains(level))
}

/// One attribute value, decoded, by its qualified name.
///
/// Only XML escapes are decoded: a style id is never interpreted as anything but the name it says,
/// and an attribute this reader cannot decode is treated as absent — the same as the document not
/// naming a style at all.
fn attribute(tag: &quick_xml::events::BytesStart<'_>, name: &[u8]) -> Option<String> {
    tag.attributes()
        .flatten()
        .find(|attribute| attribute.key.as_ref() == name)
        .and_then(|attribute| {
            let raw = std::str::from_utf8(&attribute.value).ok()?;
            quick_xml::escape::unescape(raw)
                .ok()
                .map(|value| value.into_owned())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn cancel() -> AtomicBool {
        AtomicBool::new(false)
    }

    /// A `.docx` container holding one member, written by the test so a reader can see exactly what
    /// is being parsed. No binary fixture is committed.
    fn docx_with(body: &str) -> Vec<u8> {
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
             <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
             <w:body>{body}</w:body></w:document>"
        );
        zip_members(&[
            ("[Content_Types].xml", "<Types/>"),
            ("word/document.xml", &xml),
        ])
    }

    fn zip_members(members: &[(&str, &str)]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut out);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, body) in members {
                writer.start_file(*name, options).unwrap();
                writer.write_all(body.as_bytes()).unwrap();
            }
            writer.finish().unwrap();
        }
        out.into_inner()
    }

    fn paragraph(text: &str) -> String {
        format!("<w:p><w:r><w:t xml:space=\"preserve\">{text}</w:t></w:r></w:p>")
    }

    fn heading(level: u8, text: &str) -> String {
        format!(
            "<w:p><w:pPr><w:pStyle w:val=\"Heading{level}\"/></w:pPr>\
             <w:r><w:t>{text}</w:t></w:r></w:p>"
        )
    }

    fn write_document(dir: &Path, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.join("report.docx");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// The document's own structure is the unit: headings open sections, and each section keeps the
    /// heading a reader would find it under.
    #[test]
    fn a_document_is_divided_into_the_sections_its_headings_open() {
        let dir = tempfile::tempdir().unwrap();
        let body = format!(
            "{}{}{}{}{}",
            paragraph("A short preamble before any heading."),
            heading(1, "Introduction"),
            paragraph("The quarterly figures are preliminary."),
            heading(2, "Methods"),
            paragraph("Every figure was re-derived from the ledger."),
        );
        let path = write_document(dir.path(), &docx_with(&body));

        let document = DocxText::open(&path, &cancel()).expect("a well-formed document opens");
        assert_eq!(document.source().format, DocumentFormat::Docx);
        assert!(document.source().revision.starts_with("sha256:"));
        assert_eq!(document.sections(), 3, "preamble, then two headings");

        let first = document.section(1, &cancel()).unwrap();
        assert_eq!(
            first.location,
            LogicalLocation::Section {
                number: 1,
                sections: 3,
                heading: None
            }
        );
        assert!(first.text.contains("preamble"), "{:?}", first.text);

        let second = document.section(2, &cancel()).unwrap();
        assert_eq!(second.location.id(), "section-2");
        assert_eq!(
            second.location,
            LogicalLocation::Section {
                number: 2,
                sections: 3,
                heading: Some("Introduction".into())
            }
        );
        assert!(
            second.text.contains("quarterly figures"),
            "{:?}",
            second.text
        );

        let third = document.section(3, &cancel()).unwrap();
        assert_eq!(third.content, Content::Text);
        assert!(third.text.contains("re-derived"), "{:?}", third.text);

        let extraction = document.extract(1, 3, &cancel()).unwrap();
        assert_eq!(extraction.coverage.extracted, 3);
        assert_eq!(extraction.coverage.total, Some(3));
        assert!(extraction.complete());
        assert!(!extraction.needs_ocr(), "a Word file is never a scan");
        // A heading is the section's own name, carried by its location and by the label a request
        // prints beside the text — so the body does not repeat it.
        assert!(
            extraction.text().contains("re-derived"),
            "{:?}",
            extraction.text()
        );
        assert!(
            extraction.blocks.iter().any(|block| matches!(
                &block.location,
                LogicalLocation::Section {
                    heading: Some(heading),
                    ..
                } if heading == "Methods"
            )),
            "the heading travels with the section it opened"
        );
    }

    /// A heading with nothing under it is a real, empty section, and a document with no headings at
    /// all is one section rather than none.
    #[test]
    fn empty_sections_and_heading_less_documents_are_described_honestly() {
        let dir = tempfile::tempdir().unwrap();

        let empty_heading = format!("{}{}", heading(1, "Appendix"), heading(1, "Notes"));
        let path = write_document(dir.path(), &docx_with(&empty_heading));
        let document = DocxText::open(&path, &cancel()).unwrap();
        assert_eq!(document.sections(), 2);
        assert_eq!(
            document.section(1, &cancel()).unwrap().content,
            Content::NoText
        );

        let plain = paragraph("Only one paragraph, with no heading above it.");
        let path = write_document(dir.path(), &docx_with(&plain));
        let document = DocxText::open(&path, &cancel()).unwrap();
        assert_eq!(document.sections(), 1);
        assert_eq!(
            document.section(1, &cancel()).unwrap().location,
            LogicalLocation::Section {
                number: 1,
                sections: 1,
                heading: None
            }
        );
    }

    /// A table keeps its rows and cells: cells are separated by a tab and rows by a line, so a
    /// reader sees a table rather than a pile of lines.
    #[test]
    fn a_table_keeps_its_rows_and_cells() {
        let dir = tempfile::tempdir().unwrap();
        let table = "<w:tbl>\
            <w:tr><w:tc><w:p><w:r><w:t>Region</w:t></w:r></w:p></w:tc>\
                  <w:tc><w:p><w:r><w:t>Total</w:t></w:r></w:p></w:tc></w:tr>\
            <w:tr><w:tc><w:p><w:r><w:t>North</w:t></w:r></w:p></w:tc>\
                  <w:tc><w:p><w:r><w:t>42</w:t></w:r></w:p></w:tc></w:tr>\
            </w:tbl>";
        let body = format!("{}{}", heading(1, "Figures"), table);
        let path = write_document(dir.path(), &docx_with(&body));
        let document = DocxText::open(&path, &cancel()).unwrap();
        let section = document.section(1, &cancel()).unwrap();
        assert!(section.text.contains("Region\t"), "{:?}", section.text);
        assert!(section.text.contains("North\t42"), "{:?}", section.text);
    }

    /// XML escapes are decoded and a document type declaration is refused rather than expanded.
    #[test]
    fn entities_are_decoded_and_a_doctype_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let escaped = paragraph("Research &amp; Development &lt;draft&gt;");
        let path = write_document(dir.path(), &docx_with(&escaped));
        let document = DocxText::open(&path, &cancel()).unwrap();
        let section = document.section(1, &cancel()).unwrap();
        assert!(
            section.text.contains("Research & Development"),
            "{:?}",
            section.text
        );

        let doctype = format!(
            "<?xml version=\"1.0\"?><!DOCTYPE document [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]>\
             <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
             <w:body>{}</w:body></w:document>",
            paragraph("body")
        );
        let path = write_document(
            dir.path(),
            &zip_members(&[
                ("[Content_Types].xml", "<Types/>"),
                ("word/document.xml", &doctype),
            ]),
        );
        assert_eq!(
            DocxText::open(&path, &cancel()).expect_err("a document type declaration is refused"),
            DocumentError::Malformed
        );
    }

    /// A container that is not a word-processing document, or one with no main part, is malformed;
    /// a member that declares more than the bound is refused before it is decompressed.
    #[test]
    fn a_container_that_is_not_a_document_and_an_oversized_part_are_refused() {
        let dir = tempfile::tempdir().unwrap();

        let not_a_document = zip_members(&[("readme.txt", "hello")]);
        let path = write_document(dir.path(), &not_a_document);
        assert_eq!(
            DocxText::open(&path, &cancel()).expect_err("no document part"),
            DocumentError::Malformed
        );

        let not_a_zip = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1 an encrypted OLE2 container";
        let path = write_document(dir.path(), not_a_zip);
        assert_eq!(
            DocxText::open(&path, &cancel()).expect_err("not a zip at all"),
            DocumentError::Malformed
        );

        // A compression-ratio bomb: a few kilobytes on disk that declare 65 MiB of XML.
        let huge = format!(
            "<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
             <w:body><w:p><w:r><w:t>{}</w:t></w:r></w:p></w:body></w:document>",
            "a".repeat((MAX_PART_BYTES + 1024 * 1024) as usize)
        );
        let bomb = zip_members(&[
            ("[Content_Types].xml", "<Types/>"),
            ("word/document.xml", &huge),
        ]);
        assert!(
            bomb.len() < 1024 * 1024,
            "the fixture must be small on disk: {} bytes",
            bomb.len()
        );
        let path = write_document(dir.path(), &bomb);
        assert_eq!(
            DocxText::open(&path, &cancel()).expect_err("a member past the bound is refused"),
            DocumentError::TooLarge
        );
    }

    /// A section larger than the bound is refused at the section, not truncated to fit.
    #[test]
    fn a_section_past_the_text_bound_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let body = format!(
            "{}{}",
            heading(1, "Long"),
            paragraph(&"word ".repeat((MAX_SECTION_TEXT_BYTES / 5) + 16))
        );
        let path = write_document(dir.path(), &docx_with(&body));
        let document =
            DocxText::open(&path, &cancel()).expect("the part itself is inside the bound");
        assert_eq!(
            document
                .section(1, &cancel())
                .expect_err("the section is too large"),
            DocumentError::TooLarge
        );
        assert_eq!(
            document.extract(1, 1, &cancel()).unwrap_err(),
            DocumentError::TooLarge
        );
    }

    /// Ranges and cancellation behave as the PDF reader's do: a range outside the document is
    /// refused, not clamped, and a cancelled call reads nothing.
    #[test]
    fn range_arguments_and_cancellation_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_document(dir.path(), &docx_with(&heading(1, "Only")));
        let document = DocxText::open(&path, &cancel()).unwrap();
        for number in [0, 2, u32::MAX] {
            assert_eq!(
                document.section(number, &cancel()),
                Err(DocumentError::Input),
                "section {number}"
            );
        }
        assert_eq!(document.extract(2, 1, &cancel()), Err(DocumentError::Input));
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            document.section(1, &cancelled),
            Err(DocumentError::Cancelled)
        );
        assert_eq!(
            DocxText::open(&path, &cancelled).expect_err("a cancelled open reads nothing"),
            DocumentError::Cancelled
        );
        let _ = Ordering::Relaxed;
    }

    /// The revision names the bytes that were parsed: a change to the selected file afterwards is
    /// not silently attributed to the sections that were read from the old one.
    #[test]
    fn the_revision_names_the_bytes_that_were_parsed() {
        let dir = tempfile::tempdir().unwrap();
        let original = format!("{}{}", heading(1, "Original"), paragraph("the first body"));
        let path = write_document(dir.path(), &docx_with(&original));
        let document = DocxText::open(&path, &cancel()).unwrap();
        let revision = document.source().revision.clone();
        let replaced = format!("{}{}", heading(1, "Replaced"), paragraph("another body"));
        std::fs::write(&path, docx_with(&replaced)).unwrap();
        assert_eq!(
            document.section(1, &cancel()).unwrap().text.trim(),
            "the first body",
            "the extraction must describe the revision it names"
        );
        assert_eq!(document.source().revision, revision);
    }
}
