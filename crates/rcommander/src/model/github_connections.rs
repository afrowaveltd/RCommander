//! Model-side owner-scoped GitHub connection management and live gate sharing.

use crate::model::Model;
use rc_core::config::{GitHubScope, ResearchScope, Settings};
use rc_core::github_connection::normalize_github_scope;
use rc_research::{ConnectionDraft, ConnectionView, GitHubConnectionGate, GitHubConnectionService};
use std::sync::Arc;

pub fn profile_owner() -> String {
    rc_core::github_connection::profile_owner()
}

/// Shared owner-scoped GitHub connection state held by the Model and the research host.
#[derive(Clone, Debug)]
pub struct GitHubConnections {
    owner: String,
    gate: Option<Arc<GitHubConnectionGate>>,
}

impl GitHubConnections {
    pub fn new(owner: String) -> Self {
        Self { owner, gate: None }
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn gate(&self) -> Option<Arc<GitHubConnectionGate>> {
        self.gate.clone()
    }

    fn service(&self) -> GitHubConnectionService {
        GitHubConnectionService::new(&self.owner)
    }

    /// Build the initial live gate from the saved profile without mutating secrets or
    /// broadening a legacy scope. Invalid legacy scopes keep the gate closed.
    pub fn refresh_from_settings(&mut self, settings: &Settings) {
        let Some(scope) = settings
            .agent
            .research
            .as_ref()
            .and_then(|research| research.github.as_ref())
        else {
            self.gate = None;
            return;
        };
        let mut normalized = scope.clone();
        normalize_github_scope(&mut normalized, &self.owner);
        if normalized.owner != self.owner {
            self.gate = None;
            return;
        }
        match GitHubConnectionGate::from_scope(&normalized) {
            Ok(gate) => self.gate = Some(Arc::new(gate)),
            Err(_) => self.gate = None,
        }
    }

    /// Normalize/migrate the saved GitHub scope for this owner and ensure its live gate
    /// exists. Returns the shared gate for the research host.
    pub fn ensure_gate(
        &mut self,
        settings: &mut Settings,
    ) -> Result<Option<Arc<GitHubConnectionGate>>, String> {
        let Some(research) = settings.agent.research.as_mut() else {
            self.gate = None;
            return Ok(None);
        };
        let Some(scope) = research.github.as_mut() else {
            self.gate = None;
            return Ok(None);
        };
        let service = self.service();
        service.adopt(scope)?;
        match &self.gate {
            Some(gate) if gate.owner() == self.owner => {
                gate.sync_scope(scope)?;
            }
            _ => {
                self.gate = Some(Arc::new(GitHubConnectionGate::from_scope(scope)?));
            }
        }
        Ok(self.gate.clone())
    }

    fn scope_mut<'a>(&self, settings: &'a mut Settings) -> Option<&'a mut GitHubScope> {
        settings
            .agent
            .research
            .as_mut()
            .and_then(|research| research.github.as_mut())
    }

    fn scope<'a>(&self, settings: &'a Settings) -> Option<&'a GitHubScope> {
        settings
            .agent
            .research
            .as_ref()
            .and_then(|research| research.github.as_ref())
    }
}

impl Model {
    pub fn github_connection_owner(&self) -> &str {
        self.github_connections.owner()
    }

    pub fn github_connection_gate(&self) -> Option<Arc<GitHubConnectionGate>> {
        self.github_connections.gate()
    }

    /// Ensure the saved scope is migrated/normalized and return its shared gate.
    pub fn github_connection_ensure(
        &mut self,
    ) -> Result<Option<Arc<GitHubConnectionGate>>, String> {
        let gate = self.github_connections.ensure_gate(&mut self.settings)?;
        if gate.is_some() {
            self.mark_settings_dirty();
        }
        Ok(gate)
    }

    /// Inspect the owner's connection without exposing the wallet secret.
    pub fn github_connection_view(&mut self) -> Result<Option<ConnectionView>, String> {
        let gate = self.github_connections.ensure_gate(&mut self.settings)?;
        if gate.is_some() {
            self.mark_settings_dirty();
        }
        let service = GitHubConnectionService::new(self.github_connections.owner());
        let Some(scope) = self.github_connections.scope(&self.settings).cloned() else {
            return Ok(None);
        };
        let view = service.inspect(&scope, Some(&*self.secrets))?;
        Ok(Some(view))
    }

    /// Add or edit the read-only connection and (optionally) store a replacement token in
    /// the wallet. The token is never returned or written into settings.
    pub fn github_connection_save(
        &mut self,
        draft: ConnectionDraft,
        token: Option<&str>,
    ) -> Result<ConnectionView, String> {
        let service = GitHubConnectionService::new(self.github_connections.owner());
        let owner = self.github_connections.owner().to_string();
        let existing = self
            .settings
            .agent
            .research
            .as_mut()
            .and_then(|research| research.github.as_mut());
        let scope = match existing {
            Some(scope) => {
                service.adopt(scope)?;
                service.update(scope, draft)?;
                scope.clone()
            }
            None => {
                let scope = service.create(draft)?;
                let research = self
                    .settings
                    .agent
                    .research
                    .get_or_insert_with(|| ResearchScope {
                        urls: Vec::new(),
                        zone: "public".into(),
                        workspace: None,
                        github: None,
                    });
                research.github = Some(scope.clone());
                scope
            }
        };
        if let Some(account) = scope.token_account.as_deref()
            && let Some(token) = token.map(str::trim).filter(|token| !token.is_empty())
        {
            service.store_token(account, token, &mut *self.secrets)?;
        }
        let _ = owner;
        self.github_connections.ensure_gate(&mut self.settings)?;
        self.mark_settings_dirty();
        service.inspect(&scope, Some(&*self.secrets))
    }

    /// Revoke the connection and fence pending reads immediately.
    pub fn github_connection_revoke(&mut self, now: i64) -> Result<ConnectionView, String> {
        let service = GitHubConnectionService::new(self.github_connections.owner());
        let gate = self.github_connections.ensure_gate(&mut self.settings)?;
        let Some(scope) = self.github_connections.scope_mut(&mut self.settings) else {
            return Err("no GitHub connection is configured".into());
        };
        service.revoke(scope, now)?;
        let scope_copy = scope.clone();
        if let Some(gate) = gate {
            gate.sync_scope(&scope_copy)?;
        } else {
            self.github_connections.gate =
                Some(Arc::new(GitHubConnectionGate::from_scope(&scope_copy)?));
        }
        self.mark_settings_dirty();
        service.inspect(&scope_copy, Some(&*self.secrets))
    }

    /// Reconnect a revoked connection after verifying its wallet secret is present.
    pub fn github_connection_reconnect(&mut self) -> Result<ConnectionView, String> {
        let service = GitHubConnectionService::new(self.github_connections.owner());
        let gate = self.github_connections.ensure_gate(&mut self.settings)?;
        let Some(scope) = self.github_connections.scope_mut(&mut self.settings) else {
            return Err("no GitHub connection is configured".into());
        };
        service.reconnect(scope, Some(&*self.secrets))?;
        let scope_copy = scope.clone();
        if let Some(gate) = gate {
            gate.sync_scope(&scope_copy)?;
        }
        self.mark_settings_dirty();
        service.inspect(&scope_copy, Some(&*self.secrets))
    }

    /// Verify the connection configuration and wallet presence without a network read.
    pub fn github_connection_check(&mut self) -> Result<ConnectionView, String> {
        let view = self
            .github_connection_view()?
            .ok_or_else(|| "no GitHub connection is configured".to_string())?;
        if view.status == rc_research::ConnectionStatus::Revoked {
            return Err("the GitHub connection is revoked".into());
        }
        if view.status == rc_research::ConnectionStatus::MissingToken {
            return Err("the GitHub connection has no token in the wallet".into());
        }
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::{GitHubScope, ResearchScope, Settings};
    use rc_core::github_connection::{GitHubRead, all_github_reads};
    use rc_core::location::Location;
    use rc_core::secrets::{MemoryStore, SecretStore};
    use rc_research::{ConnectionDraft, ConnectionStatus, GitHubConnectionService};

    fn model_with_owner(owner: &str) -> (tempfile::TempDir, Model) {
        let dir = tempfile::tempdir().unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().to_path_buf());
        model.github_connections = GitHubConnections::new(owner.into());
        (dir, model)
    }

    fn draft() -> ConnectionDraft {
        ConnectionDraft {
            label: "Work GitHub".into(),
            api_base: Some("https://github.example/api".into()),
            repositories: vec!["acme/widget".into()],
            reads: vec![GitHubRead::Repository, GitHubRead::Checks],
            token_account: Some("github/work".into()),
        }
    }

    #[test]
    fn add_save_revoke_reconnect_and_restart_preserve_reference_without_exposing_the_token() {
        let (dir, mut model) = model_with_owner("alice");
        assert!(model.github_connection_view().unwrap().is_none());
        let view = model
            .github_connection_save(draft(), Some("ghp_never_in_settings"))
            .unwrap();
        assert_eq!(view.owner, "alice");
        assert_eq!(view.repositories, vec!["acme/widget"]);
        assert_eq!(view.reads, vec![GitHubRead::Repository, GitHubRead::Checks]);
        assert_eq!(view.status, ConnectionStatus::Active);
        assert!(view.token_configured);
        assert!(!format!("{view:?}").contains("ghp_never_in_settings"));

        let saved = model.settings.to_toml().unwrap();
        assert!(!saved.contains("ghp_never_in_settings"));
        assert!(saved.contains("github/work"));
        assert_eq!(
            model
                .settings
                .agent
                .research
                .as_ref()
                .unwrap()
                .github
                .as_ref()
                .unwrap()
                .token_account
                .as_deref(),
            Some("github/work")
        );

        let revision = view.revision;
        let revoked = model.github_connection_revoke(1234).unwrap();
        assert_eq!(revoked.status, ConnectionStatus::Revoked);
        assert!(revoked.revision > revision);
        let gate = model.github_connection_gate().unwrap();
        let repo = rc_research::RepositoryRef::parse("acme/widget").unwrap();
        assert!(gate.check(&repo).is_err());

        let reconnected = model.github_connection_reconnect().unwrap();
        assert_eq!(reconnected.status, ConnectionStatus::Active);
        assert!(reconnected.revision > revoked.revision);
        assert!(gate.check(&repo).is_ok());

        // Restart: load the same settings in a fresh model and wallet. The reference and
        // normalized scope survive; no secret was copied into settings.
        let loaded = Settings::from_toml(&saved).unwrap();
        let mut restarted = Model::for_test(
            loaded,
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        restarted.config_dir_override = Some(dir.path().to_path_buf());
        restarted.github_connections = GitHubConnections::new("alice".into());
        let mut store = MemoryStore::new();
        store.set("github/work", "ghp_never_in_settings").unwrap();
        restarted.secrets = Box::new(store);
        let view = restarted.github_connection_view().unwrap().unwrap();
        assert_eq!(view.owner, "alice");
        assert_eq!(view.token_account.as_deref(), Some("github/work"));
        assert_eq!(view.repositories, vec!["acme/widget"]);
        assert_eq!(view.status, ConnectionStatus::Active);
        assert!(view.token_configured);
    }

    #[test]
    fn legacy_research_github_is_migrated_without_broadening_repositories_or_secret_reference() {
        let (_dir, mut model) = model_with_owner("alice");
        let mut settings = model.settings.clone();
        settings.agent.research = Some(ResearchScope {
            urls: vec![],
            zone: "public".into(),
            workspace: None,
            github: Some(GitHubScope {
                repositories: vec!["acme/legacy".into()],
                api_base: Some("https://github.example/api".into()),
                token_account: Some("github/old-account".into()),
                ..GitHubScope::default()
            }),
        });
        model.settings = settings;
        model.secrets = Box::new(MemoryStore::new());
        model
            .secrets
            .set("github/old-account", "ghp_legacy")
            .unwrap();
        let view = model.github_connection_view().unwrap().unwrap();
        assert_eq!(view.id, "github");
        assert_eq!(view.owner, "alice");
        assert_eq!(view.label, "GitHub");
        assert_eq!(view.repositories, vec!["acme/legacy"]);
        assert_eq!(view.token_account.as_deref(), Some("github/old-account"));
        assert_eq!(view.reads, all_github_reads());
        assert_eq!(view.status, ConnectionStatus::Active);
        let scope = model
            .settings
            .agent
            .research
            .as_ref()
            .unwrap()
            .github
            .as_ref()
            .unwrap();
        assert_eq!(scope.owner, "alice");
        assert_eq!(scope.revision, 1);
        assert_eq!(scope.token_account.as_deref(), Some("github/old-account"));
        assert_eq!(scope.repositories, vec!["acme/legacy"]);
    }

    #[test]
    fn a_different_owner_cannot_inspect_edit_or_revoke_an_alices_connection() {
        let (_dir, mut alice) = model_with_owner("alice");
        alice
            .github_connection_save(draft(), Some("ghp_alice"))
            .unwrap();
        let scope = alice
            .settings
            .agent
            .research
            .as_ref()
            .unwrap()
            .github
            .clone()
            .unwrap();
        let service = GitHubConnectionService::new("bob");
        let mut stolen = scope.clone();
        assert!(service.inspect(&stolen, None).is_err());
        assert!(service.update(&mut stolen, draft()).is_err());
        assert!(service.revoke(&mut stolen, 5).is_err());
        assert_eq!(stolen.owner, "alice");
        assert_eq!(scope.token_account.as_deref(), Some("github/work"));
    }
}
