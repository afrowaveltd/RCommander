//! CORE.UX.1 native bidirectional shared-preview UI integrated with the F3 viewer.

use crate::model::preview_share::PreviewOpenTargetState;
use crate::model::{Model, PanelSurface, Side};
use crate::theme::Palette;
use egui::RichText;
use rc_runtime::preview_sharing::{PreviewOpenTarget, PreviewShareState};

enum Action {
    SubmitForm,
    CloseForm,
    Refresh,
    Revoke(String),
    AcceptOffer(String),
    AcceptOfferDemo(String),
    ClosePreview(String),
    SetTarget(PreviewOpenTargetState),
    SelectTarget(PreviewOpenTarget),
}

/// Button drawn in the F3 viewer toolbar: invite an agent to the current preview.
pub fn viewer_invite_button(ui: &mut egui::Ui, model: &mut Model) {
    if !model.preview_share_can_invite() {
        return;
    }
    if ui
        .button(model.t("preview_share.share_action"))
        .on_hover_text(model.t("preview_share.share_action_hint"))
        .clicked()
    {
        let _ = model.preview_share_open_from_viewer();
    }
}

/// Share form window: shows recipient, exact content and local/remote destination before any
/// disclosure, and lists active shares with visible state and revoke controls.
pub fn window(ctx: &egui::Context, model: &mut Model, palette: &Palette) {
    if model.preview_share.open {
        let mut open = true;
        let mut action: Option<Action> = None;
        egui::Window::new(model.t("preview_share.title"))
            .open(&mut open)
            .resizable(true)
            .default_size([560.0, 420.0])
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(model.t("preview_share.form_help"))
                        .small()
                        .color(palette.hidden),
                );
                ui.label(format!(
                    "{}: {}",
                    model.t("preview_share.source"),
                    model.preview_share.source_path
                ));
                ui.horizontal(|ui| {
                    ui.label(model.t("preview_share.recipient"));
                    ui.add(
                        egui::TextEdit::singleline(&mut model.preview_share.agent_id)
                            .desired_width(180.0),
                    );
                    ui.label(model.t("preview_share.order_optional"));
                    ui.add(
                        egui::TextEdit::singleline(&mut model.preview_share.order_id)
                            .desired_width(150.0),
                    );
                });
                if model.preview_share.source_kind == "image" {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(model.t("preview_share.crop"));
                        for (label, value) in [
                            ("X", &mut model.preview_share.crop_x),
                            ("Y", &mut model.preview_share.crop_y),
                            ("W", &mut model.preview_share.crop_width),
                            ("H", &mut model.preview_share.crop_height),
                        ] {
                            ui.label(label);
                            ui.add(egui::TextEdit::singleline(value).desired_width(54.0));
                        }
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(model.t("preview_share.lines"));
                        ui.add(
                            egui::TextEdit::singleline(&mut model.preview_share.line_start)
                                .desired_width(56.0),
                        );
                        ui.label("–");
                        ui.add(
                            egui::TextEdit::singleline(&mut model.preview_share.line_end)
                                .desired_width(56.0),
                        );
                        ui.label(model.t("preview_share.lines_hint"));
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    let remote_label = model.t("preview_share.destination_remote").to_string();
                    let mut remote = model.preview_share.destination_remote;
                    if ui.checkbox(&mut remote, remote_label).changed() {
                        model.preview_share.destination_remote = remote;
                    }
                    if model.preview_share.destination_remote {
                        ui.add(
                            egui::TextEdit::singleline(&mut model.preview_share.remote_endpoint)
                                .desired_width(240.0)
                                .hint_text("https://…"),
                        );
                    }
                });
                if model.preview_share.destination_remote {
                    let allow_label = model.t("preview_share.allow_remote").to_string();
                    let mut allow = model.preview_share.allow_remote_disclosure;
                    if ui.checkbox(&mut allow, allow_label).changed() {
                        model.preview_share.allow_remote_disclosure = allow;
                    }
                }
                ui.separator();
                ui.label(RichText::new(model.t("preview_share.before_disclosure")).strong());
                ui.label(model.preview_share_form_summary());
                ui.label(
                    RichText::new(model.t("preview_share.no_extra_rights"))
                        .small()
                        .color(palette.hidden),
                );
                if let Some(error) = &model.preview_share.last_error {
                    ui.label(RichText::new(format!("error: {error}")).color(palette.warning));
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.button(model.t("preview_share.confirm")).clicked() {
                        action = Some(Action::SubmitForm);
                    }
                    if ui.button(model.t("common.cancel")).clicked() {
                        action = Some(Action::CloseForm);
                    }
                });
            });
        if !open {
            action = Some(Action::CloseForm);
        }
        if let Some(action) = action {
            dispatch_action(model, action);
        }
    }
    shares_section(ctx, model, palette);
}

fn shares_section(ctx: &egui::Context, model: &mut Model, palette: &Palette) {
    if model.preview_share.shares.is_empty() {
        return;
    }
    let mut action: Option<Action> = None;
    let mut open = true;
    egui::Window::new(model.t("preview_share.shares_title"))
        .open(&mut open)
        .resizable(true)
        .default_size([520.0, 260.0])
        .show(ctx, |ui| {
            if let Some(status) = &model.preview_share.status {
                ui.label(RichText::new(model.t(status)).small().color(palette.directory));
            }
            if let Some(error) = &model.preview_share.last_error {
                ui.label(RichText::new(format!("error: {error}")).color(palette.warning));
            }
            egui::ScrollArea::vertical().id_salt("preview_share_list_scroll").show(ui, |ui| {
                for share in model.preview_share.shares.clone() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(format!(
                            "{} · {}",
                            model.t(share.direction.label_key()),
                            model.t(share.state.label_key())
                        ))
                        .strong());
                        ui.label(rc_runtime::preview_sharing::PreviewSharingService::disclosure_summary(&share));
                    });
                    ui.horizontal_wrapped(|ui| {
                        if share.state != PreviewShareState::Revoked
                            && ui.small_button(model.t("preview_share.revoke")).clicked()
                        {
                            action = Some(Action::Revoke(share.id.clone()));
                        }
                        if share.direction == rc_runtime::preview_sharing::PreviewShareDirection::UserToAgent
                            && share.state == PreviewShareState::Offered
                            && ui
                                .small_button(model.t("preview_share.agent_accept_demo"))
                                .on_hover_text(model.t("preview_share.agent_accept_demo_hint"))
                                .clicked()
                        {
                            action = Some(Action::AcceptOfferDemo(share.id.clone()));
                        }
                    });
                    ui.separator();
                }
            });
            if ui.button(model.t("cmd.refresh")).clicked() {
                action = Some(Action::Refresh);
            }
        });
    if !open {
        model.preview_share.shares.clear();
    }
    if let Some(action) = action {
        dispatch_action(model, action);
    }
}

/// Agent-to-user offer dialog: shows recipient, exact content and destination before the user
/// accepts and chooses where the preview opens.
pub fn offer_dialog(ctx: &egui::Context, model: &mut Model, palette: &Palette) {
    let Some(share_id) = model.preview_share.pending_offer_dialog.clone() else {
        return;
    };
    let Some(share) = model
        .preview_share
        .shares
        .iter()
        .find(|share| share.id == share_id)
        .cloned()
    else {
        return;
    };
    let mut action: Option<Action> = None;
    egui::Window::new(model.t("preview_share.offer_title"))
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.label(RichText::new(model.t("preview_share.offer_help")).strong());
            ui.label(
                rc_runtime::preview_sharing::PreviewSharingService::disclosure_summary(&share),
            );
            ui.label(
                RichText::new(model.t("preview_share.no_extra_rights"))
                    .small()
                    .color(palette.hidden),
            );
            ui.separator();
            ui.label(model.t("preview_share.open_where"));
            ui.horizontal_wrapped(|ui| {
                for (state, key) in [
                    (
                        PreviewOpenTargetState::ViewerWindow,
                        "preview_share.target.viewer_window",
                    ),
                    (
                        PreviewOpenTargetState::LeftPanel,
                        "preview_share.target.left_panel",
                    ),
                    (
                        PreviewOpenTargetState::RightPanel,
                        "preview_share.target.right_panel",
                    ),
                ] {
                    if ui
                        .selectable_label(model.preview_share.accept_target == state, model.t(key))
                        .clicked()
                    {
                        action = Some(Action::SetTarget(state));
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button(model.t("preview_share.accept_open")).clicked() {
                    action = Some(Action::AcceptOffer(share_id.clone()));
                }
                if ui.button(model.t("preview_share.revoke")).clicked() {
                    action = Some(Action::Revoke(share_id.clone()));
                }
            });
        });
    if let Some(action) = action {
        dispatch_action(model, action);
    }
}

/// Floating delivered shared preview window (chosen when the user picks the viewer window).
pub fn shared_preview_window(ctx: &egui::Context, model: &mut Model, palette: &Palette) {
    if !model.show_shared_preview_window {
        return;
    }
    let Some(share_id) = model.shared_preview_window_id.clone() else {
        return;
    };
    let mut open = true;
    let mut action: Option<Action> = None;
    egui::Window::new(model.t("preview_share.preview_window_title"))
        .open(&mut open)
        .resizable(true)
        .default_size([620.0, 420.0])
        .show(ctx, |ui| {
            delivered_body(ui, ctx, model, palette, &share_id, &mut action);
        });
    if !open {
        action = Some(Action::ClosePreview(share_id));
    }
    if let Some(action) = action {
        dispatch_action(model, action);
    }
}

/// Embedded shared preview in a panel (the user chose left or right panel).
pub fn embedded(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, side: Side) {
    let header = crate::ui::panel_bar::surface_header(
        ui,
        model,
        palette,
        Some(side),
        PanelSurface::SharedPreview,
    );
    if crate::ui::panel_bar::apply(model, Some(side), PanelSurface::SharedPreview, header) {
        return;
    }
    let mut action: Option<Action> = None;
    let Some(share_id) = model.panel(side).shared_preview_id.clone() else {
        ui.label(model.t("preview_share.no_preview"));
        return;
    };
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("preview_share.close_preview")).clicked() {
            action = Some(Action::ClosePreview(share_id.clone()));
        }
    });
    ui.separator();
    let ctx = ui.ctx().clone();
    delivered_body(ui, &ctx, model, palette, &share_id, &mut action);
    if let Some(action) = action {
        dispatch_action(model, action);
    }
}

fn delivered_body(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    model: &Model,
    palette: &Palette,
    share_id: &str,
    action: &mut Option<Action>,
) {
    let Some(delivered) = model.preview_share_delivered(share_id).cloned() else {
        ui.label(model.t("preview_share.no_preview"));
        return;
    };
    ui.label(
        RichText::new(format!(
            "{}: {} | {} | {}",
            model.t("preview_share.recipient"),
            delivered.recipient,
            delivered.selection_label,
            delivered.destination
        ))
        .strong(),
    );
    ui.label(
        RichText::new(&delivered.summary)
            .small()
            .color(palette.hidden),
    );
    ui.horizontal_wrapped(|ui| {
        if let Some(share) = model
            .preview_share
            .shares
            .iter()
            .find(|share| share.id == share_id)
            && share.state != PreviewShareState::Revoked
            && ui.button(model.t("preview_share.revoke")).clicked()
        {
            *action = Some(Action::Revoke(share_id.to_string()));
        }
        if ui.button(model.t("preview_share.close_preview")).clicked() {
            *action = Some(Action::ClosePreview(share_id.to_string()));
        }
    });
    ui.separator();
    if delivered.content_kind == "code_lines" {
        let text = delivered.text().unwrap_or_default();
        egui::ScrollArea::both()
            .id_salt(("shared_preview_text", share_id))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.label(RichText::new(text).monospace());
            });
    } else if let Ok(image) = image::load_from_memory(&delivered.payload_bytes) {
        let rgba = image.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
        let texture = ctx.load_texture(
            format!("shared-preview-{share_id}"),
            color,
            egui::TextureOptions::NEAREST,
        );
        ui.label(
            RichText::new(format!("{} x {} px", rgba.width(), rgba.height()))
                .small()
                .color(palette.hidden),
        );
        egui::ScrollArea::both()
            .id_salt(("shared_preview_image", share_id))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let desired = texture
                    .size_vec2()
                    .min(ui.available_size().max(egui::vec2(64.0, 64.0)));
                ui.image((texture.id(), desired));
            });
    } else {
        ui.label(model.t("preview_share.preview_unavailable"));
    }
}

fn dispatch_action(model: &mut Model, action: Action) {
    match action {
        Action::SubmitForm => {
            let _ = model.preview_share_submit_form();
        }
        Action::CloseForm => {
            model.preview_share.open = false;
        }
        Action::Refresh => model.preview_share_refresh(),
        Action::Revoke(id) => {
            let _ = model.preview_share_revoke(&id);
        }
        Action::AcceptOffer(id) => {
            let target = model.preview_share.accept_target.to_target();
            let _ = model.preview_share_accept_offer(&id, target);
        }
        Action::AcceptOfferDemo(id) => {
            let _ = model.preview_share_agent_accept_demo(&id);
        }
        Action::ClosePreview(id) => {
            model.preview_share_close_library(&id);
        }
        Action::SetTarget(state) => {
            model.preview_share.accept_target = state;
        }
        Action::SelectTarget(target) => {
            model.preview_share.accept_target = PreviewOpenTargetState::from_target(target);
        }
    }
}

/// Convert from the runtime target for callers/tests that want to select a target by value.
pub fn select_open_target(model: &mut Model, target: PreviewOpenTarget) {
    dispatch_action(model, Action::SelectTarget(target));
}

#[cfg(test)]
mod tests;
