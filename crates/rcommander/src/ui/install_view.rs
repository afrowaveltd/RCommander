//! The reviewed model installation, drawn (Phase 39.4).
//!
//! One window, three states, and the same progressive-disclosure rule the Model Library follows:
//!
//! * **Deciding.** An identifier field, the facts a review actually established — provider, where the
//!   engine keeps models when this build can name it, the size the provider reported, the free space, what
//!   the model will want in memory — and a plain list of what could *not* be established. A beginner types
//!   a name and reads one screen; quantization, layer sharing and cache sizes are not asked for.
//! * **Downloading.** The provider's own words for the current step, the bytes, a percentage only when a
//!   total was announced, a measured speed, and a cancel button. The window never blocks: the download runs
//!   on its worker and this only reads the progress it writes.
//! * **Finished.** What was verified, in one sentence, and the offer of the bounded model test the review
//!   may have asked for. Nothing is activated.
//!
//! The review is the whole point: nothing here starts a download that the owner did not read first.

use crate::model::Model;
use crate::model::install::{InstallDraft, install_size};
use crate::theme::Palette;
use egui::RichText;
use rc_core::hardware::Fit;
use rc_runtime::model_install::{InstallProgress, InstallRefusal, Uncertainty};

/// Draw the installation window; returns true when the window should close.
pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    let mut open = true;
    egui::Window::new(model.t("install.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([620.0, 520.0])
        .show(ctx, |ui| {
            body(ui, model, palette);
        });
    !open
}

fn body(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    if model.install_is_running() {
        running(ui, model, palette);
        return;
    }
    deciding(ui, model, palette);
}

/// The review: what will happen, from what is known.
fn deciding(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    let Some(draft) = model.install_draft().cloned() else {
        ui.label(RichText::new(model.t("install.empty")).color(palette.hidden));
        return;
    };
    ui.label(
        RichText::new(model.t("install.subtitle"))
            .small()
            .color(palette.hidden),
    );
    ui.add_space(4.0);
    // The provider, when there is a choice, and the identifier.
    let connections = model.installable_connections();
    let mut connection = draft.connection.clone();
    if connections.len() > 1 {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(model.t("install.provider")).small());
            egui::ComboBox::from_id_salt("install-connection")
                .selected_text(connection.clone())
                .width(180.0)
                .show_ui(ui, |ui| {
                    for id in &connections {
                        ui.selectable_value(&mut connection, id.clone(), id);
                    }
                });
        });
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("install.model")).small());
        let mut text = draft.model.clone();
        let response = ui.add(
            egui::TextEdit::singleline(&mut text)
                .hint_text(model.t("install.model.hint"))
                .desired_width(320.0)
                .id_salt("install-model"),
        );
        if response.changed() {
            model.install_set_model(&text);
        }
        // The official catalogue is a link, not a scraper: no programmatic catalogue exists, and a
        // hand-maintained list would pretend to be complete.
        ui.hyperlink_to(model.t("install.catalogue"), "https://ollama.com/search");
    });
    if connection != draft.connection {
        model.install_set_connection(&connection);
    }
    ui.add_space(6.0);
    match (&draft.review, &draft.refusal) {
        (Some(review), _) => {
            facts(ui, model, palette, review);
            ui.add_space(4.0);
            let mut test_after = draft.test_after;
            if ui
                .checkbox(&mut test_after, model.t("install.test_after"))
                .on_hover_text(model.t("install.test_after.hint"))
                .changed()
            {
                model.install_set_test_after(test_after);
            }
        }
        (_, Some(refusal)) => refusal_line(ui, model, palette, refusal),
        _ => {
            ui.label(
                RichText::new(model.t("install.model.needed"))
                    .small()
                    .color(palette.hidden),
            );
        }
    }
    if !draft.status.is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new(&draft.status).color(palette.accent));
    }
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        let can = draft.can_install();
        if ui
            .add_enabled(can, egui::Button::new(model.t("install.begin")))
            .clicked()
        {
            let _ = model.install_approve();
        }
        if ui.button(model.t("install.close")).clicked() {
            model.show_install_window = false;
            model.install_draft = None;
        }
        if !can && draft.refusal.is_none() && !draft.model.trim().is_empty() {
            ui.label(
                RichText::new(model.t("install.model.needed"))
                    .small()
                    .color(palette.warning),
            );
        }
    });
}

/// The facts a review established, and the ones it could not.
fn facts(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    review: &rc_runtime::model_install::InstallReview,
) {
    let line = |ui: &mut egui::Ui, text: String| {
        ui.label(RichText::new(text).small());
    };
    line(
        ui,
        model.tf(
            "install.fact.model",
            &[("provider", &review.kind), ("model", &review.model)],
        ),
    );
    match &review.destination {
        Some(path) => line(ui, model.tf("install.fact.destination", &[("path", path)])),
        None => line(ui, model.t("install.fact.destination.unknown").to_string()),
    }
    match review.expected_bytes {
        Some(bytes) => line(
            ui,
            model.tf("install.fact.size", &[("size", &install_size(bytes))]),
        ),
        None => line(ui, model.t("install.fact.size.unknown").to_string()),
    }
    match review.disk.available_bytes {
        Some(bytes) => line(
            ui,
            model.tf("install.fact.disk", &[("free", &install_size(bytes))]),
        ),
        None => line(ui, model.t("install.fact.disk.unknown").to_string()),
    }
    // The fit verdict, when there was something to compare.
    if review.fit != Fit::Unknown {
        line(
            ui,
            model.tf(
                "install.fact.fit",
                &[
                    ("verdict", &model.t(review.fit.code())),
                    ("headroom", &install_size(review.headroom_bytes)),
                ],
            ),
        );
    }
    if let Some(needed) = review.need.estimated_need_bytes {
        line(
            ui,
            model.tf(
                "install.fact.memory",
                &[("estimate", &install_size(needed))],
            ),
        );
    }
    if let Some(digest) = &review.replaces {
        ui.label(
            RichText::new(model.tf(
                "install.fact.replaces",
                &[("digest", &digest.chars().take(19).collect::<String>())],
            ))
            .small()
            .color(palette.warning),
        );
    }
    if review.already_present {
        ui.label(
            RichText::new(model.t("install.fact.present"))
                .small()
                .color(palette.warning),
        );
    }
    // Everything this review could not establish, in the owner's words.
    let unknowns: Vec<String> = review
        .uncertainty
        .iter()
        .map(|uncertainty| model.t(uncertainty_code(*uncertainty)))
        .collect();
    if !unknowns.is_empty() {
        ui.add_space(2.0);
        ui.label(
            RichText::new(model.tf("install.fact.unknown", &[("list", &unknowns.join(", "))]))
                .small()
                .color(palette.hidden),
        );
    }
}

/// Why no review could be built, with the one thing the owner can do about it.
fn refusal_line(ui: &mut egui::Ui, model: &Model, palette: &Palette, refusal: &InstallRefusal) {
    ui.label(
        RichText::new(model.t(refusal.code()))
            .small()
            .color(palette.warning),
    );
    match refusal {
        InstallRefusal::NoRoom {
            needed_bytes,
            available_bytes,
        } => {
            ui.label(
                RichText::new(model.tf(
                    "install.refused.room.detail",
                    &[
                        ("needed", &install_size(*needed_bytes)),
                        ("free", &install_size(*available_bytes)),
                    ],
                ))
                .small()
                .color(palette.hidden),
            );
        }
        InstallRefusal::BadIdentifier { model: typed } => {
            ui.label(
                RichText::new(model.tf("install.refused.identifier.detail", &[("model", typed)]))
                    .small()
                    .color(palette.hidden),
            );
        }
        _ => {}
    }
}

/// The download, while it runs.
fn running(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    let progress = model.install_progress().unwrap_or_default();
    let draft = model.install_draft().cloned();
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(
                draft
                    .as_ref()
                    .map(|draft| draft.model.clone())
                    .unwrap_or_default(),
            )
            .strong(),
        );
        ui.label(
            RichText::new(model.t("install.running.label"))
                .small()
                .color(palette.hidden),
        );
    });
    // The provider's own step, when it named one.
    if !progress.operation.is_empty() {
        ui.label(
            RichText::new(&progress.operation)
                .small()
                .monospace()
                .color(palette.hidden),
        );
    }
    ui.add_space(4.0);
    match progress.percent() {
        Some(percent) => {
            // A real ratio of announced bytes: the percentage exists because a total does.
            ui.add(egui::ProgressBar::new(f32::from(percent) / 100.0).text(format!("{percent}%")));
        }
        None => {
            // No total, so no percentage — the bar would be an invention.
            ui.add(egui::ProgressBar::new(0.0).text(model.t("install.progress.unknown_total")));
        }
    }
    ui.label(
        RichText::new(bytes_line(model, &progress))
            .small()
            .color(palette.hidden),
    );
    if let Some(rate) = progress.bytes_per_second {
        let mut text = model.tf("install.progress.speed", &[("rate", &install_size(rate))]);
        if let Some(remaining) = progress.remaining {
            text.push_str(&model.tf(
                "install.progress.remaining",
                &[("time", &duration(remaining))],
            ));
        }
        ui.label(RichText::new(text).small().color(palette.hidden));
    }
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("install.cancel")).clicked() {
            let _ = model.install_cancel();
        }
        ui.label(
            RichText::new(model.t("install.cancel.hint"))
                .small()
                .color(palette.hidden),
        );
    });
}

fn bytes_line(model: &Model, progress: &InstallProgress) -> String {
    match progress.total_bytes {
        Some(total) => model.tf(
            "install.progress.bytes",
            &[
                ("done", &install_size(progress.downloaded_bytes)),
                ("total", &install_size(total)),
            ],
        ),
        None => model.tf(
            "install.progress.bytes_no_total",
            &[("done", &install_size(progress.downloaded_bytes))],
        ),
    }
}

fn duration(remaining: std::time::Duration) -> String {
    let seconds = remaining.as_secs();
    if seconds >= 3600 {
        format!("{}h {:02}m", seconds / 3600, (seconds % 3600) / 60)
    } else if seconds >= 60 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

/// The stable code for an uncertainty, so the surface translates it rather than printing a variant.
fn uncertainty_code(uncertainty: Uncertainty) -> &'static str {
    uncertainty.code()
}

impl Model {
    /// Connections this build could install a model on, in catalogue order.
    pub fn installable_connections(&self) -> Vec<String> {
        self.settings
            .agent
            .model_catalog
            .connections
            .iter()
            .filter(|connection| rc_runtime::model_install::can_install(connection))
            .map(|connection| connection.id.clone())
            .collect()
    }

    /// The installation draft as the window draws it, for tests and for a future TUI.
    pub fn install_draft_snapshot(&self) -> Option<InstallDraft> {
        self.install_draft.clone()
    }
}
