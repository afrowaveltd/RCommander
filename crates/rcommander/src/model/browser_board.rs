//! Agent Task Board integration for the Agent Browser.
//!
//! Multiple independent browser sessions can live on the Task Board at once. Each session has a
//! stable identity (owner, project, task, agent, workload, grant) and is owned by its own
//! background worker thread: navigation, page loads and Chrome shutdown never block the UI
//! thread. A durable registry mirrors identity, progress and a fenced lease so a restart marks live
//! sessions interrupted (never silently replaying them) and stopped sessions are cleaned up.
//!
//! The owner can grant or revoke the bounded browser internet permission, pause/resume, take
//! over, return control and stop a session. An agent whose network access was revoked can ask for
//! restoration through the shared durable Agent Inbox; approving that request restores the exact
//! reviewed grant.

use super::{CommandOutcome, Model};
use rc_core::network::{OriginKey, OriginScheme};
use rc_core::policy::{Grant, Operation, Request as PolicyRequest};
use rc_core::workload::Journal;
use rc_network::egress::{CallerScope, EgressGrant, OriginScope, WebOperation, Zone};
use rc_runtime::agent_browser::{
    BrowserAction, BrowserSessionConfig, SessionState, TaskBoardActivity, ViewMode, now_ms,
};
use rc_runtime::agent_inbox::AgentInbox;
use rc_runtime::browser_chrome::{BrowserBackendKind, ChromeBackend, chrome_program};
use rc_runtime::browser_egress::{
    BrowserEgressConfig, BrowserNetworkDenial, network_restoration_request,
};
use rc_runtime::browser_sessions::{
    BrowserSessionIdentity, BrowserSessionPhase, BrowserSessionRecord, BrowserSessionRegistry,
    BrowserWorker, BrowserWorkerEvent, BrowserWorkerPhase, BrowserWorkerSnapshot,
};
use rc_runtime::browser_tool::BrowserToolService;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Lease duration for one desktop browser session; renewed while the worker is polled.
const BROWSER_LEASE_TTL_MS: u64 = 60_000;
/// How often the board renews the durable lease and writes progress, even while idle.
const BROWSER_SYNC_INTERVAL_MS: u64 = 10_000;

/// Reviewed scope remembered for one browser grant so an approved Inbox
/// restoration replaces exactly the permission the owner originally reviewed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserGrantSpec {
    pub id: String,
    pub origins: Vec<String>,
}

/// One managed browser session shown in the Task Board.
pub struct BrowserBoardEntry {
    pub session_id: String,
    pub workload_id: String,
    pub task_id: String,
    pub project_id: String,
    pub agent_id: String,
    pub grant_id: String,
    pub holder: String,
    pub lease_epoch: u64,
    pub allowed_origins: Vec<String>,
    pub worker: BrowserWorker,
    pub last_denial: Option<BrowserNetworkDenial>,
    pub request_id: Option<String>,
    pub stopping: bool,
    last_synced_seq: u64,
    last_synced_phase: Option<BrowserSessionPhase>,
    last_synced_ms: u64,
    last_clock_ms: u64,
}

/// Lightweight row for selecting between concurrent sessions on the board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserBoardSessionSummary {
    pub session_id: String,
    pub agent_id: String,
    pub task_id: String,
    pub state: Option<SessionState>,
    pub selected: bool,
}

struct SchedulerBrowser {
    profile: std::path::PathBuf,
    broker: Arc<rc_network::egress::EgressBroker>,
    proxy: rc_core::network::ProxySettings,
    service: Arc<BrowserToolService>,
}

/// Desktop Task Board browser state and form drafts.
pub struct BrowserBoardState {
    scheduler: Option<SchedulerBrowser>,
    pub sessions: BTreeMap<String, BrowserBoardEntry>,
    pub active_session: Option<String>,
    pub grants: BTreeMap<String, BrowserGrantSpec>,
    pub registry: Option<BrowserSessionRegistry>,
    pub recovered: BTreeMap<String, BrowserSessionRecord>,
    pub draft_grant_id: String,
    pub draft_origins: String,
    pub draft_workload: String,
    pub draft_task: String,
    pub draft_project: String,
    pub draft_agent: String,
    pub draft_url: String,
    /// Open Chrome visibly (a separate window the owner can watch and take over).
    pub draft_visible: bool,
}

impl Default for BrowserBoardState {
    fn default() -> Self {
        Self {
            scheduler: None,
            sessions: BTreeMap::new(),
            active_session: None,
            grants: BTreeMap::new(),
            registry: None,
            recovered: BTreeMap::new(),
            draft_grant_id: "browser-internet".into(),
            draft_origins: String::new(),
            draft_workload: "browser-workload".into(),
            draft_task: "browser-task".into(),
            draft_project: "project".into(),
            draft_agent: "agent-browser".into(),
            draft_url: "https://example.com/".into(),
            draft_visible: false,
        }
    }
}

/// Read-only Task Board snapshot for drawing one frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserBoardView {
    pub activity: Option<TaskBoardActivity>,
    pub denial: Option<BrowserNetworkDenial>,
    pub active_grant_id: Option<String>,
    pub active_grant_revoked: bool,
    pub pending_request: Option<(String, String)>,
    pub chrome_available: bool,
    pub title: Option<String>,
    pub text_excerpt: Option<String>,
    pub session_id: Option<String>,
    pub sessions: Vec<BrowserBoardSessionSummary>,
    pub interrupted: usize,
    pub starting: bool,
}

fn derive_session_id(workload_id: &str, task_id: &str, agent_id: &str) -> String {
    format!("{workload_id}/{task_id}/{agent_id}")
}

fn holder_for(session_id: &str) -> String {
    format!("rcommander-{}-{session_id}", std::process::id())
}

/// Extract the browser grant id from an Inbox request's reviewed permission
/// scope written by [`network_restoration_request`].
pub(crate) fn browser_restoration_grant_id(scope: &[String]) -> Option<String> {
    scope
        .iter()
        .find_map(|item| item.strip_prefix("network.fetch "))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn build_browser_grant(spec: &BrowserGrantSpec) -> Result<EgressGrant, &'static str> {
    if spec.id.trim().is_empty() {
        return Err("agent.browser.error.invalid_grant");
    }
    let mut scopes = Vec::new();
    let mut zones = BTreeSet::new();
    for raw in &spec.origins {
        let text = raw.trim();
        if text.is_empty() {
            continue;
        }
        let key = OriginKey::parse(text).ok_or("agent.browser.error.invalid_origin")?;
        let scope =
            OriginScope::from_url(text).map_err(|_| "agent.browser.error.invalid_origin")?;
        if key.is_loopback() {
            zones.insert(Zone::Loopback);
        } else {
            if key.scheme != OriginScheme::Https {
                return Err("agent.browser.error.https_required");
            }
            zones.insert(Zone::Public);
        }
        scopes.push(scope);
    }
    if scopes.is_empty() {
        return Err("agent.browser.error.no_origin");
    }
    let zone_list: Vec<Zone> = zones.into_iter().collect();
    let mut grant = EgressGrant::new(
        spec.id.clone(),
        "owner-approved Agent Browser reading",
        &[WebOperation::Fetch],
    )
    .zones(&zone_list)
    .requests(4096)
    .total_bytes(256 * 1024 * 1024);
    for scope in scopes {
        grant = grant.origin(scope);
    }
    grant
        .validate()
        .map_err(|_| "agent.browser.error.invalid_grant")?;
    Ok(grant)
}

fn denial_is_relevant_snapshot(
    snapshot: &BrowserWorkerSnapshot,
    allowed_origins: &[String],
    denial: &BrowserNetworkDenial,
) -> bool {
    let Some(origin) = OriginKey::parse(&denial.destination) else {
        return false;
    };
    if let Some(observation) = &snapshot.observation
        && OriginKey::parse(&observation.url).as_ref() == Some(&origin)
    {
        return true;
    }
    allowed_origins
        .iter()
        .filter_map(|allowed| OriginKey::parse(allowed))
        .any(|allowed| allowed == origin)
}

fn phase_of(snapshot: &BrowserWorkerSnapshot) -> BrowserSessionPhase {
    if snapshot.is_stopped() {
        return BrowserSessionPhase::Stopped;
    }
    match snapshot.state() {
        Some(SessionState::Paused) => BrowserSessionPhase::Paused,
        Some(SessionState::Takeover) => BrowserSessionPhase::Takeover,
        Some(SessionState::Closed) => BrowserSessionPhase::Stopped,
        _ => BrowserSessionPhase::Active,
    }
}

impl BrowserBoardEntry {
    fn lease_args(&self) -> (&str, u64) {
        (&self.holder, self.lease_epoch)
    }
}

struct BrowserSyncUpdate {
    session_id: String,
    holder: String,
    epoch: u64,
    phase: BrowserSessionPhase,
    revision: u64,
    page_count: u32,
    current_url: String,
    last_action: Option<String>,
}

impl Model {
    /// Scheduler instances last one round. The workers and pending events must outlive them.
    pub(super) fn scheduler_browser(&mut self) -> Result<Arc<BrowserToolService>, String> {
        let profile = self.config_dir();
        let broker = self.egress_broker();
        let proxy = self.settings.proxy.clone();
        if let Some(current) = &self.browser_board.scheduler
            && current.profile == profile
            && Arc::ptr_eq(&current.broker, &broker)
            && current.proxy == proxy
        {
            return Ok(current.service.clone());
        }
        if let Some(old) = self.browser_board.scheduler.take() {
            old.service.shutdown(std::time::Duration::ZERO);
        }
        let network = broker.clone();
        let route = BrowserEgressConfig {
            proxy: proxy.clone(),
            ..BrowserEgressConfig::default()
        };
        // Inbox approval narrows task scope. Never create or restore a broker grant here.
        let service = Arc::new(BrowserToolService::new(
            profile.join("scheduler_browser_sessions.json"),
            "rcommander-desktop",
            Arc::new(move |session| {
                let caller = network.admit(
                    CallerScope::new(format!("agent:{}", session.agent))
                        .with_task(&session.task)
                        .with_role("browser")
                        .allowing(&[WebOperation::Fetch]),
                );
                let chrome = ChromeBackend::new().map_err(|error| error.to_string())?;
                let backend = chrome.with_egress(network.clone(), caller, route.clone());
                Ok(BrowserBackendKind::Chrome(Box::new(backend)))
            }),
        )?);
        self.browser_board.scheduler = Some(SchedulerBrowser {
            profile,
            broker,
            proxy,
            service: service.clone(),
        });
        Ok(service)
    }

    /// Shared scheduler browser service for the current profile, when one has been created.
    pub(super) fn scheduler_browser_service(&self) -> Option<Arc<BrowserToolService>> {
        self.browser_board
            .scheduler
            .as_ref()
            .map(|current| current.service.clone())
    }

    /// Test seam: install a fixture/Chrome-backed scheduler browser service without going
    /// through the production factory.
    #[cfg(test)]
    pub(super) fn install_scheduler_browser_for_test(&mut self, service: Arc<BrowserToolService>) {
        self.browser_board.scheduler = Some(SchedulerBrowser {
            profile: self.config_dir(),
            broker: self.egress_broker(),
            proxy: self.settings.proxy.clone(),
            service,
        });
    }

    fn browser_registry_path(&self) -> std::path::PathBuf {
        self.config_dir().join("browser_sessions.json")
    }

    /// Open the durable session registry once, recovering anything a previous process left live.
    fn ensure_browser_registry(&mut self) -> Result<(), String> {
        if self.browser_board.registry.is_none() {
            let path = self.browser_registry_path();
            let mut registry =
                BrowserSessionRegistry::open(path).map_err(|error| error.to_string())?;
            let recovered = registry.recover_after_restart(now_ms());
            for record in recovered {
                self.browser_board
                    .recovered
                    .insert(record.identity.session_id.clone(), record);
            }
            self.browser_board.registry = Some(registry);
        }
        Ok(())
    }

    /// Snapshot for the Task Board browser section and its activity indicator. Polls worker
    /// events first, so the view always reflects the latest background outcome.
    pub fn browser_board_view(&mut self, now: u64) -> BrowserBoardView {
        let _ = self.ensure_browser_registry();
        self.poll_browser_workers();
        let chrome_available = chrome_program().is_some();
        let active_id = self
            .browser_board
            .active_session
            .clone()
            .filter(|id| self.browser_board.sessions.contains_key(id))
            .or_else(|| self.browser_board.sessions.keys().next().cloned());
        let broker = self.egress_broker();
        let mut sessions = Vec::new();
        let mut active_grant_id = None;
        let mut active_grant_revoked = false;
        let mut activity = None;
        let mut denial = None;
        let mut pending_request = None;
        let mut title = None;
        let mut text_excerpt = None;
        let mut starting = false;
        let mut observed_snapshot = None;
        for (id, entry) in self.browser_board.sessions.iter_mut() {
            let snapshot = entry.worker.snapshot();
            sessions.push(BrowserBoardSessionSummary {
                session_id: id.clone(),
                agent_id: entry.agent_id.clone(),
                task_id: entry.task_id.clone(),
                state: snapshot.state(),
                selected: active_id.as_deref() == Some(id.as_str()),
            });
            if active_id.as_deref() != Some(id.as_str()) {
                continue;
            }
            if (snapshot.phase == BrowserWorkerPhase::Starting)
                || (snapshot.phase == BrowserWorkerPhase::Running
                    && now.saturating_sub(entry.last_clock_ms) >= 250)
            {
                let _ = entry.worker.refresh_clock(now);
                entry.last_clock_ms = now;
                starting = snapshot.phase == BrowserWorkerPhase::Starting;
            }
            let snapshot = if starting {
                entry.worker.snapshot()
            } else {
                snapshot
            };
            let activity_snapshot = snapshot.activity.clone();
            if let Some(activity_value) = &activity_snapshot {
                // The worker snapshot clock may be slightly ahead of the wall clock passed by
                // a test; keep the reported elapsed time deterministic.
                let _ = activity_value;
            }
            let denial_value = entry
                .last_denial
                .clone()
                .or_else(|| snapshot.backend_denial.clone())
                .filter(|denial| {
                    denial_is_relevant_snapshot(&snapshot, &entry.allowed_origins, denial)
                });
            let excerpt: String = snapshot
                .observation
                .as_ref()
                .map(|observation| observation.text.chars().take(240).collect())
                .unwrap_or_default();
            let title_value = snapshot
                .observation
                .as_ref()
                .map(|observation| observation.title.clone())
                .filter(|value| !value.is_empty());
            let excerpt_value = (!excerpt.trim().is_empty()).then_some(excerpt);
            active_grant_id = Some(entry.grant_id.clone());
            pending_request = entry
                .request_id
                .as_ref()
                .map(|request| (entry.workload_id.clone(), request.clone()));
            observed_snapshot = Some(snapshot);
            activity = activity_snapshot;
            denial = denial_value;
            title = title_value;
            text_excerpt = excerpt_value;
        }
        if let Some(grant_id) = &active_grant_id {
            active_grant_revoked = broker
                .grants()
                .iter()
                .any(|grant| &grant.id == grant_id && grant.revoked);
        }
        let _ = observed_snapshot;
        BrowserBoardView {
            activity,
            denial,
            active_grant_id,
            active_grant_revoked,
            pending_request,
            chrome_available,
            title,
            text_excerpt,
            session_id: active_id,
            sessions,
            interrupted: self.browser_board.recovered.len(),
            starting,
        }
    }

    /// Drain background browser worker events and mirror progress to the durable registry.
    pub fn poll_browser_workers(&mut self) {
        let now = now_ms();
        let ids: Vec<String> = self.browser_board.sessions.keys().cloned().collect();
        let mut finished = Vec::new();
        let mut updates: Vec<BrowserSyncUpdate> = Vec::new();
        let mut reports = Vec::new();
        for id in ids {
            let Some(entry) = self.browser_board.sessions.get_mut(&id) else {
                continue;
            };
            for event in entry.worker.try_events() {
                match event {
                    BrowserWorkerEvent::Outcome { outcome, .. } => {
                        use rc_runtime::agent_browser::StepOutcome;
                        match *outcome {
                            StepOutcome::NetworkDenied { denial, .. } => {
                                reports.push(("agent.browser.denied", denial.explanation()));
                                entry.last_denial = Some(denial);
                            }
                            StepOutcome::Executed(observation) => {
                                if let Some(denial) = observation.network_denial {
                                    entry.last_denial = Some(denial);
                                }
                            }
                            StepOutcome::Blocked { observation, .. }
                            | StepOutcome::Stale { observation, .. } => {
                                if let Some(denial) = observation.network_denial {
                                    entry.last_denial = Some(denial);
                                }
                            }
                            StepOutcome::Failed { error, .. } => {
                                reports.push(("agent.browser.worker_failed", error));
                            }
                            _ => {}
                        }
                    }
                    BrowserWorkerEvent::OwnerReturned { ok, error, .. } => {
                        if !ok && let Some(error) = error {
                            reports.push(("agent.browser.worker_failed", error));
                        }
                    }
                    BrowserWorkerEvent::Stopped { .. } => {
                        entry.stopping = true;
                    }
                    BrowserWorkerEvent::StartFailed { error, .. } => {
                        reports.push(("agent.browser.worker_failed", error));
                        entry.stopping = true;
                    }
                    BrowserWorkerEvent::Visual { .. } | BrowserWorkerEvent::VisualFailed { .. } => {
                    }
                }
            }
            let snapshot = entry.worker.snapshot();
            let phase = phase_of(&snapshot);
            let stopped = snapshot.is_stopped();
            if stopped {
                finished.push((id.clone(), snapshot.phase.clone()));
                continue;
            }
            let changed = snapshot.outcome_seq != entry.last_synced_seq
                || entry.last_synced_phase != Some(phase)
                || now.saturating_sub(entry.last_synced_ms) >= BROWSER_SYNC_INTERVAL_MS;
            if changed {
                let current_url = snapshot
                    .observation
                    .as_ref()
                    .map(|observation| observation.url.clone())
                    .unwrap_or_default();
                let page_count = snapshot
                    .activity
                    .as_ref()
                    .map(|activity| activity.page_count)
                    .unwrap_or(0);
                let last_action = snapshot
                    .activity
                    .as_ref()
                    .and_then(|activity| activity.last_action.clone());
                updates.push(BrowserSyncUpdate {
                    session_id: id.clone(),
                    holder: entry.holder.clone(),
                    epoch: entry.lease_epoch,
                    phase,
                    revision: snapshot
                        .observation
                        .as_ref()
                        .map(|observation| observation.revision)
                        .unwrap_or(0),
                    page_count,
                    current_url,
                    last_action,
                });
                entry.last_synced_seq = snapshot.outcome_seq;
                entry.last_synced_phase = Some(phase);
                entry.last_synced_ms = now;
            }
        }
        for (key, detail) in reports {
            let text = self.tf(key, &[("reason", &detail)]);
            self.report(text);
        }
        if !updates.is_empty() || !finished.is_empty() {
            if self.ensure_browser_registry().is_ok()
                && let Some(registry) = self.browser_board.registry.as_mut()
            {
                for update in updates {
                    let _ = registry.renew_lease(
                        &update.session_id,
                        &update.holder,
                        update.epoch,
                        now,
                        BROWSER_LEASE_TTL_MS,
                    );
                    let _ = registry.update_progress(
                        &update.session_id,
                        &update.holder,
                        update.epoch,
                        now,
                        update.phase,
                        update.revision,
                        update.page_count,
                        &update.current_url,
                        update.last_action.as_deref(),
                    );
                }
                for (id, _) in &finished {
                    let _ = registry.mark_stopped(id, now);
                    let _ = registry.acknowledge_cleanup(id);
                }
            }
            for (id, _) in &finished {
                self.browser_board.sessions.remove(id);
                if self.browser_board.active_session.as_deref() == Some(id.as_str()) {
                    self.browser_board.active_session =
                        self.browser_board.sessions.keys().next().cloned();
                }
            }
        }
    }

    /// Number of sessions currently managed on the board (used by tests and the Task Board).
    pub fn active_browser_sessions(&self) -> usize {
        self.browser_board.sessions.len()
    }

    /// Select which session the Task Board controls act on.
    pub fn agent_browser_select_session(&mut self, session_id: &str) -> CommandOutcome {
        if self.browser_board.sessions.contains_key(session_id) {
            self.browser_board.active_session = Some(session_id.to_string());
            CommandOutcome::Ok
        } else {
            CommandOutcome::Failed(self.t("agent.browser.error.no_session"))
        }
    }

    /// Register or update the owner's bounded browser reading permission.
    pub fn agent_browser_grant(&mut self, grant_id: &str, origins: &[String]) -> CommandOutcome {
        if !rc_runtime::broker::profile_offers(self.policy.profile, Operation::Network) {
            return CommandOutcome::Failed(self.t("agent.browser.error.profile"));
        }
        let spec = BrowserGrantSpec {
            id: grant_id.trim().to_string(),
            origins: origins
                .iter()
                .map(|origin| origin.trim().to_string())
                .filter(|origin| !origin.is_empty())
                .collect(),
        };
        let grant = match build_browser_grant(&spec) {
            Ok(grant) => grant,
            Err(key) => return CommandOutcome::Failed(self.t(key)),
        };
        let broker = self.egress_broker();
        if let Err(error) = broker.replace_grant(grant) {
            return CommandOutcome::Failed(error.to_string());
        }
        let policy_request = PolicyRequest {
            operation: Operation::Network,
            resource: Some(std::path::PathBuf::from(WebOperation::Fetch.name())),
            destination: None,
            origin: "agent:browser".into(),
        };
        if !self
            .policy
            .check(&policy_request, chrono::Local::now().timestamp())
            .is_allowed()
        {
            self.policy.grant(
                Grant::new(
                    format!("browser-policy-{grant_id}"),
                    "owner approved Agent Browser internet reading",
                    &[Operation::Network],
                )
                .any_root(),
            );
            broker.update_policy(&self.policy);
        }
        self.browser_board.grants.insert(spec.id.clone(), spec);
        let id = grant_id.trim().to_string();
        let message = self.tf("agent.browser.granted", &[("grant", &id)]);
        self.report(message);
        CommandOutcome::Ok
    }

    /// Revoke the browser grant immediately; active connections are stopped by
    /// the enforcing gateway and following exchanges are refused.
    pub fn agent_browser_revoke(&mut self, grant_id: &str) -> CommandOutcome {
        if self.egress_broker().revoke(grant_id) {
            let message = self.tf("agent.browser.revoked", &[("grant", grant_id)]);
            self.report(message);
            CommandOutcome::Ok
        } else {
            CommandOutcome::Failed(self.t("agent.browser.error.no_grant"))
        }
    }

    /// Restore or update a reviewed browser grant after owner approval.
    pub fn agent_browser_restore_grant(&mut self, grant_id: &str) -> CommandOutcome {
        match self.restore_browser_grant_internal(grant_id) {
            Ok(()) => {
                let message = self.tf("agent.browser.restored", &[("grant", grant_id)]);
                self.report(message);
                CommandOutcome::Ok
            }
            Err(key) => CommandOutcome::Failed(self.t(key)),
        }
    }

    pub(crate) fn restore_browser_grant_internal(
        &mut self,
        grant_id: &str,
    ) -> Result<(), &'static str> {
        let spec = self
            .browser_board
            .grants
            .get(grant_id)
            .cloned()
            .ok_or("agent.browser.error.no_grant")?;
        let grant = build_browser_grant(&spec)?;
        self.egress_broker()
            .replace_grant(grant)
            .map_err(|_| "agent.browser.error.invalid_grant")?;
        for entry in self.browser_board.sessions.values_mut() {
            if entry.grant_id == grant_id {
                let _ = entry.worker.clear_denial();
                entry.last_denial = None;
            }
        }
        Ok(())
    }

    fn browser_session_config(
        &self,
        project_id: &str,
        task_id: &str,
        agent_id: &str,
        allowed_origins: Vec<String>,
        max_pages: u32,
        max_steps: u32,
    ) -> BrowserSessionConfig {
        BrowserSessionConfig {
            owner: super::github_connections::profile_owner(),
            project: project_id.to_string(),
            task: task_id.to_string(),
            agent: agent_id.to_string(),
            mode: ViewMode::Hidden,
            max_pages,
            max_steps,
            max_queue: 8,
            allowed_origins,
            allow_loopback_fixtures: false,
        }
    }

    fn browser_allowed_origins(&self, grant_id: &str) -> Result<Vec<String>, &'static str> {
        let spec = self
            .browser_board
            .grants
            .get(grant_id)
            .ok_or("agent.browser.error.no_grant")?;
        let origins: Vec<String> = spec
            .origins
            .iter()
            .filter(|origin| OriginKey::parse(origin).is_some())
            .cloned()
            .collect();
        if origins.is_empty() {
            return Err("agent.browser.error.no_origin");
        }
        Ok(origins)
    }

    fn browser_grant_is_active(&self, grant_id: &str) -> bool {
        self.egress_broker()
            .grants()
            .iter()
            .any(|grant| grant.id == grant_id && !grant.revoked)
    }

    /// Open one isolated browser session and return immediately; Chrome starts on the session's
    /// own worker thread.
    #[allow(clippy::too_many_arguments)]
    pub fn agent_browser_open(
        &mut self,
        workload_id: &str,
        task_id: &str,
        project_id: &str,
        agent_id: &str,
        grant_id: &str,
    ) -> CommandOutcome {
        let session_id = derive_session_id(workload_id.trim(), task_id.trim(), agent_id.trim());
        self.agent_browser_open_with(
            session_id,
            workload_id,
            task_id,
            project_id,
            agent_id,
            grant_id,
        )
    }

    /// Open a session under an explicit stable id (scheduler and tests use this).
    #[allow(clippy::too_many_arguments)]
    pub fn agent_browser_open_with(
        &mut self,
        session_id: String,
        workload_id: &str,
        task_id: &str,
        project_id: &str,
        agent_id: &str,
        grant_id: &str,
    ) -> CommandOutcome {
        if self.browser_board.sessions.contains_key(&session_id)
            || self.browser_board.recovered.contains_key(&session_id)
        {
            return CommandOutcome::Failed(self.t("agent.browser.error.active"));
        }
        if workload_id.trim().is_empty()
            || task_id.trim().is_empty()
            || project_id.trim().is_empty()
            || agent_id.trim().is_empty()
        {
            return CommandOutcome::Failed(self.t("agent.browser.error.binding"));
        }
        if chrome_program().is_none() {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_chrome"));
        }
        if !self.browser_grant_is_active(grant_id) {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_grant"));
        }
        let origins = match self.browser_allowed_origins(grant_id) {
            Ok(origins) => origins,
            Err(key) => return CommandOutcome::Failed(self.t(key)),
        };
        let caller = self.egress_broker().admit(
            CallerScope::new(format!("agent:{agent_id}"))
                .with_task(task_id)
                .with_role("browser")
                .allowing(&[WebOperation::Fetch]),
        );
        let config = BrowserEgressConfig {
            proxy: self.settings.proxy.clone(),
            environment: None,
            ..BrowserEgressConfig::default()
        };
        let visible = self.browser_board.draft_visible;
        let backend = match ChromeBackend::new() {
            Ok(backend) => match backend.with_mode(!visible, None) {
                Ok(backend) => backend.with_egress(self.egress_broker(), caller, config),
                Err(error) => return CommandOutcome::Failed(error.to_string()),
            },
            Err(error) => return CommandOutcome::Failed(error.to_string()),
        };
        let mut session_config =
            self.browser_session_config(project_id, task_id, agent_id, origins.clone(), 16, 64);
        if visible {
            session_config.mode = ViewMode::Visible;
        }
        self.finish_browser_open(
            session_id,
            workload_id,
            task_id,
            project_id,
            agent_id,
            grant_id,
            origins,
            BrowserBackendKind::Chrome(Box::new(backend)),
            session_config,
        )
    }

    /// Deterministic fixture-backed session for Task Board model tests (no Chrome or network).
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub fn agent_browser_open_fixture(
        &mut self,
        workload_id: &str,
        task_id: &str,
        project_id: &str,
        agent_id: &str,
        grant_id: &str,
    ) -> CommandOutcome {
        let session_id = derive_session_id(workload_id.trim(), task_id.trim(), agent_id.trim());
        self.agent_browser_open_fixture_with(
            session_id,
            workload_id,
            task_id,
            project_id,
            agent_id,
            grant_id,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub fn agent_browser_open_fixture_with(
        &mut self,
        session_id: String,
        workload_id: &str,
        task_id: &str,
        project_id: &str,
        agent_id: &str,
        grant_id: &str,
    ) -> CommandOutcome {
        if self.browser_board.sessions.contains_key(&session_id)
            || self.browser_board.recovered.contains_key(&session_id)
        {
            return CommandOutcome::Failed(self.t("agent.browser.error.active"));
        }
        if workload_id.trim().is_empty()
            || task_id.trim().is_empty()
            || project_id.trim().is_empty()
            || agent_id.trim().is_empty()
        {
            return CommandOutcome::Failed(self.t("agent.browser.error.binding"));
        }
        let origins = match self.browser_allowed_origins(grant_id) {
            Ok(origins) => origins,
            Err(key) => return CommandOutcome::Failed(self.t(key)),
        };
        let config =
            self.browser_session_config(project_id, task_id, agent_id, origins.clone(), 16, 64);
        self.finish_browser_open(
            session_id,
            workload_id,
            task_id,
            project_id,
            agent_id,
            grant_id,
            origins,
            BrowserBackendKind::Fixture(rc_runtime::agent_browser::OfflineFixtureBackend::new()),
            config,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_browser_open(
        &mut self,
        session_id: String,
        workload_id: &str,
        task_id: &str,
        project_id: &str,
        agent_id: &str,
        grant_id: &str,
        origins: Vec<String>,
        backend: BrowserBackendKind,
        mut config: BrowserSessionConfig,
    ) -> CommandOutcome {
        if let Err(error) = self.ensure_browser_registry() {
            return CommandOutcome::Failed(error);
        }
        let owner = super::github_connections::profile_owner();
        let holder = holder_for(&session_id);
        let identity = BrowserSessionIdentity::new(
            session_id.clone(),
            workload_id.trim(),
            task_id.trim(),
            project_id.trim(),
            agent_id.trim(),
            grant_id.trim(),
        );
        // Sessions created from the board use the explicit draft/test binding directly.
        config.owner = owner;
        config.allowed_origins = origins.clone();
        let now = now_ms();
        let lease_epoch = match self
            .browser_board
            .registry
            .as_mut()
            .expect("registry opened above")
            .create(identity, config.clone(), now, &holder, BROWSER_LEASE_TTL_MS)
        {
            Ok(record) => record.lease.epoch,
            Err(error) => return CommandOutcome::Failed(error.to_string()),
        };
        let worker = BrowserWorker::spawn(session_id.clone(), backend, config, now);
        self.browser_board.sessions.insert(
            session_id.clone(),
            BrowserBoardEntry {
                session_id: session_id.clone(),
                workload_id: workload_id.trim().to_string(),
                task_id: task_id.trim().to_string(),
                project_id: project_id.trim().to_string(),
                agent_id: agent_id.trim().to_string(),
                grant_id: grant_id.trim().to_string(),
                holder,
                lease_epoch,
                allowed_origins: origins,
                worker,
                last_denial: None,
                request_id: None,
                stopping: false,
                last_synced_seq: 0,
                last_synced_phase: None,
                last_synced_ms: 0,
                last_clock_ms: 0,
            },
        );
        self.browser_board.active_session = Some(session_id);
        let message = self.tf("agent.browser.started", &[("task", task_id)]);
        self.report(message);
        CommandOutcome::Ok
    }

    fn active_browser_session_id(&self) -> Option<String> {
        self.browser_board
            .active_session
            .clone()
            .filter(|id| self.browser_board.sessions.contains_key(id))
            .or_else(|| self.browser_board.sessions.keys().next().cloned())
    }

    fn verify_browser_lease(&mut self, session_id: &str) -> Result<(), CommandOutcome> {
        if let Err(error) = self.ensure_browser_registry() {
            return Err(CommandOutcome::Failed(error));
        }
        let now = now_ms();
        let Some(entry) = self.browser_board.sessions.get(session_id) else {
            return Err(CommandOutcome::Failed(
                self.t("agent.browser.error.no_session"),
            ));
        };
        let (holder, epoch) = entry.lease_args();
        let result = self
            .browser_board
            .registry
            .as_ref()
            .expect("registry")
            .verify_lease(session_id, holder, epoch, now)
            .map(|_| ())
            .map_err(|error| error.to_string());
        if let Err(error) = result {
            // Try to renew an expired lease of the same holder; a foreign takeover still fails.
            let renewed = self
                .browser_board
                .registry
                .as_mut()
                .expect("registry")
                .renew_lease(session_id, holder, epoch, now, BROWSER_LEASE_TTL_MS)
                .is_ok();
            if !renewed {
                return Err(CommandOutcome::Failed(
                    self.tf("agent.browser.worker_failed", &[("reason", &error)]),
                ));
            }
        }
        Ok(())
    }

    /// Queue a typed navigation action for one session; returns before the page loads.
    pub fn agent_browser_queue_navigate_in(
        &mut self,
        session_id: &str,
        url: &str,
    ) -> CommandOutcome {
        self.agent_browser_queue_action_in(
            session_id,
            BrowserAction::Navigate {
                url: url.trim().to_string(),
            },
        )
    }

    pub fn agent_browser_queue_action_in(
        &mut self,
        session_id: &str,
        action: BrowserAction,
    ) -> CommandOutcome {
        if matches!(&action, BrowserAction::Navigate { url } if url.trim().is_empty()) {
            return CommandOutcome::Failed(self.t("agent.browser.error.invalid_url"));
        }
        if let Err(outcome) = self.verify_browser_lease(session_id) {
            return outcome;
        }
        let Some(entry) = self.browser_board.sessions.get(session_id) else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        if entry.stopping {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        }
        if entry.worker.snapshot().state() == Some(SessionState::Takeover) {
            return CommandOutcome::Failed(self.t("agent.browser.error.takeover"));
        }
        match entry.worker.queue_action(action, now_ms()) {
            Ok(()) => CommandOutcome::Ok,
            Err(error) => CommandOutcome::Failed(error),
        }
    }

    /// Queue a typed navigation action for the active session. Never blocks the caller.
    pub fn agent_browser_queue_navigate(&mut self, url: &str) -> CommandOutcome {
        if url.trim().is_empty() {
            return CommandOutcome::Failed(self.t("agent.browser.error.invalid_url"));
        }
        let Some(id) = self.active_browser_session_id() else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        self.agent_browser_queue_action_in(
            &id,
            BrowserAction::Navigate {
                url: url.to_string(),
            },
        )
    }

    /// Queue a navigation for the active session (the UI action); page loads happen on the
    /// session worker thread, never on the UI thread.
    pub fn agent_browser_navigate(&mut self, url: &str, _now_ms: u64) -> CommandOutcome {
        self.agent_browser_queue_navigate(url)
    }

    pub fn agent_browser_pause(&mut self) -> CommandOutcome {
        let Some(id) = self.active_browser_session_id() else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        if let Err(outcome) = self.verify_browser_lease(&id) {
            return outcome;
        }
        let result = self
            .browser_board
            .sessions
            .get(&id)
            .map(|entry| entry.worker.pause());
        match result {
            Some(Ok(())) => CommandOutcome::Ok,
            Some(Err(error)) => CommandOutcome::Failed(error),
            None => CommandOutcome::Failed(self.t("agent.browser.error.no_session")),
        }
    }

    pub fn agent_browser_resume(&mut self) -> CommandOutcome {
        let Some(id) = self.active_browser_session_id() else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        if let Err(outcome) = self.verify_browser_lease(&id) {
            return outcome;
        }
        match self
            .browser_board
            .sessions
            .get(&id)
            .map(|entry| entry.worker.resume())
        {
            Some(Ok(())) => CommandOutcome::Ok,
            Some(Err(error)) => CommandOutcome::Failed(error),
            None => CommandOutcome::Failed(self.t("agent.browser.error.no_session")),
        }
    }

    /// Owner takeover fences every queued action and suspends the page.
    pub fn agent_browser_takeover(&mut self, now_ms: u64) -> CommandOutcome {
        let Some(id) = self.active_browser_session_id() else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        if let Err(outcome) = self.verify_browser_lease(&id) {
            return outcome;
        }
        match self
            .browser_board
            .sessions
            .get(&id)
            .map(|entry| entry.worker.takeover(now_ms))
        {
            Some(Ok(())) => {
                let message = self.tf("agent.browser.takeover_done", &[("count", "0")]);
                self.report(message);
                CommandOutcome::Ok
            }
            Some(Err(error)) => CommandOutcome::Failed(error),
            None => CommandOutcome::Failed(self.t("agent.browser.error.no_session")),
        }
    }

    /// Return control to the agent after the worker reobserves the page.
    pub fn agent_browser_return(&mut self, now_ms: u64) -> CommandOutcome {
        let Some(id) = self.active_browser_session_id() else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        if let Err(outcome) = self.verify_browser_lease(&id) {
            return outcome;
        }
        match self
            .browser_board
            .sessions
            .get(&id)
            .map(|entry| entry.worker.return_to_agent(now_ms))
        {
            Some(Ok(())) => {
                let message = self.t("agent.browser.returned");
                self.report(message);
                CommandOutcome::Ok
            }
            Some(Err(error)) => CommandOutcome::Failed(error),
            None => CommandOutcome::Failed(self.t("agent.browser.error.no_session")),
        }
    }

    /// Stop the active session's worker; Chrome closes and its profile is removed in the
    /// background, then the session record is acknowledged and purged.
    pub fn agent_browser_stop(&mut self) -> CommandOutcome {
        let Some(id) = self.active_browser_session_id() else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        let Some(entry) = self.browser_board.sessions.get_mut(&id) else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        entry.stopping = true;
        match entry.worker.stop() {
            Ok(()) => {
                let message = self.t("agent.browser.stopped");
                self.report(message);
                CommandOutcome::Ok
            }
            Err(error) => CommandOutcome::Failed(error),
        }
    }

    /// Stop one named session.
    pub fn agent_browser_stop_session(&mut self, session_id: &str) -> CommandOutcome {
        if let Some(id) = self
            .browser_board
            .sessions
            .get(session_id)
            .map(|_| session_id.to_string())
        {
            if self.browser_board.active_session.as_deref() != Some(id.as_str()) {
                self.browser_board.active_session = Some(id);
            }
            self.agent_browser_stop()
        } else {
            CommandOutcome::Failed(self.t("agent.browser.error.no_session"))
        }
    }

    /// Ask the owner through the durable Agent Inbox to restore the browser
    /// grant that was revoked or stopped. Approval in `answer_agent_inbox`
    /// applies the exact reviewed grant again.
    pub fn agent_browser_request_restoration(&mut self) -> CommandOutcome {
        let Some(id) = self.active_browser_session_id() else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        let request = {
            let Some(entry) = self.browser_board.sessions.get_mut(&id) else {
                return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
            };
            let snapshot = entry.worker.snapshot();
            let denial = entry
                .last_denial
                .clone()
                .or_else(|| snapshot.backend_denial.clone());
            let Some(denial) = denial.filter(|denial| {
                denial_is_relevant_snapshot(&snapshot, &entry.allowed_origins, denial)
            }) else {
                return CommandOutcome::Failed(self.t("agent.browser.error.no_denial"));
            };
            if !denial.can_request_restore() {
                return CommandOutcome::Failed(self.t("agent.browser.error.not_restorable"));
            }
            network_restoration_request(
                &denial,
                &entry.grant_id,
                &super::github_connections::profile_owner(),
                &entry.workload_id,
                &entry.agent_id,
                &entry.project_id,
                "browser",
                &entry.task_id,
                "browser",
                1,
                &format!("browser:{}", entry.grant_id),
            )
        };
        let inbox = AgentInbox::new(
            Journal::in_profile(&self.config_dir()),
            Arc::new(now_seconds),
        );
        match inbox.ask(request) {
            Ok(outcome) => {
                if let Some(entry) = self.browser_board.sessions.get_mut(&id) {
                    entry.request_id = Some(outcome.request.id.clone());
                }
                let message = self.tf("agent.browser.requested", &[("id", &outcome.request.id)]);
                self.report(message);
                self.invalidate_agent_snapshot();
                CommandOutcome::Ok
            }
            Err(error) => CommandOutcome::Failed(error.to_string()),
        }
    }

    /// Orderly shutdown: stop every browser worker, wait briefly for Chrome/profile cleanup and
    /// flush stopped records out of the durable registry.
    pub fn shutdown_browser_workers(&mut self, timeout: std::time::Duration) -> bool {
        let started = std::time::Instant::now();
        if let Some(browser) = self.browser_board.scheduler.take() {
            browser.service.shutdown(timeout);
        }
        let timeout = timeout.saturating_sub(started.elapsed());
        let ids: Vec<String> = self.browser_board.sessions.keys().cloned().collect();
        for entry in self.browser_board.sessions.values_mut() {
            entry.stopping = true;
            let _ = entry.worker.stop();
        }
        let deadline = std::time::Instant::now() + timeout;
        loop {
            self.poll_browser_workers();
            if self.browser_board.sessions.is_empty() {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                // Anything still running is marked stopped in the durable registry so the next
                // start reports it as interrupted/cleanup-needed instead of live.
                if self.ensure_browser_registry().is_ok() {
                    let now = now_ms();
                    let remaining: Vec<String> =
                        self.browser_board.sessions.keys().cloned().collect();
                    if let Some(registry) = self.browser_board.registry.as_mut() {
                        for id in remaining {
                            let _ = registry.mark_stopped(&id, now);
                        }
                    }
                }
                self.browser_board.sessions.clear();
                let _ = ids;
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    /// Purge interrupted sessions recovered from a previous process after the owner sees them.
    pub fn agent_browser_cleanup_interrupted(&mut self) -> CommandOutcome {
        let count = self.browser_board.recovered.len();
        if count == 0 {
            return CommandOutcome::Ok;
        }
        if let Err(error) = self.ensure_browser_registry() {
            return CommandOutcome::Failed(error);
        }
        for id in self.browser_board.recovered.keys() {
            if let Some(registry) = self.browser_board.registry.as_mut() {
                let _ = registry.acknowledge_cleanup(id);
            }
        }
        if let Some(registry) = self.browser_board.registry.as_mut() {
            registry.purge_interrupted();
        }
        self.browser_board.recovered.clear();
        let message = self.tf(
            "agent.browser.cleanup_done",
            &[("count", &count.to_string())],
        );
        self.report(message);
        CommandOutcome::Ok
    }
}

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Dialog;
    use crate::ui::workload_view;
    use rc_core::audit::AuditLog;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::network::ProxySettings;
    use rc_core::workload::InboxRequestStatus;
    use rc_runtime::browser_egress::BrowserNetworkDenial;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    fn model_at(dir: &Path) -> Model {
        let mut settings = Settings::default();
        settings.agent.profile = "user".into();
        settings.proxy = ProxySettings::Direct;
        let mut model = Model::for_test(settings, Location::local(dir), Location::local(dir));
        model.config_dir_override = Some(dir.to_path_buf());
        model.set_audit(AuditLog::new(dir.join("audit.log"), true));
        model.refresh_policy();
        model
    }

    fn wait_for(model: &mut Model, what: &str, mut check: impl FnMut(&mut Model) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            model.poll_browser_workers();
            if check(model) {
                return;
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for {what}");
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn active_id(model: &Model) -> String {
        model
            .active_browser_session_id()
            .expect("an active browser session")
    }

    fn snapshot(model: &Model, id: &str) -> BrowserWorkerSnapshot {
        model
            .browser_board
            .sessions
            .get(id)
            .expect("session exists")
            .worker
            .snapshot()
    }

    fn observation_url(model: &Model, id: &str) -> String {
        snapshot(model, id)
            .observation
            .map(|observation| observation.url)
            .unwrap_or_default()
    }

    #[test]
    fn fixture_session_controls_and_permission_revocation_on_task_board() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_at(dir.path());
        assert_eq!(
            model.agent_browser_grant("browser-internet", &["https://docs.fixture.test".into()]),
            CommandOutcome::Ok
        );
        assert_eq!(
            model.agent_browser_open_fixture(
                "workload-browser",
                "task-1",
                "project",
                "research",
                "browser-internet"
            ),
            CommandOutcome::Ok
        );
        wait_for(&mut model, "fixture worker start", |model| {
            model
                .browser_board
                .sessions
                .values()
                .any(|entry| entry.worker.snapshot().phase == BrowserWorkerPhase::Running)
        });
        let id = active_id(&model);
        let view = model.browser_board_view(1_500);
        let activity = view.activity.expect("activity");
        assert_eq!(activity.agent, "research");
        assert_eq!(activity.task, "task-1");
        assert_eq!(activity.page_count, 1);
        assert_eq!(activity.state, SessionState::Active);

        assert_eq!(
            model.agent_browser_queue_navigate("https://docs.fixture.test/docs/install"),
            CommandOutcome::Ok
        );
        wait_for(&mut model, "first navigation", |model| {
            observation_url(model, &id).ends_with("/docs/install")
        });
        assert_eq!(
            model.browser_board_view(2_000).activity.unwrap().page_count,
            2
        );

        assert_eq!(model.agent_browser_pause(), CommandOutcome::Ok);
        wait_for(&mut model, "paused state", |model| {
            model.browser_board_view(2_050).activity.unwrap().state == SessionState::Paused
        });
        assert_eq!(
            model.agent_browser_queue_navigate("https://docs.fixture.test/docs/version"),
            CommandOutcome::Ok
        );
        // While paused, the queued action does not run.
        for _ in 0..5 {
            model.poll_browser_workers();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(observation_url(&model, &id).ends_with("/docs/install"));
        assert_eq!(model.agent_browser_resume(), CommandOutcome::Ok);
        wait_for(&mut model, "queued action after resume", |model| {
            observation_url(model, &id).ends_with("/docs/version")
        });

        assert_eq!(model.agent_browser_takeover(2_200), CommandOutcome::Ok);
        wait_for(&mut model, "owner takeover", |model| {
            model.browser_board_view(2_300).activity.unwrap().state == SessionState::Takeover
        });
        assert!(matches!(
            model.agent_browser_queue_navigate("https://docs.fixture.test/docs/install"),
            CommandOutcome::Failed(_)
        ));
        assert_eq!(model.agent_browser_return(2_400), CommandOutcome::Ok);
        wait_for(&mut model, "return to agent", |model| {
            model.browser_board_view(2_450).activity.unwrap().state == SessionState::Active
        });
        assert_eq!(
            model.agent_browser_revoke("browser-internet"),
            CommandOutcome::Ok
        );
        assert!(model.browser_board_view(2_500).active_grant_revoked);
        assert_eq!(model.agent_browser_stop(), CommandOutcome::Ok);
        wait_for(&mut model, "stopped session cleanup", |model| {
            model.browser_board.sessions.is_empty()
        });
        assert!(model.browser_board_view(2_600).activity.is_none());
        // Registry persisted the stopped session only until cleanup was acknowledged.
        let registry = BrowserSessionRegistry::open(model.browser_registry_path()).unwrap();
        assert!(registry.sessions().is_empty());
    }

    #[test]
    fn concurrent_sessions_have_separate_identity_and_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_at(dir.path());
        assert_eq!(
            model.agent_browser_grant("browser-internet", &["https://docs.fixture.test".into()]),
            CommandOutcome::Ok
        );
        assert_eq!(
            model.agent_browser_open_fixture("w", "t", "project", "agent-a", "browser-internet"),
            CommandOutcome::Ok
        );
        assert_eq!(
            model.agent_browser_open_fixture("w", "t", "project", "agent-b", "browser-internet"),
            CommandOutcome::Ok
        );
        wait_for(&mut model, "two running sessions", |model| {
            model.browser_board.sessions.len() == 2
                && model
                    .browser_board
                    .sessions
                    .values()
                    .all(|entry| entry.worker.snapshot().phase == BrowserWorkerPhase::Running)
        });
        let id_a = "w/t/agent-a".to_string();
        let id_b = "w/t/agent-b".to_string();
        assert_eq!(model.active_browser_sessions(), 2);
        assert_eq!(
            model.agent_browser_select_session(&id_b),
            CommandOutcome::Ok
        );
        assert_eq!(
            model.active_browser_session_id().as_deref(),
            Some(id_b.as_str())
        );
        assert_eq!(
            model.agent_browser_queue_navigate("https://docs.fixture.test/docs/install"),
            CommandOutcome::Ok
        );
        wait_for(&mut model, "second session navigation", |model| {
            observation_url(model, &id_b).ends_with("/docs/install")
        });
        // The first agent's session kept its own initial page and queue.
        assert!(!observation_url(&model, &id_a).ends_with("/docs/install"));
        assert_eq!(snapshot(&model, &id_a).outcome_seq, 0);
        let view = model.browser_board_view(3_000);
        assert_eq!(view.sessions.len(), 2);
        assert!(
            view.sessions
                .iter()
                .any(|row| row.session_id == id_a && !row.selected)
        );
        assert!(
            view.sessions
                .iter()
                .any(|row| row.session_id == id_b && row.selected)
        );
        assert_eq!(model.agent_browser_stop(), CommandOutcome::Ok);
        wait_for(&mut model, "first session stopped", |model| {
            model.browser_board.sessions.len() == 1
        });
        assert_eq!(model.agent_browser_stop(), CommandOutcome::Ok);
        wait_for(&mut model, "second session stopped", |model| {
            model.browser_board.sessions.is_empty()
        });
    }

    #[test]
    fn a_restart_marks_live_sessions_interrupted_and_cleanup_purges_them() {
        let dir = tempfile::tempdir().unwrap();
        let session_id = {
            let mut model = model_at(dir.path());
            assert_eq!(
                model
                    .agent_browser_grant("browser-internet", &["https://docs.fixture.test".into()]),
                CommandOutcome::Ok
            );
            assert_eq!(
                model.agent_browser_open_fixture(
                    "w",
                    "t",
                    "project",
                    "agent-a",
                    "browser-internet"
                ),
                CommandOutcome::Ok
            );
            wait_for(&mut model, "worker start", |model| {
                model
                    .browser_board
                    .sessions
                    .values()
                    .any(|entry| entry.worker.snapshot().phase == BrowserWorkerPhase::Running)
            });
            model.active_browser_session_id().unwrap()
            // Dropped without stop/poll: the durable record stays live, like a crash.
        };
        let registry =
            BrowserSessionRegistry::open(dir.path().join("browser_sessions.json")).unwrap();
        assert_eq!(
            registry.get(&session_id).unwrap().phase,
            BrowserSessionPhase::Active
        );
        // The worker thread owns its own Chrome/profile and closes on drop; a new process (model)
        // recovers the durable record as interrupted and never resumes it automatically.
        let mut restarted = model_at(dir.path());
        let view = restarted.browser_board_view(4_000);
        assert_eq!(view.interrupted, 1);
        assert!(restarted.browser_board.recovered.contains_key(&session_id));
        assert_eq!(
            restarted
                .browser_board
                .registry
                .as_ref()
                .unwrap()
                .get(&session_id)
                .unwrap()
                .phase,
            BrowserSessionPhase::Interrupted
        );
        assert!(restarted.browser_board.sessions.is_empty());
        assert_eq!(
            restarted.agent_browser_cleanup_interrupted(),
            CommandOutcome::Ok
        );
        assert_eq!(restarted.browser_board_view(4_100).interrupted, 0);
        let registry =
            BrowserSessionRegistry::open(dir.path().join("browser_sessions.json")).unwrap();
        assert!(registry.sessions().is_empty());
    }

    #[test]
    fn a_fenced_lease_refuses_actions_after_another_holder_takes_over() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_at(dir.path());
        assert_eq!(
            model.agent_browser_grant("browser-internet", &["https://docs.fixture.test".into()]),
            CommandOutcome::Ok
        );
        assert_eq!(
            model.agent_browser_open_fixture("w", "t", "project", "agent-a", "browser-internet"),
            CommandOutcome::Ok
        );
        wait_for(&mut model, "worker start", |model| {
            model
                .browser_board
                .sessions
                .values()
                .any(|entry| entry.worker.snapshot().phase == BrowserWorkerPhase::Running)
        });
        let id = active_id(&model);
        let expired = now_ms() + BROWSER_LEASE_TTL_MS + 1_000;
        let epoch = model
            .browser_board
            .registry
            .as_mut()
            .unwrap()
            .take_over_lease(&id, "another-worker", expired, BROWSER_LEASE_TTL_MS)
            .unwrap();
        assert_eq!(epoch, 2);
        assert!(matches!(
            model.agent_browser_queue_navigate("https://docs.fixture.test/docs/install"),
            CommandOutcome::Failed(_)
        ));
        assert_eq!(model.agent_browser_pause(), {
            CommandOutcome::Failed(model.tf(
                "agent.browser.worker_failed",
                &[("reason", "browser.registry.lease_fenced: w/t/agent-a")],
            ))
        });
        assert_eq!(model.agent_browser_stop(), CommandOutcome::Ok);
    }

    #[test]
    fn inbox_restoration_restores_the_reviewed_browser_grant_on_task_board() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_at(dir.path());
        assert_eq!(
            model.agent_browser_grant("browser-fixture", &["https://docs.fixture.test".into()]),
            CommandOutcome::Ok
        );
        assert_eq!(
            model.agent_browser_open_fixture(
                "workload-1",
                "task-1",
                "project",
                "research",
                "browser-fixture"
            ),
            CommandOutcome::Ok
        );
        wait_for(&mut model, "worker start", |model| {
            model
                .browser_board
                .sessions
                .values()
                .any(|entry| entry.worker.snapshot().phase == BrowserWorkerPhase::Running)
        });
        assert_eq!(
            model.agent_browser_revoke("browser-fixture"),
            CommandOutcome::Ok
        );
        let denial = BrowserNetworkDenial {
            destination: "https://docs.fixture.test/docs/install".into(),
            operation: "web.fetch".into(),
            code: "egress.deny.grant_revoked".into(),
            message: "the approval “browser-fixture” was revoked".into(),
            remedy_key: "remedy.request_grant".into(),
            remedy_message: "approve a bounded grant for this exact destination".into(),
            at_ms: 1_000,
        };
        let id = active_id(&model);
        model
            .browser_board
            .sessions
            .get_mut(&id)
            .unwrap()
            .last_denial = Some(denial);
        assert_eq!(
            model.agent_browser_request_restoration(),
            CommandOutcome::Ok
        );
        let requests = model.agent_inbox_requests();
        let request = requests
            .iter()
            .find(|request| request.status == InboxRequestStatus::Pending)
            .expect("restoration request is durable in the inbox");
        assert_eq!(request.kind, rc_core::workload::InboxRequestKind::Access);
        let workload_id = request.workload_id.clone();
        let request_id = request.id.clone();
        let revision = request.task_revision;
        let scope = request.scope_digest.clone();
        assert!(model.open_agent_inbox_request(&workload_id, &request_id) == CommandOutcome::Ok);
        assert!(matches!(model.dialogs.last(), Some(Dialog::AgentInbox(_))));
        assert_eq!(
            model.answer_agent_inbox(
                &workload_id,
                &request_id,
                "Ano, schvaluji.",
                revision,
                &scope
            ),
            CommandOutcome::Ok
        );
        let summary = model
            .egress_broker()
            .grants()
            .into_iter()
            .find(|grant| grant.id == "browser-fixture")
            .unwrap();
        assert!(!summary.revoked, "owner approval restores the exact grant");
        assert!(model.browser_board_view(1_100).denial.is_none());
        assert_eq!(model.agent_browser_stop(), CommandOutcome::Ok);
        wait_for(&mut model, "session cleanup", |model| {
            model.browser_board.sessions.is_empty()
        });
    }

    #[test]
    fn task_board_renders_agent_browser_activity_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_at(dir.path());
        model.browser_board.draft_origins = "https://docs.fixture.test".into();
        assert_eq!(
            model.agent_browser_grant("browser-internet", &["https://docs.fixture.test".into()]),
            CommandOutcome::Ok
        );
        assert_eq!(
            model.agent_browser_open_fixture(
                "workload-1",
                "task-1",
                "project",
                "research",
                "browser-internet"
            ),
            CommandOutcome::Ok
        );
        wait_for(&mut model, "worker start", |model| {
            model
                .browser_board
                .sessions
                .values()
                .any(|entry| entry.worker.snapshot().phase == BrowserWorkerPhase::Running)
        });
        let palette = crate::theme::Palette::for_model(&model);
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            workload_view::embedded(ui, &mut model, &palette, crate::model::Side::Left);
        });
        output.textures_delta.clear();
        assert_eq!(model.agent_browser_stop(), CommandOutcome::Ok);
        wait_for(&mut model, "session cleanup", |model| {
            model.browser_board.sessions.is_empty()
        });
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            workload_view::embedded(ui, &mut model, &palette, crate::model::Side::Left);
        });
        output.textures_delta.clear();
    }

    struct FixtureServer {
        base: String,
        log: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl FixtureServer {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_thread = Arc::clone(&stop);
            let log = Arc::new(Mutex::new(Vec::new()));
            let log_thread = Arc::clone(&log);
            let handle = std::thread::spawn(move || {
                while !stop_thread.load(std::sync::atomic::Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ =
                                stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                            let mut head = Vec::new();
                            let mut byte = [0u8; 1];
                            while head.len() < 16 * 1024 {
                                match stream.read(&mut byte) {
                                    Ok(0) | Err(_) => break,
                                    Ok(_) => {
                                        head.push(byte[0]);
                                        if head.ends_with(b"\r\n\r\n") {
                                            break;
                                        }
                                    }
                                }
                            }
                            let text = String::from_utf8_lossy(&head);
                            let path = text
                                .lines()
                                .next()
                                .and_then(|line| line.split_whitespace().nth(1))
                                .unwrap_or("/")
                                .to_string();
                            log_thread
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .push(path.clone());
                            let (content_type, body) = match path.as_str() {
                                "/page" => (
                                    "text/html; charset=utf-8",
                                    "<html><head><title>Desktop Browser Page</title></head><body><p id=\"p\">waiting</p><script src=\"/page.js\"></script></body></html>".to_string(),
                                ),
                                "/page.js" => (
                                    "application/javascript; charset=utf-8",
                                    "document.getElementById('p').textContent = 'desktop page loaded';".to_string(),
                                ),
                                "/next" => (
                                    "text/html; charset=utf-8",
                                    "<html><head><title>Desktop Browser Next</title></head><body><p>second desktop page</p></body></html>".to_string(),
                                ),
                                "/after" => (
                                    "text/html; charset=utf-8",
                                    "<html><head><title>Desktop Browser After</title></head><body><p>desktop page restored</p></body></html>".to_string(),
                                ),
                                _ => ("text/plain; charset=utf-8", "missing".to_string()),
                            };
                            let status = if path == "/missing" { 404 } else { 200 };
                            let _ = write!(
                                stream,
                                "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                base: format!("http://127.0.0.1:{port}"),
                log,
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for FixtureServer {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    #[test]
    fn desktop_task_board_real_chrome_loads_page_revokes_and_restores_through_inbox() {
        if chrome_program().is_none() {
            eprintln!("skipping desktop Chrome Task Board test: chrome not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_at(dir.path());
        let server = FixtureServer::start();
        let origins = [server.base.clone()];
        assert_eq!(
            model.agent_browser_grant("browser-internet", &origins),
            CommandOutcome::Ok
        );
        assert_eq!(
            model.agent_browser_open(
                "workload-browser",
                "task-browser",
                "project",
                "agent-browser",
                "browser-internet"
            ),
            CommandOutcome::Ok
        );
        let id = active_id(&model);
        wait_for(&mut model, "Chrome worker start", |model| {
            snapshot(model, &id).phase == BrowserWorkerPhase::Running
        });
        assert_eq!(
            model.agent_browser_queue_navigate(&format!("{}/page", server.base)),
            CommandOutcome::Ok
        );
        wait_for(&mut model, "first Chrome page", |model| {
            model
                .browser_board_view(1_050)
                .title
                .as_deref()
                .is_some_and(|title| title == "Desktop Browser Page")
        });
        let view = model.browser_board_view(1_050);
        assert!(
            view.text_excerpt
                .as_deref()
                .is_some_and(|excerpt| excerpt.contains("desktop page loaded"))
        );
        assert!(
            server
                .log
                .lock()
                .unwrap()
                .iter()
                .any(|path| path == "/page.js")
        );
        assert_eq!(
            model.agent_browser_queue_navigate(&format!("{}/next", server.base)),
            CommandOutcome::Ok
        );
        wait_for(&mut model, "second Chrome page", |model| {
            model
                .browser_board_view(1_100)
                .title
                .as_deref()
                .is_some_and(|title| title == "Desktop Browser Next")
        });
        assert_eq!(
            model.agent_browser_revoke("browser-internet"),
            CommandOutcome::Ok
        );
        let logged_before = server.log.lock().unwrap().len();
        assert_eq!(
            model.agent_browser_queue_navigate(&format!("{}/after", server.base)),
            CommandOutcome::Ok
        );
        wait_for(&mut model, "revoked navigation denial", |model| {
            model.browser_board_view(1_200).denial.is_some()
        });
        let view = model.browser_board_view(1_300);
        let denial = view.denial.clone().unwrap();
        assert_eq!(denial.code, "egress.deny.grant_revoked");
        assert!(denial.explanation().contains("revoked"));
        assert!(view.active_grant_revoked);
        assert_eq!(
            server.log.lock().unwrap().len(),
            logged_before,
            "denied destination must receive no request"
        );
        assert_eq!(
            model.agent_browser_request_restoration(),
            CommandOutcome::Ok
        );
        let requests = model.agent_inbox_requests();
        let request = requests
            .iter()
            .find(|request| request.status == InboxRequestStatus::Pending)
            .expect("pending restoration request");
        assert_eq!(request.kind, rc_core::workload::InboxRequestKind::Access);
        let workload_id = request.workload_id.clone();
        let request_id = request.id.clone();
        let revision = request.task_revision;
        let scope = request.scope_digest.clone();
        assert_eq!(
            model.answer_agent_inbox(
                &workload_id,
                &request_id,
                "Ano, schvaluji.",
                revision,
                &scope
            ),
            CommandOutcome::Ok
        );
        let summary = model
            .egress_broker()
            .grants()
            .into_iter()
            .find(|grant| grant.id == "browser-internet")
            .unwrap();
        assert!(!summary.revoked);
        assert_eq!(
            model.agent_browser_navigate(&format!("{}/after", server.base), 1_400),
            CommandOutcome::Ok
        );
        wait_for(&mut model, "restored Chrome page", |model| {
            model
                .browser_board_view(1_410)
                .title
                .as_deref()
                .is_some_and(|title| title == "Desktop Browser After")
        });
        let restored = model.browser_board_view(1_410);
        assert!(
            restored
                .text_excerpt
                .as_deref()
                .is_some_and(|excerpt| excerpt.contains("desktop page restored"))
        );
        assert!(
            server
                .log
                .lock()
                .unwrap()
                .iter()
                .any(|path| path == "/after")
        );
        assert_eq!(model.agent_browser_stop(), CommandOutcome::Ok);
        wait_for(&mut model, "Chrome session cleanup", |model| {
            model.browser_board.sessions.is_empty()
        });
        assert!(model.browser_board_view(1_500).activity.is_none());
    }
}
