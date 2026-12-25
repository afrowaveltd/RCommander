//! The one header row shared by every full-panel view (chat, workload status, providers, billing and
//! the Model Library).
//!
//! The buttons answer the only questions a full-panel surface raises: how do I get my files back,
//! how do I put this view in the other panel, how do I pull it out into its own window, and (from
//! a window) how do I put it back into a panel. Actions are applied in the model so the panel and
//! window hosts cannot drift apart.

use crate::model::{Model, PanelSurface, Side};
use crate::theme::Palette;
use egui::RichText;

/// Which control in the shared surface header was pressed this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceBarAction {
    pub files: bool,
    pub move_panel: bool,
    pub detach: bool,
    pub restore: bool,
}

impl SurfaceBarAction {
    pub fn any(self) -> bool {
        self.files || self.move_panel || self.detach || self.restore
    }
}

/// Draw the surface title, its subtitle and the matching controls.
///
/// `place` is `Some(side)` inside a panel and `None` in a detached or floating window. In a panel
/// the controls are Files (hide the view), Move (to the other panel) and Detach; in a window the
/// only control is Restore (back to a panel).
pub fn surface_header(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    place: Option<Side>,
    surface: PanelSurface,
) -> SurfaceBarAction {
    let mut action = SurfaceBarAction::default();
    let active = place.is_some_and(|side| model.focus == side);
    let title = model.t(surface.title_key());
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(title).strong().color(if active {
            palette.accent
        } else {
            palette.foreground
        }));
        if let Some(key) = surface.subtitle_key() {
            ui.label(RichText::new(model.t(key)).small().color(palette.hidden));
        }
        match place {
            Some(_) => {
                if ui
                    .button(model.t("surface.action.files"))
                    .on_hover_text(model.t("surface.action.files.hint"))
                    .clicked()
                {
                    action.files = true;
                }
                if ui
                    .button(model.t("surface.action.move"))
                    .on_hover_text(model.t("surface.action.move.hint"))
                    .clicked()
                {
                    action.move_panel = true;
                }
                if ui
                    .button(model.t("surface.action.detach"))
                    .on_hover_text(model.t("surface.action.detach.hint"))
                    .clicked()
                {
                    action.detach = true;
                }
            }
            None => {
                if ui
                    .button(model.t("surface.action.restore"))
                    .on_hover_text(model.t("surface.action.restore.hint"))
                    .clicked()
                {
                    action.restore = true;
                }
            }
        }
    });
    action
}

/// The single Restore control for a host that already draws the surface title itself (the
/// floating chat window's own chrome). Returns true when Restore was pressed.
pub fn restore_button(ui: &mut egui::Ui, model: &Model) -> bool {
    ui.horizontal_wrapped(|ui| {
        ui.button(model.t("surface.action.restore"))
            .on_hover_text(model.t("surface.action.restore.hint"))
            .clicked()
    })
    .inner
}

/// Apply the pressed control to the model. Returns true when the caller should stop drawing the
/// body: the panel now shows something else, or the window is being restored into a panel.
pub fn apply(
    model: &mut Model,
    place: Option<Side>,
    surface: PanelSurface,
    action: SurfaceBarAction,
) -> bool {
    if let Some(side) = place {
        if action.files {
            let _ = model.set_panel_surface(side, None);
            return true;
        }
        if action.move_panel {
            let _ = model.move_panel_surface(side);
            return true;
        }
        if action.detach {
            let _ = model.detach_panel_surface(side);
            return true;
        }
    } else if action.restore {
        let _ = model.restore_panel_surface(surface);
        return true;
    }
    false
}
