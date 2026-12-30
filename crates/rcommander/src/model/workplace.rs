//! Workplace model state and read-only queries (Milestone 2E.2 section 9).
//!
//! Snapshots are refreshed explicitly (on open, selection change, filter change or a bounded
//! periodic refresh while the view is visible) and cached in [`WorkplaceState`]; ordinary UI
//! repaints read the cache rather than querying SQLite. Every query is bounded and read-only.

use super::Model;
use rc_core::audit::AuditLog;
use rc_runtime::agent_consultation::{
    AgentConsultationService, ConversationDetail, ConversationSummary, CreateSeriesRequest,
    ROUND_OWNER_ID, RoundDetail, RoundMessageKind, RoundMessageRequest, RoundMode, RoundOutcome,
    RoundStance, RoundSubmitRequest, RoundSummary, SeriesDetail, SeriesLimits, SeriesSummaryView,
    StartNextRoundRequest,
};
use rc_runtime::agent_provider_tools::SharedAuditSink;
use rc_runtime::durable_tasks::{TaskError, TaskState, TaskStore};
use rc_runtime::external_sessions::{
    ExternalSessionDetail, ExternalSessionService, ExternalSessionView,
};
use rc_runtime::mailbox::{
    MailboxDraftRequest, MailboxFolder, MailboxListQuery, MailboxPriority, MailboxSendRequest,
    MailboxService, MailboxSort,
};
use rc_runtime::session_store::{StorageFailure, profile_identity};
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
    ExternalSession(String),
    Conversation(String),
    Round(String),
    Series(String),
    Mailbox(String),
    Order(String),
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
    /// External agent sessions waiting for owner approval or currently active (Milestone 2E.5).
    pub external_sessions: Vec<ExternalSessionView>,
    pub detail_external: Option<ExternalSessionDetail>,
    /// Last external-session owner action outcome code (session state; never contains secrets).
    pub external_notice: Option<String>,
    /// Durable consultations and work requests with external colleagues (Milestone 2E.6).
    pub conversations: Vec<rc_runtime::agent_consultation::ConversationSummary>,
    pub detail_conversation: Option<rc_runtime::agent_consultation::ConversationDetail>,
    pub conversation_notice: Option<String>,
    /// Durable multi-agent consultation rounds (Milestone 2E.7).
    pub rounds: Vec<RoundSummary>,
    pub detail_round: Option<RoundDetail>,
    pub round_notice: Option<String>,
    /// Owner drafts for creating a round or contributing to one (session state only).
    pub round_create_open: bool,
    pub round_create_title: String,
    pub round_create_question: String,
    pub round_create_deadline_seconds: String,
    pub round_create_max_discussion: String,
    pub round_create_max_revisions: String,
    pub round_create_owner_participates: bool,
    pub round_create_independent: bool,
    pub round_create_sessions: Vec<String>,
    pub round_create_context_refs: String,
    pub round_opinion_text: String,
    pub round_opinion_stance: String,
    pub round_opinion_position: String,
    pub round_message_text: String,
    pub round_message_kind: String,
    /// Durable iterative consultation series (Milestone 2E.8).
    pub series: Vec<SeriesSummaryView>,
    pub detail_series: Option<SeriesDetail>,
    pub series_notice: Option<String>,
    pub series_create_open: bool,
    pub series_create_title: String,
    pub series_create_question: String,
    pub series_create_deadline_seconds: String,
    pub series_create_max_rounds: String,
    pub series_create_max_findings: String,
    pub series_create_owner_participates: bool,
    pub series_create_independent: bool,
    pub series_create_sessions: Vec<String>,
    pub series_create_context_refs: String,
    pub series_next_focus: String,
    /// Durable personal mailboxes (Milestone 2E.9): metadata, per-mailbox view state and drafts.
    pub mailboxes: Vec<rc_runtime::mailbox::MailboxIdentityRecord>,
    pub mailbox_folders: Vec<rc_runtime::mailbox::MailboxFolderView>,
    pub mailbox_messages: Vec<serde_json::Value>,
    pub mailbox_drafts: Vec<serde_json::Value>,
    pub mailbox_total: usize,
    pub mailbox_next_cursor: Option<usize>,
    pub mailbox_folder: MailboxFolder,
    pub mailbox_search: String,
    pub mailbox_selected_message: Option<serde_json::Value>,
    pub mailbox_thread: Option<rc_runtime::mailbox::MailboxThreadView>,
    pub mailbox_storage: Option<rc_runtime::mailbox::MailboxStorageView>,
    pub mailbox_status: Option<rc_runtime::mailbox::MailboxStatusView>,
    pub mailbox_notice: Option<String>,
    pub mailbox_compose_open: bool,
    pub mailbox_compose_to: String,
    pub mailbox_compose_cc: String,
    pub mailbox_compose_bcc: String,
    pub mailbox_compose_subject: String,
    pub mailbox_compose_body: String,
    pub mailbox_compose_priority: String,
    pub mailbox_compose_reply_to: Option<String>,
    pub mailbox_compose_forward_of: Option<String>,
    pub mailbox_compose_draft_id: Option<String>,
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

    /// Open the profile-bound external-session service (Milestone 2E.5).
    pub fn external_session_service(&self) -> Result<ExternalSessionService, StorageFailure> {
        let Some(store) = self.durable_task_store.clone() else {
            return Err(self.workplace_unavailable());
        };
        let dir = self.config_dir();
        let profile_id = profile_identity(&dir);
        let audit = SharedAuditSink::new(AuditLog::new(self.config_file("audit.log"), true));
        let evidence_root = self
            .task_evidence_root
            .clone()
            .unwrap_or_else(|| self.config_file("task-evidence"));
        Ok(
            ExternalSessionService::new(store, evidence_root, profile_id)
                .with_observer(true)
                .with_audit(Some(audit)),
        )
    }

    pub fn workplace_external_sessions(&self) -> Result<Vec<ExternalSessionView>, StorageFailure> {
        let service = self.external_session_service()?;
        service
            .list_owner_views(now_unix())
            .map_err(|error| StorageFailure {
                code: error.code().to_string(),
            })
    }

    /// Open the profile-bound durable consultation service (Milestone 2E.6).
    pub fn consultation_service(&self) -> Result<AgentConsultationService, StorageFailure> {
        let external = self.external_session_service()?;
        let store = external.store().clone();
        let audit = SharedAuditSink::new(AuditLog::new(self.config_file("audit.log"), true));
        Ok(AgentConsultationService::new(store, external).with_audit(Some(audit)))
    }

    /// Open the active household's durable personal mailbox service (Milestone 2E.9/2E.11).
    /// The mailbox data store follows the active household storage location; external-session
    /// authentication stays on the host profile store.
    pub fn mailbox_service(&self) -> Result<MailboxService, StorageFailure> {
        let runtime = self.household_runtime().map_err(|error| StorageFailure {
            code: error.code().to_string(),
        })?;
        let external = self.external_session_service()?;
        Ok(runtime.mailbox_service(&external))
    }

    pub fn workplace_mailboxes(
        &self,
    ) -> Result<Vec<rc_runtime::mailbox::MailboxIdentityRecord>, StorageFailure> {
        let service = self.mailbox_service()?;
        service.list_mailboxes().map_err(Self::mailbox_failure_code)
    }

    fn mailbox_failure_code(error: rc_runtime::mailbox::MailboxError) -> StorageFailure {
        StorageFailure {
            code: error.code().to_string(),
        }
    }

    fn selected_mailbox_id(&self) -> Option<String> {
        match &self.workplace.selection {
            WorkplaceSelection::Mailbox(id) => Some(id.clone()),
            _ => None,
        }
    }

    fn clear_mailbox_compose(&mut self) {
        self.workplace.mailbox_compose_open = false;
        self.workplace.mailbox_compose_to.clear();
        self.workplace.mailbox_compose_cc.clear();
        self.workplace.mailbox_compose_bcc.clear();
        self.workplace.mailbox_compose_subject.clear();
        self.workplace.mailbox_compose_body.clear();
        self.workplace.mailbox_compose_priority = "normal".into();
        self.workplace.mailbox_compose_reply_to = None;
        self.workplace.mailbox_compose_forward_of = None;
        self.workplace.mailbox_compose_draft_id = None;
    }

    pub fn select_workplace_mailbox(&mut self, mailbox_id: &str) {
        self.workplace.selection = WorkplaceSelection::Mailbox(mailbox_id.to_string());
        self.workplace.mailbox_folder = MailboxFolder::Inbox;
        self.workplace.mailbox_search.clear();
        self.workplace.mailbox_selected_message = None;
        self.workplace.mailbox_thread = None;
        self.workplace.mailbox_notice = None;
        self.clear_mailbox_compose();
        self.refresh_workplace_selection();
    }

    pub fn refresh_workplace_mailbox(&mut self) {
        if let Some(mailbox_id) = self.selected_mailbox_id() {
            self.refresh_mailbox_view(&mailbox_id);
        }
    }

    fn refresh_mailbox_view(&mut self, mailbox_id: &str) {
        let service = match self.mailbox_service() {
            Ok(service) => service,
            Err(failure) => {
                self.workplace.storage_failure = Some(failure);
                return;
            }
        };
        let folder = self.workplace.mailbox_folder;
        let search = self.workplace.mailbox_search.trim().to_string();
        let query = MailboxListQuery {
            folder: Some(folder),
            search: if search.is_empty() {
                None
            } else {
                Some(search)
            },
            include_trash: true,
            sort: MailboxSort::Newest,
            limit: 30,
            ..MailboxListQuery::default()
        };
        let folders = match service.folders(mailbox_id) {
            Ok(folders) => folders,
            Err(error) => {
                self.workplace.mailbox_notice = Some(error.code().to_string());
                return;
            }
        };
        let storage = service.storage(mailbox_id).ok();
        let status = service.status(mailbox_id, None).ok();
        let page = match service.list_messages(mailbox_id, query) {
            Ok(page) => page,
            Err(error) => {
                self.workplace.mailbox_notice = Some(error.code().to_string());
                return;
            }
        };
        self.workplace.mailbox_folders = folders;
        self.workplace.mailbox_storage = storage;
        self.workplace.mailbox_status = status;
        self.workplace.mailbox_messages = page.messages;
        self.workplace.mailbox_drafts = page.drafts;
        self.workplace.mailbox_total = page.total;
        self.workplace.mailbox_next_cursor = page.next_cursor;
        if let Some(selected) = self.workplace.mailbox_selected_message.clone() {
            let message_id = selected["message_id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            match service.read_message(mailbox_id, &message_id) {
                Ok(detail) => {
                    let thread_id = detail["thread_id"].as_str().unwrap_or_default().to_string();
                    self.workplace.mailbox_thread = service
                        .read_thread(mailbox_id, &thread_id, false, 0, 20)
                        .ok();
                    self.workplace.mailbox_selected_message = Some(detail);
                }
                Err(_) => {
                    self.workplace.mailbox_selected_message = None;
                    self.workplace.mailbox_thread = None;
                }
            }
        }
    }

    pub fn set_workplace_mailbox_folder(&mut self, folder: MailboxFolder) {
        self.workplace.mailbox_folder = folder;
        self.workplace.mailbox_selected_message = None;
        self.workplace.mailbox_thread = None;
        self.refresh_workplace_mailbox();
    }

    pub fn select_workplace_mailbox_message(&mut self, message_id: &str) {
        let Some(mailbox_id) = self.selected_mailbox_id() else {
            return;
        };
        let service = match self.mailbox_service() {
            Ok(service) => service,
            Err(failure) => {
                self.workplace.storage_failure = Some(failure);
                return;
            }
        };
        match service.read_message(&mailbox_id, message_id) {
            Ok(detail) => {
                let thread_id = detail["thread_id"].as_str().unwrap_or_default().to_string();
                self.workplace.mailbox_thread = service
                    .read_thread(&mailbox_id, &thread_id, false, 0, 20)
                    .ok();
                self.workplace.mailbox_selected_message = Some(detail);
                self.workplace.mailbox_notice = None;
            }
            Err(error) => self.workplace.mailbox_notice = Some(error.code().to_string()),
        }
    }

    pub fn begin_workplace_mailbox_compose(&mut self) {
        self.clear_mailbox_compose();
        self.workplace.mailbox_compose_open = true;
    }

    pub fn begin_workplace_mailbox_reply(&mut self, message_id: &str) {
        let Some(mailbox_id) = self.selected_mailbox_id() else {
            return;
        };
        let Ok(service) = self.mailbox_service() else {
            return;
        };
        let Ok(detail) = service.read_message(&mailbox_id, message_id) else {
            return;
        };
        self.clear_mailbox_compose();
        let own_address = self
            .workplace
            .mailboxes
            .iter()
            .find(|mailbox| mailbox.mailbox_id == mailbox_id)
            .map(|mailbox| mailbox.address.clone())
            .unwrap_or_default();
        let sender = detail["sender_address"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if sender != own_address {
            self.workplace.mailbox_compose_to = sender;
        } else if let Some(first) = detail["to"].as_array().and_then(|list| list.first()) {
            self.workplace.mailbox_compose_to =
                first["address"].as_str().unwrap_or_default().to_string();
        }
        let subject = detail["subject"].as_str().unwrap_or_default();
        self.workplace.mailbox_compose_subject = if subject.starts_with("Re: ") {
            subject.to_string()
        } else {
            format!("Re: {subject}")
        };
        self.workplace.mailbox_compose_reply_to = Some(message_id.to_string());
        self.workplace.mailbox_compose_open = true;
    }

    pub fn begin_workplace_mailbox_forward(&mut self, message_id: &str) {
        let Some(mailbox_id) = self.selected_mailbox_id() else {
            return;
        };
        let Ok(service) = self.mailbox_service() else {
            return;
        };
        let Ok(detail) = service.read_message(&mailbox_id, message_id) else {
            return;
        };
        self.clear_mailbox_compose();
        let subject = detail["subject"].as_str().unwrap_or_default();
        self.workplace.mailbox_compose_subject = if subject.starts_with("Fwd: ") {
            subject.to_string()
        } else {
            format!("Fwd: {subject}")
        };
        self.workplace.mailbox_compose_forward_of = Some(message_id.to_string());
        self.workplace.mailbox_compose_open = true;
    }

    pub fn edit_workplace_mailbox_draft(&mut self, draft_id: &str) {
        let Some(mailbox_id) = self.selected_mailbox_id() else {
            return;
        };
        let Ok(service) = self.mailbox_service() else {
            return;
        };
        let Ok(draft) = service.read_draft(&mailbox_id, draft_id) else {
            return;
        };
        self.clear_mailbox_compose();
        let join_addresses = |value: &serde_json::Value| -> String {
            value
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(|entry| entry.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default()
        };
        self.workplace.mailbox_compose_to = join_addresses(&draft["to"]);
        self.workplace.mailbox_compose_cc = join_addresses(&draft["cc"]);
        self.workplace.mailbox_compose_bcc = join_addresses(&draft["bcc"]);
        self.workplace.mailbox_compose_subject =
            draft["subject"].as_str().unwrap_or_default().to_string();
        self.workplace.mailbox_compose_body =
            draft["body"].as_str().unwrap_or_default().to_string();
        self.workplace.mailbox_compose_priority =
            draft["priority"].as_str().unwrap_or("normal").to_string();
        self.workplace.mailbox_compose_reply_to =
            draft["reply_to_message_id"].as_str().map(str::to_string);
        self.workplace.mailbox_compose_forward_of =
            draft["forward_of_message_id"].as_str().map(str::to_string);
        self.workplace.mailbox_compose_draft_id = Some(draft_id.to_string());
        self.workplace.mailbox_compose_open = true;
    }

    pub fn cancel_workplace_mailbox_compose(&mut self) {
        self.clear_mailbox_compose();
    }

    fn compose_addresses(value: &str) -> Vec<String> {
        value
            .split([',', ';', '\n'])
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_string)
            .collect()
    }

    pub fn send_workplace_mailbox_message(&mut self) {
        let Some(mailbox_id) = self.selected_mailbox_id() else {
            return;
        };
        let priority = MailboxPriority::parse(&self.workplace.mailbox_compose_priority)
            .unwrap_or(MailboxPriority::Normal);
        let request = MailboxSendRequest {
            to: Self::compose_addresses(&self.workplace.mailbox_compose_to),
            cc: Self::compose_addresses(&self.workplace.mailbox_compose_cc),
            bcc: Self::compose_addresses(&self.workplace.mailbox_compose_bcc),
            subject: self.workplace.mailbox_compose_subject.clone(),
            body: self.workplace.mailbox_compose_body.clone(),
            language: None,
            priority: Some(priority),
            labels: Vec::new(),
            references: Vec::new(),
            attachments: Vec::new(),
            thread_id: None,
            reply_to_message_id: self.workplace.mailbox_compose_reply_to.clone(),
            reply_all: false,
            forward_of_message_id: self.workplace.mailbox_compose_forward_of.clone(),
            draft_id: self.workplace.mailbox_compose_draft_id.clone(),
            idempotency_key: next_round_ui_key("mailbox-send"),
        };
        let service = match self.mailbox_service() {
            Ok(service) => service,
            Err(failure) => {
                self.workplace.storage_failure = Some(failure);
                return;
            }
        };
        match service.send_message(&mailbox_id, request, now_unix()) {
            Ok(_) => {
                self.workplace.mailbox_notice = Some("sent".into());
                self.clear_mailbox_compose();
                self.refresh_mailbox_view(&mailbox_id);
            }
            Err(error) => {
                self.workplace.mailbox_notice = Some(error.code().to_string());
            }
        }
    }

    pub fn save_workplace_mailbox_draft(&mut self) {
        let Some(mailbox_id) = self.selected_mailbox_id() else {
            return;
        };
        let priority = MailboxPriority::parse(&self.workplace.mailbox_compose_priority)
            .unwrap_or(MailboxPriority::Normal);
        let request = MailboxDraftRequest {
            to: Self::compose_addresses(&self.workplace.mailbox_compose_to),
            cc: Self::compose_addresses(&self.workplace.mailbox_compose_cc),
            bcc: Self::compose_addresses(&self.workplace.mailbox_compose_bcc),
            subject: self.workplace.mailbox_compose_subject.clone(),
            body: self.workplace.mailbox_compose_body.clone(),
            language: None,
            priority: Some(priority),
            labels: Vec::new(),
            references: Vec::new(),
            attachments: Vec::new(),
            thread_id: None,
            reply_to_message_id: self.workplace.mailbox_compose_reply_to.clone(),
            forward_of_message_id: self.workplace.mailbox_compose_forward_of.clone(),
            draft_id: self.workplace.mailbox_compose_draft_id.clone(),
            idempotency_key: Some(next_round_ui_key("mailbox-draft")),
        };
        let service = match self.mailbox_service() {
            Ok(service) => service,
            Err(failure) => {
                self.workplace.storage_failure = Some(failure);
                return;
            }
        };
        match service.save_draft(&mailbox_id, request, now_unix()) {
            Ok(_) => {
                self.workplace.mailbox_notice = Some("draft_saved".into());
                self.clear_mailbox_compose();
                self.refresh_mailbox_view(&mailbox_id);
            }
            Err(error) => {
                self.workplace.mailbox_notice = Some(error.code().to_string());
            }
        }
    }

    pub fn workplace_mailbox_mark_read(&mut self, message_id: &str, read: bool) {
        let Some(mailbox_id) = self.selected_mailbox_id() else {
            return;
        };
        let Ok(service) = self.mailbox_service() else {
            return;
        };
        match service.mark_read(&mailbox_id, message_id, read, now_unix()) {
            Ok(_) => {
                self.workplace.mailbox_notice =
                    Some(if read { "marked_read" } else { "marked_unread" }.into());
                self.refresh_mailbox_view(&mailbox_id);
            }
            Err(error) => self.workplace.mailbox_notice = Some(error.code().to_string()),
        }
    }

    pub fn workplace_mailbox_flag(&mut self, message_id: &str, starred: bool) {
        let Some(mailbox_id) = self.selected_mailbox_id() else {
            return;
        };
        let Ok(service) = self.mailbox_service() else {
            return;
        };
        match service.flag_message(
            &mailbox_id,
            message_id,
            Some(starred),
            None,
            None,
            now_unix(),
        ) {
            Ok(_) => {
                self.workplace.mailbox_notice =
                    Some(if starred { "starred" } else { "unstarred" }.into());
                self.refresh_mailbox_view(&mailbox_id);
            }
            Err(error) => self.workplace.mailbox_notice = Some(error.code().to_string()),
        }
    }

    pub fn workplace_mailbox_folder_action(&mut self, message_id: &str, action: &str) {
        let Some(mailbox_id) = self.selected_mailbox_id() else {
            return;
        };
        let Ok(service) = self.mailbox_service() else {
            return;
        };
        let now = now_unix();
        let result = match action {
            "archive" => service.archive_message(&mailbox_id, message_id, now),
            "trash" => service.trash_message(&mailbox_id, message_id, now),
            "restore" => service.restore_message(&mailbox_id, message_id, now),
            "delete" => service.delete_message(&mailbox_id, message_id, true, now),
            _ => return,
        };
        match result {
            Ok(_) => {
                self.workplace.mailbox_notice = Some(action.to_string());
                self.workplace.mailbox_selected_message = None;
                self.workplace.mailbox_thread = None;
                self.refresh_mailbox_view(&mailbox_id);
            }
            Err(error) => self.workplace.mailbox_notice = Some(error.code().to_string()),
        }
    }

    pub fn workplace_mailbox_discard_draft(&mut self, draft_id: &str) {
        let Some(mailbox_id) = self.selected_mailbox_id() else {
            return;
        };
        let Ok(service) = self.mailbox_service() else {
            return;
        };
        match service.discard_draft(&mailbox_id, draft_id, true, now_unix()) {
            Ok(_) => {
                self.workplace.mailbox_notice = Some("draft_discarded".into());
                self.clear_mailbox_compose();
                self.refresh_mailbox_view(&mailbox_id);
            }
            Err(error) => self.workplace.mailbox_notice = Some(error.code().to_string()),
        }
    }

    /// Bounded list of durable consultations and work requests for the Workplace.
    pub fn workplace_conversations(&self) -> Result<Vec<ConversationSummary>, StorageFailure> {
        let service = self.consultation_service()?;
        service
            .list_owner_views(now_unix())
            .map_err(|error| StorageFailure {
                code: error.code().to_string(),
            })
    }

    pub fn workplace_conversation_detail(
        &self,
        conversation_id: &str,
    ) -> Result<Option<ConversationDetail>, StorageFailure> {
        let service = self.consultation_service()?;
        service
            .owner_detail(conversation_id, now_unix())
            .map_err(|error| StorageFailure {
                code: error.code().to_string(),
            })
    }

    pub fn select_workplace_conversation(&mut self, conversation_id: &str) {
        self.workplace.selection = WorkplaceSelection::Conversation(conversation_id.to_string());
        self.workplace.conversation_notice = None;
        self.refresh_workplace_selection();
    }

    /// Bounded list of durable consultation rounds for the Workplace (Milestone 2E.7).
    pub fn workplace_rounds(&self) -> Result<Vec<RoundSummary>, StorageFailure> {
        let service = self.consultation_service()?;
        service
            .list_owner_rounds(now_unix())
            .map_err(|error| StorageFailure {
                code: error.code().to_string(),
            })
    }

    pub fn workplace_round_detail(
        &self,
        round_id: &str,
    ) -> Result<Option<RoundDetail>, StorageFailure> {
        let service = self.consultation_service()?;
        service
            .owner_round_detail(round_id, now_unix())
            .map_err(|error| StorageFailure {
                code: error.code().to_string(),
            })
    }

    pub fn select_workplace_round(&mut self, round_id: &str) {
        self.workplace.selection = WorkplaceSelection::Round(round_id.to_string());
        self.workplace.round_notice = None;
        self.workplace.round_create_open = false;
        self.refresh_workplace_selection();
    }

    fn record_round_notice(&mut self, outcome: String) {
        self.workplace.round_notice = Some(outcome);
        self.refresh_workplace();
    }

    fn round_action_outcome(result: Result<(), String>, success: &str) -> String {
        match result {
            Ok(()) => success.to_string(),
            Err(code) => code,
        }
    }

    pub fn disclose_workplace_round(&mut self, round_id: &str) {
        let outcome = Self::round_action_outcome(
            self.consultation_service()
                .and_then(|service| {
                    service
                        .disclose_round(round_id, ROUND_OWNER_ID, now_unix())
                        .map_err(|error| StorageFailure {
                            code: error.code().to_string(),
                        })
                })
                .map(|_| ())
                .map_err(|failure| failure.code),
            "disclosed",
        );
        self.record_round_notice(outcome);
    }

    pub fn cancel_workplace_round(&mut self, round_id: &str) {
        let outcome = Self::round_action_outcome(
            self.consultation_service()
                .and_then(|service| {
                    service
                        .cancel_round(
                            round_id,
                            ROUND_OWNER_ID,
                            Some("cancelled in Workplace"),
                            now_unix(),
                        )
                        .map_err(|error| StorageFailure {
                            code: error.code().to_string(),
                        })
                })
                .map(|_| ())
                .map_err(|failure| failure.code),
            "cancelled",
        );
        self.record_round_notice(outcome);
    }

    pub fn close_workplace_round(&mut self, round_id: &str, outcome_code: &str) {
        let Some(outcome) = RoundOutcome::parse(outcome_code) else {
            self.workplace.round_notice = Some("invalid_outcome".into());
            return;
        };
        let outcome = Self::round_action_outcome(
            self.consultation_service()
                .and_then(|service| {
                    service
                        .close_round(
                            round_id,
                            ROUND_OWNER_ID,
                            outcome,
                            Some("closed in Workplace"),
                            now_unix(),
                        )
                        .map_err(|error| StorageFailure {
                            code: error.code().to_string(),
                        })
                })
                .map(|_| ())
                .map_err(|failure| failure.code),
            "closed",
        );
        self.record_round_notice(outcome);
    }

    pub fn submit_workplace_round_opinion(&mut self, round_id: &str) {
        let stance = match self.workplace.round_opinion_stance.as_str() {
            "uncertain" => RoundStance::Uncertain,
            "insufficient_info" => RoundStance::InsufficientInfo,
            _ => RoundStance::Answer,
        };
        let position = self.workplace.round_opinion_position.trim();
        let request = RoundSubmitRequest {
            stance,
            position: if position.is_empty() {
                None
            } else {
                Some(position.to_string())
            },
            text: self.workplace.round_opinion_text.clone(),
            evidence_refs: Vec::new(),
            idempotency_key: next_round_ui_key("opinion"),
        };
        let outcome = Self::round_action_outcome(
            self.consultation_service()
                .and_then(|service| {
                    service
                        .submit_owner_round_response(round_id, ROUND_OWNER_ID, request, now_unix())
                        .map_err(|error| StorageFailure {
                            code: error.code().to_string(),
                        })
                })
                .map(|_| ())
                .map_err(|failure| failure.code),
            "opinion_saved",
        );
        if outcome == "opinion_saved" {
            self.workplace.round_opinion_text.clear();
            self.workplace.round_opinion_position.clear();
        }
        self.record_round_notice(outcome);
    }

    pub fn post_workplace_round_message(&mut self, round_id: &str) {
        let kind = match self.workplace.round_message_kind.as_str() {
            "clarify_reply" => RoundMessageKind::ClarifyReply,
            "challenge" => RoundMessageKind::Challenge,
            "evidence" => RoundMessageKind::Evidence,
            "agree" => RoundMessageKind::Agree,
            "disagree" => RoundMessageKind::Disagree,
            _ => RoundMessageKind::Clarify,
        };
        let request = RoundMessageRequest {
            kind,
            text: self.workplace.round_message_text.clone(),
            in_reply_to: None,
            evidence_refs: Vec::new(),
            position: None,
            stance: None,
            idempotency_key: next_round_ui_key("message"),
        };
        let outcome = Self::round_action_outcome(
            self.consultation_service()
                .and_then(|service| {
                    service
                        .post_owner_round_message(round_id, ROUND_OWNER_ID, request, now_unix())
                        .map_err(|error| StorageFailure {
                            code: error.code().to_string(),
                        })
                })
                .map(|_| ())
                .map_err(|failure| failure.code),
            "message_sent",
        );
        if outcome == "message_sent" {
            self.workplace.round_message_text.clear();
        }
        self.record_round_notice(outcome);
    }

    /// Create a consultation round from the Workplace draft form (owner as initiator).
    pub fn create_workplace_round(&mut self) {
        let mode = if self.workplace.round_create_independent {
            RoundMode::Independent
        } else {
            RoundMode::Open
        };
        let mut limits = rc_runtime::agent_consultation::RoundLimits::default();
        if let Ok(value) = self
            .workplace
            .round_create_max_discussion
            .trim()
            .parse::<u32>()
        {
            limits.max_discussion_messages = value;
        }
        if let Ok(value) = self
            .workplace
            .round_create_max_revisions
            .trim()
            .parse::<u32>()
        {
            limits.max_revisions_per_participant = value;
        }
        let deadline = self
            .workplace
            .round_create_deadline_seconds
            .trim()
            .parse::<i64>()
            .ok();
        let context_refs: Vec<String> = self
            .workplace
            .round_create_context_refs
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .collect();
        let request = rc_runtime::agent_consultation::CreateRoundRequest {
            initiator_agent_id: ROUND_OWNER_ID.to_string(),
            title: self.workplace.round_create_title.clone(),
            question: self.workplace.round_create_question.clone(),
            participant_session_ids: self.workplace.round_create_sessions.clone(),
            owner_participates: self.workplace.round_create_owner_participates,
            mode,
            context_refs,
            evidence_refs: Vec::new(),
            deadline_in_seconds: deadline,
            limits,
            language: None,
            idempotency_key: next_round_ui_key("create"),
        };
        let created = self.consultation_service().and_then(|service| {
            service
                .create_round(request, now_unix())
                .map_err(|error| StorageFailure {
                    code: error.code().to_string(),
                })
        });
        match created {
            Ok(receipt) => {
                let round_id = receipt["round_id"].as_str().unwrap_or_default().to_string();
                self.workplace.round_create_open = false;
                self.workplace.round_create_title.clear();
                self.workplace.round_create_question.clear();
                self.workplace.round_create_context_refs.clear();
                self.workplace.round_create_sessions.clear();
                self.workplace.round_notice = Some("created".into());
                if !round_id.is_empty() {
                    self.workplace.selection = WorkplaceSelection::Round(round_id);
                }
                self.refresh_workplace();
            }
            Err(failure) => {
                self.workplace.round_notice = Some(failure.code);
                self.refresh_workplace();
            }
        }
    }

    /// Bounded list of durable consultation series for the Workplace (Milestone 2E.8).
    pub fn workplace_series(&self) -> Result<Vec<SeriesSummaryView>, StorageFailure> {
        let service = self.consultation_service()?;
        service
            .list_owner_series(now_unix())
            .map_err(|error| StorageFailure {
                code: error.code().to_string(),
            })
    }

    pub fn workplace_series_detail(
        &self,
        series_id: &str,
    ) -> Result<Option<SeriesDetail>, StorageFailure> {
        let service = self.consultation_service()?;
        service
            .owner_series_detail(series_id, now_unix())
            .map_err(|error| StorageFailure {
                code: error.code().to_string(),
            })
    }

    pub fn select_workplace_series(&mut self, series_id: &str) {
        self.workplace.selection = WorkplaceSelection::Series(series_id.to_string());
        self.workplace.series_notice = None;
        self.workplace.series_create_open = false;
        self.refresh_workplace_selection();
    }

    fn record_series_notice(&mut self, outcome: String) {
        self.workplace.series_notice = Some(outcome);
        self.refresh_workplace();
    }

    pub fn create_workplace_series(&mut self) {
        let mode = if self.workplace.series_create_independent {
            RoundMode::Independent
        } else {
            RoundMode::Open
        };
        let mut limits = SeriesLimits::default();
        if let Ok(value) = self
            .workplace
            .series_create_max_rounds
            .trim()
            .parse::<u32>()
        {
            limits.max_rounds = value;
        }
        if let Ok(value) = self
            .workplace
            .series_create_max_findings
            .trim()
            .parse::<u32>()
        {
            limits.max_findings = value;
        }
        let deadline = self
            .workplace
            .series_create_deadline_seconds
            .trim()
            .parse::<i64>()
            .ok();
        let context_refs: Vec<String> = self
            .workplace
            .series_create_context_refs
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .collect();
        let request = CreateSeriesRequest {
            initiator_agent_id: ROUND_OWNER_ID.to_string(),
            title: self.workplace.series_create_title.clone(),
            question: self.workplace.series_create_question.clone(),
            participant_session_ids: self.workplace.series_create_sessions.clone(),
            owner_participates: self.workplace.series_create_owner_participates,
            mode,
            context_refs,
            evidence_refs: Vec::new(),
            deadline_in_seconds: deadline,
            round_limits: rc_runtime::agent_consultation::RoundLimits::default(),
            limits,
            language: None,
            idempotency_key: next_round_ui_key("series-create"),
        };
        let created = self.consultation_service().and_then(|service| {
            service
                .create_series(request, now_unix())
                .map_err(|error| StorageFailure {
                    code: error.code().to_string(),
                })
        });
        match created {
            Ok(receipt) => {
                let series_id = receipt["series_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                self.workplace.series_create_open = false;
                self.workplace.series_create_title.clear();
                self.workplace.series_create_question.clear();
                self.workplace.series_create_context_refs.clear();
                self.workplace.series_create_sessions.clear();
                self.workplace.series_notice = Some("created".into());
                if !series_id.is_empty() {
                    self.workplace.selection = WorkplaceSelection::Series(series_id);
                }
                self.refresh_workplace();
            }
            Err(failure) => {
                self.workplace.series_notice = Some(failure.code);
                self.refresh_workplace();
            }
        }
    }

    pub fn disclose_workplace_series_round(&mut self, series_id: &str, round_id: &str) {
        let outcome = Self::round_action_outcome(
            self.consultation_service()
                .and_then(|service| {
                    service
                        .disclose_series_round(series_id, round_id, ROUND_OWNER_ID, now_unix())
                        .map_err(|error| StorageFailure {
                            code: error.code().to_string(),
                        })
                })
                .map(|_| ())
                .map_err(|failure| failure.code),
            "disclosed",
        );
        self.record_series_notice(outcome);
    }

    pub fn start_next_workplace_series_round(&mut self, series_id: &str) {
        let focus = self.workplace.series_next_focus.trim();
        let request = StartNextRoundRequest {
            focus: if focus.is_empty() {
                None
            } else {
                Some(focus.to_string())
            },
            deadline_in_seconds: None,
            participant_session_ids: None,
            idempotency_key: next_round_ui_key("series-next"),
        };
        let outcome = Self::round_action_outcome(
            self.consultation_service()
                .and_then(|service| {
                    service
                        .start_next_round(series_id, ROUND_OWNER_ID, request, now_unix())
                        .map_err(|error| StorageFailure {
                            code: error.code().to_string(),
                        })
                })
                .map(|_| ())
                .map_err(|failure| failure.code),
            "round_started",
        );
        if outcome == "round_started" {
            self.workplace.series_next_focus.clear();
        }
        self.record_series_notice(outcome);
    }

    pub fn complete_workplace_series(&mut self, series_id: &str) {
        let outcome = Self::round_action_outcome(
            self.consultation_service()
                .and_then(|service| {
                    service
                        .complete_series(
                            series_id,
                            ROUND_OWNER_ID,
                            Some("completed in Workplace"),
                            now_unix(),
                        )
                        .map_err(|error| StorageFailure {
                            code: error.code().to_string(),
                        })
                })
                .map(|_| ())
                .map_err(|failure| failure.code),
            "completed",
        );
        self.record_series_notice(outcome);
    }

    pub fn cancel_workplace_series(&mut self, series_id: &str) {
        let outcome = Self::round_action_outcome(
            self.consultation_service()
                .and_then(|service| {
                    service
                        .cancel_series(
                            series_id,
                            ROUND_OWNER_ID,
                            Some("cancelled in Workplace"),
                            now_unix(),
                        )
                        .map_err(|error| StorageFailure {
                            code: error.code().to_string(),
                        })
                })
                .map(|_| ())
                .map_err(|failure| failure.code),
            "cancelled",
        );
        self.record_series_notice(outcome);
    }

    /// Accept an external work result after owner review. Never accepts a consultation answer.
    pub fn accept_workplace_work_result(&mut self, conversation_id: &str) {
        let outcome = self
            .consultation_service()
            .and_then(|service| {
                service
                    .accept_work_result(
                        conversation_id,
                        "owner",
                        Some("accepted in Workplace"),
                        now_unix(),
                    )
                    .map_err(|error| StorageFailure {
                        code: error.code().to_string(),
                    })
            })
            .map(|_| "accepted".to_string())
            .unwrap_or_else(|failure| failure.code);
        self.workplace.conversation_notice = Some(outcome);
        self.refresh_workplace();
    }

    /// Stop waiting on a conversation and cancel its durable tasks. This does not terminate an
    /// external agent process.
    pub fn cancel_workplace_conversation(&mut self, conversation_id: &str) {
        let outcome = self
            .consultation_service()
            .and_then(|service| {
                service
                    .cancel_conversation(
                        conversation_id,
                        "owner",
                        Some("cancelled in Workplace"),
                        now_unix(),
                    )
                    .map_err(|error| StorageFailure {
                        code: error.code().to_string(),
                    })
            })
            .map(|_| "cancelled".to_string())
            .unwrap_or_else(|failure| failure.code);
        self.workplace.conversation_notice = Some(outcome);
        self.refresh_workplace();
    }

    pub fn workplace_external_detail(
        &self,
        session_id: &str,
    ) -> Result<Option<ExternalSessionDetail>, StorageFailure> {
        let service = self.external_session_service()?;
        service
            .owner_detail(session_id, now_unix())
            .map_err(|error| StorageFailure {
                code: error.code().to_string(),
            })
    }

    pub fn select_workplace_external_session(&mut self, session_id: &str) {
        self.workplace.selection = WorkplaceSelection::ExternalSession(session_id.to_string());
        self.workplace.external_notice = None;
        self.refresh_workplace_selection();
    }

    /// Approve the exact scope requested by a pending external session (never widened).
    pub fn approve_workplace_external_session(&mut self, session_id: &str) {
        let outcome = self
            .external_session_service()
            .and_then(|service| {
                service
                    .approve_session(session_id, "owner", None, now_unix())
                    .map_err(|error| StorageFailure {
                        code: error.code().to_string(),
                    })
            })
            .map(|_| "approved".to_string())
            .unwrap_or_else(|failure| failure.code);
        self.workplace.external_notice = Some(outcome);
        self.refresh_workplace();
    }

    pub fn reject_workplace_external_session(&mut self, session_id: &str) {
        let outcome = self
            .external_session_service()
            .and_then(|service| {
                service
                    .reject_session(
                        session_id,
                        "owner",
                        Some("rejected in Workplace"),
                        now_unix(),
                    )
                    .map_err(|error| StorageFailure {
                        code: error.code().to_string(),
                    })
            })
            .map(|_| "rejected".to_string())
            .unwrap_or_else(|failure| failure.code);
        self.workplace.external_notice = Some(outcome);
        self.refresh_workplace();
    }

    pub fn revoke_workplace_external_session(&mut self, session_id: &str) {
        let outcome = self
            .external_session_service()
            .and_then(|service| {
                service
                    .revoke_session(
                        session_id,
                        "owner",
                        Some("revoked in Workplace"),
                        now_unix(),
                    )
                    .map_err(|error| StorageFailure {
                        code: error.code().to_string(),
                    })
            })
            .map(|_| "revoked".to_string())
            .unwrap_or_else(|failure| failure.code);
        self.workplace.external_notice = Some(outcome);
        self.refresh_workplace();
    }

    pub fn close_workplace_external_session(&mut self, session_id: &str) {
        let outcome = self
            .external_session_service()
            .and_then(|service| {
                service
                    .close_session_by_owner(
                        session_id,
                        "owner",
                        Some("closed in Workplace"),
                        now_unix(),
                    )
                    .map_err(|error| StorageFailure {
                        code: error.code().to_string(),
                    })
            })
            .map(|_| "closed".to_string())
            .unwrap_or_else(|failure| failure.code);
        self.workplace.external_notice = Some(outcome);
        self.refresh_workplace();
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
                self.workplace.external_sessions =
                    self.workplace_external_sessions().unwrap_or_default();
                self.workplace.conversations = self.workplace_conversations().unwrap_or_default();
                self.workplace.rounds = self.workplace_rounds().unwrap_or_default();
                self.workplace.series = self.workplace_series().unwrap_or_default();
                self.workplace.mailboxes = self.workplace_mailboxes().unwrap_or_default();
                self.workplace.last_refresh_at = Some(now);
                self.orders_refresh();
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
            self.workplace.detail_external = None;
            self.workplace.detail_conversation = None;
            self.workplace.detail_round = None;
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
        self.workplace.detail_external = None;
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
        self.workplace.detail_external = None;
        self.workplace.detail_conversation = None;
        self.workplace.detail_round = None;
        self.workplace.detail_series = None;
        self.workplace.detail_missing = false;
        match self.workplace.selection.clone() {
            WorkplaceSelection::None => {}
            WorkplaceSelection::Order(_) => self.orders_refresh(),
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
            WorkplaceSelection::ExternalSession(session_id) => {
                match self.workplace_external_detail(&session_id) {
                    Ok(Some(detail)) => self.workplace.detail_external = Some(detail),
                    Ok(None) => self.workplace.detail_missing = true,
                    Err(failure) => self.workplace.storage_failure = Some(failure),
                }
            }
            WorkplaceSelection::Conversation(conversation_id) => {
                match self.workplace_conversation_detail(&conversation_id) {
                    Ok(Some(detail)) => self.workplace.detail_conversation = Some(detail),
                    Ok(None) => self.workplace.detail_missing = true,
                    Err(failure) => self.workplace.storage_failure = Some(failure),
                }
            }
            WorkplaceSelection::Round(round_id) => match self.workplace_round_detail(&round_id) {
                Ok(Some(detail)) => self.workplace.detail_round = Some(detail),
                Ok(None) => self.workplace.detail_missing = true,
                Err(failure) => self.workplace.storage_failure = Some(failure),
            },
            WorkplaceSelection::Series(series_id) => {
                match self.workplace_series_detail(&series_id) {
                    Ok(Some(detail)) => self.workplace.detail_series = Some(detail),
                    Ok(None) => self.workplace.detail_missing = true,
                    Err(failure) => self.workplace.storage_failure = Some(failure),
                }
            }
            WorkplaceSelection::Mailbox(mailbox_id) => {
                self.refresh_mailbox_view(&mailbox_id);
            }
        }
    }
}

fn next_round_ui_key(action: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    format!(
        "workplace-round:{action}:{}:{}",
        now_unix(),
        SEQUENCE.fetch_add(1, Ordering::SeqCst)
    )
}

fn now_unix() -> i64 {
    chrono::Local::now().timestamp()
}
