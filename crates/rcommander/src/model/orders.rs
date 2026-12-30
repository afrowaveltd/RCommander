//! Workplace Orders model state and owner-admin workflows for ORD.1.
//!
//! The native Workplace Orders section reads and acts through `rc_runtime::orders`; no separate
//! UI state store exists beyond session form fields and cached snapshots. The local owner is the
//! trusted administrator here; external participants are authenticated through MCP sessions.

use super::Model;
use super::workplace::WorkplaceSelection;
use rc_runtime::durable_tasks::TaskState;
use rc_runtime::orders::{
    AddCommentRequest, AddDecisionRequest, CreateOrderRequest, InviteParticipantRequest,
    OrderActor, OrderEventQuery, OrderEventRecord, OrderOutcome, OrderRole, OrderService,
    OrderSummary, OrderTaskView, SubmitTaskRequest, WriteArtifactRequest,
};

fn now() -> i64 {
    chrono::Local::now().timestamp()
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
}
