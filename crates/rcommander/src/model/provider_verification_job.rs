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
    CapabilityEvidence, ConnectionHealthObservation, EvidenceContext, EvidenceEnvironment,
    EvidenceSource, EvidenceStatus, ModelListingSource, ProviderEvidenceStore,
    StreamOptionsOutcome, evidence_fingerprint,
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
use rc_runtime::verification_admission::{
    ReservationLease, ResourceDemand, VerificationAdmissionBlock, VerificationChoice,
    VerificationRoute, VerificationWait, admit_local, base_reservation_request, classify_route,
    estimate_local_demand,
};

use rc_runtime::verification_admission::LocalAdmission as LocalAdmissionOutcome;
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
    pub attempt: u64,
    pub metadata_only: bool,
    pub route: VerificationRoute,
    pub state: ProviderVerificationState,
    pub message: String,
    pub report: Option<VerificationReport>,
    pub block: Option<VerificationAdmissionBlock>,
    pub demand: Option<ResourceDemand>,
    pub reservation_id: Option<u64>,
    pub waiting_until: Option<u64>,
    pub choices: Vec<VerificationChoice>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderVerificationState {
    Running,
    WaitingResource,
    Blocked,
    Deferred,
    CancelRequested,
    Stopped,
    Finished,
    Failed,
    TimedOut,
    Stale,
}

impl ProviderVerificationState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingResource => "waiting_resource",
            Self::Blocked => "blocked",
            Self::Deferred => "deferred",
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
            Self::Running => "setup.verify.state.running",
            Self::WaitingResource => "setup.verify.state.waiting",
            Self::Blocked => "setup.verify.state.blocked",
            Self::Deferred => "setup.verify.state.deferred",
            Self::CancelRequested => "setup.verify.state.cancelling",
            Self::Stopped => "setup.verify.state.stopped",
            Self::Finished => "setup.verify.state.finished",
            Self::Failed => "setup.verify.state.failed",
            Self::TimedOut => "setup.verify.state.timed_out",
            Self::Stale => "setup.verify.state.stale",
        }
    }
}

/// One in-flight or completed background verification.
pub struct ProviderVerificationJob {
    pub connection_id: String,
    pub model_id: Option<String>,
    pub attempt: u64,
    pub scope: VerificationScope,
    pub route: VerificationRoute,
    pub state: ProviderVerificationState,
    pub message: String,
    pub report: Option<VerificationReport>,
    pub block: Option<VerificationAdmissionBlock>,
    pub demand: Option<ResourceDemand>,
    pub reservation_id: Option<u64>,
    pub waiting: Option<VerificationWait>,
    connection_fingerprint: String,
    model_fingerprint: Option<String>,
    key_generation: u64,
    allow_remote: bool,
    temp_path: PathBuf,
    task: Option<WizardTask<VerificationWorkerOutcome, ProviderVerificationFault>>,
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
/// Credential binding generation for authenticating connections; local engines without
/// credentials are unaffected by unrelated wallet edits.
pub(crate) fn credential_generation_for(model: &Model, connection: &ProviderConnection) -> u64 {
    if matches!(
        connection.kind,
        ProviderKind::Strata
            | ProviderKind::DeepSeek
            | ProviderKind::OllamaCloud
            | ProviderKind::OpenAiCompatible
    ) {
        model.provider_key_generation()
    } else {
        0
    }
}

pub(crate) fn verification_fingerprint(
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

struct VerificationWorkerOutcome {
    report: VerificationReport,
    evidence: Vec<CapabilityEvidence>,
    health: Vec<ConnectionHealthObservation>,
}

/// Removes this attempt's private scratch file on every exit path, including panic.
struct ScratchGuard {
    path: PathBuf,
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Model {
    fn provider_verification_temp_path(&self, connection_id: &str, attempt: u64) -> PathBuf {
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
        self.config_dir().join(format!(
            "provider-evidence-job-{safe}-attempt-{attempt}.json"
        ))
    }

    pub fn provider_verification_active(&self) -> bool {
        self.provider_verification_job.as_ref().is_some_and(|job| {
            job.state == ProviderVerificationState::Running && job.task.is_some()
        })
    }

    /// True while polling the job is needed for completion, cancellation cleanup or a scheduled
    /// resource-wait wake. Blocked/Deferred jobs wait for an explicit owner choice instead.
    pub fn provider_verification_pending(&self) -> bool {
        self.provider_verification_job.as_ref().is_some_and(|job| {
            matches!(
                job.state,
                ProviderVerificationState::Running
                    | ProviderVerificationState::WaitingResource
                    | ProviderVerificationState::CancelRequested
            )
        })
    }

    pub fn provider_verification_view(&self) -> Option<ProviderVerificationView> {
        self.provider_verification_job
            .as_ref()
            .map(|job| ProviderVerificationView {
                connection_id: job.connection_id.clone(),
                model_id: job.model_id.clone(),
                attempt: job.attempt,
                metadata_only: !job.scope.generation,
                route: job.route,
                state: job.state,
                message: job.message.clone(),
                report: job.report.clone(),
                block: job.block.clone(),
                demand: job.demand.clone(),
                reservation_id: if matches!(
                    job.state,
                    ProviderVerificationState::Running | ProviderVerificationState::CancelRequested
                ) {
                    job.reservation_id
                } else {
                    None
                },
                waiting_until: job.waiting.as_ref().map(|wait| wait.deadline_at),
                choices: if matches!(
                    job.state,
                    ProviderVerificationState::Blocked | ProviderVerificationState::WaitingResource
                ) {
                    job.block
                        .as_ref()
                        .map(|block| block.choices().to_vec())
                        .unwrap_or_else(|| VerificationChoice::ALL.to_vec())
                } else {
                    Vec::new()
                },
            })
    }

    pub fn clear_provider_verification(&mut self) {
        let Some(job) = self.provider_verification_job.take() else {
            return;
        };
        if let Some(task) = &job.task {
            task.cancel();
        }
        // The worker owns its per-attempt scratch guard and reservation lease; dropping the
        // receiver must not remove a file a still-unwinding worker is using or release its
        // claim early.
    }

    /// Cancel the running verification. A physically running worker keeps its reservation until
    /// it exits; its late result is ignored. Blocked/waiting/deferred intents stop immediately.
    pub fn cancel_provider_verification(&mut self) {
        let Some(mut job) = self.provider_verification_job.take() else {
            return;
        };
        let cancelling = self.t("setup.verify.cancelling").to_string();
        let stopped = self.t("setup.verify.stopped").to_string();
        match job.state {
            ProviderVerificationState::Running | ProviderVerificationState::CancelRequested => {
                if let Some(task) = &job.task {
                    task.cancel();
                }
                job.state = ProviderVerificationState::CancelRequested;
                job.message = cancelling;
            }
            ProviderVerificationState::Blocked
            | ProviderVerificationState::WaitingResource
            | ProviderVerificationState::Deferred => {
                if let Some(task) = &job.task {
                    task.cancel();
                }
                job.task = None;
                job.waiting = None;
                job.block = None;
                job.state = ProviderVerificationState::Stopped;
                job.message = stopped;
            }
            _ => {}
        }
        self.provider_verification_job = Some(job);
    }

    /// Choose to wait for capacity. Waiting stores a bounded intent only: it holds no reservation,
    /// inference slot, ledger lock or generation timeout until a fresh admission succeeds.
    pub fn wait_provider_verification(&mut self) -> Result<(), String> {
        let now = self.resource_now_seconds();
        let waiting_message = self.t("setup.verify.waiting").to_string();
        let no_job = self.t("setup.verify.no_job").to_string();
        let not_blocked = self.t("setup.verify.not_blocked").to_string();
        let Some(job) = self.provider_verification_job.as_mut() else {
            return Err(no_job);
        };
        if job.state != ProviderVerificationState::Blocked {
            return Err(not_blocked);
        }
        let demand = job.demand.clone().unwrap_or_else(|| ResourceDemand {
            ram_bytes: None,
            vram_bytes: None,
            context_tokens: None,
            basis: rc_core::hardware::NeedBasis::ReportedSizeOnly,
            may_use_cpu: false,
            provenance: vec!["demand.not_applicable: this route reserves no local memory"],
        });
        job.waiting = Some(VerificationWait::new(job.attempt, now, demand));
        job.state = ProviderVerificationState::WaitingResource;
        job.message = waiting_message;
        Ok(())
    }

    /// Choose to defer: leave the test ready for an explicit later retry; freeing capacity later
    /// never dispatches it automatically.
    pub fn defer_provider_verification(&mut self) -> Result<(), String> {
        let deferred_message = self.t("setup.verify.deferred").to_string();
        let no_job = self.t("setup.verify.no_job").to_string();
        let not_blocked = self.t("setup.verify.not_blocked").to_string();
        let Some(job) = self.provider_verification_job.as_mut() else {
            return Err(no_job);
        };
        if !matches!(
            job.state,
            ProviderVerificationState::Blocked | ProviderVerificationState::WaitingResource
        ) {
            return Err(not_blocked);
        }
        if let Some(task) = &job.task {
            task.cancel();
        }
        job.task = None;
        job.waiting = None;
        job.state = ProviderVerificationState::Deferred;
        job.message = deferred_message;
        Ok(())
    }

    fn spawn_verification_worker(
        &mut self,
        mut job: ProviderVerificationJob,
        lease: Option<ReservationLease>,
    ) {
        let Some(connection) = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == job.connection_id)
            .cloned()
        else {
            job.state = ProviderVerificationState::Stale;
            job.message = self.t("setup.verify.stale").to_string();
            job.task = None;
            job.reservation_id = None;
            self.provider_verification_job = Some(job);
            return;
        };
        let model: Option<ModelProfile> = job.model_id.as_ref().and_then(|wanted| {
            self.settings
                .agent
                .model_catalog
                .models
                .iter()
                .find(|model| {
                    model.connection_id == connection.id
                        && (model.id == *wanted || model.model_id == *wanted)
                })
                .cloned()
        });
        if job.scope.generation && model.is_none() {
            job.state = ProviderVerificationState::Stale;
            job.message = self.t("setup.verify.stale").to_string();
            job.task = None;
            self.provider_verification_job = Some(job);
            return;
        }
        let adapter = rc_core::provider_operations::builtin::for_kind(connection.kind);
        let digest = self.connection_definition_digest(&connection);
        let provider = self.provider_for_connection(&connection);
        let credentials = self.provider_credentials([&connection]);
        let ledger = if job.scope.generation {
            match self.load_quota_ledger() {
                Ok(ledger) => Some(ledger),
                Err(reason) => {
                    job.state = ProviderVerificationState::Failed;
                    job.message = reason;
                    job.task = None;
                    job.reservation_id = None;
                    self.provider_verification_job = Some(job);
                    return;
                }
            }
        } else {
            None
        };
        let catalogue = self.settings.agent.model_catalog.clone();
        let proxy = self.settings.proxy.clone();
        let allow_remote_models = self.settings.agent.allow_remote_models;
        let now = chrono::Local::now().timestamp();
        let reservation_id = lease.as_ref().map(ReservationLease::id);
        let input = WorkerInput {
            connection,
            model,
            catalogue,
            provider,
            proxy,
            credentials,
            ledger,
            scope: job.scope,
            allow_remote: job.allow_remote,
            allow_remote_models,
            adapter_id: adapter.id,
            adapter_version: adapter.version,
            definition_digest: digest,
            evidence_path: job.temp_path.clone(),
            now,
        };
        let timeout = if job.scope.generation {
            Duration::from_secs(45)
        } else {
            Duration::from_secs(15)
        };
        let scratch_path = job.temp_path.clone();
        let task = WizardTask::start(timeout, move |control| {
            // The reservation lease is released only when this worker exits (normal return,
            // cancellation or unwind), so the UI cannot advertise capacity free too early.
            let _lease = lease;
            let scratch = ScratchGuard { path: scratch_path };
            let report = run_worker(input, control)?;
            let store = ProviderEvidenceStore::load(&scratch.path);
            Ok(VerificationWorkerOutcome {
                report,
                evidence: store.entries,
                health: store.health,
            })
        });
        job.state = ProviderVerificationState::Running;
        job.message = self.t("setup.verify.running").to_string();
        job.task = Some(task);
        job.reservation_id = reservation_id;
        job.block = None;
        job.waiting = None;
        self.provider_verification_job = Some(job);
    }

    /// Start an opt-in active verification. Metadata and cloud checks reserve no local memory;
    /// local inference uses the shared coordinator and may return a `Blocked` job with explicit
    /// Wait / Defer / Cancel choices (never a silent dispatch).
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
        let route = classify_route(
            &self.settings.agent.model_catalog,
            model.as_ref().map(|profile| profile.id.as_str()),
            scope.generation,
        )?;
        let remote_endpoint = !connection.looks_local() && !connection.is_native_process();
        let remote_authorized = allow_remote || self.settings.agent.allow_remote_models;
        if remote_endpoint && !remote_authorized {
            return Err(self.t("ai.strata.remote_denied").to_string());
        }
        if route == VerificationRoute::CloudInference && !remote_authorized {
            return Err(self.t("ai.strata.remote_denied").to_string());
        }
        let attempt = self.next_provider_attempt();
        let temporary = self.provider_verification_temp_path(&connection.id, attempt);
        // A previous attempt's scratch file is never removed here; it is attempt-unique and its
        // own worker guard owns cleanup.
        let connection_fingerprint = verification_fingerprint(self, &connection, None);
        let model_fingerprint = model
            .as_ref()
            .map(|profile| verification_fingerprint(self, &connection, Some(profile)));
        let key_generation = credential_generation_for(self, &connection);
        let mut job = ProviderVerificationJob {
            connection_id: connection.id.clone(),
            model_id: model.as_ref().map(|profile| profile.id.clone()),
            attempt,
            scope,
            route,
            state: ProviderVerificationState::Running,
            message: self.t("setup.verify.running").to_string(),
            report: None,
            block: None,
            demand: None,
            reservation_id: None,
            waiting: None,
            connection_fingerprint,
            model_fingerprint,
            key_generation,
            allow_remote,
            temp_path: temporary,
            task: None,
        };

        if scope.generation && (self.chat_is_running() || self.verification_gate.is_busy()) {
            job.state = ProviderVerificationState::Blocked;
            job.block = Some(VerificationAdmissionBlock::BusyInference);
            job.message = self
                .t(VerificationAdmissionBlock::BusyInference.message_key())
                .to_string();
            self.provider_verification_job = Some(job);
            return Ok(());
        }

        if route == VerificationRoute::LocalInference {
            let Some(profile) = model.as_ref() else {
                return Err("an inference verification needs an explicitly selected model".into());
            };
            let snapshot = self.resource_snapshot();
            let demand = estimate_local_demand(profile, &snapshot);
            let request = base_reservation_request(
                &connection.id,
                connection.kind.label(),
                connection.kind.label(),
                &profile.model_id,
                attempt,
                &demand,
            );
            let now_secs = self.resource_now_seconds();
            match admit_local(
                &self.resource_coordinator,
                &snapshot,
                demand.clone(),
                request,
                now_secs,
            ) {
                crate::model::provider_verification_job::LocalAdmissionOutcome::Blocked {
                    block,
                    demand,
                } => {
                    job.state = ProviderVerificationState::Blocked;
                    job.message = self.t(block.message_key()).to_string();
                    job.block = Some(block);
                    job.demand = Some(demand);
                    self.provider_verification_job = Some(job);
                    return Ok(());
                }
                crate::model::provider_verification_job::LocalAdmissionOutcome::Admitted(lease) => {
                    job.demand = Some(demand);
                    let fresh = self.resource_snapshot();
                    match lease.recheck_before_dispatch(&fresh) {
                        Ok(lease) => {
                            self.spawn_verification_worker(job, Some(lease));
                            return Ok(());
                        }
                        Err((block, lease)) => {
                            lease.release(now_secs);
                            job.state = ProviderVerificationState::Blocked;
                            job.message = self.t(block.message_key()).to_string();
                            job.block = Some(block);
                            self.provider_verification_job = Some(job);
                            return Ok(());
                        }
                    }
                }
            }
        }
        self.spawn_verification_worker(job, None);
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
        if credential_generation_for(self, connection) != job.key_generation {
            return false;
        }
        match &job.model_fingerprint {
            None => true,
            Some(expected) => {
                let Some(model_id) = job.model_id.as_ref() else {
                    return false;
                };
                let Some(profile) = self
                    .settings
                    .agent
                    .model_catalog
                    .models
                    .iter()
                    .find(|model| model.id == *model_id && model.connection_id == connection.id)
                else {
                    return false;
                };
                if verification_fingerprint(self, connection, Some(profile)) != *expected {
                    return false;
                }
                if job.scope.generation
                    && providers::resolve(&self.settings.agent.model_catalog, model_id).is_err()
                {
                    return false;
                }
                true
            }
        }
    }

    fn merge_verification_outcome(&self, outcome: VerificationWorkerOutcome) {
        let real = self.provider_evidence_path();
        for entry in outcome.evidence {
            let _ = ProviderEvidenceStore::record_at(&real, entry);
        }
        for health in outcome.health {
            let _ = ProviderEvidenceStore::record_health_at(&real, health);
        }
    }

    fn poll_waiting_verification(&mut self, mut job: ProviderVerificationJob) -> bool {
        let Some(mut wait) = job.waiting.clone() else {
            job.state = ProviderVerificationState::Stopped;
            job.message = self.t("setup.verify.stopped").to_string();
            self.provider_verification_job = Some(job);
            return true;
        };
        let now = self.resource_now_seconds();
        if !self.provider_verification_baseline_current(&job) {
            job.waiting = None;
            job.block = None;
            job.state = ProviderVerificationState::Stale;
            job.message = self.t("setup.verify.stale").to_string();
            self.provider_verification_job = Some(job);
            return true;
        }
        if wait.expired(now) {
            job.waiting = None;
            job.state = ProviderVerificationState::TimedOut;
            job.message = self.t("setup.verify.wait_expired").to_string();
            self.provider_verification_job = Some(job);
            return true;
        }
        if !wait.due(now) {
            return false;
        }
        if self.chat_is_running() || self.verification_gate.is_busy() {
            job.block = Some(VerificationAdmissionBlock::BusyInference);
            wait.reschedule(now);
            job.waiting = Some(wait);
            job.message = self.t("setup.verify.waiting").to_string();
            self.provider_verification_job = Some(job);
            return true;
        }
        if job.route != VerificationRoute::LocalInference {
            // Metadata and cloud inference hold no local-memory reservation; once the shared
            // inference guard is clear they dispatch under their own remote policy/quota rules.
            job.waiting = None;
            job.block = None;
            self.spawn_verification_worker(job, None);
            return true;
        }
        let profile = job.model_id.as_ref().and_then(|wanted| {
            self.settings
                .agent
                .model_catalog
                .models
                .iter()
                .find(|model| model.id == *wanted && model.connection_id == job.connection_id)
                .cloned()
        });
        let snapshot = self.resource_snapshot();
        let demand = profile
            .as_ref()
            .map(|profile| estimate_local_demand(profile, &snapshot))
            .unwrap_or_else(|| wait.demand.clone());
        let request = base_reservation_request(
            &job.connection_id,
            "verification",
            "verification",
            job.model_id.as_deref().unwrap_or("model"),
            job.attempt,
            &demand,
        );
        match admit_local(
            &self.resource_coordinator,
            &snapshot,
            demand.clone(),
            request,
            now,
        ) {
            crate::model::provider_verification_job::LocalAdmissionOutcome::Blocked {
                block,
                demand: blocked_demand,
            } => {
                job.block = Some(block);
                job.demand = Some(blocked_demand.clone());
                wait.demand = blocked_demand;
                wait.reschedule(now);
                job.waiting = Some(wait);
                job.message = self.t("setup.verify.waiting").to_string();
                self.provider_verification_job = Some(job);
                true
            }
            crate::model::provider_verification_job::LocalAdmissionOutcome::Admitted(lease) => {
                let fresh = self.resource_snapshot();
                match lease.recheck_before_dispatch(&fresh) {
                    Ok(lease) => {
                        job.demand = Some(demand);
                        self.spawn_verification_worker(job, Some(lease));
                        true
                    }
                    Err((block, lease)) => {
                        lease.release(now);
                        job.block = Some(block);
                        job.demand = Some(demand.clone());
                        wait.demand = demand;
                        wait.reschedule(now);
                        job.waiting = Some(wait);
                        job.message = self.t("setup.verify.waiting").to_string();
                        self.provider_verification_job = Some(job);
                        true
                    }
                }
            }
        }
    }

    /// Poll the background verification job from the app update loop. Returns true when the job
    /// changed this frame (finished, failed, cancelled, stale, waited or dispatched).
    pub fn poll_provider_verification(&mut self) -> bool {
        let Some(mut job) = self.provider_verification_job.take() else {
            return false;
        };
        match job.state {
            ProviderVerificationState::WaitingResource => {
                return self.poll_waiting_verification(job);
            }
            ProviderVerificationState::CancelRequested => {
                let result = {
                    let Some(task) = &job.task else {
                        job.state = ProviderVerificationState::Stopped;
                        job.message = self.t("setup.verify.stopped").to_string();
                        self.provider_verification_job = Some(job);
                        return true;
                    };
                    task.poll()
                };
                return match result {
                    Some(_) => {
                        job.task = None;
                        job.reservation_id = None;
                        job.state = ProviderVerificationState::Stopped;
                        job.message = self.t("setup.verify.stopped").to_string();
                        self.provider_verification_job = Some(job);
                        true
                    }
                    None => {
                        self.provider_verification_job = Some(job);
                        false
                    }
                };
            }
            ProviderVerificationState::Running => {}
            _ => {
                self.provider_verification_job = Some(job);
                return false;
            }
        }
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
        job.reservation_id = None;
        let mut changed = true;
        match result {
            Ok(outcome) => {
                if !self.provider_verification_baseline_current(&job) {
                    job.state = ProviderVerificationState::Stale;
                    job.message = self.t("setup.verify.stale").to_string();
                    changed = true;
                } else {
                    let report = outcome.report.clone();
                    self.merge_verification_outcome(outcome);
                    job.message = self.t("setup.verify.finished").to_string();
                    job.state = ProviderVerificationState::Finished;
                    job.report = Some(report);
                }
            }
            Err(ProviderVerificationFault::TimedOut) => {
                job.state = ProviderVerificationState::TimedOut;
                job.message = self.t("setup.verify.timed_out").to_string();
            }
            Err(ProviderVerificationFault::Interrupted) => {
                job.state = ProviderVerificationState::Failed;
                job.message = self.t("setup.verify.interrupted").to_string();
            }
            Err(ProviderVerificationFault::Failed(reason)) => {
                job.state = ProviderVerificationState::Failed;
                job.message = reason;
            }
        }
        if !changed {
            changed = false;
        }
        self.provider_verification_job = Some(job);
        changed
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
