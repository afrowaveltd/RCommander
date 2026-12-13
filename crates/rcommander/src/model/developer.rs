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

use super::{CommandOutcome, Model};
use rc_core::developer::ProjectScope;
use rc_core::policy::{Grant, Operation};
use std::sync::Arc;

/// An approved project, and the grant that covers it.
#[derive(Clone, Debug)]
pub struct DeveloperScopeState {
    /// The canonical roots and the task identity the tools confine themselves to.
    pub scope: Arc<ProjectScope>,
    /// The grant id, so revoking is a fact rather than a wish.
    pub grant_id: String,
    /// Where the transaction keeps verified backups for this task.
    pub backups: std::path::PathBuf,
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

    /// Let the assistant work in the folder this panel is showing.
    ///
    /// One action, one grant: the folder named, read and write inside it, this conversation only. The
    /// transcript says plainly what was allowed and what was not, because a scope that a person
    /// cannot read back is a scope they cannot trust.
    pub fn grant_developer_scope(&mut self) -> CommandOutcome {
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
        let scope = match ProjectScope::new(
            format!("task-{}", chrono::Local::now().format("%Y%m%d-%H%M%S")),
            [directory.clone()],
        ) {
            Ok(scope) => Arc::new(scope),
            Err(error) => {
                let message = error.message();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let grant_id = format!("{}:{}", scope.id(), self.policy.grants.len());
        let mut grant = Grant::new(
            grant_id.clone(),
            format!("the assistant may work in {}", directory.display()),
            &[Operation::Read, Operation::Create, Operation::Write],
        );
        for root in scope.roots() {
            grant = grant.root(root.clone());
        }
        self.policy.grant(grant);
        let backups = self.config_dir().join("agent-workspaces").join(format!(
            "dev-{grant_id}",
            grant_id = scope.id().replace(':', "-")
        ));
        self.developer_scope = Some(DeveloperScopeState {
            scope: scope.clone(),
            grant_id,
            backups,
        });
        self.audit().record(
            &format!("agent:{}", scope.id()),
            "grant",
            &directory.display().to_string(),
            "",
            rc_core::audit::Verdict::Approved,
            "the owner gave this task a project scope",
        );
        let summary = self.tf(
            "dev.scope.granted",
            &[("folder", &directory.display().to_string())],
        );
        self.chat_note(summary.clone());
        let limits = self.t("dev.scope.limits");
        self.chat_note(limits);
        // A turn already in flight was built without the tools; the next one has them.
        self.chat_stop();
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
        self.policy.revoke(&state.grant_id);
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
            "",
            rc_core::audit::Verdict::Approved,
            reason,
        );
        true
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
