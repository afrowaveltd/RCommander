//! ORD.1 order task integration over the existing durable Task store.
//!
//! Orders coordinate existing `DurableTaskRecord`s; every task created through an order is
//! stored by the shared `SqliteTaskStore` and linked here to the order and assignment revision.
//! Standalone tasks remain untouched and are never implicitly adopted.

use super::*;
use crate::durable_tasks::{DurableTaskRecord, EvidenceReference, TaskState, TaskStore};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderTaskView {
    pub link: OrderTaskLink,
    #[serde(default)]
    pub task: Option<DurableTaskRecord>,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitTaskRequest {
    pub title: String,
    pub objective: String,
    #[serde(default)]
    pub task_type: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub responsible_worker_id: Option<String>,
    #[serde(default)]
    pub parent_task_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordTaskEvidenceRequest {
    pub kind: String,
    pub label: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub location_ref: Option<String>,
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderEvidenceReceipt {
    pub evidence: EvidenceReference,
    pub order_id: String,
    /// Originating task assignment revision (provenance). Never silently becomes the active
    /// revision merely because the active revision changed before evidence arrived.
    pub assignment_revision: u32,
    pub origin_assignment_revision: u32,
    pub received_assignment_revision: u32,
    pub content_trust: String,
}

impl OrderService {
    pub(super) fn load_order_task_view(
        &self,
        actor: &OrderActor,
        order_id: &str,
        task_id: &str,
    ) -> Result<OrderTaskView, OrderError> {
        let link = self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
            load_task_link_conn(conn, order_id, task_id)?.ok_or_else(|| {
                OrderError::new(
                    "order_task_not_found",
                    "The task does not belong to this order.",
                )
            })
        })?;
        let task = self.store.load_task(task_id).map_err(OrderError::from)?;
        Ok(OrderTaskView {
            link,
            task,
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        })
    }

    pub fn submit_task(
        &self,
        actor: &OrderActor,
        order_id: &str,
        request: SubmitTaskRequest,
        now: i64,
    ) -> Result<OrderTaskView, OrderError> {
        validate_required("task title", &request.title, 800)?;
        if request.title.chars().count() > 200 {
            return Err(invalid("Task title must be at most 200 characters."));
        }
        validate_required("task objective", &request.objective, 8000)?;
        if request.objective.chars().count() > 2000 {
            return Err(invalid("Task objective must be at most 2000 characters."));
        }
        let task_type = request
            .task_type
            .unwrap_or_else(|| "order_work".to_string());
        let domain = request
            .domain
            .unwrap_or_else(|| "workplace.order".to_string());
        if task_type.is_empty() || task_type.chars().count() > 64 {
            return Err(invalid("Task type must be 1..=64 characters."));
        }
        if domain.is_empty() || domain.chars().count() > 64 {
            return Err(invalid("Task domain must be 1..=64 characters."));
        }
        let (order, _) = self.with_read(|conn| {
            let (order, _) =
                self.authorize_conn(conn, actor, order_id, OrderCapability::ManageTasks)?;
            if order.state != OrderState::Active {
                return Err(OrderError::new(
                    "order_not_active",
                    "Tasks can be submitted only while the order is active.",
                ));
            }
            Ok((order, ()))
        })?;
        let responsible = if let Some(worker) = &request.responsible_worker_id {
            validate_principal(worker)?;
            let participant = self.with_read(|conn| {
                self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
                load_participant_conn(conn, order_id, worker)
            })?;
            match participant {
                Some(participant)
                    if participant.state == ParticipantState::Active
                        && participant.role != OrderRole::Observer => {}
                _ => {
                    return Err(OrderError::new(
                        "order_participant_not_available",
                        "The responsible worker must be an active non-observer participant.",
                    ));
                }
            }
            Some(worker.clone())
        } else if actor.is_owner() {
            order.assigned_worker_id.clone()
        } else {
            let participant = self.with_read(|conn| {
                self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
                load_participant_conn(conn, order_id, actor.principal_id())
            })?;
            if participant
                .as_ref()
                .is_some_and(|participant| participant.role == OrderRole::Worker)
            {
                Some(actor.principal_id().to_string())
            } else {
                order.assigned_worker_id.clone()
            }
        };
        if let Some(parent_id) = &request.parent_task_id {
            let linked = self.with_read(|conn| {
                self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
                load_task_link_conn(conn, order_id, parent_id)
            })?;
            if linked.is_none() {
                return Err(OrderError::new(
                    "order_task_not_found",
                    "The parent task does not belong to this order.",
                ));
            }
        }
        let mut task = DurableTaskRecord::new(
            &format!("task:{}", rc_core::random::random_hex(12)),
            request.title.trim(),
            &request.objective,
            &task_type,
            &domain,
            now,
        )?;
        task.requester_id = Some(order.requester_id.clone());
        task.responsible_agent_id = responsible.clone();
        task.project_ref = Some(order_id.to_string());
        task.workspace_ref = Some(format!("order:{order_id}:drawer"));
        task.seal();
        let revision = task.new_revision(&task.title, &task.objective, now, None)?;
        let relation = if request.parent_task_id.is_some() {
            "child"
        } else {
            "primary"
        };
        if let Some(parent_id) = &request.parent_task_id {
            self.store
                .register_child(parent_id, &task, &revision, "child", now)
                .map_err(OrderError::from)?;
        } else {
            self.store
                .create_task(&task, &revision)
                .map_err(OrderError::from)?;
        }
        let task_id = task.id.clone();
        let record_result = self.with_write(|tx| {
            let (latest_order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::ManageTasks)?;
            if latest_order.state != OrderState::Active {
                return Err(OrderError::new(
                    "order_not_active",
                    "Tasks can be submitted only while the order is active.",
                ));
            }
            // Bind the task to the assignment revision present at the commit boundary, not a
            // revision read before the task row was prepared.
            let link = OrderTaskLink {
                order_id: order_id.to_string(),
                task_id: task_id.clone(),
                assignment_revision: latest_order.current_assignment_revision,
                relation: relation.to_string(),
                created_by: actor.principal_id().to_string(),
                created_at: now,
            };
            tx.execute(
                "INSERT INTO order_tasks(order_id, task_id, assignment_revision, relation, \
                 created_by, created_at) VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    link.order_id,
                    link.task_id,
                    link.assignment_revision as i64,
                    link.relation,
                    link.created_by,
                    link.created_at,
                ],
            )
            .map_err(map_sql_error)?;
            append_event_refs_tx(
                tx,
                &latest_order,
                actor,
                "task_created",
                &bounded(&format!("Task created: {}", task.title), 200),
                serde_json::json!({
                    "task_id": task.id,
                    "title": task.title,
                    "state": task.state.code(),
                    "parent_task_id": request.parent_task_id,
                    "responsible_worker_id": responsible,
                    "relation": relation,
                    "assignment_revision": latest_order.current_assignment_revision,
                    "origin_assignment_revision": latest_order.current_assignment_revision,
                }),
                OrderEventRefs {
                    task_id: Some(&task.id),
                    scope: Some("task"),
                    assignment_revision: Some(latest_order.current_assignment_revision),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            Ok(())
        });
        if let Err(error) = record_result {
            // Remove the orphaned standalone task if the order link could not be committed.
            let _ = self.store.delete_task(&task_id);
            return Err(error);
        }
        self.sync_documents_best_effort(actor, order_id, now);
        self.load_order_task_view(actor, order_id, &task_id)
    }

    pub fn list_tasks(
        &self,
        actor: &OrderActor,
        order_id: &str,
    ) -> Result<Vec<OrderTaskView>, OrderError> {
        let links = self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
            load_task_links_conn(conn, order_id)
        })?;
        let mut out = Vec::new();
        for link in links {
            let task = self
                .store
                .load_task(&link.task_id)
                .map_err(OrderError::from)?;
            out.push(OrderTaskView {
                link,
                task,
                content_trust: ORDER_CONTENT_TRUST.to_string(),
            });
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn transition_task(
        &self,
        actor: &OrderActor,
        order_id: &str,
        task_id: &str,
        expected_revision: u64,
        next: TaskState,
        note: Option<String>,
        now: i64,
    ) -> Result<OrderTaskView, OrderError> {
        if let Some(note) = &note {
            validate_text("transition note", note, MAX_ORDER_SHORT_TEXT_BYTES)?;
        }
        self.with_read(|conn| {
            let (order, _) =
                self.authorize_conn(conn, actor, order_id, OrderCapability::ManageTasks)?;
            if order.state != OrderState::Active {
                return Err(OrderError::new(
                    "order_not_active",
                    "Task transitions require an active order.",
                ));
            }
            let Some(link) = load_task_link_conn(conn, order_id, task_id)? else {
                return Err(OrderError::new(
                    "order_task_not_found",
                    "The task does not belong to this order.",
                ));
            };
            if let Some(change_id) =
                interventions::task_blocked_by_change_conn(conn, order_id, task_id)?
                && next != TaskState::Cancelled
            {
                return Err(OrderError::new(
                    "order_task_blocked_pending_adaptation",
                    format!(
                        "Task `{}` (assignment r{}) is blocked pending adaptation/verification of change request `{}`; only cancellation is allowed until verification completes.",
                        task_id, link.assignment_revision, change_id
                    ),
                ));
            }
            Ok(())
        })?;
        let task = self
            .store
            .transition_task(task_id, expected_revision, next, now, note.as_deref())
            .map_err(OrderError::from)?;
        self.with_write(|tx| {
            let (latest_order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::ManageTasks)?;
            let link = load_task_link_tx(tx, order_id, task_id)?.ok_or_else(|| {
                OrderError::new(
                    "order_task_not_found",
                    "The task does not belong to this order.",
                )
            })?;
            append_event_refs_tx(
                tx,
                &latest_order,
                actor,
                "task_transition",
                &bounded(
                    &format!("Task `{}` transitioned to {}", task.title, next.code()),
                    200,
                ),
                serde_json::json!({
                    "task_id": task_id,
                    "from_state": "changed",
                    "to_state": next.code(),
                    "task_revision": task.record_revision,
                    "note": note,
                    "technical_failure": next == TaskState::Failed,
                    "origin_assignment_revision": link.assignment_revision,
                    "active_assignment_revision": latest_order.current_assignment_revision,
                }),
                OrderEventRefs {
                    task_id: Some(task_id),
                    scope: Some("task"),
                    assignment_revision: Some(link.assignment_revision),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        self.load_order_task_view(actor, order_id, task_id)
    }

    pub fn record_task_evidence(
        &self,
        actor: &OrderActor,
        order_id: &str,
        task_id: &str,
        request: RecordTaskEvidenceRequest,
        now: i64,
    ) -> Result<OrderEvidenceReceipt, OrderError> {
        validate_required("evidence kind", &request.kind, 64)?;
        validate_required("evidence label", &request.label, 200)?;
        if request.kind.chars().count() > 64 {
            return Err(invalid("Evidence kind must be at most 64 characters."));
        }
        if request.label.chars().count() > 200 {
            return Err(invalid("Evidence label must be at most 200 characters."));
        }
        if let Some(summary) = &request.summary {
            validate_text("evidence summary", summary, MAX_ORDER_SHORT_TEXT_BYTES)?;
        }
        if let Some(location) = &request.location_ref {
            validate_text("evidence location", location, 512)?;
        }
        if let Some(digest) = &request.digest {
            validate_text("evidence digest", digest, 160)?;
        }
        self.with_read(|conn| {
            let (order, _) =
                self.authorize_conn(conn, actor, order_id, OrderCapability::ManageTasks)?;
            if order.state != OrderState::Active {
                return Err(OrderError::new(
                    "order_not_active",
                    "Task evidence requires an active order.",
                ));
            }
            if load_task_link_conn(conn, order_id, task_id)?.is_none() {
                return Err(OrderError::new(
                    "order_task_not_found",
                    "The task does not belong to this order.",
                ));
            }
            if let Some(change_id) =
                interventions::task_blocked_by_change_conn(conn, order_id, task_id)?
            {
                return Err(OrderError::new(
                    "order_task_blocked_pending_adaptation",
                    format!(
                        "Task `{task_id}` is blocked pending adaptation/verification of change request `{change_id}`; partial results already recorded are preserved, but new evidence cannot be published as current until verification completes."
                    ),
                ));
            }
            Ok(())
        })?;
        let evidence = EvidenceReference {
            id: format!("evd:{}", rc_core::random::random_hex(12)),
            task_id: task_id.to_string(),
            attempt_id: None,
            kind: request.kind.clone(),
            label: request.label.clone(),
            location_ref: request.location_ref.clone(),
            digest: request.digest.clone(),
            size_bytes: request.size_bytes,
            summary: request.summary.clone(),
            created_at: now,
        };
        let mut provenance = None;
        self.with_write(|tx| {
            let (latest_order, _) =
                self.authorize_tx(tx, actor, order_id, OrderCapability::ManageTasks)?;
            if latest_order.state != OrderState::Active {
                return Err(OrderError::new(
                    "order_not_active",
                    "Task evidence requires an active order.",
                ));
            }
            let link = load_task_link_tx(tx, order_id, task_id)?.ok_or_else(|| {
                OrderError::new(
                    "order_task_not_found",
                    "The task does not belong to this order.",
                )
            })?;
            if let Some(change_id) =
                interventions::task_blocked_by_change_tx(tx, order_id, task_id)?
            {
                return Err(OrderError::new(
                    "order_task_blocked_pending_adaptation",
                    format!(
                        "Task `{task_id}` is blocked pending adaptation/verification of change request `{change_id}`."
                    ),
                ));
            }
            crate::durable_tasks::record_evidence_in_tx(tx, &evidence)
                .map_err(OrderError::from)?;
            let origin = link.assignment_revision;
            let received = latest_order.current_assignment_revision;
            let mut record = OrderEvidenceProvenance {
                schema_version: ORDER_SCHEMA_VERSION,
                evidence_id: evidence.id.clone(),
                order_id: order_id.to_string(),
                task_id: task_id.to_string(),
                origin_assignment_revision: origin,
                received_assignment_revision: received,
                recorded_by: actor.principal_id().to_string(),
                recorded_at: now,
                kind: evidence.kind.clone(),
                label: evidence.label.clone(),
                record_digest: String::new(),
            };
            record.seal();
            interventions::insert_evidence_provenance_tx(tx, &record)?;
            append_event_refs_tx(
                tx,
                &latest_order,
                actor,
                "task_evidence_recorded",
                &bounded(&format!("Evidence: {}", evidence.label), 200),
                serde_json::json!({
                    "evidence_id": evidence.id,
                    "task_id": task_id,
                    "kind": evidence.kind,
                    "label": evidence.label,
                    "summary": evidence.summary,
                    "location_ref": evidence.location_ref,
                    "digest": evidence.digest,
                    "size_bytes": evidence.size_bytes,
                    "origin_assignment_revision": origin,
                    "received_assignment_revision": received,
                    "active_assignment_revision": received,
                    "requires_compatibility_review": origin != received,
                }),
                OrderEventRefs {
                    task_id: Some(task_id),
                    scope: Some("evidence"),
                    assignment_revision: Some(origin),
                    ..OrderEventRefs::default()
                },
                now,
            )?;
            provenance = Some((origin, received));
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        let (origin, received) = provenance.expect("evidence provenance committed");
        Ok(OrderEvidenceReceipt {
            evidence,
            order_id: order_id.to_string(),
            assignment_revision: origin,
            origin_assignment_revision: origin,
            received_assignment_revision: received,
            content_trust: ORDER_CONTENT_TRUST.to_string(),
        })
    }
}

pub(super) fn load_task_link_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
    task_id: &str,
) -> Result<Option<OrderTaskLink>, OrderError> {
    conn.query_row(
        "SELECT order_id, task_id, assignment_revision, relation, created_by, created_at \
         FROM order_tasks WHERE order_id = ?1 AND task_id = ?2",
        params![order_id, task_id],
        |row| {
            Ok(OrderTaskLink {
                order_id: row.get(0)?,
                task_id: row.get(1)?,
                assignment_revision: row.get::<_, i64>(2)? as u32,
                relation: row.get(3)?,
                created_by: row.get(4)?,
                created_at: row.get(5)?,
            })
        },
    )
    .optional()
    .map_err(|error| OrderError::from(map_sql_error(error)))
}
