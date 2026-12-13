use super::*;
use egui_kittest::{Harness, kittest::Queryable};
use rc_core::{config::Settings, location::Location};
use std::path::Path;
use std::time::{Duration, Instant};

fn open(path: &Path) -> Harness<'static, (Model, ViewerUi)> {
    let dir = path.parent().unwrap();
    let locales = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let mut model = Model::boot(
        Settings::default(),
        Box::new(crate::i18n::TranslatorStrings::discover(&locales, "en")),
        Location::local(dir),
        Location::local(dir),
    );
    model.config_dir_override = Some(dir.to_path_buf());
    model.open_viewer_for(path);
    let mut viewer = ViewerUi::default();
    assert!(viewer.load(path));
    Harness::builder()
        .allow_missing_glyphs()
        .with_size([960.0, 680.0])
        .build_ui_state(
            |ui, (model, viewer)| embedded(ui, model, viewer, &Palette::light()),
            (model, viewer),
        )
}

fn contains(ui: &Harness<'_, (Model, ViewerUi)>, text: &str) -> bool {
    ui.root().query_all_by_label_contains(text).next().is_some()
}

fn wait_for(ui: &mut Harness<'_, (Model, ViewerUi)>, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !contains(ui, text) {
        assert!(Instant::now() < deadline, "F3 did not display {text:?}");
        ui.step();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn office_f3_shows_sections_and_refreshes_to_the_current_revision() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.docx");
    let bytes = crate::model::toolchat::synthetic_docx_sections(&[
        ("First heading", "First document section marker"),
        ("Second heading", "Second document section marker"),
    ]);
    std::fs::write(&path, &bytes).unwrap();
    let mut ui = open(&path);
    wait_for(&mut ui, "First document section marker");
    assert!(!contains(&ui, "Second document section marker"));
    assert!(contains(&ui, "Section 1 of 2"));
    ui.get_by_label("Next").click();
    wait_for(&mut ui, "Second document section marker");
    assert!(contains(&ui, "Section 2 of 2"));
    ui.get_by_label("Previous").click();
    wait_for(&mut ui, "First document section marker");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(ui.state().0.egress_broker().grants().is_empty());

    std::fs::write(
        &path,
        crate::model::toolchat::synthetic_docx_sections(&[(
            "New heading",
            "Revised document marker",
        )]),
    )
    .unwrap();
    let refresh = ui.state().0.t("cmd.refresh");
    ui.get_by_label(&refresh).click();
    wait_for(&mut ui, "Revised document marker");
    assert!(!contains(&ui, "First document section marker"));
}

#[test]
fn office_f3_reports_damaged_packages_and_keeps_hex_available() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("damaged.ods");
    std::fs::write(&path, b"PK\x03\x04 damaged package").unwrap();
    let mut ui = open(&path);
    let error = ui.state().0.t("viewer.document.malformed");
    wait_for(&mut ui, &error);
    let hex = ui.state().0.t("viewer.mode.hex");
    ui.get_by_label(&hex).click();
    ui.step();
    assert!(!contains(&ui, &error));
    assert!(ui.state().1.hex.as_ref().is_some_and(Result::is_ok));
}

#[test]
fn office_f3_sheet_source_mode_shows_the_named_range_and_values() {
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("figures.ods");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    zip.start_file("content.xml", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(
        br#"<office:document-content
        xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
        xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
        xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
        <office:body><office:spreadsheet>
        <table:table table:name="Sales"><table:table-row>
        <table:table-cell><text:p>Sheet marker</text:p></table:table-cell>
        <table:table-cell office:value-type="float" office:value="42.5"/>
        </table:table-row></table:table>
        </office:spreadsheet></office:body></office:document-content>"#,
    )
    .unwrap();
    zip.finish().unwrap();

    let mut ui = open(&path);
    let source = ui.state().0.t("viewer.mode.source");
    ui.get_by_label(&source).click();
    wait_for(&mut ui, "Sheet marker");
    assert!(contains(&ui, "42.5"));
    assert!(contains(&ui, "Sales!A1:B1"));
    assert!(contains(&ui, "Sheet range 1 of 1"));
}

#[test]
fn pdf_f3_text_mode_uses_the_shared_document_reader_when_poppler_is_available() {
    let available = ["pdfinfo", "pdftotext"].iter().all(|program| {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|dir| dir.join(program).is_file())
    });
    if !available {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.pdf");
    std::fs::write(
        &path,
        crate::model::toolchat::synthetic_pdf_pages(&[
            "Preview PDF page one",
            "Preview PDF page two",
        ]),
    )
    .unwrap();
    let mut ui = open(&path);
    let text = ui.state().0.t("viewer.pdf.as_text");
    ui.get_by_label(&text).click();
    wait_for(&mut ui, "Preview PDF page one");
    assert!(!contains(&ui, "Preview PDF page two"));
    assert!(!contains(&ui, "OCR options"));
}

#[test]
#[cfg(all(target_arch = "x86_64", any(target_os = "linux", windows)))]
fn declining_an_ocr_option_keeps_the_pdf_and_the_environment_unchanged() {
    let available = ["pdfinfo", "pdftotext"].iter().all(|program| {
        let filename = format!("{program}{}", std::env::consts::EXE_SUFFIX);
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|dir| dir.is_absolute() && dir.join(&filename).is_file())
    });
    if !available {
        eprintln!("Skipping the PDF OCR offer UI fixture because Poppler is unavailable");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("no-text.pdf");
    let pdf = crate::model::toolchat::synthetic_pdf_pages(&[""]);
    std::fs::write(&path, &pdf).unwrap();
    let mut ui = open(&path);
    let text = ui.state().0.t("viewer.pdf.as_text");
    ui.get_by_label(&text).click();
    wait_for(&mut ui, "OCR options");
    let attribution = "PdfCraft by ArtCraft Team";
    assert!(!contains(&ui, attribution));

    let before = serde_json::to_value(&ui.state().0.settings).unwrap();
    ui.get_by_label("OCR options").click();
    wait_for(&mut ui, attribution);
    assert!(contains(&ui, "MIT OR Apache-2.0"));
    assert!(
        !ui.output()
            .platform_output
            .commands
            .iter()
            .any(|command| { matches!(command, egui::OutputCommand::OpenUrl(_)) })
    );
    ui.get_by_label("Not now").click();
    wait_for(&mut ui, "OCR options");

    assert!(!contains(&ui, attribution));
    assert!(contains(&ui, "OCR options"));
    assert!(
        !ui.output()
            .platform_output
            .commands
            .iter()
            .any(|command| { matches!(command, egui::OutputCommand::OpenUrl(_)) })
    );
    assert_eq!(std::fs::read(&path).unwrap(), pdf);
    assert_eq!(
        serde_json::to_value(&ui.state().0.settings).unwrap(),
        before
    );
    assert!(ui.state().0.egress_broker().grants().is_empty());

    ui.get_by_label("OCR options").click();
    wait_for(&mut ui, attribution);
    for (label, url) in [
        (attribution, "https://github.com/storytold/pdfcraft"),
        (
            "Open official release page",
            "https://github.com/storytold/pdfcraft/releases/tag/v0.23.2",
        ),
    ] {
        ui.get_by_label(label).click();
        ui.step();
        assert!(ui.output().platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::OpenUrl(link) if link.url == url)
        }));
    }
}

/// Closing the F3 preview while an Office document is opening must stop the worker and drop its
/// result, not leave it to finish against a document nobody is looking at.
#[test]
fn closing_the_viewer_during_an_office_open_cancels_the_worker() {
    use super::document_text::OfficePreview;
    use rc_viewer::{Document, DocumentError, DocumentFormat};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, mpsc};

    let (started_tx, started) = mpsc::channel();
    let (release_tx, release) = mpsc::channel::<()>();
    let release = Mutex::new(release);
    let (seen_tx, seen) = mpsc::channel();
    let opener = move |_path: &std::path::Path,
                       _format: DocumentFormat,
                       cancel: &AtomicBool|
          -> Result<Document, DocumentError> {
        let _ = started_tx.send(());
        if release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .is_err()
        {
            let _ = seen_tx.send(false);
            return Err(DocumentError::Input);
        }
        let cancelled = cancel.load(Ordering::Relaxed);
        let _ = seen_tx.send(cancelled);
        if cancelled {
            Err(DocumentError::Cancelled)
        } else {
            Err(DocumentError::Input)
        }
    };
    let mut viewer = ViewerUi::default();
    let office = OfficePreview::with_opener(
        std::path::PathBuf::from("/nonexistent.docx"),
        DocumentFormat::Docx,
        opener,
    );
    let cancel = office.cancel_flag();
    viewer.office = Some(office);
    viewer.office.as_mut().unwrap().request(1);
    started
        .recv_timeout(Duration::from_secs(5))
        .expect("the worker reached the open");
    assert!(!cancel.load(Ordering::Relaxed), "the preview is still open");

    viewer.cancel_document_workers();
    assert!(viewer.office.is_none(), "the close drops the preview");
    assert!(
        cancel.load(Ordering::Relaxed),
        "and the worker's own flag is set"
    );

    release_tx.send(()).expect("the test releases the open");
    assert!(
        seen.recv_timeout(Duration::from_secs(5))
            .expect("the worker finished"),
        "the worker observed the close as cancellation"
    );
}
