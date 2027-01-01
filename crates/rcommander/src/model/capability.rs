//! Native owner capability-routing and workshop surface model (KIT.2).

use super::Model;
use rc_runtime::capability_routing::{
    CapabilityExecutionResult, CapabilityRouter, ProviderCapability, RoutingAuthorization,
};
use rc_runtime::capability_workshop::{
    CapabilityRegistrationRecord, CapabilityTaskOperation, CapabilityTaskRequest,
    CapabilityTaskResult, CapabilityTaskService, CapabilityWorkshopRecord,
    CapabilityWorkshopService, DistributionScope, ExistingSolutionProposal,
    MissingCapabilityResolution, WorkshopConsent, WorkshopCreateRequest,
};
use rc_runtime::durable_tasks::SqliteTaskStore;
use rc_runtime::session_store::profile_identity;
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Default)]
pub struct CapabilityUiState {
    pub open: bool,
    pub capability_id: String,
    pub action: String,
    pub text: String,
    pub source_language: String,
    pub target_language: String,
    pub preferred_provider: String,
    pub excluded_providers: String,
    pub max_cost_micros: String,
    pub local_only: bool,
    pub private_input: bool,
    pub allow_remote: bool,
    pub allow_fallback: bool,
    pub transform: String,
    pub environment: String,
    pub ownership: String,
    pub distribution: String,
    pub acceptance_criteria: String,
    pub workshop_id: String,
    pub registration_id: String,
    pub consent_accepted: bool,
    pub public_authorized: bool,
    pub providers: Vec<ProviderCapability>,
    pub decision: Option<rc_runtime::capability_routing::RouteDecision>,
    pub execution: Option<CapabilityExecutionResult>,
    pub resolution: Option<MissingCapabilityResolution>,
    pub workshop: Option<CapabilityWorkshopRecord>,
    pub workshops: Vec<CapabilityWorkshopRecord>,
    pub registrations: Vec<CapabilityRegistrationRecord>,
    pub notice: Option<String>,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

impl Model {
    fn capability_store(&self) -> Option<SqliteTaskStore> {
        self.durable_task_store.clone()
    }

    fn capability_owner_auth(&self) -> RoutingAuthorization {
        RoutingAuthorization::owner()
    }

    fn capability_service(&self, store: SqliteTaskStore) -> CapabilityTaskService {
        let profile_id = profile_identity(&self.config_dir());
        CapabilityTaskService::new(
            store,
            profile_id,
            self.config_dir().join("workshops"),
            Some(self.config_dir().join("orders")),
        )
    }

    fn capability_base_request(&self, operation: CapabilityTaskOperation) -> CapabilityTaskRequest {
        let capability = self.capability.capability_id.trim();
        CapabilityTaskRequest {
            operation: Some(operation),
            capability_id: if capability.is_empty() {
                None
            } else {
                Some(capability.to_string())
            },
            action: if self.capability.action.trim().is_empty() {
                None
            } else {
                Some(self.capability.action.trim().to_string())
            },
            source_language: if self.capability.source_language.trim().is_empty() {
                None
            } else {
                Some(self.capability.source_language.trim().to_string())
            },
            target_language: if self.capability.target_language.trim().is_empty() {
                None
            } else {
                Some(self.capability.target_language.trim().to_string())
            },
            locality: if self.capability.local_only {
                Some("local".into())
            } else {
                None
            },
            allow_remote_disclosure: self.capability.allow_remote,
            max_cost_micros: self.capability.max_cost_micros.trim().parse().ok(),
            preferred_provider_id: if self.capability.preferred_provider.trim().is_empty() {
                None
            } else {
                Some(self.capability.preferred_provider.trim().to_string())
            },
            excluded_provider_ids: self
                .capability
                .excluded_providers
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect(),
            allow_fallback: self.capability.allow_fallback,
            input_is_private: self.capability.private_input,
            input: if matches!(
                operation,
                CapabilityTaskOperation::Route | CapabilityTaskOperation::Execute
            ) {
                let mut input = json!({"text": self.capability.text});
                if let Some(object) = input.as_object_mut() {
                    let source = self.capability.source_language.trim();
                    if !source.is_empty() {
                        object.insert("source_language".into(), json!(source));
                    }
                    let target = self.capability.target_language.trim();
                    if !target.is_empty() {
                        object.insert("target_language".into(), json!(target));
                    }
                }
                Some(input)
            } else {
                None
            },
            workshop_id: if self.capability.workshop_id.trim().is_empty() {
                None
            } else {
                Some(self.capability.workshop_id.trim().to_string())
            },
            registration_id: if self.capability.registration_id.trim().is_empty() {
                None
            } else {
                Some(self.capability.registration_id.trim().to_string())
            },
            ..Default::default()
        }
    }

    pub fn capability_execute_request(&mut self, request: CapabilityTaskRequest) {
        let Some(store) = self.capability_store() else {
            self.capability.notice = Some("storage_unavailable".into());
            return;
        };
        let service = self.capability_service(store);
        let auth = self.capability_owner_auth();
        match service.execute(&auth, &request, now()) {
            Ok(result) => self.apply_capability_result(result),
            Err(error) => {
                self.capability.notice = Some(format!("error:{}", error.code()));
            }
        }
    }

    fn apply_capability_result(&mut self, result: CapabilityTaskResult) {
        if let Some(providers) = result.providers {
            self.capability.providers = providers;
        }
        if let Some(decision) = result.decision {
            self.capability.decision = Some(decision);
        }
        if let Some(execution) = result.execution.clone() {
            self.capability.execution = Some(execution);
        }
        if let Some(resolution) = result.resolution {
            self.capability.resolution = Some(resolution);
        }
        if let Some(workshop) = result.workshop.clone() {
            self.capability.workshop_id = workshop.id.clone();
            self.capability.workshop = Some(workshop);
        }
        if !result.workshops.is_empty() || result.operation == "workshop_list" {
            self.capability.workshops = result.workshops.clone();
        }
        if let Some(registration) = result.registration.clone() {
            self.capability.registration_id = registration.id.clone();
        }
        if !result.registrations.is_empty() || result.operation == "registrations" {
            self.capability.registrations = result.registrations.clone();
        }
        self.capability.notice = Some(if result.ok {
            format!("ok:{}", result.operation)
        } else {
            format!(
                "error:{}",
                result
                    .execution
                    .as_ref()
                    .and_then(|execution| execution.error_code.clone())
                    .unwrap_or_else(|| "refused".into())
            )
        });
    }

    pub fn capability_providers(&mut self) {
        let request = self.capability_base_request(CapabilityTaskOperation::Providers);
        self.capability_execute_request(request);
    }

    pub fn capability_route(&mut self) {
        let request = self.capability_base_request(CapabilityTaskOperation::Route);
        self.capability_execute_request(request);
    }

    pub fn capability_execute(&mut self) {
        let request = self.capability_base_request(CapabilityTaskOperation::Execute);
        self.capability_execute_request(request);
    }

    pub fn capability_resolve_missing(&mut self) {
        let request = self.capability_base_request(CapabilityTaskOperation::ResolveMissing);
        self.capability_execute_request(request);
    }

    pub fn capability_propose_workshop(&mut self) {
        let capability = self.capability.capability_id.trim().to_string();
        let distribution = DistributionScope::parse(self.capability.distribution.trim())
            .unwrap_or(DistributionScope::Personal);
        let criteria: Vec<String> = self
            .capability
            .acceptance_criteria
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect();
        let request = CapabilityTaskRequest {
            operation: Some(CapabilityTaskOperation::WorkshopPropose),
            capability_id: Some(capability.clone()),
            workshop: Some(WorkshopCreateRequest {
                capability_id: capability.clone(),
                desired_behavior: format!(
                    "Implement the missing capability {capability} as a declarative workflow."
                ),
                transform: if self.capability.transform.trim().is_empty() {
                    "reverse_words".into()
                } else {
                    self.capability.transform.trim().to_string()
                },
                input_contract: json!({
                    "type": "object",
                    "properties": {"text": {"type": "string", "minLength": 1, "maxLength": 4096}},
                    "required": ["text"],
                    "additionalProperties": false
                }),
                output_contract: json!({
                    "type": "object",
                    "properties": {"text": {"type": "string"}},
                    "required": ["text"]
                }),
                acceptance_criteria: criteria,
                environment: if self.capability.environment.trim().is_empty() {
                    "RCommander isolated profile".into()
                } else {
                    self.capability.environment.trim().to_string()
                },
                required_permissions: Vec::new(),
                dependencies: Vec::new(),
                privacy_constraints: vec!["local_only".into()],
                ownership: if self.capability.ownership.trim().is_empty() {
                    "owner".into()
                } else {
                    self.capability.ownership.trim().to_string()
                },
                distribution_scope: distribution,
                verification_requirements: vec![
                    "functional_acceptance".into(),
                    "permission_review".into(),
                ],
                order_id: None,
                assignment_revision: None,
                origin_task_id: None,
            }),
            ..Default::default()
        };
        self.capability_execute_request(request);
    }

    pub fn capability_consent_workshop(&mut self) {
        let request = CapabilityTaskRequest {
            operation: Some(CapabilityTaskOperation::WorkshopConsent),
            workshop_id: Some(self.capability.workshop_id.clone()),
            consent: Some(WorkshopConsent {
                accepted: self.capability.consent_accepted,
                scope_accepted: self.capability.consent_accepted,
                accepted_by: "owner".into(),
                accepted_at: now(),
                note: None,
            }),
            ..Default::default()
        };
        self.capability_execute_request(request);
    }

    pub fn capability_workshop_operation(&mut self, operation: CapabilityTaskOperation) {
        let mut request = CapabilityTaskRequest {
            operation: Some(operation),
            workshop_id: Some(self.capability.workshop_id.trim().to_string()),
            registration_id: Some(self.capability.registration_id.trim().to_string()),
            public_authorized: self.capability.public_authorized,
            rejection_reason: Some("owner rejected".into()),
            ..Default::default()
        };
        if request.workshop_id.as_deref() == Some("") {
            request.workshop_id = None;
        }
        if request.registration_id.as_deref() == Some("") {
            request.registration_id = None;
        }
        self.capability_execute_request(request);
    }

    /// Re-read registered providers after approve/disable/remove for the UI list.
    pub fn capability_refresh_registrations(&mut self) {
        let Some(store) = self.capability_store() else {
            return;
        };
        let profile_id = profile_identity(&self.config_dir());
        if let Ok(registrations) = CapabilityWorkshopService::new(
            store.clone(),
            profile_id.clone(),
            self.config_dir().join("workshops"),
            Some(self.config_dir().join("orders")),
            std::sync::Arc::new(CapabilityRouter::new(
                store,
                profile_id,
                CapabilityRouter::default_providers(),
                Some(self.config_dir().join("orders")),
            )),
        )
        .registrations(&self.capability_owner_auth())
        {
            self.capability.registrations = registrations;
        }
    }

    pub fn capability_acquisition_proposal(&self) -> Option<&ExistingSolutionProposal> {
        self.capability
            .resolution
            .as_ref()
            .and_then(|resolution| resolution.acquisition_proposal.as_ref())
    }
}
