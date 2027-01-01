//! Model half of the native Workplace surface (Milestone 2E.2 section 9).
//!
//! Holds only presentation state (selection, filters and bounded cached snapshots) and calls the
//! read-only runtime services. It never creates jobs, grants permissions, approves proposals or
//! executes recovered work.

use super::{CommandOutcome, Model, Side};

impl Model {
    /// True when this panel is showing the Workplace instead of a file list.
    pub fn panel_shows_workplace(&self, side: Side) -> bool {
        self.panel(side).workplace
    }

    /// True when either panel is showing the Workplace.
    pub fn any_panel_shows_workplace(&self) -> bool {
        self.left.workplace || self.right.workplace
    }

    /// Show or hide the Workplace in a panel; the listing stays loaded either way.
    pub fn set_panel_workplace(&mut self, side: Side, show: bool) -> CommandOutcome {
        if self.panel_shows_workplace(side) == show {
            return CommandOutcome::None;
        }
        {
            let panel = match side {
                Side::Left => &mut self.left,
                Side::Right => &mut self.right,
            };
            panel.workplace = show;
            if show {
                panel.chat = false;
                panel.workload = false;
                panel.providers = false;
                panel.billing = false;
                panel.library = false;
                panel.activity = false;
                panel.activity_process = None;
                panel.shared_preview = false;
                panel.shared_preview_id = None;
            }
        }
        if show {
            self.focus = side;
            self.refresh_workplace();
        }
        let key = if show {
            "workplace.pane.opened"
        } else {
            "workplace.pane.closed"
        };
        let text = self.t(key);
        self.report(text);
        CommandOutcome::Ok
    }

    /// Put the Workplace in the panel that is not focused, so the files stay visible.
    pub fn open_workplace_beside_files(&mut self) -> CommandOutcome {
        if self.panel_shows_workplace(self.focus) {
            return CommandOutcome::None;
        }
        self.set_panel_workplace(self.focus.other(), true)
    }

    /// Open the Workplace in its own window.
    pub fn open_workplace_window(&mut self) -> CommandOutcome {
        if self.show_workplace_window {
            return CommandOutcome::None;
        }
        self.show_workplace_window = true;
        self.refresh_workplace();
        let text = self.t("workplace.window.opened");
        self.report(text);
        CommandOutcome::Ok
    }
}
