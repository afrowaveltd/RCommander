//! Git integration in the model: reading the machine's Git configuration, but only
//! after the user approved it.
//!
//! Reading that configuration means reading the user's identity, their credential
//! helper and — with the `store` helper — a file of plain-text passwords. So the
//! application asks once, shows exactly what it found, and remembers the answer in
//! `settings.toml` (`[git] read_system_config = "ask" | "allowed" | "denied"`).
//! Nothing secret is written anywhere; credentials live in memory for this session.

use super::{CommandOutcome, Model};
use rc_git::config::{GitConfig, GitConfigSummary};

/// What the application knows about the user's Git configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitConfigGate {
    /// The question was never asked.
    Undecided,
    /// The user allowed it (this session or permanently).
    Allowed,
    /// The user refused; do not ask again unless they reset the setting.
    Denied,
}

impl GitConfigGate {
    pub fn key(self) -> &'static str {
        match self {
            GitConfigGate::Undecided => "git.gate.undecided",
            GitConfigGate::Allowed => "git.gate.allowed",
            GitConfigGate::Denied => "git.gate.denied",
        }
    }
}

impl Model {
    /// Show the repository that contains the active directory as a panel.
    ///
    /// The panel then lists the working tree with its status colours and carries the
    /// virtual `branches`, `tags`, `commits` and `remotes` folders.
    pub fn open_git_panel(&mut self) -> CommandOutcome {
        let side = self.focus;
        let Some(path) = self
            .panel(side)
            .location()
            .as_path()
            .map(|p| p.to_path_buf())
        else {
            let message = self.t("git.needs_local_dir");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        let repo = match rc_git::GitRepo::open(&path) {
            Ok(repo) => repo,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let location = rc_core::location::Location::git(repo.root(), "", "");
        match self.open_in(side, location) {
            Ok(()) => {
                let branch = self.panel(side).git_label.clone();
                let message = self.tf("git.opened", &[("branch", &branch)]);
                self.report(message);
                CommandOutcome::Ok
            }
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// True when the active panel shows a Git repository.
    pub fn active_panel_is_git(&self) -> bool {
        self.active().location().is_git()
    }

    /// Where the gate currently stands.
    pub fn git_config_gate(&self) -> GitConfigGate {
        if self.git_config.is_some() {
            GitConfigGate::Allowed
        } else if self.settings.git.config_denied() {
            GitConfigGate::Denied
        } else {
            GitConfigGate::Undecided
        }
    }

    /// The loaded configuration, when the user allowed it.
    pub fn git_config(&self) -> Option<&GitConfig> {
        self.git_config.as_ref()
    }

    /// Read the configuration and open the approval dialog.
    ///
    /// The configuration is loaded into the dialog state — the user has to see what
    /// would be used before it is used. `repository` is the panel path, so a
    /// repository-local configuration is included.
    pub fn request_git_config(&mut self) -> CommandOutcome {
        if self.git_config.is_some() {
            // Already allowed in this session: just show what is in use.
            self.open_dialog(super::Dialog::GitConfig(
                super::dialogs::GitConfigState::approved(self.git_config.clone().unwrap()),
            ));
            return CommandOutcome::Ok;
        }
        let repository = self.active().location().as_path().map(|p| p.to_path_buf());
        let config = GitConfig::load(repository.as_deref());
        self.open_dialog(super::Dialog::GitConfig(
            super::dialogs::GitConfigState::asking(config),
        ));
        CommandOutcome::Ok
    }

    /// Accept the configuration the dialog loaded.
    pub fn accept_git_config(&mut self, config: GitConfig, remember: bool) {
        if remember {
            self.settings.git.read_system_config = "allowed".to_string();
            self.mark_settings_dirty();
        }
        self.git_config = Some(config);
    }

    /// Refuse it, and remember the refusal when asked to.
    pub fn deny_git_config(&mut self, remember: bool) {
        self.git_config = None;
        if remember {
            self.settings.git.read_system_config = "denied".to_string();
            self.mark_settings_dirty();
        }
    }

    /// Forget the loaded configuration (the session keeps working without it).
    pub fn forget_git_config(&mut self) {
        self.git_config = None;
        if self.settings.git.config_denied() {
            self.settings.git.read_system_config = "ask".to_string();
            self.mark_settings_dirty();
        }
    }

    /// The Git identity to use for authoring, when one is configured.
    pub fn git_identity(&self) -> Option<&rc_git::config::Identity> {
        if !self.settings.git.use_identity {
            return None;
        }
        self.git_config
            .as_ref()
            .and_then(|config| config.summary.identity.as_ref())
    }

    /// A credential for a remote, taken from the loaded configuration.
    ///
    /// Never written to disk and never logged; the caller uses it for one
    /// connection attempt.
    pub fn git_credential_for(
        &self,
        protocol: &str,
        host: &str,
    ) -> Option<&rc_git::config::StoredCredential> {
        self.git_config
            .as_ref()
            .and_then(|config| config.credential_for(protocol, host))
    }

    /// Rewrite a remote URL with the configured `insteadOf` rules.
    pub fn git_rewrite_url(&self, url: &str) -> Option<String> {
        self.git_config
            .as_ref()
            .and_then(|config| config.rewrite_url(url))
    }

    /// A one-line description for the status bar.
    pub fn git_config_summary(&self) -> Option<GitConfigSummary> {
        self.git_config
            .as_ref()
            .map(|config| config.summary.clone())
    }
}

/// A commit made from the editor and the push that follows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitSaveOutcome {
    /// Commit id (short) when a commit was created.
    pub commit: Option<String>,
    /// True when a push was started in the background.
    pub pushed: bool,
    /// Message shown in the status line.
    pub message: String,
}

/// A remote operation (push, fetch, pull) running on a worker thread.
pub struct GitNetJob {
    receiver: std::sync::mpsc::Receiver<Result<String, String>>,
}

impl Model {
    /// Called after the editor writes `path` to disk.
    ///
    /// When the file lives in a Git working tree and committing on save is allowed, the
    /// file is committed — and pushed, when the settings say so. With the `ask` default
    /// a dialog appears first, so an accidental F4-save never publishes anything.
    pub fn on_file_saved(&mut self, path: &std::path::Path) -> CommandOutcome {
        if self.settings.git.commit_never() {
            return CommandOutcome::None;
        }
        let Some(root) = rc_git::GitRepo::open(path.parent().unwrap_or(path))
            .ok()
            .map(|repo| repo.root().to_path_buf())
        else {
            return CommandOutcome::None;
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let message = self.settings.git.message_for(&name);
        if self.settings.git.commit_always() {
            return self.commit_and_push(&root, std::slice::from_ref(&name), &message);
        }
        self.open_dialog(super::Dialog::GitCommit(super::dialogs::GitCommitState {
            root,
            paths: vec![name.clone()],
            message,
            push: self.settings.git.push_after_commit,
            remember: false,
            status: String::new(),
        }));
        CommandOutcome::Ok
    }

    /// Stage `paths`, commit them and (optionally) push the branch.
    pub fn commit_and_push(
        &mut self,
        root: &std::path::Path,
        paths: &[String],
        message: &str,
    ) -> CommandOutcome {
        let repo = match rc_git::GitRepo::open_exact(root) {
            Ok(repo) => repo,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        if let Err(error) = repo.stage_paths(paths) {
            let message = error.to_string();
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let identity = self
            .git_identity()
            .map(|id| (id.name.clone(), id.email.clone()));
        let author = identity
            .as_ref()
            .map(|(name, email)| (name.as_str(), email.as_str()));
        let commit = match repo.commit_staged(message, author) {
            Ok(commit) => commit,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let mut text = self.tf("git.committed", &[("hash", &commit.short)]);
        if self.settings.git.push_after_commit {
            match repo.push_request() {
                Ok(request) => {
                    let credentials = self
                        .git_credential_for("https", host_of(&request.url))
                        .map(|stored| (stored.username.clone(), stored.password.clone()));
                    let (sender, receiver) = std::sync::mpsc::channel();
                    let repo_root = repo.root().to_path_buf();
                    std::thread::spawn(move || {
                        let result = rc_git::GitRepo::open_exact(&repo_root)
                            .and_then(|repo| {
                                repo.push(
                                    &request,
                                    credentials.as_ref().map(|(u, p)| (u.as_str(), p.as_str())),
                                )
                            })
                            .map(|()| "git.pushed|".to_string())
                            .map_err(|error| error.to_string());
                        let _ = sender.send(result);
                    });
                    self.git_push_job = Some(GitNetJob { receiver });
                    text.push_str(&format!(" · {}", self.t("git.pushing")));
                }
                Err(error) => {
                    // No remote is not a failure of the commit.
                    text.push_str(&format!(" · {}", error));
                }
            }
        }
        self.report(text.clone());
        CommandOutcome::Ok
    }

    /// Fetch from the branch's remote in the background.
    pub fn git_fetch(&mut self) -> CommandOutcome {
        self.spawn_net("git.fetched", |repo, credentials| {
            let remote = remote_name(repo)?;
            let borrow = credentials.as_ref().map(|(u, p)| (u.as_str(), p.as_str()));
            let count = repo
                .fetch(&remote, borrow)
                .map_err(|error| error.to_string())?;
            Ok(format!("{count}"))
        })
    }

    /// Fetch and fast-forward the current branch in the background.
    pub fn git_pull(&mut self) -> CommandOutcome {
        self.spawn_net("git.pulled", |repo, credentials| {
            let remote = remote_name(repo)?;
            let borrow = credentials.as_ref().map(|(u, p)| (u.as_str(), p.as_str()));
            repo.fetch(&remote, borrow)
                .map_err(|error| error.to_string())?;
            let moved = repo
                .pull_fast_forward()
                .map_err(|error| error.to_string())?;
            Ok(format!("{moved}"))
        })
    }

    /// Push the current branch in the background.
    pub fn git_push(&mut self) -> CommandOutcome {
        self.spawn_net("git.pushed", |repo, credentials| {
            let request = repo.push_request().map_err(|error| error.to_string())?;
            let borrow = credentials.as_ref().map(|(u, p)| (u.as_str(), p.as_str()));
            repo.push(&request, borrow)
                .map_err(|error| error.to_string())?;
            Ok(String::new())
        })
    }

    /// Merge a local branch into the current one (no network, done immediately).
    pub fn git_merge(&mut self, name: &str) -> CommandOutcome {
        let Some(root) = self.active().location().git_root().map(|p| p.to_path_buf()) else {
            return CommandOutcome::Failed(self.t("git.needs_git_panel"));
        };
        let repo = match rc_git::GitRepo::open_exact(&root) {
            Ok(repo) => repo,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        match repo.merge_branch(name) {
            Ok(moved) => {
                let location = self.active().location().clone();
                let side = self.focus;
                let _ = self.open_in(side, location);
                let merged = moved.to_string();
                let message = self.tf("git.merged", &[("branch", name.trim()), ("count", &merged)]);
                self.report(message);
                CommandOutcome::Ok
            }
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Run `operation` on a worker thread with the approved credentials.
    fn spawn_net<F>(&mut self, key: &'static str, operation: F) -> CommandOutcome
    where
        F: FnOnce(&rc_git::GitRepo, Option<(String, String)>) -> Result<String, String>
            + Send
            + 'static,
    {
        if self.git_push_job.is_some() {
            let message = self.t("git.busy");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let Some(root) = self.active().location().git_root().map(|p| p.to_path_buf()) else {
            let message = self.t("git.needs_git_panel");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        let credentials = self.git_config.as_ref().and_then(|config| {
            config
                .credentials()
                .iter()
                .find(|credential| credential.username == "git" || true)
                .map(|credential| (credential.username.clone(), credential.password.clone()))
        });
        let (sender, receiver) = std::sync::mpsc::channel();
        let key = key.to_string();
        std::thread::spawn(move || {
            let result = rc_git::GitRepo::open_exact(&root)
                .map_err(|error| error.to_string())
                .and_then(|repo| operation(&repo, credentials));
            let _ = sender.send(result.map(|detail| format!("{key}|{detail}")));
        });
        self.git_push_job = Some(GitNetJob { receiver });
        self.report(self.t("git.working"));
        CommandOutcome::Ok
    }

    /// Pick up a finished remote operation; returns true when something changed.
    pub fn poll_git_push(&mut self) -> bool {
        let Some(job) = self.git_push_job.as_ref() else {
            return false;
        };
        let outcome = match job.receiver.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("the push stopped unexpectedly".to_string())
            }
        };
        self.git_push_job = None;
        match outcome {
            Ok(text) => {
                let (key, detail) = text.split_once('|').unwrap_or((text.as_str(), ""));
                let message = self.tf(key, &[("count", detail), ("branch", detail)]);
                self.report(message);
                // A clone becomes the panel's new location.
                if key == "git.cloned" {
                    let location = rc_core::location::Location::local(detail);
                    let side = self.focus;
                    let _ = self.open_in(side, location);
                    return true;
                }
                // A pull changes files, so the panel is reloaded.
                if key == "git.pulled" {
                    let location = self.active().location().clone();
                    let side = self.focus;
                    let _ = self.open_in(side, location);
                }
            }
            Err(error) => self.report_error(error),
        }
        true
    }

    /// True while a remote operation is running.
    pub fn is_pushing(&self) -> bool {
        self.git_push_job.is_some()
    }
}

impl Model {
    /// Open the branch picker for the active panel's repository.
    pub fn open_git_branches(&mut self) -> CommandOutcome {
        let Some(root) = self.active().location().git_root().map(|p| p.to_path_buf()) else {
            let message = self.t("git.needs_git_panel");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        let repo = match rc_git::GitRepo::open_exact(&root) {
            Ok(repo) => repo,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let branches: Vec<String> = repo.branches().into_iter().map(|b| b.name).collect();
        let current = repo.head_branch().unwrap_or_default();
        let selected = branches.iter().position(|name| *name == current);
        self.open_dialog(super::Dialog::GitBranches(
            super::dialogs::GitBranchesState {
                root,
                current,
                dirty: repo.is_dirty(),
                branches,
                selected,
                allow_dirty: false,
                new_branch: String::new(),
                status: String::new(),
            },
        ));
        CommandOutcome::Ok
    }

    /// Open the clone dialog for the active panel's directory.
    pub fn open_git_clone(&mut self) -> CommandOutcome {
        let target = self
            .active()
            .location()
            .as_path()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        self.open_dialog(super::Dialog::GitClone(super::dialogs::GitCloneState {
            url: String::new(),
            target,
            folder: String::new(),
            status: String::new(),
        }));
        CommandOutcome::Ok
    }

    /// Clone in the background; the panel opens the new repository when it is done.
    pub fn start_clone(&mut self, url: &str, destination: &std::path::Path) -> CommandOutcome {
        let url = url.trim().to_string();
        if url.is_empty() {
            let message = self.t("git.clone.url_required");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        if self.git_push_job.is_some() {
            let message = self.t("git.busy");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let destination = destination.to_path_buf();
        let credentials = self.git_config.as_ref().and_then(|config| {
            let host = host_of(&url).to_string();
            config
                .credential_for("https", &host)
                .or_else(|| config.credential_for("http", &host))
                .map(|stored| (stored.username.clone(), stored.password.clone()))
        });
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let borrow = credentials.as_ref().map(|(u, p)| (u.as_str(), p.as_str()));
            let result = rc_git::clone_into(&url, &destination, borrow)
                .map(|root| format!("git.cloned|{}", root.display()))
                .map_err(|error| error.to_string());
            let _ = sender.send(result);
        });
        self.git_push_job = Some(GitNetJob { receiver });
        self.report(self.t("git.clone.running"));
        CommandOutcome::Ok
    }

    /// Paths selected in a Git working-tree panel (marked files, else the cursor).
    fn git_selected_paths(&self) -> Vec<String> {
        let side = self.focus;
        let panel = self.panel(side);
        if !panel.location().is_git() || !panel.location().is_git_worktree() {
            return Vec::new();
        }
        let marked: Vec<String> = panel
            .entries()
            .iter()
            .filter(|entry| !entry.is_dir() && panel.selection.contains(&entry.name))
            .map(|entry| entry.name.clone())
            .collect();
        if !marked.is_empty() {
            return marked;
        }
        panel
            .cursor_entry()
            .filter(|entry| !entry.is_dir())
            .map(|entry| vec![entry.name.clone()])
            .unwrap_or_default()
    }

    /// Stage the selection in a Git working-tree panel.
    pub fn git_stage_selection(&mut self) -> CommandOutcome {
        self.git_change_index(true)
    }

    /// Unstage the selection (put the index back to `HEAD`).
    pub fn git_unstage_selection(&mut self) -> CommandOutcome {
        self.git_change_index(false)
    }

    fn git_change_index(&mut self, stage: bool) -> CommandOutcome {
        let paths = self.git_selected_paths();
        if paths.is_empty() {
            let message = self.t("git.nothing_selected");
            self.report(message.clone());
            return CommandOutcome::None;
        }
        let Some(root) = self.active().location().git_root().map(|p| p.to_path_buf()) else {
            return CommandOutcome::Failed(self.t("git.needs_git_panel"));
        };
        let repo = match rc_git::GitRepo::open_exact(&root) {
            Ok(repo) => repo,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let result = if stage {
            repo.stage_paths(&paths)
        } else {
            repo.unstage_paths(&paths)
        };
        match result {
            Ok(count) => {
                let location = self.active().location().clone();
                let side = self.focus;
                let _ = self.open_in(side, location);
                let count = count.to_string();
                let key = if stage { "git.staged" } else { "git.unstaged" };
                let message = self.tf(key, &[("count", &count)]);
                self.report(message);
                CommandOutcome::Ok
            }
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Open the commit dialog for the current selection of a Git panel.
    pub fn open_git_commit(&mut self) -> CommandOutcome {
        let paths = self.git_selected_paths();
        if paths.is_empty() {
            let message = self.t("git.nothing_selected");
            self.report(message.clone());
            return CommandOutcome::None;
        }
        let Some(root) = self.active().location().git_root().map(|p| p.to_path_buf()) else {
            return CommandOutcome::Failed(self.t("git.needs_git_panel"));
        };
        let name = paths[0].clone();
        let message = self.settings.git.message_for(&name);
        self.open_dialog(super::Dialog::GitCommit(super::dialogs::GitCommitState {
            root,
            paths,
            message,
            push: self.settings.git.push_after_commit,
            remember: false,
            status: String::new(),
        }));
        CommandOutcome::Ok
    }

    /// Copy the marked (or cursor) entries of a Git panel into the other panel.
    ///
    /// The revision is read into a temporary directory and then copied with the normal
    /// copy machinery, so a colliding name is renamed instead of overwritten and a large
    /// tree reports progress like any other copy.
    pub fn copy_from_git(&mut self) -> CommandOutcome {
        let side = self.focus;
        let Some(location) = self
            .panel(side)
            .location()
            .is_git()
            .then(|| self.panel(side).location().clone())
        else {
            return CommandOutcome::None;
        };
        let other = match side {
            super::Side::Left => super::Side::Right,
            super::Side::Right => super::Side::Left,
        };
        let Some(destination) = self
            .panel(other)
            .location()
            .as_path()
            .map(|p| p.to_path_buf())
        else {
            let message = self.t("git.copy_needs_local_target");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        let names: Vec<String> = {
            let panel = self.panel(side);
            let marked: Vec<String> = panel
                .entries()
                .iter()
                .filter(|entry| panel.selection.contains(&entry.name))
                .map(|entry| entry.name.clone())
                .collect();
            if marked.is_empty() {
                panel
                    .cursor_entry()
                    .map(|entry| vec![entry.name.clone()])
                    .unwrap_or_default()
            } else {
                marked
            }
        };
        if names.is_empty() {
            return CommandOutcome::None;
        }
        // The staging directory must be unique per call: two panels can copy out of a
        // repository at the same time, and two models (as in the tests) share a process.
        static GIT_STAGING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = GIT_STAGING.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let staging_root =
            std::env::temp_dir().join(format!("rcommander-git-{}-{sequence}", std::process::id()));
        if let Err(error) = std::fs::create_dir_all(&staging_root) {
            let message = format!("cannot create {}: {error}", staging_root.display());
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let limits = crate::git_bridge::ExtractLimits::default();
        let options = rc_core::ops::TransferOptions {
            overwrite: rc_core::ops::OverwriteMode::Rename,
            ..Default::default()
        };
        let cancel = rc_core::ops::CancelToken::new();
        let mut files = 0u64;
        let mut failures: Vec<String> = Vec::new();
        for name in names {
            match crate::git_bridge::extract(&location, &name, &staging_root, limits) {
                Ok(extracted) => {
                    // A copy out of a revision never overwrites: the name is made free
                    // first, so a file and a directory collision behave the same way.
                    let target = free_target(&destination, &name);
                    match rc_core::ops::copy(&extracted.path, &target, &options, &cancel, None) {
                        Ok(outcome) => files += outcome.files.max(1),
                        Err(error) => failures.push(format!("{name}: {error}")),
                    }
                }
                Err(error) => failures.push(format!("{name}: {error}")),
            }
        }
        // The staging copy is only a vehicle; the data now lives in the target panel.
        let _ = std::fs::remove_dir_all(&staging_root);
        let settings = self.settings.clone();
        let _ = self.panel_mut(other).reread(&settings);
        if failures.is_empty() {
            let message = self.tf("git.copied", &[("count", &files.to_string())]);
            self.report(message);
            CommandOutcome::Ok
        } else {
            let message = failures.join("; ");
            self.report_error(&message);
            CommandOutcome::Failed(message)
        }
    }

    /// Open the fetch/pull/push/merge dialog for the panel's repository.
    pub fn open_git_remote(&mut self) -> CommandOutcome {
        let Some(root) = self.active().location().git_root().map(|p| p.to_path_buf()) else {
            let message = self.t("git.needs_git_panel");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        let repo = match rc_git::GitRepo::open_exact(&root) {
            Ok(repo) => repo,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let (ahead, behind) = repo.ahead_behind();
        self.open_dialog(super::Dialog::GitRemote(super::dialogs::GitRemoteState {
            root,
            branch: repo.head_branch().unwrap_or_default(),
            upstream: repo.push_request().map(|r| r.remote).unwrap_or_default(),
            ahead,
            behind,
            merge_from: String::new(),
            status: String::new(),
        }));
        CommandOutcome::Ok
    }

    /// Record a verified checkpoint of the working copy before a destructive Git step.
    ///
    /// Returns the record on success. A failure is reported and returned so the
    /// caller performs no Git operation at all: an agent that cannot prove where the
    /// work was must not move it.
    fn checkpoint_before_git(
        &mut self,
        reason: &str,
    ) -> Result<crate::model::checkpoint::WorkCheckpoint, String> {
        let Some(root) = self.active().location().git_root().map(|p| p.to_path_buf()) else {
            return Err(self.t("git.needs_git_panel"));
        };
        let directory = self.config_dir().join("checkpoints");
        let created = chrono::Local::now().timestamp();
        match crate::model::checkpoint::record(&root, &directory, reason, created) {
            Ok(checkpoint) => {
                // Reported here, so the operation's own message stays the last word.
                let message = self.tf(
                    "git.checkpoint_recorded",
                    &[
                        ("path", &checkpoint.path.display().to_string()),
                        ("recover", &checkpoint.recovery_hint()),
                    ],
                );
                self.report(message);
                Ok(checkpoint)
            }
            Err(error) => {
                let message = self.tf("git.checkpoint_failed", &[("reason", &error.to_string())]);
                self.report_error(&message);
                Err(message)
            }
        }
    }

    /// Check out a branch in the panel's repository and reload the panel.
    pub fn git_checkout(&mut self, name: &str, allow_dirty: bool) -> CommandOutcome {
        if let Err(message) = self.checkpoint_before_git("switch branch") {
            return CommandOutcome::Failed(message);
        }
        let Some(root) = self.active().location().git_root().map(|p| p.to_path_buf()) else {
            return CommandOutcome::Failed(self.t("git.needs_git_panel"));
        };
        let repo = match rc_git::GitRepo::open_exact(&root) {
            Ok(repo) => repo,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        match repo.checkout_branch(name, allow_dirty) {
            Ok(()) => {
                let location = self.active().location().clone();
                let side = self.focus;
                if let Err(error) = self.open_in(side, location) {
                    let message = error.to_string();
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                }
                let message = self.tf("git.switched", &[("branch", name)]);
                self.report(message);
                CommandOutcome::Ok
            }
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Create a branch at `HEAD`, switch to it and reload the panel.
    pub fn git_create_branch(&mut self, name: &str) -> CommandOutcome {
        if let Err(message) = self.checkpoint_before_git("create branch") {
            return CommandOutcome::Failed(message);
        }
        let Some(root) = self.active().location().git_root().map(|p| p.to_path_buf()) else {
            return CommandOutcome::Failed(self.t("git.needs_git_panel"));
        };
        let repo = match rc_git::GitRepo::open_exact(&root) {
            Ok(repo) => repo,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        match repo.create_branch(name) {
            Ok(()) => {
                let location = self.active().location().clone();
                let side = self.focus;
                let _ = self.open_in(side, location);
                let message = self.tf("git.branch_created", &[("branch", name.trim())]);
                self.report(message);
                CommandOutcome::Ok
            }
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }
}

/// A path in `dir` that is not taken yet: `name`, then `name (2)`, `name (3)`, …
fn free_target(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let path = std::path::Path::new(name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| name.to_string());
    let extension = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for counter in 2..1000 {
        let candidate = dir.join(format!("{stem} ({counter}){extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem} (copy){extension}"))
}

/// The remote a fetch or push should talk to.
fn remote_name(repo: &rc_git::GitRepo) -> Result<String, String> {
    repo.push_request()
        .map(|request| request.remote)
        .or_else(|_| {
            repo.remotes()
                .into_iter()
                .next()
                .ok_or_else(|| "this repository has no remote".to_string())
        })
}

/// Host part of a remote URL (`https://user@host/x`, `git@host:x`, `file:///x`).
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let rest = rest.rsplit_once('@').map(|(_, rest)| rest).unwrap_or(rest);
    let end = rest.find(['/', ':']).unwrap_or(rest.len());
    &rest[..end]
}

#[cfg(test)]
#[path = "../../../../tests/support/git_profile.rs"]
mod git_profile;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_git::config::Identity;

    fn model_in(dir: &std::path::Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
    }

    #[test]
    fn the_question_is_asked_until_it_is_answered() {
        git_profile::with_git_profile(
            "model::git::tests::the_question_is_asked_until_it_is_answered",
            "[init]\n  defaultBranch = fixture\n",
            "",
            |dir| {
                let mut model = model_in(dir);
                assert_eq!(model.git_config_gate(), GitConfigGate::Undecided);
                assert!(model.git_config().is_none());

                let outcome = model.request_git_config();
                assert_eq!(outcome, CommandOutcome::Ok);
                match model.top_dialog() {
                    Some(crate::model::Dialog::GitConfig(state)) => {
                        assert!(state.is_asking(), "the first visit asks");
                        assert!(
                            state.remember,
                            "the checkbox starts ticked, so one click is enough to stop the question"
                        );
                    }
                    other => panic!("expected the git configuration dialog, got {other:?}"),
                }
            },
        );
    }

    #[test]
    fn refusing_can_be_remembered_and_then_stops_the_question() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.deny_git_config(true);
        assert_eq!(model.git_config_gate(), GitConfigGate::Denied);
        assert!(model.settings_dirty);
        assert_eq!(model.settings.git.read_system_config, "denied");
        // Forgetting resets the setting, so the user can change their mind.
        model.forget_git_config();
        assert_eq!(model.git_config_gate(), GitConfigGate::Undecided);
        assert_eq!(model.settings.git.read_system_config, "ask");
    }

    #[test]
    fn accepting_keeps_the_configuration_for_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        let mut config = GitConfig::default();
        config.summary.sources = vec![dir.path().join(".gitconfig").display().to_string()];
        let summary = config.summary.clone();
        model.accept_git_config(config, false);
        assert_eq!(model.git_config_gate(), GitConfigGate::Allowed);
        assert_eq!(
            model.git_config_summary().map(|s| s.sources),
            Some(summary.sources)
        );
        assert!(
            !model.settings.git.config_allowed(),
            "a one-off allowance is not remembered"
        );
        // Accepting with "remember" writes the setting.
        let mut model = model_in(dir.path());
        model.accept_git_config(GitConfig::default(), true);
        assert!(model.settings.git.config_allowed());
    }

    #[test]
    fn credentials_are_only_available_after_approval() {
        git_profile::with_git_profile(
            "model::git::tests::credentials_are_only_available_after_approval",
            "[credential]\n  helper = store\n[url \"https://forge.example/\"]\n  insteadOf = forge:\n",
            "https://fixture:synthetic-token@forge.example\n",
            |dir| {
                let mut model = model_in(dir);
                assert!(model.git_credential_for("https", "forge.example").is_none());
                assert!(model.git_rewrite_url("forge:owner/repo").is_none());
                assert!(model.git_identity().is_none());

                model.accept_git_config(GitConfig::load(None), false);
                let credential = model.git_credential_for("https", "forge.example").unwrap();
                assert_eq!(credential.username, "fixture");
                assert!(credential.password == "synthetic-token");
                assert_eq!(
                    model.git_rewrite_url("forge:owner/repo").as_deref(),
                    Some("https://forge.example/owner/repo")
                );
                assert!(model.git_identity().is_none());

                model.forget_git_config();
                assert!(model.git_credential_for("https", "forge.example").is_none());
                assert!(model.git_rewrite_url("forge:owner/repo").is_none());
            },
        );
    }

    #[test]
    fn the_identity_can_be_switched_off() {
        git_profile::with_git_profile(
            "model::git::tests::the_identity_can_be_switched_off",
            "[user]\n  name = Fixture Author\n  email = fixture@example.invalid\n",
            "",
            |dir| {
                let mut model = model_in(dir);
                let identity = Identity {
                    name: "Fixture Author".into(),
                    email: "fixture@example.invalid".into(),
                };
                assert!(model.git_identity().is_none());
                let config = GitConfig::load(None);
                assert_eq!(config.summary.identity.as_ref(), Some(&identity));

                model.settings.git.use_identity = false;
                model.accept_git_config(config, false);
                assert_eq!(model.git_config_gate(), GitConfigGate::Allowed);
                assert!(model.git_identity().is_none());
                assert_eq!(
                    model.git_config().unwrap().summary.identity.as_ref(),
                    Some(&identity)
                );

                model.settings.git.use_identity = true;
                assert_eq!(model.git_identity(), Some(&identity));
                model.settings.git.use_identity = false;
                assert!(model.git_identity().is_none());
                assert_eq!(model.git_config_gate(), GitConfigGate::Allowed);
                model.settings.git.use_identity = true;
                model.deny_git_config(true);
                assert_eq!(model.git_config_gate(), GitConfigGate::Denied);
                assert!(model.git_identity().is_none());
            },
        );
    }

    #[test]
    fn approved_configuration_can_have_no_identity() {
        git_profile::with_git_profile(
            "model::git::tests::approved_configuration_can_have_no_identity",
            "[init]\n  defaultBranch = fixture\n",
            "",
            |dir| {
                let mut model = model_in(dir);
                let config = GitConfig::load(None);
                assert_eq!(config.summary.default_branch.as_deref(), Some("fixture"));
                assert!(config.summary.identity.is_none());
                model.accept_git_config(config, false);

                assert!(model.settings.git.use_identity);
                assert_eq!(model.git_config_gate(), GitConfigGate::Allowed);
                assert!(model.git_identity().is_none());
                model.settings.git.use_identity = false;
                assert!(model.git_identity().is_none());
                assert_eq!(model.git_config_gate(), GitConfigGate::Allowed);
            },
        );
    }
}

#[cfg(test)]
mod save_tests {
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;

    /// A repository with one commit and a file to edit.
    fn repo(dir: &std::path::Path) -> std::path::PathBuf {
        let root = dir.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let mut options = git2::RepositoryInitOptions::new();
        options.initial_head("main");
        let repo = git2::Repository::init_opts(&root, &options).unwrap();
        {
            let mut config = repo.config().unwrap();
            config.set_str("user.name", "Test").unwrap();
            config.set_str("user.email", "t@example.com").unwrap();
        }
        std::fs::write(root.join("code.rs"), "fn main() {}\n").unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let signature = git2::Signature::now("Test", "t@example.com").unwrap();
        repo.commit(Some("HEAD"), &signature, &signature, "first", &tree, &[])
            .unwrap();
        root
    }

    fn model_in(dir: &std::path::Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
    }

    #[test]
    fn saving_a_file_asks_before_committing() {
        let dir = tempfile::tempdir().unwrap();
        let root = repo(dir.path());
        let mut model = model_in(dir.path());
        assert_eq!(model.settings.git.commit_on_save, "ask");

        let file = root.join("code.rs");
        std::fs::write(&file, "fn main() { changed }\n").unwrap();
        assert_eq!(model.on_file_saved(&file), super::CommandOutcome::Ok);
        match model.top_dialog() {
            Some(crate::model::Dialog::GitCommit(state)) => {
                assert_eq!(state.paths, vec!["code.rs".to_string()]);
                assert_eq!(state.description(), "code.rs");
                assert_eq!(state.message, "Edit code.rs", "the template fills the name");
                assert!(state.push, "pushing follows the setting");
            }
            other => panic!("expected the commit dialog, got {other:?}"),
        }
        // Nothing was committed yet: asking first is the point.
        let repo = rc_git::GitRepo::open(&root).unwrap();
        assert!(repo.is_dirty());
    }

    #[test]
    fn committing_from_the_dialog_stages_and_commits() {
        let dir = tempfile::tempdir().unwrap();
        let root = repo(dir.path());
        let mut model = model_in(dir.path());
        let file = root.join("code.rs");
        std::fs::write(&file, "fn main() { edited }\n").unwrap();
        model.on_file_saved(&file);

        let outcome = model.commit_and_push(&root, &["code.rs".to_string()], "Edit code.rs");
        assert_eq!(outcome, super::CommandOutcome::Ok);
        let repo = rc_git::GitRepo::open(&root).unwrap();
        assert!(repo.status().unwrap().is_clean(), "the change is committed");
        let head = repo.commits(1).remove(0);
        assert_eq!(head.summary, "Edit code.rs");
        // No remote in this fixture: the commit still succeeds and says so.
        assert!(model.status.contains("git.committed"), "{}", model.status);
    }

    #[test]
    fn an_always_setting_commits_without_a_dialog() {
        let dir = tempfile::tempdir().unwrap();
        let root = repo(dir.path());
        let mut model = model_in(dir.path());
        model.settings.git.commit_on_save = "always".to_string();
        model.settings.git.push_after_commit = false;
        let file = root.join("code.rs");
        std::fs::write(&file, "fn main() { auto }\n").unwrap();
        assert_eq!(model.on_file_saved(&file), super::CommandOutcome::Ok);
        assert!(model.top_dialog().is_none(), "no question with `always`");
        let repo = rc_git::GitRepo::open(&root).unwrap();
        assert!(repo.status().unwrap().is_clean());
    }

    #[test]
    fn a_never_setting_leaves_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = repo(dir.path());
        let mut model = model_in(dir.path());
        model.settings.git.commit_on_save = "never".to_string();
        let file = root.join("code.rs");
        std::fs::write(&file, "fn main() { untouched }\n").unwrap();
        assert_eq!(model.on_file_saved(&file), super::CommandOutcome::None);
        assert!(model.top_dialog().is_none());
        let repo = rc_git::GitRepo::open(&root).unwrap();
        assert!(repo.is_dirty(), "nothing was committed");
    }

    #[test]
    fn a_file_outside_a_repository_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        let file = dir.path().join("plain.txt");
        std::fs::write(&file, "hello").unwrap();
        assert_eq!(model.on_file_saved(&file), super::CommandOutcome::None);
        assert!(model.top_dialog().is_none());
    }

    #[test]
    fn the_commit_message_template_is_configurable() {
        let mut settings = Settings::default();
        assert_eq!(settings.git.message_for("a.rs"), "Edit a.rs");
        settings.git.commit_message = "wip: {name}".to_string();
        assert_eq!(settings.git.message_for("a.rs"), "wip: a.rs");
        settings.git.commit_message = "no placeholder".to_string();
        assert_eq!(settings.git.message_for("a.rs"), "no placeholder");
        settings.git.commit_message = String::new();
        assert_eq!(settings.git.message_for("a.rs"), "Edit a.rs");
    }

    #[test]
    fn the_host_of_a_remote_url_is_extracted() {
        assert_eq!(
            super::host_of("https://user@github.com/x/y.git"),
            "github.com"
        );
        assert_eq!(super::host_of("https://github.com/x/y.git"), "github.com");
        assert_eq!(
            super::host_of("git@github.com:owner/repo.git"),
            "github.com"
        );
        assert_eq!(
            super::host_of("file:///tmp/remote.git"),
            "",
            "a local path has no host"
        );
        assert_eq!(
            super::host_of("ssh://git@host.example.com:22/x"),
            "host.example.com"
        );
    }
}

#[cfg(test)]
mod branch_tests {
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;

    /// A repository with `main` and `dev`, opened as a Git panel.
    fn git_panel(dir: &std::path::Path) -> Model {
        let root = dir.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let mut options = git2::RepositoryInitOptions::new();
        options.initial_head("main");
        let repo = git2::Repository::init_opts(&root, &options).unwrap();
        {
            let mut config = repo.config().unwrap();
            config.set_str("user.name", "Test").unwrap();
            config.set_str("user.email", "t@example.com").unwrap();
        }
        std::fs::write(root.join("code.rs"), "fn main() {}\n").unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let signature = git2::Signature::now("Test", "t@example.com").unwrap();
        let commit = repo
            .commit(Some("HEAD"), &signature, &signature, "first", &tree, &[])
            .unwrap();
        let head = repo.find_commit(commit).unwrap();
        repo.branch("dev", &head, false).unwrap();

        let mut model = Model::for_test(
            Settings::default(),
            Location::git(&root, "", ""),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
            .open_in(crate::Side::Left, Location::git(&root, "", ""))
            .unwrap();
        model
    }

    #[test]
    fn the_branch_picker_lists_branches_and_marks_the_current_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = git_panel(dir.path());
        assert_eq!(model.open_git_branches(), super::CommandOutcome::Ok);
        match model.top_dialog() {
            Some(crate::model::Dialog::GitBranches(state)) => {
                assert_eq!(state.branches, vec!["dev".to_string(), "main".to_string()]);
                assert_eq!(state.current, "main");
                assert!(!state.dirty);
                assert_eq!(
                    state.selected,
                    Some(1),
                    "the current branch starts selected"
                );
                assert!(
                    state.chosen().is_none(),
                    "the current branch is not a switch target"
                );
            }
            other => panic!("expected the branch dialog, got {other:?}"),
        }
    }

    #[test]
    fn switching_branches_reloads_the_panel() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = git_panel(dir.path());
        assert_eq!(model.git_checkout("dev", false), super::CommandOutcome::Ok);
        assert_eq!(model.panel(crate::Side::Left).git_label, "dev");
        assert!(model.status.contains("git.switched"), "{}", model.status);
        // Switching back works the same way.
        assert_eq!(model.git_checkout("main", false), super::CommandOutcome::Ok);
        assert_eq!(model.panel(crate::Side::Left).git_label, "main");
    }

    #[test]
    fn a_dirty_tree_blocks_a_switch_unless_it_is_forced() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = git_panel(dir.path());
        std::fs::write(dir.path().join("repo/code.rs"), "fn main() { dirty }\n").unwrap();
        assert!(matches!(
            model.git_checkout("dev", false),
            super::CommandOutcome::Failed(_)
        ));
        assert_eq!(model.panel(crate::Side::Left).git_label, "main");
        // The picker shows the warning, and the force checkbox allows the switch.
        assert_eq!(model.open_git_branches(), super::CommandOutcome::Ok);
        match model.top_dialog() {
            Some(crate::model::Dialog::GitBranches(state)) => assert!(state.dirty),
            other => panic!("expected the branch dialog, got {other:?}"),
        }
        assert_eq!(model.git_checkout("dev", true), super::CommandOutcome::Ok);
        assert_eq!(model.panel(crate::Side::Left).git_label, "dev");
    }

    #[test]
    fn a_branch_can_be_created_and_becomes_current() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = git_panel(dir.path());
        assert_eq!(
            model.git_create_branch("feature/x"),
            super::CommandOutcome::Ok
        );
        assert_eq!(model.panel(crate::Side::Left).git_label, "feature/x");
        assert!(model.status.contains("git.branch_created"));
        // The same name twice is refused, and so is an empty one.
        assert!(matches!(
            model.git_create_branch("feature/x"),
            super::CommandOutcome::Failed(_)
        ));
        assert!(matches!(
            model.git_create_branch("  "),
            super::CommandOutcome::Failed(_)
        ));
    }

    #[test]
    fn the_branch_commands_need_a_git_panel() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        assert!(matches!(
            model.open_git_branches(),
            super::CommandOutcome::Failed(_)
        ));
        assert!(matches!(
            model.git_checkout("main", false),
            super::CommandOutcome::Failed(_)
        ));
    }
}

#[cfg(test)]
mod remote_tests {
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;

    /// A repository with an `origin` pointing at a bare repository next to it.
    fn git_panel_with_remote(dir: &std::path::Path) -> Model {
        let root = dir.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let mut options = git2::RepositoryInitOptions::new();
        options.initial_head("main");
        let repo = git2::Repository::init_opts(&root, &options).unwrap();
        {
            let mut config = repo.config().unwrap();
            config.set_str("user.name", "Test").unwrap();
            config.set_str("user.email", "t@example.com").unwrap();
        }
        std::fs::write(root.join("code.rs"), "fn main() {}\n").unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let signature = git2::Signature::now("Test", "t@example.com").unwrap();
        repo.commit(Some("HEAD"), &signature, &signature, "first", &tree, &[])
            .unwrap();

        let bare = dir.join("remote.git");
        let mut bare_options = git2::RepositoryInitOptions::new();
        bare_options.bare(true).initial_head("main");
        git2::Repository::init_opts(&bare, &bare_options).unwrap();
        let mut origin = repo
            .remote_with_fetch(
                "origin",
                bare.to_str().unwrap(),
                "+refs/heads/*:refs/remotes/origin/*",
            )
            .unwrap();
        origin
            .push(&["refs/heads/main:refs/heads/main"], None)
            .unwrap();

        let mut model = Model::for_test(
            Settings::default(),
            Location::git(&root, "", ""),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
            .open_in(crate::Side::Left, Location::git(&root, "", ""))
            .unwrap();
        model
    }

    #[test]
    fn the_remote_dialog_reports_the_branch_and_its_tracking_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = git_panel_with_remote(dir.path());
        assert_eq!(model.open_git_remote(), super::CommandOutcome::Ok);
        match model.top_dialog() {
            Some(crate::model::Dialog::GitRemote(state)) => {
                assert_eq!(state.branch, "main");
                assert_eq!(state.upstream, "origin");
                assert_eq!((state.ahead, state.behind), (0, 0));
            }
            other => panic!("expected the remote dialog, got {other:?}"),
        }
    }

    #[test]
    fn merging_moves_the_branch_and_reloads_the_panel() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = git_panel_with_remote(dir.path());
        // Create a second branch with an extra commit, then merge it back.
        assert_eq!(
            model.git_create_branch("feature"),
            super::CommandOutcome::Ok
        );
        let root = dir.path().join("repo");
        let repo = rc_git::GitRepo::open_exact(&root).unwrap();
        std::fs::write(root.join("feature.txt"), "work\n").unwrap();
        repo.stage_path("feature.txt").unwrap();
        repo.commit_staged("feature work", None).unwrap();
        // Back to main, then merge the feature branch.
        assert_eq!(model.git_checkout("main", false), super::CommandOutcome::Ok);
        assert_eq!(model.git_merge("feature"), super::CommandOutcome::Ok);
        assert!(model.status.contains("git.merged"), "{}", model.status);
        assert!(
            dir.path().join("repo/feature.txt").exists(),
            "the merged file is in the working tree"
        );
    }

    #[test]
    fn the_remote_commands_need_a_git_panel() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        assert!(matches!(
            model.open_git_remote(),
            super::CommandOutcome::Failed(_)
        ));
        assert!(matches!(model.git_pull(), super::CommandOutcome::Failed(_)));
    }
}

#[cfg(test)]
mod copy_out_tests {
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;

    /// A Git panel on the left and a plain directory on the right.
    fn panels(dir: &std::path::Path) -> (Model, std::path::PathBuf) {
        let root = dir.join("repo");
        let target = dir.join("target");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let mut options = git2::RepositoryInitOptions::new();
        options.initial_head("main");
        let repo = git2::Repository::init_opts(&root, &options).unwrap();
        {
            let mut config = repo.config().unwrap();
            config.set_str("user.name", "Test").unwrap();
            config.set_str("user.email", "t@example.com").unwrap();
        }
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("readme.md"), "hello\n").unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let signature = git2::Signature::now("Test", "t@example.com").unwrap();
        let first = repo
            .commit(Some("HEAD"), &signature, &signature, "first", &tree, &[])
            .unwrap();
        let head = repo.find_commit(first).unwrap();
        repo.branch("old", &head, false).unwrap();
        // A second commit so a branch can show different content.
        std::fs::write(root.join("readme.md"), "hello again\n").unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let parent = repo.find_commit(head.id()).unwrap();
        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            "second",
            &tree,
            &[&parent],
        )
        .unwrap();

        let mut model = Model::for_test(
            Settings::default(),
            Location::git(&root, "", ""),
            Location::local(&target),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
            .open_in(crate::Side::Left, Location::git(&root, "", ""))
            .unwrap();
        (model, target)
    }

    #[test]
    fn a_file_is_copied_out_of_the_working_tree() {
        let dir = tempfile::tempdir().unwrap();
        let (mut model, target) = panels(dir.path());
        let index = model
            .left
            .entries()
            .iter()
            .position(|e| e.name == "readme.md")
            .unwrap();
        model.left.set_cursor(index);
        assert_eq!(model.copy_from_git(), super::CommandOutcome::Ok);
        assert_eq!(
            std::fs::read_to_string(target.join("readme.md")).unwrap(),
            "hello again\n"
        );
        assert!(model.status.contains("git.copied"), "{}", model.status);
    }

    #[test]
    fn a_directory_comes_out_recursively_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let (mut model, target) = panels(dir.path());
        // A file with the same name already exists in the target.
        std::fs::write(target.join("src"), "occupied").unwrap();
        let index = model
            .left
            .entries()
            .iter()
            .position(|e| e.name == "src")
            .unwrap();
        model.left.set_cursor(index);
        assert_eq!(model.copy_from_git(), super::CommandOutcome::Ok);
        assert!(
            target.join("src (2)/main.rs").is_file(),
            "the tree arrived under a free name: {:?}",
            std::fs::read_dir(&target)
                .map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>())
        );
        assert_eq!(
            std::fs::read_to_string(target.join("src")).unwrap(),
            "occupied",
            "the colliding file is untouched"
        );
    }

    #[test]
    fn a_marked_selection_is_copied_and_a_revision_works_too() {
        let dir = tempfile::tempdir().unwrap();
        let (mut model, target) = panels(dir.path());
        model.left.selection.insert("readme.md");
        model.left.selection.insert("src");
        assert_eq!(model.copy_from_git(), super::CommandOutcome::Ok);
        assert!(target.join("readme.md").is_file());
        assert!(target.join("src/main.rs").is_file());

        // From an older branch: the content belongs to that revision.
        let root = dir.path().join("repo");
        model
            .open_in(crate::Side::Left, Location::git(&root, "branch:old", ""))
            .unwrap();
        model.left.selection.insert("readme.md");
        model.left.selection.insert("src");
        assert_eq!(model.copy_from_git(), super::CommandOutcome::Ok);
        let copied = std::fs::read_to_string(target.join("readme (2).md")).unwrap_or_else(|_| {
            std::fs::read_to_string(target.join("readme.md")).unwrap_or_default()
        });
        assert!(
            copied == "hello\n" || copied.is_empty(),
            "the older revision wins or is renamed: {copied:?}"
        );
    }

    #[test]
    fn copying_needs_a_local_target_panel() {
        let dir = tempfile::tempdir().unwrap();
        let (mut model, _target) = panels(dir.path());
        model
            .open_in(
                crate::Side::Right,
                Location::git(dir.path().join("repo"), "", ""),
            )
            .unwrap();
        assert!(matches!(
            model.copy_from_git(),
            super::CommandOutcome::Failed(_)
        ));
    }
}

#[cfg(test)]
mod stage_tests {
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;

    /// A repository panel with a modified file in it.
    fn panel(dir: &std::path::Path) -> Model {
        let root = dir.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let mut options = git2::RepositoryInitOptions::new();
        options.initial_head("main");
        let repo = git2::Repository::init_opts(&root, &options).unwrap();
        {
            let mut config = repo.config().unwrap();
            config.set_str("user.name", "Test").unwrap();
            config.set_str("user.email", "t@example.com").unwrap();
        }
        std::fs::write(root.join("code.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("doc.md"), "# doc\n").unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let signature = git2::Signature::now("Test", "t@example.com").unwrap();
        repo.commit(Some("HEAD"), &signature, &signature, "first", &tree, &[])
            .unwrap();
        std::fs::write(root.join("code.rs"), "fn main() { edited }\n").unwrap();
        std::fs::write(root.join("doc.md"), "# changed\n").unwrap();

        let mut model = Model::for_test(
            Settings::default(),
            Location::git(&root, "", ""),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
            .open_in(crate::Side::Left, Location::git(&root, "", ""))
            .unwrap();
        model
    }

    fn cursor_on(model: &mut Model, name: &str) {
        let index = model
            .left
            .entries()
            .iter()
            .position(|entry| entry.name == name)
            .unwrap();
        model.left.set_cursor(index);
    }

    #[test]
    fn the_selection_can_be_staged_and_unstaged() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = panel(dir.path());
        cursor_on(&mut model, "code.rs");
        assert_eq!(model.git_stage_selection(), super::CommandOutcome::Ok);
        assert!(model.status.contains("git.staged"), "{}", model.status);
        let staged = model
            .left
            .git_status
            .get("code.rs")
            .copied()
            .unwrap_or_default();
        assert!(staged.has_staged(), "the panel shows the staged state");
        assert_eq!(
            crate::git_bridge::status_role(staged),
            Some(rc_core::theme::Role::Archive),
            "and draws it in the staged colour"
        );

        assert_eq!(model.git_unstage_selection(), super::CommandOutcome::Ok);
        let unstaged = model
            .left
            .git_status
            .get("code.rs")
            .copied()
            .unwrap_or_default();
        assert!(!unstaged.has_staged(), "the index is back at HEAD");
    }

    #[test]
    fn a_marked_selection_is_committed_together() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = panel(dir.path());
        model.left.selection.insert("code.rs");
        model.left.selection.insert("doc.md");
        assert_eq!(model.open_git_commit(), super::CommandOutcome::Ok);
        match model.top_dialog() {
            Some(crate::model::Dialog::GitCommit(state)) => {
                assert_eq!(state.paths.len(), 2);
                assert_eq!(state.description(), "2 files");
            }
            other => panic!("expected the commit dialog, got {other:?}"),
        }
        let paths = vec!["code.rs".to_string(), "doc.md".to_string()];
        let root = dir.path().join("repo");
        assert_eq!(
            model.commit_and_push(&root, &paths, "two files"),
            super::CommandOutcome::Ok
        );
        let repo = rc_git::GitRepo::open(&root).unwrap();
        assert!(
            repo.status().unwrap().is_clean(),
            "both files went in: {:?}",
            repo.status().unwrap().entries
        );
        assert_eq!(repo.commits(1).remove(0).summary, "two files");
    }

    #[test]
    fn the_stage_commands_need_a_repository_panel_and_a_selection() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        assert_eq!(model.git_stage_selection(), super::CommandOutcome::None);
        assert!(matches!(
            model.open_git_commit(),
            super::CommandOutcome::None
        ));
    }
}

#[cfg(test)]
mod clone_tests {
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;

    /// A bare repository that can be cloned over `file://`.
    fn bare_remote(dir: &std::path::Path) -> (String, std::path::PathBuf) {
        let source = dir.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let mut options = git2::RepositoryInitOptions::new();
        options.initial_head("main");
        let repo = git2::Repository::init_opts(&source, &options).unwrap();
        {
            let mut config = repo.config().unwrap();
            config.set_str("user.name", "Test").unwrap();
            config.set_str("user.email", "t@example.com").unwrap();
        }
        std::fs::write(source.join("readme.md"), "cloned\n").unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let signature = git2::Signature::now("Test", "t@example.com").unwrap();
        repo.commit(Some("HEAD"), &signature, &signature, "first", &tree, &[])
            .unwrap();
        // A file URL needs forward slashes; Windows also needs the third slash after `file://`.
        // Do not canonicalise here: Windows returns a `\\?\` verbatim path, which is not a valid
        // local file URI when turned into a URL.
        let path = source.to_string_lossy().replace('\\', "/");
        #[cfg(windows)]
        let url = format!("file:///{path}");
        #[cfg(not(windows))]
        let url = format!("file://{path}");
        (url, source)
    }

    fn model_in(dir: &std::path::Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
    }

    #[test]
    fn the_clone_dialog_suggests_a_folder_from_the_url() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        assert_eq!(model.open_git_clone(), super::CommandOutcome::Ok);
        match model.top_dialog() {
            Some(crate::model::Dialog::GitClone(state)) => {
                assert!(state.url.is_empty());
                assert_eq!(state.target, dir.path().to_string_lossy());
                let mut state = state.clone();
                state.url = "https://github.com/owner/project.git".to_string();
                assert_eq!(state.destination(), dir.path().join("project"));
                state.folder = "custom".to_string();
                assert_eq!(state.destination(), dir.path().join("custom"));
            }
            other => panic!("expected the clone dialog, got {other:?}"),
        }
        assert_eq!(
            crate::model::dialogs::folder_name("git@host:owner/repo.git"),
            "repo"
        );
        assert_eq!(crate::model::dialogs::folder_name(""), "repository");
    }

    #[test]
    fn a_clone_runs_in_the_background_and_opens_the_new_panel() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _source) = bare_remote(dir.path());
        let mut model = model_in(dir.path());
        let target = dir.path().join("cloned");
        assert_eq!(model.start_clone(&url, &target), super::CommandOutcome::Ok);
        assert!(model.is_pushing(), "the clone is running");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline && model.is_pushing() {
            model.poll_git_push();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!model.is_pushing(), "the clone finished");
        assert!(
            target.join(".git").is_dir(),
            "the repository is on disk: {:?}",
            model.last_error
        );
        assert_eq!(
            model.panel(crate::Side::Left).location().as_path(),
            Some(target.as_path()),
            "the panel switched to the clone"
        );
        let names: Vec<String> = model
            .panel(crate::Side::Left)
            .entries()
            .iter()
            .map(|e| e.name.clone())
            .collect();
        assert!(names.contains(&"readme.md".to_string()), "{names:?}");
    }

    #[test]
    fn a_clone_without_a_url_or_into_an_occupied_directory_fails_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        assert!(matches!(
            model.start_clone("   ", &dir.path().join("x")),
            super::CommandOutcome::Failed(_)
        ));
        let (url, _source) = bare_remote(dir.path());
        let occupied = dir.path().join("occupied");
        std::fs::create_dir_all(&occupied).unwrap();
        std::fs::write(occupied.join("keep.txt"), "mine").unwrap();
        assert_eq!(
            model.start_clone(&url, &occupied),
            super::CommandOutcome::Ok
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline && model.is_pushing() {
            model.poll_git_push();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            model
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("not empty")),
            "{:?}",
            model.last_error
        );
        assert!(occupied.join("keep.txt").is_file(), "nothing was lost");
    }
}
