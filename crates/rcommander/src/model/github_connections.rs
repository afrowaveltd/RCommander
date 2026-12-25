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
        let existing = self
            .settings
            .agent
            .research
            .as_ref()
            .and_then(|research| research.github.clone());
        // Build and validate a candidate first. Nothing in settings or the live gate changes
        // until the wallet write succeeds, so a failed token save cannot widen permissions or
        // advance the revision.
        let (candidate, is_new) = match existing {
            Some(mut scope) => {
                service.adopt(&mut scope)?;
                service.update(&mut scope, draft)?;
                (scope, false)
            }
            None => (service.create(draft)?, true),
        };
        if let Some(account) = candidate.token_account.as_deref().map(str::to_string)
            && let Some(token) = token.map(str::trim).filter(|token| !token.is_empty())
        {
            let previous = self.secrets.get(&account).ok().flatten();
            service.store_token(&account, token, &mut *self.secrets)?;
            if self.secrets_unlocked() {
                if let Err(error) = self.persist_secrets() {
                    // A failed write must not leave the new token visible as stored.
                    match previous.as_deref() {
                        Some(old) => {
                            let _ = self.secrets.set(&account, old);
                        }
                        None => {
                            let _ = self.secrets.delete(&account);
                        }
                    }
                    return Err(error);
                }
            } else {
                self.pending_secrets
                    .retain(|(pending, _)| pending != &account);
                self.pending_secrets.push((account, token.to_string()));
            }
        }
        if is_new {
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
            research.github = Some(candidate.clone());
        } else if let Some(scope) = self
            .settings
            .agent
            .research
            .as_mut()
            .and_then(|research| research.github.as_mut())
        {
            *scope = candidate.clone();
        }
        self.github_connections.ensure_gate(&mut self.settings)?;
        self.mark_settings_dirty();
        service.inspect(&candidate, Some(&*self.secrets))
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
        if view.status == rc_research::ConnectionStatus::NoReads {
            return Err("the GitHub connection has no permitted read operations".into());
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
    fn a_token_saved_to_an_unlocked_wallet_is_persisted_and_restored_after_restart() {
        let (dir, mut model) = model_with_owner("alice");
        model.config_dir_override = Some(dir.path().to_path_buf());
        model.unlock_secrets("github-passphrase").unwrap();
        let view = model
            .github_connection_save(draft(), Some("ghp_persisted"))
            .unwrap();
        assert!(view.token_configured);
        assert_eq!(view.status, ConnectionStatus::Active);
        assert!(
            model.secrets_file().is_file(),
            "saving the token writes the encrypted store"
        );
        // Restart with the same settings and wallet file: the wallet starts locked.
        let settings = model.settings.clone();
        let mut restarted = Model::for_test(
            settings,
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        restarted.config_dir_override = Some(dir.path().to_path_buf());
        restarted.github_connections = GitHubConnections::new("alice".into());
        let locked_view = restarted.github_connection_view().unwrap().unwrap();
        assert!(!locked_view.token_configured);
        assert_eq!(locked_view.status, ConnectionStatus::MissingToken);
        restarted
            .unlock_existing_secrets("github-passphrase")
            .unwrap();
        let view = restarted.github_connection_view().unwrap().unwrap();
        assert!(view.token_configured);
        assert_eq!(view.status, ConnectionStatus::Active);
    }

    #[test]
    fn a_token_saved_while_the_wallet_is_locked_waits_and_is_persisted_on_unlock() {
        let (dir, mut model) = model_with_owner("alice");
        model.config_dir_override = Some(dir.path().to_path_buf());
        let view = model
            .github_connection_save(draft(), Some("ghp_queued"))
            .unwrap();
        assert!(
            view.token_configured,
            "the token is visible for this session"
        );
        assert!(!model.secrets_exist());
        assert!(
            model
                .pending_secrets
                .iter()
                .any(|(slot, _)| slot == "github/work"),
            "the token waits for the wallet"
        );
        model.unlock_secrets("github-passphrase").unwrap();
        assert!(model.pending_secrets.is_empty());
        assert_eq!(
            model.secrets.get("github/work").unwrap().as_deref(),
            Some("ghp_queued")
        );
        assert!(model.secrets_file().is_file());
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

#[cfg(test)]
mod finding_tests {
    use super::*;
    use rc_core::config::{GitHubScope, ResearchScope, Settings};
    use rc_core::github_connection::{GitHubRead, all_github_reads};
    use rc_core::location::Location;
    use rc_core::secrets::{MemoryStore, SecretSource, SecretStore};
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

    fn draft(repositories: &[&str], reads: Vec<GitHubRead>) -> ConnectionDraft {
        ConnectionDraft {
            label: "Work GitHub".into(),
            api_base: Some("https://github.example/api".into()),
            repositories: repositories.iter().map(|s| s.to_string()).collect(),
            reads,
            token_account: Some("github/work".into()),
        }
    }

    #[test]
    fn explicitly_empty_reads_are_rejected_on_create_and_edit_and_survive_restart() {
        let service = GitHubConnectionService::new("alice");
        let empty = draft(&["acme/widget"], Vec::new());
        assert!(service.create(empty.clone()).is_err());
        let mut scope = service
            .create(draft(&["acme/widget"], vec![GitHubRead::Repository]))
            .unwrap();
        let before = scope.clone();
        assert!(service.update(&mut scope, empty).is_err());
        assert_eq!(scope, before);
        assert_eq!(scope.reads, Some(vec![GitHubRead::Repository]));

        // An explicit empty read set already on disk is never expanded; it is a deny-all
        // connection with status NoReads and survives serialization and restart.
        let directory = tempfile::tempdir().unwrap();
        let mut settings = Settings::default();
        settings.agent.research = Some(ResearchScope {
            urls: Vec::new(),
            zone: "public".into(),
            workspace: None,
            github: Some(GitHubScope {
                id: "github".into(),
                owner: "alice".into(),
                label: "GitHub".into(),
                repositories: vec!["acme/widget".into()],
                api_base: Some("https://github.example/api".into()),
                token_account: Some("github/work".into()),
                reads: Some(Vec::new()),
                enabled: true,
                revoked_at: None,
                revision: 3,
            }),
        });
        let saved = settings.to_toml().unwrap();
        assert!(saved.contains("reads = []"), "{saved}");
        let loaded = Settings::from_toml(&saved).unwrap();
        assert_eq!(
            loaded
                .agent
                .research
                .as_ref()
                .unwrap()
                .github
                .as_ref()
                .unwrap()
                .reads,
            Some(Vec::new())
        );
        let mut model = Model::for_test(
            loaded,
            Location::local(directory.path()),
            Location::local(directory.path()),
        );
        model.config_dir_override = Some(directory.path().to_path_buf());
        model.github_connections = GitHubConnections::new("alice".into());
        let mut store = MemoryStore::new();
        store.set("github/work", "ghp_empty_reads").unwrap();
        model.secrets = Box::new(store);
        let view = model.github_connection_view().unwrap().unwrap();
        assert!(view.reads.is_empty());
        assert_eq!(view.status, ConnectionStatus::NoReads);
        assert_eq!(view.revision, 3);
        assert!(model.github_connection_check().is_err());
        let gate = model.github_connection_gate().unwrap();
        let repo = rc_research::RepositoryRef::parse("acme/widget").unwrap();
        for read in all_github_reads() {
            assert!(matches!(
                gate.check_read_version(&repo, read),
                Err(rc_research::GitHubError::ReadNotPermitted { .. })
            ));
        }
        // Saving a new draft that leaves reads empty is still refused.
        assert!(
            model
                .github_connection_save(draft(&["acme/widget"], Vec::new()), Some("ghp_new"),)
                .is_err()
        );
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
                .reads,
            Some(Vec::new())
        );
    }

    struct FailingStore {
        existing_account: String,
        existing_secret: String,
    }

    impl SecretStore for FailingStore {
        fn get(&self, account: &str) -> rc_core::CoreResult<Option<String>> {
            Ok((account == self.existing_account).then(|| self.existing_secret.clone()))
        }
        fn set(&mut self, _account: &str, _secret: &str) -> rc_core::CoreResult<()> {
            Err(rc_core::CoreError::Config(
                "simulated wallet write failure".into(),
            ))
        }
        fn delete(&mut self, _account: &str) -> rc_core::CoreResult<()> {
            Err(rc_core::CoreError::Config(
                "simulated wallet write failure".into(),
            ))
        }
        fn source(&self) -> SecretSource {
            SecretSource::EncryptedFile
        }
        fn accounts(&self) -> Vec<String> {
            vec![self.existing_account.clone()]
        }
    }

    #[test]
    fn a_failed_wallet_write_leaves_settings_and_active_permissions_unchanged() {
        let (_dir, mut model) = model_with_owner("alice");
        let first = model
            .github_connection_save(
                draft(&["acme/old"], vec![GitHubRead::Repository]),
                Some("ghp_old"),
            )
            .unwrap();
        let old_settings = model.settings.to_toml().unwrap();
        let old_gate = model.github_connection_gate().unwrap();
        let old_revision = old_gate.revision();
        let old_repo = rc_research::RepositoryRef::parse("acme/old").unwrap();
        let new_repo = rc_research::RepositoryRef::parse("acme/new").unwrap();
        assert!(
            old_gate
                .check_read_version(&old_repo, GitHubRead::Repository)
                .is_ok()
        );

        model.secrets = Box::new(FailingStore {
            existing_account: "github/work".into(),
            existing_secret: "ghp_old".into(),
        });
        let error = model
            .github_connection_save(
                ConnectionDraft {
                    token_account: Some("github/new".into()),
                    ..draft(
                        &["acme/new"],
                        vec![GitHubRead::Repository, GitHubRead::Checks],
                    )
                },
                Some("ghp_new"),
            )
            .unwrap_err();
        assert!(error.contains("could not store the token"), "{error}");
        assert_eq!(model.settings.to_toml().unwrap(), old_settings);
        let gate = model.github_connection_gate().unwrap();
        assert_eq!(gate.revision(), old_revision);
        assert!(
            gate.check_read_version(&old_repo, GitHubRead::Repository)
                .is_ok()
        );
        assert!(matches!(
            gate.check_read_version(&new_repo, GitHubRead::Repository),
            Err(rc_research::GitHubError::RepositoryNotApproved { .. })
        ));
        let view = model.github_connection_view().unwrap().unwrap();
        assert_eq!(view.revision, first.revision);
        assert_eq!(view.status, ConnectionStatus::Active);
        assert_eq!(view.repositories, vec!["acme/old"]);
        assert_eq!(view.reads, vec![GitHubRead::Repository]);
        assert_eq!(view.token_account.as_deref(), Some("github/work"));
    }

    #[test]
    fn a_failed_wallet_write_for_a_new_connection_creates_no_configuration_or_gate() {
        let (_dir, mut model) = model_with_owner("alice");
        model.secrets = Box::new(FailingStore {
            existing_account: String::new(),
            existing_secret: String::new(),
        });
        let error = model
            .github_connection_save(
                draft(&["acme/new"], vec![GitHubRead::Repository]),
                Some("ghp_new"),
            )
            .unwrap_err();
        assert!(error.contains("could not store the token"), "{error}");
        assert!(model.settings.agent.research.is_none());
        assert!(model.github_connection_gate().is_none());
        assert!(model.github_connection_view().unwrap().is_none());
    }
}
