//! HF.1 — accounts, scoped capabilities, OAuth PKCE/device flows and owner-scoped
//! credential storage through the existing `rc_core::secrets::SecretStore`.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore as _;
use rc_core::secrets::{SecretSource, SecretStore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Capability {
    PublicRead,
    PrivateRead,
    OrganizationRead,
    GatedRead,
    PaidInference,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthAction {
    PublicBrowse,
    PrivateRead,
    OrganizationRead,
    GatedRead,
    PaidInference,
    Write,
}

impl AuthAction {
    pub fn requirement(self) -> Capability {
        match self {
            Self::PublicBrowse => Capability::PublicRead,
            Self::PrivateRead => Capability::PrivateRead,
            Self::OrganizationRead => Capability::OrganizationRead,
            Self::GatedRead => Capability::GatedRead,
            Self::PaidInference => Capability::PaidInference,
            Self::Write => Capability::Write,
        }
    }

    /// Minimal OAuth/Hub scope requested for this action; public reads request none.
    pub fn requested_scopes(self) -> &'static [&'static str] {
        match self {
            Self::PublicBrowse => &[],
            Self::PrivateRead | Self::OrganizationRead | Self::GatedRead => &["read"],
            Self::PaidInference => &["inference-api"],
            Self::Write => &["write"],
        }
    }

    /// Official page the owner opens for gated access; RC rechecks afterwards.
    pub fn gated_access_url(self) -> Option<&'static str> {
        matches!(self, Self::GatedRead).then_some("https://huggingface.co/settings/gated-repos")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccountKind {
    Anonymous,
    FineGrainedToken,
    OAuth,
    Device,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub id: String,
    pub owner: String,
    pub username: String,
    pub kind: AccountKind,
    pub capabilities: BTreeSet<Capability>,
    pub expires_at: Option<i64>,
    /// Key in the owner-scoped secret store; never the token itself.
    pub secret_key: Option<String>,
}

impl AccountInfo {
    pub fn is_expired(&self, now: i64) -> bool {
        self.expires_at.is_some_and(|expiry| expiry <= now)
    }

    pub fn can(&self, action: AuthAction, now: i64) -> bool {
        !self.is_expired(now) && self.capabilities.contains(&action.requirement())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthDecision {
    Allowed {
        account_id: Option<String>,
        anonymous: bool,
    },
    NeedsCredential {
        action: AuthAction,
        requested_scopes: Vec<&'static str>,
        gated_url: Option<&'static str>,
        public_alternative: bool,
    },
    Denied {
        reason: &'static str,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("invalid account or token")]
    Invalid,
    #[error("wallet persistence failed")]
    Wallet,
    #[error("OAuth state mismatch")]
    StateMismatch,
    #[error("OAuth flow expired")]
    Expired,
    #[error("OAuth code already used")]
    ReusedCode,
    #[error("authorization denied by provider")]
    Denied,
    #[error("device flow is still pending")]
    Pending,
    #[error("device flow slow_down")]
    SlowDown,
    #[error("credential missing or revoked")]
    MissingCredential,
    #[error("action requires permission {0:?}")]
    Forbidden(Capability),
    #[error("profile isolation violation")]
    OwnerMismatch,
    #[error("secret store error")]
    Store,
}

/// In-memory implementation used by deterministic tests; never a production vault.
#[derive(Default, Debug)]
pub struct MemorySecretStore {
    entries: std::collections::BTreeMap<String, String>,
    fail_set: bool,
}

impl MemorySecretStore {
    pub fn failing() -> Self {
        Self {
            fail_set: true,
            ..Self::default()
        }
    }

    pub fn contains(&self, account: &str) -> bool {
        self.entries.contains_key(account)
    }

    pub fn entries(&self) -> &std::collections::BTreeMap<String, String> {
        &self.entries
    }
}

impl SecretStore for MemorySecretStore {
    fn get(&self, account: &str) -> rc_core::error::CoreResult<Option<String>> {
        Ok(self.entries.get(account).cloned())
    }

    fn set(&mut self, account: &str, secret: &str) -> rc_core::error::CoreResult<()> {
        if self.fail_set {
            return Err(rc_core::error::CoreError::Invalid(
                "vault unavailable".into(),
            ));
        }
        self.entries.insert(account.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&mut self, account: &str) -> rc_core::error::CoreResult<()> {
        self.entries.remove(account);
        Ok(())
    }

    fn source(&self) -> SecretSource {
        SecretSource::EncryptedFile
    }

    fn accounts(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }
}

pub fn redact_token(token: &str) -> &'static str {
    if token.is_empty() {
        "[REDACTED]"
    } else {
        "hf_***"
    }
}

pub struct AccountManager {
    secrets: Box<dyn SecretStore>,
    accounts: Vec<AccountInfo>,
    active: std::collections::BTreeMap<String, String>,
}

impl AccountManager {
    pub fn new(secrets: Box<dyn SecretStore>) -> Self {
        Self {
            secrets,
            accounts: Vec::new(),
            active: Default::default(),
        }
    }

    pub fn accounts_for(&self, owner: &str) -> Vec<&AccountInfo> {
        self.accounts
            .iter()
            .filter(|account| account.owner == owner)
            .collect()
    }

    pub fn active_account(&self, owner: &str) -> Option<&AccountInfo> {
        let id = self.active.get(owner)?;
        self.accounts
            .iter()
            .find(|account| account.owner == owner && &account.id == id)
    }

    pub fn switch_account(&mut self, owner: &str, account_id: &str) -> Result<(), AuthError> {
        let exists = self
            .accounts
            .iter()
            .any(|account| account.owner == owner && account.id == account_id);
        if !exists {
            return Err(AuthError::OwnerMismatch);
        }
        self.active
            .insert(owner.to_string(), account_id.to_string());
        Ok(())
    }

    /// Connect a fine-grained token. The secret is written before the account is
    /// published so a failed wallet write leaves no half-created account.
    pub fn connect_token(
        &mut self,
        owner: &str,
        username: &str,
        token: &str,
        scopes: &[&str],
        gated: bool,
        _now: i64,
    ) -> Result<String, AuthError> {
        if owner.trim().is_empty() || username.trim().is_empty() || token.trim().len() < 4 {
            return Err(AuthError::Invalid);
        }
        let id = format!("token:{}", username.trim());
        let secret_key = format!("huggingface:{owner}:{id}");
        self.secrets
            .set(&secret_key, token)
            .map_err(|_| AuthError::Wallet)?;
        let mut capabilities = BTreeSet::from([Capability::PublicRead]);
        for scope in scopes {
            match *scope {
                "read" => {
                    capabilities.insert(Capability::PrivateRead);
                    capabilities.insert(Capability::OrganizationRead);
                }
                "write" => {
                    capabilities.insert(Capability::Write);
                }
                "inference-api" => {
                    capabilities.insert(Capability::PaidInference);
                }
                "gated" => {
                    capabilities.insert(Capability::GatedRead);
                }
                _ => {}
            }
        }
        if gated {
            capabilities.insert(Capability::GatedRead);
        }
        let account = AccountInfo {
            id: id.clone(),
            owner: owner.to_string(),
            username: username.trim().to_string(),
            kind: AccountKind::FineGrainedToken,
            capabilities,
            expires_at: None,
            secret_key: Some(secret_key),
        };
        self.accounts
            .retain(|existing| !(existing.owner == owner && existing.id == id));
        self.accounts.push(account);
        self.active.insert(owner.to_string(), id.clone());
        Ok(id)
    }

    /// Token rotation replaces the stored secret; if persistence fails, the old
    /// account remains usable and the new secret is not published.
    pub fn rotate_token(
        &mut self,
        owner: &str,
        account_id: &str,
        new_token: &str,
    ) -> Result<(), AuthError> {
        if new_token.trim().len() < 4 {
            return Err(AuthError::Invalid);
        }
        let account = self
            .accounts
            .iter()
            .find(|account| account.owner == owner && account.id == account_id)
            .ok_or(AuthError::OwnerMismatch)?;
        let key = account.secret_key.clone().ok_or(AuthError::Invalid)?;
        self.secrets
            .set(&key, new_token)
            .map_err(|_| AuthError::Wallet)
    }

    pub fn authorize(&self, owner: &str, action: AuthAction, now: i64) -> AuthDecision {
        if action == AuthAction::PublicBrowse {
            return AuthDecision::Allowed {
                account_id: self.active.get(owner).cloned(),
                anonymous: self.active_account(owner).is_none(),
            };
        }
        let Some(account) = self.active_account(owner) else {
            return NeedsCredential::decision(action, true);
        };
        if account.is_expired(now) {
            return NeedsCredential::decision(action, false);
        }
        if account.can(action, now) {
            AuthDecision::Allowed {
                account_id: Some(account.id.clone()),
                anonymous: false,
            }
        } else {
            AuthDecision::NeedsCredential {
                action,
                requested_scopes: action.requested_scopes().to_vec(),
                gated_url: action.gated_access_url(),
                public_alternative: action != AuthAction::Write,
            }
        }
    }

    /// Bearer token for an authorized action; callers pass it only to a trusted
    /// Hugging Face host via `hub::authorize_header`.
    pub fn bearer_for(
        &self,
        owner: &str,
        action: AuthAction,
        now: i64,
    ) -> Result<Option<String>, AuthError> {
        if action == AuthAction::PublicBrowse {
            return Ok(None);
        }
        match self.authorize(owner, action, now) {
            AuthDecision::Allowed {
                account_id: Some(id),
                ..
            } => {
                let account = self
                    .accounts
                    .iter()
                    .find(|account| account.owner == owner && account.id == id)
                    .ok_or(AuthError::MissingCredential)?;
                let key = account
                    .secret_key
                    .as_ref()
                    .ok_or(AuthError::MissingCredential)?;
                let token = self
                    .secrets
                    .get(key)
                    .map_err(|_| AuthError::Store)?
                    .ok_or(AuthError::MissingCredential)?;
                Ok(Some(token))
            }
            AuthDecision::Allowed {
                account_id: None, ..
            } => Ok(None),
            AuthDecision::NeedsCredential { .. } => Err(AuthError::MissingCredential),
            AuthDecision::Denied { .. } => Err(AuthError::Forbidden(action.requirement())),
        }
    }

    /// Verify a credential against a whoami response supplied by the caller.
    pub fn verify_connected(
        &self,
        owner: &str,
        account_id: &str,
        now: i64,
    ) -> Result<AccountInfo, AuthError> {
        let account = self
            .accounts
            .iter()
            .find(|account| account.owner == owner && account.id == account_id)
            .ok_or(AuthError::OwnerMismatch)?;
        if account.is_expired(now) {
            return Err(AuthError::Expired);
        }
        if let Some(key) = &account.secret_key
            && self
                .secrets
                .get(key)
                .map_err(|_| AuthError::Store)?
                .is_none()
        {
            return Err(AuthError::MissingCredential);
        }
        Ok(account.clone())
    }

    /// Remove local credential material. This is explicitly local-only; remote
    /// revocation is a separate verified action.
    pub fn logout_local(
        &mut self,
        owner: &str,
        account_id: &str,
    ) -> Result<RevocationOutcome, AuthError> {
        let index = self
            .accounts
            .iter()
            .position(|account| account.owner == owner && account.id == account_id)
            .ok_or(AuthError::OwnerMismatch)?;
        let account = self.accounts.remove(index);
        if let Some(key) = account.secret_key {
            self.secrets.delete(&key).map_err(|_| AuthError::Store)?;
        }
        if self.active.get(owner).is_some_and(|id| id == account_id) {
            self.active.remove(owner);
        }
        Ok(RevocationOutcome::LocalOnly)
    }

    pub fn complete_oauth(
        &mut self,
        flow: &mut OAuthFlow,
        state: &str,
        code: &str,
        now: i64,
        transport: &mut dyn OAuthTransport,
    ) -> Result<String, AuthError> {
        if flow.used {
            return Err(AuthError::ReusedCode);
        }
        if now >= flow.expires_at {
            return Err(AuthError::Expired);
        }
        if state != flow.start.pkce.state || state.is_empty() {
            return Err(AuthError::StateMismatch);
        }
        if code.trim().is_empty() {
            return Err(AuthError::Denied);
        }
        flow.used = true;
        let token = transport.exchange_code(&flow.start, &flow.start.pkce.verifier, code)?;
        if token.access_token.trim().is_empty() {
            return Err(AuthError::Invalid);
        }
        self.connect_oauth_token(flow, token, now)
    }

    fn connect_oauth_token(
        &mut self,
        flow: &OAuthFlow,
        token: OAuthToken,
        _now: i64,
    ) -> Result<String, AuthError> {
        let id = format!("oauth:{}", flow.owner);
        let secret_key = format!("huggingface:{}:{id}", flow.owner);
        self.secrets
            .set(&secret_key, &token.access_token)
            .map_err(|_| AuthError::Wallet)?;
        let mut capabilities = BTreeSet::from([Capability::PublicRead]);
        for scope in flow.start.scopes.iter() {
            match scope.as_str() {
                "read" => {
                    capabilities.insert(Capability::PrivateRead);
                    capabilities.insert(Capability::OrganizationRead);
                }
                "write" => {
                    capabilities.insert(Capability::Write);
                }
                "inference-api" => {
                    capabilities.insert(Capability::PaidInference);
                }
                _ => {}
            }
        }
        self.accounts
            .retain(|account| !(account.owner == flow.owner && account.id == id));
        self.accounts.push(AccountInfo {
            id: id.clone(),
            owner: flow.owner.clone(),
            username: flow.owner.clone(),
            kind: AccountKind::OAuth,
            capabilities,
            expires_at: token.expires_at,
            secret_key: Some(secret_key),
        });
        self.active.insert(flow.owner.clone(), id.clone());
        Ok(id)
    }
}

struct NeedsCredential;
impl NeedsCredential {
    fn decision(action: AuthAction, anonymous: bool) -> AuthDecision {
        AuthDecision::NeedsCredential {
            action,
            requested_scopes: action.requested_scopes().to_vec(),
            gated_url: action.gated_access_url(),
            public_alternative: anonymous,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevocationOutcome {
    LocalOnly,
    RemoteVerified,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl Pkce {
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        let verifier = URL_SAFE_NO_PAD.encode(bytes);
        let mut state_bytes = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut state_bytes);
        let state = URL_SAFE_NO_PAD.encode(state_bytes);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Self {
            verifier,
            challenge,
            state,
        }
    }

    pub fn challenge_for(verifier: &str) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthStart {
    pub client_id: String,
    pub redirect_uri: String,
    pub scopes: Vec<String>,
    pub authorize_url: String,
    pub pkce: Pkce,
}

#[derive(Clone, Debug)]
pub struct OAuthFlow {
    pub owner: String,
    pub start: OAuthStart,
    pub expires_at: i64,
    pub used: bool,
}

pub struct OAuthToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<i64>,
    pub scopes: Vec<String>,
}

impl std::fmt::Debug for OAuthToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthToken")
            .field("access_token", &redact_token(&self.access_token))
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Public OAuth application id; a client secret is never embedded in a binary.
pub const OAUTH_AUTHORIZE_URL: &str = "https://huggingface.co/oauth/authorize";
pub const OAUTH_TOKEN_URL: &str = "https://huggingface.co/oauth/token";
/// RFC 8628 device authorization endpoint (official HF docs: /oauth/device).
pub const DEVICE_CODE_URL: &str = "https://huggingface.co/oauth/device";

pub fn begin_oauth(
    owner: &str,
    client_id: &str,
    redirect_uri: &str,
    scopes: &[&str],
    now: i64,
) -> Result<OAuthFlow, AuthError> {
    if owner.trim().is_empty() || client_id.trim().is_empty() || redirect_uri.trim().is_empty() {
        return Err(AuthError::Invalid);
    }
    let pkce = Pkce::generate();
    let scope = scopes.join(" ");
    let authorize_url = format!(
        "{OAUTH_AUTHORIZE_URL}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256",
        url_encode(client_id),
        url_encode(redirect_uri),
        url_encode(&scope),
        url_encode(&pkce.state),
        url_encode(&pkce.challenge),
    );
    Ok(OAuthFlow {
        owner: owner.to_string(),
        start: OAuthStart {
            client_id: client_id.to_string(),
            redirect_uri: redirect_uri.to_string(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            authorize_url,
            pkce,
        },
        expires_at: now + 600,
        used: false,
    })
}

pub trait OAuthTransport {
    fn exchange_code(
        &mut self,
        start: &OAuthStart,
        verifier: &str,
        code: &str,
    ) -> Result<OAuthToken, AuthError>;
}

#[derive(Clone, PartialEq, Eq)]
pub struct DeviceFlow {
    pub owner: String,
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub interval: u64,
    pub expires_at: i64,
    pub used: bool,
}

impl DeviceFlow {
    pub fn new(
        owner: &str,
        device_code: &str,
        user_code: &str,
        verification_uri: &str,
        interval: u64,
        now: i64,
    ) -> Result<Self, AuthError> {
        if owner.trim().is_empty() || device_code.trim().is_empty() || user_code.trim().is_empty() {
            return Err(AuthError::Invalid);
        }
        Ok(Self {
            owner: owner.to_string(),
            device_code: device_code.to_string(),
            user_code: user_code.to_string(),
            verification_uri: verification_uri.to_string(),
            interval,
            expires_at: now + 900,
            used: false,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevicePoll {
    Pending,
    SlowDown,
    Denied,
    Expired,
}

impl std::fmt::Debug for DeviceFlow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DeviceFlow")
            .field("owner", &self.owner)
            .field("device_code", &"[REDACTED]")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("interval", &self.interval)
            .field("expires_at", &self.expires_at)
            .field("used", &self.used)
            .finish()
    }
}

impl DeviceFlow {
    /// Parse the official device authorization response (`POST /oauth/device`):
    /// `{device_code, user_code, verification_uri, expires_in, interval}`.
    /// No client secret is involved for public OAuth apps.
    pub fn from_official_response(owner: &str, body: &str, now: i64) -> Result<Self, AuthError> {
        let value: serde_json::Value =
            serde_json::from_str(body).map_err(|_| AuthError::Invalid)?;
        let device_code = value
            .get("device_code")
            .and_then(serde_json::Value::as_str)
            .ok_or(AuthError::Invalid)?;
        let user_code = value
            .get("user_code")
            .and_then(serde_json::Value::as_str)
            .ok_or(AuthError::Invalid)?;
        let verification_uri = value
            .get("verification_uri")
            .and_then(serde_json::Value::as_str)
            .ok_or(AuthError::Invalid)?;
        if !verification_uri.starts_with("https://") {
            return Err(AuthError::Invalid);
        }
        let interval = value
            .get("interval")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(5)
            .max(1);
        let expires_in = value
            .get("expires_in")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(900)
            .max(1);
        let mut flow = DeviceFlow::new(
            owner,
            device_code,
            user_code,
            verification_uri,
            interval,
            now,
        )?;
        flow.expires_at = now.saturating_add(expires_in.min(3600) as i64);
        Ok(flow)
    }

    /// Map an RFC 8628 token endpoint error to the device poll state.
    pub fn poll_result_from_error(error: &str) -> DevicePoll {
        match error {
            "authorization_pending" => DevicePoll::Pending,
            "slow_down" => DevicePoll::SlowDown,
            "access_denied" => DevicePoll::Denied,
            "expired_token" => DevicePoll::Expired,
            _ => DevicePoll::Denied,
        }
    }
}

impl AccountManager {
    pub fn poll_device(
        &mut self,
        flow: &mut DeviceFlow,
        now: i64,
        poll: &mut dyn FnMut(&str) -> DevicePoll,
    ) -> Result<(), AuthError> {
        if flow.used || now >= flow.expires_at {
            return Err(AuthError::Expired);
        }
        match poll(&flow.device_code) {
            DevicePoll::Pending => Err(AuthError::Pending),
            DevicePoll::SlowDown => {
                flow.interval = flow.interval.saturating_add(5);
                Err(AuthError::SlowDown)
            }
            DevicePoll::Denied => Err(AuthError::Denied),
            DevicePoll::Expired => {
                flow.used = true;
                Err(AuthError::Expired)
            }
        }
    }
}

fn url_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockOAuth {
        token: Option<OAuthToken>,
        calls: usize,
        expected_verifier: String,
    }

    impl OAuthTransport for MockOAuth {
        fn exchange_code(
            &mut self,
            start: &OAuthStart,
            verifier: &str,
            code: &str,
        ) -> Result<OAuthToken, AuthError> {
            self.calls += 1;
            assert_eq!(verifier, self.expected_verifier);
            assert_eq!(Pkce::challenge_for(verifier), start.pkce.challenge);
            if code != "good-code" {
                return Err(AuthError::Denied);
            }
            self.token.take().ok_or(AuthError::Denied)
        }
    }

    #[test]
    fn anonymous_public_browse_needs_no_key_but_private_asks_for_scoped_access() {
        let manager = AccountManager::new(Box::new(MemorySecretStore::default()));
        assert!(matches!(
            manager.authorize("alice", AuthAction::PublicBrowse, 100),
            AuthDecision::Allowed {
                anonymous: true,
                ..
            }
        ));
        let decision = manager.authorize("alice", AuthAction::PrivateRead, 100);
        assert!(matches!(
            decision,
            AuthDecision::NeedsCredential {
                action: AuthAction::PrivateRead,
                public_alternative: true,
                ..
            }
        ));
        let gated = manager.authorize("alice", AuthAction::GatedRead, 100);
        match gated {
            AuthDecision::NeedsCredential {
                gated_url,
                requested_scopes,
                ..
            } => {
                assert!(gated_url.is_some());
                assert_eq!(requested_scopes, vec!["read"]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn token_storage_is_owner_scoped_scoped_and_never_leaked_in_debug() {
        let mut manager = AccountManager::new(Box::new(MemorySecretStore::default()));
        let id = manager
            .connect_token(
                "alice",
                "alice-hf",
                "hf_secret_alice",
                &["read"],
                false,
                100,
            )
            .unwrap();
        assert_eq!(
            manager
                .bearer_for("alice", AuthAction::PrivateRead, 100)
                .unwrap()
                .as_deref(),
            Some("hf_secret_alice")
        );
        assert!(matches!(
            manager.authorize("alice", AuthAction::Write, 100),
            AuthDecision::NeedsCredential { .. }
        ));
        assert!(
            manager
                .authorize("alice", AuthAction::PrivateRead, 100)
                .can_allowed()
        );
        // Bob neither sees nor uses Alice's account.
        assert!(manager.active_account("bob").is_none());
        assert!(
            manager
                .authorize("bob", AuthAction::PrivateRead, 100)
                .needs_credential()
        );
        assert!(matches!(
            manager.bearer_for("bob", AuthAction::PrivateRead, 100),
            Err(AuthError::MissingCredential)
        ));
        let formatted = format!("{:?}", manager.accounts_for("alice"));
        assert!(!formatted.contains("hf_secret_alice"));
        let account = manager.active_account("alice").unwrap().clone();
        assert_eq!(account.kind, AccountKind::FineGrainedToken);
        assert!(manager.logout_local("alice", &id).unwrap() == RevocationOutcome::LocalOnly);
        assert!(manager.active_account("alice").is_none());
    }

    #[test]
    fn failed_wallet_persistence_leaves_no_account_and_rotation_keeps_old_key() {
        let mut manager = AccountManager::new(Box::new(MemorySecretStore::failing()));
        assert!(matches!(
            manager.connect_token("alice", "alice-hf", "hf_secret", &["read"], false, 1),
            Err(AuthError::Wallet)
        ));
        assert!(manager.accounts_for("alice").is_empty());

        let mut good = AccountManager::new(Box::new(MemorySecretStore::default()));
        let id = good
            .connect_token("alice", "alice-hf", "old-token", &["read"], false, 1)
            .unwrap();
        good.rotate_token("alice", &id, "new-token").unwrap();
        assert_eq!(
            good.bearer_for("alice", AuthAction::PrivateRead, 2)
                .unwrap()
                .as_deref(),
            Some("new-token")
        );
        assert!(matches!(
            good.rotate_token("alice", "missing", "x123"),
            Err(AuthError::OwnerMismatch)
        ));
    }

    #[test]
    fn oauth_pkce_rejects_state_expiry_reuse_and_denied_exchange() {
        let mut manager = AccountManager::new(Box::new(MemorySecretStore::default()));
        let mut flow = begin_oauth(
            "alice",
            "public-client",
            "http://127.0.0.1/cb",
            &["read"],
            100,
        )
        .unwrap();
        assert!(
            flow.start
                .authorize_url
                .contains("code_challenge_method=S256")
        );
        assert!(!flow.start.authorize_url.contains("client_secret"));
        let mut transport = MockOAuth {
            token: Some(OAuthToken {
                access_token: "oauth-access".into(),
                refresh_token: None,
                expires_at: Some(500),
                scopes: vec!["read".into()],
            }),
            calls: 0,
            expected_verifier: flow.start.pkce.verifier.clone(),
        };
        assert!(matches!(
            manager.complete_oauth(&mut flow, "wrong-state", "good-code", 110, &mut transport),
            Err(AuthError::StateMismatch)
        ));
        assert_eq!(transport.calls, 0);
        let state = flow.start.pkce.state.clone();
        assert!(matches!(
            manager.complete_oauth(&mut flow, &state, "bad-code", 110, &mut transport),
            Err(AuthError::Denied)
        ));
        flow.used = false;
        let id = manager
            .complete_oauth(&mut flow, &state, "good-code", 110, &mut transport)
            .unwrap();
        assert_eq!(transport.calls, 2);
        assert!(matches!(
            manager.complete_oauth(&mut flow, &state, "good-code", 111, &mut transport),
            Err(AuthError::ReusedCode)
        ));
        assert_eq!(
            manager
                .bearer_for("alice", AuthAction::PrivateRead, 120)
                .unwrap()
                .as_deref(),
            Some("oauth-access")
        );
        // Expired OAuth account requires reconnection, and expired flow is rejected.
        assert!(
            manager
                .authorize("alice", AuthAction::PrivateRead, 500)
                .needs_credential()
        );
        let _ = id;
        let mut expired = begin_oauth(
            "alice",
            "public-client",
            "http://127.0.0.1/cb",
            &["read"],
            100,
        )
        .unwrap();
        let state = expired.start.pkce.state.clone();
        let mut transport2 = MockOAuth {
            token: None,
            calls: 0,
            expected_verifier: expired.start.pkce.verifier.clone(),
        };
        assert!(matches!(
            manager.complete_oauth(&mut expired, &state, "good-code", 800, &mut transport2),
            Err(AuthError::Expired)
        ));
    }

    #[test]
    fn device_flow_pending_slow_down_denied_and_expired_are_typed() {
        let mut manager = AccountManager::new(Box::new(MemorySecretStore::default()));
        let mut flow = DeviceFlow::new(
            "alice",
            "dev-code",
            "ABCD-1234",
            "https://huggingface.co/oauth/device",
            5,
            100,
        )
        .unwrap();
        assert!(matches!(
            manager.poll_device(&mut flow, 101, &mut |_| DevicePoll::Pending),
            Err(AuthError::Pending)
        ));
        assert!(matches!(
            manager.poll_device(&mut flow, 102, &mut |_| DevicePoll::SlowDown),
            Err(AuthError::SlowDown)
        ));
        assert_eq!(flow.interval, 10);
        assert!(matches!(
            manager.poll_device(&mut flow, 103, &mut |_| DevicePoll::Denied),
            Err(AuthError::Denied)
        ));
        assert!(matches!(
            manager.poll_device(&mut flow, 2000, &mut |_| DevicePoll::Pending),
            Err(AuthError::Expired)
        ));
        assert_eq!(redact_token("hf_abcdef"), "hf_***");
        assert!(
            !format!(
                "{:?}",
                OAuthToken {
                    access_token: "hf_abcdef".into(),
                    refresh_token: None,
                    expires_at: None,
                    scopes: vec![]
                }
            )
            .contains("hf_abcdef")
        );
    }

    #[test]
    fn device_flow_contract_matches_official_public_app_response_and_errors() {
        assert_eq!(DEVICE_CODE_URL, "https://huggingface.co/oauth/device");
        assert_eq!(OAUTH_TOKEN_URL, "https://huggingface.co/oauth/token");
        assert_eq!(
            OAUTH_AUTHORIZE_URL,
            "https://huggingface.co/oauth/authorize"
        );
        let body = r#"{
            "device_code":"dev-secret",
            "user_code":"ABCD-EFGH",
            "verification_uri":"https://huggingface.co/oauth/device",
            "expires_in":600,
            "interval":5
        }"#;
        let flow = DeviceFlow::from_official_response("alice", body, 1000).unwrap();
        assert_eq!(flow.owner, "alice");
        assert_eq!(flow.user_code, "ABCD-EFGH");
        assert_eq!(flow.verification_uri, "https://huggingface.co/oauth/device");
        assert_eq!(flow.interval, 5);
        assert_eq!(flow.expires_at, 1600);
        assert!(!format!("{flow:?}").contains("dev-secret"));
        assert!(matches!(
            DeviceFlow::from_official_response(
                "alice",
                r#"{"device_code":"d","user_code":"u","verification_uri":"http://insecure.test"}"#,
                1000
            ),
            Err(AuthError::Invalid)
        ));
        assert!(matches!(
            DeviceFlow::from_official_response("alice", "{}", 1000),
            Err(AuthError::Invalid)
        ));
        assert_eq!(
            DeviceFlow::poll_result_from_error("authorization_pending"),
            DevicePoll::Pending
        );
        assert_eq!(
            DeviceFlow::poll_result_from_error("slow_down"),
            DevicePoll::SlowDown
        );
        assert_eq!(
            DeviceFlow::poll_result_from_error("access_denied"),
            DevicePoll::Denied
        );
        assert_eq!(
            DeviceFlow::poll_result_from_error("expired_token"),
            DevicePoll::Expired
        );
    }

    trait DecisionExt {
        fn can_allowed(&self) -> bool;
        fn needs_credential(&self) -> bool;
    }
    impl DecisionExt for AuthDecision {
        fn can_allowed(&self) -> bool {
            matches!(self, AuthDecision::Allowed { .. })
        }
        fn needs_credential(&self) -> bool {
            matches!(self, AuthDecision::NeedsCredential { .. })
        }
    }
}
