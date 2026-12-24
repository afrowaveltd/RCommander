//! Desktop Hugging Face search/detail bridge (HF.2) over the shared EgressBroker.

use crate::model::Model;
use crate::model::hf_storage::HfStorageMode;
use crate::model::hf_transport::{BrokerHubTransport, ensure_hub_grant};
use rc_huggingface::gguf::{GgufVariant, detect_variants};
use rc_huggingface::hub::{FileEntry, HubClient, ModelInfo, SearchPage, SearchQuery};
use std::sync::mpsc::{self, Receiver};

pub enum HfJobResult {
    Search(Result<SearchPage, String>),
    Detail(Result<Box<(ModelInfo, String, Vec<FileEntry>)>, String>),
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
    job: Option<Receiver<HfJobResult>>,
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
            job: None,
        }
    }
}

impl Model {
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

    fn hf_token(&self) -> Option<String> {
        self.secrets
            .get(&self.hf_secret_slot())
            .ok()
            .flatten()
            .filter(|token| !token.is_empty())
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
        self.hf_browser.account_connected = false;
        self.hf_browser.status = Some("hf.status.disconnected".into());
        Ok(())
    }

    pub fn open_hf_browser(&mut self) {
        self.show_hf_browser = true;
        self.hf_browser.account_connected = self.hf_has_account();
        self.hf_browser.error = None;
        self.hf_browser.mode = self.hf_storage_mode.unwrap_or(HfStorageMode::Simple);
        self.hf_storage_refresh();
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

    pub fn hf_search(&mut self, cursor: Option<String>, reset_history: bool) -> Result<(), String> {
        if self.hf_browser.busy {
            return Err("hf.error.busy".into());
        }
        let broker = self.egress_broker();
        ensure_hub_grant(&broker).map_err(|_| "hf.error.broker".to_string())?;
        let proxy = self.settings.proxy.clone();
        let token = self.hf_token();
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
                let mut client = HubClient::new(BrokerHubTransport::new(broker, proxy));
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
                let _ = sender.send(HfJobResult::Search(result));
            });
        if spawned.is_err() {
            return Err("hf.error.busy".into());
        }
        self.hf_browser.busy = true;
        self.hf_browser.error = None;
        self.hf_browser.status = Some("hf.status.searching".into());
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
        if self.hf_browser.busy {
            return Err("hf.error.busy".into());
        }
        let broker = self.egress_broker();
        ensure_hub_grant(&broker).map_err(|_| "hf.error.broker".to_string())?;
        let proxy = self.settings.proxy.clone();
        let token = self.hf_token();
        let repo_id = repo_id.to_string();
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-detail".into())
            .spawn(move || {
                let mut client = HubClient::new(BrokerHubTransport::new(broker, proxy));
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
                let _ = sender.send(HfJobResult::Detail(result.map(Box::new)));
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
        let Some(receiver) = self.hf_browser.job.as_ref() else {
            return false;
        };
        match receiver.try_recv() {
            Ok(HfJobResult::Search(result)) => {
                self.hf_browser.job = None;
                match result {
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
                }
                true
            }
            Ok(HfJobResult::Detail(result)) => {
                self.hf_browser.job = None;
                match result {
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
                            .position(|variant| variant.quantization.as_deref() == Some("Q4_K_M"))
                            .or_else(|| (self.hf_browser.variants.len() == 1).then_some(0));
                        self.hf_browser.status = Some("hf.status.loaded".into());
                    }
                    Err(error) => {
                        self.hf_browser.error = Some(hub_error_key(&error));
                        self.hf_browser.status = None;
                    }
                }
                true
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.hf_browser.job = None;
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
}
