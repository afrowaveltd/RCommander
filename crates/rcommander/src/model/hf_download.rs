//! Desktop Hugging Face Download Manager (HF.3): review, background transfer,
//! pause/resume/cancel, restart recovery and portability/repair actions.
//!
//! All network transfer, hashing and recovery scans run on worker threads; the
//! render loop only consumes throttled progress events and updates state.

use crate::model::Model;
use crate::model::Side;
use crate::model::hf_storage::library_error_key;
use crate::model::hf_transport::{
    BrokerDownloadTransport, DownloadTransportConfig, download_grant_id, register_download_grant,
};
use rc_core::network::ProxySettings;
use rc_huggingface::download::{
    DownloadProgress, DownloadState, NetworkScope, ReceiptFile, ReceiptResult, RecoveryState,
    ReviewReceipt, TargetLockState, clear_foreign_target_lock, discard_staging,
    inspect_target_lock, list_receipts, recover_receipt, remove_receipt,
};
use rc_huggingface::library::{
    LibraryId, LocalStorageConfig, STAGING_DIR, read_descriptor, safe_join,
};
use rc_llm::StreamControl;
use rc_network::egress::{EgressBroker, OriginScope, Zone};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

/// Test-only local endpoint override (loopback fixture Hub/download server).
#[derive(Clone, Debug)]
pub struct HfFixture {
    pub base_url: String,
    pub origins: Vec<OriginScope>,
}

#[derive(Clone, Debug)]
pub struct HfDownloadReview {
    pub receipt_id: String,
    pub repo_id: String,
    pub commit: String,
    pub variant: String,
    pub files: Vec<ReceiptFile>,
    pub required_bytes: u64,
    /// Bytes already present in the library by size (hashed before trusted reuse).
    pub existing_bytes: u64,
    pub free_bytes: Option<u64>,
    pub free_after: Option<u64>,
    pub license: Option<String>,
    pub license_acknowledged: bool,
    pub target_name: String,
    pub target_root: PathBuf,
    pub staging_root: PathBuf,
    pub library_id: LibraryId,
    /// Files without an authoritative SHA-256 (integrity is labelled unknown).
    pub unverified_files: usize,
    /// Localized blocker key; `None` means the owner can start the download.
    pub blocker: Option<String>,
}

impl HfDownloadReview {
    pub fn can_start(&self) -> bool {
        self.blocker.is_none()
    }
}

#[derive(Clone, Debug)]
pub struct HfRecoveredJob {
    pub receipt_id: String,
    pub repo_id: String,
    pub commit: String,
    pub variant: String,
    pub library_name: String,
    pub library_root: PathBuf,
    pub required_bytes: u64,
    pub recovery: RecoveryState,
    pub files_expected: usize,
    pub files_verified: usize,
    pub verified_bytes: u64,
    pub staging_bytes: u64,
    pub lock: TargetLockState,
    pub destination: PathBuf,
    pub detail: Option<String>,
}

#[derive(Clone, Debug)]
pub struct HfDownloadJob {
    pub job_id: u64,
    pub receipt_id: String,
    pub repo_id: String,
    pub commit: String,
    pub variant: String,
    pub library_name: String,
    pub library_root: PathBuf,
    pub library_id: LibraryId,
    pub total_bytes: u64,
    pub file_count: usize,
    pub state: DownloadState,
    pub file_index: usize,
    pub file_path: String,
    pub transferred: u64,
    pub bytes_per_second: Option<f64>,
    pub eta_seconds: Option<u64>,
    pub detail: Option<String>,
    pub published: bool,
    pub verified: bool,
    pub completed_path: Option<PathBuf>,
    pub publish_only: bool,
}

pub enum HfDownloadOutcome {
    Download(Result<ReceiptResult, String>),
    Publish(Result<ReceiptResult, String>),
}

pub enum HfDownloadEvent {
    Progress {
        job_id: u64,
        owner: String,
        auth_epoch: u64,
        progress: DownloadProgress,
    },
    Finished {
        job_id: u64,
        owner: String,
        auth_epoch: u64,
        outcome: HfDownloadOutcome,
    },
    Recovered {
        scan_id: u64,
        owner: String,
        auth_epoch: u64,
        jobs: Vec<HfRecoveredJob>,
    },
}

/// Local download queue preference (absolute paths and settings stay local).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HfDownloadPrefs {
    pub version: u32,
    pub max_concurrent: u8,
}

impl Default for HfDownloadPrefs {
    fn default() -> Self {
        Self {
            version: 1,
            // One active transfer by default; the owner can raise it.
            max_concurrent: 1,
        }
    }
}

#[derive(Default)]
pub struct HfDownloadUi {
    pub review: Option<HfDownloadReview>,
    /// Focused job kept for compatibility with the review/register flow.
    pub job: Option<HfDownloadJob>,
    /// Whole queue in submission order (queued, active and recent jobs).
    pub jobs: Vec<HfDownloadJob>,
    pub recovered: Vec<HfRecoveredJob>,
    pub scanning: bool,
    pub message: Option<String>,
    pub error: Option<String>,
    /// Active transfer limit, loaded from local prefs (0 means default 1).
    pub max_concurrent: u8,
    /// Receipt ids whose foreign lock the owner explicitly confirmed to clear.
    pub confirmed_locks: Vec<String>,
    /// Recovered receipt awaiting the owner's explicit discard confirmation.
    pub pending_discard: Option<String>,
    /// Contextual explanation panel visibility (simple/advanced share it).
    pub show_help: bool,
    bound_owner: String,
    job_id: u64,
    auth_epoch: u64,
    job_sender: Option<Sender<HfDownloadEvent>>,
    job_receiver: Option<Receiver<HfDownloadEvent>>,
    controls: HashMap<u64, StreamControl>,
    receipts: HashMap<u64, ReviewReceipt>,
    pause_requested_jobs: Vec<u64>,
    cancel_requested_jobs: Vec<u64>,
    scan_id: u64,
    scan_receiver: Option<Receiver<HfDownloadEvent>>,
    active_receipt: Option<ReviewReceipt>,
    prefs_loaded: bool,
}

impl HfDownloadUi {
    pub fn bound_owner(&self) -> &str {
        &self.bound_owner
    }

    pub fn concurrency(&self) -> usize {
        self.max_concurrent.clamp(1, 4) as usize
    }

    pub fn active_jobs(&self) -> usize {
        self.controls.len()
    }

    pub fn queued_jobs(&self) -> usize {
        self.jobs
            .iter()
            .filter(|job| job.state == DownloadState::Queued)
            .count()
    }
}

fn download_budget(required: u64) -> u64 {
    required
        .saturating_add(required / 50)
        .saturating_add(2 * 1024 * 1024)
}

fn encode_path(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            segment
                .bytes()
                .map(|byte| match byte {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                        (byte as char).to_string()
                    }
                    other => format!("%{other:02X}"),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn file_url(base: &str, repo_id: &str, commit: &str, path: &str) -> String {
    format!(
        "{}/{}/resolve/{}/{}",
        base.trim_end_matches('/'),
        repo_id,
        commit,
        encode_path(path)
    )
}

fn receipt_urls(base: &str, receipt: &ReviewReceipt) -> Vec<(String, Option<String>)> {
    receipt
        .files
        .iter()
        .map(|file| {
            (
                file_url(base, &receipt.repo_id, &receipt.commit, &file.path),
                None,
            )
        })
        .collect()
}

fn new_receipt_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("hfdl-{nanos:x}")
}

fn make_transport(
    broker: Arc<EgressBroker>,
    receipt: &ReviewReceipt,
    proxy: ProxySettings,
    token: Option<String>,
    config: DownloadTransportConfig,
    fixture: Option<HfFixture>,
) -> Result<BrokerDownloadTransport, String> {
    if let Some(fixture) = fixture {
        let id = download_grant_id(&receipt.receipt_id);
        if !broker.grants().iter().any(|grant| grant.id == id) {
            register_download_grant(
                &broker,
                &id,
                receipt,
                fixture.origins,
                &[Zone::Loopback],
                &config,
            )?;
        }
        Ok(BrokerDownloadTransport::new(
            broker, id, proxy, token, config,
        ))
    } else {
        BrokerDownloadTransport::for_receipt(broker, receipt, proxy, token, config)
    }
}

impl Model {
    fn hf_download_base(&self) -> String {
        #[cfg(test)]
        if let Some(fixture) = &self.hf_fixture {
            return fixture.base_url.trim_end_matches('/').to_string();
        }
        rc_huggingface::hub::HUB_BASE.to_string()
    }

    #[cfg(test)]
    fn hf_download_fixture(&self) -> Option<HfFixture> {
        self.hf_fixture.clone()
    }

    #[cfg(not(test))]
    fn hf_download_fixture(&self) -> Option<HfFixture> {
        None
    }

    fn hf_download_identity(&mut self) {
        self.hf_download.auth_epoch = self.hf_download.auth_epoch.wrapping_add(1);
        self.hf_download.job_id = self.hf_download.job_id.wrapping_add(1);
        for control in self.hf_download.controls.values() {
            control.cancel();
        }
        self.hf_download.job_receiver = None;
        self.hf_download.job_sender = None;
        self.hf_download.controls.clear();
        self.hf_download.receipts.clear();
        self.hf_download.pause_requested_jobs.clear();
        self.hf_download.cancel_requested_jobs.clear();
        self.hf_download.scan_receiver = None;
        self.hf_download.scanning = false;
        self.hf_download.review = None;
        self.hf_download.job = None;
        self.hf_download.jobs.clear();
        self.hf_download.recovered.clear();
        self.hf_download.active_receipt = None;
        self.hf_download.confirmed_locks.clear();
        self.hf_download.pending_discard = None;
    }

    pub(crate) fn hf_download_identity_changed(&mut self) {
        let owner = self.hf_owner();
        if self.hf_download.bound_owner != owner {
            if !self.hf_download.bound_owner.is_empty() {
                self.hf_download_identity();
            }
            self.hf_download.bound_owner = owner;
        }
    }

    pub(crate) fn hf_download_reset_identity(&mut self) {
        self.hf_download_identity();
        self.hf_download.bound_owner = self.hf_owner();
    }

    /// Build the review for the selected Hub variant and destination library.
    pub fn hf_review_download(&mut self) -> Result<HfDownloadReview, String> {
        self.hf_ensure_owner();
        let info = self
            .hf_browser
            .info
            .clone()
            .ok_or_else(|| "hf.download.block.variant".to_string())?;
        let variant = self
            .hf_browser
            .selected_variant
            .and_then(|index| self.hf_browser.variants.get(index).cloned())
            .ok_or_else(|| "hf.download.block.variant".to_string())?;
        let target_name = self
            .hf_browser
            .selected_target
            .clone()
            .ok_or_else(|| "hf.download.block.target".to_string())?;
        let config = self.hf_storage_load()?;
        let library = config
            .libraries
            .iter()
            .find(|library| library.name == target_name)
            .ok_or_else(|| "hf.download.block.target".to_string())?
            .clone();

        let mut files: Vec<ReceiptFile> = Vec::new();
        let entries = variant.shards.iter().chain(variant.projector.iter());
        for entry in entries {
            let sha256 = entry
                .lfs_sha256
                .clone()
                .or_else(|| entry.oid.clone().filter(|oid| oid.starts_with("sha256:")));
            files.push(ReceiptFile {
                path: entry.path.clone(),
                size: entry.size.max(entry.lfs_size.unwrap_or(0)),
                sha256,
            });
        }
        if files.is_empty() {
            return Err("hf.download.block.variant".into());
        }
        let required_bytes: u64 = files.iter().map(|file| file.size).sum();
        let unverified_files = files.iter().filter(|file| file.sha256.is_none()).count();
        let mut existing_bytes = 0u64;
        if library.root.is_dir() {
            for file in &files {
                if let Ok(path) = safe_join(&library.root, &file.path)
                    && std::fs::metadata(&path)
                        .is_ok_and(|meta| meta.is_file() && meta.len() == file.size)
                {
                    existing_bytes += file.size;
                }
            }
        }
        let view = self
            .hf_storage
            .views
            .iter()
            .find(|view| view.name == target_name);
        let free_bytes = view.and_then(|view| view.free_bytes);
        let missing_bytes = required_bytes.saturating_sub(existing_bytes);
        let free_after = free_bytes.map(|free| free.saturating_sub(missing_bytes));

        let resolved = config.resolve_target(Some(&target_name), None, free_bytes, missing_bytes);
        let (library_id, target_root, staging_root, storage_blocker) = match resolved {
            Ok(resolved) => (
                resolved.library_id,
                resolved.root,
                resolved.staging_root,
                None,
            ),
            Err(error) => (
                library.library_id.clone(),
                library.root.clone(),
                library.root.join(STAGING_DIR),
                Some(library_error_key(&error).to_string()),
            ),
        };
        let license = info.license.clone();
        let license_acknowledged = self.hf_browser.terms_accepted;
        let needs_account = (info.gated || info.private) && !self.hf_has_account();
        if needs_account {
            self.hf_browser.account_state = if self.secrets_exist() && !self.secrets_unlocked() {
                crate::model::hf_browser::HfAccountState::WalletLocked
            } else {
                crate::model::hf_browser::HfAccountState::TokenMissing
            };
        }
        let blocker = if needs_account {
            Some("hf.download.block.auth".to_string())
        } else if storage_blocker.is_some() {
            storage_blocker
        } else if license.is_some() && !license_acknowledged {
            Some("hf.download.block.license".to_string())
        } else {
            None
        };
        let receipt_id = self
            .hf_download
            .review
            .as_ref()
            .filter(|review| {
                review.repo_id == info.id
                    && review.commit == info.sha
                    && review.variant == variant.name
                    && review.target_name == target_name
            })
            .map(|review| review.receipt_id.clone())
            .unwrap_or_else(new_receipt_id);
        let review = HfDownloadReview {
            receipt_id,
            repo_id: info.id,
            commit: info.sha,
            variant: variant.name,
            files,
            required_bytes,
            existing_bytes,
            free_bytes,
            free_after,
            license,
            license_acknowledged,
            target_name,
            target_root,
            staging_root,
            library_id,
            unverified_files,
            blocker,
        };
        self.hf_download.review = Some(review.clone());
        Ok(review)
    }

    fn hf_download_prefs_path(&self) -> PathBuf {
        self.config_dir().join("hf_download.json")
    }

    fn hf_download_reload_prefs(&mut self) {
        if self.hf_download.prefs_loaded {
            return;
        }
        let prefs = std::fs::read(self.hf_download_prefs_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<HfDownloadPrefs>(&bytes).ok())
            .unwrap_or_default();
        self.hf_download.max_concurrent = prefs.max_concurrent.clamp(1, 4);
        self.hf_download.prefs_loaded = true;
    }

    /// Change how many transfers may run at once (1..=4, default 1) and start
    /// queued work when the limit allows it.
    pub fn hf_download_set_concurrency(&mut self, value: u8) -> Result<(), String> {
        self.hf_download_reload_prefs();
        let value = value.clamp(1, 4);
        let prefs = HfDownloadPrefs {
            version: 1,
            max_concurrent: value,
        };
        let path = self.hf_download_prefs_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| "hf.download.err.prefs".to_string())?;
        }
        let bytes =
            serde_json::to_vec_pretty(&prefs).map_err(|_| "hf.download.err.prefs".to_string())?;
        std::fs::write(&path, bytes).map_err(|_| "hf.download.err.prefs".to_string())?;
        self.hf_download.max_concurrent = value;
        self.pump_queue();
        Ok(())
    }

    /// Shared remaining disk demand of every non-terminal job in one library.
    fn hf_download_queue_demand(&self, library_id: &LibraryId, exclude_job: Option<u64>) -> u64 {
        self.hf_download
            .jobs
            .iter()
            .filter(|job| {
                Some(job.job_id) != exclude_job
                    && job.library_id == *library_id
                    && !job.state.is_terminal()
                    && job.state != DownloadState::Paused
            })
            .map(|job| job.total_bytes.saturating_sub(job.transferred))
            .sum()
    }

    fn hf_download_budget_ok(
        &self,
        library_id: &LibraryId,
        root: &Path,
        additional: u64,
        exclude_job: Option<u64>,
    ) -> Result<(), String> {
        let demand = self
            .hf_download_queue_demand(library_id, exclude_job)
            .saturating_add(additional);
        if let Some(space) = rc_core::drive::free_space(root)
            && space.available < demand
        {
            return Err("hf.download.block.queue_space".into());
        }
        Ok(())
    }

    fn sync_focus_job(&mut self, job_id: u64) {
        if self
            .hf_download
            .job
            .as_ref()
            .is_some_and(|job| job.job_id == job_id)
            && let Some(updated) = self
                .hf_download
                .jobs
                .iter()
                .find(|job| job.job_id == job_id)
                .cloned()
        {
            self.hf_download.job = Some(updated);
        }
    }

    fn update_job(&mut self, job_id: u64, update: impl FnOnce(&mut HfDownloadJob)) {
        if let Some(job) = self
            .hf_download
            .jobs
            .iter_mut()
            .find(|job| job.job_id == job_id)
        {
            update(job);
        }
        self.sync_focus_job(job_id);
    }

    /// Explicit owner approval: start (or stop) building a review is not enough;
    /// the Download button calls this after the review is visible.
    pub fn hf_download_start(&mut self) -> Result<(), String> {
        self.hf_ensure_owner();
        self.hf_allow_network();
        self.hf_download_reload_prefs();
        let mut review = match self.hf_download.review.clone() {
            Some(review) => review,
            None => self.hf_review_download()?,
        };
        if self
            .hf_download
            .jobs
            .iter()
            .any(|job| job.receipt_id == review.receipt_id)
        {
            review.receipt_id = new_receipt_id();
            self.hf_download.review = Some(review.clone());
        }
        if let Some(blocker) = review.blocker.clone() {
            self.hf_download.error = Some(blocker.clone());
            return Err(blocker);
        }
        if self
            .hf_download
            .jobs
            .iter()
            .any(|job| job.receipt_id == review.receipt_id && !job.state.is_terminal())
        {
            return Err("hf.error.busy".into());
        }
        let remaining = review.required_bytes.saturating_sub(review.existing_bytes);
        if let Err(key) =
            self.hf_download_budget_ok(&review.library_id, &review.target_root, remaining, None)
        {
            self.hf_download.error = Some(key.clone());
            return Err(key);
        }
        let base = self.hf_download_base();
        let receipt = ReviewReceipt {
            version: 1,
            receipt_id: review.receipt_id.clone(),
            owner: self.hf_owner(),
            operation: "hf.download".into(),
            repo_id: review.repo_id.clone(),
            commit: review.commit.clone(),
            variant: review.variant.clone(),
            files: review.files.clone(),
            license: review.license.clone(),
            license_acknowledged: review.license_acknowledged,
            library_id: review.library_id.clone(),
            destination_root: review.target_root.to_string_lossy().to_string(),
            required_bytes: review.required_bytes,
            expected_free_after: review.free_after,
            network: NetworkScope {
                origins: vec![base],
                max_bytes: download_budget(review.required_bytes),
                purpose: "download reviewed model files".into(),
            },
            created_at: chrono::Local::now().timestamp(),
            result: None,
        };
        receipt.validate().map_err(|error| error.to_string())?;
        receipt
            .save(&review.target_root)
            .map_err(|error| error.to_string())?;
        self.hf_download.job_id = self.hf_download.job_id.wrapping_add(1);
        let job_id = self.hf_download.job_id;
        let job = HfDownloadJob {
            job_id,
            receipt_id: receipt.receipt_id.clone(),
            repo_id: receipt.repo_id.clone(),
            commit: receipt.commit.clone(),
            variant: receipt.variant.clone(),
            library_name: review.target_name.clone(),
            library_root: review.target_root.clone(),
            library_id: review.library_id.clone(),
            total_bytes: receipt.required_bytes,
            file_count: receipt.files.len(),
            state: DownloadState::Queued,
            file_index: 0,
            file_path: String::new(),
            transferred: review.existing_bytes,
            bytes_per_second: None,
            eta_seconds: None,
            detail: None,
            published: false,
            verified: false,
            completed_path: None,
            publish_only: false,
        };
        self.hf_download.jobs.push(job.clone());
        self.hf_download.job = Some(job);
        self.hf_download.active_receipt = Some(receipt.clone());
        self.hf_download.error = None;
        self.pump_queue();
        let state = self
            .hf_download
            .jobs
            .iter()
            .find(|job| job.job_id == job_id)
            .map(|job| job.state);
        self.hf_download.message = Some(if state == Some(DownloadState::Queued) {
            "hf.download.status.queued".into()
        } else {
            "hf.download.status.started".into()
        });
        Ok(())
    }

    fn spawn_download_worker(
        &mut self,
        job_id: u64,
        receipt: ReviewReceipt,
        library_root: PathBuf,
        staging_root: PathBuf,
        urls: Vec<(String, Option<String>)>,
        publish_only: Option<()>,
    ) -> Result<(), String> {
        if self.hf_download.job_sender.is_none() {
            let (sender, receiver) = mpsc::channel();
            self.hf_download.job_sender = Some(sender);
            self.hf_download.job_receiver = Some(receiver);
        }
        let sender = self
            .hf_download
            .job_sender
            .clone()
            .ok_or_else(|| "hf.error.busy".to_string())?;
        let broker = self.egress_broker();
        let proxy = self.settings.proxy.clone();
        let token = self.hf_token();
        let config = DownloadTransportConfig::default();
        let fixture = self.hf_download_fixture();
        let owner = self.hf_owner();
        let auth_epoch = self.hf_download.auth_epoch;
        let control = StreamControl::default();
        self.hf_download.controls.insert(job_id, control.clone());
        self.hf_download.receipts.insert(job_id, receipt.clone());
        let spawned = std::thread::Builder::new()
            .name("rc-hf-download".into())
            .spawn(move || {
                let owner_event = owner.clone();
                if publish_only.is_some() {
                    let mut receipt = receipt;
                    let outcome = recover_receipt(&mut receipt, &library_root, &staging_root)
                        .and_then(|_| {
                            if receipt.complete(&library_root) {
                                Ok(ReceiptResult {
                                    state: DownloadState::Completed,
                                    transferred_bytes: receipt
                                        .result
                                        .as_ref()
                                        .map_or(0, |result| result.transferred_bytes),
                                    verified: true,
                                    published: true,
                                    completed_at: Some(chrono::Local::now().timestamp()),
                                    detail: None,
                                })
                            } else {
                                Err(rc_huggingface::download::DownloadError::LengthMismatch)
                            }
                        })
                        .map_err(|error| error.to_string());
                    let _ = sender.send(HfDownloadEvent::Finished {
                        job_id,
                        owner: owner_event,
                        auth_epoch,
                        outcome: HfDownloadOutcome::Publish(outcome),
                    });
                    return;
                }
                let mut transport =
                    match make_transport(broker, &receipt, proxy, token, config, fixture) {
                        Ok(transport) => transport,
                        Err(error) => {
                            let _ = sender.send(HfDownloadEvent::Finished {
                                job_id,
                                owner: owner_event,
                                auth_epoch,
                                outcome: HfDownloadOutcome::Download(Err(error)),
                            });
                            return;
                        }
                    };
                let mut receipt = receipt;
                let progress_sender = sender.clone();
                let progress_owner = owner.clone();
                let mut last_sent = Instant::now() - Duration::from_secs(1);
                let mut last_bytes = 0u64;
                let mut last_state: Option<DownloadState> = None;
                let outcome = rc_huggingface::download::download_receipt(
                    &mut transport,
                    &mut receipt,
                    &library_root,
                    &staging_root,
                    &urls,
                    &control,
                    &mut |progress| {
                        let now = Instant::now();
                        let state_changed = last_state != Some(progress.state);
                        let bytes_gap = progress.total_done.abs_diff(last_bytes) >= 256 * 1024;
                        if state_changed
                            || bytes_gap
                            || now.duration_since(last_sent) >= Duration::from_millis(200)
                        {
                            last_state = Some(progress.state);
                            last_bytes = progress.total_done;
                            last_sent = now;
                            let _ = progress_sender.send(HfDownloadEvent::Progress {
                                job_id,
                                owner: progress_owner.clone(),
                                auth_epoch,
                                progress,
                            });
                        }
                    },
                )
                .map_err(|error| error.to_string());
                let _ = sender.send(HfDownloadEvent::Finished {
                    job_id,
                    owner: owner_event,
                    auth_epoch,
                    outcome: HfDownloadOutcome::Download(outcome),
                });
            });
        if spawned.is_err() {
            self.hf_download.controls.remove(&job_id);
            self.hf_download.receipts.remove(&job_id);
            if self.hf_download.controls.is_empty() {
                self.hf_download.job_sender = None;
                self.hf_download.job_receiver = None;
            }
            return Err("hf.error.busy".into());
        }
        Ok(())
    }

    /// Start queued jobs in submission order while slots and the shared library
    /// disk budget allow it. Blocked jobs stay queued with a safe reason.
    fn pump_queue(&mut self) {
        self.hf_download_reload_prefs();
        let limit = self.hf_download.concurrency();
        if self.hf_download.controls.is_empty()
            && !self
                .hf_download
                .jobs
                .iter()
                .any(|job| job.state == DownloadState::Queued)
        {
            return;
        }
        loop {
            if self.hf_download.controls.len() >= limit {
                return;
            }
            let Some(candidate) = self
                .hf_download
                .jobs
                .iter()
                .find(|job| job.state == DownloadState::Queued)
                .cloned()
            else {
                return;
            };
            let receipt = match ReviewReceipt::load(&candidate.library_root, &candidate.receipt_id)
            {
                Ok(receipt) => receipt,
                Err(_) => {
                    let (_, root, _) = match self.resolve_receipt_library_from_disk(
                        &candidate.receipt_id,
                        &candidate.library_root,
                    ) {
                        Ok(resolved) => resolved,
                        Err(key) => {
                            self.update_job(candidate.job_id, |job| {
                                job.state = DownloadState::WaitingForStorage;
                                job.detail = Some(key);
                            });
                            continue;
                        }
                    };
                    match ReviewReceipt::load(&root, &candidate.receipt_id) {
                        Ok(receipt) => receipt,
                        Err(_) => {
                            self.update_job(candidate.job_id, |job| {
                                job.state = DownloadState::WaitingForStorage;
                                job.detail = Some("hf.download.block.target".into());
                            });
                            continue;
                        }
                    }
                }
            };
            let (library_name, root, staging) = match self.resolve_receipt_library(&receipt) {
                Ok(resolved) => resolved,
                Err(key) => {
                    self.update_job(candidate.job_id, |job| {
                        job.state = DownloadState::WaitingForStorage;
                        job.detail = Some(key);
                    });
                    continue;
                }
            };
            let remaining = candidate.total_bytes.saturating_sub(candidate.transferred);
            if let Err(key) = self.hf_download_budget_ok(
                &receipt.library_id,
                &root,
                remaining,
                Some(candidate.job_id),
            ) {
                self.update_job(candidate.job_id, |job| {
                    job.state = DownloadState::WaitingForStorage;
                    job.detail = Some(key);
                });
                continue;
            }
            let base = self.hf_download_base();
            let urls = if candidate.publish_only {
                Vec::new()
            } else {
                receipt_urls(&base, &receipt)
            };
            let publish_only = candidate.publish_only.then_some(());
            self.update_job(candidate.job_id, |job| {
                job.state = if publish_only.is_some() {
                    DownloadState::Publishing
                } else {
                    DownloadState::Preparing
                };
                job.library_name = library_name;
                job.library_root = root.clone();
                job.library_id = receipt.library_id.clone();
                job.detail = None;
            });
            if let Err(key) = self.spawn_download_worker(
                candidate.job_id,
                receipt,
                root,
                staging,
                urls,
                publish_only,
            ) {
                self.update_job(candidate.job_id, |job| {
                    job.state = DownloadState::Failed;
                    job.detail = Some(key);
                });
                return;
            }
        }
    }

    fn focused_job_id(&self) -> Option<u64> {
        self.hf_download.job.as_ref().map(|job| job.job_id)
    }

    pub fn hf_download_pause_job(&mut self, job_id: u64) -> bool {
        let Some(job) = self
            .hf_download
            .jobs
            .iter()
            .find(|job| job.job_id == job_id)
            .cloned()
        else {
            return false;
        };
        if job.state.is_terminal() {
            return false;
        }
        if let Some(control) = self.hf_download.controls.get(&job_id) {
            if !self.hf_download.pause_requested_jobs.contains(&job_id) {
                self.hf_download.pause_requested_jobs.push(job_id);
            }
            control.cancel();
        }
        self.update_job(job_id, |job| {
            job.state = DownloadState::Paused;
            job.detail = Some("hf.download.status.paused".into());
        });
        true
    }

    pub fn hf_download_pause(&mut self) -> bool {
        self.focused_job_id()
            .is_some_and(|job_id| self.hf_download_pause_job(job_id))
    }

    pub fn hf_download_cancel_job(&mut self, job_id: u64) -> bool {
        let Some(job) = self
            .hf_download
            .jobs
            .iter()
            .find(|job| job.job_id == job_id)
            .cloned()
        else {
            return false;
        };
        if let Some(control) = self.hf_download.controls.get(&job_id) {
            if !self.hf_download.cancel_requested_jobs.contains(&job_id) {
                self.hf_download.cancel_requested_jobs.push(job_id);
            }
            control.cancel();
            return true;
        }
        self.cleanup_download_receipt(&job.receipt_id, &job.library_root);
        self.hf_download.jobs.retain(|item| item.job_id != job_id);
        self.hf_download.receipts.remove(&job_id);
        if self.focused_job_id() == Some(job_id) {
            self.hf_download.job = None;
            self.hf_download.active_receipt = None;
        }
        self.hf_download.message = Some("hf.download.status.cancelled".into());
        self.pump_queue();
        true
    }

    pub fn hf_download_cancel(&mut self) -> bool {
        self.focused_job_id()
            .is_some_and(|job_id| self.hf_download_cancel_job(job_id))
    }

    fn cleanup_download_receipt(&mut self, receipt_id: &str, library_root: &Path) {
        if let Ok(receipt) = ReviewReceipt::load(library_root, receipt_id) {
            let _ = discard_staging(&receipt, &library_root.join(STAGING_DIR));
        }
        let _ = remove_receipt(library_root, receipt_id);
        self.hf_download
            .recovered
            .retain(|job| job.receipt_id != receipt_id);
    }

    fn resolve_receipt_library(
        &self,
        receipt: &ReviewReceipt,
    ) -> Result<(String, PathBuf, PathBuf), String> {
        let config = LocalStorageConfig::load(&self.hf_storage_config_path())
            .map_err(|error| library_error_key(&error).to_string())?;
        let library = config
            .libraries
            .iter()
            .find(|library| library.library_id == receipt.library_id)
            .ok_or_else(|| "hf.download.block.target".to_string())?;
        let resolved = config
            .resolve_target(Some(&library.name), None, None, 0)
            .map_err(|error| library_error_key(&error).to_string())?;
        Ok((library.name.clone(), resolved.root, resolved.staging_root))
    }

    fn resolve_receipt_library_from_disk(
        &self,
        receipt_id: &str,
        fallback_root: &Path,
    ) -> Result<(String, PathBuf, PathBuf), String> {
        if let Ok(receipt) = ReviewReceipt::load(fallback_root, receipt_id) {
            return self.resolve_receipt_library(&receipt);
        }
        let config = LocalStorageConfig::load(&self.hf_storage_config_path())
            .map_err(|error| library_error_key(&error).to_string())?;
        for library in &config.libraries {
            if let Ok(receipt) = ReviewReceipt::load(&library.root, receipt_id) {
                return self.resolve_receipt_library(&receipt);
            }
        }
        Err("hf.download.block.target".into())
    }

    /// Resume one job from the queue or a paused/failed row.
    pub fn hf_download_resume_job(&mut self, job_id: u64) -> Result<(), String> {
        self.hf_ensure_owner();
        self.hf_allow_network();
        self.hf_download_reload_prefs();
        if self.hf_download.controls.contains_key(&job_id) {
            return Err("hf.error.busy".into());
        }
        let Some(job) = self
            .hf_download
            .jobs
            .iter()
            .find(|job| job.job_id == job_id)
            .cloned()
        else {
            return Err("hf.download.block.no_job".into());
        };
        let receipt = match ReviewReceipt::load(&job.library_root, &job.receipt_id) {
            Ok(receipt) => receipt,
            Err(error) => {
                match self.resolve_receipt_library_from_disk(&job.receipt_id, &job.library_root) {
                    Ok((_, root, _)) => {
                        ReviewReceipt::load(&root, &job.receipt_id).map_err(|e| e.to_string())?
                    }
                    Err(key) => {
                        let _ = error;
                        self.update_job(job_id, |job| {
                            job.state = DownloadState::WaitingForStorage;
                            job.detail = Some(key.clone());
                        });
                        self.hf_download.error = Some(key.clone());
                        return Err(key);
                    }
                }
            }
        };
        let (library_name, root, staging) = match self.resolve_receipt_library(&receipt) {
            Ok(resolved) => resolved,
            Err(key) => {
                self.update_job(job_id, |job| {
                    job.state = DownloadState::WaitingForStorage;
                    job.detail = Some(key.clone());
                });
                self.hf_download.error = Some(key.clone());
                return Err(key);
            }
        };
        let remaining = job.total_bytes.saturating_sub(job.transferred);
        if let Err(key) =
            self.hf_download_budget_ok(&receipt.library_id, &root, remaining, Some(job_id))
        {
            self.update_job(job_id, |job| {
                job.state = DownloadState::WaitingForStorage;
                job.detail = Some(key.clone());
            });
            self.hf_download.error = Some(key.clone());
            return Err(key);
        }
        self.hf_download.job = Some(job.clone());
        self.hf_download.active_receipt = Some(receipt.clone());
        self.hf_download.error = None;
        self.update_job(job_id, |job| {
            job.state = DownloadState::Queued;
            job.detail = None;
            job.library_name = library_name;
            job.library_root = root.clone();
            job.library_id = receipt.library_id.clone();
        });
        let _ = staging;
        self.pump_queue();
        let state = self
            .hf_download
            .jobs
            .iter()
            .find(|job| job.job_id == job_id)
            .map(|job| job.state);
        self.hf_download.message = Some(if state == Some(DownloadState::Queued) {
            "hf.download.status.queued".into()
        } else {
            "hf.download.status.resumed".into()
        });
        Ok(())
    }

    /// Resume the focused job.
    pub fn hf_download_resume(&mut self) -> Result<(), String> {
        if let Some(job_id) = self.focused_job_id() {
            return self.hf_download_resume_job(job_id);
        }
        if let Some(receipt) = self.hf_download.active_receipt.clone() {
            self.hf_download.job_id = self.hf_download.job_id.wrapping_add(1);
            let job_id = self.hf_download.job_id;
            self.hf_download.jobs.push(HfDownloadJob {
                job_id,
                receipt_id: receipt.receipt_id.clone(),
                repo_id: receipt.repo_id.clone(),
                commit: receipt.commit.clone(),
                variant: receipt.variant.clone(),
                library_name: String::new(),
                library_root: PathBuf::new(),
                library_id: receipt.library_id.clone(),
                total_bytes: receipt.required_bytes,
                file_count: receipt.files.len(),
                state: DownloadState::Queued,
                file_index: 0,
                file_path: String::new(),
                transferred: 0,
                bytes_per_second: None,
                eta_seconds: None,
                detail: None,
                published: false,
                verified: false,
                completed_path: None,
                publish_only: false,
            });
            self.hf_download.job = Some(self.hf_download.jobs.last().unwrap().clone());
            return self.hf_download_resume_job(job_id);
        }
        Err("hf.download.block.no_job".into())
    }

    /// Resume a recovered job selected from the recovery list.
    pub fn hf_download_resume_recovered(&mut self, receipt_id: &str) -> Result<(), String> {
        let Some(recovered) = self
            .hf_download
            .recovered
            .iter()
            .find(|job| job.receipt_id == receipt_id)
            .cloned()
        else {
            return Err("hf.download.block.no_job".into());
        };
        let receipt =
            ReviewReceipt::load(&recovered.library_root, receipt_id).map_err(|e| e.to_string())?;
        self.hf_download.job_id = self.hf_download.job_id.wrapping_add(1);
        let job_id = self.hf_download.job_id;
        let job = HfDownloadJob {
            job_id,
            receipt_id: receipt.receipt_id.clone(),
            repo_id: receipt.repo_id.clone(),
            commit: receipt.commit.clone(),
            variant: receipt.variant.clone(),
            library_name: recovered.library_name.clone(),
            library_root: recovered.library_root.clone(),
            library_id: receipt.library_id.clone(),
            total_bytes: receipt.required_bytes,
            file_count: receipt.files.len(),
            state: DownloadState::Queued,
            file_index: 0,
            file_path: String::new(),
            transferred: recovered.verified_bytes,
            bytes_per_second: None,
            eta_seconds: None,
            detail: None,
            published: false,
            verified: false,
            completed_path: None,
            publish_only: false,
        };
        self.hf_download.jobs.push(job.clone());
        self.hf_download.job = Some(job);
        self.hf_download.active_receipt = Some(receipt);
        self.hf_download_resume_job(job_id)
    }

    /// Finish an interrupted publication without any network exchange.
    pub fn hf_download_resume_publish(&mut self, receipt_id: &str) -> Result<(), String> {
        self.hf_allow_network();
        self.hf_download_reload_prefs();
        let recovered = self
            .hf_download
            .recovered
            .iter()
            .find(|job| job.receipt_id == receipt_id)
            .cloned();
        let (library_name, root) = if let Some(recovered) = &recovered {
            (
                recovered.library_name.clone(),
                recovered.library_root.clone(),
            )
        } else if let Some(job) = self.hf_download.job.clone() {
            let (name, root, _) =
                self.resolve_receipt_library_from_disk(receipt_id, &job.library_root)?;
            (name, root)
        } else {
            return Err("hf.download.block.no_job".into());
        };
        let receipt = ReviewReceipt::load(&root, receipt_id).map_err(|e| e.to_string())?;
        if self
            .hf_download
            .jobs
            .iter()
            .any(|job| job.receipt_id == receipt_id && job.publish_only && !job.state.is_terminal())
        {
            return Err("hf.error.busy".into());
        }
        self.hf_download.job_id = self.hf_download.job_id.wrapping_add(1);
        let job_id = self.hf_download.job_id;
        let job = HfDownloadJob {
            job_id,
            receipt_id: receipt.receipt_id.clone(),
            repo_id: receipt.repo_id.clone(),
            commit: receipt.commit.clone(),
            variant: receipt.variant.clone(),
            library_name,
            library_root: root,
            library_id: receipt.library_id.clone(),
            total_bytes: receipt.required_bytes,
            file_count: receipt.files.len(),
            state: DownloadState::Queued,
            file_index: receipt.files.len().saturating_sub(1),
            file_path: String::new(),
            transferred: receipt.required_bytes,
            bytes_per_second: None,
            eta_seconds: Some(0),
            detail: None,
            published: false,
            verified: false,
            completed_path: None,
            publish_only: true,
        };
        self.hf_download.jobs.push(job.clone());
        self.hf_download.job = Some(job);
        self.hf_download.active_receipt = Some(receipt);
        self.hf_download.message = Some("hf.download.status.publishing".into());
        self.hf_download.error = None;
        self.pump_queue();
        Ok(())
    }

    /// Enqueue every resumable recovered receipt (and publish-pending ones) in
    /// submission order; the queue starts them within the concurrency limit and
    /// shared library disk budget. Foreign/malformed locks are left for explicit
    /// owner confirmation.
    pub fn hf_download_resume_all_recovered(&mut self) -> Result<usize, String> {
        self.hf_ensure_owner();
        self.hf_allow_network();
        self.hf_download_reload_prefs();
        let recovered = self.hf_download.recovered.clone();
        let mut queued = 0usize;
        for recovered in recovered {
            if self
                .hf_download
                .jobs
                .iter()
                .any(|job| job.receipt_id == recovered.receipt_id && !job.state.is_terminal())
            {
                continue;
            }
            if matches!(
                recovered.lock,
                TargetLockState::Foreign { .. } | TargetLockState::LegacyOrMalformed
            ) {
                continue;
            }
            let Ok(receipt) = ReviewReceipt::load(&recovered.library_root, &recovered.receipt_id)
            else {
                continue;
            };
            let publish_only = recovered.recovery == RecoveryState::PublishPending;
            if recovered.recovery != RecoveryState::Resumable && !publish_only {
                continue;
            }
            self.hf_download.job_id = self.hf_download.job_id.wrapping_add(1);
            let job_id = self.hf_download.job_id;
            self.hf_download.jobs.push(HfDownloadJob {
                job_id,
                receipt_id: receipt.receipt_id.clone(),
                repo_id: receipt.repo_id.clone(),
                commit: receipt.commit.clone(),
                variant: receipt.variant.clone(),
                library_name: recovered.library_name.clone(),
                library_root: recovered.library_root.clone(),
                library_id: receipt.library_id.clone(),
                total_bytes: receipt.required_bytes,
                file_count: receipt.files.len(),
                state: DownloadState::Queued,
                file_index: 0,
                file_path: String::new(),
                transferred: if publish_only {
                    receipt.required_bytes
                } else {
                    recovered.verified_bytes
                },
                bytes_per_second: None,
                eta_seconds: None,
                detail: None,
                published: false,
                verified: false,
                completed_path: None,
                publish_only,
            });
            queued += 1;
        }
        if queued > 0 {
            if self.hf_download.job.is_none() {
                self.hf_download.job = self.hf_download.jobs.last().cloned();
            }
            self.hf_download.message = Some("hf.download.status.queue_resumed".into());
            self.pump_queue();
        }
        Ok(queued)
    }

    /// Explicit owner action: discard a recovered/staged receipt's partial files
    /// and record. Never deletes published model files.
    pub fn hf_download_discard(&mut self, receipt_id: &str, library_root: &Path) {
        self.cleanup_download_receipt(receipt_id, library_root);
        self.hf_download
            .jobs
            .retain(|job| job.receipt_id != receipt_id);
        if self
            .hf_download
            .job
            .as_ref()
            .is_some_and(|job| job.receipt_id == receipt_id)
        {
            self.hf_download.job = None;
            self.hf_download.active_receipt = None;
        }
        self.hf_download.message = Some("hf.download.status.discarded".into());
        self.pump_queue();
    }

    /// Clear a foreign/malformed staging lock only after the owner explicitly
    /// confirmed the other computer is not writing.
    pub fn hf_download_clear_lock(
        &mut self,
        receipt_id: &str,
        library_root: &Path,
    ) -> Result<usize, String> {
        let confirmed = self
            .hf_download
            .confirmed_locks
            .iter()
            .any(|id| id == receipt_id);
        let receipt =
            ReviewReceipt::load(library_root, receipt_id).map_err(|error| error.to_string())?;
        let removed =
            clear_foreign_target_lock(&receipt, &library_root.join(STAGING_DIR), confirmed)
                .map_err(|error| match error {
                    rc_huggingface::download::DownloadError::ConfirmationRequired => {
                        "hf.download.err.confirm_lock".to_string()
                    }
                    rc_huggingface::download::DownloadError::AlreadyInProgress => {
                        "hf.download.err.live_lock".to_string()
                    }
                    other => other.to_string(),
                })?;
        self.hf_download
            .confirmed_locks
            .retain(|id| id != receipt_id);
        self.hf_download.message = Some("hf.download.status.lock_cleared".into());
        Ok(removed)
    }

    /// Scan configured libraries in the background for persisted receipts and
    /// reconcile them against real files, locks and the portable descriptor.
    pub fn hf_download_scan(&mut self) {
        self.hf_ensure_owner();
        let config = match self.hf_storage_load() {
            Ok(config) => config,
            Err(error) => {
                self.hf_download.error = Some(error);
                return;
            }
        };
        let owner = self.hf_owner();
        let auth_epoch = self.hf_download.auth_epoch;
        self.hf_download.scan_id = self.hf_download.scan_id.wrapping_add(1);
        let scan_id = self.hf_download.scan_id;
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-recovery".into())
            .spawn(move || {
                let mut jobs = Vec::new();
                for library in config.libraries {
                    if !library.root.is_dir() {
                        continue;
                    }
                    let Ok(descriptor) = read_descriptor(&library.root) else {
                        continue;
                    };
                    if descriptor.library_id != library.library_id {
                        continue;
                    }
                    let Ok(receipts) = list_receipts(&library.root) else {
                        continue;
                    };
                    for receipt in receipts {
                        if receipt.owner != owner || receipt.library_id != library.library_id {
                            continue;
                        }
                        let staging = library.root.join(STAGING_DIR);
                        let report = receipt.reconcile_full(&library.root, &staging);
                        let lock = inspect_target_lock(&receipt, &staging);
                        let destination = receipt
                            .files
                            .first()
                            .and_then(|file| safe_join(&library.root, &file.path).ok())
                            .unwrap_or_else(|| library.root.clone());
                        jobs.push(HfRecoveredJob {
                            receipt_id: receipt.receipt_id.clone(),
                            repo_id: receipt.repo_id.clone(),
                            commit: receipt.commit.clone(),
                            variant: receipt.variant.clone(),
                            library_name: library.name.clone(),
                            library_root: library.root.clone(),
                            required_bytes: receipt.required_bytes,
                            recovery: report.state,
                            files_expected: report.files_expected,
                            files_verified: report.files_verified,
                            verified_bytes: report.verified_bytes,
                            staging_bytes: report.staging_bytes,
                            lock,
                            destination,
                            detail: report.detail,
                        });
                    }
                }
                let _ = sender.send(HfDownloadEvent::Recovered {
                    scan_id,
                    owner,
                    auth_epoch,
                    jobs,
                });
            });
        if spawned.is_ok() {
            self.hf_download.scanning = true;
            self.hf_download.scan_receiver = Some(receiver);
        }
    }

    pub fn hf_download_running(&self) -> bool {
        !self.hf_download.controls.is_empty()
    }

    /// Reveal a completed model file (or its library folder) in the right panel.
    pub fn hf_download_reveal(&mut self, path: &Path) -> bool {
        let target = if path.is_file() {
            path.to_path_buf()
        } else if let Some(parent) = path.parent().filter(|parent| parent.is_dir()) {
            parent.to_path_buf()
        } else {
            return false;
        };
        matches!(
            self.reveal_in_side(Side::Right, &target),
            crate::model::CommandOutcome::Ok | crate::model::CommandOutcome::None
        )
    }

    /// Drain worker/recovery events; returns true when a repaint is useful.
    pub fn poll_hf_download(&mut self) -> bool {
        self.hf_download_identity_changed();
        let mut changed = false;
        let mut events = Vec::new();
        let mut job_disconnected = false;
        if let Some(receiver) = self.hf_download.job_receiver.as_ref() {
            loop {
                match receiver.try_recv() {
                    Ok(event) => events.push(event),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        job_disconnected = true;
                        break;
                    }
                }
            }
        }
        let mut scan_disconnected = false;
        if let Some(receiver) = self.hf_download.scan_receiver.as_ref() {
            loop {
                match receiver.try_recv() {
                    Ok(event) => events.push(event),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        scan_disconnected = true;
                        break;
                    }
                }
            }
        }
        if job_disconnected {
            self.hf_download.job_receiver = None;
            self.hf_download.job_sender = None;
            let active: Vec<u64> = self.hf_download.controls.keys().copied().collect();
            self.hf_download.controls.clear();
            self.hf_download.receipts.clear();
            for job_id in active {
                self.update_job(job_id, |job| {
                    if !job.state.is_terminal() {
                        job.state = DownloadState::Failed;
                        job.detail = Some("hf.error.busy".into());
                    }
                });
            }
            changed = true;
        }
        if scan_disconnected {
            self.hf_download.scan_receiver = None;
            self.hf_download.scanning = false;
            changed = true;
        }
        for event in events {
            changed = true;
            self.apply_download_event(event);
        }
        if changed {
            self.pump_queue();
        }
        changed
    }

    fn apply_download_event(&mut self, event: HfDownloadEvent) {
        match event {
            HfDownloadEvent::Progress {
                job_id,
                owner,
                auth_epoch,
                progress,
            } => {
                if !self.hf_download.jobs.iter().any(|job| job.job_id == job_id) {
                    return;
                }
                if owner != self.hf_owner() || auth_epoch != self.hf_download.auth_epoch {
                    self.hf_download_identity_changed();
                    return;
                }
                if self.hf_download.pause_requested_jobs.contains(&job_id)
                    || self.hf_download.cancel_requested_jobs.contains(&job_id)
                {
                    return;
                }
                self.update_job(job_id, |job| {
                    job.state = progress.state;
                    job.file_index = progress.file_index;
                    job.file_count = progress.file_count;
                    job.file_path = progress.file_path;
                    job.transferred = progress.total_done;
                    job.total_bytes = progress.total_bytes;
                    job.bytes_per_second = progress.bytes_per_second;
                    job.eta_seconds = progress.eta_seconds;
                });
                self.sync_focus_job(job_id);
            }
            HfDownloadEvent::Finished {
                job_id,
                owner,
                auth_epoch,
                outcome,
            } => {
                let control_finished = self.hf_download.controls.remove(&job_id).is_some();
                let receipt = self.hf_download.receipts.remove(&job_id);
                if self.hf_download.controls.is_empty() {
                    self.hf_download.job_sender = None;
                    self.hf_download.job_receiver = None;
                }
                if !control_finished {
                    return;
                }
                if owner != self.hf_owner() || auth_epoch != self.hf_download.auth_epoch {
                    self.hf_download_identity();
                    self.hf_download.message = Some("hf.download.status.identity".into());
                    return;
                }
                let Some(job) = self
                    .hf_download
                    .jobs
                    .iter()
                    .find(|job| job.job_id == job_id)
                    .cloned()
                else {
                    return;
                };
                if self.hf_download.cancel_requested_jobs.contains(&job_id) {
                    self.hf_download
                        .cancel_requested_jobs
                        .retain(|id| *id != job_id);
                    self.cleanup_download_receipt(&job.receipt_id, &job.library_root);
                    self.hf_download.jobs.retain(|item| item.job_id != job_id);
                    if self.focused_job_id() == Some(job_id) {
                        self.hf_download.job = None;
                        self.hf_download.active_receipt = None;
                    }
                    self.hf_download.message = Some("hf.download.status.cancelled".into());
                    return;
                }
                if self.hf_download.pause_requested_jobs.contains(&job_id) {
                    self.hf_download
                        .pause_requested_jobs
                        .retain(|id| *id != job_id);
                    if let Ok(mut stored) = ReviewReceipt::load(&job.library_root, &job.receipt_id)
                    {
                        let transferred =
                            stored.result.as_ref().map_or(job.transferred, |result| {
                                result.transferred_bytes.max(job.transferred)
                            });
                        // Persist an explicit paused state so a later restart can
                        // offer a safe resume instead of treating it as cancelled.
                        let _ = stored.record_result(
                            &job.library_root,
                            ReceiptResult {
                                state: DownloadState::Paused,
                                transferred_bytes: transferred,
                                verified: false,
                                published: false,
                                completed_at: None,
                                detail: Some("paused by owner".into()),
                            },
                        );
                    }
                    self.update_job(job_id, |job| {
                        job.state = DownloadState::Paused;
                        job.detail = Some("hf.download.status.paused".into());
                    });
                    self.hf_download.message = Some("hf.download.status.paused".into());
                    return;
                }
                let result = match outcome {
                    HfDownloadOutcome::Download(result) | HfDownloadOutcome::Publish(result) => {
                        result
                    }
                };
                match result {
                    Ok(result) => {
                        let first_file = receipt
                            .as_ref()
                            .and_then(|receipt| receipt.files.first().cloned());
                        self.update_job(job_id, |job| {
                            job.state = result.state;
                            job.detail = result.detail.clone();
                            job.verified = result.verified;
                            job.published = result.published;
                            if result.transferred_bytes > job.transferred {
                                job.transferred = result.transferred_bytes;
                            }
                            if result.state == DownloadState::Completed {
                                job.completed_path = first_file
                                    .as_ref()
                                    .and_then(|file| safe_join(&job.library_root, &file.path).ok())
                                    .or_else(|| Some(job.library_root.clone()));
                            }
                            if let Some(detail) = result.detail.as_deref() {
                                job.detail = Some(match detail {
                                    "storage is unavailable" => {
                                        "hf.download.err.storage_unavailable".into()
                                    }
                                    "insufficient space" => "hf.download.err.space".into(),
                                    "authorization required or revoked" => {
                                        "hf.download.err.auth".into()
                                    }
                                    "network unavailable" => "hf.download.err.network".into(),
                                    "request timed out" => "hf.download.err.timeout".into(),
                                    "rate limited" => "hf.download.err.ratelimited".into(),
                                    "server error" => "hf.download.err.server".into(),
                                    "another download already owns this target" => {
                                        "hf.download.err.locked".into()
                                    }
                                    "cancelled" => "hf.download.status.paused".into(),
                                    _ => detail.to_string(),
                                });
                            }
                        });
                        match result.state {
                            DownloadState::Completed => {
                                self.hf_download.message =
                                    Some("hf.download.status.completed".into());
                                if self.focused_job_id() == Some(job_id) {
                                    self.hf_download.active_receipt = None;
                                }
                            }
                            DownloadState::Cancelled => {
                                self.hf_download.message = Some("hf.download.status.paused".into());
                            }
                            other => {
                                self.hf_download.message =
                                    Some("hf.download.status.waiting".into());
                                let _ = other;
                            }
                        }
                    }
                    Err(error) => {
                        self.update_job(job_id, |job| {
                            job.state = DownloadState::Failed;
                            job.detail = Some(error.clone());
                        });
                        self.hf_download.error = Some("hf.download.err.generic".into());
                    }
                }
            }
            HfDownloadEvent::Recovered {
                scan_id,
                owner,
                auth_epoch,
                jobs,
            } => {
                if scan_id != self.hf_download.scan_id {
                    return;
                }
                self.hf_download.scan_receiver = None;
                self.hf_download.scanning = false;
                if owner != self.hf_owner() || auth_epoch != self.hf_download.auth_epoch {
                    return;
                }
                self.hf_download.recovered = jobs;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_huggingface::gguf::GgufVariant;
    use rc_huggingface::hub::{FileEntry, ModelInfo};
    use rc_network::egress::Scheme;
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    type Handler = Box<dyn Fn(usize, &mut TcpStream) + Send + Sync>;

    struct FixtureServer {
        port: u16,
        connections: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl FixtureServer {
        fn spawn(handler: impl Fn(usize, &mut TcpStream) + Send + Sync + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let connections = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&connections);
            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
            let handler: Arc<Handler> = Arc::new(Box::new(handler));
            let handle = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(30);
                while !flag.load(Ordering::Acquire) && Instant::now() < deadline {
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            socket.set_nonblocking(false).unwrap();
                            socket
                                .set_read_timeout(Some(Duration::from_secs(5)))
                                .unwrap();
                            let index = counter.fetch_add(1, Ordering::AcqRel);
                            let mut raw = Vec::new();
                            let mut byte = [0u8; 1];
                            let mut complete = false;
                            while raw.len() < 64 * 1024 {
                                if socket.read(&mut byte).unwrap_or(0) == 0 {
                                    break;
                                }
                                raw.push(byte[0]);
                                if raw.ends_with(b"\r\n\r\n") {
                                    complete = true;
                                    break;
                                }
                            }
                            if complete {
                                handler(index, &mut socket);
                            }
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(2)),
                    }
                }
            });
            Self {
                port,
                connections,
                stop,
                handle: Some(handle),
            }
        }

        fn base_url(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        fn fixture(&self) -> HfFixture {
            HfFixture {
                base_url: self.base_url(),
                origins: vec![OriginScope::new(Scheme::Http, "127.0.0.1", self.port, "").unwrap()],
            }
        }

        fn requests(&self) -> usize {
            self.connections.load(Ordering::Acquire)
        }
    }

    impl Drop for FixtureServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    /// Deterministic release gate for the loopback fixture: the server sends response headers
    /// and one initial chunk, then waits until the test has issued its pause before sending the
    /// rest. Transfers therefore cannot race past the pause point on a loaded machine.
    #[derive(Clone)]
    struct HoldGate {
        state: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }

    impl HoldGate {
        fn new() -> Self {
            Self {
                state: Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
            }
        }

        fn release(&self) {
            let (lock, ready) = &*self.state;
            let mut released = lock.lock().unwrap();
            *released = true;
            ready.notify_all();
        }

        fn wait(&self, timeout: Duration) {
            let (lock, ready) = &*self.state;
            let mut released = lock.lock().unwrap();
            let deadline = Instant::now() + timeout;
            while !*released {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let (guard, result) = ready.wait_timeout(released, remaining).unwrap();
                released = guard;
                if result.timed_out() {
                    break;
                }
            }
        }
    }

    fn serve_bytes_gated(content: Vec<u8>, gate: HoldGate) -> FixtureServer {
        FixtureServer::spawn(move |_index, socket| {
            let head = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nETag: \"etag-1\"\r\n\r\n",
                content.len()
            );
            if socket.write_all(head.as_bytes()).is_err() {
                return;
            }
            let initial = content.len().min(1024);
            if initial > 0 && socket.write_all(&content[..initial]).is_err() {
                return;
            }
            // Hold the rest of the body until the test has deterministically requested pause.
            gate.wait(Duration::from_secs(10));
            for piece in content[initial..].chunks(8 * 1024) {
                if socket.write_all(piece).is_err() {
                    return;
                }
            }
            let _ = socket.shutdown(std::net::Shutdown::Write);
        })
    }

    fn serve_bytes(
        content: Vec<u8>,
        delay: Duration,
        chunk: usize,
        fail_after: Option<usize>,
    ) -> FixtureServer {
        FixtureServer::spawn(move |index, socket| {
            if let Some(limit) = fail_after
                && index == 0
            {
                let split = limit.min(content.len());
                let head = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nETag: \"etag-1\"\r\n\r\n",
                    content.len()
                );
                let _ = socket.write_all(head.as_bytes());
                let _ = socket.write_all(&content[..split]);
                let _ = socket.shutdown(std::net::Shutdown::Both);
                return;
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nETag: \"etag-1\"\r\n\r\n",
                content.len()
            );
            if socket.write_all(head.as_bytes()).is_err() {
                return;
            }
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            for piece in content.chunks(chunk.max(1)) {
                if socket.write_all(piece).is_err() {
                    return;
                }
                if !delay.is_zero() {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            let _ = socket.shutdown(std::net::Shutdown::Write);
        })
    }

    fn app(config: &Path, home: &Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(home),
            Location::local(home),
        );
        model.config_dir_override = Some(config.to_path_buf());
        model
    }

    fn select_fixture(model: &mut Model, content: &[u8]) {
        model.hf_storage_create_default().unwrap();
        model.hf_storage_refresh();
        let sha = format!("sha256:{}", hex(&Sha256::digest(content)));
        let file = FileEntry {
            path: "model-Q8_0.gguf".into(),
            size: content.len() as u64,
            oid: None,
            lfs_sha256: Some(sha),
            lfs_size: Some(content.len() as u64),
        };
        model.hf_browser.info = Some(ModelInfo {
            id: "org/model".into(),
            sha: "0123456789abcdef0123456789abcdef01234567".into(),
            private: false,
            gated: false,
            pipeline_tag: Some("text-generation".into()),
            library_name: Some("gguf".into()),
            tags: vec![],
            downloads: 1,
            likes: 0,
            last_modified: None,
            license: Some("apache-2.0".into()),
            base_model: None,
            files: vec![file.clone()],
        });
        model.hf_browser.variants = vec![GgufVariant {
            name: "model-Q8_0.gguf".into(),
            quantization: Some("Q8_0".into()),
            shards: vec![file],
            projector: None,
            total_bytes: content.len() as u64,
        }];
        model.hf_browser.selected_variant = Some(0);
        model.hf_browser.selected_target = Some("default".into());
        model.hf_browser.terms_accepted = false;
        model.hf_download.review = None;
    }

    fn wait_until(
        model: &mut Model,
        timeout: Duration,
        predicate: impl Fn(&Model) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            model.poll_hf_download();
            if predicate(model) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn review_requires_license_space_and_download_runs_in_background() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfg");
        let mut model = app(&config, dir.path());
        let content: Vec<u8> = (0..64 * 1024).map(|i| (i % 211) as u8).collect();
        select_fixture(&mut model, &content);
        let review = model.hf_review_download().unwrap();
        assert_eq!(review.blocker.as_deref(), Some("hf.download.block.license"));
        assert!(!review.can_start());
        model.hf_browser.terms_accepted = true;
        model.hf_download.review = None;
        let review = model.hf_review_download().unwrap();
        assert!(review.can_start(), "{review:?}");
        assert_eq!(review.files.len(), 1);
        assert_eq!(review.required_bytes, content.len() as u64);
        assert!(review.free_bytes.is_some());
        assert_eq!(
            review.free_after,
            review.free_bytes.map(|f| f - content.len() as u64)
        );

        // Insufficient-space blocker is surfaced from the library resolution.
        model.hf_storage.views[0].free_bytes = Some(1);
        model.hf_download.review = None;
        let review = model.hf_review_download().unwrap();
        assert_eq!(review.blocker.as_deref(), Some("hf.storage.err.space"));
        model.hf_storage.views[0].free_bytes = Some(1 << 40);
        model.hf_download.review = None;

        let server = serve_bytes(content.clone(), Duration::from_millis(120), 16 * 1024, None);
        model.hf_fixture = Some(server.fixture());
        let started = Instant::now();
        model.hf_download_start().unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "start must not block the UI thread"
        );
        assert!(model.hf_download_running());
        assert!(
            wait_until(&mut model, Duration::from_secs(8), |model| {
                model
                    .hf_download
                    .job
                    .as_ref()
                    .is_some_and(|job| job.state == DownloadState::Completed)
            }),
            "job={:?} error={:?} msg={:?}",
            model.hf_download.job,
            model.hf_download.error,
            model.hf_download.message
        );
        let job = model.hf_download.job.clone().unwrap();
        assert!(job.published && job.verified);
        let published = config.join("models/model-Q8_0.gguf");
        assert_eq!(std::fs::read(&published).unwrap(), content);
        assert_eq!(
            job.completed_path
                .as_deref()
                .and_then(|path| std::fs::canonicalize(path).ok()),
            std::fs::canonicalize(&published).ok()
        );
        let descriptor = read_descriptor(&config.join("models")).unwrap();
        assert!(
            descriptor
                .find_model(
                    "org/model",
                    "0123456789abcdef0123456789abcdef01234567",
                    "model-Q8_0.gguf"
                )
                .is_some()
        );
        assert!(server.requests() >= 1);
    }

    #[test]
    fn pause_foreign_lock_recovery_after_restart_and_resume_complete() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfg");
        let mut model = app(&config, dir.path());
        let content: Vec<u8> = (0..512 * 1024).map(|i| (i % 197) as u8).collect();
        select_fixture(&mut model, &content);
        model.hf_browser.terms_accepted = true;
        let review = model.hf_review_download().unwrap();
        assert!(review.can_start(), "{review:?}");
        let server = serve_bytes(content.clone(), Duration::from_millis(3), 8 * 1024, None);
        model.hf_fixture = Some(server.fixture());
        model.hf_download_start().unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(8), |model| {
            model
                .hf_download
                .job
                .as_ref()
                .is_some_and(|job| job.transferred > 0)
        }));
        assert!(model.hf_download_pause());
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            model
                .hf_download
                .job
                .as_ref()
                .is_some_and(|job| job.state == DownloadState::Paused)
                && !model.hf_download_running()
        }));
        let receipt_id = model.hf_download.job.as_ref().unwrap().receipt_id.clone();
        let part = config.join("models/.rc-staging/model-Q8_0.rc-part");
        let length = std::fs::metadata(&part).unwrap().len();
        assert!(length > 0 && length < content.len() as u64);
        assert!(!config.join("models/model-Q8_0.gguf").exists());

        // A lock from another computer must be reported, never auto-removed.
        let foreign_lock = config.join("models/.rc-staging/model-Q8_0.rc-part.lock");
        std::fs::write(
            &foreign_lock,
            serde_json::json!({
                "host": "other-pc",
                "os": "windows",
                "pid": 4242,
                "started": null,
                "token": 9
            })
            .to_string(),
        )
        .unwrap();

        // Simulated application restart: a fresh Model over the same profile.
        let mut restarted = app(&config, dir.path());
        restarted.hf_storage_refresh();
        restarted.hf_fixture = Some(server.fixture());
        restarted.hf_download_scan();
        assert!(wait_until(
            &mut restarted,
            Duration::from_secs(8),
            |model| {
                !model.hf_download.scanning
                    && model
                        .hf_download
                        .recovered
                        .iter()
                        .any(|job| job.receipt_id == receipt_id)
            }
        ));
        let recovered = restarted
            .hf_download
            .recovered
            .iter()
            .find(|job| job.receipt_id == receipt_id)
            .unwrap()
            .clone();
        assert_eq!(recovered.recovery, RecoveryState::Resumable);
        assert!(matches!(recovered.lock, TargetLockState::Foreign { .. }));
        assert!(foreign_lock.exists());
        assert_eq!(
            restarted.hf_download_clear_lock(&receipt_id, &recovered.library_root),
            Err("hf.download.err.confirm_lock".to_string())
        );
        assert!(foreign_lock.exists(), "unconfirmed clear keeps the lock");
        restarted
            .hf_download
            .confirmed_locks
            .push(receipt_id.clone());
        restarted
            .hf_download_clear_lock(&receipt_id, &recovered.library_root)
            .unwrap();
        assert!(!foreign_lock.exists());

        restarted.hf_download_resume_recovered(&receipt_id).unwrap();
        assert!(wait_until(
            &mut restarted,
            Duration::from_secs(10),
            |model| {
                model
                    .hf_download
                    .job
                    .as_ref()
                    .is_some_and(|job| job.state == DownloadState::Completed)
            }
        ));
        assert_eq!(
            std::fs::read(config.join("models/model-Q8_0.gguf")).unwrap(),
            content
        );
    }

    #[test]
    fn cancel_removes_staging_and_logout_during_transfer_stops_and_fences_results() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfg");
        let mut model = app(&config, dir.path());
        let content: Vec<u8> = (0..512 * 1024).map(|i| (i % 181) as u8).collect();
        select_fixture(&mut model, &content);
        model.hf_browser.terms_accepted = true;
        let server = serve_bytes(content.clone(), Duration::from_millis(3), 8 * 1024, None);
        model.hf_fixture = Some(server.fixture());
        let review = model.hf_review_download().unwrap();
        assert!(review.can_start());
        model.hf_download_start().unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(8), |model| {
            model
                .hf_download
                .job
                .as_ref()
                .is_some_and(|job| job.transferred > 0)
        }));
        model.hf_download_cancel();
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            model.hf_download.job.is_none() && !model.hf_download_running()
        }));
        assert!(
            !config
                .join("models/.rc-staging/model-Q8_0.rc-part")
                .exists()
        );
        assert!(!config.join("models/model-Q8_0.gguf").exists());
        assert!(list_receipts(&config.join("models")).unwrap().is_empty());

        // Logout during an active transfer stops it and drops late results.
        model.hf_remember_token("hf_fixture_token").unwrap();
        model.hf_download.review = None;
        select_fixture_without_default(&mut model, &content);
        model.hf_browser.terms_accepted = true;
        let review = model.hf_review_download().unwrap();
        assert!(review.can_start(), "{review:?}");
        model.hf_download_start().unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(8), |model| {
            model
                .hf_download
                .job
                .as_ref()
                .is_some_and(|job| job.transferred > 0)
        }));
        model.hf_logout().unwrap();
        assert!(model.hf_download.job.is_none());
        assert!(model.hf_download.review.is_none());
        std::thread::sleep(Duration::from_millis(80));
        model.poll_hf_download();
        assert!(model.hf_download.job.is_none());
        assert!(!config.join("models/model-Q8_0.gguf").exists());
    }

    fn select_fixture_without_default(model: &mut Model, content: &[u8]) {
        let sha = format!("sha256:{}", hex(&Sha256::digest(content)));
        let file = FileEntry {
            path: "model-Q8_0.gguf".into(),
            size: content.len() as u64,
            oid: None,
            lfs_sha256: Some(sha),
            lfs_size: Some(content.len() as u64),
        };
        model.hf_browser.info = Some(ModelInfo {
            id: "org/model".into(),
            sha: "0123456789abcdef0123456789abcdef01234567".into(),
            private: false,
            gated: false,
            pipeline_tag: None,
            library_name: None,
            tags: vec![],
            downloads: 0,
            likes: 0,
            last_modified: None,
            license: Some("apache-2.0".into()),
            base_model: None,
            files: vec![file.clone()],
        });
        model.hf_browser.variants = vec![GgufVariant {
            name: "model-Q8_0.gguf".into(),
            quantization: Some("Q8_0".into()),
            shards: vec![file],
            projector: None,
            total_bytes: content.len() as u64,
        }];
        model.hf_browser.selected_variant = Some(0);
        model.hf_browser.selected_target = Some("default".into());
        model.hf_download.review = None;
    }

    fn select_fixture_file(model: &mut Model, content: &[u8], file_path: &str) {
        model.hf_storage_refresh();
        let sha = format!("sha256:{}", hex(&Sha256::digest(content)));
        let file = FileEntry {
            path: file_path.into(),
            size: content.len() as u64,
            oid: None,
            lfs_sha256: Some(sha),
            lfs_size: Some(content.len() as u64),
        };
        model.hf_browser.info = Some(ModelInfo {
            id: "org/model".into(),
            sha: "0123456789abcdef0123456789abcdef01234567".into(),
            private: false,
            gated: false,
            pipeline_tag: Some("text-generation".into()),
            library_name: Some("gguf".into()),
            tags: vec![],
            downloads: 1,
            likes: 0,
            last_modified: None,
            license: Some("apache-2.0".into()),
            base_model: None,
            files: vec![file.clone()],
        });
        model.hf_browser.variants = vec![GgufVariant {
            name: file_path.into(),
            quantization: Some(
                if file_path.contains("Q4") {
                    "Q4_0"
                } else {
                    "Q8_0"
                }
                .into(),
            ),
            shards: vec![file],
            projector: None,
            total_bytes: content.len() as u64,
        }];
        model.hf_browser.selected_variant = Some(0);
        model.hf_browser.selected_target = Some("default".into());
        model.hf_browser.terms_accepted = true;
        model.hf_download.review = None;
    }

    #[test]
    fn queue_defaults_to_one_transfer_and_recovers_the_whole_queue_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfg");
        let content: Vec<u8> = (0..256 * 1024).map(|i| (i % 197) as u8).collect();
        let gate = HoldGate::new();
        let server = serve_bytes_gated(content.clone(), gate.clone());
        let mut model = app(&config, dir.path());
        model.hf_storage_create_default().unwrap();
        model.hf_storage_refresh();
        model.hf_fixture = Some(server.fixture());
        select_fixture_file(&mut model, &content, "model-Q8_0.gguf");
        model.hf_download_start().unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            model.hf_download.jobs.len() == 1
                && model.hf_download.jobs[0].state == DownloadState::Downloading
        }));
        select_fixture_file(&mut model, &content, "model-Q4_0.gguf");
        model.hf_download_start().unwrap();
        assert_eq!(model.hf_download.jobs.len(), 2);
        assert_eq!(model.hf_download.concurrency(), 1);
        assert_eq!(model.hf_download.active_jobs(), 1);
        assert_eq!(model.hf_download.queued_jobs(), 1);
        assert_eq!(model.hf_download.jobs[1].state, DownloadState::Queued);

        // Raising the limit starts the queued transfer in parallel and persists.
        model.hf_download_set_concurrency(2).unwrap();
        assert_eq!(model.hf_download.concurrency(), 2);
        assert_eq!(model.hf_download.active_jobs(), 2);
        let prefs: serde_json::Value =
            serde_json::from_slice(&std::fs::read(config.join("hf_download.json")).unwrap())
                .unwrap();
        assert_eq!(prefs["max_concurrent"], 2);

        // Pause both, drop the app and recover the whole queue.
        let ids: Vec<u64> = model
            .hf_download
            .jobs
            .iter()
            .map(|job| job.job_id)
            .collect();
        for id in &ids {
            assert!(model.hf_download_pause_job(*id));
        }
        // Release the fixture only after both pause requests are recorded so neither transfer
        // can complete before pause on a loaded machine.
        gate.release();
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            !model.hf_download_running()
                && model
                    .hf_download
                    .jobs
                    .iter()
                    .all(|job| job.state == DownloadState::Paused)
        }));
        drop(model);

        let mut restarted = app(&config, dir.path());
        restarted.hf_storage_refresh();
        restarted.hf_fixture = Some(server.fixture());
        restarted.hf_download_scan();
        assert!(wait_until(
            &mut restarted,
            Duration::from_secs(5),
            |model| { !model.hf_download.scanning && model.hf_download.recovered.len() == 2 }
        ));
        let recovered_states: Vec<_> = restarted
            .hf_download
            .recovered
            .iter()
            .map(|job| (job.receipt_id.clone(), job.recovery, job.detail.clone()))
            .collect();
        assert!(
            recovered_states
                .iter()
                .all(|(_, recovery, _)| *recovery == RecoveryState::Resumable),
            "paused transfers must reconcile as resumable: {recovered_states:?}"
        );
        let queued = restarted.hf_download_resume_all_recovered().unwrap();
        assert_eq!(queued, 2);
        let all_done = wait_until(&mut restarted, Duration::from_secs(10), |model| {
            !model.hf_download_running()
                && model.hf_download.jobs.len() == 2
                && model
                    .hf_download
                    .jobs
                    .iter()
                    .all(|job| job.state == DownloadState::Completed && job.published)
        });
        assert!(
            all_done,
            "jobs={:?} error={:?} message={:?} active={} queued={}",
            restarted
                .hf_download
                .jobs
                .iter()
                .map(|job| (job.job_id, job.state, job.detail.clone()))
                .collect::<Vec<_>>(),
            restarted.hf_download.error,
            restarted.hf_download.message,
            restarted.hf_download.active_jobs(),
            restarted.hf_download.queued_jobs()
        );
        let root = config.join("models");
        assert_eq!(
            std::fs::read(root.join("model-Q8_0.gguf")).unwrap(),
            content
        );
        assert_eq!(
            std::fs::read(root.join("model-Q4_0.gguf")).unwrap(),
            content
        );
        let descriptor = read_descriptor(&root).unwrap();
        let listed: Vec<&str> = descriptor
            .models
            .iter()
            .flat_map(|model| model.files.iter().map(|file| file.path.as_str()))
            .collect();
        assert!(listed.contains(&"model-Q8_0.gguf"), "{listed:?}");
        assert!(listed.contains(&"model-Q4_0.gguf"), "{listed:?}");
    }

    #[test]
    fn shared_queue_budget_counts_every_waiting_transfer_in_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfg");
        let content = vec![7u8; 4096];
        let mut model = app(&config, dir.path());
        model.hf_storage_create_default().unwrap();
        model.hf_storage_refresh();
        let root = config.join("models");
        let descriptor = read_descriptor(&root).unwrap();
        let library_id = descriptor.library_id.clone();
        model.hf_download.jobs.push(HfDownloadJob {
            job_id: 99,
            receipt_id: "huge-waiting".into(),
            repo_id: "org/huge".into(),
            commit: "0123456789abcdef".into(),
            variant: "Q8_0".into(),
            library_name: "default".into(),
            library_root: root.clone(),
            library_id: library_id.clone(),
            total_bytes: u64::MAX / 2,
            file_count: 1,
            state: DownloadState::Queued,
            file_index: 0,
            file_path: String::new(),
            transferred: 0,
            bytes_per_second: None,
            eta_seconds: None,
            detail: None,
            published: false,
            verified: false,
            completed_path: None,
            publish_only: false,
        });
        assert_eq!(
            model
                .hf_download_budget_ok(&library_id, &root, 1024, None)
                .unwrap_err(),
            "hf.download.block.queue_space"
        );
        assert!(
            model
                .hf_download_budget_ok(&library_id, &root, 1024, Some(99))
                .is_ok()
        );
        model.hf_fixture = None;
        select_fixture_file(&mut model, &content, "model-Q8_0.gguf");
        model.hf_download.review = None;
        let _ = model.hf_review_download();
        assert_eq!(
            model.hf_download_start().unwrap_err(),
            "hf.download.block.queue_space"
        );
        assert_eq!(model.hf_download.jobs.len(), 1);
    }
}
