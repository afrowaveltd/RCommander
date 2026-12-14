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
    scope: Arc<ProjectScope>,
    pin: Pin,
    /// The pin names a model that is not running on this machine.
    remote: bool,
}

impl DeveloperScopeReview {
    pub fn folder(&self) -> &std::path::Path {
        &self.scope.roots()[0]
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
        self.open_dialog(super::Dialog::DeveloperScopeReview(DeveloperScopeReview {
            scope,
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
        let folder = review.folder().to_path_buf();
        if self
            .active_local_directory()
            .and_then(|path| path.canonicalize().ok())
            .as_ref()
            != Some(&folder)
        {
            let message = self.t("dev.scope.folder_changed");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        if self.project_pin_is_remote(&review.pin) != review.remote {
            return self.project_provider_changed();
        }
        let remote_disclosure = review.remote;
        // The dialog is the disclosure review for a remote pin: approving it must not grant a
        // folder to a provider the owner did not see, and it must not leave the turn able to send
        // to a different destination later.
        let project_remote = if review.remote {
            match self.approve_project_remote(&review.pin, &folder) {
                Ok(run) => Some(run),
                Err(message) => {
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                }
            }
        } else {
            None
        };
        let DeveloperScopeReview { scope, pin, .. } = review;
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
        self.report_done(summary, None);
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
}

#[cfg(test)]
mod tests;
