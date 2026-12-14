//! Presentation documents read through the shared document contract.
//!
//! A `.pptx` is a ZIP container of XML members: a presentation part listing its slides in order, one
//! slide part per slide, and a text-bearing shape inside each. The unit a person reads a presentation
//! in is the slide, so that is the unit this reader offers — and when the slide has a title, the title
//! is the name the unit is labelled with, because that is how a reader finds slide 7 again.
//!
//! What this reader states rather than implies:
//!
//! * **The order is the presentation's, not the file names'.** Slides are listed by
//!   `ppt/presentation.xml` and resolved through its relationships, so `slide2.xml` may well be the
//!   fifth slide. Reading members in name order would reorder every finding.
//! * **Text is what the shapes carry.** Paragraphs become lines; runs become the words of one line.
//!   Speaker notes, charts, tables' numeric series and embedded objects are not extracted, and none of
//!   them is invented.
//! * **A slide with no text is a real slide.** It is covered and said to carry no text, not dropped:
//!   a picture-only slide still occupies a position in the presentation.
//! * The container is bounded exactly as the Word and workbook readers' are — the copy, each member
//!   before and during inflation, and each slide's text — and no DTD is ever expanded.

use crate::document::{
    Block, Content, Coverage, DocumentError, DocumentFormat, Extraction, LogicalLocation,
    MAX_UNIT_TEXT_BYTES, Source, Unsupported,
};
use crate::snapshot::Snapshot;
use quick_xml::events::Event;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// Largest single XML member this reader will parse, uncompressed.
pub const MAX_PART_BYTES: u64 = 64 * 1024 * 1024;

/// Largest text the whole presentation may hold.
pub const MAX_PRESENTATION_TEXT_BYTES: usize = 64 * 1024 * 1024;

/// An open presentation, divided into slides.
#[derive(Debug)]
pub struct PptxText {
    source: Source,
    _snapshot: Snapshot,
    slides: Vec<Slide>,
}

#[derive(Debug)]
struct Slide {
    /// The slide's title, when it has one.
    title: Option<String>,
    text: String,
}

impl PptxText {
    /// Open a local presentation and read its slides.
    pub fn open(path: &Path, cancel: &AtomicBool) -> Result<Self, DocumentError> {
        Source::check(path, crate::MAX_DOCUMENT_BYTES)?;
        let pinned = Source::pin(
            path,
            DocumentFormat::Pptx,
            crate::MAX_DOCUMENT_BYTES,
            cancel,
        )?;
        let mut archive = zip::ZipArchive::new(std::io::BufReader::new(
            std::fs::File::open(pinned.snapshot.path()).map_err(|_| DocumentError::Input)?,
        ))
        .map_err(classify_archive)?;
        let order = read_slide_order(&mut archive, cancel)?;
        let mut slides = Vec::new();
        let mut total = 0usize;
        for target in order {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(DocumentError::Cancelled);
            }
            // A slide the presentation lists but does not ship is not a reason to refuse the file:
            // it is one slide this reader could not read, and the rest still can be.
            let Some(xml) = read_member(&mut archive, &target, cancel)? else {
                continue;
            };
            let slide = parse_slide(&xml)?;
            total += slide.text.len();
            if total > MAX_PRESENTATION_TEXT_BYTES {
                return Err(DocumentError::TooLarge);
            }
            slides.push(slide);
        }
        if slides.is_empty() {
            return Err(DocumentError::Malformed);
        }
        Ok(Self {
            source: pinned.source,
            _snapshot: pinned.snapshot,
            slides,
        })
    }

    /// The document this describes, with its revision.
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// How many slides the presentation has.
    pub fn slides(&self) -> u32 {
        self.slides.len() as u32
    }

    /// Bytes of text this presentation delivers through [`Self::slide`], in all slides.
    pub fn text_bytes(&self) -> u64 {
        self.slides
            .iter()
            .map(|slide| slide.text.trim_end().len() as u64)
            .sum()
    }

    /// Read one slide (1-based).
    pub fn slide(&self, number: u32, cancel: &AtomicBool) -> Result<Block, DocumentError> {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(DocumentError::Cancelled);
        }
        let slide = self
            .slides
            .get(number.checked_sub(1).ok_or(DocumentError::Input)? as usize)
            .ok_or(DocumentError::Input)?;
        if slide.text.len() > MAX_UNIT_TEXT_BYTES {
            return Err(DocumentError::TooLarge);
        }
        let text = slide.text.trim_end().to_string();
        let content = if text.trim().is_empty() {
            Content::NoText
        } else {
            Content::Text
        };
        Ok(Block {
            location: LogicalLocation::Slide {
                number,
                slides: self.slides(),
            },
            text,
            content,
        })
    }

    /// Read a slide range and describe what was covered.
    pub fn extract(
        &self,
        first: u32,
        last: u32,
        cancel: &AtomicBool,
    ) -> Result<Extraction, DocumentError> {
        if first == 0 || last < first || last > self.slides() {
            return Err(DocumentError::Input);
        }
        let mut blocks = Vec::with_capacity((last - first + 1) as usize);
        for number in first..=last {
            blocks.push(self.slide(number, cancel)?);
        }
        Ok(Extraction {
            source: self.source.clone(),
            blocks,
            coverage: Coverage {
                extracted: last - first + 1,
                total: Some(self.slides()),
            },
            unsupported: Vec::<Unsupported>::new(),
        })
    }

    /// The title of one slide, when it has one, for a caller that labels a range by name.
    pub fn title(&self, number: u32) -> Option<&str> {
        self.slides
            .get(number.checked_sub(1)? as usize)
            .and_then(|slide| slide.title.as_deref())
    }
}

/// The worksheet targets of the presentation, in the order it presents them.
fn read_slide_order<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    cancel: &AtomicBool,
) -> Result<Vec<String>, DocumentError> {
    let Some(presentation) = read_member(archive, "ppt/presentation.xml", cancel)? else {
        return Err(DocumentError::Malformed);
    };
    let rels = read_member(archive, "ppt/_rels/presentation.xml.rels", cancel)?
        .map(|xml| parse_rels(&xml))
        .transpose()?
        .ok_or(DocumentError::Malformed)?;
    let listed = parse_slide_ids(&presentation)?;
    let mut order = Vec::new();
    for rid in listed {
        let Some(target) = rels.get(&rid) else {
            return Err(DocumentError::Malformed);
        };
        order.push(normalise_target(target));
    }
    if order.is_empty() {
        return Err(DocumentError::Malformed);
    }
    Ok(order)
}

/// The relationship ids of the slides, in presentation order.
fn parse_slide_ids(xml: &[u8]) -> Result<Vec<String>, DocumentError> {
    let text = std::str::from_utf8(xml).map_err(|_| DocumentError::Malformed)?;
    let mut reader = quick_xml::Reader::from_str(text);
    let mut ids = Vec::new();
    let mut in_list = false;
    loop {
        match reader.read_event().map_err(|_| DocumentError::Malformed)? {
            Event::Start(tag) | Event::Empty(tag) => match tag.name().as_ref() {
                b"p:sldIdLst" => in_list = true,
                b"p:sldId" if in_list => {
                    let rid =
                        attribute_ending_with(&tag, b":id").ok_or(DocumentError::Malformed)?;
                    ids.push(rid);
                }
                _ => {}
            },
            Event::End(tag) => {
                if tag.name().as_ref() == b"p:sldIdLst" {
                    in_list = false;
                }
            }
            Event::DocType(_) => return Err(DocumentError::Malformed),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(ids)
}

/// Relationship id → target path.
fn parse_rels(xml: &[u8]) -> Result<BTreeMap<String, String>, DocumentError> {
    let text = std::str::from_utf8(xml).map_err(|_| DocumentError::Malformed)?;
    let mut reader = quick_xml::Reader::from_str(text);
    let mut rels = BTreeMap::new();
    loop {
        match reader.read_event().map_err(|_| DocumentError::Malformed)? {
            Event::Start(tag) | Event::Empty(tag) => {
                if tag.name().as_ref().ends_with(b"Relationship")
                    && let (Some(id), Some(target)) =
                        (attribute(&tag, b"Id"), attribute(&tag, b"Target"))
                {
                    rels.insert(id, target);
                }
            }
            Event::DocType(_) => return Err(DocumentError::Malformed),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(rels)
}

/// Resolve a relationship target to a member path inside the container.
fn normalise_target(target: &str) -> String {
    let target = target.trim();
    if let Some(absolute) = target.strip_prefix('/') {
        return absolute.to_string();
    }
    format!("ppt/{target}")
}

/// One slide: its title, when it has one, and its text paragraph by paragraph.
fn parse_slide(xml: &[u8]) -> Result<Slide, DocumentError> {
    let text = std::str::from_utf8(xml).map_err(|_| DocumentError::Malformed)?;
    let mut reader = quick_xml::Reader::from_str(text);
    let mut paragraphs: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut in_paragraph = false;
    // True while reading the shape that holds the slide's title placeholder.
    let mut in_title_shape = false;
    let mut in_shape = false;
    let mut title: Option<String> = None;
    let mut total = 0usize;

    loop {
        match reader.read_event().map_err(|_| DocumentError::Malformed)? {
            Event::Start(tag) => match tag.name().as_ref() {
                b"p:sp" => in_shape = true,
                // The placeholder type is what marks a title: `title` on a title slide's body,
                // `ctrTitle` on a slide with a centred title.
                b"p:ph" => {
                    if in_shape
                        && matches!(
                            attribute(&tag, b"type").as_deref(),
                            Some("title" | "ctrTitle")
                        )
                    {
                        in_title_shape = true;
                    }
                }
                b"a:p" => {
                    in_paragraph = true;
                    line.clear();
                }
                _ => {}
            },
            // A self-closing placeholder says the same thing a start tag does.
            Event::Empty(tag) => {
                if tag.name().as_ref() == b"p:ph"
                    && in_shape
                    && matches!(
                        attribute(&tag, b"type").as_deref(),
                        Some("title" | "ctrTitle")
                    )
                {
                    in_title_shape = true;
                }
            }
            Event::Text(node) => {
                let value = node.decode().map_err(|_| DocumentError::Malformed)?;
                if in_paragraph {
                    line.push_str(value.as_ref());
                }
            }
            Event::GeneralRef(reference) => {
                let name = std::str::from_utf8(reference.as_ref())
                    .map_err(|_| DocumentError::Malformed)?;
                let escaped = format!("&{name};");
                let value =
                    quick_xml::escape::unescape(&escaped).map_err(|_| DocumentError::Malformed)?;
                if in_paragraph {
                    line.push_str(value.as_ref());
                }
            }
            Event::End(tag) => match tag.name().as_ref() {
                b"a:p" => {
                    in_paragraph = false;
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        if in_title_shape && title.is_none() {
                            title = Some(trimmed.to_string());
                        }
                        paragraphs.push(trimmed.to_string());
                        total += trimmed.len();
                        if total > MAX_PRESENTATION_TEXT_BYTES {
                            return Err(DocumentError::TooLarge);
                        }
                    }
                }
                b"p:sp" => {
                    in_shape = false;
                    in_title_shape = false;
                }
                _ => {}
            },
            Event::DocType(_) => return Err(DocumentError::Malformed),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(Slide {
        title,
        text: paragraphs.join("\n"),
    })
}

/// Read one container member, bounded before and during inflation.
fn read_member<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    cancel: &AtomicBool,
) -> Result<Option<Vec<u8>>, DocumentError> {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(DocumentError::Cancelled);
    }
    let Ok(member) = archive.by_name(name) else {
        return Ok(None);
    };
    if member.size() > MAX_PART_BYTES {
        return Err(DocumentError::TooLarge);
    }
    let mut xml = Vec::new();
    member
        .take(MAX_PART_BYTES + 1)
        .read_to_end(&mut xml)
        .map_err(|_| DocumentError::Malformed)?;
    if xml.len() as u64 > MAX_PART_BYTES {
        return Err(DocumentError::TooLarge);
    }
    Ok(Some(xml))
}

/// A ZIP reader failure, told apart the way the advice differs.
fn classify_archive(error: zip::result::ZipError) -> DocumentError {
    match error {
        zip::result::ZipError::InvalidArchive(_) | zip::result::ZipError::UnsupportedArchive(_) => {
            DocumentError::Malformed
        }
        zip::result::ZipError::FileNotFound => DocumentError::Malformed,
        zip::result::ZipError::Io(_) => DocumentError::Input,
        _ => DocumentError::Malformed,
    }
}

/// One attribute value, decoded, by its qualified name.
fn attribute(tag: &quick_xml::events::BytesStart<'_>, name: &[u8]) -> Option<String> {
    tag.attributes()
        .flatten()
        .find(|attribute| attribute.key.as_ref() == name)
        .and_then(|attribute| decode(&attribute))
}

/// One attribute whose qualified name ends with `suffix`, for namespaced names such as `r:id`.
fn attribute_ending_with(tag: &quick_xml::events::BytesStart<'_>, suffix: &[u8]) -> Option<String> {
    tag.attributes()
        .flatten()
        .find(|attribute| {
            let key = attribute.key.as_ref();
            key.len() > suffix.len() && key.ends_with(suffix)
        })
        .and_then(|attribute| decode(&attribute))
}

fn decode(attribute: &quick_xml::events::attributes::Attribute<'_>) -> Option<String> {
    let raw = std::str::from_utf8(&attribute.value).ok()?;
    quick_xml::escape::unescape(raw)
        .ok()
        .map(|value| value.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn cancel() -> AtomicBool {
        AtomicBool::new(false)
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

    /// One slide's XML: an optional titled shape, then body shapes with paragraphs.
    fn slide(title: Option<&str>, body: &[&str]) -> String {
        let mut shapes = String::new();
        if let Some(title) = title {
            shapes.push_str(&format!(
                "<p:sp><p:nvSpPr><p:nvPr><p:ph type=\"title\"/></p:nvPr></p:nvSpPr>\
                 <p:txBody><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:txBody></p:sp>"
            ));
        }
        for paragraph in body {
            shapes.push_str(&format!(
                "<p:sp><p:nvSpPr><p:nvPr/></p:nvSpPr><p:txBody>\
                 <a:p><a:r><a:t>{paragraph}</a:t></a:r></a:p></p:txBody></p:sp>"
            ));
        }
        format!("<p:sld xmlns:p=\"p\" xmlns:a=\"a\">{shapes}</p:sld>")
    }

    /// A presentation whose `slides` are listed in the given order. The members are deliberately
    /// named out of order so the test can tell a presentation's order from a file-name sort.
    fn presentation(slides: &[&str]) -> Vec<u8> {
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
                // The first listed slide is the *last* member, so name order and slide order differ.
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
        for (index, xml) in slides.iter().enumerate() {
            let member = slides.len() - index;
            members.push((format!("ppt/slides/slide{member}.xml"), (*xml).to_string()));
        }
        let borrowed: Vec<(&str, &str)> = members
            .iter()
            .map(|(name, body)| (name.as_str(), body.as_str()))
            .collect();
        zip_members(&borrowed)
    }

    fn write_presentation(dir: &Path, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.join("deck.pptx");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Slides are read in presentation order — not in member-name order — with their titles.
    #[test]
    fn a_presentation_is_read_in_the_order_it_presents_its_slides() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_presentation(
            dir.path(),
            &presentation(&[
                &slide(
                    Some("Introduction"),
                    &["The quarterly figures are preliminary."],
                ),
                &slide(Some("Findings"), &["Revenue grew.", "Costs fell."]),
                &slide(None, &["A slide with no title, but with a line of text."]),
            ]),
        );
        let document = PptxText::open(&path, &cancel()).expect("a presentation opens");
        assert_eq!(document.source().format, DocumentFormat::Pptx);
        assert!(document.source().revision.starts_with("sha256:"));
        assert_eq!(document.slides(), 3);

        let first = document.slide(1, &cancel()).unwrap();
        assert_eq!(
            first.location,
            LogicalLocation::Slide {
                number: 1,
                slides: 3
            }
        );
        assert_eq!(
            document.title(1),
            Some("Introduction"),
            "the first slide is the first listed, not the last member"
        );
        assert!(first.text.contains("quarterly figures"), "{:?}", first.text);
        assert_eq!(first.content, Content::Text);

        let second = document.slide(2, &cancel()).unwrap();
        assert_eq!(
            second.text, "Findings\nRevenue grew.\nCosts fell.",
            "each paragraph is a line: {second:?}"
        );

        let third = document.slide(3, &cancel()).unwrap();
        assert!(third.text.contains("no title"), "{:?}", third.text);
        assert_eq!(document.title(3), None);

        let extraction = document.extract(1, 3, &cancel()).unwrap();
        assert_eq!(extraction.coverage.total, Some(3));
        assert!(extraction.complete());
        assert!(extraction.text().contains("Revenue grew."));
    }

    /// A slide with no text is a slide: covered and said to carry no text.
    #[test]
    fn a_slide_with_no_text_is_still_a_slide() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_presentation(
            dir.path(),
            &presentation(&[&slide(None, &[]), &slide(Some("Second"), &["text"])]),
        );
        let document = PptxText::open(&path, &cancel()).unwrap();
        assert_eq!(document.slides(), 2);
        assert_eq!(
            document.slide(1, &cancel()).unwrap().content,
            Content::NoText
        );
        assert_eq!(document.slide(1, &cancel()).unwrap().text, "");
    }

    /// A container that is not a presentation, one with no slide list, and a member past the bound
    /// are told apart.
    #[test]
    fn a_container_that_is_not_a_presentation_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_presentation = zip_members(&[("readme.txt", "hello")]);
        let path = write_presentation(dir.path(), &not_a_presentation);
        assert_eq!(
            PptxText::open(&path, &cancel()).expect_err("no presentation part"),
            DocumentError::Malformed
        );

        let not_a_zip = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1 an encrypted OLE2 container";
        let path = write_presentation(dir.path(), not_a_zip);
        assert_eq!(
            PptxText::open(&path, &cancel()).expect_err("not a zip"),
            DocumentError::Malformed
        );

        let huge = slide(
            None,
            &[&"a".repeat((MAX_PART_BYTES + 1024 * 1024) as usize)],
        );
        let bomb = presentation(&[&huge]);
        assert!(
            bomb.len() < 2 * 1024 * 1024,
            "small on disk: {}",
            bomb.len()
        );
        let path = write_presentation(dir.path(), &bomb);
        assert_eq!(
            PptxText::open(&path, &cancel()).expect_err("a member past the bound"),
            DocumentError::TooLarge
        );
    }

    /// Ranges, cancellation and the revision behave as every other reader's do.
    #[test]
    fn ranges_cancellation_and_the_revision_behave_as_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_presentation(dir.path(), &presentation(&[&slide(Some("One"), &["body"])]));
        let document = PptxText::open(&path, &cancel()).unwrap();
        let revision = document.source().revision.clone();
        for number in [0, 2, u32::MAX] {
            assert_eq!(
                document.slide(number, &cancel()),
                Err(DocumentError::Input),
                "slide {number}"
            );
        }
        assert_eq!(document.extract(2, 1, &cancel()), Err(DocumentError::Input));
        let cancelled = AtomicBool::new(true);
        assert_eq!(document.slide(1, &cancelled), Err(DocumentError::Cancelled));
        assert_eq!(
            PptxText::open(&path, &cancelled).expect_err("a cancelled open reads nothing"),
            DocumentError::Cancelled
        );

        let replaced = presentation(&[&slide(Some("Two"), &["other body"])]);
        std::fs::write(&path, replaced).unwrap();
        assert_eq!(document.slide(1, &cancel()).unwrap().text, "One\nbody");
        assert_eq!(document.source().revision, revision);
        let _ = Ordering::Relaxed;
    }
}
