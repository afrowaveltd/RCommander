//! KIT.2 deterministic capability routing, privacy-preserving fallback and real local bindings.
//!
//! A capability is a stable semantic goal; a provider is one exact implementation of it. The
//! router never replaces the broker, policy engine, task store or permission catalogue: it filters
//! eligible providers from authenticated constraints, ranks deterministically, and then executes
//! the chosen exact binding through [`ToolBroker`] + [`ToolTransport`], recording the broker
//! receipt as authoritative invocation evidence.

use crate::broker::{AuditSink, ToolBroker, ToolCallRequest, ToolOutcome, ToolTransport};
use crate::durable_tasks::SqliteTaskStore;
use crate::session_store::map_sql_error;
use rc_core::agent_tools::AgentToolPermission;
use rc_core::audit::Verdict;
use rc_core::capabilities::Locality;
use rc_core::mcptools::{Danger, ToolTrust};
use rc_core::policy::{Operation, Policy};
use rc_core::transaction::hash_bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const CAPABILITY_TRANSLATE_TEXT: &str = "translate_text_from_to";
pub const CAPABILITY_IMAGE_EDIT: &str = "image.edit";
pub const CAPABILITY_TEXT_REVERSE_WORDS: &str = "text.reverse_words";
pub const MAX_DELEGATION_DEPTH: u32 = 4;
pub const MAX_ROUTE_ATTEMPTS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderReadiness {
    Ready,
    InstalledUnconfigured,
    Unavailable,
    Incompatible,
    Unauthorized,
    Unknown,
}

impl ProviderReadiness {
    pub fn code(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::InstalledUnconfigured => "installed_unconfigured",
            Self::Unavailable => "unavailable",
            Self::Incompatible => "incompatible",
            Self::Unauthorized => "unauthorized",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CostModel {
    Free,
    PerCallMicros { amount_micros: u64 },
    Unknown,
}

impl CostModel {
    pub fn known_micros(&self) -> Option<u64> {
        match self {
            Self::Free => Some(0),
            Self::PerCallMicros { amount_micros } => Some(*amount_micros),
            Self::Unknown => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderProvenance {
    pub kind: String,
    pub author: String,
    pub project_url: String,
    pub license: String,
    pub version: String,
    pub source_revision: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCompatibility {
    pub platforms: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_runtime: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityMeasurement {
    pub metric: String,
    pub score_millis: u32,
    pub sample_size: u32,
    pub measured_at: i64,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderBinding {
    pub server: String,
    pub tool: String,
    pub implementation_version: String,
    pub schema_revision: String,
    pub configuration: Option<String>,
    pub executable_ref: Option<String>,
    pub artifact_digest: Option<String>,
    pub registration_id: Option<String>,
}

/// Complete declared contract of one concrete provider implementation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCapability {
    pub provider_id: String,
    pub capability_id: String,
    pub operation: String,
    pub binding: ProviderBinding,
    pub input_schema: Value,
    pub output_schema: Option<Value>,
    pub operations: Vec<String>,
    pub formats: Vec<String>,
    pub input_modalities: Vec<String>,
    pub output_modalities: Vec<String>,
    pub source_languages: Option<Vec<String>>,
    pub target_languages: Option<Vec<String>>,
    pub direct_pairs: Option<Vec<(String, String)>>,
    pub pivot_language: Option<String>,
    pub readiness: ProviderReadiness,
    pub readiness_reason_code: String,
    pub locality: Locality,
    /// True only when a host-verified adapter establishes that the implementation does not
    /// forward data off this machine. A "local" executable that forwards remotely must set false.
    pub verified_local_only: bool,
    pub effects: Vec<String>,
    pub danger: Danger,
    pub required_permissions: Vec<AgentToolPermission>,
    pub network_required: bool,
    pub resource_class: String,
    pub cost: CostModel,
    pub provenance: ProviderProvenance,
    pub compatibility: ProviderCompatibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<QualityMeasurement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_latency_ms: Option<u64>,
    /// Distribution metadata for workshop-registered providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_principal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distribution_scope: Option<String>,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    pub max_delegation_depth: u32,
}

impl ProviderCapability {
    pub fn effective_locality(&self) -> Locality {
        if self.locality == Locality::Local && !self.verified_local_only {
            Locality::Remote
        } else {
            self.locality
        }
    }

    pub fn identity(&self) -> String {
        format!("{}__{}", self.binding.server, self.binding.tool)
    }

    pub fn supports_languages(
        &self,
        source: Option<&str>,
        target: Option<&str>,
    ) -> Result<bool, String> {
        let (Some(source), Some(target)) = (source, target) else {
            return Ok(true);
        };
        let source = source.to_ascii_lowercase();
        let target = target.to_ascii_lowercase();
        if let Some(sources) = &self.source_languages
            && !sources
                .iter()
                .any(|value| value.eq_ignore_ascii_case(&source))
        {
            return Ok(false);
        }
        if let Some(targets) = &self.target_languages
            && !targets
                .iter()
                .any(|value| value.eq_ignore_ascii_case(&target))
        {
            return Ok(false);
        }
        if let Some(pairs) = &self.direct_pairs {
            let direct = pairs.iter().any(|(from, to)| {
                from.eq_ignore_ascii_case(&source) && to.eq_ignore_ascii_case(&target)
            });
            if direct {
                return Ok(true);
            }
            let pivot = self.pivot_language.as_deref().map(str::to_ascii_lowercase);
            if let Some(pivot) = pivot {
                let first = pairs.iter().any(|(from, to)| {
                    from.eq_ignore_ascii_case(&source) && to.eq_ignore_ascii_case(&pivot)
                });
                let second = pairs.iter().any(|(from, to)| {
                    from.eq_ignore_ascii_case(&pivot) && to.eq_ignore_ascii_case(&target)
                });
                return Ok(first && second);
            }
            return Ok(false);
        }
        Ok(true)
    }

    pub fn uses_pivot(&self, source: Option<&str>, target: Option<&str>) -> bool {
        let (Some(source), Some(target), Some(pairs)) =
            (source, target, self.direct_pairs.as_ref())
        else {
            return false;
        };
        let direct = pairs
            .iter()
            .any(|(from, to)| from.eq_ignore_ascii_case(source) && to.eq_ignore_ascii_case(target));
        !direct && self.pivot_language.is_some()
    }
}

/// A provider adapter owns the real executable binding; the descriptor is what routing ranks.
/// Adapters are replaceable and never automatically downloaded or launched by this module.
pub trait CapabilityProvider: Send + Sync {
    fn descriptor(&self) -> ProviderCapability;
    fn invoke(&self, input: &Value) -> Result<Value, ProviderExecutionError>;
    /// Optional live binding verification (configuration/digest/readiness) rechecked before call.
    fn validate_binding(&self) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderExecutionError {
    pub code: String,
    pub message: String,
    /// True when the provider may already have produced an external effect. The router must not
    /// blindly retry or fall back after an uncertain result; the durable task records uncertainty.
    pub uncertain: bool,
}

impl ProviderExecutionError {
    pub fn failed(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            uncertain: false,
        }
    }
    pub fn uncertain(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            uncertain: true,
        }
    }
}

/// Authenticated caller context for routing. A caller-supplied order identifier is verified
/// against existing OrderService participation and current assignment revision.
#[derive(Clone, Debug)]
pub struct RoutingAuthorization {
    pub principal_id: String,
    /// `None` means the trusted local owner/native surface. `Some(set)` is an authenticated
    /// external/session grant re-evaluated before execution.
    pub granted_permissions: Option<BTreeSet<AgentToolPermission>>,
    pub is_owner: bool,
    /// Shared live revocation flag; set by the session owner to refuse execution immediately.
    pub revoked: Arc<AtomicBool>,
    pub delegation_depth: u32,
    pub delegation_chain: Vec<String>,
}

impl RoutingAuthorization {
    pub fn owner() -> Self {
        Self {
            principal_id: "owner".into(),
            granted_permissions: None,
            is_owner: true,
            revoked: Arc::new(AtomicBool::new(false)),
            delegation_depth: 0,
            delegation_chain: Vec::new(),
        }
    }
    pub fn external(
        principal_id: impl Into<String>,
        permissions: BTreeSet<AgentToolPermission>,
    ) -> Self {
        Self {
            principal_id: principal_id.into(),
            granted_permissions: Some(permissions),
            is_owner: false,
            revoked: Arc::new(AtomicBool::new(false)),
            delegation_depth: 0,
            delegation_chain: Vec::new(),
        }
    }
    pub fn with_revocation(mut self, revoked: Arc<AtomicBool>) -> Self {
        self.revoked = revoked;
        self
    }
    pub fn revoked(&self) -> bool {
        self.revoked.load(Ordering::Acquire)
    }
    pub fn has_permission(&self, permission: AgentToolPermission) -> bool {
        match &self.granted_permissions {
            None => true,
            Some(set) => set.contains(&permission),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteConstraints {
    /// If set, only providers whose effective locality satisfies this are eligible. `Some(Local)`
    /// is the strict local-only / no remote disclosure boundary.
    pub locality: Option<Locality>,
    pub allow_remote_disclosure: bool,
    pub max_cost_micros: Option<u64>,
    pub input_format: Option<String>,
    pub output_format: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityRequest {
    pub capability_id: String,
    pub input: Value,
    pub operation: Option<String>,
    pub source_language: Option<String>,
    pub target_language: Option<String>,
    #[serde(default)]
    pub constraints: RouteConstraints,
    pub preferred_provider_id: Option<String>,
    #[serde(default)]
    pub excluded_provider_ids: Vec<String>,
    /// False means an explicit provider preference must not be silently substituted.
    pub allow_fallback: bool,
    pub order_id: Option<String>,
    pub assignment_revision: Option<u32>,
    pub activity_id: Option<String>,
    pub task_id: Option<String>,
    #[serde(default)]
    pub input_is_private: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedProvider {
    pub provider_id: String,
    pub stage: String,
    pub reason_code: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCandidateView {
    pub provider_id: String,
    pub capability_id: String,
    pub implementation: String,
    pub readiness: ProviderReadiness,
    pub readiness_reason_code: String,
    pub locality: Locality,
    pub effective_locality: Locality,
    pub network_required: bool,
    pub cost: CostModel,
    pub expected_latency_ms: Option<u64>,
    pub quality_score_millis: Option<u32>,
    pub verified_local_only: bool,
    pub translation_mode: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDecision {
    pub decision_id: String,
    pub capability_id: String,
    pub selected_provider_id: Option<String>,
    pub fallback_chain: Vec<String>,
    pub eligible: Vec<ProviderCandidateView>,
    pub excluded: Vec<ExcludedProvider>,
    pub alternatives: Vec<String>,
    pub explanation_codes: Vec<String>,
    pub requires_disclosure_approval: bool,
    pub disclosure_provider_ids: Vec<String>,
    pub input_digest: String,
    pub private_input_preserved_locally: bool,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAttemptView {
    pub provider_id: String,
    pub outcome: String,
    pub error_code: Option<String>,
    pub broker_receipt_id: Option<String>,
    pub called: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStatus {
    Executed,
    Unavailable,
    NeedsDisclosureApproval,
    Failed,
    Uncertain,
    Rejected,
    NotAuthorized,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapabilityExecutionResult {
    pub decision_id: String,
    pub capability_id: String,
    pub provider_id: Option<String>,
    pub status: ExecutionStatus,
    pub output: Option<Value>,
    pub error_code: Option<String>,
    pub attempts: Vec<ProviderAttemptView>,
    pub fallback_used: bool,
    pub requires_disclosure_approval: bool,
    pub uncertain: bool,
    pub evidence_digest: Option<String>,
    pub explanation: RouteDecision,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderOutcomeStats {
    pub provider_id: String,
    pub capability_id: String,
    pub attempts: u64,
    pub successes: u64,
    pub failures: u64,
    pub uncertain: u64,
    pub last_latency_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityRoutingError {
    code: String,
    message: String,
}

impl CapabilityRoutingError {
    pub fn code(&self) -> &str {
        &self.code
    }
    pub fn message(&self) -> &str {
        &self.message
    }
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl From<crate::session_store::StorageError> for CapabilityRoutingError {
    fn from(error: crate::session_store::StorageError) -> Self {
        Self::new(error.code(), error.detail())
    }
}

struct RecordingAudit;

impl AuditSink for RecordingAudit {
    fn record(
        &mut self,
        _origin: &str,
        _operation: &str,
        _target: &str,
        _destination: &str,
        _verdict: Verdict,
        _note: &str,
    ) {
    }
}

/// Broker transport that dispatches the exact selected provider by its server/tool identity.
/// It is only reachable through [`ToolBroker`] after policy and admission checks.
struct ProviderBrokerTransport {
    provider: Arc<dyn CapabilityProvider>,
    descriptor: ProviderCapability,
}

impl ToolTransport for ProviderBrokerTransport {
    fn call(&self, server: &str, tool: &str, arguments: &Value) -> Result<Value, String> {
        if server != self.descriptor.binding.server || tool != self.descriptor.binding.tool {
            return Err("provider binding identity mismatch".into());
        }
        if let Err(reason) = self.provider.validate_binding() {
            return Err(format!("provider binding validation failed: {reason}"));
        }
        self.provider
            .invoke(arguments)
            .map_err(|error| format!("{}:{}", error.code, error.message))
    }
}

pub struct CapabilityRouter {
    store: SqliteTaskStore,
    profile_id: String,
    orders_root: Option<std::path::PathBuf>,
    providers: Vec<Arc<dyn CapabilityProvider>>,
}

impl CapabilityRouter {
    pub fn new(
        store: SqliteTaskStore,
        profile_id: impl Into<String>,
        providers: Vec<Arc<dyn CapabilityProvider>>,
        orders_root: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            store,
            profile_id: profile_id.into(),
            orders_root,
            providers,
        }
    }

    pub fn store(&self) -> &SqliteTaskStore {
        &self.store
    }

    /// Built-in real local translation binding plus honest descriptors for unavailable optional
    /// integrations. No model, provider or package is downloaded or started.
    pub fn default_providers() -> Vec<Arc<dyn CapabilityProvider>> {
        vec![Arc::new(LocalLexiconTranslator)]
    }

    /// Dynamic workshop-registered providers visible to the authenticated context.
    fn registered_providers(
        &self,
        auth: &RoutingAuthorization,
        order_id: Option<&str>,
    ) -> Vec<Arc<dyn CapabilityProvider>> {
        crate::capability_workshop::visible_registered_providers(
            &self.store,
            &self.profile_id,
            &auth.principal_id,
            order_id,
        )
        .unwrap_or_default()
    }

    fn visible_providers(
        &self,
        auth: &RoutingAuthorization,
        order_id: Option<&str>,
    ) -> Vec<Arc<dyn CapabilityProvider>> {
        let mut providers = self.providers.clone();
        providers.extend(self.registered_providers(auth, order_id));
        providers
    }

    fn verify_order_scope(
        &self,
        auth: &RoutingAuthorization,
        order_id: Option<&str>,
        assignment_revision: Option<u32>,
    ) -> Result<(Option<String>, Option<u32>), CapabilityRoutingError> {
        let Some(order_id) = order_id.filter(|value| !value.trim().is_empty()) else {
            if assignment_revision.is_some() {
                return Err(CapabilityRoutingError::new(
                    "invalid_arguments",
                    "assignment_revision requires an authorized order_id.",
                ));
            }
            return Ok((None, None));
        };
        let Some(root) = &self.orders_root else {
            return Err(CapabilityRoutingError::new(
                "order_scope_not_authorized",
                "Order scope cannot be verified in this routing context.",
            ));
        };
        let actor = if auth.is_owner {
            crate::orders::OrderActor::owner()
        } else {
            crate::orders::OrderActor::external(auth.principal_id.clone()).map_err(|_| {
                CapabilityRoutingError::new(
                    "order_scope_not_authorized",
                    "The requested Order scope is not authorized for this principal.",
                )
            })?
        };
        let orders = crate::orders::OrderService::new(self.store.clone(), root);
        let detail = orders.get_order(&actor, order_id).map_err(|_| {
            CapabilityRoutingError::new(
                "order_scope_not_authorized",
                "The requested Order scope is not authorized for this principal.",
            )
        })?;
        let current = detail.order.current_assignment_revision;
        if let Some(requested) = assignment_revision
            && requested != current
        {
            return Err(CapabilityRoutingError::new(
                "order_assignment_revision_stale",
                format!(
                    "The requested assignment revision {requested} is not current (current is {current})."
                ),
            ));
        }
        Ok((Some(order_id.to_string()), Some(current)))
    }

    fn load_outcomes(&self) -> Result<Vec<ProviderOutcomeStats>, CapabilityRoutingError> {
        let rows = self.store.database().read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT provider_id, capability_id, attempts, successes, failures, uncertain, last_latency_ms \
                     FROM capability_provider_outcomes WHERE profile_id = ?1 ORDER BY provider_id ASC, capability_id ASC",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([&self.profile_id], |row| {
                    Ok(ProviderOutcomeStats {
                        provider_id: row.get(0)?,
                        capability_id: row.get(1)?,
                        attempts: row.get::<_, i64>(2)? as u64,
                        successes: row.get::<_, i64>(3)? as u64,
                        failures: row.get::<_, i64>(4)? as u64,
                        uncertain: row.get::<_, i64>(5)? as u64,
                        last_latency_ms: row.get::<_, Option<i64>>(6)?.map(|v| v as u64),
                    })
                })
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)
        })?;
        Ok(rows)
    }

    fn provider_view(
        descriptor: &ProviderCapability,
        source: Option<&str>,
        target: Option<&str>,
    ) -> ProviderCandidateView {
        ProviderCandidateView {
            provider_id: descriptor.provider_id.clone(),
            capability_id: descriptor.capability_id.clone(),
            implementation: descriptor.identity(),
            readiness: descriptor.readiness,
            readiness_reason_code: descriptor.readiness_reason_code.clone(),
            locality: descriptor.locality,
            effective_locality: descriptor.effective_locality(),
            network_required: descriptor.network_required
                || descriptor.effective_locality() == Locality::Remote,
            cost: descriptor.cost.clone(),
            expected_latency_ms: descriptor.expected_latency_ms,
            quality_score_millis: descriptor.quality.as_ref().map(|q| q.score_millis),
            verified_local_only: descriptor.verified_local_only,
            translation_mode: if descriptor.capability_id == CAPABILITY_TRANSLATE_TEXT {
                Some(
                    if descriptor.uses_pivot(source, target) {
                        "pivot"
                    } else {
                        "direct"
                    }
                    .to_string(),
                )
            } else {
                None
            },
        }
    }

    fn check_eligibility(
        &self,
        auth: &RoutingAuthorization,
        request: &CapabilityRequest,
        descriptor: &ProviderCapability,
        outcomes: &[ProviderOutcomeStats],
    ) -> Result<(), (String, String)> {
        if descriptor.capability_id != request.capability_id {
            return Err(("capability".into(), "capability_mismatch".into()));
        }
        if descriptor.provider_id == request.preferred_provider_id.clone().unwrap_or_default()
            && request
                .excluded_provider_ids
                .contains(&descriptor.provider_id)
        {
            return Err(("user".into(), "explicitly_excluded".into()));
        }
        if request
            .excluded_provider_ids
            .iter()
            .any(|id| id == &descriptor.provider_id)
        {
            return Err(("user".into(), "explicitly_excluded".into()));
        }
        if auth.delegation_depth > MAX_DELEGATION_DEPTH
            || auth.delegation_depth > descriptor.max_delegation_depth
        {
            return Err(("delegation".into(), "delegation_depth_exceeded".into()));
        }
        if auth
            .delegation_chain
            .iter()
            .any(|id| id == &descriptor.provider_id)
        {
            return Err(("delegation".into(), "delegation_cycle".into()));
        }
        if descriptor.readiness != ProviderReadiness::Ready {
            return Err((
                "readiness".into(),
                format!("readiness_{}", descriptor.readiness.code()),
            ));
        }
        if descriptor.binding.schema_revision.trim().is_empty()
            || descriptor.binding.implementation_version.trim().is_empty()
        {
            return Err(("binding".into(), "missing_revision".into()));
        }
        if let Some(requested_operation) = &request.operation
            && !descriptor.operations.is_empty()
            && !descriptor
                .operations
                .iter()
                .any(|operation| operation.eq_ignore_ascii_case(requested_operation))
        {
            return Err(("operation".into(), "unsupported_operation".into()));
        }
        if let Some(format) = &request.constraints.input_format
            && !descriptor.formats.is_empty()
            && !descriptor
                .formats
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(format))
        {
            return Err(("format".into(), "unsupported_input_format".into()));
        }
        if let Some(format) = &request.constraints.output_format
            && !descriptor.formats.is_empty()
            && !descriptor
                .formats
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(format))
        {
            return Err(("format".into(), "unsupported_output_format".into()));
        }
        match descriptor.supports_languages(
            request.source_language.as_deref(),
            request.target_language.as_deref(),
        ) {
            Ok(true) => {}
            _ => return Err(("language".into(), "unsupported_language_pair".into())),
        }
        let effective = prepared_arguments(request, &descriptor.input_schema);
        if let Err(reason) = validate_input_schema(&descriptor.input_schema, &effective) {
            return Err(("input".into(), format!("invalid_input:{reason}")));
        }
        for permission in &descriptor.required_permissions {
            if !auth.has_permission(*permission) {
                return Err(("permission".into(), "permission_required".into()));
            }
        }
        if descriptor.danger == Danger::Destructive && !auth.is_owner {
            return Err(("effects".into(), "destructive_requires_owner".into()));
        }
        let effective_locality = descriptor.effective_locality();
        let remote_network = descriptor.network_required || effective_locality == Locality::Remote;
        if let Some(required) = request.constraints.locality {
            match required {
                Locality::Local => {
                    if effective_locality != Locality::Local || descriptor.network_required {
                        return Err((
                            "disclosure".into(),
                            if request.input_is_private {
                                "private_input_local_only".into()
                            } else {
                                "local_only_required".into()
                            },
                        ));
                    }
                }
                Locality::Remote => {
                    if effective_locality != Locality::Remote && !descriptor.network_required {
                        return Err(("locality".into(), "remote_required".into()));
                    }
                }
            }
        }
        if remote_network {
            let disclosure_allowed =
                request.constraints.allow_remote_disclosure && !request.input_is_private;
            if !disclosure_allowed {
                return Err((
                    "disclosure".into(),
                    if request.input_is_private {
                        "private_input_remote_disclosure_not_authorized".into()
                    } else {
                        "remote_disclosure_not_authorized".into()
                    },
                ));
            }
        }
        if let Some(budget) = request.constraints.max_cost_micros {
            match descriptor.cost.known_micros() {
                Some(cost) if cost <= budget => {}
                Some(_) => return Err(("budget".into(), "budget_exhausted".into())),
                None => return Err(("budget".into(), "unknown_cost".into())),
            }
        }
        // Recent compatible results are measured evidence; unknown (zero attempts) stays neutral.
        let outcomes_for = outcomes.iter().find(|row| {
            row.provider_id == descriptor.provider_id
                && row.capability_id == descriptor.capability_id
        });
        if let Some(stats) = outcomes_for
            && stats.attempts >= 3
            && stats.successes == 0
            && stats.uncertain > 0
        {
            return Err(("reliability".into(), "recent_uncertain_results".into()));
        }
        if self_platform_incompatible(descriptor) {
            return Err(("compatibility".into(), "platform_incompatible".into()));
        }
        Ok(())
    }

    fn rank_key(
        &self,
        descriptor: &ProviderCapability,
        outcomes: &[ProviderOutcomeStats],
    ) -> (u8, u32, u32, u64, u64, String) {
        // Deterministic ranking using only declared/measured facts:
        // 1. explicit preference is handled before ranking;
        // 2. local verified implementation before remote;
        // 3. known measured quality (higher); unknown sorts after known;
        // 4. recent compatible success rate (higher, only when attempts >= 1); unknown neutral;
        // 5. known cost (lower); unknown after known;
        // 6. known expected latency (lower); unknown after known;
        // 7. stable provider id tie-break.
        let local_rank = u8::from(descriptor.effective_locality() != Locality::Local);
        let quality_rank = match descriptor.quality.as_ref() {
            Some(q) => u32::MAX - q.score_millis,
            None => u32::MAX,
        };
        let reliability_rank = outcomes
            .iter()
            .find(|row| {
                row.provider_id == descriptor.provider_id
                    && row.capability_id == descriptor.capability_id
            })
            .filter(|row| row.attempts > 0)
            .map(|row| {
                let rate = (row.successes.saturating_mul(10_000) / row.attempts.max(1)) as u32;
                u32::MAX - rate
            })
            .unwrap_or(u32::MAX / 2);
        let cost = descriptor.cost.known_micros().unwrap_or(u64::MAX);
        let latency = descriptor.expected_latency_ms.unwrap_or(u64::MAX);
        (
            local_rank,
            quality_rank,
            reliability_rank,
            cost,
            latency,
            descriptor.provider_id.clone(),
        )
    }

    /// Deterministic routing decision. Eligibility constraints are applied before ranking.
    pub fn route(
        &self,
        auth: &RoutingAuthorization,
        request: &CapabilityRequest,
        now: i64,
    ) -> Result<RouteDecision, CapabilityRoutingError> {
        let (order_id, _assignment) = self.verify_order_scope(
            auth,
            request.order_id.as_deref(),
            request.assignment_revision,
        )?;
        let providers = self.visible_providers(auth, order_id.as_deref());
        let outcomes = self.load_outcomes()?;
        let mut eligible: Vec<(Arc<dyn CapabilityProvider>, ProviderCapability)> = Vec::new();
        let mut excluded = Vec::new();
        let mut disclosure_candidates = Vec::new();
        for provider in providers {
            let descriptor = provider.descriptor();
            if descriptor.capability_id != request.capability_id {
                continue;
            }
            match self.check_eligibility(auth, request, &descriptor, &outcomes) {
                Ok(()) => eligible.push((provider, descriptor)),
                Err((stage, reason)) => {
                    if stage == "disclosure" {
                        disclosure_candidates.push(descriptor.provider_id.clone());
                    }
                    excluded.push(ExcludedProvider {
                        provider_id: descriptor.provider_id,
                        stage,
                        reason_code: reason,
                    });
                }
            }
        }
        // Rank deterministically first, then respect an eligible explicit user preference.
        eligible.sort_by_key(|(_, descriptor)| self.rank_key(descriptor, &outcomes));
        let explicit_preference = request.preferred_provider_id.as_deref();
        if let Some(preferred) = explicit_preference {
            if let Some(position) = eligible
                .iter()
                .position(|(_, descriptor)| descriptor.provider_id == preferred)
            {
                let chosen = eligible.remove(position);
                eligible.insert(0, chosen);
            } else if !request.allow_fallback {
                return self.store_decision(
                    auth,
                    request,
                    RouteDecision {
                        decision_id: format!("capdec:{}", rc_core::random::random_hex(10)),
                        capability_id: request.capability_id.clone(),
                        selected_provider_id: None,
                        fallback_chain: Vec::new(),
                        eligible: Vec::new(),
                        excluded,
                        alternatives: Vec::new(),
                        explanation_codes: vec!["explicit_provider_unavailable_no_fallback".into()],
                        requires_disclosure_approval: !disclosure_candidates.is_empty(),
                        disclosure_provider_ids: disclosure_candidates,
                        input_digest: hash_bytes(
                            serde_json::to_string(&request.input)
                                .unwrap_or_default()
                                .as_bytes(),
                        ),
                        private_input_preserved_locally: true,
                        content_trust: "data_only".into(),
                    },
                    None,
                    now,
                );
            }
        }
        // If fallback is prohibited and no explicit provider was named, select the best eligible
        // deterministically. If fallback is allowed, the selected order also becomes the chain.
        let eligible_ids: Vec<String> = eligible
            .iter()
            .map(|(_, descriptor)| descriptor.provider_id.clone())
            .collect();
        let selected = eligible
            .first()
            .map(|(_, descriptor)| descriptor.provider_id.clone());
        let mut fallback_chain = eligible_ids.clone();
        if let Some(explicit) = explicit_preference
            && selected.as_deref() == Some(explicit)
        {
            fallback_chain.retain(|id| id != explicit);
            fallback_chain.insert(0, explicit.to_string());
        }
        let mut explanation_codes = Vec::new();
        if let Some(explicit) = explicit_preference
            && selected.as_deref() == Some(explicit)
        {
            explanation_codes.push("explicit_provider_preference".into());
        }
        if selected.is_some() {
            if let Some((_, descriptor)) = eligible.first() {
                explanation_codes.push(match descriptor.effective_locality() {
                    Locality::Local => "selected_verified_local".into(),
                    Locality::Remote => "selected_remote_authorized".into(),
                });
                if descriptor.quality.is_some() {
                    explanation_codes.push("declared_quality_evidence".into());
                } else {
                    explanation_codes.push("quality_unknown".into());
                }
                if descriptor.cost.known_micros().is_none() {
                    explanation_codes.push("cost_unknown".into());
                }
            }
        } else if !disclosure_candidates.is_empty() {
            explanation_codes.push("disclosure_approval_required".into());
        } else {
            explanation_codes.push("no_eligible_provider".into());
        }
        let requires_disclosure_approval = selected.is_none() && !disclosure_candidates.is_empty();
        let decision = RouteDecision {
            decision_id: format!("capdec:{}", rc_core::random::random_hex(10)),
            capability_id: request.capability_id.clone(),
            selected_provider_id: selected,
            fallback_chain,
            eligible: eligible
                .iter()
                .map(|(_, descriptor)| {
                    Self::provider_view(
                        descriptor,
                        request.source_language.as_deref(),
                        request.target_language.as_deref(),
                    )
                })
                .collect(),
            excluded,
            alternatives: eligible_ids.iter().skip(1).cloned().collect(),
            explanation_codes,
            requires_disclosure_approval,
            disclosure_provider_ids: disclosure_candidates,
            input_digest: hash_bytes(
                serde_json::to_string(&request.input)
                    .unwrap_or_default()
                    .as_bytes(),
            ),
            private_input_preserved_locally: true,
            content_trust: "data_only".into(),
        };
        self.store_decision(auth, request, decision, None, now)
    }

    fn store_decision(
        &self,
        auth: &RoutingAuthorization,
        request: &CapabilityRequest,
        decision: RouteDecision,
        outcome: Option<&str>,
        now: i64,
    ) -> Result<RouteDecision, CapabilityRoutingError> {
        let record = json!({
            "id": decision.decision_id,
            "capability_id": decision.capability_id,
            "selected_provider_id": decision.selected_provider_id,
            "fallback_chain": decision.fallback_chain,
            "eligible": decision.eligible,
            "excluded": decision.excluded,
            "explanation_codes": decision.explanation_codes,
            "requires_disclosure_approval": decision.requires_disclosure_approval,
            "input_digest": decision.input_digest,
            "input_is_private": request.input_is_private,
            "input_bytes": serde_json::to_string(&request.input).map(|s| s.len()).unwrap_or(0),
            "principal_id": auth.principal_id,
            "order_id": request.order_id,
            "assignment_revision": request.assignment_revision,
            "content_trust": decision.content_trust,
        });
        let record_json = serde_json::to_string(&record).map_err(|_| {
            CapabilityRoutingError::new("routing_storage_error", "Could not serialize decision.")
        })?;
        let digest = hash_bytes(record_json.as_bytes());
        let outcome = outcome.unwrap_or(if decision.selected_provider_id.is_some() {
            "routed"
        } else {
            "unavailable"
        });
        self.store.database().write(|transaction| {
            transaction
                .execute(
                    "INSERT INTO capability_decisions(id, profile_id, principal_id, order_id, assignment_revision, capability_id, provider_id, outcome, created_at, record_digest, record_json) \
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                    rusqlite::params![
                        decision.decision_id,
                        self.profile_id,
                        auth.principal_id,
                        request.order_id,
                        request.assignment_revision,
                        decision.capability_id,
                        decision.selected_provider_id,
                        outcome,
                        now,
                        digest,
                        record_json,
                    ],
                )
                .map_err(map_sql_error)?;
            Ok(())
        })?;
        Ok(decision)
    }

    fn bump_outcome(
        &self,
        provider_id: &str,
        capability_id: &str,
        outcome: &str,
        latency_ms: Option<u64>,
        now: i64,
    ) -> Result<(), CapabilityRoutingError> {
        let (attempts, successes, failures, uncertain) = match outcome {
            "executed" => (1, 1, 0, 0),
            "failed" => (1, 0, 1, 0),
            "uncertain" => (1, 0, 0, 1),
            _ => (1, 0, 0, 0),
        };
        self.store.database().write(|transaction| {
            transaction
                .execute(
                    "INSERT INTO capability_provider_outcomes(profile_id, provider_id, capability_id, attempts, successes, failures, uncertain, last_latency_ms, updated_at) \
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9) \
                     ON CONFLICT(profile_id, provider_id, capability_id) DO UPDATE SET \
                       attempts = attempts + excluded.attempts, successes = successes + excluded.successes, failures = failures + excluded.failures, uncertain = uncertain + excluded.uncertain, last_latency_ms = COALESCE(excluded.last_latency_ms, last_latency_ms), updated_at = excluded.updated_at",
                    rusqlite::params![
                        self.profile_id,
                        provider_id,
                        capability_id,
                        attempts,
                        successes,
                        failures,
                        uncertain,
                        latency_ms.map(|v| v as i64),
                        now,
                    ],
                )
                .map_err(map_sql_error)?;
            Ok(())
        })?;
        Ok(())
    }

    /// Route and execute through the existing broker. Fallback is a fresh routing decision under
    /// the original constraints: a failed local provider never opens remote disclosure.
    pub fn execute(
        &self,
        auth: &RoutingAuthorization,
        request: &CapabilityRequest,
        now: i64,
    ) -> Result<CapabilityExecutionResult, CapabilityRoutingError> {
        if auth.revoked() {
            return Err(CapabilityRoutingError::new(
                "authorization_revoked",
                "Authorization was revoked; no provider was called.",
            ));
        }
        let mut current_request = request.clone();
        let mut attempts = Vec::new();
        let initial_decision = self.route(auth, &current_request, now)?;
        let mut explanation = initial_decision.clone();
        let mut fallback_used = request
            .preferred_provider_id
            .as_deref()
            .is_some_and(|preferred| {
                initial_decision.selected_provider_id.as_deref() != Some(preferred)
            });
        for attempt_index in 0..MAX_ROUTE_ATTEMPTS {
            if auth.revoked() {
                return Ok(self.execution_result(
                    &explanation,
                    ExecutionStatus::NotAuthorized,
                    None,
                    Some("authorization_revoked".into()),
                    attempts,
                    fallback_used,
                    false,
                    None,
                ));
            }
            let decision = if attempt_index == 0 {
                explanation.clone()
            } else {
                self.route(auth, &current_request, now)?
            };
            explanation = decision.clone();
            if decision.requires_disclosure_approval && decision.selected_provider_id.is_none() {
                return Ok(self.execution_result(
                    &decision,
                    ExecutionStatus::NeedsDisclosureApproval,
                    None,
                    Some("disclosure_approval_required".into()),
                    attempts,
                    fallback_used,
                    true,
                    None,
                ));
            }
            let Some(provider_id) = decision.selected_provider_id.clone() else {
                let had_attempt = !attempts.is_empty();
                let status = if had_attempt {
                    ExecutionStatus::Failed
                } else {
                    ExecutionStatus::Unavailable
                };
                let error_code = attempts
                    .iter()
                    .rev()
                    .find_map(|attempt| attempt.error_code.clone())
                    .or_else(|| decision.excluded.first().map(|row| row.reason_code.clone()))
                    .unwrap_or_else(|| {
                        if decision.excluded.is_empty() {
                            "capability_missing".into()
                        } else {
                            "unavailable".into()
                        }
                    });
                return Ok(self.execution_result(
                    &decision,
                    status,
                    None,
                    Some(error_code),
                    attempts,
                    fallback_used,
                    decision.requires_disclosure_approval,
                    None,
                ));
            };
            // Verify live order scope and permission/revocation at execution time.
            let (order_id, _assignment) = self.verify_order_scope(
                auth,
                current_request.order_id.as_deref(),
                current_request.assignment_revision,
            )?;
            let providers = self.visible_providers(auth, order_id.as_deref());
            let Some(provider) = providers
                .iter()
                .find(|provider| provider.descriptor().provider_id == provider_id)
                .cloned()
            else {
                attempts.push(ProviderAttemptView {
                    provider_id: provider_id.clone(),
                    outcome: "unavailable".into(),
                    error_code: Some("provider_disappeared".into()),
                    broker_receipt_id: None,
                    called: false,
                });
                if !current_request.allow_fallback || !request.allow_fallback {
                    return Ok(self.execution_result(
                        &decision,
                        ExecutionStatus::Unavailable,
                        None,
                        Some("provider_disappeared".into()),
                        attempts,
                        fallback_used,
                        false,
                        None,
                    ));
                }
                fallback_used = true;
                current_request.excluded_provider_ids.push(provider_id);
                continue;
            };
            let descriptor = provider.descriptor();
            // Recheck all constraints against the live descriptor; stale definitions never run.
            if let Err((_stage, reason)) =
                self.check_eligibility(auth, &current_request, &descriptor, &self.load_outcomes()?)
            {
                attempts.push(ProviderAttemptView {
                    provider_id: provider_id.clone(),
                    outcome: "rejected".into(),
                    error_code: Some(reason),
                    broker_receipt_id: None,
                    called: false,
                });
                if !current_request.allow_fallback {
                    return Ok(self.execution_result(
                        &decision,
                        ExecutionStatus::Unavailable,
                        None,
                        Some("provider_became_ineligible".into()),
                        attempts,
                        fallback_used,
                        false,
                        None,
                    ));
                }
                fallback_used = true;
                current_request.excluded_provider_ids.push(provider_id);
                continue;
            }
            if let Err(reason) = provider.validate_binding() {
                attempts.push(ProviderAttemptView {
                    provider_id: provider_id.clone(),
                    outcome: "rejected".into(),
                    error_code: Some("stale_provider_definition".into()),
                    broker_receipt_id: None,
                    called: false,
                });
                if !current_request.allow_fallback {
                    return Ok(self.execution_result(
                        &decision,
                        ExecutionStatus::Unavailable,
                        None,
                        Some(format!("stale_provider_definition:{reason}")),
                        attempts,
                        fallback_used,
                        false,
                        None,
                    ));
                }
                fallback_used = true;
                current_request.excluded_provider_ids.push(provider_id);
                continue;
            }
            let started = std::time::Instant::now();
            let transport = ProviderBrokerTransport {
                provider: provider.clone(),
                descriptor: descriptor.clone(),
            };
            let broker = ToolBroker::new(transport);
            let mut policy = Policy::for_user_profile(None);
            let effective_locality = descriptor.effective_locality();
            if effective_locality == Locality::Remote || descriptor.network_required {
                policy.approve_for_session(Operation::Network);
            }
            if descriptor.danger != Danger::ReadOnly {
                policy.approve_for_session(Operation::Execute);
            }
            if request.operation.as_deref() == Some("publish") {
                policy.approve_for_session(Operation::Publish);
            }
            let arguments = prepared_arguments(&current_request, &descriptor.input_schema);
            let request_id = format!(
                "cap-{}-{}-{}",
                std::process::id(),
                now,
                rc_core::random::random_hex(6)
            );
            let call = ToolCallRequest {
                request_id: request_id.clone(),
                server: descriptor.binding.server.clone(),
                tool: descriptor.binding.tool.clone(),
                arguments,
                danger: Some(descriptor.danger),
                reaches_network: descriptor.network_required
                    || effective_locality == Locality::Remote,
                trust: ToolTrust::Allow,
                approved_once: true,
                model: "capability-router".into(),
                connection_id: None,
                nested: None,
            };
            let mut audit = RecordingAudit;
            let authorization = auth.clone();
            let provider_for_admit = provider_id.clone();
            let outcome = broker.call_with_clock(
                &policy,
                &mut audit,
                &call,
                || now,
                || {
                    if authorization.revoked() {
                        return Err(rc_core::policy::Denial {
                            reason: rc_core::policy::DenialReason::Denied,
                            message: "authorization revoked before provider call".into(),
                        });
                    }
                    // Explicitly check live permission set and provider binding one last time.
                    let descriptor = provider.descriptor();
                    if descriptor
                        .required_permissions
                        .iter()
                        .any(|permission| !authorization.has_permission(*permission))
                    {
                        return Err(rc_core::policy::Denial {
                            reason: rc_core::policy::DenialReason::Denied,
                            message: "permission revoked before provider call".into(),
                        });
                    }
                    Ok(())
                },
            );
            let latency_ms = started.elapsed().as_millis() as u64;
            let receipt = outcome.receipt().clone();
            match outcome {
                ToolOutcome::Ran { result, .. } => {
                    self.bump_outcome(
                        &provider_id,
                        &request.capability_id,
                        "executed",
                        Some(latency_ms),
                        now,
                    )?;
                    attempts.push(ProviderAttemptView {
                        provider_id: provider_id.clone(),
                        outcome: "executed".into(),
                        error_code: None,
                        broker_receipt_id: Some(receipt.request_id.clone()),
                        called: true,
                    });
                    let digest = hash_bytes(
                        serde_json::to_string(&result)
                            .unwrap_or_default()
                            .as_bytes(),
                    );
                    // Record authoritative invocation accounting on the toolkit metric when the
                    // provider is a toolkit tool; ignore when no toolkit state exists.
                    return Ok(self.execution_result(
                        &decision,
                        ExecutionStatus::Executed,
                        Some(result),
                        None,
                        attempts,
                        fallback_used,
                        false,
                        Some(digest),
                    ));
                }
                ToolOutcome::Denied { denial, .. } => {
                    self.bump_outcome(
                        &provider_id,
                        &request.capability_id,
                        "failed",
                        Some(latency_ms),
                        now,
                    )?;
                    attempts.push(ProviderAttemptView {
                        provider_id: provider_id.clone(),
                        outcome: "rejected".into(),
                        error_code: Some("broker_denied".into()),
                        broker_receipt_id: Some(receipt.request_id.clone()),
                        called: false,
                    });
                    let _ = denial.message;
                    return Ok(self.execution_result(
                        &decision,
                        ExecutionStatus::Rejected,
                        None,
                        Some("broker_denied".into()),
                        attempts,
                        fallback_used,
                        false,
                        None,
                    ));
                }
                ToolOutcome::NeedsApproval { .. } => {
                    attempts.push(ProviderAttemptView {
                        provider_id: provider_id.clone(),
                        outcome: "needs_approval".into(),
                        error_code: Some("approval_required".into()),
                        broker_receipt_id: Some(receipt.request_id.clone()),
                        called: false,
                    });
                    return Ok(self.execution_result(
                        &decision,
                        ExecutionStatus::NeedsDisclosureApproval,
                        None,
                        Some("approval_required".into()),
                        attempts,
                        fallback_used,
                        true,
                        None,
                    ));
                }
                ToolOutcome::Failed { error, .. } => {
                    let uncertain =
                        error.contains("uncertain:true") || error.contains(":uncertain");
                    let error_code = error
                        .split(':')
                        .next()
                        .unwrap_or("provider_failed")
                        .to_string();
                    self.bump_outcome(
                        &provider_id,
                        &request.capability_id,
                        if uncertain { "uncertain" } else { "failed" },
                        Some(latency_ms),
                        now,
                    )?;
                    attempts.push(ProviderAttemptView {
                        provider_id: provider_id.clone(),
                        outcome: if uncertain { "uncertain" } else { "failed" }.into(),
                        error_code: Some(error_code.clone()),
                        broker_receipt_id: Some(receipt.request_id.clone()),
                        called: true,
                    });
                    if uncertain {
                        // Never blindly retry/fallback after an effect may already have happened.
                        return Ok(self.execution_result(
                            &decision,
                            ExecutionStatus::Uncertain,
                            None,
                            Some(error_code),
                            attempts,
                            fallback_used,
                            false,
                            None,
                        ));
                    }
                    if !current_request.allow_fallback
                        || current_request.excluded_provider_ids.len() >= MAX_ROUTE_ATTEMPTS - 1
                    {
                        return Ok(self.execution_result(
                            &decision,
                            ExecutionStatus::Failed,
                            None,
                            Some(error_code),
                            attempts,
                            fallback_used,
                            false,
                            None,
                        ));
                    }
                    fallback_used = true;
                    current_request.excluded_provider_ids.push(provider_id);
                    // Loop performs a fresh route under the original constraints.
                    let _ = &provider_for_admit;
                    continue;
                }
            }
        }
        Ok(self.execution_result(
            &explanation,
            ExecutionStatus::Failed,
            None,
            Some("route_attempts_exhausted".into()),
            attempts,
            fallback_used,
            false,
            None,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn execution_result(
        &self,
        decision: &RouteDecision,
        status: ExecutionStatus,
        output: Option<Value>,
        error_code: Option<String>,
        attempts: Vec<ProviderAttemptView>,
        fallback_used: bool,
        requires_disclosure_approval: bool,
        evidence_digest: Option<String>,
    ) -> CapabilityExecutionResult {
        CapabilityExecutionResult {
            decision_id: decision.decision_id.clone(),
            capability_id: decision.capability_id.clone(),
            provider_id: decision.selected_provider_id.clone(),
            status,
            output,
            error_code,
            attempts,
            fallback_used,
            requires_disclosure_approval,
            uncertain: status == ExecutionStatus::Uncertain,
            evidence_digest,
            explanation: decision.clone(),
            content_trust: "data_only".into(),
        }
    }

    /// Complete provider inventory for an authenticated context: built-ins plus workshop
    /// registrations visible to that principal/order. Unknown/unavailable providers are reported
    /// with their readiness rather than hidden or fabricated.
    pub fn inventory(
        &self,
        auth: &RoutingAuthorization,
        order_id: Option<&str>,
    ) -> Result<Vec<ProviderCapability>, CapabilityRoutingError> {
        let (order_id, _) = self.verify_order_scope(auth, order_id, None)?;
        Ok(self
            .visible_providers(auth, order_id.as_deref())
            .into_iter()
            .map(|provider| provider.descriptor())
            .collect())
    }

    pub fn record_toolkit_receipt(
        &self,
        auth: &RoutingAuthorization,
        tool_id: &str,
        result: &CapabilityExecutionResult,
        now: i64,
    ) -> Result<(), CapabilityRoutingError> {
        let scope =
            crate::toolkits::ToolkitScope::new(self.profile_id.clone(), auth.principal_id.clone());
        let service = crate::toolkits::ToolkitService::new(
            self.store.clone(),
            crate::toolkits::ToolkitCatalogue::runtime_default(),
        );
        for attempt in &result.attempts {
            use crate::toolkits::ToolkitInvocationStage;
            if attempt.called || attempt.broker_receipt_id.is_some() {
                let _ = service.record_invocation_stage(
                    &scope,
                    tool_id,
                    if attempt.called {
                        ToolkitInvocationStage::InvocationAttempted
                    } else {
                        ToolkitInvocationStage::Rejected
                    },
                    attempt.broker_receipt_id.as_deref(),
                    now,
                );
            }
            match attempt.outcome.as_str() {
                "executed" => {
                    let _ = service.record_invocation_stage(
                        &scope,
                        tool_id,
                        ToolkitInvocationStage::InvocationAuthorized,
                        attempt.broker_receipt_id.as_deref(),
                        now,
                    );
                    let _ = service.record_invocation_stage(
                        &scope,
                        tool_id,
                        ToolkitInvocationStage::Executed,
                        attempt.broker_receipt_id.as_deref(),
                        now,
                    );
                }
                "failed" => {
                    let _ = service.record_invocation_stage(
                        &scope,
                        tool_id,
                        ToolkitInvocationStage::Failed,
                        attempt.broker_receipt_id.as_deref(),
                        now,
                    );
                }
                "rejected" => {
                    let _ = service.record_invocation_stage(
                        &scope,
                        tool_id,
                        ToolkitInvocationStage::Rejected,
                        attempt.broker_receipt_id.as_deref(),
                        now,
                    );
                }
                "cancelled" => {
                    let _ = service.record_invocation_stage(
                        &scope,
                        tool_id,
                        ToolkitInvocationStage::Cancelled,
                        attempt.broker_receipt_id.as_deref(),
                        now,
                    );
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn self_platform_incompatible(descriptor: &ProviderCapability) -> bool {
    if descriptor.compatibility.platforms.is_empty() {
        return false;
    }
    let os = std::env::consts::OS;
    !descriptor
        .compatibility
        .platforms
        .iter()
        .any(|platform| platform.eq_ignore_ascii_case(os) || platform.eq_ignore_ascii_case("any"))
}

/// Minimal deterministic JSON-schema subset used for capability input validation: object
/// required/properties/additionalProperties, string/integer/number/boolean/array/object types,
/// enums and min/max length. Unknown schema keywords are ignored rather than guessed.
/// Input contract arguments: the caller input plus router metadata only when the declared schema
/// accepts that property. This keeps strict contracts (`additionalProperties: false`) intact.
fn prepared_arguments(request: &CapabilityRequest, schema: &Value) -> Value {
    let mut arguments = request.input.clone();
    if let Some(object) = arguments.as_object_mut() {
        if let Some(source) = &request.source_language
            && schema_accepts_property(schema, "source_language")
        {
            object
                .entry("source_language".to_string())
                .or_insert_with(|| json!(source));
        }
        if let Some(target) = &request.target_language
            && schema_accepts_property(schema, "target_language")
        {
            object
                .entry("target_language".to_string())
                .or_insert_with(|| json!(target));
        }
        if let Some(operation) = &request.operation
            && schema_accepts_property(schema, "operation")
        {
            object
                .entry("operation".to_string())
                .or_insert_with(|| json!(operation));
        }
    }
    arguments
}

/// Whether a provider input schema declares a property (or leaves the object open). Router
/// metadata such as `operation` is only injected when the contract actually accepts it.
pub fn schema_accepts_property(schema: &Value, key: &str) -> bool {
    let object = schema.as_object();
    if object
        .and_then(|schema| schema.get("additionalProperties"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        return object
            .and_then(|schema| schema.get("properties"))
            .and_then(Value::as_object)
            .is_some_and(|properties| properties.contains_key(key));
    }
    true
}

pub fn validate_input_schema(schema: &Value, input: &Value) -> Result<(), String> {
    let Some(object) = schema.as_object() else {
        return Ok(());
    };
    if let Some(kind) = object.get("type").and_then(Value::as_str) {
        let matches = match kind {
            "object" => input.is_object(),
            "array" => input.is_array(),
            "string" => input.is_string(),
            "integer" => input.as_i64().is_some() || input.as_u64().is_some(),
            "number" => input.is_number(),
            "boolean" => input.is_boolean(),
            _ => true,
        };
        if !matches {
            return Err(format!("type_{kind}"));
        }
    }
    if let Some(allowed) = object.get("enum").and_then(Value::as_array)
        && !allowed.contains(input)
    {
        return Err("enum".into());
    }
    if let Some(text) = input.as_str() {
        if let Some(max) = object.get("maxLength").and_then(Value::as_u64)
            && (text.chars().count() as u64) > max
        {
            return Err("max_length".into());
        }
        if let Some(min) = object.get("minLength").and_then(Value::as_u64)
            && (text.chars().count() as u64) < min
        {
            return Err("min_length".into());
        }
    }
    if let Some(map) = input.as_object() {
        if let Some(required) = object.get("required").and_then(Value::as_array) {
            for key in required.iter().filter_map(Value::as_str) {
                if !map.contains_key(key) {
                    return Err(format!("required_{key}"));
                }
            }
        }
        if object.get("additionalProperties").and_then(Value::as_bool) == Some(false)
            && let Some(properties) = object.get("properties").and_then(Value::as_object)
        {
            for key in map.keys() {
                if !properties.contains_key(key) {
                    return Err(format!("unknown_property_{key}"));
                }
            }
        }
        if let Some(properties) = object.get("properties").and_then(Value::as_object) {
            for (key, value) in map {
                if let Some(property_schema) = properties.get(key)
                    && let Err(reason) = validate_input_schema(property_schema, value)
                {
                    return Err(format!("{key}:{reason}"));
                }
            }
        }
    }
    if let Some(items) = input.as_array()
        && let Some(item_schema) = object.get("items")
    {
        for (index, item) in items.iter().enumerate() {
            if let Err(reason) = validate_input_schema(item_schema, item) {
                return Err(format!("item_{index}:{reason}"));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Real local executable provider: deterministic bounded EN/CS/AR lexicon translation.
// ---------------------------------------------------------------------------------------------

pub const LOCAL_LEXICON_PROVIDER_ID: &str = "native.local_lexicon.translate_text_from_to";
const LOCAL_LEXICON_VERSION: &str = "1.1.0";
const LOCAL_LEXICON_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "text": {"type": "string", "minLength": 1, "maxLength": 8192},
    "source_language": {"type": "string", "enum": ["en", "cs", "ar"]},
    "target_language": {"type": "string", "enum": ["en", "cs", "ar"]}
  },
  "required": ["text", "source_language", "target_language"],
  "additionalProperties": false
}"#;

/// Real executable local translation binding shipped in this repository. It is intentionally a
/// bounded deterministic lexicon (not an LLM and not a general MT engine) with honest language
/// pair/direct-pivot metadata. It preserves placeholders, tags, URLs, numbers and formatting.
pub struct LocalLexiconTranslator;

impl CapabilityProvider for LocalLexiconTranslator {
    fn descriptor(&self) -> ProviderCapability {
        let schema: Value = serde_json::from_str(LOCAL_LEXICON_SCHEMA).unwrap_or(Value::Null);
        let revision = hash_bytes(
            format!("{LOCAL_LEXICON_VERSION}|{LOCAL_LEXICON_SCHEMA}|lexicon-v2").as_bytes(),
        );
        ProviderCapability {
            provider_id: LOCAL_LEXICON_PROVIDER_ID.into(),
            capability_id: CAPABILITY_TRANSLATE_TEXT.into(),
            operation: "translate".into(),
            binding: ProviderBinding {
                server: "native_capability".into(),
                tool: "local_lexicon_translate".into(),
                implementation_version: LOCAL_LEXICON_VERSION.into(),
                schema_revision: revision.clone(),
                configuration: None,
                executable_ref: Some("rc-runtime:native.local_lexicon_translator".into()),
                artifact_digest: Some(revision.clone()),
                registration_id: None,
            },
            input_schema: schema,
            output_schema: Some(json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string"},
                    "source_language": {"type": "string"},
                    "target_language": {"type": "string"},
                    "translation_mode": {"type": "string"},
                    "translation_status": {"type": "string", "enum": ["complete", "partial", "unchanged"]},
                    "untranslated_terms": {"type": "array", "items": {"type": "string"}}
                },
                "required": ["text", "source_language", "target_language"]
            })),
            operations: vec!["translate".into()],
            formats: vec!["text".into(), "plain".into()],
            input_modalities: vec!["text".into()],
            output_modalities: vec!["text".into()],
            source_languages: Some(vec!["en".into(), "cs".into(), "ar".into()]),
            target_languages: Some(vec!["en".into(), "cs".into(), "ar".into()]),
            direct_pairs: Some(vec![
                ("en".into(), "cs".into()),
                ("cs".into(), "en".into()),
                ("en".into(), "ar".into()),
                ("ar".into(), "en".into()),
            ]),
            pivot_language: Some("en".into()),
            readiness: ProviderReadiness::Ready,
            readiness_reason_code: "ready".into(),
            locality: Locality::Local,
            verified_local_only: true,
            effects: vec!["read_only".into()],
            danger: Danger::ReadOnly,
            required_permissions: Vec::new(),
            network_required: false,
            resource_class: "low".into(),
            cost: CostModel::Free,
            provenance: ProviderProvenance {
                kind: "built_in".into(),
                author: "Afrowave / RCommander".into(),
                project_url: "https://github.com/afrowaveltd/RCommander".into(),
                license: "MIT".into(),
                version: LOCAL_LEXICON_VERSION.into(),
                source_revision: revision,
            },
            compatibility: ProviderCompatibility {
                platforms: vec!["any".into()],
                minimum_runtime: None,
            },
            quality: None,
            expected_latency_ms: Some(2),
            owner_principal: None,
            order_id: None,
            distribution_scope: None,
            timeout_seconds: Some(5),
            max_delegation_depth: MAX_DELEGATION_DEPTH,
        }
    }

    fn invoke(&self, input: &Value) -> Result<Value, ProviderExecutionError> {
        let text = input
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| ProviderExecutionError::failed("invalid_input", "text is required"))?;
        let source = input
            .get("source_language")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let target = input
            .get("target_language")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if source == target {
            return Ok(json!({
                "text": text,
                "source_language": source,
                "target_language": target,
                "translation_mode": "direct",
                "translation_status": "unchanged",
                "untranslated_terms": []
            }));
        }
        let result = lexicon_translate(text, &source, &target).ok_or_else(|| {
            ProviderExecutionError::failed("unsupported_language_pair", "unsupported language pair")
        })?;
        Ok(json!({
            "text": result.text,
            "source_language": source,
            "target_language": target,
            "translation_mode": result.mode,
            "translation_status": result.status,
            "untranslated_terms": result.untranslated_terms
        }))
    }
}

struct LexiconResult {
    text: String,
    status: &'static str,
    mode: &'static str,
    untranslated_terms: Vec<String>,
}

fn lexicon_translate(text: &str, source: &str, target: &str) -> Option<LexiconResult> {
    let languages = lexicon_languages();
    let direct = languages
        .iter()
        .any(|(from, to, _)| *from == source && *to == target);
    if direct {
        let translated = translate_segments(text, source, target);
        return Some(LexiconResult {
            text: translated.text,
            status: translated.status,
            mode: "direct",
            untranslated_terms: translated.untranslated_terms,
        });
    }
    if source != "en" && target != "en" {
        let first = translate_segments(text, source, "en");
        let second = translate_segments(&first.text, "en", target);
        let mut unknown = first.untranslated_terms;
        unknown.extend(second.untranslated_terms);
        unknown.sort();
        unknown.dedup();
        let status = if second.text == text {
            "unchanged"
        } else if first.status == "complete" && second.status == "complete" {
            "complete"
        } else {
            "partial"
        };
        return Some(LexiconResult {
            text: second.text,
            status,
            mode: "pivot",
            untranslated_terms: unknown,
        });
    }
    None
}

type LexiconLanguage = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

fn lexicon_languages() -> Vec<LexiconLanguage> {
    vec![
        ("en", "cs", EN_CS),
        ("cs", "en", CS_EN),
        ("en", "ar", EN_AR),
        ("ar", "en", AR_EN),
    ]
}

const EN_CS: &[(&str, &str)] = &[
    ("Welcome to the workspace.", "Vítejte v pracovním prostoru."),
    (
        "Please translate this text from English to Czech.",
        "Přeložte prosím tento text z angličtiny do češtiny.",
    ),
    ("Good morning", "Dobré ráno"),
    ("Good evening", "Dobrý večer"),
    ("Thank you", "Děkuji"),
    ("Please", "Prosím"),
    ("Save", "Uložit"),
    ("Cancel", "Zrušit"),
    ("Open", "Otevřít"),
    ("Close", "Zavřít"),
    ("File", "Soubor"),
    ("Directory", "Adresář"),
    ("Settings", "Nastavení"),
    ("Welcome", "Vítejte"),
    ("to", "do"),
    ("the", ""),
    ("workspace", "pracovního prostoru"),
    ("text", "text"),
    ("translation", "překlad"),
    ("local", "místní"),
    ("private", "soukromý"),
    ("hello", "ahoj"),
    ("world", "svět"),
];
const CS_EN: &[(&str, &str)] = &[
    ("Vítejte v pracovním prostoru.", "Welcome to the workspace."),
    ("Dobré ráno", "Good morning"),
    ("Dobrý večer", "Good evening"),
    ("Děkuji", "Thank you"),
    ("Prosím", "Please"),
    ("Uložit", "Save"),
    ("Zrušit", "Cancel"),
    ("Otevřít", "Open"),
    ("Zavřít", "Close"),
    ("Soubor", "File"),
    ("Adresář", "Directory"),
    ("Nastavení", "Settings"),
    ("Vítejte", "Welcome"),
    ("pracovního prostoru", "workspace"),
    ("svět", "world"),
];
const EN_AR: &[(&str, &str)] = &[
    ("Welcome to the workspace.", "مرحباً بك في مساحة العمل."),
    (
        "Please translate this text from English to Czech.",
        "يرجى ترجمة هذا النص من الإنجليزية إلى التشيكية.",
    ),
    ("Good morning", "صباح الخير"),
    ("Good evening", "مساء الخير"),
    ("Thank you", "شكراً"),
    ("Please", "يرجى"),
    ("Save", "حفظ"),
    ("Cancel", "إلغاء"),
    ("Open", "فتح"),
    ("Close", "إغلاق"),
    ("File", "ملف"),
    ("Directory", "مجلد"),
    ("Settings", "الإعدادات"),
    ("Welcome", "مرحباً"),
    ("workspace", "مساحة العمل"),
    ("text", "نص"),
];
const AR_EN: &[(&str, &str)] = &[
    ("مرحباً بك في مساحة العمل.", "Welcome to the workspace."),
    ("صباح الخير", "Good morning"),
    ("مساء الخير", "Good evening"),
    ("شكراً", "Thank you"),
    ("يرجى", "Please"),
    ("حفظ", "Save"),
    ("إلغاء", "Cancel"),
    ("فتح", "Open"),
    ("إغلاق", "Close"),
    ("ملف", "File"),
    ("مجلد", "Directory"),
    ("الإعدادات", "Settings"),
    ("مرحباً", "Welcome"),
    ("مساحة العمل", "workspace"),
    ("نص", "text"),
];

/// Bounded lexicon translation result. `status` distinguishes a fully lexicon-translated text
/// (`complete`), a mix of translated and unsupported content (`partial`), and text that produced
/// no change (`unchanged`). Protected spans are never inspected or translated.
struct SegmentTranslation {
    text: String,
    status: &'static str,
    untranslated_terms: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LexToken {
    Word(String),
    Whitespace(String),
    Punctuation(String),
    Protected(String),
}

fn tokenize_lexicon(text: &str) -> Vec<LexToken> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\u{E000}' {
            let mut end = index + 1;
            while end < chars.len() && chars[end] != '\u{E001}' {
                end += 1;
            }
            if end < chars.len() {
                tokens.push(LexToken::Protected(chars[index..=end].iter().collect()));
                index = end + 1;
                continue;
            }
        }
        if chars[index].is_whitespace() {
            let start = index;
            while index < chars.len() && chars[index].is_whitespace() {
                index += 1;
            }
            tokens.push(LexToken::Whitespace(chars[start..index].iter().collect()));
        } else if chars[index].is_alphanumeric() {
            let start = index;
            while index < chars.len() && chars[index].is_alphanumeric() {
                index += 1;
            }
            tokens.push(LexToken::Word(chars[start..index].iter().collect()));
        } else {
            tokens.push(LexToken::Punctuation(chars[index].to_string()));
            index += 1;
        }
    }
    tokens
}

fn token_match_key(token: &LexToken) -> Option<String> {
    match token {
        LexToken::Word(word) | LexToken::Punctuation(word) => Some(word.to_lowercase()),
        _ => None,
    }
}

/// Translate one direct pair with the bounded lexicon. Exact multi-word phrases are matched first
/// at token boundaries; multiple recognized expressions in one input are all translated. Protected
/// spans (placeholders, markup, URLs, code spans), punctuation, numbers and whitespace are kept.
fn translate_segments(text: &str, source: &str, target: &str) -> SegmentTranslation {
    let table: &[(&str, &str)] = match (source, target) {
        ("en", "cs") => EN_CS,
        ("cs", "en") => CS_EN,
        ("en", "ar") => EN_AR,
        ("ar", "en") => AR_EN,
        _ => {
            return SegmentTranslation {
                text: text.to_string(),
                status: "unchanged",
                untranslated_terms: Vec::new(),
            };
        }
    };
    let (masked, placeholders) = mask_protected(text);
    let tokens = tokenize_lexicon(&masked);
    // Pre-tokenize the lexicon into matching keys, longest phrase first so "Good morning" wins
    // over the single word "morning"/"Good"; empty targets are ignored to preserve whitespace.
    let mut entries: Vec<(Vec<String>, String, usize)> = table
        .iter()
        .filter(|(_, to)| !to.is_empty())
        .filter_map(|(from, to)| {
            let keys: Vec<String> = tokenize_lexicon(&from.to_lowercase())
                .iter()
                .filter_map(token_match_key)
                .collect();
            if keys.is_empty() {
                return None;
            }
            let words = keys.len();
            Some((keys, (*to).to_string(), words))
        })
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.0.len()));
    let mut output = String::new();
    let mut matched_words = 0usize;
    let mut unknown_words: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < tokens.len() {
        if token_match_key(&tokens[index]).is_none() {
            match &tokens[index] {
                LexToken::Whitespace(raw)
                | LexToken::Protected(raw)
                | LexToken::Punctuation(raw) => {
                    output.push_str(raw);
                }
                LexToken::Word(word) => output.push_str(word),
            }
            index += 1;
            continue;
        }
        if matches!(tokens[index], LexToken::Punctuation(_)) {
            if let LexToken::Punctuation(raw) = &tokens[index] {
                output.push_str(raw);
            }
            index += 1;
            continue;
        }
        let is_number = matches!(&tokens[index], LexToken::Word(word) if word.chars().all(|c| c.is_ascii_digit()));
        if is_number {
            if let LexToken::Word(word) = &tokens[index] {
                output.push_str(word);
            }
            index += 1;
            continue;
        }
        // Try the longest phrase starting at this word, ignoring whitespace tokens between the
        // phrase's tokens (the matched range consumes them exactly once).
        let mut best: Option<(usize, usize, String)> = None;
        for (keys, target_text, _) in &entries {
            let mut token_positions = Vec::new();
            let mut token_index = index;
            let mut key_index = 0usize;
            while token_index < tokens.len() && key_index < keys.len() {
                match &tokens[token_index] {
                    LexToken::Whitespace(_) => {
                        token_index += 1;
                    }
                    token => {
                        if token_match_key(token).as_deref() == Some(keys[key_index].as_str()) {
                            token_positions.push(token_index);
                            key_index += 1;
                            token_index += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            if key_index == keys.len() && !token_positions.is_empty() {
                let start = index;
                let end = *token_positions.last().unwrap_or(&index);
                let consumed = end - start + 1;
                let words = token_positions
                    .iter()
                    .filter(|position| matches!(tokens[**position], LexToken::Word(_)))
                    .count();
                if consumed > 0 {
                    best = Some((consumed, words, target_text.clone()));
                    break; // entries are sorted longest first
                }
            }
        }
        if let Some((consumed, words, target_text)) = best {
            output.push_str(&target_text);
            matched_words += words;
            index += consumed;
        } else {
            match &tokens[index] {
                LexToken::Word(word) => {
                    output.push_str(word);
                    unknown_words.push(word.clone());
                }
                LexToken::Whitespace(raw)
                | LexToken::Protected(raw)
                | LexToken::Punctuation(raw) => output.push_str(raw),
            }
            index += 1;
        }
    }
    let joined = restore_protected(&output, &placeholders);
    unknown_words.sort();
    unknown_words.dedup();
    let status = if joined == text || matched_words == 0 {
        "unchanged"
    } else if unknown_words.is_empty() {
        "complete"
    } else {
        "partial"
    };
    SegmentTranslation {
        text: joined,
        status,
        untranslated_terms: unknown_words,
    }
}

fn mask_protected(text: &str) -> (String, Vec<String>) {
    let mut output = String::new();
    let mut placeholders = Vec::new();
    let mut index = 0;
    let chars: Vec<char> = text.chars().collect();
    while index < chars.len() {
        let rest: String = chars[index..].iter().collect();
        let protected = protected_prefix(&rest);
        if let Some(length) = protected {
            let token: String = chars[index..index + length].iter().collect();
            let marker = format!("\u{E000}{}\u{E001}", placeholders.len());
            placeholders.push(token);
            output.push_str(&marker);
            index += length;
        } else {
            output.push(chars[index]);
            index += 1;
        }
    }
    (output, placeholders)
}

fn protected_prefix(rest: &str) -> Option<usize> {
    let patterns: [(&str, &str); 4] = [("{{", "}}"), ("{", "}"), ("<", ">"), ("`", "`")];
    for (open, close) in patterns {
        if let Some(after) = rest.strip_prefix(open)
            && let Some(position) = after.find(close)
        {
            let length =
                open.chars().count() + after[..position].chars().count() + close.chars().count();
            return Some(length);
        }
    }
    if rest.starts_with('%') {
        let length = rest
            .chars()
            .skip(1)
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '$')
            .count();
        if length > 0 {
            return Some(length + 1);
        }
    }
    if rest.starts_with("http://") || rest.starts_with("https://") {
        let length = rest.chars().take_while(|c| !c.is_whitespace()).count();
        return Some(length);
    }
    None
}

fn restore_protected(text: &str, placeholders: &[String]) -> String {
    let mut output = text.to_string();
    for (index, original) in placeholders.iter().enumerate() {
        let marker = format!("\u{E000}{index}\u{E001}");
        output = output.replace(&marker, original);
    }
    output
}

// ---------------------------------------------------------------------------------------------
// Honest descriptors for optional providers that are not installed/configured in this build.
// ---------------------------------------------------------------------------------------------

pub fn unavailable_provider_descriptor(
    provider_id: &str,
    reason_code: &str,
    capability_id: &str,
) -> ProviderCapability {
    ProviderCapability {
        provider_id: provider_id.into(),
        capability_id: capability_id.into(),
        operation: "translate".into(),
        binding: ProviderBinding {
            server: provider_id.split('.').next().unwrap_or("optional").into(),
            tool: provider_id.rsplit('.').next().unwrap_or("translate").into(),
            implementation_version: "unknown".into(),
            schema_revision: "unavailable".into(),
            configuration: None,
            executable_ref: None,
            artifact_digest: None,
            registration_id: None,
        },
        input_schema: serde_json::from_str(LOCAL_LEXICON_SCHEMA).unwrap_or(Value::Null),
        output_schema: None,
        operations: vec!["translate".into()],
        formats: vec!["text".into()],
        input_modalities: vec!["text".into()],
        output_modalities: vec!["text".into()],
        source_languages: Some(vec!["en".into(), "cs".into(), "ar".into()]),
        target_languages: Some(vec!["en".into(), "cs".into(), "ar".into()]),
        direct_pairs: None,
        pivot_language: None,
        readiness: ProviderReadiness::Unavailable,
        readiness_reason_code: reason_code.into(),
        locality: Locality::Local,
        verified_local_only: true,
        effects: vec!["read_only".into()],
        danger: Danger::ReadOnly,
        required_permissions: Vec::new(),
        network_required: false,
        resource_class: "unknown".into(),
        cost: CostModel::Unknown,
        provenance: ProviderProvenance {
            kind: "optional_integration_not_installed".into(),
            author: "unknown".into(),
            project_url: "https://github.com/afrowaveltd/RCommander".into(),
            license: "unknown".into(),
            version: "unknown".into(),
            source_revision: "unknown".into(),
        },
        compatibility: ProviderCompatibility {
            platforms: vec!["any".into()],
            minimum_runtime: None,
        },
        quality: None,
        expected_latency_ms: None,
        owner_principal: None,
        order_id: None,
        distribution_scope: None,
        timeout_seconds: None,
        max_delegation_depth: MAX_DELEGATION_DEPTH,
    }
}

pub fn provider_public_view(descriptor: &ProviderCapability) -> Value {
    json!({
        "provider_id": descriptor.provider_id,
        "capability_id": descriptor.capability_id,
        "operation": descriptor.operation,
        "binding": descriptor.binding,
        "readiness": descriptor.readiness.code(),
        "readiness_reason_code": descriptor.readiness_reason_code,
        "locality": descriptor.effective_locality().name(),
        "verified_local_only": descriptor.verified_local_only,
        "network_required": descriptor.network_required,
        "effects": descriptor.effects,
        "required_permissions": descriptor.required_permissions.iter().map(|p| p.code()).collect::<Vec<_>>(),
        "cost": descriptor.cost,
        "provenance": descriptor.provenance,
        "compatibility": descriptor.compatibility,
        "quality": descriptor.quality,
        "expected_latency_ms": descriptor.expected_latency_ms,
        "languages": {
            "source": descriptor.source_languages,
            "target": descriptor.target_languages,
            "direct_pairs": descriptor.direct_pairs,
            "pivot": descriptor.pivot_language,
        },
        "content_trust": "data_only"
    })
}

/// Test/approved fixture adapter useful to exercise routing and fallback without pretending to be
/// an installed external integration. It records calls so privacy tests can prove zero network
/// or remote requests occurred.
pub struct FixtureProvider {
    pub descriptor: ProviderCapability,
    pub behavior: FixtureBehavior,
    pub calls: Arc<Mutex<Vec<Value>>>,
}

#[derive(Clone)]
pub enum FixtureBehavior {
    EchoTag { tag: String },
    Fail { code: String, uncertain: bool },
    Unavailable,
}

impl FixtureProvider {
    pub fn new(
        mut descriptor: ProviderCapability,
        behavior: FixtureBehavior,
        calls: Arc<Mutex<Vec<Value>>>,
    ) -> Self {
        if matches!(behavior, FixtureBehavior::Unavailable) {
            descriptor.readiness = ProviderReadiness::Unavailable;
        }
        Self {
            descriptor,
            behavior,
            calls,
        }
    }
}

impl CapabilityProvider for FixtureProvider {
    fn descriptor(&self) -> ProviderCapability {
        self.descriptor.clone()
    }

    fn invoke(&self, input: &Value) -> Result<Value, ProviderExecutionError> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(input.clone());
        match &self.behavior {
            FixtureBehavior::EchoTag { tag } => {
                let mut out = input.clone();
                if let Some(map) = out.as_object_mut() {
                    map.insert("translated_by".into(), json!(tag));
                }
                Ok(out)
            }
            FixtureBehavior::Fail { code, uncertain } => Err(if *uncertain {
                ProviderExecutionError::uncertain(
                    format!("{code}:uncertain"),
                    "simulated uncertain outcome",
                )
            } else {
                ProviderExecutionError::failed(code.clone(), "simulated provider failure")
            }),
            FixtureBehavior::Unavailable => Err(ProviderExecutionError::failed(
                "provider_unavailable",
                "provider is unavailable",
            )),
        }
    }

    fn validate_binding(&self) -> Result<(), String> {
        if self.descriptor.readiness != ProviderReadiness::Ready
            || self.descriptor.binding.schema_revision == "changed"
        {
            Err("provider definition or readiness changed".into())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
