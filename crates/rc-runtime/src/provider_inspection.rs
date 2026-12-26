//! Shared headless provider capability inspection (Milestone 2A).
//!
//! One passive service answers capability questions for every caller — the CLI, the Providers
//! view, future Setup Guide chapters and future authorized agent tools. It reads configuration,
//! manifests, model metadata and already collected host evidence; it never starts an engine, loads
//! a model, contacts a provider or performs inference. Active verification is a separate explicit
//! action, not part of this module.
//!
//! The service keeps these facts apart:
//!
//! * identity: connection instance, adapter/protocol, provider definition, model, extension;
//! * adapter implementation: what compiled/installed code claims to implement;
//! * declaration: what a definition or extension claims (never self-verified);
//! * host evidence: what was actually observed for this connection/model;
//! * current availability: connection enabled state, credential presence, last reachability;
//! * authorization: an operation may need explicit owner approval even when supported.

use rc_core::checksum::{Algorithm, hash_bytes};
use rc_core::config::Plugins;
use rc_core::model_catalog::{Capability as ModelCapability, ModelCatalog, ModelProfile};
use rc_core::provider_definition::{self, ProviderDefinitionCatalog};
use rc_core::provider_evidence::{
    CapabilityEvidence, ConnectionHealthObservation, EvidenceContext, EvidenceEnvironment,
    EvidenceSource, EvidenceStatus, ModelListingSource, ProviderEvidenceStore,
    StreamOptionsOutcome, evidence_fingerprint,
};
use rc_core::provider_operations::{
    ALL_OPERATIONS, Availability, CapabilityRegistry, OperationResolution, ProviderOperation,
    SourceKind, SourceState, builtin,
};
use rc_core::provider_plugin::{
    self, CompatibilityVerdict, HostCompatibility, ProviderPluginCatalog, ProviderPluginManifest,
};
use rc_core::providers::{ProviderConnection, ProviderKind};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// How the host currently knows the credential for a connection. Never contains key material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialAvailability {
    NotRequired,
    Configured,
    Missing,
    Locked,
    Unavailable,
}

impl CredentialAvailability {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotRequired => "not_required",
            Self::Configured => "configured",
            Self::Missing => "missing",
            Self::Locked => "locked",
            Self::Unavailable => "unavailable",
        }
    }
}

/// State of the declarative definition a connection names, if any.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DefinitionState {
    /// A manually/legacy configured connection: no provider definition identity is claimed.
    NotDeclared,
    /// A bundled definition file is installed, compatible and enabled.
    Active { bundled: bool },
    /// No JSON definition file exists, but a provider extension package defines this id.
    ExtensionProvided,
    /// The owner disabled the definition through the existing disable list.
    Disabled,
    /// Parsed but its protocol has no adapter in this build.
    Incompatible { reason: String },
    /// The connection still names a definition that is not installed.
    Missing,
}

impl DefinitionState {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotDeclared => "not_declared",
            Self::Active { .. } => "active",
            Self::ExtensionProvided => "extension_provided",
            Self::Disabled => "disabled",
            Self::Incompatible { .. } => "incompatible",
            Self::Missing => "missing",
        }
    }
}

/// What inspection knows about the definition identity of one connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionInspection {
    pub id: Option<String>,
    pub display_name: Option<String>,
    pub base_url: Option<String>,
    pub engine: Option<String>,
    pub protocol: Option<String>,
    pub state: DefinitionState,
    /// Content digest of the installed definition (or extension definition summary).
    pub digest: Option<String>,
    pub supports_streaming: Option<bool>,
    pub dynamic_models: Option<bool>,
    pub requires_auth: Option<bool>,
    pub description: Option<String>,
}

impl DefinitionInspection {
    fn not_declared() -> Self {
        Self {
            id: None,
            display_name: None,
            base_url: None,
            engine: None,
            protocol: None,
            state: DefinitionState::NotDeclared,
            digest: None,
            supports_streaming: None,
            dynamic_models: None,
            requires_auth: None,
            description: None,
        }
    }
}

/// Effective state of one provider-specific management extension for this connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ExtensionState {
    Active,
    Disabled,
    DefinitionDisabled,
    Incompatible { reason: String },
}

impl ExtensionState {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
            Self::DefinitionDisabled => "definition_disabled",
            Self::Incompatible { .. } => "incompatible",
        }
    }
}

/// One provider plugin package that targets this connection's definition identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionInspection {
    pub plugin_id: String,
    pub source_id: String,
    pub name: String,
    pub version: String,
    pub kind: SourceKind,
    pub definition_id: String,
    pub protocol: String,
    pub state: ExtensionState,
    pub operations: Vec<String>,
}

/// One catalogue model belonging to the inspected connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInspection {
    pub catalogue_id: String,
    pub model_id: String,
    pub enabled: bool,
    pub context_tokens: Option<u64>,
    pub provider_context_tokens: Option<u64>,
    pub observed_context_tokens: Option<u64>,
    pub observed_digest: Option<String>,
    pub capabilities: Vec<String>,
}

/// A structured, sanitized view of one host observation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceView {
    pub status: EvidenceStatus,
    pub source: EvidenceSource,
    pub observed_at: i64,
    pub explanation: String,
    pub adapter_id: String,
    pub adapter_version: String,
    pub engine_version: Option<String>,
    pub protocol_version: Option<String>,
    pub definition_id: Option<String>,
    pub model_id: Option<String>,
    /// True when the observation's configuration fingerprint matches the current scope.
    pub fresh: bool,
    /// Why earlier evidence is not current evidence, when `fresh` is false.
    pub stale_reason: Option<String>,
    pub environment: EvidenceEnvironment,
}

impl EvidenceView {
    fn from_evidence(
        evidence: &CapabilityEvidence,
        fresh: bool,
        stale_reason: Option<String>,
    ) -> Self {
        Self {
            status: evidence.status,
            source: evidence.source,
            observed_at: evidence.observed_at,
            explanation: evidence.explanation.clone(),
            adapter_id: evidence.adapter_id.clone(),
            adapter_version: evidence.adapter_version.clone(),
            engine_version: evidence.engine_version.clone(),
            protocol_version: evidence.protocol_version.clone(),
            definition_id: evidence.definition_id.clone(),
            model_id: evidence.model_id.clone(),
            fresh,
            stale_reason,
            environment: evidence.environment,
        }
    }
}

/// What the compiled adapter declares about performing the operation at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterImplementation {
    Implemented,
    NotImplemented,
    Unknown,
}

impl AdapterImplementation {
    pub fn code(self) -> &'static str {
        match self {
            Self::Implemented => "implemented",
            Self::NotImplemented => "not_implemented",
            Self::Unknown => "unknown",
        }
    }
}

/// Current verification conclusion for one operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    /// Fresh host evidence demonstrated the operation for the current scope/supplier.
    Verified,
    /// Fresh evidence shows a completed request without this feature (for example no usage).
    NotObserved,
    /// Fresh evidence shows the endpoint explicitly declined the operation (for example 404).
    ObservedNotSupported,
    /// Declared by an active adapter/extension but not yet demonstrated on this scope.
    DeclaredUnverified,
    /// Not supported or not currently available through the effective supplier.
    Unavailable,
    /// No declaration and no evidence.
    Unknown,
}

impl VerificationStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::NotObserved => "not_observed",
            Self::ObservedNotSupported => "observed_not_supported",
            Self::DeclaredUnverified => "declared_unverified",
            Self::Unavailable => "unavailable",
            Self::Unknown => "unknown",
        }
    }
}

/// A safe, concrete next step derived from the inspection facts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SuggestedAction {
    None,
    EnableConnection,
    ConfigureCredential,
    UnlockWallet,
    EnableExtension { plugin: String },
    EnterManualModel,
    SelectModel,
    CheckConnection,
    VerifyInference,
    Unavailable,
}

impl SuggestedAction {
    pub fn code(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::EnableConnection => "enable_connection",
            Self::ConfigureCredential => "configure_credential",
            Self::UnlockWallet => "unlock_wallet",
            Self::EnableExtension { .. } => "enable_extension",
            Self::EnterManualModel => "enter_manual_model",
            Self::SelectModel => "select_model",
            Self::CheckConnection => "check_connection",
            Self::VerifyInference => "verify_inference",
            Self::Unavailable => "unavailable",
        }
    }
}

/// One operation of the unified inspection report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationInspection {
    pub operation: ProviderOperation,
    /// Declaration-level resolution (supplier, declared availability, provenance, note).
    pub resolution: OperationResolution,
    /// Whether this operation is specific to a model binding or applies to the connection.
    pub model_specific: bool,
    /// What the compiled adapter/extension code provides, separate from the declaration.
    pub adapter_implementation: AdapterImplementation,
    /// Availability including current connection, credential, reachability and evidence overlays.
    pub effective_availability: Availability,
    pub verification: VerificationStatus,
    /// True only when fresh host evidence verified the operation for the current scope/supplier.
    pub verified: bool,
    /// Fresh evidence matching the current configuration and supplier, when present.
    pub evidence: Option<EvidenceView>,
    /// Earlier evidence that is not current (stale configuration, different supplier, etc.).
    pub stale_evidence: Option<EvidenceView>,
    /// Owner approval required for this operation, when the source or wallet state says so.
    pub authorization_required: Option<String>,
    /// Model-declared support when a model is selected and the operation maps to a known model
    /// metadata capability. `None` when not model-mapped or no model is selected.
    pub model_declared_support: Option<bool>,
    pub next_step: SuggestedAction,
}

/// Freshness of the last connection reachability observation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionHealthView {
    pub reachable: bool,
    pub observed_at: i64,
    pub explanation: String,
    pub source: EvidenceSource,
    pub fresh: bool,
}

/// Identity and passive inspection outcome for one connection instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionInspection {
    pub connection_id: String,
    pub display_name: String,
    pub kind: ProviderKind,
    /// Protocol/adapter kind label (`openai-compatible`, `ollama`, ...).
    pub protocol: String,
    pub adapter_id: String,
    pub adapter_version: String,
    pub protocol_version: String,
    pub definition_id: Option<String>,
    pub definition: DefinitionInspection,
    pub extensions: Vec<ExtensionInspection>,
    pub models: Vec<ModelInspection>,
    /// Catalogue id of the selected model, when one was requested and found.
    pub selected_model: Option<String>,
    pub selected_provider_model: Option<String>,
    pub credential: CredentialAvailability,
    pub health: Option<ConnectionHealthView>,
    pub operations: Vec<OperationInspection>,
    pub evidence_store_problem: Option<String>,
    /// True for this passive inspection path: nothing was contacted and no engine was started.
    pub passive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InspectionError {
    UnknownConnection(String),
    UnknownModel(String),
}

impl std::fmt::Display for InspectionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownConnection(id) => write!(formatter, "no provider connection named '{id}'"),
            Self::UnknownModel(id) => {
                write!(formatter, "no model '{id}' belongs to this connection")
            }
        }
    }
}

impl std::error::Error for InspectionError {}

/// Passive inspection service over one catalogue, profile and evidence path.
pub struct ProviderInspectionService<'a> {
    pub catalogue: &'a ModelCatalog,
    pub plugins: &'a Plugins,
    pub plugin_root: &'a Path,
    pub definition_dirs: &'a [PathBuf],
    pub host_version: &'a str,
    pub evidence_path: Option<&'a Path>,
    pub now: i64,
}

impl<'a> ProviderInspectionService<'a> {
    pub fn new(
        catalogue: &'a ModelCatalog,
        plugins: &'a Plugins,
        plugin_root: &'a Path,
        definition_dirs: &'a [PathBuf],
        host_version: &'a str,
        evidence_path: Option<&'a Path>,
        now: i64,
    ) -> Self {
        Self {
            catalogue,
            plugins,
            plugin_root,
            definition_dirs,
            host_version,
            evidence_path,
            now,
        }
    }

    /// Inspect one connection passively. `model` may be a catalogue id or a provider model id.
    pub fn inspect_connection(
        &self,
        connection_id: &str,
        model: Option<&str>,
        credential: CredentialAvailability,
    ) -> Result<ConnectionInspection, InspectionError> {
        let connection = self
            .catalogue
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .ok_or_else(|| InspectionError::UnknownConnection(connection_id.to_string()))?;
        let connection_models: Vec<&ModelProfile> = self
            .catalogue
            .models
            .iter()
            .filter(|candidate| candidate.connection_id == connection.id)
            .collect();
        let selected = match model {
            None => None,
            Some(wanted) => Some(
                connection_models
                    .iter()
                    .copied()
                    .find(|candidate| candidate.id == wanted || candidate.model_id == wanted)
                    .ok_or_else(|| InspectionError::UnknownModel(wanted.to_string()))?,
            ),
        };

        let definition_catalog = ProviderDefinitionCatalog::load_in(self.definition_dirs);
        let plugin_catalog = ProviderPluginCatalog::discover_in(self.plugin_root);
        let host = HostCompatibility::new(self.host_version);
        let builtin_source = builtin::for_kind(connection.kind);
        let adapter_id = builtin_source.id.clone();
        let adapter_version = builtin_source.version.clone();
        let protocol_version = protocol_version_of_kind(connection.kind).to_string();

        let definition = self.inspect_definition(connection, &definition_catalog, &plugin_catalog);
        let definition_disabled = definition.state == DefinitionState::Disabled;

        let mut registry = CapabilityRegistry::for_connection(connection);
        let _ = registry.add_builtin(builtin_source.clone());

        let mut extensions: Vec<ExtensionInspection> = Vec::new();
        let definition_identity = registry.definition_identity().map(str::to_string);
        if let Some(definition_id) = definition_identity.as_deref() {
            for plugin in plugin_catalog.for_definition(definition_id) {
                let state = self.extension_state(connection, plugin, &definition, &host);
                let source = plugin.capability_source();
                let registered = match &state {
                    ExtensionState::Incompatible { .. } => {
                        // Validation rejects incompatible API versions outright; report it in
                        // the extension list instead of pretending it can supply operations.
                        None
                    }
                    ExtensionState::Active => {
                        registry.add_source(source, SourceState::Active).err()
                    }
                    ExtensionState::Disabled | ExtensionState::DefinitionDisabled => {
                        registry.add_source(source, SourceState::Disabled).err()
                    }
                };
                let state = if let Some(error) = registered {
                    ExtensionState::Incompatible {
                        reason: error.to_string(),
                    }
                } else {
                    state
                };
                extensions.push(ExtensionInspection {
                    plugin_id: plugin.id.clone(),
                    source_id: plugin.source_id(),
                    name: plugin.name.clone(),
                    version: plugin.version.clone(),
                    kind: plugin.kind,
                    definition_id: plugin.definition.id.clone(),
                    protocol: plugin.definition.protocol.as_str().to_string(),
                    state,
                    operations: plugin
                        .operations
                        .iter()
                        .map(|entry| entry.operation.as_str().to_string())
                        .collect(),
                });
            }
        }

        let (store, evidence_store_problem) = match self.evidence_path {
            Some(path) => {
                let (store, problem) = ProviderEvidenceStore::read(path);
                (store, problem)
            }
            None => (ProviderEvidenceStore::default(), None),
        };
        let health = self.connection_health(
            connection,
            &store,
            &adapter_id,
            &adapter_version,
            &protocol_version,
            definition.digest.as_deref(),
        );
        let health_unreachable = health
            .as_ref()
            .filter(|health| health.fresh && !health.reachable)
            .map(|health| health.explanation.clone());

        let operation_context = OperationContext {
            connection,
            selected,
            definition: &definition,
            store: &store,
            registry: &registry,
            builtin_source: &builtin_source,
            protocol_version: &protocol_version,
            credential,
            health_unreachable,
            definition_disabled,
        };
        let operations = ALL_OPERATIONS
            .iter()
            .copied()
            .map(|operation| operation_inspection(&operation_context, operation))
            .collect();

        Ok(ConnectionInspection {
            connection_id: connection.id.clone(),
            display_name: connection.label().to_string(),
            kind: connection.kind,
            protocol: connection.kind.label().to_string(),
            adapter_id,
            adapter_version,
            protocol_version,
            definition_id: registry.definition_identity().map(str::to_string),
            definition,
            extensions,
            models: connection_models
                .iter()
                .map(|model| ModelInspection {
                    catalogue_id: model.id.clone(),
                    model_id: model.model_id.clone(),
                    enabled: model.enabled,
                    context_tokens: model.context_tokens,
                    provider_context_tokens: model.provider_context_tokens,
                    observed_context_tokens: model
                        .observed
                        .as_ref()
                        .and_then(|observed| observed.context_tokens)
                        .map(|tokens| tokens.get()),
                    observed_digest: model
                        .observed
                        .as_ref()
                        .and_then(|observed| observed.digest.clone()),
                    capabilities: model
                        .capabilities
                        .iter()
                        .map(|capability| model_capability_name(*capability).to_string())
                        .collect(),
                })
                .collect(),
            selected_model: selected.map(|model| model.id.clone()),
            selected_provider_model: selected.map(|model| model.model_id.clone()),
            credential,
            health,
            operations,
            evidence_store_problem,
            passive: true,
        })
    }

    fn inspect_definition(
        &self,
        connection: &ProviderConnection,
        definitions: &ProviderDefinitionCatalog,
        plugins: &ProviderPluginCatalog,
    ) -> DefinitionInspection {
        let Some(id) = connection
            .definition_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return DefinitionInspection::not_declared();
        };
        if let Some(loaded) = definitions.find(id) {
            let definition = &loaded.definition;
            let digest = std::fs::read(&loaded.path)
                .ok()
                .map(|bytes| hash_bytes(&bytes, Algorithm::Sha256));
            let enabled = self
                .plugins
                .is_enabled(&provider_definition::definition_plugin_id(id));
            let integration = provider_definition::integration(definition);
            let state = if !enabled {
                DefinitionState::Disabled
            } else if !integration.is_usable() {
                DefinitionState::Incompatible {
                    reason: integration.as_str().to_string(),
                }
            } else {
                DefinitionState::Active {
                    bundled: loaded.bundled,
                }
            };
            return DefinitionInspection {
                id: Some(definition.id.clone()),
                display_name: Some(definition.display_name.clone()),
                base_url: Some(definition.base_url.clone()),
                engine: Some(definition.engine.as_str().to_string()),
                protocol: Some(definition.engine.as_str().to_string()),
                state,
                digest,
                supports_streaming: Some(definition.supports_streaming),
                dynamic_models: Some(definition.dynamic_models),
                requires_auth: Some(definition.requires_auth),
                description: definition.description.clone(),
            };
        }
        let matching: Vec<&ProviderPluginManifest> = plugins.for_definition(id);
        if let Some(first) = matching.first() {
            let summary = matching
                .iter()
                .map(|plugin| format!("{}@{}", plugin.id, plugin.version))
                .collect::<Vec<_>>()
                .join("|");
            return DefinitionInspection {
                id: Some(first.definition.id.clone()),
                display_name: Some(first.definition.display_name.clone()),
                base_url: Some(first.definition.base_url.clone()),
                engine: None,
                protocol: Some(first.definition.protocol.as_str().to_string()),
                state: DefinitionState::ExtensionProvided,
                digest: Some(hash_bytes(summary.as_bytes(), Algorithm::Sha256)),
                supports_streaming: None,
                dynamic_models: Some(first.definition.dynamic_models),
                requires_auth: Some(first.definition.requires_auth),
                description: first.definition.description.clone(),
            };
        }
        DefinitionInspection {
            id: Some(id.to_string()),
            display_name: None,
            base_url: None,
            engine: None,
            protocol: None,
            state: DefinitionState::Missing,
            digest: None,
            supports_streaming: None,
            dynamic_models: None,
            requires_auth: None,
            description: None,
        }
    }

    fn extension_state(
        &self,
        connection: &ProviderConnection,
        plugin: &ProviderPluginManifest,
        definition: &DefinitionInspection,
        host: &HostCompatibility,
    ) -> ExtensionState {
        if definition.state == DefinitionState::Disabled {
            return ExtensionState::DefinitionDisabled;
        }
        let verdict = plugin.compatibility_against(host);
        if let CompatibilityVerdict::Incompatible(reason) = verdict {
            return ExtensionState::Incompatible { reason };
        }
        let expected_protocol = provider_plugin::protocol_family_of_kind(connection.kind);
        if plugin.definition.protocol != expected_protocol {
            return ExtensionState::Incompatible {
                reason: format!(
                    "extension targets protocol {}, connection uses {}",
                    plugin.definition.protocol.as_str(),
                    expected_protocol.as_str()
                ),
            };
        }
        if !self.plugins.is_enabled(&plugin.id) {
            return ExtensionState::Disabled;
        }
        ExtensionState::Active
    }

    fn connection_health(
        &self,
        connection: &ProviderConnection,
        store: &ProviderEvidenceStore,
        adapter_id: &str,
        adapter_version: &str,
        protocol_version: &str,
        definition_digest: Option<&str>,
    ) -> Option<ConnectionHealthView> {
        let observation: &ConnectionHealthObservation = store.health_for(&connection.id)?;
        let expected = evidence_fingerprint(&EvidenceContext {
            connection,
            model: None,
            adapter_id,
            adapter_version,
            protocol_version: Some(protocol_version),
            definition_digest,
        });
        Some(ConnectionHealthView {
            reachable: observation.reachable,
            observed_at: observation.observed_at,
            explanation: observation.explanation.clone(),
            source: observation.source,
            fresh: observation.config_fingerprint == expected,
        })
    }
}

/// Protocol/API version family used in evidence fingerprints and reports.
pub fn protocol_version_of_kind(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Ollama | ProviderKind::OllamaCloud => "ollama-api/1",
        ProviderKind::Strata
        | ProviderKind::LlamaCpp
        | ProviderKind::DeepSeek
        | ProviderKind::OpenAiCompatible => "openai-chat/1",
        ProviderKind::LocalMaxxer => "lmx-ipc/1",
    }
}

/// True when an operation's evidence belongs to one model rather than the whole connection.
pub fn operation_is_model_specific(operation: ProviderOperation) -> bool {
    use ProviderOperation::*;
    matches!(
        operation,
        GetModelInfo
            | GetModelCapabilities
            | GetModelFamily
            | GetQuantization
            | GetContextLimit
            | GetActiveContext
            | GetSupportedParameters
            | Generate
            | Stream
            | StreamOptions
            | Cancel
            | CountTokens
            | GetUsage
            | GetGenerationStatistics
            | ToolCalling
            | ReasoningControls
            | StructuredOutput
            | SetContextSize
            | SetGenerationParameters
            | SetReasoningLevel
            | LoadModel
            | UnloadModel
            | ExportModel
            | VerifyModel
            | UpdateModel
    )
}

fn model_capability_name(capability: ModelCapability) -> &'static str {
    match capability {
        ModelCapability::Text => "text",
        ModelCapability::Coding => "coding",
        ModelCapability::Reasoning => "reasoning",
        ModelCapability::Translation => "translation",
        ModelCapability::ToolCalling => "tool_calling",
        ModelCapability::ImageInput => "image_input",
        ModelCapability::ImageOutput => "image_output",
        ModelCapability::AudioInput => "audio_input",
        ModelCapability::AudioOutput => "audio_output",
        ModelCapability::Embeddings => "embeddings",
        ModelCapability::StructuredOutput => "structured_output",
    }
}

fn model_declared_support(
    operation: ProviderOperation,
    model: Option<&ModelProfile>,
) -> Option<bool> {
    let model = model?;
    match operation {
        ProviderOperation::ToolCalling => {
            Some(model.capabilities.contains(&ModelCapability::ToolCalling))
        }
        ProviderOperation::ReasoningControls => {
            Some(model.capabilities.contains(&ModelCapability::Reasoning))
        }
        ProviderOperation::StructuredOutput => Some(
            model
                .capabilities
                .contains(&ModelCapability::StructuredOutput),
        ),
        ProviderOperation::GetContextLimit => Some(model.context_tokens.is_some()),
        _ => None,
    }
}

struct OperationContext<'a> {
    connection: &'a ProviderConnection,
    selected: Option<&'a ModelProfile>,
    definition: &'a DefinitionInspection,
    store: &'a ProviderEvidenceStore,
    registry: &'a CapabilityRegistry,
    builtin_source: &'a rc_core::provider_operations::CapabilitySource,
    protocol_version: &'a str,
    credential: CredentialAvailability,
    health_unreachable: Option<String>,
    definition_disabled: bool,
}

fn operation_inspection(
    context: &OperationContext<'_>,
    operation: ProviderOperation,
) -> OperationInspection {
    let connection = context.connection;
    let resolution = context.registry.resolve(operation);
    let model_specific = operation_is_model_specific(operation);
    let model_for_scope = if model_specific {
        context.selected
    } else {
        None
    };
    let evidence_model_id = model_for_scope.map(|model| model.model_id.as_str());

    let implementation = match context
        .builtin_source
        .operations
        .iter()
        .find(|entry| entry.operation == operation)
    {
        Some(entry) if entry.availability.is_declared_supported() => {
            AdapterImplementation::Implemented
        }
        Some(_) => AdapterImplementation::NotImplemented,
        None => AdapterImplementation::Unknown,
    };

    let expected_fingerprint = resolution.supplier.as_ref().map(|supplier| {
        evidence_fingerprint(&EvidenceContext {
            connection,
            model: model_for_scope,
            adapter_id: &supplier.source_id,
            adapter_version: &supplier.version,
            protocol_version: Some(context.protocol_version),
            definition_digest: context.definition.digest.as_deref(),
        })
    });
    let observations = context
        .store
        .observations(&connection.id, evidence_model_id, operation);

    let supplier_supported = resolution.is_supported()
        || matches!(
            resolution.availability,
            Availability::RequiresAuthorization { .. }
        );
    let fresh_observation = if supplier_supported {
        observations.iter().copied().find(|evidence| {
            resolution
                .supplier
                .as_ref()
                .is_some_and(|supplier| evidence.adapter_id == supplier.source_id)
                && expected_fingerprint
                    .as_deref()
                    .is_some_and(|expected| evidence.config_fingerprint == expected)
        })
    } else {
        None
    };
    let evidence = fresh_observation.map(|entry| EvidenceView::from_evidence(entry, true, None));
    let stale_evidence = if fresh_observation.is_none() {
        observations.first().copied().map(|entry| {
            let reason = if !supplier_supported {
                "no active supplier currently provides this operation".to_string()
            } else if resolution
                .supplier
                .as_ref()
                .is_some_and(|supplier| entry.adapter_id != supplier.source_id)
            {
                "the effective supplier changed after this observation".to_string()
            } else if context.definition_disabled {
                "the provider definition is disabled".to_string()
            } else {
                "endpoint, account, definition, model or adapter configuration changed since this observation"
                    .to_string()
            };
            EvidenceView::from_evidence(entry, false, Some(reason))
        })
    } else {
        None
    };

    let mut effective_availability = resolution.availability.clone();
    if let Some(evidence) = &evidence
        && evidence.status == EvidenceStatus::NotSupported
    {
        effective_availability = Availability::Unsupported;
    }
    let auth_from_resolution = match &resolution.availability {
        Availability::RequiresAuthorization { what } => Some(what.clone()),
        _ => None,
    };
    if !matches!(effective_availability, Availability::Unsupported) {
        match effective_availability {
            Availability::Supported | Availability::RequiresAuthorization { .. } => {
                if !connection.enabled {
                    effective_availability = Availability::TemporarilyUnavailable {
                        reason: "the connection is disabled".to_string(),
                    };
                } else if connection.needs_credential() {
                    match context.credential {
                        CredentialAvailability::Missing => {
                            effective_availability = Availability::RequiresConfiguration {
                                what: "a credential is required and not stored for this connection"
                                    .to_string(),
                            };
                        }
                        CredentialAvailability::Locked => {
                            effective_availability = Availability::RequiresAuthorization {
                                what: "unlock the credential wallet".to_string(),
                            };
                        }
                        CredentialAvailability::Unavailable => {
                            effective_availability = Availability::RequiresConfiguration {
                                what: "the credential is currently unavailable".to_string(),
                            };
                        }
                        CredentialAvailability::NotRequired
                        | CredentialAvailability::Configured => {}
                    }
                }
                if matches!(effective_availability, Availability::Supported)
                    && let Some(reason) = &context.health_unreachable
                {
                    effective_availability = Availability::TemporarilyUnavailable {
                        reason: reason.clone(),
                    };
                }
            }
            _ => {}
        }
    }
    let auth_from_effective = match &effective_availability {
        Availability::RequiresAuthorization { what } => Some(what.clone()),
        _ => None,
    };
    let authorization_required = auth_from_effective.or(auth_from_resolution);

    let verification = match (&evidence, &resolution.availability) {
        (Some(evidence), _) => match evidence.status {
            EvidenceStatus::Verified => VerificationStatus::Verified,
            EvidenceStatus::NotObserved => VerificationStatus::NotObserved,
            EvidenceStatus::NotSupported => VerificationStatus::ObservedNotSupported,
            EvidenceStatus::Inconclusive => VerificationStatus::Unknown,
        },
        (None, Availability::Supported | Availability::RequiresAuthorization { .. }) => {
            VerificationStatus::DeclaredUnverified
        }
        (None, Availability::Unsupported) => VerificationStatus::Unavailable,
        (None, Availability::Unknown) => VerificationStatus::Unknown,
        (None, _) => VerificationStatus::Unavailable,
    };
    let verified = verification == VerificationStatus::Verified;
    let next_step = suggested_action(
        operation,
        connection,
        context.selected.map(|model| model.id.as_str()),
        &effective_availability,
        verification,
        &resolution,
    );
    OperationInspection {
        operation,
        resolution,
        model_specific,
        adapter_implementation: implementation,
        effective_availability,
        verification,
        verified,
        evidence,
        stale_evidence,
        authorization_required,
        model_declared_support: model_declared_support(operation, model_for_scope),
        next_step,
    }
}

fn suggested_action(
    operation: ProviderOperation,
    connection: &ProviderConnection,
    selected_model: Option<&str>,
    effective: &Availability,
    verification: VerificationStatus,
    resolution: &OperationResolution,
) -> SuggestedAction {
    match effective {
        Availability::RequiresConfiguration { .. } => SuggestedAction::ConfigureCredential,
        Availability::RequiresAuthorization { what } => {
            if what.to_ascii_lowercase().contains("unlock") {
                SuggestedAction::UnlockWallet
            } else {
                SuggestedAction::None
            }
        }
        Availability::RequiresOptionalExtension { extension } => SuggestedAction::EnableExtension {
            plugin: extension.clone(),
        },
        Availability::TemporarilyUnavailable { reason } => {
            if reason.to_ascii_lowercase().contains("disabled") {
                SuggestedAction::EnableConnection
            } else {
                SuggestedAction::CheckConnection
            }
        }
        Availability::Unsupported => {
            if operation == ProviderOperation::ListModels
                && connection.kind == ProviderKind::OpenAiCompatible
            {
                SuggestedAction::EnterManualModel
            } else {
                SuggestedAction::Unavailable
            }
        }
        Availability::Unknown => SuggestedAction::CheckConnection,
        Availability::Supported => {
            if verification == VerificationStatus::Verified {
                SuggestedAction::None
            } else if operation_is_model_specific(operation) && selected_model.is_none() {
                SuggestedAction::SelectModel
            } else if matches!(
                operation,
                ProviderOperation::Generate
                    | ProviderOperation::Stream
                    | ProviderOperation::StreamOptions
                    | ProviderOperation::GetUsage
                    | ProviderOperation::TestInference
            ) {
                SuggestedAction::VerifyInference
            } else if resolution.supplier.is_some() {
                SuggestedAction::CheckConnection
            } else {
                SuggestedAction::None
            }
        }
    }
}

/// What a provider's last listing established, if the adapter exposes it, otherwise inferred from
/// whether the connection is configured for dynamic discovery.
pub fn listing_observation(
    connection: &ProviderConnection,
    observed: Option<ModelListingSource>,
) -> ModelListingSource {
    observed.unwrap_or_else(|| {
        if connection.kind == ProviderKind::OpenAiCompatible
            && !connection.dynamic_model_discovery()
        {
            ModelListingSource::StaticConfiguration
        } else {
            ModelListingSource::RemoteDiscovery
        }
    })
}

/// Whether an error message is best treated as transient reachability (never as unsupported).
pub fn is_reachability_failure(error: &rc_llm::LlmError) -> bool {
    use rc_llm::http::HttpErrorKind;
    matches!(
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
    ) || error
        .notice
        .as_ref()
        .is_some_and(|notice| notice.status >= 500)
}

/// Evidence helper: record a listing observation for one connection.
///
/// `model_ids_with_context` carries only model ids whose listing explicitly stated a context
/// capacity; the caller passes the value from the provider response, never an estimate.
#[allow(clippy::too_many_arguments)]
pub fn record_listing_evidence(
    path: Option<&Path>,
    connection: &ProviderConnection,
    adapter_id: &str,
    adapter_version: &str,
    definition_digest: Option<&str>,
    observed: Option<ModelListingSource>,
    listed_models: &[(String, Option<u64>)],
    source: EvidenceSource,
    now: i64,
) -> Result<(), String> {
    let Some(path) = path else {
        return Ok(());
    };
    let listing = listing_observation(connection, observed);
    let protocol_version = protocol_version_of_kind(connection.kind);
    let adapter_version = adapter_version.to_string();
    let fingerprint = evidence_fingerprint(&EvidenceContext {
        connection,
        model: None,
        adapter_id,
        adapter_version: &adapter_version,
        protocol_version: Some(protocol_version),
        definition_digest,
    });
    match listing {
        ModelListingSource::RemoteDiscovery => {
            let evidence = CapabilityEvidence::new(
                ProviderOperation::ListModels,
                &connection.id,
                adapter_id,
                &adapter_version,
                source,
                now,
                EvidenceStatus::Verified,
                format!("model listing returned {} model(s)", listed_models.len()),
                fingerprint,
            )
            .with_definition(connection.definition_id.as_deref())
            .with_protocol_version(Some(protocol_version));
            ProviderEvidenceStore::record_at(path, evidence)?;
        }
        ModelListingSource::ManualFallback | ModelListingSource::UnsupportedEndpoint => {
            let evidence = CapabilityEvidence::new(
                ProviderOperation::ListModels,
                &connection.id,
                adapter_id,
                &adapter_version,
                source,
                now,
                EvidenceStatus::NotSupported,
                if listing == ModelListingSource::ManualFallback {
                    "the endpoint declined model discovery; configured identifiers remain usable"
                } else {
                    "the endpoint declined model discovery; enter a model identifier manually"
                },
                fingerprint,
            )
            .with_definition(connection.definition_id.as_deref())
            .with_protocol_version(Some(protocol_version));
            ProviderEvidenceStore::record_at(path, evidence)?;
        }
        ModelListingSource::StaticConfiguration | ModelListingSource::Unavailable => {}
    }
    Ok(())
}

/// Content digest of the provider definition identity for a connection, matching the exact
/// value used by the inspection service. Returns `None` for manual connections or a missing
/// definition with no extension definition.
pub fn definition_digest(
    connection: &ProviderConnection,
    definition_dirs: &[PathBuf],
    plugin_root: &Path,
) -> Option<String> {
    let definitions = ProviderDefinitionCatalog::load_in(definition_dirs);
    let plugins = ProviderPluginCatalog::discover_in(plugin_root);
    definition_digest_for(connection, &definitions, &plugins)
}

/// Shared definition digest calculation over already discovered catalogs.
pub fn definition_digest_for(
    connection: &ProviderConnection,
    definitions: &ProviderDefinitionCatalog,
    plugins: &ProviderPluginCatalog,
) -> Option<String> {
    let id = connection
        .definition_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    if let Some(loaded) = definitions.find(id) {
        return std::fs::read(&loaded.path)
            .ok()
            .map(|bytes| hash_bytes(&bytes, Algorithm::Sha256));
    }
    let matching: Vec<&ProviderPluginManifest> = plugins.for_definition(id);
    if matching.is_empty() {
        return None;
    }
    let summary = matching
        .iter()
        .map(|plugin| format!("{}@{}", plugin.id, plugin.version))
        .collect::<Vec<_>>()
        .join("|");
    Some(hash_bytes(summary.as_bytes(), Algorithm::Sha256))
}

/// Evidence helper: record current reachability without touching capability evidence.
#[allow(clippy::too_many_arguments)]
pub fn record_health(
    path: Option<&Path>,
    connection: &ProviderConnection,
    adapter_id: &str,
    adapter_version: &str,
    definition_digest: Option<&str>,
    reachable: bool,
    explanation: &str,
    source: EvidenceSource,
    now: i64,
) -> Result<(), String> {
    let Some(path) = path else {
        return Ok(());
    };
    let protocol_version = protocol_version_of_kind(connection.kind);
    let fingerprint = evidence_fingerprint(&EvidenceContext {
        connection,
        model: None,
        adapter_id,
        adapter_version,
        protocol_version: Some(protocol_version),
        definition_digest,
    });
    ProviderEvidenceStore::record_health_at(
        path,
        ConnectionHealthObservation::new(
            &connection.id,
            now,
            reachable,
            explanation,
            fingerprint,
            source,
        ),
    )
}

/// Evidence helper: record one model-scoped observation.
#[allow(clippy::too_many_arguments)]
pub fn record_model_evidence(
    path: Option<&Path>,
    connection: &ProviderConnection,
    model: &ModelProfile,
    adapter_id: &str,
    adapter_version: &str,
    definition_digest: Option<&str>,
    operation: ProviderOperation,
    status: EvidenceStatus,
    source: EvidenceSource,
    explanation: impl Into<String>,
    now: i64,
) -> Result<(), String> {
    record_evidence(
        path,
        connection,
        Some(model),
        adapter_id,
        adapter_version,
        definition_digest,
        operation,
        status,
        source,
        explanation,
        now,
    )
}

/// Evidence helper: record one observation with an explicit live/fixture environment.
#[allow(clippy::too_many_arguments)]
pub fn record_evidence_in(
    path: Option<&Path>,
    connection: &ProviderConnection,
    model: Option<&ModelProfile>,
    adapter_id: &str,
    adapter_version: &str,
    definition_digest: Option<&str>,
    operation: ProviderOperation,
    status: EvidenceStatus,
    source: EvidenceSource,
    environment: EvidenceEnvironment,
    explanation: impl Into<String>,
    now: i64,
) -> Result<(), String> {
    let Some(path) = path else {
        return Ok(());
    };
    let protocol_version = protocol_version_of_kind(connection.kind);
    let fingerprint = evidence_fingerprint(&EvidenceContext {
        connection,
        model: if operation_is_model_specific(operation) {
            model
        } else {
            None
        },
        adapter_id,
        adapter_version,
        protocol_version: Some(protocol_version),
        definition_digest,
    });
    let evidence = CapabilityEvidence::new(
        operation,
        &connection.id,
        adapter_id,
        adapter_version,
        source,
        now,
        status,
        explanation,
        fingerprint,
    )
    .with_definition(connection.definition_id.as_deref())
    .with_model(if operation_is_model_specific(operation) {
        model.map(|model| model.model_id.as_str())
    } else {
        None
    })
    .with_protocol_version(Some(protocol_version))
    .with_environment(environment);
    ProviderEvidenceStore::record_at(path, evidence)
}

/// Evidence helper: record one connection-wide observation (model-specific operations pass the
/// selected model profile so the evidence is never used for another model).
#[allow(clippy::too_many_arguments)]
pub fn record_evidence(
    path: Option<&Path>,
    connection: &ProviderConnection,
    model: Option<&ModelProfile>,
    adapter_id: &str,
    adapter_version: &str,
    definition_digest: Option<&str>,
    operation: ProviderOperation,
    status: EvidenceStatus,
    source: EvidenceSource,
    explanation: impl Into<String>,
    now: i64,
) -> Result<(), String> {
    record_evidence_in(
        path,
        connection,
        model,
        adapter_id,
        adapter_version,
        definition_digest,
        operation,
        status,
        source,
        EvidenceEnvironment::Live,
        explanation,
        now,
    )
}

/// Evidence helper for stream option outcomes observed on an explicit streaming check.
#[allow(clippy::too_many_arguments)]
pub fn record_stream_options_evidence(
    path: Option<&Path>,
    connection: &ProviderConnection,
    model: &ModelProfile,
    adapter_id: &str,
    adapter_version: &str,
    definition_digest: Option<&str>,
    outcome: StreamOptionsOutcome,
    now: i64,
) -> Result<(), String> {
    match outcome {
        StreamOptionsOutcome::NotRequested => Ok(()),
        StreamOptionsOutcome::Accepted => record_model_evidence(
            path,
            connection,
            model,
            adapter_id,
            adapter_version,
            definition_digest,
            ProviderOperation::StreamOptions,
            EvidenceStatus::Verified,
            EvidenceSource::ActiveProbe,
            "the server accepted a streaming request with stream_options.include_usage",
            now,
        ),
        StreamOptionsOutcome::RejectedFallback => record_model_evidence(
            path,
            connection,
            model,
            adapter_id,
            adapter_version,
            definition_digest,
            ProviderOperation::StreamOptions,
            EvidenceStatus::NotSupported,
            EvidenceSource::ActiveProbe,
            "the server rejected stream_options; streaming was retried without it",
            now,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::provider_operations::Provenance;
    use rc_core::provider_plugin::PROVIDER_PLUGIN_MANIFEST;

    const PLUGIN_LM_STUDIO: &str = r#"
schema_version = 1

[plugin]
id = "acme.lmstudio-context"
name = "LM Studio Context Tuner"
version = "1.0.0"
kind = "declarative"

[compatibility]
api_version = 1

[defines]
id = "lm-studio"
display_name = "LM Studio"
protocol = "openai_chat"
base_url = "http://127.0.0.1:1234/v1"
requires_auth = false

[contribution]
priority = 10

[[contribution.operations]]
operation = "set_context_size"
note = "sets context through the LM Studio extension"
"#;

    fn generic(id: &str, endpoint: &str, definition: Option<&str>) -> ProviderConnection {
        ProviderConnection {
            id: id.into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: endpoint.into(),
            definition_id: definition.map(str::to_string),
            ..ProviderConnection::default()
        }
    }

    fn model(connection: &str, model_id: &str) -> ModelProfile {
        ModelProfile {
            id: format!("{connection}:{model_id}"),
            connection_id: connection.into(),
            model_id: model_id.into(),
            enabled: true,
            capabilities: [ModelCapability::Text].into_iter().collect(),
            ..ModelProfile::default()
        }
    }

    fn install_plugin(profile: &Path, folder: &str, manifest: &str) {
        let directory = profile.join("plugins").join("providers").join(folder);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(PROVIDER_PLUGIN_MANIFEST), manifest).unwrap();
    }

    fn install_definition(profile: &Path, id: &str, extra: &str) {
        let directory = profile.join("providers");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join(format!("{id}.json")),
            format!(
                r#"{{"name":"{id}","engine":"openai","display_name":"{id}","base_url":"http://127.0.0.1:1234/v1","requires_auth":false,"supports_streaming":true,"dynamic_models":true{extra}}}"#
            ),
        )
        .unwrap();
    }

    fn inspect<'a>(
        service: &ProviderInspectionService<'a>,
        id: &str,
        model: Option<&str>,
        credential: CredentialAvailability,
    ) -> ConnectionInspection {
        service.inspect_connection(id, model, credential).unwrap()
    }

    fn op(report: &ConnectionInspection, operation: ProviderOperation) -> &OperationInspection {
        report
            .operations
            .iter()
            .find(|row| row.operation == operation)
            .unwrap()
    }

    #[test]
    fn manual_connections_get_no_definition_targeted_extensions() {
        let profile = tempfile::tempdir().unwrap();
        let plugin_root = profile.path().join("plugins");
        let plugins = Plugins::default();
        let definitions = vec![profile.path().join("providers")];
        install_plugin(profile.path(), "lmstudio", PLUGIN_LM_STUDIO);
        let catalogue = ModelCatalog {
            connections: vec![generic("manual-generic", "http://127.0.0.1:4321/v1", None)],
            ..ModelCatalog::default()
        };
        let service = ProviderInspectionService::new(
            &catalogue,
            &plugins,
            &plugin_root,
            &definitions,
            "0.1.0",
            None,
            100,
        );
        let report = inspect(
            &service,
            "manual-generic",
            None,
            CredentialAvailability::NotRequired,
        );
        assert!(report.extensions.is_empty());
        assert_eq!(report.definition.state, DefinitionState::NotDeclared);
        let context = op(&report, ProviderOperation::SetContextSize);
        assert_eq!(context.resolution.availability, Availability::Unsupported);
        assert_eq!(
            context
                .resolution
                .supplier
                .as_ref()
                .map(|s| s.source_id.as_str()),
            None
        );
        // Ordinary inference still comes from the built-in adapter.
        assert!(
            op(&report, ProviderOperation::Generate)
                .resolution
                .is_supported()
        );
    }

    #[test]
    fn definition_and_protocol_identity_scope_extensions_to_one_provider() {
        let profile = tempfile::tempdir().unwrap();
        let plugin_root = profile.path().join("plugins");
        let plugins = Plugins::default();
        let definitions = vec![profile.path().join("providers")];
        install_definition(profile.path(), "lm-studio", "");
        install_definition(profile.path(), "jan", "");
        install_plugin(profile.path(), "lmstudio", PLUGIN_LM_STUDIO);
        let catalogue = ModelCatalog {
            connections: vec![
                generic("lm-1", "http://127.0.0.1:1234/v1", Some("lm-studio")),
                generic("jan-1", "http://127.0.0.1:1337/v1", Some("jan")),
                generic("manual", "http://127.0.0.1:5555/v1", None),
            ],
            ..ModelCatalog::default()
        };
        let service = ProviderInspectionService::new(
            &catalogue,
            &plugins,
            &plugin_root,
            &definitions,
            "0.1.0",
            None,
            100,
        );
        let lm = inspect(&service, "lm-1", None, CredentialAvailability::NotRequired);
        assert_eq!(lm.definition_id.as_deref(), Some("lm-studio"));
        assert_eq!(lm.extensions.len(), 1);
        assert_eq!(lm.extensions[0].state, ExtensionState::Active);
        let lm_context = op(&lm, ProviderOperation::SetContextSize);
        assert!(lm_context.resolution.is_supported());
        assert_eq!(lm_context.resolution.provenance, Provenance::PluginReported);
        assert_eq!(
            lm_context.verification,
            VerificationStatus::DeclaredUnverified
        );
        assert!(!lm_context.verified);

        let jan = inspect(&service, "jan-1", None, CredentialAvailability::NotRequired);
        assert_eq!(jan.definition_id.as_deref(), Some("jan"));
        assert!(jan.extensions.is_empty());
        assert_eq!(
            op(&jan, ProviderOperation::SetContextSize)
                .resolution
                .availability,
            Availability::Unsupported
        );

        // A protocol mismatch cannot attach an extension even if a definition id collides.
        let mut wrong = catalogue.clone();
        wrong.connections.push(ProviderConnection {
            id: "ollama-with-lm-id".into(),
            kind: ProviderKind::Ollama,
            base_url: "http://127.0.0.1:11434".into(),
            definition_id: Some("lm-studio".into()),
            ..ProviderConnection::default()
        });
        let wrong_service = ProviderInspectionService::new(
            &wrong,
            &plugins,
            &plugin_root,
            &definitions,
            "0.1.0",
            None,
            100,
        );
        let ollama = inspect(
            &wrong_service,
            "ollama-with-lm-id",
            None,
            CredentialAvailability::NotRequired,
        );
        assert!(matches!(
            ollama.extensions[0].state,
            ExtensionState::Incompatible { .. }
        ));
    }

    #[test]
    fn adapter_declarations_are_not_provider_reported_and_remain_unverified() {
        let profile = tempfile::tempdir().unwrap();
        let plugin_root = profile.path().join("plugins");
        let plugins = Plugins::default();
        let catalogue = ModelCatalog {
            connections: vec![generic("generic", "http://127.0.0.1:4321/v1", None)],
            models: vec![model("generic", "small")],
            ..ModelCatalog::default()
        };
        let dirs = vec![profile.path().join("providers")];
        let service = ProviderInspectionService::new(
            &catalogue,
            &plugins,
            &plugin_root,
            &dirs,
            "0.1.0",
            None,
            100,
        );
        let report = inspect(
            &service,
            "generic",
            Some("generic:small"),
            CredentialAvailability::NotRequired,
        );
        let stream = op(&report, ProviderOperation::Stream);
        assert_eq!(stream.resolution.provenance, Provenance::AdapterDeclared);
        assert_eq!(
            stream.adapter_implementation,
            AdapterImplementation::Implemented
        );
        assert_eq!(stream.verification, VerificationStatus::DeclaredUnverified);
        assert!(!stream.verified);
        let tools = op(&report, ProviderOperation::ToolCalling);
        assert_eq!(
            tools.adapter_implementation,
            AdapterImplementation::NotImplemented
        );
        assert!(!tools.resolution.is_supported());
        assert_eq!(tools.verification, VerificationStatus::Unavailable);
        // A model-specific operation with no selected model asks for a model rather than
        // claiming evidence about another model.
        let without_model = inspect(
            &service,
            "generic",
            None,
            CredentialAvailability::NotRequired,
        );
        assert_eq!(
            op(&without_model, ProviderOperation::Generate).next_step,
            SuggestedAction::SelectModel
        );
    }

    #[test]
    fn evidence_is_fresh_until_configuration_changes_and_other_connections_are_untouched() {
        let profile = tempfile::tempdir().unwrap();
        let plugin_root = profile.path().join("plugins");
        let plugins = Plugins::default();
        let dirs = vec![profile.path().join("providers")];
        let evidence_path = profile.path().join("provider-evidence.json");
        let first_model = model("first", "small");
        let second_model = model("second", "small");
        let mut catalogue = ModelCatalog {
            connections: vec![
                generic("first", "http://127.0.0.1:1111/v1", None),
                generic("second", "http://127.0.0.1:2222/v1", None),
            ],
            models: vec![first_model.clone(), second_model.clone()],
            ..ModelCatalog::default()
        };
        for (connection_id, profile) in [("first", &first_model), ("second", &second_model)] {
            let connection = catalogue
                .connections
                .iter()
                .find(|c| c.id == connection_id)
                .unwrap();
            record_model_evidence(
                Some(&evidence_path),
                connection,
                profile,
                "builtin:openai-compatible",
                "builtin",
                None,
                ProviderOperation::Stream,
                EvidenceStatus::Verified,
                EvidenceSource::OrdinaryOperation,
                "validated streamed response",
                200,
            )
            .unwrap();
        }
        let service = ProviderInspectionService::new(
            &catalogue,
            &plugins,
            &plugin_root,
            &dirs,
            "0.1.0",
            Some(&evidence_path),
            300,
        );
        let first = inspect(
            &service,
            "first",
            Some("first:small"),
            CredentialAvailability::NotRequired,
        );
        assert_eq!(
            op(&first, ProviderOperation::Stream).verification,
            VerificationStatus::Verified
        );
        assert!(op(&first, ProviderOperation::Stream).evidence.is_some());

        // Changing only the first connection's endpoint invalidates only its evidence.
        catalogue.connections[0].base_url = "https://api.example.test/v1".into();
        let changed = ProviderInspectionService::new(
            &catalogue,
            &plugins,
            &plugin_root,
            &dirs,
            "0.1.0",
            Some(&evidence_path),
            400,
        );
        let first_stale = inspect(
            &changed,
            "first",
            Some("first:small"),
            CredentialAvailability::NotRequired,
        );
        let stream = op(&first_stale, ProviderOperation::Stream);
        assert_eq!(stream.verification, VerificationStatus::DeclaredUnverified);
        assert!(stream.evidence.is_none());
        assert!(stream.stale_evidence.is_some());
        assert!(
            stream
                .stale_evidence
                .as_ref()
                .unwrap()
                .stale_reason
                .as_deref()
                .unwrap()
                .contains("configuration")
        );

        let second = inspect(
            &changed,
            "second",
            Some("second:small"),
            CredentialAvailability::NotRequired,
        );
        assert_eq!(
            op(&second, ProviderOperation::Stream).verification,
            VerificationStatus::Verified
        );
    }

    #[test]
    fn temporarily_unreachable_keeps_historical_verification_but_shows_current_unavailability() {
        let profile = tempfile::tempdir().unwrap();
        let plugin_root = profile.path().join("plugins");
        let plugins = Plugins::default();
        let dirs = vec![profile.path().join("providers")];
        let evidence_path = profile.path().join("provider-evidence.json");
        let catalogue = ModelCatalog {
            connections: vec![generic("generic", "http://127.0.0.1:1111/v1", None)],
            models: vec![model("generic", "small")],
            ..ModelCatalog::default()
        };
        let connection = catalogue.connections[0].clone();
        record_model_evidence(
            Some(&evidence_path),
            &connection,
            &catalogue.models[0],
            "builtin:openai-compatible",
            "builtin",
            None,
            ProviderOperation::Generate,
            EvidenceStatus::Verified,
            EvidenceSource::OrdinaryOperation,
            "ordinary chat succeeded",
            200,
        )
        .unwrap();
        record_health(
            Some(&evidence_path),
            &connection,
            "builtin:openai-compatible",
            "builtin",
            None,
            false,
            "the last request could not reach the provider (connection, timeout or proxy failure)",
            EvidenceSource::ActiveProbe,
            300,
        )
        .unwrap();
        let service = ProviderInspectionService::new(
            &catalogue,
            &plugins,
            &plugin_root,
            &dirs,
            "0.1.0",
            Some(&evidence_path),
            400,
        );
        let report = inspect(
            &service,
            "generic",
            Some("generic:small"),
            CredentialAvailability::NotRequired,
        );
        assert!(
            report
                .health
                .as_ref()
                .is_some_and(|h| h.fresh && !h.reachable)
        );
        let generate = op(&report, ProviderOperation::Generate);
        assert_eq!(generate.verification, VerificationStatus::Verified);
        assert!(generate.verified, "historical evidence is not erased");
        assert!(matches!(
            generate.effective_availability,
            Availability::TemporarilyUnavailable { .. }
        ));
        assert_eq!(generate.next_step, SuggestedAction::CheckConnection);
    }

    #[test]
    fn missing_credential_is_configuration_not_unsupported() {
        let profile = tempfile::tempdir().unwrap();
        let plugin_root = profile.path().join("plugins");
        let plugins = Plugins::default();
        let dirs = vec![profile.path().join("providers")];
        let mut connection = generic("generic", "https://api.example.test/v1", None);
        connection.requires_auth = Some(true);
        let catalogue = ModelCatalog {
            connections: vec![connection],
            ..ModelCatalog::default()
        };
        let service = ProviderInspectionService::new(
            &catalogue,
            &plugins,
            &plugin_root,
            &dirs,
            "0.1.0",
            None,
            100,
        );
        let report = inspect(&service, "generic", None, CredentialAvailability::Missing);
        let generate = op(&report, ProviderOperation::Generate);
        assert!(generate.resolution.is_supported());
        assert_eq!(
            generate.adapter_implementation,
            AdapterImplementation::Implemented
        );
        assert!(matches!(
            generate.effective_availability,
            Availability::RequiresConfiguration { .. }
        ));
        assert_ne!(generate.verification, VerificationStatus::Unavailable);
        assert_eq!(generate.next_step, SuggestedAction::ConfigureCredential);
    }
}
