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

pub const CONTINUATION_SCHEMA_VERSION: u32 = 3;
/// Engineering safety bound, not a universal limit: representative packages measure ~1–3 KiB
/// (documented in Docs/DurableTasks-2026-12-28.md). The target range is 1–4 KiB.
pub const CONTINUATION_TARGET_BYTES: usize = 4 * 1024;
pub const CONTINUATION_HARD_LIMIT_BYTES: usize = 16 * 1024;

const MAX_LIST_ITEMS: usize = 8;
const MAX_REF_ITEMS: usize = 8;
pub const MAX_SECTION_PAGE: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactReference {
    pub id: String,
    pub kind: String,
    pub summary: String,
}

/// How complete an omission count is. A partial list must never be mistaken for a complete one
/// because a retrieval bound was reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OmissionCompleteness {
    /// The total is known exactly (`total_known` is present and `omitted` is exact).
    Exact,
    /// Only a lower bound is known (`known_minimum`); more items may exist.
    AtLeast,
    /// The total cannot be established from the bounded query.
    Unknown,
}

impl OmissionCompleteness {
    pub fn code(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::AtLeast => "at_least",
            Self::Unknown => "unknown",
        }
    }
}

/// Explicit record of information omitted from a compact continuation package. The receiver can
/// see which category was clipped, how many items are missing and whether that count is exact,
/// a lower bound or unknown, plus the bounded retrieval reference for the full data instead of
/// silently assuming the package is complete.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContinuationOmission {
    pub category: String,
    /// Exact omitted count when `completeness == Exact`; otherwise a lower bound.
    pub omitted: u32,
    pub completeness: OmissionCompleteness,
    /// Exact total when known (present for `Exact`; may be absent for `Unknown`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_known: Option<u32>,
    /// Lower bound on the total number of items in this category (returned + omitted).
    pub known_minimum: u32,
    /// Number of items actually present in the compact package for this category.
    pub returned: u32,
    /// Whether another bounded retrieval page can return the omitted items.
    pub further_retrieval: bool,
    pub retrieval_ref: String,
    /// True when the omitted item can block safe continuation (waits, blockers, pending owner
    /// decisions, exclusions, required permissions, clipped objective).
    pub safety_critical: bool,
}

/// Explicit evidence coverage summary for the whole package. `complete` is true only when the
/// exact authoritative count is known and every item is represented or retrievable as complete.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContinuationEvidenceCoverage {
    pub returned: u32,
    pub completeness: OmissionCompleteness,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_known: Option<u32>,
    pub known_minimum: u32,
    pub omitted: u32,
    pub further_retrieval: bool,
    pub retrieval_ref: String,
    /// True only when the exact total is known and no evidence item is omitted. A partial result
    /// from a retrieval bound is always `false`.
    pub complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContinuationSectionPage {
    pub task_id: String,
    pub section: String,
    pub total_items: usize,
    pub offset: usize,
    pub items: Vec<serde_json::Value>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    pub retrieval_ref: String,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omissions: Vec<ContinuationOmission>,
    /// Explicit coverage of evidence references: never claim a partial page is complete.
    pub evidence_coverage: ContinuationEvidenceCoverage,
    /// True when a safety-critical category was omitted; retrieve omitted categories by
    /// `retrieval_ref` and review before continuing. Never silently set on a complete package.
    #[serde(default, skip_serializing_if = "is_false")]
    pub requires_review_before_continue: bool,
    pub generated_at: i64,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn add_omission(
    omissions: &mut Vec<ContinuationOmission>,
    category: &str,
    omitted: usize,
    returned: usize,
    completeness: OmissionCompleteness,
    total_known: Option<usize>,
    retrieval_ref: String,
    safety_critical: bool,
) {
    if omitted == 0 && completeness == OmissionCompleteness::Exact {
        return;
    }
    let omitted = omitted.min(u32::MAX as usize) as u32;
    let returned = returned.min(u32::MAX as usize) as u32;
    let total_known = total_known.map(|total| total.min(u32::MAX as usize) as u32);
    let known_minimum = returned.saturating_add(omitted);
    let further_retrieval =
        omitted > 0 || completeness != OmissionCompleteness::Exact;
    if let Some(existing) = omissions
        .iter_mut()
        .find(|entry| entry.category == category && entry.retrieval_ref == retrieval_ref)
    {
        existing.omitted = existing.omitted.saturating_add(omitted);
        existing.returned = existing.returned.saturating_add(returned);
        existing.known_minimum = existing.known_minimum.max(known_minimum);
        existing.further_retrieval |= further_retrieval;
        existing.safety_critical |= safety_critical;
        // A merged count is exact only when both partial counts were exact.
        if existing.completeness != completeness {
            existing.completeness = OmissionCompleteness::AtLeast;
            existing.total_known = None;
        } else if let (Some(a), Some(b)) = (existing.total_known, total_known) {
            existing.total_known = Some(a.saturating_add(b));
        } else {
            existing.total_known = None;
            if completeness == OmissionCompleteness::Exact {
                existing.completeness = OmissionCompleteness::AtLeast;
            }
        }
        return;
    }
    omissions.push(ContinuationOmission {
        category: category.to_string(),
        omitted,
        completeness,
        total_known,
        known_minimum,
        returned,
        further_retrieval,
        retrieval_ref,
        safety_critical,
    });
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
///
/// List limits never discard information silently (2E.3 investigation 1.4): every clipped category
/// is recorded in `omissions` with a count (when known) and a bounded `retrieval_ref`. Safety-
/// critical omissions set `requires_review_before_continue`; the receiver must fetch those
/// categories before continuing. Optional descriptive lists are reduced first when the hard byte
/// limit is approached.
pub fn build_continuation(
    task: &DurableTaskRecord,
    revision: &TaskRevisionRecord,
    attempts: &[AttemptRecord],
    waits: &[WaitingConditionRecord],
    evidence: &[EvidenceReference],
    evidence_total: Option<usize>,
    generated_at: i64,
) -> ContinuationPackage {
    let task_id = clip(&task.id, 120);
    let wait_ref = format!("{task_id}#waits");
    let evidence_ref = format!("{task_id}#evidence");
    let revisions_ref = format!("{task_id}#revisions");
    let mut omissions: Vec<ContinuationOmission> = Vec::new();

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
        let taken = revision.acceptance_criteria.len().min(MAX_LIST_ITEMS);
        add_omission(
            &mut omissions,
            "remaining_work",
            revision.acceptance_criteria.len().saturating_sub(taken),
            taken,
            OmissionCompleteness::Exact,
            Some(revision.acceptance_criteria.len()),
            revisions_ref.clone(),
            false,
        );
        revision
            .acceptance_criteria
            .iter()
            .take(taken)
            .map(|criterion| clip(criterion, 120))
            .collect()
    };

    let active_waits: Vec<&WaitingConditionRecord> = waits
        .iter()
        .filter(|wait| !wait.state.is_terminal())
        .collect();
    let total_active_waits = active_waits.len();
    let taken_waits = total_active_waits.min(MAX_LIST_ITEMS);
    add_omission(
        &mut omissions,
        "waiting_conditions",
        total_active_waits.saturating_sub(taken_waits),
        taken_waits,
        OmissionCompleteness::Exact,
        Some(total_active_waits),
        wait_ref.clone(),
        true,
    );

    let mut blockers: Vec<String> = Vec::new();
    let mut owner_decisions: Vec<String> = Vec::new();
    let mut waiting_summaries: Vec<WaitingSummary> = Vec::new();
    for wait in active_waits.iter().take(taken_waits) {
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
    let blockers_total = blockers.len();
    let blockers_overflow = blockers_total.saturating_sub(MAX_LIST_ITEMS);
    blockers.truncate(MAX_LIST_ITEMS);
    add_omission(
        &mut omissions,
        "blockers",
        blockers_overflow,
        blockers.len(),
        OmissionCompleteness::Exact,
        Some(blockers_total),
        wait_ref.clone(),
        true,
    );
    let owner_total = owner_decisions.len();
    let owner_overflow = owner_total.saturating_sub(MAX_LIST_ITEMS);
    owner_decisions.truncate(MAX_LIST_ITEMS);
    add_omission(
        &mut omissions,
        "pending_owner_decisions",
        owner_overflow,
        owner_decisions.len(),
        OmissionCompleteness::Exact,
        Some(owner_total),
        wait_ref.clone(),
        true,
    );

    let total_exclusions = revision.exclusions.len();
    let exclusions: Vec<String> = revision
        .exclusions
        .iter()
        .take(MAX_LIST_ITEMS)
        .map(|exclusion| clip(exclusion, 120))
        .collect();
    add_omission(
        &mut omissions,
        "exclusions",
        total_exclusions.saturating_sub(exclusions.len()),
        exclusions.len(),
        OmissionCompleteness::Exact,
        Some(total_exclusions),
        revisions_ref.clone(),
        true,
    );
    let total_permissions = revision.required_permissions.len();
    let required_permissions: Vec<String> = revision
        .required_permissions
        .iter()
        .take(MAX_LIST_ITEMS)
        .map(|permission| clip(permission, 80))
        .collect();
    add_omission(
        &mut omissions,
        "required_permissions",
        total_permissions.saturating_sub(required_permissions.len()),
        required_permissions.len(),
        OmissionCompleteness::Exact,
        Some(total_permissions),
        revisions_ref.clone(),
        true,
    );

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
    let artifact_evidence_budget = MAX_REF_ITEMS.saturating_sub(relevant_artifacts.len());
    let artifact_evidence_taken = evidence.len().min(artifact_evidence_budget);
    for item in evidence.iter().take(artifact_evidence_taken) {
        relevant_artifacts.push(ArtifactReference {
            id: clip(&item.id, 120),
            kind: clip(&item.kind, 32),
            summary: match &item.summary {
                Some(summary) => clip(summary, 100),
                None => clip(&item.label, 100),
            },
        });
    }
    let evidence_fetched = evidence.len();
    let evidence_exact_total = evidence_total.map(|total| total.max(evidence_fetched));
    let evidence_completeness = if evidence_exact_total.is_some() {
        OmissionCompleteness::Exact
    } else {
        OmissionCompleteness::Unknown
    };
    add_omission(
        &mut omissions,
        "artifacts",
        evidence_exact_total
            .unwrap_or(evidence_fetched)
            .saturating_sub(artifact_evidence_taken),
        artifact_evidence_taken,
        evidence_completeness,
        evidence_exact_total,
        evidence_ref.clone(),
        false,
    );
    let evidence_refs_taken = evidence.len().min(MAX_REF_ITEMS);
    let evidence_refs: Vec<String> = evidence
        .iter()
        .take(evidence_refs_taken)
        .map(|item| clip(&item.id, 120))
        .collect();
    let evidence_omitted = evidence_exact_total
        .unwrap_or(evidence_fetched)
        .saturating_sub(evidence_refs_taken);
    let evidence_complete = evidence_exact_total.is_some_and(|total| total <= evidence_refs_taken);
    add_omission(
        &mut omissions,
        "evidence",
        evidence_omitted,
        evidence_refs_taken,
        evidence_completeness,
        evidence_exact_total,
        evidence_ref.clone(),
        false,
    );
    let evidence_coverage = ContinuationEvidenceCoverage {
        returned: evidence_refs_taken.min(u32::MAX as usize) as u32,
        completeness: evidence_completeness,
        total_known: evidence_exact_total.map(|total| total.min(u32::MAX as usize) as u32),
        known_minimum: evidence_exact_total
            .unwrap_or(evidence_fetched)
            .max(evidence_refs_taken)
            .min(u32::MAX as usize) as u32,
        omitted: evidence_omitted.min(u32::MAX as usize) as u32,
        further_retrieval: !evidence_complete,
        retrieval_ref: evidence_ref,
        complete: evidence_complete,
    };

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

    let requires_review_before_continue = omissions.iter().any(|entry| entry.safety_critical);
    let mut package = ContinuationPackage {
        schema_version: CONTINUATION_SCHEMA_VERSION,
        task_id,
        title: clip(&task.title, 160),
        objective: clip(&task.objective, 400),
        state: task.state.code().to_string(),
        current_scope: clip(&revision.scope, 300),
        exclusions,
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
        required_permissions,
        repository_revision: optional_clip(&revision.repository_revision, 80),
        omissions,
        evidence_coverage,
        requires_review_before_continue,
        generated_at,
    };
    trim_package_to_limit(&mut package);
    if package.serialized_size_bytes() > CONTINUATION_HARD_LIMIT_BYTES {
        package.requires_review_before_continue = true;
    }
    package
}

/// Keep the package inside the hard safety bound without silently dropping safety-critical
/// items: optional descriptive lists are reduced first and every removal is recorded as an
/// omission; dropping or clipping any safety-critical field requires review before continuing.
fn bump_omission(
    omissions: &mut Vec<ContinuationOmission>,
    category: &str,
    omitted: usize,
    returned: usize,
    retrieval_ref: String,
    safety_critical: bool,
) {
    let omitted = omitted.min(u32::MAX as usize) as u32;
    let returned = returned.min(u32::MAX as usize) as u32;
    if let Some(existing) = omissions
        .iter_mut()
        .find(|entry| entry.category == category && entry.retrieval_ref == retrieval_ref)
    {
        existing.omitted = existing.omitted.saturating_add(omitted);
        existing.returned = existing.returned.min(returned);
        existing.known_minimum = existing
            .known_minimum
            .max(existing.returned.saturating_add(existing.omitted));
        existing.further_retrieval = true;
        existing.safety_critical |= safety_critical;
        if existing.completeness == OmissionCompleteness::Exact {
            existing.total_known = None;
            existing.completeness = OmissionCompleteness::AtLeast;
        }
        return;
    }
    omissions.push(ContinuationOmission {
        category: category.to_string(),
        omitted,
        completeness: OmissionCompleteness::AtLeast,
        total_known: None,
        known_minimum: returned.saturating_add(omitted),
        returned,
        further_retrieval: true,
        retrieval_ref,
        safety_critical,
    });
}

fn trim_package_to_limit(package: &mut ContinuationPackage) {
    let task_id = package.task_id.clone();
    let wait_ref = format!("{task_id}#waits");
    let evidence_ref = format!("{task_id}#evidence");
    let revisions_ref = format!("{task_id}#revisions");
    let mut guard = 0usize;
    while package.serialized_size_bytes() > CONTINUATION_HARD_LIMIT_BYTES && guard < 1024 {
        guard += 1;
        if package.relevant_artifacts.pop().is_some() {
            bump_omission(
                &mut package.omissions,
                "artifacts",
                1,
                package.relevant_artifacts.len(),
                evidence_ref.clone(),
                false,
            );
        } else if package.evidence_refs.pop().is_some() {
            bump_omission(
                &mut package.omissions,
                "evidence",
                1,
                package.evidence_refs.len(),
                evidence_ref.clone(),
                false,
            );
            package.evidence_coverage.returned = package.evidence_refs.len() as u32;
            package.evidence_coverage.omitted = package
                .evidence_coverage
                .omitted
                .saturating_add(1);
            package.evidence_coverage.completeness = OmissionCompleteness::AtLeast;
            package.evidence_coverage.total_known = None;
            package.evidence_coverage.further_retrieval = true;
            package.evidence_coverage.complete = false;
            package.evidence_coverage.known_minimum = package.evidence_coverage.known_minimum.max(
                package
                    .evidence_coverage
                    .returned
                    .saturating_add(package.evidence_coverage.omitted),
            );
        } else if package.remaining_work.pop().is_some() {
            bump_omission(
                &mut package.omissions,
                "remaining_work",
                1,
                package.remaining_work.len(),
                revisions_ref.clone(),
                false,
            );
        } else if package.waiting_conditions.pop().is_some() {
            bump_omission(
                &mut package.omissions,
                "waiting_conditions",
                1,
                package.waiting_conditions.len(),
                wait_ref.clone(),
                true,
            );
            package.requires_review_before_continue = true;
        } else if package.exclusions.pop().is_some() {
            bump_omission(
                &mut package.omissions,
                "exclusions",
                1,
                package.exclusions.len(),
                revisions_ref.clone(),
                true,
            );
            package.requires_review_before_continue = true;
        } else if package.required_permissions.pop().is_some() {
            bump_omission(
                &mut package.omissions,
                "required_permissions",
                1,
                package.required_permissions.len(),
                revisions_ref.clone(),
                true,
            );
            package.requires_review_before_continue = true;
        } else if package.pending_owner_decisions.pop().is_some() {
            bump_omission(
                &mut package.omissions,
                "pending_owner_decisions",
                1,
                package.pending_owner_decisions.len(),
                wait_ref.clone(),
                true,
            );
            package.requires_review_before_continue = true;
        } else if package.blockers.pop().is_some() {
            bump_omission(
                &mut package.omissions,
                "blockers",
                1,
                package.blockers.len(),
                wait_ref.clone(),
                true,
            );
            package.requires_review_before_continue = true;
        } else if package.objective.chars().count() > 160 {
            let before = package.objective.chars().count();
            package.objective = clip(&package.objective, 160);
            let omitted = before.saturating_sub(package.objective.chars().count());
            bump_omission(
                &mut package.omissions,
                "objective",
                omitted,
                0,
                revisions_ref.clone(),
                true,
            );
            package.requires_review_before_continue = true;
        } else {
            break;
        }
    }
}
