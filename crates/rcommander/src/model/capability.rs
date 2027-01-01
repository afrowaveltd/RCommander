//! Native owner capability-routing and workshop surface model (KIT.2).

use super::Model;
use rc_runtime::capability_routing::{
    CapabilityExecutionResult, CapabilityRouter, ProviderCapability, RoutingAuthorization,
};
use rc_runtime::capability_workshop::{
    CapabilityRegistrationRecord, CapabilityTaskOperation, CapabilityTaskRequest,
    CapabilityTaskResult, CapabilityTaskService, CapabilityWorkshopRecord,
    CapabilityWorkshopService, DistributionScope, ExistingSolutionProposal,
    MissingCapabilityResolution, WorkshopConsent, WorkshopCreateRequest, workshop_scope_digest,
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
    pub budget_invalid: bool,
    /// Monotonic generation of the latest capability/discovery request. Results carrying an older
    /// generation belong to obsolete inputs and are rejected instead of overwriting current state.
    pub request_generation: u64,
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

    fn capability_base_request(
        &self,
        operation: CapabilityTaskOperation,
        max_cost_micros: Option<u64>,
    ) -> CapabilityTaskRequest {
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
            max_cost_micros,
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

    fn capability_checked_base_request(
        &mut self,
        operation: CapabilityTaskOperation,
    ) -> Option<CapabilityTaskRequest> {
        let max_cost = match parse_capability_budget(&self.capability.max_cost_micros) {
            Ok(value) => value,
            Err(_) => {
                self.capability.budget_invalid = true;
                self.capability.notice = Some("error:capability_budget_invalid".into());
                return None;
            }
        };
        self.capability.budget_invalid = false;
        Some(self.capability_base_request(operation, max_cost))
    }

    pub fn capability_execute_request(&mut self, request: CapabilityTaskRequest) {
        let Some(store) = self.capability_store() else {
            self.capability.notice = Some("storage_unavailable".into());
            return;
        };
        self.capability.request_generation = self.capability.request_generation.wrapping_add(1);
        let generation = self.capability.request_generation;
        let service = self.capability_service(store);
        let auth = self.capability_owner_auth();
        match service.execute(&auth, &request, now()) {
            Ok(result) => {
                let _ = self.capability_apply_delayed_result(generation, result);
            }
            Err(error) => {
                if generation == self.capability.request_generation {
                    self.capability.notice = Some(format!("error:{}", error.code()));
                }
            }
        }
    }

    /// Apply a capability result only when it belongs to the latest request generation. A delayed
    /// result for obsolete discovery/routing inputs is rejected without touching current state.
    pub fn capability_apply_delayed_result(
        &mut self,
        generation: u64,
        result: CapabilityTaskResult,
    ) -> bool {
        if generation != self.capability.request_generation {
            return false;
        }
        self.apply_capability_result(result);
        true
    }

    /// Any change of an editable scope field invalidates previous consent and public
    /// authorization for the reviewed proposal and drops stale discovery results.
    pub fn capability_scope_changed(&mut self) {
        self.capability.consent_accepted = false;
        self.capability.public_authorized = false;
        self.capability_clear_stale_results();
    }

    fn capability_reset_workshop_authorizations(&mut self) {
        self.capability.consent_accepted = false;
        self.capability.public_authorized = false;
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
        } else if result.operation == "route" {
            // A fresh routing decision must never be hidden behind an older execution result.
            self.capability.execution = None;
        }
        if let Some(resolution) = result.resolution {
            self.capability.resolution = Some(resolution);
        }
        if let Some(workshop) = result.workshop.clone() {
            let selected_changed = self.capability.workshop_id != workshop.id;
            self.capability.workshop_id = workshop.id.clone();
            self.capability.workshop = Some(workshop);
            if selected_changed {
                self.capability_reset_workshop_authorizations();
            }
        }
        if result.operation == "workshop_propose" {
            self.capability_reset_workshop_authorizations();
            self.capability.registration_id.clear();
        }
        if result.operation == "workshop_approve" {
            self.capability_reset_workshop_authorizations();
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
        if let Some(request) =
            self.capability_checked_base_request(CapabilityTaskOperation::Providers)
        {
            self.capability_execute_request(request);
        }
    }

    pub fn capability_route(&mut self) {
        if let Some(request) = self.capability_checked_base_request(CapabilityTaskOperation::Route)
        {
            self.capability_execute_request(request);
        }
    }

    pub fn capability_execute(&mut self) {
        if let Some(request) =
            self.capability_checked_base_request(CapabilityTaskOperation::Execute)
        {
            self.capability_execute_request(request);
        }
    }

    pub fn capability_resolve_missing(&mut self) {
        if let Some(request) =
            self.capability_checked_base_request(CapabilityTaskOperation::ResolveMissing)
        {
            self.capability_execute_request(request);
        }
    }

    pub fn capability_propose_workshop(&mut self) {
        self.capability_reset_workshop_authorizations();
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
        let workshop_id = self.capability.workshop_id.trim().to_string();
        let reviewed = self
            .capability
            .workshop
            .as_ref()
            .filter(|workshop| workshop.id == workshop_id);
        let Some(reviewed) = reviewed else {
            self.capability.notice = Some("error:workshop_inspect_required".into());
            return;
        };
        let digest = workshop_scope_digest(reviewed);
        let request = CapabilityTaskRequest {
            operation: Some(CapabilityTaskOperation::WorkshopConsent),
            workshop_id: Some(workshop_id),
            consent: Some(WorkshopConsent {
                accepted: self.capability.consent_accepted,
                scope_accepted: self.capability.consent_accepted,
                accepted_by: "owner".into(),
                accepted_at: now(),
                note: None,
                scope_digest: Some(digest),
            }),
            ..Default::default()
        };
        self.capability_execute_request(request);
    }

    pub fn capability_workshop_operation(&mut self, operation: CapabilityTaskOperation) {
        if operation == CapabilityTaskOperation::WorkshopConsent {
            self.capability_consent_workshop();
            return;
        }
        let workshop_id = self.capability.workshop_id.trim().to_string();
        let registration_id = self.capability.registration_id.trim().to_string();
        let reviewed_digest = if operation == CapabilityTaskOperation::WorkshopApprove {
            self.capability
                .workshop
                .as_ref()
                .filter(|workshop| workshop.id == workshop_id)
                .map(workshop_scope_digest)
        } else {
            None
        };
        if operation == CapabilityTaskOperation::WorkshopApprove && reviewed_digest.is_none() {
            self.capability.notice = Some("error:workshop_inspect_required".into());
            return;
        }
        if matches!(
            operation,
            CapabilityTaskOperation::WorkshopDisable | CapabilityTaskOperation::WorkshopRemove
        ) {
            let selected = self
                .capability
                .registrations
                .iter()
                .find(|registration| registration.id == registration_id);
            let Some(selected) = selected else {
                self.capability.notice = Some("error:registration_not_found".into());
                return;
            };
            if !workshop_id.is_empty() && selected.workshop_id != workshop_id {
                self.capability.notice = Some("error:registration_unrelated".into());
                return;
            }
        }
        let request = CapabilityTaskRequest {
            operation: Some(operation),
            workshop_id: if workshop_id.is_empty() {
                None
            } else {
                Some(workshop_id)
            },
            registration_id: if registration_id.is_empty() {
                None
            } else {
                Some(registration_id)
            },
            public_authorized: self.capability.public_authorized,
            scope_digest: reviewed_digest,
            rejection_reason: Some("owner rejected".into()),
            ..Default::default()
        };
        self.capability_execute_request(request);
    }

    /// Select a workshop from the visible list, refresh its reviewed record and clear any
    /// carry-over consent/public authorization or unrelated registration selection.
    pub fn capability_select_workshop(&mut self, workshop_id: &str) {
        let id = workshop_id.trim().to_string();
        self.capability.workshop_id = id.clone();
        self.capability_reset_workshop_authorizations();
        self.capability.workshop = None;
        if let Some(selected) = self.capability.registrations.iter().find(|registration| {
            registration.id == self.capability.registration_id && registration.workshop_id != id
        }) {
            let _ = selected;
            self.capability.registration_id.clear();
        }
        self.capability_workshop_operation(CapabilityTaskOperation::WorkshopInspect);
    }

    /// Select a visible registration directly and follow its workshop ownership; stale cached
    /// identifiers cannot be used to disable or remove an unrelated registration.
    pub fn capability_select_registration(&mut self, registration_id: &str) {
        let Some(selected) = self
            .capability
            .registrations
            .iter()
            .find(|registration| registration.id == registration_id.trim())
            .cloned()
        else {
            self.capability.registration_id.clear();
            self.capability.notice = Some("error:registration_not_found".into());
            return;
        };
        if self.capability.workshop_id != selected.workshop_id {
            self.capability.workshop_id = selected.workshop_id.clone();
            self.capability.workshop = None;
            self.capability_reset_workshop_authorizations();
        }
        self.capability.registration_id = selected.id;
        self.capability_reset_workshop_authorizations();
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
            if !self.capability.registration_id.is_empty()
                && !self
                    .capability
                    .registrations
                    .iter()
                    .any(|row| row.id == self.capability.registration_id)
            {
                self.capability.registration_id.clear();
            }
            if !self.capability.workshop_id.is_empty()
                && let Some(selected) = self
                    .capability
                    .registrations
                    .iter()
                    .find(|row| row.id == self.capability.registration_id)
                && selected.workshop_id != self.capability.workshop_id
            {
                self.capability.registration_id.clear();
            }
        }
    }

    /// A routing/discovery input changed or a fresh request was issued: old explanations,
    /// executions, discovery results (including acquisition offers and workshop recommendations)
    /// and notices must not masquerade as the answer for the new inputs. Older delayed results are
    /// rejected by the bumped request generation.
    pub fn capability_clear_stale_results(&mut self) {
        self.capability.request_generation = self.capability.request_generation.wrapping_add(1);
        self.capability.decision = None;
        self.capability.execution = None;
        self.capability.resolution = None;
        self.capability.notice = None;
    }

    pub fn capability_acquisition_proposal(&self) -> Option<&ExistingSolutionProposal> {
        self.capability
            .resolution
            .as_ref()
            .and_then(|resolution| resolution.acquisition_proposal.as_ref())
    }
}

/// Parse the numeric budget input in millionths of the currency unit. Blank means no budget
/// constraint; an explicit `0` is a zero budget; invalid, negative or overflowing text is an
/// error and must never silently remove the constraint.
pub fn parse_capability_budget(raw: &str) -> Result<Option<u64>, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if !trimmed.chars().all(|ch| ch.is_ascii_digit()) {
        return Err("capability_budget_invalid");
    }
    trimmed
        .parse::<u64>()
        .map(Some)
        .map_err(|_| "capability_budget_invalid")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_runtime::durable_tasks::SqliteTaskStore;

    fn capability_fixture() -> (tempfile::TempDir, Model) {
        let dir = tempfile::tempdir().unwrap();
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let mut model = Model::boot(
            Settings::default(),
            Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en")),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().to_path_buf());
        let profile_id = profile_identity(dir.path());
        let store = SqliteTaskStore::open_for_profile(
            dir.path()
                .join(rc_runtime::session_store::SESSION_DATABASE_FILE),
            &profile_id,
        )
        .unwrap();
        model.durable_task_store = Some(store);
        (dir, model)
    }

    fn configure_workshop(model: &mut Model, capability: &str, transform: &str, criteria: &str) {
        model.capability.capability_id = capability.into();
        model.capability.transform = transform.into();
        model.capability.acceptance_criteria = criteria.into();
        model.capability_propose_workshop();
        assert!(
            model.capability.notice.as_deref() == Some("ok:workshop_propose"),
            "notice={:?}",
            model.capability.notice
        );
        assert!(model.capability.workshop.is_some());
    }

    fn approve_workshop(model: &mut Model) {
        let id = model.capability.workshop_id.clone();
        model.capability_select_workshop(&id);
        assert_eq!(
            model.capability.workshop.as_ref().map(|w| w.state.as_str()),
            Some("proposed")
        );
        model.capability.consent_accepted = true;
        model.capability_consent_workshop();
        assert_eq!(
            model.capability.workshop.as_ref().map(|w| w.state.as_str()),
            Some("in_progress"),
            "notice={:?}",
            model.capability.notice
        );
        assert!(
            model
                .capability
                .workshop
                .as_ref()
                .and_then(|w| w.consent.as_ref())
                .and_then(|c| c.scope_digest.as_ref())
                .is_some()
        );
        model.capability_workshop_operation(CapabilityTaskOperation::WorkshopArtifact);
        assert_eq!(
            model.capability.workshop.as_ref().map(|w| w.state.as_str()),
            Some("artifact_ready")
        );
        model.capability_workshop_operation(CapabilityTaskOperation::WorkshopVerify);
        assert_eq!(
            model.capability.workshop.as_ref().map(|w| w.state.as_str()),
            Some("verified"),
            "checks={:?}",
            model
                .capability
                .workshop
                .as_ref()
                .and_then(|w| w.verification.clone())
        );
        model.capability_workshop_operation(CapabilityTaskOperation::WorkshopApprove);
        assert_eq!(
            model.capability.workshop.as_ref().map(|w| w.state.as_str()),
            Some("registered")
        );
        assert!(!model.capability.registration_id.is_empty());
    }

    #[test]
    fn budget_input_distinguishes_blank_zero_and_invalid_without_removing_constraints() {
        assert_eq!(parse_capability_budget(""), Ok(None));
        assert_eq!(parse_capability_budget("   "), Ok(None));
        assert_eq!(parse_capability_budget("0"), Ok(Some(0)));
        assert_eq!(parse_capability_budget(" 12 "), Ok(Some(12)));
        assert!(parse_capability_budget("-1").is_err());
        assert!(parse_capability_budget("abc").is_err());
        assert!(parse_capability_budget("1.5").is_err());
        assert!(parse_capability_budget("999999999999999999999999999999").is_err());
        let (_dir, mut model) = capability_fixture();
        model.capability.capability_id = "translate_text_from_to".into();
        model.capability.text = "Save".into();
        model.capability.source_language = "en".into();
        model.capability.target_language = "cs".into();
        model.capability.max_cost_micros = "-3".into();
        model.capability_route();
        assert!(model.capability.budget_invalid);
        assert_eq!(
            model.capability.notice.as_deref(),
            Some("error:capability_budget_invalid")
        );
        assert!(model.capability.decision.is_none());
        model.capability.max_cost_micros = "0".into();
        model.capability_route();
        assert!(!model.capability.budget_invalid);
        assert!(model.capability.decision.is_some());
    }

    #[test]
    fn workshop_consent_is_scope_bound_and_cannot_carry_over_between_proposals() {
        let (_dir, mut model) = capability_fixture();
        configure_workshop(
            &mut model,
            "workshop.reverse_scope",
            "reverse_words",
            "Reverse words in the input",
        );
        let first = model.capability.workshop_id.clone();
        // Selecting/changing the workshop ID without loading its reviewed record clears consent
        // and refuses to send a stale consent.
        model.capability.consent_accepted = true;
        model.capability.workshop_id = "wsh:not-loaded".into();
        model.capability.workshop = None;
        model.capability_consent_workshop();
        assert_eq!(
            model.capability.notice.as_deref(),
            Some("error:workshop_inspect_required")
        );
        // A new proposal never inherits an accepted checkbox from the previous proposal.
        configure_workshop(
            &mut model,
            "workshop.uppercase_scope",
            "uppercase",
            "Convert text to uppercase",
        );
        let second = model.capability.workshop_id.clone();
        assert_ne!(first, second);
        assert!(!model.capability.consent_accepted);
        model.capability_workshop_operation(CapabilityTaskOperation::WorkshopConsent);
        assert_eq!(
            model.capability.notice.as_deref(),
            Some("error:workshop_consent_required")
        );
        // Explicitly selecting each proposal resets consent and loads its own reviewed record.
        model.capability_select_workshop(&first);
        assert_eq!(
            model.capability.workshop.as_ref().map(|w| w.id.as_str()),
            Some(first.as_str())
        );
        assert!(!model.capability.consent_accepted);
        model.capability_select_workshop(&second);
        assert_eq!(
            model.capability.workshop.as_ref().map(|w| w.id.as_str()),
            Some(second.as_str())
        );
    }

    #[test]
    fn workshop_workflow_registers_discovers_executes_rejects_disables_and_survives_restart() {
        let (dir, mut model) = capability_fixture();
        configure_workshop(
            &mut model,
            "workshop.upper_a",
            "uppercase",
            "Convert text to uppercase",
        );
        approve_workshop(&mut model);
        let first_registration = model.capability.registration_id.clone();
        configure_workshop(
            &mut model,
            "workshop.reverse_b",
            "reverse_words",
            "Reverse words in the input",
        );
        assert!(model.capability.registration_id.is_empty());
        approve_workshop(&mut model);
        let second_registration = model.capability.registration_id.clone();
        assert_ne!(first_registration, second_registration);
        model.capability_refresh_registrations();
        assert_eq!(model.capability.registrations.len(), 2);

        // Registrations are directly selectable and switching follows their workshop ownership.
        model.capability_select_registration(&first_registration);
        assert_eq!(model.capability.registration_id, first_registration);
        model.capability_select_registration(&second_registration);
        assert_eq!(model.capability.registration_id, second_registration);

        // A stale/unrelated cached registration ID is refused without touching either state.
        model.capability.registration_id = first_registration.clone();
        model.capability_workshop_operation(CapabilityTaskOperation::WorkshopDisable);
        assert_eq!(
            model.capability.notice.as_deref(),
            Some("error:registration_unrelated")
        );
        model.capability_refresh_registrations();
        assert!(
            model
                .capability
                .registrations
                .iter()
                .find(|row| row.id == first_registration)
                .unwrap()
                .lifecycle_state
                == "active"
        );

        // Registered capability is rediscovered through the ordinary toolkit catalogue and
        // executes through the router; after disable it is no longer offered or executable.
        let catalogue = model.toolkit_catalogue();
        assert!(
            catalogue.entries().iter().any(|entry| {
                entry
                    .record
                    .keywords
                    .iter()
                    .any(|keyword| keyword == "workshop.upper_a")
                    || entry.record.summary.contains("workshop.upper_a")
            }),
            "registered capability must be in the KIT.1 catalogue"
        );
        model.capability.capability_id = "workshop.upper_a".into();
        model.capability.text = "hello".into();
        model.capability.source_language.clear();
        model.capability.target_language.clear();
        model.capability_execute();
        assert_eq!(
            model
                .capability
                .execution
                .as_ref()
                .and_then(|execution| execution.output.as_ref())
                .and_then(|output| output.get("text"))
                .and_then(|value| value.as_str()),
            Some("HELLO"),
            "notice={:?} execution={:?}",
            model.capability.notice,
            model.capability.execution
        );
        model.capability_select_registration(&first_registration);
        model.capability_workshop_operation(CapabilityTaskOperation::WorkshopDisable);
        assert_eq!(
            model.capability.workshop.as_ref().map(|w| w.id.clone()),
            None
        );
        model.capability_refresh_registrations();
        assert!(
            model
                .capability
                .registrations
                .iter()
                .find(|row| row.id == first_registration)
                .unwrap()
                .lifecycle_state
                == "disabled"
        );
        assert!(!model.toolkit_catalogue().entries().iter().any(|entry| {
            entry
                .record
                .keywords
                .iter()
                .any(|keyword| keyword == "workshop.upper_a")
                || entry.record.summary.contains("workshop.upper_a")
        }));
        model.capability_refresh_registrations();
        model.capability_select_registration(&second_registration);
        model.capability_workshop_operation(CapabilityTaskOperation::WorkshopRemove);
        model.capability_refresh_registrations();
        assert!(
            model
                .capability
                .registrations
                .iter()
                .find(|row| row.id == second_registration)
                .unwrap()
                .lifecycle_state
                == "removed"
        );

        // Rejection without registration.
        model.capability.capability_id = "workshop.reject_c".into();
        model.capability.transform = "word_count".into();
        model.capability.acceptance_criteria = "Count words in the input".into();
        model.capability_propose_workshop();
        model.capability_workshop_operation(CapabilityTaskOperation::WorkshopReject);
        assert_eq!(
            model.capability.workshop.as_ref().map(|w| w.state.as_str()),
            Some("rejected")
        );

        // Restart: reopen the same profile/store; registrations and their historical states
        // remain, and a stale cached selection is cleared by refresh.
        let profile_id = profile_identity(dir.path());
        let store = SqliteTaskStore::open_for_profile(
            dir.path()
                .join(rc_runtime::session_store::SESSION_DATABASE_FILE),
            &profile_id,
        )
        .unwrap();
        let mut restarted = model;
        restarted.durable_task_store = Some(store);
        restarted.capability.registrations.clear();
        restarted.capability.registration_id = "creg:stale-unrelated".into();
        restarted.capability_refresh_registrations();
        assert_eq!(restarted.capability.registrations.len(), 2);
        assert!(restarted.capability.registration_id.is_empty());
        assert!(
            restarted
                .capability
                .registrations
                .iter()
                .any(|row| row.id == first_registration && row.lifecycle_state == "disabled")
        );
        assert!(
            restarted
                .capability
                .registrations
                .iter()
                .any(|row| row.id == second_registration && row.lifecycle_state == "removed")
        );
    }

    #[test]
    fn fresh_route_clears_stale_execution_and_field_edits_clear_stale_results() {
        let (_dir, mut model) = capability_fixture();
        model.capability.capability_id = "translate_text_from_to".into();
        model.capability.text = "Save".into();
        model.capability.source_language = "en".into();
        model.capability.target_language = "cs".into();
        model.capability_execute();
        assert!(model.capability.execution.is_some());
        model.capability_route();
        assert!(model.capability.execution.is_none());
        assert!(model.capability.decision.is_some());
        model.capability_clear_stale_results();
        assert!(model.capability.decision.is_none());
        assert!(model.capability.execution.is_none());
        model.capability_execute();
        assert!(model.capability.execution.is_some());
        model.capability.text = "Cancel".into();
        model.capability_clear_stale_results();
        assert!(model.capability.execution.is_none());
    }

    #[test]
    fn public_authorization_is_cleared_on_proposal_workshop_registration_and_scope_changes() {
        let (_dir, mut model) = capability_fixture();
        model.capability.distribution = "public".into();
        configure_workshop(
            &mut model,
            "workshop.public_a",
            "reverse_words",
            "Reverse words in the input",
        );
        let first = model.capability.workshop_id.clone();
        assert_eq!(
            model
                .capability
                .workshop
                .as_ref()
                .map(|workshop| workshop.distribution_scope.code()),
            Some("public")
        );
        model.capability.public_authorized = true;
        model.capability.consent_accepted = true;
        // Switching to another proposal clears the public authorization and consent.
        configure_workshop(
            &mut model,
            "workshop.public_b",
            "uppercase",
            "Convert text to uppercase",
        );
        let second = model.capability.workshop_id.clone();
        assert!(!model.capability.public_authorized);
        assert!(!model.capability.consent_accepted);
        model.capability.public_authorized = true;
        model.capability_select_workshop(&first);
        assert!(!model.capability.public_authorized);
        assert!(!model.capability.consent_accepted);
        model.capability.public_authorized = true;
        model.capability_select_workshop(&second);
        assert!(!model.capability.public_authorized);
        // Editing any scope field of the draft clears authorization as well.
        model.capability.public_authorized = true;
        model.capability.consent_accepted = true;
        model.capability.distribution = "personal".into();
        model.capability_scope_changed();
        assert!(!model.capability.public_authorized);
        assert!(!model.capability.consent_accepted);
        // Approving clears the authorization even when the checkbox was set before the call.
        model.capability.distribution = "public".into();
        configure_workshop(
            &mut model,
            "workshop.public_c",
            "reverse_words",
            "Reverse words in the input",
        );
        model.capability.public_authorized = true;
        model.capability.consent_accepted = true;
        model.capability_workshop_operation(CapabilityTaskOperation::WorkshopConsent);
        model.capability_workshop_operation(CapabilityTaskOperation::WorkshopArtifact);
        model.capability_workshop_operation(CapabilityTaskOperation::WorkshopVerify);
        assert_eq!(
            model
                .capability
                .workshop
                .as_ref()
                .map(|workshop| workshop.state.as_str()),
            Some("verified")
        );
        model.capability.public_authorized = true;
        model.capability_workshop_operation(CapabilityTaskOperation::WorkshopApprove);
        assert_eq!(
            model
                .capability
                .workshop
                .as_ref()
                .map(|workshop| workshop.state.as_str()),
            Some("registered"),
            "notice={:?}",
            model.capability.notice
        );
        assert!(!model.capability.public_authorized);
        let _ = first;
    }

    #[test]
    fn stale_discovery_results_are_cleared_and_delayed_results_from_old_requests_rejected() {
        let (_dir, mut model) = capability_fixture();
        model.capability.capability_id = "image.edit".into();
        model.capability_resolve_missing();
        let resolution = model
            .capability
            .resolution
            .clone()
            .expect("image edit resolution");
        assert!(resolution.acquisition_proposal.is_some());
        assert!(
            resolution
                .steps
                .iter()
                .any(|step| step.contains("reviewed_acquisition_offers"))
        );
        let old_generation = model.capability.request_generation;
        let old_result = CapabilityTaskResult {
            schema_version: 1,
            ok: true,
            operation: "resolve_missing".into(),
            providers: None,
            decision: None,
            execution: None,
            resolution: Some(resolution),
            workshop: None,
            workshops: Vec::new(),
            registration: None,
            registrations: Vec::new(),
            content_trust: "data_only".into(),
            inference_used: false,
        };
        // Switching capability drops the old PhotoCraft offer and Workshop recommendation.
        model.capability.capability_id = "translate_text_from_to".into();
        model.capability_clear_stale_results();
        assert!(model.capability.resolution.is_none());
        assert!(model.capability.decision.is_none());
        assert!(model.capability.execution.is_none());
        // A delayed result belonging to the old request generation is rejected.
        assert!(!model.capability_apply_delayed_result(old_generation, old_result.clone()));
        assert!(model.capability.resolution.is_none());
        // Even after a new resolution request, the old generation is still obsolete.
        model.capability_resolve_missing();
        let current = model.capability.request_generation;
        assert_ne!(current, old_generation);
        assert!(!model.capability_apply_delayed_result(old_generation, old_result));
        assert_eq!(
            model
                .capability
                .resolution
                .as_ref()
                .map(|row| row.capability_id.as_str()),
            Some("translate_text_from_to")
        );
    }
}
