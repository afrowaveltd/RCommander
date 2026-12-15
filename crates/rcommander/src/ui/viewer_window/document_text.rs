//! Text for the F3 document views, loaded one unit at a time through the shared reader.

use crate::model::Model;
use egui::{Context, RichText, TextStyle, Ui};
use rc_core::{capabilities::acquisition::CapabilityGoal, format::format_size_unit};
use rc_viewer::{
    Block, CapabilityGap, Content, Document, DocumentError, DocumentFormat, LogicalLocation,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

struct ReadUnit {
    document: Arc<Document>,
    block: Result<Block, DocumentError>,
}

struct Reading {
    number: u32,
    result: Receiver<Result<ReadUnit, DocumentError>>,
}

/// How the text worker opens a document.
///
/// The real one is [`Document::open`]. Making it a field lets a test hold the open at a known
/// point and close the preview there, which is the only deterministic way to exercise cancellation
/// during opening; a timing-based test would be a race with the filesystem.
type Opener =
    dyn Fn(&Path, DocumentFormat, &AtomicBool) -> Result<Document, DocumentError> + Send + Sync;

fn open_document(
    path: &Path,
    format: DocumentFormat,
    cancel: &AtomicBool,
) -> Result<Document, DocumentError> {
    Document::open(path, format, cancel)
}

pub(super) struct DocumentText {
    path: PathBuf,
    format: DocumentFormat,
    cancel: Arc<AtomicBool>,
    opener: Arc<Opener>,
    document: Option<Arc<Document>>,
    reading: Option<Reading>,
    displayed: Option<(u32, Result<Block, DocumentError>)>,
    show_ocr_options: bool,
}

impl Drop for DocumentText {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl DocumentText {
    pub fn new(path: PathBuf, format: DocumentFormat) -> Self {
        Self {
            path,
            format,
            cancel: Arc::new(AtomicBool::new(false)),
            opener: Arc::new(open_document),
            document: None,
            reading: None,
            displayed: None,
            show_ocr_options: false,
        }
    }

    /// A reader with a test-owned opener, so an open can be held and then cancelled.
    #[cfg(test)]
    pub(super) fn with_opener<F>(path: PathBuf, format: DocumentFormat, opener: F) -> Self
    where
        F: Fn(&Path, DocumentFormat, &AtomicBool) -> Result<Document, DocumentError>
            + Send
            + Sync
            + 'static,
    {
        Self {
            path,
            format,
            cancel: Arc::new(AtomicBool::new(false)),
            opener: Arc::new(opener),
            document: None,
            reading: None,
            displayed: None,
            show_ocr_options: false,
        }
    }

    /// The shared stop flag, so a test can observe that closing the preview set it.
    #[cfg(test)]
    pub(super) fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    pub fn units(&self) -> Option<u32> {
        self.document.as_ref().map(|document| document.units())
    }

    fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    fn request(&mut self, number: u32) {
        self.show_ocr_options = false;
        let path = self.path.clone();
        let format = self.format;
        let cancel = self.cancel.clone();
        let opener = self.opener.clone();
        let current = self.document.clone();
        let (sender, result) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("document-preview-text".into())
            .spawn(move || {
                let read = || {
                    let document = match current {
                        Some(document) => document,
                        None => Arc::new((opener)(&path, format, &cancel)?),
                    };
                    let block = document.unit_at(number, &cancel);
                    Ok(ReadUnit { document, block })
                };
                let _ = sender.send(read());
            });
        if spawned.is_ok() {
            self.reading = Some(Reading { number, result });
        } else {
            self.displayed = Some((number, Err(DocumentError::Input)));
        }
    }

    pub fn poll(&mut self, ctx: &Context) {
        let Some(reading) = &self.reading else {
            return;
        };
        let number = reading.number;
        let result = match reading.result.try_recv() {
            Ok(Ok(ReadUnit { document, block })) => {
                self.document = Some(document);
                block
            }
            Ok(Err(error)) => Err(error),
            Err(TryRecvError::Disconnected) => Err(DocumentError::Input),
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(50));
                return;
            }
        };
        self.reading = None;
        self.displayed = Some((number, result));
    }

    pub fn show(&mut self, ui: &mut Ui, model: &Model, number: u32, wraps: bool) {
        let has_requested_unit = self
            .displayed
            .as_ref()
            .is_some_and(|(loaded, _)| *loaded == number);
        if !has_requested_unit && !self.is_reading() {
            self.request(number);
        }
        let Some((loaded, result)) = &self.displayed else {
            self.show_loading(ui, model);
            return;
        };
        if *loaded != number || self.is_reading() {
            self.show_loading(ui, model);
            return;
        }

        let block = match result {
            Ok(block) => block,
            Err(error) => {
                show_error(ui, model, error);
                return;
            }
        };
        if matches!(block.location, LogicalLocation::SheetRange { .. }) {
            ui.label(block.location.id());
        }
        if block.content != Content::Text {
            if self.format == DocumentFormat::Pdf {
                ui.label(model.t("viewer.document.no_text_page"));
                self.ocr_options(ui, model);
            } else {
                ui.label(model.t("viewer.document.no_text_unit"));
            }
            return;
        }
        egui::ScrollArea::both()
            .id_salt(("document-text-scroll", number))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let label = egui::Label::new(
                    RichText::new(&block.text)
                        .monospace()
                        .text_style(TextStyle::Small),
                )
                .selectable(true);
                ui.add(if wraps { label.wrap() } else { label.extend() });
            });
    }

    fn ocr_options(&mut self, ui: &mut Ui, model: &Model) {
        let Some(offer) = CapabilityGoal::PdfOcr.offer() else {
            return;
        };
        if !self.show_ocr_options {
            if ui.button(model.t("viewer.ocr.options")).clicked() {
                self.show_ocr_options = true;
                ui.ctx().request_repaint();
            }
            return;
        }
        ui.group(|ui| {
            ui.label(model.tf("viewer.ocr.manual", &[("app", offer.name)]));
            ui.hyperlink_to(
                model.tf(
                    "viewer.ocr.credit",
                    &[("app", offer.name), ("author", offer.author)],
                ),
                offer.project_url,
            );
            ui.label(model.tf(
                "viewer.ocr.package",
                &[
                    ("version", offer.version),
                    ("license", offer.license),
                    ("asset", offer.asset),
                    ("size", &format_size_unit(offer.download_bytes)),
                ],
            ));
            ui.hyperlink_to(model.t("viewer.ocr.release"), offer.release_url);
            if ui.button(model.t("viewer.ocr.decline")).clicked() {
                self.show_ocr_options = false;
                ui.ctx().request_repaint();
            }
        });
    }

    fn show_loading(&self, ui: &mut Ui, model: &Model) {
        ui.spinner();
        ui.label(model.t(if self.format == DocumentFormat::Pdf {
            "viewer.pdf.loading"
        } else {
            "viewer.document.loading"
        }));
        ui.ctx().request_repaint_after(Duration::from_millis(50));
    }
}

pub(super) struct OfficePreview {
    text: DocumentText,
    number: u32,
}

impl OfficePreview {
    pub fn new(path: PathBuf, format: DocumentFormat) -> Self {
        Self {
            text: DocumentText::new(path, format),
            number: 1,
        }
    }

    /// A preview whose open can be held by a test.
    #[cfg(test)]
    pub(super) fn with_opener<F>(path: PathBuf, format: DocumentFormat, opener: F) -> Self
    where
        F: Fn(&std::path::Path, DocumentFormat, &AtomicBool) -> Result<Document, DocumentError>
            + Send
            + Sync
            + 'static,
    {
        Self {
            text: DocumentText::with_opener(path, format, opener),
            number: 1,
        }
    }

    /// Start the same worker the window starts, without needing a frame.
    #[cfg(test)]
    pub(super) fn request(&mut self, number: u32) {
        self.text.request(number);
    }

    /// The shared stop flag, so a test can observe the close reaching the worker.
    #[cfg(test)]
    pub(super) fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.text.cancel_flag()
    }

    pub fn show(&mut self, ui: &mut Ui, model: &Model, wraps: &mut bool) {
        self.text.poll(ui.ctx());
        if let Some(document) = &self.text.document {
            let count = document.units();
            let busy = self.text.is_reading();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        !busy && self.number > 1,
                        egui::Button::new(model.t("viewer.document.previous")),
                    )
                    .clicked()
                {
                    self.number -= 1;
                }
                ui.label(model.tf(
                    "viewer.document.position",
                    &[
                        ("unit", &model.t(document.unit().key())),
                        ("number", &self.number.to_string()),
                        ("total", &count.to_string()),
                    ],
                ));
                if ui
                    .add_enabled(
                        !busy && self.number < count,
                        egui::Button::new(model.t("viewer.document.next")),
                    )
                    .clicked()
                {
                    self.number += 1;
                }
                ui.checkbox(wraps, model.t("viewer.wrap"));
            });
        }
        self.text.show(ui, model, self.number, *wraps);
    }
}

fn show_error(ui: &mut Ui, model: &Model, error: &DocumentError) {
    if let Some(gap) = CapabilityGap::of(error) {
        ui.label(model.tf(
            "viewer.gap.message",
            &[("component", &model.t(gap.component.key()))],
        ));
        ui.label(model.t(gap.component.obtain()));
    } else {
        ui.label(model.t(error.key()));
    }
}
