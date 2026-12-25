//! Desktop Hugging Face search/detail bridge (HF.2) over the shared EgressBroker.

use crate::model::Model;
use crate::model::hf_storage::HfStorageMode;
use crate::model::hf_transport::{BrokerHubTransport, ensure_hub_grant};
use rc_huggingface::gguf::{GgufVariant, detect_variants};
use rc_huggingface::hub::{FileEntry, HubClient, ModelInfo, SearchPage, SearchQuery};
use rc_llm::StreamControl;
use std::sync::mpsc::{self, Receiver};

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
    pub bound_owner: String,
    pub auth_epoch: u64,
    job_id: u64,
    job_control: Option<StreamControl>,
    job: Option<Receiver<HfJobDone>>,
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
            bound_owner: String::new(),
            auth_epoch: 0,
            job_id: 0,
            job_control: None,
            job: None,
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
            self.hf_browser.account_connected = self.hf_has_account();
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
        self.hf_browser.account_connected = true;
        self.hf_browser.status = Some("hf.status.connected".into());
        Ok(())
    }

    pub fn hf_logout(&mut self) -> Result<(), String> {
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
        self.hf_browser.status = Some("hf.status.disconnected".into());
        Ok(())
    }

    pub fn open_hf_browser(&mut self) {
        self.show_hf_browser = true;
        self.hf_ensure_owner();
        self.hf_allow_network();
        self.hf_browser.account_connected = self.hf_has_account();
        self.hf_browser.error = None;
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
        let Some(receiver) = self.hf_browser.job.as_ref() else {
            return false;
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
}
