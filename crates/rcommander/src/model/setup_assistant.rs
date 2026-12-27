//! Contextual Setup Guide assistant model bridge (Milestone 2D.1).
//!
//! The assistant is an ordinary optional part of Setup Guide. Opening the Guide, selecting a
//! chapter or choosing a temporary helping provider is completely passive: no inference starts
//! until the owner explicitly sends a question. The assistant uses its own stable logical identity
//! (`SETUP_ASSISTANT_AGENT_ID`), separate from whichever model serves it, and reuses the 2C/2C.1
//! scoped permissions, passive provider tools, configuration diagnostics and admitted dispatcher.
//! Deterministic Guide context and manual navigation always remain available, including when no
//! provider, model, credential, network or permission exists.

use std::sync::{Arc, Mutex, mpsc};

use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission, SETUP_ASSISTANT_AGENT_ID};
use rc_core::model_catalog::ModelCatalog;
use rc_core::providers;
use rc_core::quota::QuotaLedger;
use rc_llm::{ChatReply, Message, StreamControl, ToolSpec};
use rc_runtime::agent_provider_tools::{AgentProposalRegistry, StoredAgentProposal};
use rc_runtime::dispatch::{DispatchOutcome, Dispatcher, LlmBackend};
use rc_runtime::setup_assistant::{
    AssistantContextStats, AssistantHistoryItem, AssistantHistoryRole, AssistantToolEvidence,
    SetupAssistantContext, SetupAssistantError, SetupAssistantLimits, SetupAssistantModel,
    SetupAssistantRequest, SetupAssistantTurn, TEMPORARY_GRANT_PERMISSIONS,
};

use super::Model;
use super::agent_provider_tools::AgentToolGrantRequest;

/// Lifetime of an assistant-created temporary read grant. It never becomes permanent.
pub const ASSISTANT_TEMPORARY_GRANT_SECONDS: i64 = 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupAssistantRole {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupAssistantMessage {
    pub role: SetupAssistantRole,
    pub text: String,
    /// Verified passive tool traces for an assistant answer.
    pub evidence: Vec<AssistantToolEvidence>,
    /// True for deterministic manual/denial/error guidance that did not come from a model.
    pub deterministic: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupAssistantModelChoice {
    pub model_id: String,
    pub connection_id: String,
    pub connection_label: String,
    pub model_label: String,
    pub local: bool,
    pub remote: bool,
    pub target: bool,
}

pub struct SetupAssistantTask {
    control: StreamControl,
    receiver: Mutex<mpsc::Receiver<Result<SetupAssistantTurn, SetupAssistantError>>>,
    /// Per-turn staging registry: typed proposals are published into the profile's registry
    /// only after the owner thread accepts a non-cancelled turn and revalidates them.
    staging: AgentProposalRegistry,
}

/// One contextual proposal card shown in the Setup Guide assistant panel. `stored` is absent
/// when the runtime no longer holds the id (evicted, restart or withheld stale result); the UI
/// then explains why the proposal can no longer be used.
#[derive(Clone, Debug, PartialEq)]
pub struct SetupAssistantProposalCard {
    pub id: String,
    pub stored: Option<StoredAgentProposal>,
}

#[derive(Default)]
pub struct SetupAssistantState {
    pub open: bool,
    pub input: String,
    pub messages: Vec<SetupAssistantMessage>,
    pub busy: bool,
    /// Localized status/error text shown below the panel header.
    pub status_message: String,
    pub status_is_error: bool,
    /// Explicit session-only temporary assisting model. Never written to settings or chat
    /// session routing.
    pub temporary_model_id: Option<String>,
    /// Session-only remote disclosure consent for one selected remote model.
    pub remote_consent: bool,
    consent_model_id: Option<String>,
    pub last_stats: Option<AssistantContextStats>,
    /// Assisting model/connection used by the in-flight turn, for honest UI display.
    pub active_model_id: Option<String>,
    pub active_connection_id: Option<String>,
    pub active_temporary: bool,
    /// True while the in-flight turn was authorized to prepare typed repair proposals.
    pub active_repair: bool,
    /// Show the contextual `provider.repair.propose` permission request in the panel.
    pub repair_permission_prompt: bool,
    /// The owner declined repair preparation in this session; manual and read-only help stay
    /// available and an explicit Allow action can still clear this.
    pub repair_declined: bool,
    /// Runtime proposal ids referenced/prepared in this panel session, newest last.
    pub proposal_ids: Vec<String>,
    task: Option<SetupAssistantTask>,
}

struct AssistantModelAdapter {
    dispatcher: Dispatcher<LlmBackend>,
    catalogue: ModelCatalog,
    ledger: Arc<Mutex<QuotaLedger>>,
    model_id: String,
    max_output_tokens: u64,
    allow_remote: bool,
    now: i64,
    request_counter: u64,
}

impl SetupAssistantModel for AssistantModelAdapter {
    fn complete(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
        control: &StreamControl,
    ) -> Result<ChatReply, String> {
        if control.is_cancelled() {
            return Err("cancelled".into());
        }
        let prompt_tokens = rc_runtime::setup_assistant::estimate_request_tokens(messages, tools);
        self.request_counter += 1;
        let mut request = rc_runtime::dispatch::DispatchRequest::new(
            format!("setup-assistant-{}-{}", self.now, self.request_counter),
            self.model_id.clone(),
            messages.to_vec(),
            prompt_tokens,
            self.max_output_tokens,
        );
        request.allow_remote = self.allow_remote;
        request.task = "chat".into();
        request.tools = tools.to_vec();
        let now = chrono::Local::now().timestamp();
        let mut ledger = self
            .ledger
            .lock()
            .map_err(|_| "quota ledger lock unavailable".to_string())?;
        let outcome = self.dispatcher.dispatch_stream(
            &self.catalogue,
            &mut ledger,
            &request,
            control,
            &mut |_event| {},
            now,
        );
        if control.is_cancelled() {
            return Err("cancelled".into());
        }
        match outcome {
            DispatchOutcome::Answered { reply, .. } => Ok(reply),
            DispatchOutcome::Refused { refusal } => {
                Err(format!("assistant request refused: {refusal:?}"))
            }
            DispatchOutcome::Unresolvable { error } => {
                Err(format!("assistant provider unavailable: {error}"))
            }
            DispatchOutcome::RateLimited { .. } => Err("assistant provider rate limited".into()),
            DispatchOutcome::Failed { error, .. } => Err(error),
            DispatchOutcome::InvalidGeneration { error } => Err(error.to_string()),
            DispatchOutcome::NotReserved { error } => Err(error.to_string()),
            DispatchOutcome::NotPersisted { error } => Err(error),
        }
    }
}

impl Model {
    /// Opening the assistant area is passive: no inference or provider request starts.
    pub fn setup_assistant_open(&mut self) {
        self.setup_assistant.open = true;
    }

    /// Close the assistant area and interrupt any in-flight turn. Manual Guide stays usable.
    pub fn setup_assistant_close(&mut self) {
        self.setup_assistant_cancel();
        self.setup_assistant.task = None;
        self.setup_assistant.busy = false;
        self.setup_assistant.active_repair = false;
        self.setup_assistant.open = false;
    }

    /// Explicit return to ordinary manual Guide operation.
    pub fn setup_assistant_use_manual(&mut self) {
        self.setup_assistant_cancel();
        self.setup_assistant.task = None;
        self.setup_assistant.busy = false;
        self.setup_assistant.active_repair = false;
        self.setup_assistant.open = false;
        self.setup_assistant.status_message = self.t("setup.assistant.manual_mode").to_string();
        self.setup_assistant.status_is_error = false;
    }

    pub fn setup_assistant_pending(&self) -> bool {
        self.setup_assistant.busy || self.setup_assistant.task.is_some()
    }

    /// Cancel the in-flight assistant turn without touching manual Guide or settings.
    pub fn setup_assistant_cancel(&mut self) {
        if let Some(task) = &self.setup_assistant.task {
            task.control.cancel();
            self.setup_assistant.busy = true;
            self.setup_assistant.status_message = self.t("setup.assistant.stopping").to_string();
            self.setup_assistant.status_is_error = false;
        } else {
            self.setup_assistant.busy = false;
        }
    }

    /// Current Guide target connection derived from the selected provider chapter or step.
    pub fn setup_assistant_target_connection(&self) -> Option<String> {
        if let Some(chapter_id) = &self.setup_guide.chapter_id {
            let tree = self.provider_guide_tree();
            if let Some(chapter) = tree.find(chapter_id)
                && let Some(connection) = &chapter.connection_id
            {
                return Some(connection.clone());
            }
        }
        if let Some(target) = &self.setup_guide.target {
            if self.provider_connection(target).is_some() {
                return Some(target.clone());
            }
            if let Ok(resolved) = providers::resolve(&self.settings.agent.model_catalog, target) {
                return Some(resolved.connection_id);
            }
        }
        None
    }

    pub fn setup_assistant_target_model(&self) -> Option<String> {
        if let Some(model_id) = &self.setup_guide.chapter_model_id
            && self
                .settings
                .agent
                .model_catalog
                .models
                .iter()
                .any(|model| model.id == *model_id)
        {
            return Some(model_id.clone());
        }
        if let Some(target) = &self.setup_guide.target
            && self
                .settings
                .agent
                .model_catalog
                .models
                .iter()
                .any(|model| model.id == *target)
        {
            return Some(target.clone());
        }
        None
    }

    fn setup_assistant_connection_label(&self, connection_id: &str) -> String {
        self.settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .map(|connection| {
                if let Some(name) = connection
                    .display_name
                    .as_deref()
                    .filter(|name| !name.trim().is_empty())
                {
                    name.to_string()
                } else if let Some(account) = connection
                    .account
                    .as_deref()
                    .filter(|account| !account.trim().is_empty())
                {
                    account.to_string()
                } else {
                    connection.id.clone()
                }
            })
            .unwrap_or_else(|| connection_id.to_string())
    }

    /// Configured, resolvable assistant model candidates, local options first. Remote options
    /// are flagged and always need separate explicit consent before use.
    pub fn setup_assistant_available_models(&self) -> Vec<SetupAssistantModelChoice> {
        let target = self.setup_assistant_target_connection();
        let mut choices: Vec<SetupAssistantModelChoice> = self
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .filter(|model| model.enabled)
            .filter_map(|model| {
                let resolved =
                    providers::resolve(&self.settings.agent.model_catalog, &model.id).ok()?;
                let connection = self
                    .settings
                    .agent
                    .model_catalog
                    .connections
                    .iter()
                    .find(|connection| connection.id == resolved.connection_id)?;
                if !connection.enabled || connection.validate().is_err() {
                    return None;
                }
                if connection.kind != rc_core::providers::ProviderKind::LocalMaxxer
                    && rc_core::providers::normalize_base_url(&connection.base_url).is_err()
                {
                    return None;
                }
                if !matches!(
                    self.credential_availability(connection),
                    rc_runtime::provider_inspection::CredentialAvailability::Configured
                        | rc_runtime::provider_inspection::CredentialAvailability::NotRequired
                ) {
                    return None;
                }
                Some(SetupAssistantModelChoice {
                    model_id: model.id.clone(),
                    connection_id: resolved.connection_id.clone(),
                    connection_label: self
                        .setup_assistant_connection_label(&resolved.connection_id),
                    model_label: model.id.clone(),
                    local: resolved.local,
                    remote: !resolved.local,
                    target: target
                        .as_deref()
                        .is_some_and(|target| target == resolved.connection_id),
                })
            })
            .collect();
        choices.sort_by(|a, b| {
            (!a.local, a.target, &a.connection_id, &a.model_id).cmp(&(
                !b.local,
                b.target,
                &b.connection_id,
                &b.model_id,
            ))
        });
        choices
    }

    fn setup_assistant_choice(&self, model_id: &str) -> Option<SetupAssistantModelChoice> {
        self.setup_assistant_available_models()
            .into_iter()
            .find(|choice| choice.model_id == model_id)
    }

    /// The model currently selected for ordinary chat. This is the original provider the
    /// temporary assistant selection must preserve and return to.
    pub fn setup_assistant_original_model_id(&self) -> Option<String> {
        let model_id = self.chat_session.model.trim();
        if model_id.is_empty() {
            None
        } else {
            Some(model_id.to_string())
        }
    }

    /// The model serving the assistant: explicit temporary selection, otherwise the owner's
    /// existing selected chat model. There is no implicit cloud or paid fallback.
    pub fn setup_assistant_selected_model(&self) -> Option<SetupAssistantModelChoice> {
        if let Some(temporary) = &self.setup_assistant.temporary_model_id
            && let Some(choice) = self.setup_assistant_choice(temporary)
        {
            return Some(choice);
        }
        let original = self.chat_session.model.trim();
        if original.is_empty() {
            None
        } else {
            self.setup_assistant_choice(original)
        }
    }

    pub fn setup_assistant_temporary_help(&self) -> bool {
        self.setup_assistant
            .temporary_model_id
            .as_deref()
            .is_some_and(|temporary| {
                Some(temporary) != self.setup_assistant_original_model_id().as_deref()
            })
    }

    /// Select a temporary assisting provider/model for this session only. No settings or chat
    /// routing fields are changed. Changing model clears previous remote consent.
    pub fn setup_assistant_select_model(&mut self, model_id: &str) -> Result<(), String> {
        if self.setup_assistant_pending() {
            return Err(self.t("setup.assistant.busy").to_string());
        }
        let Some(choice) = self.setup_assistant_choice(model_id) else {
            return Err(self.t("setup.assistant.model_invalid").to_string());
        };
        let original = self.setup_assistant_original_model_id();
        let changed = self
            .setup_assistant_selected_model()
            .is_some_and(|selected| selected.model_id != choice.model_id);
        if changed {
            self.setup_assistant.remote_consent = false;
            self.setup_assistant.consent_model_id = None;
        }
        if original.as_deref() == Some(model_id) {
            self.setup_assistant.temporary_model_id = None;
        } else {
            self.setup_assistant.temporary_model_id = Some(model_id.to_string());
        }
        Ok(())
    }

    pub fn setup_assistant_remote_consent_active(&self) -> bool {
        let Some(selected) = self.setup_assistant_selected_model() else {
            return false;
        };
        !selected.local
            && self.setup_assistant.remote_consent
            && self.setup_assistant.consent_model_id.as_deref() == Some(selected.model_id.as_str())
    }

    pub fn setup_assistant_set_remote_consent(&mut self, consent: bool) {
        if consent
            && let Some(selected) = self.setup_assistant_selected_model()
            && selected.remote
        {
            self.setup_assistant.remote_consent = true;
            self.setup_assistant.consent_model_id = Some(selected.model_id);
            return;
        }
        self.setup_assistant.remote_consent = false;
        self.setup_assistant.consent_model_id = None;
    }

    /// Permissions requested by the assistant's clear, temporary, least-scope grant.
    pub fn setup_assistant_required_permissions(&self) -> Vec<AgentToolPermission> {
        if self.setup_assistant_target_connection().is_some() {
            TEMPORARY_GRANT_PERMISSIONS.to_vec()
        } else {
            vec![AgentToolPermission::SetupGuideInspect]
        }
    }

    /// Permissions required to prepare a typed repair proposal for the current target
    /// connection: the existing read-only diagnostics plus the independent repair permission.
    pub fn setup_assistant_repair_required_permissions(&self) -> Vec<AgentToolPermission> {
        let mut permissions = TEMPORARY_GRANT_PERMISSIONS.to_vec();
        permissions.push(AgentToolPermission::ProviderRepairPropose);
        permissions
    }

    /// True when the current target has the independent `provider.repair.propose` permission and
    /// the read-only diagnostics it needs, all scoped to the assistant identity and connection.
    pub fn setup_assistant_repair_permissions_satisfied(&self) -> bool {
        let Some(target) = self.setup_assistant_target_connection() else {
            return false;
        };
        let now = now_seconds();
        self.setup_assistant_repair_required_permissions()
            .into_iter()
            .all(|permission| {
                self.agent_tool_permissions.is_granted_for(
                    SETUP_ASSISTANT_AGENT_ID,
                    permission,
                    Some(&target),
                    now,
                )
            })
    }

    /// Deterministic conversational repair intent detection (English, Czech, Arabic). Explicit
    /// UI actions pass the repair flag directly; a conversational request still needs the
    /// granted permission and never approves/applies anything.
    pub fn setup_assistant_repair_intent(&self, text: &str) -> bool {
        let normalized = text.trim().to_lowercase();
        if normalized.is_empty() {
            return false;
        }
        const PHRASES: &[&str] = &[
            "prepare a repair",
            "prepare repair",
            "show me what you would change",
            "help me correct",
            "correct this configuration",
            "can you fix",
            "could you fix",
            "fix the problem",
            "fix this problem",
            "help me fix",
            "repair this",
            "propose a repair",
            "suggest a repair",
            "připrav opravu",
            "připravit opravu",
            "můžeš to opravit",
            "můžeš opravit",
            "pomoz opravit",
            "pomoz mi opravit",
            "oprav tuto konfiguraci",
            "co bys změnil",
            "navrhni opravu",
            "أعد إصلاح",
            "جهز إصلاح",
            "جهّز إصلاح",
            "أصلح هذا",
            "أصلح المشكلة",
            "ما الذي ستغيره",
            "ساعدني في تصحيح",
            "صحح هذا",
            "اقترح إصلاح",
        ];
        PHRASES.iter().any(|phrase| normalized.contains(phrase))
    }

    /// Request the missing repair permission only, unless the read-only diagnostics are also
    /// missing; the new grant is always assistant- and connection-scoped, expires after one
    /// hour and never widens or extends an existing grant.
    pub fn setup_assistant_grant_repair_access(&mut self) -> Result<String, &'static str> {
        let Some(target) = self.setup_assistant_target_connection() else {
            return Err("setup.assistant.repair.no_target");
        };
        let now = now_seconds();
        let required = self.setup_assistant_repair_required_permissions();
        if self.setup_assistant_repair_permissions_satisfied()
            && let Some(grant) = self
                .agent_tool_permissions
                .snapshot()
                .into_iter()
                .find(|grant| {
                    grant.allows_agent(SETUP_ASSISTANT_AGENT_ID)
                        && grant.is_active(now)
                        // With a split read-only + repair grant the repair permission lives in
                        // its own existing grant; reuse it instead of creating a duplicate.
                        && (required
                            .iter()
                            .all(|permission| grant.covers(*permission, Some(&target), now))
                            || grant.covers(
                                AgentToolPermission::ProviderRepairPropose,
                                Some(&target),
                                now,
                            ))
                })
        {
            self.setup_assistant.repair_permission_prompt = false;
            self.setup_assistant.repair_declined = false;
            return Ok(grant.id);
        }
        let missing: Vec<AgentToolPermission> = required
            .into_iter()
            .filter(|permission| {
                !self.agent_tool_permissions.is_granted_for(
                    SETUP_ASSISTANT_AGENT_ID,
                    *permission,
                    Some(&target),
                    now,
                )
            })
            .collect();
        let permissions = if missing.is_empty() {
            vec![AgentToolPermission::ProviderRepairPropose]
        } else {
            missing
        };
        let request = AgentToolGrantRequest {
            permissions,
            connections: vec![target],
            any_connection: false,
            agents: vec![SETUP_ASSISTANT_AGENT_ID.to_string()],
            any_agent: false,
            expires: Some(now + ASSISTANT_TEMPORARY_GRANT_SECONDS),
            label: self.t("setup.assistant.repair.grant_label").to_string(),
        };
        let id = self.grant_agent_tool_scope(&request)?;
        self.setup_assistant.repair_permission_prompt = false;
        self.setup_assistant.repair_declined = false;
        self.setup_assistant.status_message = self
            .t("setup.assistant.repair.permission.granted")
            .to_string();
        self.setup_assistant.status_is_error = false;
        Ok(id)
    }

    /// Owner declines repair preparation for now. Read-only help and the manual Guide remain
    /// fully usable; an explicit Allow action later clears the declined state.
    pub fn setup_assistant_decline_repair_access(&mut self) {
        self.setup_assistant.repair_permission_prompt = false;
        self.setup_assistant.repair_declined = true;
        self.setup_assistant.status_message =
            self.t("setup.assistant.repair.declined_status").to_string();
        self.setup_assistant.status_is_error = false;
    }

    /// Continue with manual assistance without granting repair preparation or marking a
    /// permanent decline.
    pub fn setup_assistant_continue_manual_repair(&mut self) {
        self.setup_assistant.repair_permission_prompt = false;
        self.setup_assistant.status_message =
            self.t("setup.assistant.repair.manual_status").to_string();
        self.setup_assistant.status_is_error = false;
    }

    /// Open the existing owner-controlled permission settings for detailed scope management.
    pub fn setup_assistant_open_permission_settings(&mut self) {
        self.open_options_on(super::dialogs::OptionsTab::Security);
    }

    pub fn setup_assistant_permissions_satisfied(&self) -> bool {
        let target = self.setup_assistant_target_connection();
        self.setup_assistant_required_permissions()
            .into_iter()
            .all(|permission| {
                self.agent_tool_permissions.is_granted_for(
                    SETUP_ASSISTANT_AGENT_ID,
                    permission,
                    target.as_deref(),
                    now_seconds(),
                )
            })
    }

    /// Assistant grants visible to the owner in the assistant panel (active, non-revoked).
    pub fn setup_assistant_access_grants(&self) -> Vec<AgentToolGrant> {
        let now = now_seconds();
        self.agent_tool_permissions
            .snapshot()
            .into_iter()
            .filter(|grant| grant.allows_agent(SETUP_ASSISTANT_AGENT_ID))
            .filter(|grant| grant.is_active(now))
            .collect()
    }

    /// Reuse a valid existing assistant grant when it covers the current task; otherwise create
    /// one explicit temporary connection-scoped grant for the assistant identity only.
    pub fn setup_assistant_grant_access(&mut self) -> Result<String, &'static str> {
        let target = self.setup_assistant_target_connection();
        let now = now_seconds();
        if self.setup_assistant_permissions_satisfied()
            && let Some(grant) = self
                .agent_tool_permissions
                .snapshot()
                .into_iter()
                .find(|grant| {
                    grant.allows_agent(SETUP_ASSISTANT_AGENT_ID)
                        && grant.is_active(now)
                        && self
                            .setup_assistant_required_permissions()
                            .iter()
                            .all(|permission| grant.covers(*permission, target.as_deref(), now))
                })
        {
            return Ok(grant.id);
        }
        let permissions = self.setup_assistant_required_permissions();
        let request = AgentToolGrantRequest {
            permissions,
            connections: target.iter().cloned().collect(),
            any_connection: target.is_none(),
            agents: vec![SETUP_ASSISTANT_AGENT_ID.to_string()],
            any_agent: false,
            expires: Some(now + ASSISTANT_TEMPORARY_GRANT_SECONDS),
            label: self.t("setup.assistant.grant.label").to_string(),
        };
        self.grant_agent_tool_scope(&request)
    }

    /// Revoke every non-revoked grant belonging to the assistant identity and stop a pending
    /// turn so a revoked grant can never be used by waiting work.
    pub fn setup_assistant_revoke_access(&mut self) -> usize {
        let ids: Vec<String> = self
            .agent_tool_permissions
            .snapshot()
            .into_iter()
            .filter(|grant| grant.allows_agent(SETUP_ASSISTANT_AGENT_ID) && !grant.revoked)
            .map(|grant| grant.id)
            .collect();
        let mut revoked = 0;
        for id in ids {
            if self.revoke_agent_tool_grant(&id) {
                revoked += 1;
            }
        }
        if revoked > 0 && self.setup_assistant_pending() {
            self.setup_assistant_cancel();
        }
        revoked
    }

    fn setup_assistant_provider_reason(&self, model_id: &str) -> Option<&'static str> {
        let catalogue = &self.settings.agent.model_catalog;
        let resolved = providers::resolve(catalogue, model_id).ok()?;
        let connection = catalogue
            .connections
            .iter()
            .find(|connection| connection.id == resolved.connection_id)?;
        if !connection.enabled {
            return Some("setup.assistant.unavailable.provider");
        }
        if connection.validate().is_err()
            || (connection.kind != rc_core::providers::ProviderKind::LocalMaxxer
                && rc_core::providers::normalize_base_url(&connection.base_url).is_err())
        {
            return Some("setup.assistant.unavailable.provider");
        }
        let availability = self.credential_availability(connection);
        if !matches!(
            availability,
            rc_runtime::provider_inspection::CredentialAvailability::Configured
                | rc_runtime::provider_inspection::CredentialAvailability::NotRequired
        ) {
            return Some("setup.assistant.unavailable.provider");
        }
        None
    }

    fn setup_assistant_original_available(&self, model_id: &str) -> bool {
        self.setup_assistant_choice(model_id).is_some()
            && self.setup_assistant_provider_reason(model_id).is_none()
            && self
                .provider_diagnosis_optional(model_id)
                .is_none_or(|diagnosis| diagnosis.first_blocker.is_none())
    }

    fn provider_diagnosis_optional(
        &self,
        model_id: &str,
    ) -> Option<rc_runtime::provider_diagnostics::ProviderDiagnosis> {
        let resolved = providers::resolve(&self.settings.agent.model_catalog, model_id).ok()?;
        self.provider_diagnosis(&resolved.connection_id, Some(model_id))
            .ok()
    }

    /// Explicit return from temporary help to the original selected provider. The original
    /// provider is revalidated first; if it is still unavailable the temporary selection stays
    /// unchanged and the user can continue manually.
    pub fn setup_assistant_return_to_original(&mut self) -> Result<(), &'static str> {
        if self.setup_assistant.temporary_model_id.is_none() {
            return Ok(());
        }
        let Some(original) = self.setup_assistant_original_model_id() else {
            return Err("setup.assistant.return.no_original");
        };
        if !self.setup_assistant_original_available(&original) {
            return Err("setup.assistant.return.unavailable");
        }
        self.setup_assistant.temporary_model_id = None;
        self.setup_assistant.remote_consent = false;
        self.setup_assistant.consent_model_id = None;
        self.setup_assistant.status_message = self
            .tf("setup.assistant.returned", &[("model", original.as_str())])
            .to_string();
        self.setup_assistant.status_is_error = false;
        Ok(())
    }

    fn setup_assistant_guide_context(&self) -> (String, String, String, Option<String>) {
        if let Some(chapter_id) = &self.setup_guide.chapter_id {
            let tree = self.provider_guide_tree();
            if let Some(chapter) = tree.find(chapter_id) {
                let title = chapter
                    .title_key
                    .as_deref()
                    .map(|key| self.t(key).to_string())
                    .filter(|title| !title.is_empty())
                    .unwrap_or_else(|| chapter.title.clone());
                let help = chapter
                    .description_key
                    .as_deref()
                    .map(|key| self.t(key).to_string())
                    .filter(|help| !help.is_empty())
                    .unwrap_or_else(|| chapter.description.clone());
                let step = chapter
                    .step_id
                    .clone()
                    .unwrap_or_else(|| chapter.id.clone());
                return (step, title, help, Some(chapter.id.clone()));
            }
        }
        let step = self.setup_guide.step_id.clone();
        let definition = rc_runtime::configuration::find_step(&step);
        let title = definition
            .map(|definition| self.t(definition.title_key).to_string())
            .unwrap_or_else(|| step.clone());
        let help = definition
            .map(|definition| self.t(definition.help_key).to_string())
            .unwrap_or_default();
        (step, title, help, None)
    }

    pub fn setup_assistant_context_snapshot(&self) -> SetupAssistantContext {
        let (mut step_id, mut guide_title, mut guide_help, chapter_id) =
            self.setup_assistant_guide_context();
        // Provider chapter descriptions can contain the configured endpoint (including URL
        // credentials or query tokens). Scrub those before the context reaches a model or the
        // owner-facing assistant panel.
        step_id = rc_runtime::agent_provider_tools::scrub_urls(&step_id);
        guide_title = rc_runtime::agent_provider_tools::scrub_urls(&guide_title);
        guide_help = rc_runtime::agent_provider_tools::scrub_urls(&guide_help);
        let target_connection = self.setup_assistant_target_connection();
        let target_model = self.setup_assistant_target_model();
        let mut diagnosis_status = None;
        let mut diagnosis_summary = None;
        let mut diagnosis_blocker = None;
        if let Some(connection_id) = &target_connection
            && let Ok(diagnosis) = self.provider_diagnosis(connection_id, target_model.as_deref())
        {
            diagnosis_status = Some(if diagnosis.first_blocker.is_some() {
                "blocked".into()
            } else {
                "ready".into()
            });
            let mut summary = self.t(&diagnosis.summary_key).to_string();
            if let Some(detail) = &diagnosis.summary_detail
                && !detail.trim().is_empty()
            {
                summary.push_str(": ");
                summary.push_str(detail);
            }
            diagnosis_summary = Some(rc_runtime::agent_provider_tools::scrub_urls(&summary));
            diagnosis_blocker = diagnosis.first_blocker.clone();
        }
        let selected = self.setup_assistant_selected_model();
        SetupAssistantContext {
            step_id,
            chapter_id,
            guide_title,
            guide_help,
            target_connection_id: target_connection,
            target_model_id: target_model,
            diagnosis_status,
            diagnosis_summary,
            diagnosis_blocker,
            assisting_connection_id: selected.as_ref().map(|choice| choice.connection_id.clone()),
            assisting_model_id: selected.as_ref().map(|choice| choice.model_id.clone()),
            temporary_help: self.setup_assistant_temporary_help(),
        }
    }

    fn setup_assistant_history(&self) -> Vec<AssistantHistoryItem> {
        self.setup_assistant
            .messages
            .iter()
            .map(|message| AssistantHistoryItem {
                role: match message.role {
                    SetupAssistantRole::User => AssistantHistoryRole::User,
                    SetupAssistantRole::Assistant => AssistantHistoryRole::Assistant,
                },
                text: message.text.clone(),
            })
            .collect()
    }

    fn setup_assistant_push_reply(
        &mut self,
        text: String,
        deterministic: bool,
        evidence: Vec<AssistantToolEvidence>,
        is_error: bool,
    ) {
        self.setup_assistant.messages.push(SetupAssistantMessage {
            role: SetupAssistantRole::Assistant,
            text,
            evidence,
            deterministic,
        });
        self.setup_assistant.status_is_error = is_error;
    }

    pub fn setup_assistant_ask(&mut self, text: &str) -> bool {
        self.setup_assistant.input = text.to_string();
        self.setup_assistant_send()
    }

    /// Explicit owner action: prepare a repair for the current Guide target. It uses the same
    /// authorized repair workflow as a conversational repair request; it never approves,
    /// applies or changes configuration by itself.
    pub fn setup_assistant_prepare_repair(&mut self) -> bool {
        if self.setup_assistant_pending() {
            return false;
        }
        let prompt = self.t("setup.assistant.repair.prompt").to_string();
        self.setup_assistant.input = prompt;
        self.setup_assistant_send_internal(true)
    }

    fn setup_assistant_repair_permission_reply(&self) -> String {
        let target = self
            .setup_assistant_target_connection()
            .unwrap_or_else(|| self.t("setup.guide.context.none").to_string());
        let summary = self
            .setup_assistant_context_snapshot()
            .diagnosis_summary
            .filter(|summary| !summary.trim().is_empty());
        match summary {
            Some(summary) => self
                .tf(
                    "setup.assistant.repair.permission.reply",
                    &[
                        ("connection", target.as_str()),
                        ("summary", summary.as_str()),
                    ],
                )
                .to_string(),
            None => self
                .tf(
                    "setup.assistant.repair.permission.reply_plain",
                    &[("connection", target.as_str())],
                )
                .to_string(),
        }
    }

    /// Explicitly send the typed question. Only this method starts assistant inference; opening
    /// or navigating Setup Guide never does.
    pub fn setup_assistant_send(&mut self) -> bool {
        self.setup_assistant_send_internal(false)
    }

    fn setup_assistant_send_internal(&mut self, explicit_repair: bool) -> bool {
        if self.setup_assistant_pending() {
            return false;
        }
        let question = self.setup_assistant.input.trim().to_string();
        if question.is_empty() {
            return false;
        }
        let repair_requested = explicit_repair || self.setup_assistant_repair_intent(&question);
        let history = self.setup_assistant_history();
        self.setup_assistant.messages.push(SetupAssistantMessage {
            role: SetupAssistantRole::User,
            text: question.clone(),
            evidence: Vec::new(),
            deterministic: false,
        });
        self.setup_assistant.input.clear();
        self.setup_assistant.status_message.clear();
        self.setup_assistant.status_is_error = false;

        let available = self.setup_assistant_available_models();
        let Some(selected) = self.setup_assistant_selected_model() else {
            let key = if available.is_empty() {
                "setup.assistant.unavailable.no_provider"
            } else {
                "setup.assistant.unavailable.choose_provider"
            };
            let reply = self.t(key).to_string();
            self.setup_assistant_push_reply(reply, true, Vec::new(), false);
            return true;
        };
        if repair_requested {
            if self.setup_assistant_target_connection().is_none() {
                let reply = self.t("setup.assistant.repair.no_target").to_string();
                self.setup_assistant_push_reply(reply, true, Vec::new(), false);
                return true;
            }
            if !self.setup_assistant_repair_permissions_satisfied() {
                if self.setup_assistant.repair_declined {
                    let reply = self.t("setup.assistant.repair.declined_reply").to_string();
                    self.setup_assistant_push_reply(reply, true, Vec::new(), false);
                    return true;
                }
                self.setup_assistant.repair_permission_prompt = true;
                let reply = self.setup_assistant_repair_permission_reply();
                self.setup_assistant_push_reply(reply, true, Vec::new(), false);
                return true;
            }
            self.setup_assistant.repair_permission_prompt = false;
        } else if !self.setup_assistant_permissions_satisfied() {
            let reply = self.t("setup.assistant.denied.permission").to_string();
            self.setup_assistant_push_reply(reply, true, Vec::new(), false);
            return true;
        }
        if selected.remote && !self.setup_assistant_remote_consent_active() {
            let reply = self
                .t("setup.assistant.remote_consent_required")
                .to_string();
            self.setup_assistant_push_reply(reply, true, Vec::new(), false);
            return true;
        }
        if let Some(reason) = self.setup_assistant_provider_reason(&selected.model_id) {
            let reply = self.t(reason).to_string();
            self.setup_assistant_push_reply(reply, true, Vec::new(), false);
            return true;
        }
        let catalogue = self.settings.agent.model_catalog.clone();
        let profile = catalogue
            .models
            .iter()
            .find(|model| model.id == selected.model_id)
            .cloned();
        let Some(profile) = profile else {
            let reply = self.t("setup.assistant.unavailable.provider").to_string();
            self.setup_assistant_push_reply(reply, true, Vec::new(), false);
            return true;
        };
        let Some(connection) = catalogue
            .connections
            .iter()
            .find(|connection| connection.id == selected.connection_id)
            .cloned()
        else {
            let reply = self.t("setup.assistant.unavailable.provider").to_string();
            self.setup_assistant_push_reply(reply, true, Vec::new(), false);
            return true;
        };
        let credentials = self.provider_credentials(std::slice::from_ref(&connection));
        let proxy = self.settings.proxy.clone();
        let window_tokens = profile.effective_context_tokens().unwrap_or(2048).max(1024);
        let max_output_tokens = (window_tokens / 4).clamp(128, 512);
        let limits = SetupAssistantLimits {
            window_tokens,
            max_output_tokens,
        };
        let repair_workflow =
            repair_requested && self.setup_assistant_repair_permissions_satisfied();
        let context_snapshot = self.setup_assistant_context_snapshot();
        let request = SetupAssistantRequest {
            user_message: question,
            history,
            context: context_snapshot,
            language: self.settings.language.clone(),
            level: self.setup_guide.level,
            limits,
            repair_workflow,
        };
        let staging = AgentProposalRegistry::new();
        let mut tool_context = self.provider_tool_context();
        tool_context.agent_id = SETUP_ASSISTANT_AGENT_ID.to_string();
        tool_context.model_id = selected.model_id.clone();
        // The worker never writes to the profile's proposal registry directly: it stages the
        // authorized typed proposals, and only an accepted, non-cancelled turn publishes them.
        tool_context.proposal_registry = Some(staging.clone());
        tool_context.now = now_seconds();
        let ledger = match self.load_quota_ledger() {
            Ok(ledger) => ledger,
            Err(_) => {
                let reply = self.t("setup.assistant.unavailable.provider").to_string();
                self.setup_assistant_push_reply(reply, true, Vec::new(), false);
                return true;
            }
        };
        let timeout_seconds = connection.timeout_seconds.unwrap_or(30).clamp(5, 60);
        let generation_timeout_seconds = connection
            .generation_timeout_seconds
            .unwrap_or(60)
            .clamp(10, 120);
        let backend = LlmBackend {
            timeout: Some(std::time::Duration::from_secs(timeout_seconds)),
            generation_timeout: Some(std::time::Duration::from_secs(generation_timeout_seconds)),
            proxy,
            credentials,
            ..LlmBackend::default()
        };
        let dispatcher = Dispatcher::new(backend);
        let allow_remote = selected.remote && self.setup_assistant_remote_consent_active();
        let (sender, receiver) = mpsc::channel();
        let control = StreamControl::default();
        let worker_control = control.clone();
        let model_id = selected.model_id.clone();
        let now = chrono::Local::now().timestamp();
        std::thread::spawn(move || {
            let mut adapter = AssistantModelAdapter {
                dispatcher,
                catalogue,
                ledger,
                model_id,
                max_output_tokens,
                allow_remote,
                now,
                request_counter: 0,
            };
            let result = rc_runtime::setup_assistant::run_turn(
                &request,
                &tool_context,
                &worker_control,
                &mut adapter,
            );
            let _ = sender.send(result);
        });
        self.setup_assistant.task = Some(SetupAssistantTask {
            control,
            receiver: Mutex::new(receiver),
            staging,
        });
        self.setup_assistant.busy = true;
        self.setup_assistant.active_model_id = Some(selected.model_id);
        self.setup_assistant.active_connection_id = Some(selected.connection_id);
        self.setup_assistant.active_temporary = self.setup_assistant_temporary_help();
        self.setup_assistant.active_repair = repair_workflow;
        true
    }

    fn setup_assistant_publish_staged_proposals(
        &mut self,
        task: &SetupAssistantTask,
        turn: &SetupAssistantTurn,
    ) {
        // Revalidate every staged proposal against the live grant, connection/model fingerprint,
        // credential generation and baseline right before it becomes owner-actionable. A stale,
        // revoked or withheld result never enters the profile registry.
        let mut publishable = Vec::new();
        for stored in task.staging.snapshot() {
            if self.review_agent_repair_proposal(&stored.proposal).is_ok() {
                publishable.push(stored.proposal);
            }
        }
        let now = chrono::Local::now().timestamp();
        for proposal in publishable {
            let id = proposal.proposal.id.clone();
            if self.agent_proposal_registry.publish(proposal, now)
                && !self.setup_assistant.proposal_ids.contains(&id)
            {
                self.setup_assistant.proposal_ids.push(id);
            }
        }
        // Keep referenced ids even when publication was withheld/stale so the panel can show an
        // honest stale/unknown explanation instead of silently ignoring the model's answer.
        for id in &turn.proposal_ids {
            if !self.setup_assistant.proposal_ids.contains(id) {
                self.setup_assistant.proposal_ids.push(id.clone());
            }
        }
    }

    /// Poll the assistant worker without blocking the UI. Returns true while a turn is pending
    /// (so the application schedules a repaint).
    pub fn poll_setup_assistant(&mut self) -> bool {
        let finished = {
            let Some(task) = &self.setup_assistant.task else {
                return false;
            };
            match task.receiver.lock() {
                Ok(receiver) => match receiver.try_recv() {
                    Ok(result) => Some(result),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => Some(Err(SetupAssistantError::Model(
                        "assistant worker stopped".into(),
                    ))),
                },
                Err(_) => Some(Err(SetupAssistantError::Model(
                    "assistant worker unavailable".into(),
                ))),
            }
        };
        let Some(result) = finished else {
            return true;
        };
        let Some(task) = self.setup_assistant.task.take() else {
            return false;
        };
        self.setup_assistant.busy = false;
        self.setup_assistant.active_repair = false;
        self.drain_chat_audit();
        // A cancelled turn discards its staged proposals and any late worker answer, even if a
        // worker finished computing before observing the cancellation.
        if task.control.is_cancelled() {
            let reply = self.t("setup.assistant.cancelled").to_string();
            self.setup_assistant_push_reply(reply, true, Vec::new(), false);
            return false;
        }
        match result {
            Ok(turn) => {
                self.setup_assistant_publish_staged_proposals(&task, &turn);
                self.setup_assistant.last_stats = Some(turn.stats);
                let text = if turn.answer.trim().is_empty() {
                    self.t("setup.assistant.empty_answer").to_string()
                } else {
                    turn.answer
                };
                let is_empty_fallback = self.setup_assistant.last_stats.is_some()
                    && text == self.t("setup.assistant.empty_answer");
                self.setup_assistant_push_reply(text, is_empty_fallback, turn.evidence, false);
            }
            Err(SetupAssistantError::Cancelled) => {
                let reply = self.t("setup.assistant.cancelled").to_string();
                self.setup_assistant_push_reply(reply, true, Vec::new(), false);
            }
            Err(SetupAssistantError::ContextTooSmall) => {
                let reply = self.t("setup.assistant.context_too_small").to_string();
                self.setup_assistant_push_reply(reply, true, Vec::new(), true);
            }
            Err(SetupAssistantError::ToolRoundsExceeded) => {
                let reply = self.t("setup.assistant.tool_limit").to_string();
                self.setup_assistant_push_reply(reply, true, Vec::new(), true);
            }
            Err(SetupAssistantError::Model(_)) => {
                let reply = self.t("setup.assistant.error").to_string();
                self.setup_assistant_push_reply(reply, true, Vec::new(), true);
                self.setup_assistant.status_message =
                    self.t("setup.assistant.status.error").to_string();
                self.setup_assistant.status_is_error = true;
            }
        }
        false
    }

    /// Runtime-held proposals shown as contextual cards in the Setup Guide assistant panel:
    /// ids prepared/referenced in this panel session plus any proposal for the current target
    /// connection, newest first. The Security page reads the same registry and states.
    pub fn setup_assistant_proposals(&self) -> Vec<SetupAssistantProposalCard> {
        let target = self.setup_assistant_target_connection();
        let mut ordered: Vec<String> = Vec::new();
        for id in self.setup_assistant.proposal_ids.iter().rev() {
            if !ordered.contains(id) {
                ordered.push(id.clone());
            }
        }
        let mut registry_proposals = self.agent_repair_proposals();
        registry_proposals.sort_by(|left, right| {
            right
                .proposal
                .binding
                .created_at
                .cmp(&left.proposal.binding.created_at)
                .then_with(|| right.proposal.proposal.id.cmp(&left.proposal.proposal.id))
        });
        for stored in registry_proposals {
            if target.as_deref() == Some(stored.proposal.binding.connection_id.as_str())
                && !ordered.contains(&stored.proposal.proposal.id)
            {
                ordered.push(stored.proposal.proposal.id.clone());
            }
        }
        ordered
            .into_iter()
            .take(8)
            .map(|id| SetupAssistantProposalCard {
                stored: self.agent_proposal_registry.get(&id),
                id,
            })
            .collect()
    }

    /// Recommended pending proposal id for the contextual cards: the first pending
    /// configuration patch, otherwise the first pending recommendation.
    pub fn setup_assistant_recommended_proposal_id(&self) -> Option<String> {
        let cards = self.setup_assistant_proposals();
        let pending: Vec<&SetupAssistantProposalCard> = cards
            .iter()
            .filter(|card| {
                card.stored.as_ref().is_some_and(|stored| {
                    stored.state == rc_runtime::agent_provider_tools::AgentProposalState::Pending
                })
            })
            .collect();
        pending
            .iter()
            .find(|card| {
                card.stored
                    .as_ref()
                    .is_some_and(|stored| stored.proposal.proposal.config_patch.is_some())
            })
            .or_else(|| pending.first())
            .map(|card| card.id.clone())
    }

    /// Explicit owner action offered after an applied configuration repair: start the existing
    /// metadata-only verification for the connection through the normal policy/resource owner.
    /// Nothing is started automatically and inference is never used here.
    pub fn setup_assistant_verify_connection_metadata(
        &mut self,
        connection_id: &str,
        model_id: Option<&str>,
    ) -> Result<(), String> {
        self.start_provider_verification(
            connection_id,
            model_id,
            rc_runtime::provider_verification::VerificationScope::metadata_only(),
            false,
        )
    }

    /// Summary for the temporary-help banner: `(assisting_label, target_label)`.
    pub fn setup_assistant_temporary_help_labels(&self) -> Option<(String, String)> {
        if !self.setup_assistant_temporary_help() {
            return None;
        }
        let selected = self.setup_assistant_selected_model()?;
        let target = self
            .setup_assistant_target_connection()
            .map(|id| format!("{} ({id})", self.setup_assistant_connection_label(&id)))
            .unwrap_or_else(|| self.t("setup.guide.context.none").to_string());
        let assisting = format!("{} ({})", selected.connection_label, selected.model_id);
        Some((assisting, target))
    }

    /// Localized manual destination label for the deterministic fallback path.
    pub fn setup_assistant_manual_destination(&self) -> String {
        let context = self.setup_assistant_context_snapshot();
        if context.guide_title.trim().is_empty() {
            self.t("setup.assistant.manual_open_current").to_string()
        } else {
            context.guide_title
        }
    }
}

fn now_seconds() -> i64 {
    chrono::Local::now().timestamp()
}
