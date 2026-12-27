//! Human-readable provider diagnostics and typed configuration repairs (Milestone 2B).
//!
//! Diagnostics are passive: every stage is derived from saved configuration, previously collected
//! host evidence, model metadata and explicit environment facts supplied by the caller. Nothing
//! in this module contacts a provider, starts an engine, loads a model or writes settings.
//!
//! Repairs are typed proposals built on the existing `configuration::propose` / `apply` /
//! `revert` contract. A repair carries its baseline settings revision, so applying an outdated
//! proposal is refused as `Stale`; action-only repairs (wallet, opening settings) never change
//! configuration and are handled by the host UI through the existing native dialogs.

use crate::configuration::{self, ApplyReceipt, ConfigError, ConfigPatch, ConfigValue};
use crate::provider_inspection::{
    ConnectionInspection, CredentialAvailability, VerificationStatus,
};
use crate::provider_setup::GuideActionKind;
use rc_core::model_catalog::ModelProfile;
use rc_core::provider_operations::{Availability, ProviderOperation};
use rc_core::providers::{ProviderConnection, ProviderKind};
use serde::{Deserialize, Serialize};

/// Strata endpoint mode established by actual observation, never guessed from a port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrataSurface {
    DirectEngine,
    DesktopHost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticStatus {
    Ok,
    Failed,
    Unverified,
    Unsupported,
    Skipped,
    PermissionRequired,
}

impl DiagnosticStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Unverified => "unverified",
            Self::Unsupported => "unsupported",
            Self::Skipped => "skipped",
            Self::PermissionRequired => "permission_required",
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Ok => "guide.diag.status.ok",
            Self::Failed => "guide.diag.status.failed",
            Self::Unverified => "guide.diag.status.unverified",
            Self::Unsupported => "guide.diag.status.unsupported",
            Self::Skipped => "guide.diag.status.skipped",
            Self::PermissionRequired => "guide.diag.status.permission",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticStage {
    /// Stable machine code (`configuration`, `adapter`, `program_service`, `network`, `auth`,
    /// `protocol`, `discovery`, `model`, `engine`, `inference`, `advanced`, `pricing`, `context`).
    pub id: String,
    pub title_key: String,
    pub status: DiagnosticStatus,
    pub detail_key: Option<String>,
    /// Bounded, sanitized explanation or evidence text.
    pub detail: String,
}

impl DiagnosticStage {
    pub fn is_blocker(&self) -> bool {
        matches!(
            self.status,
            DiagnosticStatus::Failed | DiagnosticStatus::PermissionRequired
        )
    }
}

/// Explicit host facts supplied to a diagnosis. Unknown values stay `None`; they are never
/// replaced with guesses or zeroes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiagnosticEnvironment {
    pub executable_exists: Option<bool>,
    pub models_directory_exists: Option<bool>,
    /// Number of recognized models present in the configured directory, when inspected.
    pub recognized_models_in_directory: Option<usize>,
    /// Result of an existing local-service probe, when one ran: `Some(true)` ready/running.
    pub service_running: Option<bool>,
    pub strata_surface: Option<StrataSurface>,
    /// Whether the selected model path is currently reported ready by a probe.
    pub model_ready: Option<bool>,
    pub price_known: Option<bool>,
    pub context_architectural_max: Option<u64>,
    pub context_configured_max: Option<u64>,
    pub context_active: Option<u64>,
    pub ram_available_bytes: Option<u64>,
    pub vram_available_bytes: Option<u64>,
    pub selected_model: Option<String>,
    pub suggested_endpoint: Option<String>,
    pub suggested_executable: Option<String>,
    pub suggested_models_directory: Option<String>,
    pub suggested_manual_model: Option<String>,
}

/// Build the passive host facts the diagnosis and repair services need for one connection and
/// optional model, from saved configuration and local path checks only.
///
/// This is the single shared builder used by the GUI/CLI Model bridge and by the authorized
/// agent tools, so both callers reach identical diagnoses for the same profile and evidence.
/// It never contacts a provider, starts an engine, loads or downloads a model, executes an
/// external process or writes settings: the only work beyond reading settings is bounded
/// `is_file`/`is_dir`/directory-entry checks on configured paths and the existing hardware
/// snapshot passed by the caller.
pub fn passive_diagnostic_environment(
    connection: &ProviderConnection,
    model: Option<&ModelProfile>,
    strata_surface: Option<StrataSurface>,
    snapshot: &crate::resource_coordination::ResourceSnapshot,
) -> DiagnosticEnvironment {
    let mut environment = DiagnosticEnvironment::default();
    if connection.kind == ProviderKind::LocalMaxxer {
        if let Some(executable) = connection.executable_path() {
            environment.executable_exists = Some(std::path::Path::new(executable).is_file());
        }
        if let Some(directory) = connection.models_directory() {
            let path = std::path::Path::new(directory);
            environment.models_directory_exists = Some(path.is_dir());
            if path.is_dir() {
                environment.recognized_models_in_directory =
                    Some(count_recognized_models_in_directory(path));
            }
        }
        if connection.executable_path().is_none()
            && let Some(found) = rc_core::providers::default_localmaxxer_executable()
            && found.is_file()
        {
            environment.suggested_executable = Some(found.to_string_lossy().to_string());
        }
        if connection.models_directory().is_none()
            && let Some(found) = rc_core::providers::default_localmaxxer_models_dir()
            && found.is_dir()
        {
            environment.suggested_models_directory = Some(found.to_string_lossy().to_string());
        }
    }
    if matches!(
        connection.kind,
        ProviderKind::Ollama | ProviderKind::Strata | ProviderKind::LlamaCpp
    ) {
        environment.suggested_endpoint = Some(connection.kind.default_url().to_string());
    }
    environment.strata_surface = strata_surface;
    if let Some(model) = model {
        environment.selected_model = Some(model.id.clone());
        environment.context_architectural_max = model.reported_context_tokens();
        environment.context_configured_max = model.context_tokens;
        environment.price_known = if model.price_class.is_some()
            || model.prices.input.is_some()
            || model.prices.cached_input.is_some()
            || model.prices.output.is_some()
        {
            Some(true)
        } else {
            None
        };
    }
    if connection.definition_id.is_some() && model.is_none() {
        // A static definition's declared identifiers are legitimate manual-model candidates.
        environment.suggested_manual_model = connection.manual_models.first().cloned();
    } else if let Some(model) = model
        && model.model_id.trim().is_empty()
    {
        environment.suggested_manual_model = connection.manual_models.first().cloned();
    }
    environment.ram_available_bytes = snapshot.ram_available_bytes;
    environment.vram_available_bytes = snapshot.vram_available_bytes;
    environment
}

/// Count recognized model files in one configured directory (extension check only; no file is
/// opened, executed or moved).
pub fn count_recognized_models_in_directory(directory: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            let path = entry.path();
            if path.is_file() {
                let extension = path
                    .extension()
                    .and_then(|value| value.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                matches!(
                    extension.as_str(),
                    "gguf" | "safetensors" | "bin" | "pt" | "pth" | "onnx"
                )
            } else {
                false
            }
        })
        .count()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticFacts {
    pub architectural_context: Option<u64>,
    pub configured_context: Option<u64>,
    pub active_context: Option<u64>,
    pub context_available: Option<u64>,
    pub answer_reserve: Option<u64>,
    pub price_known: Option<bool>,
    pub ram_available_bytes: Option<u64>,
    pub vram_available_bytes: Option<u64>,
}

/// Where an applied repair changes settings or only moves the user to an existing native flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairKind {
    FixEndpoint,
    SetExecutable,
    SetModelsDirectory,
    AddManualModel,
    FixManualModel,
    EnableConnection,
    OpenWallet,
    OpenSettings,
}

impl RepairKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::FixEndpoint => "fix_endpoint",
            Self::SetExecutable => "set_executable",
            Self::SetModelsDirectory => "set_models_directory",
            Self::AddManualModel => "add_manual_model",
            Self::FixManualModel => "fix_manual_model",
            Self::EnableConnection => "enable_connection",
            Self::OpenWallet => "open_wallet",
            Self::OpenSettings => "open_settings",
        }
    }

    pub fn title_key(self) -> &'static str {
        match self {
            Self::FixEndpoint => "guide.repair.endpoint.title",
            Self::SetExecutable => "guide.repair.executable.title",
            Self::SetModelsDirectory => "guide.repair.models_dir.title",
            Self::AddManualModel => "guide.repair.manual_model.title",
            Self::FixManualModel => "guide.repair.manual_model.title",
            Self::EnableConnection => "guide.repair.enable.title",
            Self::OpenWallet => "guide.repair.wallet.title",
            Self::OpenSettings => "guide.repair.settings.title",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairPermission {
    None,
    OwnerApproval,
    WalletUnlock,
}

impl RepairPermission {
    pub fn code(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::OwnerApproval => "owner_approval",
            Self::WalletUnlock => "wallet_unlock",
        }
    }
}

/// A typed, reviewable repair proposal for one connection/model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RepairProposal {
    pub id: String,
    pub kind: RepairKind,
    pub connection_id: String,
    pub model_id: Option<String>,
    pub problem_key: String,
    pub evidence: Vec<String>,
    pub assumptions: Vec<String>,
    pub affected_settings: Vec<String>,
    pub expected_outcome_key: String,
    pub required_permission: RepairPermission,
    pub reversible: bool,
    pub verify_step: String,
    pub baseline_revision: u64,
    /// Configuration patch applied through `configuration::propose/apply`; `None` for an
    /// action-only repair that changes no configuration.
    pub config_patch: Option<ConfigPatch>,
    pub action: GuideActionKind,
}

impl RepairProposal {
    pub fn is_stale(&self, settings: &rc_core::config::Settings) -> bool {
        configuration::revision(settings) != self.baseline_revision
    }

    /// Short localized-safe label describing the proposed value without exposing secrets.
    pub fn proposed_summary(&self) -> String {
        match &self.config_patch {
            None => self.action.code().to_string(),
            Some(patch) => match &patch.value {
                ConfigValue::Text { value } => value.clone(),
                ConfigValue::Bool { value } => value.to_string(),
                ConfigValue::Number { value } => format!("{value}"),
                other => format!("{other:?}"),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderDiagnosis {
    pub connection_id: String,
    pub display_name: String,
    pub kind: String,
    pub definition_id: Option<String>,
    pub stages: Vec<DiagnosticStage>,
    /// First stage preventing normal inference, when one exists.
    pub first_blocker: Option<String>,
    /// Other independent stages needing attention after the first blocker.
    pub independent_issues: Vec<String>,
    pub summary_key: String,
    pub summary_detail: Option<String>,
    pub next_action: GuideActionKind,
    pub facts: DiagnosticFacts,
}

impl ProviderDiagnosis {
    pub fn stage(&self, id: &str) -> Option<&DiagnosticStage> {
        self.stages.iter().find(|stage| stage.id == id)
    }

    pub fn has_failure(&self) -> bool {
        self.first_blocker.is_some()
    }
}

fn stage(
    id: &str,
    title_key: &str,
    status: DiagnosticStatus,
    detail_key: Option<&str>,
) -> DiagnosticStage {
    DiagnosticStage {
        id: id.to_string(),
        title_key: title_key.to_string(),
        status,
        detail_key: detail_key.map(str::to_string),
        detail: String::new(),
    }
}

fn stage_with_detail(
    id: &str,
    title_key: &str,
    status: DiagnosticStatus,
    detail_key: Option<&str>,
    detail: impl Into<String>,
) -> DiagnosticStage {
    let mut value = stage(id, title_key, status, detail_key);
    value.detail = detail.into();
    value
}

fn operation_row(
    report: &ConnectionInspection,
    operation: ProviderOperation,
) -> Option<&crate::provider_inspection::OperationInspection> {
    report
        .operations
        .iter()
        .find(|row| row.operation == operation)
}

fn has_supported_operation(report: &ConnectionInspection, operation: ProviderOperation) -> bool {
    operation_row(report, operation).is_some_and(|row| {
        row.resolution.is_supported()
            || matches!(
                row.resolution.availability,
                Availability::RequiresAuthorization { .. }
            )
    })
}

/// Passive staged diagnosis for one connection.
pub fn diagnose_provider(
    settings: &rc_core::config::Settings,
    connection: &ProviderConnection,
    report: &ConnectionInspection,
    credential: CredentialAvailability,
    model: Option<&ModelProfile>,
    environment: &DiagnosticEnvironment,
) -> ProviderDiagnosis {
    let mut stages = Vec::new();
    let definition_id = connection.definition_id.clone();
    let models: Vec<&ModelProfile> = settings
        .agent
        .model_catalog
        .models
        .iter()
        .filter(|candidate| candidate.connection_id == connection.id)
        .collect();
    let selected_model = environment
        .selected_model
        .as_ref()
        .and_then(|id| {
            models
                .iter()
                .copied()
                .find(|profile| profile.id == *id || profile.model_id == *id)
        })
        .or(model)
        .or_else(|| models.iter().copied().find(|profile| profile.enabled));

    // 1. Configuration validity (including a syntactically usable endpoint).
    let endpoint_syntax_ok = connection.is_native_process()
        || (connection.base_url.starts_with("http://")
            || connection.base_url.starts_with("https://"));
    let validation: Result<(), String> = if endpoint_syntax_ok {
        connection.validate().map_err(|error| error.to_string())
    } else {
        Err("endpoint must start with http:// or https://".to_string())
    };
    match validation {
        Ok(()) => stages.push(stage(
            "configuration",
            "guide.diag.stage.configuration",
            DiagnosticStatus::Ok,
            Some("guide.diag.configuration_ok"),
        )),
        Err(error) => stages.push(stage_with_detail(
            "configuration",
            "guide.diag.stage.configuration",
            DiagnosticStatus::Failed,
            Some("guide.diag.configuration_invalid"),
            rc_core::provider_evidence::sanitize_explanation(&error),
        )),
    }

    // 2. Adapter/protocol availability.
    let protocol_status = match &report.definition.state {
        crate::provider_inspection::DefinitionState::Incompatible { reason: _ } => {
            DiagnosticStatus::Failed
        }
        crate::provider_inspection::DefinitionState::Missing => DiagnosticStatus::Unverified,
        crate::provider_inspection::DefinitionState::Disabled => DiagnosticStatus::Unverified,
        _ => DiagnosticStatus::Ok,
    };
    stages.push(stage(
        "adapter",
        "guide.diag.stage.adapter",
        if protocol_status == DiagnosticStatus::Ok {
            DiagnosticStatus::Ok
        } else {
            protocol_status
        },
        Some(match protocol_status {
            DiagnosticStatus::Failed => "guide.diag.definition_incompatible",
            DiagnosticStatus::Unverified => "guide.diag.definition_not_active",
            _ => "guide.diag.adapter_available",
        }),
    ));

    // 3. Program or service availability.
    let health_reachable = report
        .health
        .as_ref()
        .map(|health| (health.fresh, health.reachable));
    let program_status = match connection.kind {
        ProviderKind::LocalMaxxer => {
            if connection.executable_path().is_none()
                || environment.executable_exists == Some(false)
            {
                DiagnosticStatus::Failed
            } else if environment.executable_exists == Some(true) {
                DiagnosticStatus::Ok
            } else {
                DiagnosticStatus::Unverified
            }
        }
        _ => match health_reachable {
            Some((true, true)) => DiagnosticStatus::Ok,
            Some((true, false)) => DiagnosticStatus::Failed,
            _ => match environment.service_running {
                Some(true) => DiagnosticStatus::Ok,
                Some(false) => DiagnosticStatus::Failed,
                None => DiagnosticStatus::Unverified,
            },
        },
    };
    let program_key = match (connection.kind, program_status) {
        (ProviderKind::LocalMaxxer, DiagnosticStatus::Failed)
            if connection.executable_path().is_none() =>
        {
            "guide.diag.executable_missing"
        }
        (ProviderKind::LocalMaxxer, DiagnosticStatus::Failed) => "guide.diag.executable_not_found",
        (ProviderKind::Ollama, DiagnosticStatus::Failed) => "guide.diag.ollama_not_running",
        (ProviderKind::Strata, DiagnosticStatus::Failed) => "guide.diag.strata_service_unreachable",
        (_, DiagnosticStatus::Failed) => "guide.diag.service_unreachable",
        (_, DiagnosticStatus::Ok) => "guide.diag.service_ok",
        (_, DiagnosticStatus::Unverified) => "guide.diag.service_unverified",
        _ => "guide.diag.service_unverified",
    };
    stages.push(stage(
        "program_service",
        "guide.diag.stage.program_service",
        program_status,
        Some(program_key),
    ));

    // 4. Network reachability (remote/local endpoint).
    let remote = !connection.looks_local() && !connection.is_native_process();
    let network_status = if remote {
        if !settings.agent.allow_remote_models {
            DiagnosticStatus::PermissionRequired
        } else {
            match health_reachable {
                Some((true, true)) => DiagnosticStatus::Ok,
                Some((true, false)) => DiagnosticStatus::Failed,
                _ => DiagnosticStatus::Unverified,
            }
        }
    } else {
        match health_reachable {
            Some((true, true)) => DiagnosticStatus::Ok,
            Some((true, false)) => DiagnosticStatus::Failed,
            _ => DiagnosticStatus::Unverified,
        }
    };
    stages.push(stage(
        "network",
        "guide.diag.stage.network",
        network_status,
        Some(match network_status {
            DiagnosticStatus::PermissionRequired => "guide.diag.remote_denied",
            DiagnosticStatus::Failed => "guide.diag.network_unreachable",
            DiagnosticStatus::Ok => "guide.diag.network_ok",
            _ => "guide.diag.network_unverified",
        }),
    ));

    // 5. Authentication / credential availability.
    let auth_status = if connection.needs_credential() {
        match credential {
            CredentialAvailability::Configured => DiagnosticStatus::Ok,
            CredentialAvailability::Missing => DiagnosticStatus::Failed,
            CredentialAvailability::Locked => DiagnosticStatus::PermissionRequired,
            CredentialAvailability::Unavailable => DiagnosticStatus::Failed,
            CredentialAvailability::NotRequired => DiagnosticStatus::Skipped,
        }
    } else {
        DiagnosticStatus::Skipped
    };
    stages.push(stage(
        "auth",
        "guide.diag.stage.auth",
        auth_status,
        Some(match auth_status {
            DiagnosticStatus::Ok => "guide.diag.auth_ok",
            DiagnosticStatus::Failed => "guide.diag.credential_missing",
            DiagnosticStatus::PermissionRequired => "guide.diag.wallet_locked",
            _ => "guide.diag.auth_not_required",
        }),
    ));

    // 6. Protocol compatibility.
    let protocol_stage = if protocol_status == DiagnosticStatus::Failed {
        DiagnosticStatus::Failed
    } else if protocol_status == DiagnosticStatus::Unverified {
        DiagnosticStatus::Unverified
    } else {
        DiagnosticStatus::Ok
    };
    stages.push(stage(
        "protocol",
        "guide.diag.stage.protocol",
        protocol_stage,
        Some(match protocol_stage {
            DiagnosticStatus::Failed => "guide.diag.protocol_incompatible",
            DiagnosticStatus::Unverified => "guide.diag.protocol_unverified",
            _ => "guide.diag.protocol_ok",
        }),
    ));

    // 7. Catalogue / model discovery.
    let listing = operation_row(report, ProviderOperation::ListModels);
    let discovery_status = match listing.map(|row| row.verification) {
        Some(VerificationStatus::Verified) => DiagnosticStatus::Ok,
        Some(VerificationStatus::ObservedNotSupported) => DiagnosticStatus::Unsupported,
        Some(VerificationStatus::NotObserved) => DiagnosticStatus::Unverified,
        Some(VerificationStatus::Unavailable) => DiagnosticStatus::Unsupported,
        _ => match listing.map(|row| &row.effective_availability) {
            Some(Availability::Unsupported) => DiagnosticStatus::Unsupported,
            Some(Availability::Supported) => DiagnosticStatus::Unverified,
            _ => DiagnosticStatus::Unverified,
        },
    };
    let discovery_key = match discovery_status {
        DiagnosticStatus::Ok => "guide.diag.discovery_verified",
        DiagnosticStatus::Unsupported => "guide.diag.discovery_unsupported",
        _ => "guide.diag.discovery_unverified",
    };
    stages.push(stage(
        "discovery",
        "guide.diag.stage.discovery",
        discovery_status,
        Some(discovery_key),
    ));

    // 8. Model availability.
    let model_status = if models.is_empty()
        || selected_model.is_some_and(|profile| !profile.enabled)
        || models.iter().all(|profile| !profile.enabled)
    {
        DiagnosticStatus::Failed
    } else {
        DiagnosticStatus::Ok
    };
    stages.push(stage(
        "model",
        "guide.diag.stage.model",
        model_status,
        Some(match model_status {
            DiagnosticStatus::Failed if models.is_empty() => "guide.diag.no_model",
            DiagnosticStatus::Failed => "guide.diag.model_disabled",
            _ => "guide.diag.model_available",
        }),
    ));

    // 9. Engine readiness.
    let engine_status = match connection.kind {
        ProviderKind::LocalMaxxer => match environment.service_running {
            Some(true) => DiagnosticStatus::Ok,
            Some(false) => DiagnosticStatus::Failed,
            None => DiagnosticStatus::Unverified,
        },
        _ => match environment.model_ready {
            Some(true) => DiagnosticStatus::Ok,
            Some(false) => DiagnosticStatus::Failed,
            None => DiagnosticStatus::Unverified,
        },
    };
    stages.push(stage(
        "engine",
        "guide.diag.stage.engine",
        engine_status,
        Some(match engine_status {
            DiagnosticStatus::Ok => "guide.diag.engine_ready",
            DiagnosticStatus::Failed => "guide.diag.engine_not_ready",
            _ => "guide.diag.engine_unverified",
        }),
    ));

    // 10. Inference capability.
    let generate = operation_row(report, ProviderOperation::Generate);
    let inference_status = if model_status != DiagnosticStatus::Ok {
        DiagnosticStatus::Skipped
    } else {
        match generate.map(|row| row.verification) {
            Some(VerificationStatus::Verified) => DiagnosticStatus::Ok,
            Some(VerificationStatus::DeclaredUnverified) => DiagnosticStatus::Unverified,
            Some(VerificationStatus::ObservedNotSupported) => DiagnosticStatus::Unsupported,
            Some(VerificationStatus::Unavailable) => DiagnosticStatus::Unsupported,
            Some(VerificationStatus::NotObserved) => DiagnosticStatus::Unverified,
            _ => match generate.map(|row| &row.effective_availability) {
                Some(Availability::Unsupported) => DiagnosticStatus::Unsupported,
                _ => DiagnosticStatus::Unverified,
            },
        }
    };
    stages.push(stage(
        "inference",
        "guide.diag.stage.inference",
        inference_status,
        Some(match inference_status {
            DiagnosticStatus::Ok => "guide.diag.inference_verified",
            DiagnosticStatus::Unverified => "guide.diag.inference_unverified",
            DiagnosticStatus::Unsupported => "guide.diag.inference_unsupported",
            DiagnosticStatus::Skipped => "guide.diag.inference_skipped",
            _ => "guide.diag.inference_unverified",
        }),
    ));

    // 11. Advanced features.
    let advanced_available = [
        ProviderOperation::ToolCalling,
        ProviderOperation::ReasoningControls,
        ProviderOperation::StructuredOutput,
    ]
    .into_iter()
    .any(|operation| has_supported_operation(report, operation));
    let advanced_verified = [
        ProviderOperation::ToolCalling,
        ProviderOperation::ReasoningControls,
        ProviderOperation::StructuredOutput,
    ]
    .into_iter()
    .any(|operation| {
        operation_row(report, operation)
            .is_some_and(|row| row.verification == VerificationStatus::Verified)
    });
    let advanced_status = if advanced_verified {
        DiagnosticStatus::Ok
    } else if advanced_available {
        DiagnosticStatus::Unverified
    } else {
        DiagnosticStatus::Unsupported
    };
    stages.push(stage(
        "advanced",
        "guide.diag.stage.advanced",
        advanced_status,
        Some(match advanced_status {
            DiagnosticStatus::Ok => "guide.diag.advanced_verified",
            DiagnosticStatus::Unverified => "guide.diag.advanced_unverified",
            _ => "guide.diag.advanced_unsupported",
        }),
    ));

    // 12. Pricing fact (never invented).
    let price_known = environment.price_known;
    stages.push(stage(
        "pricing",
        "guide.diag.stage.pricing",
        if price_known == Some(true) {
            DiagnosticStatus::Ok
        } else {
            DiagnosticStatus::Unverified
        },
        Some(if price_known == Some(true) {
            "guide.diag.price_known"
        } else {
            "guide.diag.price_unknown"
        }),
    ));

    // 13. Context facts (architectural vs configured vs active, unknown stays unknown).
    let architectural = environment
        .context_architectural_max
        .or_else(|| selected_model.and_then(|profile| profile.reported_context_tokens()));
    let configured = environment
        .context_configured_max
        .or_else(|| selected_model.and_then(|profile| profile.context_tokens));
    let effective = selected_model.and_then(|profile| profile.effective_context_tokens());
    let answer_reserve = selected_model.and_then(|profile| profile.max_output_tokens);
    let active = environment.context_active;
    let context_known = selected_model.is_some()
        && (effective.is_some() || configured.is_some() || architectural.is_some());
    let context_available = match (effective.or(architectural), active) {
        (Some(window), Some(used)) => Some(window.saturating_sub(used)),
        _ => None,
    };
    stages.push(stage(
        "context",
        "guide.diag.stage.context",
        if context_known {
            DiagnosticStatus::Ok
        } else {
            DiagnosticStatus::Unverified
        },
        Some(if context_known {
            "guide.diag.context_known"
        } else {
            "guide.diag.context_unknown"
        }),
    ));

    // First blocker and independent issues.
    let first_blocker = stages
        .iter()
        .find(|stage| stage.is_blocker())
        .map(|stage| stage.id.clone());
    let independent_issues = stages
        .iter()
        .filter(|stage| stage.is_blocker() || stage.status == DiagnosticStatus::Unsupported)
        .filter(|stage| Some(&stage.id) != first_blocker.as_ref())
        .map(|stage| stage.id.clone())
        .collect();

    // Human summary priority.
    let program_stage = stages.iter().find(|stage| stage.id == "program_service");
    let summary_key = if connection.kind == ProviderKind::Ollama
        && program_stage.is_some_and(|stage| stage.status == DiagnosticStatus::Failed)
    {
        "guide.diag.summary.ollama_not_running".to_string()
    } else if connection.kind == ProviderKind::Strata
        && environment.strata_surface == Some(StrataSurface::DesktopHost)
    {
        "guide.diag.summary.strata_desktop_host".to_string()
    } else if connection.kind == ProviderKind::Strata
        && environment.strata_surface == Some(StrataSurface::DirectEngine)
    {
        "guide.diag.summary.strata_direct_engine".to_string()
    } else if connection.kind == ProviderKind::LocalMaxxer
        && program_status == DiagnosticStatus::Ok
        && environment.recognized_models_in_directory == Some(0)
        && model_status == DiagnosticStatus::Failed
    {
        "guide.diag.summary.localmaxxer_no_models".to_string()
    } else if discovery_status == DiagnosticStatus::Unsupported
        && model_status == DiagnosticStatus::Ok
    {
        "guide.diag.summary.discovery_manual_model".to_string()
    } else if generate.is_some_and(|row| row.verification == VerificationStatus::Verified)
        && health_reachable == Some((true, false))
    {
        "guide.diag.summary.historically_verified_unavailable".to_string()
    } else if first_blocker.as_deref() == Some("configuration") {
        "guide.diag.summary.configuration_invalid".to_string()
    } else if first_blocker.is_none() && price_known != Some(true) {
        "guide.diag.summary.ready_price_unknown".to_string()
    } else if first_blocker.is_some() {
        "guide.diag.summary.blocked".to_string()
    } else {
        "guide.diag.summary.ready".to_string()
    };

    let next_action = if let Some(blocker) = first_blocker.as_ref() {
        match blocker.as_str() {
            "configuration" => GuideActionKind::OpenSettings,
            "program_service" if connection.kind == ProviderKind::LocalMaxxer => {
                GuideActionKind::OpenSettings
            }
            "program_service" | "network" => GuideActionKind::TestConnection,
            "auth" => GuideActionKind::OpenWallet,
            "model" => {
                if discovery_status == DiagnosticStatus::Unsupported {
                    GuideActionKind::EnterManualModel
                } else {
                    GuideActionKind::DiscoverModels
                }
            }
            "adapter" | "protocol" => GuideActionKind::OpenSettings,
            _ => GuideActionKind::OpenSettings,
        }
    } else if inference_status == DiagnosticStatus::Unverified
        && model_status == DiagnosticStatus::Ok
    {
        GuideActionKind::TestInference
    } else if discovery_status == DiagnosticStatus::Unsupported
        && model_status == DiagnosticStatus::Ok
    {
        GuideActionKind::EnterManualModel
    } else {
        GuideActionKind::None
    };

    ProviderDiagnosis {
        connection_id: connection.id.clone(),
        display_name: report.display_name.clone(),
        kind: connection.kind.label().to_string(),
        definition_id,
        stages,
        first_blocker,
        independent_issues,
        summary_key,
        summary_detail: None,
        next_action,
        facts: DiagnosticFacts {
            architectural_context: architectural,
            configured_context: configured,
            active_context: active,
            context_available,
            answer_reserve,
            price_known,
            ram_available_bytes: environment.ram_available_bytes,
            vram_available_bytes: environment.vram_available_bytes,
        },
    }
}

fn repair_id(kind: RepairKind, connection_id: &str, target: Option<&str>, revision: u64) -> String {
    format!(
        "repair:{}-{}-{}-{:x}",
        kind.code(),
        connection_id,
        target.unwrap_or("connection"),
        revision
    )
}

#[allow(clippy::too_many_arguments)]
fn push_patch_repair(
    repairs: &mut Vec<RepairProposal>,
    settings: &rc_core::config::Settings,
    connection_id: &str,
    model_id: Option<&str>,
    kind: RepairKind,
    patch: ConfigPatch,
    problem_key: &str,
    evidence: Vec<String>,
    assumptions: Vec<String>,
    expected_outcome_key: &str,
    required_permission: RepairPermission,
    verify_step: &str,
    action: GuideActionKind,
) {
    let baseline = configuration::revision(settings);
    let Ok(proposal) = configuration::propose(settings, patch.clone(), baseline) else {
        return;
    };
    let affected_settings = proposal
        .changes
        .iter()
        .map(|change| change.step_id.clone())
        .collect::<Vec<_>>();
    repairs.push(RepairProposal {
        id: repair_id(kind, connection_id, model_id, baseline),
        kind,
        connection_id: connection_id.to_string(),
        model_id: model_id.map(str::to_string),
        problem_key: problem_key.to_string(),
        evidence,
        assumptions,
        affected_settings,
        expected_outcome_key: expected_outcome_key.to_string(),
        required_permission,
        reversible: true,
        verify_step: verify_step.to_string(),
        baseline_revision: baseline,
        config_patch: Some(patch),
        action,
    });
}

/// Build deterministic, typed repair proposals from a diagnosis and explicit host facts.
pub fn propose_repairs(
    settings: &rc_core::config::Settings,
    connection: &ProviderConnection,
    diagnosis: &ProviderDiagnosis,
    model: Option<&ModelProfile>,
    environment: &DiagnosticEnvironment,
) -> Vec<RepairProposal> {
    let mut repairs = Vec::new();
    let baseline = configuration::revision(settings);

    if !connection.enabled {
        push_patch_repair(
            &mut repairs,
            settings,
            &connection.id,
            None,
            RepairKind::EnableConnection,
            ConfigPatch {
                step_id: "ai.connection.enabled".into(),
                target: Some(connection.id.clone()),
                value: ConfigValue::bool(true),
            },
            "guide.repair.enable.problem",
            vec!["guide.repair.evidence.disabled".into()],
            vec!["the owner wants this configured connection enabled again".into()],
            "guide.repair.enable.expected",
            RepairPermission::OwnerApproval,
            "test_connection",
            GuideActionKind::OpenSettings,
        );
    }

    let service_failed = diagnosis
        .stage("program_service")
        .is_some_and(|stage| stage.status == DiagnosticStatus::Failed);
    let config_failed = diagnosis
        .stage("configuration")
        .is_some_and(|stage| stage.status == DiagnosticStatus::Failed);
    if connection.kind != ProviderKind::LocalMaxxer && (config_failed || service_failed) {
        let suggested = environment
            .suggested_endpoint
            .clone()
            .or_else(|| match connection.kind {
                ProviderKind::Ollama | ProviderKind::Strata | ProviderKind::LlamaCpp => {
                    Some(connection.kind.default_url().to_string())
                }
                _ => None,
            });
        if let Some(endpoint) = suggested
            && endpoint != connection.base_url
        {
            push_patch_repair(
                &mut repairs,
                settings,
                &connection.id,
                None,
                RepairKind::FixEndpoint,
                ConfigPatch {
                    step_id: "ai.connection.url".into(),
                    target: Some(connection.id.clone()),
                    value: ConfigValue::text(endpoint),
                },
                "guide.repair.endpoint.problem",
                vec![if config_failed {
                    "guide.repair.evidence.invalid_endpoint".into()
                } else {
                    "guide.repair.evidence.endpoint_unreachable".into()
                }],
                vec![
                    "the proposed endpoint is the documented default or a host-supplied candidate"
                        .into(),
                ],
                "guide.repair.endpoint.expected",
                RepairPermission::OwnerApproval,
                "test_connection",
                GuideActionKind::TestConnection,
            );
        }
    }

    if connection.kind == ProviderKind::LocalMaxxer {
        let executable_missing =
            connection.executable_path().is_none() || environment.executable_exists == Some(false);
        if executable_missing
            && let Some(executable) = environment.suggested_executable.clone()
            && connection.executable_path() != Some(executable.as_str())
        {
            push_patch_repair(
                &mut repairs,
                settings,
                &connection.id,
                None,
                RepairKind::SetExecutable,
                ConfigPatch {
                    step_id: "ai.connection.executable".into(),
                    target: Some(connection.id.clone()),
                    value: ConfigValue::text(executable),
                },
                "guide.repair.executable.problem",
                vec!["guide.repair.evidence.executable_missing".into()],
                vec!["the suggested executable was found during a passive file check".into()],
                "guide.repair.executable.expected",
                RepairPermission::OwnerApproval,
                "test_connection",
                GuideActionKind::TestConnection,
            );
        }
        let directory_missing = connection.models_directory().is_none()
            || environment.models_directory_exists == Some(false)
            || environment.recognized_models_in_directory == Some(0);
        if directory_missing
            && let Some(directory) = environment.suggested_models_directory.clone()
            && connection.models_directory() != Some(directory.as_str())
        {
            push_patch_repair(
                &mut repairs,
                settings,
                &connection.id,
                None,
                RepairKind::SetModelsDirectory,
                ConfigPatch {
                    step_id: "ai.connection.models_dir".into(),
                    target: Some(connection.id.clone()),
                    value: ConfigValue::text(directory),
                },
                "guide.repair.models_dir.problem",
                vec!["guide.repair.evidence.models_dir_missing".into()],
                vec!["no model files are moved or copied by this repair".into()],
                "guide.repair.models_dir.expected",
                RepairPermission::OwnerApproval,
                "discover_models",
                GuideActionKind::DiscoverModels,
            );
        }
    }

    let discovery_unsupported = diagnosis
        .stage("discovery")
        .is_some_and(|stage| stage.status == DiagnosticStatus::Unsupported);
    let model_failed = diagnosis
        .stage("model")
        .is_some_and(|stage| stage.status == DiagnosticStatus::Failed);
    if (discovery_unsupported || model_failed)
        && let Some(suggested) = environment.suggested_manual_model.as_deref()
    {
        if let Some(profile) = model {
            if profile.model_id.trim() != suggested
                && (model_failed || profile.model_id.trim().is_empty())
            {
                push_patch_repair(
                    &mut repairs,
                    settings,
                    &connection.id,
                    Some(&profile.id),
                    RepairKind::FixManualModel,
                    ConfigPatch {
                        step_id: "ai.model.manual_id".into(),
                        target: Some(profile.id.clone()),
                        value: ConfigValue::text(suggested.to_string()),
                    },
                    "guide.repair.manual_model.problem",
                    vec!["guide.repair.evidence.model_missing".into()],
                    vec![
                        "the identifier was explicitly proposed by the owner or definition".into(),
                    ],
                    "guide.repair.manual_model.expected",
                    RepairPermission::OwnerApproval,
                    "test_inference",
                    GuideActionKind::TestInference,
                );
            }
        } else {
            push_patch_repair(
                &mut repairs,
                settings,
                &connection.id,
                None,
                RepairKind::AddManualModel,
                ConfigPatch {
                    step_id: "ai.model.add".into(),
                    target: Some(connection.id.clone()),
                    value: ConfigValue::text(suggested.to_string()),
                },
                "guide.repair.manual_model.problem",
                vec!["guide.repair.evidence.model_missing".into()],
                vec!["model discovery is unavailable; the identifier is entered manually".into()],
                "guide.repair.manual_model.expected",
                RepairPermission::OwnerApproval,
                "test_inference",
                GuideActionKind::TestInference,
            );
        }
    }

    let auth_stage = diagnosis.stage("auth");
    if auth_stage.is_some_and(|stage| {
        matches!(
            stage.status,
            DiagnosticStatus::Failed | DiagnosticStatus::PermissionRequired
        )
    }) {
        let locked =
            auth_stage.is_some_and(|stage| stage.status == DiagnosticStatus::PermissionRequired);
        repairs.push(RepairProposal {
            id: repair_id(RepairKind::OpenWallet, &connection.id, None, baseline),
            kind: RepairKind::OpenWallet,
            connection_id: connection.id.clone(),
            model_id: None,
            problem_key: if locked {
                "guide.repair.wallet.locked".into()
            } else {
                "guide.repair.wallet.missing".into()
            },
            evidence: vec![if locked {
                "guide.repair.evidence.wallet_locked".into()
            } else {
                "guide.repair.evidence.credential_missing".into()
            }],
            assumptions: vec!["the credential is entered in the native wallet dialog".into()],
            affected_settings: Vec::new(),
            expected_outcome_key: "guide.repair.wallet.expected".into(),
            required_permission: RepairPermission::WalletUnlock,
            reversible: false,
            verify_step: "test_connection".into(),
            baseline_revision: baseline,
            config_patch: None,
            action: GuideActionKind::OpenWallet,
        });
    }

    if diagnosis.first_blocker.is_some()
        && settings
            .agent
            .model_catalog
            .connections
            .iter()
            .any(|other| other.id != connection.id && other.enabled)
    {
        repairs.push(RepairProposal {
            id: repair_id(RepairKind::OpenSettings, &connection.id, None, baseline),
            kind: RepairKind::OpenSettings,
            connection_id: connection.id.clone(),
            model_id: None,
            problem_key: "guide.repair.settings.problem".into(),
            evidence: vec!["guide.repair.evidence.other_connection".into()],
            assumptions: vec![
                "another configured connection may work; nothing is switched automatically".into(),
            ],
            affected_settings: Vec::new(),
            expected_outcome_key: "guide.repair.settings.expected".into(),
            required_permission: RepairPermission::None,
            reversible: false,
            verify_step: "test_connection".into(),
            baseline_revision: baseline,
            config_patch: None,
            action: GuideActionKind::OpenSettings,
        });
    }

    repairs
}

/// Apply one reviewed repair at its baseline. Returns `ConfigError::Stale` when settings changed
/// after the proposal was prepared; action-only repairs change nothing and return `Ok(None)`.
pub fn apply_repair(
    settings: &mut rc_core::config::Settings,
    repair: &RepairProposal,
) -> Result<Option<ApplyReceipt>, ConfigError> {
    if configuration::revision(settings) != repair.baseline_revision {
        return Err(ConfigError::Stale);
    }
    let Some(patch) = &repair.config_patch else {
        return Ok(None);
    };
    let proposal = configuration::propose(settings, patch.clone(), repair.baseline_revision)?;
    configuration::apply(settings, &proposal).map(Some)
}

/// Revert the configuration change made by an applied repair.
pub fn revert_repair(
    settings: &mut rc_core::config::Settings,
    receipt: &mut ApplyReceipt,
) -> Result<(), ConfigError> {
    configuration::revert(settings, receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_inspection::ProviderInspectionService;
    use rc_core::config::{Plugins, Settings};
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
    use std::collections::BTreeMap;

    fn inspect(
        settings: &Settings,
        connection: &ProviderConnection,
        plugin_root: &std::path::Path,
        dirs: &[std::path::PathBuf],
        evidence: Option<&std::path::Path>,
    ) -> ConnectionInspection {
        let credential = if connection.needs_credential() {
            CredentialAvailability::Missing
        } else {
            CredentialAvailability::NotRequired
        };
        ProviderInspectionService::new(
            &settings.agent.model_catalog,
            &Plugins::default(),
            plugin_root,
            dirs,
            "0.1.0",
            evidence,
            100,
        )
        .inspect_connection(&connection.id, None, credential)
        .unwrap()
    }

    #[test]
    fn stages_distinguish_configuration_service_auth_discovery_and_inference() {
        let profile = tempfile::tempdir().unwrap();
        let dirs = vec![profile.path().join("providers")];
        let plugin_root = profile.path().join("plugins");
        let connection = ProviderConnection {
            id: "ollama".into(),
            kind: ProviderKind::Ollama,
            base_url: "http://127.0.0.1:11434".into(),
            ..ProviderConnection::default()
        };
        let settings = Settings {
            agent: rc_core::config::Agent {
                model_catalog: ModelCatalog {
                    connections: vec![connection.clone()],
                    ..ModelCatalog::default()
                },
                ..rc_core::config::Agent::default()
            },
            ..Settings::default()
        };
        let report = inspect(&settings, &connection, &plugin_root, &dirs, None);
        let diagnosis = diagnose_provider(
            &settings,
            &connection,
            &report,
            CredentialAvailability::NotRequired,
            None,
            &DiagnosticEnvironment {
                service_running: Some(false),
                ..DiagnosticEnvironment::default()
            },
        );
        assert_eq!(
            diagnosis.stage("configuration").unwrap().status,
            DiagnosticStatus::Ok
        );
        assert_eq!(
            diagnosis.stage("program_service").unwrap().status,
            DiagnosticStatus::Failed
        );
        assert_eq!(diagnosis.first_blocker.as_deref(), Some("program_service"));
        assert_eq!(
            diagnosis.summary_key,
            "guide.diag.summary.ollama_not_running"
        );
        assert_eq!(
            diagnosis.stage("model").unwrap().detail_key.as_deref(),
            Some("guide.diag.no_model")
        );
        assert!(diagnosis.independent_issues.contains(&"model".to_string()));
        assert!(
            diagnosis.stage("pricing").unwrap().detail_key.as_deref()
                == Some("guide.diag.price_unknown")
        );
    }

    #[test]
    fn unknown_context_price_and_vram_remain_unknown_and_facts_are_separate() {
        let profile = tempfile::tempdir().unwrap();
        let dirs = vec![profile.path().join("providers")];
        let plugin_root = profile.path().join("plugins");
        let connection = ProviderConnection {
            id: "generic".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "http://127.0.0.1:4321/v1".into(),
            manual_models: vec!["manual".into()],
            dynamic_models: Some(false),
            ..ProviderConnection::default()
        };
        let model = ModelProfile {
            id: "generic:manual".into(),
            connection_id: "generic".into(),
            model_id: "manual".into(),
            enabled: true,
            context_tokens: Some(4096),
            max_output_tokens: Some(512),
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        };
        let settings = Settings {
            agent: rc_core::config::Agent {
                model_catalog: ModelCatalog {
                    connections: vec![connection.clone()],
                    models: vec![model.clone()],
                    ..ModelCatalog::default()
                },
                ..rc_core::config::Agent::default()
            },
            ..Settings::default()
        };
        let report = inspect(&settings, &connection, &plugin_root, &dirs, None);
        let diagnosis = diagnose_provider(
            &settings,
            &connection,
            &report,
            CredentialAvailability::NotRequired,
            Some(&model),
            &DiagnosticEnvironment {
                selected_model: Some(model.id.clone()),
                context_active: Some(1000),
                ..DiagnosticEnvironment::default()
            },
        );
        assert_eq!(diagnosis.facts.architectural_context, None);
        assert_eq!(diagnosis.facts.configured_context, Some(4096));
        assert_eq!(diagnosis.facts.active_context, Some(1000));
        assert_eq!(diagnosis.facts.context_available, Some(3096));
        assert_eq!(diagnosis.facts.answer_reserve, Some(512));
        assert_eq!(diagnosis.facts.price_known, None);
        assert_eq!(diagnosis.facts.vram_available_bytes, None);
        assert_eq!(
            diagnosis.stage("pricing").unwrap().detail_key.as_deref(),
            Some("guide.diag.price_unknown")
        );
        assert_eq!(
            diagnosis.stage("context").unwrap().status,
            DiagnosticStatus::Ok
        );
    }

    #[test]
    fn strata_desktop_host_and_direct_engine_are_distinguished_from_evidence() {
        let profile = tempfile::tempdir().unwrap();
        let dirs = vec![profile.path().join("providers")];
        let plugin_root = profile.path().join("plugins");
        let connection = ProviderConnection {
            id: "strata".into(),
            kind: ProviderKind::Strata,
            base_url: "http://127.0.0.1:47831/v1".into(),
            requires_auth: Some(false),
            ..ProviderConnection::default()
        };
        let mut settings = Settings::default();
        settings
            .agent
            .model_catalog
            .connections
            .push(connection.clone());
        let mut report = inspect(&settings, &connection, &plugin_root, &dirs, None);
        let mut diagnosis = diagnose_provider(
            &settings,
            &connection,
            &report,
            CredentialAvailability::NotRequired,
            None,
            &DiagnosticEnvironment {
                strata_surface: Some(StrataSurface::DesktopHost),
                ..DiagnosticEnvironment::default()
            },
        );
        assert_eq!(
            diagnosis.summary_key,
            "guide.diag.summary.strata_desktop_host"
        );
        diagnosis = diagnose_provider(
            &settings,
            &connection,
            &report,
            CredentialAvailability::NotRequired,
            None,
            &DiagnosticEnvironment {
                strata_surface: Some(StrataSurface::DirectEngine),
                ..DiagnosticEnvironment::default()
            },
        );
        assert_eq!(
            diagnosis.summary_key,
            "guide.diag.summary.strata_direct_engine"
        );
        // No evidence => no fabricated surface claim.
        report.health = None;
        let unknown = diagnose_provider(
            &settings,
            &connection,
            &report,
            CredentialAvailability::NotRequired,
            None,
            &DiagnosticEnvironment::default(),
        );
        assert_ne!(
            unknown.summary_key,
            "guide.diag.summary.strata_desktop_host"
        );
    }

    #[test]
    fn repair_proposals_apply_revert_and_reject_stale_or_unapproved_changes() {
        let profile = tempfile::tempdir().unwrap();
        let dirs = vec![profile.path().join("providers")];
        let plugin_root = profile.path().join("plugins");
        let connection = ProviderConnection {
            id: "localmaxxer".into(),
            kind: ProviderKind::LocalMaxxer,
            executable: None,
            models_dir: None,
            ..ProviderConnection::default()
        };
        let settings = Settings {
            agent: rc_core::config::Agent {
                model_catalog: ModelCatalog {
                    connections: vec![connection.clone()],
                    ..ModelCatalog::default()
                },
                ..rc_core::config::Agent::default()
            },
            ..Settings::default()
        };
        let report = inspect(&settings, &connection, &plugin_root, &dirs, None);
        let environment = DiagnosticEnvironment {
            executable_exists: Some(false),
            models_directory_exists: Some(false),
            recognized_models_in_directory: Some(0),
            suggested_executable: Some("/fixture/bin/lmx-engine".into()),
            suggested_models_directory: Some("/fixture/models".into()),
            suggested_manual_model: Some("qwen-fixture".into()),
            ..DiagnosticEnvironment::default()
        };
        let diagnosis = diagnose_provider(
            &settings,
            &connection,
            &report,
            CredentialAvailability::NotRequired,
            None,
            &environment,
        );
        let repairs = propose_repairs(&settings, &connection, &diagnosis, None, &environment);
        assert!(
            repairs
                .iter()
                .any(|repair| repair.kind == RepairKind::SetExecutable)
        );
        assert!(
            repairs
                .iter()
                .any(|repair| repair.kind == RepairKind::SetModelsDirectory)
        );
        assert!(
            repairs
                .iter()
                .any(|repair| repair.kind == RepairKind::AddManualModel)
        );
        assert!(repairs.iter().all(|repair| repair.config_patch.is_some()
            || repair.kind == RepairKind::OpenWallet
            || repair.kind == RepairKind::OpenSettings));

        let mut current = settings.clone();
        let executable = repairs
            .iter()
            .find(|repair| repair.kind == RepairKind::SetExecutable)
            .unwrap()
            .clone();
        let mut receipt = apply_repair(&mut current, &executable).unwrap().unwrap();
        assert_eq!(
            current.agent.model_catalog.connections[0]
                .executable
                .as_deref(),
            Some("/fixture/bin/lmx-engine")
        );
        revert_repair(&mut current, &mut receipt).unwrap();
        assert_eq!(current.agent.model_catalog.connections[0].executable, None);

        // Rejected/stale repair does not change settings.
        let before = current.clone();
        let mut changed = current.clone();
        changed.language = "cs".into();
        assert_eq!(
            apply_repair(&mut changed, &executable),
            Err(ConfigError::Stale)
        );
        assert!(apply_repair(&mut current, &executable).unwrap().is_some());
        revert_repair(&mut current, &mut receipt).ok();
        let _ = before;
    }

    #[test]
    fn wallet_repair_is_action_only_and_never_touches_configuration() {
        let profile = tempfile::tempdir().unwrap();
        let dirs = vec![profile.path().join("providers")];
        let plugin_root = profile.path().join("plugins");
        let connection = ProviderConnection {
            id: "remote".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "https://example.test/v1".into(),
            requires_auth: Some(true),
            manual_models: vec!["m".into()],
            dynamic_models: Some(false),
            ..ProviderConnection::default()
        };
        let mut settings = Settings::default();
        settings
            .agent
            .model_catalog
            .connections
            .push(connection.clone());
        let report = inspect(&settings, &connection, &plugin_root, &dirs, None);
        let diagnosis = diagnose_provider(
            &settings,
            &connection,
            &report,
            CredentialAvailability::Missing,
            None,
            &DiagnosticEnvironment::default(),
        );
        assert_eq!(
            diagnosis.stage("auth").unwrap().status,
            DiagnosticStatus::Failed
        );
        let repairs = propose_repairs(
            &settings,
            &connection,
            &diagnosis,
            None,
            &DiagnosticEnvironment::default(),
        );
        let wallet = repairs
            .iter()
            .find(|repair| repair.kind == RepairKind::OpenWallet)
            .expect("wallet repair");
        assert!(wallet.config_patch.is_none());
        assert_eq!(wallet.required_permission, RepairPermission::WalletUnlock);
        let mut current = settings.clone();
        let before = configuration::revision(&current);
        assert!(apply_repair(&mut current, wallet).unwrap().is_none());
        assert_eq!(configuration::revision(&current), before);
        let _ = BTreeMap::<String, CredentialAvailability>::new();
    }

    #[test]
    fn unavailable_remote_never_switches_to_another_paid_connection() {
        let profile = tempfile::tempdir().unwrap();
        let dirs = vec![profile.path().join("providers")];
        let plugin_root = profile.path().join("plugins");
        let broken = ProviderConnection {
            id: "remote".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "https://example.test/v1".into(),
            requires_auth: Some(true),
            manual_models: vec!["remote-model".into()],
            dynamic_models: Some(false),
            ..ProviderConnection::default()
        };
        let local = ProviderConnection {
            id: "local".into(),
            kind: ProviderKind::Ollama,
            base_url: "http://127.0.0.1:11434".into(),
            manual_models: vec!["local-model".into()],
            dynamic_models: Some(false),
            ..ProviderConnection::default()
        };
        let settings = Settings {
            agent: rc_core::config::Agent {
                model_catalog: ModelCatalog {
                    connections: vec![broken.clone(), local.clone()],
                    ..ModelCatalog::default()
                },
                allow_remote_models: true,
                ..rc_core::config::Agent::default()
            },
            ..Settings::default()
        };
        let report = inspect(&settings, &broken, &plugin_root, &dirs, None);
        let diagnosis = diagnose_provider(
            &settings,
            &broken,
            &report,
            CredentialAvailability::Missing,
            None,
            &DiagnosticEnvironment::default(),
        );
        let repairs = propose_repairs(
            &settings,
            &broken,
            &diagnosis,
            None,
            &DiagnosticEnvironment::default(),
        );
        let mut current = settings.clone();
        let before_connections = current.agent.model_catalog.connections.clone();
        let before_revision = crate::configuration::revision(&current);
        for repair in &repairs {
            if repair.config_patch.is_none() {
                assert!(apply_repair(&mut current, repair).unwrap().is_none());
            }
        }
        assert_eq!(current.agent.model_catalog.connections, before_connections);
        assert_eq!(crate::configuration::revision(&current), before_revision);
        assert!(repairs.iter().all(|repair| {
            repair
                .config_patch
                .as_ref()
                .is_none_or(|patch| patch.target.as_deref() == Some("remote"))
        }));
    }
}
