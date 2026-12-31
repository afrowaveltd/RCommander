//! Deterministic Markdown projections of authoritative structured Order state for ORD.2 documents.

use super::markdown::escape_markers;
use super::templates::{
    ORDER_DOCUMENT_DEFINITIONS, ORDER_DOCUMENT_TEMPLATE_VERSION, OrderDocumentTemplateVariant,
    block_title,
};
use super::*;
use crate::durable_tasks::{DurableTaskRecord, EvidenceReference, TaskState};
use std::collections::BTreeMap;

pub struct ProjectionData {
    pub detail: OrderDetail,
    pub issues: Vec<OrderIssue>,
    pub evidence_by_task: BTreeMap<String, Vec<EvidenceReference>>,
    pub documents: Vec<OrderDocumentRecord>,
    pub all_artifacts: Vec<OrderArtifactRecord>,
}

fn single_line(value: &str) -> String {
    escape_markers(value)
        .replace(['\n', '\r'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn safe(value: &str) -> String {
    escape_markers(value).trim().to_string()
}

pub fn format_time(timestamp: i64) -> String {
    // Civil UTC date from Unix seconds (Howard Hinnant's algorithm); no locale or inference.
    let days = timestamp.div_euclid(86_400);
    let seconds = timestamp.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    let hour = seconds / 3_600;
    let minute = (seconds % 3_600) / 60;
    let second = seconds % 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

fn evidence_lines(evidence: &[EvidenceReference]) -> Vec<String> {
    evidence
        .iter()
        .map(|item| {
            let location = item
                .location_ref
                .as_deref()
                .map(single_line)
                .unwrap_or_else(|| "no location reference".into());
            let digest = item
                .digest
                .as_deref()
                .map(|value| format!(" digest `{}`", single_line(value)))
                .unwrap_or_default();
            let summary = item
                .summary
                .as_deref()
                .map(|value| format!(" — {}", single_line(value)))
                .unwrap_or_default();
            format!(
                "- Evidence `{}` (task `{}`, kind `{}`): {} — location `{}`{}; recorded {}{}",
                item.id,
                item.task_id,
                item.kind,
                single_line(&item.label),
                location,
                digest,
                format_time(item.created_at),
                summary
            )
        })
        .collect()
}

fn render_assignment(detail: &OrderDetail) -> String {
    let order = &detail.order;
    let assignment = &detail.assignment;
    let mut out = String::new();
    out.push_str(&format!(
        "- **Order:** `{}` — {}\n",
        order.id,
        single_line(&order.title)
    ));
    out.push_str(&format!("- **Requester:** `{}`\n", order.requester_id));
    out.push_str(&format!(
        "- **Operational state:** `{}`\n",
        order.state.code()
    ));
    out.push_str(&format!(
        "- **Accepted assignment revision:** r{} (original assignment r1 preserved)\n",
        order.current_assignment_revision
    ));
    out.push_str(&format!(
        "- **Assigned worker:** {}\n",
        order
            .assigned_worker_id
            .as_deref()
            .map(|worker| format!("`{worker}`"))
            .unwrap_or_else(|| "not assigned".into())
    ));
    match order.outcome {
        Some(outcome) => out.push_str(&format!(
            "- **Business outcome:** `{}`{}\n",
            outcome.code(),
            order
                .outcome_note
                .as_deref()
                .map(|note| format!(" — {}", single_line(note)))
                .unwrap_or_default()
        )),
        None => out.push_str("- **Business outcome:** not recorded\n"),
    }
    if let Some(reason) = &order.cancellation_reason {
        out.push_str(&format!(
            "- **Cancellation reason:** {}\n",
            single_line(reason)
        ));
    }
    if let Some(failure) = &order.technical_failure {
        out.push_str(&format!(
            "- **Latest technical failure (does not cancel the order):** {}\n",
            single_line(failure)
        ));
    }
    out.push_str(&format!(
        "- **Created:** {}\n- **Last updated:** {}\n",
        format_time(order.created_at),
        format_time(order.updated_at)
    ));
    if !order.description.trim().is_empty() {
        out.push_str(&format!(
            "\n### Description\n\n{}\n",
            safe(&order.description)
        ));
    }
    out.push_str(&format!(
        "\n### Original assignment (r1)\n\n{}\n",
        safe(&order.original_assignment)
    ));
    out.push_str(&format!(
        "\n### Current accepted assignment (r{})\n\n{}\n",
        assignment.revision,
        safe(&assignment.assignment)
    ));
    if !assignment.description.trim().is_empty() {
        out.push_str(&format!(
            "\n#### Current revision description\n\n{}\n",
            safe(&assignment.description)
        ));
    }
    out.push_str("\n### Acceptance criteria\n\n");
    if assignment.acceptance_criteria.is_empty() {
        out.push_str("_No acceptance criteria recorded for the accepted revision._\n");
    } else {
        for criterion in &assignment.acceptance_criteria {
            out.push_str(&format!("- {}\n", single_line(criterion)));
        }
    }
    out.push_str(&format!(
        "\nAccepted revision authored by `{}` ({}). Template: `{}` v{}.\n",
        assignment.created_by,
        format_time(assignment.created_at),
        detail.content_trust,
        ORDER_DOCUMENT_TEMPLATE_VERSION
    ));
    out
}

fn render_assignment_ref(detail: &OrderDetail, variant: OrderDocumentTemplateVariant) -> String {
    let order = &detail.order;
    let assignment = &detail.assignment;
    format!(
        "- **Accepted assignment revision:** r{} — {}\n- **Order:** `{}` · state `{}`\n- **Requester:** `{}`\n- **Template variant:** `{}` (documents template v{})\n- **Revision author:** `{}` at {}\n- **Current assignment:** {}\n\n> This block is a projection of structured assignment state. Put the proposed approach and steps in the participant-owned sections below.\n",
        order.current_assignment_revision,
        single_line(&assignment.title),
        order.id,
        order.state.code(),
        order.requester_id,
        variant.code(),
        ORDER_DOCUMENT_TEMPLATE_VERSION,
        assignment.created_by,
        format_time(assignment.created_at),
        single_line(&assignment.assignment),
    )
}

fn task_counts(tasks: &[OrderTaskView]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for task in tasks {
        if let Some(record) = &task.task {
            *counts.entry(record.state.code()).or_default() += 1;
        }
    }
    if counts.is_empty() {
        return "no tasks submitted".into();
    }
    counts
        .into_iter()
        .map(|(state, count)| format!("`{state}` {count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn render_status(data: &ProjectionData) -> String {
    let detail = &data.detail;
    let order = &detail.order;
    let open_questions = data
        .issues
        .iter()
        .filter(|issue| issue.kind == OrderIssueKind::Question && issue.status.is_open())
        .count();
    let open_blockers = data
        .issues
        .iter()
        .filter(|issue| issue.kind == OrderIssueKind::Blocker && issue.status.is_open())
        .count();
    let mut out = String::new();
    out.push_str(&format!(
        "- **Operational state:** `{}`\n- **Accepted assignment revision:** r{}\n- **Assigned worker:** {}\n",
        order.state.code(),
        order.current_assignment_revision,
        order
            .assigned_worker_id
            .as_deref()
            .map(|worker| format!("`{worker}`"))
            .unwrap_or_else(|| "not assigned".into())
    ));
    match order.outcome {
        Some(outcome) => out.push_str(&format!("- **Business outcome:** `{}`\n", outcome.code())),
        None => out.push_str("- **Business outcome:** not recorded\n"),
    }
    if let Some(failure) = &order.technical_failure {
        out.push_str(&format!(
            "- **Latest technical failure:** {}\n",
            single_line(failure)
        ));
    }
    out.push_str(&format!(
        "- **Tasks:** {} (`{}` links)\n- **Open questions:** {open_questions}\n- **Open blockers:** {open_blockers}\n- **Last updated:** {}\n",
        task_counts(&detail.tasks),
        detail.task_links.len(),
        format_time(order.updated_at),
    ));
    if let Some(step) = detail
        .checkpoints
        .first()
        .and_then(|checkpoint| checkpoint.pending_next_step.as_deref())
    {
        out.push_str(&format!(
            "- **Recorded pending next step:** {}\n",
            single_line(step)
        ));
    }
    out
}

fn render_tasks(detail: &OrderDetail) -> String {
    if detail.tasks.is_empty() {
        return "_No tasks have been submitted for this order yet._\n".into();
    }
    let mut out = String::new();
    for view in &detail.tasks {
        let Some(task) = &view.task else {
            out.push_str(&format!(
                "- Task `{}` — record unavailable (assignment r{})\n",
                view.link.task_id, view.link.assignment_revision
            ));
            continue;
        };
        out.push_str(&format!(
            "- Task `{}` — {} · state `{}` · task revision r{} · accepted assignment r{} · relation `{}` · responsible {}\n",
            task.id,
            single_line(&task.title),
            task.state.code(),
            task.current_revision,
            view.link.assignment_revision,
            view.link.relation,
            task.responsible_agent_id
                .as_deref()
                .map(|id| format!("`{id}`"))
                .unwrap_or_else(|| "unassigned".into())
        ));
        if let Some(result) = &task.latest_result {
            out.push_str(&format!(
                "  - Latest result `{}` ({}): {}\n",
                result.id,
                if result.verified {
                    "verified"
                } else {
                    "unverified"
                },
                single_line(&result.summary)
            ));
        }
        if let Some(checkpoint) = &task.latest_checkpoint {
            out.push_str(&format!(
                "  - Latest task checkpoint `{}` ({}): {}\n",
                checkpoint.id,
                single_line(&checkpoint.kind),
                single_line(&checkpoint.summary)
            ));
        }
    }
    out
}

fn render_results(data: &ProjectionData) -> String {
    let mut completed = Vec::new();
    let mut missing_evidence = Vec::new();
    for view in &data.detail.tasks {
        let Some(task) = &view.task else { continue };
        let evidence = data
            .evidence_by_task
            .get(&task.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if matches!(
            task.state,
            TaskState::Completed | TaskState::Cancelled | TaskState::Failed
        ) {
            completed.push(format!(
                "- Task `{}` — {} · `{}` · revision r{}",
                task.id,
                single_line(&task.title),
                task.state.code(),
                task.current_revision
            ));
        }
        if task.state == TaskState::Completed && evidence.is_empty() {
            missing_evidence.push(task.id.clone());
        }
    }
    let mut out = String::new();
    out.push_str("### Completed or ended tasks\n\n");
    if completed.is_empty() {
        out.push_str("_No completed tasks recorded yet._\n");
    } else {
        for line in completed {
            out.push_str(&line);
            out.push('\n');
        }
    }
    if !missing_evidence.is_empty() {
        out.push_str("\n### Missing evidence\n\n");
        out.push_str("The following completed tasks have no recorded verification evidence:\n\n");
        for task_id in missing_evidence {
            out.push_str(&format!("- Task `{task_id}` — evidence missing\n"));
        }
    }
    out.push_str("\n### Recorded verification evidence\n\n");
    let mut any = false;
    for view in &data.detail.tasks {
        let Some(task) = &view.task else { continue };
        if let Some(evidence) = data.evidence_by_task.get(&task.id)
            && !evidence.is_empty()
        {
            any = true;
            out.push_str(&format!(
                "\nTask `{}` — {}\n\n",
                task.id,
                single_line(&task.title)
            ));
            for line in evidence_lines(evidence) {
                out.push_str(&line);
                out.push('\n');
            }
        }
    }
    if !any {
        out.push_str("_No verification evidence recorded yet; evidence is missing._\n");
    }
    if let Some(outcome) = data.detail.order.outcome {
        out.push_str(&format!(
            "\n### Order outcome\n\n`{}`{}\n",
            outcome.code(),
            data.detail
                .order
                .outcome_note
                .as_deref()
                .map(|note| format!(" — {}", single_line(note)))
                .unwrap_or_default()
        ));
    }
    out
}

fn render_decisions(detail: &OrderDetail) -> String {
    if detail.decisions.is_empty() {
        return "_No decisions have been recorded yet._\n".into();
    }
    let mut out = String::new();
    for decision in &detail.decisions {
        out.push_str(&format!(
            "### Decision `{}` — {}\n\n- **Author:** `{}` ({})\n- **Recorded:** {}\n\n{}\n",
            decision.id,
            single_line(&decision.title),
            decision.author_id,
            decision.author_kind,
            format_time(decision.created_at),
            safe(&decision.body)
        ));
        if let Some(alternatives) = &decision.alternatives {
            out.push_str(&format!(
                "\n- **Alternatives considered:** {}\n",
                single_line(alternatives)
            ));
        }
        if let Some(unresolved) = &decision.unresolved {
            out.push_str(&format!(
                "- **Unresolved objections:** {}\n",
                single_line(unresolved)
            ));
        }
        out.push('\n');
    }
    out
}

fn render_issues(issues: &[OrderIssue], kind: OrderIssueKind) -> String {
    let filtered: Vec<&OrderIssue> = issues.iter().filter(|issue| issue.kind == kind).collect();
    if filtered.is_empty() {
        return match kind {
            OrderIssueKind::Question => "_No questions have been recorded yet._\n".into(),
            OrderIssueKind::Blocker => "_No blockers have been reported._\n".into(),
        };
    }
    let mut out = String::new();
    for issue in filtered {
        let title = match issue.status {
            OrderIssueStatus::Open => format!("{} (open)", issue.kind.label()),
            OrderIssueStatus::Answered => format!("{} (answered)", issue.kind.label()),
            OrderIssueStatus::Resolved => "Blocker (resolved)".into(),
            OrderIssueStatus::Closed => format!("{} (closed)", issue.kind.label()),
        };
        out.push_str(&format!(
            "### {} `{}` — {}\n\n",
            title,
            issue.id,
            single_line(&issue.title)
        ));
        out.push_str(&format!(
            "- **Status:** `{}` · **Owner:** {} · **Reported by:** `{}` at {}\n\n",
            issue.status.code(),
            issue
                .owner_id
                .as_deref()
                .map(|owner| format!("`{owner}`"))
                .unwrap_or_else(|| "unassigned".into()),
            issue.created_by,
            format_time(issue.created_at)
        ));
        out.push_str(&format!("{}\n\n", safe(&issue.body)));
        if let Some(value) = &issue.what_attempted {
            out.push_str(&format!(
                "- **What was attempted:** {}\n",
                single_line(value)
            ));
        }
        if let Some(value) = &issue.prevents_progress {
            out.push_str(&format!(
                "- **What prevents progress:** {}\n",
                single_line(value)
            ));
        }
        if let Some(value) = &issue.evidence {
            out.push_str(&format!("- **Evidence:** {}\n", single_line(value)));
        }
        if let Some(value) = &issue.assistance_needed {
            out.push_str(&format!(
                "- **Assistance or clarification that would help:** {}\n",
                single_line(value)
            ));
        }
        if let Some(value) = &issue.alternatives {
            out.push_str(&format!(
                "- **Alternative approaches:** {}\n",
                single_line(value)
            ));
        }
        if let Some(note) = &issue.resolution_note {
            out.push_str(&format!(
                "- **Resolution / answer:** {} (by {}, {})\n",
                single_line(note),
                issue.resolved_by.as_deref().unwrap_or("unknown"),
                issue
                    .resolved_at
                    .map(format_time)
                    .unwrap_or_else(|| "unknown time".into())
            ));
        }
        if let Some(note) = &issue.closure_note {
            out.push_str(&format!("- **Closure note:** {}\n", single_line(note)));
        }
        out.push('\n');
    }
    out
}

fn render_handoff(data: &ProjectionData) -> String {
    let detail = &data.detail;
    let order = &detail.order;
    let open_blockers = data
        .issues
        .iter()
        .filter(|issue| issue.kind == OrderIssueKind::Blocker && issue.status.is_open())
        .count();
    let open_questions = data
        .issues
        .iter()
        .filter(|issue| issue.kind == OrderIssueKind::Question && issue.status.is_open())
        .count();
    let mut out = String::new();
    out.push_str(&format!(
        "- **Order:** `{}` — {} · state `{}`\n- **Accepted assignment revision:** r{} — {}\n- **Assigned worker:** {}\n- **Last updated:** {}\n",
        order.id,
        single_line(&order.title),
        order.state.code(),
        order.current_assignment_revision,
        single_line(&detail.assignment.title),
        order
            .assigned_worker_id
            .as_deref()
            .map(|worker| format!("`{worker}`"))
            .unwrap_or_else(|| "not assigned".into()),
        format_time(order.updated_at)
    ));
    if let Some(checkpoint) = detail.checkpoints.first() {
        out.push_str(&format!(
            "- **Latest checkpoint/handoff:** `{}` (kind `{}`, by `{}`, at {}) — {}\n",
            checkpoint.id,
            checkpoint.kind.code(),
            checkpoint.created_by,
            format_time(checkpoint.created_at),
            single_line(&checkpoint.note)
        ));
        if let Some(step) = &checkpoint.pending_next_step {
            out.push_str(&format!("- **Pending next step:** {}\n", single_line(step)));
        }
    } else {
        out.push_str("- **Latest checkpoint/handoff:** none recorded yet\n");
    }
    out.push_str(&format!(
        "- **Open questions:** {open_questions} · **Open blockers:** {open_blockers}\n- **Tasks:** {}\n",
        task_counts(&detail.tasks)
    ));
    out.push_str("\n### Shared drawer artifacts\n\n");
    if detail.artifacts.is_empty() {
        out.push_str("_The shared drawer is empty._\n");
    } else {
        for artifact in &detail.artifacts {
            out.push_str(&format!(
                "- `{}` — revision r{} · sha256 `{}` · {} bytes\n",
                artifact.path,
                artifact.current_revision,
                artifact.current_sha256,
                artifact.size_bytes
            ));
        }
    }
    out.push_str(
        "\n### Safe resumption\n\nRead the accepted assignment, the shared drawer artifacts and the latest checkpoint above. A replacement participant continues from these shared artifacts without access to any former participant's private memory, personal mailbox or residential files.\n",
    );
    out
}

fn render_revisions(detail: &OrderDetail) -> String {
    let mut out = String::new();
    for revision in &detail.revisions {
        out.push_str(&format!(
            "- **r{}** — {} · proposed by `{}` at {}",
            revision.revision,
            single_line(&revision.title),
            revision.created_by,
            format_time(revision.created_at)
        ));
        if let Some(change_id) = &revision.change_request_id {
            out.push_str(&format!(" · change request `{change_id}`"));
        }
        out.push('\n');
        out.push_str(&format!(
            "  - Assignment: {}\n",
            single_line(&revision.assignment)
        ));
        if !revision.acceptance_criteria.is_empty() {
            out.push_str(&format!(
                "  - Acceptance criteria: {}\n",
                revision
                    .acceptance_criteria
                    .iter()
                    .map(|item| single_line(item))
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
    }
    for change in &detail.change_requests {
        out.push_str(&format!(
            "- Change request `{}` — {} · status `{}` · requested by `{}` · base revision r{}",
            change.id,
            single_line(&change.title),
            change.status.code(),
            change.requested_by,
            change.base_revision
        ));
        if let Some(decision_note) = &change.decision_note {
            out.push_str(&format!(" · note: {}", single_line(decision_note)));
        }
        out.push('\n');
        out.push_str(&format!("  - Reason: {}\n", single_line(&change.reason)));
    }
    out
}

fn render_revision_context(detail: &OrderDetail) -> String {
    let order = &detail.order;
    format!(
        "- **Order:** `{}` — {} · state `{}`\n- **Current accepted revision:** r{}\n- **Last updated:** {}\n- **Original assignment preserved:** r1\n- **Latest change request:** {}\n",
        order.id,
        single_line(&order.title),
        order.state.code(),
        order.current_assignment_revision,
        format_time(order.updated_at),
        detail
            .change_requests
            .last()
            .map(|change| format!(
                "`{}` {} ({})",
                change.id,
                single_line(&change.title),
                change.status.code()
            ))
            .unwrap_or_else(|| "none".into())
    )
}

fn render_evidence(data: &ProjectionData) -> String {
    let mut out = String::new();
    let mut any = false;
    for view in &data.detail.tasks {
        let Some(task) = &view.task else { continue };
        if let Some(evidence) = data.evidence_by_task.get(&task.id)
            && !evidence.is_empty()
        {
            any = true;
            out.push_str(&format!(
                "\nTask `{}` — {}\n\n",
                task.id,
                single_line(&task.title)
            ));
            for line in evidence_lines(evidence) {
                out.push_str(&line);
                out.push('\n');
            }
        }
    }
    if !any {
        out.push_str("_No verification evidence recorded yet; evidence is missing._\n");
    }
    out
}

fn render_inventory(data: &ProjectionData) -> String {
    let variant = data
        .documents
        .iter()
        .find(|record| record.state == OrderDocumentState::Active)
        .map(|record| record.template_variant)
        .unwrap_or(OrderDocumentTemplateVariant::General);
    let mut out = String::from(
        "| Document | File | Purpose | State | Template |\n| --- | --- | --- | --- | --- |\n",
    );
    for definition in ORDER_DOCUMENT_DEFINITIONS {
        let record = data
            .documents
            .iter()
            .find(|record| record.doc_key == definition.key);
        let state = match record {
            Some(record) if record.state == OrderDocumentState::Removed => "removed intentionally",
            Some(_) => "available",
            None => "not created",
        };
        let template = record
            .map(|record| format!("v{}", record.template_version))
            .unwrap_or_else(|| "—".into());
        let mapping = definition.mapped_names.join(", ");
        out.push_str(&format!(
            "| `{}` — {} | `{}` | {} | {state} | {template} |\n",
            definition.key,
            definition.title,
            definition.path,
            single_line(&format!("{} (names: {mapping})", definition.purpose)),
        ));
    }
    out.push_str(&format!(
        "\nTemplate variant: `{}` · current template version: v{} · optional documents are created only on request.\n",
        variant.code(),
        ORDER_DOCUMENT_TEMPLATE_VERSION
    ));
    out
}

pub fn render_document_blocks(
    data: &ProjectionData,
    doc_key: &str,
    variant: OrderDocumentTemplateVariant,
) -> BTreeMap<String, String> {
    let mut blocks = BTreeMap::new();
    match doc_key {
        "readme" => {
            blocks.insert("inventory".into(), render_inventory(data));
        }
        "assignment" => {
            blocks.insert("assignment".into(), render_assignment(&data.detail));
        }
        "implementation_plan" => {
            blocks.insert(
                "assignment_ref".into(),
                render_assignment_ref(&data.detail, variant),
            );
        }
        "implementation_status" => {
            blocks.insert("status".into(), render_status(data));
            blocks.insert("tasks".into(), render_tasks(&data.detail));
            blocks.insert("results".into(), render_results(data));
        }
        "decisions" => {
            blocks.insert("decisions".into(), render_decisions(&data.detail));
        }
        "issues" => {
            blocks.insert(
                "questions".into(),
                render_issues(&data.issues, OrderIssueKind::Question),
            );
            blocks.insert(
                "blockers".into(),
                render_issues(&data.issues, OrderIssueKind::Blocker),
            );
        }
        "development_handoff" => {
            blocks.insert("handoff".into(), render_handoff(data));
        }
        "change_log" => {
            blocks.insert("revisions".into(), render_revisions(&data.detail));
        }
        "impact_analysis" => {
            blocks.insert(
                "revision_context".into(),
                render_revision_context(&data.detail),
            );
        }
        "test_plan" => {
            blocks.insert("evidence".into(), render_evidence(data));
        }
        _ => {}
    }
    blocks
}

/// Render a single block with its title for handover briefs and standalone previews.
pub fn render_handover_brief(data: &ProjectionData, max_bytes: usize) -> String {
    let mut text = format!(
        "# Handover brief — {}\n\n{}",
        data.detail.order.id,
        render_handoff(data)
    );
    if text.len() > max_bytes {
        let mut cut = max_bytes;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str(
            "\n… [handover brief truncated; read DevelopmentHandoff.md sections for more]\n",
        );
    }
    text
}

// Keep block_title usable from this module's tests without re-exporting templates internals.
#[allow(dead_code)]
fn _block_title(doc_key: &str, block: &str) -> &'static str {
    block_title(doc_key, block)
}

#[allow(dead_code)]
fn _single_line(value: &str) -> String {
    single_line(value)
}

#[allow(dead_code)]
fn _task_state(task: &DurableTaskRecord) -> &'static str {
    task.state.code()
}
