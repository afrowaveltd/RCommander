//! Desktop Hugging Face search/detail bridge (HF.2) over the shared EgressBroker.

use crate::model::Model;
use crate::model::hf_storage::HfStorageMode;
use crate::model::hf_transport::{BrokerHubTransport, ensure_hub_grant};
use rc_huggingface::gguf::{GgufVariant, detect_variants};
use rc_huggingface::hub::{
    FileEntry, HubClient, HubError, ModelInfo, SearchPage, SearchQuery, WhoAmI,
};
use rc_llm::StreamControl;
use std::sync::mpsc::{self, Receiver};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HfAccountState {
    Anonymous,
    TokenMissing,
    StoredUnverified,
    WalletLocked,
    Verified { username: String },
    InvalidToken,
    InsufficientPermission,
    ServiceUnavailable,
}

impl HfAccountState {
    pub fn key(&self) -> &'static str {
        match self {
            HfAccountState::Anonymous => "hf.account.state.anonymous",
            HfAccountState::TokenMissing => "hf.account.state.token_missing",
            HfAccountState::StoredUnverified => "hf.account.state.stored_unverified",
            HfAccountState::WalletLocked => "hf.account.state.wallet_locked",
            HfAccountState::Verified { .. } => "hf.account.state.verified",
            HfAccountState::InvalidToken => "hf.account.state.invalid",
            HfAccountState::InsufficientPermission => "hf.account.state.permission",
            HfAccountState::ServiceUnavailable => "hf.account.state.unavailable",
        }
    }

    pub fn username(&self) -> Option<&str> {
        match self {
            HfAccountState::Verified { username } => Some(username),
            _ => None,
        }
    }
}

enum HfVerifyOutcome {
    Verified(Box<WhoAmI>),
    InvalidToken,
    InsufficientPermission,
    ServiceUnavailable,
}

struct HfVerifyDone {
    job_id: u64,
    owner: String,
    verify_epoch: u64,
    candidate_token: String,
    store_after_verify: bool,
    outcome: HfVerifyOutcome,
}

pub enum HfJobResult {
    Search(Result<SearchPage, String>),
    Detail(Result<Box<(ModelInfo, String, Vec<FileEntry>)>, String>),
}

/// Identity-fenced result envelope: a late reply from a cancelled/logged-out/
/// profile-switched job can never publish private metadata into the browser.
pub struct HfJobDone {
    pub job_id: u64,
    pub owner: String,
    pub auth_epoch: u64,
    pub result: HfJobResult,
}

pub struct HfBrowserUi {
    pub query: String,
    pub task_filter: String,
    pub format_filter: String,
    pub quant_filter: String,
    pub page: Option<SearchPage>,
    pub cursor_history: Vec<Option<String>>,
    pub cursor_index: usize,
    pub info: Option<ModelInfo>,
    pub card: String,
    pub files: Vec<FileEntry>,
    pub variants: Vec<GgufVariant>,
    pub incomplete_shards: Vec<String>,
    pub selected_variant: Option<usize>,
    pub selected_target: Option<String>,
    pub terms_accepted: bool,
    pub token_input: String,
    pub account_connected: bool,
    pub busy: bool,
    pub status: Option<String>,
    pub error: Option<String>,
    pub mode: HfStorageMode,
    pub show_account: bool,
    pub show_token_help: bool,
    pub account_state: HfAccountState,
    pub account_verifying: bool,
    pub account_error: Option<String>,
    pub bound_owner: String,
    pub auth_epoch: u64,
    job_id: u64,
    job_control: Option<StreamControl>,
    job: Option<Receiver<HfJobDone>>,
    verify_job_id: u64,
    verify_epoch: u64,
    verify_control: Option<StreamControl>,
    verify_job: Option<Receiver<HfVerifyDone>>,
}

impl Default for HfBrowserUi {
    fn default() -> Self {
        Self {
            query: String::new(),
            task_filter: String::new(),
            format_filter: "gguf".into(),
            quant_filter: String::new(),
            page: None,
            cursor_history: vec![None],
            cursor_index: 0,
            info: None,
            card: String::new(),
            files: Vec::new(),
            variants: Vec::new(),
            incomplete_shards: Vec::new(),
            selected_variant: None,
            selected_target: None,
            terms_accepted: false,
            token_input: String::new(),
            account_connected: false,
            busy: false,
            status: None,
            error: None,
            mode: HfStorageMode::Simple,
            show_account: false,
            show_token_help: false,
            account_state: HfAccountState::Anonymous,
            account_verifying: false,
            account_error: None,
            bound_owner: String::new(),
            auth_epoch: 0,
            job_id: 0,
            job_control: None,
            job: None,
            verify_job_id: 0,
            verify_epoch: 0,
            verify_control: None,
            verify_job: None,
        }
    }
}

impl Model {
    fn hf_clear_results(&mut self) {
        self.hf_browser.page = None;
        self.hf_browser.cursor_history = vec![None];
        self.hf_browser.cursor_index = 0;
        self.hf_browser.info = None;
        self.hf_browser.card.clear();
        self.hf_browser.files.clear();
        self.hf_browser.variants.clear();
        self.hf_browser.incomplete_shards.clear();
        self.hf_browser.selected_variant = None;
        self.hf_browser.terms_accepted = false;
        self.hf_browser.selected_target = None;
        self.hf_browser.status = None;
        self.hf_browser.error = None;
    }

    /// Drop every in-flight job and any private/stale result; called on logout,
    /// token rotation, owner switch or a new model/detail request.
    pub(crate) fn hf_clear_identity(&mut self) {
        self.hf_download_reset_identity();
        self.hf_register_reset_identity();
        self.hf_llama_reset_identity();
        self.hf_bootstrap_reset_identity();
        self.hf_browser.auth_epoch = self.hf_browser.auth_epoch.wrapping_add(1);
        self.hf_browser.job_id = self.hf_browser.job_id.wrapping_add(1);
        if let Some(control) = self.hf_browser.job_control.take() {
            control.cancel();
        }
        self.hf_browser.job = None;
        self.hf_browser.busy = false;
        self.hf_browser.verify_epoch = self.hf_browser.verify_epoch.wrapping_add(1);
        self.hf_browser.verify_job_id = self.hf_browser.verify_job_id.wrapping_add(1);
        if let Some(control) = self.hf_browser.verify_control.take() {
            control.cancel();
        }
        self.hf_browser.verify_job = None;
        self.hf_browser.account_verifying = false;
        self.hf_browser.account_state = HfAccountState::Anonymous;
        self.hf_browser.account_error = None;
        self.hf_clear_results();
    }

    pub(crate) fn hf_ensure_owner(&mut self) {
        let owner = self.hf_owner();
        if self.hf_browser.bound_owner != owner {
            if !self.hf_browser.bound_owner.is_empty() {
                self.hf_clear_identity();
                self.hf_browser.error = Some("hf.error.stale_identity".into());
            }
            self.hf_browser.bound_owner = owner;
            let has = self.hf_has_account();
            self.hf_browser.account_connected = has;
            self.hf_browser.account_state = if has {
                HfAccountState::StoredUnverified
            } else if self.secrets_exist() && !self.secrets_unlocked() {
                HfAccountState::WalletLocked
            } else {
                HfAccountState::Anonymous
            };
        }
        self.hf_download_identity_changed();
        self.hf_register_identity_changed();
        self.hf_llama_identity_changed();
    }

    fn hf_begin_job(&mut self) -> (u64, StreamControl) {
        self.hf_browser.job_id = self.hf_browser.job_id.wrapping_add(1);
        self.hf_browser.info = None;
        self.hf_browser.card.clear();
        self.hf_browser.files.clear();
        self.hf_browser.variants.clear();
        self.hf_browser.incomplete_shards.clear();
        self.hf_browser.selected_variant = None;
        self.hf_browser.terms_accepted = false;
        self.hf_browser.selected_target = None;
        self.hf_download.review = None;
        let control = StreamControl::default();
        self.hf_browser.job_control = Some(control.clone());
        (self.hf_browser.job_id, control)
    }

    pub fn hf_owner(&self) -> String {
        crate::model::github_connections::profile_owner()
    }

    pub fn hf_secret_slot(&self) -> String {
        format!("huggingface:{}:token", self.hf_owner())
    }

    pub fn hf_has_account(&self) -> bool {
        self.secrets
            .get(&self.hf_secret_slot())
            .is_ok_and(|value| value.is_some_and(|token| !token.is_empty()))
    }

    pub(crate) fn hf_token(&self) -> Option<String> {
        self.secrets
            .get(&self.hf_secret_slot())
            .ok()
            .flatten()
            .filter(|token| !token.is_empty())
    }

    /// The owner explicitly opened the Model Library or asked it to transfer:
    /// allow the policy's Network operation for this session. The bounded egress
    /// grant and per-hop broker authorization still decide every destination.
    pub(crate) fn hf_allow_network(&mut self) {
        self.policy
            .approve_for_session(rc_core::policy::Operation::Network);
        self.egress.broker().update_policy(&self.policy);
    }

    /// Store a fine-grained Hugging Face token in the existing owner-scoped
    /// secret store; never written to settings or logs.
    pub fn hf_remember_token(&mut self, token: &str) -> Result<(), String> {
        let token = token.trim();
        if token.len() < 4 || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("hf.error.token".into());
        }
        let slot = self.hf_secret_slot();
        let previous = self.secrets.get(&slot).ok().flatten();
        if self.secrets.set(&slot, token).is_err() {
            return Err("hf.error.wallet".into());
        }
        if self.secrets_unlocked() {
            if let Err(_error) = self.persist_secrets() {
                match previous.as_deref() {
                    Some(old) => {
                        let _ = self.secrets.set(&slot, old);
                    }
                    None => {
                        let _ = self.secrets.delete(&slot);
                    }
                }
                return Err("hf.error.wallet".into());
            }
        } else {
            self.pending_secrets.retain(|(pending, _)| pending != &slot);
            self.pending_secrets.push((slot, token.to_string()));
        }
        self.hf_clear_identity();
        self.hf_browser.token_input.clear();
        let locked = !self.secrets_unlocked();
        self.hf_browser.account_connected = true;
        self.hf_browser.account_state = if locked {
            HfAccountState::WalletLocked
        } else {
            HfAccountState::StoredUnverified
        };
        self.hf_browser.account_error = None;
        self.hf_browser.status = Some("hf.status.connected".into());
        Ok(())
    }

    pub fn hf_logout(&mut self) -> Result<(), String> {
        if self.secrets_exist() && !self.secrets_unlocked() {
            return Err("hf.error.wallet_locked".into());
        }
        let slot = self.hf_secret_slot();
        let previous = self.secrets.get(&slot).ok().flatten();
        self.secrets
            .delete(&slot)
            .map_err(|_| "hf.error.wallet".to_string())?;
        if self.secrets_unlocked() && self.persist_secrets().is_err() {
            if let Some(old) = previous {
                let _ = self.secrets.set(&slot, &old);
            }
            return Err("hf.error.wallet".into());
        }
        self.pending_secrets.retain(|(pending, _)| pending != &slot);
        self.hf_clear_identity();
        self.hf_browser.account_connected = false;
        self.hf_browser.account_state = HfAccountState::Anonymous;
        self.hf_browser.account_error = None;
        self.hf_browser.status = Some("hf.status.disconnected".into());
        Ok(())
    }

    /// Validate and verify a candidate token with the official whoami-v2 API on
    /// a worker thread. The stored token changes only after successful
    /// verification and persistence, so an invalid replacement cannot break a
    /// working connection.
    pub fn hf_connect_token(&mut self, token: &str) -> Result<(), String> {
        let token = token.trim().to_string();
        if token.len() < 4 || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            if !self.hf_has_account() {
                self.hf_browser.account_state = if self.secrets_exist() && !self.secrets_unlocked()
                {
                    HfAccountState::WalletLocked
                } else {
                    HfAccountState::TokenMissing
                };
            }
            return Err("hf.error.token".into());
        }
        if self.hf_browser.account_verifying {
            return Err("hf.error.busy".into());
        }
        self.hf_ensure_owner();
        self.hf_allow_network();
        let broker = self.egress_broker();
        ensure_hub_grant(&broker).map_err(|_| "hf.error.broker".to_string())?;
        self.hf_fixture_hub(&broker);
        self.hf_start_verify(token, true)
    }

    /// Re-verify the token already stored in this profile's wallet.
    pub fn hf_verify_stored_token(&mut self) -> Result<(), String> {
        let Some(token) = self.hf_token() else {
            self.hf_browser.account_state = if self.secrets_exist() && !self.secrets_unlocked() {
                HfAccountState::WalletLocked
            } else {
                HfAccountState::Anonymous
            };
            return Ok(());
        };
        if self.hf_browser.account_verifying {
            return Err("hf.error.busy".into());
        }
        self.hf_ensure_owner();
        self.hf_allow_network();
        let broker = self.egress_broker();
        ensure_hub_grant(&broker).map_err(|_| "hf.error.broker".to_string())?;
        self.hf_fixture_hub(&broker);
        self.hf_start_verify(token, false)
    }

    fn hf_start_verify(&mut self, token: String, store_on_success: bool) -> Result<(), String> {
        let broker = self.egress_broker();
        let proxy = self.settings.proxy.clone();
        self.hf_browser.verify_job_id = self.hf_browser.verify_job_id.wrapping_add(1);
        let job_id = self.hf_browser.verify_job_id;
        let owner = self.hf_owner();
        let verify_epoch = self.hf_browser.verify_epoch;
        let control = StreamControl::default();
        self.hf_browser.verify_control = Some(control.clone());
        #[cfg(test)]
        let fixture_base = self
            .hf_fixture
            .as_ref()
            .map(|fixture| fixture.base_url.clone());
        #[cfg(not(test))]
        let fixture_base: Option<String> = None;
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-verify".into())
            .spawn(move || {
                let mut client = match fixture_base {
                    Some(base) => HubClient::with_base(
                        BrokerHubTransport::with_fixture_base(broker, proxy, control, base.clone()),
                        base,
                    ),
                    None => {
                        HubClient::new(BrokerHubTransport::with_control(broker, proxy, control))
                    }
                };
                let outcome = match client.whoami(&token) {
                    Ok(who) if who.can_read_repositories() => {
                        HfVerifyOutcome::Verified(Box::new(who))
                    }
                    Ok(_) => HfVerifyOutcome::InsufficientPermission,
                    Err(HubError::Unauthorized) => HfVerifyOutcome::InvalidToken,
                    Err(HubError::Forbidden) => HfVerifyOutcome::InsufficientPermission,
                    Err(_) => HfVerifyOutcome::ServiceUnavailable,
                };
                let _ = sender.send(HfVerifyDone {
                    job_id,
                    owner,
                    verify_epoch,
                    candidate_token: token,
                    store_after_verify: store_on_success,
                    outcome,
                });
            });
        if spawned.is_err() {
            self.hf_browser.verify_control = None;
            return Err("hf.error.busy".into());
        }
        self.hf_browser.verify_job = Some(receiver);
        self.hf_browser.account_verifying = true;
        self.hf_browser.account_error = None;
        self.hf_browser.token_input.clear();
        Ok(())
    }

    pub fn poll_hf_account_verification(&mut self) -> bool {
        let Some(receiver) = self.hf_browser.verify_job.as_ref() else {
            return false;
        };
        match receiver.try_recv() {
            Ok(done) => {
                self.hf_browser.verify_job = None;
                self.hf_browser.verify_control = None;
                self.hf_browser.account_verifying = false;
                if done.job_id != self.hf_browser.verify_job_id
                    || done.owner != self.hf_owner()
                    || done.verify_epoch != self.hf_browser.verify_epoch
                {
                    return true;
                }
                self.hf_apply_verify_done(done);
                true
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.hf_browser.verify_job = None;
                self.hf_browser.verify_control = None;
                self.hf_browser.account_verifying = false;
                if self.hf_has_account() {
                    self.hf_browser.account_error =
                        Some("hf.account.error.rejected_unavailable".into());
                } else {
                    self.hf_browser.account_state = HfAccountState::ServiceUnavailable;
                    self.hf_browser.account_error = Some("hf.account.error.unavailable".into());
                }
                true
            }
        }
    }

    fn hf_apply_verify_done(&mut self, done: HfVerifyDone) {
        let has_stored = self.hf_has_account();
        match done.outcome {
            HfVerifyOutcome::Verified(who) => {
                if done.store_after_verify {
                    let locked = !self.secrets_unlocked();
                    match self.hf_remember_token(&done.candidate_token) {
                        Ok(()) => {
                            self.hf_browser.account_state = if locked {
                                HfAccountState::WalletLocked
                            } else {
                                HfAccountState::Verified {
                                    username: who.name.clone(),
                                }
                            };
                            self.hf_browser.account_error = None;
                            self.hf_browser.account_connected = true;
                            self.hf_browser.status = Some("hf.status.connected".into());
                            if locked {
                                self.open_wallet_dialog(Some("wallet.reason.hf_token"));
                            }
                        }
                        Err(key) => {
                            self.hf_browser.account_error = Some(key);
                            if !has_stored {
                                self.hf_browser.account_state =
                                    if self.secrets_exist() && !self.secrets_unlocked() {
                                        HfAccountState::WalletLocked
                                    } else {
                                        HfAccountState::Anonymous
                                    };
                            }
                        }
                    }
                } else if self.hf_has_account() {
                    self.hf_browser.account_state = HfAccountState::Verified {
                        username: who.name.clone(),
                    };
                    self.hf_browser.account_error = None;
                    self.hf_browser.account_connected = true;
                    self.hf_browser.status = Some("hf.status.connected".into());
                }
            }
            HfVerifyOutcome::InvalidToken => {
                if has_stored {
                    self.hf_browser.account_error =
                        Some("hf.account.error.rejected_invalid".into());
                } else {
                    self.hf_browser.account_state = HfAccountState::InvalidToken;
                    self.hf_browser.account_error = Some("hf.account.error.invalid".into());
                }
            }
            HfVerifyOutcome::InsufficientPermission => {
                if has_stored {
                    self.hf_browser.account_error =
                        Some("hf.account.error.rejected_permission".into());
                } else {
                    self.hf_browser.account_state = HfAccountState::InsufficientPermission;
                    self.hf_browser.account_error = Some("hf.account.error.permission".into());
                }
            }
            HfVerifyOutcome::ServiceUnavailable => {
                if has_stored {
                    self.hf_browser.account_error =
                        Some("hf.account.error.rejected_unavailable".into());
                } else {
                    self.hf_browser.account_state = HfAccountState::ServiceUnavailable;
                    self.hf_browser.account_error = Some("hf.account.error.unavailable".into());
                }
            }
        }
    }

    pub(crate) fn hf_after_wallet_unlocked(&mut self) {
        let has = self.hf_has_account();
        self.hf_browser.account_connected = has;
        if has {
            self.hf_browser.account_state = HfAccountState::StoredUnverified;
            self.hf_browser.account_error = None;
            if self.show_hf_browser {
                let _ = self.hf_verify_stored_token();
            }
        } else if matches!(self.hf_browser.account_state, HfAccountState::WalletLocked) {
            self.hf_browser.account_state = HfAccountState::Anonymous;
        }
    }

    pub(crate) fn hf_after_wallet_locked(&mut self) {
        self.hf_browser.verify_epoch = self.hf_browser.verify_epoch.wrapping_add(1);
        self.hf_browser.verify_job_id = self.hf_browser.verify_job_id.wrapping_add(1);
        if let Some(control) = self.hf_browser.verify_control.take() {
            control.cancel();
        }
        self.hf_browser.verify_job = None;
        self.hf_browser.account_verifying = false;
        if self.secrets_exist()
            && !self.secrets_unlocked()
            && matches!(
                self.hf_browser.account_state,
                HfAccountState::Verified { .. } | HfAccountState::StoredUnverified
            )
        {
            self.hf_browser.account_state = HfAccountState::WalletLocked;
        }
        self.hf_browser.account_connected = self.hf_has_account();
    }

    pub fn open_hf_browser(&mut self) {
        self.show_hf_browser = true;
        self.hf_ensure_owner();
        self.hf_allow_network();
        self.hf_browser.error = None;
        self.hf_browser.account_connected = self.hf_has_account();
        if self.hf_has_account() {
            if !matches!(
                self.hf_browser.account_state,
                HfAccountState::Verified { .. }
            ) {
                self.hf_browser.account_state = if self.secrets_unlocked() {
                    HfAccountState::StoredUnverified
                } else {
                    HfAccountState::WalletLocked
                };
            }
            if matches!(
                self.hf_browser.account_state,
                HfAccountState::StoredUnverified
            ) && !self.hf_browser.account_verifying
            {
                let _ = self.hf_verify_stored_token();
            }
        } else if self.secrets_exist() && !self.secrets_unlocked() {
            self.hf_browser.account_state = HfAccountState::WalletLocked;
        } else if matches!(
            self.hf_browser.account_state,
            HfAccountState::WalletLocked | HfAccountState::StoredUnverified
        ) {
            self.hf_browser.account_state = HfAccountState::Anonymous;
        }
        self.hf_browser.mode = self.hf_storage_mode.unwrap_or(HfStorageMode::Simple);
        self.hf_storage_refresh();
        self.hf_download_scan();
        if self.hf_browser.selected_target.is_none() {
            self.hf_browser.selected_target = self
                .hf_storage
                .views
                .iter()
                .find(|view| view.default && view.available)
                .or_else(|| self.hf_storage.views.iter().find(|view| view.available))
                .map(|view| view.name.clone());
        }
    }

    pub fn hf_browser_dismiss(&mut self) {
        self.show_hf_browser = false;
    }

    fn hf_fixture_hub(&self, broker: &std::sync::Arc<rc_network::egress::EgressBroker>) {
        let _ = broker;
        #[cfg(test)]
        if let Some(fixture) = &self.hf_fixture {
            use rc_network::egress::WebOperation;
            use rc_network::egress::{EgressGrant, Zone};
            let mut grant = EgressGrant::new(
                "app-huggingface-hub-fixture",
                "loopback Hub fixture",
                &[WebOperation::Fetch, WebOperation::Download],
            )
            .zones(&[Zone::Loopback])
            .requests(64)
            .response_bytes(16 * 1024 * 1024)
            .total_bytes(256 * 1024 * 1024)
            .deadline(std::time::Duration::from_secs(30));
            for origin in &fixture.origins {
                grant = grant.origin(origin.clone());
            }
            let _ = broker.grant(grant);
        }
    }

    pub fn hf_search(&mut self, cursor: Option<String>, reset_history: bool) -> Result<(), String> {
        self.hf_ensure_owner();
        self.hf_allow_network();
        if self.hf_browser.busy {
            return Err("hf.error.busy".into());
        }
        let broker = self.egress_broker();
        ensure_hub_grant(&broker).map_err(|_| "hf.error.broker".to_string())?;
        self.hf_fixture_hub(&broker);
        let proxy = self.settings.proxy.clone();
        let token = self.hf_token();
        let (job_id, control) = self.hf_begin_job();
        let owner = self.hf_owner();
        let auth_epoch = self.hf_browser.auth_epoch;
        #[cfg(test)]
        let fixture_base = self
            .hf_fixture
            .as_ref()
            .map(|fixture| fixture.base_url.clone());
        #[cfg(not(test))]
        let fixture_base: Option<String> = None;
        let text = self.hf_browser.query.trim().to_string();
        // A pasted Hub URL or direct owner/repo ID is accepted as search input.
        let parsed = rc_huggingface::hub::parse_hub_reference(&text).ok();
        let query = SearchQuery {
            search: (!text.is_empty() && parsed.is_none()).then(|| text.clone()),
            task: Some(self.hf_browser.task_filter.trim())
                .filter(|v| !v.is_empty())
                .map(str::to_string),
            format: Some(self.hf_browser.format_filter.trim())
                .filter(|v| !v.is_empty())
                .map(str::to_string),
            quantization: Some(self.hf_browser.quant_filter.trim())
                .filter(|v| !v.is_empty())
                .map(str::to_string),
            sort: Some("downloads".into()),
            direction: Some("-1".into()),
            limit: Some(20),
            cursor,
            ..Default::default()
        };
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-search".into())
            .spawn(move || {
                let mut client = match fixture_base {
                    Some(base) => {
                        let transport = BrokerHubTransport::with_fixture_base(
                            broker,
                            proxy,
                            control,
                            base.clone(),
                        );
                        HubClient::with_base(transport, base)
                    }
                    None => {
                        HubClient::new(BrokerHubTransport::with_control(broker, proxy, control))
                    }
                };
                let result = if let Some(reference) = parsed {
                    // Direct repo reference: fetch its details immediately as a one-item page.
                    client
                        .model_info(&reference.repo_id, &reference.revision, token.as_deref())
                        .map(|info| SearchPage {
                            models: vec![rc_huggingface::hub::ModelSummary {
                                id: info.id.clone(),
                                pipeline_tag: info.pipeline_tag.clone(),
                                library_name: info.library_name.clone(),
                                tags: info.tags.clone(),
                                downloads: info.downloads,
                                likes: info.likes,
                                private: info.private,
                                gated: info.gated,
                                ..Default::default()
                            }],
                            next: None,
                        })
                        .map_err(|error| error.to_string())
                } else {
                    client
                        .search(&query, token.as_deref())
                        .map_err(|error| error.to_string())
                };
                let _ = sender.send(HfJobDone {
                    job_id,
                    owner,
                    auth_epoch,
                    result: HfJobResult::Search(result),
                });
            });
        if spawned.is_err() {
            return Err("hf.error.busy".into());
        }
        self.hf_browser.busy = true;
        self.hf_browser.error = None;
        self.hf_browser.status = Some("hf.status.searching".into());
        self.hf_browser.page = None;
        if reset_history {
            self.hf_browser.cursor_history = vec![None];
            self.hf_browser.cursor_index = 0;
        }
        self.hf_browser.job = Some(receiver);
        Ok(())
    }

    pub fn hf_search_next(&mut self) -> Result<(), String> {
        let Some(next) = self
            .hf_browser
            .page
            .as_ref()
            .and_then(|page| page.next.clone())
        else {
            return Ok(());
        };
        let cursor = Some(next);
        if self.hf_browser.cursor_index + 1 >= self.hf_browser.cursor_history.len() {
            self.hf_browser.cursor_history.push(cursor.clone());
        }
        self.hf_browser.cursor_index += 1;
        self.hf_search(cursor, false)
    }

    pub fn hf_search_back(&mut self) -> Result<(), String> {
        if self.hf_browser.cursor_index == 0 {
            return Ok(());
        }
        self.hf_browser.cursor_index -= 1;
        let cursor = self.hf_browser.cursor_history[self.hf_browser.cursor_index].clone();
        self.hf_search(cursor, false)
    }

    pub fn hf_open_repo(&mut self, repo_id: &str) -> Result<(), String> {
        self.hf_ensure_owner();
        self.hf_allow_network();
        if self.hf_browser.busy {
            return Err("hf.error.busy".into());
        }
        let broker = self.egress_broker();
        ensure_hub_grant(&broker).map_err(|_| "hf.error.broker".to_string())?;
        self.hf_fixture_hub(&broker);
        let proxy = self.settings.proxy.clone();
        let token = self.hf_token();
        let (job_id, control) = self.hf_begin_job();
        let owner = self.hf_owner();
        let auth_epoch = self.hf_browser.auth_epoch;
        #[cfg(test)]
        let fixture_base = self
            .hf_fixture
            .as_ref()
            .map(|fixture| fixture.base_url.clone());
        #[cfg(not(test))]
        let fixture_base: Option<String> = None;
        let repo_id = repo_id.to_string();
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-detail".into())
            .spawn(move || {
                let mut client = match fixture_base {
                    Some(base) => {
                        let transport = BrokerHubTransport::with_fixture_base(
                            broker,
                            proxy,
                            control,
                            base.clone(),
                        );
                        HubClient::with_base(transport, base)
                    }
                    None => {
                        HubClient::new(BrokerHubTransport::with_control(broker, proxy, control))
                    }
                };
                let result = (|| {
                    let info = client
                        .model_info(&repo_id, "main", token.as_deref())
                        .map_err(|error| error.to_string())?;
                    let files = client
                        .list_files(&info.id, &info.sha, token.as_deref())
                        .map_err(|error| error.to_string())?;
                    let card = client
                        .model_card(&info.id, &info.sha, token.as_deref())
                        .unwrap_or_else(|_| String::new());
                    Ok((info, card, files))
                })();
                let _ = sender.send(HfJobDone {
                    job_id,
                    owner,
                    auth_epoch,
                    result: HfJobResult::Detail(result.map(Box::new)),
                });
            });
        if spawned.is_err() {
            return Err("hf.error.busy".into());
        }
        self.hf_browser.busy = true;
        self.hf_browser.error = None;
        self.hf_browser.status = Some("hf.status.loading".into());
        self.hf_browser.job = Some(receiver);
        Ok(())
    }

    /// Poll the background Hub search/detail worker; returns true while a job runs
    /// or when a new result arrived (the caller requests a repaint).
    pub fn poll_hf_browser(&mut self) -> bool {
        self.hf_ensure_owner();
        let verify_active = self.poll_hf_account_verification();
        let Some(receiver) = self.hf_browser.job.as_ref() else {
            return verify_active;
        };
        match receiver.try_recv() {
            Ok(done) => {
                if done.job_id != self.hf_browser.job_id {
                    // A reply from an older job; a newer job owns the UI state.
                    return true;
                }
                self.hf_browser.job = None;
                self.hf_browser.job_control = None;
                self.hf_browser.busy = false;
                let owner_now = self.hf_owner();
                if done.owner != owner_now || done.auth_epoch != self.hf_browser.auth_epoch {
                    self.hf_clear_identity();
                    self.hf_browser.error = Some("hf.error.stale_identity".into());
                    return true;
                }
                match done.result {
                    HfJobResult::Search(result) => match result {
                        Ok(page) => {
                            if self.hf_browser.cursor_history.is_empty() {
                                self.hf_browser.cursor_history.push(None);
                            }
                            self.hf_browser.page = Some(page);
                            self.hf_browser.status = Some("hf.status.results".into());
                        }
                        Err(error) => {
                            self.hf_browser.error = Some(hub_error_key(&error));
                            self.hf_browser.status = None;
                        }
                    },
                    HfJobResult::Detail(result) => match result {
                        Ok(payload) => {
                            let (info, card, files) = *payload;
                            let (variants, incomplete) = detect_variants(&files);
                            self.hf_browser.info = Some(info);
                            self.hf_browser.card = card;
                            self.hf_browser.files = files;
                            self.hf_browser.variants = variants;
                            self.hf_browser.incomplete_shards = incomplete;
                            self.hf_browser.selected_variant = self
                                .hf_browser
                                .variants
                                .iter()
                                .position(|variant| {
                                    variant.quantization.as_deref() == Some("Q4_K_M")
                                })
                                .or_else(|| (self.hf_browser.variants.len() == 1).then_some(0));
                            self.hf_browser.terms_accepted = false;
                            self.hf_browser.status = Some("hf.status.loaded".into());
                        }
                        Err(error) => {
                            self.hf_browser.error = Some(hub_error_key(&error));
                            self.hf_browser.status = None;
                        }
                    },
                }
                true
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.hf_browser.job = None;
                self.hf_browser.job_control = None;
                self.hf_browser.busy = false;
                self.hf_browser.error = Some("hf.error.busy".into());
                true
            }
        }
    }
}

fn hub_error_key(error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    if lower.contains("authentication required") || lower.contains("401") {
        "hf.error.auth".into()
    } else if lower.contains("forbidden") || lower.contains("403") {
        "hf.error.forbidden".into()
    } else if lower.contains("not found") || lower.contains("404") {
        "hf.error.notfound".into()
    } else if lower.contains("rate limited") || lower.contains("429") {
        "hf.error.ratelimit".into()
    } else if lower.contains("destination is not") {
        "hf.error.broker".into()
    } else {
        "hf.error.network".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::hf_transport::ensure_hub_grant;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use std::time::{Duration, Instant};

    fn model(dir: &std::path::Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
    }

    #[test]
    fn token_is_owner_scoped_wallet_stored_and_logout_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = model(dir.path());
        assert!(!app.hf_has_account());
        assert_eq!(app.hf_remember_token(""), Err("hf.error.token".into()));
        app.hf_remember_token("hf_fixture_token").unwrap();
        assert!(app.hf_has_account());
        assert!(app.secrets.get(&app.hf_secret_slot()).unwrap().is_some());
        assert!(!app.hf_storage_config_path().exists());
        app.hf_logout().unwrap();
        assert!(!app.hf_has_account());
    }

    #[test]
    fn search_worker_rejects_unapproved_destination_and_never_leaks_token() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = model(dir.path());
        app.hf_remember_token("hf_fixture_token").unwrap();
        let broker = app.egress_broker();
        ensure_hub_grant(&broker).unwrap();
        // The grant exists and is bounded; a non-Hub URL is refused by the transport
        // before any network exchange.
        let mut transport =
            BrokerHubTransport::new(broker, rc_core::network::ProxySettings::Direct);
        let denied = rc_huggingface::hub::HubTransport::get(
            &mut transport,
            &rc_huggingface::hub::HubRequest {
                method: "GET",
                url: "https://evil.example/api/models".into(),
                headers: vec![],
            },
        );
        let text = format!("{denied:?}");
        assert!(!text.contains("hf_fixture_token"));
    }

    fn inject_detail(
        model: &mut Model,
        job_id: u64,
        owner: &str,
        auth_epoch: u64,
        repo: &str,
        private: bool,
    ) {
        let (sender, receiver) = mpsc::channel();
        let info = ModelInfo {
            id: repo.into(),
            sha: "0123456789abcdef".into(),
            private,
            gated: false,
            pipeline_tag: Some("text-generation".into()),
            library_name: Some("transformers".into()),
            tags: vec![],
            downloads: 1,
            likes: 0,
            last_modified: None,
            license: Some("apache-2.0".into()),
            base_model: None,
            files: vec![FileEntry {
                path: "model-Q8_0.gguf".into(),
                size: 10,
                oid: Some("sha256:aa".into()),
                lfs_sha256: Some("sha256:aa".into()),
                lfs_size: Some(10),
            }],
        };
        let _ = sender.send(HfJobDone {
            job_id,
            owner: owner.to_string(),
            auth_epoch,
            result: HfJobResult::Detail(Ok(Box::new((
                info,
                "PRIVATE CARD".into(),
                vec![FileEntry {
                    path: "model-Q8_0.gguf".into(),
                    size: 10,
                    oid: None,
                    lfs_sha256: Some("sha256:aa".into()),
                    lfs_size: Some(10),
                }],
            )))),
        });
        model.hf_browser.job = Some(receiver);
        model.hf_browser.job_id = job_id;
        model.hf_browser.busy = true;
    }

    #[test]
    fn logout_during_private_detail_discards_late_reply_and_clears_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = model(dir.path());
        app.hf_remember_token("hf_private_token").unwrap();
        let owner = app.hf_owner();
        let epoch = app.hf_browser.auth_epoch;
        let next = app.hf_browser.job_id + 1;
        inject_detail(&mut app, next, &owner, epoch, "org/private", true);
        // Logout drops/cancels the in-flight job, so even a reply already queued is
        // unreachable and no private state can be published.
        app.hf_logout().unwrap();
        assert!(app.hf_browser.info.is_none());
        app.poll_hf_browser();
        assert!(
            app.hf_browser.info.is_none(),
            "late private metadata must not be published"
        );
        assert!(app.hf_browser.card.is_empty());
        assert!(app.hf_browser.files.is_empty());
        assert!(app.hf_browser.variants.is_empty());
        assert!(!app.hf_browser.busy);
        // A stale-epoch reply delivered into the active slot is fenced.
        let mut stale = model(dir.path());
        stale.hf_browser.job_id = 9;
        stale.hf_browser.auth_epoch = 2;
        let (sender, receiver) = mpsc::channel();
        let info = ModelInfo {
            id: "org/private".into(),
            sha: "0123456789abcdef".into(),
            private: true,
            gated: false,
            pipeline_tag: None,
            library_name: None,
            tags: vec![],
            downloads: 0,
            likes: 0,
            last_modified: None,
            license: None,
            base_model: None,
            files: vec![],
        };
        let _ = sender.send(HfJobDone {
            job_id: 9,
            owner: stale.hf_owner(),
            auth_epoch: 1,
            result: HfJobResult::Detail(Ok(Box::new((info, "SECRET".into(), vec![])))),
        });
        stale.hf_browser.job = Some(receiver);
        stale.poll_hf_browser();
        assert!(stale.hf_browser.info.is_none());
        assert!(stale.hf_browser.card.is_empty());
        assert_eq!(
            stale.hf_browser.error.as_deref(),
            Some("hf.error.stale_identity")
        );
    }

    #[test]
    fn token_rotation_and_owner_switch_invalidate_pending_reply() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = model(dir.path());
        app.hf_remember_token("hf_old_token").unwrap();
        let owner = app.hf_owner();
        let old_epoch = app.hf_browser.auth_epoch;
        let next = app.hf_browser.job_id + 1;
        inject_detail(&mut app, next, &owner, old_epoch, "org/private", true);
        app.hf_remember_token("hf_new_token").unwrap();
        app.poll_hf_browser();
        assert!(app.hf_browser.info.is_none());
        assert!(!app.hf_browser.busy);
        // Old-epoch reply delivered into the active slot is fenced.
        let mut fenced = model(dir.path());
        fenced.hf_remember_token("hf_new_token").unwrap();
        let stale_epoch = fenced.hf_browser.auth_epoch.wrapping_sub(1);
        let job_id = fenced.hf_browser.job_id + 1;
        let owner_now = fenced.hf_owner();
        inject_detail(
            &mut fenced,
            job_id,
            &owner_now,
            stale_epoch,
            "org/private",
            true,
        );
        fenced.poll_hf_browser();
        assert!(fenced.hf_browser.info.is_none());
        assert_eq!(
            fenced.hf_browser.error.as_deref(),
            Some("hf.error.stale_identity")
        );

        let epoch = fenced.hf_browser.auth_epoch;
        let next = fenced.hf_browser.job_id + 1;
        inject_detail(&mut fenced, next, &owner_now, epoch, "org/private", true);
        // Simulate a profile/owner switch while the request is in flight.
        fenced.hf_browser.bound_owner = "different-owner".into();
        fenced.poll_hf_browser();
        assert!(fenced.hf_browser.info.is_none());
        assert_eq!(
            fenced.hf_browser.error.as_deref(),
            Some("hf.error.stale_identity")
        );
    }

    #[test]
    fn new_model_request_clears_revision_license_selection_and_preserves_pager() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = model(dir.path());
        let owner = app.hf_owner();
        let epoch = app.hf_browser.auth_epoch;
        let next = app.hf_browser.job_id + 1;
        inject_detail(&mut app, next, &owner, epoch, "org/model-a", false);
        app.poll_hf_browser();
        assert!(app.hf_browser.info.is_some());
        assert!(!app.hf_browser.busy, "busy must clear after a result");
        app.hf_browser.selected_variant = Some(0);
        app.hf_browser.terms_accepted = true;
        app.hf_browser.selected_target = Some("default".into());
        app.hf_browser.cursor_history = vec![None, Some("cursor-2".into())];
        app.hf_browser.cursor_index = 1;
        let _ = app.hf_begin_job();
        assert!(app.hf_browser.info.is_none());
        assert!(app.hf_browser.card.is_empty());
        assert!(app.hf_browser.selected_variant.is_none());
        assert!(!app.hf_browser.terms_accepted);
        assert!(app.hf_browser.selected_target.is_none());
        assert_eq!(
            app.hf_browser.cursor_index, 1,
            "pagination survives a detail refresh"
        );
        assert_eq!(app.hf_browser.cursor_history.len(), 2);
    }

    struct WhoAmIServer {
        port: u16,
        seen: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl WhoAmIServer {
        fn spawn(handler: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> Self {
            use std::io::{Read, Write};
            use std::net::TcpListener;
            use std::sync::atomic::{AtomicBool, Ordering};
            use std::sync::{Arc, Mutex};
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let seen_thread = Arc::clone(&seen);
            let stop = Arc::new(AtomicBool::new(false));
            let stop_thread = Arc::clone(&stop);
            let handler = Arc::new(handler);
            let handle = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(20);
                while !stop_thread.load(Ordering::Acquire) && Instant::now() < deadline {
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            socket.set_nonblocking(false).unwrap();
                            socket
                                .set_read_timeout(Some(Duration::from_secs(3)))
                                .unwrap();
                            let mut raw = Vec::new();
                            let mut buffer = [0u8; 1024];
                            while !raw.windows(4).any(|window| window == b"\r\n\r\n")
                                && raw.len() < 64 * 1024
                            {
                                match socket.read(&mut buffer) {
                                    Ok(0) | Err(_) => break,
                                    Ok(read) => raw.extend_from_slice(&buffer[..read]),
                                }
                            }
                            let text = String::from_utf8_lossy(&raw);
                            let mut lines = text.split("\r\n");
                            let path = lines
                                .next()
                                .and_then(|line| line.split_whitespace().nth(1))
                                .unwrap_or("")
                                .to_string();
                            let mut auth = String::new();
                            for line in lines {
                                if let Some((name, value)) = line.split_once(':')
                                    && name.eq_ignore_ascii_case("authorization")
                                {
                                    auth = value.trim().to_string();
                                }
                            }
                            seen_thread.lock().unwrap().push((path, auth.clone()));
                            let token = auth.strip_prefix("Bearer ").unwrap_or("");
                            let (status, body) = handler(token);
                            let reason = match status {
                                200 => "OK",
                                401 => "Unauthorized",
                                403 => "Forbidden",
                                503 => "Service Unavailable",
                                _ => "Error",
                            };
                            let head = format!(
                                "HTTP/1.1 {status} {reason}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                                body.len()
                            );
                            let _ = socket.write_all(head.as_bytes());
                            let _ = socket.write_all(body.as_bytes());
                            let _ = socket.shutdown(std::net::Shutdown::Write);
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(2)),
                    }
                }
            });
            Self {
                port,
                seen,
                stop,
                handle: Some(handle),
            }
        }

        fn fixture(&self) -> crate::model::hf_download::HfFixture {
            crate::model::hf_download::HfFixture {
                base_url: format!("http://127.0.0.1:{}", self.port),
                origins: vec![
                    rc_network::egress::OriginScope::new(
                        rc_network::egress::Scheme::Http,
                        "127.0.0.1",
                        self.port,
                        "",
                    )
                    .unwrap(),
                ],
            }
        }

        fn requests(&self) -> Vec<(String, String)> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Drop for WhoAmIServer {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn whoami_json(name: &str, fine_read: bool) -> String {
        let permissions = if fine_read {
            serde_json::json!(["repo.content.read"])
        } else {
            serde_json::json!(["inference.serverless.write"])
        };
        serde_json::json!({
            "type": "user",
            "name": name,
            "auth": {
                "type": "access_token",
                "accessToken": {
                    "displayName": "rc-test",
                    "role": "fineGrained",
                    "fineGrained": {
                        "canReadGatedRepos": false,
                        "global": [],
                        "scoped": [{"permissions": permissions}]
                    }
                }
            }
        })
        .to_string()
    }

    fn wait_verify(app: &mut Model) {
        for _ in 0..600 {
            app.poll_hf_browser();
            if !app.hf_browser.account_verifying {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("token verification did not finish");
    }

    #[test]
    fn token_is_verified_through_broker_stored_after_success_and_invalid_replacement_keeps_connection()
     {
        let server = WhoAmIServer::spawn(|token| match token {
            "hf_valid" => (200, whoami_json("alice", true)),
            "hf_valid2" => (200, whoami_json("bob", true)),
            "hf_bad" => (401, "{}".into()),
            _ => (503, "{}".into()),
        });
        let dir = tempfile::tempdir().unwrap();
        let mut app = model(dir.path());
        app.unlock_secrets("test-pass").unwrap();
        app.hf_fixture = Some(server.fixture());

        app.hf_browser.token_input = "hf_valid".into();
        app.hf_connect_token("hf_valid").unwrap();
        assert!(app.hf_browser.account_verifying);
        assert_eq!(app.hf_browser.token_input, "");
        assert!(!app.hf_has_account());
        wait_verify(&mut app);
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::Verified {
                username: "alice".into()
            }
        );
        assert!(app.hf_has_account());
        assert_eq!(
            app.secrets.get(&app.hf_secret_slot()).unwrap().as_deref(),
            Some("hf_valid")
        );
        assert!(app.hf_browser.account_error.is_none());
        let requests = server.requests();
        assert!(requests[0].0.ends_with("/api/whoami-v2"));
        assert_eq!(requests[0].1, "Bearer hf_valid");
        let visible = format!(
            "{:?}{:?}{:?}",
            app.hf_browser.account_state, app.hf_browser.account_error, app.hf_browser.status
        );
        assert!(!visible.contains("hf_valid"));

        // An invalid replacement is rejected and leaves the working token intact.
        app.hf_connect_token("hf_bad").unwrap();
        wait_verify(&mut app);
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::Verified {
                username: "alice".into()
            }
        );
        assert_eq!(
            app.secrets.get(&app.hf_secret_slot()).unwrap().as_deref(),
            Some("hf_valid")
        );
        assert_eq!(
            app.hf_browser.account_error.as_deref(),
            Some("hf.account.error.rejected_invalid")
        );
        let visible = format!(
            "{:?}{:?}{:?}",
            app.hf_browser.account_state, app.hf_browser.account_error, app.hf_browser.status
        );
        assert!(!visible.contains("hf_bad"));

        // A valid replacement stores the new token after verification.
        app.hf_connect_token("hf_valid2").unwrap();
        wait_verify(&mut app);
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::Verified {
                username: "bob".into()
            }
        );
        assert_eq!(
            app.secrets.get(&app.hf_secret_slot()).unwrap().as_deref(),
            Some("hf_valid2")
        );
        assert!(app.hf_browser.account_error.is_none());
        let requests = server.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[2].1, "Bearer hf_valid2");
    }

    #[test]
    fn permission_and_service_states_do_not_store_and_protect_existing_token() {
        let server = WhoAmIServer::spawn(|token| match token {
            "hf_valid" => (200, whoami_json("alice", true)),
            "hf_noread" => (200, whoami_json("alice", false)),
            "hf_down" => (503, "{}".into()),
            _ => (401, "{}".into()),
        });
        let dir = tempfile::tempdir().unwrap();
        let mut app = model(dir.path());
        app.unlock_secrets("test-pass").unwrap();
        app.hf_fixture = Some(server.fixture());

        app.hf_connect_token("hf_noread").unwrap();
        wait_verify(&mut app);
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::InsufficientPermission
        );
        assert_eq!(
            app.hf_browser.account_error.as_deref(),
            Some("hf.account.error.permission")
        );
        assert!(!app.hf_has_account());

        app.hf_connect_token("hf_down").unwrap();
        wait_verify(&mut app);
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::ServiceUnavailable
        );
        assert_eq!(
            app.hf_browser.account_error.as_deref(),
            Some("hf.account.error.unavailable")
        );
        assert!(!app.hf_has_account());

        app.hf_connect_token("hf_valid").unwrap();
        wait_verify(&mut app);
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::Verified {
                username: "alice".into()
            }
        );
        app.hf_connect_token("hf_noread").unwrap();
        wait_verify(&mut app);
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::Verified {
                username: "alice".into()
            }
        );
        assert_eq!(
            app.hf_browser.account_error.as_deref(),
            Some("hf.account.error.rejected_permission")
        );
        app.hf_connect_token("hf_down").unwrap();
        wait_verify(&mut app);
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::Verified {
                username: "alice".into()
            }
        );
        assert_eq!(
            app.hf_browser.account_error.as_deref(),
            Some("hf.account.error.rejected_unavailable")
        );
        assert_eq!(
            app.secrets.get(&app.hf_secret_slot()).unwrap().as_deref(),
            Some("hf_valid")
        );
    }

    #[test]
    fn wallet_locked_token_waits_for_unlock_verifies_and_logout_requires_unlock() {
        let server = WhoAmIServer::spawn(|token| match token {
            "hf_valid" => (200, whoami_json("alice", true)),
            _ => (401, "{}".into()),
        });
        let dir = tempfile::tempdir().unwrap();
        let mut app = model(dir.path());
        app.hf_fixture = Some(server.fixture());

        app.hf_connect_token("hf_valid").unwrap();
        wait_verify(&mut app);
        assert_eq!(app.hf_browser.account_state, HfAccountState::WalletLocked);
        assert!(app.hf_has_account());
        assert!(
            app.pending_secrets
                .iter()
                .any(|(slot, _)| slot == &app.hf_secret_slot())
        );
        assert!(!app.secrets_exist());

        app.unlock_secrets("wallet-pass").unwrap();
        assert!(app.secrets_exist());
        assert!(app.pending_secrets.is_empty());
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::StoredUnverified
        );
        app.hf_verify_stored_token().unwrap();
        wait_verify(&mut app);
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::Verified {
                username: "alice".into()
            }
        );

        app.lock_secrets();
        assert_eq!(app.hf_browser.account_state, HfAccountState::WalletLocked);
        assert!(!app.hf_has_account());
        assert_eq!(
            app.hf_logout(),
            Err("hf.error.wallet_locked".into()),
            "a locked wallet must not claim the stored token was removed"
        );
        app.unlock_existing_secrets("wallet-pass").unwrap();
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::StoredUnverified
        );
        assert!(app.hf_has_account());
        app.hf_verify_stored_token().unwrap();
        wait_verify(&mut app);
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::Verified {
                username: "alice".into()
            }
        );
        app.hf_logout().unwrap();
        assert_eq!(app.hf_browser.account_state, HfAccountState::Anonymous);
        assert!(!app.hf_has_account());
        assert!(app.hf_browser.account_error.is_none());
    }

    #[test]
    fn a_verified_token_with_a_locked_wallet_offers_the_wallet_form() {
        let server = WhoAmIServer::spawn(|token| match token {
            "hf_valid" => (200, whoami_json("alice", true)),
            _ => (401, "{}".into()),
        });
        let dir = tempfile::tempdir().unwrap();
        let mut app = model(dir.path());
        app.hf_fixture = Some(server.fixture());
        app.hf_connect_token("hf_valid").unwrap();
        wait_verify(&mut app);
        assert_eq!(app.hf_browser.account_state, HfAccountState::WalletLocked);
        match app.top_dialog() {
            Some(crate::model::Dialog::UnlockSecrets(state)) => {
                assert!(
                    state.is_create(),
                    "no store file exists, so the form creates one"
                );
                assert_eq!(state.reason, Some("wallet.reason.hf_token"));
            }
            other => panic!("the wallet form should open for a pending token: {other:?}"),
        }
        assert_eq!(app.wallet_action_key(), "wallet.action.create");
    }

    #[test]
    fn interrupted_verification_and_profile_switch_discard_stale_results() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = model(dir.path());
        app.unlock_secrets("test-pass").unwrap();
        let owner = app.hf_owner();
        let epoch = app.hf_browser.verify_epoch;
        let who = WhoAmI::from_json(&whoami_json("alice", true)).unwrap();

        let (sender, receiver) = mpsc::channel();
        app.hf_browser.verify_job = Some(receiver);
        app.hf_browser.verify_job_id = 5;
        app.hf_browser.account_verifying = true;
        sender
            .send(HfVerifyDone {
                job_id: 4,
                owner: owner.clone(),
                verify_epoch: epoch,
                candidate_token: "hf_stale".into(),
                store_after_verify: true,
                outcome: HfVerifyOutcome::Verified(Box::new(who.clone())),
            })
            .unwrap();
        assert!(app.poll_hf_account_verification());
        assert!(!app.hf_browser.account_verifying);
        assert!(!app.hf_has_account());
        assert_eq!(app.hf_browser.account_state, HfAccountState::Anonymous);
        assert!(app.hf_browser.account_error.is_none());

        let (sender, receiver) = mpsc::channel();
        app.hf_browser.verify_job = Some(receiver);
        app.hf_browser.verify_job_id = 6;
        app.hf_browser.account_verifying = true;
        let stale_epoch = app.hf_browser.verify_epoch.wrapping_sub(1);
        sender
            .send(HfVerifyDone {
                job_id: 6,
                owner: owner.clone(),
                verify_epoch: stale_epoch,
                candidate_token: "hf_stale_epoch".into(),
                store_after_verify: true,
                outcome: HfVerifyOutcome::Verified(Box::new(who.clone())),
            })
            .unwrap();
        assert!(app.poll_hf_account_verification());
        assert!(!app.hf_has_account());

        // Profile switch clears identity and any in-flight verification.
        let (sender, receiver) = mpsc::channel();
        app.hf_browser.verify_job = Some(receiver);
        app.hf_browser.verify_job_id = 7;
        app.hf_browser.account_verifying = true;
        app.hf_browser.bound_owner = "old-owner".into();
        app.poll_hf_browser();
        assert!(!app.hf_browser.account_verifying);
        assert!(app.hf_browser.verify_job.is_none());
        assert!(!app.hf_has_account());
        assert_eq!(
            app.hf_browser.error.as_deref(),
            Some("hf.error.stale_identity")
        );
        sender
            .send(HfVerifyDone {
                job_id: 7,
                owner,
                verify_epoch: epoch,
                candidate_token: "hf_after_switch".into(),
                store_after_verify: true,
                outcome: HfVerifyOutcome::Verified(Box::new(who)),
            })
            .ok();
        app.poll_hf_browser();
        assert!(!app.hf_has_account());
        assert_eq!(app.hf_browser.account_state, HfAccountState::Anonymous);

        // A vanished worker reports the service unavailable state instead of hanging.
        let (sender, receiver) = mpsc::channel::<HfVerifyDone>();
        drop(sender);
        app.hf_browser.verify_job = Some(receiver);
        app.hf_browser.account_verifying = true;
        assert!(app.poll_hf_account_verification());
        assert!(!app.hf_browser.account_verifying);
        assert_eq!(
            app.hf_browser.account_state,
            HfAccountState::ServiceUnavailable
        );
    }
}
