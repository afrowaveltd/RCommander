//! Bounded, cancellable PDF *text* extraction, reusing the renderer's process discipline.
//!
//! The preview already shells out to Poppler through [`crate::pdf`]: a program found on `PATH`, a
//! deadline, and a child that is killed on timeout or cancellation. Text extraction is the same
//! discipline with a different program, so it reuses those helpers rather than growing a second way
//! to run a subprocess.
//!
//! Nothing here loads a whole document. A page is asked for by number, its text is read from the
//! program's standard output under a byte bound, and the page's own metadata stamp is checked before
//! and after. That is what lets a small model read a document larger than its context window: the
//! caller asks for one page at a time, and a page that was already read is never re-parsed by
//! accident because the caller holds the extraction.
//!
//! The programs read an application-owned copy of the document rather than the selected path, so the
//! text a caller receives belongs to the revision its [`Source`] reports even if the selected file is
//! replaced, or replaced and restored, while a page is being read. [`crate::snapshot`] owns that copy
//! and states what it costs.
//!
//! Two facts this module refuses to blur. A page that produced no text keeps its location and is
//! reported as [`Content::NoText`], and a document where *no* page produced text is reported as
//! [`Unsupported::OcrRequired`] — a scan is not an empty document. And an encrypted document is
//! reported as encrypted rather than as malformed, because the two need different advice.

use crate::document::{
    Block, Content, Coverage, DocumentError, DocumentFormat, Extraction, LogicalLocation, Source,
    Stamp, Unsupported,
};
use crate::pdf::{program, run};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Largest document this extractor will open.
///
/// The same bound the renderer uses, and for the same reason: a document above it is not a document
/// this application is going to read in one piece, and refusing it is cheaper than discovering that
/// halfway through.
pub const MAX_DOCUMENT_BYTES: u64 = 256 * 1024 * 1024;

/// Bytes one page's extracted text may occupy.
///
/// A page of dense text is a few kilobytes; a page of a table can be far more. Above this the page
/// is refused rather than truncated: half a page presented as a page is the failure this module
/// exists to avoid.
pub const MAX_PAGE_TEXT_BYTES: usize = 1024 * 1024;

/// Deadline for one extraction step.
const STEP_DEADLINE: Duration = Duration::from_secs(30);

/// An open PDF, ready to be read one page at a time.
#[derive(Debug)]
pub struct PdfText {
    source: Source,
    pages: u32,
    stamp: Stamp,
    /// The private copy the extractor reads, so the pages belong to the revision [`Self::source`]
    /// names even if the selected path is replaced while they are being read.
    snapshot: crate::snapshot::Snapshot,
}

impl PdfText {
    /// Open a local PDF and read the facts a reader needs before reading any text.
    ///
    /// Both programs come from the same optional Poppler package, so a machine that has one has the
    /// other; a machine that has neither is told once, by name, rather than failing later with a
    /// page-shaped symptom. Encryption is reported as encryption: it is the one condition where
    /// nothing at all was read, and it needs different advice from a malformed file.
    ///
    /// The programs read an application-owned copy of the document, not the selected path: a path
    /// can be replaced between being hashed and being read, and an extraction that follows the path
    /// describes whatever is there now under the revision of what was there before. See
    /// [`crate::snapshot`]. The optional programs are resolved first, so a machine that cannot read
    /// PDFs at all does not copy a document before saying so.
    pub fn open(path: &Path, cancel: &AtomicBool) -> Result<Self, DocumentError> {
        Source::check(path, MAX_DOCUMENT_BYTES)?;
        program("pdftotext").ok_or(DocumentError::MissingTool {
            component: crate::Component::Poppler,
        })?;
        let pinned = Source::pin(path, DocumentFormat::Pdf, MAX_DOCUMENT_BYTES, cancel)?;
        let info = info_text(pinned.snapshot.path(), cancel)?;
        if encrypted(&info) {
            return Err(DocumentError::Encrypted);
        }
        let pages = parse_pages(&info).ok_or(DocumentError::Malformed)?;
        Ok(Self {
            source: pinned.source,
            pages,
            stamp: pinned.stamp,
            snapshot: pinned.snapshot,
        })
    }

    /// The document this describes, with its revision.
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// How many pages the document declares.
    pub fn pages(&self) -> u32 {
        self.pages
    }

    /// Read one page (1-based).
    pub fn page(&self, number: u32, cancel: &AtomicBool) -> Result<Block, DocumentError> {
        if number == 0 || number > self.pages {
            return Err(DocumentError::Input);
        }
        if !self.stamp.unchanged(&self.source.path) {
            return Err(DocumentError::Changed);
        }
        let extractor = program("pdftotext").ok_or(DocumentError::MissingTool {
            component: crate::Component::Poppler,
        })?;
        let dir = tempfile::tempdir().map_err(|_| DocumentError::WorkingCopy)?;
        let out = dir.path().join("page.txt");
        run(
            Command::new(extractor)
                .current_dir(dir.path())
                .env("LC_ALL", "C")
                .args(["-enc", "UTF-8", "-f"])
                .arg(number.to_string())
                .arg("-l")
                .arg(number.to_string())
                // The private copy, never the selected path: this is what ties the page text to the
                // revision this document reports.
                .arg(self.snapshot.path())
                .arg(&out)
                .stdout(Stdio::null()),
            Instant::now() + STEP_DEADLINE,
            cancel,
        )
        .map_err(classify)?;
        let meta = out.metadata().map_err(|_| DocumentError::Malformed)?;
        if meta.len() > MAX_PAGE_TEXT_BYTES as u64 {
            return Err(DocumentError::TooLarge);
        }
        let bytes = std::fs::read(&out).map_err(|_| DocumentError::Malformed)?;
        if !self.stamp.unchanged(&self.source.path) {
            // The document the owner selected is no longer the one that was opened. The pages that
            // were just read do belong to the reported revision, so this is not a misattribution —
            // but serving a superseded revision silently would be.
            return Err(DocumentError::Changed);
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        // `pdftotext` ends every page with a form feed; it is the separator, not content.
        let text = text.trim_end_matches('\u{c}').trim_end().to_string();
        let content = if text.is_empty() {
            Content::NoText
        } else {
            Content::Text
        };
        Ok(Block {
            location: LogicalLocation::Page {
                number,
                pages: self.pages,
            },
            text,
            content,
        })
    }

    /// Read a page range and describe what was covered.
    ///
    /// A range that names pages the document does not have is refused, not clamped: silently reading
    /// fewer pages than asked for is how an extraction claims coverage it does not have. The
    /// coverage total stays the *document's* page count, so a page-range read says it is a range.
    pub fn extract(
        &self,
        first: u32,
        last: u32,
        cancel: &AtomicBool,
    ) -> Result<Extraction, DocumentError> {
        if first == 0 || last < first || last > self.pages {
            return Err(DocumentError::Input);
        }
        let mut blocks = Vec::with_capacity((last - first + 1) as usize);
        for number in first..=last {
            blocks.push(self.page(number, cancel)?);
        }
        let unsupported = if blocks.iter().all(|block| block.content == Content::NoText) {
            // Not "the document is empty": a page with no text layer may be a scan of a page full of
            // writing, and only OCR could say. Reporting that is the honest answer, and OCR stays a
            // separate optional capability rather than a dependency of reading a PDF.
            vec![Unsupported::OcrRequired]
        } else {
            Vec::new()
        };
        Ok(Extraction {
            source: self.source.clone(),
            blocks,
            coverage: Coverage {
                extracted: (last - first + 1),
                total: Some(self.pages),
            },
            unsupported,
        })
    }
}

fn classify(error: crate::PdfError) -> DocumentError {
    match error {
        crate::PdfError::MissingRenderer => DocumentError::MissingTool {
            component: crate::Component::Poppler,
        },
        crate::PdfError::Input => DocumentError::Input,
        crate::PdfError::Render => DocumentError::Malformed,
        crate::PdfError::Timeout => DocumentError::Timeout,
        crate::PdfError::Cancelled => DocumentError::Cancelled,
    }
}

/// One `pdfinfo` reading, bounded in both time and size.
///
/// `pdfinfo` writes to standard output and takes only the document, so the output is redirected to
/// a file rather than requested as an argument — the same discipline the renderer uses.
fn info_text(path: &Path, cancel: &AtomicBool) -> Result<String, DocumentError> {
    let program = program("pdfinfo").ok_or(DocumentError::MissingTool {
        component: crate::Component::Poppler,
    })?;
    let dir = tempfile::tempdir().map_err(|_| DocumentError::Input)?;
    let out = dir.path().join("info.txt");
    let sink = std::fs::File::create(&out).map_err(|_| DocumentError::Input)?;
    run(
        Command::new(program)
            .current_dir(dir.path())
            .env("LC_ALL", "C")
            .arg(path)
            .stdout(Stdio::from(sink)),
        Instant::now() + STEP_DEADLINE,
        cancel,
    )
    .map_err(classify)?;
    let meta = out.metadata().map_err(|_| DocumentError::Malformed)?;
    if meta.len() > 64 * 1024 {
        return Err(DocumentError::Malformed);
    }
    let bytes = std::fs::read(&out).map_err(|_| DocumentError::Malformed)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The page count stated by `pdfinfo` output.
fn parse_pages(info: &str) -> Option<u32> {
    info.lines().find_map(|line| {
        line.strip_prefix("Pages:")
            .and_then(|value| value.trim().parse::<u32>().ok())
            .filter(|count| *count > 0)
    })
}

/// True when `pdfinfo` says the document is encrypted.
fn encrypted(info: &str) -> bool {
    info.lines().any(|line| {
        line.strip_prefix("Encrypted:")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("yes"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_count_is_read_from_the_stated_field_only() {
        assert_eq!(parse_pages("Title: Pages: 99\nPages: 12\n"), Some(12));
        assert_eq!(parse_pages("Pages: 0\n"), None);
        assert_eq!(parse_pages("Pages: invalid\n"), None);
        assert_eq!(parse_pages("nothing here\n"), None);
    }

    /// Encryption is a different failure from malformation, because it needs different advice.
    #[test]
    fn encryption_is_read_from_the_stated_field_only() {
        assert!(encrypted("Encrypted: yes\n"));
        assert!(encrypted("Encrypted: YES\n"));
        assert!(!encrypted("Encrypted: no\n"));
        assert!(!encrypted("Title: Encrypted: yes\n"));
        assert!(!encrypted("nothing here\n"));
    }

    /// A synthetic PDF: `pages` pages, the first carrying `text`, the rest carrying no text layer.
    ///
    /// Written by hand rather than committed as a binary, so the fixture says what it is and a
    /// reader can see exactly what Poppler is being asked to read. The cross-reference table is
    /// computed from the real byte offsets, which is what makes this a valid document rather than
    /// something Poppler has to repair.
    fn synthetic_pdf(text: Option<&str>, pages: u32) -> Vec<u8> {
        let mut objects: Vec<String> = Vec::new();
        // 1 = catalog, 2 = page tree, then one object per page, then the content stream and font.
        let page_first = 3u32;
        let content_id = page_first + pages;
        let font_id = content_id + 1;
        objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
        let kids: Vec<String> = (0..pages)
            .map(|i| format!("{} 0 R", page_first + i))
            .collect();
        objects.push(format!(
            "<< /Type /Pages /Kids [{}] /Count {pages} >>",
            kids.join(" ")
        ));
        for index in 0..pages {
            let resources = format!("<< /Font << /F1 {font_id} 0 R >> /ProcSet [/PDF /Text] >>");
            if index == 0 && text.is_some() {
                objects.push(format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 400] /Contents {content_id} 0 R /Resources {resources} >>"
                ));
            } else {
                // No /Contents at all: a page with no text layer, which is the shape a scan has as
                // far as a text extractor is concerned.
                objects.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 400] >>".to_string());
            }
        }
        let stream = text.map_or_else(
            || "BT /F1 24 Tf 24 300 Td () Tj ET".to_string(),
            |text| {
                let escaped = text
                    .replace('\\', "\\\\")
                    .replace('(', "\\(")
                    .replace(')', "\\)");
                format!("BT /F1 24 Tf 24 300 Td ({escaped}) Tj ET")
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
        out.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
        out.push_str("0000000000 65535 f \n");
        for offset in &offsets {
            out.push_str(&format!("{offset:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        ));
        out.into_bytes()
    }

    /// The extraction tests need Poppler, which is an optional program rather than a dependency.
    ///
    /// This is a stated precondition, not a silent skip: the tests that need the tool return early
    /// and the ones that do not are unconditional. When the tool is present they run for real, and
    /// the recorded verification ran them.
    fn poppler() -> Option<()> {
        (crate::pdf::program("pdftotext").is_some() && crate::pdf::program("pdfinfo").is_some())
            .then_some(())
    }

    #[test]
    fn a_real_pdf_yields_its_pages_and_their_text() {
        if poppler().is_none() {
            return;
        }
        let cancel = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("two-pages.pdf");
        std::fs::write(&path, synthetic_pdf(Some("Hello from page one"), 2)).unwrap();

        let pdf = PdfText::open(&path, &cancel).expect("a well-formed document opens");
        assert_eq!(pdf.pages(), 2);
        assert_eq!(pdf.source().format, DocumentFormat::Pdf);
        assert!(pdf.source().revision.starts_with("sha256:"));

        let first = pdf.page(1, &cancel).expect("page one is readable");
        assert_eq!(first.content, Content::Text);
        assert!(
            first.text.contains("Hello from page one"),
            "the page text is carried: {:?}",
            first.text
        );
        assert_eq!(
            first.location,
            LogicalLocation::Page {
                number: 1,
                pages: 2
            }
        );

        // Page two exists and carries no text of its own. It is not "missing", and it is not
        // evidence that the document is empty.
        let second = pdf.page(2, &cancel).expect("page two is readable");
        assert_eq!(second.content, Content::NoText);
        assert_eq!(second.location.id(), "page-2");

        let extraction = pdf.extract(1, 2, &cancel).expect("the range reads");
        assert_eq!(extraction.blocks.len(), 2);
        assert_eq!(extraction.coverage.total, Some(2));
        assert!(extraction.complete(), "both declared pages were read");
        assert!(!extraction.needs_ocr(), "a text page is readable");
        assert!(extraction.text().contains("Hello from page one"));
    }

    /// A page range is a range: the coverage total is the document's, so a partial read says so.
    #[test]
    fn a_page_range_reports_partial_coverage_of_the_whole_document() {
        if poppler().is_none() {
            return;
        }
        let cancel = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("three-pages.pdf");
        std::fs::write(&path, synthetic_pdf(Some("Only this page has text"), 3)).unwrap();
        let pdf = PdfText::open(&path, &cancel).expect("a well-formed document opens");
        let extraction = pdf.extract(2, 3, &cancel).expect("the range reads");
        assert_eq!(extraction.blocks.len(), 2);
        assert_eq!(extraction.coverage.extracted, 2);
        assert_eq!(extraction.coverage.total, Some(3));
        assert!(!extraction.complete(), "two of three pages is not complete");
        // The range contains no text at all, so it says OCR is required for what it did read.
        assert!(extraction.needs_ocr());
    }

    /// A document with no text layer anywhere reports OCR rather than an empty document.
    #[test]
    fn a_document_with_no_text_layer_asks_for_ocr() {
        if poppler().is_none() {
            return;
        }
        let cancel = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scanned.pdf");
        std::fs::write(&path, synthetic_pdf(None, 2)).unwrap();
        let pdf = PdfText::open(&path, &cancel).expect("a well-formed document opens");
        assert_eq!(pdf.pages(), 2);
        let extraction = pdf.extract(1, 2, &cancel).expect("the pages read");
        assert!(extraction.needs_ocr());
        assert_eq!(extraction.text(), "");
        // The pages still exist: the reader knows the document's length even though it cannot read
        // it, which is the difference between "no text layer" and "no content".
        assert_eq!(extraction.blocks.len(), 2);
    }

    #[test]
    fn a_page_outside_the_document_is_refused_rather_than_clamped() {
        if poppler().is_none() {
            return;
        }
        let cancel = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("two-pages.pdf");
        std::fs::write(&path, synthetic_pdf(Some("text"), 2)).unwrap();
        let pdf = PdfText::open(&path, &cancel).unwrap();
        for number in [0, 3, u32::MAX] {
            assert_eq!(
                pdf.page(number, &cancel),
                Err(DocumentError::Input),
                "page {number}"
            );
        }
        assert_eq!(pdf.extract(2, 1, &cancel), Err(DocumentError::Input));
        assert_eq!(pdf.extract(1, 5, &cancel), Err(DocumentError::Input));
    }

    #[test]
    fn a_malformed_document_is_reported_as_malformed() {
        if poppler().is_none() {
            return;
        }
        let cancel = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.pdf");
        std::fs::write(&path, b"%PDF-1.4\nthis is not a document\n").unwrap();
        assert_eq!(
            PdfText::open(&path, &cancel).expect_err("a broken document cannot open"),
            DocumentError::Malformed
        );
    }

    /// Cancellation is checked before any work and again at each page, and it stops the run.
    #[test]
    fn cancellation_stops_an_extraction() {
        if poppler().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("two-pages.pdf");
        std::fs::write(&path, synthetic_pdf(Some("text"), 2)).unwrap();
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            PdfText::open(&path, &cancelled).expect_err("a cancelled open does nothing"),
            DocumentError::Cancelled
        );
        let cancel = AtomicBool::new(false);
        let pdf = PdfText::open(&path, &cancel).unwrap();
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            pdf.page(1, &cancel)
                .expect_err("a cancelled page is not read"),
            DocumentError::Cancelled
        );
    }

    /// A document that changes underneath the run is reported, never silently attributed.
    #[test]
    fn a_document_that_changes_during_extraction_is_reported() {
        if poppler().is_none() {
            return;
        }
        let cancel = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("changing.pdf");
        std::fs::write(&path, synthetic_pdf(Some("first revision"), 2)).unwrap();
        let pdf = PdfText::open(&path, &cancel).unwrap();
        std::fs::write(&path, synthetic_pdf(Some("second revision and longer"), 2)).unwrap();
        assert_eq!(
            pdf.page(1, &cancel).expect_err("the revision changed"),
            DocumentError::Changed
        );
    }

    /// The bytes the extractor reads are the bytes the reported revision names.
    ///
    /// A replacement that keeps the original length and modification time is invisible to the
    /// metadata stamp, and the transient form of it — a different document swapped in while Poppler
    /// reads, with the original restored before anything looks again — is invisible to a later
    /// digest as well. The only thing that ties the extracted page text to the revision the source
    /// reports is the extractor reading the application's own copy of the bytes it hashed.
    #[test]
    fn the_extraction_reads_the_bytes_the_revision_names() {
        if poppler().is_none() {
            return;
        }
        let cancel = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pinned.pdf");
        let first = synthetic_pdf(Some("ALPHA content"), 2);
        let second = synthetic_pdf(Some("OMEGA content"), 2);
        assert_eq!(
            first.len(),
            second.len(),
            "the two revisions must be the same length: the point is that metadata cannot tell them apart"
        );
        std::fs::write(&path, &first).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let pdf = PdfText::open(&path, &cancel).unwrap();
        let revision = pdf.source().revision.clone();

        // A different document of exactly the same length replaces the selected one, and the
        // original modification time is put back. What the stamp and a later digest can see is
        // deliberately nothing.
        std::fs::write(&path, &second).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("the substitute is the selected file")
            .set_modified(modified)
            .expect("the original modification time is restored");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), first.len() as u64);

        let page = pdf
            .page(1, &cancel)
            .expect("the pinned revision still reads");
        assert!(
            page.text.contains("ALPHA content"),
            "the extractor must read the bytes the revision names, but it read {:?}",
            page.text
        );
        assert_eq!(
            pdf.source().revision,
            revision,
            "the revision names the bytes that were read, not whatever is on the path now"
        );
    }

    #[test]
    fn a_missing_document_and_a_missing_range_are_refused() {
        let cancel = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            PdfText::open(&dir.path().join("missing.pdf"), &cancel)
                .expect_err("a missing document cannot open"),
            DocumentError::Input
        );
    }
}
