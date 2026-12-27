//! Background interactive model discovery (Milestone 2B.1).
//!
//! Interactive callers (Setup Guide, Providers view, Model Library and workload repair) start a
//! bounded worker that only lists models through the existing provider adapter. The worker never
//! mutates the catalogue or writes evidence. Observations return to the owner thread and are
//! revalidated against the current connection binding before any model, health, evidence,
//! selection or settings change is merged into the live catalogue. A cancelled or superseded
//! attempt therefore cannot publish stale data or disturb a newer attempt.

use super::ai_wizard::{TaskFault, WizardTask};
use super::provider_inspection::reachability_explanation;
use super::provider_verification_job::verification_fingerprint;
use super::{CommandOutcome, Model};
use rc_core::model_catalog::ModelCatalog;
use rc_core::provider_evidence::{EvidenceSource, ModelListingSource};
use rc_core::providers::{self, ProviderConnection};
use rc_llm::Provider;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// Upper bound for one interactive listing attempt. It sits above the provider timeout (5 s) and
/// below a human's patience; cancellation is still immediate from the UI, and late worker results
/// are ignored.
pub const MAX_DISCOVERY_TIMEOUT_SECONDS: u64 = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderDiscoveryState {
    Running,
    CancelRequested,
    Stopped,
    Finished,
    Failed,
    TimedOut,
    Stale,
}

impl ProviderDiscoveryState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::CancelRequested => "cancel_requested",
            Self::Stopped => "stopped",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Stale => "stale",
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Running => "setup.discover.state.running",
            Self::CancelRequested => "setup.discover.state.cancelling",
            Self::Stopped => "setup.discover.state.stopped",
            Self::Finished => "setup.discover.state.finished",
            Self::Failed => "setup.discover.state.failed",
            Self::TimedOut => "setup.discover.state.timed_out",
            Self::Stale => "setup.discover.state.stale",
        }
    }

    pub fn active(self) -> bool {
        matches!(self, Self::Running | Self::CancelRequested)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderDiscoveryView {
    pub connection_id: String,
    pub attempt: u64,
    pub state: ProviderDiscoveryState,
    pub message: String,
    pub note: Option<String>,
    pub finished: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderDiscoveryFault {
    TimedOut,
    Interrupted,
}

impl From<TaskFault> for ProviderDiscoveryFault {
    fn from(fault: TaskFault) -> Self {
        match fault {
            TaskFault::TimedOut => Self::TimedOut,
            TaskFault::Interrupted => Self::Interrupted,
        }
    }
}

struct DiscoveryWorkerInput {
    provider: Result<Arc<dyn Provider>, String>,
}

struct DiscoveryWorkerResult {
    listed: Vec<rc_llm::Model>,
    observed_listing: Option<ModelListingSource>,
    surface: Option<rc_llm::ProviderSurface>,
    failure: Option<String>,
    unreachable_explanation: Option<String>,
}

/// One background listing attempt for one connection. The worker owns no scratch file and writes
/// no evidence; only the current owner job may merge its in-memory observation.
pub struct ProviderDiscoveryJob {
    pub connection_id: String,
    pub attempt: u64,
    pub state: ProviderDiscoveryState,
    pub message: String,
    pub note: Option<String>,
    connection_fingerprint: String,
    key_generation: u64,
    task: Option<WizardTask<DiscoveryWorkerResult, ProviderDiscoveryFault>>,
}

fn run_discovery_worker(input: DiscoveryWorkerInput) -> DiscoveryWorkerResult {
    match input.provider {
        Err(message) => DiscoveryWorkerResult {
            listed: Vec::new(),
            observed_listing: None,
            surface: None,
            failure: Some(message),
            unreachable_explanation: None,
        },
        Ok(provider) => match provider.list_models() {
            Ok(listed) => DiscoveryWorkerResult {
                listed,
                observed_listing: provider.last_model_listing(),
                surface: provider.last_surface(),
                failure: None,
                unreachable_explanation: None,
            },
            Err(error) => DiscoveryWorkerResult {
                listed: Vec::new(),
                observed_listing: provider.last_model_listing(),
                surface: provider.last_surface(),
                failure: Some(rc_core::provider_evidence::sanitize_explanation(
                    &error.to_string(),
                )),
                unreachable_explanation: reachability_explanation(&error),
            },
        },
    }
}

impl Model {
    pub(crate) fn next_provider_attempt(&mut self) -> u64 {
        self.provider_job_attempt_seq = self.provider_job_attempt_seq.wrapping_add(1).max(1);
        self.provider_job_attempt_seq
    }

    pub fn provider_discovery_view(&self, connection_id: &str) -> Option<ProviderDiscoveryView> {
        self.provider_discovery_jobs
            .get(connection_id)
            .map(|job| ProviderDiscoveryView {
                connection_id: job.connection_id.clone(),
                attempt: job.attempt,
                state: job.state,
                message: job.message.clone(),
                note: job.note.clone(),
                finished: !job.state.active() && job.task.is_none(),
            })
    }

    /// True while any discovery worker still needs polling (running or unwinding cancellation).
    pub fn provider_discovery_running(&self) -> bool {
        self.provider_discovery_jobs
            .values()
            .any(|job| job.state.active())
    }

    pub fn provider_discovery_active(&self, connection_id: &str) -> bool {
        self.provider_discovery_jobs
            .get(connection_id)
            .is_some_and(|job| job.state.active())
    }

    /// Cancel one interactive listing. The UI immediately stops waiting; the worker may still be
    /// unwinding its bounded HTTP request, and its late result is ignored.
    pub fn cancel_provider_discovery(&mut self, connection_id: &str) {
        let cancelling = self.t("setup.discover.cancelling").to_string();
        if let Some(job) = self.provider_discovery_jobs.get_mut(connection_id) {
            if job.state == ProviderDiscoveryState::Running {
                job.state = ProviderDiscoveryState::CancelRequested;
                job.message = cancelling;
            }
            if let Some(task) = &job.task {
                task.cancel();
            }
        }
    }

    /// Start an interactive discovery off the UI thread. Repeating a request while the same
    /// connection is already being listed returns `Ok(())` without starting a second call.
    pub fn start_provider_discovery(&mut self, connection_id: &str) -> Result<(), String> {
        if let Some(job) = self.provider_discovery_jobs.get(connection_id)
            && job.state == ProviderDiscoveryState::Running
            && job.task.is_some()
        {
            return Ok(());
        }
        let connection = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .cloned()
            .ok_or_else(|| self.tf("ai.route.unknown_connection", &[("id", connection_id)]))?;
        connection.validate().map_err(|error| error.to_string())?;
        let reaches_remote = self.connection_reaches_remote(&connection);
        if reaches_remote && !self.settings.agent.allow_remote_models {
            return Err(self.t("ai.strata.remote_denied").to_string());
        }
        let provider = self.provider_for_connection(&connection);
        let attempt = self.next_provider_attempt();
        let fingerprint = verification_fingerprint(self, &connection, None);
        let key_generation =
            super::provider_verification_job::credential_generation_for(self, &connection);
        let input = DiscoveryWorkerInput { provider };
        let task = WizardTask::start(
            Duration::from_secs(MAX_DISCOVERY_TIMEOUT_SECONDS),
            move |_control| Ok(run_discovery_worker(input)),
        );
        let message = self.t("setup.discover.running").to_string();
        self.provider_discovery_jobs.insert(
            connection_id.to_string(),
            ProviderDiscoveryJob {
                connection_id: connection_id.to_string(),
                attempt,
                state: ProviderDiscoveryState::Running,
                message,
                note: None,
                connection_fingerprint: fingerprint,
                key_generation,
                task: Some(task),
            },
        );
        Ok(())
    }

    fn discovery_binding_current(&self, job: &ProviderDiscoveryJob) -> Option<ProviderConnection> {
        let connection = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == job.connection_id)?
            .clone();
        if verification_fingerprint(self, &connection, None) != job.connection_fingerprint {
            return None;
        }
        if super::provider_verification_job::credential_generation_for(self, &connection)
            != job.key_generation
        {
            return None;
        }
        if self.connection_reaches_remote(&connection) && !self.settings.agent.allow_remote_models {
            return None;
        }
        Some(connection)
    }

    fn discovery_note(&self, connection_id: &str, report: &providers::DiscoveryReport) -> String {
        let mut note = self.tf(
            "ai.route.discovered",
            &[
                ("id", connection_id),
                ("added", &report.added.len().to_string()),
                ("refreshed", &report.refreshed.len().to_string()),
                ("missing", &report.missing.len().to_string()),
            ],
        );
        if !report.unmapped.is_empty() {
            let names: Vec<&str> = report.unmapped.iter().map(String::as_str).collect();
            note.push_str(&self.tf("ai.route.unmapped", &[("names", &names.join(", "))]));
        }
        if !report.added.is_empty() {
            note.push_str(&self.t("ai.route.discovered_off"));
        }
        note
    }

    /// Merge a validated listing result into the *current* live catalogue. Unrelated edits made
    /// while the worker ran survive because only this connection's observed metadata is touched.
    fn apply_discovery_result(
        &mut self,
        job: &mut ProviderDiscoveryJob,
        connection: &ProviderConnection,
        result: DiscoveryWorkerResult,
        now: i64,
    ) {
        let observed_listing = result.observed_listing;
        if let Some(surface) = result.surface {
            self.provider_surfaces
                .borrow_mut()
                .insert(connection.id.clone(), surface);
        }
        if let Some(failure) = result.failure {
            let candidate = self.settings.agent.model_catalog.clone();
            if matches!(
                observed_listing,
                Some(ModelListingSource::ManualFallback | ModelListingSource::UnsupportedEndpoint)
            ) {
                let _ =
                    self.record_listing_outcome(&candidate, connection, observed_listing, &[], now);
            }
            if let Some(explanation) = result.unreachable_explanation {
                self.record_connection_unreachable(
                    connection,
                    &explanation,
                    EvidenceSource::ProviderListing,
                    now,
                );
            }
            let message = self.tf(
                "ai.route.discover_failed",
                &[("id", &connection.id), ("reason", &failure)],
            );
            job.state = ProviderDiscoveryState::Failed;
            job.message = message.clone();
            job.note = None;
            self.report_error(&message);
            return;
        }
        let observed = super::routing::observed_from_provider(&result.listed);
        let mut candidate = self.settings.agent.model_catalog.clone();
        let report = match providers::observe(&mut candidate, &connection.id, &observed, now) {
            Ok(report) => report,
            Err(error) => {
                let message = error.to_string();
                job.state = ProviderDiscoveryState::Failed;
                job.message = message.clone();
                job.note = None;
                self.report_error(&message);
                return;
            }
        };
        let _ = self.record_listing_outcome(
            &candidate,
            connection,
            observed_listing,
            &result.listed,
            now,
        );
        self.record_connection_reachable(
            connection,
            "model discovery listed models",
            EvidenceSource::ProviderListing,
            now,
        );
        if let Err(error) = candidate.validate() {
            let message = format!("{error:?}");
            job.state = ProviderDiscoveryState::Failed;
            job.message = message.clone();
            job.note = None;
            self.report_error(&message);
            return;
        }
        self.settings.agent.model_catalog = candidate;
        self.mark_settings_dirty();
        let note = self.discovery_note(&connection.id, &report);
        job.state = ProviderDiscoveryState::Finished;
        job.note = Some(note.clone());
        job.message = note.clone();
        self.report(note);
    }

    /// Poll all background discovery jobs from the app update loop.
    pub fn poll_provider_discovery(&mut self) -> bool {
        let ids: Vec<String> = self.provider_discovery_jobs.keys().cloned().collect();
        let mut changed = false;
        for id in ids {
            let Some(mut job) = self.provider_discovery_jobs.remove(&id) else {
                continue;
            };
            let result = {
                let Some(task) = &job.task else {
                    self.provider_discovery_jobs.insert(id, job);
                    continue;
                };
                match task.poll() {
                    Some(result) => result,
                    None => {
                        self.provider_discovery_jobs.insert(id, job);
                        continue;
                    }
                }
            };
            job.task = None;
            changed = true;
            if job.state == ProviderDiscoveryState::CancelRequested {
                job.state = ProviderDiscoveryState::Stopped;
                job.message = self.t("setup.discover.stopped").to_string();
                self.provider_discovery_jobs.insert(id, job);
                continue;
            }
            match result {
                Ok(result) => {
                    let Some(connection) = self.discovery_binding_current(&job) else {
                        job.state = ProviderDiscoveryState::Stale;
                        job.message = self.t("setup.discover.stale").to_string();
                        self.provider_discovery_jobs.insert(id, job);
                        continue;
                    };
                    let now = chrono::Local::now().timestamp();
                    self.apply_discovery_result(&mut job, &connection, result, now);
                }
                Err(ProviderDiscoveryFault::TimedOut) => {
                    job.state = ProviderDiscoveryState::TimedOut;
                    job.message = self.t("setup.discover.timed_out").to_string();
                }
                Err(ProviderDiscoveryFault::Interrupted) => {
                    job.state = ProviderDiscoveryState::Failed;
                    job.message = self.t("setup.discover.interrupted").to_string();
                }
            }
            self.provider_discovery_jobs.insert(id, job);
        }
        changed
    }

    /// Start interactive discovery and report the immediate acknowledgement. Completion reports
    /// the validated merge result from `poll_provider_discovery`.
    pub fn discover_models_background(&mut self, connection_id: &str) -> CommandOutcome {
        match self.start_provider_discovery(connection_id) {
            Ok(()) => {
                let message = self.tf("setup.discover.started", &[("id", connection_id)]);
                self.report(message);
                CommandOutcome::Ok
            }
            Err(message) => {
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Compatibility entry point for non-interactive callers/tests. UI paths use
    /// `start_provider_discovery` instead.
    pub fn discover_models_in_background_or_sync(
        &mut self,
        connection_id: &str,
        background: bool,
    ) -> CommandOutcome {
        if background {
            match self.start_provider_discovery(connection_id) {
                Ok(()) => CommandOutcome::Ok,
                Err(message) => {
                    self.report_error(&message);
                    CommandOutcome::Failed(message)
                }
            }
        } else {
            self.discover_models(connection_id)
        }
    }
}

#[allow(dead_code)]
fn _keep_type(_: &ModelCatalog, _: &BTreeMap<String, ProviderDiscoveryJob>) {}
