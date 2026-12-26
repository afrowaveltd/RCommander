//! Host-observed provider capability evidence and the reusable evidence store.
//!
//! Declarations say what an adapter or extension claims to implement. Evidence says what this
//! host actually observed on a particular connection (and, when relevant, a particular model).
//! The two are deliberately separate: a plugin cannot self-verify, and a missing credential, an
//! error or a temporarily unreachable server is never converted into "unsupported".
//!
//! Evidence is keyed by connection, optional provider model id and adapter identity, and carries
//! a configuration fingerprint. Changing the endpoint, account, definition, adapter version or
//! relevant model configuration makes earlier evidence stale without touching other connections.
//! Nothing sensitive is stored: explanations are bounded host-authored sentences, never prompts,
//! responses, headers or credentials. The file uses the existing atomic validated writer and lock.

use crate::checksum::{Algorithm, hash_bytes};
use crate::model_catalog::ModelProfile;
use crate::provider_operations::ProviderOperation;
use crate::providers::ProviderConnection;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Schema version of `provider-evidence.json`.
pub const PROVIDER_EVIDENCE_SCHEMA: u32 = 1;
/// File name inside the isolated application profile.
pub const PROVIDER_EVIDENCE_FILE: &str = "provider-evidence.json";
/// Bump when adapter behaviour changes in a way that invalidates earlier observations.
pub const ADAPTER_EVIDENCE_VERSION: u32 = 1;
/// Explanations are bounded and sanitized before storage.
pub const MAX_EXPLANATION_CHARS: usize = 240;

/// Where one observation came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    /// An ordinary successful authorized operation (for example a chat turn or discovery).
    OrdinaryOperation,
    /// An explicit metadata or inference verification requested by the owner.
    ActiveProbe,
    /// A model-list response during connection test or discovery.
    ProviderListing,
    /// Explicit model metadata reported by the provider.
    ModelMetadata,
}

impl EvidenceSource {
    pub fn code(self) -> &'static str {
        match self {
            Self::OrdinaryOperation => "ordinary_operation",
            Self::ActiveProbe => "active_probe",
            Self::ProviderListing => "provider_listing",
            Self::ModelMetadata => "model_metadata",
        }
    }
}

/// What was observed for an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceStatus {
    /// The operation was demonstrated successfully for this connection/model.
    Verified,
    /// A request completed, but the feature was not present in the response (for example no usage).
    NotObserved,
    /// The endpoint explicitly declined the operation (for example `/v1/models` returned 404).
    NotSupported,
    /// The observation did not establish either support or absence.
    Inconclusive,
}

impl EvidenceStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::NotObserved => "not_observed",
            Self::NotSupported => "not_supported",
            Self::Inconclusive => "inconclusive",
        }
    }
}

/// What a provider's model listing actually established.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelListingSource {
    /// The provider answered a real model-list request with model entries.
    RemoteDiscovery,
    /// The adapter returned only configured/static identifiers without contacting the provider.
    StaticConfiguration,
    /// The server declined discovery and the adapter fell back to configured identifiers.
    ManualFallback,
    /// The endpoint explicitly declined discovery and no manual fallback was configured.
    UnsupportedEndpoint,
    /// Listing failed without establishing whether the endpoint supports discovery.
    Unavailable,
}

impl ModelListingSource {
    pub fn code(self) -> &'static str {
        match self {
            Self::RemoteDiscovery => "remote_discovery",
            Self::StaticConfiguration => "static_configuration",
            Self::ManualFallback => "manual_fallback",
            Self::UnsupportedEndpoint => "unsupported_endpoint",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Whether a streaming request carried `stream_options.include_usage`, was accepted, or whether
/// the server rejected it and the adapter retried without it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamOptionsOutcome {
    NotRequested,
    Accepted,
    RejectedFallback,
}

impl StreamOptionsOutcome {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotRequested => "not_requested",
            Self::Accepted => "accepted",
            Self::RejectedFallback => "rejected_fallback",
        }
    }
}

/// Whether an observation came from a real endpoint or a deterministic fixture/harness.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceEnvironment {
    #[default]
    Live,
    Fixture,
}

impl EvidenceEnvironment {
    pub fn code(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Fixture => "fixture",
        }
    }
}

/// One host observation of one operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityEvidence {
    pub operation: ProviderOperation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_id: Option<String>,
    pub connection_id: String,
    /// Provider model identifier this evidence belongs to, when the operation is model-specific.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// The effective adapter or extension source id that performed the observation.
    pub adapter_id: String,
    pub adapter_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    pub source: EvidenceSource,
    /// Unix seconds when the host observed the result.
    pub observed_at: i64,
    pub status: EvidenceStatus,
    /// Sanitized, bounded host-authored explanation. Never contains secrets or raw content.
    pub explanation: String,
    /// Configuration/identity fingerprint this observation belongs to.
    pub config_fingerprint: String,
    /// Real endpoint observation or deterministic fixture/harness observation.
    #[serde(default)]
    pub environment: EvidenceEnvironment,
}

impl CapabilityEvidence {
    /// Build one sanitized observation. The explanation is normalized before it is stored.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        operation: ProviderOperation,
        connection_id: impl Into<String>,
        adapter_id: impl Into<String>,
        adapter_version: impl Into<String>,
        source: EvidenceSource,
        observed_at: i64,
        status: EvidenceStatus,
        explanation: impl Into<String>,
        config_fingerprint: impl Into<String>,
    ) -> Self {
        Self {
            operation,
            definition_id: None,
            connection_id: connection_id.into(),
            model_id: None,
            adapter_id: adapter_id.into(),
            adapter_version: adapter_version.into(),
            engine_version: None,
            protocol_version: None,
            source,
            observed_at,
            status,
            explanation: sanitize_explanation(&explanation.into()),
            config_fingerprint: config_fingerprint.into(),
            environment: EvidenceEnvironment::Live,
        }
    }

    pub fn with_environment(mut self, environment: EvidenceEnvironment) -> Self {
        self.environment = environment;
        self
    }

    pub fn with_definition(mut self, definition_id: Option<&str>) -> Self {
        self.definition_id = definition_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        self
    }

    pub fn with_model(mut self, model_id: Option<&str>) -> Self {
        self.model_id = model_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        self
    }

    pub fn with_engine_version(mut self, version: Option<&str>) -> Self {
        self.engine_version = version
            .map(str::trim)
            .filter(|version| !version.is_empty())
            .map(str::to_string);
        self
    }

    pub fn with_protocol_version(mut self, version: Option<&str>) -> Self {
        self.protocol_version = version
            .map(str::trim)
            .filter(|version| !version.is_empty())
            .map(str::to_string);
        self
    }

    fn same_key(&self, other: &Self) -> bool {
        self.operation == other.operation
            && self.connection_id == other.connection_id
            && self.model_id == other.model_id
            && self.adapter_id == other.adapter_id
    }
}

/// Normalize an explanation into a safe bounded single paragraph.
pub fn sanitize_explanation(text: &str) -> String {
    let mut cleaned = String::new();
    for character in text.chars() {
        match character {
            '\n' | '\r' | '\t' => cleaned.push(' '),
            control if control.is_control() => {}
            other => cleaned.push(other),
        }
    }
    let compact = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= MAX_EXPLANATION_CHARS {
        compact
    } else {
        let mut shortened: String = compact.chars().take(MAX_EXPLANATION_CHARS).collect();
        shortened.push('…');
        shortened
    }
}

/// A bounded reachability observation, separate from capability evidence.
///
/// A server that is temporarily not reachable does not erase what was previously verified; this
/// event only describes current availability and is invalidated by the same configuration change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionHealthObservation {
    pub connection_id: String,
    pub observed_at: i64,
    pub reachable: bool,
    pub explanation: String,
    pub config_fingerprint: String,
    pub source: EvidenceSource,
}

impl ConnectionHealthObservation {
    pub fn new(
        connection_id: impl Into<String>,
        observed_at: i64,
        reachable: bool,
        explanation: impl Into<String>,
        config_fingerprint: impl Into<String>,
        source: EvidenceSource,
    ) -> Self {
        Self {
            connection_id: connection_id.into(),
            observed_at,
            reachable,
            explanation: sanitize_explanation(&explanation.into()),
            config_fingerprint: config_fingerprint.into(),
            source,
        }
    }
}

/// Durable evidence file for one application profile.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProviderEvidenceStore {
    #[serde(default = "default_schema")]
    pub schema_version: u32,
    #[serde(default)]
    pub entries: Vec<CapabilityEvidence>,
    #[serde(default)]
    pub health: Vec<ConnectionHealthObservation>,
}

fn default_schema() -> u32 {
    PROVIDER_EVIDENCE_SCHEMA
}

impl Default for ProviderEvidenceStore {
    fn default() -> Self {
        Self {
            schema_version: PROVIDER_EVIDENCE_SCHEMA,
            entries: Vec::new(),
            health: Vec::new(),
        }
    }
}

impl ProviderEvidenceStore {
    /// Read the store; a missing file is an empty store, a corrupt file is reported and treated
    /// as empty without crashing the application. The corrupt bytes are left for diagnostics.
    pub fn read(path: &Path) -> (Self, Option<String>) {
        let bytes = match crate::atomic_file::read_existing(path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return (Self::default(), None),
            Err(error) => {
                return (
                    Self::default(),
                    Some(format!("evidence store unavailable: {error}")),
                );
            }
        };
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(store) if store.schema_version == PROVIDER_EVIDENCE_SCHEMA => (store, None),
            Ok(store) => (
                Self::default(),
                Some(format!(
                    "evidence store schema {} is not supported (expected {})",
                    store.schema_version, PROVIDER_EVIDENCE_SCHEMA
                )),
            ),
            Err(error) => (
                Self::default(),
                Some(format!("evidence store is not valid JSON: {error}")),
            ),
        }
    }

    pub fn load(path: &Path) -> Self {
        Self::read(path).0
    }

    /// Persist through the shared validated atomic writer and store lock.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let _lock =
            crate::atomic_file::StoreLock::acquire(path).map_err(|error| error.to_string())?;
        self.write_locked(path)
    }

    fn write_locked(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        crate::atomic_file::write_validated_atomic(path, &bytes, |candidate| {
            serde_json::from_slice::<ProviderEvidenceStore>(candidate)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })
        .map_err(|error| error.to_string())
    }

    /// Insert or replace one observation (keyed by operation, connection, model and adapter).
    pub fn record(&mut self, evidence: CapabilityEvidence) {
        let mut evidence = evidence;
        evidence.explanation = sanitize_explanation(&evidence.explanation);
        self.entries
            .retain(|existing| !existing.same_key(&evidence));
        self.entries.push(evidence);
    }

    /// Record one observation under the store lock, preserving other connections' entries.
    pub fn record_at(path: &Path, evidence: CapabilityEvidence) -> Result<(), String> {
        let _lock =
            crate::atomic_file::StoreLock::acquire(path).map_err(|error| error.to_string())?;
        let mut store = Self::load(path);
        store.record(evidence);
        store.write_locked(path)
    }

    /// Replace the latest health observation for one connection (older health is not retained).
    pub fn record_health(&mut self, observation: ConnectionHealthObservation) {
        self.health
            .retain(|existing| existing.connection_id != observation.connection_id);
        self.health.push(observation);
    }

    pub fn record_health_at(
        path: &Path,
        observation: ConnectionHealthObservation,
    ) -> Result<(), String> {
        let _lock =
            crate::atomic_file::StoreLock::acquire(path).map_err(|error| error.to_string())?;
        let mut store = Self::load(path);
        store.record_health(observation);
        store.write_locked(path)
    }

    /// All observations for one connection/model/operation key, newest first.
    pub fn observations(
        &self,
        connection_id: &str,
        model_id: Option<&str>,
        operation: ProviderOperation,
    ) -> Vec<&CapabilityEvidence> {
        let mut rows: Vec<&CapabilityEvidence> = self
            .entries
            .iter()
            .filter(|entry| {
                entry.connection_id == connection_id
                    && entry.operation == operation
                    && entry.model_id.as_deref() == model_id
            })
            .collect();
        rows.sort_by(|left, right| {
            right
                .observed_at
                .cmp(&left.observed_at)
                .then_with(|| left.adapter_id.cmp(&right.adapter_id))
        });
        rows
    }

    pub fn health_for(&self, connection_id: &str) -> Option<&ConnectionHealthObservation> {
        self.health
            .iter()
            .find(|observation| observation.connection_id == connection_id)
    }

    /// Remove observations for connections no longer present; keeps the store bounded and prevents
    /// an old connection id from resurfacing. Returns the number removed.
    pub fn retain_connections(&mut self, connection_ids: &[String]) -> usize {
        let before = self.entries.len() + self.health.len();
        self.entries
            .retain(|entry| connection_ids.iter().any(|id| id == &entry.connection_id));
        self.health
            .retain(|entry| connection_ids.iter().any(|id| id == &entry.connection_id));
        before - (self.entries.len() + self.health.len())
    }
}

/// Identity and configuration context used to fingerprint one evidence scope.
pub struct EvidenceContext<'a> {
    pub connection: &'a ProviderConnection,
    pub model: Option<&'a ModelProfile>,
    pub adapter_id: &'a str,
    pub adapter_version: &'a str,
    pub protocol_version: Option<&'a str>,
    pub definition_digest: Option<&'a str>,
}

/// Hash the facts that make earlier evidence inapplicable when they change.
///
/// The fingerprint intentionally excludes transient availability (connection enabled state, last
/// reachability) so a temporarily offline server does not erase historical compatibility. It
/// includes the endpoint, account binding, definition identity/digest, adapter identity/version,
/// protocol version and the selected model's identity/observed digest/relevant metadata.
pub fn evidence_fingerprint(context: &EvidenceContext<'_>) -> String {
    let connection = context.connection;
    let model = context.model.map(|model| {
        serde_json::json!({
            "catalogue_id": model.id,
            "model_id": model.model_id,
            "connection_id": model.connection_id,
            "digest": model.observed.as_ref().and_then(|observed| observed.digest.clone()),
            "context_tokens": model.context_tokens,
            "provider_context_tokens": model.provider_context_tokens,
            "capabilities": model.capabilities.iter().map(|capability| format!("{capability:?}")).collect::<Vec<_>>(),
            "locality_override": format!("{:?}", model.locality_override),
        })
    });
    let value = serde_json::json!({
        "evidence_schema": PROVIDER_EVIDENCE_SCHEMA,
        "adapter_evidence_version": ADAPTER_EVIDENCE_VERSION,
        "connection_id": connection.id,
        "kind": connection.kind.label(),
        "endpoint": connection.base_url,
        "account": connection.account,
        "account_group": connection.account_group,
        "quota_group": connection.quota_group,
        "definition_id": connection.definition_id,
        "requires_auth": connection.requires_auth,
        "supports_streaming": connection.supports_streaming,
        "dynamic_models": connection.dynamic_models,
        "manual_models": connection.manual_model_ids(),
        "executable": connection.executable,
        "models_dir": connection.models_dir,
        "model": model,
        "adapter_id": context.adapter_id,
        "adapter_version": context.adapter_version,
        "protocol_version": context.protocol_version,
        "definition_digest": context.definition_digest,
    });
    hash_bytes(value.to_string().as_bytes(), Algorithm::Sha256)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_catalog::{Capability as ModelCapability, ModelProfile};
    use crate::providers::ProviderKind;

    fn connection(id: &str, endpoint: &str) -> ProviderConnection {
        ProviderConnection {
            id: id.into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: endpoint.into(),
            definition_id: Some("fixture".into()),
            account: Some("work".into()),
            ..ProviderConnection::default()
        }
    }

    fn model() -> ModelProfile {
        ModelProfile {
            id: "fixture:small".into(),
            connection_id: "fixture-1".into(),
            model_id: "small".into(),
            capabilities: [ModelCapability::Text].into_iter().collect(),
            context_tokens: Some(8192),
            ..ModelProfile::default()
        }
    }

    #[test]
    fn evidence_round_trips_and_upserts_one_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROVIDER_EVIDENCE_FILE);
        let evidence = CapabilityEvidence::new(
            ProviderOperation::Stream,
            "fixture-1",
            "builtin:openai-compatible",
            "builtin",
            EvidenceSource::OrdinaryOperation,
            100,
            EvidenceStatus::Verified,
            "stream finished with a validated SSE response",
            "fingerprint-a",
        )
        .with_model(Some("small"));
        ProviderEvidenceStore::record_at(&path, evidence).unwrap();
        let mut store = ProviderEvidenceStore::load(&path);
        assert_eq!(store.entries.len(), 1);
        let replacement = CapabilityEvidence::new(
            ProviderOperation::Stream,
            "fixture-1",
            "builtin:openai-compatible",
            "builtin",
            EvidenceSource::OrdinaryOperation,
            200,
            EvidenceStatus::NotObserved,
            "stream did not complete",
            "fingerprint-a",
        )
        .with_model(Some("small"));
        store.record(replacement);
        assert_eq!(store.entries.len(), 1);
        assert_eq!(store.entries[0].observed_at, 200);
        assert_eq!(store.entries[0].status, EvidenceStatus::NotObserved);
        store.save(&path).unwrap();
        let reopened = ProviderEvidenceStore::load(&path);
        assert_eq!(reopened.entries, store.entries);
    }

    #[test]
    fn explanations_are_bounded_and_never_keep_secret_lines() {
        let text = "first line\nsecond\tline\u{0007} ".to_string() + &"x".repeat(400);
        let sanitized = sanitize_explanation(&text);
        assert!(!sanitized.contains('\n'));
        assert!(!sanitized.contains('\u{0007}'));
        assert!(sanitized.chars().count() <= MAX_EXPLANATION_CHARS + 1);
        let mut store = ProviderEvidenceStore::default();
        store.record(CapabilityEvidence::new(
            ProviderOperation::Generate,
            "c",
            "a",
            "v",
            EvidenceSource::ActiveProbe,
            1,
            EvidenceStatus::Verified,
            "line one\nline two",
            "fp",
        ));
        assert_eq!(store.entries[0].explanation, "line one line two");
    }

    #[test]
    fn fingerprint_changes_with_endpoint_account_definition_and_model_identity() {
        let mut connection = connection("fixture-1", "http://127.0.0.1:1111/v1");
        let mut model = model();
        model.connection_id = "fixture-1".into();
        let base = evidence_fingerprint(&EvidenceContext {
            connection: &connection,
            model: Some(&model),
            adapter_id: "builtin:openai-compatible",
            adapter_version: "builtin",
            protocol_version: Some("openai-chat/1"),
            definition_digest: Some("digest-a"),
        });
        connection.base_url = "http://127.0.0.1:2222/v1".into();
        assert_ne!(
            evidence_fingerprint(&EvidenceContext {
                connection: &connection,
                model: Some(&model),
                adapter_id: "builtin:openai-compatible",
                adapter_version: "builtin",
                protocol_version: Some("openai-chat/1"),
                definition_digest: Some("digest-a"),
            }),
            base
        );
        connection.base_url = "http://127.0.0.1:1111/v1".into();
        connection.account = Some("home".into());
        assert_ne!(
            evidence_fingerprint(&EvidenceContext {
                connection: &connection,
                model: Some(&model),
                adapter_id: "builtin:openai-compatible",
                adapter_version: "builtin",
                protocol_version: Some("openai-chat/1"),
                definition_digest: Some("digest-a"),
            }),
            base
        );
        connection.account = Some("work".into());
        assert_ne!(
            evidence_fingerprint(&EvidenceContext {
                connection: &connection,
                model: Some(&model),
                adapter_id: "builtin:openai-compatible",
                adapter_version: "builtin",
                protocol_version: Some("openai-chat/1"),
                definition_digest: Some("digest-b"),
            }),
            base
        );
        model.model_id = "large".into();
        assert_ne!(
            evidence_fingerprint(&EvidenceContext {
                connection: &connection,
                model: Some(&model),
                adapter_id: "builtin:openai-compatible",
                adapter_version: "builtin",
                protocol_version: Some("openai-chat/1"),
                definition_digest: Some("digest-a"),
            }),
            base
        );
        // Disabled is transient: it does not change the configuration fingerprint.
        connection.enabled = false;
        model.model_id = "small".into();
        assert_eq!(
            evidence_fingerprint(&EvidenceContext {
                connection: &connection,
                model: Some(&model),
                adapter_id: "builtin:openai-compatible",
                adapter_version: "builtin",
                protocol_version: Some("openai-chat/1"),
                definition_digest: Some("digest-a"),
            }),
            base
        );
    }

    #[test]
    fn corrupt_store_is_reported_without_destroying_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROVIDER_EVIDENCE_FILE);
        std::fs::write(&path, b"{ broken").unwrap();
        let (store, problem) = ProviderEvidenceStore::read(&path);
        assert!(store.entries.is_empty());
        assert!(problem.is_some());
        assert_eq!(std::fs::read(&path).unwrap(), b"{ broken");
    }

    #[test]
    fn removing_a_connection_prunes_only_its_evidence() {
        let mut store = ProviderEvidenceStore::default();
        for (connection_id, model_id) in [("a", "m1"), ("a", "m2"), ("b", "m1")] {
            store.record(
                CapabilityEvidence::new(
                    ProviderOperation::Generate,
                    connection_id,
                    "adapter",
                    "1",
                    EvidenceSource::OrdinaryOperation,
                    10,
                    EvidenceStatus::Verified,
                    "ok",
                    "fp",
                )
                .with_model(Some(model_id)),
            );
        }
        store.record_health(ConnectionHealthObservation::new(
            "a",
            10,
            true,
            "reachable",
            "fp",
            EvidenceSource::ProviderListing,
        ));
        store.record_health(ConnectionHealthObservation::new(
            "b",
            10,
            true,
            "reachable",
            "fp",
            EvidenceSource::ProviderListing,
        ));
        assert_eq!(store.retain_connections(&["a".to_string()]), 2);
        assert!(store.entries.iter().all(|entry| entry.connection_id == "a"));
        assert_eq!(store.health.len(), 1);
    }
}
