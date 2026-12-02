//! Compact status and optional source controls for explicit original-file analysis.

use super::{ChatUi, row};
use crate::{model::Model, theme::Palette};
use egui::RichText;

pub(super) fn controls(
    ui: &mut egui::Ui,
    model: &Model,
    state: &mut ChatUi,
    palette: &Palette,
    running: bool,
) -> bool {
    ui.label(
        RichText::new(model.t("ai.chat.analysis_local"))
            .strong()
            .color(palette.warning),
    )
    .on_hover_text(privacy_hint(model));
    let details_key = if state.analysis_details_open {
        "ai.chat.details.hide"
    } else {
        "ai.chat.details.show"
    };
    if ui.small_button(model.t(details_key)).clicked() {
        state.analysis_details_open = !state.analysis_details_open;
    }
    let Some((_, processed, total)) = model.chat_original_progress() else {
        return false;
    };
    let progress = model.tf(
        "ai.chat.analysis_coverage",
        &[
            ("processed", &processed.to_string()),
            ("total", &total.to_string()),
        ],
    );
    let description = if processed == total {
        model.tf("workspace.read_complete", &[("total", &total.to_string())])
    } else {
        model.tf(
            "workspace.read_progress",
            &[
                ("processed", &processed.to_string()),
                ("total", &total.to_string()),
            ],
        )
    };
    ui.label(RichText::new(progress).small())
        .on_hover_text(description);
    !running
        && processed < total
        && ui
            .add_enabled(
                !model.chat_session.has_clipboard_draft(),
                egui::Button::new(model.t("workspace.read_continue")).small(),
            )
            .clicked()
}

pub(super) fn details(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    running: bool,
    rtl: bool,
) {
    egui::ScrollArea::vertical()
        .id_salt("analysis_details")
        .max_height((ui.available_height() * 0.3).min(135.0))
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let path = model.analysis_original_path().map_or_else(
                || model.t("workspace.read_select"),
                |path| {
                    model.tf(
                        "workspace.read_source",
                        &[("path", &path.display().to_string())],
                    )
                },
            );
            ui.add(egui::Label::new(RichText::new(path).strong()).wrap());
            ui.add(egui::Label::new(model.t("workspace.read_limit")).wrap());
            encoding(ui, model, running, rtl);
            if let Some((_, processed, total)) = model.chat_original_progress() {
                let key = if processed == total {
                    "workspace.read_complete"
                } else {
                    "workspace.read_progress"
                };
                ui.label(model.tf(
                    key,
                    &[
                        ("processed", &processed.to_string()),
                        ("total", &total.to_string()),
                    ],
                ));
            }
            row(ui, rtl, |ui| {
                if ui
                    .add_enabled(
                        !running,
                        egui::Button::new(model.t("workspace.read_back_to_chat")),
                    )
                    .clicked()
                {
                    model.chat_return_from_original();
                }
                if model.chat_is_private() {
                    public_action(ui, model, running);
                }
            });
            ui.add(
                egui::Label::new(
                    RichText::new(privacy_hint(model))
                        .small()
                        .color(palette.hidden),
                )
                .wrap(),
            );
        });
}

pub(super) fn privacy_hint(model: &Model) -> String {
    let details = model.t("ai.privacy.indicator_hint");
    let evidence: Vec<_> = model
        .chat_privacy()
        .evidence()
        .map(|evidence| model.t(evidence.key()))
        .collect();
    if evidence.is_empty() {
        model.t("workspace.read_mode")
    } else {
        format!("{} · {details}", evidence.join(", "))
    }
}

pub(super) fn public_action(ui: &mut egui::Ui, model: &mut Model, running: bool) {
    if !running
        && ui
            .small_button(model.t("ai.privacy.start_public"))
            .on_hover_text(model.t("ai.privacy.start_public_hint"))
            .clicked()
    {
        model.chat_request_public_context();
    }
}

fn encoding(ui: &mut egui::Ui, model: &mut Model, running: bool, rtl: bool) {
    let auto = model.t("workspace.read_encoding_auto");
    let previous_encoding = model.chat_original_encoding().to_string();
    let mut encoding = previous_encoding.clone();
    ui.add_enabled_ui(!running, |ui| {
        row(ui, rtl, |ui| {
            ui.label(model.t("workspace.read_encoding"));
            egui::ComboBox::from_id_salt("original_encoding")
                .selected_text(if encoding.is_empty() {
                    auto.as_str()
                } else {
                    encoding.as_str()
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut encoding, String::new(), &auto);
                    for label in [
                        "utf-8",
                        "windows-1250",
                        "cp852",
                        "windows-1252",
                        "iso-8859-2",
                        "utf-16le",
                        "utf-16be",
                        "utf-32le",
                        "utf-32be",
                        "windows-1251",
                        "windows-1253",
                        "windows-1254",
                        "windows-1255",
                        "windows-1256",
                        "windows-1257",
                        "windows-1258",
                        "ibm866",
                        "koi8-r",
                        "shift_jis",
                        "euc-jp",
                        "euc-kr",
                        "gbk",
                        "gb18030",
                        "big5",
                    ] {
                        ui.selectable_value(&mut encoding, label.to_string(), label);
                    }
                })
                .response
                .on_hover_text(model.t("workspace.read_encoding_hint"));
        });
    });
    if encoding != previous_encoding {
        model.chat_set_original_encoding(&encoding);
    }
    if let Some(detected) = model.chat_detected_original_encoding() {
        ui.label(model.tf(
            "workspace.read_encoding_detected",
            &[("encoding", detected)],
        ));
    }
}
