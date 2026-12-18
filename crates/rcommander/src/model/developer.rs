//! The project a task may work in, and the command that grants it (TR.2).
//!
//! The developer tools ([`rc_runtime::native::DeveloperTools`]) confine every path to a
//! [`rc_core::developer::ProjectScope`], and every call still passes the ordinary policy and broker.
//! This module is where the scope comes from: one explicit owner action names a folder, and the
//! grant that makes it usable is a *task-scoped* grant — inside that folder, read and write, for
//! this conversation only — instead of the any-root session approval the ordinary dialog would
//! leave behind.
//!
//! Nothing here widens what a program may do. Execution, deletion, network and publication are not
//! part of the scope, and a call outside the folder is refused by the scope itself before the
//! policy is even consulted.

use super::chat::Pin;
use super::{CommandOutcome, Model};
use rc_core::developer::ProjectScope;
use rc_core::generation::GenerationBinding;
use rc_core::policy::{Grant, Operation};
use std::sync::Arc;

/// An approved project, and the grant that covers it.
#[derive(Clone, Debug)]
pub struct DeveloperScopeState {
    /// The canonical roots and the task identity the tools confine themselves to.
    pub scope: Arc<ProjectScope>,
    /// Available only to tool rounds for the reviewed provider.
    pub grant: Grant,
    pub binding: GenerationBinding,
    /// Where the transaction keeps verified backups for this task.
    pub backups: std::path::PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeveloperScopeReview {
    /// The approved folder's scope, or `None` when confirming must create it first.
    scope: Option<Arc<ProjectScope>>,
    /// The exact folder shown to the owner, existing or about to be created.
    destination: std::path::PathBuf,
    /// True when this review creates the destination rather than using an existing panel folder.
    create: bool,
    /// True when the destination is already the reviewed target, not the focused panel's folder.
    pinned: bool,
    pin: Pin,
    /// The pin names a model that is not running on this machine.
    remote: bool,
}

impl DeveloperScopeReview {
    pub fn folder(&self) -> &std::path::Path {
        &self.destination
    }

    /// True when the reviewed folder does not exist yet.
    pub fn creates(&self) -> bool {
        self.create
    }

    /// True when approving this review also discloses the folder's work to a remote provider.
    pub fn remote(&self) -> bool {
        self.remote
    }

    pub fn binding(&self) -> &GenerationBinding {
        self.pin.binding()
    }
}

impl Model {
    /// The project the assistant may currently work in, if the owner granted one.
    pub fn developer_scope(&self) -> Option<&DeveloperScopeState> {
        self.developer_scope.as_ref()
    }

    /// True when the menu should offer to revoke instead of to grant.
    pub fn has_developer_scope(&self) -> bool {
        self.developer_scope.is_some()
    }

    /// Ask the owner to review the selected folder and the provider that would receive it.
    pub fn request_developer_scope(&mut self) -> CommandOutcome {
        if self.developer_scope.is_some() {
            let message = self.t("dev.scope.exists");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let Some(directory) = self.active_local_directory() else {
            let message = self.t("dev.scope.local_only");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        let Some(pin) = self.developer_provider_pin() else {
            let message = if self.chat_session.remote_model_selected
                && !self.settings.agent.allow_remote_models
            {
                self.t("dev.scope.remote_disabled")
            } else {
                self.t("dev.scope.select_local")
            };
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        if self
            .chat_session
            .project_pin
            .as_ref()
            .is_some_and(|approved| !approved.same_target(&pin))
        {
            return self.project_provider_changed();
        }
        let scope = match ProjectScope::new(
            format!("task-{}", chrono::Local::now().format("%Y%m%d-%H%M%S-%f")),
            [directory.clone()],
        ) {
            Ok(scope) => Arc::new(scope),
            Err(error) => {
                let message = error.message();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let remote = self.project_pin_is_remote(&pin);
        let folder = scope.roots()[0].clone();
        self.open_dialog(super::Dialog::DeveloperScopeReview(DeveloperScopeReview {
            scope: Some(scope),
            destination: folder,
            create: false,
            pinned: false,
            pin,
            remote,
        }));
        CommandOutcome::Ok
    }

    pub(crate) fn confirm_developer_scope(&mut self) -> CommandOutcome {
        let Some(super::Dialog::DeveloperScopeReview(review)) = self.top_dialog().cloned() else {
            return CommandOutcome::None;
        };
        self.close_top_dialog();
        if self.has_developer_scope()
            || self
                .developer_provider_pin()
                .is_none_or(|pin| !review.pin.same_target(&pin))
            || self
                .chat_session
                .project_pin
                .as_ref()
                .is_some_and(|pin| !review.pin.same_target(pin))
        {
            return self.project_provider_changed();
        }
        let DeveloperScopeReview {
            scope: approved_scope,
            destination,
            create,
            pinned,
            pin,
            remote,
        } = review;
        let folder = destination;
        if !create
            && !pinned
            && self
                .active_local_directory()
                .and_then(|path| path.canonicalize().ok())
                .as_ref()
                != Some(&folder)
        {
            let message = self.t("dev.scope.folder_changed");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        if self.project_pin_is_remote(&pin) != remote {
            return self.project_provider_changed();
        }
        let checked = if create {
            self.create_workspace_folder(&folder)
        } else if pinned {
            self.verify_workspace_folder(&folder)
        } else {
            Ok(folder)
        };
        let folder = match checked {
            Ok(folder) => folder,
            Err(message) => {
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let scope = if create {
            let task = format!("task-{}", chrono::Local::now().format("%Y%m%d-%H%M%S-%f"));
            match ProjectScope::new(task, [folder.clone()]) {
                Ok(scope) if scope.roots().first() == Some(&folder) => Arc::new(scope),
                Ok(_) => {
                    let message = self.t("dev.scope.folder_changed");
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                }
                Err(error) => {
                    let message = error.message();
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                }
            }
        } else {
            approved_scope.expect("an existing-folder review carries its scope")
        };
        let remote_disclosure = remote;
        // The dialog is the disclosure review for a remote pin: approving it must not grant a
        // folder to a provider the owner did not see, and it must not leave the turn able to send
        // to a different destination later.
        let project_remote = if remote {
            match self.approve_project_remote(&pin, &folder) {
                Ok(run) => Some(run),
                Err(message) => {
                    if create {
                        // The owner declined the disclosure, so the folder created for it must not
                        // remain as an unapproved side effect.
                        let _ = std::fs::remove_dir(&folder);
                    }
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                }
            }
        } else {
            None
        };
        let binding = pin.binding().clone();
        let mut grant = Grant::new(
            scope.id(),
            format!(
                "{} at {} may work in {}",
                binding.name(),
                binding.endpoint(),
                folder.display()
            ),
            &[Operation::Read, Operation::Create, Operation::Write],
        );
        for root in scope.roots() {
            grant = grant.root(root.clone());
        }
        let backups = self.config_dir().join("agent-workspaces").join(format!(
            "dev-{grant_id}",
            grant_id = scope.id().replace(':', "-")
        ));
        self.developer_scope = Some(DeveloperScopeState {
            scope: scope.clone(),
            grant,
            binding: binding.clone(),
            backups,
        });
        self.chat_stop();
        if let Some(old) = self.chat_session.project_remote.take() {
            old.access.revoke();
        }
        self.chat_session.project_remote = project_remote;
        self.chat_session.project_pin = Some(pin);
        self.chat_session
            .privacy
            .note(super::privacy::PrivateEvidence::ProjectFolder);
        self.audit().record(
            &format!("agent:{}", scope.id()),
            "grant",
            &folder.display().to_string(),
            binding.endpoint(),
            rc_core::audit::Verdict::Approved,
            &format!(
                "the owner gave this project scope to {} ({}, connection {}){}",
                binding.name(),
                binding.provider(),
                binding.connection().unwrap_or("direct"),
                if remote_disclosure {
                    ", with a reviewed remote-folder disclosure"
                } else {
                    ""
                }
            ),
        );
        let summary = self.tf(
            "dev.scope.granted",
            &[("folder", &folder.display().to_string())],
        );
        self.chat_note(summary.clone());
        let limits = self.t("dev.scope.limits");
        self.chat_note(limits);
        self.chat_session.workspace_offer = None;
        let continue_after = create && std::mem::take(&mut self.chat_session.workspace_continue);
        self.report_done(summary, None);
        if continue_after {
            // The agent asked for this folder during a turn: continue that request once, now that
            // its tools exist. The original question is already in the transcript.
            return self.chat_send_workspace_continuation();
        }
        CommandOutcome::Ok
    }

    /// Take the project back.
    pub fn revoke_developer_scope(&mut self) -> CommandOutcome {
        if !self.has_developer_scope() {
            let message = self.t("dev.scope.none");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        self.chat_stop();
        self.end_developer_scope("the owner revoked this task's project scope");
        let message = self.t("dev.scope.revoked");
        self.chat_note(message.clone());
        self.report_done(message, None);
        CommandOutcome::Ok
    }

    /// Withdraw the scope after invalidating the old chat rounds.
    pub(super) fn end_developer_scope(&mut self, reason: &str) -> bool {
        let Some(state) = self.developer_scope.take() else {
            return false;
        };
        if let Some(run) = self.chat_session.project_remote.take() {
            run.access.revoke();
        }
        self.audit().record(
            &format!("agent:{}", state.scope.id()),
            "grant",
            state
                .scope
                .roots()
                .first()
                .map(|root| root.display().to_string())
                .unwrap_or_default()
                .as_str(),
            state.binding.endpoint(),
            rc_core::audit::Verdict::Approved,
            reason,
        );
        true
    }

    pub(super) fn project_provider_changed(&mut self) -> CommandOutcome {
        let message = self.t("dev.scope.provider_changed");
        self.report_error(&message);
        CommandOutcome::Failed(message)
    }

    /// The local directory the focused panel shows, which is what "this folder" means.
    fn active_local_directory(&self) -> Option<std::path::PathBuf> {
        match self.active().location() {
            rc_core::location::Location::Local(path) => Some(path.to_path_buf()),
            _ => None,
        }
    }

    /// The workspace the agent proposed, while the owner has not answered.
    pub fn chat_workspace_offer(&self) -> Option<&super::chat::WorkspaceOffer> {
        self.chat_session.workspace_offer.as_ref()
    }

    /// Review the proposed folder through the ordinary project dialog.
    ///
    /// The dialog is where the exact path, the provider and a remote disclosure are shown; this
    /// method only checks that the offer is still fresh and that the current pin can own a project.
    pub fn chat_review_workspace_offer(&mut self) -> CommandOutcome {
        let Some(offer) = self.chat_session.workspace_offer.clone() else {
            return CommandOutcome::None;
        };
        if offer.path.parent() != Some(offer.parent.as_path())
            || offer.path.file_name().and_then(|name| name.to_str()) != Some(offer.name.as_str())
        {
            let message = self.t("workspace.offer.error.parent");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        if self.has_developer_scope() {
            let message = self.t("dev.scope.exists");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let Some(pin) = self.developer_provider_pin() else {
            let message = if self.chat_session.remote_model_selected
                && !self.settings.agent.allow_remote_models
            {
                self.t("dev.scope.remote_disabled")
            } else {
                self.t("dev.scope.select_local")
            };
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        if self
            .chat_session
            .project_pin
            .as_ref()
            .is_some_and(|approved| !approved.same_target(&pin))
        {
            return self.project_provider_changed();
        }
        let remote = self.project_pin_is_remote(&pin);
        if offer.exists {
            let metadata = match std::fs::symlink_metadata(&offer.path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    let message = self.workspace_create_error(&offer.path, &error);
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                }
            };
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                let message = self.tf(
                    "workspace.offer.error.not_folder",
                    &[("folder", &offer.path.display().to_string())],
                );
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
            let task = format!("task-{}", chrono::Local::now().format("%Y%m%d-%H%M%S-%f"));
            let scope = match ProjectScope::new(task, [offer.path.clone()]) {
                Ok(scope) => Arc::new(scope),
                Err(error) => {
                    let message = error.message();
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                }
            };
            let folder = scope.roots()[0].clone();
            self.open_dialog(super::Dialog::DeveloperScopeReview(DeveloperScopeReview {
                scope: Some(scope),
                destination: folder,
                create: false,
                pinned: true,
                pin,
                remote,
            }));
            return CommandOutcome::Ok;
        }
        self.open_dialog(super::Dialog::DeveloperScopeReview(DeveloperScopeReview {
            scope: None,
            destination: offer.path,
            create: true,
            pinned: true,
            pin,
            remote,
        }));
        CommandOutcome::Ok
    }

    /// The owner said no to the proposed workspace. Nothing was created.
    pub fn chat_decline_workspace_offer(&mut self) {
        if self.chat_session.workspace_offer.take().is_some() {
            self.chat_session.workspace_continue = false;
            let message = self.t("workspace.offer.declined");
            self.chat_note(message);
        }
    }

    /// Create the reviewed folder without replacing anything.
    ///
    /// The parent is canonicalized first, the child is created non-recursively, and the result is
    /// canonicalized and checked to still be a direct child. A private root that does not exist yet
    /// may be created only when it is exactly `~/rc`; an arbitrary missing parent is refused.
    fn create_workspace_folder(
        &self,
        destination: &std::path::Path,
    ) -> Result<std::path::PathBuf, String> {
        let name = destination
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .ok_or_else(|| self.t("workspace.offer.error.parent"))?;
        if std::fs::symlink_metadata(destination).is_ok() {
            return Err(self.tf(
                "workspace.offer.error.exists",
                &[("folder", &destination.display().to_string())],
            ));
        }
        let parent = destination
            .parent()
            .ok_or_else(|| self.t("workspace.offer.error.parent"))?;
        let canonical_parent = if parent.exists() {
            let metadata = std::fs::symlink_metadata(parent)
                .map_err(|error| self.workspace_create_error(parent, &error))?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(self.tf(
                    "workspace.offer.error.parent",
                    &[("folder", &destination.display().to_string())],
                ));
            }
            parent
                .canonicalize()
                .map_err(|error| self.workspace_create_error(parent, &error))?
        } else {
            let home =
                rc_core::drive::home_dir().ok_or_else(|| self.t("workspace.offer.error.parent"))?;
            let private = home.join("rc");
            if parent != private {
                return Err(self.tf(
                    "workspace.offer.error.parent",
                    &[("folder", &destination.display().to_string())],
                ));
            }
            let metadata = std::fs::symlink_metadata(&home)
                .map_err(|error| self.workspace_create_error(&home, &error))?;
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(self.t("workspace.offer.error.parent"));
            }
            std::fs::create_dir(&private)
                .map_err(|error| self.workspace_create_error(&private, &error))?;
            private
                .canonicalize()
                .map_err(|error| self.workspace_create_error(&private, &error))?
        };
        let path = canonical_parent.join(name);
        if std::fs::symlink_metadata(&path).is_ok() {
            return Err(self.tf(
                "workspace.offer.error.exists",
                &[("folder", &path.display().to_string())],
            ));
        }
        if let Err(error) = std::fs::create_dir(&path) {
            return Err(self.workspace_create_error(&path, &error));
        }
        self.verify_workspace_folder(&path)
    }

    /// The expected path already has a canonical parent. If it changed, the resolved
    /// directory may belong to somebody else. Never clean up an unverified path.
    fn verify_workspace_folder(
        &self,
        expected: &std::path::Path,
    ) -> Result<std::path::PathBuf, String> {
        let metadata = std::fs::symlink_metadata(expected)
            .map_err(|error| self.workspace_create_error(expected, &error))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(self.t("dev.scope.folder_changed"));
        }
        let canonical = expected
            .canonicalize()
            .map_err(|error| self.workspace_create_error(expected, &error))?;
        if canonical != expected {
            return Err(self.t("workspace.offer.error.escape"));
        }
        Ok(canonical)
    }

    fn workspace_create_error(&self, folder: &std::path::Path, error: &std::io::Error) -> String {
        self.tf(
            "workspace.offer.error.create",
            &[
                ("folder", &folder.display().to_string()),
                ("reason", &error.to_string()),
            ],
        )
    }
}

#[cfg(test)]
mod tests;
