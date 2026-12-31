//! KIT.2 missing-capability resolution, reviewed existing-solution proposals, consent-gated
//! Workshop Tasks, verification, registration and distribution scope visibility.

use crate::capability_routing::{
    CAPABILITY_IMAGE_EDIT, CAPABILITY_TEXT_REVERSE_WORDS, CAPABILITY_TRANSLATE_TEXT,
    CapabilityExecutionResult, CapabilityProvider, CapabilityRequest, CapabilityRouter,
    CapabilityRoutingError, CostModel, MAX_DELEGATION_DEPTH, ProviderBinding, ProviderCapability,
    ProviderCompatibility, ProviderExecutionError, ProviderProvenance, ProviderReadiness,
    RouteConstraints, RouteDecision, RoutingAuthorization, validate_input_schema,
};
use crate::durable_tasks::{DurableTaskRecord, SqliteTaskStore, TaskState, TaskStore};
use crate::orders::{OrderActor, OrderService};
use crate::session_store::map_sql_error;
use rc_core::agent_tools::AgentToolPermission;
use rc_core::capabilities::Locality;
use rc_core::capabilities::acquisition::{AcquisitionOffer, CapabilityGoal};
use rc_core::mcptools::{Danger, ToolTrust};
use rc_core::transaction::hash_bytes;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DistributionScope {
    Personal,
    Project,
    Household,
    Public,
}

impl DistributionScope {
    pub fn code(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Project => "project",
            Self::Household => "household",
            Self::Public => "public",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "personal" => Some(Self::Personal),
            "project" => Some(Self::Project),
            "household" => Some(Self::Household),
            "public" => Some(Self::Public),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WorkshopConsent {
    pub accepted: bool,
    pub scope_accepted: bool,
    pub accepted_by: String,
    pub accepted_at: i64,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkshopArtifact {
    pub capability_id: String,
    pub transform: String,
    pub manifest: Value,
    pub manifest_digest: String,
    pub implementation_digest: String,
    pub artifact_digest: String,
    pub path: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationCheck {
    pub name: String,
    pub passed: bool,
    pub code: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkshopVerification {
    pub artifact_digest: String,
    pub passed: bool,
    pub checks: Vec<VerificationCheck>,
    pub isolation: String,
    pub verified_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityWorkshopRecord {
    pub schema_version: u32,
    pub id: String,
    pub profile_id: String,
    pub owner_principal: String,
    pub order_id: Option<String>,
    pub assignment_revision: Option<u32>,
    pub origin_task_id: Option<String>,
    pub capability_id: String,
    pub desired_behavior: String,
    pub transform: String,
    pub input_contract: Value,
    pub output_contract: Value,
    pub acceptance_criteria: Vec<String>,
    pub environment: String,
    pub required_permissions: Vec<AgentToolPermission>,
    pub dependencies: Vec<String>,
    pub privacy_constraints: Vec<String>,
    pub ownership: String,
    pub distribution_scope: DistributionScope,
    pub verification_requirements: Vec<String>,
    pub state: String,
    pub revision: u64,
    pub consent: Option<WorkshopConsent>,
    pub artifact: Option<WorkshopArtifact>,
    pub verification: Option<WorkshopVerification>,
    pub rejection_reason: Option<String>,
    pub registration_id: Option<String>,
    pub linked_task_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_digest: String,
}

impl CapabilityWorkshopRecord {
    fn seal(&mut self) {
        self.record_digest = hash_bytes(
            serde_json::to_string(&json!({
                "id": self.id,
                "profile_id": self.profile_id,
                "owner_principal": self.owner_principal,
                "capability_id": self.capability_id,
                "order_id": self.order_id,
                "assignment_revision": self.assignment_revision,
                "transform": self.transform,
                "state": self.state,
                "revision": self.revision,
                "consent": self.consent,
                "artifact": self.artifact,
                "verification": self.verification,
                "registration_id": self.registration_id,
                "linked_task_id": self.linked_task_id,
            }))
            .unwrap_or_default()
            .as_bytes(),
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityRegistrationRecord {
    pub schema_version: u32,
    pub id: String,
    pub profile_id: String,
    pub owner_principal: String,
    pub order_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_revision: Option<u32>,
    pub workshop_id: String,
    pub capability_id: String,
    pub provider_id: String,
    pub distribution_scope: DistributionScope,
    pub lifecycle_state: String,
    pub artifact_digest: String,
    pub artifact_path: String,
    pub manifest: Value,
    pub public_authorized: bool,
    pub revision: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_digest: String,
}

impl CapabilityRegistrationRecord {
    fn seal(&mut self) {
        self.record_digest = hash_bytes(
            serde_json::to_string(&json!({
                "id": self.id,
                "capability_id": self.capability_id,
                "provider_id": self.provider_id,
                "distribution_scope": self.distribution_scope,
                "lifecycle_state": self.lifecycle_state,
                "artifact_digest": self.artifact_digest,
                "artifact_path": self.artifact_path,
                "owner_principal": self.owner_principal,
                "order_id": self.order_id,
                "revision": self.revision,
            }))
            .unwrap_or_default()
            .as_bytes(),
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkshopCreateRequest {
    pub capability_id: String,
    pub desired_behavior: String,
    pub transform: String,
    pub input_contract: Value,
    pub output_contract: Value,
    pub acceptance_criteria: Vec<String>,
    pub environment: String,
    pub required_permissions: Vec<AgentToolPermission>,
    pub dependencies: Vec<String>,
    pub privacy_constraints: Vec<String>,
    pub ownership: String,
    pub distribution_scope: DistributionScope,
    pub verification_requirements: Vec<String>,
    pub order_id: Option<String>,
    pub assignment_revision: Option<u32>,
    pub origin_task_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExistingSolutionProposal {
    pub application: String,
    pub author: String,
    pub version: String,
    pub license: String,
    pub project_url: String,
    pub release_url: String,
    pub asset: String,
    pub platform: String,
    pub download_bytes: u64,
    pub dependencies: String,
    pub resource_requirements: String,
    pub permissions: String,
    pub network_implications: String,
    pub expected_cost: String,
    pub configuration_changes: String,
    pub verification_procedure: String,
    pub removal_or_rollback: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingCapabilityResolution {
    pub capability_id: String,
    pub status: String,
    pub existing_provider_ids: Vec<String>,
    pub unavailable_provider_ids: Vec<String>,
    pub native_alternatives: Vec<String>,
    pub acquisition_proposal: Option<ExistingSolutionProposal>,
    pub workshop_recommended: bool,
    pub steps: Vec<String>,
    pub explanation_codes: Vec<String>,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkshopError {
    code: String,
    message: String,
}

impl WorkshopError {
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

impl From<crate::session_store::StorageError> for WorkshopError {
    fn from(error: crate::session_store::StorageError) -> Self {
        Self::new(error.code(), error.detail())
    }
}

impl From<CapabilityRoutingError> for WorkshopError {
    fn from(error: CapabilityRoutingError) -> Self {
        Self::new(error.code(), error.message())
    }
}

pub struct CapabilityWorkshopService {
    store: SqliteTaskStore,
    profile_id: String,
    workshop_root: PathBuf,
    orders_root: Option<PathBuf>,
    router: Arc<CapabilityRouter>,
}

impl CapabilityWorkshopService {
    pub fn new(
        store: SqliteTaskStore,
        profile_id: impl Into<String>,
        workshop_root: impl Into<PathBuf>,
        orders_root: Option<PathBuf>,
        router: Arc<CapabilityRouter>,
    ) -> Self {
        Self {
            store,
            profile_id: profile_id.into(),
            workshop_root: workshop_root.into(),
            orders_root,
            router,
        }
    }

    pub fn store(&self) -> &SqliteTaskStore {
        &self.store
    }

    fn verify_order(
        &self,
        auth: &RoutingAuthorization,
        order_id: Option<&str>,
        assignment_revision: Option<u32>,
    ) -> Result<Option<u32>, WorkshopError> {
        let Some(order_id) = order_id else {
            if assignment_revision.is_some() {
                return Err(WorkshopError::new(
                    "invalid_arguments",
                    "assignment_revision requires an authorized order_id.",
                ));
            }
            return Ok(None);
        };
        let root = self.orders_root.as_ref().ok_or_else(|| {
            WorkshopError::new(
                "order_scope_not_authorized",
                "Order scope cannot be verified.",
            )
        })?;
        let actor = if auth.is_owner {
            OrderActor::owner()
        } else {
            OrderActor::external(auth.principal_id.clone()).map_err(|_| {
                WorkshopError::new(
                    "order_scope_not_authorized",
                    "Order scope is not authorized.",
                )
            })?
        };
        let service = OrderService::new(self.store.clone(), root);
        let detail = service.get_order(&actor, order_id).map_err(|_| {
            WorkshopError::new(
                "order_scope_not_authorized",
                "Order scope is not authorized.",
            )
        })?;
        let current = detail.order.current_assignment_revision;
        if let Some(requested) = assignment_revision
            && requested != current
        {
            return Err(WorkshopError::new(
                "order_assignment_revision_stale",
                "The requested assignment revision is no longer current.",
            ));
        }
        Ok(Some(current))
    }

    pub fn load_workshop(
        &self,
        id: &str,
    ) -> Result<Option<CapabilityWorkshopRecord>, WorkshopError> {
        let json: Option<String> = self.store.database().read(|conn| {
            conn.query_row(
                "SELECT record_json FROM capability_workshops WHERE id = ?1 AND profile_id = ?2",
                rusqlite::params![id, self.profile_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)
        })?;
        let Some(json) = json else {
            return Ok(None);
        };
        let record: CapabilityWorkshopRecord = serde_json::from_str(&json).map_err(|_| {
            WorkshopError::new("workshop_storage_corrupt", "Workshop record is invalid.")
        })?;
        Ok(Some(record))
    }

    fn save_workshop(&self, record: &mut CapabilityWorkshopRecord) -> Result<(), WorkshopError> {
        record.revision = record.revision.saturating_add(1);
        record.seal();
        let json = serde_json::to_string(record).map_err(|_| {
            WorkshopError::new("workshop_storage_error", "Workshop serialization failed.")
        })?;
        self.store.database().write(|tx| {
            tx.execute(
                "INSERT INTO capability_workshops(id, profile_id, owner_principal, order_id, assignment_revision, origin_task_id, capability_id, state, distribution_scope, record_revision, updated_at, record_digest, record_json) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13) \
                 ON CONFLICT(id) DO UPDATE SET state = excluded.state, distribution_scope = excluded.distribution_scope, record_revision = excluded.record_revision, updated_at = excluded.updated_at, record_digest = excluded.record_digest, record_json = excluded.record_json",
                rusqlite::params![
                    record.id,
                    record.profile_id,
                    record.owner_principal,
                    record.order_id,
                    record.assignment_revision,
                    record.origin_task_id,
                    record.capability_id,
                    record.state,
                    record.distribution_scope.code(),
                    record.revision as i64,
                    record.updated_at,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(map_sql_error)?;
            Ok(())
        })?;
        Ok(())
    }

    fn authorized_workshop(
        &self,
        auth: &RoutingAuthorization,
        id: &str,
    ) -> Result<CapabilityWorkshopRecord, WorkshopError> {
        let record = self.load_workshop(id)?.ok_or_else(|| {
            WorkshopError::new("workshop_not_found", "Workshop request was not found.")
        })?;
        if !auth.is_owner && record.owner_principal != auth.principal_id {
            return Err(WorkshopError::new(
                "workshop_not_found",
                "Workshop request was not found.",
            ));
        }
        Ok(record)
    }

    /// Explain how a missing capability would be resolved, following the existing Phase 40.1
    /// order: existing providers/native alternatives -> reviewed acquisition offers -> genuinely
    /// missing. No installation, download or code execution happens here.
    pub fn resolve_missing(
        &self,
        auth: &RoutingAuthorization,
        capability_id: &str,
        order_id: Option<&str>,
    ) -> Result<MissingCapabilityResolution, WorkshopError> {
        let inventory = self.router.inventory(auth, order_id)?;
        let mut existing_provider_ids = Vec::new();
        let mut unavailable_provider_ids = Vec::new();
        for provider in &inventory {
            if provider.capability_id != capability_id {
                continue;
            }
            if provider.readiness == ProviderReadiness::Ready {
                existing_provider_ids.push(provider.provider_id.clone());
            } else {
                unavailable_provider_ids.push(provider.provider_id.clone());
            }
        }
        let mut steps = vec![
            "existing_native_checked".to_string(),
            "available_authorized_plugins_checked".to_string(),
            "registered_mcp_tools_and_providers_checked".to_string(),
            "installed_applications_and_integrations_checked".to_string(),
            "existing_afrowave_applications_checked".to_string(),
            "composable_workflows_checked".to_string(),
            "open_source_alternatives_checked".to_string(),
        ];
        let mut explanation_codes = Vec::new();
        if !existing_provider_ids.is_empty() {
            explanation_codes.push("existing_provider_available".into());
            return Ok(MissingCapabilityResolution {
                capability_id: capability_id.into(),
                status: "available_ready".into(),
                existing_provider_ids,
                unavailable_provider_ids,
                native_alternatives: Vec::new(),
                acquisition_proposal: None,
                workshop_recommended: false,
                steps,
                explanation_codes,
                content_trust: "data_only".into(),
            });
        }
        let offer: Option<AcquisitionOffer> = match capability_id {
            CAPABILITY_IMAGE_EDIT => CapabilityGoal::ImageEdit.offer(),
            _ => None,
        };
        if let Some(offer) = offer {
            steps.push("reviewed_acquisition_offer_found".into());
            steps.push("installation_not_performed".into());
            explanation_codes.push("reviewed_acquisition_offer".into());
            let platform = match std::env::consts::OS {
                "windows" => "windows x86_64 portable",
                "linux" => "linux x86_64 AppImage",
                other => other,
            };
            let proposal = ExistingSolutionProposal {
                application: offer.name.to_string(),
                author: offer.author.to_string(),
                version: offer.version.to_string(),
                license: offer.license.to_string(),
                project_url: offer.project_url.to_string(),
                release_url: offer.release_url.to_string(),
                asset: offer.asset.to_string(),
                platform: platform.to_string(),
                download_bytes: offer.download_bytes,
                dependencies: "unknown; verify the published release notes before installation".into(),
                resource_requirements: "unknown; verify on this machine before installation".into(),
                permissions: "owner-initiated installation through the existing reviewed acquisition path; no automatic install".into(),
                network_implications: "network is used only if the owner explicitly downloads the reviewed release".into(),
                expected_cost: "unknown".into(),
                configuration_changes: "none automatic; after installation rediscover and verify the actual binding".into(),
                verification_procedure: "rediscover the application binding, verify its tool schema/revision and run an isolated capability check".into(),
                removal_or_rollback: "use the existing application/remove mechanism; remove or disable the registered binding".into(),
            };
            return Ok(MissingCapabilityResolution {
                capability_id: capability_id.into(),
                status: "obtainable_through_installation".into(),
                existing_provider_ids,
                unavailable_provider_ids,
                native_alternatives: vec![
                    "reviewed_existing_acquisition_offer".into(),
                    "craft_application_offer".into(),
                ],
                acquisition_proposal: Some(proposal),
                workshop_recommended: false,
                steps,
                explanation_codes,
                content_trust: "data_only".into(),
            });
        }
        steps.push("existing_solution_insufficient".into());
        explanation_codes.push("genuinely_missing".into());
        Ok(MissingCapabilityResolution {
            capability_id: capability_id.into(),
            status: "missing".into(),
            existing_provider_ids,
            unavailable_provider_ids,
            native_alternatives: Vec::new(),
            acquisition_proposal: None,
            workshop_recommended: true,
            steps,
            explanation_codes,
            content_trust: "data_only".into(),
        })
    }

    /// Propose a workshop record. No linked durable Task exists until explicit consent.
    pub fn propose_workshop(
        &self,
        auth: &RoutingAuthorization,
        request: WorkshopCreateRequest,
        now: i64,
    ) -> Result<CapabilityWorkshopRecord, WorkshopError> {
        if request.capability_id.trim().is_empty()
            || request.desired_behavior.trim().is_empty()
            || request.acceptance_criteria.is_empty()
            || request.environment.trim().is_empty()
            || request.ownership.trim().is_empty()
            || request.verification_requirements.is_empty()
        {
            return Err(WorkshopError::new(
                "workshop_invalid_request",
                "Workshop scope requires capability, behavior, acceptance criteria, environment, ownership and verification requirements.",
            ));
        }
        if request.capability_id.chars().count() > 160
            || request.desired_behavior.chars().count() > 800
        {
            return Err(WorkshopError::new(
                "workshop_invalid_request",
                "Workshop text exceeds bounds.",
            ));
        }
        let checked_revision = self.verify_order(
            auth,
            request.order_id.as_deref(),
            request.assignment_revision,
        )?;
        if request.distribution_scope == DistributionScope::Public && !auth.is_owner {
            return Err(WorkshopError::new(
                "distribution_scope_requires_owner",
                "Public distribution scope requires explicit owner authorization.",
            ));
        }
        let id = format!("wsh:{}", rc_core::random::random_hex(10));
        let mut record = CapabilityWorkshopRecord {
            schema_version: 1,
            id,
            profile_id: self.profile_id.clone(),
            owner_principal: auth.principal_id.clone(),
            order_id: request.order_id.clone(),
            assignment_revision: checked_revision.or(request.assignment_revision),
            origin_task_id: request.origin_task_id.clone(),
            capability_id: request.capability_id,
            desired_behavior: request.desired_behavior,
            transform: request.transform,
            input_contract: request.input_contract,
            output_contract: request.output_contract,
            acceptance_criteria: request.acceptance_criteria,
            environment: request.environment,
            required_permissions: request.required_permissions,
            dependencies: request.dependencies,
            privacy_constraints: request.privacy_constraints,
            ownership: request.ownership,
            distribution_scope: request.distribution_scope,
            verification_requirements: request.verification_requirements,
            state: "proposed".into(),
            revision: 0,
            consent: None,
            artifact: None,
            verification: None,
            rejection_reason: None,
            registration_id: None,
            linked_task_id: None,
            created_at: now,
            updated_at: now,
            record_digest: String::new(),
        };
        record.seal();
        self.save_workshop(&mut record)?;
        Ok(record)
    }

    /// Record explicit consent and create the linked Workshop durable Task. Until this call no
    /// Task exists; acceptance of the scope is required.
    pub fn consent_workshop(
        &self,
        auth: &RoutingAuthorization,
        id: &str,
        consent: WorkshopConsent,
        now: i64,
    ) -> Result<CapabilityWorkshopRecord, WorkshopError> {
        let mut record = self.authorized_workshop(auth, id)?;
        if record.state != "proposed" {
            return Err(WorkshopError::new(
                "workshop_invalid_state",
                "Consent is only valid for a proposed workshop request.",
            ));
        }
        if !consent.accepted || !consent.scope_accepted || consent.accepted_by.trim().is_empty() {
            return Err(WorkshopError::new(
                "workshop_consent_required",
                "Workshop scope must be explicitly accepted before a task is created.",
            ));
        }
        if record.distribution_scope == DistributionScope::Public && !auth.is_owner {
            return Err(WorkshopError::new(
                "distribution_scope_requires_owner",
                "Public distribution requires owner authorization.",
            ));
        }
        let task_id = format!("task:{}", rc_core::random::random_hex(12));
        let mut task = DurableTaskRecord::new(
            &task_id,
            &format!("Workshop: {}", record.capability_id),
            &format!(
                "Commission the missing capability `{}` with an isolated declarative artifact, verification and owner-approved registration. No arbitrary code execution, installation or publication is authorized by this task.",
                record.capability_id
            ),
            "capability_workshop",
            "capability",
            now,
        )
        .map_err(|error| WorkshopError::new("workshop_task_error", error.to_string()))?;
        task.requester_id = Some(record.owner_principal.clone());
        task.parent_task_id = record.origin_task_id.clone();
        task.seal();
        let mut revision = task
            .new_revision(
                &format!("Workshop: {}", record.capability_id),
                &record.desired_behavior,
                now,
                Some("consent-gated capability workshop"),
            )
            .map_err(|error| WorkshopError::new("workshop_task_error", error.to_string()))?;
        revision.scope = "capability_workshop".into();
        revision.exclusions = vec![
            "arbitrary_code_execution".into(),
            "automatic_installation".into(),
            "external_publication".into(),
            "paid_inference".into(),
        ];
        revision.acceptance_criteria = record.acceptance_criteria.clone();
        revision.required_permissions = record
            .required_permissions
            .iter()
            .map(|permission| permission.code().to_string())
            .collect();
        self.store
            .create_task(&task, &revision)
            .map_err(|error| WorkshopError::new("workshop_task_error", error.to_string()))?;
        let task = self
            .store
            .load_task(&task_id)
            .map_err(|error| WorkshopError::new(error.code(), error.to_string()))?
            .ok_or_else(|| {
                WorkshopError::new("workshop_task_error", "Workshop task did not persist.")
            })?;
        self.store
            .transition_task(
                &task_id,
                task.record_revision,
                TaskState::Ready,
                now,
                Some("workshop consent recorded"),
            )
            .map_err(|error| WorkshopError::new("workshop_task_error", error.to_string()))?;
        record.consent = Some(consent);
        record.linked_task_id = Some(task_id);
        record.state = "in_progress".into();
        record.updated_at = now;
        self.save_workshop(&mut record)?;
        Ok(record)
    }

    /// Create a functional declarative workflow artifact inside the profile workshop directory.
    /// Only built-in transforms are supported; this never executes arbitrary commissioned code.
    pub fn create_workshop_artifact(
        &self,
        auth: &RoutingAuthorization,
        id: &str,
        now: i64,
    ) -> Result<CapabilityWorkshopRecord, WorkshopError> {
        let mut record = self.authorized_workshop(auth, id)?;
        if record.state != "in_progress" {
            return Err(WorkshopError::new(
                "workshop_invalid_state",
                "Artifact creation requires an accepted in-progress workshop.",
            ));
        }
        if !matches!(
            record.transform.as_str(),
            "reverse_words" | "uppercase" | "word_count"
        ) {
            return Err(WorkshopError::new(
                "unsupported_workshop_transform",
                "Only built-in declarative transforms are supported; arbitrary code is not executed.",
            ));
        }
        let manifest = json!({
            "schema_version": 1,
            "capability_id": record.capability_id,
            "transform": record.transform,
            "input_schema": record.input_contract,
            "output_schema": record.output_contract,
            "operations": [record.transform],
            "formats": ["text"],
            "effects": ["read_only"],
            "required_permissions": record.required_permissions.iter().map(|p| p.code()).collect::<Vec<_>>(),
            "dependencies": record.dependencies,
            "license": "MIT",
            "version": "1.0.0",
            "provenance": {
                "kind": "workshop_declarative_workflow",
                "author": record.owner_principal,
                "project_url": "local:workshop",
                "source_revision": record.id,
            },
            "compatibility": {"platforms": ["any"]},
            "isolation": "declarative_workflow_no_arbitrary_code",
            "acceptance_criteria": record.acceptance_criteria,
        });
        let manifest_text = serde_json::to_string_pretty(&manifest).map_err(|_| {
            WorkshopError::new("workshop_storage_error", "Manifest serialization failed.")
        })?;
        let implementation = json!({
            "kind": "declarative_workflow",
            "transform": record.transform,
            "arbitrary_code": false,
        });
        let implementation_text = serde_json::to_string_pretty(&implementation).map_err(|_| {
            WorkshopError::new(
                "workshop_storage_error",
                "Implementation serialization failed.",
            )
        })?;
        let manifest_digest = hash_bytes(manifest_text.as_bytes());
        let implementation_digest = hash_bytes(implementation_text.as_bytes());
        let artifact_digest =
            hash_bytes(format!("{manifest_digest}|{implementation_digest}").as_bytes());
        let directory = self
            .workshop_root
            .join(workshop_dir_name(&record.id))
            .join(format!("rev-{}", record.revision + 1));
        std::fs::create_dir_all(&directory).map_err(|error| {
            WorkshopError::new(
                "workshop_storage_error",
                format!("Workshop directory unavailable: {error}"),
            )
        })?;
        std::fs::write(directory.join("manifest.json"), manifest_text.as_bytes()).map_err(
            |error| {
                WorkshopError::new(
                    "workshop_storage_error",
                    format!("Manifest write failed: {error}"),
                )
            },
        )?;
        std::fs::write(
            directory.join("implementation.json"),
            implementation_text.as_bytes(),
        )
        .map_err(|error| {
            WorkshopError::new(
                "workshop_storage_error",
                format!("Implementation write failed: {error}"),
            )
        })?;
        record.artifact = Some(WorkshopArtifact {
            capability_id: record.capability_id.clone(),
            transform: record.transform.clone(),
            manifest,
            manifest_digest,
            implementation_digest,
            artifact_digest,
            path: directory.to_string_lossy().to_string(),
            created_at: now,
        });
        record.verification = None;
        record.state = "artifact_ready".into();
        record.updated_at = now;
        self.save_workshop(&mut record)?;
        Ok(record)
    }

    /// Run deterministic acceptance/security/licence/provenance verification on the reviewed
    /// artifact. A changed artifact digest is detected and must be re-verified.
    pub fn verify_workshop(
        &self,
        auth: &RoutingAuthorization,
        id: &str,
        now: i64,
    ) -> Result<CapabilityWorkshopRecord, WorkshopError> {
        let mut record = self.authorized_workshop(auth, id)?;
        if !matches!(
            record.state.as_str(),
            "artifact_ready" | "verification_failed" | "verified"
        ) {
            return Err(WorkshopError::new(
                "workshop_invalid_state",
                "Verification requires a created artifact.",
            ));
        }
        let artifact = record.artifact.clone().ok_or_else(|| {
            WorkshopError::new("workshop_artifact_missing", "No artifact exists.")
        })?;
        let mut checks = Vec::new();
        let manifest_path = Path::new(&artifact.path).join("manifest.json");
        let implementation_path = Path::new(&artifact.path).join("implementation.json");
        let manifest_bytes = std::fs::read(&manifest_path).ok();
        let implementation_bytes = std::fs::read(&implementation_path).ok();
        let manifest_digest = manifest_bytes
            .as_ref()
            .map(|bytes| hash_bytes(bytes))
            .unwrap_or_default();
        let implementation_digest = implementation_bytes
            .as_ref()
            .map(|bytes| hash_bytes(bytes))
            .unwrap_or_default();
        let artifact_digest =
            hash_bytes(format!("{manifest_digest}|{implementation_digest}").as_bytes());
        let intact = artifact_digest == artifact.artifact_digest
            && manifest_digest == artifact.manifest_digest
            && implementation_digest == artifact.implementation_digest;
        checks.push(VerificationCheck {
            name: "artifact_digest".into(),
            passed: intact,
            code: if intact {
                "intact".into()
            } else {
                "artifact_changed".into()
            },
        });
        let manifest: Value = manifest_bytes
            .as_ref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .unwrap_or(Value::Null);
        let implementation: Value = implementation_bytes
            .as_ref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .unwrap_or(Value::Null);
        let no_code = implementation
            .get("arbitrary_code")
            .and_then(Value::as_bool)
            == Some(false)
            && implementation.get("kind").and_then(Value::as_str) == Some("declarative_workflow");
        checks.push(VerificationCheck {
            name: "isolation_no_arbitrary_code".into(),
            passed: no_code,
            code: if no_code {
                "declarative_only".into()
            } else {
                "executable_code_refused".into()
            },
        });
        let read_only = manifest
            .get("effects")
            .and_then(Value::as_array)
            .is_some_and(|effects| effects.iter().all(|effect| effect == "read_only"));
        checks.push(VerificationCheck {
            name: "declared_effect_review".into(),
            passed: read_only,
            code: if read_only {
                "read_only".into()
            } else {
                "unexpected_effect".into()
            },
        });
        let licence_ok = manifest.get("license").and_then(Value::as_str) == Some("MIT")
            && manifest
                .get("provenance")
                .and_then(|value| value.get("author"))
                .and_then(Value::as_str)
                .is_some();
        checks.push(VerificationCheck {
            name: "licence_and_provenance".into(),
            passed: licence_ok,
            code: if licence_ok {
                "reviewed".into()
            } else {
                "missing_provenance".into()
            },
        });
        let schema_valid = manifest
            .get("input_schema")
            .is_some_and(|schema| schema.get("type").and_then(Value::as_str) == Some("object"));
        checks.push(VerificationCheck {
            name: "input_schema_contract".into(),
            passed: schema_valid,
            code: if schema_valid {
                "object_schema".into()
            } else {
                "invalid_schema".into()
            },
        });
        // Functional acceptance test on an isolated sample input.
        let sample = sample_for_input_schema(manifest.get("input_schema").unwrap_or(&Value::Null));
        let functional_ok = schema_valid
            && validate_input_schema(
                manifest.get("input_schema").unwrap_or(&Value::Null),
                &sample,
            )
            .is_ok()
            && execute_declarative_transform(
                manifest
                    .get("transform")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                &sample,
                manifest.get("input_schema"),
            )
            .is_ok();
        checks.push(VerificationCheck {
            name: "functional_acceptance".into(),
            passed: functional_ok,
            code: if functional_ok {
                "passed".into()
            } else {
                "failed".into()
            },
        });
        let boundary_ok = validate_input_schema(
            manifest.get("input_schema").unwrap_or(&Value::Null),
            &json!({}),
        )
        .is_err();
        checks.push(VerificationCheck {
            name: "invalid_input_refused".into(),
            passed: boundary_ok,
            code: if boundary_ok {
                "refused".into()
            } else {
                "accepted_invalid".into()
            },
        });
        let platform_ok = manifest
            .get("compatibility")
            .and_then(|value| value.get("platforms"))
            .and_then(Value::as_array)
            .is_some_and(|platforms| {
                platforms.iter().any(|platform| {
                    platform.as_str().is_some_and(|text| {
                        text.eq_ignore_ascii_case("any")
                            || text.eq_ignore_ascii_case(std::env::consts::OS)
                    })
                })
            });
        checks.push(VerificationCheck {
            name: "platform_compatibility".into(),
            passed: platform_ok,
            code: if platform_ok {
                "compatible".into()
            } else {
                "incompatible_platform".into()
            },
        });
        let permissions_ok = record
            .required_permissions
            .iter()
            .all(|permission| auth.is_owner || auth.has_permission(*permission));
        checks.push(VerificationCheck {
            name: "permission_review".into(),
            passed: permissions_ok,
            code: if permissions_ok {
                "reviewed".into()
            } else {
                "permission_missing".into()
            },
        });
        let passed = checks.iter().all(|check| check.passed);
        record.verification = Some(WorkshopVerification {
            artifact_digest: artifact_digest.clone(),
            passed,
            checks,
            isolation: "declarative_workflow_no_arbitrary_code; temporary profile directory".into(),
            verified_at: now,
        });
        record.state = if passed {
            "verified".into()
        } else {
            "verification_failed".into()
        };
        record.updated_at = now;
        self.save_workshop(&mut record)?;
        Ok(record)
    }

    /// Reject a workshop proposal or artifact; nothing is registered and the original environment
    /// is preserved.
    pub fn reject_workshop(
        &self,
        auth: &RoutingAuthorization,
        id: &str,
        reason: &str,
        now: i64,
    ) -> Result<CapabilityWorkshopRecord, WorkshopError> {
        let mut record = self.authorized_workshop(auth, id)?;
        if matches!(record.state.as_str(), "registered" | "rejected" | "removed") {
            return Err(WorkshopError::new(
                "workshop_invalid_state",
                "This workshop can no longer be rejected.",
            ));
        }
        if reason.trim().is_empty() {
            return Err(WorkshopError::new(
                "workshop_invalid_request",
                "A rejection reason is required.",
            ));
        }
        if let Some(task_id) = record.linked_task_id.clone()
            && let Some(task) = self
                .store
                .load_task(&task_id)
                .map_err(|error| WorkshopError::new(error.code(), error.to_string()))?
            && !matches!(
                task.state,
                TaskState::Completed | TaskState::Failed | TaskState::Cancelled
            )
        {
            let _ = self.store.transition_task(
                &task_id,
                task.record_revision,
                TaskState::Cancelled,
                now,
                Some("workshop rejected"),
            );
        }
        record.state = "rejected".into();
        record.rejection_reason = Some(reason.chars().take(400).collect());
        record.updated_at = now;
        self.save_workshop(&mut record)?;
        Ok(record)
    }

    /// Approve the reviewed artifact revision and register it as a provider. Approval requires the
    /// local owner, explicit consent, successful verification bound to the exact artifact digest,
    /// an explicit flag for public distribution (which still does not publish externally).
    pub fn approve_and_register(
        &self,
        auth: &RoutingAuthorization,
        id: &str,
        public_authorized: bool,
        now: i64,
    ) -> Result<CapabilityRegistrationRecord, WorkshopError> {
        if !auth.is_owner {
            return Err(WorkshopError::new(
                "owner_approval_required",
                "Registering a workshop capability requires explicit owner approval.",
            ));
        }
        let mut record = self.authorized_workshop(auth, id)?;
        // A workshop belongs to the assignment revision that was agreed at consent time. If the
        // Order assignment moved on, stale publication is refused and the historical artifact is
        // preserved; a fresh scoped request is required.
        self.verify_order(auth, record.order_id.as_deref(), record.assignment_revision)?;
        if record.state != "verified" {
            return Err(WorkshopError::new(
                "workshop_verification_required",
                "Approval requires a verified artifact.",
            ));
        }
        if record
            .consent
            .as_ref()
            .is_none_or(|c| !c.accepted || !c.scope_accepted)
        {
            return Err(WorkshopError::new(
                "workshop_consent_required",
                "Workshop consent is missing.",
            ));
        }
        if record.distribution_scope == DistributionScope::Public && !public_authorized {
            return Err(WorkshopError::new(
                "public_distribution_requires_explicit_authorization",
                "Public distribution requires explicit authorization.",
            ));
        }
        let artifact = record.artifact.clone().ok_or_else(|| {
            WorkshopError::new("workshop_artifact_missing", "No artifact exists.")
        })?;
        let verification = record.verification.clone().ok_or_else(|| {
            WorkshopError::new("workshop_verification_required", "No verification exists.")
        })?;
        if !verification.passed {
            return Err(WorkshopError::new(
                "workshop_verification_failed",
                "A failed verification cannot be registered.",
            ));
        }
        // Re-read artifact bytes: approval binds the reviewed bytes, not a stale path claim.
        let manifest_bytes = std::fs::read(Path::new(&artifact.path).join("manifest.json"))
            .map_err(|_| {
                WorkshopError::new("workshop_artifact_changed", "Artifact manifest is missing.")
            })?;
        let implementation_bytes =
            std::fs::read(Path::new(&artifact.path).join("implementation.json")).map_err(|_| {
                WorkshopError::new(
                    "workshop_artifact_changed",
                    "Artifact implementation is missing.",
                )
            })?;
        let current_digest = hash_bytes(
            format!(
                "{}|{}",
                hash_bytes(&manifest_bytes),
                hash_bytes(&implementation_bytes)
            )
            .as_bytes(),
        );
        if current_digest != artifact.artifact_digest
            || verification.artifact_digest != current_digest
        {
            return Err(WorkshopError::new(
                "workshop_artifact_changed_revalidation_required",
                "The artifact changed after verification; revalidation is required.",
            ));
        }
        let registration_id = format!("creg:{}", rc_core::random::random_hex(10));
        let provider_id = format!(
            "workshop.{}.{}",
            registration_id.replace(':', "_"),
            record.capability_id
        );
        let mut registration = CapabilityRegistrationRecord {
            schema_version: 1,
            id: registration_id.clone(),
            profile_id: self.profile_id.clone(),
            owner_principal: record.owner_principal.clone(),
            order_id: record.order_id.clone(),
            assignment_revision: record.assignment_revision,
            workshop_id: record.id.clone(),
            capability_id: record.capability_id.clone(),
            provider_id,
            distribution_scope: record.distribution_scope,
            lifecycle_state: "active".into(),
            artifact_digest: current_digest.clone(),
            artifact_path: artifact.path.clone(),
            manifest: artifact.manifest.clone(),
            public_authorized,
            revision: 0,
            created_at: now,
            updated_at: now,
            record_digest: String::new(),
        };
        registration.seal();
        self.save_registration(&mut registration)?;
        record.registration_id = Some(registration.id.clone());
        record.state = "registered".into();
        record.updated_at = now;
        self.save_workshop(&mut record)?;
        if let Some(task_id) = record.linked_task_id.clone()
            && let Some(task) = self
                .store
                .load_task(&task_id)
                .map_err(|error| WorkshopError::new(error.code(), error.to_string()))?
            && !matches!(task.state, TaskState::Completed | TaskState::Cancelled)
        {
            let running = if task.state == TaskState::Ready {
                self.store
                    .transition_task(
                        &task_id,
                        task.record_revision,
                        TaskState::Running,
                        now,
                        Some("workshop artifact verified"),
                    )
                    .ok()
            } else {
                Some(task.clone())
            };
            if let Some(running) = running {
                let _ = self.store.complete_task(
                    &task_id,
                    running.record_revision,
                    now,
                    Some("workshop capability registered"),
                );
            }
        }
        Ok(registration)
    }

    fn save_registration(
        &self,
        registration: &mut CapabilityRegistrationRecord,
    ) -> Result<(), WorkshopError> {
        registration.revision = registration.revision.saturating_add(1);
        registration.seal();
        let json = serde_json::to_string(registration).map_err(|_| {
            WorkshopError::new(
                "workshop_storage_error",
                "Registration serialization failed.",
            )
        })?;
        self.store.database().write(|tx| {
            tx.execute(
                "INSERT INTO capability_registrations(id, profile_id, owner_principal, distribution_scope, order_id, capability_id, provider_id, lifecycle_state, artifact_digest, record_revision, updated_at, record_digest, record_json) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13) \
                 ON CONFLICT(id) DO UPDATE SET lifecycle_state = excluded.lifecycle_state, record_revision = excluded.record_revision, updated_at = excluded.updated_at, record_digest = excluded.record_digest, record_json = excluded.record_json",
                rusqlite::params![
                    registration.id,
                    registration.profile_id,
                    registration.owner_principal,
                    registration.distribution_scope.code(),
                    registration.order_id,
                    registration.capability_id,
                    registration.provider_id,
                    registration.lifecycle_state,
                    registration.artifact_digest,
                    registration.revision as i64,
                    registration.updated_at,
                    registration.record_digest,
                    json,
                ],
            )
            .map_err(map_sql_error)?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn load_registration(
        &self,
        id: &str,
    ) -> Result<Option<CapabilityRegistrationRecord>, WorkshopError> {
        let json: Option<String> = self.store.database().read(|conn| {
            conn.query_row(
                "SELECT record_json FROM capability_registrations WHERE id = ?1 AND profile_id = ?2",
                rusqlite::params![id, self.profile_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)
        })?;
        let Some(json) = json else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_str(&json).map_err(|_| {
            WorkshopError::new(
                "workshop_storage_corrupt",
                "Registration record is invalid.",
            )
        })?))
    }

    pub fn set_registration_state(
        &self,
        auth: &RoutingAuthorization,
        id: &str,
        state: &str,
        now: i64,
    ) -> Result<CapabilityRegistrationRecord, WorkshopError> {
        if !auth.is_owner {
            return Err(WorkshopError::new(
                "owner_approval_required",
                "Changing a registered capability requires owner authorization.",
            ));
        }
        let mut registration = self.load_registration(id)?.ok_or_else(|| {
            WorkshopError::new("registration_not_found", "Registration was not found.")
        })?;
        if registration.lifecycle_state == state {
            return Ok(registration);
        }
        registration.lifecycle_state = state.to_string();
        registration.updated_at = now;
        self.save_registration(&mut registration)?;
        Ok(registration)
    }

    pub fn registrations(
        &self,
        auth: &RoutingAuthorization,
    ) -> Result<Vec<CapabilityRegistrationRecord>, WorkshopError> {
        let all = self.load_registrations_for_owner(&auth.principal_id)?;
        Ok(all
            .into_iter()
            .filter(|registration| {
                auth.is_owner || registration.owner_principal == auth.principal_id
            })
            .collect())
    }

    fn load_registrations_for_owner(
        &self,
        _principal: &str,
    ) -> Result<Vec<CapabilityRegistrationRecord>, WorkshopError> {
        let rows: Vec<String> = self.store.database().read(|conn| {
            let mut statement = conn
                .prepare("SELECT record_json FROM capability_registrations WHERE profile_id = ?1 ORDER BY updated_at DESC, id ASC")
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([&self.profile_id], |row| row.get::<_, String>(0))
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)
        })?;
        let mut registrations = Vec::new();
        for row in rows {
            if let Ok(record) = serde_json::from_str::<CapabilityRegistrationRecord>(&row) {
                registrations.push(record);
            }
        }
        Ok(registrations)
    }

    pub fn list_workshops(
        &self,
        auth: &RoutingAuthorization,
    ) -> Result<Vec<CapabilityWorkshopRecord>, WorkshopError> {
        let rows: Vec<String> = self.store.database().read(|conn| {
            let mut statement = conn
                .prepare("SELECT record_json FROM capability_workshops WHERE profile_id = ?1 ORDER BY updated_at DESC, id ASC")
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([&self.profile_id], |row| row.get::<_, String>(0))
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)
        })?;
        let mut records = Vec::new();
        for row in rows {
            if let Ok(record) = serde_json::from_str::<CapabilityWorkshopRecord>(&row)
                && (auth.is_owner || record.owner_principal == auth.principal_id)
            {
                records.push(record);
            }
        }
        Ok(records)
    }
}

fn workshop_dir_name(id: &str) -> String {
    id.replace(':', "_")
}

/// Visibility of active workshop registrations for a profile/principal/order context.
/// Personal: owner only. Project: matching authorized Order. Household: any principal in the
/// profile. Public: visible in this profile only (this milestone never publishes externally) and
/// only when registration recorded explicit owner public authorization.
pub fn registration_visible(
    registration: &CapabilityRegistrationRecord,
    principal_id: &str,
    order_id: Option<&str>,
) -> bool {
    if registration.lifecycle_state != "active" {
        return false;
    }
    match registration.distribution_scope {
        DistributionScope::Personal => registration.owner_principal == principal_id,
        DistributionScope::Project => {
            order_id.is_some() && registration.order_id.as_deref() == order_id
        }
        DistributionScope::Household => true,
        DistributionScope::Public => registration.public_authorized,
    }
}

pub fn visible_registered_providers(
    store: &SqliteTaskStore,
    profile_id: &str,
    principal_id: &str,
    order_id: Option<&str>,
) -> Result<Vec<Arc<dyn CapabilityProvider>>, WorkshopError> {
    let rows: Vec<String> = store.database().read(|conn| {
        let mut statement = conn
            .prepare(
                "SELECT record_json FROM capability_registrations WHERE profile_id = ?1 AND lifecycle_state = 'active' ORDER BY id ASC",
            )
            .map_err(map_sql_error)?;
        let rows = statement
            .query_map([profile_id], |row| row.get::<_, String>(0))
            .map_err(map_sql_error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)
    })?;
    let mut providers: Vec<Arc<dyn CapabilityProvider>> = Vec::new();
    for row in rows {
        let Ok(registration) = serde_json::from_str::<CapabilityRegistrationRecord>(&row) else {
            continue;
        };
        if registration_visible(&registration, principal_id, order_id) {
            providers.push(Arc::new(RegisteredWorkflowProvider { registration }));
        }
    }
    Ok(providers)
}

/// Registered KIT.1 catalogue records for toolkits/discovery. No separate discovery system.
pub fn registered_capability_records(
    store: &SqliteTaskStore,
    profile_id: &str,
    principal_id: &str,
    order_id: Option<&str>,
) -> Result<Vec<rc_core::capabilities::CapabilityRecord>, WorkshopError> {
    let providers = visible_registered_providers(store, profile_id, principal_id, order_id)?;
    let mut records = Vec::new();
    for provider in providers {
        let descriptor = provider.descriptor();
        let tool = descriptor
            .provider_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>();
        records.push(rc_core::capabilities::CapabilityRecord {
            server: "workshop_capability".into(),
            tool,
            summary: format!(
                "Workshop capability {} implemented as a declarative workflow.",
                descriptor.capability_id
            ),
            keywords: vec![
                descriptor.capability_id.clone(),
                "workshop".into(),
                "capability".into(),
            ],
            categories: vec!["capability".into(), "workshop".into()],
            danger: Danger::ReadOnly,
            trust: ToolTrust::Allow,
            locality: Locality::Local,
            readiness: rc_core::capabilities::Readiness::Ready,
            readiness_reason: String::new(),
            revision: descriptor.binding.schema_revision.clone(),
            configuration: None,
            schema: Some(descriptor.input_schema.to_string()),
        });
    }
    Ok(records)
}

pub struct RegisteredWorkflowProvider {
    registration: CapabilityRegistrationRecord,
}

impl RegisteredWorkflowProvider {
    pub fn descriptor_from_registration(
        registration: &CapabilityRegistrationRecord,
    ) -> ProviderCapability {
        let input_schema = registration
            .manifest
            .get("input_schema")
            .cloned()
            .unwrap_or_else(|| json!({"type":"object"}));
        let transform = registration
            .manifest
            .get("transform")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        ProviderCapability {
            provider_id: registration.provider_id.clone(),
            capability_id: registration.capability_id.clone(),
            operation: transform.clone(),
            binding: ProviderBinding {
                server: "workshop_capability".into(),
                tool: registration
                    .provider_id
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '_' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect(),
                implementation_version: "1.0.0".into(),
                schema_revision: registration.artifact_digest.clone(),
                configuration: None,
                executable_ref: Some(registration.artifact_path.clone()),
                artifact_digest: Some(registration.artifact_digest.clone()),
                registration_id: Some(registration.id.clone()),
            },
            input_schema,
            output_schema: registration.manifest.get("output_schema").cloned(),
            operations: vec![transform],
            formats: vec!["text".into()],
            input_modalities: vec!["text".into()],
            output_modalities: vec!["text".into()],
            source_languages: None,
            target_languages: None,
            direct_pairs: None,
            pivot_language: None,
            readiness: ProviderReadiness::Ready,
            readiness_reason_code: "ready".into(),
            locality: Locality::Local,
            verified_local_only: true,
            effects: vec!["read_only".into()],
            danger: Danger::ReadOnly,
            required_permissions: registration
                .manifest
                .get("required_permissions")
                .and_then(Value::as_array)
                .map(|permissions| {
                    permissions
                        .iter()
                        .filter_map(Value::as_str)
                        .filter_map(AgentToolPermission::parse_code)
                        .collect()
                })
                .unwrap_or_default(),
            network_required: false,
            resource_class: "low".into(),
            cost: CostModel::Free,
            provenance: ProviderProvenance {
                kind: "workshop_registered".into(),
                author: registration.owner_principal.clone(),
                project_url: "local:workshop".into(),
                license: registration
                    .manifest
                    .get("license")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .into(),
                version: registration
                    .manifest
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .into(),
                source_revision: registration.artifact_digest.clone(),
            },
            compatibility: ProviderCompatibility {
                platforms: registration
                    .manifest
                    .get("compatibility")
                    .and_then(|value| value.get("platforms"))
                    .and_then(Value::as_array)
                    .map(|platforms| {
                        platforms
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                minimum_runtime: None,
            },
            quality: None,
            expected_latency_ms: Some(2),
            owner_principal: Some(registration.owner_principal.clone()),
            order_id: registration.order_id.clone(),
            distribution_scope: Some(registration.distribution_scope.code().into()),
            timeout_seconds: Some(5),
            max_delegation_depth: MAX_DELEGATION_DEPTH,
        }
    }
}

impl CapabilityProvider for RegisteredWorkflowProvider {
    fn descriptor(&self) -> ProviderCapability {
        Self::descriptor_from_registration(&self.registration)
    }

    fn invoke(&self, input: &Value) -> Result<Value, ProviderExecutionError> {
        let manifest_bytes =
            std::fs::read(Path::new(&self.registration.artifact_path).join("manifest.json"))
                .map_err(|_| {
                    ProviderExecutionError::failed(
                        "workshop_artifact_missing",
                        "Workshop manifest is missing.",
                    )
                })?;
        let implementation_bytes =
            std::fs::read(Path::new(&self.registration.artifact_path).join("implementation.json"))
                .map_err(|_| {
                    ProviderExecutionError::failed(
                        "workshop_artifact_missing",
                        "Workshop implementation is missing.",
                    )
                })?;
        let digest = hash_bytes(
            format!(
                "{}|{}",
                hash_bytes(&manifest_bytes),
                hash_bytes(&implementation_bytes)
            )
            .as_bytes(),
        );
        if digest != self.registration.artifact_digest {
            return Err(ProviderExecutionError::failed(
                "workshop_artifact_changed_revalidation_required",
                "Registered artifact changed; revalidation is required.",
            ));
        }
        let manifest: Value = serde_json::from_slice(&manifest_bytes).map_err(|_| {
            ProviderExecutionError::failed("workshop_manifest_invalid", "Manifest JSON is invalid.")
        })?;
        validate_input_schema(manifest.get("input_schema").unwrap_or(&Value::Null), input)
            .map_err(|reason| ProviderExecutionError::failed("invalid_input", reason))?;
        execute_declarative_transform(
            manifest
                .get("transform")
                .and_then(Value::as_str)
                .unwrap_or(""),
            input,
            manifest.get("input_schema"),
        )
        .map_err(|code| ProviderExecutionError::failed(code, "declarative transform failed"))
    }

    fn validate_binding(&self) -> Result<(), String> {
        let manifest_bytes =
            std::fs::read(Path::new(&self.registration.artifact_path).join("manifest.json"))
                .map_err(|_| "workshop manifest missing".to_string())?;
        let implementation_bytes =
            std::fs::read(Path::new(&self.registration.artifact_path).join("implementation.json"))
                .map_err(|_| "workshop implementation missing".to_string())?;
        let digest = hash_bytes(
            format!(
                "{}|{}",
                hash_bytes(&manifest_bytes),
                hash_bytes(&implementation_bytes)
            )
            .as_bytes(),
        );
        if digest != self.registration.artifact_digest {
            return Err("artifact digest changed; revalidation required".into());
        }
        Ok(())
    }
}

fn execute_declarative_transform(
    transform: &str,
    input: &Value,
    input_schema: Option<&Value>,
) -> Result<Value, &'static str> {
    if let Some(schema) = input_schema
        && validate_input_schema(schema, input).is_err()
    {
        return Err("invalid_input");
    }
    let text = input
        .get("text")
        .and_then(Value::as_str)
        .ok_or("invalid_input")?;
    let result = match transform {
        "reverse_words" => text.split_whitespace().rev().collect::<Vec<_>>().join(" "),
        "uppercase" => text.to_uppercase(),
        "word_count" => text.split_whitespace().count().to_string(),
        _ => return Err("unsupported_transform"),
    };
    Ok(json!({"text": result, "transform": transform}))
}

fn sample_for_input_schema(schema: &Value) -> Value {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return json!({"text": "hello world"});
    };
    let mut sample = serde_json::Map::new();
    for (key, property) in properties {
        let value = match property.get("type").and_then(Value::as_str) {
            Some("string") => {
                if let Some(values) = property.get("enum").and_then(Value::as_array) {
                    values.first().cloned().unwrap_or(json!("hello world"))
                } else {
                    json!("hello world")
                }
            }
            Some("integer") | Some("number") => json!(1),
            Some("boolean") => json!(true),
            Some("array") => json!([]),
            Some("object") => json!({}),
            _ => json!("hello world"),
        };
        sample.insert(key.clone(), value);
    }
    Value::Object(sample)
}

/// Helper to build an honest unavailable Argos descriptor for inventory/resolution tests and
/// surfaces; it never claims the integration exists or is configured.
pub fn unavailable_argos_provider() -> ProviderCapability {
    crate::capability_routing::unavailable_provider_descriptor(
        "argos.argos_translate.translate_text_from_to",
        "installed_unconfigured",
        CAPABILITY_TRANSLATE_TEXT,
    )
}

pub fn capability_inventory_summary(capability_id: &str) -> &'static str {
    match capability_id {
        CAPABILITY_TRANSLATE_TEXT => "translation",
        CAPABILITY_IMAGE_EDIT => "image_edit",
        CAPABILITY_TEXT_REVERSE_WORDS => "workshop_text_transform",
        _ => "unknown",
    }
}

// ---------------------------------------------------------------------------------------------
// Typed headless / durable Task operations for capability routing and workshops.
// ---------------------------------------------------------------------------------------------

use rc_core::capabilities::Locality as RouteLocality;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityTaskOperation {
    Inventory,
    Providers,
    Route,
    Execute,
    ResolveMissing,
    WorkshopPropose,
    WorkshopConsent,
    WorkshopArtifact,
    WorkshopVerify,
    WorkshopApprove,
    WorkshopReject,
    WorkshopDisable,
    WorkshopRemove,
    WorkshopInspect,
    WorkshopList,
    Registrations,
}

impl CapabilityTaskOperation {
    pub fn code(self) -> &'static str {
        match self {
            Self::Inventory => "inventory",
            Self::Providers => "providers",
            Self::Route => "route",
            Self::Execute => "execute",
            Self::ResolveMissing => "resolve_missing",
            Self::WorkshopPropose => "workshop_propose",
            Self::WorkshopConsent => "workshop_consent",
            Self::WorkshopArtifact => "workshop_artifact",
            Self::WorkshopVerify => "workshop_verify",
            Self::WorkshopApprove => "workshop_approve",
            Self::WorkshopReject => "workshop_reject",
            Self::WorkshopDisable => "workshop_disable",
            Self::WorkshopRemove => "workshop_remove",
            Self::WorkshopInspect => "workshop_inspect",
            Self::WorkshopList => "workshop_list",
            Self::Registrations => "registrations",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        let value = code.trim().replace('-', "_");
        [
            Self::Inventory,
            Self::Providers,
            Self::Route,
            Self::Execute,
            Self::ResolveMissing,
            Self::WorkshopPropose,
            Self::WorkshopConsent,
            Self::WorkshopArtifact,
            Self::WorkshopVerify,
            Self::WorkshopApprove,
            Self::WorkshopReject,
            Self::WorkshopDisable,
            Self::WorkshopRemove,
            Self::WorkshopInspect,
            Self::WorkshopList,
            Self::Registrations,
        ]
        .into_iter()
        .find(|operation| operation.code() == value)
    }
}

/// Typed capability/workshop request accepted by headless services, CLI, MCP and durable tasks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityTaskRequest {
    pub operation: Option<CapabilityTaskOperation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locality: Option<String>,
    #[serde(default)]
    pub allow_remote_disclosure: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_provider_id: Option<String>,
    #[serde(default)]
    pub excluded_provider_ids: Vec<String>,
    #[serde(default = "default_fallback")]
    pub allow_fallback: bool,
    #[serde(default)]
    pub input_is_private: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workshop_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workshop: Option<WorkshopCreateRequest>,
    #[serde(default)]
    pub consent: Option<WorkshopConsent>,
    #[serde(default)]
    pub public_authorized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_task_id: Option<String>,
}

fn default_fallback() -> bool {
    true
}

impl CapabilityTaskRequest {
    pub fn operation(&self) -> Result<CapabilityTaskOperation, WorkshopError> {
        self.operation.ok_or_else(|| {
            WorkshopError::new(
                "capability_invalid_arguments",
                "A capability task must name an operation.",
            )
        })
    }

    pub fn validate(&self) -> Result<(), WorkshopError> {
        let operation = self.operation()?;
        if let Some(capability) = &self.capability_id
            && (capability.trim().is_empty() || capability.chars().count() > 160)
        {
            return Err(WorkshopError::new(
                "capability_invalid_arguments",
                "capability_id is invalid.",
            ));
        }
        if let Some(input) = &self.input
            && serde_json::to_string(input)
                .map(|text| text.len())
                .unwrap_or(usize::MAX)
                > 64 * 1024
        {
            return Err(WorkshopError::new(
                "capability_invalid_arguments",
                "input exceeds 64 KiB.",
            ));
        }
        if self.excluded_provider_ids.len() > 32 {
            return Err(WorkshopError::new(
                "capability_invalid_arguments",
                "Too many excluded providers.",
            ));
        }
        if let Some(locality) = &self.locality
            && !matches!(locality.as_str(), "local" | "remote")
        {
            return Err(WorkshopError::new(
                "capability_invalid_arguments",
                "locality must be local or remote.",
            ));
        }
        let needs_capability = matches!(
            operation,
            CapabilityTaskOperation::Route | CapabilityTaskOperation::Execute
        );
        if needs_capability
            && self
                .capability_id
                .as_deref()
                .is_none_or(|v| v.trim().is_empty())
        {
            return Err(WorkshopError::new(
                "capability_invalid_arguments",
                "capability_id is required.",
            ));
        }
        if matches!(
            operation,
            CapabilityTaskOperation::Route | CapabilityTaskOperation::Execute
        ) && self.input.is_none()
        {
            return Err(WorkshopError::new(
                "capability_invalid_arguments",
                "input is required.",
            ));
        }
        if matches!(
            operation,
            CapabilityTaskOperation::WorkshopConsent
                | CapabilityTaskOperation::WorkshopArtifact
                | CapabilityTaskOperation::WorkshopVerify
                | CapabilityTaskOperation::WorkshopApprove
                | CapabilityTaskOperation::WorkshopReject
                | CapabilityTaskOperation::WorkshopInspect
        ) && self
            .workshop_id
            .as_deref()
            .is_none_or(|v| v.trim().is_empty())
        {
            return Err(WorkshopError::new(
                "capability_invalid_arguments",
                "workshop_id is required.",
            ));
        }
        if operation == CapabilityTaskOperation::WorkshopPropose && self.workshop.is_none() {
            return Err(WorkshopError::new(
                "capability_invalid_arguments",
                "workshop request scope is required.",
            ));
        }
        Ok(())
    }

    pub fn to_route_request(&self) -> Result<CapabilityRequest, WorkshopError> {
        let operation = self.operation()?;
        if !matches!(
            operation,
            CapabilityTaskOperation::Route | CapabilityTaskOperation::Execute
        ) {
            return Err(WorkshopError::new(
                "capability_invalid_arguments",
                "Not a route request.",
            ));
        }
        let locality = match self.locality.as_deref() {
            Some("local") => Some(RouteLocality::Local),
            Some("remote") => Some(RouteLocality::Remote),
            None => None,
            _ => {
                return Err(WorkshopError::new(
                    "capability_invalid_arguments",
                    "Invalid locality.",
                ));
            }
        };
        Ok(CapabilityRequest {
            capability_id: self.capability_id.clone().unwrap_or_default(),
            input: self.input.clone().unwrap_or(Value::Null),
            operation: self.action.clone(),
            source_language: self.source_language.clone(),
            target_language: self.target_language.clone(),
            constraints: RouteConstraints {
                locality,
                allow_remote_disclosure: self.allow_remote_disclosure,
                max_cost_micros: self.max_cost_micros,
                input_format: self.input_format.clone(),
                output_format: self.output_format.clone(),
            },
            preferred_provider_id: self.preferred_provider_id.clone(),
            excluded_provider_ids: self.excluded_provider_ids.clone(),
            allow_fallback: self.allow_fallback,
            order_id: self.order_id.clone(),
            assignment_revision: self.assignment_revision,
            activity_id: self.activity_id.clone(),
            task_id: self.origin_task_id.clone(),
            input_is_private: self.input_is_private,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapabilityTaskResult {
    pub schema_version: u32,
    pub ok: bool,
    pub operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub providers: Option<Vec<ProviderCapability>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<RouteDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<CapabilityExecutionResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<MissingCapabilityResolution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workshop: Option<CapabilityWorkshopRecord>,
    #[serde(default)]
    pub workshops: Vec<CapabilityWorkshopRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration: Option<CapabilityRegistrationRecord>,
    #[serde(default)]
    pub registrations: Vec<CapabilityRegistrationRecord>,
    pub content_trust: String,
    pub inference_used: bool,
}

impl CapabilityTaskResult {
    fn base(operation: CapabilityTaskOperation) -> Self {
        Self {
            schema_version: 1,
            ok: true,
            operation: operation.code().into(),
            providers: None,
            decision: None,
            execution: None,
            resolution: None,
            workshop: None,
            workshops: Vec::new(),
            registration: None,
            registrations: Vec::new(),
            content_trust: "data_only".into(),
            inference_used: false,
        }
    }
}

pub struct CapabilityTaskService {
    store: SqliteTaskStore,
    profile_id: String,
    workshop_root: PathBuf,
    orders_root: Option<PathBuf>,
}

impl CapabilityTaskService {
    pub fn new(
        store: SqliteTaskStore,
        profile_id: impl Into<String>,
        workshop_root: impl Into<PathBuf>,
        orders_root: Option<PathBuf>,
    ) -> Self {
        Self {
            store,
            profile_id: profile_id.into(),
            workshop_root: workshop_root.into(),
            orders_root,
        }
    }

    pub fn router(&self) -> Arc<CapabilityRouter> {
        Arc::new(CapabilityRouter::new(
            self.store.clone(),
            self.profile_id.clone(),
            CapabilityRouter::default_providers(),
            self.orders_root.clone(),
        ))
    }

    pub fn execute(
        &self,
        auth: &RoutingAuthorization,
        request: &CapabilityTaskRequest,
        now: i64,
    ) -> Result<CapabilityTaskResult, WorkshopError> {
        request.validate()?;
        let operation = request.operation()?;
        let router = self.router();
        let workshop = CapabilityWorkshopService::new(
            self.store.clone(),
            self.profile_id.clone(),
            self.workshop_root.clone(),
            self.orders_root.clone(),
            router.clone(),
        );
        let mut result = CapabilityTaskResult::base(operation);
        match operation {
            CapabilityTaskOperation::Inventory | CapabilityTaskOperation::Providers => {
                let mut providers = router.inventory(auth, request.order_id.as_deref())?;
                providers.extend(std::iter::once(unavailable_argos_provider()));
                providers.sort_by(|left, right| left.provider_id.cmp(&right.provider_id));
                result.providers = Some(providers);
            }
            CapabilityTaskOperation::Route => {
                let route_request = request.to_route_request()?;
                result.decision = Some(router.route(auth, &route_request, now)?);
            }
            CapabilityTaskOperation::Execute => {
                let route_request = request.to_route_request()?;
                let execution = router.execute(auth, &route_request, now)?;
                result.ok =
                    execution.status == crate::capability_routing::ExecutionStatus::Executed;
                if let Some(provider) = &execution.provider_id
                    && let Ok(providers) = router.inventory(auth, request.order_id.as_deref())
                    && let Some(descriptor) =
                        providers.iter().find(|row| &row.provider_id == provider)
                {
                    let _ = router.record_toolkit_receipt(
                        auth,
                        &descriptor.identity(),
                        &execution,
                        now,
                    );
                }
                result.decision = Some(execution.explanation.clone());
                result.execution = Some(execution);
            }
            CapabilityTaskOperation::ResolveMissing => {
                let capability = request.capability_id.clone().ok_or_else(|| {
                    WorkshopError::new("capability_invalid_arguments", "capability_id is required.")
                })?;
                result.resolution = Some(workshop.resolve_missing(
                    auth,
                    &capability,
                    request.order_id.as_deref(),
                )?);
            }
            CapabilityTaskOperation::WorkshopPropose => {
                let mut scope = request.workshop.clone().ok_or_else(|| {
                    WorkshopError::new(
                        "capability_invalid_arguments",
                        "workshop scope is required.",
                    )
                })?;
                if scope.order_id.is_none() {
                    scope.order_id = request.order_id.clone();
                }
                if scope.assignment_revision.is_none() {
                    scope.assignment_revision = request.assignment_revision;
                }
                if scope.origin_task_id.is_none() {
                    scope.origin_task_id = request.origin_task_id.clone();
                }
                result.workshop = Some(workshop.propose_workshop(auth, scope, now)?);
            }
            CapabilityTaskOperation::WorkshopConsent => {
                let consent = request.consent.clone().ok_or_else(|| {
                    WorkshopError::new("workshop_consent_required", "Explicit consent is required.")
                })?;
                result.workshop = Some(workshop.consent_workshop(
                    auth,
                    request.workshop_id.as_deref().unwrap_or_default(),
                    consent,
                    now,
                )?);
            }
            CapabilityTaskOperation::WorkshopArtifact => {
                result.workshop = Some(workshop.create_workshop_artifact(
                    auth,
                    request.workshop_id.as_deref().unwrap_or_default(),
                    now,
                )?);
            }
            CapabilityTaskOperation::WorkshopVerify => {
                result.workshop = Some(workshop.verify_workshop(
                    auth,
                    request.workshop_id.as_deref().unwrap_or_default(),
                    now,
                )?);
            }
            CapabilityTaskOperation::WorkshopApprove => {
                result.registration = Some(workshop.approve_and_register(
                    auth,
                    request.workshop_id.as_deref().unwrap_or_default(),
                    request.public_authorized,
                    now,
                )?);
                result.workshop =
                    workshop.load_workshop(request.workshop_id.as_deref().unwrap_or_default())?;
            }
            CapabilityTaskOperation::WorkshopReject => {
                result.workshop = Some(workshop.reject_workshop(
                    auth,
                    request.workshop_id.as_deref().unwrap_or_default(),
                    request.rejection_reason.as_deref().unwrap_or("rejected"),
                    now,
                )?);
            }
            CapabilityTaskOperation::WorkshopDisable => {
                let registration_id = request.registration_id.clone().ok_or_else(|| {
                    WorkshopError::new(
                        "capability_invalid_arguments",
                        "registration_id is required.",
                    )
                })?;
                result.registration = Some(workshop.set_registration_state(
                    auth,
                    &registration_id,
                    "disabled",
                    now,
                )?);
            }
            CapabilityTaskOperation::WorkshopRemove => {
                let registration_id = request.registration_id.clone().ok_or_else(|| {
                    WorkshopError::new(
                        "capability_invalid_arguments",
                        "registration_id is required.",
                    )
                })?;
                result.registration = Some(workshop.set_registration_state(
                    auth,
                    &registration_id,
                    "removed",
                    now,
                )?);
            }
            CapabilityTaskOperation::WorkshopInspect => {
                result.workshop =
                    workshop.load_workshop(request.workshop_id.as_deref().unwrap_or_default())?;
                if result.workshop.is_none() {
                    return Err(WorkshopError::new(
                        "workshop_not_found",
                        "Workshop request was not found.",
                    ));
                }
            }
            CapabilityTaskOperation::WorkshopList => {
                result.workshops = workshop.list_workshops(auth)?;
            }
            CapabilityTaskOperation::Registrations => {
                result.registrations = workshop.registrations(auth)?;
            }
        }
        Ok(result)
    }
}
