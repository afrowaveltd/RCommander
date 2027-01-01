//! Showing the agent chat **inside a panel** instead of in its own window (Phase 16.1).
//!
//! A floating window covers the files it is talking about. A panel can host the conversation and
//! leave the other panel a normal file list, which is the arrangement the plan calls for: the chat
//! on one side, the directory it is discussing on the other.
//!
//! The whole point of putting it in a panel is that the panel keeps its state: the directory, the
//! selection, the tab history and the cursor row are untouched while the chat is shown, so
//! switching back is instant and lands exactly where the user was.

use super::{CommandOutcome, Model, Side};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatPlacement {
    Workspace,
    Panel(Side),
}

impl ChatPlacement {
    pub(crate) fn panel(self) -> Option<Side> {
        match self {
            Self::Workspace => None,
            Self::Panel(side) => Some(side),
        }
    }
}

impl Model {
    pub(crate) fn detach_chat(&mut self, panel: Option<Side>) {
        if self.detached_chat_origin.is_some() {
            return;
        }
        self.detached_chat_origin =
            Some(panel.map_or(ChatPlacement::Workspace, ChatPlacement::Panel));
        self.show_chat_panel = false;
        self.left.chat = false;
        self.right.chat = false;
    }

    pub(crate) fn return_detached_chat(&mut self) {
        match self.detached_chat_origin.take() {
            Some(ChatPlacement::Workspace) => self.show_chat_panel = true,
            Some(ChatPlacement::Panel(side)) => {
                self.set_panel_chat(side, true);
            }
            None => {}
        }
    }

    /// True when this panel is showing the chat instead of a file list.
    pub fn panel_shows_chat(&self, side: Side) -> bool {
        self.panel(side).chat
    }

    /// Show or hide the chat in a panel; the listing stays loaded either way.
    pub fn set_panel_chat(&mut self, side: Side, chat: bool) -> CommandOutcome {
        if chat {
            self.detached_chat_origin = None;
        }
        let panel = match side {
            Side::Left => &mut self.left,
            Side::Right => &mut self.right,
        };
        if panel.chat == chat {
            return CommandOutcome::None;
        }
        panel.chat = chat;
        if chat {
            // One pane cannot be two surfaces. Showing the chat where the workload status was
            // replaces it rather than stacking the two and hiding whichever the user looked at
            // last, which would leave no way back to it.
            panel.workload = false;
            panel.providers = false;
            panel.billing = false;
            panel.library = false;
            panel.workplace = false;
            panel.activity = false;
            panel.activity_process = None;
            panel.shared_preview = false;
            panel.shared_preview_id = None;
            // The conversation is what the user wants to look at, so the pane takes the focus.
            self.focus = side;
            let text = self.t("agent.pane.opened");
            self.report(text);
        } else {
            let text = self.t("agent.pane.closed");
            self.report(text);
        }
        CommandOutcome::Ok
    }

    /// Toggle the chat in a panel.
    pub fn toggle_panel_chat(&mut self, side: Side) -> CommandOutcome {
        let chat = !self.panel_shows_chat(side);
        self.set_panel_chat(side, chat)
    }

    /// Put the chat in the panel that is *not* focused, so the current files stay visible.
    pub fn open_chat_beside_files(&mut self) -> CommandOutcome {
        // Reopening from the chat itself must not hide the remaining file panel.
        if self.panel_shows_chat(self.focus) {
            return CommandOutcome::None;
        }
        // The other panel is the passive one: the user asked to keep looking at these files.
        self.set_panel_chat(self.focus.other(), true)
    }

    /// True when either panel is showing the chat.
    pub fn any_panel_shows_chat(&self) -> bool {
        self.left.chat || self.right.chat
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{CommandOutcome, Model, Side};
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn model(fixture: &std::path::Path) -> Model {
        let dir = std::env::temp_dir().join(format!("rc-chatpane-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(fixture),
            Location::local(&dir),
        );
        model.config_dir_override = Some(dir);
        model
    }

    #[test]
    fn opening_the_chat_beside_the_files_keeps_them_visible() {
        let files = tempfile::tempdir().unwrap();
        std::fs::write(files.path().join("a.txt"), b"a").unwrap();
        let mut model = model(files.path());
        model.focus = Side::Left;
        assert_eq!(model.open_chat_beside_files(), CommandOutcome::Ok);
        assert!(!model.panel_shows_chat(Side::Left), "the files stay");
        assert!(
            model.panel_shows_chat(Side::Right),
            "the chat is beside them"
        );
        assert_eq!(model.focus, Side::Right, "the chat takes the focus");
        assert!(model.any_panel_shows_chat());
    }

    #[test]
    fn opening_chat_beside_files_twice_keeps_one_file_panel() {
        let files = tempfile::tempdir().unwrap();
        let mut model = model(files.path());
        for side in [Side::Left, Side::Right] {
            model.focus = side;
            assert_eq!(model.execute("cm_ChatPane"), CommandOutcome::Ok);
            assert_eq!(model.execute("cm_ChatPane"), CommandOutcome::None);
            assert!(!model.panel_shows_chat(side));
            assert!(model.panel_shows_chat(side.other()));
            assert_eq!(model.execute("cm_ChatFiles"), CommandOutcome::Ok);
        }
    }

    #[test]
    fn switching_back_lands_exactly_where_the_user_was() {
        let files = tempfile::tempdir().unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(files.path().join(name), b"x").unwrap();
        }
        let mut model = model(files.path());
        model.focus = Side::Left;
        // Move the cursor and mark a file, then hide the list behind the chat.
        model.active_mut().set_cursor(1);
        model.active_mut().toggle_current();
        let cursor_before = model.active().cursor();
        let directory_before = model
            .panel(Side::Left)
            .location()
            .as_path()
            .map(|path| path.to_path_buf())
            .expect("a local directory");
        model.set_panel_chat(Side::Left, true);
        assert!(model.panel_shows_chat(Side::Left));
        // The listing is still there underneath, untouched.
        assert_eq!(model.panel(Side::Left).cursor(), cursor_before);
        assert_eq!(
            model
                .panel(Side::Left)
                .entries()
                .iter()
                .filter(|entry| entry.name != "..")
                .count(),
            3
        );
        model.set_panel_chat(Side::Left, false);
        assert!(!model.panel_shows_chat(Side::Left));
        assert_eq!(model.panel(Side::Left).cursor(), cursor_before);
        assert_eq!(
            model
                .panel(Side::Left)
                .location()
                .as_path()
                .map(|path| path.to_path_buf()),
            Some(directory_before)
        );
    }

    #[test]
    fn toggling_is_idempotent_and_reports() {
        let files = tempfile::tempdir().unwrap();
        let mut model = model(files.path());
        assert_eq!(model.toggle_panel_chat(Side::Right), CommandOutcome::Ok);
        assert!(model.panel_shows_chat(Side::Right));
        // Asking for what is already true changes nothing.
        assert_eq!(
            model.set_panel_chat(Side::Right, true),
            CommandOutcome::None
        );
        assert_eq!(model.toggle_panel_chat(Side::Right), CommandOutcome::Ok);
        assert!(!model.panel_shows_chat(Side::Right));
        assert!(model.status.contains("agent.pane"), "{}", model.status);
    }

    #[test]
    fn the_commands_are_wired() {
        let files = tempfile::tempdir().unwrap();
        let mut model = model(files.path());
        model.focus = Side::Left;
        assert_eq!(model.execute("cm_SrcChat"), CommandOutcome::Ok);
        assert!(model.panel_shows_chat(Side::Left));
        assert_eq!(model.execute("cm_TrgChat"), CommandOutcome::Ok);
        assert!(model.panel_shows_chat(Side::Right));
        // Closing gives *both* panels back their file lists in one command.
        assert_eq!(model.execute("cm_ChatFiles"), CommandOutcome::Ok);
        assert!(!model.panel_shows_chat(Side::Left));
        assert!(!model.panel_shows_chat(Side::Right));
        // The pane command always targets the passive panel, so the files stay visible.
        model.focus = Side::Left;
        assert_eq!(model.execute("cm_ChatPane"), CommandOutcome::Ok);
        assert!(!model.panel_shows_chat(Side::Left));
        assert!(model.panel_shows_chat(Side::Right));
    }
}
