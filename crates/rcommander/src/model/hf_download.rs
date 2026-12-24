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
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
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
    pub receipt_id: String,
    pub repo_id: String,
    pub commit: String,
    pub variant: String,
    pub library_name: String,
    pub library_root: PathBuf,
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

#[derive(Default)]
pub struct HfDownloadUi {
    pub review: Option<HfDownloadReview>,
    pub job: Option<HfDownloadJob>,
    pub recovered: Vec<HfRecoveredJob>,
    pub scanning: bool,
    pub message: Option<String>,
    pub error: Option<String>,
    /// Receipt ids whose foreign lock the owner explicitly confirmed to clear.
    pub confirmed_locks: Vec<String>,
    /// Recovered receipt awaiting the owner's explicit discard confirmation.
    pub pending_discard: Option<String>,
    /// Contextual explanation panel visibility (simple/advanced share it).
    pub show_help: bool,
    bound_owner: String,
    job_id: u64,
    auth_epoch: u64,
    job_control: Option<StreamControl>,
    job_receiver: Option<Receiver<HfDownloadEvent>>,
    scan_id: u64,
    scan_receiver: Option<Receiver<HfDownloadEvent>>,
    active_receipt: Option<ReviewReceipt>,
    pause_requested: bool,
    cancel_requested: bool,
}

impl HfDownloadUi {
    pub fn bound_owner(&self) -> &str {
        &self.bound_owner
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
        if let Some(control) = self.hf_download.job_control.take() {
            control.cancel();
        }
        self.hf_download.job_receiver = None;
        self.hf_download.scan_receiver = None;
        self.hf_download.scanning = false;
        self.hf_download.review = None;
        self.hf_download.job = None;
        self.hf_download.recovered.clear();
        self.hf_download.active_receipt = None;
        self.hf_download.pause_requested = false;
        self.hf_download.cancel_requested = false;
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

    /// Explicit owner approval: start (or stop) building a review is not enough;
    /// the Download button calls this after the review is visible.
    pub fn hf_download_start(&mut self) -> Result<(), String> {
        self.hf_ensure_owner();
        self.hf_allow_network();
        if self.hf_download.job_receiver.is_some() {
            return Err("hf.error.busy".into());
        }
        let review = match self.hf_download.review.clone() {
            Some(review) => review,
            None => self.hf_review_download()?,
        };
        if let Some(blocker) = review.blocker.clone() {
            self.hf_download.error = Some(blocker.clone());
            return Err(blocker);
        }
        let base = self.hf_download_base();
        let urls = review
            .files
            .iter()
            .map(|file| {
                (
                    file_url(&base, &review.repo_id, &review.commit, &file.path),
                    None,
                )
            })
            .collect::<Vec<_>>();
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
        let job = HfDownloadJob {
            receipt_id: receipt.receipt_id.clone(),
            repo_id: receipt.repo_id.clone(),
            commit: receipt.commit.clone(),
            variant: receipt.variant.clone(),
            library_name: review.target_name.clone(),
            library_root: review.target_root.clone(),
            total_bytes: receipt.required_bytes,
            file_count: receipt.files.len(),
            state: DownloadState::Preparing,
            file_index: 0,
            file_path: String::new(),
            transferred: review.existing_bytes,
            bytes_per_second: None,
            eta_seconds: None,
            detail: None,
            published: false,
            verified: false,
            completed_path: None,
        };
        self.hf_download.job = Some(job);
        self.hf_download.active_receipt = Some(receipt.clone());
        self.hf_download.message = Some("hf.download.status.started".into());
        self.hf_download.error = None;
        self.hf_download.pause_requested = false;
        self.hf_download.cancel_requested = false;
        self.spawn_download_worker(receipt, review.target_root, review.staging_root, urls, None)
    }

    fn spawn_download_worker(
        &mut self,
        receipt: ReviewReceipt,
        library_root: PathBuf,
        staging_root: PathBuf,
        urls: Vec<(String, Option<String>)>,
        publish_only: Option<()>,
    ) -> Result<(), String> {
        let broker = self.egress_broker();
        let proxy = self.settings.proxy.clone();
        let token = self.hf_token();
        let config = DownloadTransportConfig::default();
        let fixture = self.hf_download_fixture();
        let owner = self.hf_owner();
        self.hf_download.job_id = self.hf_download.job_id.wrapping_add(1);
        let job_id = self.hf_download.job_id;
        let auth_epoch = self.hf_download.auth_epoch;
        let control = StreamControl::default();
        self.hf_download.job_control = Some(control.clone());
        let (sender, receiver) = mpsc::channel();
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
            self.hf_download.job_control = None;
            return Err("hf.error.busy".into());
        }
        self.hf_download.job_receiver = Some(receiver);
        Ok(())
    }

    pub fn hf_download_pause(&mut self) -> bool {
        if self.hf_download.job_receiver.is_none() || self.hf_download.job.is_none() {
            return false;
        }
        self.hf_download.pause_requested = true;
        if let Some(control) = self.hf_download.job_control.as_ref() {
            control.cancel();
        }
        if let Some(job) = self.hf_download.job.as_mut() {
            job.state = DownloadState::Paused;
            job.detail = Some("hf.download.status.paused".into());
        }
        true
    }

    pub fn hf_download_cancel(&mut self) -> bool {
        let Some(job) = self.hf_download.job.clone() else {
            return false;
        };
        if self.hf_download.job_receiver.is_some() {
            self.hf_download.cancel_requested = true;
            if let Some(control) = self.hf_download.job_control.as_ref() {
                control.cancel();
            }
            return true;
        }
        self.cleanup_download_receipt(&job.receipt_id, &job.library_root);
        self.hf_download.job = None;
        self.hf_download.active_receipt = None;
        self.hf_download.message = Some("hf.download.status.cancelled".into());
        true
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

    /// Resume a paused/failed job or a recovered resumable receipt.
    pub fn hf_download_resume(&mut self) -> Result<(), String> {
        self.hf_ensure_owner();
        self.hf_allow_network();
        if self.hf_download.job_receiver.is_some() {
            return Err("hf.error.busy".into());
        }
        let receipt = if let Some(receipt) = self.hf_download.active_receipt.clone() {
            receipt
        } else if let Some(job) = self.hf_download.job.clone() {
            let (_, root, _) =
                self.resolve_receipt_library_from_disk(&job.receipt_id, &job.library_root)?;
            ReviewReceipt::load(&root, &job.receipt_id).map_err(|error| error.to_string())?
        } else {
            return Err("hf.download.block.no_job".into());
        };
        let (library_name, root, staging) = match self.resolve_receipt_library(&receipt) {
            Ok(resolved) => resolved,
            Err(key) => {
                if let Some(job) = self.hf_download.job.as_mut() {
                    job.state = DownloadState::WaitingForStorage;
                    job.detail = Some(key.clone());
                }
                self.hf_download.error = Some(key.clone());
                return Err(key);
            }
        };
        let base = self.hf_download_base();
        let urls = receipt_urls(&base, &receipt);
        if self.hf_download.job.is_none() {
            let destination = receipt
                .files
                .first()
                .and_then(|file| safe_join(&root, &file.path).ok())
                .unwrap_or_else(|| root.clone());
            self.hf_download.job = Some(HfDownloadJob {
                receipt_id: receipt.receipt_id.clone(),
                repo_id: receipt.repo_id.clone(),
                commit: receipt.commit.clone(),
                variant: receipt.variant.clone(),
                library_name,
                library_root: root.clone(),
                total_bytes: receipt.required_bytes,
                file_count: receipt.files.len(),
                state: DownloadState::Preparing,
                file_index: 0,
                file_path: String::new(),
                transferred: 0,
                bytes_per_second: None,
                eta_seconds: None,
                detail: None,
                published: false,
                verified: false,
                completed_path: Some(destination),
            });
        } else if let Some(job) = self.hf_download.job.as_mut() {
            job.state = DownloadState::Preparing;
            job.detail = None;
            job.library_name = library_name;
            job.library_root = root.clone();
        }
        self.hf_download.active_receipt = Some(receipt.clone());
        self.hf_download.pause_requested = false;
        self.hf_download.cancel_requested = false;
        self.hf_download.error = None;
        self.hf_download.message = Some("hf.download.status.resumed".into());
        self.spawn_download_worker(receipt, root, staging, urls, None)
    }

    fn resolve_receipt_library_from_disk(
        &self,
        receipt_id: &str,
        fallback_root: &Path,
    ) -> Result<(String, PathBuf, PathBuf), String> {
        if let Ok(receipt) = ReviewReceipt::load(fallback_root, receipt_id) {
            return self.resolve_receipt_library(&receipt);
        }
        Err("hf.download.block.target".into())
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
        self.hf_download.job = None;
        self.hf_download.active_receipt = Some(receipt);
        self.hf_download_resume()
    }

    /// Finish an interrupted publication without any network exchange.
    pub fn hf_download_resume_publish(&mut self, receipt_id: &str) -> Result<(), String> {
        self.hf_allow_network();
        if self.hf_download.job_receiver.is_some() {
            return Err("hf.error.busy".into());
        }
        let recovered = self
            .hf_download
            .recovered
            .iter()
            .find(|job| job.receipt_id == receipt_id)
            .cloned();
        let (library_name, root, staging) = if let Some(recovered) = &recovered {
            (
                recovered.library_name.clone(),
                recovered.library_root.clone(),
                recovered.library_root.join(STAGING_DIR),
            )
        } else if let Some(job) = self.hf_download.job.clone() {
            let (name, root, staging) =
                self.resolve_receipt_library_from_disk(receipt_id, &job.library_root)?;
            (name, root, staging)
        } else {
            return Err("hf.download.block.no_job".into());
        };
        let receipt = ReviewReceipt::load(&root, receipt_id).map_err(|e| e.to_string())?;
        self.hf_download.job = Some(HfDownloadJob {
            receipt_id: receipt.receipt_id.clone(),
            repo_id: receipt.repo_id.clone(),
            commit: receipt.commit.clone(),
            variant: receipt.variant.clone(),
            library_name,
            library_root: root.clone(),
            total_bytes: receipt.required_bytes,
            file_count: receipt.files.len(),
            state: DownloadState::Publishing,
            file_index: receipt.files.len().saturating_sub(1),
            file_path: String::new(),
            transferred: receipt.required_bytes,
            bytes_per_second: None,
            eta_seconds: Some(0),
            detail: None,
            published: false,
            verified: false,
            completed_path: None,
        });
        self.hf_download.active_receipt = Some(receipt.clone());
        self.hf_download.message = Some("hf.download.status.publishing".into());
        self.hf_download.error = None;
        self.spawn_download_worker(receipt, root, staging, Vec::new(), Some(()))
    }

    /// Explicit owner action: discard a recovered/staged receipt's partial files
    /// and record. Never deletes published model files.
    pub fn hf_download_discard(&mut self, receipt_id: &str, library_root: &Path) {
        self.cleanup_download_receipt(receipt_id, library_root);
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
        self.hf_download.job_receiver.is_some()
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
            self.hf_download.job_control = None;
            if let Some(job) = self.hf_download.job.as_mut()
                && !job.state.is_terminal()
            {
                job.state = DownloadState::Failed;
                job.detail = Some("hf.error.busy".into());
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
                if job_id != self.hf_download.job_id {
                    return;
                }
                if owner != self.hf_owner() || auth_epoch != self.hf_download.auth_epoch {
                    self.hf_download_identity_changed();
                    return;
                }
                if self.hf_download.pause_requested || self.hf_download.cancel_requested {
                    return;
                }
                if let Some(job) = self.hf_download.job.as_mut() {
                    job.state = progress.state;
                    job.file_index = progress.file_index;
                    job.file_count = progress.file_count;
                    job.file_path = progress.file_path;
                    job.transferred = progress.total_done;
                    job.total_bytes = progress.total_bytes;
                    job.bytes_per_second = progress.bytes_per_second;
                    job.eta_seconds = progress.eta_seconds;
                }
            }
            HfDownloadEvent::Finished {
                job_id,
                owner,
                auth_epoch,
                outcome,
            } => {
                if job_id != self.hf_download.job_id {
                    return;
                }
                self.hf_download.job_receiver = None;
                self.hf_download.job_control = None;
                if owner != self.hf_owner() || auth_epoch != self.hf_download.auth_epoch {
                    self.hf_download.job = None;
                    self.hf_download.review = None;
                    self.hf_download.active_receipt = None;
                    self.hf_download.pause_requested = false;
                    self.hf_download.cancel_requested = false;
                    self.hf_download.message = Some("hf.download.status.identity".into());
                    return;
                }
                if self.hf_download.cancel_requested {
                    if let Some(job) = self.hf_download.job.clone() {
                        self.cleanup_download_receipt(&job.receipt_id, &job.library_root);
                    }
                    self.hf_download.job = None;
                    self.hf_download.active_receipt = None;
                    self.hf_download.cancel_requested = false;
                    self.hf_download.pause_requested = false;
                    self.hf_download.message = Some("hf.download.status.cancelled".into());
                    return;
                }
                if self.hf_download.pause_requested {
                    self.hf_download.pause_requested = false;
                    if let Some(job) = self.hf_download.job.clone()
                        && let Ok(mut receipt) =
                            ReviewReceipt::load(&job.library_root, &job.receipt_id)
                    {
                        let transferred =
                            receipt.result.as_ref().map_or(job.transferred, |result| {
                                result.transferred_bytes.max(job.transferred)
                            });
                        // Persist an explicit paused state so a later restart can
                        // offer a safe resume instead of treating it as cancelled.
                        let _ = receipt.record_result(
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
                    if let Some(job) = self.hf_download.job.as_mut() {
                        job.state = DownloadState::Paused;
                        job.detail = Some("hf.download.status.paused".into());
                    }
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
                        let library_root = self
                            .hf_download
                            .job
                            .as_ref()
                            .map(|job| job.library_root.clone());
                        let first_file = self
                            .hf_download
                            .active_receipt
                            .as_ref()
                            .and_then(|receipt| receipt.files.first().cloned());
                        if let Some(job) = self.hf_download.job.as_mut() {
                            job.state = result.state;
                            job.detail = result.detail.clone();
                            job.verified = result.verified;
                            job.published = result.published;
                            if result.transferred_bytes > job.transferred {
                                job.transferred = result.transferred_bytes;
                            }
                            if result.state == DownloadState::Completed {
                                job.completed_path = library_root
                                    .as_ref()
                                    .zip(first_file.as_ref())
                                    .and_then(|(root, file)| safe_join(root, &file.path).ok())
                                    .or_else(|| library_root.clone());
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
                        }
                        match result.state {
                            DownloadState::Completed => {
                                self.hf_download.message =
                                    Some("hf.download.status.completed".into());
                                self.hf_download.active_receipt = None;
                            }
                            DownloadState::Cancelled => {
                                self.hf_download.message = Some("hf.download.status.paused".into());
                            }
                            other => {
                                self.hf_download.message =
                                    Some("hf.download.status.waiting".into());
                                if matches!(
                                    other,
                                    DownloadState::WaitingForAuthorization
                                        | DownloadState::WaitingForStorage
                                ) && let Some(job) = self.hf_download.job.as_mut()
                                {
                                    job.state = other;
                                }
                            }
                        }
                    }
                    Err(error) => {
                        if let Some(job) = self.hf_download.job.as_mut() {
                            job.state = DownloadState::Failed;
                            job.detail = Some(error.clone());
                        }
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
        assert_eq!(job.completed_path.as_deref(), Some(published.as_path()));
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
}
