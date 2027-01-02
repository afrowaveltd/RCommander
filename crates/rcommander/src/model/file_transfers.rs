//! CORE.UX.2 — model integration for the durable copy/move queue.

use super::dialogs::TransferDialogState;
use super::{CommandOutcome, Model};
use crate::ops_runner::OpResult;
use rc_core::ops::{CancelToken, OverwriteMode};
use rc_runtime::capability_routing::RoutingAuthorization;
use rc_runtime::file_transfers::{
    FileTransferJob, FileTransferJobSummary, FileTransferService, TransferBulkAction,
    TransferError, TransferJobOptions, TransferJobState, TransferKind, TransferRequest,
    summary_from_job,
};

/// A transfer dialog request whose planning and persistence run on a worker thread so the GUI
/// frame and other independent operations stay responsive.
pub(crate) struct PendingTransferPlan {
    pub id: u64,
    receiver: std::sync::mpsc::Receiver<Result<FileTransferJob, TransferError>>,
    service: FileTransferService,
    owner: RoutingAuthorization,
    foreground: bool,
    cancel: CancelToken,
}

fn next_pending_plan_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    // High local-only ids cannot collide with durable job ids for a realistic profile.
    (1u64 << 63) | COUNTER.fetch_add(1, Ordering::SeqCst)
}

/// State captured briefly from the model so an external (MCP) transfer can create, start and
/// wait for its exact durable job without holding the shared model lock across the long wait.
pub(crate) struct PreparedExternalTransfer {
    pub service: FileTransferService,
    pub owner: RoutingAuthorization,
    pub request: TransferRequest,
    pub now: i64,
}

#[doc(hidden)]
pub type TransferAfterWaitHook = std::sync::Arc<dyn Fn(u64, &FileTransferJob) + Send + Sync>;

fn after_wait_hook() -> &'static std::sync::Mutex<Option<TransferAfterWaitHook>> {
    static HOOK: std::sync::OnceLock<std::sync::Mutex<Option<TransferAfterWaitHook>>> =
        std::sync::OnceLock::new();
    HOOK.get_or_init(|| std::sync::Mutex::new(None))
}

/// Test-only barrier called after the durable job finishes waiting and before the model
/// refreshes/reports its result. Production leaves it unset.
#[doc(hidden)]
pub fn set_transfer_after_wait_hook_for_test(hook: Option<TransferAfterWaitHook>) {
    *after_wait_hook().lock().unwrap_or_else(|p| p.into_inner()) = hook;
}

pub(crate) fn call_transfer_after_wait_hook(id: u64, job: &FileTransferJob) {
    let hook = after_wait_hook()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook(id, job);
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

impl Model {
    pub(crate) fn initialize_file_transfers(&mut self) {
        let Some(store) = self.durable_task_store.clone() else {
            return;
        };
        let profile_id = rc_runtime::session_store::profile_identity(&self.config_dir());
        let service =
            FileTransferService::new(store, profile_id, Some(self.config_dir().join("orders")));
        let now = now_unix();
        let _ = service.reconcile_startup(now);
        self.file_transfer_service = Some(service);
        self.refresh_file_transfer_jobs(true);
        // Existing terminal history from previous runs is not re-announced on boot.
        for summary in &self.file_transfer_summaries {
            if summary.record.state.is_terminal() {
                self.reported_transfer_jobs.insert(summary.record.id);
            }
        }
    }

    pub(crate) fn transfer_owner(&self) -> RoutingAuthorization {
        RoutingAuthorization::owner()
    }

    pub fn transfer_service(&self) -> Option<FileTransferService> {
        self.file_transfer_service.clone()
    }

    #[doc(hidden)]
    pub fn set_file_transfers_refresh_fail_for_test(&mut self, fail: bool) {
        self.file_transfers_refresh_fail_for_test = fail;
    }

    /// Full detail for one job, loaded on demand for exception panels or user expansion.
    pub fn file_transfer_job(&self, id: u64) -> Option<&FileTransferJob> {
        self.file_transfer_jobs
            .iter()
            .find(|job| job.record.id == id)
    }

    pub fn transfer_detail_expanded(&self, id: u64) -> bool {
        self.transfer_detail_expanded.contains(&id)
    }

    /// Toggle on-demand full detail rows for one job (bounded to existing summaries).
    pub fn transfer_toggle_details(&mut self, id: u64) -> bool {
        if !self
            .file_transfer_summaries
            .iter()
            .any(|summary| summary.record.id == id)
        {
            return false;
        }
        if self.transfer_detail_expanded.remove(&id) {
            let needs_detail = self
                .file_transfer_summaries
                .iter()
                .any(|summary| summary.record.id == id && summary.needs_detail());
            if !needs_detail && !self.transfer_detail_retained.contains(&id) {
                self.file_transfer_jobs.retain(|job| job.record.id != id);
            }
            return true;
        }
        self.transfer_detail_expanded.insert(id);
        if !self
            .file_transfer_jobs
            .iter()
            .any(|job| job.record.id == id)
            && let Some(service) = self.file_transfer_service.clone()
        {
            let owner = self.transfer_owner();
            if let Ok(Some(job)) = service.get_job(&owner, id) {
                self.file_transfer_jobs.push(job);
            }
        }
        true
    }

    pub(crate) fn refresh_file_transfer_jobs(&mut self, force: bool) {
        if !force
            && self
                .last_transfer_poll
                .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(120))
        {
            return;
        }
        self.last_transfer_poll = Some(std::time::Instant::now());
        if self.file_transfers_refresh_fail_for_test {
            return;
        }
        let Some(service) = self.file_transfer_service.clone() else {
            return;
        };
        let owner = self.transfer_owner();
        let Ok(index) = service.list_job_summary_index(&owner) else {
            return;
        };
        let mut previous: std::collections::BTreeMap<u64, FileTransferJobSummary> = self
            .file_transfer_summaries
            .drain(..)
            .map(|summary| (summary.record.id, summary))
            .collect();
        let mut summaries = Vec::with_capacity(index.len());
        for entry in index {
            if self.dismissed_transfer_jobs.contains(&entry.id) {
                previous.remove(&entry.id);
                continue;
            }
            let active = matches!(
                entry.state,
                TransferJobState::Queued | TransferJobState::Running | TransferJobState::Stopping
            );
            let reused = previous.remove(&entry.id).filter(|old| {
                !active && old.record.revision == entry.revision && old.record.state == entry.state
            });
            let summary = if let Some(old) = reused {
                Some(old)
            } else {
                service.get_job_summary(&owner, entry.id).ok().flatten()
            };
            if let Some(summary) = summary {
                summaries.push(summary);
            }
        }
        self.file_transfer_summaries = summaries;
        if let Some(max_id) = self
            .file_transfer_summaries
            .iter()
            .map(|summary| summary.record.id)
            .max()
        {
            self.next_job_id = self.next_job_id.max(max_id + 1);
        }
        let ids: std::collections::BTreeSet<u64> = self
            .file_transfer_summaries
            .iter()
            .map(|summary| summary.record.id)
            .collect();
        self.transfer_detail_expanded.retain(|id| ids.contains(id));
        self.transfer_detail_retained.retain(|id| ids.contains(id));
        self.file_transfer_jobs
            .retain(|job| ids.contains(&job.record.id));
        // Load full detail only for exception panels (failed items) or explicitly expanded jobs.
        let wanted: Vec<FileTransferJobSummary> = self
            .file_transfer_summaries
            .iter()
            .filter(|summary| {
                summary.needs_detail()
                    || self.transfer_detail_expanded.contains(&summary.record.id)
                    || self.transfer_detail_retained.contains(&summary.record.id)
            })
            .cloned()
            .collect();
        for summary in wanted {
            let id = summary.record.id;
            let stale = self
                .file_transfer_jobs
                .iter()
                .find(|job| job.record.id == id)
                .is_none_or(|detail| {
                    detail.record.revision != summary.record.revision
                        || detail.failed_items != summary.failed_items
                        || detail.succeeded_items != summary.succeeded_items
                        || detail.skipped_items != summary.skipped_items
                        || detail.not_run_items != summary.not_run_items
                        || detail.bytes_done != summary.bytes_done
                });
            if stale && let Ok(Some(detail)) = service.get_job(&owner, id) {
                if let Some(slot) = self
                    .file_transfer_jobs
                    .iter_mut()
                    .find(|job| job.record.id == id)
                {
                    *slot = detail;
                } else {
                    self.file_transfer_jobs.push(detail);
                }
            }
        }
        self.file_transfer_jobs.retain(|job| {
            let id = job.record.id;
            self.transfer_detail_expanded.contains(&id)
                || self.transfer_detail_retained.contains(&id)
                || self
                    .file_transfer_summaries
                    .iter()
                    .any(|summary| summary.record.id == id && summary.needs_detail())
        });
    }

    fn transfer_options_from_state(
        &self,
        state: &TransferDialogState,
    ) -> Result<TransferJobOptions, String> {
        let rate_limit_bytes_per_sec = state.rate_limit_bytes_per_sec()?;
        Ok(TransferJobOptions {
            overwrite: if state.ask_overwrite {
                OverwriteMode::Fail
            } else {
                state.overwrite
            },
            preserve_times: state.preserve_times,
            preserve_permissions: self.settings.copy.preserve_permissions,
            keep_symlinks: self.settings.copy.keep_symlinks,
            verify: state.verify,
            stop_on_error: state.stop_on_error,
            priority: state.priority.min(9),
            max_attempts: rc_runtime::file_transfers::DEFAULT_MAX_ATTEMPTS,
            retry_backoff_ms: rc_runtime::file_transfers::DEFAULT_RETRY_BACKOFF_MS,
            rate_limit_bytes_per_sec,
            buffer_size: self.settings.copy.buffer_size,
            order_id: None,
            assignment_revision: None,
            fault: None,
            force_cross_device: false,
        })
    }

    fn transfer_request_from_state(
        &self,
        state: &TransferDialogState,
    ) -> Result<TransferRequest, String> {
        let options = self.transfer_options_from_state(state)?;
        Ok(TransferRequest {
            kind: Some(if state.move_it {
                TransferKind::Move
            } else {
                TransferKind::Copy
            }),
            sources: state.sources.iter().map(std::path::PathBuf::from).collect(),
            destination: std::path::PathBuf::from(state.destination.trim()),
            options,
        })
    }

    fn report_transfer_job_terminal(&mut self, job: &FileTransferJob) {
        match job.record.state {
            TransferJobState::Completed => {
                let text = format!(
                    "{} ({})",
                    self.t("status.done"),
                    rc_core::format::format_size_bytes(job.bytes_done.max(job.record.total_bytes))
                );
                self.report(text);
            }
            TransferJobState::Stopped => {
                self.report(self.t("status.cancelled"));
            }
            TransferJobState::Partial | TransferJobState::Failed => {
                let groups = job.grouped_exceptions();
                let message = if let Some(first) = groups.first() {
                    format!(
                        "{}: {} ({} item(s))",
                        first.message,
                        first
                            .items
                            .first()
                            .map(|item| item.source_path.display().to_string())
                            .unwrap_or_default(),
                        first.items.len()
                    )
                } else {
                    job.record
                        .reason
                        .clone()
                        .unwrap_or_else(|| "transfer failed".to_string())
                };
                self.report_error(message);
            }
            _ => {}
        }
    }

    fn report_transfer_summary_terminal(&mut self, summary: &FileTransferJobSummary) {
        match summary.record.state {
            TransferJobState::Completed => {
                let text = format!(
                    "{} ({})",
                    self.t("status.done"),
                    rc_core::format::format_size_bytes(
                        summary.bytes_done.max(summary.record.total_bytes)
                    )
                );
                self.report(text);
            }
            TransferJobState::Stopped => {
                self.report(self.t("status.cancelled"));
            }
            TransferJobState::Partial | TransferJobState::Failed => {
                let message = if summary.failed_items > 0 {
                    format!(
                        "{}: {} item(s) failed",
                        summary
                            .record
                            .reason
                            .clone()
                            .unwrap_or_else(|| "transfer failed".to_string()),
                        summary.failed_items
                    )
                } else {
                    summary
                        .record
                        .reason
                        .clone()
                        .unwrap_or_else(|| "transfer failed".to_string())
                };
                self.report_error(message);
            }
            _ => {}
        }
    }

    fn finish_transfer_refresh(&mut self, force: bool) -> bool {
        self.refresh_file_transfer_jobs(force);
        let mut refresh_panels = false;
        let terminal: Vec<FileTransferJobSummary> = self
            .file_transfer_summaries
            .iter()
            .filter(|summary| {
                summary.record.state.is_terminal()
                    && !self.reported_transfer_jobs.contains(&summary.record.id)
            })
            .cloned()
            .collect();
        for summary in terminal {
            let id = summary.record.id;
            self.reported_transfer_jobs.insert(id);
            let detail = self
                .file_transfer_jobs
                .iter()
                .find(|job| job.record.id == id)
                .cloned()
                .or_else(|| {
                    self.file_transfer_service.clone().and_then(|service| {
                        service.get_job(&self.transfer_owner(), id).ok().flatten()
                    })
                });
            if matches!(
                summary.record.state,
                TransferJobState::Partial | TransferJobState::Failed
            ) && let Some(detail) = detail.as_ref()
            {
                self.report_transfer_job_terminal(detail);
            } else {
                self.report_transfer_summary_terminal(&summary);
            }
            refresh_panels = true;
        }
        if refresh_panels && self.settings.behavior.refresh_after_operation {
            self.refresh_all();
        }
        self.has_active_transfers()
    }

    fn activate_transfer_job(
        &mut self,
        service: &FileTransferService,
        owner: &RoutingAuthorization,
        job: FileTransferJob,
        foreground: bool,
    ) -> Option<u64> {
        let now = now_unix();
        let id = job.record.id;
        self.next_job_id = self.next_job_id.max(id + 1);
        let summary = summary_from_job(&job);
        self.file_transfer_summaries
            .retain(|existing| existing.record.id != id);
        self.file_transfer_summaries.push(summary);
        // Jobs started in this session retain their exact detail for review/exception actions;
        // boot-loaded history remains summary-only unless expanded on demand.
        self.transfer_detail_retained.insert(id);
        self.file_transfer_jobs
            .retain(|existing| existing.record.id != id);
        self.file_transfer_jobs.push(job.clone());
        self.reported_transfer_jobs.remove(&id);
        self.dismissed_transfer_jobs.remove(&id);
        if job.record.state == TransferJobState::Failed {
            self.reported_transfer_jobs.insert(id);
            self.report_transfer_job_terminal(&job);
            self.close_dialogs();
            return Some(id);
        }
        if let Err(error) = service.start_job(owner, id, now) {
            self.report_error(error.to_string());
            self.reported_transfer_jobs.insert(id);
            self.refresh_file_transfer_jobs(true);
            self.close_dialogs();
            return Some(id);
        }
        self.close_dialogs();
        self.report(self.tf("status.copying", &[("count", "0"), ("total", "0")]));
        if foreground {
            // Foreground still runs off the UI thread; it opens the detailed progress manager
            // immediately so the user sees the operation they asked to run now.
            self.show_transfer_manager = true;
        }
        self.refresh_file_transfer_jobs(true);
        Some(id)
    }

    fn start_transfer_impl(
        &mut self,
        state: &TransferDialogState,
        foreground: bool,
    ) -> Option<u64> {
        if state.validate().is_err() {
            return None;
        }
        let Some(service) = self.file_transfer_service.clone() else {
            self.report_error(self.t("transfer.storage_unavailable"));
            return None;
        };
        let request = match self.transfer_request_from_state(state) {
            Ok(request) => request,
            Err(message) => {
                self.report_error(message);
                return None;
            }
        };
        let owner = self.transfer_owner();
        let now = now_unix();
        let job = match service.create_job(&owner, request, now) {
            Ok(job) => job,
            Err(error) => {
                self.report_error(error.to_string());
                return None;
            }
        };
        self.activate_transfer_job(&service, &owner, job, foreground)
    }

    /// GUI dialog path: validate quickly, then plan and persist on a worker thread. Returns true
    /// when the request was accepted (not when the job id exists yet).
    pub fn start_transfer_async(&mut self, state: &TransferDialogState, foreground: bool) -> bool {
        if let Err(message) = state.validate() {
            self.report_error(message);
            return false;
        }
        let Some(service) = self.file_transfer_service.clone() else {
            self.report_error(self.t("transfer.storage_unavailable"));
            return false;
        };
        let request = match self.transfer_request_from_state(state) {
            Ok(request) => request,
            Err(message) => {
                self.report_error(message);
                return false;
            }
        };
        let owner = self.transfer_owner();
        let now = now_unix();
        let (sender, receiver) = std::sync::mpsc::channel();
        let service_for_thread = service.clone();
        let owner_for_thread = owner.clone();
        let cancel = CancelToken::new();
        let cancel_for_thread = cancel.clone();
        std::thread::spawn(move || {
            let result = service_for_thread.create_job_cancellable(
                &owner_for_thread,
                request,
                now,
                &cancel_for_thread,
            );
            if cancel_for_thread.is_cancelled()
                && let Ok(job) = &result
            {
                // Cancellation won the race with planning: never let the late planned job stay
                // startable. Mark it stopped (it was never submitted to the dispatcher).
                let _ = service_for_thread.request_stop(&owner_for_thread, job.record.id, now);
            }
            let _ = sender.send(result);
        });
        self.pending_transfer_plans.push(PendingTransferPlan {
            id: next_pending_plan_id(),
            receiver,
            service,
            owner,
            foreground,
            cancel,
        });
        self.close_dialogs();
        true
    }

    pub(crate) fn has_pending_transfer_plans(&self) -> bool {
        !self.pending_transfer_plans.is_empty()
    }

    /// Local-only plan ids currently visible in the manager while planning is underway.
    pub fn pending_transfer_plan_ids(&self) -> Vec<u64> {
        self.pending_transfer_plans
            .iter()
            .filter(|plan| !plan.cancel.is_cancelled())
            .map(|plan| plan.id)
            .collect()
    }

    /// Cancel one in-flight planning worker. The token stops enumeration between entries and
    /// before commit; a late persisted job is stopped by the planning thread, never started.
    pub fn cancel_pending_transfer_plan(&mut self, plan_id: u64) -> bool {
        if let Some(index) = self
            .pending_transfer_plans
            .iter()
            .position(|plan| plan.id == plan_id)
        {
            let plan = self.pending_transfer_plans.remove(index);
            plan.cancel.cancel();
            self.report(self.t("status.cancelled"));
            return true;
        }
        false
    }

    fn poll_pending_transfer_plans(&mut self) -> bool {
        let mut finished = Vec::new();
        let mut index = 0;
        while index < self.pending_transfer_plans.len() {
            let result = self.pending_transfer_plans[index].receiver.try_recv();
            match result {
                Ok(value) => {
                    let plan = self.pending_transfer_plans.remove(index);
                    finished.push((plan, value));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => index += 1,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.pending_transfer_plans.remove(index);
                }
            }
        }
        for (plan, result) in finished {
            if plan.cancel.is_cancelled() {
                if let Ok(job) = &result {
                    let _ = plan
                        .service
                        .request_stop(&plan.owner, job.record.id, now_unix());
                }
                self.refresh_file_transfer_jobs(true);
                continue;
            }
            match result {
                Ok(job) => {
                    self.activate_transfer_job(&plan.service, &plan.owner, job, plan.foreground);
                }
                Err(error) => self.report_error(error.to_string()),
            }
        }
        self.has_pending_transfer_plans()
    }

    /// Start a copy/move on a worker thread (background queue).
    pub fn start_transfer(&mut self, state: &TransferDialogState) -> Option<u64> {
        self.start_transfer_impl(state, false)
    }

    /// Foreground choice also runs on a worker thread (never on the GUI thread) and shows the
    /// progress manager immediately.
    pub fn start_transfer_foreground(&mut self, state: &TransferDialogState) -> Option<u64> {
        self.start_transfer_impl(state, true)
    }

    /// Shared synchronous path for CLI/MCP/test callers. It plans/executes through the same
    /// durable queue and waits for the worker to reach an observed outcome.
    pub(crate) fn run_transfer_durable(&mut self, state: &TransferDialogState) -> CommandOutcome {
        if state.validate().is_err() {
            return CommandOutcome::Failed("invalid transfer".to_string());
        }
        let Some(service) = self.file_transfer_service.clone() else {
            let message = self.t("transfer.storage_unavailable");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        let request = match self.transfer_request_from_state(state) {
            Ok(request) => request,
            Err(message) => {
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let owner = self.transfer_owner();
        let now = now_unix();
        let job = match service.create_job(&owner, request, now) {
            Ok(job) => job,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let id = job.record.id;
        self.next_job_id = self.next_job_id.max(id + 1);
        if !job.record.state.is_terminal() {
            match service.start_job(&owner, id, now) {
                Ok(_) => {}
                Err(error) => {
                    let message = error.to_string();
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                }
            }
        }
        let finished = match service.wait_for_job(id) {
            Ok(job) => job,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        self.reported_transfer_jobs.insert(id);
        self.refresh_file_transfer_jobs(true);
        self.close_dialogs();
        if self.settings.behavior.refresh_after_operation {
            self.refresh_all();
        }
        self.report_transfer_outcome(&finished)
    }

    fn report_transfer_outcome(&mut self, finished: &FileTransferJob) -> CommandOutcome {
        match finished.record.state {
            TransferJobState::Completed => {
                let text = format!(
                    "{} ({})",
                    self.t("status.done"),
                    rc_core::format::format_size_bytes(
                        finished.bytes_done.max(finished.record.total_bytes)
                    )
                );
                self.report(text);
                CommandOutcome::Ok
            }
            TransferJobState::Stopped => {
                let message = self.t("status.cancelled");
                self.report(message.clone());
                CommandOutcome::Failed(message)
            }
            TransferJobState::Partial | TransferJobState::Failed => {
                let groups = finished.grouped_exceptions();
                let message = if let Some(first) = groups.first() {
                    format!(
                        "{}: {} ({} item(s))",
                        first.message,
                        first
                            .items
                            .first()
                            .map(|item| item.source_path.display().to_string())
                            .unwrap_or_default(),
                        first.items.len()
                    )
                } else {
                    finished
                        .record
                        .reason
                        .clone()
                        .unwrap_or_else(|| "transfer failed".to_string())
                };
                self.report_error(message.clone());
                CommandOutcome::Failed(message)
            }
            _ => CommandOutcome::None,
        }
    }

    /// Briefly lock the model to validate the request and snapshot the service/owner/settings.
    pub(crate) fn prepare_external_transfer(
        &mut self,
        state: &TransferDialogState,
    ) -> Result<PreparedExternalTransfer, String> {
        state.validate()?;
        let Some(service) = self.file_transfer_service.clone() else {
            return Err(self.t("transfer.storage_unavailable"));
        };
        let request = self.transfer_request_from_state(state)?;
        Ok(PreparedExternalTransfer {
            service,
            owner: self.transfer_owner(),
            request,
            now: now_unix(),
        })
    }

    /// Make a newly started external transfer visible to the UI without holding the lock during
    /// planning, execution or waiting.
    pub(crate) fn note_external_transfer_started(&mut self) {
        self.refresh_file_transfer_jobs(true);
    }

    /// Record/report the exact finished job returned by the service wait (never inferred by id
    /// ordering or display list).
    pub(crate) fn finish_external_transfer(
        &mut self,
        id: u64,
        finished: &FileTransferJob,
    ) -> CommandOutcome {
        self.reported_transfer_jobs.insert(id);
        self.refresh_file_transfer_jobs(true);
        self.close_dialogs();
        if self.settings.behavior.refresh_after_operation {
            self.refresh_all();
        }
        self.report_transfer_outcome(finished)
    }

    /// Advance delete handles and durable file-transfer snapshots. Returns true while at least
    /// one operation is active (queued, running or stopping).
    pub fn poll_transfers(&mut self) -> bool {
        let pending_active = self.poll_pending_transfer_plans();
        let mut finished: Vec<OpResult> = Vec::new();
        for handle in self.transfers.iter_mut() {
            if !handle.poll() {
                finished.push(handle.result.clone().unwrap_or(OpResult::Cancelled));
            }
        }
        self.transfers.retain(|handle| !handle.is_finished());
        let mut refresh = false;
        for result in finished {
            match result {
                OpResult::Finished { files, bytes } => {
                    let text = format!(
                        "{} ({})",
                        self.t("status.done"),
                        rc_core::format::format_size_bytes(bytes)
                    );
                    self.report(text);
                    let _ = files;
                    refresh = true;
                }
                OpResult::Cancelled => {
                    self.report(self.t("status.cancelled"));
                    refresh = true;
                }
                OpResult::Failed(message) => self.report_error(message),
            }
        }
        if refresh && self.settings.behavior.refresh_after_operation {
            self.refresh_all();
        }
        self.finish_transfer_refresh(false) || pending_active
    }

    pub fn has_active_file_transfers(&self) -> bool {
        self.file_transfer_summaries.iter().any(|summary| {
            matches!(
                summary.record.state,
                TransferJobState::Queued | TransferJobState::Running | TransferJobState::Stopping
            )
        })
    }

    pub fn has_active_transfers(&self) -> bool {
        !self.transfers.is_empty()
            || self.has_active_file_transfers()
            || self.has_pending_transfer_plans()
    }

    /// Cancel one operation by its job id. A denied or stale request does not signal a worker.
    pub fn cancel_transfer(&mut self, id: u64) -> bool {
        if let Some(handle) = self.transfers.iter().find(|handle| handle.id == id) {
            handle.cancel();
            return true;
        }
        let Some(service) = self.file_transfer_service.clone() else {
            return false;
        };
        let owner = self.transfer_owner();
        match service.request_stop(&owner, id, now_unix()) {
            Ok(()) => {
                self.refresh_file_transfer_jobs(true);
                true
            }
            Err(error) => {
                self.report_error(error.to_string());
                false
            }
        }
    }

    /// Cancel every active operation.
    pub fn cancel_transfers(&mut self) {
        for handle in self.transfers.iter() {
            handle.cancel();
        }
        for plan in self.pending_transfer_plans.iter() {
            plan.cancel.cancel();
        }
        let Some(service) = self.file_transfer_service.clone() else {
            return;
        };
        let owner = self.transfer_owner();
        let ids: Vec<u64> = self
            .file_transfer_summaries
            .iter()
            .filter(|summary| {
                matches!(
                    summary.record.state,
                    TransferJobState::Queued | TransferJobState::Running | TransferJobState::Paused
                )
            })
            .map(|summary| summary.record.id)
            .collect();
        for id in ids {
            let _ = service.request_stop(&owner, id, now_unix());
        }
        self.refresh_file_transfer_jobs(true);
    }

    /// Aggregate progress of active jobs: (fraction 0..1, current file).
    pub fn transfer_progress(&self) -> Option<(f32, String)> {
        let mut fractions = Vec::new();
        if let Some(service) = &self.file_transfer_service {
            for summary in &self.file_transfer_summaries {
                if matches!(
                    summary.record.state,
                    TransferJobState::Queued
                        | TransferJobState::Running
                        | TransferJobState::Stopping
                ) {
                    if let Some((fraction, current)) = service.live_progress(summary.record.id) {
                        fractions.push((fraction, current));
                    } else {
                        fractions.push((summary.fraction(), String::new()));
                    }
                }
            }
        }
        for handle in &self.transfers {
            fractions.push((
                handle.progress.fraction(),
                handle.progress.current_file.clone(),
            ));
        }
        if fractions.is_empty() {
            return None;
        }
        let total: f32 = fractions.iter().map(|(fraction, _)| *fraction).sum();
        let fraction = total / fractions.len() as f32;
        let current = fractions
            .iter()
            .find_map(|(_, current)| (!current.is_empty()).then(|| current.clone()))
            .unwrap_or_default();
        Some((fraction, current))
    }

    /// True while any operation is actively queued, running or stopping.
    pub fn is_busy(&self) -> bool {
        self.has_active_transfers()
    }

    pub fn transfer_pause(&mut self, id: u64) -> bool {
        self.transfer_control(id, |service, owner, now| service.pause_job(owner, id, now))
    }

    pub fn transfer_resume(&mut self, id: u64) -> bool {
        self.transfer_control(id, |service, owner, now| {
            service.resume_job(owner, id, now).map(|_| ())
        })
    }

    pub fn transfer_request_stop(&mut self, id: u64) -> bool {
        self.cancel_transfer(id)
    }

    fn transfer_control(
        &mut self,
        _id: u64,
        action: impl FnOnce(
            &FileTransferService,
            &RoutingAuthorization,
            i64,
        ) -> Result<(), TransferError>,
    ) -> bool {
        let Some(service) = self.file_transfer_service.clone() else {
            return false;
        };
        let owner = self.transfer_owner();
        match action(&service, &owner, now_unix()) {
            Ok(()) => {
                self.refresh_file_transfer_jobs(true);
                true
            }
            Err(error) => {
                self.report_error(error.to_string());
                false
            }
        }
    }

    pub fn transfer_set_priority(&mut self, id: u64, priority: u8) -> bool {
        self.transfer_control(id, |service, owner, now| {
            service.set_priority(owner, id, priority, now)
        })
    }

    pub fn transfer_set_rate_limit(
        &mut self,
        id: u64,
        rate_limit_bytes_per_sec: Option<u64>,
    ) -> bool {
        self.transfer_control(id, |service, owner, now| {
            service.set_rate_limit(owner, id, rate_limit_bytes_per_sec, now)
        })
    }

    /// Apply a reviewed bulk action to a job's grouped exceptions and resume processing.
    pub fn transfer_bulk_action(&mut self, id: u64, action: TransferBulkAction) -> bool {
        let Some(service) = self.file_transfer_service.clone() else {
            return false;
        };
        let owner = self.transfer_owner();
        let now = now_unix();
        match service.bulk_action(&owner, id, action, now) {
            Ok(job) => {
                if matches!(
                    job.record.state,
                    TransferJobState::Paused | TransferJobState::Partial
                ) {
                    match service.resume_job(&owner, id, now) {
                        Ok(_) => {}
                        Err(error) => self.report_error(error.to_string()),
                    }
                }
                self.refresh_file_transfer_jobs(true);
                true
            }
            Err(error) => {
                self.report_error(error.to_string());
                false
            }
        }
    }

    pub fn transfer_dismiss(&mut self, id: u64) {
        let terminal = self
            .file_transfer_summaries
            .iter()
            .find(|summary| summary.record.id == id)
            .is_some_and(|summary| summary.record.state.is_terminal());
        if terminal {
            self.dismissed_transfer_jobs.insert(id);
            self.file_transfer_summaries
                .retain(|summary| summary.record.id != id);
            self.file_transfer_jobs.retain(|job| job.record.id != id);
            self.transfer_detail_expanded.remove(&id);
            self.transfer_detail_retained.remove(&id);
        }
    }
}
