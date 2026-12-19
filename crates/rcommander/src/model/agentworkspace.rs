//! "Process with agent" in the application model (Phase 16.10a).
//!
//! The heavy lifting — copies, hashes, the manifest, discarding — is `rc_core::workspace`. This
//! module connects it to the app: it builds the workspace from the current selection, opens the
//! chat beside it, seeds the conversation with what the agent may look at, and holds the workspace
//! open until the user discards it.
//!
//! The safety story is in the two sentences above the code: **the agent gets copies**, and
//! **the originals are untouched until a reviewed apply** (which is Phase 16.4 and not part of this
//! slice). Everything here is therefore reversible by construction: discarding the workspace is
//! enough.

use super::{CommandOutcome, Model, Side};
use rc_core::workspace::{Skipped, Workspace};

impl Model {
    /// A live selection reference: marks take precedence over the cursor, and a
    /// detached chat uses the focused file panel. Never use a hidden chat listing.
    /// Every file the owner has selected in the visible local panels.
    ///
    /// Deterministic multi-panel rule: the chat panel's own side is skipped, then the
    /// left panel is read before the right, and each panel contributes its marks when
    /// it has any and its cursor row otherwise — the same rule every other file
    /// operation follows. Directories, links and the parent row are not sources. A
    /// panel showing a non-local location, or hidden by the detached layout, simply
    /// contributes nothing: its listing is never guessed at.
    pub fn selected_original_paths(&self, placement: Option<Side>) -> Vec<std::path::PathBuf> {
        let sides = match placement {
            Some(Side::Left) => &[Side::Right][..],
            Some(Side::Right) => &[Side::Left][..],
            None => &[Side::Left, Side::Right][..],
        };
        let mut paths: Vec<std::path::PathBuf> = Vec::new();
        for &side in sides {
            if self.panel_shows_chat(side) {
                continue;
            }
            let panel = self.panel(side);
            if !matches!(panel.location(), rc_core::location::Location::Local(_)) {
                continue;
            }
            for entry in panel.operation_targets() {
                if entry.kind != rc_core::entry::EntryKind::File
                    || entry.kind.is_link()
                    || entry.name == ".."
                    || entry.path.as_os_str().is_empty()
                {
                    continue;
                }
                if !paths.contains(&entry.path) {
                    paths.push(entry.path.clone());
                }
            }
        }
        paths
    }

    pub fn selected_original_path(&self, placement: Option<Side>) -> Option<std::path::PathBuf> {
        let side = placement.map_or_else(
            || {
                if self.panel_shows_chat(self.focus) {
                    self.focus.other()
                } else {
                    self.focus
                }
            },
            Side::other,
        );
        if self.panel_shows_chat(side)
            || !matches!(
                self.panel(side).location(),
                rc_core::location::Location::Local(_)
            )
        {
            return None;
        }
        let entries = self.panel(side).operation_targets();
        let [entry] = entries.as_slice() else {
            return None;
        };
        (entry.kind == rc_core::entry::EntryKind::File).then(|| entry.path.clone())
    }

    /// Open explicit, local-only original analysis without making a workspace.
    pub fn analyze_original(&mut self) -> CommandOutcome {
        if self.chat_is_running() || self.has_workspace() {
            let message = self.t("workspace.busy");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let paths = self.selected_original_paths(None);
        if paths.is_empty() {
            let message = self.t("workspace.read_select");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        // The explicit action is where the selection becomes the conversation's source
        // set: paths are resolved, policy-checked and pinned now, so a later cursor move
        // or a re-mark cannot change what this conversation is analysing. Another
        // explicit Analyze action starts a new set.
        self.exit_original_analysis();
        let now = chrono::Utc::now().timestamp();
        let mut targets = Vec::new();
        let mut refused = Vec::new();
        for path in &paths {
            match rc_core::original_text::TextTarget::capture_with_encoding(
                path,
                &self.policy,
                now,
                &self.chat_session.original_encoding,
            ) {
                Ok(target) => targets.push(target),
                Err(message) => refused.push(format!("{}: {message}", path.display())),
            }
        }
        let captured = targets.len();
        self.chat_session.sources.add(targets);
        for problem in refused {
            let message = self.tf("ai.chat.source_refused", &[("reason", &problem)]);
            self.report_error(&message);
        }
        if captured == 0 {
            let message = self.t("workspace.read_select");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let problems = self.chat_session.sources.problems().len();
        if problems > 0 {
            let message = self.tf(
                "ai.chat.sources_limited",
                &[("count", &problems.to_string())],
            );
            self.report_error(&message);
        }
        self.chat_session.read_original = true;
        if self.chat_session.input.trim().is_empty() {
            self.chat_session.input = self.t("workspace.read_question");
        }
        if captured > 1 {
            let message = self.tf("ai.chat.sources_ready", &[("count", &captured.to_string())]);
            self.chat_session
                .push(super::chat::Speaker::System, message);
        }
        self.open_chat_beside_files();
        CommandOutcome::Ok
    }

    /// The workspace that is currently open, if any.
    pub fn workspace(&self) -> Option<&Workspace> {
        self.agent_workspace.as_ref().map(|state| &state.workspace)
    }

    /// True when a workspace is open, so the menu can offer to close it.
    pub fn has_workspace(&self) -> bool {
        self.agent_workspace.is_some()
    }

    /// What the workspace cannot do, for the transcript and the status line.
    pub fn workspace_skipped(&self) -> &[Skipped] {
        self.agent_workspace
            .as_ref()
            .map(|state| state.skipped.as_slice())
            .unwrap_or(&[])
    }

    /// Open a workspace for the current selection and start the conversation about it.
    ///
    /// The chat goes into the *other* panel, so the files the user was looking at stay visible —
    /// which is the arrangement the whole feature assumes.
    pub fn process_with_agent(&mut self) -> CommandOutcome {
        if self.agent_workspace.is_some() || self.chat_is_running() {
            let message = self.t("workspace.busy");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        // Marks when there are any, otherwise the cursor row — the same rule every other file
        // operation follows.
        let entries: Vec<rc_core::entry::Entry> = self.active().operation_targets().to_vec();
        if entries.is_empty() {
            let message = self.t("workspace.empty");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let label = if entries.len() == 1 {
            entries[0].name.clone()
        } else {
            self.tf("workspace.label", &[("count", &entries.len().to_string())])
        };
        // Each workspace gets its own directory, named after the moment it was made: two runs a
        // minute apart must not share copies.
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%f");
        let directory = self
            .config_dir()
            .join("agent-workspaces")
            .join(format!("{stamp}-{}", std::process::id()));
        let prepared = Workspace::prepare(&directory, label.clone(), &entries);
        let (workspace, skipped) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };

        // The conversation starts with what the agent may see, and with the reminder that it is a
        // copy. A model that does not know that will happily offer to edit the original.
        let summary = workspace.summary();
        let directory_text = workspace.directory.display().to_string();
        let note = self.tf(
            "workspace.note",
            &[("files", &summary), ("directory", &directory_text)],
        );
        if self.has_developer_scope() {
            self.cancel_chat_job();
            self.end_developer_scope("a new workspace conversation started");
        }
        self.chat_session.project_pin = None;
        self.chat_session.lines.clear();
        self.exit_original_analysis();
        self.chat_note(note);
        for skip in &skipped {
            let line = self.tf(
                "workspace.skipped",
                &[
                    ("path", &skip.path.display().to_string()),
                    ("reason", &skip.reason),
                ],
            );
            self.chat_note(line);
        }
        self.chat_session
            .replace_draft(self.t("workspace.question"));
        self.chat_session.workspace_ref = Some(workspace_reference(&workspace));
        self.agent_workspace = Some(super::AgentWorkspaceState {
            workspace,
            skipped,
            side: self.focus.other(),
        });
        // The chat goes beside the files, and the files keep the focus so the user can see what
        // they asked about while reading the question.
        self.set_panel_chat(self.focus.other(), true);
        self.focus = self.focus.other().other();
        let message = self.tf("workspace.opened", &[("files", &summary)]);
        self.report_done(message, None);
        CommandOutcome::Ok
    }

    /// Close the workspace and delete its copies.
    pub fn discard_workspace(&mut self) -> CommandOutcome {
        let Some(state) = self.agent_workspace.take() else {
            return CommandOutcome::None;
        };
        if self.chat_workspace_is_progressive() {
            self.chat_stop();
            self.exit_original_analysis();
        }
        let side = state.side;
        if self.panel_shows_chat(side) {
            self.set_panel_chat(side, false);
        }
        match state.workspace.discard() {
            Ok(()) => {
                self.chat_note(self.t("workspace.discarded").to_string());
                self.report(self.t("workspace.discarded"));
                CommandOutcome::Ok
            }
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Show the workspace in a panel, so the user can look at what the agent sees.
    pub fn open_workspace_directory(&mut self) -> CommandOutcome {
        let Some(workspace) = self.workspace().cloned() else {
            return CommandOutcome::None;
        };
        let location = rc_core::location::Location::local(&workspace.directory);
        let side = self.focus;
        match self.open_in(side, location) {
            Ok(()) => CommandOutcome::Ok,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Which panel hosts the chat of a running workspace.
    pub fn workspace_side(&self) -> Option<Side> {
        self.agent_workspace.as_ref().map(|state| state.side)
    }
}

/// A recovery reference for a prepared workspace.
///
/// The revision covers every file; the list is bounded because a transcript note needs a count, not
/// a second copy of the manifest. Only workspace-relative names, sizes and original fingerprints are
/// kept — never file contents or absolute source paths.
pub(crate) fn workspace_reference(
    workspace: &Workspace,
) -> rc_core::chat_recovery::RecoveredWorkspace {
    use rc_core::chat_recovery::{RecoveredAttachment, RecoveredWorkspace};
    const MAX_FILES: usize = 128;
    RecoveredWorkspace {
        label: workspace.label.clone(),
        revision: workspace.revision(),
        file_count: workspace.files.len(),
        files: workspace
            .files
            .iter()
            .take(MAX_FILES)
            .map(|file| RecoveredAttachment {
                relative: file.relative.clone(),
                bytes: file.size,
                fingerprint: file.original_hash.clone(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{CommandOutcome, Model, Side};
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn model(dir: &std::path::Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
    }

    fn fixture() -> (tempfile::TempDir, tempfile::TempDir) {
        let files = tempfile::tempdir().unwrap();
        std::fs::write(files.path().join("report.txt"), b"the original").unwrap();
        let config = tempfile::tempdir().unwrap();
        (files, config)
    }

    #[test]
    fn processing_with_the_agent_gives_it_a_copy_and_opens_the_chat_beside_the_files() {
        let (files, config) = fixture();
        let mut model = model(config.path());
        model
            .open_in(Side::Left, Location::local(files.path()))
            .unwrap();
        model.focus = Side::Left;
        model.active_mut().cursor_home();
        assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
        // The workspace exists with a copy, and the original is untouched.
        let workspace = model.workspace().cloned().expect("a workspace");
        assert_eq!(workspace.files.len(), 1);
        assert!(workspace.files[0].copy.is_file());
        assert_eq!(
            std::fs::read_to_string(files.path().join("report.txt")).unwrap(),
            "the original"
        );
        // The chat is in the other panel, and it says what the agent may see.
        assert!(model.panel_shows_chat(Side::Right));
        assert!(!model.panel_shows_chat(Side::Left));
        // The transcript opens with a note from the application (the test translator echoes the
        // key, so the structure is what is checked here; the rendered wording is covered by the
        // i18n key test and by the help topic).
        use crate::model::chat::Speaker;
        let first = model.chat_session.lines.first().expect("a note");
        assert_eq!(
            first.speaker,
            Speaker::System,
            "the note is the application's"
        );
        assert!(!first.text.is_empty());
        // The workspace summary names the copy, without any translation in the way.
        assert!(
            model.workspace().unwrap().summary().contains("report.txt"),
            "{}",
            model.workspace().unwrap().summary()
        );
        // And the question is waiting in the input.
        assert!(!model.chat_session.input.trim().is_empty());
    }

    #[test]
    fn discarding_removes_the_copies_and_leaves_the_original() {
        let (files, config) = fixture();
        let mut model = model(config.path());
        model
            .open_in(Side::Left, Location::local(files.path()))
            .unwrap();
        model.focus = Side::Left;
        model.active_mut().cursor_home();
        model.process_with_agent();
        let directory = model.workspace().unwrap().directory.clone();
        assert!(directory.exists());
        assert_eq!(model.discard_workspace(), CommandOutcome::Ok);
        assert!(!directory.exists(), "the copies are gone");
        assert!(
            files.path().join("report.txt").is_file(),
            "the original stays"
        );
        assert!(model.workspace().is_none());
        // The panel that hosted the chat shows files again.
        assert!(!model.panel_shows_chat(Side::Right));
    }

    #[test]
    fn an_empty_selection_is_refused_with_an_explanation() {
        let empty = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        let mut model = model(config.path());
        model
            .open_in(Side::Left, Location::local(empty.path()))
            .unwrap();
        model.focus = Side::Left;
        // An empty folder has nothing under the cursor, so there is nothing to copy.
        match model.process_with_agent() {
            CommandOutcome::Failed(message) => assert!(!message.is_empty()),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert!(model.workspace().is_none());
    }

    #[test]
    fn a_second_workspace_is_refused_while_one_is_open() {
        let (files, config) = fixture();
        let mut model = model(config.path());
        model
            .open_in(Side::Left, Location::local(files.path()))
            .unwrap();
        model.focus = Side::Left;
        model.active_mut().cursor_home();
        model.process_with_agent();
        match model.process_with_agent() {
            CommandOutcome::Failed(_) => {}
            other => panic!("a second workspace must be refused, got {other:?}"),
        }
    }
}
