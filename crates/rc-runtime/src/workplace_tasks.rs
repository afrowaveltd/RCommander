//! Read-only operational Workplace projections over the durable task store (Milestone 2E.2).
//!
//! Every value here is derived from authoritative records (`TaskStore` and, for related
//! proposals, `ProposalStore`). No counters, agent presence or progress are invented: an agent
//! without a confirmed running attempt is never shown as actively working, and background
//! operations report honestly when observation is unavailable. All queries are bounded.

use crate::durable_proposals::{ProposalQuery, ProposalStore, ProposalSummary};
use crate::durable_tasks::{
    ActivityFilter, AttemptRecord, AttemptState, DurableTaskRecord, EvidenceReference,
    ResultReference, TaskActivityEvent, TaskQuery, TaskState, TaskStatistics, TaskStore, WaitKind,
    WaitingConditionRecord, WaitingConditionState,
};
use crate::session_store::StorageError;
use crate::task_continuation::ContinuationPackage;
use crate::task_events::{
    ContinuationDeliveryState, ContinuationEventCategory, ContinuationEventQuery,
    ContinuationEventRecord,
};
use crate::workplace_view::WorkplaceProposalItem;
use serde::{Deserialize, Serialize};

pub const MAX_AGENTS: usize = 24;
pub const MAX_BACKGROUND_TABS: usize = 24;
pub const MAX_TASK_PAGE: usize = 50;
pub const MAX_DETAIL_ATTEMPTS: usize = 16;
pub const MAX_DETAIL_REVISIONS: usize = 8;
pub const MAX_DETAIL_WAITS: usize = 12;
pub const MAX_DETAIL_EVIDENCE: usize = 8;
pub const MAX_DETAIL_PROPOSALS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceAgentSummary {
    pub agent_id: String,
    /// Short display name derived from the logical agent id (never invented persona data).
    pub display_name: String,
    /// Deterministic fallback avatar seed (stable across restarts).
    pub avatar_seed: u8,
    /// Localization key for the visual state (`working`, `waiting`, `needs_owner`, `idle`).
    pub state_key: String,
    pub state_code: String,
    pub active_task_count: usize,
    pub waiting_task_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_confirmed_activity_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_confirmed_activity_summary_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_confirmed_activity_detail: Option<String>,
    /// True only when a confirmed running attempt exists for this agent right now.
    pub has_confirmed_running_operation: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_task_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceTaskCard {
    pub id: String,
    pub title: String,
    pub objective: String,
    pub state: TaskState,
    pub state_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responsible_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    pub current_revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_reason_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_next_action: Option<String>,
    pub recovery_state: String,
    #[serde(default)]
    pub requires_attention: bool,
    #[serde(default)]
    pub child_count: usize,
    pub updated_at: i64,
}

impl WorkplaceTaskCard {
    pub fn from_record(task: &DurableTaskRecord, child_count: usize) -> Self {
        let requires_attention = matches!(
            task.state,
            TaskState::AwaitingOwner | TaskState::Blocked | TaskState::Unknown
        ) || matches!(
            task.recovery_state,
            crate::durable_tasks::TaskRecoveryState::ReconcileRequired
                | crate::durable_tasks::TaskRecoveryState::Uncertain
        );
        Self {
            id: task.id.clone(),
            title: task.title.clone(),
            objective: task.objective.clone(),
            state: task.state,
            state_key: task.state.label_key().to_string(),
            responsible_agent_id: task.responsible_agent_id.clone(),
            requester_id: task.requester_id.clone(),
            parent_task_id: task.parent_task_id.clone(),
            current_revision: task.current_revision,
            current_attempt_id: task.current_attempt_id.clone(),
            waiting_reason_code: task.waiting_reason_code.clone(),
            required_next_action: task.required_next_action.clone(),
            recovery_state: task.recovery_state.code().to_string(),
            requires_attention,
            child_count,
            updated_at: task.updated_at,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceTaskPage {
    pub items: Vec<WorkplaceTaskCard>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceActivityItem {
    pub id: i64,
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub kind: String,
    /// Confirmed state changes are separated from descriptive status messages.
    pub confirmed: bool,
    pub summary_key: String,
    pub detail: String,
}

impl WorkplaceActivityItem {
    pub fn from_event(event: &TaskActivityEvent) -> Self {
        Self {
            id: event.id,
            at: event.at,
            task_id: event.task_id.clone(),
            attempt_id: event.attempt_id.clone(),
            agent_id: event.agent_id.clone(),
            kind: event.kind.clone(),
            confirmed: event.confirmed,
            summary_key: event.summary_code.clone(),
            detail: event.detail.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceActivityPage {
    pub items: Vec<WorkplaceActivityItem>,
    pub next_before_id: Option<i64>,
    pub has_more: bool,
}

/// Owner-facing lifecycle of one observed background operation in the Workplace (Milestone 2E.4).
/// These states are presentation projections only; durable truth stays in the waiting condition,
/// continuation events and continuation decisions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkplaceLifecycleState {
    #[default]
    Waiting,
    ObservationActive,
    ObservationUnavailable,
    ResultAvailable,
    AwaitingAcknowledgement,
    AwaitingOwnerDecision,
    ReadyForContinuation,
    ContinuationBlocked,
    ReconciliationRequired,
    Continued,
    Superseded,
}

impl WorkplaceLifecycleState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::ObservationActive => "observation_active",
            Self::ObservationUnavailable => "observation_unavailable",
            Self::ResultAvailable => "result_available",
            Self::AwaitingAcknowledgement => "awaiting_acknowledgement",
            Self::AwaitingOwnerDecision => "awaiting_owner_decision",
            Self::ReadyForContinuation => "ready_for_continuation",
            Self::ContinuationBlocked => "continuation_blocked",
            Self::ReconciliationRequired => "reconciliation_required",
            Self::Continued => "continued",
            Self::Superseded => "superseded",
        }
    }
    pub fn label_key(self) -> String {
        format!("workplace.lifecycle.{}", self.code())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceBackgroundOperation {
    /// Stable identity of the waiting condition that observes this operation.
    pub id: String,
    pub title: String,
    pub kind: WaitKind,
    pub kind_key: String,
    #[serde(default)]
    pub lifecycle: WorkplaceLifecycleState,
    pub lifecycle_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiator_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    pub state: WaitingConditionState,
    pub state_key: String,
    pub result_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_id: Option<String>,
    pub attention_required: bool,
    pub observation_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_observed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounded_output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_note_key: Option<String>,
    pub started_at: i64,
    #[serde(default)]
    pub elapsed_seconds: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<i64>,
    #[serde(default)]
    pub automatic_observation: bool,
    #[serde(default)]
    pub result_acknowledged: bool,
    #[serde(default)]
    pub requires_reconciliation: bool,
    #[serde(default)]
    pub owner_intervention_required: bool,
    pub can_stop_observation: bool,
    pub can_cancel_task: bool,
    pub can_terminate_external_operation: bool,
}

impl WorkplaceBackgroundOperation {
    pub fn from_wait(
        wait: &WaitingConditionRecord,
        task: Option<&DurableTaskRecord>,
        events: &[ContinuationEventRecord],
        now: i64,
    ) -> Self {
        let initiator = wait
            .attempt_agent_id
            .clone()
            .or_else(|| task.and_then(|task| task.responsible_agent_id.clone()));
        let observation_available = wait.automatic_observation
            && wait.state == WaitingConditionState::Active
            && !matches!(
                wait.event_source,
                crate::durable_tasks::WaitEventSource::Manual { .. }
            );
        detail_wait(wait, task, initiator, observation_available, events, now)
    }
}

fn detail_wait(
    wait: &WaitingConditionRecord,
    task: Option<&DurableTaskRecord>,
    initiator: Option<String>,
    observation_available: bool,
    events: &[ContinuationEventRecord],
    now: i64,
) -> WorkplaceBackgroundOperation {
    let latest_event = events.first();
    let satisfied_event = events
        .iter()
        .find(|event| event.category == ContinuationEventCategory::WaitSatisfied);
    let result_available =
        wait.state == WaitingConditionState::Satisfied && satisfied_event.is_some();
    let result_id = satisfied_event.and_then(|event| event.evidence_refs.first().cloned());
    let result_acknowledged = satisfied_event
        .is_some_and(|event| event.delivery_state == ContinuationDeliveryState::Acknowledged);
    let requires_reconciliation = latest_event.is_some_and(|event| event.requires_reconciliation)
        || (wait.state == WaitingConditionState::ObservationUnavailable
            && events.iter().any(|event| event.requires_reconciliation));
    let attention_required = wait.resumption_requires_owner
        || matches!(
            wait.kind,
            WaitKind::OwnerApproval | WaitKind::ManualIntervention
        )
        || matches!(
            wait.state,
            WaitingConditionState::ObservationUnavailable
                | WaitingConditionState::TimedOut
                | WaitingConditionState::Failed
        )
        || requires_reconciliation;
    let observation_note_key = if observation_available {
        None
    } else if wait.state == WaitingConditionState::ObservationUnavailable {
        Some("workplace.background.observation_unavailable_after_restart".to_string())
    } else if !wait.automatic_observation {
        Some("workplace.background.manual_observation".to_string())
    } else {
        Some("workplace.background.observation_unavailable".to_string())
    };
    let lifecycle = base_lifecycle(
        wait,
        events.first(),
        observation_available,
        result_available,
    );
    WorkplaceBackgroundOperation {
        id: wait.id.clone(),
        title: wait.awaited.clone(),
        kind: wait.kind,
        kind_key: wait.kind.label_key().to_string(),
        lifecycle,
        lifecycle_key: lifecycle.label_key(),
        initiator_agent_id: initiator,
        task_id: Some(wait.task_id.clone()),
        task_title: task.map(|task| task.title.clone()),
        state: wait.state,
        state_key: wait.state.label_key().to_string(),
        result_available,
        result_id,
        attention_required,
        observation_available,
        last_observed_at: wait.last_observed_at,
        bounded_output: wait.last_observation.clone().map(|text| clip(&text, 200)),
        observation_note_key,
        started_at: wait.started_at,
        elapsed_seconds: now.saturating_sub(wait.started_at).max(0),
        next_check_at: wait.next_due_at.or(wait.next_check_at),
        deadline_at: wait.deadline_at,
        automatic_observation: wait.automatic_observation,
        result_acknowledged,
        requires_reconciliation,
        owner_intervention_required: attention_required,
        can_stop_observation: wait.cancellation.can_stop_observation,
        can_cancel_task: wait.cancellation.can_cancel_task,
        can_terminate_external_operation: wait.cancellation.can_terminate_external_operation,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceAttemptItem {
    pub id: String,
    pub task_revision: u32,
    pub responsible_agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    pub state: AttemptState,
    pub state_key: String,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    pub last_activity_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub termination_reason: Option<String>,
    pub recovery_state: String,
}

impl WorkplaceAttemptItem {
    pub fn from_attempt(attempt: &AttemptRecord) -> Self {
        Self {
            id: attempt.id.clone(),
            task_revision: attempt.task_revision,
            responsible_agent_id: attempt.responsible_agent_id.clone(),
            provider_id: attempt.provider_id.clone(),
            model_id: attempt.model_id.clone(),
            environment: attempt.environment.clone(),
            state: attempt.state,
            state_key: attempt.state.label_key().to_string(),
            started_at: attempt.started_at,
            completed_at: attempt.completed_at,
            last_activity_at: attempt.last_activity_at,
            checkpoint_summary: attempt
                .checkpoint
                .as_ref()
                .map(|checkpoint| clip(&checkpoint.summary, 200)),
            termination_reason: attempt.termination_reason.clone(),
            recovery_state: attempt.recovery_state.code().to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceRevisionItem {
    pub revision: u32,
    pub title: String,
    pub objective: String,
    pub scope: String,
    pub exclusions: Vec<String>,
    pub acceptance_criteria: Vec<String>,
    pub created_at: i64,
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceChildItem {
    pub id: String,
    pub title: String,
    pub state: TaskState,
    pub state_key: String,
    pub responsible_agent_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceWaitItem {
    pub id: String,
    pub kind: WaitKind,
    pub kind_key: String,
    pub awaited: String,
    pub state: WaitingConditionState,
    pub state_key: String,
    pub automatic_observation: bool,
    pub resumption_requires_owner: bool,
    pub last_observed_at: Option<i64>,
    pub last_observation: Option<String>,
    pub next_check_at: Option<i64>,
    pub deadline_at: Option<i64>,
    pub started_at: i64,
    #[serde(default)]
    pub elapsed_seconds: i64,
    #[serde(default)]
    pub result_available: bool,
    #[serde(default)]
    pub result_acknowledged: bool,
    #[serde(default)]
    pub requires_reconciliation: bool,
}

impl WorkplaceWaitItem {
    pub fn from_wait(
        wait: &WaitingConditionRecord,
        events: &[ContinuationEventRecord],
        now: i64,
    ) -> Self {
        let satisfied_event = events
            .iter()
            .find(|event| event.category == ContinuationEventCategory::WaitSatisfied);
        let latest_event = events.first();
        Self {
            id: wait.id.clone(),
            kind: wait.kind,
            kind_key: wait.kind.label_key().to_string(),
            awaited: wait.awaited.clone(),
            state: wait.state,
            state_key: wait.state.label_key().to_string(),
            automatic_observation: wait.automatic_observation,
            resumption_requires_owner: wait.resumption_requires_owner,
            last_observed_at: wait.last_observed_at,
            last_observation: wait.last_observation.clone(),
            next_check_at: wait.next_due_at.or(wait.next_check_at),
            deadline_at: wait.deadline_at,
            started_at: wait.started_at,
            elapsed_seconds: now.saturating_sub(wait.started_at).max(0),
            result_available: wait.state == WaitingConditionState::Satisfied
                && satisfied_event.is_some(),
            result_acknowledged: satisfied_event.is_some_and(|event| {
                event.delivery_state == ContinuationDeliveryState::Acknowledged
            }),
            requires_reconciliation: latest_event
                .is_some_and(|event| event.requires_reconciliation)
                || (wait.state == WaitingConditionState::ObservationUnavailable
                    && events.iter().any(|event| event.requires_reconciliation)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceTaskDetail {
    pub task: WorkplaceTaskCard,
    pub revisions: Vec<WorkplaceRevisionItem>,
    pub attempts: Vec<WorkplaceAttemptItem>,
    pub children: Vec<WorkplaceChildItem>,
    pub waits: Vec<WorkplaceWaitItem>,
    pub evidence: Vec<EvidenceReference>,
    pub proposals: Vec<WorkplaceProposalItem>,
    pub continuation: ContinuationPackage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_checkpoint_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_result_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_result_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_proposal_links: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceAgentDetail {
    pub summary: WorkplaceAgentSummary,
    pub tasks: Vec<WorkplaceTaskCard>,
    pub recent_activity: Vec<WorkplaceActivityItem>,
    pub waiting_conditions: Vec<WorkplaceWaitItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_result_summary: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceBackgroundDetail {
    pub operation: WorkplaceBackgroundOperation,
    pub lifecycle: WorkplaceLifecycleState,
    pub lifecycle_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_event_category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_event_delivery: Option<String>,
    #[serde(default)]
    pub latest_event_fenced: bool,
    pub can_acknowledge_event: bool,
    pub can_dismiss_event: bool,
    pub continuation_blockers: Vec<crate::task_continuation_flow::ContinuationBlockCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_decision_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_state: Option<TaskState>,
    pub automatic_observation: bool,
    pub resumption_requires_owner: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_observation_detail: Option<String>,
    pub can_stop_observation: bool,
    pub can_cancel_task: bool,
    pub can_terminate_external_operation: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkplaceOverview {
    pub agents: Vec<WorkplaceAgentSummary>,
    pub background: Vec<WorkplaceBackgroundOperation>,
    pub tasks: WorkplaceTaskPage,
    pub statistics: TaskStatistics,
    pub generated_at: i64,
}

/// Read-only service. `tasks` is the authoritative durable task store; `proposals` is optional
/// and used only to attach the existing 2E.1 proposal summaries for navigation.
pub struct WorkplaceOperationalService<'a> {
    tasks: &'a dyn TaskStore,
    proposals: Option<&'a dyn ProposalStore>,
    now: i64,
}

impl<'a> WorkplaceOperationalService<'a> {
    pub fn new(
        tasks: &'a dyn TaskStore,
        proposals: Option<&'a dyn ProposalStore>,
        now: i64,
    ) -> Self {
        Self {
            tasks,
            proposals,
            now,
        }
    }

    pub fn now(&self) -> i64 {
        self.now
    }

    /// Bounded overview for the default Workplace view.
    pub fn overview(&self, limit: usize) -> Result<WorkplaceOverview, StorageError> {
        let limit = limit.clamp(1, MAX_TASK_PAGE);
        let tasks = self.tasks.list_tasks(&TaskQuery {
            limit,
            ..Default::default()
        })?;
        let statistics = self.tasks.statistics()?;
        let agents = self.agents()?;
        let background = self.background_operations(MAX_BACKGROUND_TABS)?;
        let items = tasks
            .tasks
            .iter()
            .map(|task| {
                let children = self
                    .tasks
                    .list_children(&task.id)
                    .map(|c| c.len())
                    .unwrap_or(0);
                WorkplaceTaskCard::from_record(task, children)
            })
            .collect();
        Ok(WorkplaceOverview {
            agents,
            background,
            tasks: WorkplaceTaskPage {
                items,
                next_cursor: tasks.next_cursor,
                has_more: tasks.has_more,
            },
            statistics,
            generated_at: self.now,
        })
    }

    pub fn task_page(
        &self,
        state: Option<TaskState>,
        agent_id: Option<&str>,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<WorkplaceTaskPage, StorageError> {
        let page = self.tasks.list_tasks(&TaskQuery {
            state,
            responsible_agent_id: agent_id.map(str::to_string),
            cursor: cursor.map(str::to_string),
            limit: limit.clamp(1, MAX_TASK_PAGE),
            ..Default::default()
        })?;
        let items = page
            .tasks
            .iter()
            .map(|task| {
                let children = self
                    .tasks
                    .list_children(&task.id)
                    .map(|c| c.len())
                    .unwrap_or(0);
                WorkplaceTaskCard::from_record(task, children)
            })
            .collect();
        Ok(WorkplaceTaskPage {
            items,
            next_cursor: page.next_cursor,
            has_more: page.has_more,
        })
    }

    pub fn activity(
        &self,
        agent_id: Option<&str>,
        task_id: Option<&str>,
        kind: Option<&str>,
        before_id: Option<i64>,
        limit: usize,
    ) -> Result<WorkplaceActivityPage, StorageError> {
        let page = self.tasks.list_activity(&ActivityFilter {
            task_id: task_id.map(str::to_string),
            agent_id: agent_id.map(str::to_string),
            kind: kind.map(str::to_string),
            before_id,
            limit: limit.clamp(1, 100),
        })?;
        Ok(WorkplaceActivityPage {
            items: page
                .events
                .iter()
                .map(WorkplaceActivityItem::from_event)
                .collect(),
            next_before_id: page.next_before_id,
            has_more: page.has_more,
        })
    }

    pub fn agents(&self) -> Result<Vec<WorkplaceAgentSummary>, StorageError> {
        let page = self.tasks.list_tasks(&TaskQuery {
            limit: 200,
            ..Default::default()
        })?;
        let waits = self.tasks.active_waits(200)?;
        let mut task_by_id = std::collections::BTreeMap::new();
        for task in &page.tasks {
            task_by_id.insert(task.id.clone(), task.clone());
        }
        let mut agent_ids: Vec<String> = Vec::new();
        for task in &page.tasks {
            if let Some(agent) = &task.responsible_agent_id
                && !agent.trim().is_empty()
                && !agent_ids.contains(agent)
            {
                agent_ids.push(agent.clone());
            }
        }
        for wait in &waits {
            if let Some(agent) = &wait.attempt_agent_id
                && !agent.trim().is_empty()
                && !agent_ids.contains(agent)
            {
                agent_ids.push(agent.clone());
            }
        }
        // Agents preparing repair proposals also appear (without invented activity).
        if let Some(proposals) = self.proposals
            && let Ok(proposal_page) = proposals.query(&ProposalQuery {
                awaiting_owner: true,
                limit: 50,
                ..Default::default()
            })
        {
            for summary in &proposal_page.summaries {
                let agent = summary.preparing_agent_id.clone();
                if !agent.trim().is_empty() && !agent_ids.contains(&agent) {
                    agent_ids.push(agent);
                }
            }
        }
        let mut summaries = Vec::new();
        for agent_id in agent_ids.into_iter().take(MAX_AGENTS) {
            summaries.push(self.agent_summary(&agent_id, &page.tasks, &waits));
        }
        summaries.sort_by(|left, right| {
            right
                .has_confirmed_running_operation
                .cmp(&left.has_confirmed_running_operation)
                .then_with(|| right.waiting_task_count.cmp(&left.waiting_task_count))
                .then_with(|| {
                    right
                        .last_confirmed_activity_at
                        .cmp(&left.last_confirmed_activity_at)
                })
                .then_with(|| left.agent_id.cmp(&right.agent_id))
        });
        Ok(summaries)
    }

    fn agent_summary(
        &self,
        agent_id: &str,
        tasks: &[DurableTaskRecord],
        waits: &[WaitingConditionRecord],
    ) -> WorkplaceAgentSummary {
        let mut active_task_count = 0usize;
        let mut waiting_task_count = 0usize;
        let mut has_running = false;
        let mut needs_owner = false;
        let mut serving_model_id = None;
        let mut provider_id = None;
        let mut related_task_ids = Vec::new();
        for task in tasks {
            if task.responsible_agent_id.as_deref() != Some(agent_id) {
                continue;
            }
            if related_task_ids.len() < 4 {
                related_task_ids.push(task.id.clone());
            }
            match task.state {
                TaskState::Running => {
                    active_task_count += 1;
                    if let Some(attempt_id) = &task.current_attempt_id
                        && let Ok(attempts) = self.tasks.list_attempts(&task.id)
                        && let Some(attempt) = attempts.iter().find(|a| &a.id == attempt_id)
                        && !attempt.state.is_terminal()
                    {
                        has_running = true;
                        serving_model_id = attempt.model_id.clone();
                        provider_id = attempt.provider_id.clone();
                    }
                }
                TaskState::Waiting => {
                    waiting_task_count += 1;
                }
                TaskState::AwaitingOwner | TaskState::Blocked => {
                    needs_owner = true;
                }
                _ => {}
            }
        }
        if serving_model_id.is_none() {
            // Fall back to the most recent attempt with a recorded model (history, not activity).
            for task in tasks {
                if task.responsible_agent_id.as_deref() != Some(agent_id) {
                    continue;
                }
                if let Ok(attempts) = self.tasks.list_attempts(&task.id) {
                    for attempt in attempts.iter().rev() {
                        if serving_model_id.is_none() && attempt.model_id.is_some() {
                            serving_model_id = attempt.model_id.clone();
                            provider_id = attempt.provider_id.clone();
                        }
                    }
                }
            }
        }
        let (state_code, state_key) = if has_running {
            ("working", "workplace.agent.state.working")
        } else if needs_owner {
            ("needs_owner", "workplace.agent.state.needs_owner")
        } else if waiting_task_count > 0
            || waits.iter().any(|wait| {
                wait.attempt_agent_id.as_deref() == Some(agent_id)
                    && wait.state == WaitingConditionState::Active
            })
        {
            ("waiting", "workplace.agent.state.waiting")
        } else {
            ("idle", "workplace.agent.state.idle")
        };
        let mut last_confirmed_activity_at = None;
        let mut last_confirmed_activity_summary_key = None;
        let mut last_confirmed_activity_detail = None;
        if let Ok(history) = self.tasks.list_activity(&ActivityFilter {
            agent_id: Some(agent_id.to_string()),
            limit: 16,
            ..Default::default()
        }) && let Some(event) = history.events.iter().find(|event| event.confirmed)
        {
            last_confirmed_activity_at = Some(event.at);
            last_confirmed_activity_summary_key = Some(event.summary_code.clone());
            last_confirmed_activity_detail =
                Some(clip(&event.detail, 160)).filter(|text| !text.is_empty());
        }
        WorkplaceAgentSummary {
            agent_id: agent_id.to_string(),
            display_name: display_name(agent_id),
            avatar_seed: avatar_seed(agent_id),
            state_key: state_key.to_string(),
            state_code: state_code.to_string(),
            active_task_count,
            waiting_task_count,
            serving_model_id,
            provider_id,
            last_confirmed_activity_at,
            last_confirmed_activity_summary_key,
            last_confirmed_activity_detail,
            has_confirmed_running_operation: has_running,
            related_task_ids,
        }
    }

    pub fn background_operations(
        &self,
        limit: usize,
    ) -> Result<Vec<WorkplaceBackgroundOperation>, StorageError> {
        let limit = limit.clamp(1, MAX_BACKGROUND_TABS);
        let waits = self.tasks.recent_waits(limit)?;
        let mut operations = Vec::with_capacity(waits.len());
        for wait in &waits {
            let task = self.tasks.load_task(&wait.task_id)?;
            let events = self.wait_events(&wait.id)?;
            operations.push(WorkplaceBackgroundOperation::from_wait(
                wait,
                task.as_ref(),
                &events,
                self.now,
            ));
        }
        Ok(operations)
    }

    fn wait_events(&self, wait_id: &str) -> Result<Vec<ContinuationEventRecord>, StorageError> {
        self.tasks
            .list_continuation_events(&ContinuationEventQuery {
                waiting_id: Some(wait_id.to_string()),
                include_fenced: true,
                limit: 4,
                ..Default::default()
            })
    }

    pub fn task_detail(&self, task_id: &str) -> Result<Option<WorkplaceTaskDetail>, StorageError> {
        let Some(task) = self.tasks.load_task(task_id)? else {
            return Ok(None);
        };
        let children = self.tasks.list_children(task_id)?;
        let card = WorkplaceTaskCard::from_record(&task, children.len());
        let attempts = self.tasks.list_attempts(task_id)?;
        let revisions = self.tasks.list_revisions(task_id)?;
        let waits = self.tasks.list_waits(task_id).unwrap_or_default();
        let evidence = self.tasks.list_evidence(task_id, MAX_DETAIL_EVIDENCE)?;
        let links = self.tasks.list_proposal_links(task_id)?;
        let mut proposals = Vec::new();
        if let Some(proposals_store) = self.proposals {
            for (proposal_id, _) in links.iter().take(MAX_DETAIL_PROPOSALS) {
                if let Ok(Some(record)) = proposals_store.load(proposal_id) {
                    let summary = ProposalSummary::from_record(&record);
                    proposals.push(WorkplaceProposalItem::from_summary(&summary));
                }
            }
        }
        let continuation = match self.tasks.continuation(task_id) {
            Ok(Some(package)) => package,
            _ => {
                let evidence_total = self.tasks.count_evidence(task_id).ok();
                crate::task_continuation::build_continuation(
                    &task,
                    &revisions
                        .last()
                        .cloned()
                        .unwrap_or_else(|| empty_revision(&task)),
                    &attempts,
                    &waits,
                    &evidence,
                    evidence_total,
                    self.now,
                )
            }
        };
        Ok(Some(WorkplaceTaskDetail {
            task: card,
            revisions: revisions
                .iter()
                .rev()
                .take(MAX_DETAIL_REVISIONS)
                .map(|revision| WorkplaceRevisionItem {
                    revision: revision.revision,
                    title: revision.title.clone(),
                    objective: clip(&revision.objective, 400),
                    scope: clip(&revision.scope, 300),
                    exclusions: revision.exclusions.clone(),
                    acceptance_criteria: revision.acceptance_criteria.clone(),
                    created_at: revision.created_at,
                    accepted: revision.accepted,
                    change_reason: revision.change_reason.clone(),
                })
                .collect(),
            attempts: attempts
                .iter()
                .rev()
                .take(MAX_DETAIL_ATTEMPTS)
                .map(WorkplaceAttemptItem::from_attempt)
                .collect(),
            children: children
                .iter()
                .take(12)
                .map(|child| WorkplaceChildItem {
                    id: child.id.clone(),
                    title: child.title.clone(),
                    state: child.state,
                    state_key: child.state.label_key().to_string(),
                    responsible_agent_id: child.responsible_agent_id.clone(),
                })
                .collect(),
            waits: waits
                .iter()
                .rev()
                .take(MAX_DETAIL_WAITS)
                .map(|wait| {
                    let events = self.wait_events(&wait.id).unwrap_or_default();
                    WorkplaceWaitItem::from_wait(wait, &events, self.now)
                })
                .collect(),
            evidence,
            proposals,
            continuation,
            latest_checkpoint_summary: task
                .latest_checkpoint
                .as_ref()
                .map(|checkpoint| checkpoint.summary.clone()),
            latest_result_summary: task
                .latest_result
                .as_ref()
                .map(|result: &ResultReference| result.summary.clone()),
            latest_result_verified: task.latest_result.as_ref().map(|result| result.verified),
            related_proposal_links: links,
        }))
    }

    pub fn agent_detail(
        &self,
        agent_id: &str,
    ) -> Result<Option<WorkplaceAgentDetail>, StorageError> {
        let page = self.tasks.list_tasks(&TaskQuery {
            responsible_agent_id: Some(agent_id.to_string()),
            limit: 50,
            ..Default::default()
        })?;
        let all_tasks = self.tasks.list_tasks(&TaskQuery {
            limit: 200,
            ..Default::default()
        })?;
        let waits = self.tasks.active_waits(200)?;
        let summary = self.agent_summary(agent_id, &all_tasks.tasks, &waits);
        let task_cards: Vec<WorkplaceTaskCard> = page
            .tasks
            .iter()
            .map(|task| {
                let children = self
                    .tasks
                    .list_children(&task.id)
                    .map(|c| c.len())
                    .unwrap_or(0);
                WorkplaceTaskCard::from_record(task, children)
            })
            .collect();
        let activity = self.activity(Some(agent_id), None, None, None, 12)?;
        let mut waiting_conditions = Vec::new();
        for task in &page.tasks {
            for wait in self.tasks.list_waits(&task.id).unwrap_or_default() {
                if !wait.state.is_terminal() && waiting_conditions.len() < 8 {
                    let events = self.wait_events(&wait.id).unwrap_or_default();
                    waiting_conditions.push(WorkplaceWaitItem::from_wait(&wait, &events, self.now));
                }
            }
        }
        let latest_result_summary = page
            .tasks
            .iter()
            .filter_map(|task| task.latest_result.as_ref())
            .filter(|result| result.verified)
            .max_by_key(|result| result.created_at)
            .map(|result| clip(&result.summary, 200));
        if task_cards.is_empty()
            && activity.items.is_empty()
            && summary.last_confirmed_activity_at.is_none()
            && !summary.has_confirmed_running_operation
            && summary.serving_model_id.is_none()
        {
            return Ok(None);
        }
        Ok(Some(WorkplaceAgentDetail {
            summary,
            tasks: task_cards,
            recent_activity: activity.items,
            waiting_conditions,
            latest_result_summary,
        }))
    }

    pub fn background_detail(
        &self,
        wait_id: &str,
    ) -> Result<Option<WorkplaceBackgroundDetail>, StorageError> {
        let Some(wait) = self.tasks.load_wait(wait_id)? else {
            return Ok(None);
        };
        let task = self.tasks.load_task(&wait.task_id)?;
        let attempt = match (&wait.attempt_id, &task) {
            (Some(attempt_id), Some(task)) => self
                .tasks
                .list_attempts(&task.id)
                .ok()
                .and_then(|attempts| attempts.into_iter().find(|a| &a.id == attempt_id)),
            _ => None,
        };
        let events = self.wait_events(&wait.id)?;
        let mut operation =
            WorkplaceBackgroundOperation::from_wait(&wait, task.as_ref(), &events, self.now);
        let latest_event = events.first();
        let decisions = latest_event
            .and_then(|event| {
                self.tasks
                    .continuation_decisions_for_event(&event.id, 5)
                    .ok()
            })
            .unwrap_or_default();
        let package = self.tasks.continuation(&wait.task_id).ok().flatten();
        let blockers = latest_event
            .map(|event| {
                crate::task_continuation_flow::continuation_blockers(
                    self.tasks,
                    event,
                    task.as_ref(),
                    package.as_ref(),
                    &decisions,
                    self.now,
                )
            })
            .unwrap_or_default();
        let lifecycle = detail_lifecycle(
            &wait,
            latest_event,
            operation.result_available,
            operation.observation_available,
            &decisions,
            &blockers,
        );
        operation.lifecycle = lifecycle;
        operation.lifecycle_key = lifecycle.label_key();
        let detail = WorkplaceBackgroundDetail {
            operation,
            lifecycle,
            lifecycle_key: lifecycle.label_key(),
            latest_event_id: latest_event.map(|event| event.id.clone()),
            latest_event_category: latest_event.map(|event| event.category.code().to_string()),
            latest_event_delivery: latest_event
                .map(|event| event.delivery_state.code().to_string()),
            latest_event_fenced: latest_event.is_some_and(|event| event.fenced),
            can_acknowledge_event: latest_event.is_some_and(|event| {
                !event.fenced
                    && matches!(
                        event.delivery_state,
                        ContinuationDeliveryState::Pending | ContinuationDeliveryState::Delivered
                    )
            }),
            can_dismiss_event: latest_event
                .is_some_and(|event| event.delivery_state != ContinuationDeliveryState::Cancelled),
            continuation_blockers: blockers,
            latest_decision_id: decisions.first().map(|decision| decision.id.clone()),
            latest_decision_state: decisions
                .first()
                .map(|decision| decision.state.code().to_string()),
            environment: attempt.as_ref().and_then(|a| a.environment.clone()),
            model_id: attempt.as_ref().and_then(|a| a.model_id.clone()),
            provider_id: attempt.as_ref().and_then(|a| a.provider_id.clone()),
            task_state: task.as_ref().map(|task| task.state),
            automatic_observation: wait.automatic_observation,
            resumption_requires_owner: wait.resumption_requires_owner,
            last_observation_detail: wait.last_observation.clone(),
            can_stop_observation: wait.cancellation.can_stop_observation,
            can_cancel_task: wait.cancellation.can_cancel_task,
            can_terminate_external_operation: wait.cancellation.can_terminate_external_operation,
        };
        Ok(Some(detail))
    }
}

fn base_lifecycle(
    wait: &WaitingConditionRecord,
    latest: Option<&ContinuationEventRecord>,
    observation_available: bool,
    result_available: bool,
) -> WorkplaceLifecycleState {
    let requires_reconciliation = latest.is_some_and(|event| event.requires_reconciliation)
        || wait.state == WaitingConditionState::ObservationUnavailable;
    if requires_reconciliation {
        return WorkplaceLifecycleState::ReconciliationRequired;
    }
    if latest.is_some_and(|event| event.delivery_state == ContinuationDeliveryState::Cancelled)
        || matches!(
            wait.state,
            WaitingConditionState::Cancelled | WaitingConditionState::Superseded
        )
    {
        return WorkplaceLifecycleState::Superseded;
    }
    if result_available {
        return match latest.map(|event| event.delivery_state) {
            Some(ContinuationDeliveryState::Acknowledged) => {
                WorkplaceLifecycleState::AwaitingOwnerDecision
            }
            Some(ContinuationDeliveryState::Pending)
            | Some(ContinuationDeliveryState::Delivered) => {
                WorkplaceLifecycleState::AwaitingAcknowledgement
            }
            _ => WorkplaceLifecycleState::ResultAvailable,
        };
    }
    match wait.state {
        WaitingConditionState::Active if observation_available => {
            WorkplaceLifecycleState::ObservationActive
        }
        WaitingConditionState::Active => WorkplaceLifecycleState::Waiting,
        WaitingConditionState::ObservationUnavailable => {
            WorkplaceLifecycleState::ObservationUnavailable
        }
        WaitingConditionState::Satisfied => WorkplaceLifecycleState::ResultAvailable,
        _ => WorkplaceLifecycleState::Superseded,
    }
}

fn detail_lifecycle(
    wait: &WaitingConditionRecord,
    latest_event: Option<&ContinuationEventRecord>,
    result_available: bool,
    observation_available: bool,
    decisions: &[crate::task_continuation_flow::ContinuationDecisionRecord],
    blockers: &[crate::task_continuation_flow::ContinuationBlockCode],
) -> WorkplaceLifecycleState {
    use crate::task_continuation_flow::ContinuationDecisionState;
    if decisions
        .iter()
        .any(|decision| decision.state == ContinuationDecisionState::Completed)
    {
        return WorkplaceLifecycleState::Continued;
    }
    if decisions
        .iter()
        .any(|decision| decision.state == ContinuationDecisionState::Uncertain)
        || blockers.contains(&crate::task_continuation_flow::ContinuationBlockCode::ReconciliationRequired)
        || blockers.contains(
            &crate::task_continuation_flow::ContinuationBlockCode::UncertainEffectRequiresReconciliation,
        )
    {
        return WorkplaceLifecycleState::ReconciliationRequired;
    }
    if latest_event
        .is_some_and(|event| event.delivery_state == ContinuationDeliveryState::Cancelled)
    {
        return WorkplaceLifecycleState::Superseded;
    }
    if result_available {
        if decisions
            .iter()
            .any(|decision| decision.state == ContinuationDecisionState::Prepared)
            && blockers.is_empty()
        {
            return WorkplaceLifecycleState::ReadyForContinuation;
        }
        if !blockers.is_empty() {
            return WorkplaceLifecycleState::ContinuationBlocked;
        }
        return match latest_event.map(|event| event.delivery_state) {
            Some(ContinuationDeliveryState::Pending)
            | Some(ContinuationDeliveryState::Delivered) => {
                WorkplaceLifecycleState::AwaitingAcknowledgement
            }
            Some(ContinuationDeliveryState::Acknowledged) => {
                WorkplaceLifecycleState::ReadyForContinuation
            }
            _ => WorkplaceLifecycleState::ReadyForContinuation,
        };
    }
    base_lifecycle(wait, latest_event, observation_available, result_available)
}

fn empty_revision(task: &DurableTaskRecord) -> crate::durable_tasks::TaskRevisionRecord {
    crate::durable_tasks::TaskRevisionRecord {
        task_id: task.id.clone(),
        revision: task.current_revision,
        title: task.title.clone(),
        objective: task.objective.clone(),
        scope: String::new(),
        exclusions: Vec::new(),
        acceptance_criteria: Vec::new(),
        required_permissions: Vec::new(),
        repository_revision: None,
        created_at: task.created_at,
        accepted: true,
        change_reason: None,
    }
}

fn clip(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(limit)
        .collect()
}

/// Short display name derived from the logical agent id: the last path segment, bounded to 28
/// characters. No persona is invented when the id is unknown.
pub fn display_name(agent_id: &str) -> String {
    let trimmed = agent_id
        .rsplit(['/', ':', '.', '-'])
        .find(|part| !part.is_empty())
        .unwrap_or(agent_id);
    let mut name = trimmed.chars().take(28).collect::<String>();
    if let Some(first) = name.get_mut(0..1) {
        // Capitalize ASCII initial only; other scripts are preserved verbatim.
        let _ = first;
    }
    name
}

pub fn avatar_seed(agent_id: &str) -> u8 {
    let mut hash: u32 = 2_166_136_261;
    for byte in agent_id.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    (hash % 6) as u8
}

#[cfg(test)]
mod tests;
