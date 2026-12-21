//! Headless management and live grant state for an owner-scoped GitHub connection.
//!
//! The connection metadata and wallet reference live in `rc_core::config::GitHubScope`.
//! Secrets stay in the wallet and the UI only sees `token_configured`. A live gate holds
//! the current grant revision so a pending request can be stopped before it starts or
//! have its answer withheld if the connection is revoked, edited or replaced mid-flight.

use super::GitHubError;
use super::reference::RepositoryRef;
use rc_core::config::GitHubScope;
use rc_core::github_connection::{GitHubRead, all_github_reads, normalize_github_scope};
use rc_core::secrets::SecretStore;
use std::sync::{Arc, RwLock};

/// A validated draft for adding or editing a read-only GitHub connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectionDraft {
    pub label: String,
    pub api_base: Option<String>,
    pub repositories: Vec<String>,
    pub reads: Vec<GitHubRead>,
    pub token_account: Option<String>,
}

/// What the settings view and headless callers may see; never includes a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionView {
    pub id: String,
    pub owner: String,
    pub label: String,
    pub api_base: String,
    pub repositories: Vec<String>,
    pub reads: Vec<GitHubRead>,
    pub token_account: Option<String>,
    pub token_configured: bool,
    pub enabled: bool,
    pub revoked_at: Option<i64>,
    pub revision: u64,
    pub status: ConnectionStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionStatus {
    Active,
    Disabled,
    Revoked,
    MissingToken,
    NoReads,
}

impl ConnectionStatus {
    pub fn key(self) -> &'static str {
        match self {
            Self::Active => "connections.github.status.active",
            Self::Disabled => "connections.github.status.disabled",
            Self::Revoked => "connections.github.status.revoked",
            Self::MissingToken => "connections.github.status.missing_token",
            Self::NoReads => "connections.github.status.no_reads",
        }
    }
}

/// The headless connection management service for one owner profile.
#[derive(Clone, Debug)]
pub struct GitHubConnectionService {
    owner: String,
}

impl GitHubConnectionService {
    pub fn new(owner: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
        }
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    fn check_owner(&self, scope: &GitHubScope) -> Result<(), String> {
        if scope.owner.trim().is_empty() {
            return Err("the connection has no owner".into());
        }
        if scope.owner != self.owner {
            return Err("this connection belongs to another owner".into());
        }
        Ok(())
    }

    fn validate(&self, scope: &GitHubScope) -> Result<(), String> {
        self.validate_with_reads(scope, false)
    }

    fn validate_with_reads(&self, scope: &GitHubScope, allow_empty: bool) -> Result<(), String> {
        if scope.id.trim().is_empty() {
            return Err("a connection id is required".into());
        }
        if scope.label.trim().is_empty() {
            return Err("a connection label is required".into());
        }
        if scope.repositories.is_empty() {
            return Err("approve at least one GitHub repository as owner/name".into());
        }
        for repository in &scope.repositories {
            RepositoryRef::parse(repository).map_err(|error| error.to_string())?;
        }
        let reads = scope.reads.as_deref().unwrap_or(&[]);
        if !allow_empty && reads.is_empty() {
            return Err("a connection must allow at least one read operation".into());
        }
        if reads.iter().any(|read| !all_github_reads().contains(read)) {
            return Err("the connection contains an unknown read operation".into());
        }
        if let Some(account) = scope.token_account.as_deref()
            && (account.trim().is_empty() || account.len() > 256)
        {
            return Err("the token account reference is not usable".into());
        }
        if let Some(base) = scope.api_base.as_deref() {
            super::GitHubResearch::check_api_base(base).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// Normalize a loaded scope (filling legacy defaults) and verify it belongs to this owner.
    pub fn adopt(&self, scope: &mut GitHubScope) -> Result<(), String> {
        normalize_github_scope(scope, &self.owner);
        self.check_owner(scope)?;
        self.validate_with_reads(scope, true)
    }

    /// Create a new scoped connection for this owner. The token reference is kept as a
    /// reference; callers store the secret separately in the wallet.
    pub fn create(&self, draft: ConnectionDraft) -> Result<GitHubScope, String> {
        let mut scope = GitHubScope {
            id: "github".into(),
            owner: self.owner.clone(),
            label: if draft.label.trim().is_empty() {
                "GitHub".into()
            } else {
                draft.label.trim().to_string()
            },
            repositories: draft
                .repositories
                .iter()
                .map(|repository| repository.trim().to_string())
                .filter(|repository| !repository.is_empty())
                .collect(),
            api_base: draft
                .api_base
                .map(|base| base.trim().to_string())
                .filter(|base| !base.is_empty()),
            token_account: draft
                .token_account
                .map(|account| account.trim().to_string())
                .filter(|account| !account.is_empty()),
            reads: Some(draft.reads),
            enabled: true,
            revoked_at: None,
            revision: 1,
        };
        normalize_github_scope(&mut scope, &self.owner);
        self.validate(&scope)?;
        Ok(scope)
    }

    /// Edit an existing owned connection and bump its grant revision.
    pub fn update(&self, scope: &mut GitHubScope, draft: ConnectionDraft) -> Result<(), String> {
        normalize_github_scope(scope, &self.owner);
        self.check_owner(scope)?;
        let mut next = scope.clone();
        next.label = if draft.label.trim().is_empty() {
            "GitHub".into()
        } else {
            draft.label.trim().to_string()
        };
        next.repositories = draft
            .repositories
            .iter()
            .map(|repository| repository.trim().to_string())
            .filter(|repository| !repository.is_empty())
            .collect();
        next.api_base = draft
            .api_base
            .map(|base| base.trim().to_string())
            .filter(|base| !base.is_empty());
        next.token_account = draft
            .token_account
            .map(|account| account.trim().to_string())
            .filter(|account| !account.is_empty());
        next.reads = Some(draft.reads);
        if let Some(reads) = &mut next.reads {
            reads.sort();
            reads.dedup();
        }
        next.revision = scope.revision.saturating_add(1);
        self.validate(&next)?;
        *scope = next;
        Ok(())
    }

    /// Revoke a connection immediately; its revision change fences pending requests.
    pub fn revoke(&self, scope: &mut GitHubScope, now: i64) -> Result<u64, String> {
        normalize_github_scope(scope, &self.owner);
        self.check_owner(scope)?;
        if scope.revoked_at.is_none() || scope.enabled {
            scope.enabled = false;
            scope.revoked_at = Some(now);
            scope.revision = scope.revision.saturating_add(1);
        }
        Ok(scope.revision)
    }

    /// Reconnect a revoked connection after the owner confirms its wallet secret is present.
    pub fn reconnect(
        &self,
        scope: &mut GitHubScope,
        secrets: Option<&dyn SecretStore>,
    ) -> Result<u64, String> {
        normalize_github_scope(scope, &self.owner);
        self.check_owner(scope)?;
        if let Some(account) = scope.token_account.as_deref() {
            let store =
                secrets.ok_or_else(|| "the credential wallet is unavailable".to_string())?;
            let present = store
                .get(account)
                .map_err(|_| "the credential wallet could not be read".to_string())?
                .is_some_and(|secret| !secret.trim().is_empty());
            if !present {
                return Err("store a token for the connection before reconnecting".into());
            }
        }
        scope.enabled = true;
        scope.revoked_at = None;
        scope.revision = scope.revision.saturating_add(1);
        Ok(scope.revision)
    }

    /// Store a token in the wallet under the connection's reference. The value is never
    /// returned, logged or written into the settings.
    pub fn store_token(
        &self,
        account: &str,
        token: &str,
        secrets: &mut dyn SecretStore,
    ) -> Result<(), String> {
        let account = account.trim();
        if account.is_empty() || account.len() > 256 {
            return Err("the token account reference is not usable".into());
        }
        let token = token.trim();
        if token.is_empty() || token.len() > 1024 {
            return Err("the token is empty or too long".into());
        }
        secrets
            .set(account, token)
            .map_err(|_| "the credential wallet could not store the token".to_string())
    }

    /// Describe the connection without exposing its token.
    pub fn inspect(
        &self,
        scope: &GitHubScope,
        secrets: Option<&dyn SecretStore>,
    ) -> Result<ConnectionView, String> {
        let mut normalized = scope.clone();
        normalize_github_scope(&mut normalized, &self.owner);
        self.check_owner(&normalized)?;
        let reads = normalized.reads.clone().unwrap_or_default();
        let token_configured = normalized.token_account.as_deref().is_some_and(|account| {
            secrets
                .and_then(|store| store.get(account).ok().flatten())
                .is_some_and(|secret| !secret.trim().is_empty())
        });
        let status = if normalized.revoked_at.is_some() {
            ConnectionStatus::Revoked
        } else if !normalized.enabled {
            ConnectionStatus::Disabled
        } else if normalized.token_account.is_some() && !token_configured {
            ConnectionStatus::MissingToken
        } else if reads.is_empty() {
            ConnectionStatus::NoReads
        } else {
            ConnectionStatus::Active
        };
        Ok(ConnectionView {
            id: normalized.id,
            owner: normalized.owner,
            label: normalized.label,
            api_base: normalized
                .api_base
                .unwrap_or_else(|| super::PUBLIC_API_BASE.to_string()),
            repositories: normalized.repositories,
            reads,
            token_account: normalized.token_account,
            token_configured,
            enabled: normalized.enabled,
            revoked_at: normalized.revoked_at,
            revision: normalized.revision,
            status,
        })
    }
}

/// Live connection grant shared by the research host and a pending GitHub request.
#[derive(Clone, Debug)]
pub struct GitHubConnectionGate {
    state: Arc<RwLock<GateState>>,
}

#[derive(Clone, Debug)]
struct GateState {
    id: String,
    owner: String,
    revision: u64,
    enabled: bool,
    revoked_at: Option<i64>,
    repositories: Vec<RepositoryRef>,
    reads: Vec<GitHubRead>,
    api_base: Option<String>,
    token_account: Option<String>,
}

impl GitHubConnectionGate {
    pub fn from_scope(scope: &GitHubScope) -> Result<Self, String> {
        let mut normalized = scope.clone();
        normalize_github_scope(&mut normalized, &scope.owner);
        let gate = Self {
            state: Arc::new(RwLock::new(GateState {
                id: String::new(),
                owner: String::new(),
                revision: 0,
                enabled: false,
                revoked_at: Some(0),
                repositories: Vec::new(),
                reads: Vec::new(),
                api_base: None,
                token_account: None,
            })),
        };
        gate.sync_scope(&normalized)?;
        Ok(gate)
    }

    pub fn sync_scope(&self, scope: &GitHubScope) -> Result<(), String> {
        let mut normalized = scope.clone();
        normalize_github_scope(&mut normalized, &scope.owner);
        let mut repositories = Vec::new();
        for repository in &normalized.repositories {
            repositories.push(RepositoryRef::parse(repository).map_err(|error| error.to_string())?);
        }
        let mut state = self
            .state
            .write()
            .map_err(|_| "the GitHub connection state is unavailable".to_string())?;
        *state = GateState {
            id: normalized.id,
            owner: normalized.owner,
            revision: normalized.revision,
            enabled: normalized.enabled,
            revoked_at: normalized.revoked_at,
            repositories,
            reads: normalized.reads.unwrap_or_default(),
            api_base: normalized.api_base,
            token_account: normalized.token_account,
        };
        Ok(())
    }

    pub fn revision(&self) -> u64 {
        self.state.read().map(|state| state.revision).unwrap_or(0)
    }

    pub fn owner(&self) -> String {
        self.state
            .read()
            .map(|state| state.owner.clone())
            .unwrap_or_default()
    }

    pub fn api_base(&self) -> Option<String> {
        self.state
            .read()
            .map(|state| state.api_base.clone())
            .unwrap_or(None)
    }

    pub fn token_account(&self) -> Option<String> {
        self.state
            .read()
            .map(|state| state.token_account.clone())
            .unwrap_or(None)
    }

    pub fn repositories(&self) -> Vec<String> {
        self.state
            .read()
            .map(|state| {
                state
                    .repositories
                    .iter()
                    .map(|repository| repository.as_str().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn revoke(&self, now: i64) -> u64 {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.revoked_at.is_none() || state.enabled {
            state.enabled = false;
            state.revoked_at = Some(now);
            state.revision = state.revision.saturating_add(1);
        }
        state.revision
    }

    pub fn reconnect(&self) -> u64 {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.enabled = true;
        state.revoked_at = None;
        state.revision = state.revision.saturating_add(1);
        state.revision
    }

    pub fn set_account_reference(&self, account: Option<String>) -> Result<u64, String> {
        let mut state = self
            .state
            .write()
            .map_err(|_| "the GitHub connection state is unavailable".to_string())?;
        state.revision = state.revision.saturating_add(1);
        let _ = account;
        Ok(state.revision)
    }

    /// Check that this specific read is permitted by the live connection grant.
    pub fn check_read(
        &self,
        repository: &RepositoryRef,
        read: GitHubRead,
    ) -> Result<(), GitHubError> {
        self.check_read_version(repository, read).map(|_| ())
    }

    /// Check the grant and permission for one operation and return the exact revision
    /// that every request in a multi-step operation must stay on.
    pub fn check_read_version(
        &self,
        repository: &RepositoryRef,
        read: GitHubRead,
    ) -> Result<u64, GitHubError> {
        let state = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let revision = Self::check_state(&state, None, repository)?;
        Self::check_read_in_state(&state, read)?;
        Ok(revision)
    }

    /// Verify a later request in the same operation still has the same revision and
    /// permission. Any edit, account replacement or revoke is rejected.
    pub fn check_read_at(
        &self,
        revision: u64,
        repository: &RepositoryRef,
        read: GitHubRead,
    ) -> Result<(), GitHubError> {
        let state = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_state(&state, Some(revision), repository)?;
        Self::check_read_in_state(&state, read)
    }

    fn check_read_in_state(state: &GateState, read: GitHubRead) -> Result<(), GitHubError> {
        if !state.reads.contains(&read) {
            return Err(GitHubError::ReadNotPermitted {
                connection: state.id.clone(),
                read: read.tool_name().to_string(),
            });
        }
        Ok(())
    }

    /// Check the live grant before sending a request; returns the revision token that must
    /// be rechecked before an answer is disclosed.
    pub fn check(&self, repository: &RepositoryRef) -> Result<u64, GitHubError> {
        let state = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_state(&state, None, repository)
    }

    pub fn recheck(&self, revision: u64, repository: &RepositoryRef) -> Result<(), GitHubError> {
        let state = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_state(&state, Some(revision), repository).map(|_| ())
    }

    fn check_state(
        state: &GateState,
        expected_revision: Option<u64>,
        repository: &RepositoryRef,
    ) -> Result<u64, GitHubError> {
        if !state.enabled || state.revoked_at.is_some() {
            return Err(GitHubError::GrantRevoked {
                connection: state.id.clone(),
                reason: "the connection is revoked".into(),
            });
        }
        if expected_revision.is_some_and(|expected| expected != state.revision) {
            return Err(GitHubError::GrantRevoked {
                connection: state.id.clone(),
                reason: "the connection changed while the read was pending".into(),
            });
        }
        if !state.repositories.contains(repository) {
            return Err(GitHubError::RepositoryNotApproved {
                repository: repository.as_str(),
            });
        }
        Ok(state.revision)
    }
}
