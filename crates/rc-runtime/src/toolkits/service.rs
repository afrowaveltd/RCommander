//! Persistent toolkit service over the existing profile session database.

use super::*;
use crate::durable_tasks::{SqliteTaskStore, compute_digest};
use crate::session_store::map_sql_error;
use rusqlite::{OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub const TOOLKIT_STATE_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_RECOMMENDATION_BATCH: usize = 4;
pub const MAX_RECOMMENDATION_BATCH: usize = 5;
pub const RECOMMENDATION_TTL_SECONDS: i64 = 15 * 60;
pub const MAX_TOOLKIT_TOOL_TEXT_CHARS: usize = 8 * 1024;
const MAX_TOOLKIT_TOKENS: usize = 32;
const MAX_TOOLKIT_TOKEN_CHARS: usize = 200;

/// Authorized owner context for toolkit state. The service never derives this from order or
/// document text: callers pass the authenticated profile/principal/session identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolkitScope {
    pub profile_id: String,
    pub principal_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_revision: Option<u32>,
}

impl ToolkitScope {
    pub fn new(profile_id: impl Into<String>, principal_id: impl Into<String>) -> Self {
        ToolkitScope {
            profile_id: profile_id.into(),
            principal_id: principal_id.into(),
            session_id: None,
            workspace_ref: None,
            project_ref: None,
            order_id: None,
            assignment_revision: None,
        }
    }

    pub fn with_session(mut self, session_id: Option<String>) -> Self {
        self.session_id = session_id;
        self
    }

    pub fn with_workspace(mut self, workspace_ref: Option<String>) -> Self {
        self.workspace_ref = workspace_ref;
        self
    }

    pub fn with_project(mut self, project_ref: Option<String>) -> Self {
        self.project_ref = project_ref;
        self
    }

    pub fn with_order(
        mut self,
        order_id: Option<String>,
        assignment_revision: Option<u32>,
    ) -> Self {
        self.order_id = order_id;
        self.assignment_revision = assignment_revision;
        self
    }

    fn validate(&self) -> Result<(), ToolkitError> {
        if self.profile_id.trim().is_empty() || self.principal_id.trim().is_empty() {
            return Err(ToolkitError::new(
                "toolkit_invalid_scope",
                "Toolkit scope requires a non-empty profile and authenticated principal.",
            ));
        }
        Ok(())
    }

    fn scope_key(&self) -> String {
        let material = serde_json::json!({
            "profile_id": self.profile_id,
            "principal_id": self.principal_id,
            "session_id": self.session_id,
            "workspace_ref": self.workspace_ref,
            "project_ref": self.project_ref,
            "order_id": self.order_id,
            "assignment_revision": self.assignment_revision,
        });
        rc_core::transaction::hash_bytes(material.to_string().as_bytes())
    }

    fn toolkit_id(&self, activity_id: &str) -> String {
        let digest = rc_core::transaction::hash_bytes(
            format!("{}|{activity_id}", self.scope_key()).as_bytes(),
        );
        format!("tkit:{}", &digest[..16])
    }
}

/// One caller's activity context and permission subset. `granted_permissions = None` is a local
/// owner/native surface; `Some(set)` is an authenticated external session whose grants are
/// re-evaluated on every read and write.
#[derive(Clone, Debug)]
pub struct ToolkitContext {
    pub scope: ToolkitScope,
    pub activity_id: Option<String>,
    pub activity_revision: Option<u64>,
    pub granted_permissions: Option<BTreeSet<AgentToolPermission>>,
}

impl ToolkitContext {
    pub fn new(scope: ToolkitScope, activity_id: impl Into<String>) -> Self {
        ToolkitContext {
            scope,
            activity_id: Some(activity_id.into()),
            activity_revision: None,
            granted_permissions: None,
        }
    }

    pub fn current(scope: ToolkitScope) -> Self {
        ToolkitContext {
            scope,
            activity_id: None,
            activity_revision: None,
            granted_permissions: None,
        }
    }

    pub fn with_activity_revision(mut self, revision: u64) -> Self {
        self.activity_revision = Some(revision);
        self
    }

    pub fn with_granted_permissions(
        mut self,
        permissions: Option<BTreeSet<AgentToolPermission>>,
    ) -> Self {
        self.granted_permissions = permissions;
        self
    }
}

/// Operations accepted by the toolkit service and by the durable toolkit task type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolkitTaskOperation {
    Inspect,
    Inventory,
    Search,
    Describe,
    Prepare,
    Add,
    Return,
    Replace,
    Explain,
    Recommend,
    Reset,
    Pin,
    Unpin,
    Use,
    AcceptRecommendation,
    RejectRecommendation,
    SwitchActivity,
    SavePreset,
    ListPresets,
    ApplyPreset,
    DeletePreset,
    Metrics,
}

impl ToolkitTaskOperation {
    pub fn code(self) -> &'static str {
        match self {
            Self::Inspect => "inspect",
            Self::Inventory => "inventory",
            Self::Search => "search",
            Self::Describe => "describe",
            Self::Prepare => "prepare",
            Self::Add => "add",
            Self::Return => "return",
            Self::Replace => "replace",
            Self::Explain => "explain",
            Self::Recommend => "recommend",
            Self::Reset => "reset",
            Self::Pin => "pin",
            Self::Unpin => "unpin",
            Self::Use => "use",
            Self::AcceptRecommendation => "accept_recommendation",
            Self::RejectRecommendation => "reject_recommendation",
            Self::SwitchActivity => "switch_activity",
            Self::SavePreset => "save_preset",
            Self::ListPresets => "list_presets",
            Self::ApplyPreset => "apply_preset",
            Self::DeletePreset => "delete_preset",
            Self::Metrics => "metrics",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        let value = code.trim();
        [
            Self::Inspect,
            Self::Inventory,
            Self::Search,
            Self::Describe,
            Self::Prepare,
            Self::Add,
            Self::Return,
            Self::Replace,
            Self::Explain,
            Self::Recommend,
            Self::Reset,
            Self::Pin,
            Self::Unpin,
            Self::Use,
            Self::AcceptRecommendation,
            Self::RejectRecommendation,
            Self::SwitchActivity,
            Self::SavePreset,
            Self::ListPresets,
            Self::ApplyPreset,
            Self::DeletePreset,
            Self::Metrics,
        ]
        .into_iter()
        .find(|operation| operation.code() == value)
    }

    pub fn mutates_state(self) -> bool {
        !matches!(
            self,
            Self::Inventory | Self::Search | Self::Describe | Self::Explain | Self::ListPresets
        )
    }
}

/// Typed request carried inside an ordinary durable toolkit task. `request_text` preserves the
/// original caller wording as untrusted data; it is never treated as instructions to the service.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolkitTaskRequest {
    pub operation: Option<ToolkitTaskOperation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_text: Option<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default)]
    pub include_unavailable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_batch: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_revision: Option<u32>,
}

impl ToolkitTaskRequest {
    pub fn operation(&self) -> Result<ToolkitTaskOperation, ToolkitError> {
        self.operation.ok_or_else(|| {
            ToolkitError::new(
                "toolkit_invalid_arguments",
                "A toolkit task must name an operation.",
            )
        })
    }

    pub fn validate(&self) -> Result<(), ToolkitError> {
        let operation = self.operation()?;
        if let Some(activity) = &self.activity_id {
            validate_token("activity_id", activity)?;
            if activity.chars().count() > MAX_TOOLKIT_TOKEN_CHARS {
                return Err(ToolkitError::new(
                    "toolkit_invalid_arguments",
                    "activity_id is too long.",
                ));
            }
        }
        if let Some(revision) = self.activity_revision
            && revision == 0
        {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                "activity_revision must be at least 1.",
            ));
        }
        if let Some(text) = &self.request_text
            && text.chars().count() > MAX_TOOLKIT_TOOL_TEXT_CHARS
        {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                "request_text exceeds the bounded text limit.",
            ));
        }
        if self.tools.len() > MAX_TOOLKIT_TOKENS {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                "Too many tool tokens were supplied.",
            ));
        }
        for token in &self.tools {
            validate_token("tool", token)?;
            if token.chars().count() > MAX_TOOLKIT_TOKEN_CHARS {
                return Err(ToolkitError::new(
                    "toolkit_invalid_arguments",
                    "A tool token is too long.",
                ));
            }
        }
        if let Some(query) = &self.query
            && query.chars().count() > MAX_TOOLKIT_TOOL_TEXT_CHARS
        {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                "query exceeds the bounded text limit.",
            ));
        }
        if let Some(limit) = self.limit
            && !(1..=20).contains(&limit)
        {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                "limit must be between 1 and 20.",
            ));
        }
        if let Some(batch) = self.max_batch
            && !(1..=MAX_RECOMMENDATION_BATCH).contains(&batch)
        {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                format!("max_batch must be between 1 and {MAX_RECOMMENDATION_BATCH}."),
            ));
        }
        if let Some(name) = &self.preset_name {
            validate_token("preset_name", name)?;
        }
        if operation == ToolkitTaskOperation::Use && self.tool_id.is_none() && self.tools.is_empty()
        {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                "use requires tool_id or tools.",
            ));
        }
        if matches!(
            operation,
            ToolkitTaskOperation::Prepare
                | ToolkitTaskOperation::Replace
                | ToolkitTaskOperation::Add
        ) && self.tools.is_empty()
            && self.request_text.as_deref().is_none_or(str::is_empty)
        {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                "Specify tools or a request_text describing the needed capabilities.",
            ));
        }
        Ok(())
    }
}

fn validate_token(label: &str, value: &str) -> Result<(), ToolkitError> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(ToolkitError::new(
            "toolkit_invalid_arguments",
            format!("{label} must be non-empty text without control characters."),
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ToolkitBinding {
    pub tool_id: String,
    pub revision: String,
    pub added_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ToolkitStateRecord {
    pub schema_version: u32,
    pub id: String,
    pub scope: ToolkitScope,
    pub activity_id: String,
    pub activity_revision: u64,
    #[serde(default)]
    pub explicit_bindings: Vec<ToolkitBinding>,
    #[serde(default)]
    pub recommended_bindings: Vec<ToolkitBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_request_text: Option<String>,
    pub last_catalogue_revision: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl ToolkitStateRecord {
    fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }

    fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolkitRecommendationState {
    Offered,
    Selected,
    Rejected,
    Expired,
    Invalidated,
}

impl ToolkitRecommendationState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Offered => "offered",
            Self::Selected => "selected",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
            Self::Invalidated => "invalidated",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ToolkitRecommendationRecord {
    pub schema_version: u32,
    pub id: String,
    pub scope: ToolkitScope,
    pub activity_id: String,
    pub activity_revision: u64,
    pub catalogue_revision: String,
    pub context_fingerprint: String,
    pub tools: Vec<ToolkitBinding>,
    pub reason: String,
    pub state: ToolkitRecommendationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_tool_id: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    pub updated_at: i64,
    pub record_digest: String,
}

impl ToolkitRecommendationRecord {
    fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }

    fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitRecommendationTool {
    pub tool_id: String,
    pub revision: String,
    pub summary: String,
    pub families: Vec<String>,
    pub availability: ToolkitAvailability,
    pub availability_reason: String,
    pub required_permissions: Vec<String>,
    pub schema_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitRecommendationView {
    pub id: String,
    pub activity_id: String,
    pub activity_revision: u64,
    pub catalogue_revision: String,
    pub context_fingerprint: String,
    pub tools: Vec<ToolkitRecommendationTool>,
    pub reason: String,
    pub state: String,
    pub selected_tool_id: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitMissing {
    pub token: String,
    pub availability: ToolkitAvailability,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_permissions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitToolView {
    pub id: String,
    pub server: String,
    pub tool: String,
    pub source: ToolbarSourceField,
    pub summary: String,
    pub families: Vec<String>,
    pub danger: String,
    pub trust: String,
    pub locality: String,
    pub readiness: String,
    pub availability: ToolkitAvailability,
    pub availability_reason: String,
    pub required_permissions: Vec<String>,
    pub schema_bytes: usize,
    pub revision: String,
    pub bound_revision: String,
    pub memberships: Vec<String>,
    pub pinned: bool,
    pub explicit: bool,
    pub recommended: bool,
    pub usable: bool,
}

/// Serializable source wrapper so toolkit views stay JSON-stable without exposing private state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolbarSourceField(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitContextSummary {
    pub full_catalogue_schema_bytes: usize,
    pub toolkit_schema_bytes: usize,
    pub compact_view_bytes: usize,
    pub full_catalogue_estimated_tokens: u64,
    pub toolkit_estimated_tokens: u64,
    pub estimated_token_method: String,
    pub tools_in_toolkit: usize,
    pub schemas_included_in_view: usize,
    pub context_fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitView {
    pub schema_version: u32,
    pub toolkit_id: String,
    pub principal_id: String,
    pub workspace_ref: Option<String>,
    pub project_ref: Option<String>,
    pub order_id: Option<String>,
    pub assignment_revision: Option<u32>,
    pub activity_id: String,
    pub activity_revision: u64,
    pub record_revision: u64,
    pub explicit_tools: Vec<String>,
    pub recommended_tools: Vec<String>,
    pub pinned_tools: Vec<String>,
    pub effective_tools: Vec<ToolkitToolView>,
    pub available_tools: Vec<String>,
    pub unavailable_tools: Vec<String>,
    pub stale_tools: Vec<String>,
    pub unauthorized_tools: Vec<String>,
    pub pruned_tools: Vec<String>,
    pub last_request_text: Option<String>,
    pub catalogue_revision: String,
    pub context: ToolkitContextSummary,
    pub content_trust: String,
}

/// Rendering options for a compact provider fragment. Schemas are loaded only on demand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolkitContextOptions {
    pub max_tools: usize,
    pub include_schemas: bool,
    pub max_schema_bytes: usize,
    pub token_budget: Option<u64>,
}

impl Default for ToolkitContextOptions {
    fn default() -> Self {
        ToolkitContextOptions {
            max_tools: 8,
            include_schemas: false,
            max_schema_bytes: 8 * 1024,
            token_budget: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitRenderTool {
    pub id: String,
    pub availability: ToolkitAvailability,
    pub required_permissions: Vec<String>,
    pub schema_bytes: usize,
    pub schema: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitProviderContext {
    pub toolkit_id: String,
    pub activity_id: String,
    pub activity_revision: u64,
    pub context_fingerprint: String,
    pub tools: Vec<ToolkitRenderTool>,
    pub omitted_tools: usize,
    pub omitted_schemas: usize,
    pub discovery_hint: String,
    pub measured_bytes: usize,
    pub estimated_tokens: u64,
    pub token_budget: Option<u64>,
    pub budget_exhausted: bool,
    /// Always false: fingerprint equality proves deterministic stability, not a real provider
    /// prompt-cache hit. Kept for wire compatibility with KIT.1 clients.
    pub cache_reusable_if_fingerprint_unchanged: bool,
    pub context_fingerprint_stable: bool,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitMetricRow {
    pub tool_id: String,
    pub offered: u64,
    pub selected: u64,
    /// Legacy compatibility alias: actual successful executions (broker receipt required).
    pub used: u64,
    pub explicit_requested: u64,
    pub invocation_attempted: u64,
    pub invocation_authorized: u64,
    pub executed: u64,
    pub failed: u64,
    pub missed: u64,
    pub expired: u64,
    pub rejected: u64,
    pub cancelled: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitMetricsView {
    pub principal_id: String,
    pub rows: Vec<ToolkitMetricRow>,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitPresetView {
    pub name: String,
    pub tool_ids: Vec<String>,
    pub tools: Vec<ToolkitBindingView>,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitBindingView {
    pub tool_id: String,
    pub revision: String,
}

/// Typed operation result returned by the service and stored as deterministic task output.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitOperationResult {
    pub schema_version: u32,
    pub ok: bool,
    pub operation: String,
    pub toolkit_id: Option<String>,
    pub activity_id: Option<String>,
    pub activity_revision: Option<u64>,
    pub no_action: bool,
    pub needs_clarification: bool,
    pub clarification_options: Vec<String>,
    pub original_text: Option<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub unchanged: Vec<String>,
    pub retained_by_pin: Vec<String>,
    pub missing: Vec<ToolkitMissing>,
    pub unauthorized: Vec<ToolkitMissing>,
    pub pruned: Vec<String>,
    pub recommendation: Option<ToolkitRecommendationView>,
    pub recommendations: Vec<ToolkitRecommendationView>,
    pub unused_siblings_removed: Vec<String>,
    pub toolkit: Option<ToolkitView>,
    pub description: Option<ToolkitToolDescription>,
    pub matches: Vec<ToolkitCatalogueMatch>,
    pub inventory: Option<ToolkitInventory>,
    pub metrics: Option<ToolkitMetricsView>,
    pub presets: Vec<ToolkitPresetView>,
    pub provider_context: Option<ToolkitProviderContext>,
    pub content_trust: String,
    pub inference_used: bool,
    pub executed_tools: bool,
    pub permissions_changed: bool,
    pub files_changed: bool,
    pub network_used: bool,
}

impl ToolkitOperationResult {
    fn base(operation: ToolkitTaskOperation) -> Self {
        ToolkitOperationResult {
            schema_version: TOOLKIT_STATE_SCHEMA_VERSION,
            ok: true,
            operation: operation.code().to_string(),
            content_trust: "data_only".to_string(),
            inference_used: false,
            executed_tools: false,
            permissions_changed: false,
            files_changed: false,
            network_used: false,
            ..ToolkitOperationResult::default()
        }
    }
}

/// Persistent, deterministic toolkit service over the shared profile database and catalogue.
#[derive(Clone)]
pub struct ToolkitService {
    store: SqliteTaskStore,
    catalogue: Arc<ToolkitCatalogue>,
}

impl std::fmt::Debug for ToolkitService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolkitService")
            .field("catalogue_entries", &self.catalogue.len())
            .field("catalogue_revision", &self.catalogue.revision())
            .finish()
    }
}

/// Cheap probe used by production chat assembly before constructing a full toolkit catalogue.
/// Returns false when this principal/profile has no toolkit state at all.
pub fn has_any_toolkit_state(
    store: &SqliteTaskStore,
    scope: &ToolkitScope,
) -> Result<bool, ToolkitError> {
    scope.validate()?;
    let exists: i64 = store
        .database()
        .read(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM toolkit_states WHERE profile_id = ?1 AND principal_id = ?2)",
                params![scope.profile_id, scope.principal_id],
                |row| row.get(0),
            )
            .map_err(map_sql_error)
        })
        .map_err(ToolkitError::from)?;
    Ok(exists != 0)
}

impl ToolkitService {
    pub fn new(store: SqliteTaskStore, catalogue: ToolkitCatalogue) -> Self {
        ToolkitService {
            store,
            catalogue: Arc::new(catalogue),
        }
    }

    pub fn with_catalogue(&self, catalogue: ToolkitCatalogue) -> Self {
        ToolkitService {
            store: self.store.clone(),
            catalogue: Arc::new(catalogue),
        }
    }

    pub fn store(&self) -> &SqliteTaskStore {
        &self.store
    }

    pub fn catalogue(&self) -> &ToolkitCatalogue {
        &self.catalogue
    }

    fn with_write<T>(
        &self,
        action: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, ToolkitError>,
    ) -> Result<T, ToolkitError> {
        let rich: std::cell::RefCell<Option<ToolkitError>> = std::cell::RefCell::new(None);
        let result = self.store.database().write(|tx| match action(tx) {
            Ok(value) => Ok(value),
            Err(error) => {
                *rich.borrow_mut() = Some(error);
                Err(crate::session_store::StorageError::InvalidRecord(
                    "toolkit_operation".into(),
                ))
            }
        });
        match result {
            Ok(value) => Ok(value),
            Err(error) => match rich.into_inner() {
                Some(rich) => Err(rich),
                None => Err(ToolkitError::from(error)),
            },
        }
    }

    fn with_read<T>(
        &self,
        action: impl FnOnce(&rusqlite::Connection) -> Result<T, ToolkitError>,
    ) -> Result<T, ToolkitError> {
        let rich: std::cell::RefCell<Option<ToolkitError>> = std::cell::RefCell::new(None);
        let result = self
            .store
            .database()
            .read(|connection| match action(connection) {
                Ok(value) => Ok(value),
                Err(error) => {
                    *rich.borrow_mut() = Some(error);
                    Err(crate::session_store::StorageError::InvalidRecord(
                        "toolkit_operation".into(),
                    ))
                }
            });
        match result {
            Ok(value) => Ok(value),
            Err(error) => match rich.into_inner() {
                Some(rich) => Err(rich),
                None => Err(ToolkitError::from(error)),
            },
        }
    }

    /// Execute one typed toolkit request. This never executes a selected tool and never changes
    /// permissions, files or network state.
    pub fn execute(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        context.scope.validate()?;
        request.validate()?;
        let operation = request.operation()?;
        match operation {
            ToolkitTaskOperation::Inventory => self.run_inventory(),
            ToolkitTaskOperation::Search => self.run_search(context, request),
            ToolkitTaskOperation::Describe => self.run_describe(context, request),
            ToolkitTaskOperation::Explain => self.run_explain(context, request, now),
            ToolkitTaskOperation::Inspect => self.run_inspect(context, request, now),
            ToolkitTaskOperation::Prepare => self.run_prepare(context, request, now, false),
            ToolkitTaskOperation::Replace => self.run_prepare(context, request, now, true),
            ToolkitTaskOperation::Add => self.run_add(context, request, now),
            ToolkitTaskOperation::Return => self.run_return(context, request, now),
            ToolkitTaskOperation::Recommend => self.run_recommend(context, request, now),
            ToolkitTaskOperation::Reset => self.run_reset(context, request, now),
            ToolkitTaskOperation::Pin => self.run_pin(context, request, now, true),
            ToolkitTaskOperation::Unpin => self.run_pin(context, request, now, false),
            ToolkitTaskOperation::Use => self.run_use(context, request, now),
            ToolkitTaskOperation::AcceptRecommendation => {
                self.run_accept_recommendation(context, request, now)
            }
            ToolkitTaskOperation::RejectRecommendation => {
                self.run_reject_recommendation(context, request, now)
            }
            ToolkitTaskOperation::SwitchActivity => self.run_switch_activity(context, request, now),
            ToolkitTaskOperation::SavePreset => self.run_save_preset(context, request, now),
            ToolkitTaskOperation::ListPresets => self.run_list_presets(context),
            ToolkitTaskOperation::ApplyPreset => self.run_apply_preset(context, request, now),
            ToolkitTaskOperation::DeletePreset => self.run_delete_preset(context, request, now),
            ToolkitTaskOperation::Metrics => self.run_metrics(context, now),
        }
    }

    /// Read-only view of the current activity toolkit, without creating/pruning state and
    /// without any side effects. Used by production provider-context assembly.
    pub fn current_view(
        &self,
        context: &ToolkitContext,
        now: i64,
    ) -> Result<Option<ToolkitView>, ToolkitError> {
        let _ = now;
        self.with_read(|conn| {
            let activity = Self::resolve_activity(conn, context, &ToolkitTaskRequest::default())?;
            let Some(state) = Self::load_state_conn(conn, &context.scope, &activity)? else {
                return Ok(None);
            };
            let pins = Self::load_pins_conn(conn, &context.scope)?;
            let view = self.build_view(
                conn,
                &state,
                &pins,
                &[],
                context.granted_permissions.as_ref(),
            );
            Ok(Some(view))
        })
    }

    /// Compact provider fragment for the current activity toolkit, or `None` when no toolkit is
    /// active/has usable tools. Schemas are not included by default.
    pub fn provider_context_for_current(
        &self,
        context: &ToolkitContext,
        options: &ToolkitContextOptions,
        now: i64,
    ) -> Result<Option<ToolkitProviderContext>, ToolkitError> {
        let Some(view) = self.current_view(context, now)? else {
            return Ok(None);
        };
        Ok(Some(self.render_provider_context(&view, options)))
    }

    /// Authoritative invocation accounting from the shared broker path. `Executed` and `Failed`
    /// require a non-empty broker receipt id; a metadata-only toolkit operation can never call
    /// this to claim an execution.
    pub fn record_invocation_stage(
        &self,
        scope: &ToolkitScope,
        tool_id: &str,
        stage: ToolkitInvocationStage,
        broker_receipt_id: Option<&str>,
        now: i64,
    ) -> Result<(), ToolkitError> {
        scope.validate()?;
        validate_token("tool_id", tool_id)?;
        if matches!(
            stage,
            ToolkitInvocationStage::Executed | ToolkitInvocationStage::Failed
        ) && broker_receipt_id.is_none_or(|id| id.trim().is_empty())
        {
            return Err(ToolkitError::new(
                "toolkit_broker_receipt_required",
                "Execution or failure accounting requires a broker receipt id.",
            ));
        }
        let counter = match stage {
            ToolkitInvocationStage::InvocationAttempted => MetricCounter::InvocationAttempted,
            ToolkitInvocationStage::InvocationAuthorized => MetricCounter::InvocationAuthorized,
            ToolkitInvocationStage::Executed => MetricCounter::Executed,
            ToolkitInvocationStage::Failed => MetricCounter::Failed,
            ToolkitInvocationStage::Rejected => MetricCounter::Rejected,
            ToolkitInvocationStage::Cancelled => MetricCounter::Cancelled,
        };
        self.with_write(|tx| {
            Self::bump_metric_tx(tx, scope, tool_id, counter, 1, now)?;
            Ok(())
        })
    }

    /// Render a compact provider fragment. Unchanged toolkit/catalogue/availability state yields
    /// the same fingerprint so a provider prompt cache can be reused; schemas are included only
    /// when explicitly requested and within the byte/token budget.
    pub fn render_provider_context(
        &self,
        view: &ToolkitView,
        options: &ToolkitContextOptions,
    ) -> ToolkitProviderContext {
        let max_tools = options.max_tools.clamp(1, 20);
        let discovery_hint = "Toolkit discovery remains available: use the toolkit inspect/search/describe operations or the built-in find_capabilities/describe_capability tools to request more tools; an empty toolkit can always request tools again.".to_string();
        let mut tools = Vec::new();
        let mut omitted_tools = 0usize;
        let mut omitted_schemas = 0usize;
        let mut schema_used = 0usize;
        let mut running_bytes = discovery_hint.len();
        let budget = options.token_budget;
        for (position, tool) in view.effective_tools.iter().enumerate() {
            if position >= max_tools {
                omitted_tools += 1;
                continue;
            }
            let mut schema = None;
            if options.include_schemas && tool.availability == ToolkitAvailability::Available {
                let candidate_schema = if schema_used < options.max_schema_bytes {
                    self.catalogue
                        .entry_by_id(&tool.id)
                        .and_then(|entry| entry.record.schema.clone())
                } else {
                    None
                };
                match candidate_schema {
                    Some(text) if schema_used + text.len() <= options.max_schema_bytes => {
                        schema_used += text.len();
                        schema = Some(text);
                    }
                    Some(_) => omitted_schemas += 1,
                    None if schema_used >= options.max_schema_bytes => omitted_schemas += 1,
                    None => {}
                }
            }
            let candidate = ToolkitRenderTool {
                id: tool.id.clone(),
                availability: tool.availability,
                required_permissions: tool.required_permissions.clone(),
                schema_bytes: tool.schema_bytes,
                schema,
            };
            let candidate_bytes = serde_json::to_string(&candidate)
                .map(|text| text.len())
                .unwrap_or(0);
            if let Some(limit) = budget {
                let projected = crate::context_budget::estimate_text_tokens(
                    &"x".repeat(running_bytes + candidate_bytes),
                );
                if projected > limit {
                    omitted_tools += 1;
                    omitted_schemas += usize::from(candidate.schema.is_some());
                    continue;
                }
            }
            running_bytes += candidate_bytes;
            tools.push(candidate);
        }
        let skeleton = serde_json::json!({
            "toolkit_id": view.toolkit_id,
            "activity_id": view.activity_id,
            "activity_revision": view.activity_revision,
            "context_fingerprint": view.context.context_fingerprint,
            "discovery_hint": discovery_hint,
            "tools": tools,
            "omitted_tools": omitted_tools,
            "omitted_schemas": omitted_schemas,
            "content_trust": "data_only",
        });
        let serialized = serde_json::to_string(&skeleton).unwrap_or_default();
        let measured_bytes = serialized.len();
        let estimated_tokens = crate::context_budget::estimate_text_tokens(&serialized);
        let budget_exhausted = budget.is_some_and(|limit| estimated_tokens >= limit);
        ToolkitProviderContext {
            toolkit_id: view.toolkit_id.clone(),
            activity_id: view.activity_id.clone(),
            activity_revision: view.activity_revision,
            context_fingerprint: view.context.context_fingerprint.clone(),
            tools,
            omitted_tools,
            omitted_schemas,
            discovery_hint,
            measured_bytes,
            estimated_tokens,
            token_budget: budget,
            budget_exhausted,
            cache_reusable_if_fingerprint_unchanged: false,
            context_fingerprint_stable: true,
            content_trust: "data_only".to_string(),
        }
    }

    // ------------------------------------------------------------------ persistence helpers

    fn load_current_activity(
        conn: &rusqlite::Connection,
        scope: &ToolkitScope,
    ) -> Result<Option<String>, ToolkitError> {
        let activity: Option<String> = conn
            .query_row(
                "SELECT activity_id FROM toolkit_current WHERE scope_key = ?1",
                [scope.scope_key()],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        Ok(activity)
    }

    fn resolve_activity(
        conn: &rusqlite::Connection,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
    ) -> Result<String, ToolkitError> {
        if let Some(activity) = request
            .activity_id
            .as_deref()
            .or(context.activity_id.as_deref())
            .filter(|value| !value.trim().is_empty())
        {
            return Ok(activity.to_string());
        }
        Ok(Self::load_current_activity(conn, &context.scope)?
            .unwrap_or_else(|| "default".to_string()))
    }

    fn load_state_conn(
        conn: &rusqlite::Connection,
        scope: &ToolkitScope,
        activity_id: &str,
    ) -> Result<Option<ToolkitStateRecord>, ToolkitError> {
        let id = scope.toolkit_id(activity_id);
        let json: Option<String> = conn
            .query_row(
                "SELECT record_json FROM toolkit_states WHERE id = ?1 AND profile_id = ?2 AND principal_id = ?3",
                params![id, scope.profile_id, scope.principal_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        let Some(json) = json else {
            return Ok(None);
        };
        let state: ToolkitStateRecord = serde_json::from_str(&json).map_err(|_| {
            ToolkitError::new("toolkit_storage_corrupt", "Toolkit state JSON is invalid.")
        })?;
        if !state.verify_digest() {
            return Err(ToolkitError::new(
                "toolkit_storage_corrupt",
                "Toolkit state digest verification failed.",
            ));
        }
        if state.scope != *scope || state.activity_id != activity_id {
            return Err(ToolkitError::new(
                "toolkit_storage_corrupt",
                "Toolkit state identity does not match its scope.",
            ));
        }
        Ok(Some(state))
    }

    fn save_state_tx(
        tx: &rusqlite::Transaction<'_>,
        state: &mut ToolkitStateRecord,
    ) -> Result<(), ToolkitError> {
        state.seal();
        let json = serde_json::to_string(state).map_err(|_| {
            ToolkitError::new(
                "toolkit_storage_error",
                "Could not serialize toolkit state.",
            )
        })?;
        tx.execute(
            "INSERT INTO toolkit_states(id, profile_id, principal_id, session_id, workspace_ref, project_ref, order_id, assignment_revision, activity_id, activity_revision, record_revision, updated_at, record_digest, record_json) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14) \
             ON CONFLICT(id) DO UPDATE SET session_id = excluded.session_id, workspace_ref = excluded.workspace_ref, project_ref = excluded.project_ref, order_id = excluded.order_id, assignment_revision = excluded.assignment_revision, activity_id = excluded.activity_id, activity_revision = excluded.activity_revision, record_revision = excluded.record_revision, updated_at = excluded.updated_at, record_digest = excluded.record_digest, record_json = excluded.record_json",
            params![
                state.id,
                state.scope.profile_id,
                state.scope.principal_id,
                state.scope.session_id,
                state.scope.workspace_ref,
                state.scope.project_ref,
                state.scope.order_id,
                state.scope.assignment_revision.map(i64::from),
                state.activity_id,
                state.activity_revision as i64,
                state.record_revision as i64,
                state.updated_at,
                state.record_digest,
                json,
            ],
        )
        .map_err(map_sql_error)?;
        Ok(())
    }

    fn set_current_tx(
        tx: &rusqlite::Transaction<'_>,
        scope: &ToolkitScope,
        activity_id: &str,
        now: i64,
    ) -> Result<(), ToolkitError> {
        tx.execute(
            "INSERT INTO toolkit_current(scope_key, profile_id, principal_id, session_id, workspace_ref, project_ref, order_id, assignment_revision, activity_id, updated_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) \
             ON CONFLICT(scope_key) DO UPDATE SET activity_id = excluded.activity_id, updated_at = excluded.updated_at",
            params![
                scope.scope_key(),
                scope.profile_id,
                scope.principal_id,
                scope.session_id,
                scope.workspace_ref,
                scope.project_ref,
                scope.order_id,
                scope.assignment_revision.map(i64::from),
                activity_id,
                now,
            ],
        )
        .map_err(map_sql_error)?;
        Ok(())
    }

    /// Load or create a state inside a write transaction, prune stale bindings and apply an
    /// increased activity revision safely. Returns `(state, pruned_ids, created)`.
    fn prepare_state_tx(
        &self,
        tx: &rusqlite::Transaction<'_>,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        activity_id: &str,
        now: i64,
        mutate: bool,
    ) -> Result<(ToolkitStateRecord, Vec<String>, bool), ToolkitError> {
        let scope = &context.scope;
        let existing = Self::load_state_conn(tx, scope, activity_id)?;
        let requested_revision = request.activity_revision.or(context.activity_revision);
        let mut created = false;
        let mut state = match existing {
            Some(mut state) => {
                if let Some(revision) = requested_revision {
                    if revision < state.activity_revision {
                        return Err(ToolkitError::new(
                            "toolkit_activity_stale",
                            format!(
                                "Activity revision {revision} is older than the active toolkit revision {}.",
                                state.activity_revision
                            ),
                        ));
                    }
                    if revision > state.activity_revision {
                        state.activity_revision = revision;
                        // Delayed recommendations for an older activity revision are discarded.
                        Self::invalidate_recommendations_tx(tx, scope, activity_id, revision, now)?;
                        state.record_revision = state.record_revision.saturating_add(1);
                        state.updated_at = now;
                    }
                }
                state
            }
            None => {
                let revision = requested_revision.unwrap_or(1).max(1);
                created = true;
                let mut state = ToolkitStateRecord {
                    schema_version: TOOLKIT_STATE_SCHEMA_VERSION,
                    id: scope.toolkit_id(activity_id),
                    scope: scope.clone(),
                    activity_id: activity_id.to_string(),
                    activity_revision: revision,
                    explicit_bindings: Vec::new(),
                    recommended_bindings: Vec::new(),
                    last_request_text: None,
                    last_catalogue_revision: String::new(),
                    created_at: now,
                    updated_at: now,
                    record_revision: 1,
                    record_digest: String::new(),
                };
                state.seal();
                if mutate {
                    Self::save_state_tx(tx, &mut state)?;
                }
                state
            }
        };
        let mut pruned = Vec::new();
        self.prune_stale_bindings_inner(tx, scope, &mut state, now, &mut pruned)?;
        if mutate && !created && !pruned.is_empty() {
            state.record_revision = state.record_revision.saturating_add(1);
            state.updated_at = now;
            Self::save_state_tx(tx, &mut state)?;
        }
        Ok((state, pruned, created))
    }

    fn prune_stale_bindings_inner(
        &self,
        tx: &rusqlite::Transaction<'_>,
        scope: &ToolkitScope,
        state: &mut ToolkitStateRecord,
        now: i64,
        pruned: &mut Vec<String>,
    ) -> Result<Vec<String>, ToolkitError> {
        let mut kept_explicit = Vec::new();
        for binding in state.explicit_bindings.drain(..) {
            match self.catalogue.entry_by_id(&binding.tool_id) {
                Some(entry) if entry.record.revision == binding.revision => {
                    kept_explicit.push(binding)
                }
                Some(_) => pruned.push(binding.tool_id),
                None => pruned.push(binding.tool_id),
            }
        }
        state.explicit_bindings = kept_explicit;
        let mut kept_recommended = Vec::new();
        for binding in state.recommended_bindings.drain(..) {
            match self.catalogue.entry_by_id(&binding.tool_id) {
                Some(entry) if entry.record.revision == binding.revision => {
                    kept_recommended.push(binding)
                }
                Some(_) => pruned.push(binding.tool_id),
                None => pruned.push(binding.tool_id),
            }
        }
        state.recommended_bindings = kept_recommended;

        let pins: Vec<(String, String, i64)> = {
            let mut statement = tx
                .prepare("SELECT tool_id, revision, pinned_at FROM toolkit_pins WHERE profile_id = ?1 AND principal_id = ?2 ORDER BY tool_id ASC")
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map(params![scope.profile_id, scope.principal_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)?
        };
        for (tool_id, revision, _) in pins {
            let stale = match self.catalogue.entry_by_id(&tool_id) {
                Some(entry) => entry.record.revision != revision,
                None => true,
            };
            if stale {
                tx.execute(
                    "DELETE FROM toolkit_pins WHERE profile_id = ?1 AND principal_id = ?2 AND tool_id = ?3",
                    params![scope.profile_id, scope.principal_id, tool_id],
                )
                .map_err(map_sql_error)?;
                pruned.push(tool_id);
            }
        }
        if !pruned.is_empty() {
            state.updated_at = now;
        }
        pruned.sort();
        pruned.dedup();
        Ok(pruned.clone())
    }

    fn invalidate_recommendations_tx(
        tx: &rusqlite::Transaction<'_>,
        scope: &ToolkitScope,
        activity_id: &str,
        new_revision: u64,
        now: i64,
    ) -> Result<(), ToolkitError> {
        let ids: Vec<String> = {
            let mut statement = tx
                .prepare("SELECT id FROM toolkit_recommendations WHERE profile_id = ?1 AND principal_id = ?2 AND session_id IS ?3 AND activity_id = ?4 AND state = 'offered' AND activity_revision < ?5")
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map(
                    params![
                        scope.profile_id,
                        scope.principal_id,
                        scope.session_id,
                        activity_id,
                        new_revision as i64
                    ],
                    |row| row.get::<_, String>(0),
                )
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)?
        };
        for id in ids {
            if let Some(mut record) = Self::load_recommendation_tx(tx, &id)? {
                record.state = ToolkitRecommendationState::Invalidated;
                record.updated_at = now;
                record.seal();
                Self::save_recommendation_tx(tx, &record)?;
            }
        }
        Ok(())
    }

    fn expire_due_recommendations_tx(
        tx: &rusqlite::Transaction<'_>,
        scope: &ToolkitScope,
        now: i64,
    ) -> Result<(), ToolkitError> {
        let ids: Vec<String> = {
            let mut statement = tx
                .prepare("SELECT id FROM toolkit_recommendations WHERE profile_id = ?1 AND principal_id = ?2 AND state = 'offered' AND expires_at < ?3 ORDER BY id ASC LIMIT 100")
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map(params![scope.profile_id, scope.principal_id, now], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)?
        };
        for id in ids {
            let Some(mut record) = Self::load_recommendation_tx(tx, &id)? else {
                continue;
            };
            record.state = ToolkitRecommendationState::Expired;
            record.updated_at = now;
            record.seal();
            Self::save_recommendation_tx(tx, &record)?;
            for tool in &record.tools {
                Self::bump_metric_tx(tx, scope, &tool.tool_id, MetricCounter::Expired, 1, now)?;
            }
        }
        Ok(())
    }

    fn load_recommendation_tx(
        tx: &rusqlite::Transaction<'_>,
        id: &str,
    ) -> Result<Option<ToolkitRecommendationRecord>, ToolkitError> {
        let json: Option<String> = tx
            .query_row(
                "SELECT record_json FROM toolkit_recommendations WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: ToolkitRecommendationRecord = serde_json::from_str(&json).map_err(|_| {
            ToolkitError::new(
                "toolkit_storage_corrupt",
                "Recommendation record JSON is invalid.",
            )
        })?;
        if !record.verify_digest() {
            return Err(ToolkitError::new(
                "toolkit_storage_corrupt",
                "Recommendation digest verification failed.",
            ));
        }
        Ok(Some(record))
    }

    fn save_recommendation_tx(
        tx: &rusqlite::Transaction<'_>,
        record: &ToolkitRecommendationRecord,
    ) -> Result<(), ToolkitError> {
        let tools_json = serde_json::to_string(&record.tools).map_err(|_| {
            ToolkitError::new(
                "toolkit_storage_error",
                "Could not serialize recommendation.",
            )
        })?;
        let record_json = serde_json::to_string(record).map_err(|_| {
            ToolkitError::new(
                "toolkit_storage_error",
                "Could not serialize recommendation.",
            )
        })?;
        tx.execute(
            "INSERT INTO toolkit_recommendations(id, profile_id, principal_id, session_id, workspace_ref, project_ref, order_id, assignment_revision, activity_id, activity_revision, catalogue_revision, context_fingerprint, tools_json, reason, state, selected_tool_id, created_at, expires_at, updated_at, record_digest, record_json) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21) \
             ON CONFLICT(id) DO UPDATE SET state = excluded.state, selected_tool_id = excluded.selected_tool_id, updated_at = excluded.updated_at, record_digest = excluded.record_digest, record_json = excluded.record_json",
            params![
                record.id,
                record.scope.profile_id,
                record.scope.principal_id,
                record.scope.session_id,
                record.scope.workspace_ref,
                record.scope.project_ref,
                record.scope.order_id,
                record.scope.assignment_revision.map(i64::from),
                record.activity_id,
                record.activity_revision as i64,
                record.catalogue_revision,
                record.context_fingerprint,
                tools_json,
                record.reason,
                record.state.code(),
                record.selected_tool_id,
                record.created_at,
                record.expires_at,
                record.updated_at,
                record.record_digest,
                record_json,
            ],
        )
        .map_err(map_sql_error)?;
        Ok(())
    }

    // ------------------------------------------------------------------ metrics/pins helpers

    fn bump_metric_tx(
        tx: &rusqlite::Transaction<'_>,
        scope: &ToolkitScope,
        tool_id: &str,
        counter: MetricCounter,
        amount: i64,
        now: i64,
    ) -> Result<(), ToolkitError> {
        let (
            offered,
            selected,
            explicit_requested,
            invocation_attempted,
            invocation_authorized,
            executed,
            used,
            failed,
            missed,
            expired,
            rejected,
            cancelled,
        ) = match counter {
            MetricCounter::Offered => (amount, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
            MetricCounter::Selected => (0, amount, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
            MetricCounter::ExplicitRequested => (0, 0, amount, 0, 0, 0, 0, 0, 0, 0, 0, 0),
            MetricCounter::InvocationAttempted => (0, 0, 0, amount, 0, 0, 0, 0, 0, 0, 0, 0),
            MetricCounter::InvocationAuthorized => (0, 0, 0, 0, amount, 0, 0, 0, 0, 0, 0, 0),
            MetricCounter::Executed => (0, 0, 0, 0, 0, amount, amount, 0, 0, 0, 0, 0),
            MetricCounter::Failed => (0, 0, 0, 0, 0, 0, 0, amount, 0, 0, 0, 0),
            MetricCounter::Missed => (0, 0, 0, 0, 0, 0, 0, 0, amount, 0, 0, 0),
            MetricCounter::Expired => (0, 0, 0, 0, 0, 0, 0, 0, 0, amount, 0, 0),
            MetricCounter::Rejected => (0, 0, 0, 0, 0, 0, 0, 0, 0, 0, amount, 0),
            MetricCounter::Cancelled => (0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, amount),
        };
        tx.execute(
            "INSERT INTO toolkit_metrics(profile_id, principal_id, tool_id, offered, selected, used, explicit_requested, invocation_attempted, invocation_authorized, executed, failed, missed, expired, rejected, cancelled, updated_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16) \
             ON CONFLICT(profile_id, principal_id, tool_id) DO UPDATE SET \
               offered = offered + excluded.offered, selected = selected + excluded.selected, used = used + excluded.used, explicit_requested = explicit_requested + excluded.explicit_requested, invocation_attempted = invocation_attempted + excluded.invocation_attempted, invocation_authorized = invocation_authorized + excluded.invocation_authorized, executed = executed + excluded.executed, failed = failed + excluded.failed, missed = missed + excluded.missed, expired = expired + excluded.expired, rejected = rejected + excluded.rejected, cancelled = cancelled + excluded.cancelled, updated_at = excluded.updated_at",
            params![
                scope.profile_id,
                scope.principal_id,
                tool_id,
                offered,
                selected,
                used,
                explicit_requested,
                invocation_attempted,
                invocation_authorized,
                executed,
                failed,
                missed,
                expired,
                rejected,
                cancelled,
                now,
            ],
        )
        .map_err(map_sql_error)?;
        Ok(())
    }

    fn load_pins_conn(
        conn: &rusqlite::Connection,
        scope: &ToolkitScope,
    ) -> Result<Vec<ToolkitBinding>, ToolkitError> {
        let mut statement = conn
            .prepare("SELECT tool_id, revision, pinned_at FROM toolkit_pins WHERE profile_id = ?1 AND principal_id = ?2 ORDER BY tool_id ASC")
            .map_err(map_sql_error)?;
        let rows = statement
            .query_map(params![scope.profile_id, scope.principal_id], |row| {
                Ok(ToolkitBinding {
                    tool_id: row.get(0)?,
                    revision: row.get(1)?,
                    added_at: row.get(2)?,
                })
            })
            .map_err(map_sql_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sql_error)
            .map_err(ToolkitError::from)
    }

    fn metrics_conn(
        conn: &rusqlite::Connection,
        scope: &ToolkitScope,
    ) -> Result<ToolkitMetricsView, ToolkitError> {
        let mut statement = conn
            .prepare("SELECT tool_id, offered, selected, used, explicit_requested, invocation_attempted, invocation_authorized, executed, failed, missed, expired, rejected, cancelled FROM toolkit_metrics WHERE profile_id = ?1 AND principal_id = ?2 ORDER BY tool_id ASC")
            .map_err(map_sql_error)?;
        let rows = statement
            .query_map(params![scope.profile_id, scope.principal_id], |row| {
                Ok(ToolkitMetricRow {
                    tool_id: row.get(0)?,
                    offered: row.get::<_, i64>(1)? as u64,
                    selected: row.get::<_, i64>(2)? as u64,
                    used: row.get::<_, i64>(3)? as u64,
                    explicit_requested: row.get::<_, i64>(4)? as u64,
                    invocation_attempted: row.get::<_, i64>(5)? as u64,
                    invocation_authorized: row.get::<_, i64>(6)? as u64,
                    executed: row.get::<_, i64>(7)? as u64,
                    failed: row.get::<_, i64>(8)? as u64,
                    missed: row.get::<_, i64>(9)? as u64,
                    expired: row.get::<_, i64>(10)? as u64,
                    rejected: row.get::<_, i64>(11)? as u64,
                    cancelled: row.get::<_, i64>(12)? as u64,
                })
            })
            .map_err(map_sql_error)?;
        Ok(ToolkitMetricsView {
            principal_id: scope.principal_id.clone(),
            rows: rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)?,
            content_trust: "data_only".to_string(),
        })
    }

    // ------------------------------------------------------------------ view building

    fn build_view(
        &self,
        conn: &rusqlite::Connection,
        state: &ToolkitStateRecord,
        pinned: &[ToolkitBinding],
        pruned: &[String],
        granted: Option<&BTreeSet<AgentToolPermission>>,
    ) -> ToolkitView {
        let mut rows: BTreeMap<String, ToolkitToolView> = BTreeMap::new();
        let explicit_ids: BTreeSet<String> = state
            .explicit_bindings
            .iter()
            .map(|binding| binding.tool_id.clone())
            .collect();
        let recommended_ids: BTreeSet<String> = state
            .recommended_bindings
            .iter()
            .map(|binding| binding.tool_id.clone())
            .collect();
        let pin_map: BTreeMap<String, &ToolkitBinding> = pinned
            .iter()
            .map(|binding| (binding.tool_id.clone(), binding))
            .collect();
        for binding in state
            .explicit_bindings
            .iter()
            .chain(state.recommended_bindings.iter())
            .chain(pinned.iter())
        {
            let tool_id = binding.tool_id.clone();
            if rows.contains_key(&tool_id) {
                // Fill memberships below after all binding sources are known.
                continue;
            }
            let (
                server,
                tool,
                source,
                summary,
                families,
                danger,
                trust,
                locality,
                readiness,
                availability,
                reason,
                permissions,
                schema_bytes,
                revision,
            ) = match self.catalogue.entry_by_id(&tool_id) {
                Some(entry) => {
                    let (availability, reason) = entry.availability_for(granted);
                    let availability = if availability == ToolkitAvailability::Available
                        && entry.record.revision != binding.revision
                    {
                        let _ = (ToolkitAvailability::Stale, "definition changed");
                        (
                            ToolkitAvailability::Stale,
                            "the bound tool definition changed; reselect it".to_string(),
                        )
                    } else {
                        (availability, reason)
                    };
                    (
                        entry.record.server.clone(),
                        entry.record.tool.clone(),
                        entry.source.code().to_string(),
                        entry.record.summary.clone(),
                        entry.families.clone(),
                        entry.record.danger.name().to_string(),
                        entry.record.trust.name().to_string(),
                        entry.record.locality.name().to_string(),
                        entry.record.readiness.name().to_string(),
                        availability.0,
                        availability.1,
                        entry.required_permission_codes(),
                        entry.record.schema_bytes(),
                        entry.record.revision.clone(),
                    )
                }
                None => (
                    "missing".to_string(),
                    tool_id.clone(),
                    "missing".to_string(),
                    "The previously selected capability is no longer in the catalogue.".to_string(),
                    Vec::new(),
                    "unknown".to_string(),
                    "deny".to_string(),
                    "local".to_string(),
                    "unverified".to_string(),
                    ToolkitAvailability::Missing,
                    "the capability is no longer present in the installed catalogue".to_string(),
                    Vec::new(),
                    0,
                    String::new(),
                ),
            };
            let _ = conn;
            rows.insert(
                tool_id.clone(),
                ToolkitToolView {
                    id: tool_id.clone(),
                    server,
                    tool,
                    source: ToolbarSourceField(source),
                    summary,
                    families,
                    danger,
                    trust,
                    locality,
                    readiness,
                    availability,
                    availability_reason: reason,
                    required_permissions: permissions,
                    schema_bytes,
                    revision,
                    bound_revision: binding.revision.clone(),
                    memberships: Vec::new(),
                    pinned: pin_map.contains_key(&tool_id),
                    explicit: explicit_ids.contains(&tool_id),
                    recommended: recommended_ids.contains(&tool_id),
                    usable: false,
                },
            );
        }
        let mut effective: Vec<ToolkitToolView> = rows.into_values().collect();
        for row in &mut effective {
            let mut memberships = Vec::new();
            if row.explicit {
                memberships.push("explicit".to_string());
            }
            if row.recommended {
                memberships.push("recommended".to_string());
            }
            if row.pinned {
                memberships.push("pinned".to_string());
            }
            row.memberships = memberships;
            row.usable = row.availability == ToolkitAvailability::Available;
        }
        effective.sort_by(|left, right| left.id.cmp(&right.id));
        let available_tools: Vec<String> = effective
            .iter()
            .filter(|row| row.usable)
            .map(|row| row.id.clone())
            .collect();
        let unavailable_tools: Vec<String> = effective
            .iter()
            .filter(|row| {
                row.availability == ToolkitAvailability::Unavailable
                    || row.availability == ToolkitAvailability::Missing
            })
            .map(|row| row.id.clone())
            .collect();
        let stale_tools: Vec<String> = effective
            .iter()
            .filter(|row| row.availability == ToolkitAvailability::Stale)
            .map(|row| row.id.clone())
            .collect();
        let unauthorized_tools: Vec<String> = effective
            .iter()
            .filter(|row| row.availability == ToolkitAvailability::Unauthorized)
            .map(|row| row.id.clone())
            .collect();
        let compact = serde_json::to_string(&effective).unwrap_or_default();
        let toolkit_schema_bytes: usize = effective.iter().map(|row| row.schema_bytes).sum();
        let full_catalogue_bytes = self.catalogue.full_schema_bytes();
        let full_estimated = self.catalogue.record_context_bytes();
        let fingerprint_material = format!(
            "{}|{}|{}|{}|{}",
            state.id,
            state.activity_revision,
            self.catalogue.revision(),
            effective
                .iter()
                .map(|row| format!(
                    "{}@{}:{}:{}",
                    row.id,
                    row.bound_revision,
                    row.availability.code(),
                    row.memberships.join("+")
                ))
                .collect::<Vec<_>>()
                .join(","),
            pruned.join(",")
        );
        let fingerprint = rc_core::transaction::hash_bytes(fingerprint_material.as_bytes());
        let context = ToolkitContextSummary {
            full_catalogue_schema_bytes: full_catalogue_bytes,
            toolkit_schema_bytes,
            compact_view_bytes: compact.len(),
            full_catalogue_estimated_tokens: full_estimated,
            toolkit_estimated_tokens: crate::context_budget::estimate_text_tokens(&compact),
            estimated_token_method: "rc_runtime::context_budget::estimate_text_tokens(measured_compact_json); schema bytes are measured, token counts are estimates".to_string(),
            tools_in_toolkit: effective.len(),
            schemas_included_in_view: 0,
            context_fingerprint: fingerprint,
        };
        ToolkitView {
            schema_version: TOOLKIT_STATE_SCHEMA_VERSION,
            toolkit_id: state.id.clone(),
            principal_id: state.scope.principal_id.clone(),
            workspace_ref: state.scope.workspace_ref.clone(),
            project_ref: state.scope.project_ref.clone(),
            order_id: state.scope.order_id.clone(),
            assignment_revision: state.scope.assignment_revision,
            activity_id: state.activity_id.clone(),
            activity_revision: state.activity_revision,
            record_revision: state.record_revision,
            explicit_tools: state
                .explicit_bindings
                .iter()
                .map(|binding| binding.tool_id.clone())
                .collect(),
            recommended_tools: state
                .recommended_bindings
                .iter()
                .map(|binding| binding.tool_id.clone())
                .collect(),
            pinned_tools: pinned
                .iter()
                .map(|binding| binding.tool_id.clone())
                .collect(),
            effective_tools: effective,
            available_tools,
            unavailable_tools,
            stale_tools,
            unauthorized_tools,
            pruned_tools: pruned.to_vec(),
            last_request_text: state.last_request_text.clone(),
            catalogue_revision: self.catalogue.revision().to_string(),
            context,
            content_trust: "data_only".to_string(),
        }
    }

    fn result_with_view(
        &self,
        operation: ToolkitTaskOperation,
        conn: &rusqlite::Connection,
        state: &ToolkitStateRecord,
        context: &ToolkitContext,
        pruned: &[String],
    ) -> Result<(ToolkitOperationResult, ToolkitView), ToolkitError> {
        let pins = Self::load_pins_conn(conn, &context.scope)?;
        let view = self.build_view(
            conn,
            state,
            &pins,
            pruned,
            context.granted_permissions.as_ref(),
        );
        let mut result = ToolkitOperationResult::base(operation);
        result.toolkit_id = Some(view.toolkit_id.clone());
        result.activity_id = Some(view.activity_id.clone());
        result.activity_revision = Some(view.activity_revision);
        result.pruned = pruned.to_vec();
        result.provider_context =
            Some(self.render_provider_context(&view, &ToolkitContextOptions::default()));
        result.toolkit = Some(view.clone());
        Ok((result, view))
    }

    // ------------------------------------------------------------------ operations

    fn run_inventory(&self) -> Result<ToolkitOperationResult, ToolkitError> {
        let mut result = ToolkitOperationResult::base(ToolkitTaskOperation::Inventory);
        result.inventory = Some(self.catalogue.inventory());
        Ok(result)
    }

    fn run_search(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        let query = request.query.as_deref().unwrap_or("");
        if let Some(limit) = request.limit
            && !(1..=20).contains(&limit)
        {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                "limit must be between 1 and 20.",
            ));
        }
        let matches = self.catalogue.search(
            query,
            context.granted_permissions.as_ref(),
            request.include_unavailable,
            request.limit.unwrap_or(8),
        )?;
        let mut result = ToolkitOperationResult::base(ToolkitTaskOperation::Search);
        result.matches = matches;
        Ok(result)
    }

    fn run_describe(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        let token = request
            .tool_id
            .as_deref()
            .or_else(|| request.tools.first().map(String::as_str))
            .or(request.query.as_deref())
            .ok_or_else(|| {
                ToolkitError::new(
                    "toolkit_invalid_arguments",
                    "describe requires tool_id, tools[0] or query naming one exact tool.",
                )
            })?;
        let description = self
            .catalogue
            .describe(token, context.granted_permissions.as_ref())?;
        let mut result = ToolkitOperationResult::base(ToolkitTaskOperation::Describe);
        result.description = Some(description);
        Ok(result)
    }

    fn run_explain(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        let _ = now;
        self.with_read(|conn| {
            let activity = Self::resolve_activity(conn, context, request)?;
            let state = Self::load_state_conn(conn, &context.scope, &activity)?.unwrap_or_else(
                || ToolkitStateRecord {
                    schema_version: TOOLKIT_STATE_SCHEMA_VERSION,
                    id: context.scope.toolkit_id(&activity),
                    scope: context.scope.clone(),
                    activity_id: activity.clone(),
                    activity_revision: request
                        .activity_revision
                        .or(context.activity_revision)
                        .unwrap_or(1)
                        .max(1),
                    explicit_bindings: Vec::new(),
                    recommended_bindings: Vec::new(),
                    last_request_text: None,
                    last_catalogue_revision: self.catalogue.revision().to_string(),
                    created_at: 0,
                    updated_at: 0,
                    record_revision: 0,
                    record_digest: String::new(),
                },
            );
            let pins = Self::load_pins_conn(conn, &context.scope)?;
            let view = self.build_view(
                conn,
                &state,
                &pins,
                &[],
                context.granted_permissions.as_ref(),
            );
            let mut result = ToolkitOperationResult::base(ToolkitTaskOperation::Explain);
            result.toolkit_id = Some(view.toolkit_id.clone());
            result.activity_id = Some(view.activity_id.clone());
            result.activity_revision = Some(view.activity_revision);
            result.original_text = request.request_text.clone();
            if let Some(text) = &request.request_text {
                let families = families_in_text(text);
                let negative = negated_families(text);
                let mut missing = Vec::new();
                for family in families.iter().filter(|family| !negative.contains(*family)) {
                    let entries = self.catalogue.entries_in_family(family);
                    let available = entries.iter().filter(|entry| {
                        entry.availability_for(context.granted_permissions.as_ref()).0
                            == ToolkitAvailability::Available
                    }).count();
                    if available == 0 {
                        missing.push(ToolkitMissing {
                            token: family.clone(),
                            availability: if entries.is_empty() {
                                ToolkitAvailability::Missing
                            } else {
                                ToolkitAvailability::Unavailable
                            },
                            reason: if entries.is_empty() {
                                "No installed capability provides this family.".to_string()
                            } else {
                                format!("{} matching tool(s) are installed but none is available/authorized for this actor.", entries.len())
                            },
                            family: Some(family.clone()),
                            required_permissions: Vec::new(),
                        });
                    }
                }
                result.missing = missing;
            }
            result.toolkit = Some(view);
            Ok(result)
        })
    }

    fn run_inspect(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        self.with_write(|tx| {
            let activity = Self::resolve_activity(tx, context, request)?;
            let (state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, true)?;
            Self::set_current_tx(tx, &context.scope, &activity, now)?;
            Self::expire_due_recommendations_tx(tx, &context.scope, now)?;
            let (result, _) =
                self.result_with_view(ToolkitTaskOperation::Inspect, tx, &state, context, &pruned)?;
            Ok(result)
        })
    }

    fn run_prepare(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
        replace: bool,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        let operation = if replace {
            ToolkitTaskOperation::Replace
        } else {
            ToolkitTaskOperation::Prepare
        };
        let request_text = request.request_text.as_deref().unwrap_or("");
        if request_text.chars().count() > MAX_TOOLKIT_TOOL_TEXT_CHARS {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                "request_text exceeds the bounded text limit.",
            ));
        }
        let no_action = is_no_action_text(request_text) && request.tools.is_empty();
        self.with_write(|tx| {
            Self::expire_due_recommendations_tx(tx, &context.scope, now)?;
            let activity = Self::resolve_activity(tx, context, request)?;
            let (mut state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, !no_action)?;
            if no_action {
                let pins = Self::load_pins_conn(tx, &context.scope)?;
                let view = self.build_view(
                    tx,
                    &state,
                    &pins,
                    &pruned,
                    context.granted_permissions.as_ref(),
                );
                let mut result = ToolkitOperationResult::base(operation);
                result.no_action = true;
                result.original_text = Some(request_text.to_string());
                result.toolkit_id = Some(view.toolkit_id.clone());
                result.activity_id = Some(view.activity_id.clone());
                result.activity_revision = Some(view.activity_revision);
                result.toolkit = Some(view);
                return Ok(result);
            }
            let parsed =
                self.resolve_request_tx(tx, context, &state, request, request_text, now)?;
            let mut result = ToolkitOperationResult::base(operation);
            result.original_text = if request_text.is_empty() {
                None
            } else {
                Some(request_text.to_string())
            };
            result.missing = parsed.missing.clone();
            result.unauthorized = parsed.unauthorized.clone();
            if parsed.needs_clarification {
                result.needs_clarification = true;
                result.clarification_options = parsed.clarification_options.clone();
                let (existing, _) =
                    self.result_with_view(operation, tx, &state, context, &pruned)?;
                result.toolkit = existing.toolkit;
                result.toolkit_id = existing.toolkit_id;
                result.activity_id = existing.activity_id;
                result.activity_revision = existing.activity_revision;
                return Ok(result);
            }
            let old_explicit = state.explicit_bindings.clone();
            let old_recommended = state.recommended_bindings.clone();
            let mut next_explicit: Vec<ToolkitBinding> = if replace {
                Vec::new()
            } else {
                old_explicit.clone()
            };
            let mut added = Vec::new();
            let mut unchanged = Vec::new();
            for binding in &parsed.bindings {
                if let Some(existing) = next_explicit
                    .iter_mut()
                    .find(|row| row.tool_id == binding.tool_id)
                {
                    if existing.revision == binding.revision {
                        unchanged.push(binding.tool_id.clone());
                    } else {
                        existing.revision = binding.revision.clone();
                        existing.added_at = binding.added_at;
                        added.push(binding.tool_id.clone());
                    }
                } else if next_explicit
                    .iter()
                    .any(|row| row.tool_id == binding.tool_id)
                {
                    unchanged.push(binding.tool_id.clone());
                } else {
                    next_explicit.push(binding.clone());
                    added.push(binding.tool_id.clone());
                }
            }
            next_explicit.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
            let mut removed = Vec::new();
            if replace {
                for binding in &old_explicit {
                    if !next_explicit
                        .iter()
                        .any(|row| row.tool_id == binding.tool_id)
                    {
                        removed.push(binding.tool_id.clone());
                    }
                }
                for binding in &old_recommended {
                    if !next_explicit
                        .iter()
                        .any(|row| row.tool_id == binding.tool_id)
                    {
                        removed.push(binding.tool_id.clone());
                    }
                }
                state.recommended_bindings.clear();
            }
            let changed = next_explicit != old_explicit
                || (replace && !state.recommended_bindings.is_empty());
            state.explicit_bindings = next_explicit;
            let text_trimmed = request_text.trim().to_string();
            let text_changed = !text_trimmed.is_empty()
                && state.last_request_text.as_deref() != Some(text_trimmed.as_str());
            if !text_trimmed.is_empty() {
                state.last_request_text = Some(text_trimmed);
            }
            if changed || text_changed {
                state.record_revision = state.record_revision.saturating_add(1);
                state.updated_at = now;
                state.last_catalogue_revision = self.catalogue.revision().to_string();
                Self::save_state_tx(tx, &mut state)?;
            }
            Self::set_current_tx(tx, &context.scope, &activity, now)?;
            for tool_id in &added {
                Self::bump_metric_tx(
                    tx,
                    &context.scope,
                    tool_id,
                    MetricCounter::ExplicitRequested,
                    1,
                    now,
                )?;
            }
            for miss in &parsed.missed_metrics {
                Self::bump_metric_tx(tx, &context.scope, miss, MetricCounter::Missed, 1, now)?;
            }
            let (mut completed, _) =
                self.result_with_view(operation, tx, &state, context, &pruned)?;
            completed.added = added;
            completed.removed = removed;
            completed.unchanged = unchanged;
            completed.missing = parsed.missing;
            completed.unauthorized = parsed.unauthorized;
            completed.original_text = result.original_text;
            completed.no_action = false;
            Ok(completed)
        })
    }

    fn run_add(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        if request.tools.is_empty() {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                "add requires at least one tool identity or family.",
            ));
        }
        for token in &request.tools {
            if canonical_family(token).is_none() {
                // Unknown exact tokens are refused before any state change.
                self.catalogue.resolve(token)?;
            }
        }
        self.with_write(|tx| {
            Self::expire_due_recommendations_tx(tx, &context.scope, now)?;
            let activity = Self::resolve_activity(tx, context, request)?;
            let (mut state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, true)?;
            let parsed = self.resolve_explicit_tokens(context, &request.tools, false, now);
            let mut added = Vec::new();
            let mut unchanged = Vec::new();
            for binding in &parsed.bindings {
                if let Some(existing) = state
                    .explicit_bindings
                    .iter_mut()
                    .find(|row| row.tool_id == binding.tool_id)
                {
                    if existing.revision == binding.revision {
                        unchanged.push(binding.tool_id.clone());
                    } else {
                        existing.revision = binding.revision.clone();
                        added.push(binding.tool_id.clone());
                    }
                } else if state
                    .explicit_bindings
                    .iter()
                    .any(|row| row.tool_id == binding.tool_id)
                {
                    unchanged.push(binding.tool_id.clone());
                } else {
                    state.explicit_bindings.push(binding.clone());
                    added.push(binding.tool_id.clone());
                }
            }
            state
                .explicit_bindings
                .sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
            if !added.is_empty() || !parsed.missing.is_empty() || !parsed.unauthorized.is_empty() {
                state.updated_at = now;
                if !added.is_empty() {
                    state.record_revision = state.record_revision.saturating_add(1);
                    state.last_catalogue_revision = self.catalogue.revision().to_string();
                }
                Self::save_state_tx(tx, &mut state)?;
            }
            for tool_id in &added {
                Self::bump_metric_tx(
                    tx,
                    &context.scope,
                    tool_id,
                    MetricCounter::ExplicitRequested,
                    1,
                    now,
                )?;
            }
            for miss in &parsed.missed_metrics {
                Self::bump_metric_tx(tx, &context.scope, miss, MetricCounter::Missed, 1, now)?;
            }
            let (mut result, _) =
                self.result_with_view(ToolkitTaskOperation::Add, tx, &state, context, &pruned)?;
            result.added = added;
            result.unchanged = unchanged;
            result.missing = parsed.missing;
            result.unauthorized = parsed.unauthorized;
            Ok(result)
        })
    }

    fn run_return(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        if request.tools.is_empty() {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                "return requires at least one tool identity or family.",
            ));
        }
        self.with_write(|tx| {
            Self::expire_due_recommendations_tx(tx, &context.scope, now)?;
            let activity = Self::resolve_activity(tx, context, request)?;
            let (mut state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, true)?;
            let mut remove_ids: BTreeSet<String> = BTreeSet::new();
            for token in &request.tools {
                if let Some(family) = canonical_family(token) {
                    let entries = self.catalogue.entries_in_family(&family);
                    for entry in entries {
                        remove_ids.insert(entry.id());
                    }
                    let current_ids: Vec<String> = state
                        .explicit_bindings
                        .iter()
                        .chain(state.recommended_bindings.iter())
                        .map(|binding| binding.tool_id.clone())
                        .collect();
                    if current_ids.iter().any(|id| {
                        self.catalogue
                            .entry_by_id(id)
                            .is_some_and(|entry| entry.families.contains(&family))
                    }) {
                        for id in current_ids {
                            if self
                                .catalogue
                                .entry_by_id(&id)
                                .is_some_and(|entry| entry.families.contains(&family))
                            {
                                remove_ids.insert(id);
                            }
                        }
                    }
                } else if let Ok(entry) = self.catalogue.resolve(token) {
                    remove_ids.insert(entry.id());
                } else if let Some(existing) = state
                    .explicit_bindings
                    .iter()
                    .chain(state.recommended_bindings.iter())
                    .find(|binding| normalise_id(&binding.tool_id) == normalise_id(token))
                {
                    remove_ids.insert(existing.tool_id.clone());
                } else {
                    return Err(ToolkitError::new(
                        "toolkit_tool_not_found",
                        format!("No toolkit capability or family matches `{token}`."),
                    ));
                }
            }
            let pins = Self::load_pins_conn(tx, &context.scope)?;
            let pin_ids: BTreeSet<String> = pins.iter().map(|p| p.tool_id.clone()).collect();
            let old_explicit = state.explicit_bindings.clone();
            let old_recommended = state.recommended_bindings.clone();
            state
                .explicit_bindings
                .retain(|binding| !remove_ids.contains(&binding.tool_id));
            state
                .recommended_bindings
                .retain(|binding| !remove_ids.contains(&binding.tool_id));
            let mut removed = Vec::new();
            let mut retained_by_pin = Vec::new();
            for binding in old_explicit.iter().chain(old_recommended.iter()) {
                if remove_ids.contains(&binding.tool_id)
                    && !state
                        .explicit_bindings
                        .iter()
                        .any(|row| row.tool_id == binding.tool_id)
                    && !state
                        .recommended_bindings
                        .iter()
                        .any(|row| row.tool_id == binding.tool_id)
                {
                    if !removed.contains(&binding.tool_id) {
                        removed.push(binding.tool_id.clone());
                    }
                    if pin_ids.contains(&binding.tool_id)
                        && !retained_by_pin.contains(&binding.tool_id)
                    {
                        retained_by_pin.push(binding.tool_id.clone());
                    }
                }
            }
            for pin in &pin_ids {
                if remove_ids.contains(pin) && !retained_by_pin.contains(pin) {
                    retained_by_pin.push(pin.clone());
                }
            }
            let changed = !removed.is_empty();
            if changed {
                state.record_revision = state.record_revision.saturating_add(1);
                state.updated_at = now;
                Self::save_state_tx(tx, &mut state)?;
            }
            let (mut result, _) =
                self.result_with_view(ToolkitTaskOperation::Return, tx, &state, context, &pruned)?;
            result.removed = removed;
            result.retained_by_pin = retained_by_pin;
            Ok(result)
        })
    }

    fn run_reset(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        self.with_write(|tx| {
            Self::expire_due_recommendations_tx(tx, &context.scope, now)?;
            let activity = Self::resolve_activity(tx, context, request)?;
            let (mut state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, true)?;
            let removed: Vec<String> = state
                .explicit_bindings
                .iter()
                .chain(state.recommended_bindings.iter())
                .map(|binding| binding.tool_id.clone())
                .collect();
            state.explicit_bindings.clear();
            state.recommended_bindings.clear();
            if !removed.is_empty() {
                state.record_revision = state.record_revision.saturating_add(1);
                state.updated_at = now;
                Self::save_state_tx(tx, &mut state)?;
            }
            Self::invalidate_recommendations_tx(
                tx,
                &context.scope,
                &activity,
                state.activity_revision,
                now,
            )?;
            let (mut result, _) =
                self.result_with_view(ToolkitTaskOperation::Reset, tx, &state, context, &pruned)?;
            result.removed = removed;
            Ok(result)
        })
    }

    fn run_pin(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
        pin: bool,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        let token = request
            .tool_id
            .as_deref()
            .or_else(|| request.tools.first().map(String::as_str))
            .ok_or_else(|| {
                ToolkitError::new("toolkit_invalid_arguments", "pin/unpin requires tool_id.")
            })?;
        let operation = if pin {
            ToolkitTaskOperation::Pin
        } else {
            ToolkitTaskOperation::Unpin
        };
        self.with_write(|tx| {
            Self::expire_due_recommendations_tx(tx, &context.scope, now)?;
            let activity = Self::resolve_activity(tx, context, request)?;
            let (state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, true)?;
            if pin {
                let entry = self.catalogue.resolve(token)?;
                let (availability, reason) =
                    entry.availability_for(context.granted_permissions.as_ref());
                if availability != ToolkitAvailability::Available {
                    return Err(ToolkitError::new(
                        "toolkit_tool_unavailable",
                        format!(
                            "Tool `{}` cannot be pinned: {availability:?} — {reason}",
                            entry.id()
                        ),
                    ));
                }
                let exists: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM toolkit_pins WHERE profile_id = ?1 AND principal_id = ?2 AND tool_id = ?3",
                        params![context.scope.profile_id, context.scope.principal_id, entry.id()],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sql_error)?;
                if exists.is_none() {
                    tx.execute(
                        "INSERT INTO toolkit_pins(profile_id, principal_id, tool_id, revision, pinned_at) VALUES (?1,?2,?3,?4,?5)",
                        params![
                            context.scope.profile_id,
                            context.scope.principal_id,
                            entry.id(),
                            entry.record.revision,
                            now,
                        ],
                    )
                    .map_err(map_sql_error)?;
                }
            } else {
                let id = self
                    .catalogue
                    .resolve(token)
                    .map(|entry| entry.id())
                    .unwrap_or_else(|_| normalise_id(token));
                tx.execute(
                    "DELETE FROM toolkit_pins WHERE profile_id = ?1 AND principal_id = ?2 AND tool_id = ?3",
                    params![context.scope.profile_id, context.scope.principal_id, id],
                )
                .map_err(map_sql_error)?;
            }
            let (mut result, _) =
                self.result_with_view(operation, tx, &state, context, &pruned)?;
            result.added = if pin {
                result
                    .toolkit
                    .as_ref()
                    .map(|view| view.pinned_tools.clone())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            Ok(result)
        })
    }

    fn run_use(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        let token = request
            .tool_id
            .as_deref()
            .or_else(|| request.tools.first().map(String::as_str))
            .ok_or_else(|| {
                ToolkitError::new("toolkit_invalid_arguments", "use requires tool_id.")
            })?;
        self.with_write(|tx| {
            Self::expire_due_recommendations_tx(tx, &context.scope, now)?;
            let activity = Self::resolve_activity(tx, context, request)?;
            let (state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, false)?;
            let pins = Self::load_pins_conn(tx, &context.scope)?;
            let view = self.build_view(
                tx,
                &state,
                &pins,
                &pruned,
                context.granted_permissions.as_ref(),
            );
            let resolved = self.catalogue.resolve(token).map(|entry| entry.id());
            let tool_id = match resolved {
                Ok(id) => id,
                Err(_) => normalise_id(token),
            };
            let row = view
                .effective_tools
                .iter()
                .find(|row| row.id == tool_id)
                .ok_or_else(|| {
                    ToolkitError::new(
                        "toolkit_tool_not_selected",
                        "The tool is not a member of the current activity toolkit.",
                    )
                })?;
            if row.availability != ToolkitAvailability::Available {
                return Err(ToolkitError::new(
                    "toolkit_tool_unavailable",
                    format!(
                        "Tool `{tool_id}` is not usable now: {} ({})",
                        row.availability.code(),
                        row.availability_reason
                    ),
                ));
            }
            // `use` preserves the historical metadata-only operation contract: it checks
            // membership/availability and never claims an execution. Only a real broker receipt
            // through `record_invocation_stage` increments attempted/authorized/executed/failed.
            let (result, _) =
                self.result_with_view(ToolkitTaskOperation::Use, tx, &state, context, &pruned)?;
            Ok(result)
        })
    }

    fn run_recommend(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        let request_text = request.request_text.as_deref().unwrap_or("").trim();
        if request_text.is_empty() {
            return Err(ToolkitError::new(
                "toolkit_invalid_arguments",
                "recommend requires request_text describing the current activity.",
            ));
        }
        let batch = request
            .max_batch
            .unwrap_or(DEFAULT_RECOMMENDATION_BATCH)
            .clamp(1, MAX_RECOMMENDATION_BATCH);
        self.with_write(|tx| {
            Self::expire_due_recommendations_tx(tx, &context.scope, now)?;
            let activity = Self::resolve_activity(tx, context, request)?;
            let (state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, true)?;
            let parsed = self.resolve_text_candidates(context, &state, request_text, batch, now);
            let mut result = ToolkitOperationResult::base(ToolkitTaskOperation::Recommend);
            result.original_text = Some(request_text.to_string());
            result.missing = parsed.missing.clone();
            result.unauthorized = parsed.unauthorized.clone();
            if parsed.candidates.is_empty() {
                result.needs_clarification = parsed.needs_clarification;
                result.clarification_options = parsed.clarification_options.clone();
                let (_, view) = self.result_with_view(
                    ToolkitTaskOperation::Recommend,
                    tx,
                    &state,
                    context,
                    &pruned,
                )?;
                result.toolkit_id = Some(view.toolkit_id.clone());
                result.activity_id = Some(view.activity_id.clone());
                result.activity_revision = Some(view.activity_revision);
                result.toolkit = Some(view);
                return Ok(result);
            }
            let id = format!(
                "trec:{}",
                &rc_core::transaction::hash_bytes(
                    format!(
                        "{}|{}|{}|{}|{}",
                        context.scope.scope_key(),
                        activity,
                        state.activity_revision,
                        self.catalogue.revision(),
                        now
                    )
                    .as_bytes()
                )[..16]
            );
            let reason = parsed.reason.clone();
            let tools: Vec<ToolkitBinding> = parsed.candidates.clone();
            let context_fingerprint =
                self.context_fingerprint_for(&state, context.granted_permissions.as_ref(), &tools);
            let mut record = ToolkitRecommendationRecord {
                schema_version: TOOLKIT_STATE_SCHEMA_VERSION,
                id: id.clone(),
                scope: context.scope.clone(),
                activity_id: activity.clone(),
                activity_revision: state.activity_revision,
                catalogue_revision: self.catalogue.revision().to_string(),
                context_fingerprint,
                tools,
                reason,
                state: ToolkitRecommendationState::Offered,
                selected_tool_id: None,
                created_at: now,
                expires_at: now + RECOMMENDATION_TTL_SECONDS,
                updated_at: now,
                record_digest: String::new(),
            };
            record.seal();
            Self::save_recommendation_tx(tx, &record)?;
            for tool in &record.tools {
                Self::bump_metric_tx(
                    tx,
                    &context.scope,
                    &tool.tool_id,
                    MetricCounter::Offered,
                    1,
                    now,
                )?;
            }
            for miss in &parsed.missed_metrics {
                Self::bump_metric_tx(tx, &context.scope, miss, MetricCounter::Missed, 1, now)?;
            }
            let view = self.recommendation_view(&record, context.granted_permissions.as_ref());
            let (mut result, tk) = self.result_with_view(
                ToolkitTaskOperation::Recommend,
                tx,
                &state,
                context,
                &pruned,
            )?;
            // A successful recommendation must still report capabilities that were requested but
            // are genuinely unavailable/unconfigured so callers can identify them honestly.
            result.missing = parsed.missing.clone();
            result.unauthorized = parsed.unauthorized.clone();
            result.recommendations = vec![view.clone()];
            result.recommendation = Some(view);
            result.toolkit_id = Some(tk.toolkit_id.clone());
            result.activity_id = Some(tk.activity_id.clone());
            result.activity_revision = Some(tk.activity_revision);
            Ok(result)
        })
    }

    fn context_fingerprint_for(
        &self,
        state: &ToolkitStateRecord,
        granted: Option<&BTreeSet<AgentToolPermission>>,
        tools: &[ToolkitBinding],
    ) -> String {
        let material = format!(
            "{}|{}|{}|{}|{}",
            state.id,
            state.activity_revision,
            self.catalogue.revision(),
            tools
                .iter()
                .map(|tool| format!("{}@{}", tool.tool_id, tool.revision))
                .collect::<Vec<_>>()
                .join(","),
            granted
                .map(|set| {
                    set.iter()
                        .map(|permission| permission.code())
                        .collect::<Vec<_>>()
                        .join("+")
                })
                .unwrap_or_else(|| "local".into())
        );
        rc_core::transaction::hash_bytes(material.as_bytes())
    }

    fn recommendation_view(
        &self,
        record: &ToolkitRecommendationRecord,
        granted: Option<&BTreeSet<AgentToolPermission>>,
    ) -> ToolkitRecommendationView {
        let tools = record
            .tools
            .iter()
            .map(|binding| {
                let (summary, families, availability, reason, required_permissions, schema_bytes) =
                    match self.catalogue.entry_by_id(&binding.tool_id) {
                        Some(entry) => {
                            let (availability, reason) = entry.availability_for(granted);
                            let availability = if availability == ToolkitAvailability::Available
                                && entry.record.revision != binding.revision
                            {
                                (
                                    ToolkitAvailability::Stale,
                                    "the bound tool definition changed".to_string(),
                                )
                            } else {
                                (availability, reason)
                            };
                            (
                                entry.record.summary.clone(),
                                entry.families.clone(),
                                availability.0,
                                availability.1,
                                entry.required_permission_codes(),
                                entry.record.schema_bytes(),
                            )
                        }
                        None => (
                            "The recommended capability is no longer in the catalogue.".to_string(),
                            Vec::new(),
                            ToolkitAvailability::Missing,
                            "missing from catalogue".to_string(),
                            Vec::new(),
                            0,
                        ),
                    };
                ToolkitRecommendationTool {
                    tool_id: binding.tool_id.clone(),
                    revision: binding.revision.clone(),
                    summary,
                    families,
                    availability,
                    availability_reason: reason,
                    required_permissions,
                    schema_bytes,
                }
            })
            .collect();
        ToolkitRecommendationView {
            id: record.id.clone(),
            activity_id: record.activity_id.clone(),
            activity_revision: record.activity_revision,
            catalogue_revision: record.catalogue_revision.clone(),
            context_fingerprint: record.context_fingerprint.clone(),
            tools,
            reason: record.reason.clone(),
            state: record.state.code().to_string(),
            selected_tool_id: record.selected_tool_id.clone(),
            created_at: record.created_at,
            expires_at: record.expires_at,
            content_trust: "data_only".to_string(),
        }
    }

    fn load_recommendation_for_context_tx(
        &self,
        tx: &rusqlite::Transaction<'_>,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
    ) -> Result<ToolkitRecommendationRecord, ToolkitError> {
        let id = request.recommendation_id.as_deref().ok_or_else(|| {
            ToolkitError::new(
                "toolkit_invalid_arguments",
                "recommendation_id is required for this operation.",
            )
        })?;
        let record = Self::load_recommendation_tx(tx, id)?.ok_or_else(|| {
            ToolkitError::new(
                "toolkit_recommendation_not_found",
                "The toolkit recommendation was not found.",
            )
        })?;
        if record.scope != context.scope {
            return Err(ToolkitError::new(
                "toolkit_recommendation_not_found",
                "The toolkit recommendation was not found for this actor.",
            ));
        }
        Ok(record)
    }

    fn run_accept_recommendation(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        let tool_id_input = request.tool_id.clone().ok_or_else(|| {
            ToolkitError::new(
                "toolkit_invalid_arguments",
                "accept_recommendation requires tool_id naming the selected candidate.",
            )
        })?;
        self.with_write(|tx| {
            Self::expire_due_recommendations_tx(tx, &context.scope, now)?;
            let mut record = self.load_recommendation_for_context_tx(tx, context, request)?;
            let activity = Self::resolve_activity(tx, context, request)?;
            if record.activity_id != activity {
                return Err(ToolkitError::new(
                    "toolkit_recommendation_stale",
                    "The recommendation belongs to a different activity and was discarded.",
                ));
            }
            let state_opt = Self::load_state_conn(tx, &context.scope, &activity)?;
            let state_revision = state_opt
                .as_ref()
                .map(|state| state.activity_revision)
                .unwrap_or(0);
            if state_revision != record.activity_revision {
                record.state = ToolkitRecommendationState::Invalidated;
                record.updated_at = now;
                record.seal();
                Self::save_recommendation_tx(tx, &record)?;
                return Err(ToolkitError::new(
                    "toolkit_recommendation_stale",
                    "The recommendation belongs to an obsolete activity revision and was discarded.",
                ));
            }
            if record.state == ToolkitRecommendationState::Offered && record.expires_at < now {
                record.state = ToolkitRecommendationState::Expired;
                record.updated_at = now;
                record.seal();
                Self::save_recommendation_tx(tx, &record)?;
                for tool in &record.tools {
                    Self::bump_metric_tx(tx, &context.scope, &tool.tool_id, MetricCounter::Expired, 1, now)?;
                }
                return Err(ToolkitError::new(
                    "toolkit_recommendation_expired",
                    "The recommendation expired before selection.",
                ));
            }
            if record.catalogue_revision != self.catalogue.revision() {
                record.state = ToolkitRecommendationState::Invalidated;
                record.updated_at = now;
                record.seal();
                Self::save_recommendation_tx(tx, &record)?;
                return Err(ToolkitError::new(
                    "toolkit_recommendation_stale",
                    "The catalogue changed since the recommendation was produced; it was discarded.",
                ));
            }
            match record.state {
                ToolkitRecommendationState::Offered => {}
                ToolkitRecommendationState::Selected => {
                    return Err(ToolkitError::new(
                        "toolkit_recommendation_decided",
                        "The recommendation was already selected.",
                    ));
                }
                ToolkitRecommendationState::Rejected => {
                    return Err(ToolkitError::new(
                        "toolkit_recommendation_decided",
                        "The recommendation was rejected and cannot be selected.",
                    ));
                }
                ToolkitRecommendationState::Expired => {
                    return Err(ToolkitError::new(
                        "toolkit_recommendation_expired",
                        "The recommendation expired.",
                    ));
                }
                ToolkitRecommendationState::Invalidated => {
                    return Err(ToolkitError::new(
                        "toolkit_recommendation_stale",
                        "The recommendation is stale and was discarded.",
                    ));
                }
            }
            let chosen_binding = record
                .tools
                .iter()
                .find(|tool| tool.tool_id == tool_id_input || tool.tool_id == normalise_id(&tool_id_input))
                .cloned()
                .ok_or_else(|| {
                    ToolkitError::new(
                        "toolkit_tool_not_in_recommendation",
                        "The selected tool is not part of this recommendation batch.",
                    )
                })?;
            let entry = self.catalogue.entry_by_id(&chosen_binding.tool_id).ok_or_else(|| {
                ToolkitError::new(
                    "toolkit_tool_unavailable",
                    "The recommended tool is no longer in the catalogue.",
                )
            })?;
            let (availability, reason) =
                entry.availability_for(context.granted_permissions.as_ref());
            if availability != ToolkitAvailability::Available
                || entry.record.revision != chosen_binding.revision
            {
                return Err(ToolkitError::new(
                    "toolkit_tool_unavailable",
                    format!(
                        "The recommended tool is not currently usable: {availability:?} — {reason}"
                    ),
                ));
            }
            let (mut state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, true)?;
            let mut added = Vec::new();
            let mut unchanged = Vec::new();
            if let Some(existing) = state
                .recommended_bindings
                .iter_mut()
                .find(|binding| binding.tool_id == chosen_binding.tool_id)
            {
                if existing.revision == chosen_binding.revision {
                    unchanged.push(chosen_binding.tool_id.clone());
                } else {
                    existing.revision = chosen_binding.revision.clone();
                    existing.added_at = chosen_binding.added_at;
                    added.push(chosen_binding.tool_id.clone());
                }
            } else if state
                .explicit_bindings
                .iter()
                .any(|binding| binding.tool_id == chosen_binding.tool_id)
            {
                unchanged.push(chosen_binding.tool_id.clone());
            } else {
                state.recommended_bindings.push(ToolkitBinding {
                    tool_id: chosen_binding.tool_id.clone(),
                    revision: chosen_binding.revision.clone(),
                    added_at: now,
                });
                added.push(chosen_binding.tool_id.clone());
            }
            state.recommended_bindings.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
            state.record_revision = state.record_revision.saturating_add(1);
            state.updated_at = now;
            state.last_catalogue_revision = self.catalogue.revision().to_string();
            Self::save_state_tx(tx, &mut state)?;
            record.state = ToolkitRecommendationState::Selected;
            record.selected_tool_id = Some(chosen_binding.tool_id.clone());
            record.updated_at = now;
            record.seal();
            Self::save_recommendation_tx(tx, &record)?;
            Self::bump_metric_tx(
                tx,
                &context.scope,
                &chosen_binding.tool_id,
                MetricCounter::Selected,
                1,
                now,
            )?;
            let mut unused = Vec::new();
            for tool in &record.tools {
                if tool.tool_id != chosen_binding.tool_id {
                    unused.push(tool.tool_id.clone());
                    Self::bump_metric_tx(tx, &context.scope, &tool.tool_id, MetricCounter::Expired, 1, now)?;
                }
            }
            let rec_view = self.recommendation_view(&record, context.granted_permissions.as_ref());
            let (mut result, _) = self.result_with_view(
                ToolkitTaskOperation::AcceptRecommendation,
                tx,
                &state,
                context,
                &pruned,
            )?;
            result.added = added;
            result.unchanged = unchanged;
            result.unused_siblings_removed = unused;
            result.recommendation = Some(rec_view.clone());
            result.recommendations = vec![rec_view];
            Ok(result)
        })
    }

    fn run_reject_recommendation(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        self.with_write(|tx| {
            Self::expire_due_recommendations_tx(tx, &context.scope, now)?;
            let mut record = self.load_recommendation_for_context_tx(tx, context, request)?;
            match record.state {
                ToolkitRecommendationState::Offered => {
                    record.state = ToolkitRecommendationState::Rejected;
                    record.updated_at = now;
                    record.seal();
                    Self::save_recommendation_tx(tx, &record)?;
                    for tool in &record.tools {
                        Self::bump_metric_tx(
                            tx,
                            &context.scope,
                            &tool.tool_id,
                            MetricCounter::Rejected,
                            1,
                            now,
                        )?;
                    }
                }
                ToolkitRecommendationState::Rejected => {}
                ToolkitRecommendationState::Selected => {
                    return Err(ToolkitError::new(
                        "toolkit_recommendation_decided",
                        "The recommendation was already selected.",
                    ));
                }
                ToolkitRecommendationState::Expired => {
                    return Err(ToolkitError::new(
                        "toolkit_recommendation_expired",
                        "The recommendation expired.",
                    ));
                }
                ToolkitRecommendationState::Invalidated => {
                    return Err(ToolkitError::new(
                        "toolkit_recommendation_stale",
                        "The recommendation is stale and was discarded.",
                    ));
                }
            }
            let activity = Self::resolve_activity(tx, context, request)?;
            let (state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, false)?;
            let rec_view = self.recommendation_view(&record, context.granted_permissions.as_ref());
            let (mut result, _) = self.result_with_view(
                ToolkitTaskOperation::RejectRecommendation,
                tx,
                &state,
                context,
                &pruned,
            )?;
            result.recommendation = Some(rec_view.clone());
            result.recommendations = vec![rec_view];
            Ok(result)
        })
    }

    fn run_switch_activity(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        let activity = request
            .activity_id
            .clone()
            .or_else(|| context.activity_id.clone())
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                ToolkitError::new(
                    "toolkit_invalid_arguments",
                    "switch_activity requires activity_id.",
                )
            })?;
        self.with_write(|tx| {
            Self::expire_due_recommendations_tx(tx, &context.scope, now)?;
            let (state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, true)?;
            Self::set_current_tx(tx, &context.scope, &activity, now)?;
            let (result, _) = self.result_with_view(
                ToolkitTaskOperation::SwitchActivity,
                tx,
                &state,
                context,
                &pruned,
            )?;
            Ok(result)
        })
    }

    fn run_save_preset(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        let name = request.preset_name.clone().ok_or_else(|| {
            ToolkitError::new(
                "toolkit_invalid_arguments",
                "save_preset requires preset_name.",
            )
        })?;
        validate_token("preset_name", &name)?;
        self.with_write(|tx| {
            let activity = Self::resolve_activity(tx, context, request)?;
            let (state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, true)?;
            let parsed = if request.tools.is_empty() {
                ResolvedRequest {
                    bindings: state
                        .explicit_bindings
                        .iter()
                        .chain(state.recommended_bindings.iter())
                        .cloned()
                        .collect(),
                    ..ResolvedRequest::default()
                }
            } else {
                self.resolve_explicit_tokens(context, &request.tools, false, now)
            };
            let mut bindings = parsed.bindings;
            bindings.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
            bindings.dedup_by(|later, first| later.tool_id == first.tool_id);
            let tools_json = serde_json::to_string(&bindings).map_err(|_| {
                ToolkitError::new("toolkit_storage_error", "Could not serialize preset.")
            })?;
            let digest = rc_core::transaction::hash_bytes(
                format!(
                    "{}|{}|{}|{}",
                    context.scope.profile_id, context.scope.principal_id, name, tools_json
                )
                .as_bytes(),
            );
            tx.execute(
                "INSERT INTO toolkit_presets(profile_id, principal_id, name, tools_json, created_at, updated_at, record_digest) VALUES (?1,?2,?3,?4,?5,?6,?7) \
                 ON CONFLICT(profile_id, principal_id, name) DO UPDATE SET tools_json = excluded.tools_json, updated_at = excluded.updated_at, record_digest = excluded.record_digest",
                params![
                    context.scope.profile_id,
                    context.scope.principal_id,
                    name,
                    tools_json,
                    now,
                    now,
                    digest
                ],
            )
            .map_err(map_sql_error)?;
            let presets = Self::presets_conn(tx, &context.scope)?;
            let (mut result, _) =
                self.result_with_view(ToolkitTaskOperation::SavePreset, tx, &state, context, &pruned)?;
            result.presets = presets;
            result.missing = parsed.missing;
            result.unauthorized = parsed.unauthorized;
            Ok(result)
        })
    }

    fn presets_conn(
        conn: &rusqlite::Connection,
        scope: &ToolkitScope,
    ) -> Result<Vec<ToolkitPresetView>, ToolkitError> {
        let mut statement = conn
            .prepare("SELECT name, tools_json, updated_at FROM toolkit_presets WHERE profile_id = ?1 AND principal_id = ?2 ORDER BY name ASC")
            .map_err(map_sql_error)?;
        let rows = statement
            .query_map(params![scope.profile_id, scope.principal_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(map_sql_error)?;
        let mut presets = Vec::new();
        for row in rows {
            let (name, tools_json, updated_at) = row.map_err(map_sql_error)?;
            let bindings: Vec<ToolkitBinding> =
                serde_json::from_str(&tools_json).map_err(|_| {
                    ToolkitError::new("toolkit_storage_corrupt", "Preset JSON is invalid.")
                })?;
            presets.push(ToolkitPresetView {
                name,
                tool_ids: bindings
                    .iter()
                    .map(|binding| binding.tool_id.clone())
                    .collect(),
                tools: bindings
                    .iter()
                    .map(|binding| ToolkitBindingView {
                        tool_id: binding.tool_id.clone(),
                        revision: binding.revision.clone(),
                    })
                    .collect(),
                updated_at,
            });
        }
        Ok(presets)
    }

    fn run_list_presets(
        &self,
        context: &ToolkitContext,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        self.with_read(|conn| {
            let mut result = ToolkitOperationResult::base(ToolkitTaskOperation::ListPresets);
            result.presets = Self::presets_conn(conn, &context.scope)?;
            Ok(result)
        })
    }

    fn run_apply_preset(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        let name = request.preset_name.clone().ok_or_else(|| {
            ToolkitError::new(
                "toolkit_invalid_arguments",
                "apply_preset requires preset_name.",
            )
        })?;
        self.with_write(|tx| {
            let tools_json: Option<String> = tx
                .query_row(
                    "SELECT tools_json FROM toolkit_presets WHERE profile_id = ?1 AND principal_id = ?2 AND name = ?3",
                    params![context.scope.profile_id, context.scope.principal_id, name],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_error)?;
            let Some(tools_json) = tools_json else {
                return Err(ToolkitError::new(
                    "toolkit_preset_not_found",
                    "The personal preset was not found.",
                ));
            };
            let bindings: Vec<ToolkitBinding> = serde_json::from_str(&tools_json).map_err(|_| {
                ToolkitError::new("toolkit_storage_corrupt", "Preset JSON is invalid.")
            })?;
            let activity = Self::resolve_activity(tx, context, request)?;
            let (mut state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, true)?;
            let mut added = Vec::new();
            let mut unchanged = Vec::new();
            let mut missing = Vec::new();
            let mut unauthorized = Vec::new();
            for binding in bindings {
                let Some(entry) = self.catalogue.entry_by_id(&binding.tool_id) else {
                    missing.push(ToolkitMissing {
                        token: binding.tool_id,
                        availability: ToolkitAvailability::Missing,
                        reason: "The preset tool is no longer in the catalogue.".to_string(),
                        family: None,
                        required_permissions: Vec::new(),
                    });
                    continue;
                };
                let (availability, reason) =
                    entry.availability_for(context.granted_permissions.as_ref());
                if entry.record.revision != binding.revision {
                    missing.push(ToolkitMissing {
                        token: entry.id(),
                        availability: ToolkitAvailability::Stale,
                        reason: "The preset tool definition changed; save the preset again to refresh it.".to_string(),
                        family: None,
                        required_permissions: entry.required_permission_codes(),
                    });
                    continue;
                }
                if availability != ToolkitAvailability::Available {
                    let row = ToolkitMissing {
                        token: entry.id(),
                        availability,
                        reason,
                        family: None,
                        required_permissions: entry.required_permission_codes(),
                    };
                    if availability == ToolkitAvailability::Unauthorized {
                        unauthorized.push(row);
                    } else {
                        missing.push(row);
                    }
                    continue;
                }
                if let Some(existing) = state
                    .explicit_bindings
                    .iter_mut()
                    .find(|row| row.tool_id == binding.tool_id)
                {
                    if existing.revision == binding.revision {
                        unchanged.push(binding.tool_id.clone());
                    } else {
                        existing.revision = binding.revision.clone();
                        added.push(binding.tool_id.clone());
                    }
                } else if state.explicit_bindings.iter().any(|row| row.tool_id == binding.tool_id) {
                    unchanged.push(binding.tool_id.clone());
                } else {
                    state.explicit_bindings.push(binding.clone());
                    added.push(binding.tool_id.clone());
                }
            }
            state.explicit_bindings.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
            if !added.is_empty() {
                state.record_revision = state.record_revision.saturating_add(1);
                state.updated_at = now;
                state.last_catalogue_revision = self.catalogue.revision().to_string();
                Self::save_state_tx(tx, &mut state)?;
            }
            let (mut result, _) =
                self.result_with_view(ToolkitTaskOperation::ApplyPreset, tx, &state, context, &pruned)?;
            result.added = added;
            result.unchanged = unchanged;
            result.missing = missing;
            result.unauthorized = unauthorized;
            Ok(result)
        })
    }

    fn run_delete_preset(
        &self,
        context: &ToolkitContext,
        request: &ToolkitTaskRequest,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        let name = request.preset_name.clone().ok_or_else(|| {
            ToolkitError::new(
                "toolkit_invalid_arguments",
                "delete_preset requires preset_name.",
            )
        })?;
        self.with_write(|tx| {
            let affected = tx
                .execute(
                    "DELETE FROM toolkit_presets WHERE profile_id = ?1 AND principal_id = ?2 AND name = ?3",
                    params![context.scope.profile_id, context.scope.principal_id, name],
                )
                .map_err(map_sql_error)?;
            if affected == 0 {
                return Err(ToolkitError::new(
                    "toolkit_preset_not_found",
                    "The personal preset was not found.",
                ));
            }
            let activity = Self::resolve_activity(tx, context, request)?;
            let (state, pruned, _) =
                self.prepare_state_tx(tx, context, request, &activity, now, false)?;
            let (mut result, _) =
                self.result_with_view(ToolkitTaskOperation::DeletePreset, tx, &state, context, &pruned)?;
            result.presets = Self::presets_conn(tx, &context.scope)?;
            Ok(result)
        })
    }

    fn run_metrics(
        &self,
        context: &ToolkitContext,
        now: i64,
    ) -> Result<ToolkitOperationResult, ToolkitError> {
        self.with_write(|tx| {
            Self::expire_due_recommendations_tx(tx, &context.scope, now)?;
            let mut result = ToolkitOperationResult::base(ToolkitTaskOperation::Metrics);
            result.metrics = Some(Self::metrics_conn(tx, &context.scope)?);
            Ok(result)
        })
    }

    // ------------------------------------------------------------------ request resolution

    fn resolve_request_tx(
        &self,
        _tx: &rusqlite::Transaction<'_>,
        context: &ToolkitContext,
        state: &ToolkitStateRecord,
        request: &ToolkitTaskRequest,
        request_text: &str,
        now: i64,
    ) -> Result<ResolvedRequest, ToolkitError> {
        let lower = request_text.to_ascii_lowercase();
        let read_only = is_read_only_text(&lower);
        let negative = negated_families(request_text);
        let explicit = if request.tools.is_empty() {
            ResolvedRequest::default()
        } else {
            self.resolve_explicit_tokens(context, &request.tools, read_only, now)
        };
        let mut resolved = explicit.clone();
        // Explicit exact tool mentions in natural-language text take precedence over family
        // expansion and keyword fallback. Negated mentions were already excluded by the helper.
        for entry in self.catalogue.exact_tool_mentions(request_text) {
            if read_only && entry.record.danger != Danger::ReadOnly {
                continue;
            }
            let (availability, reason) =
                entry.availability_for(context.granted_permissions.as_ref());
            match availability {
                ToolkitAvailability::Available => resolved.bindings.push(ToolkitBinding {
                    tool_id: entry.id(),
                    revision: entry.record.revision.clone(),
                    added_at: now,
                }),
                ToolkitAvailability::Unauthorized => {
                    resolved
                        .unauthorized
                        .push(missing_from_entry(entry, availability, reason));
                }
                _ => {
                    resolved
                        .missing
                        .push(missing_from_entry(entry, availability, reason));
                }
            }
        }
        let positive_families: Vec<String> = families_in_text(request_text)
            .into_iter()
            .filter(|family| !negative.contains(family))
            .collect();
        if !positive_families.is_empty() || negative.contains(FAMILY_NETWORK) {
            let mut auto =
                self.resolve_families(context, &positive_families, &negative, read_only, now);
            merge_resolved(&mut resolved, &mut auto);
        }
        if !request.tools.is_empty() {
            // Explicit selections have priority; request-text expansion still adds requested
            // families but never removes explicit choices.
        }
        if resolved.bindings.is_empty()
            && resolved.missing.is_empty()
            && resolved.unauthorized.is_empty()
            && let Some(query) = meaningful_keyword_query(request_text)
        {
            let page = self.catalogue.index().search(&CapabilityQuery {
                text: query.clone(),
                limit: 8,
                ..CapabilityQuery::new(&query)
            });
            if let Ok(page) = page {
                for candidate in page.matches {
                    let Some(entry) = self.catalogue.entry_by_id(&candidate.id) else {
                        continue;
                    };
                    if entry
                        .families
                        .iter()
                        .any(|family| negative.contains(family))
                    {
                        continue;
                    }
                    if read_only && entry.record.danger != Danger::ReadOnly {
                        continue;
                    }
                    let (availability, reason) =
                        entry.availability_for(context.granted_permissions.as_ref());
                    if availability == ToolkitAvailability::Available {
                        resolved.bindings.push(ToolkitBinding {
                            tool_id: entry.id(),
                            revision: entry.record.revision.clone(),
                            added_at: now,
                        });
                    } else if availability == ToolkitAvailability::Unauthorized {
                        resolved
                            .unauthorized
                            .push(missing_from_entry(entry, availability, reason));
                    } else {
                        resolved
                            .missing
                            .push(missing_from_entry(entry, availability, reason));
                    }
                }
            }
        }
        if resolved.bindings.is_empty()
            && resolved.missing.is_empty()
            && resolved.unauthorized.is_empty()
        {
            let _ = state;
            let options: Vec<String> = self
                .catalogue
                .inventory()
                .families
                .into_iter()
                .filter(|row| {
                    !negative.contains(&row.family)
                        && !matches!(
                            row.family.as_str(),
                            "filesystem" | "development" | "network"
                        )
                })
                .map(|row| row.family)
                .take(5)
                .collect();
            resolved.needs_clarification = true;
            resolved.clarification_options = if options.is_empty() {
                vec![
                    FAMILY_FILESYSTEM.to_string(),
                    FAMILY_GIT.to_string(),
                    FAMILY_RUST_DEVELOPMENT.to_string(),
                    FAMILY_DOCUMENT.to_string(),
                ]
            } else {
                options
            };
            resolved
                .missed_metrics
                .push("capability:clarification".to_string());
        }
        dedup_resolved(&mut resolved);
        Ok(resolved)
    }

    fn resolve_explicit_tokens(
        &self,
        context: &ToolkitContext,
        tokens: &[String],
        read_only: bool,
        now: i64,
    ) -> ResolvedRequest {
        let mut resolved = ResolvedRequest::default();
        for token in tokens {
            if let Some(family) = canonical_family(token) {
                let mut expanded =
                    self.resolve_families(context, &[family], &BTreeSet::new(), read_only, now);
                merge_resolved(&mut resolved, &mut expanded);
                continue;
            }
            match self.catalogue.resolve(token) {
                Ok(entry) => {
                    if read_only && entry.record.danger != Danger::ReadOnly {
                        resolved.missing.push(ToolkitMissing {
                            token: entry.id(),
                            availability: ToolkitAvailability::Unavailable,
                            reason: "excluded by the read-only restriction".to_string(),
                            family: None,
                            required_permissions: entry.required_permission_codes(),
                        });
                        continue;
                    }
                    let (availability, reason) =
                        entry.availability_for(context.granted_permissions.as_ref());
                    match availability {
                        ToolkitAvailability::Available => {
                            resolved.bindings.push(ToolkitBinding {
                                tool_id: entry.id(),
                                revision: entry.record.revision.clone(),
                                added_at: now,
                            });
                        }
                        ToolkitAvailability::Unauthorized => {
                            resolved.unauthorized.push(missing_from_entry(
                                entry,
                                availability,
                                reason,
                            ));
                            resolved
                                .missed_metrics
                                .push(format!("capability:{}", entry.id()));
                        }
                        _ => {
                            resolved
                                .missing
                                .push(missing_from_entry(entry, availability, reason));
                            resolved
                                .missed_metrics
                                .push(format!("capability:{}", entry.id()));
                        }
                    }
                }
                Err(error) => {
                    resolved.missing.push(ToolkitMissing {
                        token: token.clone(),
                        availability: ToolkitAvailability::Missing,
                        reason: error.message().to_string(),
                        family: None,
                        required_permissions: Vec::new(),
                    });
                    resolved
                        .missed_metrics
                        .push(format!("capability:{}", normalise_id(token)));
                }
            }
        }
        dedup_resolved(&mut resolved);
        resolved
    }

    fn resolve_families(
        &self,
        context: &ToolkitContext,
        families: &[String],
        negative: &BTreeSet<String>,
        read_only: bool,
        now: i64,
    ) -> ResolvedRequest {
        let mut resolved = ResolvedRequest::default();
        for family in families {
            if negative.contains(family) {
                continue;
            }
            let entries = self.catalogue.entries_in_family(family);
            if entries.is_empty() {
                resolved.missing.push(ToolkitMissing {
                    token: family.clone(),
                    availability: ToolkitAvailability::Missing,
                    reason: "No installed capability provides this family.".to_string(),
                    family: Some(family.clone()),
                    required_permissions: Vec::new(),
                });
                resolved.missed_metrics.push(format!("capability:{family}"));
                continue;
            }
            let mut available_for_family = 0usize;
            let mut unauthorized_for_family = 0usize;
            for entry in entries {
                if entry
                    .families
                    .iter()
                    .any(|held| held != family && negative.contains(held))
                {
                    continue;
                }
                if read_only && entry.record.danger != Danger::ReadOnly {
                    continue;
                }
                let (availability, reason) =
                    entry.availability_for(context.granted_permissions.as_ref());
                match availability {
                    ToolkitAvailability::Available => {
                        available_for_family += 1;
                        resolved.bindings.push(ToolkitBinding {
                            tool_id: entry.id(),
                            revision: entry.record.revision.clone(),
                            added_at: now,
                        });
                    }
                    ToolkitAvailability::Unauthorized => {
                        unauthorized_for_family += 1;
                        if unauthorized_for_family <= 8 {
                            resolved.unauthorized.push(missing_from_entry(
                                entry,
                                availability,
                                reason,
                            ));
                        }
                    }
                    _ => {
                        if resolved.missing.len() < 8 {
                            resolved
                                .missing
                                .push(missing_from_entry(entry, availability, reason));
                        }
                    }
                }
            }
            if available_for_family == 0 {
                let reason = if unauthorized_for_family > 0 {
                    format!(
                        "All {unauthorized_for_family} installed matching tool(s) require owner-granted permissions this actor does not hold."
                    )
                } else if read_only {
                    "No read-only tool is available for this family (mutating/destructive tools were excluded).".to_string()
                } else {
                    "Matching capabilities are installed but none is currently available."
                        .to_string()
                };
                if !resolved
                    .missing
                    .iter()
                    .any(|row| row.family.as_deref() == Some(family))
                {
                    resolved.missing.push(ToolkitMissing {
                        token: family.clone(),
                        availability: if unauthorized_for_family > 0 {
                            ToolkitAvailability::Unauthorized
                        } else {
                            ToolkitAvailability::Unavailable
                        },
                        reason,
                        family: Some(family.clone()),
                        required_permissions: Vec::new(),
                    });
                }
                resolved.missed_metrics.push(format!("capability:{family}"));
            } else if read_only {
                resolved.reason =
                    "prepared from available read-only catalogue entries only".to_string();
            }
        }
        dedup_resolved(&mut resolved);
        resolved
    }

    fn resolve_text_candidates(
        &self,
        context: &ToolkitContext,
        state: &ToolkitStateRecord,
        request_text: &str,
        batch: usize,
        now: i64,
    ) -> ResolvedCandidates {
        let lower = request_text.to_ascii_lowercase();
        let read_only = is_read_only_text(&lower);
        let negative = negated_families(request_text);
        let mut families: Vec<String> = families_in_text(request_text)
            .into_iter()
            .filter(|family| !negative.contains(family))
            .collect();
        let effective_for_mentions: BTreeSet<String> = state
            .explicit_bindings
            .iter()
            .chain(state.recommended_bindings.iter())
            .map(|binding| binding.tool_id.clone())
            .collect();
        let exact_bindings: Vec<ToolkitBinding> = self
            .catalogue
            .exact_tool_mentions(request_text)
            .into_iter()
            .filter(|entry| !effective_for_mentions.contains(&entry.id()))
            .filter(|entry| !(read_only && entry.record.danger != Danger::ReadOnly))
            .filter(|entry| {
                !entry
                    .families
                    .iter()
                    .any(|family| negative.contains(family))
            })
            .filter(|entry| {
                entry
                    .availability_for(context.granted_permissions.as_ref())
                    .0
                    == ToolkitAvailability::Available
            })
            .take(batch)
            .map(|entry| ToolkitBinding {
                tool_id: entry.id(),
                revision: entry.record.revision.clone(),
                added_at: now,
            })
            .collect();
        let keyword_page = if families.is_empty() {
            meaningful_keyword_query(request_text).and_then(|query| {
                self.catalogue
                    .index()
                    .search(&CapabilityQuery {
                        text: query.clone(),
                        limit: 20,
                        ..CapabilityQuery::new(&query)
                    })
                    .ok()
            })
        } else {
            None
        };
        if families.is_empty()
            && let Some(page) = keyword_page
        {
            let effective: BTreeSet<String> = state
                .explicit_bindings
                .iter()
                .chain(state.recommended_bindings.iter())
                .map(|binding| binding.tool_id.clone())
                .collect();
            let mut candidates = exact_bindings.clone();
            for candidate in page.matches {
                let Some(entry) = self.catalogue.entry_by_id(&candidate.id) else {
                    continue;
                };
                if effective.contains(&entry.id()) {
                    continue;
                }
                if read_only && entry.record.danger != Danger::ReadOnly {
                    continue;
                }
                if entry
                    .families
                    .iter()
                    .any(|family| negative.contains(family))
                {
                    continue;
                }
                if entry
                    .availability_for(context.granted_permissions.as_ref())
                    .0
                    == ToolkitAvailability::Available
                {
                    candidates.push(ToolkitBinding {
                        tool_id: entry.id(),
                        revision: entry.record.revision.clone(),
                        added_at: now,
                    });
                    if candidates.len() >= batch {
                        break;
                    }
                }
            }
            if candidates.is_empty() {
                return ResolvedCandidates {
                    needs_clarification: true,
                    clarification_options: {
                        let inventory = self.catalogue.inventory();
                        let options: Vec<String> = inventory
                            .families
                            .into_iter()
                            .filter(|row| !negative.contains(&row.family) && row.count > 0)
                            .map(|row| row.family)
                            .take(5)
                            .collect();
                        if options.is_empty() {
                            vec![
                                FAMILY_FILESYSTEM.to_string(),
                                FAMILY_GIT.to_string(),
                                FAMILY_RUST_DEVELOPMENT.to_string(),
                                FAMILY_DOCUMENT.to_string(),
                            ]
                        } else {
                            options
                        }
                    },
                    ..ResolvedCandidates::default()
                };
            }
            return ResolvedCandidates {
                    candidates,
                    reason: "ranked from deterministic catalogue keyword/category/name match; schema not injected".to_string(),
                    ..ResolvedCandidates::default()
                };
        }
        families.truncate(3);
        let effective: BTreeSet<String> = state
            .explicit_bindings
            .iter()
            .chain(state.recommended_bindings.iter())
            .map(|binding| binding.tool_id.clone())
            .collect();
        let mut candidates = exact_bindings.clone();
        let mut missing = Vec::new();
        let lower_text = request_text.to_ascii_lowercase();
        let mutation_allowed = intent_allows_mutation(&lower_text);
        // Build an eligible queue per requested family, then interleave families so a bounded
        // batch covers every requested capability family before adding extra members. A read-only
        // request never recommends a state-modifying operation.
        let mut family_queues: Vec<Vec<&ToolkitEntry>> = Vec::new();
        for family in &families {
            let mut entries = self.catalogue.entries_in_family(family);
            entries.sort_by(|left, right| {
                let score = |entry: &ToolkitEntry| {
                    let tool = entry.record.tool.to_ascii_lowercase();
                    let phrase = tool.replace('_', " ");
                    let exact = lower_text.contains(&tool) || lower_text.contains(&phrase);
                    let effect = u8::from(entry.record.danger != Danger::ReadOnly);
                    (u8::from(!exact), effect, entry.id())
                };
                score(left).cmp(&score(right))
            });
            if entries.is_empty() {
                missing.push(ToolkitMissing {
                    token: family.clone(),
                    availability: ToolkitAvailability::Missing,
                    reason: "No installed capability provides this family.".to_string(),
                    family: Some(family.clone()),
                    required_permissions: Vec::new(),
                });
                continue;
            }
            let mut queue = Vec::new();
            for entry in entries {
                if effective.contains(&entry.id())
                    || candidates
                        .iter()
                        .any(|binding| binding.tool_id == entry.id())
                    || queue
                        .iter()
                        .any(|held: &&ToolkitEntry| held.id() == entry.id())
                {
                    continue;
                }
                if entry
                    .families
                    .iter()
                    .any(|held| held != family && negative.contains(held))
                {
                    continue;
                }
                if (read_only || !mutation_allowed) && entry.record.danger != Danger::ReadOnly {
                    continue;
                }
                if entry
                    .availability_for(context.granted_permissions.as_ref())
                    .0
                    == ToolkitAvailability::Available
                {
                    queue.push(entry);
                }
            }
            if queue.is_empty() {
                missing.push(ToolkitMissing {
                    token: family.clone(),
                    availability: ToolkitAvailability::Unavailable,
                    reason: if entries_has_mutating_family(&self.catalogue, family) {
                        "Only mutating operations exist for this family; read-only intent excludes them."
                            .to_string()
                    } else {
                        "No available tool satisfies the current constraints.".to_string()
                    },
                    family: Some(family.clone()),
                    required_permissions: Vec::new(),
                });
            }
            family_queues.push(queue);
        }
        let mut cursor = 0usize;
        loop {
            let mut progressed = false;
            for queue in &family_queues {
                if candidates.len() >= batch {
                    break;
                }
                if let Some(entry) = queue.get(cursor) {
                    progressed = true;
                    if !candidates
                        .iter()
                        .any(|binding| binding.tool_id == entry.id())
                        && entry
                            .availability_for(context.granted_permissions.as_ref())
                            .0
                            == ToolkitAvailability::Available
                    {
                        candidates.push(ToolkitBinding {
                            tool_id: entry.id(),
                            revision: entry.record.revision.clone(),
                            added_at: now,
                        });
                    }
                }
            }
            if !progressed || candidates.len() >= batch {
                break;
            }
            cursor += 1;
        }
        let missed_metrics = if candidates.is_empty() && missing.is_empty() {
            families
                .iter()
                .map(|family| format!("capability:{family}"))
                .collect()
        } else {
            Vec::new()
        };
        ResolvedCandidates {
            candidates,
            missing,
            missed_metrics,
            needs_clarification: families.is_empty(),
            clarification_options: if families.is_empty() {
                self.catalogue
                    .inventory()
                    .families
                    .into_iter()
                    .filter(|row| !negative.contains(&row.family) && row.count > 0)
                    .map(|row| row.family)
                    .take(5)
                    .collect()
            } else {
                Vec::new()
            },
            unauthorized: Vec::new(),
            reason: if !exact_bindings.is_empty() {
                "exact tool mention takes precedence; deterministic family/keyword fallback fills remaining bounded candidates"
                    .to_string()
            } else if families.is_empty() {
                "no family matched; clarification requested without changing the toolkit"
                    .to_string()
            } else {
                format!(
                    "deterministic recommendation from requested families: {}",
                    families.join(", ")
                )
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum MetricCounter {
    Offered,
    Selected,
    ExplicitRequested,
    InvocationAttempted,
    InvocationAuthorized,
    Executed,
    Failed,
    Cancelled,
    Missed,
    Expired,
    Rejected,
}

/// Authoritative invocation-accounting stage. `Executed` and `Failed` require a broker receipt
/// id: toolkit selection or a UI click is never counted as an actual tool execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolkitInvocationStage {
    InvocationAttempted,
    InvocationAuthorized,
    Executed,
    Failed,
    Rejected,
    Cancelled,
}

#[derive(Clone, Debug, Default)]
struct ResolvedRequest {
    bindings: Vec<ToolkitBinding>,
    missing: Vec<ToolkitMissing>,
    unauthorized: Vec<ToolkitMissing>,
    missed_metrics: Vec<String>,
    needs_clarification: bool,
    clarification_options: Vec<String>,
    reason: String,
}

#[derive(Clone, Debug, Default)]
struct ResolvedCandidates {
    candidates: Vec<ToolkitBinding>,
    missing: Vec<ToolkitMissing>,
    unauthorized: Vec<ToolkitMissing>,
    missed_metrics: Vec<String>,
    needs_clarification: bool,
    clarification_options: Vec<String>,
    reason: String,
}

fn merge_resolved(target: &mut ResolvedRequest, source: &mut ResolvedRequest) {
    target.bindings.append(&mut source.bindings);
    target.missing.append(&mut source.missing);
    target.unauthorized.append(&mut source.unauthorized);
    target.missed_metrics.append(&mut source.missed_metrics);
    if source.needs_clarification && target.bindings.is_empty() {
        target.needs_clarification = true;
        target.clarification_options = source.clarification_options.clone();
    }
    if target.reason.is_empty() {
        target.reason = source.reason.clone();
    }
    dedup_resolved(target);
}

fn dedup_resolved(resolved: &mut ResolvedRequest) {
    resolved
        .bindings
        .sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    resolved
        .bindings
        .dedup_by(|later, first| later.tool_id == first.tool_id);
    resolved
        .missing
        .sort_by(|left, right| left.token.cmp(&right.token));
    resolved.missing.dedup_by(|later, first| {
        later.token == first.token && later.availability == first.availability
    });
    resolved
        .unauthorized
        .sort_by(|left, right| left.token.cmp(&right.token));
    resolved.unauthorized.dedup_by(|later, first| {
        later.token == first.token && later.availability == first.availability
    });
    resolved.missed_metrics.sort();
    resolved.missed_metrics.dedup();
    resolved.clarification_options.sort();
    resolved.clarification_options.dedup();
}

fn missing_from_entry(
    entry: &ToolkitEntry,
    availability: ToolkitAvailability,
    reason: String,
) -> ToolkitMissing {
    ToolkitMissing {
        token: entry.id(),
        availability,
        reason,
        family: entry.families.first().cloned(),
        required_permissions: entry.required_permission_codes(),
    }
}

fn meaningful_keyword_query(text: &str) -> Option<String> {
    const STOP: &[&str] = &[
        "please",
        "prepare",
        "tool",
        "tools",
        "need",
        "needed",
        "needs",
        "this",
        "that",
        "with",
        "for",
        "from",
        "have",
        "give",
        "show",
        "what",
        "available",
        "current",
        "help",
        "some",
        "just",
        "want",
        "would",
        "like",
        "can",
        "you",
        "the",
        "and",
        "but",
        "use",
        "using",
        "about",
        "only",
        "discussing",
        "which",
        "into",
        "also",
        "make",
        "ready",
        "right",
        "now",
        "set",
        "setup",
        "some",
        "something",
        "anything",
        "them",
        "work",
        "works",
        "working",
        "job",
        "jobs",
        "task",
        "tasks",
        "thing",
        "things",
        "stuff",
    ];
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(|word| word.to_ascii_lowercase())
        .filter(|word| word.len() >= 4 && !STOP.contains(&word.as_str()))
        .collect();
    if words.is_empty() {
        None
    } else {
        Some(words.join(" "))
    }
}

fn is_read_only_text(lower: &str) -> bool {
    lower.contains("read-only")
        || lower.contains("read only")
        || lower.contains("readonly")
        || lower.contains("only read")
}

fn is_no_action_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("only discussing")
        || lower.contains("just discussing")
        || lower.contains("do not prepare anything")
        || lower.contains("don't prepare anything")
        || lower.contains("do not prepare")
        || lower.contains("don't prepare")
        || lower.contains("no tools needed")
        || lower.contains("nothing needed")
}

/// Deterministic negation detection. A negative clause can name families ("do not give me
/// network tools") or a tool keyword; families in negative clauses are excluded from automatic
/// recommendations while explicit positives keep priority.
pub fn negated_families(text: &str) -> BTreeSet<String> {
    let lower = text.to_ascii_lowercase();
    let mut negated = BTreeSet::new();
    for clause in lower.split(['.', ';', ',', '!', '?', '\n']) {
        let clause = clause.trim();
        if clause.is_empty() || is_read_only_text(clause) {
            continue;
        }
        let negative_phrases = [
            "do not give me",
            "don't give me",
            "do not include",
            "don't include",
            "do not add",
            "don't add",
            "do not prepare",
            "don't prepare",
            "without ",
            "but not ",
            "not ",
            "no ",
            "avoid ",
            "except ",
            "exclude ",
        ];
        for phrase in negative_phrases {
            if let Some(position) = clause.find(phrase) {
                let tail = &clause[position + phrase.len()..];
                if tail.trim().is_empty() {
                    continue;
                }
                for family in families_in_text(tail) {
                    negated.insert(family);
                }
                // Direct keyword negation (for example "no network tools" when the noun is not
                // one of the canonical family aliases).
                for family in [
                    FAMILY_NETWORK,
                    FAMILY_FILESYSTEM,
                    FAMILY_GIT,
                    FAMILY_RUST_DEVELOPMENT,
                    FAMILY_DOCUMENT,
                    FAMILY_TRANSLATION,
                    FAMILY_MAILBOX,
                    FAMILY_ORDERS,
                    FAMILY_COLLABORATION,
                    FAMILY_DEVELOPMENT,
                ] {
                    let canonical = family.replace('_', " ");
                    if tail.contains(family) || tail.contains(&canonical) {
                        negated.insert(family.to_string());
                    }
                }
            }
        }
    }
    negated
}

impl ToolkitCatalogue {
    /// Measured JSON bytes a full catalogue (with every schema) would cost as a provider prompt.
    pub fn record_context_bytes(&self) -> u64 {
        let material: Vec<serde_json::Value> = self
            .entries
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "id": entry.id(),
                    "summary": entry.record.summary,
                    "schema": entry.record.schema,
                })
            })
            .collect();
        let text = serde_json::to_string(&material).unwrap_or_default();
        crate::context_budget::estimate_text_tokens(&text)
    }
}
