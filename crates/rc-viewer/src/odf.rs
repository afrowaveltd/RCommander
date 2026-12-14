//! Native OpenDocument extraction from a versioned, private copy of the package.

mod sheets;
mod xml;

use crate::document::{
    Block, Content, Coverage, DocumentError, DocumentFormat, Extraction, LocationUnit,
    LogicalLocation, Source,
};
use std::io::{BufReader, Read, Seek};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use xml::{DRAW, MANIFEST, OFFICE, TABLE, TEXT, Work, Xml, append_line};

const MAX_XML_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 64 * 1024 * 1024;
const MAX_UNITS: usize = 16_384;

/// An open OpenDocument file with sections, sheet ranges or slides.
#[derive(Debug)]
pub struct OdfText {
    source: Source,
    unit: LocationUnit,
    blocks: Vec<Block>,
}

impl OdfText {
    pub(crate) fn open(
        path: &Path,
        format: DocumentFormat,
        cancel: &AtomicBool,
    ) -> Result<Self, DocumentError> {
        let (body, unit) = match format {
            DocumentFormat::Odt => (b"text".as_slice(), LocationUnit::Section),
            DocumentFormat::Ods => (b"spreadsheet".as_slice(), LocationUnit::SheetRange),
            DocumentFormat::Odp => (b"presentation".as_slice(), LocationUnit::Slide),
            _ => return Err(DocumentError::Input),
        };
        let pinned = Source::pin(path, format, crate::MAX_DOCUMENT_BYTES, cancel)?;
        let mut archive = zip::ZipArchive::new(BufReader::new(
            std::fs::File::open(pinned.snapshot.path()).map_err(|_| DocumentError::WorkingCopy)?,
        ))
        .map_err(|_| DocumentError::Malformed)?;
        let work = Work {
            cancel,
            deadline: Instant::now() + Duration::from_secs(30),
        };
        if let Some(manifest) = read_part(
            &mut archive,
            "META-INF/manifest.xml",
            MAX_MANIFEST_BYTES,
            &work,
        )? {
            check_encryption(&manifest, &work)?;
        }
        let content = read_part(&mut archive, "content.xml", MAX_XML_BYTES, &work)?
            .ok_or(DocumentError::Malformed)?;
        let mut xml = Xml::new(&content, &work)?;
        xml.root(OFFICE, b"document-content")?;
        let mut blocks = None;
        while let Some(tag) = xml.child()? {
            if xml.name(&tag)? != (OFFICE, b"body") {
                xml.skip()?;
                continue;
            }
            if blocks.is_some() {
                return Err(DocumentError::Malformed);
            }
            let kind = xml.child()?.ok_or(DocumentError::Malformed)?;
            if xml.name(&kind)? != (OFFICE, body) {
                return Err(DocumentError::Malformed);
            }
            blocks = Some(match unit {
                LocationUnit::Section => read_sections(&mut xml)?,
                LocationUnit::SheetRange => sheets::read(&mut xml)?,
                LocationUnit::Slide => read_slides(&mut xml)?,
                LocationUnit::Page => unreachable!("OpenDocument has no extracted page unit"),
            });
            if xml.child()?.is_some() {
                return Err(DocumentError::Malformed);
            }
        }
        if xml.child()?.is_some() {
            return Err(DocumentError::Malformed);
        }
        Ok(Self {
            source: pinned.source,
            unit,
            blocks: blocks.ok_or(DocumentError::Malformed)?,
        })
    }

    pub(crate) fn source(&self) -> &Source {
        &self.source
    }

    pub(crate) fn unit(&self) -> LocationUnit {
        self.unit
    }

    pub(crate) fn units(&self) -> u32 {
        self.blocks.len() as u32
    }

    /// Bytes of text this document delivers through [`Self::unit_at`], in all units.
    pub(crate) fn text_bytes(&self) -> u64 {
        self.blocks
            .iter()
            .map(|block| block.text.len() as u64)
            .sum()
    }

    pub(crate) fn unit_at(&self, number: u32, cancel: &AtomicBool) -> Result<Block, DocumentError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(DocumentError::Cancelled);
        }
        let index = number.checked_sub(1).ok_or(DocumentError::Input)? as usize;
        self.blocks.get(index).cloned().ok_or(DocumentError::Input)
    }

    pub(crate) fn extract(
        &self,
        first: u32,
        last: u32,
        cancel: &AtomicBool,
    ) -> Result<Extraction, DocumentError> {
        if first == 0 || last < first || last > self.units() {
            return Err(DocumentError::Input);
        }
        let blocks = (first..=last)
            .map(|number| self.unit_at(number, cancel))
            .collect::<Result<_, _>>()?;
        Ok(Extraction {
            source: self.source.clone(),
            blocks,
            coverage: Coverage {
                extracted: last - first + 1,
                total: Some(self.units()),
            },
            unsupported: Vec::new(),
        })
    }
}

fn read_part<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    limit: u64,
    work: &Work<'_>,
) -> Result<Option<Vec<u8>>, DocumentError> {
    use zip::result::ZipError;
    work.check()?;
    let member = match archive.by_name(name) {
        Ok(member) => member,
        Err(ZipError::FileNotFound) => return Ok(None),
        Err(ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED)) => {
            return Err(DocumentError::Encrypted);
        }
        Err(_) => return Err(DocumentError::Malformed),
    };
    if member.size() > limit {
        return Err(DocumentError::TooLarge);
    }
    let mut member = member.take(limit + 1);
    let mut bytes = Vec::new();
    let mut chunk = [0; 32 * 1024];
    loop {
        work.check()?;
        let count = member
            .read(&mut chunk)
            .map_err(|_| DocumentError::Malformed)?;
        if count == 0 {
            return Ok(Some(bytes));
        }
        if bytes.len() as u64 + count as u64 > limit {
            return Err(DocumentError::TooLarge);
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}

fn check_encryption(manifest: &[u8], work: &Work<'_>) -> Result<(), DocumentError> {
    let mut xml = Xml::new(manifest, work)?;
    xml.root(MANIFEST, b"manifest")?;
    while let Some(entry) = xml.child()? {
        if xml.name(&entry)? != (MANIFEST, b"file-entry")
            || !matches!(
                xml.attr(&entry, MANIFEST, b"full-path")?.as_deref(),
                Some("content.xml" | "encrypted-package" | "/")
            )
        {
            xml.skip()?;
            continue;
        }
        while let Some(tag) = xml.child()? {
            if xml.name(&tag)? == (MANIFEST, b"encryption-data") {
                return Err(DocumentError::Encrypted);
            }
            xml.skip()?;
        }
    }
    if xml.child()?.is_some() {
        return Err(DocumentError::Malformed);
    }
    Ok(())
}

#[derive(Default)]
struct Budget {
    units: usize,
    bytes: usize,
}

impl Budget {
    fn record(&mut self, text: &str, label_bytes: usize) -> Result<(), DocumentError> {
        self.units += 1;
        self.bytes += text.len() + label_bytes;
        if self.units > MAX_UNITS || self.bytes > MAX_TEXT_BYTES {
            return Err(DocumentError::TooLarge);
        }
        Ok(())
    }
}

fn block(location: LogicalLocation, text: String) -> Block {
    let content = if text.trim().is_empty() {
        Content::NoText
    } else {
        Content::Text
    };
    Block {
        location,
        text,
        content,
    }
}

fn read_sections(xml: &mut Xml<'_, '_>) -> Result<Vec<Block>, DocumentError> {
    let mut sections = Sections::default();
    sections.read(xml)?;
    sections.finish_section()?;
    let total = sections.finished.len() as u32;
    Ok(sections
        .finished
        .into_iter()
        .enumerate()
        .map(|(index, (heading, text))| {
            block(
                LogicalLocation::Section {
                    number: index as u32 + 1,
                    sections: total,
                    heading,
                },
                text,
            )
        })
        .collect())
}

#[derive(Default)]
struct Sections {
    finished: Vec<(Option<String>, String)>,
    heading: Option<String>,
    text: String,
    budget: Budget,
}

impl Sections {
    fn read(&mut self, xml: &mut Xml<'_, '_>) -> Result<(), DocumentError> {
        while let Some(tag) = xml.child()? {
            match xml.name(&tag)? {
                (TEXT, b"h") => {
                    if self.heading.is_some() || !self.text.is_empty() {
                        self.finish_section()?;
                    }
                    self.text = xml.paragraph()?;
                    self.heading = Some(self.text.clone());
                }
                (TEXT, b"p") => append_line(&mut self.text, &xml.paragraph()?)?,
                (TEXT, b"section") => self.read(xml)?,
                (TEXT, b"list" | b"numbered-paragraph") | (TABLE, b"table") => {
                    append_line(&mut self.text, &read_paragraphs(xml)?)?;
                }
                _ => xml.skip()?,
            }
        }
        Ok(())
    }

    fn finish_section(&mut self) -> Result<(), DocumentError> {
        self.budget
            .record(&self.text, self.heading.as_ref().map_or(0, String::len))?;
        self.finished
            .push((self.heading.take(), std::mem::take(&mut self.text)));
        Ok(())
    }
}

fn read_slides(xml: &mut Xml<'_, '_>) -> Result<Vec<Block>, DocumentError> {
    let mut slides = Vec::new();
    let mut budget = Budget::default();
    while let Some(tag) = xml.child()? {
        if xml.name(&tag)? == (DRAW, b"page") {
            let text = read_paragraphs(xml)?;
            budget.record(&text, 0)?;
            slides.push(text);
        } else {
            xml.skip()?;
        }
    }
    if slides.is_empty() {
        return Err(DocumentError::Malformed);
    }
    let total = slides.len() as u32;
    Ok(slides
        .into_iter()
        .enumerate()
        .map(|(index, text)| {
            block(
                LogicalLocation::Slide {
                    number: index as u32 + 1,
                    slides: total,
                },
                text,
            )
        })
        .collect())
}

/// Paragraphs in visible text containers. Comments, tracked-change data, notes and embedded
/// objects are separate subtrees and never become the visible text of this unit.
fn read_paragraphs(xml: &mut Xml<'_, '_>) -> Result<String, DocumentError> {
    let mut text = String::new();
    while let Some(tag) = xml.child()? {
        match xml.name(&tag)? {
            (TEXT, b"p" | b"h") => append_line(&mut text, &xml.paragraph()?)?,
            (
                TEXT,
                b"section" | b"list" | b"list-item" | b"list-header" | b"numbered-paragraph",
            )
            | (
                TABLE,
                b"table" | b"table-row-group" | b"table-header-rows" | b"table-rows" | b"table-row"
                | b"table-cell",
            )
            | (
                DRAW,
                b"g" | b"frame" | b"text-box" | b"a" | b"custom-shape" | b"rect" | b"ellipse"
                | b"circle" | b"caption",
            ) => {
                append_line(&mut text, &read_paragraphs(xml)?)?;
            }
            _ => xml.skip()?,
        }
    }
    Ok(text)
}
