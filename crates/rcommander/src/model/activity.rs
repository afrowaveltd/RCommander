//! Native model state for the CORE.UX.1 agent activity area and internal read-only terminals.

use super::Model;
use crate::model::Side;
use rc_core::location::Location;
use rc_runtime::agent_activity::{
    ActivityPermissionRequest, ActivityState, AgentActivityEvent, AgentActivityProcess,
    AgentActivityService, LOCAL_DEVELOPER_OPERATIONS, LocalDeveloperRequest,
};
use rc_runtime::capability_routing::RoutingAuthorization;

#[derive(Clone, Debug, Default)]
pub struct ActivityUiState {
    pub processes: Vec<AgentActivityProcess>,
    pub selected_id: Option<String>,
    /// Bounded events per observed process so two panels can watch different processes
    /// independently without sharing one event buffer.
    pub events_by_process: std::collections::BTreeMap<String, Vec<AgentActivityEvent>>,
    pub notice: Option<String>,
    /// Structured permission request currently presented in its own RCommander dialog.
    pub permission_prompt: Option<String>,
    /// Structured user question currently presented in its own RCommander dialog.
    pub question_prompt: Option<String>,
    pub answer_text: String,
    /// Form for demonstrating a real broker-approved local developer operation.
    pub request_agent: String,
    pub request_operation: String,
    pub request_workspace: String,
    pub show_request_form: bool,
    pub last_refresh: Option<std::time::Instant>,
}

impl ActivityUiState {
    pub fn selected_process(&self) -> Option<&AgentActivityProcess> {
        let id = self.selected_id.as_deref()?;
        self.processes.iter().find(|row| row.id == id)
    }

    pub fn active_count(&self) -> usize {
        self.processes
            .iter()
            .filter(|row| !row.state.is_terminal())
            .count()
    }
}

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

impl Model {
    /// The activity service over the existing profile database and execution infrastructure.
    pub fn activity_service(&self) -> Option<AgentActivityService> {
        let store = self.durable_task_store.clone()?;
        Some(
            AgentActivityService::new(
                store,
                rc_runtime::session_store::profile_identity(&self.config_dir()),
                Some(self.config_dir().join("orders")),
            )
            .with_cancellation_registry(self.activity_cancellation.clone()),
        )
    }

    /// Owner-initiated local demonstration authorization. External agents still use their own
    /// authenticated `RoutingAuthorization`; they can never assume owner identity.
    fn activity_owner_auth(&self) -> RoutingAuthorization {
        RoutingAuthorization::owner()
    }

    /// Refresh the bounded activity list, selected events, and structured prompt states from the
    /// durable store. Never cancels or starts a process.
    pub fn activity_refresh(&mut self) -> bool {
        let Some(service) = self.activity_service() else {
            return false;
        };
        let Ok(mut processes) = service.list_processes() else {
            return false;
        };
        processes.sort_by(|left, right| {
            left.state
                .is_terminal()
                .cmp(&right.state.is_terminal())
                .then_with(|| right.updated_at.cmp(&left.updated_at))
                .then_with(|| left.id.cmp(&right.id))
        });
        self.activity.processes = processes;
        if self.activity.selected_id.is_none()
            || !self
                .activity
                .processes
                .iter()
                .any(|row| Some(&row.id) == self.activity.selected_id.as_ref())
        {
            self.activity.selected_id = self.activity.processes.first().map(|row| row.id.clone());
        }
        // Observe the selected process, any process shown in either panel or the detached window,
        // and up to eight currently active processes independently. Terminal processes keep their
        // last bounded event slice.
        let mut observed: Vec<String> = Vec::new();
        let mut add = |id: Option<&String>| {
            if let Some(id) = id
                && observed.len() < 12
                && !observed.contains(id)
            {
                observed.push(id.clone());
            }
        };
        add(self.activity.selected_id.as_ref());
        add(self.left.activity_process.as_ref());
        add(self.right.activity_process.as_ref());
        add(self.activity_window_process.as_ref());
        for row in &self.activity.processes {
            if !row.state.is_terminal() {
                add(Some(&row.id));
            }
        }
        let mut last_seq: std::collections::BTreeMap<String, i64> =
            std::collections::BTreeMap::new();
        for id in &observed {
            let after = self
                .activity
                .events_by_process
                .get(id)
                .and_then(|events| events.last())
                .map(|event| event.seq)
                .unwrap_or(0);
            if let Ok(mut events) = service.list_events(id, Some(after), 400) {
                let entry = self
                    .activity
                    .events_by_process
                    .entry(id.clone())
                    .or_default();
                entry.append(&mut events);
                if entry.len() > 800 {
                    let drain = entry.len() - 800;
                    entry.drain(0..drain);
                }
                if let Some(last) = entry.last() {
                    last_seq.insert(id.clone(), last.seq);
                }
            }
        }
        let _ = last_seq;
        let alive: std::collections::BTreeSet<&str> = self
            .activity
            .processes
            .iter()
            .map(|row| row.id.as_str())
            .collect();
        self.activity
            .events_by_process
            .retain(|id, _| alive.contains(id.as_str()));
        self.activity.permission_prompt = self
            .activity
            .processes
            .iter()
            .find(|row| {
                row.state == ActivityState::WaitingForPermission && row.pending_permission.is_some()
            })
            .map(|row| row.id.clone());
        self.activity.question_prompt = self
            .activity
            .processes
            .iter()
            .find(|row| row.state == ActivityState::WaitingForUserAnswer)
            .map(|row| row.id.clone());
        true
    }

    /// Calm periodic poll used by the GUI loop; 250 ms cadence avoids hammering the database.
    pub fn poll_activity(&mut self) -> bool {
        let due = self
            .activity
            .last_refresh
            .is_none_or(|at| at.elapsed() >= std::time::Duration::from_millis(250));
        if due {
            self.activity.last_refresh = Some(std::time::Instant::now());
            self.activity_refresh();
        }
        self.activity.active_count() > 0
            || self.activity.permission_prompt.is_some()
            || self.activity.question_prompt.is_some()
    }

    pub fn activity_select(&mut self, process_id: &str) {
        self.activity.selected_id = Some(process_id.to_string());
        self.activity_refresh();
    }

    pub fn activity_events(&self, process_id: &str) -> &[AgentActivityEvent] {
        self.activity
            .events_by_process
            .get(process_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn activity_process(&self, process_id: &str) -> Option<&AgentActivityProcess> {
        self.activity
            .processes
            .iter()
            .find(|row| row.id == process_id)
    }

    /// Open one agent's activity in the chosen panel, replacing only that panel's surface (if
    /// any). The panel's file listing, folder, selection and scroll state stay loaded behind it.
    pub fn activity_open_in_panel(&mut self, side: Side, process_id: &str) {
        self.activity.selected_id = Some(process_id.to_string());
        let panel = match side {
            Side::Left => &mut self.left,
            Side::Right => &mut self.right,
        };
        panel.activity_process = Some(process_id.to_string());
        let _ = self.set_panel_activity(side, true);
        self.activity_refresh();
        self.report(self.t("activity.pane.opened"));
    }

    /// Open one agent's activity in its own window without touching either user panel.
    pub fn activity_open_window(&mut self, process_id: &str) {
        self.activity.selected_id = Some(process_id.to_string());
        self.activity_window_process = Some(process_id.to_string());
        self.show_activity_window = true;
        self.activity_refresh();
        self.report(self.t("activity.window.opened"));
    }

    /// Show or hide the activity surface in one panel. Closing a view never stops its process.
    pub fn set_panel_activity(&mut self, side: Side, show: bool) -> super::CommandOutcome {
        let already = match side {
            Side::Left => self.left.activity,
            Side::Right => self.right.activity,
        };
        if already == show {
            return super::CommandOutcome::None;
        }
        let selected = self.activity.selected_id.clone();
        {
            let panel = match side {
                Side::Left => &mut self.left,
                Side::Right => &mut self.right,
            };
            panel.activity = show;
            if show {
                panel.chat = false;
                panel.workload = false;
                panel.providers = false;
                panel.billing = false;
                panel.library = false;
                panel.workplace = false;
                panel.shared_preview = false;
                panel.shared_preview_id = None;
                if panel.activity_process.is_none() {
                    panel.activity_process = selected;
                }
            } else {
                // The process keeps running; only the view reference is cleared.
                panel.activity_process = None;
            }
        }
        if show {
            self.focus = side;
        }
        super::CommandOutcome::Ok
    }

    pub fn panel_shows_activity(&self, side: Side) -> bool {
        self.panel(side).activity
    }

    pub fn activity_close_panel(&mut self, side: Side) {
        let _ = self.set_panel_activity(side, false);
        self.report(self.t("activity.pane.closed"));
    }

    /// Close the detached activity window; the underlying process is untouched.
    pub fn activity_close_window(&mut self) {
        self.show_activity_window = false;
        self.activity_window_process = None;
        self.report(self.t("activity.window.closed"));
    }

    /// Close whichever activity view shows this process (or all views) without cancelling it.
    pub fn activity_close_view(&mut self, process_id: &str) {
        for side in [Side::Left, Side::Right] {
            let matches = self
                .panel(side)
                .activity_process
                .as_deref()
                .is_some_and(|id| id == process_id)
                && self.panel_shows_activity(side);
            if matches {
                let _ = self.set_panel_activity(side, false);
            }
        }
        if self
            .activity_window_process
            .as_deref()
            .is_some_and(|id| id == process_id)
            && self.show_activity_window
        {
            self.activity_close_window();
        }
    }

    pub fn activity_request_operation(
        &mut self,
        agent_id: &str,
        operation: &str,
        workspace: &str,
    ) -> bool {
        let Some(service) = self.activity_service() else {
            self.activity.notice = Some("activity.storage_unavailable".into());
            return false;
        };
        let now = now_seconds();
        let request = LocalDeveloperRequest {
            agent_id: agent_id.to_string(),
            objective: format!("Local developer check: {operation}"),
            operation: operation.to_string(),
            workspace: std::path::PathBuf::from(workspace),
            order_id: None,
            assignment_revision: None,
        };
        match service.request_local_developer_operation(&self.activity_owner_auth(), request, now) {
            Ok(record) => {
                self.activity.selected_id = Some(record.id.clone());
                self.activity.notice = None;
                self.activity_refresh();
                true
            }
            Err(error) => {
                self.activity.notice = Some(format!("error:{}", error.code()));
                self.activity_refresh();
                false
            }
        }
    }

    pub fn activity_resolve_permission(&mut self, process_id: &str, approve: bool) -> bool {
        let Some(service) = self.activity_service() else {
            return false;
        };
        match service.resolve_permission(
            &self.activity_owner_auth(),
            process_id,
            approve,
            now_seconds(),
        ) {
            Ok(_) => {
                self.activity.notice = None;
                self.activity_refresh();
                true
            }
            Err(error) => {
                self.activity.notice = Some(format!("error:{}", error.code()));
                false
            }
        }
    }

    pub fn activity_answer_question(&mut self, process_id: &str, answer: &str) -> bool {
        let Some(service) = self.activity_service() else {
            return false;
        };
        match service.answer_user_question(
            &self.activity_owner_auth(),
            process_id,
            answer,
            now_seconds(),
        ) {
            Ok(_) => {
                self.activity.answer_text.clear();
                self.activity.notice = None;
                self.activity_refresh();
                true
            }
            Err(error) => {
                self.activity.notice = Some(format!("error:{}", error.code()));
                false
            }
        }
    }

    pub fn activity_cancel_process(&mut self, process_id: &str) -> bool {
        let Some(service) = self.activity_service() else {
            return false;
        };
        match service.cancel_process(&self.activity_owner_auth(), process_id, now_seconds()) {
            Ok(_) => {
                self.activity_refresh();
                true
            }
            Err(error) => {
                self.activity.notice = Some(format!("error:{}", error.code()));
                false
            }
        }
    }

    pub fn activity_request_workspace_default(&self) -> String {
        let workspace = match self.active().location() {
            Location::Local(directory) => directory.clone(),
            _ => self.config_dir(),
        };
        workspace.to_string_lossy().to_string()
    }

    pub fn activity_operations()
    -> &'static [rc_runtime::agent_activity::LocalDeveloperOperationSpec] {
        &LOCAL_DEVELOPER_OPERATIONS
    }

    pub fn activity_permission_for(&self, process_id: &str) -> Option<&ActivityPermissionRequest> {
        self.activity_process(process_id)
            .and_then(|row| row.pending_permission.as_ref())
    }

    /// Ensure the demo/request form has sensible defaults without mutating user input.
    pub fn activity_ensure_form_defaults(&mut self) {
        if self.activity.request_agent.trim().is_empty() {
            self.activity.request_agent = "agent:qwen".into();
        }
        if self.activity.request_operation.trim().is_empty() {
            self.activity.request_operation = "rustc_version".into();
        }
        if self.activity.request_workspace.trim().is_empty() {
            self.activity.request_workspace = self.activity_request_workspace_default();
        }
    }

    /// Test/demo hook: mark an observed event-only/final-result-only operation in the activity area
    /// without fabricating output.
    pub fn activity_record_observed_demo(
        &mut self,
        output_mode: rc_runtime::agent_activity::ActivityOutputMode,
    ) {
        let Some(service) = self.activity_service() else {
            return;
        };
        let request = rc_runtime::agent_activity::ObservedOperationRequest {
            agent_id: "agent:astra".into(),
            objective: "Observed durable task activity".into(),
            output_mode,
            order_id: None,
            source: "durable_task_event".into(),
        };
        if let Ok(record) =
            service.record_observed_operation(&self.activity_owner_auth(), request, now_seconds())
        {
            self.activity.selected_id = Some(record.id);
            self.activity_refresh();
        }
    }
}
