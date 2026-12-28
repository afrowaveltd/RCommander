//! Durable continuation events for task waiting outcomes (Milestone 2E.3).
//!
//! A continuation event is the authoritative, durable record that an observed condition reached
//! a meaningful outcome for a task. Recording happens in the same SQLite transaction as the wait
//! outcome/result, so a crash cannot leave a result without its event or an event without its
//! result. Delivery is explicitly tracked (pending → delivered → acknowledged) and a missing
//! acknowledgement allows redelivery of the *same* event without duplicating accepted effects.
//!
//! Events are never model instructions: they carry bounded, sanitized summaries and stable
//! references. Owner-question inboxes (`rc_runtime::agent_inbox`) remain authoritative for owner
//! questions; this is a separate typed event category in the shared durable task store because
//! atomic outcome+event publication must share the task database.

use serde::{Deserialize, Serialize};

pub const CONTINUATION_EVENT_SCHEMA_VERSION: u32 = 1;
pub const MAX_CONTINUATION_EVENT_PAGE: usize = 100;
pub const MAX_EVENT_SUMMARY_CHARS: usize = 240;
pub const MAX_EVENT_OUTCOME_CHARS: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContinuationEventCategory {
    WaitSatisfied,
    WaitFailed,
    WaitTimedOut,
    WaitSuperseded,
    WaitObservationUnavailable,
    WaitCancelled,
    TaskReconciliationRequired,
    TaskCompleted,
    TaskFailed,
    AgentMessageReceived,
    AgentRequestUpdated,
}

impl ContinuationEventCategory {
    pub const ALL: [ContinuationEventCategory; 11] = [
        ContinuationEventCategory::WaitSatisfied,
        ContinuationEventCategory::WaitFailed,
        ContinuationEventCategory::WaitTimedOut,
        ContinuationEventCategory::WaitSuperseded,
        ContinuationEventCategory::WaitObservationUnavailable,
        ContinuationEventCategory::WaitCancelled,
        ContinuationEventCategory::TaskReconciliationRequired,
        ContinuationEventCategory::TaskCompleted,
        ContinuationEventCategory::TaskFailed,
        ContinuationEventCategory::AgentMessageReceived,
        ContinuationEventCategory::AgentRequestUpdated,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::WaitSatisfied => "wait_satisfied",
            Self::WaitFailed => "wait_failed",
            Self::WaitTimedOut => "wait_timed_out",
            Self::WaitSuperseded => "wait_superseded",
            Self::WaitObservationUnavailable => "wait_observation_unavailable",
            Self::WaitCancelled => "wait_cancelled",
            Self::TaskReconciliationRequired => "task_reconciliation_required",
            Self::TaskCompleted => "task_completed",
            Self::TaskFailed => "task_failed",
            Self::AgentMessageReceived => "agent_message_received",
            Self::AgentRequestUpdated => "agent_request_updated",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|category| category.code() == code)
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::WaitSatisfied => "workplace.event.category.wait_satisfied",
            Self::WaitFailed => "workplace.event.category.wait_failed",
            Self::WaitTimedOut => "workplace.event.category.wait_timed_out",
            Self::WaitSuperseded => "workplace.event.category.wait_superseded",
            Self::WaitObservationUnavailable => {
                "workplace.event.category.wait_observation_unavailable"
            }
            Self::WaitCancelled => "workplace.event.category.wait_cancelled",
            Self::TaskReconciliationRequired => {
                "workplace.event.category.task_reconciliation_required"
            }
            Self::TaskCompleted => "workplace.event.category.task_completed",
            Self::TaskFailed => "workplace.event.category.task_failed",
            Self::AgentMessageReceived => "workplace.event.category.agent_message_received",
            Self::AgentRequestUpdated => "workplace.event.category.agent_request_updated",
        }
    }

    /// Fenced events describe an obsolete outcome; they are informational and never actionable.
    pub fn is_fenced(self) -> bool {
        matches!(self, Self::WaitSuperseded)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContinuationDeliveryState {
    Pending,
    Delivered,
    Acknowledged,
    Cancelled,
}

impl ContinuationDeliveryState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Acknowledged => "acknowledged",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "pending" => Some(Self::Pending),
            "delivered" => Some(Self::Delivered),
            "acknowledged" => Some(Self::Acknowledged),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Pending => "workplace.event.delivery.pending",
            Self::Delivered => "workplace.event.delivery.delivered",
            Self::Acknowledged => "workplace.event.delivery.acknowledged",
            Self::Cancelled => "workplace.event.delivery.cancelled",
        }
    }
}

/// One durable continuation event. Sealed with a SHA-256 digest over the record body; bounded at
/// construction and validated again on load.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContinuationEventRecord {
    pub id: String,
    pub schema_version: u32,
    /// Stable deduplication key: the same observed outcome can never create two events.
    pub event_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_id: Option<String>,
    pub task_id: String,
    pub task_revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Authorized destination for delivery ("owner" or a logical agent id).
    pub recipient: String,
    pub category: ContinuationEventCategory,
    /// Confirmed outcome code (for example `satisfied`, `failed`, `superseded`).
    pub outcome: String,
    pub observed_at: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_refs: Vec<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_next_action: Option<String>,
    #[serde(default)]
    pub requires_reconciliation: bool,
    #[serde(default)]
    pub fenced: bool,
    pub delivery_state: ContinuationDeliveryState,
    pub delivery_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_by: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub record_revision: u64,
    pub record_digest: String,
}

impl ContinuationEventRecord {
    pub fn seal(&mut self) {
        self.record_digest = crate::durable_tasks::compute_digest(self);
    }

    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty()
            && self.record_digest == crate::durable_tasks::compute_digest(self)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContinuationEventQuery {
    pub recipient: Option<String>,
    pub task_id: Option<String>,
    pub waiting_id: Option<String>,
    pub delivery_state: Option<ContinuationDeliveryState>,
    pub include_fenced: bool,
    pub limit: usize,
}
