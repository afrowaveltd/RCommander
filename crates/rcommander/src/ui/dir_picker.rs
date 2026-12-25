//! Shared desktop directory picker window (HF storage, and other RC views).

use crate::model::Model;
use crate::model::Side;
use crate::theme::Palette;
use egui::RichText;

#[derive(Clone, Debug)]
enum Action {
    Back,
    Forward,
    Up,
    Refresh,
    Go,
    Navigate(std::path::PathBuf),
    EnterSelected,
    Select(usize),
    CreateFolder,
    ToggleFavorite,
    RemoveFavorite(std::path::PathBuf),
    UsePanel(Side),
    Choose,
    Cancel,
}

pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    if !model.directory_picker.open || model.directory_picker.state.is_none() {
        return false;
    }
    let mut window_open = true;
    let mut actions: Vec<Action> = Vec::new();

    let title = model.t("dir.picker.title");
    let path_label = model.t("dir.picker.path");
    let path_hint = model.t("dir.picker.path_hint");
    let go_label = model.t("dir.picker.go");
    let back_label = model.t("dir.picker.back");
    let forward_label = model.t("dir.picker.forward");
    let up_label = model.t("dir.picker.up");
    let refresh_label = model.t("dir.picker.refresh");
    let volumes_label = model.t("dir.picker.volumes");
    let volumes_loading = model.t("dir.picker.volumes_loading");
    let favorites_label = model.t("dir.picker.favorites");
    let add_favorite = model.t("dir.picker.add_favorite");
    let remove_favorite = model.t("dir.picker.remove_favorite");
    let use_left = model.t("dir.picker.use_left");
    let use_right = model.t("dir.picker.use_right");
    let use_panel_hint = model.t("dir.picker.use_panel_hint");
    let writable_label = model.t("dir.picker.writable");
    let readonly_label = model.t("dir.picker.read_only");
    let new_folder_label = model.t("dir.picker.new_folder");
    let new_folder_hint = model.t("dir.picker.new_folder_hint");
    let create_label = model.t("dir.picker.create");
    let choose_label = model.t("dir.picker.choose");
    let cancel_label = model.t("dir.picker.cancel");
    let empty_label = model.t("dir.picker.empty");
    let loading_label = model.t("dir.picker.loading");
    let keyboard_hint = model.t("dir.picker.keyboard_hint");
    let panel_left = model.dir_picker_panel_path(Side::Left);
    let panel_right = model.dir_picker_panel_path(Side::Right);

    let mut space_text: Option<String> = None;
    let mut writable_text: Option<String> = None;
    let mut error_text: Option<String> = None;
    let mut favorites_error_text: Option<String> = None;
    if let Some(state) = model.directory_picker.state.as_ref() {
        if let Some(listing) = state.listing() {
            if let (Some(free), Some(total)) = (listing.free_bytes, listing.total_bytes) {
                space_text = Some(model.tf(
                    "dir.picker.free_space",
                    &[("free", &bytes(free)), ("total", &bytes(total))],
                ));
            }
            writable_text = Some(if listing.writable {
                writable_label.clone()
            } else {
                readonly_label.clone()
            });
        }
        if let Some(error) = state.error() {
            error_text = Some(model.t(error.key()));
        }
    }
    if let Some(key) = model.directory_picker.favorites_error.clone() {
        favorites_error_text = Some(model.t(&key));
    }

    let favorites = model
        .directory_picker
        .state
        .as_ref()
        .map(|state| {
            (
                state.favorites().to_vec(),
                state.is_favorite(state.current()),
                state.path_input().to_string(),
            )
        })
        .unwrap_or_default();
    let favorite_paths = favorites.0;
    let current_is_favorite = favorites.1;
    let path_input_display = favorites.2;

    let picker = &mut model.directory_picker;
    let Some(state) = picker.state.as_mut() else {
        return false;
    };

    egui::Window::new(title)
        .open(&mut window_open)
        .resizable(true)
        .default_size([760.0, 560.0])
        .min_size([420.0, 320.0])
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        state.can_go_back(),
                        egui::Button::new(format!("⟵ {back_label}")),
                    )
                    .clicked()
                {
                    actions.push(Action::Back);
                }
                if ui
                    .add_enabled(
                        state.can_go_forward(),
                        egui::Button::new(format!("⟶ {forward_label}")),
                    )
                    .clicked()
                {
                    actions.push(Action::Forward);
                }
                if ui
                    .add_enabled(
                        state.can_go_up(),
                        egui::Button::new(format!("⬆ {up_label}")),
                    )
                    .clicked()
                {
                    actions.push(Action::Up);
                }
                if ui.button(format!("⟳ {refresh_label}")).clicked() {
                    actions.push(Action::Refresh);
                }
                ui.separator();
                let left_enabled = panel_left.is_some();
                if ui
                    .add_enabled(left_enabled, egui::Button::new(&use_left))
                    .on_disabled_hover_text(&use_panel_hint)
                    .clicked()
                {
                    actions.push(Action::UsePanel(Side::Left));
                }
                let right_enabled = panel_right.is_some();
                if ui
                    .add_enabled(right_enabled, egui::Button::new(&use_right))
                    .on_disabled_hover_text(&use_panel_hint)
                    .clicked()
                {
                    actions.push(Action::UsePanel(Side::Right));
                }
                ui.separator();
                let star = if current_is_favorite { "★" } else { "☆" };
                if ui
                    .button(star)
                    .on_hover_text(if current_is_favorite {
                        &remove_favorite
                    } else {
                        &add_favorite
                    })
                    .clicked()
                {
                    actions.push(Action::ToggleFavorite);
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(path_label);
                let width = (ui.available_width() - 90.0).max(180.0);
                let path_response = ui.add(
                    egui::TextEdit::singleline(state.path_input_mut())
                        .desired_width(width)
                        .hint_text(&path_hint),
                );
                if path_response.lost_focus()
                    && ui.input(|input| input.key_pressed(egui::Key::Enter))
                {
                    actions.push(Action::Go);
                }
                if ui.button(&go_label).clicked() {
                    actions.push(Action::Go);
                }
            });
            if path_input_display.len() > 96 {
                ui.label(
                    RichText::new(state.path_input())
                        .small()
                        .color(palette.hidden),
                );
            }

            if !picker.volumes.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&volumes_label).small().color(palette.hidden));
                    for volume in &picker.volumes {
                        let label = format!(
                            "{} ({})",
                            volume.display_name(),
                            rc_core::dir_picker::display_path(&volume.root)
                        );
                        if ui
                            .small_button(label)
                            .on_hover_text(rc_core::dir_picker::display_path(&volume.root))
                            .clicked()
                        {
                            actions.push(Action::Navigate(volume.root.clone()));
                        }
                    }
                });
            } else if picker.volumes_loading {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(&volumes_loading)
                            .small()
                            .color(palette.hidden),
                    );
                });
            }

            if !favorite_paths.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(&favorites_label)
                            .small()
                            .color(palette.hidden),
                    );
                    for path in &favorite_paths {
                        let text = rc_core::dir_picker::display_path(path);
                        let short = path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .filter(|name| !name.is_empty())
                            .unwrap_or_else(|| text.clone());
                        ui.horizontal(|ui| {
                            if ui.small_button(short).on_hover_text(&text).clicked() {
                                actions.push(Action::Navigate(path.clone()));
                            }
                            if ui
                                .small_button("×")
                                .on_hover_text(&remove_favorite)
                                .clicked()
                            {
                                actions.push(Action::RemoveFavorite(path.clone()));
                            }
                        });
                    }
                });
            }

            if let Some(text) = &space_text {
                ui.label(RichText::new(text).small());
            }
            if let Some(text) = &writable_text {
                ui.label(RichText::new(text).small().color(palette.hidden));
            }
            if let Some(text) = &error_text {
                ui.label(RichText::new(text).color(ui.visuals().error_fg_color));
            }
            if let Some(text) = &favorites_error_text {
                ui.label(RichText::new(text).color(ui.visuals().error_fg_color));
            }

            ui.separator();
            if state.is_loading() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(&loading_label).small().color(palette.hidden));
                });
            }
            egui::ScrollArea::vertical()
                .max_height(250.0)
                .auto_shrink([false, false])
                .id_salt("dir-picker-list")
                .show(ui, |ui| {
                    for (index, entry) in state.entries().iter().enumerate() {
                        let selected = state.selected_index() == index;
                        let response = ui.selectable_label(selected, format!("📁 {}", entry.name));
                        if response.clicked() {
                            actions.push(Action::Select(index));
                        }
                        if response.double_clicked() {
                            actions.push(Action::Select(index));
                            actions.push(Action::EnterSelected);
                        }
                    }
                    if state.entries().is_empty() && !state.is_loading() && error_text.is_none() {
                        ui.label(RichText::new(&empty_label).color(palette.hidden));
                    }
                });

            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(picker.show_new_folder, format!("＋ {new_folder_label}"))
                    .clicked()
                {
                    picker.show_new_folder = !picker.show_new_folder;
                }
                if picker.show_new_folder {
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut picker.new_folder_name)
                            .desired_width(220.0)
                            .hint_text(&new_folder_hint),
                    );
                    if response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter))
                    {
                        actions.push(Action::CreateFolder);
                    }
                    if ui.button(&create_label).clicked() {
                        actions.push(Action::CreateFolder);
                    }
                }
            });

            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        state.listing().is_some() && !state.is_loading(),
                        egui::Button::new(&choose_label),
                    )
                    .clicked()
                {
                    actions.push(Action::Choose);
                }
                if ui.button(&cancel_label).clicked() {
                    actions.push(Action::Cancel);
                }
            });
            ui.label(RichText::new(&keyboard_hint).small().color(palette.hidden));

            let typing = ui.ctx().egui_wants_keyboard_input();
            if !typing {
                let (down, up, enter, backspace, alt_left, alt_right) = ui.input(|input| {
                    (
                        input.key_pressed(egui::Key::ArrowDown),
                        input.key_pressed(egui::Key::ArrowUp),
                        input.key_pressed(egui::Key::Enter),
                        input.key_pressed(egui::Key::Backspace),
                        input.modifiers.alt && input.key_pressed(egui::Key::ArrowLeft),
                        input.modifiers.alt && input.key_pressed(egui::Key::ArrowRight),
                    )
                });
                if down {
                    actions.push(Action::Select(state.selected_index().saturating_add(1)));
                }
                if up {
                    actions.push(Action::Select(state.selected_index().saturating_sub(1)));
                }
                if enter {
                    actions.push(Action::EnterSelected);
                }
                if backspace {
                    actions.push(Action::Up);
                }
                if alt_left {
                    actions.push(Action::Back);
                }
                if alt_right {
                    actions.push(Action::Forward);
                }
            }
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                actions.push(Action::Cancel);
            }
        });

    if !window_open {
        actions.push(Action::Cancel);
    }

    for action in actions {
        match action {
            Action::Back => model.dir_picker_back(),
            Action::Forward => model.dir_picker_forward(),
            Action::Up => model.dir_picker_up(),
            Action::Refresh => model.dir_picker_refresh(),
            Action::Go => model.dir_picker_go_input(),
            Action::Navigate(path) => model.dir_picker_navigate(path),
            Action::EnterSelected => model.dir_picker_enter_selected(),
            Action::Select(index) => model.dir_picker_select(index),
            Action::CreateFolder => model.dir_picker_create_folder(),
            Action::ToggleFavorite => model.dir_picker_toggle_favorite(),
            Action::RemoveFavorite(path) => model.dir_picker_remove_favorite(&path),
            Action::UsePanel(side) => {
                if let Some(path) = model.dir_picker_panel_path(side) {
                    model.dir_picker_navigate(path);
                }
            }
            Action::Choose => model.dir_picker_confirm(),
            Action::Cancel => model.dir_picker_cancel(),
        }
    }
    let still_open = model.directory_picker.open;
    if still_open && model.dir_picker_loading() {
        ctx.request_repaint_after(std::time::Duration::from_millis(80));
    }
    still_open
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
