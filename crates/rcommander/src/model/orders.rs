//! Workplace Orders model state and owner-admin workflows for ORD.1.
//!
//! The native Workplace Orders section reads and acts through `rc_runtime::orders`; no separate
//! UI state store exists beyond session form fields and cached snapshots. The local owner is the
//! trusted administrator here; external participants are authenticated through MCP sessions.

use super::Model;
use super::workplace::WorkplaceSelection;
use rc_runtime::durable_tasks::TaskState;
use rc_runtime::orders::{
    AddCommentRequest, AddDecisionRequest, AddIssueRequest, AddTaskDependencyRequest,
    AssignmentChangeRequest, CreateOrderRequest, DocumentConflictResolution, DocumentHandoverBrief,
    InviteParticipantRequest, OrderActor, OrderEventDeliveryStatus, OrderEventQuery,
    OrderEventRecord, OrderImpactReport, OrderIssueKind, OrderIssueList, OrderIssueStatus,
    OrderOutcome, OrderRole, OrderService, OrderSummary, OrderTaskView,
    RecordAdaptationCompatibilityRequest, RecordAdaptationFailureRequest,
    RecordAdaptationImplementationRequest, RecordAdaptationTestsRequest,
    RecordAdaptationVerificationRequest, ReviewEvidenceCompatibilityRequest, SubmitTaskRequest,
    WriteArtifactRequest,
};

fn now() -> i64 {
    chrono::Local::now().timestamp()
}

fn split_form_list(value: &str) -> Vec<String> {
    value
        .split(['\n', ';'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

struct OrderRefreshSnapshot {
    orders: Vec<OrderSummary>,
    detail: Option<rc_runtime::orders::OrderDetail>,
    events: Vec<OrderEventRecord>,
    cursor: i64,
}

#[derive(Clone, Debug, Default)]
pub struct OrderUiState {
    pub orders: Vec<OrderSummary>,
    pub selected_detail: Option<rc_runtime::orders::OrderDetail>,
    pub events: Vec<OrderEventRecord>,
    pub event_cursor: i64,
    pub error: Option<(String, String)>,
    pub status: Option<String>,
    pub create_open: bool,
    pub create_requester: String,
    pub create_title: String,
    pub create_description: String,
    pub create_assignment: String,
    pub artifact_path: String,
    pub artifact_content: String,
    pub artifact_expected_revision: String,
    pub artifact_summary: String,
    pub artifact_view: Option<rc_runtime::orders::OrderArtifactContent>,
    pub comment_body: String,
    pub comment_artifact: String,
    pub comment_line: String,
    pub decision_title: String,
    pub decision_body: String,
    pub invite_principal: String,
    pub invite_role: String,
    pub task_title: String,
    pub task_objective: String,
    pub note: String,
    pub cancel_reason: String,
    pub outcome: String,
    pub export_preview: Option<String>,
    pub documents: Vec<rc_runtime::orders::OrderDocumentSummary>,
    pub selected_document: Option<rc_runtime::orders::OrderDocumentView>,
    pub document_editor: String,
    pub document_expected_revision: String,
    pub document_dirty: bool,
    pub handover_brief: Option<DocumentHandoverBrief>,
    pub issues: Option<OrderIssueList>,
    pub issue_kind: String,
    pub issue_title: String,
    pub issue_body: String,
    pub issue_what_attempted: String,
    pub issue_prevents_progress: String,
    pub issue_evidence: String,
    pub issue_assistance_needed: String,
    pub issue_alternatives: String,
    pub issue_owner: String,
    pub issue_note: String,
    pub delivery_status: Option<OrderEventDeliveryStatus>,
    pub impact_report: Option<OrderImpactReport>,
    pub inspected_change_id: String,
    pub change_title: String,
    pub change_description: String,
    pub change_assignment: String,
    pub change_reason: String,
    pub change_criteria: String,
    pub adaptation_summary: String,
    pub adaptation_test_refs: String,
    pub adaptation_artifact_paths: String,
    pub adaptation_verification_refs: String,
    pub adaptation_tests_passed: String,
    pub adaptation_kind: String,
    pub adaptation_next_repair: String,
    pub dependency_task_id: String,
    pub dependency_depends_on: String,
    pub evidence_compat_id: String,
    pub evidence_compat_target: String,
    pub evidence_compat_rationale: String,
    pub evidence_compat_compatible: bool,
}

impl Model {
    fn orders_actor() -> OrderActor {
        OrderActor::owner()
    }

    pub fn orders_service(&self) -> Result<OrderService, (String, String)> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err((
                "order_storage_error".into(),
                "The profile session database is unavailable.".into(),
            ));
        };
        let root = self.config_dir().join("orders");
        Ok(OrderService::new(store, root))
    }

    fn order_set_error(&mut self, code: &str, message: &str) {
        self.orders_ui.error = Some((code.to_string(), message.to_string()));
        self.orders_ui.status = None;
    }

    fn order_set_status(&mut self, message: impl Into<String>) {
        self.orders_ui.status = Some(message.into());
        self.orders_ui.error = None;
    }

    pub fn orders_refresh(&mut self) {
        let result = (|| -> Result<OrderRefreshSnapshot, (String, String)> {
            let service = self.orders_service()?;
            let actor = Self::orders_actor();
            let orders = service
                .list_orders(&actor)
                .map_err(|error| (error.code().to_string(), error.message().to_string()))?;
            let selected = match &self.workplace.selection {
                WorkplaceSelection::Order(id) => Some(id.clone()),
                _ => self
                    .orders_ui
                    .selected_detail
                    .as_ref()
                    .map(|detail| detail.order.id.clone()),
            };
            let detail = match selected {
                Some(id) if orders.iter().any(|order| order.id == id) => Some(
                    service
                        .get_order(&actor, &id)
                        .map_err(|error| (error.code().to_string(), error.message().to_string()))?,
                ),
                _ => None,
            };
            let (events, cursor) = match &detail {
                Some(detail) => {
                    let page = service
                        .events(
                            &actor,
                            &detail.order.id,
                            &OrderEventQuery {
                                after_seq: 0,
                                limit: Some(200),
                            },
                        )
                        .map_err(|error| (error.code().to_string(), error.message().to_string()))?;
                    let cursor = page.next_cursor;
                    (page.events, cursor)
                }
                None => (Vec::new(), 0),
            };
            Ok(OrderRefreshSnapshot {
                orders,
                detail,
                events,
                cursor,
            })
        })();
        match result {
            Ok(snapshot) => {
                self.orders_ui.orders = snapshot.orders;
                self.orders_ui.selected_detail = snapshot.detail;
                self.orders_ui.events = snapshot.events;
                self.orders_ui.event_cursor = snapshot.cursor;
                self.orders_ui.error = None;
                self.order_docs_and_issues_refresh();
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn select_workplace_order(&mut self, order_id: &str) {
        self.workplace.selection = WorkplaceSelection::Order(order_id.to_string());
        self.orders_ui.create_open = false;
        self.orders_ui.export_preview = None;
        self.orders_ui.artifact_view = None;
        self.orders_refresh();
    }

    pub fn orders_toggle_create(&mut self) {
        self.orders_ui.create_open = !self.orders_ui.create_open;
        self.orders_ui.error = None;
        self.orders_ui.status = None;
    }

    fn order_after_mutation(&mut self, order_id: Option<String>, message: &str) {
        if let Some(id) = order_id {
            self.workplace.selection = WorkplaceSelection::Order(id);
        }
        self.order_set_status(message);
        self.orders_refresh();
        // Restore the status after refresh clears errors only.
        self.orders_ui.status = Some(message.to_string());
    }

    pub fn create_order_from_form(&mut self) {
        let requester = if self.orders_ui.create_requester.trim().is_empty() {
            None
        } else {
            Some(self.orders_ui.create_requester.trim().to_string())
        };
        let result = self.orders_service().and_then(|service| {
            service
                .create_order(
                    &Self::orders_actor(),
                    CreateOrderRequest {
                        requester_id: requester,
                        title: self.orders_ui.create_title.trim().to_string(),
                        description: self.orders_ui.create_description.clone(),
                        assignment: self.orders_ui.create_assignment.clone(),
                        acceptance_criteria: Vec::new(),
                    },
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(detail) => {
                self.orders_ui.create_open = false;
                self.orders_ui.create_title.clear();
                self.orders_ui.create_description.clear();
                self.orders_ui.create_assignment.clear();
                self.orders_ui.create_requester.clear();
                self.order_after_mutation(Some(detail.order.id), "Order created.");
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    fn order_lifecycle(&mut self, method: &str, extra: Option<&str>) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let id = detail.order.id.clone();
        let result = self.orders_service().and_then(|service| {
            let actor = Self::orders_actor();
            let timestamp = now();
            let outcome = match method {
                "activate" => service.activate_order(&actor, &id, timestamp),
                "pause" => service.pause_order(&actor, &id, extra.map(str::to_string), timestamp),
                "resume" => service.resume_order(&actor, &id, extra.map(str::to_string), timestamp),
                "complete" => {
                    let outcome = OrderOutcome::parse(extra.unwrap_or("delivered"))
                        .unwrap_or(OrderOutcome::Delivered);
                    service.complete_order(&actor, &id, outcome, None, timestamp)
                }
                "cancel" => service.cancel_order(
                    &actor,
                    &id,
                    extra.unwrap_or("cancelled in Workplace").to_string(),
                    timestamp,
                ),
                _ => {
                    return Err((
                        "order_invalid_arguments".into(),
                        "unknown lifecycle action".into(),
                    ));
                }
            };
            outcome.map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(detail) => self.order_after_mutation(Some(detail.order.id), "Order updated."),
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_activate(&mut self) {
        self.order_lifecycle("activate", None);
    }
    pub fn order_pause(&mut self) {
        let note = if self.orders_ui.note.trim().is_empty() {
            None
        } else {
            Some(self.orders_ui.note.clone())
        };
        self.order_lifecycle("pause", note.as_deref());
    }
    pub fn order_resume(&mut self) {
        self.order_lifecycle("resume", None);
    }
    pub fn order_complete(&mut self) {
        let outcome = self.orders_ui.outcome.clone();
        self.order_lifecycle("complete", Some(outcome.as_str()));
    }
    pub fn order_cancel(&mut self) {
        let reason = if self.orders_ui.cancel_reason.trim().is_empty() {
            "cancelled in Workplace".to_string()
        } else {
            self.orders_ui.cancel_reason.clone()
        };
        self.order_lifecycle("cancel", Some(reason.as_str()));
    }

    pub fn order_invite_participant(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let role = OrderRole::parse(&self.orders_ui.invite_role).unwrap_or(OrderRole::Worker);
        let result = self.orders_service().and_then(|service| {
            service
                .invite_participant(
                    &Self::orders_actor(),
                    &detail.order.id,
                    InviteParticipantRequest {
                        principal_id: self.orders_ui.invite_principal.trim().to_string(),
                        role,
                        capabilities: None,
                    },
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(detail) => {
                self.orders_ui.invite_principal.clear();
                self.order_after_mutation(Some(detail.order.id), "Participant invited.");
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_remove_participant(&mut self, principal_id: &str) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .remove_participant(&Self::orders_actor(), &detail.order.id, principal_id, now())
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(detail) => self.order_after_mutation(
                Some(detail.order.id),
                "Participant removed; shared drawer preserved.",
            ),
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_read_artifact(&mut self, reference: &str, revision: Option<u32>) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .read_artifact(
                    &Self::orders_actor(),
                    &detail.order.id,
                    reference,
                    revision,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(content) => {
                self.orders_ui.artifact_path = content.path.clone();
                self.orders_ui.artifact_content = content.content.clone();
                self.orders_ui.artifact_expected_revision = content.revision.to_string();
                self.orders_ui.artifact_view = Some(content);
                self.order_set_status("Artifact loaded.");
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_save_artifact(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let expected = match self
            .orders_ui
            .artifact_expected_revision
            .trim()
            .parse::<u64>()
        {
            Ok(value) => value,
            Err(_) => {
                self.order_set_error(
                    "order_invalid_arguments",
                    "Expected revision must be an integer (0 creates).",
                );
                return;
            }
        };
        let summary = if self.orders_ui.artifact_summary.trim().is_empty() {
            None
        } else {
            Some(self.orders_ui.artifact_summary.clone())
        };
        let result = self.orders_service().and_then(|service| {
            service
                .write_artifact(
                    &Self::orders_actor(),
                    &detail.order.id,
                    WriteArtifactRequest {
                        path: self.orders_ui.artifact_path.trim().to_string(),
                        content: self.orders_ui.artifact_content.clone(),
                        expected_revision: expected,
                        summary,
                    },
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(receipt) => {
                let reference = receipt.artifact.id.clone();
                let revision = receipt.revision.revision;
                self.order_after_mutation(Some(detail.order.id), "Artifact saved.");
                self.order_read_artifact(&reference, Some(revision));
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_add_comment(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let body = self.orders_ui.comment_body.clone();
        if body.trim().is_empty() {
            self.order_set_error("order_invalid_arguments", "Comment body is required.");
            return;
        }
        let artifact = if self.orders_ui.comment_artifact.trim().is_empty() {
            None
        } else {
            Some(self.orders_ui.comment_artifact.trim().to_string())
        };
        let line = if self.orders_ui.comment_line.trim().is_empty() {
            None
        } else {
            match self.orders_ui.comment_line.trim().parse::<u32>() {
                Ok(value) if value >= 1 => Some(value),
                _ => {
                    self.order_set_error(
                        "order_invalid_arguments",
                        "Comment line must be a positive integer.",
                    );
                    return;
                }
            }
        };
        let (artifact_id, artifact_path) = match artifact {
            Some(reference) if reference.starts_with("art:") => (Some(reference), None),
            Some(reference) => (None, Some(reference)),
            None => (None, None),
        };
        let result = self.orders_service().and_then(|service| {
            service
                .add_comment(
                    &Self::orders_actor(),
                    &detail.order.id,
                    AddCommentRequest {
                        artifact_id,
                        artifact_path,
                        artifact_revision: None,
                        line,
                        column: None,
                        body,
                    },
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(_) => {
                self.orders_ui.comment_body.clear();
                self.orders_ui.comment_line.clear();
                self.order_after_mutation(Some(detail.order.id), "Comment added.");
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_add_decision(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let title = self.orders_ui.decision_title.trim().to_string();
        let body = self.orders_ui.decision_body.clone();
        if title.is_empty() || body.trim().is_empty() {
            self.order_set_error(
                "order_invalid_arguments",
                "Decision title and body are required.",
            );
            return;
        }
        let result = self.orders_service().and_then(|service| {
            service
                .add_decision(
                    &Self::orders_actor(),
                    &detail.order.id,
                    AddDecisionRequest {
                        title,
                        body,
                        alternatives: None,
                        unresolved: None,
                    },
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(_) => {
                self.orders_ui.decision_title.clear();
                self.orders_ui.decision_body.clear();
                self.order_after_mutation(Some(detail.order.id), "Decision recorded.");
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_submit_task(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let title = self.orders_ui.task_title.trim().to_string();
        let objective = self.orders_ui.task_objective.clone();
        if title.is_empty() || objective.trim().is_empty() {
            self.order_set_error(
                "order_invalid_arguments",
                "Task title and objective are required.",
            );
            return;
        }
        let result = self.orders_service().and_then(|service| {
            service
                .submit_task(
                    &Self::orders_actor(),
                    &detail.order.id,
                    SubmitTaskRequest {
                        title,
                        objective,
                        task_type: None,
                        domain: None,
                        responsible_worker_id: None,
                        parent_task_id: None,
                    },
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(_) => {
                self.orders_ui.task_title.clear();
                self.orders_ui.task_objective.clear();
                self.order_after_mutation(Some(detail.order.id), "Task submitted to the order.");
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_handoff(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let target = self.orders_ui.invite_principal.trim().to_string();
        if target.is_empty() {
            self.order_set_error(
                "order_invalid_arguments",
                "Enter the target participant principal for handoff.",
            );
            return;
        }
        let note = if self.orders_ui.note.trim().is_empty() {
            "Handoff from Workplace".to_string()
        } else {
            self.orders_ui.note.clone()
        };
        let result = self.orders_service().and_then(|service| {
            service
                .handoff(
                    &Self::orders_actor(),
                    &detail.order.id,
                    &target,
                    note,
                    None,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(_) => {
                self.order_after_mutation(Some(detail.order.id), "Work handed off with checkpoint.")
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_takeover(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let note = if self.orders_ui.note.trim().is_empty() {
            "Takeover from Workplace".to_string()
        } else {
            self.orders_ui.note.clone()
        };
        let result = self.orders_service().and_then(|service| {
            service
                .takeover(&Self::orders_actor(), &detail.order.id, note, None, now())
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(_) => {
                self.order_after_mutation(Some(detail.order.id), "Takeover checkpoint recorded.")
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_checkpoint(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let note = if self.orders_ui.note.trim().is_empty() {
            "Checkpoint from Workplace".to_string()
        } else {
            self.orders_ui.note.clone()
        };
        let result = self.orders_service().and_then(|service| {
            service
                .checkpoint(&Self::orders_actor(), &detail.order.id, note, None, now())
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(_) => self.order_after_mutation(Some(detail.order.id), "Checkpoint recorded."),
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_accept_change(&mut self, change_id: &str) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let expected = detail.order.record_revision;
        let result = self.orders_service().and_then(|service| {
            service
                .accept_assignment_change(
                    &Self::orders_actor(),
                    &detail.order.id,
                    change_id,
                    Some(expected),
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(detail) => {
                self.order_after_mutation(Some(detail.order.id), "Assignment revision accepted.")
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_reject_change(&mut self, change_id: &str) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let note = if self.orders_ui.note.trim().is_empty() {
            None
        } else {
            Some(self.orders_ui.note.clone())
        };
        let result = self.orders_service().and_then(|service| {
            service
                .reject_assignment_change(
                    &Self::orders_actor(),
                    &detail.order.id,
                    change_id,
                    note,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(_) => {
                self.order_after_mutation(Some(detail.order.id), "Assignment change rejected.")
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_refresh_export(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .export_order(&Self::orders_actor(), &detail.order.id, now())
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(export) => {
                self.orders_ui.export_preview =
                    Some(serde_json::to_string_pretty(&export).unwrap_or_else(|_| "{}".into()));
                self.order_set_status("Authorized order export preview ready.");
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_docs_and_issues_refresh(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            self.orders_ui.documents.clear();
            self.orders_ui.selected_document = None;
            self.orders_ui.issues = None;
            self.orders_ui.delivery_status = None;
            self.orders_ui.impact_report = None;
            return;
        };
        let order_id = detail.order.id.clone();
        let result = self.orders_service().and_then(|service| {
            let actor = Self::orders_actor();
            let documents = service
                .list_documents(&actor, &order_id)
                .map_err(|error| (error.code().to_string(), error.message().to_string()))?;
            let issues = service
                .list_issues(&actor, &order_id)
                .map_err(|error| (error.code().to_string(), error.message().to_string()))?;
            let selected = match &self.orders_ui.selected_document {
                Some(view) if !self.orders_ui.document_dirty => {
                    let key = view.summary.doc_key.clone();
                    service
                        .read_document(&actor, &order_id, &key, None, now())
                        .ok()
                }
                Some(view) => Some(view.clone()),
                None => None,
            };
            Ok((documents, issues, selected))
        });
        match result {
            Ok((documents, issues, selected)) => {
                self.orders_ui.documents = documents;
                self.orders_ui.issues = Some(issues);
                if let Some(view) = selected {
                    if !self.orders_ui.document_dirty {
                        self.orders_ui.document_editor = view.content.clone();
                        self.orders_ui.document_expected_revision = view
                            .summary
                            .artifact_revision
                            .map(|revision| revision.to_string())
                            .unwrap_or_default();
                    }
                    self.orders_ui.selected_document = Some(view);
                }
                self.order_delivery_status_refresh();
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_delivery_status_refresh(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            self.orders_ui.delivery_status = None;
            return;
        };
        if let Ok(service) = self.orders_service()
            && let Ok(status) =
                service.event_delivery_status(&Self::orders_actor(), &detail.order.id)
        {
            self.orders_ui.delivery_status = Some(status);
        }
    }

    pub fn order_deliver_events(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .deliver_events(&Self::orders_actor(), &detail.order.id, 0, Some(200), now())
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(page) => {
                let message = format!(
                    "Delivered {} event(s) through sequence {}; acknowledged {}.",
                    page.events.len(),
                    page.delivered_seq,
                    page.acknowledged_seq
                );
                self.order_after_mutation(Some(detail.order.id), &message);
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_mark_events_delivered(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let Some(status) = self.orders_ui.delivery_status.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .mark_events_delivered(
                    &Self::orders_actor(),
                    &detail.order.id,
                    status.latest_event_seq,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(seq) => self.order_after_mutation(
                Some(detail.order.id),
                &format!("Delivery cursor advanced to {seq}."),
            ),
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_request_change(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let criteria: Vec<String> = split_form_list(&self.orders_ui.change_criteria);
        let request = AssignmentChangeRequest {
            title: self.orders_ui.change_title.trim().to_string(),
            description: self.orders_ui.change_description.clone(),
            assignment: self.orders_ui.change_assignment.clone(),
            reason: self.orders_ui.change_reason.clone(),
            acceptance_criteria: if criteria.is_empty() {
                None
            } else {
                Some(criteria)
            },
        };
        let result = self.orders_service().and_then(|service| {
            service
                .request_assignment_change(&Self::orders_actor(), &detail.order.id, request, now())
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(change) => {
                self.orders_ui.change_title.clear();
                self.orders_ui.change_description.clear();
                self.orders_ui.change_assignment.clear();
                self.orders_ui.change_reason.clear();
                self.orders_ui.change_criteria.clear();
                self.orders_ui.inspected_change_id = change.id.clone();
                let report = self
                    .orders_service()
                    .and_then(|service| {
                        service
                            .impact_report(&Self::orders_actor(), &detail.order.id, &change.id)
                            .map_err(|error| {
                                (error.code().to_string(), error.message().to_string())
                            })
                    })
                    .ok();
                self.order_after_mutation(
                    Some(detail.order.id),
                    "Assignment change proposed; impact analysis ready.",
                );
                self.orders_ui.impact_report = report;
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_assess_change(&mut self, change_id: &str) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .assess_assignment_change(&Self::orders_actor(), &detail.order.id, change_id, now())
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(change) => {
                let report = self
                    .orders_service()
                    .and_then(|service| {
                        service
                            .impact_report(&Self::orders_actor(), &detail.order.id, &change.id)
                            .map_err(|error| {
                                (error.code().to_string(), error.message().to_string())
                            })
                    })
                    .ok();
                self.order_after_mutation(Some(detail.order.id), "Impact analysis reassessed.");
                if report.is_some() {
                    self.orders_ui.impact_report = report;
                }
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_withdraw_change(&mut self, change_id: &str) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let note = if self.orders_ui.note.trim().is_empty() {
            None
        } else {
            Some(self.orders_ui.note.clone())
        };
        let result = self.orders_service().and_then(|service| {
            service
                .withdraw_assignment_change(
                    &Self::orders_actor(),
                    &detail.order.id,
                    change_id,
                    note,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(_) => {
                self.order_after_mutation(Some(detail.order.id), "Assignment change withdrawn.")
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_load_impact(&mut self, change_id: &str) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .impact_report(&Self::orders_actor(), &detail.order.id, change_id)
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(report) => {
                self.orders_ui.inspected_change_id = change_id.to_string();
                self.orders_ui.impact_report = Some(report);
                self.orders_ui.error = None;
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_adaptation_tests(&mut self, change_id: &str) {
        let request = RecordAdaptationTestsRequest {
            summary: self.orders_ui.adaptation_summary.clone(),
            test_refs: split_form_list(&self.orders_ui.adaptation_test_refs),
        };
        self.order_adaptation_mutation(
            change_id,
            move |service, actor, order| {
                service.record_adaptation_tests(&actor, order, change_id, request, now())
            },
            "Adaptation tests recorded.",
        );
    }

    pub fn order_adaptation_implement(&mut self, change_id: &str) {
        let request = RecordAdaptationImplementationRequest {
            summary: self.orders_ui.adaptation_summary.clone(),
            artifact_paths: split_form_list(&self.orders_ui.adaptation_artifact_paths),
        };
        let change = change_id.to_string();
        self.order_adaptation_mutation(
            change_id,
            move |service, actor, order| {
                service.record_adaptation_implementation(&actor, order, &change, request, now())
            },
            "Adaptation implementation recorded.",
        );
    }

    pub fn order_adaptation_compatibility(&mut self, change_id: &str) {
        let request = RecordAdaptationCompatibilityRequest {
            summary: self.orders_ui.adaptation_summary.clone(),
            verification_refs: split_form_list(&self.orders_ui.adaptation_verification_refs),
        };
        let change = change_id.to_string();
        self.order_adaptation_mutation(
            change_id,
            move |service, actor, order| {
                service.record_adaptation_compatibility(&actor, order, &change, request, now())
            },
            "Compatibility/migrations validated.",
        );
    }

    pub fn order_adaptation_verify(&mut self, change_id: &str) {
        let request = RecordAdaptationVerificationRequest {
            summary: self.orders_ui.adaptation_summary.clone(),
            kind: self.orders_ui.adaptation_kind.clone(),
            tests_passed: split_form_list(&self.orders_ui.adaptation_tests_passed),
            verification_refs: split_form_list(&self.orders_ui.adaptation_verification_refs),
        };
        let change = change_id.to_string();
        self.order_adaptation_mutation(
            change_id,
            move |service, actor, order| {
                service.record_adaptation_verification(&actor, order, &change, request, now())
            },
            "Adaptation verified; dependent work resumed when safe.",
        );
    }

    pub fn order_adaptation_failure(&mut self, change_id: &str) {
        let request = RecordAdaptationFailureRequest {
            summary: self.orders_ui.adaptation_summary.clone(),
            next_repair: self.orders_ui.adaptation_next_repair.clone(),
            evidence_refs: split_form_list(&self.orders_ui.adaptation_verification_refs),
        };
        let change = change_id.to_string();
        self.order_adaptation_mutation(
            change_id,
            move |service, actor, order| {
                service.record_adaptation_failure(&actor, order, &change, request, now())
            },
            "Adaptation failure recorded; dependent work remains blocked.",
        );
    }

    fn order_adaptation_mutation<F>(&mut self, change_id: &str, action: F, message: &str)
    where
        F: FnOnce(
            &OrderService,
            OrderActor,
            &str,
        )
            -> Result<rc_runtime::orders::OrderChangeRequest, rc_runtime::orders::OrderError>,
    {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self
            .orders_service()
            .and_then(|service| {
                action(&service, Self::orders_actor(), &detail.order.id)
                    .map_err(|error| (error.code().to_string(), error.message().to_string()))
            })
            .map(|_| ());
        match result {
            Ok(()) => {
                self.order_after_mutation(Some(detail.order.id), message);
                let _ = change_id;
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_add_dependency(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let request = AddTaskDependencyRequest {
            task_id: self.orders_ui.dependency_task_id.trim().to_string(),
            depends_on_task_id: self.orders_ui.dependency_depends_on.trim().to_string(),
        };
        let result = self.orders_service().and_then(|service| {
            service
                .add_task_dependency(&Self::orders_actor(), &detail.order.id, request, now())
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(_) => {
                self.orders_ui.dependency_task_id.clear();
                self.orders_ui.dependency_depends_on.clear();
                self.order_after_mutation(Some(detail.order.id), "Task dependency recorded.");
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_review_evidence_compatibility(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let target = if self.orders_ui.evidence_compat_target.trim().is_empty() {
            None
        } else {
            match self.orders_ui.evidence_compat_target.trim().parse::<u32>() {
                Ok(value) => Some(value),
                Err(_) => {
                    self.order_set_error(
                        "order_invalid_arguments",
                        "Compatibility target revision must be an integer.",
                    );
                    return;
                }
            }
        };
        let request = ReviewEvidenceCompatibilityRequest {
            evidence_id: self.orders_ui.evidence_compat_id.trim().to_string(),
            target_assignment_revision: target,
            compatible: self.orders_ui.evidence_compat_compatible,
            rationale: self.orders_ui.evidence_compat_rationale.clone(),
            change_request_id: if self.orders_ui.inspected_change_id.trim().is_empty() {
                None
            } else {
                Some(self.orders_ui.inspected_change_id.trim().to_string())
            },
        };
        let result = self.orders_service().and_then(|service| {
            service
                .review_evidence_compatibility(
                    &Self::orders_actor(),
                    &detail.order.id,
                    request,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(_) => {
                self.orders_ui.evidence_compat_id.clear();
                self.orders_ui.evidence_compat_target.clear();
                self.orders_ui.evidence_compat_rationale.clear();
                self.order_after_mutation(
                    Some(detail.order.id),
                    "Evidence compatibility reviewed.",
                );
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    fn order_apply_document_view(
        &mut self,
        view: rc_runtime::orders::OrderDocumentView,
        message: &str,
    ) {
        self.orders_ui.document_editor = view.content.clone();
        self.orders_ui.document_expected_revision = view
            .summary
            .artifact_revision
            .map(|revision| revision.to_string())
            .unwrap_or_default();
        self.orders_ui.document_dirty = false;
        self.orders_ui.selected_document = Some(view);
        self.order_set_status(message);
        self.order_docs_and_issues_refresh();
    }

    pub fn order_open_document(&mut self, doc_key: &str) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .read_document(
                    &Self::orders_actor(),
                    &detail.order.id,
                    doc_key,
                    None,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(view) => {
                self.orders_ui.document_editor = view.content.clone();
                self.orders_ui.document_expected_revision = view
                    .summary
                    .artifact_revision
                    .map(|revision| revision.to_string())
                    .unwrap_or_default();
                self.orders_ui.document_dirty = false;
                self.orders_ui.selected_document = Some(view);
                self.orders_ui.error = None;
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_create_document(&mut self, doc_key: &str) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .create_document(
                    &Self::orders_actor(),
                    &detail.order.id,
                    doc_key,
                    None,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(view) => self.order_apply_document_view(view, "Document created."),
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_save_document(&mut self) {
        let (Some(view), Some(detail)) = (
            self.orders_ui.selected_document.clone(),
            self.orders_ui.selected_detail.clone(),
        ) else {
            return;
        };
        let expected = match self
            .orders_ui
            .document_expected_revision
            .trim()
            .parse::<u64>()
        {
            Ok(value) => value,
            Err(_) => {
                self.order_set_error(
                    "order_invalid_arguments",
                    "Expected document revision is not an integer.",
                );
                return;
            }
        };
        let key = view.summary.doc_key.clone();
        let content = self.orders_ui.document_editor.clone();
        let result = self.orders_service().and_then(|service| {
            service
                .write_document(
                    &Self::orders_actor(),
                    &detail.order.id,
                    &key,
                    &content,
                    expected,
                    Some("Workplace document edit".into()),
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(updated) => self.order_apply_document_view(updated, "Document saved."),
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_sync_documents(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .sync_documents(&Self::orders_actor(), &detail.order.id, now())
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(report) => {
                let message = format!(
                    "Synchronized documents: {} changed, {} open conflict(s).",
                    report.changed_documents, report.total_open_conflicts
                );
                self.orders_ui.document_dirty = false;
                self.order_set_status(message);
                self.order_docs_and_issues_refresh();
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_sync_document(&mut self, doc_key: &str) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .sync_document(&Self::orders_actor(), &detail.order.id, doc_key, now())
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(outcome) => {
                let message = if outcome.open_conflicts > 0 {
                    format!(
                        "Document synchronized with {} preserved conflict(s).",
                        outcome.open_conflicts
                    )
                } else if outcome.changed {
                    "Document synchronized.".to_string()
                } else {
                    "Document is already up to date.".to_string()
                };
                self.orders_ui.document_dirty = false;
                self.order_set_status(message);
                self.order_docs_and_issues_refresh();
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_remove_document(&mut self, doc_key: &str) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .remove_document(
                    &Self::orders_actor(),
                    &detail.order.id,
                    doc_key,
                    Some("Removed by an authorized participant".into()),
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(_) => {
                if self
                    .orders_ui
                    .selected_document
                    .as_ref()
                    .is_some_and(|view| view.summary.doc_key == doc_key)
                {
                    self.orders_ui.selected_document = None;
                    self.orders_ui.document_dirty = false;
                }
                self.order_set_status("Optional document removed intentionally.");
                self.order_docs_and_issues_refresh();
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_resolve_document_conflict(
        &mut self,
        doc_key: &str,
        conflict_id: &str,
        resolution: DocumentConflictResolution,
    ) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .resolve_document_conflict(
                    &Self::orders_actor(),
                    &detail.order.id,
                    doc_key,
                    conflict_id,
                    resolution,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(view) => self.order_apply_document_view(view, "Document conflict resolved."),
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_reset_document_block(&mut self, doc_key: &str, block_id: &str) {
        let (Some(detail), Some(view)) = (
            self.orders_ui.selected_detail.clone(),
            self.orders_ui.selected_document.clone(),
        ) else {
            return;
        };
        let Some(revision) = view.summary.artifact_revision else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .reset_document_block(
                    &Self::orders_actor(),
                    &detail.order.id,
                    doc_key,
                    block_id,
                    revision as u64,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(view) => self
                .order_apply_document_view(view, "Managed block reset to structured projection."),
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_upgrade_document_template(&mut self, doc_key: &str) {
        let (Some(detail), Some(view)) = (
            self.orders_ui.selected_detail.clone(),
            self.orders_ui.selected_document.clone(),
        ) else {
            return;
        };
        let Some(revision) = view.summary.artifact_revision else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .upgrade_document_template(
                    &Self::orders_actor(),
                    &detail.order.id,
                    doc_key,
                    revision as u64,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(view) => self.order_apply_document_view(
                view,
                "Document template upgraded without replacing existing content.",
            ),
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_handover_brief(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .document_handover_brief(&Self::orders_actor(), &detail.order.id, None, now())
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(brief) => {
                self.orders_ui.handover_brief = Some(brief);
                self.orders_ui.error = None;
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_add_issue(&mut self) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let raw_kind = if self.orders_ui.issue_kind.trim().is_empty() {
            "question"
        } else {
            self.orders_ui.issue_kind.as_str()
        };
        let Some(kind) = OrderIssueKind::parse(raw_kind) else {
            self.order_set_error(
                "order_invalid_arguments",
                "Issue kind must be question or blocker.",
            );
            return;
        };
        let optional = |text: &str| {
            if text.trim().is_empty() {
                None
            } else {
                Some(text.to_string())
            }
        };
        let request = AddIssueRequest {
            kind,
            title: self.orders_ui.issue_title.trim().to_string(),
            body: self.orders_ui.issue_body.clone(),
            what_attempted: optional(&self.orders_ui.issue_what_attempted),
            prevents_progress: optional(&self.orders_ui.issue_prevents_progress),
            evidence: optional(&self.orders_ui.issue_evidence),
            assistance_needed: optional(&self.orders_ui.issue_assistance_needed),
            alternatives: optional(&self.orders_ui.issue_alternatives),
            owner_id: optional(&self.orders_ui.issue_owner),
        };
        let result = self.orders_service().and_then(|service| {
            service
                .add_issue(&Self::orders_actor(), &detail.order.id, request, now())
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(issue) => {
                self.orders_ui.issue_title.clear();
                self.orders_ui.issue_body.clear();
                self.orders_ui.issue_what_attempted.clear();
                self.orders_ui.issue_prevents_progress.clear();
                self.orders_ui.issue_evidence.clear();
                self.orders_ui.issue_assistance_needed.clear();
                self.orders_ui.issue_alternatives.clear();
                self.orders_ui.issue_owner.clear();
                self.order_set_status(format!("Recorded {} {}.", issue.kind.code(), issue.id));
                self.order_docs_and_issues_refresh();
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    pub fn order_set_issue_status(
        &mut self,
        issue_id: &str,
        expected_revision: u64,
        status: OrderIssueStatus,
    ) {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return;
        };
        let note = if self.orders_ui.issue_note.trim().is_empty() {
            None
        } else {
            Some(self.orders_ui.issue_note.clone())
        };
        let result = self.orders_service().and_then(|service| {
            service
                .set_issue_status(
                    &Self::orders_actor(),
                    &detail.order.id,
                    issue_id,
                    expected_revision,
                    status,
                    note,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(issue) => {
                self.orders_ui.issue_note.clear();
                self.order_set_status(format!(
                    "{} {} is now {}.",
                    issue.kind.label(),
                    issue.id,
                    issue.status.code()
                ));
                self.order_docs_and_issues_refresh();
            }
            Err((code, message)) => self.order_set_error(&code, &message),
        }
    }

    /// Test/seed helper used by UI model tests to submit a task transition through the same
    /// service contract, without adding a permanent extra UI control.
    pub fn order_transition_task_for_test(
        &mut self,
        task_id: &str,
        expected_revision: u64,
        next: TaskState,
    ) -> bool {
        let Some(detail) = self.orders_ui.selected_detail.clone() else {
            return false;
        };
        let result = self.orders_service().and_then(|service| {
            service
                .transition_task(
                    &Self::orders_actor(),
                    &detail.order.id,
                    task_id,
                    expected_revision,
                    next,
                    None,
                    now(),
                )
                .map_err(|error| (error.code().to_string(), error.message().to_string()))
        });
        match result {
            Ok(_) => {
                self.order_after_mutation(Some(detail.order.id), "Task state updated.");
                true
            }
            Err((code, message)) => {
                self.order_set_error(&code, &message);
                false
            }
        }
    }

    pub fn order_tasks(&self) -> Vec<OrderTaskView> {
        self.orders_ui
            .selected_detail
            .as_ref()
            .map(|detail| detail.tasks.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_runtime::durable_tasks::SqliteTaskStore;
    use rc_runtime::memory::{
        MemoryAuthor, MemoryDraft, MemoryKind, MemoryNature, MemoryProvenance, MemoryScope,
    };
    use rc_runtime::session_store::{SESSION_DATABASE_FILE, profile_identity};
    use tempfile::TempDir;

    struct Fixture {
        dir: TempDir,
        profile_dir: std::path::PathBuf,
        store: SqliteTaskStore,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let profile_dir = dir.path().join("profile");
            std::fs::create_dir_all(&profile_dir).unwrap();
            let profile_id = profile_identity(&profile_dir);
            let store = SqliteTaskStore::open_for_profile(
                profile_dir.join(SESSION_DATABASE_FILE),
                &profile_id,
            )
            .unwrap();
            Self {
                dir,
                profile_dir,
                store,
            }
        }
        fn model(&self) -> Model {
            let mut model = Model::for_test(
                Settings::default(),
                Location::local(self.dir.path()),
                Location::local(self.dir.path()),
            );
            model.durable_task_store = Some(self.store.clone());
            model.config_dir_override = Some(self.profile_dir.clone());
            model.task_evidence_root = Some(self.profile_dir.join("task-evidence"));
            model
        }
    }

    #[test]
    fn workplace_orders_model_creates_edits_comments_and_exports_without_residential_leakage() {
        let fixture = Fixture::new();
        let mut model = fixture.model();
        // Seed a private resident memory that an order must never expose.
        let runtime = model.household_runtime().unwrap();
        let external = rc_runtime::external_sessions::ExternalSessionService::new(
            fixture.store.clone(),
            fixture.profile_dir.join("task-evidence"),
            profile_identity(&fixture.profile_dir),
        );
        let residence = rc_runtime::residence::ResidenceService::new(
            fixture.store.clone(),
            external,
            fixture.profile_dir.clone(),
        );
        let resident = residence
            .create_resident(
                rc_runtime::residence::CreateResidentRequest {
                    owner_kind: rc_runtime::residence::ResidentKind::Agent,
                    owner_id: "agent.private".into(),
                    display_name: "Private Resident".into(),
                    room_name: Some("Private room".into()),
                    storage_quota_bytes: None,
                    create_default_folders: false,
                },
                1_700_000_000,
            )
            .unwrap();
        let memory = runtime.memory_service();
        memory
            .create_memory(
                &resident.resident_id,
                &MemoryAuthor::resident(resident.resident_id.clone()),
                MemoryScope::Personal,
                MemoryDraft {
                    kind: MemoryKind::Memory,
                    nature: MemoryNature::Interpretation,
                    title: "Private diary".into(),
                    body: "PRIVATE_RESIDENT_DIARY_TEXT".into(),
                    tags: vec![],
                    event_time: None,
                    source_refs: vec![],
                    provenance: MemoryProvenance::default(),
                },
                1_700_000_001,
            )
            .unwrap();
        drop(runtime);
        model.workplace.selection = WorkplaceSelection::None;
        model.orders_refresh();
        assert!(model.orders_ui.orders.is_empty());
        model.orders_toggle_create();
        model.orders_ui.create_title = "Handbook translation".into();
        model.orders_ui.create_description = "Translate the handbook".into();
        model.orders_ui.create_assignment = "Translate chapters 1-3 into Czech".into();
        model.create_order_from_form();
        assert_eq!(model.orders_ui.orders.len(), 1);
        let order_id = model.orders_ui.orders[0].id.clone();
        assert!(
            matches!(model.workplace.selection, WorkplaceSelection::Order(ref id) if id == &order_id)
        );
        model.order_activate();
        assert_eq!(
            model
                .orders_ui
                .selected_detail
                .as_ref()
                .unwrap()
                .order
                .state,
            rc_runtime::orders::OrderState::Active
        );
        model.orders_ui.invite_principal = "agent.worker".into();
        model.orders_ui.invite_role = "worker".into();
        model.order_invite_participant();
        assert!(
            model
                .orders_ui
                .selected_detail
                .as_ref()
                .unwrap()
                .participants
                .iter()
                .any(|p| p.principal_id == "agent.worker")
        );
        // Write a draft through the shared drawer editor.
        model.orders_ui.artifact_path = "src/draft.md".into();
        model.orders_ui.artifact_content = "line one\nline two\n".into();
        model.orders_ui.artifact_expected_revision = "0".into();
        model.orders_ui.artifact_summary = "initial draft".into();
        model.order_save_artifact();
        assert_eq!(model.orders_ui.artifact_view.as_ref().unwrap().revision, 1);
        assert_eq!(
            model
                .orders_ui
                .selected_detail
                .as_ref()
                .unwrap()
                .artifacts
                .len(),
            1
        );
        // Comment attached to line 2; stale marker appears after a later edit.
        model.orders_ui.comment_artifact = "src/draft.md".into();
        model.orders_ui.comment_line = "2".into();
        model.orders_ui.comment_body = "Please refine this line".into();
        model.order_add_comment();
        assert_eq!(
            model
                .orders_ui
                .selected_detail
                .as_ref()
                .unwrap()
                .comments
                .len(),
            1
        );
        model.orders_ui.artifact_content = "line one\nrefined two\n".into();
        model.orders_ui.artifact_expected_revision = "1".into();
        model.order_save_artifact();
        assert!(model.orders_ui.selected_detail.as_ref().unwrap().comments[0].stale);
        // Submit a task and record a decision; export stays scoped to this order.
        model.orders_ui.task_title = "Translate draft".into();
        model.orders_ui.task_objective = "Translate the draft and record evidence.".into();
        model.order_submit_task();
        assert_eq!(
            model
                .orders_ui
                .selected_detail
                .as_ref()
                .unwrap()
                .tasks
                .len(),
            1
        );
        model.orders_ui.decision_title = "Use concise tone".into();
        model.orders_ui.decision_body = "Keep sentences short.".into();
        model.order_add_decision();
        assert_eq!(
            model
                .orders_ui
                .selected_detail
                .as_ref()
                .unwrap()
                .decisions
                .len(),
            1
        );
        model.order_refresh_export();
        let export = model.orders_ui.export_preview.clone().unwrap();
        assert!(export.contains("Handbook translation"));
        assert!(export.contains("src/draft.md"));
        assert!(!export.contains("PRIVATE_RESIDENT_DIARY_TEXT"));
        assert!(!export.contains("Private Resident"));
        // Refresh after restart-like reload keeps the order and its events.
        model.orders_refresh();
        assert_eq!(model.orders_ui.orders.len(), 1);
        assert!(
            model
                .orders_ui
                .events
                .iter()
                .any(|event| event.kind == "artifact_updated")
        );
        assert!(
            model
                .orders_ui
                .events
                .iter()
                .any(|event| event.kind == "comment_added")
        );
    }
    #[test]
    fn workplace_orders_model_reads_syncs_documents_and_records_structured_issues() {
        let fixture = Fixture::new();
        let mut model = fixture.model();
        model.orders_refresh();
        model.orders_toggle_create();
        model.orders_ui.create_title = "Translate handbook".into();
        model.orders_ui.create_description = "Czech translation with glossary".into();
        model.orders_ui.create_assignment =
            "Translate the handbook into Czech and keep terminology.".into();
        model.create_order_from_form();
        let order_id = model.orders_ui.orders[0].id.clone();
        assert!(!model.orders_ui.documents.is_empty());
        let assignment = model
            .orders_ui
            .documents
            .iter()
            .find(|doc| doc.doc_key == "assignment")
            .unwrap();
        assert_eq!(
            assignment.availability,
            rc_runtime::orders::DocumentAvailability::Available
        );
        assert_eq!(
            assignment.template_variant,
            Some(rc_runtime::orders::DocumentTemplateVariant::Translation)
        );
        model.order_open_document("assignment");
        assert!(
            model
                .orders_ui
                .document_editor
                .contains("Translate handbook")
        );
        model
            .orders_ui
            .document_editor
            .push_str("\nMODEL_UI_EDIT\n");
        model.orders_ui.document_dirty = true;
        model.order_save_document();
        assert!(model.orders_ui.document_editor.contains("MODEL_UI_EDIT"));
        assert!(!model.orders_ui.document_dirty);
        // Create optional document, edit, remove, restore.
        model.order_create_document("readme");
        assert!(
            model
                .orders_ui
                .selected_document
                .as_ref()
                .unwrap()
                .summary
                .path
                == "README.md"
        );
        model.order_remove_document("readme");
        let readme = model
            .orders_ui
            .documents
            .iter()
            .find(|doc| doc.doc_key == "readme")
            .unwrap();
        assert_eq!(
            readme.availability,
            rc_runtime::orders::DocumentAvailability::RemovedIntentionally
        );
        model.order_create_document("readme");
        assert!(model.orders_ui.selected_document.is_some());
        // Structured issues through the model.
        model.orders_ui.issue_kind = "question".into();
        model.orders_ui.issue_title = "Which date format?".into();
        model.orders_ui.issue_body = "ISO or local?".into();
        model.order_add_issue();
        let issues = model.orders_ui.issues.clone().unwrap();
        assert_eq!(issues.open_questions, 1);
        let question = issues.issues[0].clone();
        model.orders_ui.issue_note = "ISO-8601 UTC".into();
        model.order_set_issue_status(
            &question.id,
            question.record_revision,
            rc_runtime::orders::OrderIssueStatus::Answered,
        );
        let issues = model.orders_ui.issues.clone().unwrap();
        assert_eq!(issues.open_questions, 0);
        assert_eq!(
            issues.issues[0].status,
            rc_runtime::orders::OrderIssueStatus::Answered
        );
        // Synchronize and read the generated Issues.md document.
        model.order_sync_documents();
        model.order_open_document("issues");
        assert!(model.orders_ui.document_editor.contains("ISO-8601 UTC"));
        model.order_handover_brief();
        assert!(
            model
                .orders_ui
                .handover_brief
                .as_ref()
                .unwrap()
                .content
                .contains("Handover brief")
        );
        let _ = order_id;
    }

    #[test]
    fn workplace_orders_model_change_impact_delivery_adaptation_and_evidence_compat() {
        use rc_runtime::durable_tasks::TaskState;
        use rc_runtime::orders::{
            AddTaskDependencyRequest, CompleteTaskRequest, OrderActor, OrderRole,
            RecordTaskEvidenceRequest, SubmitTaskRequest, WriteArtifactRequest,
        };
        let fixture = Fixture::new();
        let mut model = fixture.model();
        model.orders_refresh();
        model.orders_toggle_create();
        model.orders_ui.create_title = "Build SQLite storage".into();
        model.orders_ui.create_description = "Storage workspace".into();
        model.orders_ui.create_assignment =
            "Implement and verify SQLite storage for the workspace.".into();
        model.create_order_from_form();
        let order_id = model.orders_ui.orders[0].id.clone();
        let service = model.orders_service().unwrap();
        let actor = OrderActor::owner();
        let mut now = chrono::Local::now().timestamp();
        let mut tick = || {
            now += 1;
            now
        };
        service.activate_order(&actor, &order_id, tick()).unwrap();
        service
            .invite_participant(
                &actor,
                &order_id,
                InviteParticipantRequest {
                    principal_id: "agent.worker".into(),
                    role: OrderRole::Worker,
                    capabilities: None,
                },
                tick(),
            )
            .unwrap();
        let storage = service
            .submit_task(
                &actor,
                &order_id,
                SubmitTaskRequest {
                    title: "Implement SQLite storage layer".into(),
                    objective: "Create SQLite persistence and storage tests.".into(),
                    responsible_worker_id: Some("agent.worker".into()),
                    task_type: None,
                    domain: None,
                    parent_task_id: None,
                },
                tick(),
            )
            .unwrap();
        let storage_task = storage.link.task_id.clone();
        service
            .transition_task(
                &actor,
                &order_id,
                &storage_task,
                1,
                TaskState::Ready,
                None,
                tick(),
            )
            .unwrap();
        let evidence = service
            .record_task_evidence(
                &actor,
                &order_id,
                &storage_task,
                RecordTaskEvidenceRequest {
                    kind: "test_output".into(),
                    label: "SQLite storage tests".into(),
                    summary: Some("storage suite passed".into()),
                    location_ref: None,
                    digest: None,
                    size_bytes: None,
                },
                tick(),
            )
            .unwrap();
        service
            .write_task_artifact(
                &actor,
                &order_id,
                &storage_task,
                WriteArtifactRequest {
                    path: "storage/sqlite.rs".into(),
                    content: "// SQLite storage
"
                    .into(),
                    expected_revision: 0,
                    summary: Some("SQLite storage".into()),
                },
                tick(),
            )
            .unwrap();
        service
            .complete_task_with_verified_result(
                &actor,
                &order_id,
                &storage_task,
                2,
                CompleteTaskRequest {
                    summary: "SQLite storage verified".into(),
                    verification_code: "regression_suite".into(),
                    evidence_refs: vec![evidence.evidence.id.clone()],
                    note: None,
                },
                tick(),
            )
            .unwrap();
        let mailbox = service
            .submit_task(
                &actor,
                &order_id,
                SubmitTaskRequest {
                    title: "Implement mailbox interface".into(),
                    objective: "Build mailbox screens.".into(),
                    responsible_worker_id: Some("agent.worker".into()),
                    task_type: None,
                    domain: None,
                    parent_task_id: None,
                },
                tick(),
            )
            .unwrap();
        let mailbox_task = mailbox.link.task_id.clone();
        service
            .transition_task(
                &actor,
                &order_id,
                &mailbox_task,
                1,
                TaskState::Ready,
                None,
                tick(),
            )
            .unwrap();
        service
            .transition_task(
                &actor,
                &order_id,
                &mailbox_task,
                2,
                TaskState::Running,
                None,
                tick(),
            )
            .unwrap();
        service
            .add_task_dependency(
                &actor,
                &order_id,
                AddTaskDependencyRequest {
                    task_id: mailbox_task.clone(),
                    depends_on_task_id: storage_task.clone(),
                },
                tick(),
            )
            .unwrap();
        model.orders_refresh();
        model.orders_ui.change_title = "Add PostgreSQL alongside SQLite".into();
        model.orders_ui.change_description = "Additional backend".into();
        model.orders_ui.change_assignment =
            "Implement PostgreSQL support alongside SQLite storage.".into();
        model.orders_ui.change_reason = "Requester needs PostgreSQL".into();
        model.orders_ui.change_criteria = "SQLite and PostgreSQL tests pass".into();
        model.order_request_change();
        let change_id = model.orders_ui.inspected_change_id.clone();
        assert!(!change_id.is_empty());
        assert!(model.orders_ui.impact_report.is_some());
        assert!(
            model
                .orders_ui
                .impact_report
                .as_ref()
                .unwrap()
                .content
                .contains("SQLite storage")
        );
        model.order_deliver_events();
        let delivery = model.orders_ui.delivery_status.clone().unwrap();
        assert!(delivery.my_delivered_seq > 0);
        assert_eq!(delivery.my_acknowledged_seq, 0);
        model.order_mark_events_delivered();
        assert_eq!(
            model
                .orders_ui
                .delivery_status
                .as_ref()
                .unwrap()
                .my_delivered_seq,
            delivery.my_delivered_seq
        );
        model.order_load_impact(&change_id);
        assert_eq!(
            model
                .orders_ui
                .impact_report
                .as_ref()
                .unwrap()
                .change_request_id,
            change_id
        );
        model.order_accept_change(&change_id);
        assert!(
            model.orders_ui.error.is_none(),
            "{:?}",
            model.orders_ui.error
        );
        model.orders_ui.adaptation_summary = "Tests updated before adaptation".into();
        model.orders_ui.adaptation_test_refs = "tests/storage_both".into();
        model.order_adaptation_tests(&change_id);
        model.orders_ui.adaptation_summary = "Storage adapted".into();
        model.orders_ui.adaptation_artifact_paths = "storage/sqlite.rs".into();
        model.order_adaptation_implement(&change_id);
        model.orders_ui.adaptation_summary = "Compatibility checked".into();
        model.orders_ui.adaptation_verification_refs = "migration: documented".into();
        model.order_adaptation_compatibility(&change_id);
        model.orders_ui.adaptation_summary = "Verified both backends (simulated)".into();
        model.orders_ui.adaptation_kind = "simulated_backend_test".into();
        model.orders_ui.adaptation_tests_passed =
            "simulated:sqlite: pass\nsimulated:postgresql: pass".into();
        model.orders_ui.adaptation_verification_refs = "simulated:evidence".into();
        model.order_adaptation_verify(&change_id);
        assert!(
            model.orders_ui.error.is_none(),
            "{:?}",
            model.orders_ui.error
        );
        let detail = model.orders_ui.selected_detail.clone().unwrap();
        let change = detail
            .change_requests
            .iter()
            .find(|c| c.id == change_id)
            .unwrap();
        assert_eq!(
            change.status,
            rc_runtime::orders::ChangeRequestStatus::Accepted
        );
        assert_eq!(
            change.stage,
            rc_runtime::orders::ChangeLifecycleStage::Completed
        );
        let mailbox_view = detail
            .tasks
            .iter()
            .find(|view| view.link.task_id == mailbox_task)
            .unwrap();
        assert_eq!(mailbox_view.task.as_ref().unwrap().state, TaskState::Ready);
        model.orders_ui.evidence_compat_id = evidence.evidence.id.clone();
        model.orders_ui.evidence_compat_target = "2".into();
        model.orders_ui.evidence_compat_compatible = true;
        model.orders_ui.evidence_compat_rationale = "SQLite contract preserved".into();
        model.order_review_evidence_compatibility();
        assert!(
            model.orders_ui.error.is_none(),
            "{:?}",
            model.orders_ui.error
        );
        model.order_sync_documents();
        model.order_open_document("implementation_status");
        assert!(
            model
                .orders_ui
                .document_editor
                .contains("Accepted assignment revision:** r2")
        );
        assert!(
            model
                .orders_ui
                .document_editor
                .contains("simulated:postgresql: pass")
        );
    }
}
