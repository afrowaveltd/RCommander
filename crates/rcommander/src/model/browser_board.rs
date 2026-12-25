//! Agent Task Board integration for the Agent Browser.
//!
//! One managed browser session is shown on the desktop Task Board with its
//! agent, task, current origin, page count, elapsed time, last action, state and
//! network stop notice. The owner can grant or revoke the bounded browser
//! internet permission, pause/resume, take over, return control and stop the
//! session. An agent whose network access was revoked can ask for restoration
//! through the shared durable Agent Inbox; approving that request restores the
//! exact reviewed grant.

use super::{CommandOutcome, Model};
use rc_core::network::{OriginKey, OriginScheme};
use rc_core::policy::{Grant, Operation, Request as PolicyRequest};
use rc_core::workload::Journal;
use rc_network::egress::{CallerScope, EgressGrant, OriginScope, WebOperation, Zone};
use rc_runtime::agent_browser::{
    BrowserAction, BrowserSession, BrowserSessionConfig, StepOutcome, TaskBoardActivity, ViewMode,
    now_ms,
};
use rc_runtime::agent_inbox::AgentInbox;
use rc_runtime::browser_chrome::{BrowserBackendKind, ChromeBackend, chrome_program};
use rc_runtime::browser_egress::{
    BrowserEgressConfig, BrowserNetworkDenial, network_restoration_request,
};
use std::collections::BTreeSet;
use std::sync::Arc;

/// Reviewed scope remembered for one browser grant so an approved Inbox
/// restoration replaces exactly the permission the owner originally reviewed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserGrantSpec {
    pub id: String,
    pub origins: Vec<String>,
}

/// One active managed browser session shown in the Task Board.
pub struct BrowserBoardEntry {
    pub workload_id: String,
    pub task_id: String,
    pub project_id: String,
    pub agent_id: String,
    pub grant_id: String,
    pub session: BrowserSession<BrowserBackendKind>,
    pub last_denial: Option<BrowserNetworkDenial>,
    pub request_id: Option<String>,
}

/// Desktop Task Board browser state and form drafts.
pub struct BrowserBoardState {
    pub entry: Option<BrowserBoardEntry>,
    pub grants: std::collections::BTreeMap<String, BrowserGrantSpec>,
    pub draft_grant_id: String,
    pub draft_origins: String,
    pub draft_workload: String,
    pub draft_task: String,
    pub draft_project: String,
    pub draft_agent: String,
    pub draft_url: String,
}

impl Default for BrowserBoardState {
    fn default() -> Self {
        Self {
            entry: None,
            grants: std::collections::BTreeMap::new(),
            draft_grant_id: "browser-internet".into(),
            draft_origins: String::new(),
            draft_workload: "browser-workload".into(),
            draft_task: "browser-task".into(),
            draft_project: "project".into(),
            draft_agent: "agent-browser".into(),
            draft_url: "https://example.com/".into(),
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
}

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0)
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

fn denial_is_relevant(entry: &BrowserBoardEntry, denial: &BrowserNetworkDenial) -> bool {
    let Some(origin) = OriginKey::parse(&denial.destination) else {
        return false;
    };
    let observation_origin = OriginKey::parse(&entry.session.observation().url);
    if Some(&origin) == observation_origin.as_ref() {
        return true;
    }
    entry
        .session
        .config()
        .allowed_origins
        .iter()
        .filter_map(|allowed| OriginKey::parse(allowed))
        .any(|allowed| allowed == origin)
}

impl Model {
    /// Snapshot for the Task Board browser section and its activity indicator.
    pub fn browser_board_view(&mut self, now_ms: u64) -> BrowserBoardView {
        let chrome_available = chrome_program().is_some();
        let broker = self.egress_broker();
        let (activity, denial, active_grant_id, pending_request, title, text_excerpt) =
            if let Some(entry) = self.browser_board.entry.as_mut() {
                entry.session.refresh_clock(now_ms);
                if let Some(latest) = entry.session.backend().last_network_denial()
                    && denial_is_relevant(entry, &latest)
                {
                    entry.last_denial = Some(latest);
                }
                let activity = entry.session.activity();
                let observation = entry.session.observation().clone();
                let denial = entry
                    .last_denial
                    .clone()
                    .or_else(|| activity.network_denial.clone());
                let excerpt: String = observation.text.chars().take(240).collect();
                (
                    Some(activity),
                    denial,
                    Some(entry.grant_id.clone()),
                    entry
                        .request_id
                        .as_ref()
                        .map(|request| (entry.workload_id.clone(), request.clone())),
                    (!observation.title.is_empty()).then_some(observation.title),
                    (!excerpt.trim().is_empty()).then_some(excerpt),
                )
            } else {
                (None, None, None, None, None, None)
            };
        let active_grant_revoked = active_grant_id.as_ref().is_some_and(|id| {
            broker
                .grants()
                .iter()
                .any(|grant| &grant.id == id && grant.revoked)
        });
        BrowserBoardView {
            activity,
            denial,
            active_grant_id,
            active_grant_revoked,
            pending_request,
            chrome_available,
            title,
            text_excerpt,
        }
    }

    /// Register or update the owner's bounded browser reading permission.
    ///
    /// The browser network boundary always enforces this grant through the
    /// shared egress broker; public origins require HTTPS and loopback origins
    /// must be stated explicitly in the reviewed list.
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
        // The shared policy engine must also allow the network operation; it is
        // only added after the profile check above and never bypasses a deny.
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
        if let Some(entry) = self.browser_board.entry.as_ref()
            && entry.grant_id == grant_id
        {
            entry.session.backend().clear_pending_network_denial();
        }
        if let Some(entry) = self.browser_board.entry.as_mut()
            && entry.grant_id == grant_id
        {
            entry.last_denial = None;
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
            // Production-style desktop sessions have no implicit loopback
            // exception; local fixture origins must be explicitly listed above.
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

    /// Open one real isolated Chrome browser session for an approved task.
    pub fn agent_browser_open(
        &mut self,
        workload_id: &str,
        task_id: &str,
        project_id: &str,
        agent_id: &str,
        grant_id: &str,
    ) -> CommandOutcome {
        if self.browser_board.entry.is_some() {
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
        let backend = match ChromeBackend::new() {
            Ok(backend) => backend.with_egress(self.egress_broker(), caller, config),
            Err(error) => return CommandOutcome::Failed(error.to_string()),
        };
        let session_config =
            self.browser_session_config(project_id, task_id, agent_id, origins, 16, 64);
        let session = match BrowserSession::start(
            BrowserBackendKind::Chrome(Box::new(backend)),
            session_config,
            now_ms(),
        ) {
            Ok(session) => session,
            Err(error) => return CommandOutcome::Failed(error.to_string()),
        };
        self.browser_board.entry = Some(BrowserBoardEntry {
            workload_id: workload_id.trim().to_string(),
            task_id: task_id.trim().to_string(),
            project_id: project_id.trim().to_string(),
            agent_id: agent_id.trim().to_string(),
            grant_id: grant_id.trim().to_string(),
            session,
            last_denial: None,
            request_id: None,
        });
        let message = self.tf("agent.browser.started", &[("task", task_id)]);
        self.report(message);
        CommandOutcome::Ok
    }

    /// Deterministic fixture-backed session for Task Board model tests (no
    /// Chrome process or network required).
    #[cfg(test)]
    pub fn agent_browser_open_fixture(
        &mut self,
        workload_id: &str,
        task_id: &str,
        project_id: &str,
        agent_id: &str,
        grant_id: &str,
    ) -> CommandOutcome {
        if self.browser_board.entry.is_some() {
            return CommandOutcome::Failed(self.t("agent.browser.error.active"));
        }
        let origins = match self.browser_allowed_origins(grant_id) {
            Ok(origins) => origins,
            Err(key) => return CommandOutcome::Failed(self.t(key)),
        };
        let session_config =
            self.browser_session_config(project_id, task_id, agent_id, origins, 16, 64);
        let backend =
            BrowserBackendKind::Fixture(rc_runtime::agent_browser::OfflineFixtureBackend::new());
        let session = match BrowserSession::start(backend, session_config, now_ms()) {
            Ok(session) => session,
            Err(error) => return CommandOutcome::Failed(error.to_string()),
        };
        self.browser_board.entry = Some(BrowserBoardEntry {
            workload_id: workload_id.trim().to_string(),
            task_id: task_id.trim().to_string(),
            project_id: project_id.trim().to_string(),
            agent_id: agent_id.trim().to_string(),
            grant_id: grant_id.trim().to_string(),
            session,
            last_denial: None,
            request_id: None,
        });
        CommandOutcome::Ok
    }

    /// Queue a typed navigation action for the active agent browser session.
    pub fn agent_browser_queue_navigate(&mut self, url: &str) -> CommandOutcome {
        let url = url.trim();
        if url.is_empty() {
            return CommandOutcome::Failed(self.t("agent.browser.error.invalid_url"));
        }
        let Some(entry) = self.browser_board.entry.as_mut() else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        match entry.session.queue_action(BrowserAction::Navigate {
            url: url.to_string(),
        }) {
            Ok(()) => CommandOutcome::Ok,
            Err(error) => CommandOutcome::Failed(error.to_string()),
        }
    }

    /// Execute one queued browser step and surface a network stop notice in the
    /// Task Board and status line when the egress boundary refused it.
    pub fn agent_browser_step(&mut self, now_ms: u64) -> Option<StepOutcome> {
        let (outcome, explanation) = {
            let entry = self.browser_board.entry.as_mut()?;
            let outcome = entry.session.step(now_ms);
            let mut explanation = None;
            match &outcome {
                StepOutcome::NetworkDenied { denial, .. } => {
                    entry.last_denial = Some(denial.clone());
                    explanation = Some(denial.explanation());
                }
                StepOutcome::Executed(observation) => {
                    if let Some(denial) = &observation.network_denial {
                        entry.last_denial = Some(denial.clone());
                    }
                }
                StepOutcome::Blocked { observation, .. } => {
                    if let Some(denial) = &observation.network_denial {
                        entry.last_denial = Some(denial.clone());
                    }
                }
                StepOutcome::Stale { observation, .. } => {
                    if let Some(denial) = &observation.network_denial {
                        entry.last_denial = Some(denial.clone());
                    }
                }
                _ => {}
            }
            (outcome, explanation)
        };
        if let Some(explanation) = explanation {
            let message = self.tf("agent.browser.denied", &[("reason", &explanation)]);
            self.report(message);
        }
        Some(outcome)
    }

    /// Queue one navigation and execute it immediately, reporting the result in
    /// the Task Board. Used by the owner's own Open URL control.
    pub fn agent_browser_navigate(&mut self, url: &str, now_ms: u64) -> CommandOutcome {
        match self.agent_browser_queue_navigate(url) {
            CommandOutcome::Ok => {
                let _ = self.agent_browser_step(now_ms);
                CommandOutcome::Ok
            }
            other => other,
        }
    }

    pub fn agent_browser_pause(&mut self) -> CommandOutcome {
        let Some(entry) = self.browser_board.entry.as_mut() else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        entry.session.pause();
        CommandOutcome::Ok
    }

    pub fn agent_browser_resume(&mut self) -> CommandOutcome {
        let Some(entry) = self.browser_board.entry.as_mut() else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        entry.session.resume();
        CommandOutcome::Ok
    }

    /// Owner takeover fences every queued action and suspends the page.
    pub fn agent_browser_takeover(&mut self, now_ms: u64) -> CommandOutcome {
        let Some(entry) = self.browser_board.entry.as_mut() else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        let fenced = entry.session.owner_takeover(now_ms);
        let message = self.tf(
            "agent.browser.takeover_done",
            &[("count", &fenced.to_string())],
        );
        self.report(message);
        CommandOutcome::Ok
    }

    /// Return control to the agent after reobserving the page.
    pub fn agent_browser_return(&mut self, now_ms: u64) -> CommandOutcome {
        let outcome = {
            let Some(entry) = self.browser_board.entry.as_mut() else {
                return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
            };
            entry.session.owner_return(now_ms)
        };
        match outcome {
            Ok(_) => {
                let message = self.t("agent.browser.returned");
                self.report(message);
                CommandOutcome::Ok
            }
            Err(error) => CommandOutcome::Failed(error.to_string()),
        }
    }

    /// Stop the browser session, close Chrome and dispose its temporary profile.
    pub fn agent_browser_stop(&mut self) -> CommandOutcome {
        let Some(mut entry) = self.browser_board.entry.take() else {
            return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
        };
        entry.session.stop();
        let message = self.t("agent.browser.stopped");
        self.report(message);
        CommandOutcome::Ok
    }

    /// Ask the owner through the durable Agent Inbox to restore the browser
    /// grant that was revoked or stopped. Approval in `answer_agent_inbox`
    /// applies the exact reviewed grant again.
    pub fn agent_browser_request_restoration(&mut self) -> CommandOutcome {
        let request = {
            let Some(entry) = self.browser_board.entry.as_mut() else {
                return CommandOutcome::Failed(self.t("agent.browser.error.no_session"));
            };
            let denial = entry
                .last_denial
                .clone()
                .or_else(|| entry.session.backend().last_network_denial());
            let Some(denial) = denial.filter(|denial| denial_is_relevant(entry, denial)) else {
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
                if let Some(entry) = self.browser_board.entry.as_mut() {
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
    use rc_runtime::agent_browser::SessionState;
    use rc_runtime::browser_egress::BrowserNetworkDenial;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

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
                "workload-1",
                "task-1",
                "project",
                "research",
                "browser-internet"
            ),
            CommandOutcome::Ok
        );
        let view = model.browser_board_view(1_500);
        let activity = view.activity.expect("browser activity is visible");
        assert_eq!(activity.agent, "research");
        assert_eq!(activity.task, "task-1");
        assert_eq!(
            activity.current_origin.as_deref(),
            Some("https://docs.fixture.test")
        );
        assert_eq!(activity.page_count, 1);
        assert_eq!(activity.state, SessionState::Active);

        assert_eq!(
            model.agent_browser_queue_navigate("https://docs.fixture.test/docs/install"),
            CommandOutcome::Ok
        );
        assert!(matches!(
            model.agent_browser_step(2_000),
            Some(StepOutcome::Executed(_))
        ));
        assert_eq!(model.agent_browser_pause(), CommandOutcome::Ok);
        assert_eq!(model.agent_browser_step(2_100), Some(StepOutcome::Paused));
        assert_eq!(model.agent_browser_resume(), CommandOutcome::Ok);
        assert_eq!(
            model.agent_browser_queue_navigate("https://docs.fixture.test/docs/version"),
            CommandOutcome::Ok
        );
        assert_eq!(model.agent_browser_takeover(2_200), CommandOutcome::Ok);
        let view = model.browser_board_view(2_300);
        assert_eq!(view.activity.unwrap().state, SessionState::Takeover);
        assert_eq!(model.agent_browser_return(2_400), CommandOutcome::Ok);
        assert_eq!(
            model.browser_board_view(2_400).activity.unwrap().state,
            SessionState::Active
        );
        assert_eq!(
            model.agent_browser_revoke("browser-internet"),
            CommandOutcome::Ok
        );
        let summary = model
            .egress_broker()
            .grants()
            .into_iter()
            .find(|grant| grant.id == "browser-internet")
            .unwrap();
        assert!(summary.revoked);
        assert_eq!(model.agent_browser_stop(), CommandOutcome::Ok);
        assert!(model.browser_board_view(2_500).activity.is_none());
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
        model.browser_board.entry.as_mut().unwrap().last_denial = Some(denial);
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
        let palette = crate::theme::Palette::for_model(&model);
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            workload_view::embedded(ui, &mut model, &palette, crate::model::Side::Left);
        });
        output.textures_delta.clear();
        assert_eq!(model.agent_browser_stop(), CommandOutcome::Ok);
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
        assert_eq!(
            model.agent_browser_queue_navigate(&format!("{}/page", server.base)),
            CommandOutcome::Ok
        );
        let Some(StepOutcome::Executed(first)) = model.agent_browser_step(1_000) else {
            panic!(
                "first page did not load: {:?}",
                model.browser_board.entry.as_ref().map(|entry| entry
                    .session
                    .observation()
                    .url
                    .clone())
            );
        };
        assert_eq!(first.title, "Desktop Browser Page");
        assert!(
            first.text.contains("desktop page loaded"),
            "allowed script must load through the gateway: {}",
            first.text
        );
        let view = model.browser_board_view(1_050);
        assert_eq!(view.title.as_deref(), Some("Desktop Browser Page"));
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
        assert!(matches!(
            model.agent_browser_step(1_100),
            Some(StepOutcome::Executed(_))
        ));
        assert_eq!(
            model.agent_browser_revoke("browser-internet"),
            CommandOutcome::Ok
        );
        let logged_before = server.log.lock().unwrap().len();
        assert_eq!(
            model.agent_browser_queue_navigate(&format!("{}/after", server.base)),
            CommandOutcome::Ok
        );
        let outcome = model.agent_browser_step(1_200);
        let Some(StepOutcome::NetworkDenied { denial, .. }) = outcome else {
            panic!("revoked navigation must be denied, got {outcome:?}");
        };
        assert_eq!(denial.code, "egress.deny.grant_revoked");
        assert!(denial.explanation().contains("revoked"));
        assert_eq!(
            server.log.lock().unwrap().len(),
            logged_before,
            "denied destination must receive no request"
        );
        let view = model.browser_board_view(1_300);
        assert!(view.active_grant_revoked);
        assert!(view.denial.is_some());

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
        let restored = model.browser_board_view(1_410);
        assert_eq!(restored.title.as_deref(), Some("Desktop Browser After"));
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
        assert!(model.browser_board_view(1_500).activity.is_none());
    }
}
