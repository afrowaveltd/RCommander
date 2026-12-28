//! Owner-approved continuation dispatch through the existing inference infrastructure
//! (Milestone 2E.4).
//!
//! Approval creates a durable decision plus (on explicit continuation) a new attempt bound to the
//! exact event and task revision. Dispatch revalidates every mandatory condition, reconstructs a
//! compact context, admits a local resource lease through the shared `ResourceCoordinator` and
//! admits/reserves quota through the existing `Dispatcher`/`QuotaLedger`, then calls the ordinary
//! provider `Backend`. There is no alternative inference path, no automatic retry and no replay of
//! uncertain provider requests: once the decision is durably marked `dispatched`, a crash or
//! missing response becomes `uncertain`/`interrupted` and requires owner reconciliation.

use crate::dispatch::{Backend, DispatchOutcome, DispatchRequest, Dispatcher};
use crate::durable_tasks::{
    AttemptRecord, AttemptState, CheckpointReference, DurableTaskRecord, SqliteTaskStore,
    TaskError, TaskState, TaskStore,
};
use crate::resource_coordination::{ResourceCoordinator, ResourceSnapshot};
use crate::task_continuation_flow::{
    ApprovalStart, ContinuationApprovalRequest, ContinuationBlockCode, ContinuationDecisionRecord,
    ContinuationDecisionState, ContinuationFlowError, ContinuationProviderPlan, ResumedContext,
    begin_approval, build_resumed_context, finish_decision, mark_decision_attempt_created,
};
use crate::verification_admission::{
    LocalAdmission, admit_local, base_reservation_request, estimate_local_demand,
};
use rc_core::model_catalog::ModelCatalog;
use rc_core::providers::{self, ResolvedModel};
use rc_core::quota::QuotaLedger;
use rc_llm::Message;
use std::sync::{Arc, Mutex};

pub const DEFAULT_CONTEXT_BUDGET_TOKENS: usize = 2_048;
pub const DEFAULT_OUTPUT_TOKENS: u64 = 512;
pub const MAX_OUTPUT_TOKENS: u64 = 8_192;

/// Options for context reconstruction and one bounded continuation turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContinuationDispatchOptions {
    pub context_budget_tokens: usize,
    pub output_tokens: u64,
}

impl Default for ContinuationDispatchOptions {
    fn default() -> Self {
        Self {
            context_budget_tokens: DEFAULT_CONTEXT_BUDGET_TOKENS,
            output_tokens: DEFAULT_OUTPUT_TOKENS,
        }
    }
}

/// Live checks owned by the host (credentials, disclosure policy, workspace availability and any
/// owner/agent permission). Called before durable preparation and again immediately before the
/// provider request; a failure refuses dispatch without substituting another model or provider.
pub trait ContinuationGate {
    fn revalidate(
        &self,
        request: &ContinuationApprovalRequest,
        resolved: &ResolvedModel,
        task: &DurableTaskRecord,
    ) -> Result<(), ContinuationBlockCode>;
}

/// A gate that approves everything; only for deterministic fixture tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct AllowAllGate;

impl ContinuationGate for AllowAllGate {
    fn revalidate(
        &self,
        _request: &ContinuationApprovalRequest,
        _resolved: &ResolvedModel,
        _task: &DurableTaskRecord,
    ) -> Result<(), ContinuationBlockCode> {
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContinuationDispatchOutcome {
    pub decision: ContinuationDecisionRecord,
    pub status: String,
    pub attempt_id: Option<String>,
    pub reply_summary: Option<String>,
    pub context: Option<ResumedContext>,
    pub charged_tokens: Option<u64>,
    pub refusal: Option<ContinuationBlockCode>,
    pub idempotent: bool,
}

impl ContinuationDispatchOutcome {
    pub fn blocked(decision: ContinuationDecisionRecord, code: ContinuationBlockCode) -> Self {
        Self {
            decision,
            status: "blocked".into(),
            attempt_id: None,
            reply_summary: None,
            context: None,
            charged_tokens: None,
            refusal: Some(code),
            idempotent: false,
        }
    }
}

fn resolve_binding(
    catalog: &ModelCatalog,
    request: &ContinuationApprovalRequest,
) -> Result<ResolvedModel, ContinuationBlockCode> {
    let resolved = providers::resolve(catalog, &request.model_id)
        .map_err(|_| ContinuationBlockCode::ProviderBindingChanged)?;
    if resolved.model_id != request.model_id
        || resolved.kind.label() != request.provider_id
        || request
            .connection_id
            .as_deref()
            .is_some_and(|connection| connection != resolved.connection_id)
        || resolved.local != request.local
    {
        return Err(ContinuationBlockCode::ProviderBindingChanged);
    }
    Ok(resolved)
}

fn safe_summary(text: &str, limit: usize) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(limit)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Refuse a prepared decision that never created an attempt: the preallocated attempt identity is
/// cleared so the unique attempt index does not permanently block a corrected explicit approval.
fn block_prepared_before_attempt(
    store: &SqliteTaskStore,
    decision: &ContinuationDecisionRecord,
    code: ContinuationBlockCode,
    dispatch_outcome: Option<&str>,
    now: i64,
) -> Result<ContinuationDecisionRecord, ContinuationFlowError> {
    append_activity(
        store,
        decision,
        "continuation_blocked",
        "workplace.activity.continuation_blocked",
        &format!("reason={}", code.code()),
        now,
    );
    let mut updated = decision.clone();
    if updated.state == ContinuationDecisionState::Prepared {
        updated.new_attempt_id = None;
    }
    updated.transition(
        ContinuationDecisionState::Blocked,
        Some(code.code().into()),
        dispatch_outcome.map(str::to_string),
        now,
    );
    store
        .update_continuation_decision(&updated, decision.record_revision)
        .map_err(ContinuationFlowError::Task)
}

fn block_decision(
    store: &SqliteTaskStore,
    decision: &ContinuationDecisionRecord,
    code: ContinuationBlockCode,
    dispatch_outcome: Option<&str>,
    now: i64,
) -> Result<ContinuationDecisionRecord, ContinuationFlowError> {
    append_activity(
        store,
        decision,
        "continuation_blocked",
        "workplace.activity.continuation_blocked",
        &format!("reason={}", code.code()),
        now,
    );
    finish_decision(
        store,
        &decision.id,
        ContinuationDecisionState::Blocked,
        Some(code.code().into()),
        dispatch_outcome.map(str::to_string),
        now,
    )
}

fn append_activity(
    store: &SqliteTaskStore,
    decision: &ContinuationDecisionRecord,
    kind: &str,
    summary_code: &str,
    detail: &str,
    now: i64,
) {
    let _ = store.append_activity(&crate::durable_tasks::TaskActivityEvent {
        id: 0,
        at: now,
        task_id: Some(decision.task_id.clone()),
        attempt_id: decision.new_attempt_id.clone(),
        agent_id: None,
        kind: kind.into(),
        confirmed: true,
        summary_code: summary_code.into(),
        detail: safe_summary(detail, 200),
    });
}

fn finish_prepared_attempt_failed(
    store: &SqliteTaskStore,
    attempt_id: &str,
    reason: &str,
    now: i64,
) {
    let _ = store.finish_attempt(attempt_id, AttemptState::Failed, Some(reason), now);
}

/// Revalidate the live event/task/revision/package state immediately before dispatch. Any change
/// refuses execution with an explicit code; nothing is silently substituted.
fn pre_dispatch_blockers(
    store: &SqliteTaskStore,
    request: &ContinuationApprovalRequest,
    decision: &ContinuationDecisionRecord,
    event_id: &str,
    attempt_id: &str,
) -> Vec<ContinuationBlockCode> {
    let mut blocks = Vec::new();
    let Ok(event) = store.load_continuation_event(event_id) else {
        blocks.push(ContinuationBlockCode::EventNotFound);
        return blocks;
    };
    let Some(event) = event else {
        blocks.push(ContinuationBlockCode::EventNotFound);
        return blocks;
    };
    if event.fenced {
        blocks.push(ContinuationBlockCode::EventFenced);
    }
    if event.delivery_state == crate::task_events::ContinuationDeliveryState::Cancelled {
        blocks.push(ContinuationBlockCode::EventCancelled);
    }
    if event.requires_reconciliation {
        blocks.push(ContinuationBlockCode::ReconciliationRequired);
    }
    if !matches!(
        event.category,
        crate::task_events::ContinuationEventCategory::WaitSatisfied
            | crate::task_events::ContinuationEventCategory::WaitFailed
            | crate::task_events::ContinuationEventCategory::WaitTimedOut
    ) {
        blocks.push(ContinuationBlockCode::EventNotActionable);
    }
    let Ok(Some(task)) = store.load_task(&event.task_id) else {
        blocks.push(ContinuationBlockCode::TaskNotFound);
        return blocks;
    };
    if task.state == TaskState::Cancelled {
        blocks.push(ContinuationBlockCode::TaskCancelled);
    }
    if task.current_revision != event.task_revision
        || request.expected_task_revision != task.current_revision
        || decision.task_revision != task.current_revision
    {
        blocks.push(ContinuationBlockCode::TaskRevisionChanged);
    }
    if task.current_attempt_id.as_deref() != Some(attempt_id) || task.state != TaskState::Running {
        blocks.push(ContinuationBlockCode::TaskNotReady);
    }
    if let Ok(attempts) = store.list_attempts(&task.id)
        && !attempts
            .iter()
            .any(|attempt| attempt.id == attempt_id && attempt.state == AttemptState::Started)
    {
        blocks.push(ContinuationBlockCode::AttemptHistoryChanged);
    }
    match store.continuation(&task.id) {
        Ok(Some(package)) => {
            if package.requires_review_before_continue
                || package
                    .omissions
                    .iter()
                    .any(|omission| omission.safety_critical)
            {
                blocks.push(ContinuationBlockCode::SafetyCriticalOmissions);
            }
            if !package.pending_owner_decisions.is_empty() {
                blocks.push(ContinuationBlockCode::PendingOwnerDecisions);
            }
            if package.latest_revision != task.current_revision {
                blocks.push(ContinuationBlockCode::TaskRevisionChanged);
            }
        }
        Ok(None) => blocks.push(ContinuationBlockCode::TaskNotFound),
        Err(_) => blocks.push(ContinuationBlockCode::EventNotFound),
    }
    blocks
}

/// Approve and dispatch one continuation turn through the existing `Dispatcher`, `QuotaLedger`,
/// `ResourceCoordinator` and local admission services.
///
/// Idempotency: a completed decision returns `already_completed` without any provider call; an
/// in-progress/dispatched decision returns `in_progress` without a second attempt; racing
/// approvals converge on the single durable decision chosen by the unique indexes.
#[allow(clippy::too_many_arguments)]
pub fn approve_and_dispatch<B: Backend, G: ContinuationGate>(
    store: &SqliteTaskStore,
    dispatcher: &Dispatcher<B>,
    ledger: &Arc<Mutex<QuotaLedger>>,
    coordinator: &Arc<Mutex<ResourceCoordinator>>,
    snapshot: &ResourceSnapshot,
    catalog: &ModelCatalog,
    gate: &G,
    request: &ContinuationApprovalRequest,
    options: &ContinuationDispatchOptions,
) -> Result<ContinuationDispatchOutcome, ContinuationFlowError> {
    let now = request.now;
    let resolved = resolve_binding(catalog, request)
        .map_err(|code| ContinuationFlowError::Blocked(vec![code]))?;
    if options.output_tokens == 0 || options.output_tokens > MAX_OUTPUT_TOKENS {
        return Err(ContinuationFlowError::Task(TaskError::InvalidInput(
            "output_tokens is outside the bounded range".into(),
        )));
    }
    if options.context_budget_tokens < crate::task_continuation_flow::MIN_RESUME_BUDGET_TOKENS {
        return Err(ContinuationFlowError::Blocked(vec![
            ContinuationBlockCode::ContextBudgetInsufficient,
        ]));
    }
    let start = begin_approval(store, request)?;
    let (mut decision, reused) = match start {
        ApprovalStart::Prepared { decision, reused } => (decision, reused),
        ApprovalStart::AlreadyCompleted { decision } => {
            return Ok(ContinuationDispatchOutcome {
                decision,
                status: "already_completed".into(),
                attempt_id: None,
                reply_summary: None,
                context: None,
                charged_tokens: None,
                refusal: None,
                idempotent: true,
            });
        }
        ApprovalStart::AlreadyInProgress { decision } => {
            // Only an `attempt_created` decision that was interrupted before the durable
            // `dispatched` boundary may be continued by an explicit owner retry. Anything past
            // that boundary is never replayed.
            if decision.state != ContinuationDecisionState::AttemptCreated {
                return Ok(ContinuationDispatchOutcome {
                    decision,
                    status: "in_progress".into(),
                    attempt_id: None,
                    reply_summary: None,
                    context: None,
                    charged_tokens: None,
                    refusal: None,
                    idempotent: true,
                });
            }
            (decision, true)
        }
    };
    let Some(attempt_id) = decision.new_attempt_id.clone() else {
        return Err(ContinuationFlowError::Blocked(vec![
            ContinuationBlockCode::AttemptHistoryChanged,
        ]));
    };
    let _ = reused;
    let event =
        store
            .load_continuation_event(&request.event_id)?
            .ok_or(ContinuationFlowError::Blocked(vec![
                ContinuationBlockCode::EventNotFound,
            ]))?;
    let Some(task_snapshot) = store.load_task(&event.task_id)? else {
        let _ = block_prepared_before_attempt(
            store,
            &decision,
            ContinuationBlockCode::TaskNotFound,
            None,
            now,
        );
        return Err(ContinuationFlowError::Blocked(vec![
            ContinuationBlockCode::TaskNotFound,
        ]));
    };
    // Host-level gate before durable preparation: no attempt or provider call on refusal.
    if let Err(code) = gate.revalidate(request, &resolved, &task_snapshot) {
        let _ = block_prepared_before_attempt(store, &decision, code, None, now)?;
        return Err(ContinuationFlowError::Blocked(vec![code]));
    }
    // If the prepared decision was resumed after a crash, check whether its attempt already exists.
    let existing_attempts = store.list_attempts(&task_snapshot.id)?;
    let existing_attempt = existing_attempts
        .iter()
        .find(|attempt| attempt.id == attempt_id)
        .cloned();
    if let Some(existing) = &existing_attempt {
        if existing.state != AttemptState::Started
            || task_snapshot.current_attempt_id.as_deref() != Some(attempt_id.as_str())
        {
            let code = if existing.recovery_state
                == crate::durable_tasks::TaskRecoveryState::ReconcileRequired
                || matches!(
                    existing.state,
                    AttemptState::Interrupted | AttemptState::Unknown
                ) {
                ContinuationBlockCode::ReconciliationRequired
            } else {
                ContinuationBlockCode::AlreadyContinued
            };
            let _ = block_decision(store, &decision, code, None, now);
            return Err(ContinuationFlowError::Blocked(vec![code]));
        }
        // Attempt exists from a crash between start_attempt and decision transition; finish the
        // durable marker without creating a second attempt.
        decision = mark_decision_attempt_created(store, &decision.id, now)?;
    } else {
        if task_snapshot.current_revision != request.expected_task_revision {
            let _ = block_prepared_before_attempt(
                store,
                &decision,
                ContinuationBlockCode::TaskRevisionChanged,
                None,
                now,
            );
            return Err(ContinuationFlowError::Blocked(vec![
                ContinuationBlockCode::TaskRevisionChanged,
            ]));
        }
        let Some(agent) = task_snapshot
            .responsible_agent_id
            .clone()
            .or_else(|| event.agent_id.clone())
        else {
            let _ = block_prepared_before_attempt(
                store,
                &decision,
                ContinuationBlockCode::TaskNotReady,
                None,
                now,
            );
            return Err(ContinuationFlowError::Blocked(vec![
                ContinuationBlockCode::TaskNotReady,
            ]));
        };
        let mut attempt = AttemptRecord::start(
            &attempt_id,
            &task_snapshot.id,
            task_snapshot.current_revision,
            &agent,
            now,
        )
        .map_err(ContinuationFlowError::Task)?;
        attempt.provider_id = Some(request.provider_id.clone());
        attempt.model_id = Some(request.model_id.clone());
        attempt.environment = task_snapshot.workspace_ref.clone();
        attempt.seal();
        match store.start_attempt(&attempt) {
            Ok(_) => {}
            Err(TaskError::Storage(crate::session_store::StorageError::Constraint(detail))) => {
                // Another instance may have started the attempt concurrently; converge, never
                // create a duplicate attempt.
                let code = if detail.contains("attempt") {
                    ContinuationBlockCode::ContinuationInProgress
                } else {
                    ContinuationBlockCode::TaskNotReady
                };
                let _ = block_prepared_before_attempt(store, &decision, code, None, now);
                return Err(ContinuationFlowError::Blocked(vec![code]));
            }
            Err(error) => return Err(ContinuationFlowError::Task(error)),
        }
        decision = mark_decision_attempt_created(store, &decision.id, now)?;
    }

    // Context reconstruction before any provider call. A safety-critical budget failure ends the
    // new attempt cleanly and leaves the task Ready; it never dispatches truncated context.
    let package = store
        .continuation(&task_snapshot.id)?
        .ok_or(ContinuationFlowError::Blocked(vec![
            ContinuationBlockCode::TaskNotFound,
        ]))?;
    let wait = match &event.waiting_id {
        Some(wait_id) => store.load_wait(wait_id)?,
        None => None,
    };
    let context = match build_resumed_context(
        &package,
        &event,
        wait.as_ref()
            .and_then(|wait| wait.last_observation.as_deref()),
        options.context_budget_tokens,
    ) {
        Ok(context) => context,
        Err(error) => {
            finish_prepared_attempt_failed(
                store,
                &attempt_id,
                "continuation_context_budget_insufficient",
                now,
            );
            let code = match &error {
                ContinuationFlowError::Blocked(blocks) if !blocks.is_empty() => blocks[0],
                _ => ContinuationBlockCode::ContextBudgetInsufficient,
            };
            let _ = block_decision(
                store,
                &decision,
                ContinuationBlockCode::ContextBudgetInsufficient,
                None,
                now,
            );
            return Err(ContinuationFlowError::Blocked(vec![code]));
        }
    };
    let prompt_tokens = context.estimated_tokens;
    let reservation_tokens = prompt_tokens.saturating_add(options.output_tokens);

    // Revalidate every mandatory condition immediately before dispatch.
    let mut blocks =
        pre_dispatch_blockers(store, request, &decision, &request.event_id, &attempt_id);
    if let Ok(again) = resolve_binding(catalog, request) {
        if again != resolved {
            blocks.push(ContinuationBlockCode::ProviderBindingChanged);
        }
    } else {
        blocks.push(ContinuationBlockCode::ProviderBindingChanged);
    }
    if blocks.is_empty()
        && let Err(code) = gate.revalidate(request, &resolved, &task_snapshot)
    {
        blocks.push(code);
    }
    if blocks.is_empty()
        && let Some(ceiling) = request.cost_ceiling_tokens
        && reservation_tokens > ceiling
    {
        blocks.push(ContinuationBlockCode::CostCeilingExceeded);
    }
    if !blocks.is_empty() {
        let primary = blocks[0];
        finish_prepared_attempt_failed(store, &attempt_id, primary.code(), now);
        let _ = block_decision(store, &decision, primary, None, now);
        return Err(ContinuationFlowError::Blocked(blocks));
    }

    // Local inference admission uses the one shared ResourceCoordinator; a remote binding holds
    // no local reservation. Unknown demand never becomes a silent zero reservation.
    let mut lease = None;
    if resolved.local {
        let Some(profile) = catalog
            .models
            .iter()
            .find(|profile| profile.id == request.model_id)
        else {
            finish_prepared_attempt_failed(store, &attempt_id, "provider_binding_changed", now);
            let _ = block_decision(
                store,
                &decision,
                ContinuationBlockCode::ProviderBindingChanged,
                None,
                now,
            );
            return Err(ContinuationFlowError::Blocked(vec![
                ContinuationBlockCode::ProviderBindingChanged,
            ]));
        };
        let demand = estimate_local_demand(profile, snapshot);
        if !demand.quantified() {
            finish_prepared_attempt_failed(store, &attempt_id, "resource_demand_unknown", now);
            let _ = block_decision(
                store,
                &decision,
                ContinuationBlockCode::ResourceAdmissionFailed,
                Some("resource_demand_unknown"),
                now,
            );
            return Err(ContinuationFlowError::Blocked(vec![
                ContinuationBlockCode::ResourceAdmissionFailed,
            ]));
        }
        let mut reservation = base_reservation_request(
            &resolved.connection_id,
            &request.provider_id,
            resolved.kind.label(),
            &resolved.provider_model,
            now.max(1) as u64,
            &demand,
        );
        reservation.agent = task_snapshot.responsible_agent_id.clone();
        reservation.workload_id = Some(format!("continuation-attempt:{attempt_id}"));
        match admit_local(
            coordinator,
            snapshot,
            demand,
            reservation,
            now.max(1) as u64,
        ) {
            LocalAdmission::Admitted(admitted) => lease = Some(admitted),
            LocalAdmission::Blocked { .. } => {
                finish_prepared_attempt_failed(
                    store,
                    &attempt_id,
                    "resource_admission_failed",
                    now,
                );
                let _ = block_decision(
                    store,
                    &decision,
                    ContinuationBlockCode::ResourceAdmissionFailed,
                    Some("local_resource_blocked"),
                    now,
                );
                return Err(ContinuationFlowError::Blocked(vec![
                    ContinuationBlockCode::ResourceAdmissionFailed,
                ]));
            }
        }
    }

    // Quota admission/reservation through the existing Dispatcher; the ledger lock is held only
    // for admit and settle, never across provider generation.
    let mut dispatch_request = DispatchRequest::new(
        format!("continuation:{}", decision.id),
        request.model_id.clone(),
        vec![Message::user(context.prompt.clone())],
        prompt_tokens,
        options.output_tokens,
    );
    dispatch_request.allow_remote = !resolved.local;
    let admitted = {
        let mut guard = ledger
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match dispatcher.admit(catalog, &mut guard, &dispatch_request, now) {
            Ok(admitted) => admitted,
            Err(outcome) => {
                drop(guard);
                if let Some(lease) = lease.take() {
                    lease.release(now.max(1) as u64);
                }
                finish_prepared_attempt_failed(
                    store,
                    &attempt_id,
                    "quota_or_cost_admission_refused",
                    now,
                );
                let _ = block_decision(
                    store,
                    &decision,
                    ContinuationBlockCode::CostCeilingExceeded,
                    Some(&format!("admission_refused:{}", outcome_code(&outcome))),
                    now,
                );
                return Err(ContinuationFlowError::Blocked(vec![
                    ContinuationBlockCode::CostCeilingExceeded,
                ]));
            }
        }
    };
    // Recheck the live local reservation immediately before the provider request.
    if let Some(live) = lease.take() {
        match live.recheck_before_dispatch(snapshot) {
            Ok(checked) => lease = Some(checked),
            Err((_block, live)) => {
                let _ = live;
                finish_prepared_attempt_failed(
                    store,
                    &attempt_id,
                    "resource_admission_recheck_failed",
                    now,
                );
                let _ = block_decision(
                    store,
                    &decision,
                    ContinuationBlockCode::ResourceAdmissionFailed,
                    Some("reservation_recheck_failed"),
                    now,
                );
                // Return the reserved quota without calling the provider.
                let mut guard = ledger
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let _ = guard.abandon(&dispatch_request.request_id);
                return Err(ContinuationFlowError::Blocked(vec![
                    ContinuationBlockCode::ResourceAdmissionFailed,
                ]));
            }
        }
    }
    // Last possible refusal point: re-read the event and task after admission. If anything changed
    // (cancellation, revision, revocation, event fence), abandon the reservation and release the
    // lease without sending a provider request.
    let final_blocks =
        pre_dispatch_blockers(store, request, &decision, &request.event_id, &attempt_id);
    let final_gate = gate.revalidate(request, &resolved, &task_snapshot);
    let final_refusal = final_blocks.first().copied().or_else(|| final_gate.err());
    if let Some(code) = final_refusal {
        if let Some(lease) = lease.take() {
            lease.release(now.max(1) as u64);
        }
        {
            let mut guard = ledger
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = guard.abandon(&dispatch_request.request_id);
        }
        finish_prepared_attempt_failed(store, &attempt_id, code.code(), now);
        let _ = block_decision(store, &decision, code, Some("refused_before_dispatch"), now);
        return Err(ContinuationFlowError::Blocked(vec![code]));
    }

    // Durable boundary: after this commit the provider request may have been sent; a crash or
    // missing response is `uncertain` and is never replayed automatically.
    let expected_revision = decision.record_revision;
    let mut dispatched = decision.clone();
    dispatched.transition(
        ContinuationDecisionState::Dispatched,
        None,
        Some("provider_request_sent".into()),
        now,
    );
    if let Err(error) = store.update_continuation_decision(&dispatched, expected_revision) {
        if let Some(lease) = lease.take() {
            lease.release(now.max(1) as u64);
        }
        {
            let mut guard = ledger
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = guard.abandon(&dispatch_request.request_id);
        }
        finish_prepared_attempt_failed(store, &attempt_id, "dispatch_claim_failed", now);
        return Err(ContinuationFlowError::Task(error));
    }
    decision = dispatched;

    let executed = dispatcher.execute(&admitted, &mut |resolved, chat| {
        dispatcher.backend().chat(resolved, chat)
    });
    let outcome = {
        let mut guard = ledger
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        dispatcher.settle(&mut guard, admitted, executed)
    };
    if let Some(lease) = lease.take() {
        lease.release(now.max(1) as u64);
    }

    match outcome {
        DispatchOutcome::Answered { reply, receipt } => {
            let summary = safe_summary(&reply.content, 400);
            let checkpoint = CheckpointReference {
                id: format!("checkpoint:continuation:{}", decision.id),
                kind: "continuation_turn".into(),
                summary: safe_summary(&reply.content, 160),
                created_at: now,
            };
            let _ = store.record_checkpoint(&task_snapshot.id, &attempt_id, &checkpoint, now);
            let _ = store.finish_attempt(
                &attempt_id,
                AttemptState::Completed,
                Some("continuation_turn_completed"),
                now,
            );
            append_activity(
                store,
                &decision,
                "continuation_completed",
                "workplace.activity.continuation_completed",
                &format!(
                    "provider={}; model={}; charged={:?}",
                    request.provider_id, request.model_id, receipt.charged
                ),
                now,
            );
            let final_decision = finish_decision(
                store,
                &decision.id,
                ContinuationDecisionState::Completed,
                None,
                Some("answered".into()),
                now,
            )?;
            Ok(ContinuationDispatchOutcome {
                decision: final_decision,
                status: "completed".into(),
                attempt_id: Some(attempt_id),
                reply_summary: Some(summary),
                context: Some(context),
                charged_tokens: receipt.charged,
                refusal: None,
                idempotent: false,
            })
        }
        DispatchOutcome::RateLimited { receipt, .. } => {
            let _ = store.finish_attempt(
                &attempt_id,
                AttemptState::Failed,
                Some("provider_rate_limited"),
                now,
            );
            append_activity(
                store,
                &decision,
                "continuation_failed",
                "workplace.activity.continuation_failed",
                "reason=provider_rate_limited; no_usage",
                now,
            );
            let final_decision = finish_decision(
                store,
                &decision.id,
                ContinuationDecisionState::Failed,
                Some("provider_rate_limited".into()),
                Some("rate_limited".into()),
                now,
            )?;
            let _ = receipt;
            Ok(ContinuationDispatchOutcome {
                decision: final_decision,
                status: "failed".into(),
                attempt_id: Some(attempt_id),
                reply_summary: None,
                context: Some(context),
                charged_tokens: Some(0),
                refusal: None,
                idempotent: false,
            })
        }
        DispatchOutcome::Failed {
            error, transport, ..
        } => {
            let connection_failure = transport == Some(rc_llm::http::HttpErrorKind::Connection);
            let state = if connection_failure {
                ContinuationDecisionState::Failed
            } else {
                ContinuationDecisionState::Uncertain
            };
            let attempt_state = if connection_failure {
                AttemptState::Failed
            } else {
                AttemptState::Unknown
            };
            let reason = if connection_failure {
                "provider_connection_failed"
            } else {
                "provider_outcome_uncertain"
            };
            let _ = store.finish_attempt(&attempt_id, attempt_state, Some(reason), now);
            append_activity(
                store,
                &decision,
                if connection_failure {
                    "continuation_failed"
                } else {
                    "continuation_uncertain"
                },
                if connection_failure {
                    "workplace.activity.continuation_failed"
                } else {
                    "workplace.activity.continuation_uncertain"
                },
                &format!("reason={reason}; error_kind={}", safe_summary(&error, 80)),
                now,
            );
            let final_decision = finish_decision(
                store,
                &decision.id,
                state,
                Some(reason.into()),
                Some(if connection_failure {
                    "connection_failed".into()
                } else {
                    "uncertain_provider_outcome".into()
                }),
                now,
            )?;
            Ok(ContinuationDispatchOutcome {
                decision: final_decision,
                status: if connection_failure {
                    "failed".into()
                } else {
                    "uncertain".into()
                },
                attempt_id: Some(attempt_id),
                reply_summary: None,
                context: Some(context),
                charged_tokens: None,
                refusal: None,
                idempotent: false,
            })
        }
        other => {
            let _ = store.finish_attempt(
                &attempt_id,
                AttemptState::Failed,
                Some("dispatch_failed"),
                now,
            );
            let code = match other {
                DispatchOutcome::Refused { .. } | DispatchOutcome::Unresolvable { .. } => {
                    ContinuationBlockCode::CostCeilingExceeded
                }
                DispatchOutcome::InvalidGeneration { .. } => {
                    ContinuationBlockCode::ContextBudgetInsufficient
                }
                DispatchOutcome::NotReserved { .. } | DispatchOutcome::NotPersisted { .. } => {
                    ContinuationBlockCode::ResourceAdmissionFailed
                }
                _ => ContinuationBlockCode::ResourceAdmissionFailed,
            };
            let final_decision = finish_decision(
                store,
                &decision.id,
                ContinuationDecisionState::Failed,
                Some(code.code().into()),
                Some(outcome_code(&other).into()),
                now,
            )?;
            append_activity(
                store,
                &decision,
                "continuation_failed",
                "workplace.activity.continuation_failed",
                &format!("reason={}", code.code()),
                now,
            );
            Ok(ContinuationDispatchOutcome {
                decision: final_decision,
                status: "failed".into(),
                attempt_id: Some(attempt_id),
                reply_summary: None,
                context: Some(context),
                charged_tokens: None,
                refusal: Some(code),
                idempotent: false,
            })
        }
    }
}

fn outcome_code(outcome: &DispatchOutcome) -> String {
    match outcome {
        DispatchOutcome::Answered { .. } => "answered".into(),
        DispatchOutcome::Refused { refusal } => format!("refused:{refusal}"),
        DispatchOutcome::Unresolvable { error } => format!("unresolvable:{error}"),
        DispatchOutcome::InvalidGeneration { .. } => "invalid_generation".into(),
        DispatchOutcome::NotReserved { .. } => "not_reserved".into(),
        DispatchOutcome::NotPersisted { .. } => "not_persisted".into(),
        DispatchOutcome::RateLimited { .. } => "rate_limited".into(),
        DispatchOutcome::Failed { .. } => "failed".into(),
    }
}

/// Build the owner-review provider plan from the current catalogue and live gate facts. No live
/// provider request is made.
pub fn build_provider_plan(
    catalog: &ModelCatalog,
    model_id: &str,
    credential_status: &str,
    workspace_available: bool,
    package_bytes: usize,
    output_tokens: u64,
) -> Result<ContinuationProviderPlan, ContinuationBlockCode> {
    let resolved = providers::resolve(catalog, model_id)
        .map_err(|_| ContinuationBlockCode::ProviderBindingChanged)?;
    let profile = catalog
        .models
        .iter()
        .find(|profile| profile.id == model_id)
        .ok_or(ContinuationBlockCode::ProviderBindingChanged)?;
    let estimated_prompt = (package_bytes as u64).div_ceil(4).saturating_add(96);
    let estimated_reservation_tokens = estimated_prompt.saturating_add(output_tokens);
    let (ram, vram) = if resolved.local {
        let snapshot = ResourceSnapshot::measure();
        let demand = estimate_local_demand(profile, &snapshot);
        (demand.ram_bytes, demand.vram_bytes)
    } else {
        (None, None)
    };
    let privacy_summary = if resolved.local {
        "Runs on this computer; no remote disclosure of task context or evidence.".to_string()
    } else {
        format!(
            "Sends the reconstructed task context to the remote provider “{}” ({}); requires explicit disclosure authorization.",
            resolved.kind.label(),
            resolved.connection_id
        )
    };
    let cost_summary = if resolved.quota_ids.is_empty() {
        "No configured token quota; provider billing rules still apply.".to_string()
    } else {
        format!(
            "Uses configured quota pool(s): {}; this approval estimates {} reserved tokens.",
            resolved.quota_ids.join(", "),
            estimated_reservation_tokens
        )
    };
    Ok(ContinuationProviderPlan {
        provider_id: resolved.kind.label().to_string(),
        connection_id: resolved.connection_id.clone(),
        model_id: model_id.to_string(),
        local: resolved.local,
        estimated_reservation_tokens,
        estimated_ram_bytes: ram,
        estimated_vram_bytes: vram,
        privacy_summary,
        cost_summary,
        credential_status: credential_status.to_string(),
        workspace_available,
    })
}

#[cfg(test)]
mod tests;
