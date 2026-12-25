//! The Capacity & Billing view (priority 1, Phase 39.3).
//!
//! One drawing function serves the left panel, the right panel and the detached window, exactly as the
//! workload board and the Providers view do. Every fact comes from [`rc_runtime::billing_view`], which
//! decides what may be shown and what kind of number each value is; this file decides how it looks.
//!
//! Three drawing rules follow from that division. A measured figure and an estimate are drawn as
//! different things — the estimate always carries its basis beside it. A balance is drawn with its own
//! currency and never as a share of anything. And a state the application is unsure about says so: a
//! stale reading, an unavailable provider and an unconfigured account are three different sentences.
//!
//! The refresh control is the only action, and it never blocks: it asks the application to start a
//! bounded read on a worker thread, and the reading appears when it arrives.

use crate::model::{Model, PanelSurface, Side};
use crate::theme::Palette;
use crate::ui::panel_bar;
use egui::RichText;
use rc_runtime::billing_view::{BillingRow, BudgetRow, GroupRow, LimitRow, Nature, Reading};

/// Draw the view in its own window; returns true when the window should close.
pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    let mut open = true;
    let mut restored = false;
    egui::Window::new(model.t("billing.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([720.0, 480.0])
        .show(ctx, |ui| {
            restored = body(ui, model, palette, None);
        });
    !open || restored
}

/// Draw the view inside a panel.
pub fn embedded(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, side: Side) {
    egui::Frame::new()
        .fill(palette.background)
        .stroke(egui::Stroke::new(1.0, palette.panel_border))
        .inner_margin(egui::Margin::same(4))
        .show(ui, |ui| {
            let _ = body(ui, model, palette, Some(side));
        });
}

/// The shared drawing. Returns true when a detached window asked to be restored into a panel.
fn body(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, place: Option<Side>) -> bool {
    let bar = panel_bar::surface_header(ui, model, palette, place, PanelSurface::Billing);
    if panel_bar::apply(model, place, PanelSurface::Billing, bar) {
        return place.is_none();
    }
    ui.horizontal_wrapped(|ui| {
        // The one action: a bounded read on a worker thread, never on this one.
        let busy = model.balance_read_running();
        if ui
            .add_enabled(!busy, egui::Button::new(model.t("billing.refresh")))
            .clicked()
        {
            match model.start_balance_refresh() {
                Ok(()) => {}
                Err(reason) => model.report(reason),
            }
        }
        if busy {
            ui.label(
                RichText::new(model.t("billing.refreshing"))
                    .small()
                    .color(palette.hidden),
            );
        }
        let last = model.last_balance_read();
        match last {
            Some(at) => {
                ui.label(
                    RichText::new(model.tf(
                        "billing.last_read",
                        &[("at", &crate::model::workloadrun::clock_label(at))],
                    ))
                    .small()
                    .color(palette.hidden),
                );
            }
            None => {
                ui.label(
                    RichText::new(model.t("billing.never_read"))
                        .small()
                        .color(palette.hidden),
                );
            }
        }
    });
    ui.separator();
    let rows = model.billing_rows();
    if rows.is_empty() {
        ui.label(RichText::new(model.t("billing.empty")).color(palette.hidden));
        return false;
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for row in &rows {
                draw_row(ui, model, palette, row);
            }
        });
    false
}

/// Draw one row.
fn draw_row(ui: &mut egui::Ui, model: &Model, palette: &Palette, row: &BillingRow) {
    match row {
        BillingRow::Balance(row) => {
            let title = model.tf(
                "billing.balance.title",
                &[
                    ("connection", row.connection.as_str()),
                    ("currency", row.currency.as_str()),
                ],
            );
            egui::CollapsingHeader::new(RichText::new(title))
                .id_salt(("billing-balance", &row.connection, &row.currency))
                .default_open(true)
                .show(ui, |ui| {
                    draw_nature(ui, model, palette, Nature::Reported);
                    if !row.total.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(model.t("billing.balance.total")).small());
                            ui.label(RichText::new(&row.total).strong());
                            ui.label(RichText::new(&row.currency).small());
                        });
                    }
                    for (key, value) in [
                        ("billing.balance.granted", &row.granted),
                        ("billing.balance.topped_up", &row.topped_up),
                    ] {
                        if let Some(value) = value {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(model.t(key)).small());
                                ui.label(RichText::new(value));
                            });
                        }
                    }
                    draw_reading(ui, model, palette, &row.state);
                    draw_provenance(
                        ui,
                        model,
                        palette,
                        &row.provenance.source,
                        row.provenance.at,
                    );
                    ui.label(
                        RichText::new(model.t("billing.balance.not_a_quota"))
                            .small()
                            .color(palette.hidden),
                    );
                });
        }
        BillingRow::Budget(row) => draw_budget(ui, model, palette, row),
        BillingRow::Limit(row) => draw_limit(ui, model, palette, row),
        BillingRow::Group(row) => draw_group(ui, model, palette, row),
    }
}

/// One owner-configured allowance: what is spent, what is left, what it may have cost.
fn draw_budget(ui: &mut egui::Ui, model: &Model, palette: &Palette, row: &BudgetRow) {
    let title = model.tf("billing.budget.title", &[("id", row.id.as_str())]);
    egui::CollapsingHeader::new(RichText::new(title))
        .id_salt(("billing-budget", &row.id))
        .default_open(true)
        .show(ui, |ui| {
            draw_nature(ui, model, palette, Nature::Measured);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(model.t("billing.budget.limit")).small());
                ui.label(
                    RichText::new(model.tf(
                        "billing.budget.tokens",
                        &[("tokens", &row.limit.to_string()), ("period", &row.period)],
                    ))
                    .strong(),
                );
                ui.label(RichText::new(model.t("billing.budget.remaining")).small());
                match row.remaining {
                    Some(tokens) => ui.label(RichText::new(tokens.to_string()).strong()),
                    None => ui.label(
                        RichText::new(model.t("billing.budget.unknown")).color(palette.warning),
                    ),
                };
            });
            draw_reading(ui, model, palette, &row.state);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(model.t("billing.budget.used")).small());
                ui.label(
                    RichText::new(model.tf(
                        "billing.budget.used_detail",
                        &[
                            ("tokens", &row.used_tokens.to_string()),
                            ("requests", &row.requests.to_string()),
                        ],
                    ))
                    .small(),
                );
            });
            if row.split_charges > 0 {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(model.t("billing.budget.split")).small());
                    ui.label(
                        RichText::new(model.tf(
                            "billing.budget.split_detail",
                            &[
                                ("input", &row.input_tokens.to_string()),
                                ("output", &row.output_tokens.to_string()),
                                ("split", &row.split_charges.to_string()),
                            ],
                        ))
                        .small()
                        .color(palette.hidden),
                    );
                });
            }
            // The estimate is a distinct figure with its own label: it is never drawn as a measurement.
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(model.t("billing.estimate.title"))
                        .small()
                        .color(palette.hidden),
                );
                match row.estimate_micros {
                    Some(micros) => ui.label(
                        RichText::new(
                            model.tf("billing.estimate.value", &[("micros", &micros.to_string())]),
                        )
                        .small(),
                    ),
                    None => ui.label(
                        RichText::new(model.t(row.estimate_state.label_key()))
                            .small()
                            .color(palette.hidden),
                    ),
                };
            });
            if let Some(reason) = row.estimate_state.detail() {
                ui.label(RichText::new(reason).small().color(palette.hidden));
            }
            for line in &row.estimate_basis {
                ui.label(
                    RichText::new(format!("• {line}"))
                        .small()
                        .color(palette.hidden),
                );
            }
            if !row.models.is_empty() {
                ui.label(
                    RichText::new(model.tf(
                        "billing.budget.models",
                        &[("models", &row.models.join(", "))],
                    ))
                    .small()
                    .color(palette.hidden),
                );
            }
        });
}

/// One rate limit being waited out.
fn draw_limit(ui: &mut egui::Ui, model: &Model, palette: &Palette, row: &LimitRow) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(model.tf("billing.limit.row", &[("scope", &row.scope)]))
                .strong()
                .color(palette.warning),
        );
        ui.label(
            RichText::new(model.tf(
                "billing.limit.until",
                &[("at", &crate::model::workloadrun::clock_label(row.until))],
            ))
            .small(),
        );
        ui.label(RichText::new(&row.evidence).small().color(palette.hidden));
    });
    draw_reading(ui, model, palette, &row.state);
}

/// One declared group of connections sharing a capacity or an account.
fn draw_group(ui: &mut egui::Ui, model: &Model, palette: &Palette, row: &GroupRow) {
    let key = if row.capacity {
        "billing.group.capacity"
    } else {
        "billing.group.billing"
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.tf(key, &[("group", &row.group)])).strong());
        ui.label(
            RichText::new(row.members.join(", "))
                .small()
                .color(palette.hidden),
        );
    });
    if row.capacity && !row.books_together {
        // The one state the owner can act on: this application's own figures would count the group's
        // usage more than once until the models share one allowance.
        ui.label(
            RichText::new(model.t("billing.group.not_together"))
                .small()
                .color(palette.warning),
        );
    }
}

/// State the kind of number a row is about.
fn draw_nature(ui: &mut egui::Ui, model: &Model, palette: &Palette, nature: Nature) {
    ui.label(
        RichText::new(model.t(nature.label_key()))
            .small()
            .italics()
            .color(palette.hidden),
    );
}

/// Draw one reading state, with its reason when it has one.
fn draw_reading(ui: &mut egui::Ui, model: &Model, palette: &Palette, state: &Reading) {
    let colour = if state.is_attention() {
        palette.warning
    } else {
        palette.hidden
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(model.t(state.label_key()))
                .small()
                .color(colour),
        );
        if let Reading::Stale { age_seconds } = state {
            ui.label(
                RichText::new(model.tf(
                    "billing.state.age",
                    &[("minutes", &(age_seconds / 60).to_string())],
                ))
                .small()
                .color(colour),
            );
        }
        if let Some(reason) = state.detail() {
            ui.label(RichText::new(reason).small().color(palette.hidden));
        }
    });
}

/// Draw where a reading came from and when.
fn draw_provenance(ui: &mut egui::Ui, model: &Model, palette: &Palette, source: &str, at: i64) {
    ui.label(
        RichText::new(model.tf(
            "billing.provenance",
            &[
                ("source", source),
                ("at", &crate::model::workloadrun::clock_label(at)),
            ],
        ))
        .small()
        .color(palette.hidden),
    );
}
