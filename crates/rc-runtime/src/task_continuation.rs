//! Compact, versioned continuation packages for durable tasks (Milestone 2E.2 section 6).
//!
//! A continuation package is a small structured summary an agent can fetch independently of the
//! original conversation. It carries identity, state, scope, references and the smallest next
//! action; large artifacts (logs, diffs, tool output) stay behind evidence references and are
//! retrieved on demand. It never contains model conversations, private reasoning or raw tool
//! transcripts.

use crate::durable_tasks::{
    AttemptRecord, DurableTaskRecord, EvidenceReference, TaskRevisionRecord, TaskState, WaitKind,
    WaitingConditionRecord, WaitingConditionState,
};
use serde::{Deserialize, Serialize};

pub const CONTINUATION_SCHEMA_VERSION: u32 = 1;
/// Engineering safety bound, not a universal limit: representative packages measure ~1–3 KiB
/// (documented in Docs/DurableTasks-2026-12-28.md). The target range is 1–4 KiB.
pub const CONTINUATION_TARGET_BYTES: usize = 4 * 1024;
pub const CONTINUATION_HARD_LIMIT_BYTES: usize = 16 * 1024;

const MAX_LIST_ITEMS: usize = 8;
const MAX_REF_ITEMS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactReference {
    pub id: String,
    pub kind: String,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitingSummary {
    pub id: String,
    pub kind: String,
    pub state: String,
    pub awaited: String,
    pub automatic_observation: bool,
    pub resumption_requires_owner: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<i64>,
    pub can_stop_observation: bool,
    pub can_cancel_task: bool,
    pub can_terminate_external_operation: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContinuationPackage {
    pub schema_version: u32,
    pub task_id: String,
    pub title: String,
    pub objective: String,
    pub state: String,
    pub current_scope: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusions: Vec<String>,
    pub latest_revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified_step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_step: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remaining_work: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relevant_artifacts: Vec<ArtifactReference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_owner_decisions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_conditions: Vec<WaitingSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_next_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_permissions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_revision: Option<String>,
    pub generated_at: i64,
}

impl ContinuationPackage {
    pub fn serialized_size_bytes(&self) -> usize {
        serde_json::to_string(self)
            .map(|text| text.len())
            .unwrap_or(0)
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

fn clip(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(limit)
        .collect()
}

fn optional_clip(value: &Option<String>, limit: usize) -> Option<String> {
    value
        .as_deref()
        .map(|text| clip(text, limit))
        .filter(|text| !text.is_empty())
}

/// Build a bounded continuation package from authoritative records. Pure and deterministic for a
/// fixed input snapshot.
pub fn build_continuation(
    task: &DurableTaskRecord,
    revision: &TaskRevisionRecord,
    attempts: &[AttemptRecord],
    waits: &[WaitingConditionRecord],
    evidence: &[EvidenceReference],
    generated_at: i64,
) -> ContinuationPackage {
    let latest_attempt = attempts.last();
    let current_attempt = task
        .current_attempt_id
        .as_deref()
        .and_then(|id| attempts.iter().find(|attempt| attempt.id == id))
        .or(latest_attempt);

    let last_verified_step = task
        .latest_checkpoint
        .as_ref()
        .map(|checkpoint| clip(&checkpoint.summary, 160))
        .or_else(|| {
            task.latest_result
                .as_ref()
                .map(|result| clip(&result.summary, 160))
        });

    let current_step = current_attempt
        .filter(|attempt| !attempt.state.is_terminal())
        .map(|attempt| {
            format!(
                "attempt {} ({})",
                clip(&attempt.id, 60),
                attempt.state.code()
            )
        })
        .or_else(|| optional_clip(&task.waiting_reason_code, 80));

    let remaining_work = if task.state == TaskState::Completed {
        Vec::new()
    } else {
        revision
            .acceptance_criteria
            .iter()
            .take(MAX_LIST_ITEMS)
            .map(|criterion| clip(criterion, 120))
            .collect()
    };

    let mut blockers: Vec<String> = Vec::new();
    let mut owner_decisions: Vec<String> = Vec::new();
    let mut waiting_summaries: Vec<WaitingSummary> = Vec::new();
    for wait in waits
        .iter()
        .filter(|wait| !wait.state.is_terminal())
        .take(MAX_LIST_ITEMS)
    {
        if wait.kind == WaitKind::OwnerApproval
            || wait.resumption_requires_owner
            || wait.state == WaitingConditionState::ObservationUnavailable
        {
            owner_decisions.push(clip(&wait.awaited, 120));
        } else {
            blockers.push(format!(
                "{}: {}",
                wait.kind.code(),
                clip(&wait.awaited, 100)
            ));
        }
        waiting_summaries.push(WaitingSummary {
            id: clip(&wait.id, 120),
            kind: wait.kind.code().to_string(),
            state: wait.state.code().to_string(),
            awaited: clip(&wait.awaited, 120),
            automatic_observation: wait.automatic_observation,
            resumption_requires_owner: wait.resumption_requires_owner,
            next_check_at: wait.next_check_at,
            deadline_at: wait.deadline_at,
            can_stop_observation: wait.cancellation.can_stop_observation,
            can_cancel_task: wait.cancellation.can_cancel_task,
            can_terminate_external_operation: wait.cancellation.can_terminate_external_operation,
        });
    }
    if task.state == TaskState::Blocked
        && let Some(reason) = optional_clip(&task.waiting_reason_code, 120)
    {
        blockers.push(reason);
    }
    if task.state == TaskState::AwaitingOwner {
        owner_decisions.push(
            optional_clip(&task.required_next_action, 120)
                .unwrap_or_else(|| "owner_decision".into()),
        );
    }
    blockers.truncate(MAX_LIST_ITEMS);
    owner_decisions.truncate(MAX_LIST_ITEMS);

    let mut relevant_artifacts: Vec<ArtifactReference> = Vec::new();
    if let Some(checkpoint) = &task.latest_checkpoint {
        relevant_artifacts.push(ArtifactReference {
            id: clip(&checkpoint.id, 120),
            kind: clip(&checkpoint.kind, 32),
            summary: clip(&checkpoint.summary, 120),
        });
    }
    if let Some(result) = &task.latest_result {
        relevant_artifacts.push(ArtifactReference {
            id: clip(&result.id, 120),
            kind: "result".into(),
            summary: clip(&result.summary, 120),
        });
    }
    for item in evidence.iter().take(MAX_REF_ITEMS.saturating_sub(2)) {
        relevant_artifacts.push(ArtifactReference {
            id: clip(&item.id, 120),
            kind: clip(&item.kind, 32),
            summary: match &item.summary {
                Some(summary) => clip(summary, 100),
                None => clip(&item.label, 100),
            },
        });
    }
    let evidence_refs: Vec<String> = evidence
        .iter()
        .take(MAX_REF_ITEMS)
        .map(|item| clip(&item.id, 120))
        .collect();

    let recommended_next_action =
        optional_clip(&task.required_next_action, 120).or_else(|| match task.state {
            TaskState::Completed => None,
            TaskState::Interrupted | TaskState::Unknown | TaskState::Reconciling => {
                Some("reconcile_interrupted_work_before_retry".into())
            }
            TaskState::AwaitingOwner => Some("owner_decision_required".into()),
            TaskState::Waiting => Some("observe_waiting_condition_without_inference".into()),
            TaskState::Created | TaskState::Ready => Some("start_or_resume_attempt".into()),
            TaskState::Running => Some("continue_current_attempt".into()),
            TaskState::Paused => Some("resume_when_owner_allows".into()),
            TaskState::Blocked => Some("resolve_blocker".into()),
            TaskState::Failed | TaskState::Cancelled => None,
        });

    let environment_ref = current_attempt.and_then(|attempt| {
        attempt
            .environment
            .clone()
            .or_else(|| attempt.model_id.clone())
            .or_else(|| attempt.provider_id.clone())
            .map(|text| clip(&text, 80))
    });

    let mut package = ContinuationPackage {
        schema_version: CONTINUATION_SCHEMA_VERSION,
        task_id: clip(&task.id, 120),
        title: clip(&task.title, 160),
        objective: clip(&task.objective, 400),
        state: task.state.code().to_string(),
        current_scope: clip(&revision.scope, 300),
        exclusions: revision
            .exclusions
            .iter()
            .take(MAX_LIST_ITEMS)
            .map(|exclusion| clip(exclusion, 120))
            .collect(),
        latest_revision: task.current_revision,
        last_verified_step,
        current_step,
        remaining_work,
        relevant_artifacts,
        evidence_refs,
        blockers,
        pending_owner_decisions: owner_decisions,
        waiting_conditions: waiting_summaries,
        recommended_next_action,
        workspace_ref: optional_clip(&task.workspace_ref, 120),
        environment_ref,
        required_permissions: revision
            .required_permissions
            .iter()
            .take(MAX_LIST_ITEMS)
            .map(|permission| clip(permission, 80))
            .collect(),
        repository_revision: optional_clip(&revision.repository_revision, 80),
        generated_at,
    };
    // Keep the package inside the safety bound by trimming optional lists if a caller supplied
    // unusually large strings; normal packages stay well under the 1–4 KiB target.
    while package.serialized_size_bytes() > CONTINUATION_HARD_LIMIT_BYTES {
        if !package.waiting_conditions.is_empty() {
            package.waiting_conditions.pop();
        } else if !package.relevant_artifacts.is_empty() {
            package.relevant_artifacts.pop();
        } else if !package.evidence_refs.is_empty() {
            package.evidence_refs.pop();
        } else if !package.remaining_work.is_empty() {
            package.remaining_work.pop();
        } else if !package.exclusions.is_empty() {
            package.exclusions.pop();
        } else {
            package.objective = clip(&package.objective, 200);
            break;
        }
    }
    package
}
