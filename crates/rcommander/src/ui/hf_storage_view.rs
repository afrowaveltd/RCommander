//! Desktop Hugging Face model storage and onboarding window (HF.3 UI).

use crate::model::Model;
use crate::model::hf_storage::{HfLibraryView, HfStorageMode};
use crate::theme::Palette;
use egui::RichText;

#[derive(Clone, Debug)]
enum Action {
    CreateDefault,
    Attach { create: bool },
    Reattach,
    SetDefault(String),
    Forget(String),
    Refresh,
    Mode(HfStorageMode),
}

pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    let mut open = true;
    let mut actions: Vec<Action> = Vec::new();
    let views = model.hf_storage.views.clone();
    let external = model.hf_storage.external.clone();
    let mode = model.hf_storage_mode.unwrap_or(HfStorageMode::Simple);
    let message = model.hf_storage.message.clone();
    let error = model.hf_storage.error.clone();
    let title = model.t("hf.storage.title");
    egui::Window::new(title)
        .open(&mut open)
        .resizable(true)
        .default_size([780.0, 560.0])
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(mode == HfStorageMode::Simple, model.t("hf.storage.simple"))
                    .clicked()
                {
                    actions.push(Action::Mode(HfStorageMode::Simple));
                }
                if ui
                    .selectable_label(
                        mode == HfStorageMode::Advanced,
                        model.t("hf.storage.advanced"),
                    )
                    .clicked()
                {
                    actions.push(Action::Mode(HfStorageMode::Advanced));
                }
                if ui.button(model.t("hf.storage.rescan")).clicked() {
                    actions.push(Action::Refresh);
                }
            });
            ui.label(
                RichText::new(model.t("hf.storage.size_note"))
                    .small()
                    .color(palette.hidden),
            );
            if let Some(text) = &message {
                ui.label(RichText::new(model.t(text)).color(palette.accent));
            }
            if let Some(key) = &error {
                ui.label(RichText::new(model.t(key)).color(ui.visuals().error_fg_color));
            }
            ui.separator();

            if views.is_empty() {
                ui.label(RichText::new(model.t("hf.storage.onboarding.title")).strong());
                ui.label(model.t("hf.storage.onboarding.intro"));
                ui.horizontal_wrapped(|ui| {
                    if ui.button(model.t("hf.storage.create_default")).clicked() {
                        actions.push(Action::CreateDefault);
                    }
                });
                if mode == HfStorageMode::Simple {
                    ui.label(
                        RichText::new(model.t("hf.storage.skip_hint"))
                            .small()
                            .color(palette.hidden),
                    );
                }
            } else {
                ui.label(RichText::new(model.t("hf.storage.libraries")).strong());
                egui::ScrollArea::vertical()
                    .max_height(300.0)
                    .id_salt("hf-storage-libraries")
                    .show(ui, |ui| {
                        for view in &views {
                            draw_library(ui, model, palette, view, mode, &mut actions);
                        }
                    });
            }

            if let Some(ollama) = &external {
                ui.separator();
                ui.label(RichText::new(model.t("hf.storage.external")).strong());
                ui.label(
                    RichText::new(model.tf(
                        "hf.storage.models_found",
                        &[
                            ("count", &ollama.models.len().to_string()),
                            ("size", &bytes(ollama.models_bytes)),
                        ],
                    ))
                    .small()
                    .color(palette.hidden),
                );
                if mode == HfStorageMode::Advanced {
                    ui.label(RichText::new(&ollama.root).small().color(palette.hidden));
                }
            }

            ui.separator();
            ui.label(RichText::new(model.t("hf.storage.add_title")).strong());
            let name_hint = model.t("hf.storage.name_hint").to_string();
            let path_hint = model.t("hf.storage.path_hint").to_string();
            ui.horizontal_wrapped(|ui| {
                ui.label(model.t("hf.storage.name"));
                ui.add(
                    egui::TextEdit::singleline(&mut model.hf_storage.name_input)
                        .desired_width(150.0)
                        .hint_text(name_hint),
                );
                ui.label(model.t("hf.storage.path"));
                ui.add(
                    egui::TextEdit::singleline(&mut model.hf_storage.path_input)
                        .interactive(false)
                        .desired_width(260.0)
                        .hint_text(path_hint),
                );
                if ui.button(model.t("hf.storage.browse")).clicked() {
                    model.hf_storage_browse(false);
                }
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button(model.t("hf.storage.attach_existing")).clicked() {
                    actions.push(Action::Attach { create: false });
                }
                if ui.button(model.t("hf.storage.create_folder")).clicked() {
                    actions.push(Action::Attach { create: true });
                }
                if ui.button(model.t("hf.storage.reattach_button")).clicked() {
                    actions.push(Action::Reattach);
                }
            });
            if mode == HfStorageMode::Advanced {
                ui.label(
                    RichText::new(model.t("hf.storage.advanced_hint"))
                        .small()
                        .color(palette.hidden),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.label(model.t("hf.storage.reattach_name"));
                    ui.add(
                        egui::TextEdit::singleline(&mut model.hf_storage.reattach_name)
                            .desired_width(150.0),
                    );
                    ui.label(model.t("hf.storage.path"));
                    ui.add(
                        egui::TextEdit::singleline(&mut model.hf_storage.reattach_path)
                            .interactive(false)
                            .desired_width(260.0),
                    );
                    if ui.button(model.t("hf.storage.browse")).clicked() {
                        model.hf_storage_browse(true);
                    }
                });
            }
            if model.hf_storage.picker_open {
                ui.separator();
                ui.label(RichText::new(model.t("hf.storage.browse_title")).strong());
                let dir = std::path::PathBuf::from(&model.hf_storage.picker_dir);
                ui.monospace(dir.to_string_lossy());
                let mut enter: Option<String> = None;
                let mut up = false;
                let mut choose = false;
                ui.horizontal_wrapped(|ui| {
                    if ui.button(model.t("hf.storage.browse_up")).clicked() {
                        up = true;
                    }
                    if ui.button(model.t("hf.storage.browse_choose")).clicked() {
                        choose = true;
                    }
                    if ui.button(model.t("hf.storage.browse_cancel")).clicked() {
                        model.hf_storage.picker_open = false;
                    }
                });
                if let Ok(entries) = std::fs::read_dir(&dir) {
                    let mut names: Vec<String> = entries
                        .filter_map(|entry| entry.ok())
                        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                        .filter_map(|entry| entry.file_name().into_string().ok())
                        .collect();
                    names.sort();
                    egui::ScrollArea::vertical()
                        .max_height(180.0)
                        .id_salt("hf-storage-picker")
                        .show(ui, |ui| {
                            for name in names {
                                if ui.selectable_label(false, format!("📁 {name}")).clicked() {
                                    enter = Some(name);
                                }
                            }
                        });
                }
                if let Some(name) = enter {
                    model.hf_storage_picker_enter(&name);
                }
                if up {
                    model.hf_storage_picker_up();
                }
                if choose {
                    model.hf_storage_picker_choose();
                }
            }
        });

    let mut changed = false;
    for action in actions {
        match action {
            Action::CreateDefault => {
                match model.hf_storage_create_default() {
                    Ok(_) => changed = true,
                    Err(key) => model.hf_storage.error = Some(key),
                }
                if changed {
                    model.hf_storage_refresh();
                }
            }
            Action::Attach { create } => {
                let name = if model.hf_storage.name_input.trim().is_empty() {
                    "library".to_string()
                } else {
                    model.hf_storage.name_input.trim().to_string()
                };
                let path = model.hf_storage.path_input.trim().to_string();
                match model.hf_storage_attach(&name, &path, create) {
                    Ok(_) => changed = true,
                    Err(key) => model.hf_storage.error = Some(key),
                }
                if changed {
                    model.hf_storage_refresh();
                }
            }
            Action::Reattach => {
                let name = if model.hf_storage.reattach_name.trim().is_empty() {
                    model.hf_storage.name_input.trim().to_string()
                } else {
                    model.hf_storage.reattach_name.trim().to_string()
                };
                let name = if name.is_empty() {
                    "library".to_string()
                } else {
                    name
                };
                let path = if model.hf_storage.reattach_path.trim().is_empty() {
                    model.hf_storage.path_input.trim().to_string()
                } else {
                    model.hf_storage.reattach_path.trim().to_string()
                };
                match model.hf_storage_reattach(&name, &path) {
                    Ok(_) => changed = true,
                    Err(key) => model.hf_storage.error = Some(key),
                }
                if changed {
                    model.hf_storage_refresh();
                }
            }
            Action::SetDefault(name) => {
                match model.hf_storage_set_default(&name) {
                    Ok(()) => changed = true,
                    Err(key) => model.hf_storage.error = Some(key),
                }
                if changed {
                    model.hf_storage_refresh();
                }
            }
            Action::Forget(name) => {
                match model.hf_storage_forget(&name) {
                    Ok(()) => changed = true,
                    Err(key) => model.hf_storage.error = Some(key),
                }
                if changed {
                    model.hf_storage_refresh();
                }
            }
            Action::Refresh => {
                model.hf_storage.error = None;
                model.hf_storage_refresh();
            }
            Action::Mode(next) => {
                model.hf_storage_mode = Some(next);
            }
        }
    }
    if !open {
        model.hf_storage_dismiss();
        return true;
    }
    false
}

fn draw_library(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    view: &HfLibraryView,
    mode: HfStorageMode,
    actions: &mut Vec<Action>,
) {
    ui.group(|ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(&view.name).strong());
            if view.default {
                ui.label(RichText::new(model.t("hf.storage.default_badge")).color(palette.accent));
            }
            if view.available {
                ui.label(
                    RichText::new(model.t("hf.storage.available"))
                        .small()
                        .color(palette.hidden),
                );
            } else {
                ui.label(
                    RichText::new(model.t("hf.storage.unavailable"))
                        .small()
                        .color(ui.visuals().error_fg_color),
                );
            }
        });
        if let (Some(free), Some(total)) = (view.free_bytes, view.total_bytes) {
            let text = model.tf(
                "hf.storage.capacity",
                &[
                    ("free", &bytes(free)),
                    ("total", &bytes(total)),
                    (
                        "used",
                        &format!(
                            "{:.0}%",
                            if total > 0 {
                                100.0 * (total - free) as f64 / total as f64
                            } else {
                                0.0
                            }
                        ),
                    ),
                ],
            );
            ui.label(RichText::new(text).small());
        }
        ui.label(
            RichText::new(model.tf(
                "hf.storage.models_found",
                &[
                    ("count", &view.models.len().to_string()),
                    ("size", &bytes(view.models_bytes)),
                ],
            ))
            .small(),
        );
        if mode == HfStorageMode::Advanced {
            ui.label(
                RichText::new(model.tf("hf.storage.advanced_id", &[("id", &view.library_id)]))
                    .small()
                    .color(palette.hidden),
            );
            ui.label(RichText::new(&view.root).small().color(palette.hidden));
            for file in view.models.iter().take(8) {
                ui.label(
                    RichText::new(format!("• {} ({})", file.relative_path, bytes(file.size)))
                        .small()
                        .color(palette.hidden),
                );
            }
        }
        ui.horizontal_wrapped(|ui| {
            if !view.default
                && view.available
                && ui.button(model.t("hf.storage.set_default")).clicked()
            {
                actions.push(Action::SetDefault(view.name.clone()));
            }
            if ui
                .button(model.t("hf.storage.forget"))
                .on_hover_text(model.t("hf.storage.forget_hint"))
                .clicked()
            {
                actions.push(Action::Forget(view.name.clone()));
            }
        });
    });
}

fn bytes(value: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut size = value as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}
