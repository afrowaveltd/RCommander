//! Application-facing owner controls for waiting results and owner-approved continuation
//! (Milestone 2E.4).
//!
//! Every method here is an explicit owner action: it uses the authoritative durable stores, the
//! shared inference `Dispatcher`, `QuotaLedger` and `ResourceCoordinator`, and the profile's own
//! `LlmBackend`. No automatic model wake-up exists. Acknowledgements and notification dismissal
//! never authorize execution; only `approve_continuation` starts a continuation attempt.

use super::Model;
use rc_core::audit::Verdict;
use rc_core::providers::ResolvedModel;
use rc_llm::Message;
use rc_runtime::continuation_dispatch::{
    AllowAllGate, ContinuationDispatchOptions, ContinuationDispatchOutcome, ContinuationGate,
    DEFAULT_OUTPUT_TOKENS, approve_and_dispatch, build_provider_plan,
};
use rc_runtime::durable_tasks::{DurableTaskRecord, SqliteTaskStore, TaskError, TaskStore};
use rc_runtime::evidence_preview::{
    DEFAULT_PREVIEW_BYTES, EvidencePreview, EvidencePreviewError, MAX_PREVIEW_BYTES,
    exit_status_from_observation, preview_evidence,
};
use rc_runtime::provider_inspection::CredentialAvailability;
use rc_runtime::session_store::StorageError;
use rc_runtime::task_continuation_flow::{
    ContinuationApprovalRequest, ContinuationBlockCode, ContinuationDecisionRecord,
    ContinuationDecisionState, ContinuationFlowError, ContinuationProviderPlan, ContinuationReview,
    begin_approval, decline_continuation, defer_continuation, review_continuation,
};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Last owner-facing outcome of a Workplace wait/result action. Session state only; durable facts
/// live in the task store.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ContinuationNotice {
    pub outcome: String,
    pub decision_id: Option<String>,
    pub attempt_id: Option<String>,
    pub block_codes: Vec<String>,
    pub reply_summary: Option<String>,
}

impl ContinuationNotice {
    pub fn message_key(&self) -> String {
        if self.outcome == "blocked" {
            if let Some(code) = self.block_codes.first() {
                if let Some(block) = ContinuationBlockCode::from_code(code) {
                    return block.message_key();
                }
            }
            "workplace.continuation.blocked".into()
        } else {
            format!("workplace.continuation.notice.{}", self.outcome)
        }
    }
}

/// Live host checks for one explicit continuation dispatch: credential availability per
/// connection, remote disclosure policy, workspace availability and caller permission.
#[derive(Clone, Debug)]
pub(crate) struct ModelContinuationGate {
    credential_status: BTreeMap<String, String>,
    remote_allowed: bool,
    workspace_available: bool,
    permission_ok: bool,
}

impl ContinuationGate for ModelContinuationGate {
    fn revalidate(
        &self,
        _request: &ContinuationApprovalRequest,
        resolved: &ResolvedModel,
        _task: &DurableTaskRecord,
    ) -> Result<(), ContinuationBlockCode> {
        if !self.permission_ok {
            return Err(ContinuationBlockCode::PermissionRevoked);
        }
        match self.credential_status.get(&resolved.connection_id) {
            Some(status) if status == "configured" || status == "not_required" => {}
            _ => return Err(ContinuationBlockCode::CredentialInvalid),
        }
        if !resolved.local && !self.remote_allowed {
            return Err(ContinuationBlockCode::DisclosureNotAuthorized);
        }
        if !self.workspace_available {
            return Err(ContinuationBlockCode::WorkspaceUnavailable);
        }
        Ok(())
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

impl Model {
    fn continuation_credential_status(&self, connection_id: &str) -> String {
        let catalogue = &self.settings.agent.model_catalog;
        let Some(connection) = catalogue
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
        else {
            return "unavailable".into();
        };
        match self.credential_availability(connection) {
            CredentialAvailability::Configured => "configured".into(),
            CredentialAvailability::NotRequired => "not_required".into(),
            CredentialAvailability::Missing => "missing".into(),
            CredentialAvailability::Locked => "locked".into(),
            CredentialAvailability::Unavailable => "unavailable".into(),
        }
    }

    fn continuation_workspace_available(&self, task: &DurableTaskRecord) -> bool {
        match &task.workspace_ref {
            None => true,
            Some(reference)
                if reference.starts_with("workload:")
                    || reference.starts_with("project:")
                    || reference.starts_with("workspace:") =>
            {
                true
            }
            Some(path) => std::path::Path::new(path).exists(),
        }
    }

    fn continuation_gate(&self, store: &SqliteTaskStore, event_id: &str) -> ModelContinuationGate {
        let mut credential_status = BTreeMap::new();
        for connection in &self.settings.agent.model_catalog.connections {
            credential_status.insert(
                connection.id.clone(),
                self.continuation_credential_status(&connection.id),
            );
        }
        let workspace_available = store
            .load_continuation_event(event_id)
            .ok()
            .flatten()
            .and_then(|event| store.load_task(&event.task_id).ok().flatten())
            .is_some_and(|task| self.continuation_workspace_available(&task));
        ModelContinuationGate {
            credential_status,
            remote_allowed: self.remote_inference_allowed(),
            workspace_available,
            permission_ok: true,
        }
    }

    fn continuation_evidence_root(&self) -> std::path::PathBuf {
        self.task_evidence_root
            .clone()
            .unwrap_or_else(|| self.config_file("task-evidence"))
    }

    /// Build the owner review projection for one continuation event. Read-only.
    pub fn refresh_continuation_review(
        &mut self,
        event_id: &str,
    ) -> Result<ContinuationReview, ContinuationFlowError> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err(ContinuationFlowError::Task(TaskError::Storage(
                StorageError::Unavailable("task storage unavailable".into()),
            )));
        };
        let now = now_unix();
        let event =
            store
                .load_continuation_event(event_id)?
                .ok_or(ContinuationFlowError::Blocked(vec![
                    ContinuationBlockCode::EventNotFound,
                ]))?;
        let task = store.load_task(&event.task_id)?;
        let package = match &task {
            Some(task) => store.continuation(&task.id)?,
            None => None,
        };
        let package_bytes = package
            .as_ref()
            .and_then(|package| serde_json::to_string(package).ok())
            .map(|json| json.len())
            .unwrap_or(0);
        let workspace_available = task
            .as_ref()
            .is_some_and(|task| self.continuation_workspace_available(task));
        let plan =
            task.as_ref()
                .and_then(|task| task.serving_model_id.clone())
                .and_then(|model_id| {
                    let connection = self.settings.agent.model_catalog.connections.iter().find(
                        |connection| {
                            self.effective_catalogue().models.iter().any(|profile| {
                                profile.id == model_id && profile.connection_id == connection.id
                            })
                        },
                    )?;
                    let credential_status = self.continuation_credential_status(&connection.id);
                    build_provider_plan(
                        &self.effective_catalogue(),
                        &model_id,
                        &credential_status,
                        workspace_available,
                        package_bytes,
                        DEFAULT_OUTPUT_TOKENS,
                    )
                    .ok()
                });
        let review = review_continuation(
            &store,
            Some(&self.continuation_evidence_root()),
            event_id,
            plan,
            now,
        )?;
        self.workplace.continuation_review = Some(review.clone());
        self.workplace.evidence_preview = None;
        Ok(review)
    }

    /// Explicit owner approval: validate, prepare a durable decision + new attempt, reconstruct
    /// compact context, revalidate, admit resources/quota and dispatch one provider turn through
    /// the existing inference infrastructure. Never triggered by acknowledgement or polling.
    pub fn approve_continuation(
        &mut self,
        request: ContinuationApprovalRequest,
        options: ContinuationDispatchOptions,
    ) -> Result<ContinuationDispatchOutcome, ContinuationFlowError> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err(ContinuationFlowError::Task(TaskError::Storage(
                StorageError::Unavailable("task storage unavailable".into()),
            )));
        };
        let catalogue = self.effective_catalogue();
        let ledger = self.load_quota_ledger().map_err(|message| {
            ContinuationFlowError::Task(TaskError::Storage(StorageError::Unavailable(message)))
        })?;
        let coordinator = self.resource_coordinator.clone();
        let snapshot = self.resource_snapshot();
        let backend = self.run_backend(&catalogue);
        let dispatcher = rc_runtime::dispatch::Dispatcher::new(backend);
        let gate = self.continuation_gate(&store, &request.event_id);
        let result = approve_and_dispatch(
            &store,
            &dispatcher,
            &ledger,
            &coordinator,
            &snapshot,
            &catalogue,
            &gate,
            &request,
            &options,
        );
        let now = now_unix();
        match &result {
            Ok(outcome) => {
                self.workplace.continuation_notice = Some(ContinuationNotice {
                    outcome: outcome.status.clone(),
                    decision_id: Some(outcome.decision.id.clone()),
                    attempt_id: outcome.attempt_id.clone(),
                    block_codes: outcome
                        .refusal
                        .map(|code| vec![code.code().to_string()])
                        .unwrap_or_default(),
                    reply_summary: outcome.reply_summary.clone(),
                });
                let _ = self.audit().record(
                    "workplace",
                    "continuation:approve",
                    &request.event_id,
                    "profile",
                    Verdict::Approved,
                    &format!(
                        "event={}; decision={}; attempt={}; provider={}; model={}; status={}",
                        request.event_id,
                        outcome.decision.id,
                        outcome.attempt_id.as_deref().unwrap_or("-"),
                        request.provider_id,
                        request.model_id,
                        outcome.status
                    ),
                );
            }
            Err(error) => {
                let codes = error
                    .blocks()
                    .iter()
                    .map(|code| code.code().to_string())
                    .collect::<Vec<_>>();
                self.workplace.continuation_notice = Some(ContinuationNotice {
                    outcome: "blocked".into(),
                    decision_id: None,
                    attempt_id: None,
                    block_codes: if codes.is_empty() {
                        vec![error.primary_code()]
                    } else {
                        codes
                    },
                    reply_summary: None,
                });
                let _ = self.audit().record(
                    "workplace",
                    "continuation:approve",
                    &request.event_id,
                    "profile",
                    Verdict::Denied,
                    &format!(
                        "event={}; blocked={}; provider={}; model={}",
                        request.event_id,
                        error.primary_code(),
                        request.provider_id,
                        request.model_id
                    ),
                );
            }
        }
        // Refresh the review projection (if the event still exists) and the Workplace snapshots.
        if self.refresh_continuation_review(&request.event_id).is_err() {
            self.workplace.continuation_review = None;
        }
        self.refresh_workplace();
        self.workplace.continuation_notice = self.workplace.continuation_notice.clone();
        let _ = now;
        result
    }

    /// Approve using the provider/model plan already shown in the owner review. Refuses when the
    /// task has no resolvable serving model instead of silently selecting another model.
    pub fn approve_continuation_from_review(
        &mut self,
        event_id: &str,
        note: Option<&str>,
    ) -> Result<ContinuationDispatchOutcome, ContinuationFlowError> {
        let review = match self
            .workplace
            .continuation_review
            .as_ref()
            .filter(|review| review.event_id == event_id)
            .cloned()
        {
            Some(review) => review,
            None => self.refresh_continuation_review(event_id)?,
        };
        let Some(plan) = review.provider_plan else {
            return Err(ContinuationFlowError::Blocked(vec![
                ContinuationBlockCode::ProviderBindingChanged,
            ]));
        };
        if !review.eligible {
            return Err(ContinuationFlowError::Blocked(review.blockers));
        }
        let request = ContinuationApprovalRequest {
            event_id: review.event_id.clone(),
            expected_task_revision: review.task_revision,
            expected_previous_attempt_id: review.previous_attempt_id.clone(),
            owner: "owner".into(),
            provider_id: plan.provider_id.clone(),
            connection_id: Some(plan.connection_id.clone()),
            model_id: plan.model_id.clone(),
            local: plan.local,
            cost_ceiling_tokens: Some(plan.estimated_reservation_tokens.max(1)),
            note: note.map(str::to_string),
            now: now_unix(),
        };
        self.approve_continuation(request, ContinuationDispatchOptions::default())
    }

    /// Explicit owner decline: preserves event, evidence and history; creates no attempt.
    pub fn owner_decline_continuation(
        &mut self,
        event_id: &str,
        note: Option<&str>,
    ) -> Result<ContinuationDecisionRecord, ContinuationFlowError> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err(ContinuationFlowError::Task(TaskError::Storage(
                StorageError::Unavailable("task storage unavailable".into()),
            )));
        };
        let now = now_unix();
        let (record, _) = decline_continuation(&store, event_id, "owner", note, now)?;
        self.workplace.continuation_notice = Some(ContinuationNotice {
            outcome: "declined".into(),
            decision_id: Some(record.id.clone()),
            attempt_id: None,
            block_codes: Vec::new(),
            reply_summary: None,
        });
        let _ = self.audit().record(
            "workplace",
            "continuation:decline",
            event_id,
            "profile",
            Verdict::Approved,
            &format!("event={event_id}; decision={}", record.id),
        );
        let _ = self.refresh_continuation_review(event_id);
        self.refresh_workplace();
        self.workplace.continuation_notice = self.workplace.continuation_notice.clone();
        Ok(record)
    }

    /// Explicit owner defer: no attempt is created; the event stays actionable later.
    pub fn owner_defer_continuation(
        &mut self,
        event_id: &str,
        note: Option<&str>,
    ) -> Result<ContinuationDecisionRecord, ContinuationFlowError> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err(ContinuationFlowError::Task(TaskError::Storage(
                StorageError::Unavailable("task storage unavailable".into()),
            )));
        };
        let now = now_unix();
        let (record, _) = defer_continuation(&store, event_id, "owner", note, now)?;
        self.workplace.continuation_notice = Some(ContinuationNotice {
            outcome: "deferred".into(),
            decision_id: Some(record.id.clone()),
            attempt_id: None,
            block_codes: Vec::new(),
            reply_summary: None,
        });
        let _ = self.audit().record(
            "workplace",
            "continuation:defer",
            event_id,
            "profile",
            Verdict::Approved,
            &format!("event={event_id}; decision={}", record.id),
        );
        let _ = self.refresh_continuation_review(event_id);
        self.refresh_workplace();
        self.workplace.continuation_notice = self.workplace.continuation_notice.clone();
        Ok(record)
    }

    /// Acknowledge receipt of a continuation event. This records delivery only and never
    /// authorizes continuation.
    pub fn owner_acknowledge_continuation_event(&mut self, event_id: &str) -> Result<(), String> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err("storage_unavailable".into());
        };
        let now = now_unix();
        store
            .acknowledge_continuation_event(event_id, "owner", now)
            .map_err(|error| error.code().to_string())?;
        let _ = self.audit().record(
            "workplace",
            "event:acknowledge",
            event_id,
            "profile",
            Verdict::Approved,
            "acknowledgement_only=true; continuation_not_authorized=true",
        );
        self.workplace.continuation_notice = Some(ContinuationNotice {
            outcome: "acknowledged".into(),
            ..Default::default()
        });
        let _ = self.refresh_continuation_review(event_id);
        self.refresh_workplace();
        self.workplace.continuation_notice = self.workplace.continuation_notice.clone();
        Ok(())
    }

    /// Dismiss the notification (cancel delivery) while preserving the event row, evidence and
    /// result. Does not stop observation and does not terminate external work.
    pub fn owner_dismiss_continuation_event(&mut self, event_id: &str) -> Result<(), String> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err("storage_unavailable".into());
        };
        let now = now_unix();
        store
            .cancel_continuation_event(event_id, now)
            .map_err(|error| error.code().to_string())?;
        let _ = self.audit().record(
            "workplace",
            "event:dismiss",
            event_id,
            "profile",
            Verdict::Approved,
            "evidence_preserved=true; observation_unchanged=true; external_work_unchanged=true",
        );
        self.workplace.continuation_notice = Some(ContinuationNotice {
            outcome: "dismissed".into(),
            ..Default::default()
        });
        let _ = self.refresh_continuation_review(event_id);
        self.refresh_workplace();
        self.workplace.continuation_notice = self.workplace.continuation_notice.clone();
        Ok(())
    }

    /// Stop observing one waiting condition. Never terminates the external process or operation.
    pub fn owner_stop_wait_observation(&mut self, wait_id: &str) -> Result<(), String> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err("storage_unavailable".into());
        };
        let now = now_unix();
        store
            .stop_wait_observation(wait_id, now)
            .map_err(|error| error.code().to_string())?;
        let _ = self.audit().record(
            "workplace",
            "wait:stop_observation",
            wait_id,
            "profile",
            Verdict::Approved,
            "observation_stopped=true; external_process_terminated=false",
        );
        self.workplace.continuation_notice = Some(ContinuationNotice {
            outcome: "observation_stopped".into(),
            ..Default::default()
        });
        self.refresh_workplace();
        self.workplace.continuation_notice = self.workplace.continuation_notice.clone();
        Ok(())
    }

    /// Bounded evidence preview for the owner Workplace. Reads only the requested byte window
    /// through the evidence security boundary and records verification/integrity honestly.
    pub fn owner_preview_evidence(
        &mut self,
        evidence_id: &str,
        offset: usize,
        max_bytes: usize,
    ) -> Result<EvidencePreview, String> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err("storage_unavailable".into());
        };
        let reference = store
            .load_evidence(evidence_id)
            .map_err(|error| error.code().to_string())?
            .ok_or_else(|| "evidence_not_found".to_string())?;
        let exit_status = self
            .workplace
            .continuation_review
            .as_ref()
            .and_then(|review| {
                exit_status_from_observation(review.confirmed_wait_outcome.as_deref())
            });
        let bounded = max_bytes.clamp(1, MAX_PREVIEW_BYTES);
        let preview = preview_evidence(
            &reference,
            &self.continuation_evidence_root(),
            offset,
            bounded,
            exit_status,
        )
        .map_err(|error| match error {
            EvidencePreviewError::LimitExceeded { .. } => "preview_limit_exceeded".to_string(),
            EvidencePreviewError::NotFound => "evidence_not_found".to_string(),
            other => format!("{other:?}").to_ascii_lowercase(),
        })?;
        self.workplace.evidence_preview = Some(preview.clone());
        self.workplace.evidence_preview_error = None;
        let _ = self.audit().record(
            "workplace",
            "evidence:preview",
            evidence_id,
            "profile",
            Verdict::Approved,
            &format!(
                "offset={}; returned={}; max={}; integrity={}",
                preview.offset, preview.returned_bytes, preview.max_bytes, preview.integrity_status
            ),
        );
        Ok(preview)
    }

    /// Retrieve the next bounded window of the currently previewed evidence, if any.
    pub fn owner_preview_more_evidence(&mut self) -> Result<EvidencePreview, String> {
        let Some(current) = self.workplace.evidence_preview.clone() else {
            return Err("no_preview_selected".into());
        };
        let Some(next_offset) = current.next_offset else {
            return Err("no_further_content".into());
        };
        self.owner_preview_evidence(&current.evidence_id, next_offset, DEFAULT_PREVIEW_BYTES)
    }

    /// Resolve the evidence preview target for an event's result reference (first evidence id).
    pub fn owner_event_primary_evidence(&self, event_id: &str) -> Option<String> {
        let store = self.durable_task_store.as_ref()?;
        let event = store.load_continuation_event(event_id).ok().flatten()?;
        for reference in &event.evidence_refs {
            if store.load_evidence(reference).ok().flatten().is_some() {
                return Some(reference.clone());
            }
            if let Ok(Some(result)) = store.load_task_result(reference)
                && let Some(first) = result.evidence_refs.first()
            {
                return Some(first.clone());
            }
        }
        None
    }
}

/// Exposed for tests and policy helpers: the default dispatch options used by the owner UI.
pub fn default_owner_dispatch_options() -> ContinuationDispatchOptions {
    ContinuationDispatchOptions::default()
}

/// A helper for future CLI/agent layers: resolve a reviewable provider plan without mutating
/// state.
pub fn provider_plan_for_task(
    catalogue: &rc_core::model_catalog::ModelCatalog,
    model_id: &str,
    credential_status: &str,
    workspace_available: bool,
    package_bytes: usize,
) -> Result<ContinuationProviderPlan, ContinuationBlockCode> {
    build_provider_plan(
        catalogue,
        model_id,
        credential_status,
        workspace_available,
        package_bytes,
        DEFAULT_OUTPUT_TOKENS,
    )
}

#[allow(dead_code)]
fn keep_imports_used() {
    let _ = (
        AllowAllGate,
        Mutex::<()>::new(()),
        Message::user(""),
        ContinuationDecisionState::Prepared,
        begin_approval,
    );
}
