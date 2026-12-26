//! Universal provider operation catalogue, availability, provenance and capability sources
//! (PROV.2–PROV.3, owner direction 2026-12-26).
//!
//! RCommander defines **what** can be done; provider adapters and optional capability modules
//! supply **how** it is done for one connection instance. This module is deliberately headless
//! and dependency-free beyond `serde`: it is the single contract used by views, diagnostics,
//! the Setup Guide and tests.
//!
//! Three rules are enforced here rather than only documented:
//!
//! 1. **Declaration is not verified availability.** A source declares what it supports; only the
//!    host sets `verified = true` after an actual probe. A plugin manifest can never self-verify.
//! 2. **No implicit takeover.** Built-in provider behaviour wins over newly installed extension
//!    contributions unless the owner records an explicit preference for that operation.
//! 3. **The host owns authority.** Extensions may report prices/balances as
//!    [`Provenance::PluginReported`] facts; they cannot declare locally measured or administrator
//!    provenance, and they never authorize spending or change accounting records here.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Version of the operation catalogue. A plugin declaring another API version is incompatible.
pub const CATALOGUE_VERSION: u32 = 1;

/// High-level grouping used by capability inspection views.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationCategory {
    Discovery,
    Inference,
    Configuration,
    Lifecycle,
    ModelManagement,
    Diagnostics,
    Accounting,
    Tools,
}

/// Every operation RCommander knows how to ask for. Providers implement a subset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderOperation {
    // Discovery and information
    ListModels,
    GetModelInfo,
    GetModelCapabilities,
    GetModelFamily,
    GetQuantization,
    GetContextLimit,
    GetActiveContext,
    GetSupportedParameters,
    GetProviderVersion,
    GetEngineVersion,
    // Inference
    Generate,
    Stream,
    StreamOptions,
    Cancel,
    CountTokens,
    GetUsage,
    GetGenerationStatistics,
    ToolCalling,
    ReasoningControls,
    StructuredOutput,
    // Configuration
    SetContextSize,
    SetGenerationParameters,
    SetReasoningLevel,
    SetCpuThreads,
    SetGpuOffload,
    SetIdleUnload,
    SetMemoryPolicy,
    // Lifecycle
    DetectRuntime,
    InstallRuntime,
    StartRuntime,
    StopRuntime,
    RestartRuntime,
    LoadModel,
    UnloadModel,
    // Model management
    DiscoverLocalModels,
    DownloadModel,
    ImportModel,
    ExportModel,
    VerifyModel,
    UpdateModel,
    RemoveModel,
    // Diagnostics
    Diagnose,
    TestConnection,
    TestInference,
    ProbeHardware,
    GetMemoryUsage,
    RunBenchmark,
    ProposeRepair,
    ApplyApprovedRepair,
    // Accounting
    GetBalance,
    GetPricing,
    GetRateLimits,
    GetQuota,
    GetQuotaResetTime,
    GetSubscriptionInformation,
}

/// Every catalogue operation, in stable order.
pub const ALL_OPERATIONS: &[ProviderOperation] = &[
    ProviderOperation::ListModels,
    ProviderOperation::GetModelInfo,
    ProviderOperation::GetModelCapabilities,
    ProviderOperation::GetModelFamily,
    ProviderOperation::GetQuantization,
    ProviderOperation::GetContextLimit,
    ProviderOperation::GetActiveContext,
    ProviderOperation::GetSupportedParameters,
    ProviderOperation::GetProviderVersion,
    ProviderOperation::GetEngineVersion,
    ProviderOperation::Generate,
    ProviderOperation::Stream,
    ProviderOperation::StreamOptions,
    ProviderOperation::Cancel,
    ProviderOperation::CountTokens,
    ProviderOperation::GetUsage,
    ProviderOperation::GetGenerationStatistics,
    ProviderOperation::ToolCalling,
    ProviderOperation::ReasoningControls,
    ProviderOperation::StructuredOutput,
    ProviderOperation::SetContextSize,
    ProviderOperation::SetGenerationParameters,
    ProviderOperation::SetReasoningLevel,
    ProviderOperation::SetCpuThreads,
    ProviderOperation::SetGpuOffload,
    ProviderOperation::SetIdleUnload,
    ProviderOperation::SetMemoryPolicy,
    ProviderOperation::DetectRuntime,
    ProviderOperation::InstallRuntime,
    ProviderOperation::StartRuntime,
    ProviderOperation::StopRuntime,
    ProviderOperation::RestartRuntime,
    ProviderOperation::LoadModel,
    ProviderOperation::UnloadModel,
    ProviderOperation::DiscoverLocalModels,
    ProviderOperation::DownloadModel,
    ProviderOperation::ImportModel,
    ProviderOperation::ExportModel,
    ProviderOperation::VerifyModel,
    ProviderOperation::UpdateModel,
    ProviderOperation::RemoveModel,
    ProviderOperation::Diagnose,
    ProviderOperation::TestConnection,
    ProviderOperation::TestInference,
    ProviderOperation::ProbeHardware,
    ProviderOperation::GetMemoryUsage,
    ProviderOperation::RunBenchmark,
    ProviderOperation::ProposeRepair,
    ProviderOperation::ApplyApprovedRepair,
    ProviderOperation::GetBalance,
    ProviderOperation::GetPricing,
    ProviderOperation::GetRateLimits,
    ProviderOperation::GetQuota,
    ProviderOperation::GetQuotaResetTime,
    ProviderOperation::GetSubscriptionInformation,
];

impl ProviderOperation {
    /// Stable `snake_case` identifier used by manifests, JSON and diagnostics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ListModels => "list_models",
            Self::GetModelInfo => "get_model_info",
            Self::GetModelCapabilities => "get_model_capabilities",
            Self::GetModelFamily => "get_model_family",
            Self::GetQuantization => "get_quantization",
            Self::GetContextLimit => "get_context_limit",
            Self::GetActiveContext => "get_active_context",
            Self::GetSupportedParameters => "get_supported_parameters",
            Self::GetProviderVersion => "get_provider_version",
            Self::GetEngineVersion => "get_engine_version",
            Self::Generate => "generate",
            Self::Stream => "stream",
            Self::StreamOptions => "stream_options",
            Self::Cancel => "cancel",
            Self::CountTokens => "count_tokens",
            Self::GetUsage => "get_usage",
            Self::GetGenerationStatistics => "get_generation_statistics",
            Self::ToolCalling => "tool_calling",
            Self::ReasoningControls => "reasoning_controls",
            Self::StructuredOutput => "structured_output",
            Self::SetContextSize => "set_context_size",
            Self::SetGenerationParameters => "set_generation_parameters",
            Self::SetReasoningLevel => "set_reasoning_level",
            Self::SetCpuThreads => "set_cpu_threads",
            Self::SetGpuOffload => "set_gpu_offload",
            Self::SetIdleUnload => "set_idle_unload",
            Self::SetMemoryPolicy => "set_memory_policy",
            Self::DetectRuntime => "detect_runtime",
            Self::InstallRuntime => "install_runtime",
            Self::StartRuntime => "start_runtime",
            Self::StopRuntime => "stop_runtime",
            Self::RestartRuntime => "restart_runtime",
            Self::LoadModel => "load_model",
            Self::UnloadModel => "unload_model",
            Self::DiscoverLocalModels => "discover_local_models",
            Self::DownloadModel => "download_model",
            Self::ImportModel => "import_model",
            Self::ExportModel => "export_model",
            Self::VerifyModel => "verify_model",
            Self::UpdateModel => "update_model",
            Self::RemoveModel => "remove_model",
            Self::Diagnose => "diagnose",
            Self::TestConnection => "test_connection",
            Self::TestInference => "test_inference",
            Self::ProbeHardware => "probe_hardware",
            Self::GetMemoryUsage => "get_memory_usage",
            Self::RunBenchmark => "run_benchmark",
            Self::ProposeRepair => "propose_repair",
            Self::ApplyApprovedRepair => "apply_approved_repair",
            Self::GetBalance => "get_balance",
            Self::GetPricing => "get_pricing",
            Self::GetRateLimits => "get_rate_limits",
            Self::GetQuota => "get_quota",
            Self::GetQuotaResetTime => "get_quota_reset_time",
            Self::GetSubscriptionInformation => "get_subscription_information",
        }
    }

    /// Parse a manifest/diagnostic identifier.
    ///
    /// Accepts the canonical `snake_case` spelling and the CamelCase identifier used in code.
    pub fn parse(text: &str) -> Option<Self> {
        let normalize = |value: &str| -> String {
            value
                .chars()
                .filter(|character| character.is_ascii_alphanumeric())
                .map(|character| character.to_ascii_lowercase())
                .collect()
        };
        let wanted = normalize(text.trim());
        ALL_OPERATIONS
            .iter()
            .copied()
            .find(|operation| normalize(operation.as_str()) == wanted)
    }

    /// The area this operation belongs to.
    pub fn category(self) -> OperationCategory {
        match self {
            Self::ListModels
            | Self::GetModelInfo
            | Self::GetModelCapabilities
            | Self::GetModelFamily
            | Self::GetQuantization
            | Self::GetContextLimit
            | Self::GetActiveContext
            | Self::GetSupportedParameters
            | Self::GetProviderVersion
            | Self::GetEngineVersion => OperationCategory::Discovery,
            Self::Generate
            | Self::Stream
            | Self::StreamOptions
            | Self::Cancel
            | Self::CountTokens
            | Self::GetUsage
            | Self::GetGenerationStatistics => OperationCategory::Inference,
            Self::ToolCalling | Self::StructuredOutput => OperationCategory::Tools,
            Self::SetContextSize
            | Self::SetGenerationParameters
            | Self::ReasoningControls
            | Self::SetReasoningLevel
            | Self::SetCpuThreads
            | Self::SetGpuOffload
            | Self::SetIdleUnload
            | Self::SetMemoryPolicy => OperationCategory::Configuration,
            Self::DetectRuntime
            | Self::InstallRuntime
            | Self::StartRuntime
            | Self::StopRuntime
            | Self::RestartRuntime
            | Self::LoadModel
            | Self::UnloadModel => OperationCategory::Lifecycle,
            Self::DiscoverLocalModels
            | Self::DownloadModel
            | Self::ImportModel
            | Self::ExportModel
            | Self::VerifyModel
            | Self::UpdateModel
            | Self::RemoveModel => OperationCategory::ModelManagement,
            Self::Diagnose
            | Self::TestConnection
            | Self::TestInference
            | Self::ProbeHardware
            | Self::GetMemoryUsage
            | Self::RunBenchmark
            | Self::ProposeRepair
            | Self::ApplyApprovedRepair => OperationCategory::Diagnostics,
            Self::GetBalance
            | Self::GetPricing
            | Self::GetRateLimits
            | Self::GetQuota
            | Self::GetQuotaResetTime
            | Self::GetSubscriptionInformation => OperationCategory::Accounting,
        }
    }
}

/// What a source can currently do for one operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    /// Declared implemented by the supplying adapter; verification is tracked separately.
    Supported,
    /// The provider/protocol does not offer this operation.
    Unsupported,
    /// No evidence either way yet.
    Unknown,
    /// Known operation, currently unusable for a stated reason (offline, engine stopped...).
    TemporarilyUnavailable { reason: String },
    /// The owner must configure something first (path, endpoint, model directory...).
    RequiresConfiguration { what: String },
    /// An optional capability module would supply this operation.
    RequiresOptionalExtension { extension: String },
    /// The owner must explicitly authorize the operation before it runs.
    RequiresAuthorization { what: String },
}

impl Availability {
    /// Stable machine-readable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Unsupported => "unsupported",
            Self::Unknown => "unknown",
            Self::TemporarilyUnavailable { .. } => "temporarily_unavailable",
            Self::RequiresConfiguration { .. } => "requires_configuration",
            Self::RequiresOptionalExtension { .. } => "requires_optional_extension",
            Self::RequiresAuthorization { .. } => "requires_authorization",
        }
    }

    /// Human-readable detail, when the state carries one.
    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::TemporarilyUnavailable { reason } => Some(reason),
            Self::RequiresConfiguration { what } => Some(what),
            Self::RequiresOptionalExtension { extension } => Some(extension),
            Self::RequiresAuthorization { what } => Some(what),
            Self::Supported | Self::Unsupported | Self::Unknown => None,
        }
    }

    /// True only for a declared supported operation. Callers must still check `verified` when a
    /// probe result is required.
    pub fn is_declared_supported(&self) -> bool {
        matches!(self, Self::Supported)
    }
}

/// Where a fact came from. Never present an estimate as a measurement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// The provider or engine itself reported the value.
    ProviderReported,
    /// A compiled-in RCommander adapter declares that it implements the operation.
    AdapterDeclared,
    /// RCommander measured the value locally.
    LocallyMeasured,
    /// An optional capability module/plugin reported the value.
    PluginReported,
    /// An administrator configured the value.
    AdministratorConfigured,
    /// The owner configured the value.
    UserConfigured,
    /// Estimated from indirect evidence.
    Estimated,
    /// No evidence.
    Unknown,
}

impl Provenance {
    pub fn code(self) -> &'static str {
        match self {
            Self::ProviderReported => "provider_reported",
            Self::AdapterDeclared => "adapter_declared",
            Self::LocallyMeasured => "locally_measured",
            Self::PluginReported => "plugin_reported",
            Self::AdministratorConfigured => "administrator_configured",
            Self::UserConfigured => "user_configured",
            Self::Estimated => "estimated",
            Self::Unknown => "unknown",
        }
    }
}

/// One declared operation of one source. `verified` is only set by the host after a real probe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationSupport {
    pub operation: ProviderOperation,
    pub availability: Availability,
    /// Declaration vs verified availability: manifests declare, the host verifies.
    pub verified: bool,
    pub provenance: Provenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl OperationSupport {
    /// A declaration from a source.
    pub fn declared(
        operation: ProviderOperation,
        availability: Availability,
        provenance: Provenance,
    ) -> Self {
        Self {
            operation,
            availability,
            verified: false,
            provenance,
            note: None,
        }
    }

    pub fn supported(operation: ProviderOperation, provenance: Provenance) -> Self {
        Self::declared(operation, Availability::Supported, provenance)
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// Mark the declaration as verified by a host probe (never call for manifest input).
    pub fn mark_verified(mut self) -> Self {
        self.verified = true;
        self
    }
}

/// What kind of component provides a capability source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// Compiled-in adapter shipped with RCommander (Ollama, Strata, ...).
    BuiltinAdapter,
    /// Data-only provider definition / contribution; no host rebuild.
    DeclarativePlugin,
    /// Separate worker process speaking the versioned provider protocol.
    ProcessPlugin,
}

impl SourceKind {
    pub fn is_plugin(self) -> bool {
        !matches!(self, Self::BuiltinAdapter)
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::BuiltinAdapter => "builtin_adapter",
            Self::DeclarativePlugin => "declarative_plugin",
            Self::ProcessPlugin => "process_plugin",
        }
    }
}

/// One source of provider operations (a built-in adapter or an optional capability module).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitySource {
    /// Stable namespaced id, e.g. `builtin:ollama` or `plugin:acme.lmx-tuner@1.0.0`.
    pub id: String,
    pub kind: SourceKind,
    pub version: String,
    /// Deterministic ordering among contributions: lower wins only within the extension tier.
    pub priority: u8,
    /// Catalogue/API version the source was written against.
    pub application_api_version: u32,
    pub operations: Vec<OperationSupport>,
}

/// Whether a registered source may currently supply operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceState {
    Active,
    Disabled,
    Incompatible(String),
}

/// Why a source could not be registered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistrationError {
    EmptyId,
    InvalidPluginSourceId(String),
    DuplicateSource(String),
    IncompatibleApiVersion {
        found: u32,
        expected: u32,
    },
    DuplicateOperation(ProviderOperation),
    PluginCannotSelfVerify(ProviderOperation),
    PluginCannotClaimProvenance {
        operation: ProviderOperation,
        provenance: Provenance,
    },
    UnknownSource(String),
    UnsupportedBySource {
        source: String,
        operation: ProviderOperation,
    },
}

impl std::fmt::Display for RegistrationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyId => write!(formatter, "capability source id is empty"),
            Self::InvalidPluginSourceId(id) => write!(
                formatter,
                "plugin source id `{id}` must use the `plugin:<name>@<version>` form"
            ),
            Self::DuplicateSource(id) => {
                write!(formatter, "capability source `{id}` already registered")
            }
            Self::IncompatibleApiVersion { found, expected } => write!(
                formatter,
                "capability source targets API version {found}, this host provides {expected}"
            ),
            Self::DuplicateOperation(operation) => write!(
                formatter,
                "operation `{}` is declared more than once by one source",
                operation.as_str()
            ),
            Self::PluginCannotSelfVerify(operation) => write!(
                formatter,
                "plugin cannot mark `{}` as verified; the host verifies availability",
                operation.as_str()
            ),
            Self::PluginCannotClaimProvenance {
                operation,
                provenance,
            } => write!(
                formatter,
                "plugin cannot claim `{}` provenance for `{}`",
                provenance.code(),
                operation.as_str()
            ),
            Self::UnknownSource(id) => write!(formatter, "unknown capability source `{id}`"),
            Self::UnsupportedBySource { source, operation } => write!(
                formatter,
                "source `{source}` does not supply `{}`",
                operation.as_str()
            ),
        }
    }
}

impl std::error::Error for RegistrationError {}

/// Identity of a component, shown to the owner in capability inspection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupplierInfo {
    pub source_id: String,
    pub kind: SourceKind,
    pub version: String,
    pub priority: u8,
    pub state: SupplierStateInfo,
}

/// Serializable summary of a source's state for inspection views.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupplierStateInfo {
    Active,
    Disabled,
    Incompatible(String),
}

impl From<&SourceState> for SupplierStateInfo {
    fn from(state: &SourceState) -> Self {
        match state {
            SourceState::Active => Self::Active,
            SourceState::Disabled => Self::Disabled,
            SourceState::Incompatible(reason) => Self::Incompatible(reason.clone()),
        }
    }
}

/// Why resolution picked the supplier it did (or none).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionReason {
    OwnerPreference,
    BuiltinDefault,
    ExtensionContribution,
    NoSupplier,
}

/// The answer to "who does this operation for this connection, and can it?".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationResolution {
    pub operation: ProviderOperation,
    pub availability: Availability,
    pub provenance: Provenance,
    pub verified: bool,
    pub supplier: Option<SupplierInfo>,
    pub reason: ResolutionReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl OperationResolution {
    /// True only when the operation is declared supported by an active supplier.
    pub fn is_supported(&self) -> bool {
        self.availability.is_declared_supported() && self.supplier.is_some()
    }
}

/// Host authorization decision for an operation that requires explicit approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorizationDecision {
    NotRequested,
    Approved,
    Denied,
}

/// Why an authorized operation did not proceed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OperationError {
    Unavailable {
        code: &'static str,
        detail: Option<String>,
    },
    RequiresAuthorization(String),
    Denied,
}

impl std::fmt::Display for OperationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable { code, detail } => match detail {
                Some(detail) => write!(formatter, "operation unavailable ({code}): {detail}"),
                None => write!(formatter, "operation unavailable ({code})"),
            },
            Self::RequiresAuthorization(what) => {
                write!(formatter, "owner authorization required: {what}")
            }
            Self::Denied => write!(formatter, "operation denied by the owner"),
        }
    }
}

impl std::error::Error for OperationError {}

/// Resolves operations for **one provider connection instance**.
#[derive(Clone, Debug, Default)]
pub struct CapabilityRegistry {
    connection_id: String,
    /// Provider definition identity, when the connection came from or names one. A manually
    /// configured connection has no definition identity; its built-in adapter identity is not a
    /// substitute for one, so definition-targeted extensions never apply by accident.
    definition_id: Option<String>,
    sources: Vec<RegisteredSource>,
    preferences: BTreeMap<ProviderOperation, String>,
}

#[derive(Clone, Debug)]
struct RegisteredSource {
    source: CapabilitySource,
    state: SourceState,
}

impl CapabilityRegistry {
    /// An empty registry bound to one connection instance and its provider definition id.
    pub fn new(connection_id: impl Into<String>, definition_id: impl Into<String>) -> Self {
        Self {
            connection_id: connection_id.into(),
            definition_id: Some(definition_id.into()),
            sources: Vec::new(),
            preferences: BTreeMap::new(),
        }
    }

    /// Build a registry bound to one real connection: its connection id is the instance identity
    /// and only an explicit `definition_id` becomes the definition identity. A generic adapter is
    /// never treated as a provider definition.
    pub fn for_connection(connection: &crate::providers::ProviderConnection) -> Self {
        let definition = connection
            .definition_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        Self {
            connection_id: connection.id.clone(),
            definition_id: definition,
            sources: Vec::new(),
            preferences: BTreeMap::new(),
        }
    }

    pub fn connection_id(&self) -> &str {
        &self.connection_id
    }

    /// Provider definition identity when the connection has one.
    pub fn definition_identity(&self) -> Option<&str> {
        self.definition_id.as_deref()
    }

    /// Display/compatibility accessor; returns an empty string for a manually configured
    /// connection with no provider definition identity.
    pub fn definition_id(&self) -> &str {
        self.definition_id.as_deref().unwrap_or("")
    }

    /// Register a built-in adapter source (always active).
    pub fn add_builtin(&mut self, source: CapabilitySource) -> Result<(), RegistrationError> {
        if source.kind != SourceKind::BuiltinAdapter {
            return self.add_source(source, SourceState::Active);
        }
        self.add_source(source, SourceState::Active)
    }

    /// Register a source with an explicit state (active, disabled, incompatible).
    ///
    /// Registration is validated regardless of state so an incompatible plugin is reported
    /// exactly, never silently dropped. A plugin claim that only the host may make (self-
    /// verification, locally measured provenance) is rejected outright.
    pub fn add_source(
        &mut self,
        source: CapabilitySource,
        state: SourceState,
    ) -> Result<(), RegistrationError> {
        if source.id.trim().is_empty() {
            return Err(RegistrationError::EmptyId);
        }
        if source.kind.is_plugin()
            && !(source.id.starts_with("plugin:")
                && source.id.contains('@')
                && source.id.len() > "plugin:@".len())
        {
            return Err(RegistrationError::InvalidPluginSourceId(source.id));
        }
        if source.application_api_version != CATALOGUE_VERSION {
            return Err(RegistrationError::IncompatibleApiVersion {
                found: source.application_api_version,
                expected: CATALOGUE_VERSION,
            });
        }
        if self
            .sources
            .iter()
            .any(|registered| registered.source.id == source.id)
        {
            return Err(RegistrationError::DuplicateSource(source.id));
        }
        let mut seen = std::collections::BTreeSet::new();
        for entry in &source.operations {
            if !seen.insert(entry.operation) {
                return Err(RegistrationError::DuplicateOperation(entry.operation));
            }
            if source.kind.is_plugin() {
                if entry.verified {
                    return Err(RegistrationError::PluginCannotSelfVerify(entry.operation));
                }
                if !matches!(
                    entry.provenance,
                    Provenance::PluginReported | Provenance::Unknown
                ) {
                    return Err(RegistrationError::PluginCannotClaimProvenance {
                        operation: entry.operation,
                        provenance: entry.provenance,
                    });
                }
            }
        }
        self.sources.push(RegisteredSource { source, state });
        Ok(())
    }

    /// Record the owner's explicit choice of supplier for one operation.
    ///
    /// The source must already be registered and declare the operation; this is the only way an
    /// extension can replace an operation a built-in adapter already provides.
    pub fn set_preference(
        &mut self,
        operation: ProviderOperation,
        source_id: &str,
    ) -> Result<(), RegistrationError> {
        let Some(registered) = self
            .sources
            .iter()
            .find(|registered| registered.source.id == source_id)
        else {
            return Err(RegistrationError::UnknownSource(source_id.to_string()));
        };
        if !registered
            .source
            .operations
            .iter()
            .any(|entry| entry.operation == operation)
        {
            return Err(RegistrationError::UnsupportedBySource {
                source: source_id.to_string(),
                operation,
            });
        }
        self.preferences.insert(operation, source_id.to_string());
        Ok(())
    }

    /// Remove an owner preference, returning whether one was recorded.
    pub fn clear_preference(&mut self, operation: ProviderOperation) -> bool {
        self.preferences.remove(&operation).is_some()
    }

    /// Every component that declares this operation, active or not, in deterministic order.
    pub fn suppliers(&self, operation: ProviderOperation) -> Vec<SupplierInfo> {
        let mut out: Vec<SupplierInfo> = self
            .sources
            .iter()
            .filter(|registered| {
                registered
                    .source
                    .operations
                    .iter()
                    .any(|entry| entry.operation == operation)
            })
            .map(|registered| SupplierInfo {
                source_id: registered.source.id.clone(),
                kind: registered.source.kind,
                version: registered.source.version.clone(),
                priority: registered.source.priority,
                state: (&registered.state).into(),
            })
            .collect();
        out.sort_by(|left, right| {
            source_sort_key(left)
                .cmp(&source_sort_key(right))
                .then_with(|| left.source_id.cmp(&right.source_id))
                .then_with(|| right.version.cmp(&left.version))
        });
        out
    }

    /// Resolve who supplies `operation` for this connection instance.
    ///
    /// Order: owner preference (active, non-unsupported), then built-in adapter, then active
    /// extension contributions ordered by `(priority, source id, version descending)`. Disabled
    /// and incompatible contributions never win; they are reported as
    /// `RequiresOptionalExtension` / `TemporarilyUnavailable` instead.
    pub fn resolve(&self, operation: ProviderOperation) -> OperationResolution {
        // 1. Owner preference.
        if let Some(source_id) = self.preferences.get(&operation)
            && let Some(registered) = self.sources.iter().find(|registered| {
                registered.source.id == *source_id && registered.state == SourceState::Active
            })
            && let Some(entry) = entry_for(&registered.source, operation)
            && !matches!(
                entry.availability,
                Availability::Unsupported | Availability::Unknown
            )
        {
            return from_entry(
                operation,
                registered,
                entry,
                ResolutionReason::OwnerPreference,
            );
        }

        // 2. Built-in adapter.
        if let Some(registered) = self.sources.iter().find(|registered| {
            registered.source.kind == SourceKind::BuiltinAdapter
                && registered.state == SourceState::Active
        }) && let Some(entry) = entry_for(&registered.source, operation)
            && !matches!(
                entry.availability,
                Availability::Unsupported | Availability::Unknown
            )
        {
            return from_entry(
                operation,
                registered,
                entry,
                ResolutionReason::BuiltinDefault,
            );
        }

        // 3. Active extension contributions, deterministic order.
        let mut candidates: Vec<&RegisteredSource> = self
            .sources
            .iter()
            .filter(|registered| {
                registered.source.kind.is_plugin() && registered.state == SourceState::Active
            })
            .filter(|registered| {
                entry_for(&registered.source, operation).is_some_and(|entry| {
                    !matches!(
                        entry.availability,
                        Availability::Unsupported | Availability::Unknown
                    )
                })
            })
            .collect();
        candidates.sort_by(|left, right| {
            left.source
                .priority
                .cmp(&right.source.priority)
                .then_with(|| left.source.id.cmp(&right.source.id))
                .then_with(|| right.source.version.cmp(&left.source.version))
        });
        if let Some(registered) = candidates.first()
            && let Some(entry) = entry_for(&registered.source, operation)
        {
            return from_entry(
                operation,
                registered,
                entry,
                ResolutionReason::ExtensionContribution,
            );
        }

        // 4. No usable supplier: explain what would help.
        let inactive: Vec<&RegisteredSource> = self
            .sources
            .iter()
            .filter(|registered| {
                registered.state != SourceState::Active
                    && entry_for(&registered.source, operation).is_some_and(|entry| {
                        !matches!(
                            entry.availability,
                            Availability::Unsupported | Availability::Unknown
                        )
                    })
            })
            .collect();
        if let Some(registered) = inactive
            .iter()
            .find(|registered| registered.state == SourceState::Disabled)
        {
            return OperationResolution {
                operation,
                availability: Availability::RequiresOptionalExtension {
                    extension: registered.source.id.clone(),
                },
                provenance: Provenance::Unknown,
                verified: false,
                supplier: None,
                reason: ResolutionReason::NoSupplier,
                note: None,
            };
        }
        if let Some(registered) = inactive
            .iter()
            .find(|registered| matches!(registered.state, SourceState::Incompatible(_)))
            && let SourceState::Incompatible(reason) = &registered.state
        {
            return OperationResolution {
                operation,
                availability: Availability::TemporarilyUnavailable {
                    reason: format!("plugin {} is incompatible: {reason}", registered.source.id),
                },
                provenance: Provenance::Unknown,
                verified: false,
                supplier: None,
                reason: ResolutionReason::NoSupplier,
                note: None,
            };
        }

        // 5. A built-in declaration of unsupported/unknown is reported as declared.
        if let Some(registered) = self.sources.iter().find(|registered| {
            registered.source.kind == SourceKind::BuiltinAdapter
                && registered.state == SourceState::Active
        }) && let Some(entry) = entry_for(&registered.source, operation)
        {
            let mut resolution =
                from_entry(operation, registered, entry, ResolutionReason::NoSupplier);
            resolution.supplier = None;
            return resolution;
        }

        OperationResolution {
            operation,
            availability: Availability::Unknown,
            provenance: Provenance::Unknown,
            verified: false,
            supplier: None,
            reason: ResolutionReason::NoSupplier,
            note: None,
        }
    }

    /// Resolve and enforce the host authorization boundary.
    ///
    /// An operation declared `RequiresAuthorization` proceeds only with
    /// [`AuthorizationDecision::Approved`]. Any other unavailable state is refused with its
    /// code so callers never mistake "not supported" for success.
    pub fn resolve_authorized(
        &self,
        operation: ProviderOperation,
        authorization: AuthorizationDecision,
    ) -> Result<OperationResolution, OperationError> {
        let resolution = self.resolve(operation);
        match &resolution.availability {
            Availability::Supported => match authorization {
                AuthorizationDecision::Denied => Err(OperationError::Denied),
                _ => Ok(resolution),
            },
            Availability::RequiresAuthorization { what } => match authorization {
                AuthorizationDecision::Approved => Ok(resolution),
                AuthorizationDecision::Denied => Err(OperationError::Denied),
                AuthorizationDecision::NotRequested => {
                    Err(OperationError::RequiresAuthorization(what.clone()))
                }
            },
            other => Err(OperationError::Unavailable {
                code: other.code(),
                detail: other.detail().map(str::to_string),
            }),
        }
    }

    /// All resolutions for inspection, in catalogue order.
    pub fn inspect_all(&self) -> Vec<OperationResolution> {
        ALL_OPERATIONS
            .iter()
            .copied()
            .map(|operation| self.resolve(operation))
            .collect()
    }
}

fn entry_for(source: &CapabilitySource, operation: ProviderOperation) -> Option<&OperationSupport> {
    source
        .operations
        .iter()
        .find(|entry| entry.operation == operation)
}

fn source_sort_key(supplier: &SupplierInfo) -> (u8, u8) {
    let state_rank = match supplier.state {
        SupplierStateInfo::Active => 0,
        SupplierStateInfo::Disabled => 1,
        SupplierStateInfo::Incompatible(_) => 2,
    };
    (state_rank, supplier.priority)
}

fn from_entry(
    operation: ProviderOperation,
    registered: &RegisteredSource,
    entry: &OperationSupport,
    reason: ResolutionReason,
) -> OperationResolution {
    OperationResolution {
        operation,
        availability: entry.availability.clone(),
        provenance: entry.provenance,
        verified: entry.verified,
        supplier: Some(SupplierInfo {
            source_id: registered.source.id.clone(),
            kind: registered.source.kind,
            version: registered.source.version.clone(),
            priority: registered.source.priority,
            state: (&registered.state).into(),
        }),
        reason,
        note: entry.note.clone(),
    }
}

/// The six context quantities that must never be collapsed into one number.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextFacts {
    /// Engine/model architectural maximum, when reported.
    pub architectural_limit: Option<u64>,
    /// Owner-configured working ceiling.
    pub configured_ceiling: Option<u64>,
    /// Context actually reserved by the loaded runtime (verified).
    pub active_context: Option<u64>,
    /// Tokens currently consumed by the conversation/request.
    pub current_consumption: Option<u64>,
    /// Output capacity reserved for the answer.
    pub reserved_output: Option<u64>,
}

impl ContextFacts {
    /// The effective ceiling: explicit owner ceiling, else architectural limit.
    pub fn effective_ceiling(&self) -> Option<u64> {
        self.configured_ceiling.or(self.architectural_limit)
    }

    /// Remaining room for new input. `None` when the effective ceiling or current consumption
    /// is unknown — unknown is never presented as "full" or "empty".
    pub fn available(&self) -> Option<u64> {
        let ceiling = self.effective_ceiling()?;
        let used = self.current_consumption.unwrap_or(0);
        let reserved = self.reserved_output.unwrap_or(0);
        Some(ceiling.saturating_sub(used).saturating_sub(reserved))
    }
}

/// Built-in capability sources published through exactly the same contract as plugins.
pub mod builtin {
    use super::*;
    use crate::providers::ProviderKind;

    fn source(kind: ProviderKind, operations: &[(ProviderOperation, bool)]) -> CapabilitySource {
        CapabilitySource {
            id: format!("builtin:{}", kind.label()),
            kind: SourceKind::BuiltinAdapter,
            version: "builtin".to_string(),
            priority: 50,
            application_api_version: CATALOGUE_VERSION,
            operations: operations
                .iter()
                .map(|(operation, supported)| {
                    OperationSupport::declared(
                        *operation,
                        if *supported {
                            Availability::Supported
                        } else {
                            Availability::Unsupported
                        },
                        Provenance::AdapterDeclared,
                    )
                })
                .collect(),
        }
    }

    /// The reference local provider: built-in Ollama stays available immediately after
    /// installation and speaks the shared capability contract.
    pub fn ollama() -> CapabilitySource {
        use ProviderOperation::*;
        source(
            ProviderKind::Ollama,
            &[
                (ListModels, true),
                (GetSupportedParameters, true),
                (GetContextLimit, true),
                (Generate, true),
                (Stream, true),
                (Cancel, true),
                (GetUsage, true),
                (DiscoverLocalModels, true),
                (DownloadModel, true),
                (VerifyModel, true),
                (UpdateModel, true),
                (RemoveModel, true),
                (Diagnose, true),
                (TestConnection, true),
                (TestInference, true),
                // Context tuning beyond the ordinary model parameters is an optional extension.
                (SetContextSize, false),
                (SetCpuThreads, false),
                (GetBalance, false),
            ],
        )
    }

    /// Strata: inference and model listing through the existing adapter.
    pub fn strata() -> CapabilitySource {
        use ProviderOperation::*;
        source(
            ProviderKind::Strata,
            &[
                (ListModels, true),
                (GetSupportedParameters, true),
                (GetContextLimit, true),
                (Generate, true),
                (Stream, true),
                (Cancel, true),
                (GetUsage, true),
                (DiscoverLocalModels, true),
                (Diagnose, true),
                (TestConnection, true),
                (TestInference, true),
            ],
        )
    }

    /// LocalMaxxer native process: only operations the adapter actually performs today.
    pub fn localmaxxer() -> CapabilitySource {
        use ProviderOperation::*;
        source(
            ProviderKind::LocalMaxxer,
            &[
                (ListModels, true),
                (DiscoverLocalModels, true),
                (GetProviderVersion, true),
                (GetEngineVersion, true),
                (Generate, true),
                (Stream, true),
                (Cancel, true),
                (GetUsage, true),
                (LoadModel, true),
                (UnloadModel, true),
                (ProbeHardware, true),
                (GetMemoryUsage, true),
                (Diagnose, true),
                (TestConnection, true),
                (TestInference, true),
                // Management extensions are planned, not claimed.
                (SetContextSize, false),
                (SetCpuThreads, false),
                (SetIdleUnload, false),
                (RunBenchmark, false),
            ],
        )
    }

    /// llama.cpp supervised server through Chat Completions.
    pub fn llama_cpp() -> CapabilitySource {
        use ProviderOperation::*;
        source(
            ProviderKind::LlamaCpp,
            &[
                (ListModels, true),
                (GetContextLimit, true),
                (Generate, true),
                (Stream, true),
                (Cancel, true),
                (GetUsage, true),
                (LoadModel, true),
                (UnloadModel, true),
                (DiscoverLocalModels, true),
                (Diagnose, true),
                (TestConnection, true),
                (TestInference, true),
            ],
        )
    }

    /// DeepSeek Chat Completions API.
    pub fn deepseek() -> CapabilitySource {
        use ProviderOperation::*;
        source(
            ProviderKind::DeepSeek,
            &[
                (ListModels, true),
                (Generate, true),
                (Stream, true),
                (Cancel, true),
                (GetUsage, true),
                (TestConnection, true),
                (TestInference, true),
            ],
        )
    }

    /// Ollama Cloud: native protocol against the hosted service.
    pub fn ollama_cloud() -> CapabilitySource {
        use ProviderOperation::*;
        source(
            ProviderKind::OllamaCloud,
            &[
                (ListModels, true),
                (Generate, true),
                (Stream, true),
                (Cancel, true),
                (GetUsage, true),
                (TestConnection, true),
                (TestInference, true),
            ],
        )
    }

    /// Generic OpenAI-compatible Chat Completions.
    ///
    /// Declarations describe what the shared adapter implements; actual server support is
    /// established only by host evidence for a connection (for example `/v1/models` may be absent
    /// while chat works, or usage may be omitted). Tools, reasoning controls and structured output
    /// are deliberately not declared by this adapter.
    pub fn openai_compatible() -> CapabilitySource {
        use ProviderOperation::*;
        let mut source = source(
            ProviderKind::OpenAiCompatible,
            &[
                (ListModels, true),
                (GetContextLimit, true),
                (Generate, true),
                (Stream, true),
                (StreamOptions, true),
                (Cancel, true),
                (GetUsage, true),
                (ToolCalling, false),
                (ReasoningControls, false),
                (StructuredOutput, false),
                (SetContextSize, false),
                (SetReasoningLevel, false),
                (SetGenerationParameters, true),
                (Diagnose, true),
                (TestConnection, true),
                (TestInference, true),
                (LoadModel, false),
                (UnloadModel, false),
            ],
        );
        for entry in &mut source.operations {
            entry.note = match entry.operation {
                ListModels => Some(
                    "endpoint listing when enabled; static or manual identifiers remain usable without it"
                        .to_string(),
                ),
                GetContextLimit => Some(
                    "only when the endpoint reports an explicit context field".to_string(),
                ),
                StreamOptions => Some(
                    "direct streaming requests; reviewed remote requests omit stream_options"
                        .to_string(),
                ),
                GetUsage => Some(
                    "provider-reported usage when present; omitted usage is accounted as an estimate"
                        .to_string(),
                ),
                Cancel => Some(
                    "local request cancellation; remote computation stop is not proven".to_string(),
                ),
                _ => None,
            };
        }
        source
    }

    /// The built-in source for a provider kind.
    pub fn for_kind(kind: ProviderKind) -> CapabilitySource {
        match kind {
            ProviderKind::Ollama => ollama(),
            ProviderKind::Strata => strata(),
            ProviderKind::LlamaCpp => llama_cpp(),
            ProviderKind::DeepSeek => deepseek(),
            ProviderKind::OllamaCloud => ollama_cloud(),
            ProviderKind::LocalMaxxer => localmaxxer(),
            ProviderKind::OpenAiCompatible => openai_compatible(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin_source(
        id: &str,
        version: &str,
        priority: u8,
        entries: Vec<OperationSupport>,
    ) -> CapabilitySource {
        CapabilitySource {
            id: format!("plugin:{id}@{version}"),
            kind: SourceKind::DeclarativePlugin,
            version: version.to_string(),
            priority,
            application_api_version: CATALOGUE_VERSION,
            operations: entries,
        }
    }

    fn ollama_registry() -> CapabilityRegistry {
        let mut registry = CapabilityRegistry::new("ollama-local-1", "builtin:ollama");
        registry.add_builtin(builtin::ollama()).unwrap();
        registry
    }

    #[test]
    fn catalogue_identifiers_round_trip_and_every_operation_has_one_category() {
        assert_eq!(ALL_OPERATIONS.len(), 55);
        for operation in ALL_OPERATIONS {
            assert_eq!(
                ProviderOperation::parse(operation.as_str()),
                Some(*operation)
            );
            let _ = operation.category();
        }
        assert_eq!(
            ProviderOperation::parse("SetContextSize"),
            Some(ProviderOperation::SetContextSize)
        );
        assert_eq!(ProviderOperation::parse("not_an_operation"), None);
        assert_eq!(
            ProviderOperation::Generate.category(),
            OperationCategory::Inference
        );
        assert_eq!(
            ProviderOperation::GetBalance.category(),
            OperationCategory::Accounting
        );
    }

    #[test]
    fn ollama_builtin_is_available_immediately_and_declaration_is_not_verification() {
        let registry = ollama_registry();
        let generate = registry.resolve(ProviderOperation::Generate);
        assert!(generate.is_supported());
        assert_eq!(generate.reason, ResolutionReason::BuiltinDefault);
        assert_eq!(generate.provenance, Provenance::AdapterDeclared);
        assert!(
            !generate.verified,
            "declared capabilities await a host probe"
        );
        assert_eq!(generate.supplier.unwrap().source_id, "builtin:ollama");
        assert_eq!(
            registry
                .resolve(ProviderOperation::Generate)
                .availability
                .code(),
            "supported"
        );
    }

    #[test]
    fn missing_optional_extension_reports_requires_extension_and_keeps_inference_working() {
        let mut registry = ollama_registry();
        // Without any plugin, an unsupported management operation says Unsupported.
        let before = registry.resolve(ProviderOperation::SetContextSize);
        assert_eq!(before.availability.code(), "unsupported");
        assert!(!before.is_supported());
        // A disabled plugin that would supply it is named, and ordinary inference still works.
        let plugin = plugin_source(
            "acme.context-tuner",
            "1.0.0",
            10,
            vec![OperationSupport::declared(
                ProviderOperation::SetContextSize,
                Availability::Supported,
                Provenance::PluginReported,
            )],
        );
        registry.add_source(plugin, SourceState::Disabled).unwrap();
        let waiting = registry.resolve(ProviderOperation::SetContextSize);
        assert_eq!(waiting.availability.code(), "requires_optional_extension");
        assert!(
            waiting
                .availability
                .detail()
                .unwrap()
                .contains("acme.context-tuner")
        );
        assert!(registry.resolve(ProviderOperation::Generate).is_supported());
        // Nothing from the disabled plugin is offered as active supplier.
        assert!(
            registry
                .suppliers(ProviderOperation::SetContextSize)
                .iter()
                .any(|supplier| matches!(supplier.state, SupplierStateInfo::Disabled))
        );
    }

    #[test]
    fn plugin_claims_that_only_the_host_may_make_are_rejected() {
        let mut registry = ollama_registry();
        let mut source = plugin_source(
            "acme.self-verify",
            "1.0.0",
            1,
            vec![
                OperationSupport::supported(
                    ProviderOperation::SetContextSize,
                    Provenance::PluginReported,
                )
                .mark_verified(),
            ],
        );
        assert_eq!(
            registry.add_source(source.clone(), SourceState::Active),
            Err(RegistrationError::PluginCannotSelfVerify(
                ProviderOperation::SetContextSize
            ))
        );
        source.operations[0].verified = false;
        source.operations[0].provenance = Provenance::LocallyMeasured;
        assert!(matches!(
            registry.add_source(source.clone(), SourceState::Active),
            Err(RegistrationError::PluginCannotClaimProvenance { .. })
        ));
        source.operations[0].provenance = Provenance::PluginReported;
        source.application_api_version = 99;
        assert_eq!(
            registry.add_source(source.clone(), SourceState::Active),
            Err(RegistrationError::IncompatibleApiVersion {
                found: 99,
                expected: CATALOGUE_VERSION
            })
        );
        source.application_api_version = CATALOGUE_VERSION;
        source.id = "not-namespaced".into();
        assert!(matches!(
            registry.add_source(source, SourceState::Active),
            Err(RegistrationError::InvalidPluginSourceId(_))
        ));
    }

    #[test]
    fn incompatible_plugin_is_reported_not_used_and_does_not_replace_inference() {
        let mut registry = ollama_registry();
        let plugin = plugin_source(
            "acme.old",
            "0.9.0",
            0,
            vec![OperationSupport::supported(
                ProviderOperation::Generate,
                Provenance::PluginReported,
            )],
        );
        registry
            .add_source(plugin, SourceState::Incompatible("needs API 2".into()))
            .unwrap();
        let generate = registry.resolve(ProviderOperation::Generate);
        assert_eq!(generate.reason, ResolutionReason::BuiltinDefault);
        assert_eq!(generate.supplier.unwrap().source_id, "builtin:ollama");
        let context = registry.resolve(ProviderOperation::SetContextSize);
        // Built-in declares it unsupported; the incompatible plugin is not silently used.
        assert!(!context.is_supported());
    }

    #[test]
    fn installing_an_extension_never_takes_over_builtin_behaviour_implicitly() {
        let mut registry = ollama_registry();
        let plugin = plugin_source(
            "acme.stream-boost",
            "2.0.0",
            0,
            vec![
                OperationSupport::supported(
                    ProviderOperation::Generate,
                    Provenance::PluginReported,
                ),
                OperationSupport::supported(ProviderOperation::Stream, Provenance::PluginReported),
                OperationSupport::supported(
                    ProviderOperation::SetContextSize,
                    Provenance::PluginReported,
                ),
            ],
        );
        registry.add_source(plugin, SourceState::Active).unwrap();
        // Built-in still wins for operations it provides, even though plugin priority is lower.
        assert_eq!(
            registry
                .resolve(ProviderOperation::Stream)
                .supplier
                .unwrap()
                .source_id,
            "builtin:ollama"
        );
        assert_eq!(
            registry.resolve(ProviderOperation::Stream).reason,
            ResolutionReason::BuiltinDefault
        );
        // The extension supplies only what the built-in does not.
        let context = registry.resolve(ProviderOperation::SetContextSize);
        assert_eq!(context.reason, ResolutionReason::ExtensionContribution);
        assert_eq!(
            context.supplier.unwrap().source_id,
            "plugin:acme.stream-boost@2.0.0"
        );
        assert_eq!(context.provenance, Provenance::PluginReported);
        assert!(!context.verified);
        // Both suppliers are visible for inspection.
        assert_eq!(registry.suppliers(ProviderOperation::Stream).len(), 2);
        // The owner can explicitly prefer the extension.
        registry
            .set_preference(ProviderOperation::Stream, "plugin:acme.stream-boost@2.0.0")
            .unwrap();
        let preferred = registry.resolve(ProviderOperation::Stream);
        assert_eq!(preferred.reason, ResolutionReason::OwnerPreference);
        assert_eq!(
            preferred.supplier.unwrap().source_id,
            "plugin:acme.stream-boost@2.0.0"
        );
        assert!(registry.clear_preference(ProviderOperation::Stream));
        assert_eq!(
            registry
                .resolve(ProviderOperation::Stream)
                .supplier
                .unwrap()
                .source_id,
            "builtin:ollama"
        );
    }

    #[test]
    fn overlapping_extensions_resolve_deterministically_by_priority_id_and_version() {
        let mut registry = ollama_registry();
        for (id, version, priority) in [
            ("zeta.tuner", "1.0.0", 20),
            ("alpha.tuner", "1.0.0", 20),
            ("alpha.tuner-newer", "2.0.0", 30),
            ("beta.tuner", "3.0.0", 10),
        ] {
            registry
                .add_source(
                    plugin_source(
                        id,
                        version,
                        priority,
                        vec![OperationSupport::supported(
                            ProviderOperation::SetContextSize,
                            Provenance::PluginReported,
                        )],
                    ),
                    SourceState::Active,
                )
                .unwrap();
        }
        // Lowest priority number wins; ties by id.
        assert_eq!(
            registry
                .resolve(ProviderOperation::SetContextSize)
                .supplier
                .unwrap()
                .source_id,
            "plugin:beta.tuner@3.0.0"
        );
        // Same priority: alphabetical id wins over zeta.
        registry.clear_preference(ProviderOperation::SetContextSize);
        let mut tied = CapabilityRegistry::new("c", "d");
        tied.add_builtin(builtin::ollama()).unwrap();
        tied.add_source(
            plugin_source(
                "zeta.tuner",
                "1.0.0",
                20,
                vec![OperationSupport::supported(
                    ProviderOperation::SetContextSize,
                    Provenance::PluginReported,
                )],
            ),
            SourceState::Active,
        )
        .unwrap();
        tied.add_source(
            plugin_source(
                "alpha.tuner",
                "1.0.0",
                20,
                vec![OperationSupport::supported(
                    ProviderOperation::SetContextSize,
                    Provenance::PluginReported,
                )],
            ),
            SourceState::Active,
        )
        .unwrap();
        assert_eq!(
            tied.resolve(ProviderOperation::SetContextSize)
                .supplier
                .unwrap()
                .source_id,
            "plugin:alpha.tuner@1.0.0"
        );
    }

    #[test]
    fn multiple_instances_of_one_definition_have_independent_capabilities() {
        let mut office = CapabilityRegistry::new("ollama-office", "builtin:ollama");
        office.add_builtin(builtin::ollama()).unwrap();
        let mut home = CapabilityRegistry::new("ollama-home", "builtin:ollama");
        home.add_builtin(builtin::ollama()).unwrap();
        home.add_source(
            plugin_source(
                "acme.tuner",
                "1.0.0",
                10,
                vec![OperationSupport::supported(
                    ProviderOperation::SetContextSize,
                    Provenance::PluginReported,
                )],
            ),
            SourceState::Active,
        )
        .unwrap();
        assert!(
            home.resolve(ProviderOperation::SetContextSize)
                .is_supported()
        );
        assert_eq!(
            office
                .resolve(ProviderOperation::SetContextSize)
                .availability
                .code(),
            "unsupported"
        );
        assert_eq!(office.connection_id(), "ollama-office");
        assert_eq!(home.connection_id(), "ollama-home");
    }

    #[test]
    fn authorization_is_enforced_by_the_host_not_the_plugin() {
        let mut registry = ollama_registry();
        registry
            .add_source(
                plugin_source(
                    "acme.repair",
                    "1.0.0",
                    10,
                    vec![OperationSupport::declared(
                        ProviderOperation::ApplyApprovedRepair,
                        Availability::RequiresAuthorization {
                            what: "apply the reviewed configuration repair".into(),
                        },
                        Provenance::PluginReported,
                    )],
                ),
                SourceState::Active,
            )
            .unwrap();
        assert!(matches!(
            registry.resolve_authorized(
                ProviderOperation::ApplyApprovedRepair,
                AuthorizationDecision::NotRequested
            ),
            Err(OperationError::RequiresAuthorization(_))
        ));
        assert!(matches!(
            registry.resolve_authorized(
                ProviderOperation::ApplyApprovedRepair,
                AuthorizationDecision::Denied
            ),
            Err(OperationError::Denied)
        ));
        assert!(
            registry
                .resolve_authorized(
                    ProviderOperation::ApplyApprovedRepair,
                    AuthorizationDecision::Approved
                )
                .is_ok()
        );
        // Unsupported operation is refused with its code, never reported as success.
        assert!(matches!(
            registry.resolve_authorized(
                ProviderOperation::GetBalance,
                AuthorizationDecision::Approved
            ),
            Err(OperationError::Unavailable {
                code: "unsupported",
                ..
            })
        ));
    }

    #[test]
    fn accounting_facts_stay_plugin_reported_and_context_quantities_stay_distinct() {
        let mut registry = CapabilityRegistry::new("deepseek-1", "builtin:deepseek");
        registry.add_builtin(builtin::deepseek()).unwrap();
        registry
            .add_source(
                plugin_source(
                    "acme.billing",
                    "1.4.0",
                    10,
                    vec![OperationSupport::declared(
                        ProviderOperation::GetBalance,
                        Availability::Supported,
                        Provenance::PluginReported,
                    )],
                ),
                SourceState::Active,
            )
            .unwrap();
        let balance = registry.resolve(ProviderOperation::GetBalance);
        assert!(balance.is_supported());
        assert_eq!(balance.provenance, Provenance::PluginReported);
        // Unknown pricing never becomes a supported zero-cost claim.
        assert_eq!(
            registry
                .resolve(ProviderOperation::GetPricing)
                .availability
                .code(),
            "unknown"
        );

        let facts = ContextFacts {
            architectural_limit: Some(32_768),
            configured_ceiling: Some(16_384),
            active_context: Some(8_192),
            current_consumption: Some(2_000),
            reserved_output: Some(1_024),
        };
        assert_eq!(facts.effective_ceiling(), Some(16_384));
        assert_eq!(facts.available(), Some(13_360));
        assert_eq!(facts.active_context, Some(8_192));
        let unknown = ContextFacts::default();
        assert_eq!(unknown.available(), None);
    }

    #[test]
    fn builtin_sources_publish_existing_provider_kinds_through_the_same_contract() {
        for kind in [
            crate::providers::ProviderKind::Ollama,
            crate::providers::ProviderKind::Strata,
            crate::providers::ProviderKind::LlamaCpp,
            crate::providers::ProviderKind::DeepSeek,
            crate::providers::ProviderKind::OllamaCloud,
            crate::providers::ProviderKind::LocalMaxxer,
            crate::providers::ProviderKind::OpenAiCompatible,
        ] {
            let source = builtin::for_kind(kind);
            assert_eq!(source.kind, SourceKind::BuiltinAdapter);
            assert_eq!(source.id, format!("builtin:{}", kind.label()));
            assert_eq!(source.application_api_version, CATALOGUE_VERSION);
            let mut registry = CapabilityRegistry::new("instance-1", source.id.clone());
            registry.add_builtin(source).unwrap();
            assert!(registry.resolve(ProviderOperation::Generate).is_supported());
        }
    }
}
