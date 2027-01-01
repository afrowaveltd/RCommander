//! Full-panel surfaces that replace a file list: chat, workload status, providers, billing and the
//! Model Library.
//!
//! Each surface already had its own commands and its own window, but the panel copies did not agree
//! on how to get back to the files, how to move to the other panel or how to detach. This module is
//! the single headless place that answers "what is in this panel", "swap it to the other side",
//! "open it in its window and give the panel back its files" and "restore the window to a panel", so
//! the shared surface bar in the UI only draws buttons and calls these methods.

use super::{CommandOutcome, Model, Panel, Side};

/// The full-panel views that replace a file list. The order is the order of the panels' commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelSurface {
    Chat,
    Workload,
    Providers,
    Billing,
    Library,
    Workplace,
    Activity,
    SharedPreview,
}

impl PanelSurface {
    pub const ALL: [PanelSurface; 8] = [
        PanelSurface::Chat,
        PanelSurface::Workload,
        PanelSurface::Providers,
        PanelSurface::Billing,
        PanelSurface::Library,
        PanelSurface::Workplace,
        PanelSurface::Activity,
        PanelSurface::SharedPreview,
    ];

    /// Heading and window title of the surface.
    pub fn title_key(self) -> &'static str {
        match self {
            PanelSurface::Chat => "ai.chat.title",
            PanelSurface::Workload => "workload.title",
            PanelSurface::Providers => "providers.title",
            PanelSurface::Billing => "billing.title",
            PanelSurface::Library => "library.title",
            PanelSurface::Workplace => "workplace.title",
            PanelSurface::Activity => "activity.title",
            PanelSurface::SharedPreview => "preview_share.title",
        }
    }

    /// One-line explanation under the heading, where the view has one.
    pub fn subtitle_key(self) -> Option<&'static str> {
        match self {
            PanelSurface::Chat => None,
            PanelSurface::Workload => Some("workload.subtitle"),
            PanelSurface::Providers => Some("providers.subtitle"),
            PanelSurface::Billing => Some("billing.subtitle"),
            PanelSurface::Library => Some("library.subtitle"),
            PanelSurface::Workplace => Some("workplace.subtitle"),
            PanelSurface::Activity => Some("activity.subtitle"),
            PanelSurface::SharedPreview => Some("preview_share.subtitle"),
        }
    }
}

use PanelSurface as Surface;

fn set_surface_flags(panel: &mut Panel, surface: Option<Surface>) {
    panel.chat = surface == Some(Surface::Chat);
    panel.workload = surface == Some(Surface::Workload);
    panel.providers = surface == Some(Surface::Providers);
    panel.billing = surface == Some(Surface::Billing);
    panel.library = surface == Some(Surface::Library);
    panel.workplace = surface == Some(Surface::Workplace);
    panel.activity = surface == Some(Surface::Activity);
    panel.shared_preview = surface == Some(Surface::SharedPreview);
    if surface != Some(Surface::Activity) {
        panel.activity_process = None;
    }
    if surface != Some(Surface::SharedPreview) {
        panel.shared_preview_id = None;
    }
}

impl Model {
    /// Which full-panel surface this panel currently shows, or `None` for its file list.
    pub fn panel_surface(&self, side: Side) -> Option<Surface> {
        let panel = self.panel(side);
        if panel.chat {
            Some(Surface::Chat)
        } else if panel.workload {
            Some(Surface::Workload)
        } else if panel.providers {
            Some(Surface::Providers)
        } else if panel.billing {
            Some(Surface::Billing)
        } else if panel.library {
            Some(Surface::Library)
        } else if panel.workplace {
            Some(Surface::Workplace)
        } else if panel.activity {
            Some(Surface::Activity)
        } else if panel.shared_preview {
            Some(Surface::SharedPreview)
        } else {
            None
        }
    }

    /// Put `surface` in this panel, or `None` to give the panel its file list back.
    ///
    /// Delegates to the existing per-surface setters so their invariants (one surface per panel,
    /// the pane taking focus, the reported status line) stay in one place.
    pub fn set_panel_surface(&mut self, side: Side, surface: Option<Surface>) -> CommandOutcome {
        match surface {
            Some(Surface::Chat) => self.set_panel_chat(side, true),
            Some(Surface::Workload) => self.set_panel_workload(side, true),
            Some(Surface::Providers) => self.set_panel_providers(side, true),
            Some(Surface::Billing) => self.set_panel_billing(side, true),
            Some(Surface::Library) => self.set_panel_library(side, true),
            Some(Surface::Workplace) => self.set_panel_workplace(side, true),
            Some(Surface::Activity) => self.set_panel_activity(side, true),
            Some(Surface::SharedPreview) => {
                let id = self
                    .preview_share
                    .shares
                    .last()
                    .map(|row| row.id.clone())
                    .unwrap_or_else(|| "preview:empty".to_string());
                self.set_panel_shared_preview(side, Some(id));
                CommandOutcome::Ok
            }
            None => match self.panel_surface(side) {
                Some(Surface::Chat) => self.set_panel_chat(side, false),
                Some(Surface::Workload) => self.set_panel_workload(side, false),
                Some(Surface::Providers) => self.set_panel_providers(side, false),
                Some(Surface::Billing) => self.set_panel_billing(side, false),
                Some(Surface::Library) => self.set_panel_library(side, false),
                Some(Surface::Workplace) => self.set_panel_workplace(side, false),
                Some(Surface::Activity) => self.set_panel_activity(side, false),
                Some(Surface::SharedPreview) => {
                    let id = self.panel(side).shared_preview_id.clone();
                    self.set_panel_shared_preview(side, None);
                    let _ = id;
                    CommandOutcome::Ok
                }
                None => CommandOutcome::None,
            },
        }
    }

    /// Move the surface in `side` to the other panel, swapping whatever was there.
    ///
    /// The listing on the source side is untouched (it always lives behind the surface), so after
    /// the move the source panel shows its files again and the destination shows the moved view.
    /// If the other panel showed a different surface, the two are swapped rather than one being
    /// silently closed — no view the owner had open disappears.
    pub fn move_panel_surface(&mut self, side: Side) -> CommandOutcome {
        let Some(surface) = self.panel_surface(side) else {
            return CommandOutcome::None;
        };
        let other = side.other();
        let displaced = self.panel_surface(other);
        let activity_this = self.panel_mut(side).activity_process.clone();
        let activity_other = self.panel_mut(other).activity_process.clone();
        let preview_this = self.panel_mut(side).shared_preview_id.clone();
        let preview_other = self.panel_mut(other).shared_preview_id.clone();
        set_surface_flags(self.panel_mut(side), None);
        set_surface_flags(self.panel_mut(other), Some(surface));
        set_surface_flags(self.panel_mut(side), displaced);
        self.panel_mut(other).activity_process = activity_this;
        self.panel_mut(side).activity_process = activity_other;
        self.panel_mut(other).shared_preview_id = preview_this;
        self.panel_mut(side).shared_preview_id = preview_other;
        if surface == Surface::Chat {
            self.detached_chat_origin = None;
        }
        // The user moved the view; follow it to the panel where it now lives.
        self.focus = other;
        let title = self.t(surface.title_key());
        let text = self.tf("surface.moved", &[("view", &title)]);
        self.report(text);
        CommandOutcome::Ok
    }

    /// Detach the surface in `side` into its own window and give the panel its files back.
    ///
    /// Chat keeps its native detachable viewport (with its origin remembered so restore puts it
    /// back); the other four use the workspace windows they already had.
    pub fn detach_panel_surface(&mut self, side: Side) -> CommandOutcome {
        let Some(surface) = self.panel_surface(side) else {
            return CommandOutcome::None;
        };
        match surface {
            Surface::Chat => self.detach_chat(Some(side)),
            Surface::Workload => {
                self.set_panel_workload(side, false);
                self.show_workload_window = true;
            }
            Surface::Providers => {
                self.set_panel_providers(side, false);
                self.show_providers_window = true;
            }
            Surface::Billing => {
                self.set_panel_billing(side, false);
                self.show_billing_window = true;
            }
            Surface::Library => {
                self.set_panel_library(side, false);
                self.show_library_window = true;
            }
            Surface::Workplace => {
                self.set_panel_workplace(side, false);
                self.show_workplace_window = true;
            }
            Surface::Activity => {
                let process = self.panel(side).activity_process.clone();
                self.set_panel_activity(side, false);
                self.activity_window_process = process;
                self.show_activity_window = true;
            }
            Surface::SharedPreview => {
                let id = self.panel(side).shared_preview_id.clone();
                self.set_panel_shared_preview(side, None);
                self.shared_preview_window_id = id;
                self.show_shared_preview_window = true;
            }
        }
        let title = self.t(surface.title_key());
        let text = self.tf("surface.detached", &[("view", &title)]);
        self.report(text);
        CommandOutcome::Ok
    }

    /// Which panel should receive a restored window: the focused one if it is free, otherwise the
    /// other if that is free, otherwise the focused one (replacing its surface, never leaving the
    /// owner with no file panel by accident — the bar always offers Files).
    fn restore_target(&self) -> Side {
        if self.panel_surface(self.focus).is_none() {
            self.focus
        } else if self.panel_surface(self.focus.other()).is_none() {
            self.focus.other()
        } else {
            self.focus
        }
    }

    /// Restore a detached surface from its window back into a panel, or bring a floating chat
    /// window back into one.
    pub fn restore_panel_surface(&mut self, surface: Surface) -> CommandOutcome {
        match surface {
            Surface::Chat => {
                if self.detached_chat_origin.is_some() {
                    self.return_detached_chat();
                    CommandOutcome::Ok
                } else if self.show_chat_panel {
                    self.show_chat_panel = false;
                    let side = self.restore_target();
                    let outcome = self.set_panel_chat(side, true);
                    if matches!(outcome, CommandOutcome::None) {
                        CommandOutcome::Ok
                    } else {
                        outcome
                    }
                } else {
                    CommandOutcome::None
                }
            }
            Surface::Workload => {
                self.show_workload_window = false;
                let side = self.restore_target();
                let _ = self.set_panel_workload(side, true);
                CommandOutcome::Ok
            }
            Surface::Providers => {
                self.show_providers_window = false;
                let side = self.restore_target();
                let _ = self.set_panel_providers(side, true);
                CommandOutcome::Ok
            }
            Surface::Billing => {
                self.show_billing_window = false;
                let side = self.restore_target();
                let _ = self.set_panel_billing(side, true);
                CommandOutcome::Ok
            }
            Surface::Library => {
                self.show_library_window = false;
                let side = self.restore_target();
                let _ = self.set_panel_library(side, true);
                CommandOutcome::Ok
            }
            Surface::Workplace => {
                self.show_workplace_window = false;
                let side = self.restore_target();
                let _ = self.set_panel_workplace(side, true);
                CommandOutcome::Ok
            }
            Surface::Activity => {
                self.show_activity_window = false;
                let side = self.restore_target();
                let process = self.activity_window_process.take();
                self.panel_mut(side).activity_process = process;
                let _ = self.set_panel_activity(side, true);
                CommandOutcome::Ok
            }
            Surface::SharedPreview => {
                self.show_shared_preview_window = false;
                let side = self.restore_target();
                let id = self
                    .shared_preview_window_id
                    .take()
                    .unwrap_or_else(|| "preview:empty".to_string());
                self.set_panel_shared_preview(side, Some(id));
                CommandOutcome::Ok
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{CommandOutcome, Model, PanelSurface, Side};
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn model() -> (tempfile::TempDir, Model) {
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("files");
        let other = dir.path().join("other");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(&files),
            Location::local(&other),
        );
        model.config_dir_override = Some(dir.path().join("config"));
        (dir, model)
    }

    #[test]
    fn moving_a_surface_swaps_the_two_panels_and_follows_it_with_focus() {
        let (_dir, mut model) = model();
        model.set_panel_workload(Side::Right, true);
        model.set_panel_chat(Side::Left, true);
        assert_eq!(model.panel_surface(Side::Left), Some(PanelSurface::Chat));
        assert_eq!(
            model.panel_surface(Side::Right),
            Some(PanelSurface::Workload)
        );

        assert_eq!(model.move_panel_surface(Side::Left), CommandOutcome::Ok);
        assert_eq!(
            model.panel_surface(Side::Right),
            Some(PanelSurface::Chat),
            "the moved chat is now in the other panel"
        );
        assert_eq!(
            model.panel_surface(Side::Left),
            Some(PanelSurface::Workload),
            "the displaced workload was swapped, not closed"
        );
        assert_eq!(model.focus, Side::Right);

        // Moving into a panel that showed files leaves files behind.
        model.set_panel_surface(Side::Right, None);
        assert_eq!(model.move_panel_surface(Side::Left), CommandOutcome::Ok);
        assert_eq!(
            model.panel_surface(Side::Right),
            Some(PanelSurface::Workload)
        );
        assert_eq!(model.panel_surface(Side::Left), None);
        assert_eq!(model.focus, Side::Right);

        assert_eq!(model.move_panel_surface(Side::Right), CommandOutcome::Ok);
        assert_eq!(
            model.panel_surface(Side::Left),
            Some(PanelSurface::Workload)
        );
        assert_eq!(model.panel_surface(Side::Right), None);

        // With no surface in the source panel the action does nothing.
        assert_eq!(model.move_panel_surface(Side::Right), CommandOutcome::None);
    }

    #[test]
    fn hiding_a_surface_gives_the_panel_back_its_listing_state() {
        let (_dir, mut model) = model();
        let before = model.panel(Side::Left).location().clone();
        for surface in [
            PanelSurface::Chat,
            PanelSurface::Workload,
            PanelSurface::Providers,
            PanelSurface::Billing,
            PanelSurface::Library,
            PanelSurface::Workplace,
            PanelSurface::Activity,
            PanelSurface::SharedPreview,
        ] {
            assert_eq!(
                model.set_panel_surface(Side::Left, Some(surface)),
                CommandOutcome::Ok
            );
            assert_eq!(model.panel_surface(Side::Left), Some(surface));
            assert_eq!(
                model.set_panel_surface(Side::Left, None),
                CommandOutcome::Ok
            );
            assert_eq!(model.panel_surface(Side::Left), None);
            assert_eq!(
                model.panel(Side::Left).location(),
                &before,
                "the listing stayed loaded behind {surface:?}"
            );
        }
        assert_eq!(
            model.set_panel_surface(Side::Left, None),
            CommandOutcome::None
        );
    }

    #[test]
    fn every_window_surface_detaches_with_its_panel_returning_to_files_and_restores() {
        let (_dir, mut model) = model();
        let cases = [
            (PanelSurface::Workload, 0),
            (PanelSurface::Providers, 1),
            (PanelSurface::Billing, 2),
            (PanelSurface::Library, 3),
            (PanelSurface::Workplace, 4),
            (PanelSurface::Activity, 5),
            (PanelSurface::SharedPreview, 6),
        ];
        for (surface, index) in cases {
            model.set_panel_surface(Side::Right, Some(surface));
            assert_eq!(model.detach_panel_surface(Side::Right), CommandOutcome::Ok);
            assert_eq!(
                model.panel_surface(Side::Right),
                None,
                "{surface:?} gives the panel back its files"
            );
            let open = match index {
                0 => model.show_workload_window,
                1 => model.show_providers_window,
                2 => model.show_billing_window,
                3 => model.show_library_window,
                4 => model.show_workplace_window,
                5 => model.show_activity_window,
                _ => model.show_shared_preview_window,
            };
            assert!(open, "{surface:?} window should open");
            assert_eq!(model.restore_panel_surface(surface), CommandOutcome::Ok);
            let open_after = match index {
                0 => model.show_workload_window,
                1 => model.show_providers_window,
                2 => model.show_billing_window,
                3 => model.show_library_window,
                4 => model.show_workplace_window,
                5 => model.show_activity_window,
                _ => model.show_shared_preview_window,
            };
            assert!(!open_after, "{surface:?} window should close on restore");
            assert_eq!(
                model.panel_surface(Side::Right),
                Some(surface),
                "{surface:?} comes back to a panel"
            );
        }
    }

    #[test]
    fn detaching_chat_opens_its_viewport_and_restore_returns_it_to_the_origin_panel() {
        let (_dir, mut model) = model();
        model.set_panel_chat(Side::Left, true);
        assert_eq!(model.detach_panel_surface(Side::Left), CommandOutcome::Ok);
        assert!(!model.any_panel_shows_chat());
        assert!(model.detached_chat_origin.is_some());
        assert_eq!(
            model.restore_panel_surface(PanelSurface::Chat),
            CommandOutcome::Ok
        );
        assert!(model.detached_chat_origin.is_none());
        assert_eq!(model.panel_surface(Side::Left), Some(PanelSurface::Chat));
    }

    #[test]
    fn restoring_a_floating_chat_window_docks_it_into_a_free_panel() {
        let (_dir, mut model) = model();
        model.show_chat_panel = true;
        model.set_panel_workload(Side::Left, true);
        // Left is busy with the workload, so the chat docks on the free right side.
        assert_eq!(model.focus, Side::Left);
        assert_eq!(
            model.restore_panel_surface(PanelSurface::Chat),
            CommandOutcome::Ok
        );
        assert!(!model.show_chat_panel);
        assert_eq!(
            model.panel_surface(Side::Left),
            Some(PanelSurface::Workload)
        );
        assert_eq!(model.panel_surface(Side::Right), Some(PanelSurface::Chat));
    }
}
