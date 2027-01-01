//! Native owner toolkit surface model (KIT.1).
//!
//! All persistence, authorization checks and deterministic discovery live in
//! [`rc_runtime::toolkits::ToolkitService`]; this module only translates owner UI actions into
//! typed toolkit requests and caches the latest view for presentation.

use super::Model;
use rc_runtime::durable_tasks::{TaskQuery, TaskState, TaskStore};
use rc_runtime::session_store::profile_identity;
use rc_runtime::toolkits::{
    ToolkitCatalogue, ToolkitCatalogueMatch, ToolkitContext, ToolkitInventory, ToolkitMetricsView,
    ToolkitMissing, ToolkitOperationResult, ToolkitPresetView, ToolkitRecommendationView,
    ToolkitScope, ToolkitService, ToolkitTaskOperation, ToolkitTaskRequest, ToolkitToolDescription,
    ToolkitView,
};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Default)]
pub struct ToolkitUiState {
    pub open: bool,
    pub project_path: String,
    pub activity_id: String,
    pub request_text: String,
    pub tool_input: String,
    pub query: String,
    pub preset_name: String,
    pub max_batch: String,
    pub view: Option<ToolkitView>,
    pub recommendation: Option<ToolkitRecommendationView>,
    pub matches: Vec<ToolkitCatalogueMatch>,
    pub description: Option<ToolkitToolDescription>,
    pub inventory: Option<ToolkitInventory>,
    pub metrics: Option<ToolkitMetricsView>,
    pub presets: Vec<ToolkitPresetView>,
    pub missing: Vec<ToolkitMissing>,
    pub unauthorized: Vec<ToolkitMissing>,
    pub notice: Option<String>,
    pub pending_tasks: Vec<(String, String, String)>,
}

pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

impl Model {
    pub fn toolkit_catalogue(&self) -> ToolkitCatalogue {
        let mut records = self.catalogue_records();
        if let Some(store) = &self.durable_task_store {
            let profile_id = profile_identity(&self.config_dir());
            if let Ok(registered) = rc_runtime::capability_workshop::registered_capability_records(
                store,
                &profile_id,
                "owner",
                None,
            ) {
                records.extend(registered);
            }
        }
        let mut catalogue = ToolkitCatalogue::runtime_default().with_records(records);
        let project = self.toolkit.project_path.trim();
        if !project.is_empty() {
            let path = std::path::PathBuf::from(project);
            if path.is_dir()
                && let Ok(scope) =
                    rc_core::developer::ProjectScope::new("workplace-toolkit", [&path])
            {
                catalogue = catalogue
                    .with_developer_tools(Arc::new(scope), self.config_dir().join("backups"));
            }
        }
        catalogue
    }

    fn toolkit_scope(&self) -> ToolkitScope {
        let profile_id = profile_identity(&self.config_dir());
        let project = self.toolkit.project_path.trim();
        let mut scope = ToolkitScope::new(profile_id, "owner");
        if !project.is_empty() {
            scope = scope.with_workspace(Some(project.to_string()));
        }
        scope
    }

    fn toolkit_context(&self) -> ToolkitContext {
        let scope = self.toolkit_scope();
        let activity = self.toolkit.activity_id.trim();
        if activity.is_empty() {
            ToolkitContext::current(scope)
        } else {
            ToolkitContext::new(scope, activity)
        }
    }

    /// Read-only active toolkit view plus compact provider fragment for the current owner
    /// activity. Returns `None` when no toolkit is active or it has no usable tools, preserving
    /// the original production chat behavior for sessions without a prepared toolkit.
    pub fn active_toolkit_provider_context(
        &self,
    ) -> Option<(
        rc_runtime::toolkits::ToolkitView,
        rc_runtime::toolkits::ToolkitProviderContext,
    )> {
        let store = self.durable_task_store.clone()?;
        let context = self.toolkit_context();
        // Avoid building the full catalogue on every ordinary chat round when this principal has
        // no toolkit state at all (the common case for sessions that never prepared one).
        if !rc_runtime::toolkits::has_any_toolkit_state(&store, &context.scope).unwrap_or(false) {
            return None;
        }
        let service = ToolkitService::new(store, self.toolkit_catalogue());
        let view = service.current_view(&context, unix_now()).ok().flatten()?;
        let provider = service.render_provider_context(
            &view,
            &rc_runtime::toolkits::ToolkitContextOptions::default(),
        );
        Some((view, provider))
    }

    /// Execute one typed toolkit operation from the native owner surface.
    pub fn toolkit_execute_request(&mut self, mut request: ToolkitTaskRequest) {
        let Some(store) = self.durable_task_store.clone() else {
            self.toolkit.notice = Some("storage_unavailable".into());
            return;
        };
        let catalogue = self.toolkit_catalogue();
        let service = ToolkitService::new(store, catalogue);
        let context = self.toolkit_context();
        let activity = self.toolkit.activity_id.trim();
        if request.activity_id.is_none() && !activity.is_empty() {
            request.activity_id = Some(activity.to_string());
        }
        if request.activity_revision.is_none() {
            request.activity_revision = self
                .toolkit
                .view
                .as_ref()
                .filter(|view| view.activity_id == activity)
                .map(|view| view.activity_revision);
        }
        if request.max_batch.is_none() {
            request.max_batch = self.toolkit.max_batch.trim().parse::<usize>().ok();
        }
        if request.operation == Some(ToolkitTaskOperation::Recommend)
            && request.request_text.is_none()
        {
            request.request_text = Some(self.toolkit.request_text.clone());
        }
        let now = unix_now();
        match service.execute(&context, &request, now) {
            Ok(result) => self.apply_toolkit_result(result),
            Err(error) => {
                self.toolkit.notice = Some(format!("error:{}", error.code()));
            }
        }
        self.toolkit_refresh_pending();
    }

    fn apply_toolkit_result(&mut self, result: ToolkitOperationResult) {
        if let Some(view) = result.toolkit.clone() {
            self.toolkit.view = Some(view);
        }
        if let Some(recommendation) = result.recommendation.clone() {
            self.toolkit.recommendation = Some(recommendation);
        }
        if result.operation == "search" {
            self.toolkit.matches = result.matches.clone();
        }
        if result.operation == "describe" {
            self.toolkit.description = result.description.clone();
        }
        if result.operation == "inventory" {
            self.toolkit.inventory = result.inventory.clone();
        }
        if result.operation == "metrics" {
            self.toolkit.metrics = result.metrics.clone();
        }
        if !result.presets.is_empty() || result.operation == "list_presets" {
            self.toolkit.presets = result.presets.clone();
        }
        if !result.missing.is_empty() {
            self.toolkit.missing = result.missing.clone();
        }
        if !result.unauthorized.is_empty() {
            self.toolkit.unauthorized = result.unauthorized.clone();
        }
        let mut parts = vec![
            format!("operation:{}", result.operation),
            format!("inference_used:{}", result.inference_used),
            format!("executed_tools:{}", result.executed_tools),
            format!("permissions_changed:{}", result.permissions_changed),
        ];
        if result.no_action {
            parts.push("no_action:true".into());
        }
        if result.needs_clarification {
            parts.push(format!(
                "clarification:{}",
                result.clarification_options.join("|")
            ));
        }
        if !result.added.is_empty() {
            parts.push(format!("added:{}", result.added.join(",")));
        }
        if !result.removed.is_empty() {
            parts.push(format!("removed:{}", result.removed.join(",")));
        }
        if !result.missing.is_empty() {
            parts.push(format!(
                "missing:{}",
                result
                    .missing
                    .iter()
                    .map(|row| row.token.clone())
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
        if !result.unauthorized.is_empty() {
            parts.push(format!(
                "unauthorized:{}",
                result
                    .unauthorized
                    .iter()
                    .map(|row| row.token.clone())
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
        self.toolkit.notice = Some(parts.join(" "));
    }

    pub fn toolkit_refresh_pending(&mut self) {
        let Some(store) = self.durable_task_store.clone() else {
            return;
        };
        let now = unix_now();
        let _ = now;
        let page = store.list_tasks(&TaskQuery::default()).ok();
        self.toolkit.pending_tasks = page
            .map(|page| {
                page.tasks
                    .into_iter()
                    .filter(|task| {
                        task.task_type == "toolkit"
                            && !matches!(
                                task.state,
                                TaskState::Completed | TaskState::Failed | TaskState::Cancelled
                            )
                    })
                    .map(|task| (task.id, task.title, task.state.code().to_string()))
                    .collect()
            })
            .unwrap_or_default();
    }

    pub fn toolkit_refresh(&mut self) {
        self.toolkit_refresh_pending();
        let mut request = ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::Inspect),
            ..ToolkitTaskRequest::default()
        };
        // Inspect never needs mutation confirmation on the native owner surface.
        request.activity_id = None;
        self.toolkit_execute_request(request);
    }

    pub fn toolkit_prepare_text(&mut self, text: String) {
        self.toolkit.request_text = text.clone();
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::Prepare),
            request_text: Some(text),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_add_tools(&mut self, tokens: Vec<String>) {
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::Add),
            tools: tokens,
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_return_tools(&mut self, tokens: Vec<String>) {
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::Return),
            tools: tokens,
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_pin(&mut self, tool_id: String, pin: bool) {
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(if pin {
                ToolkitTaskOperation::Pin
            } else {
                ToolkitTaskOperation::Unpin
            }),
            tool_id: Some(tool_id),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_reset(&mut self) {
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::Reset),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_recommend(&mut self, text: String) {
        self.toolkit.request_text = text.clone();
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::Recommend),
            request_text: Some(text),
            max_batch: self.toolkit.max_batch.trim().parse::<usize>().ok(),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_accept_recommendation(&mut self, recommendation_id: String, tool_id: String) {
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::AcceptRecommendation),
            recommendation_id: Some(recommendation_id),
            tool_id: Some(tool_id),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_reject_recommendation(&mut self, recommendation_id: String) {
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::RejectRecommendation),
            recommendation_id: Some(recommendation_id),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_search(&mut self, query: String) {
        self.toolkit.query = query.clone();
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::Search),
            query: Some(query),
            include_unavailable: true,
            limit: Some(8),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_describe(&mut self, token: String) {
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::Describe),
            tool_id: Some(token),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_inventory(&mut self) {
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::Inventory),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_metrics(&mut self) {
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::Metrics),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_save_preset(&mut self) {
        let name = self.toolkit.preset_name.trim().to_string();
        if name.is_empty() {
            self.toolkit.notice = Some("error:toolkit_invalid_arguments".into());
            return;
        }
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::SavePreset),
            preset_name: Some(name),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_apply_preset(&mut self, name: String) {
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::ApplyPreset),
            preset_name: Some(name),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_delete_preset(&mut self, name: String) {
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::DeletePreset),
            preset_name: Some(name),
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_switch_activity(&mut self, activity: String) {
        self.toolkit.activity_id = activity.clone();
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::SwitchActivity),
            activity_id: Some(activity),
            activity_revision: None,
            ..ToolkitTaskRequest::default()
        });
    }

    pub fn toolkit_use(&mut self, tool_id: String) {
        self.toolkit_execute_request(ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::Use),
            tool_id: Some(tool_id),
            ..ToolkitTaskRequest::default()
        });
    }
}
