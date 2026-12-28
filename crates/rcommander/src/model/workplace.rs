//! Workplace model state and read-only queries (Milestone 2E.2 section 9).
//!
//! Snapshots are refreshed explicitly (on open, selection change, filter change or a bounded
//! periodic refresh while the view is visible) and cached in [`WorkplaceState`]; ordinary UI
//! repaints read the cache rather than querying SQLite. Every query is bounded and read-only.

use super::Model;
use rc_runtime::durable_tasks::{TaskError, TaskState, TaskStore};
use rc_runtime::session_store::StorageFailure;
use rc_runtime::task_continuation::ContinuationPackage;
use rc_runtime::workplace_tasks::{
    WorkplaceActivityItem, WorkplaceActivityPage, WorkplaceAgentDetail, WorkplaceBackgroundDetail,
    WorkplaceOperationalService, WorkplaceOverview, WorkplaceTaskCard, WorkplaceTaskDetail,
    WorkplaceTaskPage,
};
use rc_runtime::workplace_view::WorkplaceProposalDetail;

/// Maximum tasks cached by the Workplace task list across "load more" pages.
pub const WORKPLACE_MAX_CACHED_TASKS: usize = 200;
/// Maximum activity rows cached in memory; older history is paginated from SQLite on demand.
pub const WORKPLACE_MAX_CACHED_ACTIVITY: usize = 240;
const WORKPLACE_ACTIVITY_PAGE: usize = 60;
const WORKPLACE_TASK_PAGE: usize = 50;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WorkplaceSelection {
    #[default]
    None,
    Agent(String),
    Task(String),
    Proposal(String),
    Background(String),
}

/// Cached presentation state of the Workplace view. Purely session state.
#[derive(Clone, Debug, Default)]
pub struct WorkplaceState {
    pub selection: WorkplaceSelection,
    /// When set, the activity feed and task list show only this agent's work.
    pub agent_filter: Option<String>,
    pub overview: Option<WorkplaceOverview>,
    pub task_items: Vec<WorkplaceTaskCard>,
    pub task_next_cursor: Option<String>,
    pub task_has_more: bool,
    pub activity: Vec<WorkplaceActivityItem>,
    pub activity_next_before_id: Option<i64>,
    pub activity_has_more: bool,
    pub detail_task: Option<WorkplaceTaskDetail>,
    pub detail_agent: Option<WorkplaceAgentDetail>,
    pub detail_proposal: Option<WorkplaceProposalDetail>,
    pub detail_background: Option<WorkplaceBackgroundDetail>,
    pub detail_missing: bool,
    /// Owner review for the currently inspected continuation event (session state; 2E.4).
    pub continuation_review: Option<rc_runtime::task_continuation_flow::ContinuationReview>,
    /// Last owner action outcome notice for the Workplace (session state).
    pub continuation_notice: Option<crate::model::continuation::ContinuationNotice>,
    /// Bounded evidence preview for the currently inspected result (session state).
    pub evidence_preview: Option<rc_runtime::evidence_preview::EvidencePreview>,
    pub evidence_preview_error: Option<String>,
    pub last_refresh_at: Option<i64>,
    pub storage_failure: Option<StorageFailure>,
    /// Latest startup reconciliation summary for the unobtrusive status line.
    pub recovery_summary: Option<String>,
}

impl Model {
    /// The authoritative durable task store, when the profile session database opened.
    pub fn durable_task_store(&self) -> Option<&rc_runtime::durable_tasks::SqliteTaskStore> {
        self.durable_task_store.as_ref()
    }

    /// Bounded overview query (read-only; used by tests and explicit refreshes).
    pub fn workplace_overview(&self) -> Result<WorkplaceOverview, StorageFailure> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err(self.workplace_unavailable());
        };
        let proposals = self.durable_proposal_store.clone();
        let service = WorkplaceOperationalService::new(
            &store,
            proposals
                .as_deref()
                .map(|store| store as &dyn rc_runtime::durable_proposals::ProposalStore),
            now_unix(),
        );
        service
            .overview(WORKPLACE_TASK_PAGE)
            .map_err(|error| error.failure())
    }

    pub fn workplace_task_page(
        &self,
        state: Option<TaskState>,
        agent_id: Option<&str>,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<WorkplaceTaskPage, StorageFailure> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err(self.workplace_unavailable());
        };
        let proposals = self.durable_proposal_store.clone();
        let service = WorkplaceOperationalService::new(
            &store,
            proposals
                .as_deref()
                .map(|store| store as &dyn rc_runtime::durable_proposals::ProposalStore),
            now_unix(),
        );
        service
            .task_page(state, agent_id, cursor, limit)
            .map_err(|error| error.failure())
    }

    pub fn workplace_task_detail(
        &self,
        task_id: &str,
    ) -> Result<Option<WorkplaceTaskDetail>, StorageFailure> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err(self.workplace_unavailable());
        };
        let proposals = self.durable_proposal_store.clone();
        let service = WorkplaceOperationalService::new(
            &store,
            proposals
                .as_deref()
                .map(|store| store as &dyn rc_runtime::durable_proposals::ProposalStore),
            now_unix(),
        );
        service
            .task_detail(task_id)
            .map_err(|error| error.failure())
    }

    pub fn workplace_agent_detail(
        &self,
        agent_id: &str,
    ) -> Result<Option<WorkplaceAgentDetail>, StorageFailure> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err(self.workplace_unavailable());
        };
        let proposals = self.durable_proposal_store.clone();
        let service = WorkplaceOperationalService::new(
            &store,
            proposals
                .as_deref()
                .map(|store| store as &dyn rc_runtime::durable_proposals::ProposalStore),
            now_unix(),
        );
        service
            .agent_detail(agent_id)
            .map_err(|error| error.failure())
    }

    pub fn workplace_background_detail(
        &self,
        wait_id: &str,
    ) -> Result<Option<WorkplaceBackgroundDetail>, StorageFailure> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err(self.workplace_unavailable());
        };
        let service = WorkplaceOperationalService::new(&store, None, now_unix());
        service
            .background_detail(wait_id)
            .map_err(|error| error.failure())
    }

    pub fn workplace_activity_page(
        &self,
        agent_id: Option<&str>,
        task_id: Option<&str>,
        before_id: Option<i64>,
        limit: usize,
    ) -> Result<WorkplaceActivityPage, StorageFailure> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err(self.workplace_unavailable());
        };
        let service = WorkplaceOperationalService::new(&store, None, now_unix());
        service
            .activity(agent_id, task_id, None, before_id, limit)
            .map_err(|error| error.failure())
    }

    pub fn workplace_continuation(&self, task_id: &str) -> Option<ContinuationPackage> {
        let store = self.durable_task_store.as_ref()?;
        store.continuation(task_id).ok().flatten()
    }

    /// Read one evidence file through its reference with a strict byte bound.
    pub fn workplace_evidence_content(
        &self,
        evidence_id: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, TaskError> {
        let Some(store) = self.durable_task_store.as_ref() else {
            return Err(TaskError::Storage(
                rc_runtime::session_store::StorageError::Unavailable(
                    "task storage unavailable".into(),
                ),
            ));
        };
        let Some(reference) = store.load_evidence(evidence_id)? else {
            return Ok(None);
        };
        let root = self
            .task_evidence_root
            .clone()
            .unwrap_or_else(|| self.config_file("task-evidence"));
        let evidence_store = rc_runtime::durable_tasks::EvidenceStore::new(root);
        evidence_store.read_bounded(&reference, max_bytes).map(Some)
    }

    /// Relate an existing durable proposal to a task (stable reference survives restart).
    pub fn link_task_proposal(
        &self,
        task_id: &str,
        proposal_id: &str,
        relation: &str,
    ) -> Result<(), TaskError> {
        let Some(store) = self.durable_task_store.as_ref() else {
            return Err(TaskError::Storage(
                rc_runtime::session_store::StorageError::Unavailable(
                    "task storage unavailable".into(),
                ),
            ));
        };
        store.link_proposal(task_id, proposal_id, relation, now_unix())?;
        let _ = self.audit().record(
            "workplace",
            "task:proposal_link",
            task_id,
            "profile",
            rc_core::audit::Verdict::Approved,
            &format!("task={task_id}; proposal={proposal_id}; relation={relation}"),
        );
        Ok(())
    }

    pub fn durable_task_reconciliation_report(
        &self,
    ) -> Option<&rc_runtime::durable_tasks::ReconciliationReport> {
        self.durable_task_reconcile_report.as_ref()
    }

    fn workplace_unavailable(&self) -> StorageFailure {
        self.durable_storage_failure
            .clone()
            .unwrap_or(StorageFailure {
                code: "storage_unavailable".into(),
            })
    }

    /// Refresh all cached Workplace snapshots from the authoritative stores.
    pub fn refresh_workplace(&mut self) {
        let Some(store) = self.durable_task_store.clone() else {
            let failure = self.workplace_unavailable();
            self.workplace.storage_failure = Some(failure);
            return;
        };
        let proposals = self.durable_proposal_store.clone();
        let now = now_unix();
        let service = WorkplaceOperationalService::new(
            &store,
            proposals
                .as_deref()
                .map(|store| store as &dyn rc_runtime::durable_proposals::ProposalStore),
            now,
        );
        match service.overview(WORKPLACE_TASK_PAGE) {
            Ok(overview) => {
                let agent_filter = self.workplace.agent_filter.clone();
                let activity = service
                    .activity(
                        agent_filter.as_deref(),
                        None,
                        None,
                        None,
                        WORKPLACE_ACTIVITY_PAGE,
                    )
                    .ok();
                let filtered_tasks = service
                    .task_page(None, agent_filter.as_deref(), None, WORKPLACE_TASK_PAGE)
                    .ok();
                self.workplace.overview = Some(overview);
                if let Some(page) = filtered_tasks {
                    self.workplace.task_items = page.items;
                    self.workplace.task_next_cursor = page.next_cursor;
                    self.workplace.task_has_more = page.has_more;
                } else {
                    self.workplace.task_items = self
                        .workplace
                        .overview
                        .as_ref()
                        .map(|overview| overview.tasks.items.clone())
                        .unwrap_or_default();
                    self.workplace.task_next_cursor = self
                        .workplace
                        .overview
                        .as_ref()
                        .and_then(|overview| overview.tasks.next_cursor.clone());
                    self.workplace.task_has_more = self
                        .workplace
                        .overview
                        .as_ref()
                        .is_some_and(|overview| overview.tasks.has_more);
                }
                if let Some(activity) = activity {
                    self.workplace.activity = activity.items;
                    self.workplace.activity_next_before_id = activity.next_before_id;
                    self.workplace.activity_has_more = activity.has_more;
                } else {
                    self.workplace.activity.clear();
                    self.workplace.activity_has_more = false;
                }
                self.workplace.storage_failure = None;
                self.workplace.last_refresh_at = Some(now);
            }
            Err(error) => {
                self.workplace.storage_failure = Some(StorageFailure {
                    code: error.code().to_string(),
                });
                return;
            }
        }
        self.refresh_workplace_selection();
        // Drop a selection that points at an entity which no longer exists.
        if self.workplace.detail_missing {
            self.workplace.selection = WorkplaceSelection::None;
            self.workplace.detail_missing = false;
            self.workplace.detail_task = None;
            self.workplace.detail_agent = None;
            self.workplace.detail_proposal = None;
            self.workplace.detail_background = None;
        }
    }

    /// Periodic bounded refresh while the Workplace is visible. Returns true when data changed.
    pub fn poll_workplace(&mut self, max_age_seconds: i64) -> bool {
        if !self.any_panel_shows_workplace() && !self.show_workplace_window {
            return false;
        }
        let now = now_unix();
        let stale = self
            .workplace
            .last_refresh_at
            .is_none_or(|at| now.saturating_sub(at) >= max_age_seconds.max(1));
        if !stale {
            return false;
        }
        self.refresh_workplace();
        true
    }

    /// Append the next bounded task page; never grows past [`WORKPLACE_MAX_CACHED_TASKS`].
    pub fn load_more_workplace_tasks(&mut self) {
        let Some(cursor) = self.workplace.task_next_cursor.clone() else {
            self.workplace.task_has_more = false;
            return;
        };
        let filtered = self.workplace.agent_filter.clone();
        match self.workplace_task_page(
            None,
            filtered.as_deref(),
            Some(&cursor),
            WORKPLACE_TASK_PAGE,
        ) {
            Ok(page) => {
                for item in page.items {
                    if !self
                        .workplace
                        .task_items
                        .iter()
                        .any(|card| card.id == item.id)
                    {
                        self.workplace.task_items.push(item);
                    }
                }
                if self.workplace.task_items.len() >= WORKPLACE_MAX_CACHED_TASKS {
                    self.workplace
                        .task_items
                        .truncate(WORKPLACE_MAX_CACHED_TASKS);
                    self.workplace.task_has_more = false;
                    self.workplace.task_next_cursor = None;
                } else {
                    self.workplace.task_next_cursor = page.next_cursor;
                    self.workplace.task_has_more = page.has_more;
                }
            }
            Err(error) => {
                self.workplace.storage_failure = Some(error);
                self.workplace.task_has_more = false;
            }
        }
    }

    /// Append one older activity page; bounded to [`WORKPLACE_MAX_CACHED_ACTIVITY`].
    pub fn load_older_workplace_activity(&mut self) {
        let Some(before) = self.workplace.activity_next_before_id else {
            self.workplace.activity_has_more = false;
            return;
        };
        let filtered = self.workplace.agent_filter.clone();
        match self.workplace_activity_page(
            filtered.as_deref(),
            None,
            Some(before),
            WORKPLACE_ACTIVITY_PAGE,
        ) {
            Ok(page) => {
                for item in page.items {
                    if !self.workplace.activity.iter().any(|row| row.id == item.id) {
                        self.workplace.activity.push(item);
                    }
                }
                if self.workplace.activity.len() >= WORKPLACE_MAX_CACHED_ACTIVITY {
                    self.workplace
                        .activity
                        .truncate(WORKPLACE_MAX_CACHED_ACTIVITY);
                    self.workplace.activity_has_more = false;
                    self.workplace.activity_next_before_id = None;
                } else {
                    self.workplace.activity_next_before_id = page.next_before_id;
                    self.workplace.activity_has_more = page.has_more;
                }
            }
            Err(error) => {
                self.workplace.storage_failure = Some(error);
                self.workplace.activity_has_more = false;
            }
        }
    }

    pub fn select_workplace_agent(&mut self, agent_id: &str) {
        self.workplace.selection = WorkplaceSelection::Agent(agent_id.to_string());
        self.refresh_workplace_selection();
    }

    pub fn select_workplace_task(&mut self, task_id: &str) {
        self.workplace.selection = WorkplaceSelection::Task(task_id.to_string());
        self.refresh_workplace_selection();
    }

    pub fn select_workplace_proposal(&mut self, proposal_id: &str) {
        self.workplace.selection = WorkplaceSelection::Proposal(proposal_id.to_string());
        self.refresh_workplace_selection();
    }

    pub fn select_workplace_background(&mut self, wait_id: &str) {
        self.workplace.selection = WorkplaceSelection::Background(wait_id.to_string());
        self.refresh_workplace_selection();
    }

    pub fn clear_workplace_selection(&mut self) {
        self.workplace.selection = WorkplaceSelection::None;
        self.workplace.detail_task = None;
        self.workplace.detail_agent = None;
        self.workplace.detail_proposal = None;
        self.workplace.detail_background = None;
        self.workplace.detail_missing = false;
    }

    /// Toggle the agent activity filter; selection stays stable while the feed changes.
    pub fn toggle_workplace_agent_filter(&mut self, agent_id: &str) {
        if self.workplace.agent_filter.as_deref() == Some(agent_id) {
            self.workplace.agent_filter = None;
        } else {
            self.workplace.agent_filter = Some(agent_id.to_string());
        }
        self.refresh_workplace();
    }

    pub fn clear_workplace_agent_filter(&mut self) {
        if self.workplace.agent_filter.take().is_some() {
            self.refresh_workplace();
        }
    }

    /// The shared deterministic waiting service when the profile database is available.
    pub fn task_wait_service(&self) -> Option<&rc_runtime::task_wait_service::TaskWaitService> {
        self.task_wait_service.as_ref()
    }

    /// Register a durable wait through the shared waiting service and refresh Workplace.
    pub fn register_task_wait(
        &mut self,
        registration: rc_runtime::task_wait_service::WaitRegistration,
    ) -> Result<rc_runtime::durable_tasks::WaitingConditionRecord, TaskError> {
        let Some(service) = self.task_wait_service.clone() else {
            return Err(TaskError::Storage(
                rc_runtime::session_store::StorageError::Unavailable(
                    "task storage unavailable".into(),
                ),
            ));
        };
        let wait = service.register(registration)?;
        self.task_wait_next_due_at = service.store().next_wait_due_at().ok().flatten();
        if self.any_panel_shows_workplace() || self.show_workplace_window {
            self.refresh_workplace();
        }
        Ok(wait)
    }

    /// Next GUI wake-up time for the waiting service, if any automatic wait is pending.
    pub fn next_task_wait_due_at(&self) -> Option<i64> {
        self.task_wait_next_due_at
    }

    /// True while the bounded background waiting worker is observing a tick.
    pub fn task_wait_tick_in_flight(&self) -> bool {
        self.task_wait_worker
            .as_ref()
            .is_some_and(|worker| worker.is_in_flight())
    }

    /// Perform one bounded waiting-service tick immediately. No inference is involved; the
    /// waiter only observes persisted conditions and publishes durable continuation events.
    /// This is used by headless callers/tests; the GUI loop uses the bounded worker instead.
    pub fn tick_task_waits_now(
        &mut self,
    ) -> Result<rc_runtime::task_wait_service::WaitTickReport, TaskError> {
        let Some(service) = self.task_wait_service.clone() else {
            return Err(TaskError::Storage(
                rc_runtime::session_store::StorageError::Unavailable(
                    "task storage unavailable".into(),
                ),
            ));
        };
        let report = service.tick()?;
        self.apply_task_wait_report(Ok(report))
    }

    /// Apply one waiting-service result to the model state and refresh Workplace when visible.
    fn apply_task_wait_report(
        &mut self,
        report: Result<rc_runtime::task_wait_service::WaitTickReport, TaskError>,
    ) -> Result<rc_runtime::task_wait_service::WaitTickReport, TaskError> {
        match report {
            Ok(report) => {
                self.task_wait_next_due_at = report.next_due_at;
                self.task_wait_last_poll_at = Some(now_unix());
                if report.changed()
                    && (self.any_panel_shows_workplace() || self.show_workplace_window)
                {
                    self.refresh_workplace();
                }
                Ok(report)
            }
            Err(error) => {
                if matches!(error, TaskError::Storage(_)) {
                    self.workplace.storage_failure = Some(StorageFailure {
                        code: error.code().to_string(),
                    });
                }
                Err(error)
            }
        }
    }

    /// Calm periodic waiter poll used by the GUI loop. It runs regardless of whether Workplace
    /// is visible, is bounded to one poll per `min_interval_seconds`, never starts inference and
    /// never executes pending commands. When the background worker exists, the tick runs there
    /// and this method only drains its completed report and requests the next bounded tick; it
    /// never blocks the render thread on filesystem, process or SQLite observation.
    /// Returns true when a meaningful change was observed.
    pub fn poll_task_waits(&mut self, min_interval_seconds: i64) -> bool {
        if self.task_wait_service.is_none() {
            return false;
        }
        let mut changed = false;
        if let Some(worker) = &self.task_wait_worker {
            let mut completed = None;
            while let Some(report) = worker.try_recv() {
                completed = Some(report);
            }
            if let Some(report) = completed {
                changed = self
                    .apply_task_wait_report(report)
                    .map(|r| r.changed())
                    .unwrap_or(false);
            }
        }
        let now = now_unix();
        let due = self
            .task_wait_last_poll_at
            .is_none_or(|last| now.saturating_sub(last) >= min_interval_seconds.max(1));
        if !due {
            return changed;
        }
        let Some(service) = self.task_wait_service.clone() else {
            return changed;
        };
        if let Some(worker) = &self.task_wait_worker {
            if worker.request_tick(&service) {
                self.task_wait_last_poll_at = Some(now);
            }
            return changed;
        }
        // No worker (headless or test construction without a profile database worker): keep the
        // explicit bounded synchronous fallback.
        match self.apply_task_wait_report(service.tick()) {
            Ok(report) => report.changed() || changed,
            Err(_) => changed,
        }
    }

    fn refresh_workplace_selection(&mut self) {
        self.workplace.detail_task = None;
        self.workplace.detail_agent = None;
        self.workplace.detail_proposal = None;
        self.workplace.detail_background = None;
        self.workplace.detail_missing = false;
        match self.workplace.selection.clone() {
            WorkplaceSelection::None => {}
            WorkplaceSelection::Agent(agent_id) => match self.workplace_agent_detail(&agent_id) {
                Ok(Some(detail)) => self.workplace.detail_agent = Some(detail),
                Ok(None) => self.workplace.detail_missing = true,
                Err(failure) => self.workplace.storage_failure = Some(failure),
            },
            WorkplaceSelection::Task(task_id) => match self.workplace_task_detail(&task_id) {
                Ok(Some(detail)) => self.workplace.detail_task = Some(detail),
                Ok(None) => self.workplace.detail_missing = true,
                Err(failure) => self.workplace.storage_failure = Some(failure),
            },
            WorkplaceSelection::Proposal(proposal_id) => {
                match self.workplace_proposal_detail(&proposal_id) {
                    Ok(Some(detail)) => self.workplace.detail_proposal = Some(detail),
                    Ok(None) => self.workplace.detail_missing = true,
                    Err(failure) => self.workplace.storage_failure = Some(failure),
                }
            }
            WorkplaceSelection::Background(wait_id) => {
                match self.workplace_background_detail(&wait_id) {
                    Ok(Some(detail)) => self.workplace.detail_background = Some(detail),
                    Ok(None) => self.workplace.detail_missing = true,
                    Err(failure) => self.workplace.storage_failure = Some(failure),
                }
            }
        }
    }
}

fn now_unix() -> i64 {
    chrono::Local::now().timestamp()
}
