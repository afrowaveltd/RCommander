//! Background active provider verification for Setup Guide and Providers view (Milestone 2B).
//!
//! Passive inspection stays offline. Active checks run on a worker thread through the existing
//! provider adapter, dispatcher, quota ledger and transport, write their evidence to a temporary
//! job file, and are merged into the profile evidence only when the connection/model
//! configuration fingerprint is still current. A stale or cancelled job can therefore never
//! overwrite newer state.

use super::Model;
use super::ai_wizard::{TaskFault, WizardTask};
use super::provider_inspection::reachability_explanation;
use rc_core::config::Settings;
use rc_core::model_catalog::{ModelCatalog, ModelProfile};
use rc_core::provider_evidence::{
    EvidenceContext, EvidenceEnvironment, EvidenceSource, EvidenceStatus, ModelListingSource,
    ProviderEvidenceStore, StreamOptionsOutcome, evidence_fingerprint,
};
use rc_core::provider_operations::ProviderOperation;
use rc_core::providers::{self, ProviderConnection, ProviderKind};
use rc_runtime::dispatch::{
    DispatchOutcome, DispatchRequest, Dispatcher, LlmBackend, ProviderCredentials,
};
use rc_runtime::provider_inspection as inspection;
use rc_runtime::provider_verification::{
    MAX_VERIFICATION_GENERATION_TIMEOUT_SECONDS, MAX_VERIFICATION_METADATA_TIMEOUT_SECONDS,
    VerificationReport, VerificationScope, VerificationStep,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A fault produced by the verification job mechanism itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderVerificationFault {
    Failed(String),
    TimedOut,
    Interrupted,
}

impl From<TaskFault> for ProviderVerificationFault {
    fn from(fault: TaskFault) -> Self {
        match fault {
            TaskFault::TimedOut => Self::TimedOut,
            TaskFault::Interrupted => Self::Interrupted,
        }
    }
}

/// Public, cheap view of the current verification job for views/tests.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderVerificationView {
    pub connection_id: String,
    pub model_id: Option<String>,
    pub metadata_only: bool,
    pub state: ProviderVerificationState,
    pub message: String,
    pub report: Option<VerificationReport>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderVerificationState {
    Running,
    Finished,
    Failed,
    Cancelled,
    Stale,
}

impl ProviderVerificationState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Stale => "stale",
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Running => "setup.verify.state.running",
            Self::Finished => "setup.verify.state.finished",
            Self::Failed => "setup.verify.state.failed",
            Self::Cancelled => "setup.verify.state.cancelled",
            Self::Stale => "setup.verify.state.stale",
        }
    }
}

/// One in-flight or completed background verification.
pub struct ProviderVerificationJob {
    pub connection_id: String,
    pub model_id: Option<String>,
    pub scope: VerificationScope,
    pub state: ProviderVerificationState,
    pub message: String,
    pub report: Option<VerificationReport>,
    connection_fingerprint: String,
    model_fingerprint: Option<String>,
    temp_path: PathBuf,
    task: Option<WizardTask<VerificationReport, ProviderVerificationFault>>,
}

struct WorkerInput {
    connection: ProviderConnection,
    model: Option<ModelProfile>,
    catalogue: ModelCatalog,
    provider: Result<Arc<dyn rc_llm::Provider>, String>,
    proxy: rc_core::network::ProxySettings,
    credentials: ProviderCredentials,
    ledger: Option<Arc<Mutex<rc_core::quota::QuotaLedger>>>,
    scope: VerificationScope,
    allow_remote: bool,
    allow_remote_models: bool,
    adapter_id: String,
    adapter_version: String,
    definition_digest: Option<String>,
    evidence_path: PathBuf,
    now: i64,
}

/// Configuration/identity fingerprint used to reject late results.
fn verification_fingerprint(
    model: &Model,
    connection: &ProviderConnection,
    profile: Option<&ModelProfile>,
) -> String {
    let adapter = rc_core::provider_operations::builtin::for_kind(connection.kind);
    let protocol_version = inspection::protocol_version_of_kind(connection.kind);
    let digest = model.connection_definition_digest(connection);
    evidence_fingerprint(&EvidenceContext {
        connection,
        model: profile,
        adapter_id: &adapter.id,
        adapter_version: &adapter.version,
        protocol_version: Some(protocol_version),
        definition_digest: digest.as_deref(),
    })
}

fn record_health_at(path: &Path, input: &WorkerInput, reachable: bool, explanation: &str) {
    let _ = inspection::record_health(
        Some(path),
        &input.connection,
        &input.adapter_id,
        &input.adapter_version,
        input.definition_digest.as_deref(),
        reachable,
        explanation,
        EvidenceSource::ActiveProbe,
        input.now,
    );
}

fn record_listing_at(
    path: &Path,
    input: &WorkerInput,
    observed: Option<ModelListingSource>,
    listed: &[rc_llm::Model],
) -> bool {
    let pairs: Vec<(String, Option<u64>)> = listed
        .iter()
        .map(|model| {
            (
                model.id.clone(),
                model.context_tokens.map(|tokens| tokens.get()),
            )
        })
        .collect();
    let ok = inspection::record_listing_evidence(
        Some(path),
        &input.connection,
        &input.adapter_id,
        &input.adapter_version,
        input.definition_digest.as_deref(),
        observed,
        &pairs,
        EvidenceSource::ActiveProbe,
        input.now,
    )
    .is_ok();
    if matches!(
        inspection::listing_observation(&input.connection, observed),
        ModelListingSource::RemoteDiscovery
    ) {
        for model in listed {
            let Some(tokens) = model.context_tokens else {
                continue;
            };
            let Some(profile) = input.catalogue.models.iter().find(|profile| {
                profile.connection_id == input.connection.id && profile.model_id == model.id
            }) else {
                continue;
            };
            let _ = inspection::record_model_evidence(
                Some(path),
                &input.connection,
                profile,
                &input.adapter_id,
                &input.adapter_version,
                input.definition_digest.as_deref(),
                ProviderOperation::GetContextLimit,
                EvidenceStatus::Verified,
                EvidenceSource::ActiveProbe,
                format!("provider listing explicitly reported {tokens} context tokens"),
                input.now,
            );
        }
    }
    ok
}

fn record_model_at(
    path: &Path,
    input: &WorkerInput,
    model: &ModelProfile,
    operation: ProviderOperation,
    status: EvidenceStatus,
    explanation: &str,
) {
    let _ = inspection::record_evidence_in(
        Some(path),
        &input.connection,
        Some(model),
        &input.adapter_id,
        &input.adapter_version,
        input.definition_digest.as_deref(),
        operation,
        status,
        EvidenceSource::ActiveProbe,
        input.scope.environment,
        explanation,
        input.now,
    );
}

fn describe_outcome(outcome: &DispatchOutcome) -> String {
    match outcome {
        DispatchOutcome::Answered { .. } => "the provider answered".into(),
        DispatchOutcome::Refused { refusal } => {
            format!("request refused by admission: {refusal:?}")
        }
        DispatchOutcome::Unresolvable { error } => {
            format!("model could not be resolved: {error:?}")
        }
        DispatchOutcome::InvalidGeneration { error } => format!("invalid generation: {error:?}"),
        DispatchOutcome::NotReserved { error } => format!("quota reservation failed: {error:?}"),
        DispatchOutcome::NotPersisted { error } => {
            format!("quota ledger could not be written: {error}")
        }
        DispatchOutcome::RateLimited { .. } => {
            "the provider rate-limited the verification request".into()
        }
        DispatchOutcome::Failed { error, .. } => error.clone(),
    }
}

fn run_worker(
    input: WorkerInput,
    control: &rc_llm::StreamControl,
) -> Result<VerificationReport, ProviderVerificationFault> {
    let path = input.evidence_path.clone();
    let mut steps: Vec<VerificationStep> = Vec::new();
    let mut recorded = 0usize;
    let scope = input.scope;

    if scope.metadata {
        match &input.provider {
            Ok(provider) => match provider.list_models() {
                Ok(listed) => {
                    let observed = provider.last_model_listing();
                    if record_listing_at(&path, &input, observed, &listed) {
                        recorded += 1;
                    }
                    record_health_at(
                        &path,
                        &input,
                        true,
                        "an explicit metadata verification listed models",
                    );
                    let listing = inspection::listing_observation(&input.connection, observed);
                    steps.push(VerificationStep {
                        step: "metadata_listing".into(),
                        ok: true,
                        detail: format!("listed {} model(s) ({})", listed.len(), listing.code()),
                    });
                }
                Err(error) => {
                    let observed = provider.last_model_listing();
                    if matches!(
                        observed,
                        Some(
                            ModelListingSource::ManualFallback
                                | ModelListingSource::UnsupportedEndpoint
                        )
                    ) && record_listing_at(&path, &input, observed, &[])
                    {
                        recorded += 1;
                    }
                    if let Some(explanation) = reachability_explanation(&error) {
                        record_health_at(&path, &input, false, &explanation);
                    }
                    steps.push(VerificationStep {
                        step: "metadata_listing".into(),
                        ok: false,
                        detail: rc_core::provider_evidence::sanitize_explanation(
                            &error.to_string(),
                        ),
                    });
                }
            },
            Err(error) => steps.push(VerificationStep {
                step: "metadata_listing".into(),
                ok: false,
                detail: rc_core::provider_evidence::sanitize_explanation(error),
            }),
        }
    }

    if scope.generation
        && let Some(model) = &input.model
    {
        let resolved = providers::resolve(&input.catalogue, &model.id)
            .map_err(|error| ProviderVerificationFault::Failed(error.to_string()))?;
        let mut request = DispatchRequest::new(
            format!("capability-verify-{}-{}", input.now, input.connection.id),
            model.id.clone(),
            vec![rc_llm::Message::user("Reply with OK.")],
            8,
            u64::from(scope.output_limit()),
        );
        request.allow_remote = !resolved.local && (input.allow_remote_models || input.allow_remote);
        let max_metadata = MAX_VERIFICATION_METADATA_TIMEOUT_SECONDS;
        let max_generation = MAX_VERIFICATION_GENERATION_TIMEOUT_SECONDS;
        let backend = LlmBackend {
            timeout: Some(Duration::from_secs(
                input
                    .connection
                    .timeout_seconds
                    .filter(|seconds| *seconds > 0)
                    .unwrap_or(max_metadata)
                    .min(max_metadata),
            )),
            generation_timeout: Some(Duration::from_secs(
                input
                    .connection
                    .generation_timeout_seconds
                    .filter(|seconds| *seconds > 0)
                    .unwrap_or(max_generation)
                    .min(max_generation),
            )),
            proxy: input.proxy.clone(),
            credentials: input.credentials.clone(),
            ..LlmBackend::default()
        };
        let dispatcher = Dispatcher::new(backend);
        let Some(ledger) = input.ledger.as_ref() else {
            return Err(ProviderVerificationFault::Failed(
                "the quota ledger is unavailable for an inference verification".into(),
            ));
        };
        let Ok(mut guard) = ledger.lock() else {
            return Err(ProviderVerificationFault::Failed(
                "the quota ledger lock is poisoned".into(),
            ));
        };
        let mut text_seen = false;
        let outcome = dispatcher.dispatch_stream(
            &input.catalogue,
            &mut guard,
            &request,
            control,
            &mut |event| {
                if let rc_llm::StreamEvent::Text(text) = event
                    && !text.is_empty()
                {
                    text_seen = true;
                }
            },
            input.now,
        );
        drop(guard);
        let stream_options = dispatcher.backend().take_last_stream_options();
        match outcome {
            DispatchOutcome::Answered { reply, receipt } => {
                record_model_at(
                    &path,
                    &input,
                    model,
                    ProviderOperation::Generate,
                    EvidenceStatus::Verified,
                    "an explicit bounded verification request received an answer",
                );
                recorded += 1;
                let streaming_verified =
                    resolved.streaming && (text_seen || !reply.content.is_empty());
                if streaming_verified {
                    record_model_at(
                        &path,
                        &input,
                        model,
                        ProviderOperation::Stream,
                        EvidenceStatus::Verified,
                        "a streamed verification request produced a validated response",
                    );
                    recorded += 1;
                }
                let usage_verified = receipt.reported_tokens.is_some() && !receipt.usage_missing;
                record_model_at(
                    &path,
                    &input,
                    model,
                    ProviderOperation::GetUsage,
                    if usage_verified {
                        EvidenceStatus::Verified
                    } else {
                        EvidenceStatus::NotObserved
                    },
                    if usage_verified {
                        "the verification response reported token usage"
                    } else {
                        "the verification response did not report usage; accounting used a reservation estimate"
                    },
                );
                recorded += 1;
                if let Some(outcome) = stream_options {
                    match outcome {
                        StreamOptionsOutcome::Accepted => {
                            record_model_at(
                                &path,
                                &input,
                                model,
                                ProviderOperation::StreamOptions,
                                EvidenceStatus::Verified,
                                "the server accepted a streaming request with stream_options.include_usage",
                            );
                            recorded += 1;
                        }
                        StreamOptionsOutcome::RejectedFallback => {
                            record_model_at(
                                &path,
                                &input,
                                model,
                                ProviderOperation::StreamOptions,
                                EvidenceStatus::NotSupported,
                                "the server rejected stream_options; streaming was retried without it",
                            );
                            recorded += 1;
                        }
                        StreamOptionsOutcome::NotRequested => {}
                    }
                }
                record_health_at(
                    &path,
                    &input,
                    true,
                    "an explicit bounded verification request succeeded",
                );
                steps.push(VerificationStep {
                    step: "inference".into(),
                    ok: true,
                    detail: format!(
                        "answered with {} character(s)",
                        reply.content.chars().count()
                    ),
                });
                steps.push(VerificationStep {
                    step: "streaming".into(),
                    ok: streaming_verified,
                    detail: if streaming_verified {
                        "a streamed response was validated".into()
                    } else if resolved.streaming {
                        "streaming was requested but no streamed content was validated".into()
                    } else {
                        "streaming is switched off for this connection".into()
                    },
                });
                steps.push(VerificationStep {
                    step: "usage".into(),
                    ok: usage_verified,
                    detail: if usage_verified {
                        "the provider reported token usage".into()
                    } else {
                        "the response omitted usage; accounting used an estimate".into()
                    },
                });
                if let Some(outcome) = stream_options {
                    steps.push(VerificationStep {
                        step: "stream_options".into(),
                        ok: outcome == StreamOptionsOutcome::Accepted,
                        detail: match outcome {
                            StreamOptionsOutcome::Accepted => {
                                "stream_options.include_usage was accepted".into()
                            }
                            StreamOptionsOutcome::RejectedFallback => {
                                "stream_options was rejected; streaming succeeded without it".into()
                            }
                            StreamOptionsOutcome::NotRequested => "not requested".into(),
                        },
                    });
                }
            }
            other => {
                if let DispatchOutcome::Failed {
                    transport: Some(kind),
                    ..
                } = &other
                    && matches!(
                        kind,
                        rc_llm::http::HttpErrorKind::Dns
                            | rc_llm::http::HttpErrorKind::Connection
                            | rc_llm::http::HttpErrorKind::ProxyConfiguration(_)
                            | rc_llm::http::HttpErrorKind::ProxyConnection
                            | rc_llm::http::HttpErrorKind::ProxyAuthentication { .. }
                            | rc_llm::http::HttpErrorKind::Tls
                            | rc_llm::http::HttpErrorKind::TimedOut
                            | rc_llm::http::HttpErrorKind::Budget
                    )
                {
                    record_health_at(
                        &path,
                        &input,
                        false,
                        "the verification request could not reach the provider",
                    );
                }
                steps.push(VerificationStep {
                    step: "inference".into(),
                    ok: false,
                    detail: rc_core::provider_evidence::sanitize_explanation(&describe_outcome(
                        &other,
                    )),
                });
            }
        }
    }

    Ok(VerificationReport {
        connection_id: input.connection.id.clone(),
        model_id: input.model.as_ref().map(|model| model.id.clone()),
        scope,
        steps,
        evidence_recorded: recorded,
        metadata_only: !scope.generation,
    })
}

impl Model {
    fn provider_verification_temp_path(&self, connection_id: &str) -> PathBuf {
        let safe: String = connection_id
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                    character
                } else {
                    '_'
                }
            })
            .collect();
        self.config_dir()
            .join(format!("provider-evidence-job-{safe}.json"))
    }

    pub fn provider_verification_active(&self) -> bool {
        self.provider_verification_job.as_ref().is_some_and(|job| {
            job.state == ProviderVerificationState::Running && job.task.is_some()
        })
    }

    pub fn provider_verification_view(&self) -> Option<ProviderVerificationView> {
        self.provider_verification_job
            .as_ref()
            .map(|job| ProviderVerificationView {
                connection_id: job.connection_id.clone(),
                model_id: job.model_id.clone(),
                metadata_only: !job.scope.generation,
                state: job.state,
                message: job.message.clone(),
                report: job.report.clone(),
            })
    }

    pub fn clear_provider_verification(&mut self) {
        if let Some(job) = self.provider_verification_job.take() {
            if let Some(task) = &job.task {
                task.cancel();
            }
            let _ = std::fs::remove_file(&job.temp_path);
        }
    }

    /// Cancel the running verification; the worker's transport control is cancelled and a late
    /// result is discarded rather than merged.
    pub fn cancel_provider_verification(&mut self) {
        let Some(mut job) = self.provider_verification_job.take() else {
            return;
        };
        if let Some(task) = &job.task {
            task.cancel();
        }
        job.task = None;
        if job.state == ProviderVerificationState::Running {
            job.state = ProviderVerificationState::Cancelled;
            job.message = self.t("setup.verify.cancelled").to_string();
        }
        let _ = std::fs::remove_file(&job.temp_path);
        self.provider_verification_job = Some(job);
    }

    /// Start an opt-in active verification on a worker thread. Refuses a second concurrent run.
    pub fn start_provider_verification(
        &mut self,
        connection_id: &str,
        model_selector: Option<&str>,
        scope: VerificationScope,
        allow_remote: bool,
    ) -> Result<(), String> {
        if self.provider_verification_active() {
            return Err(self.t("setup.verify.already_running").to_string());
        }
        let connection = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .cloned()
            .ok_or_else(|| format!("no provider connection named '{connection_id}'"))?;
        connection.validate().map_err(|error| error.to_string())?;
        let model: Option<ModelProfile> = match model_selector {
            None => None,
            Some(wanted) => Some(
                self.settings
                    .agent
                    .model_catalog
                    .models
                    .iter()
                    .find(|model| {
                        model.connection_id == connection.id
                            && (model.id == wanted || model.model_id == wanted)
                    })
                    .cloned()
                    .ok_or_else(|| {
                        format!("no model '{wanted}' belongs to connection '{connection_id}'")
                    })?,
            ),
        };
        if scope.generation && model.is_none() {
            return Err("an inference verification needs an explicitly selected model".to_string());
        }
        let remote = !connection.looks_local() && !connection.is_native_process();
        if remote && !allow_remote && !self.settings.agent.allow_remote_models {
            return Err(
                "the configured endpoint is remote; explicit owner remote access is required"
                    .to_string(),
            );
        }
        if scope.generation && (self.chat_is_running() || self.verification_gate.is_busy()) {
            return Err(self.t("setup.verify.busy").to_string());
        }
        let temporary = self.provider_verification_temp_path(&connection.id);
        let _ = std::fs::remove_file(&temporary);
        let connection_fingerprint = verification_fingerprint(self, &connection, None);
        let model_fingerprint = model
            .as_ref()
            .map(|profile| verification_fingerprint(self, &connection, Some(profile)));
        let adapter = rc_core::provider_operations::builtin::for_kind(connection.kind);
        let digest = self.connection_definition_digest(&connection);
        let provider = self.provider_for_connection(&connection);
        let credentials = self.provider_credentials([&connection]);
        let ledger = if scope.generation {
            Some(self.load_quota_ledger()?)
        } else {
            None
        };
        let catalogue = self.settings.agent.model_catalog.clone();
        let proxy = self.settings.proxy.clone();
        let allow_remote_models = self.settings.agent.allow_remote_models;
        let now = chrono::Local::now().timestamp();
        let input = WorkerInput {
            connection: connection.clone(),
            model: model.clone(),
            catalogue,
            provider,
            proxy,
            credentials,
            ledger,
            scope,
            allow_remote,
            allow_remote_models,
            adapter_id: adapter.id,
            adapter_version: adapter.version,
            definition_digest: digest,
            evidence_path: temporary.clone(),
            now,
        };
        let timeout = if scope.generation {
            Duration::from_secs(45)
        } else {
            Duration::from_secs(15)
        };
        let task = WizardTask::start(timeout, move |control| run_worker(input, control));
        self.provider_verification_job = Some(ProviderVerificationJob {
            connection_id: connection.id,
            model_id: model.as_ref().map(|model| model.id.clone()),
            scope,
            state: ProviderVerificationState::Running,
            message: self.t("setup.verify.running").to_string(),
            report: None,
            connection_fingerprint,
            model_fingerprint,
            temp_path: temporary,
            task: Some(task),
        });
        Ok(())
    }

    fn provider_verification_baseline_current(&self, job: &ProviderVerificationJob) -> bool {
        let Some(connection) = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == job.connection_id)
        else {
            return false;
        };
        if verification_fingerprint(self, connection, None) != job.connection_fingerprint {
            return false;
        }
        match &job.model_fingerprint {
            None => true,
            Some(expected) => job
                .model_id
                .as_ref()
                .and_then(|id| {
                    self.settings
                        .agent
                        .model_catalog
                        .models
                        .iter()
                        .find(|model| model.id == *id && model.connection_id == connection.id)
                })
                .is_some_and(|profile| {
                    verification_fingerprint(self, connection, Some(profile)) == *expected
                }),
        }
    }

    fn merge_verification_evidence(&self, temporary: &Path) {
        let store = ProviderEvidenceStore::load(temporary);
        let real = self.provider_evidence_path();
        for entry in store.entries {
            let _ = ProviderEvidenceStore::record_at(&real, entry);
        }
        for health in store.health {
            let _ = ProviderEvidenceStore::record_health_at(&real, health);
        }
    }

    /// Poll the background verification job from the app update loop. Returns true when the job
    /// finished this frame (including failure/cancellation/staleness).
    pub fn poll_provider_verification(&mut self) -> bool {
        let Some(mut job) = self.provider_verification_job.take() else {
            return false;
        };
        let result = {
            let Some(task) = &job.task else {
                self.provider_verification_job = Some(job);
                return false;
            };
            match task.poll() {
                Some(result) => result,
                None => {
                    self.provider_verification_job = Some(job);
                    return false;
                }
            }
        };
        job.task = None;
        let temporary = job.temp_path.clone();
        match result {
            Ok(report) => {
                if !self.provider_verification_baseline_current(&job) {
                    let _ = std::fs::remove_file(&temporary);
                    job.state = ProviderVerificationState::Stale;
                    job.message = self.t("setup.verify.stale").to_string();
                    self.provider_verification_job = Some(job);
                    return true;
                }
                self.merge_verification_evidence(&temporary);
                let _ = std::fs::remove_file(&temporary);
                job.message = self.t("setup.verify.finished").to_string();
                job.state = ProviderVerificationState::Finished;
                job.report = Some(report);
            }
            Err(fault) => {
                let _ = std::fs::remove_file(&temporary);
                job.state = ProviderVerificationState::Failed;
                job.message = match fault {
                    ProviderVerificationFault::TimedOut => {
                        self.t("setup.verify.timed_out").to_string()
                    }
                    ProviderVerificationFault::Interrupted => {
                        self.t("setup.verify.interrupted").to_string()
                    }
                    ProviderVerificationFault::Failed(reason) => reason,
                };
            }
        }
        self.provider_verification_job = Some(job);
        true
    }
}

/// Settings/revision sanity used by tests and callers that only need the baseline.
pub fn settings_revision(settings: &Settings) -> u64 {
    rc_runtime::configuration::revision(settings)
}

/// Re-exported for tests that assert fixture/live environment tagging.
pub fn verification_environment(scope: &VerificationScope) -> EvidenceEnvironment {
    scope.environment
}

#[allow(dead_code)]
fn _keep_provider_kind(_: ProviderKind) {}

#[allow(dead_code)]
fn _keep_listing(_: ModelListingSource) {}
