//! The reviewed model removal, drawn (Phase 39.4).
//!
//! One window, and the same rule the other management surfaces follow: the ordinary line says what will
//! happen, and the technical detail is available rather than mandatory. What the owner must be able to see
//! before confirming, in their words:
//!
//! * the exact provider and model identifier, and the artifact revision when the provider reports one;
//! * whether it is **installed** and whether it is **loaded**, which are different questions;
//! * the routes and locked assignments that reference it, and whether ordinary chat was pointed at it;
//! * any workload this application is running on it — which blocks the removal instead of being terminated;
//! * what this build cannot know: how much space actually comes back (layers may be shared), whether the
//!   engine's store keeps an effect elsewhere, and whether another tool is using the model.
//!
//! Nothing is deleted while the window is open. The button is the only path to the provider's own removal,
//! and the application revalidates the evidence immediately before it acts.

use crate::model::Model;
use crate::model::remove::RemovalDraft;
use crate::theme::Palette;
use egui::RichText;
use rc_runtime::model_remove::{RemovalUncertainty, RouteUse};

/// Draw the removal window; returns true when the window should close.
pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    let mut open = true;
    egui::Window::new(model.t("remove.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([620.0, 460.0])
        .show(ctx, |ui| {
            body(ui, model, palette);
        });
    !open
}

fn body(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    let Some(draft) = model.removal_draft().cloned() else {
        ui.label(RichText::new(model.t("remove.empty")).color(palette.hidden));
        return;
    };
    ui.label(
        RichText::new(model.t("remove.subtitle"))
            .small()
            .color(palette.hidden),
    );
    ui.add_space(4.0);
    facts(ui, model, palette, &draft);
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        let can = draft.can_remove();
        if ui
            .add_enabled(can, egui::Button::new(model.t("remove.confirm")))
            .clicked()
        {
            let _ = model.remove_approve();
        }
        if ui.button(model.t("remove.close")).clicked() {
            model.show_remove_window = false;
            model.removal_draft = None;
        }
    });
    if !draft.can_remove() {
        ui.label(
            RichText::new(model.t("remove.refused.workload"))
                .small()
                .color(palette.warning),
        );
    }
    if !draft.status.is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new(&draft.status).color(palette.accent));
    }
}

fn facts(ui: &mut egui::Ui, model: &Model, palette: &Palette, draft: &RemovalDraft) {
    let evidence = &draft.evidence;
    let line = |ui: &mut egui::Ui, text: String| {
        ui.label(RichText::new(text).small());
    };
    line(
        ui,
        model.tf(
            "remove.fact.model",
            &[("provider", &evidence.kind), ("model", &evidence.model)],
        ),
    );
    if let Some(digest) = &evidence.digest {
        line(
            ui,
            model.tf("remove.fact.revision", &[("digest", &short(digest))]),
        );
    }
    if let Some(listed) = &evidence.listed {
        line(ui, model.tf("remove.fact.listed", &[("id", listed)]));
    }
    // Installed and loaded are two facts, reported as two, because a loaded model may simply be idle.
    match evidence.loaded {
        Some(true) => line(ui, model.t("remove.fact.loaded").to_string()),
        Some(false) => line(ui, model.t("remove.fact.not_loaded").to_string()),
        None => line(ui, model.t("remove.unknown.loaded").to_string()),
    }
    match evidence.reported_bytes {
        Some(bytes) => line(
            ui,
            model.tf(
                "remove.fact.size",
                &[("size", &crate::model::install::install_size(bytes))],
            ),
        ),
        None => line(ui, model.t("remove.fact.size.unknown").to_string()),
    }
    line(
        ui,
        model.tf(
            "remove.fact.others",
            &[("count", &evidence.other_models.to_string())],
        ),
    );
    // Routes, with their locks: the owner must see what stops being served before confirming.
    if evidence.routes.is_empty() {
        line(ui, model.t("remove.routes.none").to_string());
    } else {
        let names: Vec<String> = evidence
            .routes
            .iter()
            .map(|route| route_label(model, route))
            .collect();
        ui.label(
            RichText::new(model.tf("remove.fact.routes", &[("routes", &names.join(", "))]))
                .small()
                .color(palette.warning),
        );
    }
    if evidence.selected_for_chat {
        ui.label(
            RichText::new(model.t("remove.fact.chat"))
                .small()
                .color(palette.warning),
        );
    }
    // A running workload is a *blocker*, not something to stop on the owner's behalf.
    if !evidence.workloads.is_empty() {
        let names = evidence.workloads.join(", ");
        ui.label(
            RichText::new(model.tf("remove.fact.workloads", &[("ids", &names)]))
                .color(palette.warning),
        );
    }
    // What nothing here can establish.
    let unknowns: Vec<String> = evidence
        .unknown
        .iter()
        .map(|uncertainty| model.t(uncertainty_code(*uncertainty)))
        .collect();
    if !unknowns.is_empty() {
        ui.add_space(2.0);
        ui.label(
            RichText::new(model.tf("remove.fact.unknown", &[("list", &unknowns.join(", "))]))
                .small()
                .color(palette.hidden),
        );
    }
}

fn route_label(model: &Model, route: &RouteUse) -> String {
    let name = match rc_core::model_assignment::Responsibility::from_code(&route.task) {
        Some(role) => model.t(role.label_key()),
        None => route.task.clone(),
    };
    let mut label = name;
    if route.locked {
        label.push_str(&format!(" ({})", model.t("remove.routes.locked")));
    }
    if route.primary {
        label.push_str(&format!(" ({})", model.t("remove.routes.primary")));
    }
    label
}

fn uncertainty_code(uncertainty: RemovalUncertainty) -> &'static str {
    uncertainty.code()
}

/// A digest as a person reads it: the first characters, which is enough to tell revisions apart.
fn short(digest: &str) -> String {
    digest.chars().take(19).collect()
}
