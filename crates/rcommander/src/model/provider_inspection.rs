//! Model-level bridge to the shared headless capability inspection service (Milestone 2A).
//!
//! The inspection service itself lives in `rc-runtime::provider_inspection`; this module only
//! supplies the application's profile locations, credential presence, ordinary-operation evidence
//! recording and the explicit opt-in active verification action.

use super::Model;
use super::routing::ProviderKeyStatus;
use rc_core::model_catalog::ModelProfile;
use rc_core::provider_evidence::{
    EvidenceEnvironment, EvidenceSource, EvidenceStatus, ModelListingSource, StreamOptionsOutcome,
};
use rc_core::provider_operations::ProviderOperation;
use rc_core::providers::{self, ProviderConnection};
use rc_runtime::dispatch::{DispatchOutcome, DispatchRequest, Dispatcher, LlmBackend};
use rc_runtime::provider_inspection::{
    self as inspection, ConnectionInspection, CredentialAvailability, EvidenceView,
};
use rc_runtime::provider_verification::{VerificationReport, VerificationScope, VerificationStep};
use std::path::PathBuf;
use std::time::Duration;

impl Model {
    /// Isolated profile file holding capability evidence.
    pub fn provider_evidence_path(&self) -> PathBuf {
        self.config_dir()
            .join(rc_core::provider_evidence::PROVIDER_EVIDENCE_FILE)
    }

    pub fn credential_availability(
        &self,
        connection: &ProviderConnection,
    ) -> CredentialAvailability {
        if !connection.needs_credential() {
            return CredentialAvailability::NotRequired;
        }
        match self.provider_key_status_for_connection(connection) {
            ProviderKeyStatus::Stored => CredentialAvailability::Configured,
            ProviderKeyStatus::Missing => CredentialAvailability::Missing,
            ProviderKeyStatus::Locked => CredentialAvailability::Locked,
            ProviderKeyStatus::Unavailable => CredentialAvailability::Unavailable,
        }
    }

    pub(crate) fn connection_definition_digest(
        &self,
        connection: &ProviderConnection,
    ) -> Option<String> {
        inspection::definition_digest(
            connection,
            &self.provider_definition_dirs(),
            &self.plugin_dir(),
        )
    }

    /// Passive capability inspection for one connection and optional model. Never contacts a
    /// provider, starts an engine, loads a model or sends inference.
    pub fn provider_capability_inspection(
        &self,
        connection_id: &str,
        model: Option<&str>,
    ) -> Result<ConnectionInspection, String> {
        let connection = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .cloned()
            .ok_or_else(|| format!("no provider connection named '{connection_id}'"))?;
        let credential = self.credential_availability(&connection);
        let definition_dirs = self.provider_definition_dirs();
        let evidence_path = self.provider_evidence_path();
        let plugin_root = self.plugin_dir();
        let now = chrono::Local::now().timestamp();
        inspection::ProviderInspectionService::new(
            &self.settings.agent.model_catalog,
            &self.settings.plugins,
            &plugin_root,
            &definition_dirs,
            crate::VERSION,
            Some(&evidence_path),
            now,
        )
        .inspect_connection(connection_id, model, credential)
        .map_err(|error| error.to_string())
    }

    /// Record the outcome of a model-list request and return the observed listing source.
    pub(crate) fn record_listing_outcome(
        &self,
        catalogue: &rc_core::model_catalog::ModelCatalog,
        connection: &ProviderConnection,
        observed: Option<ModelListingSource>,
        listed: &[rc_llm::Model],
        now: i64,
    ) -> Result<(), String> {
        let adapter = rc_core::provider_operations::builtin::for_kind(connection.kind);
        let digest = self.connection_definition_digest(connection);
        let path = self.provider_evidence_path();
        let pairs: Vec<(String, Option<u64>)> = listed
            .iter()
            .map(|model| {
                (
                    model.id.clone(),
                    model.context_tokens.map(|tokens| tokens.get()),
                )
            })
            .collect();
        inspection::record_listing_evidence(
            Some(&path),
            connection,
            &adapter.id,
            &adapter.version,
            digest.as_deref(),
            observed,
            &pairs,
            EvidenceSource::ProviderListing,
            now,
        )?;
        // Explicit context metadata is recorded against the real catalogue model profile so the
        // configuration fingerprint matches later inspection of that exact binding.
        if matches!(
            inspection::listing_observation(connection, observed),
            ModelListingSource::RemoteDiscovery
        ) {
            for model in listed {
                let Some(tokens) = model.context_tokens else {
                    continue;
                };
                let Some(profile) = catalogue.models.iter().find(|profile| {
                    profile.connection_id == connection.id && profile.model_id == model.id
                }) else {
                    continue;
                };
                inspection::record_model_evidence(
                    Some(&path),
                    connection,
                    profile,
                    &adapter.id,
                    &adapter.version,
                    digest.as_deref(),
                    ProviderOperation::GetContextLimit,
                    EvidenceStatus::Verified,
                    EvidenceSource::ProviderListing,
                    format!("provider listing explicitly reported {tokens} context tokens"),
                    now,
                )?;
            }
        }
        Ok(())
    }

    pub(crate) fn record_connection_reachable(
        &self,
        connection: &ProviderConnection,
        explanation: &str,
        source: EvidenceSource,
        now: i64,
    ) {
        let adapter = rc_core::provider_operations::builtin::for_kind(connection.kind);
        let digest = self.connection_definition_digest(connection);
        let path = self.provider_evidence_path();
        let _ = inspection::record_health(
            Some(&path),
            connection,
            &adapter.id,
            &adapter.version,
            digest.as_deref(),
            true,
            explanation,
            source,
            now,
        );
    }

    /// Record only safe, host-authored reachability facts; provider response bodies, headers and
    /// credentials never reach the evidence file. Errors that do not establish reachability or
    /// support are left alone (they are not evidence that a capability is unsupported).
    pub(crate) fn record_provider_error_health(
        &self,
        connection: &ProviderConnection,
        error: &rc_llm::LlmError,
        source: EvidenceSource,
        now: i64,
    ) {
        let explanation = reachability_explanation(error);
        let Some(explanation) = explanation else {
            return;
        };
        let adapter = rc_core::provider_operations::builtin::for_kind(connection.kind);
        let digest = self.connection_definition_digest(connection);
        let path = self.provider_evidence_path();
        let _ = inspection::record_health(
            Some(&path),
            connection,
            &adapter.id,
            &adapter.version,
            digest.as_deref(),
            false,
            &explanation,
            source,
            now,
        );
    }

    /// Record a safe host-authored unreachable health observation from a worker's classification.
    pub(crate) fn record_connection_unreachable(
        &self,
        connection: &ProviderConnection,
        explanation: &str,
        source: EvidenceSource,
        now: i64,
    ) {
        let adapter = rc_core::provider_operations::builtin::for_kind(connection.kind);
        let digest = self.connection_definition_digest(connection);
        let path = self.provider_evidence_path();
        let _ = inspection::record_health(
            Some(&path),
            connection,
            &adapter.id,
            &adapter.version,
            digest.as_deref(),
            false,
            explanation,
            source,
            now,
        );
    }

    /// Record capability evidence from an ordinary successful chat turn. Only the generic
    /// adapter is updated automatically here; native provider behaviour is unchanged.
    pub(crate) fn record_chat_capability_evidence(&self) {
        let Some(receipt) = self.chat_session.last_receipt.clone() else {
            return;
        };
        let catalogue = &self.settings.agent.model_catalog;
        let Some(connection) = catalogue
            .connections
            .iter()
            .find(|connection| connection.id == receipt.connection_id)
            .cloned()
        else {
            return;
        };
        if connection.kind != providers::ProviderKind::OpenAiCompatible {
            return;
        }
        let Some(model) = catalogue
            .models
            .iter()
            .find(|model| {
                model.id == receipt.model_id && model.connection_id == receipt.connection_id
            })
            .cloned()
        else {
            return;
        };
        let adapter = rc_core::provider_operations::builtin::for_kind(connection.kind);
        let digest = self.connection_definition_digest(&connection);
        let path = self.provider_evidence_path();
        let now = chrono::Local::now().timestamp();
        let streaming = providers::resolve(catalogue, &receipt.model_id)
            .map(|resolved| resolved.streaming)
            .unwrap_or(false);
        let _ = inspection::record_model_evidence(
            Some(&path),
            &connection,
            &model,
            &adapter.id,
            &adapter.version,
            digest.as_deref(),
            ProviderOperation::Generate,
            EvidenceStatus::Verified,
            EvidenceSource::OrdinaryOperation,
            "an ordinary chat turn received an answer for this model",
            now,
        );
        if streaming {
            let _ = inspection::record_model_evidence(
                Some(&path),
                &connection,
                &model,
                &adapter.id,
                &adapter.version,
                digest.as_deref(),
                ProviderOperation::Stream,
                EvidenceStatus::Verified,
                EvidenceSource::OrdinaryOperation,
                "an ordinary streamed chat turn produced a validated response",
                now,
            );
        }
        if receipt.reported_tokens.is_some() && !receipt.usage_missing {
            let _ = inspection::record_model_evidence(
                Some(&path),
                &connection,
                &model,
                &adapter.id,
                &adapter.version,
                digest.as_deref(),
                ProviderOperation::GetUsage,
                EvidenceStatus::Verified,
                EvidenceSource::OrdinaryOperation,
                "the provider reported token usage for the last response",
                now,
            );
        } else if receipt.usage_missing {
            let _ = inspection::record_model_evidence(
                Some(&path),
                &connection,
                &model,
                &adapter.id,
                &adapter.version,
                digest.as_deref(),
                ProviderOperation::GetUsage,
                EvidenceStatus::NotObserved,
                EvidenceSource::OrdinaryOperation,
                "the last response did not report usage; accounting used a reservation estimate",
                now,
            );
        }
        self.record_connection_reachable(
            &connection,
            "an ordinary chat turn succeeded",
            EvidenceSource::OrdinaryOperation,
            now,
        );
    }

    /// Explicit opt-in active verification. Metadata checks are requests to the provider's
    /// model-list endpoint; generation checks send one bounded plain request through the existing
    /// dispatcher, quota ledger and transport. Nothing here runs without the caller asking.
    pub fn verify_provider_capabilities(
        &mut self,
        connection_id: &str,
        model_selector: Option<&str>,
        scope: VerificationScope,
        allow_remote: bool,
    ) -> Result<VerificationReport, String> {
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
        let adapter = rc_core::provider_operations::builtin::for_kind(connection.kind);
        let now = chrono::Local::now().timestamp();
        let path = self.provider_evidence_path();
        let digest = self.connection_definition_digest(&connection);
        let mut steps: Vec<VerificationStep> = Vec::new();
        let mut recorded = 0usize;

        if scope.metadata {
            match self.provider_for_connection(&connection) {
                Ok(provider) => match provider.list_models() {
                    Ok(listed) => {
                        let observed = provider.last_model_listing();
                        let catalogue_snapshot = self.settings.agent.model_catalog.clone();
                        if self
                            .record_listing_outcome(
                                &catalogue_snapshot,
                                &connection,
                                observed,
                                &listed,
                                now,
                            )
                            .is_ok()
                        {
                            recorded += 1;
                        }
                        self.record_connection_reachable(
                            &connection,
                            "an explicit metadata verification listed models",
                            EvidenceSource::ActiveProbe,
                            now,
                        );
                        let listing = inspection::listing_observation(&connection, observed);
                        steps.push(VerificationStep {
                            step: "metadata_listing".into(),
                            ok: true,
                            detail: format!(
                                "listed {} model(s) ({})",
                                listed.len(),
                                listing.code()
                            ),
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
                        ) && self
                            .record_listing_outcome(
                                &self.settings.agent.model_catalog,
                                &connection,
                                observed,
                                &[],
                                now,
                            )
                            .is_ok()
                        {
                            recorded += 1;
                        }
                        self.record_provider_error_health(
                            &connection,
                            &error,
                            EvidenceSource::ActiveProbe,
                            now,
                        );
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
                    detail: rc_core::provider_evidence::sanitize_explanation(&error),
                }),
            }
        }

        if scope.generation
            && let Some(model) = &model
        {
            let catalogue = self.settings.agent.model_catalog.clone();
            let resolved =
                providers::resolve(&catalogue, &model.id).map_err(|error| error.to_string())?;
            let request = DispatchRequest::new(
                format!("capability-verify-{now}-{}", connection.id),
                model.id.clone(),
                vec![rc_llm::Message::user("Reply with OK.")],
                8,
                u64::from(scope.output_limit()),
            );
            let mut request = request;
            request.allow_remote =
                !resolved.local && (self.settings.agent.allow_remote_models || allow_remote);
            let max_metadata =
                rc_runtime::provider_verification::MAX_VERIFICATION_METADATA_TIMEOUT_SECONDS;
            let max_generation =
                rc_runtime::provider_verification::MAX_VERIFICATION_GENERATION_TIMEOUT_SECONDS;
            let backend = LlmBackend {
                timeout: Some(Duration::from_secs(
                    connection
                        .timeout_seconds
                        .filter(|s| *s > 0)
                        .unwrap_or(max_metadata)
                        .min(max_metadata),
                )),
                generation_timeout: Some(Duration::from_secs(
                    connection
                        .generation_timeout_seconds
                        .filter(|s| *s > 0)
                        .unwrap_or(max_generation)
                        .min(max_generation),
                )),
                proxy: self.settings.proxy.clone(),
                credentials: self.provider_credentials([&connection]),
                ..LlmBackend::default()
            };
            let dispatcher = Dispatcher::new(backend);
            let ledger = self.load_quota_ledger()?;
            let control = rc_llm::StreamControl::default();
            let mut text_seen = false;
            let outcome = {
                let Ok(mut guard) = ledger.lock() else {
                    return Err("the quota ledger lock is poisoned".to_string());
                };
                dispatcher.dispatch_stream(
                    &catalogue,
                    &mut guard,
                    &request,
                    &control,
                    &mut |event| {
                        if let rc_llm::StreamEvent::Text(text) = event
                            && !text.is_empty()
                        {
                            text_seen = true;
                        }
                    },
                    now,
                )
            };
            let stream_options = dispatcher.backend().take_last_stream_options();
            let environment = scope.environment;
            match outcome {
                DispatchOutcome::Answered { reply, receipt } => {
                    let _ = inspection::record_evidence_in(
                        Some(&path),
                        &connection,
                        Some(model),
                        &adapter.id,
                        &adapter.version,
                        digest.as_deref(),
                        ProviderOperation::Generate,
                        EvidenceStatus::Verified,
                        EvidenceSource::ActiveProbe,
                        environment,
                        "an explicit bounded verification request received an answer",
                        now,
                    );
                    recorded += 1;
                    let streaming_verified =
                        resolved.streaming && (text_seen || !reply.content.is_empty());
                    if streaming_verified {
                        let _ = inspection::record_evidence_in(
                            Some(&path),
                            &connection,
                            Some(model),
                            &adapter.id,
                            &adapter.version,
                            digest.as_deref(),
                            ProviderOperation::Stream,
                            EvidenceStatus::Verified,
                            EvidenceSource::ActiveProbe,
                            environment,
                            "a streamed verification request produced a validated response",
                            now,
                        );
                        recorded += 1;
                    }
                    let usage_verified =
                        receipt.reported_tokens.is_some() && !receipt.usage_missing;
                    let _ = inspection::record_evidence_in(
                        Some(&path),
                        &connection,
                        Some(model),
                        &adapter.id,
                        &adapter.version,
                        digest.as_deref(),
                        ProviderOperation::GetUsage,
                        if usage_verified {
                            EvidenceStatus::Verified
                        } else {
                            EvidenceStatus::NotObserved
                        },
                        EvidenceSource::ActiveProbe,
                        environment,
                        if usage_verified {
                            "the verification response reported token usage"
                        } else {
                            "the verification response did not report usage; accounting used a reservation estimate"
                        },
                        now,
                    );
                    recorded += 1;
                    if let Some(outcome) = stream_options {
                        match outcome {
                            StreamOptionsOutcome::Accepted => {
                                let _ = inspection::record_evidence_in(
                                    Some(&path),
                                    &connection,
                                    Some(model),
                                    &adapter.id,
                                    &adapter.version,
                                    digest.as_deref(),
                                    ProviderOperation::StreamOptions,
                                    EvidenceStatus::Verified,
                                    EvidenceSource::ActiveProbe,
                                    environment,
                                    "the server accepted a streaming request with stream_options.include_usage",
                                    now,
                                );
                                recorded += 1;
                            }
                            StreamOptionsOutcome::RejectedFallback => {
                                let _ = inspection::record_evidence_in(
                                    Some(&path),
                                    &connection,
                                    Some(model),
                                    &adapter.id,
                                    &adapter.version,
                                    digest.as_deref(),
                                    ProviderOperation::StreamOptions,
                                    EvidenceStatus::NotSupported,
                                    EvidenceSource::ActiveProbe,
                                    environment,
                                    "the server rejected stream_options; streaming was retried without it",
                                    now,
                                );
                                recorded += 1;
                            }
                            StreamOptionsOutcome::NotRequested => {}
                        }
                    }
                    self.record_connection_reachable(
                        &connection,
                        "an explicit bounded verification request succeeded",
                        EvidenceSource::ActiveProbe,
                        now,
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
                                    "stream_options was rejected; streaming succeeded without it"
                                        .into()
                                }
                                StreamOptionsOutcome::NotRequested => "not requested".into(),
                            },
                        });
                    }
                }
                other => {
                    let detail = describe_dispatch_outcome(&other);
                    if let DispatchOutcome::Failed {
                        transport: Some(kind),
                        ..
                    } = &other
                        && matches_reachability_transport(kind)
                    {
                        let _ = inspection::record_health(
                            Some(&path),
                            &connection,
                            &adapter.id,
                            &adapter.version,
                            digest.as_deref(),
                            false,
                            "the verification request could not reach the provider",
                            EvidenceSource::ActiveProbe,
                            now,
                        );
                    }
                    steps.push(VerificationStep {
                        step: "inference".into(),
                        ok: false,
                        detail: rc_core::provider_evidence::sanitize_explanation(&detail),
                    });
                }
            }
        }

        Ok(VerificationReport {
            connection_id: connection.id.clone(),
            model_id: model.as_ref().map(|model| model.id.clone()),
            scope,
            steps,
            evidence_recorded: recorded,
            metadata_only: !scope.generation,
        })
    }
}

pub(crate) fn reachability_explanation(error: &rc_llm::LlmError) -> Option<String> {
    use rc_llm::http::HttpErrorKind;
    if matches!(
        error.transport,
        Some(
            HttpErrorKind::Dns
                | HttpErrorKind::Connection
                | HttpErrorKind::ProxyConfiguration(_)
                | HttpErrorKind::ProxyConnection
                | HttpErrorKind::ProxyAuthentication { .. }
                | HttpErrorKind::Tls
                | HttpErrorKind::TimedOut
                | HttpErrorKind::Budget
        )
    ) {
        return Some(
            "the last request could not reach the provider (connection, timeout or proxy failure)"
                .to_string(),
        );
    }
    if let Some(notice) = &error.notice
        && notice.status >= 500
    {
        return Some(format!(
            "the provider answered with a temporary server error (HTTP {})",
            notice.status
        ));
    }
    None
}

fn matches_reachability_transport(kind: &rc_llm::http::HttpErrorKind) -> bool {
    use rc_llm::http::HttpErrorKind;
    matches!(
        kind,
        HttpErrorKind::Dns
            | HttpErrorKind::Connection
            | HttpErrorKind::ProxyConfiguration(_)
            | HttpErrorKind::ProxyConnection
            | HttpErrorKind::ProxyAuthentication { .. }
            | HttpErrorKind::Tls
            | HttpErrorKind::TimedOut
            | HttpErrorKind::Budget
    )
}

fn describe_dispatch_outcome(outcome: &DispatchOutcome) -> String {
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

/// Keep the unused import warning away when `EvidenceView` is referenced only by external callers.
#[allow(dead_code)]
fn _evidence_view_type_anchor(_: Option<EvidenceView>) {}

#[allow(dead_code)]
fn _environment_anchor(_: EvidenceEnvironment) {}
