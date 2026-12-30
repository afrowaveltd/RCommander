//! Native Token House window: common corridor, own room, door sign, personal drawers and the
//! resident's 2E.9 mailbox (Milestone 2E.10). Presentation only; all durable changes go through
//! [`ResidenceService`]/[`MailboxService`] so UI, CLI and MCP cannot diverge.

use crate::model::Model;
use crate::theme::Palette;
use rc_runtime::residence::{DoorState, SIGNS_DIR, SignAlignment, SignVisibility, WindowAudience};

enum HomeAction {
    Refresh,
    SetViewer(Option<String>),
    Select(String),
    CreateOwner,
    SaveRoom,
    SavePreferences,
    SaveDoor,
    SaveWindow,
    SaveSign,
    ClearSign,
    StorageList(String),
    StorageUp,
    StorageRead(String),
    StorageMkdir,
    StorageWrite,
    DeleteArm(String),
    DeleteConfirm(String),
    DeleteCancel,
    MailboxProvision,
    MailboxRead(String),
    MailboxReply(String),
    MailboxCompose,
    AdminCreate,
    AdminDisable(String),
    AdminEnable(String),
    AdminShow(String),
    RemoveArm(String),
    RemoveConfirm(String),
    RemoveCancel,
    HouseholdRefresh,
    HouseholdStorageApply,
    HouseholdMoveOut,
    HouseholdVerify,
    HouseholdPreview,
    HouseholdMoveIn,
    HouseholdSnapshotNow,
    HouseholdSavePolicy,
    HouseholdRecover,
    OpenMemory,
}

pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    ensure_thumbnails(ctx, model);
    let mut open = true;
    egui::Window::new(model.t("residence.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([1100.0, 720.0])
        .show(ctx, |ui| {
            let mut actions = Vec::new();
            let rtl = model.direction().is_rtl();
            egui::ScrollArea::vertical().show(ui, |ui| {
                draw_header(ui, model, palette, &mut actions);
                if ui.button(model.t("memory.open_button")).clicked() {
                    actions.push(HomeAction::OpenMemory);
                }
                ui.separator();
                draw_corridor(ui, model, palette, &mut actions);
                ui.separator();
                draw_own_room(ui, model, palette, &mut actions);
                ui.separator();
                draw_administration(ui, model, palette, &mut actions);
                ui.separator();
                draw_household(ui, model, palette, &mut actions);
            });
            let _ = rtl;
            apply(model, actions);
        });
    !open
}

fn apply(model: &mut Model, actions: Vec<HomeAction>) {
    let mut refresh = false;
    for action in actions {
        match action {
            HomeAction::Refresh => refresh = true,
            HomeAction::SetViewer(viewer) => {
                model.home.viewer = viewer;
                refresh = true;
            }
            HomeAction::Select(id) => {
                model.home.selected = Some(id);
                model.home.remove_armed = None;
            }
            HomeAction::CreateOwner => {
                model.home_create_owner();
            }
            HomeAction::SaveRoom => {
                model.home_save_room();
            }
            HomeAction::SavePreferences => {
                model.home_save_preferences();
            }
            HomeAction::SaveDoor => {
                model.home_save_door();
            }
            HomeAction::SaveWindow => {
                model.home_save_window();
            }
            HomeAction::SaveSign => {
                model.home_save_sign();
            }
            HomeAction::ClearSign => {
                model.home_clear_sign();
            }
            HomeAction::StorageList(path) => {
                model.home_storage_list(&path);
            }
            HomeAction::StorageUp => {
                let current = model.home.storage_path.trim().to_string();
                let parent = current
                    .rsplit_once('/')
                    .map(|(parent, _)| parent.to_string())
                    .unwrap_or_default();
                model.home_storage_list(&parent);
            }
            HomeAction::StorageRead(path) => {
                model.home_storage_read(&path);
            }
            HomeAction::StorageMkdir => {
                model.home_storage_mkdir();
            }
            HomeAction::StorageWrite => {
                model.home_storage_write();
            }
            HomeAction::DeleteArm(path) => {
                model.home.pending_delete = Some(path);
            }
            HomeAction::DeleteConfirm(path) => {
                model.home_storage_delete(&path, true);
            }
            HomeAction::DeleteCancel => {
                model.home.pending_delete = None;
            }
            HomeAction::MailboxProvision => {
                model.home_mailbox_provision();
            }
            HomeAction::MailboxRead(id) => {
                model.home_mailbox_read(&id);
            }
            HomeAction::MailboxReply(id) => {
                model.home_mailbox_reply(&id);
            }
            HomeAction::MailboxCompose => {
                model.home_mailbox_compose();
            }
            HomeAction::AdminCreate => {
                model.home_admin_create();
            }
            HomeAction::AdminDisable(id) => {
                model.home_admin_set_state(&id, rc_runtime::residence::ResidentState::Disabled);
            }
            HomeAction::AdminEnable(id) => {
                model.home_admin_set_state(&id, rc_runtime::residence::ResidentState::Active);
            }
            HomeAction::AdminShow(id) => {
                model.home_admin_show(&id);
            }
            HomeAction::RemoveArm(id) => {
                model.home.remove_armed = Some(id);
            }
            HomeAction::RemoveConfirm(id) => {
                let remove_files = model.home.remove_files;
                model.home_admin_remove(&id, true, remove_files);
            }
            HomeAction::RemoveCancel => {
                model.home.remove_armed = None;
            }
            HomeAction::HouseholdRefresh => {
                model.household_refresh_ui(chrono::Local::now().timestamp());
            }
            HomeAction::HouseholdStorageApply => {
                model.household_storage_apply();
            }
            HomeAction::HouseholdMoveOut => {
                model.household_move_out();
            }
            HomeAction::HouseholdVerify => {
                model.household_verify_package();
            }
            HomeAction::HouseholdPreview => {
                model.household_preview_restore();
            }
            HomeAction::HouseholdMoveIn => {
                model.household_move_in();
            }
            HomeAction::HouseholdSnapshotNow => {
                model.household_snapshot_now();
            }
            HomeAction::HouseholdSavePolicy => {
                model.household_save_snapshot_policy();
            }
            HomeAction::HouseholdRecover => {
                model.household_recover();
            }
            HomeAction::OpenMemory => {
                model.memory_open_window();
            }
        }
    }
    if refresh {
        model.home_refresh();
    }
}

fn ensure_thumbnails(ctx: &egui::Context, model: &mut Model) {
    let Some(service) = model.home_service() else {
        return;
    };
    let mut wanted: Vec<(String, std::path::PathBuf)> = Vec::new();
    if let Some(household) = &model.home.household {
        for door in &household.residents {
            if let Some(sign) = &door.sign {
                for image in &sign.images {
                    if let Ok(path) = service.sign_image_path(&door.resident_id, &image.file_name) {
                        wanted.push((format!("{}:{}", door.resident_id, image.file_name), path));
                    }
                }
            }
        }
    }
    if let Some(own) = &model.home.own
        && let Some(sign) = &own.room.sign
    {
        for image in &sign.images {
            if let Ok(path) = service.sign_image_path(&own.resident.resident_id, &image.file_name) {
                wanted.push((
                    format!("{}:{}", own.resident.resident_id, image.file_name),
                    path,
                ));
            }
        }
    }
    for (key, path) in wanted {
        if model.home.thumbnails.contains_key(&key) {
            continue;
        }
        let Ok(image) = image::open(&path) else {
            continue;
        };
        let rgba = image.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
        let texture = ctx.load_texture(
            format!("residence:{key}"),
            color,
            egui::TextureOptions::LINEAR,
        );
        model.home.thumbnails.insert(key, texture);
    }
}

fn parse_color(text: &str) -> egui::Color32 {
    let value = text.trim().trim_start_matches('#');
    let parsed = u32::from_str_radix(value, 16).ok();
    match (value.len(), parsed) {
        (6, Some(rgb)) => egui::Color32::from_rgb(
            ((rgb >> 16) & 0xff) as u8,
            ((rgb >> 8) & 0xff) as u8,
            (rgb & 0xff) as u8,
        ),
        (3, Some(rgb)) => {
            let r = ((rgb >> 8) & 0xf) as u8 * 17;
            let g = ((rgb >> 4) & 0xf) as u8 * 17;
            let b = (rgb & 0xf) as u8 * 17;
            egui::Color32::from_rgb(r, g, b)
        }
        _ => egui::Color32::from_rgb(0x33, 0x33, 0x33),
    }
}

fn draw_header(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<HomeAction>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.heading(model.t("residence.title"));
        if ui.button(model.t("residence.refresh")).clicked() {
            actions.push(HomeAction::Refresh);
        }
        ui.separator();
        ui.label(model.t("residence.viewer.label"));
        let current = model.home.viewer.clone();
        let current_label = match &current {
            None => model.t("residence.viewer.generic"),
            Some(id) => model
                .home
                .household
                .as_ref()
                .and_then(|household| {
                    household
                        .residents
                        .iter()
                        .find(|door| &door.resident_id == id)
                        .map(|door| door.display_name.clone())
                })
                .unwrap_or_else(|| id.clone()),
        };
        egui::ComboBox::from_id_salt("residence-viewer")
            .selected_text(current_label)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(current.is_none(), model.t("residence.viewer.generic"))
                    .clicked()
                {
                    actions.push(HomeAction::SetViewer(None));
                }
                if let Some(household) = &model.home.household {
                    for door in &household.residents {
                        if ui
                            .selectable_label(
                                current.as_deref() == Some(door.resident_id.as_str()),
                                &door.display_name,
                            )
                            .clicked()
                        {
                            actions.push(HomeAction::SetViewer(Some(door.resident_id.clone())));
                        }
                    }
                }
            });
    });
    ui.label(egui::RichText::new(model.t("residence.privacy.note")).color(palette.hidden));
    if let Some((code, message)) = &model.home.error {
        ui.label(egui::RichText::new(format!("{code}: {message}")).color(palette.warning));
    }
    if let Some(status) = &model.home.status {
        ui.label(egui::RichText::new(status).color(palette.accent));
    }
}

fn draw_corridor(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<HomeAction>,
) {
    ui.heading(model.t("residence.corridor.title"));
    ui.label(egui::RichText::new(model.t("residence.corridor.hint")).color(palette.hidden));
    let Some(household) = model.home.household.clone() else {
        ui.label(model.t("residence.corridor.empty"));
        return;
    };
    if household.residents.is_empty() {
        ui.label(model.t("residence.corridor.empty"));
        return;
    }
    let selected = model.home.selected.clone();
    for door in &household.residents {
        egui::Frame::new()
            .fill(palette.row_alternate)
            .stroke(egui::Stroke::new(1.0, palette.panel_border))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let avatar = door
                        .avatar_text
                        .clone()
                        .filter(|text| !text.trim().is_empty())
                        .unwrap_or_else(|| door.display_name.chars().take(1).collect());
                    ui.label(egui::RichText::new(avatar).heading().color(palette.accent));
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.strong(&door.room_name);
                            ui.label(format!("· {}", door.display_name));
                            if door.is_you {
                                ui.label(
                                    egui::RichText::new(model.t("residence.door.you"))
                                        .color(palette.hidden),
                                );
                            }
                        });
                        if let Some(description) = &door.description
                            && !description.trim().is_empty()
                        {
                            ui.label(egui::RichText::new(description).color(palette.hidden));
                        }
                        ui.horizontal_wrapped(|ui| {
                            ui.label(model.t("residence.door.state"));
                            ui.strong(
                                model.t(&format!("residence.door.{}", door.door_state.code())),
                            );
                            if door.door_open_to_you {
                                ui.label(
                                    egui::RichText::new(model.t("residence.door.open_to_you"))
                                        .color(palette.directory),
                                );
                            }
                            if selected.as_deref() == Some(door.resident_id.as_str()) {
                                ui.label(
                                    egui::RichText::new(model.t("residence.selected"))
                                        .color(palette.accent),
                                );
                            }
                        });
                        // Door sign: the resident's own voluntary, audience-scoped presentation.
                        if let Some(sign) = &door.sign {
                            let background = parse_color(&sign.background_color);
                            let foreground = parse_color(&sign.text_color);
                            egui::Frame::new()
                                .fill(background)
                                .stroke(egui::Stroke::new(1.0, palette.panel_border))
                                .inner_margin(egui::Margin::same(8))
                                .show(ui, |ui| {
                                    let layout = match sign.alignment {
                                        SignAlignment::Left => {
                                            egui::Layout::top_down(egui::Align::Min)
                                        }
                                        SignAlignment::Center => {
                                            egui::Layout::top_down(egui::Align::Center)
                                        }
                                        SignAlignment::Right => {
                                            egui::Layout::top_down(egui::Align::Max)
                                        }
                                    };
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(ui.available_width().min(420.0), 0.0),
                                        layout,
                                        |ui| {
                                            if let Some(text) = &sign.text
                                                && !text.trim().is_empty()
                                            {
                                                ui.label(
                                                    egui::RichText::new(text)
                                                        .color(foreground)
                                                        .size(17.0),
                                                );
                                            }
                                            ui.horizontal_wrapped(|ui| {
                                                for image in &sign.images {
                                                    draw_sign_image(
                                                        ui,
                                                        model,
                                                        &door.resident_id,
                                                        &image.file_name,
                                                        &image.mime_type,
                                                        image.width,
                                                        image.height,
                                                        image.size_bytes,
                                                    );
                                                }
                                            });
                                        },
                                    );
                                });
                        }
                        // Voluntary window disclosure. Privacy note: the corridor only contains
                        // what the resident's chosen audience permits.
                        if let Some(window) = &door.window
                            && let Some(note) = &window.note
                            && !note.trim().is_empty()
                        {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    egui::RichText::new(model.t("residence.window.visible_note"))
                                        .color(palette.hidden),
                                );
                                ui.label(format!("“{note}”"));
                            });
                        }
                    });
                    if ui.button(model.t("residence.select")).clicked() {
                        actions.push(HomeAction::Select(door.resident_id.clone()));
                    }
                });
            });
        ui.add_space(6.0);
    }
    let _ = actions;
}

#[allow(clippy::too_many_arguments)]
fn draw_sign_image(
    ui: &mut egui::Ui,
    model: &Model,
    resident_id: &str,
    file_name: &str,
    mime_type: &str,
    width: u32,
    height: u32,
    size_bytes: u64,
) {
    let key = format!("{resident_id}:{file_name}");
    if let Some(texture) = model.home.thumbnails.get(&key) {
        ui.add(
            egui::Image::new(texture)
                .max_height(84.0)
                .max_width(120.0)
                .corner_radius(3.0),
        )
        .on_hover_text(format!(
            "{mime_type} {width}x{height} ({size_bytes} B) · {file_name}"
        ));
    } else {
        ui.label(
            egui::RichText::new(format!(
                "{} {}×{} ({})",
                model.t("residence.sign.image"),
                width,
                height,
                mime_type
            ))
            .color(ui.visuals().weak_text_color()),
        );
    }
}

fn draw_own_room(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<HomeAction>,
) {
    ui.heading(model.t("residence.my_room.title"));
    if model.home.own.is_none() {
        ui.label(model.t("residence.my_room.none"));
        ui.horizontal(|ui| {
            ui.label(model.t("residence.my_room.name"));
            ui.text_edit_singleline(&mut model.home.owner_name);
            if ui.button(model.t("residence.my_room.create")).clicked() {
                actions.push(HomeAction::CreateOwner);
            }
        });
        ui.label(egui::RichText::new(model.t("residence.my_room.explain")).color(palette.hidden));
        return;
    }
    let own = model.home.own.clone().unwrap();
    ui.horizontal_wrapped(|ui| {
        let avatar = own
            .room
            .avatar_text
            .clone()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| own.resident.display_name.chars().take(1).collect());
        ui.label(egui::RichText::new(avatar).heading().color(palette.accent));
        ui.strong(&own.room.room_name);
        ui.label(format!(
            "· {} ({})",
            own.resident.display_name, own.resident.resident_id
        ));
        ui.label(
            egui::RichText::new(model.t(&format!("residence.door.{}", own.room.door.state.code())))
                .color(palette.directory),
        );
    });
    ui.label(model.tf(
        "residence.storage.usage",
        &[
            ("used", &own.storage.used_bytes.to_string()),
            ("quota", &own.storage.quota_bytes.to_string()),
        ],
    ));

    // Room identity/presentation.
    egui::CollapsingHeader::new(model.t("residence.room.settings"))
        .default_open(true)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(model.t("residence.room.name"));
                ui.text_edit_singleline(&mut model.home.room_name);
            });
            ui.horizontal(|ui| {
                ui.label(model.t("residence.room.description"));
                ui.text_edit_singleline(&mut model.home.room_description);
            });
            ui.horizontal(|ui| {
                ui.label(model.t("residence.room.avatar"));
                ui.text_edit_singleline(&mut model.home.avatar_text);
            });
            if ui.button(model.t("residence.save")).clicked() {
                actions.push(HomeAction::SaveRoom);
            }
            ui.separator();
            ui.label(model.t("residence.preferences.label"));
            ui.add(
                egui::TextEdit::multiline(&mut model.home.preferences_text)
                    .desired_rows(3)
                    .desired_width(360.0),
            );
            if ui.button(model.t("residence.save")).clicked() {
                actions.push(HomeAction::SavePreferences);
            }
        });

    // Door.
    egui::CollapsingHeader::new(model.t("residence.door.settings"))
        .default_open(true)
        .show(ui, |ui| {
            let door_labels: Vec<(DoorState, String)> = [
                DoorState::Closed,
                DoorState::InvitationsWelcome,
                DoorState::OpenToSelected,
                DoorState::OpenToHousehold,
            ]
            .into_iter()
            .map(|state| {
                let label = model.t(&format!("residence.door.{}", state.code()));
                (state, label)
            })
            .collect();
            let door_selected = door_labels
                .iter()
                .find(|(state, _)| *state == model.home.door_state)
                .map(|(_, label)| label.clone())
                .unwrap_or_default();
            egui::ComboBox::from_id_salt("residence-door-state")
                .selected_text(door_selected)
                .show_ui(ui, |ui| {
                    for (state, label) in &door_labels {
                        ui.selectable_value(&mut model.home.door_state, *state, label);
                    }
                });
            if model.home.door_state == DoorState::OpenToSelected {
                ui.horizontal(|ui| {
                    ui.label(model.t("residence.selected_residents"));
                    ui.text_edit_singleline(&mut model.home.door_selected);
                });
            }
            ui.label(egui::RichText::new(model.t("residence.door.note")).color(palette.hidden));
            if ui.button(model.t("residence.save")).clicked() {
                actions.push(HomeAction::SaveDoor);
            }
        });

    // Window.
    egui::CollapsingHeader::new(model.t("residence.window.settings"))
        .default_open(false)
        .show(ui, |ui| {
            let window_labels: Vec<(WindowAudience, String)> = [
                WindowAudience::Closed,
                WindowAudience::Selected,
                WindowAudience::Household,
            ]
            .into_iter()
            .map(|audience| {
                let label = model.t(&format!("residence.window.{}", audience.code()));
                (audience, label)
            })
            .collect();
            let window_selected = window_labels
                .iter()
                .find(|(audience, _)| *audience == model.home.window_audience)
                .map(|(_, label)| label.clone())
                .unwrap_or_default();
            egui::ComboBox::from_id_salt("residence-window-state")
                .selected_text(window_selected)
                .show_ui(ui, |ui| {
                    for (audience, label) in &window_labels {
                        ui.selectable_value(&mut model.home.window_audience, *audience, label);
                    }
                });
            if model.home.window_audience == WindowAudience::Selected {
                ui.horizontal(|ui| {
                    ui.label(model.t("residence.selected_residents"));
                    ui.text_edit_singleline(&mut model.home.window_selected);
                });
            }
            ui.horizontal(|ui| {
                ui.label(model.t("residence.window.note_label"));
                ui.text_edit_singleline(&mut model.home.window_note);
            });
            ui.horizontal(|ui| {
                ui.label(model.t("residence.expires_at"));
                ui.text_edit_singleline(&mut model.home.window_expires);
            });
            let durable_label = model.t("residence.window.durable");
            ui.checkbox(&mut model.home.window_durable, durable_label);
            ui.label(
                egui::RichText::new(model.t("residence.window.explain")).color(palette.hidden),
            );
            ui.label(
                egui::RichText::new(model.tf(
                    "residence.window.current",
                    &[
                        (
                            "state",
                            &model.t(&format!(
                                "residence.window.{}",
                                own.room.window.audience.code()
                            )),
                        ),
                        (
                            "reason",
                            &model.t(&format!(
                                "residence.window.reason.{}",
                                own.window_effective_reason
                            )),
                        ),
                    ],
                ))
                .color(palette.hidden),
            );
            if ui.button(model.t("residence.save")).clicked() {
                actions.push(HomeAction::SaveWindow);
            }
        });

    // Door sign.
    egui::CollapsingHeader::new(model.t("residence.sign.settings"))
        .default_open(true)
        .show(ui, |ui| {
            ui.label(model.t("residence.sign.explain"));
            ui.horizontal(|ui| {
                ui.label(model.t("residence.sign.text"));
                ui.text_edit_singleline(&mut model.home.sign_text);
            });
            ui.horizontal(|ui| {
                ui.label(model.t("residence.sign.images"));
                ui.text_edit_singleline(&mut model.home.sign_images)
                    .on_hover_text(format!(
                        "{}: {}/file.png",
                        model.t("residence.sign.images.hint"),
                        SIGNS_DIR
                    ));
            });
            ui.horizontal(|ui| {
                ui.label(model.t("residence.sign.text_color"));
                ui.text_edit_singleline(&mut model.home.sign_text_color);
                ui.label(model.t("residence.sign.background_color"));
                ui.text_edit_singleline(&mut model.home.sign_bg_color);
            });
            ui.horizontal(|ui| {
                ui.label(model.t("residence.sign.alignment"));
                let align_labels: Vec<(SignAlignment, String)> = [
                    SignAlignment::Left,
                    SignAlignment::Center,
                    SignAlignment::Right,
                ]
                .into_iter()
                .map(|alignment| {
                    let label = model.t(&format!("residence.sign.align.{}", alignment.code()));
                    (alignment, label)
                })
                .collect();
                let align_selected = align_labels
                    .iter()
                    .find(|(alignment, _)| *alignment == model.home.sign_alignment)
                    .map(|(_, label)| label.clone())
                    .unwrap_or_default();
                egui::ComboBox::from_id_salt("residence-sign-alignment")
                    .selected_text(align_selected)
                    .show_ui(ui, |ui| {
                        for (alignment, label) in &align_labels {
                            ui.selectable_value(&mut model.home.sign_alignment, *alignment, label);
                        }
                    });
                ui.label(model.t("residence.sign.visibility"));
                let vis_labels: Vec<(SignVisibility, String)> = [
                    SignVisibility::Private,
                    SignVisibility::Selected,
                    SignVisibility::Household,
                ]
                .into_iter()
                .map(|visibility| {
                    let label = model.t(&format!("residence.sign.vis.{}", visibility.code()));
                    (visibility, label)
                })
                .collect();
                let vis_selected = vis_labels
                    .iter()
                    .find(|(visibility, _)| *visibility == model.home.sign_visibility)
                    .map(|(_, label)| label.clone())
                    .unwrap_or_default();
                egui::ComboBox::from_id_salt("residence-sign-visibility")
                    .selected_text(vis_selected)
                    .show_ui(ui, |ui| {
                        for (visibility, label) in &vis_labels {
                            ui.selectable_value(
                                &mut model.home.sign_visibility,
                                *visibility,
                                label,
                            );
                        }
                    });
            });
            if model.home.sign_visibility == SignVisibility::Selected {
                ui.horizontal(|ui| {
                    ui.label(model.t("residence.selected_residents"));
                    ui.text_edit_singleline(&mut model.home.sign_selected);
                });
            }
            ui.horizontal(|ui| {
                ui.label(model.t("residence.expires_at"));
                ui.text_edit_singleline(&mut model.home.sign_expires);
            });
            if let Some(sign) = &own.room.sign {
                ui.label(
                    egui::RichText::new(model.tf(
                        "residence.sign.current",
                        &[("dimensions", &sign.dimensions.to_string())],
                    ))
                    .color(palette.hidden),
                );
                ui.horizontal_wrapped(|ui| {
                    for image in &sign.images {
                        draw_sign_image(
                            ui,
                            model,
                            &own.resident.resident_id,
                            &image.file_name,
                            &image.mime_type,
                            image.width,
                            image.height,
                            image.size_bytes,
                        );
                    }
                });
            } else {
                ui.label(egui::RichText::new(model.t("residence.sign.none")).color(palette.hidden));
            }
            ui.horizontal(|ui| {
                if ui.button(model.t("residence.save")).clicked() {
                    actions.push(HomeAction::SaveSign);
                }
                if ui.button(model.t("residence.sign.clear")).clicked() {
                    actions.push(HomeAction::ClearSign);
                }
            });
        });

    // Personal drawers / storage.
    egui::CollapsingHeader::new(model.t("residence.storage.title"))
        .default_open(false)
        .show(ui, |ui| {
            draw_storage(ui, model, palette, actions);
        });

    // Mailbox integration (2E.9), kept in the resident's own room.
    egui::CollapsingHeader::new(model.t("residence.mailbox.title"))
        .default_open(false)
        .show(ui, |ui| {
            draw_mailbox(ui, model, palette, actions);
        });

    // Administrative/recovery separation is explained locally; owner tools live below.
    ui.label(egui::RichText::new(model.t("residence.local_admin_note")).color(palette.hidden));
    let _ = actions;
}

fn draw_storage(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<HomeAction>,
) {
    ui.label(model.t("residence.storage.explain"));
    ui.horizontal(|ui| {
        ui.label(model.t("residence.storage.path"));
        ui.text_edit_singleline(&mut model.home.storage_path);
        if ui.button(model.t("residence.storage.open")).clicked() {
            let path = model.home.storage_path.clone();
            actions.push(HomeAction::StorageList(path));
        }
        if ui.button(model.t("residence.storage.up")).clicked() {
            actions.push(HomeAction::StorageUp);
        }
        if ui.button(model.t("residence.storage.mkdir")).clicked() {
            actions.push(HomeAction::StorageMkdir);
        }
    });
    if let Some(listing) = &model.home.storage_listing {
        ui.label(
            egui::RichText::new(format!(
                "{}: /{}",
                model.t("residence.storage.in"),
                listing.path
            ))
            .color(palette.hidden),
        );
        if listing.entries.is_empty() {
            ui.label(model.t("residence.storage.empty"));
        }
        let pending = model.home.pending_delete.clone();
        for entry in &listing.entries {
            let entry_path = if listing.path.is_empty() {
                entry.name.clone()
            } else {
                format!("{}/{}", listing.path, entry.name)
            };
            ui.horizontal_wrapped(|ui| {
                let kind = if entry.kind == "directory" {
                    model.t("residence.storage.folder")
                } else {
                    model.t("residence.storage.file")
                };
                ui.label(format!("[{kind}] {}", entry.name));
                if let Some(size) = entry.size_bytes {
                    ui.label(egui::RichText::new(format!("{size} B")).color(palette.hidden));
                }
                if entry.kind == "directory" {
                    if ui.button(model.t("residence.storage.open")).clicked() {
                        actions.push(HomeAction::StorageList(entry_path.clone()));
                    }
                } else if ui.button(model.t("residence.storage.read")).clicked() {
                    actions.push(HomeAction::StorageRead(entry_path.clone()));
                }
                if pending.as_deref() == Some(entry_path.as_str()) {
                    ui.label(
                        egui::RichText::new(model.t("residence.storage.delete_confirm"))
                            .color(palette.warning),
                    );
                    if ui.button(model.t("residence.confirm")).clicked() {
                        actions.push(HomeAction::DeleteConfirm(entry_path.clone()));
                    }
                    if ui.button(model.t("residence.cancel")).clicked() {
                        actions.push(HomeAction::DeleteCancel);
                    }
                } else if ui.button(model.t("residence.storage.delete")).clicked() {
                    actions.push(HomeAction::DeleteArm(entry_path.clone()));
                }
            });
        }
    }
    if let Some(preview) = &model.home.storage_preview {
        ui.separator();
        let path = preview["path"].as_str().unwrap_or_default();
        ui.strong(format!("{}: {path}", model.t("residence.storage.preview")));
        if let Some(content) = preview["content"].as_str() {
            ui.add(egui::Label::new(egui::RichText::new(content).monospace()).wrap());
        } else {
            ui.label(
                egui::RichText::new(model.t("residence.storage.binary_preview"))
                    .color(palette.hidden),
            );
            ui.label(format!(
                "{}: {} · {}: {}",
                model.t("residence.storage.encoding"),
                preview["encoding"].as_str().unwrap_or("base64"),
                model.t("residence.storage.size"),
                preview["size_bytes"].as_u64().unwrap_or(0)
            ));
        }
        ui.label(
            egui::RichText::new(model.t("residence.storage.not_model_context"))
                .color(palette.hidden),
        );
    }
    ui.separator();
    ui.label(model.t("residence.storage.write_label"));
    ui.horizontal(|ui| {
        ui.label(model.t("residence.storage.path"));
        let path = model.home.storage_path.clone();
        ui.label(
            egui::RichText::new(if path.is_empty() {
                model.t("residence.storage.path_required")
            } else {
                path
            })
            .color(palette.hidden),
        );
    });
    ui.add(
        egui::TextEdit::multiline(&mut model.home.storage_content)
            .desired_rows(4)
            .desired_width(f32::INFINITY),
    );
    if ui.button(model.t("residence.storage.write")).clicked() {
        actions.push(HomeAction::StorageWrite);
    }
    let _ = actions;
}

fn draw_mailbox(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<HomeAction>,
) {
    let own = model.home.own.clone().unwrap();
    if !own.mailbox.provisioned {
        ui.label(model.t("residence.mailbox.none"));
        if ui.button(model.t("residence.mailbox.provision")).clicked() {
            actions.push(HomeAction::MailboxProvision);
        }
        return;
    }
    ui.label(model.tf(
        "residence.mailbox.summary",
        &[
            ("address", own.mailbox.address.as_deref().unwrap_or("—")),
            ("unread", &own.mailbox.unread_count.unwrap_or(0).to_string()),
            (
                "total",
                &own.mailbox.total_messages.unwrap_or(0).to_string(),
            ),
        ],
    ));
    ui.label(egui::RichText::new(model.t("residence.mailbox.explain")).color(palette.hidden));
    let messages = model.home.mailbox_messages.clone();
    for message in &messages {
        let id = message["id"].as_str().unwrap_or_default().to_string();
        let subject = message["subject"].as_str().unwrap_or_default().to_string();
        let sender = message["sender_address"]
            .as_str()
            .or_else(|| message["sender_display"].as_str())
            .unwrap_or_default()
            .to_string();
        let unread = message["read"].as_bool() == Some(false);
        ui.horizontal_wrapped(|ui| {
            if unread {
                ui.strong(model.t("residence.mailbox.unread_mark"));
            }
            ui.label(format!("{subject} — {sender}"));
            if ui
                .button(model.t("residence.mailbox.read_button"))
                .clicked()
            {
                actions.push(HomeAction::MailboxRead(id.clone()));
            }
        });
    }
    if messages.is_empty() {
        ui.label(model.t("residence.mailbox.empty"));
    }
    if let Some(detail) = model.home.mailbox_detail.clone() {
        ui.separator();
        let subject = detail["subject"].as_str().unwrap_or_default();
        let sender = detail["sender_address"].as_str().unwrap_or_default();
        ui.strong(format!("{subject} — {sender}"));
        ui.add(
            egui::Label::new(egui::RichText::new(
                detail["body"].as_str().unwrap_or_default(),
            ))
            .wrap(),
        );
        ui.label(egui::RichText::new(model.t("residence.mailbox.data_only")).color(palette.hidden));
        let message_id = detail["id"].as_str().unwrap_or_default().to_string();
        ui.label(model.t("residence.mailbox.reply_label"));
        ui.add(
            egui::TextEdit::multiline(&mut model.home.mailbox_reply)
                .desired_rows(3)
                .desired_width(f32::INFINITY),
        );
        if ui.button(model.t("residence.mailbox.reply")).clicked() {
            actions.push(HomeAction::MailboxReply(message_id));
        }
    }
    ui.separator();
    ui.label(model.t("residence.mailbox.compose"));
    ui.horizontal(|ui| {
        ui.label(model.t("residence.mailbox.to"));
        ui.text_edit_singleline(&mut model.home.mailbox_to);
    });
    ui.horizontal(|ui| {
        ui.label(model.t("residence.mailbox.subject"));
        ui.text_edit_singleline(&mut model.home.mailbox_subject);
    });
    ui.add(
        egui::TextEdit::multiline(&mut model.home.mailbox_body)
            .desired_rows(3)
            .desired_width(f32::INFINITY),
    );
    if ui.button(model.t("residence.mailbox.send")).clicked() {
        actions.push(HomeAction::MailboxCompose);
    }
    let _ = actions;
}

fn draw_administration(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<HomeAction>,
) {
    ui.heading(model.t("residence.admin.title"));
    ui.label(egui::RichText::new(model.t("residence.admin.explain")).color(palette.hidden));
    if let Some(selected) = model.home.selected.clone() {
        let door = model.home.household.as_ref().and_then(|household| {
            household
                .residents
                .iter()
                .find(|door| door.resident_id == selected)
                .cloned()
        });
        if let Some(door) = door {
            ui.group(|ui| {
                ui.strong(format!(
                    "{} · {} ({})",
                    door.room_name, door.display_name, door.resident_id
                ));
                ui.horizontal_wrapped(|ui| {
                    if ui.button(model.t("residence.admin.view_as")).clicked() {
                        actions.push(HomeAction::SetViewer(Some(door.resident_id.clone())));
                    }
                    if ui.button(model.t("residence.admin.show")).clicked() {
                        actions.push(HomeAction::AdminShow(door.resident_id.clone()));
                    }
                    if ui.button(model.t("residence.admin.disable")).clicked() {
                        actions.push(HomeAction::AdminDisable(door.resident_id.clone()));
                    }
                    if ui.button(model.t("residence.admin.enable")).clicked() {
                        actions.push(HomeAction::AdminEnable(door.resident_id.clone()));
                    }
                });
                ui.horizontal(|ui| {
                    let remove_files_label = model.t("residence.admin.remove_files");
                    ui.checkbox(&mut model.home.remove_files, remove_files_label);
                    if model.home.remove_armed.as_deref() == Some(door.resident_id.as_str()) {
                        ui.label(
                            egui::RichText::new(model.t("residence.admin.remove_warning"))
                                .color(palette.warning),
                        );
                        if ui.button(model.t("residence.confirm")).clicked() {
                            actions.push(HomeAction::RemoveConfirm(door.resident_id.clone()));
                        }
                        if ui.button(model.t("residence.cancel")).clicked() {
                            actions.push(HomeAction::RemoveCancel);
                        }
                    } else if ui.button(model.t("residence.admin.remove")).clicked() {
                        actions.push(HomeAction::RemoveArm(door.resident_id.clone()));
                    }
                });
            });
        }
    }
    if !model.home.audit.is_empty() {
        ui.label(model.t("residence.audit.title"));
        for event in &model.home.audit {
            ui.label(
                egui::RichText::new(format!(
                    "{} · {}:{} · {}",
                    event.created_at, event.actor_kind, event.actor_id, event.action
                ))
                .color(palette.hidden),
            );
        }
    }
    ui.separator();
    ui.label(model.t("residence.admin.create"));
    let human_label = model.t("residence.kind.human");
    let agent_label = model.t("residence.kind.agent");
    let kind_label = match model.home.admin_kind {
        rc_runtime::residence::ResidentKind::Human => human_label.clone(),
        rc_runtime::residence::ResidentKind::Agent => agent_label.clone(),
    };
    ui.horizontal_wrapped(|ui| {
        egui::ComboBox::from_id_salt("residence-admin-kind")
            .selected_text(kind_label)
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut model.home.admin_kind,
                    rc_runtime::residence::ResidentKind::Human,
                    human_label,
                );
                ui.selectable_value(
                    &mut model.home.admin_kind,
                    rc_runtime::residence::ResidentKind::Agent,
                    agent_label,
                );
            });
        ui.label(model.t("residence.admin.owner_id"));
        ui.text_edit_singleline(&mut model.home.admin_owner_id);
        ui.label(model.t("residence.admin.display_name"));
        ui.text_edit_singleline(&mut model.home.admin_name);
        if ui
            .button(model.t("residence.admin.create_button"))
            .clicked()
        {
            actions.push(HomeAction::AdminCreate);
        }
    });
}

fn draw_household(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<HomeAction>,
) {
    ui.heading(model.t("residence.household.title"));
    ui.label(egui::RichText::new(model.t("residence.household.explain")).color(palette.hidden));
    if let Some((code, message)) = &model.home.household_error {
        ui.label(egui::RichText::new(format!("{code}: {message}")).color(palette.warning));
    }
    let mut header_action: Option<HomeAction> = None;
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("residence.refresh")).clicked() {
            header_action = Some(HomeAction::HouseholdRefresh);
        }
        if ui.button(model.t("residence.household.recover")).clicked() {
            header_action = Some(HomeAction::HouseholdRecover);
        }
    });
    if let Some(action) = header_action {
        actions.push(action);
    }
    if let Some(status) = model.home.household_status.clone() {
        ui.label(
            egui::RichText::new(format!(
                "{}: {}",
                model.t("residence.household.identity"),
                status.household_id.as_deref().unwrap_or("—")
            ))
            .strong(),
        );
        ui.label(format!(
            "{}: {} · {}",
            model.t("residence.household.mode"),
            model.t(&format!("residence.household.mode.{}", status.storage_mode)),
            status.storage_path.as_deref().unwrap_or("—")
        ));
        ui.label(model.tf(
            "residence.household.counts",
            &[
                ("residents", &status.residents.to_string()),
                ("rooms", &status.rooms.to_string()),
                ("mailboxes", &status.mailboxes.to_string()),
                ("messages", &status.messages.to_string()),
                ("files", &status.personal_files.to_string()),
                ("bytes", &status.personal_bytes.to_string()),
            ],
        ));
        if status.lease.open || status.lease.unclean {
            ui.label(
                egui::RichText::new(model.tf(
                    "residence.household.lease",
                    &[
                        ("participants", &status.lease.participants.to_string()),
                        (
                            "state",
                            &model.t(if status.lease.unclean {
                                "residence.household.lease.unclean"
                            } else {
                                "residence.household.lease.open"
                            }),
                        ),
                    ],
                ))
                .color(if status.lease.unclean {
                    palette.warning
                } else {
                    palette.hidden
                }),
            );
        }
        let snapshot = &status.snapshots;
        ui.label(
            egui::RichText::new(model.tf(
                "residence.household.snapshot_health",
                &[
                    (
                        "state",
                        &model.t(if snapshot.healthy {
                            "residence.household.snapshot_healthy"
                        } else if snapshot.recovery_available {
                            "residence.household.snapshot_warning"
                        } else {
                            "residence.household.snapshot_none"
                        }),
                    ),
                    ("count", &snapshot.snapshots.len().to_string()),
                    ("bytes", &snapshot.total_bytes.to_string()),
                ],
            ))
            .color(if snapshot.healthy {
                palette.directory
            } else {
                palette.warning
            }),
        );
        if let Some(age) = snapshot.age_seconds {
            ui.label(
                egui::RichText::new(model.tf(
                    "residence.household.snapshot_age",
                    &[
                        ("age", &age.to_string()),
                        ("target", &snapshot.rpo_target_seconds.to_string()),
                    ],
                ))
                .color(palette.hidden),
            );
        }
        for warning in &status.warnings {
            ui.label(egui::RichText::new(format!("⚠ {warning}")).color(palette.warning));
        }
    }

    ui.separator();
    ui.label(egui::RichText::new(model.t("residence.household.storage_heading")).strong());
    ui.label(
        egui::RichText::new(model.t("residence.household.storage_help")).color(palette.hidden),
    );
    ui.horizontal(|ui| {
        ui.label(model.t("residence.storage.path"));
        ui.text_edit_singleline(&mut model.home.household_storage_input);
    });
    ui.horizontal_wrapped(|ui| {
        let adopt_label = model.t("residence.household.adopt_profile");
        ui.checkbox(&mut model.home.household_adopt_profile, adopt_label);
        let confirm_label = model.t("residence.household.confirm");
        ui.checkbox(&mut model.home.household_confirm, confirm_label);
    });
    if ui
        .button(model.t("residence.household.storage_apply"))
        .clicked()
    {
        actions.push(HomeAction::HouseholdStorageApply);
    }

    ui.separator();
    ui.label(egui::RichText::new(model.t("residence.household.relocate_heading")).strong());
    ui.label(
        egui::RichText::new(model.t("residence.household.relocate_help")).color(palette.hidden),
    );
    ui.horizontal(|ui| {
        ui.label(model.t("residence.household.package_path"));
        ui.text_edit_singleline(&mut model.home.household_package_input);
    });
    ui.horizontal(|ui| {
        ui.label(model.t("residence.household.target_storage"));
        ui.text_edit_singleline(&mut model.home.household_target_storage_input);
    });
    let mut relocation_action: Option<HomeAction> = None;
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("residence.household.move_out")).clicked() {
            relocation_action = Some(HomeAction::HouseholdMoveOut);
        }
        if ui.button(model.t("residence.household.verify")).clicked() {
            relocation_action = Some(HomeAction::HouseholdVerify);
        }
        if ui.button(model.t("residence.household.preview")).clicked() {
            relocation_action = Some(HomeAction::HouseholdPreview);
        }
        if ui.button(model.t("residence.household.move_in")).clicked() {
            relocation_action = Some(HomeAction::HouseholdMoveIn);
        }
    });
    if let Some(action) = relocation_action {
        actions.push(action);
    }
    if let Some(verification) = &model.home.household_verification {
        ui.label(
            egui::RichText::new(model.tf(
                "residence.household.verified",
                &[
                    ("household", &verification.household_id),
                    ("files", &verification.files.to_string()),
                    ("bytes", &verification.extracted_bytes.to_string()),
                    ("schema", &verification.session_schema_version.to_string()),
                ],
            ))
            .color(palette.directory),
        );
    }
    if let Some(preview) = &model.home.household_preview {
        ui.label(
            egui::RichText::new(model.tf(
                "residence.household.preview_summary",
                &[
                    ("household", &preview.verification.household_id),
                    (
                        "can",
                        &model.t(if preview.can_restore {
                            "residence.household.preview_can"
                        } else {
                            "residence.household.preview_cannot"
                        }),
                    ),
                ],
            ))
            .strong(),
        );
        for conflict in &preview.conflicts {
            ui.label(egui::RichText::new(format!("⚠ {conflict}")).color(palette.warning));
        }
        for requirement in &preview.requirements {
            ui.label(egui::RichText::new(format!("• {requirement}")).color(palette.hidden));
        }
    }

    ui.separator();
    ui.label(egui::RichText::new(model.t("residence.household.snapshot_heading")).strong());
    ui.label(
        egui::RichText::new(model.t("residence.household.snapshot_help")).color(palette.hidden),
    );
    let snapshot_enabled_label = model.t("residence.household.snapshot_enabled");
    ui.checkbox(
        &mut model.home.household_snapshot_enabled,
        snapshot_enabled_label,
    );
    ui.horizontal_wrapped(|ui| {
        ui.label(model.t("residence.household.snapshot_interval"));
        ui.text_edit_singleline(&mut model.home.household_snapshot_interval);
        ui.label(model.t("residence.household.snapshot_hourly"));
        ui.text_edit_singleline(&mut model.home.household_snapshot_hourly);
        ui.label(model.t("residence.household.snapshot_daily"));
        ui.text_edit_singleline(&mut model.home.household_snapshot_daily);
        ui.label(model.t("residence.household.snapshot_weekly"));
        ui.text_edit_singleline(&mut model.home.household_snapshot_weekly);
        ui.label(model.t("residence.household.snapshot_pre_keep"));
        ui.text_edit_singleline(&mut model.home.household_snapshot_pre_keep);
    });
    let mut snapshot_action: Option<HomeAction> = None;
    ui.horizontal_wrapped(|ui| {
        if ui
            .button(model.t("residence.household.snapshot_save"))
            .clicked()
        {
            snapshot_action = Some(HomeAction::HouseholdSavePolicy);
        }
        if ui
            .button(model.t("residence.household.snapshot_now"))
            .clicked()
        {
            snapshot_action = Some(HomeAction::HouseholdSnapshotNow);
        }
    });
    if let Some(action) = snapshot_action {
        actions.push(action);
    }
    ui.label(egui::RichText::new(model.t("residence.household.excluded")).color(palette.hidden));
    let _ = actions;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Direction, KeyEchoStrings};
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_runtime::durable_tasks::SqliteTaskStore;
    use rc_runtime::residence::ResidentKind;
    use rc_runtime::session_store::{SESSION_DATABASE_FILE, profile_identity};

    #[test]
    fn token_house_window_renders_in_english_czech_and_arabic_rtl() {
        let dir = tempfile::tempdir().unwrap();
        let profile_dir = dir.path().join("profile");
        std::fs::create_dir_all(&profile_dir).unwrap();
        let profile_id = profile_identity(&profile_dir);
        let store =
            SqliteTaskStore::open_for_profile(profile_dir.join(SESSION_DATABASE_FILE), &profile_id)
                .unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.durable_task_store = Some(store);
        model.config_dir_override = Some(profile_dir.clone());
        model.task_evidence_root = Some(profile_dir.join("task-evidence"));
        model.open_home_window();
        model.home.owner_name = "Host".into();
        assert!(model.home_create_owner());
        model.home.room_name = "Study".into();
        assert!(model.home_save_room());
        model.home.sign_text = "Welcome".into();
        model.home.sign_visibility = rc_runtime::residence::SignVisibility::Household;
        assert!(model.home_save_sign());
        model.home.admin_kind = ResidentKind::Agent;
        model.home.admin_owner_id = "agent.alpha".into();
        model.home.admin_name = "Alpha".into();
        assert!(model.home_admin_create());

        let palette = Palette::light();
        for (language, direction) in [
            ("en", Direction::Ltr),
            ("cs", Direction::Ltr),
            ("ar", Direction::Rtl),
        ] {
            model.strings = Box::new(KeyEchoStrings::new(language, direction));
            assert_eq!(model.direction(), direction);
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let closed = crate::ui::home_view::show(ui.ctx(), &mut model, &palette);
                assert!(!closed, "window must stay open until closed explicitly");
            });
            assert!(!output.shapes.is_empty(), "{language} rendered no shapes");
            output.textures_delta.clear();
        }
        // Rendering is passive: the corridor and room are intact, no inference or work created.
        assert!(model.home.own.is_some());
        assert_eq!(model.home.household.as_ref().unwrap().residents.len(), 2);
        assert!(!model.home.household.as_ref().unwrap().inference_required);
    }

    #[test]
    fn all_residence_strings_exist_in_all_shipped_locales() {
        let en = rc_i18n::Locale::parse("en", include_str!("../../../../locales/en.toml")).unwrap();
        let cs = rc_i18n::Locale::parse("cs", include_str!("../../../../locales/cs.toml")).unwrap();
        let ar = rc_i18n::Locale::parse("ar", include_str!("../../../../locales/ar.toml")).unwrap();
        let mut checked = 0;
        for line in include_str!("../../../../locales/en.toml").lines() {
            if let Some(rest) = line.strip_prefix('"')
                && let Some((key, _)) = rest.split_once("\" = ")
                && (key.starts_with("residence.")
                    || key.starts_with("agent.tools.permission.external_residence_"))
            {
                assert!(cs.contains(key), "cs missing {key}");
                assert!(ar.contains(key), "ar missing {key}");
                checked += 1;
            }
        }
        assert!(
            checked > 100,
            "expected a populated residence surface, checked {checked}"
        );
        assert!(
            ar.direction() != rc_i18n::Direction::Ltr,
            "Arabic must be right-to-left"
        );
        let _ = en;
    }
}
