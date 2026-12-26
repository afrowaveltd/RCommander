//! What happens between "the provider the route picked is not running" and an answer (Phase 43.1).
//!
//! The owner's complaint was not that a local engine was stopped. It was that asking a question
//! produced an error they could not explain, that the question had to be typed again, and that the
//! only way to find out what went wrong was to open Settings and read the routing page.
//!
//! So this module holds three rules:
//!
//! * **The question is kept, not the input box.** A turn is frozen at the moment it fails — its text,
//!   its placement and what it already tried — and the retry re-sends *that*, never whatever happens
//!   to be in the draft. The owner may edit freely while a service starts.
//! * **Recovery is demand-driven and generic.** Nothing starts because RCommander started. A failed
//!   request asks for its own engine through the existing reviewed-start machinery, and the same code
//!   path serves every local engine: an engine is identified, started, waited for and verified by
//!   `rc_runtime::local_service`, never by a second implementation here.
//! * **A fallback is local or it is a decision.** When the configured provider cannot serve, the next
//!   candidate in the owner's own route is tried — but only another on-device model. Falling back to a
//!   paid or remote provider is a disclosure and a cost, so it is offered as a choice, never taken.
//!
//! What is deliberately absent: no timer, no background polling, no retry loop. Every attempt is the
//! consequence of a request that is already waiting, and the request is attempted at most once per
//! provider.

use super::local_service::{PendingRestart, ServiceFailure};
use super::{CommandOutcome, Model};
use rc_core::ai_configuration::ChatPreference;
use rc_core::generation::GenerationBinding;
use rc_core::handover::{
    Budget, CandidateRoute, DestinationAuthorization, DestinationPolicy, HandoverOutcome,
    HandoverRequest, Organization, RouteCost, RouteKey, Selection, TurnRequirements, WaitReason,
    WriteOutcome, handover,
};
use rc_core::handover_queue::{HandoverQueueStore, QueueBinding, QueueSelection, QueuedHandover};
use rc_core::providers::ProviderKind;
use std::collections::HashMap;

/// How the owner wants chat to choose a model, independently of saved route priorities.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ModelSelection {
    /// The configured route decides, in the owner's own order.
    #[default]
    Automatic,
    /// This model answers when it can, and an authorized alternative may answer when it cannot.
    Prefer(String),
    /// Only this model. If it cannot answer, nothing else does.
    Only(String),
}

impl ModelSelection {
    /// The model this selection names, if it names one.
    pub fn named(&self) -> Option<&str> {
        match self {
            ModelSelection::Automatic => None,
            ModelSelection::Prefer(id) | ModelSelection::Only(id) => Some(id),
        }
    }

    /// True when a fallback to another model is allowed under this selection.
    pub fn allows_fallback(&self) -> bool {
        !matches!(self, ModelSelection::Only(_))
    }
}

/// One provider a turn was sent to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    /// The catalogue model id.
    pub model: String,
    /// The connection it resolves through.
    pub connection: String,
    /// The engine's own label, for the sentence the owner reads.
    pub engine: &'static str,
    /// Whether inference would run on this machine.
    pub local: bool,
    /// Exact endpoint and model, captured when the candidate was chosen.
    pub binding: Option<GenerationBinding>,
}

impl Attempt {
    /// The provider's name as a person reads it.
    pub fn label(&self) -> String {
        self.engine.to_string()
    }
}

/// Where a recovery has got to.
///
/// The stages are separate because they need different sentences and different patience: checking is
/// instant, loading a Strata profile is not, and "waiting for the owner" is not progress at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryStage {
    /// The service was not answering and its exact start command is being derived.
    Planning,
    /// The reviewed command is on screen.
    AwaitingApproval,
    /// The engine is running and being watched for readiness.
    Starting,
    /// The engine answered and the request is being sent again.
    Resuming,
    /// This provider could not serve; the next one is being considered.
    FallingBack,
    /// Nothing further can be tried automatically.
    Unavailable,
    /// The owner stopped the turn.
    Cancelled,
}

impl RecoveryStage {
    /// Localisation key for the stage.
    pub fn key(self) -> &'static str {
        match self {
            RecoveryStage::Planning => "recovery.stage.planning",
            RecoveryStage::AwaitingApproval => "recovery.stage.approval",
            RecoveryStage::Starting => "recovery.stage.starting",
            RecoveryStage::Resuming => "recovery.stage.resuming",
            RecoveryStage::FallingBack => "recovery.stage.falling_back",
            RecoveryStage::Unavailable => "recovery.stage.unavailable",
            RecoveryStage::Cancelled => "recovery.stage.cancelled",
        }
    }

    /// True while the application is still doing something about it.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            RecoveryStage::Planning
                | RecoveryStage::AwaitingApproval
                | RecoveryStage::Starting
                | RecoveryStage::Resuming
                | RecoveryStage::FallingBack
        )
    }
}

/// What became of one provider during this recovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttemptOutcome {
    /// The provider failed the request that is being recovered.
    Failed,
    /// It was started and the request was sent to it again.
    Started,
    /// Its start failed.
    StartFailed,
    /// It was tried again after a start and failed again.
    StillFailed,
    /// It was not tried, with the stated reason.
    Skipped(&'static str),
}

/// One provider, and what happened to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryStep {
    pub attempt: Attempt,
    pub outcome: AttemptOutcome,
}

/// A recovery in progress, and the request it is recovering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatRecovery {
    /// The frozen request. Immutable for the life of the recovery.
    pub request: PendingRestart,
    /// The provider that failed first, which is the one the owner's route preferred.
    pub preferred: Attempt,
    /// The provider being tried now.
    pub current: Attempt,
    pub stage: RecoveryStage,
    /// Bounded, application-owned evidence for the last step (never a whole response body).
    pub evidence: Option<String>,
    /// Every provider considered, in the order it was considered.
    pub steps: Vec<RecoveryStep>,
    /// The models to offer when nothing can be tried automatically.
    pub alternatives: Vec<Attempt>,
    /// True once the frozen request has been sent to `current`, so a second failure from the same
    /// provider means "this one cannot serve" rather than "this one was not running".
    pub resumed_once: bool,
}

impl ChatRecovery {
    /// True when the provider that answered is not the one the route preferred.
    pub fn left_the_preferred_provider(&self) -> bool {
        self.current.model != self.preferred.model
    }
}

/// One entry of the model selector, built from the catalogue rather than from a list of guesses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectableModel {
    /// The catalogue model id.
    pub model: String,
    /// Name used in inference requests.
    pub name: String,
    /// Full binding label, including the provider and locality.
    pub label: String,
    /// Exact provider and model, when the connection can be resolved.
    pub binding: Option<GenerationBinding>,
    /// The connection whose models appear together. None is the legacy provider.
    pub connection: Option<String>,
    /// Whether inference runs on this machine.
    pub local: bool,
    pub locality: rc_core::locality::Locality,
    /// False when the model is disabled or its connection is not resolvable.
    pub enabled: bool,
    /// True when the owner switched this model or its connection off; clicking may enable it.
    ///
    /// An unavailable engine, missing weights or an incompatible model is *not* owner-disabled:
    /// clicking must not pretend to repair it.
    pub owner_disabled: bool,
    /// What this session knows about the connection's engine, when it knows anything.
    pub state: Option<&'static str>,
    /// The reason the model cannot be used, when it cannot.
    pub reason: Option<String>,
}

impl Model {
    /// The recovery in progress, if any.
    pub fn chat_recovery(&self) -> Option<&ChatRecovery> {
        self.chat_recovery.as_ref()
    }
    /// Drop a finished recovery notice once the owner starts a fresh turn or a turn
    /// succeeds. An active recovery is never discarded here.
    pub(crate) fn clear_terminal_chat_recovery(&mut self) {
        if self
            .chat_recovery
            .as_ref()
            .is_some_and(|recovery| !recovery.stage.is_active())
        {
            // Waiting queued work is preserved; only the stale notice is removed.
            self.chat_recovery = None;
        }
    }

    /// The profile's choice for the next new chat request.
    pub fn model_selection(&self) -> ModelSelection {
        match self.chat_preference(self.chat_session.remote_model_selected) {
            Some(ChatPreference::Manual { id, fallback, .. }) if *fallback => {
                ModelSelection::Prefer(id.clone())
            }
            Some(ChatPreference::Manual { id, .. }) => ModelSelection::Only(id.clone()),
            _ => ModelSelection::Automatic,
        }
    }

    pub(crate) fn chat_preference(&self, remote: bool) -> Option<&ChatPreference> {
        let agent = &self.settings.agent;
        if remote {
            agent.remote_chat_model.as_ref()
        } else {
            agent.chat_model.as_ref()
        }
    }

    /// Choose the profile default without rewriting any workload route.
    pub fn set_model_selection(&mut self, selection: ModelSelection) -> CommandOutcome {
        let remote = self.chat_session.remote_model_selected;
        let preference = match selection.named() {
            None => ChatPreference::Automatic,
            Some(id) => {
                let Some(binding) = self
                    .selectable_models()
                    .into_iter()
                    .find(|entry| entry.model == id && entry.enabled && entry.local != remote)
                    .and_then(|entry| entry.binding)
                else {
                    return self.chat_binding_unavailable();
                };
                ChatPreference::Manual {
                    id: id.into(),
                    fallback: selection.allows_fallback(),
                    binding,
                }
            }
        };
        if self.chat_preference(remote) == Some(&preference) {
            return CommandOutcome::None;
        }
        if remote {
            self.settings.agent.remote_chat_model = Some(preference);
        } else {
            self.settings.agent.chat_model = Some(preference);
        }
        self.mark_settings_dirty();
        CommandOutcome::Ok
    }

    pub(super) fn chat_binding_unavailable(&mut self) -> CommandOutcome {
        let message = self.t("ai.chat.binding_unavailable");
        self.report_error(&message);
        CommandOutcome::Failed(message)
    }

    /// Enable a model (and its connection) the owner switched off, then select that exact binding.
    ///
    /// A genuinely unavailable engine, missing weights or an incompatible model is refused with its
    /// reason instead: clicking must not imply that it repairs an installation or grants permission.
    pub fn activate_and_select_model(&mut self, model_id: &str) -> CommandOutcome {
        let Some(entry) = self
            .selectable_models()
            .into_iter()
            .find(|entry| entry.model == model_id)
        else {
            let message = self.tf("ai.model.unknown", &[("model", model_id)]);
            self.report_error(message.clone());
            return CommandOutcome::Failed(message);
        };
        if entry.owner_disabled {
            let mut catalogue = std::mem::take(&mut self.settings.agent.model_catalog);
            let connection = entry.connection.clone();
            let outcome = self.edit_catalogue(&mut catalogue, |catalogue| {
                if let Some(model) = catalogue
                    .models
                    .iter_mut()
                    .find(|model| model.id == model_id)
                {
                    model.enabled = true;
                }
                if let Some(id) = connection.as_deref()
                    && let Some(connection) = catalogue
                        .connections
                        .iter_mut()
                        .find(|connection| connection.id == id)
                {
                    connection.enabled = true;
                }
            });
            self.settings.agent.model_catalog = catalogue;
            if let Err(error) = outcome {
                self.report_error(error.clone());
                return CommandOutcome::Failed(error);
            }
            self.mark_settings_dirty();
        } else if !entry.enabled {
            let reason = entry
                .reason
                .clone()
                .unwrap_or_else(|| self.t("ai.model.none"));
            self.report_error(reason.clone());
            return CommandOutcome::Failed(reason);
        }
        self.chat_session.remote_model_selected = !entry.local;
        self.set_model_selection(ModelSelection::Only(model_id.into()))
    }

    /// The catalogue models the selector offers, in the owner's route order.
    ///
    /// Order is the order the router would consider them, so "the second entry" and "the fallback"
    /// are the same model — the selector explains the route instead of contradicting it.
    pub fn selectable_models(&mut self) -> Vec<SelectableModel> {
        let catalogue = self.effective_catalogue();
        let ledger = self.quota_ledger().ok().flatten();
        let workload = rc_core::routing::Workload::text("chat", 0, 0);
        let now = chrono::Local::now().timestamp();
        let mut ordered: Vec<String> = match &ledger {
            Some(ledger) => match ledger.try_lock() {
                Ok(guard) => rc_core::routing::candidates(&catalogue, &guard, &workload, now)
                    .into_iter()
                    .map(|candidate| candidate.model_id)
                    .collect(),
                Err(_) => Vec::new(),
            },
            None => Vec::new(),
        };
        // A model the route does not list is still the owner's to choose explicitly, so the list is
        // completed from the catalogue rather than truncated to the route.
        for model in &catalogue.models {
            if !ordered.contains(&model.id) {
                ordered.push(model.id.clone());
            }
        }
        let mut models: Vec<_> = ordered
            .into_iter()
            .filter_map(|id| self.selectable_model(&catalogue, &id))
            .collect();
        models.extend(self.legacy_chat_models(&catalogue));
        models
    }

    fn legacy_chat_models(
        &self,
        catalogue: &rc_core::model_catalog::ModelCatalog,
    ) -> Vec<SelectableModel> {
        let agent = &self.settings.agent;
        let Some(kind) = ProviderKind::parse(&agent.provider_kind) else {
            return Vec::new();
        };
        let provider = rc_core::providers::ProviderConnection {
            kind,
            ..rc_core::providers::ProviderConnection::new("default", &agent.provider_url)
        };
        let mut names = std::collections::BTreeSet::new();
        if self.ai_models.url == agent.provider_url {
            names.extend(self.ai_models.models.iter().map(|model| model.id.as_str()));
        }
        names.extend(self.ai_model());
        for preference in [&agent.chat_model, &agent.remote_chat_model] {
            if let Some(ChatPreference::Manual { binding, .. }) = preference
                && binding.connection().is_none()
            {
                names.insert(binding.name());
            }
        }
        names
            .into_iter()
            .filter_map(|name| {
                if rc_core::ai_configuration::catalogue_controls_legacy_model(
                    catalogue, &provider, name,
                ) {
                    return None;
                }
                let binding =
                    GenerationBinding::new(None, kind.label(), &agent.provider_url, name).ok()?;
                let locality = rc_core::locality::classify(&rc_core::locality::Facts {
                    kind,
                    base_url: &agent.provider_url,
                    provider_model: name,
                    owner: None,
                    runtime: None,
                })
                .locality;
                Some(SelectableModel {
                    model: format!("legacy:{name}"),
                    name: name.into(),
                    label: format!(
                        "{} · {name} · {}",
                        engine_label(kind),
                        self.t(locality.label_key())
                    ),
                    binding: Some(binding),
                    connection: None,
                    local: locality.is_on_device(),
                    locality,
                    enabled: true,
                    owner_disabled: false,
                    state: None,
                    reason: None,
                })
            })
            .collect()
    }

    fn selectable_model(
        &self,
        catalogue: &rc_core::model_catalog::ModelCatalog,
        id: &str,
    ) -> Option<SelectableModel> {
        let entry = catalogue.models.iter().find(|model| model.id == id)?;
        let connection = catalogue
            .connections
            .iter()
            .find(|connection| connection.id == entry.connection_id);
        let resolved = rc_core::providers::resolve(catalogue, id);
        let locality = rc_core::providers::model_locality(catalogue, entry).locality;
        let state = connection
            .and_then(|connection| self.service_state(&connection.id))
            .map(rc_runtime::local_service::ServiceState::label_key);
        let owner_disabled =
            !entry.enabled || connection.is_some_and(|connection| !connection.enabled);
        let reason = match &resolved {
            Ok(_)
                if entry.enabled
                    && entry
                        .effective_capabilities()
                        .contains(&rc_core::model_catalog::Capability::Text) =>
            {
                None
            }
            Ok(_) => Some(self.t("ai.quick.no_text")),
            Err(rc_core::providers::ResolveError::ModelDisabled(_)) => {
                Some(self.t("ai.model.disabled"))
            }
            Err(rc_core::providers::ResolveError::ConnectionDisabled(_)) => {
                Some(self.t("ai.quick.disabled_connection"))
            }
            Err(error) => Some(error.to_string()),
        };
        Some(SelectableModel {
            model: id.to_string(),
            name: entry.model_id.clone(),
            label: format!(
                "{} · {} · {}",
                connection
                    .map(connection_label)
                    .unwrap_or_else(|| self.t("ai.model.unknown_provider")),
                entry.model_id,
                self.t(locality.label_key())
            ),
            binding: resolved.as_ref().ok().map(GenerationBinding::routed),
            connection: Some(entry.connection_id.clone()),
            local: locality.is_on_device(),
            locality,
            enabled: reason.is_none(),
            owner_disabled,
            state,
            reason,
        })
    }

    /// The provider the running turn was sent to, as the surface can name it.
    pub fn attempted_provider(&self) -> Option<&Attempt> {
        self.chat_session.job_attempt()
    }

    pub(crate) fn handover_queue_store(&self) -> HandoverQueueStore {
        HandoverQueueStore::new(self.config_dir().join("handover-queue"))
    }

    /// Save a frozen question waiting for a route, independent of the composer and GUI lifecycle.
    fn queue_handover_wait(
        &mut self,
        request: &PendingRestart,
        failed: &Attempt,
        reason: WaitReason,
    ) {
        self.chat_session.ensure_conversation_id();
        let conversation = self.chat_session.conversation_id.clone();
        let now = chrono::Local::now().timestamp();
        let binding = request.binding.as_ref().map(|binding| QueueBinding {
            connection: binding.connection().map(str::to_string),
            provider: binding.provider().to_string(),
            model: binding.name().to_string(),
            endpoint: binding.endpoint().to_string(),
            local: failed.local,
        });
        let selection = match &request.selection {
            ModelSelection::Automatic => QueueSelection::Automatic,
            ModelSelection::Prefer(id) => QueueSelection::Prefer(id.clone()),
            ModelSelection::Only(id) => QueueSelection::Only(id.clone()),
        };
        let mut item = QueuedHandover::new(&conversation, &request.input, now);
        item.placement = request.placement.map(|side| match side {
            super::Side::Left => "left".into(),
            super::Side::Right => "right".into(),
        });
        item.local_only = request.local_only;
        item.local_context = request.local_context;
        item.selection = selection;
        item.binding = binding;
        item.prompt_tokens = request.prompt_tokens;
        item.max_output_tokens = request.max_output_tokens;
        item.tried_models = request.tried.clone();
        item.wait_reason = reason.code().to_string();
        item.write_unknown = request.write_unknown;
        item.participant = request.participant.clone();
        item.turn_id = request.turn_id;
        item.language = request.language.clone();
        item.thinking = request.reasoning;
        item.required_tools = request.required_tools.clone();
        // Partial continuations and unknown write outcomes are never auto-resumable.
        item.previous_attempt_verified_clean = !request.continuation && !request.write_unknown;
        let _ = self.handover_queue_store().enqueue(item);
    }

    /// Drop a queued wait for this conversation when a resume supersedes it.
    pub(crate) fn clear_queued_handover(&mut self) {
        if self.chat_session.conversation_id.is_empty() {
            return;
        }
        let conversation = self.chat_session.conversation_id.clone();
        let _ = self.handover_queue_store().remove(&conversation);
    }

    /// Cancel a waiting question explicitly. The owner sees a named cancellation; a new question
    /// never silently deletes waiting work.
    pub fn cancel_queued_handover(&mut self) -> CommandOutcome {
        if self.chat_session.conversation_id.is_empty() {
            return CommandOutcome::None;
        }
        let conversation = self.chat_session.conversation_id.clone();
        match self.handover_queue_store().remove(&conversation) {
            Ok(true) => {
                self.report(self.t("handover.cancelled_visible"));
                CommandOutcome::Ok
            }
            _ => CommandOutcome::None,
        }
    }

    /// True when the current conversation has a waiting handover item.
    pub fn has_queued_handover(&self) -> bool {
        if self.chat_session.conversation_id.is_empty() {
            return false;
        }
        self.handover_queue_store()
            .get(&self.chat_session.conversation_id)
            .ok()
            .flatten()
            .is_some()
    }

    /// True when a previous client claimed the send and may have reached the provider; the
    /// result is unknown and the item is never auto-repeated.
    pub fn queued_handover_in_flight(&self) -> bool {
        if self.chat_session.conversation_id.is_empty() {
            return false;
        }
        self.handover_queue_store()
            .get(&self.chat_session.conversation_id)
            .ok()
            .flatten()
            .is_some_and(|item| item.sending_token.is_some())
    }

    /// The waiting items in the durable queue, oldest first.
    pub fn queued_handovers(&self) -> Vec<QueuedHandover> {
        self.handover_queue_store()
            .load()
            .map(|queue| queue.items)
            .unwrap_or_default()
    }

    fn queued_request(item: &QueuedHandover) -> Option<(PendingRestart, Attempt)> {
        let mut request = PendingRestart::new(
            item.binding
                .as_ref()
                .and_then(|binding| binding.connection.clone())
                .unwrap_or_else(|| "previous".into()),
            item.input.clone(),
        );
        request.placement = item.placement.as_deref().and_then(|code| match code {
            "left" => Some(super::Side::Left),
            "right" => Some(super::Side::Right),
            _ => None,
        });
        request.local_only = item.local_only;
        request.local_context = item.local_context;
        request.selection = match &item.selection {
            QueueSelection::Automatic => ModelSelection::Automatic,
            QueueSelection::Prefer(id) => ModelSelection::Prefer(id.clone()),
            QueueSelection::Only(id) => ModelSelection::Only(id.clone()),
        };
        request.binding = item.binding.as_ref().and_then(|binding| {
            rc_core::generation::GenerationBinding::new(
                binding.connection.as_deref(),
                &binding.provider,
                &binding.endpoint,
                &binding.model,
            )
            .ok()
        });
        request.prompt_tokens = item.prompt_tokens;
        request.max_output_tokens = item.max_output_tokens;
        request.tried = item.tried_models.clone();
        request.write_unknown = item.write_unknown;
        request.participant = item.participant.clone();
        request.turn_id = item.turn_id;
        request.language = item.language.clone();
        request.reasoning = item.thinking;
        request.required_tools = item.required_tools.clone();
        let failed_model = item
            .tried_models
            .last()
            .cloned()
            .or_else(|| item.binding.as_ref().map(|binding| binding.model.clone()))
            .unwrap_or_default();
        let engine = match item
            .binding
            .as_ref()
            .map(|binding| binding.provider.as_str())
            .unwrap_or("")
        {
            "deepseek" => "DeepSeek",
            "strata" => "Strata",
            "ollama-cloud" => "Ollama Cloud",
            _ => "Ollama",
        };
        let failed = Attempt {
            model: failed_model,
            connection: item
                .binding
                .as_ref()
                .and_then(|binding| binding.connection.clone())
                .unwrap_or_else(|| "previous".into()),
            engine,
            local: item.binding.as_ref().is_some_and(|binding| binding.local),
            binding: request.binding.clone(),
        };
        Some((request, failed))
    }

    /// Resume one queued question when a compatible authorized route is available.
    ///
    /// A per-conversation lease prevents a second client or a restart race from starting the same
    /// work. The item is removed only when the frozen send starts; a false or unverified previous
    /// attempt is never resumed.
    pub fn resume_queued_handover(&mut self) -> CommandOutcome {
        if self.chat_is_running() || self.chat_recovery.is_some() {
            return CommandOutcome::None;
        }
        self.chat_session.ensure_conversation_id();
        let conversation = self.chat_session.conversation_id.clone();
        let store = self.handover_queue_store();
        let Ok(Some(item)) = store.get(&conversation) else {
            return CommandOutcome::None;
        };
        if !item.previous_attempt_verified_clean {
            return CommandOutcome::None;
        }
        let now = chrono::Local::now().timestamp();
        let Ok(_lease) = store.acquire(
            &conversation,
            &format!("client-{}", std::process::id()),
            now,
            300,
        ) else {
            return CommandOutcome::None;
        };
        // Re-read under the lease: another client may have completed it just before our acquire.
        let Ok(Some(item)) = store.get(&conversation) else {
            return CommandOutcome::None;
        };
        if item.sending_token.is_some() {
            // A claim means an earlier client may have reached the provider. The remote outcome
            // is unknown, so do not auto-repeat it; the owner can still cancel explicitly.
            let _ = store.note_wait_reason(
                &conversation,
                "handover.wait.in_flight",
                chrono::Local::now().timestamp(),
            );
            return CommandOutcome::None;
        }
        let _heartbeat = _lease.heartbeat(300);
        let Some((request, failed)) = Self::queued_request(&item) else {
            return CommandOutcome::None;
        };
        let next = match self.recovery_handover_next(&request, &failed) {
            Ok(Some(next)) => next,
            Ok(None) | Err(WaitReason::ExplicitOnly) => return CommandOutcome::None,
            Err(reason) => {
                let _ = store.note_wait_reason(
                    &conversation,
                    reason.code(),
                    chrono::Local::now().timestamp(),
                );
                return CommandOutcome::None;
            }
        };
        if !_lease.is_still_owned() {
            return CommandOutcome::None;
        }
        // Claim the send under the exact lease token. A second client (or a replacement holder)
        // sees the claim and refuses, so the synchronous check-to-start interval cannot produce
        // two sends; a crash after this point also cannot trigger an automatic repeat.
        let Ok(Some(claimed)) =
            store.claim_send(&conversation, &_lease, chrono::Local::now().timestamp())
        else {
            return CommandOutcome::None;
        };
        let Some((mut request, _)) = Self::queued_request(&claimed) else {
            let _ = store.release_send(
                &conversation,
                &_lease,
                None,
                chrono::Local::now().timestamp(),
            );
            return CommandOutcome::None;
        };
        if !_lease.is_still_owned() {
            // Ownership was lost before anything was sent: undo the claim so the replacement
            // holder can proceed on its next evaluation, and do not send.
            let _ = store.release_send(
                &conversation,
                &_lease,
                None,
                chrono::Local::now().timestamp(),
            );
            return CommandOutcome::None;
        }
        // The frozen question keeps its text, but the destination binding belongs to the new
        // authorized route, not the failed one.
        request.connection = next.connection.clone();
        request.binding = next.binding.clone();
        let outcome = self.chat_send_frozen(request, next.model.clone());
        match outcome {
            CommandOutcome::Ok => {
                let _ = store.finish_send(&conversation, &_lease);
                CommandOutcome::Ok
            }
            other => {
                let _ = store.release_send(
                    &conversation,
                    &_lease,
                    Some("handover.wait.retry"),
                    chrono::Local::now().timestamp(),
                );
                other
            }
        }
    }

    /// Give an explicit grant for one provider route, endpoint and account (CHAT.3).
    ///
    /// The grant is stored in settings and covers only that exact destination. Re-granting the
    /// same destination updates the existing record instead of creating repeated approvals.
    pub fn grant_handover(
        &mut self,
        route: RouteKey,
        endpoint: &str,
        account: &str,
    ) -> Result<(), String> {
        let endpoint = endpoint.trim();
        let account = account.trim();
        if route.connection_id.is_empty()
            || route.model.is_empty()
            || endpoint.is_empty()
            || account.is_empty()
        {
            return Err(self.t("handover.error.invalid_grant"));
        }
        let grant = DestinationAuthorization::grant(route, endpoint, account);
        if let Some(existing) = self
            .settings
            .agent
            .handover_grants
            .iter_mut()
            .find(|existing| {
                existing.route == grant.route
                    && existing.endpoint == grant.endpoint
                    && existing.account == grant.account
            })
        {
            *existing = grant;
        } else {
            self.settings.agent.handover_grants.push(grant);
        }
        self.mark_settings_dirty();
        Ok(())
    }

    /// Revoke the exact destination grant, if one exists. Returns true when a grant was revoked.
    pub fn revoke_handover(&mut self, route: &RouteKey, endpoint: &str, account: &str) -> bool {
        let endpoint = endpoint.trim();
        let account = account.trim();
        let mut revoked = false;
        for grant in &mut self.settings.agent.handover_grants {
            if grant.route == *route
                && grant.endpoint == endpoint
                && grant.account == account
                && !grant.revoked
            {
                grant.revoked = true;
                revoked = true;
            }
        }
        if revoked {
            self.mark_settings_dirty();
        }
        revoked
    }

    /// The active stored grant for this exact destination, if any.
    pub fn handover_grant(
        &self,
        route: &RouteKey,
        endpoint: &str,
        account: &str,
    ) -> Option<DestinationAuthorization> {
        self.settings
            .agent
            .handover_grants
            .iter()
            .find(|grant| grant.active_for(route, endpoint, account))
            .cloned()
    }

    /// The newest stored record for this destination, including a revoked one, so the handover
    /// policy can report revocation distinctly from a destination that was never granted.
    fn handover_grant_record(
        &self,
        route: &RouteKey,
        endpoint: &str,
        account: &str,
    ) -> Option<DestinationAuthorization> {
        self.settings
            .agent
            .handover_grants
            .iter()
            .rev()
            .find(|grant| {
                &grant.route == route && grant.endpoint == endpoint && grant.account == account
            })
            .cloned()
    }

    /// Begin recovering the turn that failed on `failed`.
    ///
    /// Called with the provider whose connection failed. The request is frozen first, so every later
    /// step — a start, an approval, a fallback — works from the same immutable text.
    pub(crate) fn begin_provider_recovery(
        &mut self,
        failed: Attempt,
        request: PendingRestart,
    ) -> CommandOutcome {
        self.begin_provider_recovery_with(failed, request, false)
    }

    /// Begin a handover after a partial streamed answer. The failed provider is not retried; the
    /// next authorized route continues from the preserved partial text.
    pub(crate) fn begin_provider_handover(
        &mut self,
        failed: Attempt,
        request: PendingRestart,
    ) -> CommandOutcome {
        self.begin_provider_recovery_with(failed, request, true)
    }

    fn begin_provider_recovery_with(
        &mut self,
        failed: Attempt,
        request: PendingRestart,
        force_already_served: bool,
    ) -> CommandOutcome {
        let label = failed.label();
        // A turn that fails again continues the recovery that is already under way. The preferred
        // provider stays the one the route picked first, every model already tried stays excluded, and
        // the steps so far stay for the report — restarting from scratch is precisely how a provider
        // that is down would be selected again and again.
        let (preferred, tried, mut steps, mut already_served) = match &self.chat_recovery {
            Some(previous) => (
                previous.preferred.clone(),
                previous.request.tried.clone(),
                previous.steps.clone(),
                previous.resumed_once && previous.current.model == failed.model,
            ),
            None => (failed.clone(), Vec::new(), Vec::new(), false),
        };
        already_served |= force_already_served;
        let mut request = request;
        if !request.tried.iter().any(|id| id == &failed.model) {
            request.tried.push(failed.model.clone());
        }
        for model in tried {
            if !request.tried.contains(&model) {
                request.tried.push(model);
            }
        }
        steps.push(RecoveryStep {
            attempt: failed.clone(),
            outcome: AttemptOutcome::Failed,
        });
        self.chat_recovery = Some(ChatRecovery {
            current: failed,
            preferred,
            request,
            stage: RecoveryStage::Planning,
            evidence: None,
            steps,
            alternatives: Vec::new(),
            resumed_once: false,
        });
        self.report(self.tf("recovery.stopped", &[("engine", &label), ("detail", "")]));
        // A provider that was started for this request and failed it anyway cannot serve it: moving on
        // is the difference between a recovery and a loop. A provider that has not been given the
        // request yet is repaired first — falling back before trying would answer on the wrong model
        // for no reason.
        if already_served {
            return self.recovery_advance();
        }
        self.recovery_start_current()
    }

    /// The reviewed command for the current provider is on screen: the recovery is waiting, not busy.
    pub(crate) fn mark_recovery_awaiting_approval(&mut self, connection: &str) {
        if let Some(recovery) = &mut self.chat_recovery
            && recovery.current.connection == connection
        {
            recovery.stage = RecoveryStage::AwaitingApproval;
        }
    }

    /// The engine of the current provider reported ready: send the frozen request again.
    pub(crate) fn recovery_service_ready(&mut self, connection: &str) -> CommandOutcome {
        if self.chat_recovery.is_none() {
            return self.resume_queued_handover();
        }
        let Some(recovery) = &mut self.chat_recovery else {
            return CommandOutcome::None;
        };
        if recovery.current.connection != connection {
            // A start finished for a connection this recovery is not waiting for: the recovery is
            // untouched, which is what keeps two conversations from resuming each other's request.
            return CommandOutcome::None;
        }
        recovery.stage = RecoveryStage::Resuming;
        if let Some(step) = recovery
            .steps
            .iter_mut()
            .find(|step| step.attempt.connection == connection)
        {
            step.outcome = AttemptOutcome::Started;
        }
        let target = recovery.current.model.clone();
        let label = recovery.current.label();
        self.report(self.tf("recovery.ready", &[("engine", &label)]));
        self.recovery_resume(&target)
    }

    /// A start for the current provider failed: try the next eligible local provider.
    pub(crate) fn recovery_service_failed(&mut self, failure: ServiceFailure) {
        let detail = failure.detail();
        let key = failure.key();
        let message = self.tf(key, &[("detail", &detail)]);
        let Some(recovery) = &mut self.chat_recovery else {
            // Not a recovery: an ordinary start the owner asked for.
            self.report_error(message);
            return;
        };
        let engine = recovery.current.label();
        recovery.evidence = Some(message);
        if let Some(step) = recovery
            .steps
            .iter_mut()
            .rev()
            .find(|step| step.attempt.connection == recovery.current.connection)
        {
            step.outcome = AttemptOutcome::StartFailed;
        }
        recovery.stage = RecoveryStage::FallingBack;
        self.report(self.tf(
            "recovery.start_failed",
            &[("engine", &engine), ("detail", &detail)],
        ));
        let _ = self.recovery_advance();
    }

    /// The owner declined the reviewed start: an otherwise authorized local fallback may still run.
    pub(crate) fn recovery_declined(&mut self) -> CommandOutcome {
        let Some(recovery) = &mut self.chat_recovery else {
            return CommandOutcome::None;
        };
        recovery.stage = RecoveryStage::FallingBack;
        if let Some(step) = recovery
            .steps
            .iter_mut()
            .rev()
            .find(|step| step.attempt.connection == recovery.current.connection)
        {
            step.outcome = AttemptOutcome::Skipped("declined");
        }
        let _ = self.recovery_advance();
        CommandOutcome::Ok
    }

    /// The owner stopped the turn: the recovery ends with it.
    pub(crate) fn recovery_cancelled(&mut self) {
        let Some(recovery) = &mut self.chat_recovery else {
            return;
        };
        recovery.stage = RecoveryStage::Cancelled;
        self.chat_recovery = None;
        self.clear_queued_handover();
    }

    /// Repair the provider being tried: resume if it is up, start it if it is not.
    fn recovery_start_current(&mut self) -> CommandOutcome {
        let Some(snapshot) = self.chat_recovery.clone() else {
            return CommandOutcome::None;
        };
        let connection = snapshot.current.connection.clone();
        let model = snapshot.current.model.clone();
        if self.attempt_for(&model).and_then(|attempt| attempt.binding) != snapshot.current.binding
        {
            return self.chat_binding_unavailable();
        }
        if self
            .service_state(&connection)
            .is_some_and(|state| state.is_ready())
        {
            return self.recovery_resume(&model);
        }
        let request = snapshot.request.clone();
        let _ = self.start_configured_service(&snapshot.current, request);
        CommandOutcome::Ok
    }

    /// Advance to the next provider, or explain why there is none.
    fn recovery_advance(&mut self) -> CommandOutcome {
        let Some(snapshot) = self.chat_recovery.clone() else {
            return CommandOutcome::None;
        };
        // A strict selection uses one model and nothing else, so a fallback would contradict it.
        if !snapshot.request.selection.allows_fallback() {
            self.queue_handover_wait(
                &snapshot.request,
                &snapshot.current,
                WaitReason::ExplicitOnly,
            );
            return self.recovery_exhausted();
        }
        let next = match self.recovery_handover_next(&snapshot.request, &snapshot.current) {
            Ok(Some(next)) => next,
            Ok(None) => {
                self.queue_handover_wait(
                    &snapshot.request,
                    &snapshot.current,
                    WaitReason::NoCandidates,
                );
                return self.recovery_exhausted();
            }
            Err(WaitReason::ExplicitOnly) => {
                self.queue_handover_wait(
                    &snapshot.request,
                    &snapshot.current,
                    WaitReason::ExplicitOnly,
                );
                return self.recovery_exhausted();
            }
            Err(reason) => {
                self.queue_handover_wait(&snapshot.request, &snapshot.current, reason);
                let evidence = self.t(reason.code());
                if let Some(recovery) = &mut self.chat_recovery {
                    recovery.evidence = Some(evidence);
                    recovery.stage = RecoveryStage::Unavailable;
                }
                return self.recovery_exhausted();
            }
        };
        let engine = next.label();
        let model = next.model.clone();
        let connection = next.connection.clone();
        let previous = snapshot.current.label();
        let notice = self.tf(
            "handover.continuing",
            &[
                ("provider", &engine),
                ("model", &model),
                ("previous", &previous),
            ],
        );
        if let Some(recovery) = &mut self.chat_recovery {
            recovery.current = next.clone();
            recovery.stage = RecoveryStage::Planning;
            recovery.evidence = Some(notice.clone());
            recovery.steps.push(RecoveryStep {
                attempt: next.clone(),
                outcome: AttemptOutcome::Skipped("trying"),
            });
        }
        let _ = connection;
        let _ = model;
        self.report(self.tf(
            "recovery.falling_back",
            &[("engine", &engine), ("model", &next.model)],
        ));
        self.report(notice);
        // Nothing starts merely because a service exists: the engine is asked for through the same
        // reviewed-start path the preferred provider used, and only when this request needs it.
        self.recovery_start_current()
    }

    /// Say that nothing further can be tried, and what the owner can do about it.
    fn recovery_exhausted(&mut self) -> CommandOutcome {
        let Some(snapshot) = self.chat_recovery.clone() else {
            return CommandOutcome::None;
        };
        let preferred = snapshot.preferred.label();
        let model = snapshot.preferred.model.clone();
        let request = snapshot.request.clone();
        let alternatives = self.local_alternatives(&request);
        if let Some(recovery) = &mut self.chat_recovery {
            recovery.stage = RecoveryStage::Unavailable;
        }
        if let Some(recovery) = &mut self.chat_recovery {
            recovery.alternatives = alternatives;
        }
        let text = self.tf(
            "recovery.exhausted",
            &[("engine", &preferred), ("model", &model)],
        );
        // The stage stays in the session so the surface can show the attempts; the error is what the
        // owner was waiting for.
        self.report_error(text.clone());
        // Nothing answered, so the task goes back to the owner exactly as it was asked. A newer
        // draft wins and the failed prompt waits beside it, as with any other terminal failure.
        self.restore_turn_draft();
        CommandOutcome::Failed(text)
    }

    /// The on-device models that could still answer, in route order.
    fn local_alternatives(&mut self, request: &PendingRestart) -> Vec<Attempt> {
        let catalogue = self.effective_catalogue();
        let Some(ledger) = self.quota_ledger().ok().flatten() else {
            return Vec::new();
        };
        let workload = rc_core::routing::Workload::text(
            "chat",
            request.prompt_tokens,
            request.max_output_tokens,
        );
        let now = chrono::Local::now().timestamp();
        let Ok(guard) = ledger.try_lock() else {
            return Vec::new();
        };
        rc_core::routing::candidates(&catalogue, &guard, &workload, now)
            .into_iter()
            .filter(|candidate| candidate.local && candidate.admission.is_admitted())
            .filter_map(|candidate| self.attempt_for(&candidate.model_id))
            .collect()
    }

    /// The next authorized on-device route chosen by the shared CHAT.3 handover policy.
    ///
    /// Routing admission still supplies the ordered candidates (quota, fit, enabled models);
    /// handover applies the per-destination authorization, context/tool/language, budget and
    /// no-loop rules. Only local candidates are constructed here because no per-destination
    /// remote grant exists in this slice; a paid route therefore waits rather than being guessed.
    fn recovery_handover_next(
        &mut self,
        request: &PendingRestart,
        failed: &Attempt,
    ) -> Result<Option<Attempt>, WaitReason> {
        let catalogue = self.effective_catalogue();
        let Some(ledger) = self.quota_ledger().ok().flatten() else {
            return Err(WaitReason::NoCandidates);
        };
        let mut workload = rc_core::routing::Workload::text(
            "chat",
            request.prompt_tokens,
            request.max_output_tokens,
        );
        workload.allow_remote = self.settings.agent.allow_remote_models;
        let now = chrono::Local::now().timestamp();
        let guard = ledger.try_lock().map_err(|_| WaitReason::Unauthorized)?;
        let eligible = rc_core::routing::candidates(&catalogue, &guard, &workload, now);
        let mut attempts = HashMap::new();
        let mut candidates = Vec::new();
        for candidate in eligible {
            if !candidate.admission.is_admitted() {
                continue;
            }
            let local = candidate.local;
            let Some(attempt) = self.attempt_for(&candidate.model_id) else {
                continue;
            };
            let Some(entry) = catalogue
                .models
                .iter()
                .find(|model| model.id == candidate.model_id)
            else {
                continue;
            };
            let connection_id = candidate
                .connection_id
                .clone()
                .unwrap_or_else(|| attempt.connection.clone());
            let key = RouteKey::new(connection_id.clone(), candidate.model_id.clone());
            let endpoint = attempt
                .binding
                .as_ref()
                .map(|binding| binding.endpoint().to_string())
                .unwrap_or_default();
            let account = catalogue
                .connections
                .iter()
                .find(|connection| connection.id == connection_id)
                .and_then(|connection| connection.account.clone())
                .filter(|account| !account.trim().is_empty())
                .unwrap_or_else(|| connection_id.clone());
            let authorization = if local {
                self.handover_grant(&key, &endpoint, &account).or_else(|| {
                    Some(DestinationAuthorization::grant(
                        key.clone(),
                        endpoint.clone(),
                        account.clone(),
                    ))
                })
            } else if self.settings.agent.allow_remote_models {
                self.handover_grant_record(&key, &endpoint, &account)
            } else {
                None
            };
            // An unknown effective window stays unknown; it is never treated as unlimited.
            let context_tokens = entry.effective_context_tokens();
            let capabilities = entry.effective_capabilities();
            let supports_tools =
                capabilities.contains(&rc_core::model_catalog::Capability::ToolCalling);
            let supports_reasoning =
                capabilities.contains(&rc_core::model_catalog::Capability::Reasoning);
            let cost = if local {
                RouteCost::Free
            } else {
                entry
                    .prices_at(now)
                    .estimate(request.prompt_tokens, 0, request.max_output_tokens)
                    .map(RouteCost::Known)
                    .unwrap_or(RouteCost::Unknown)
            };
            candidates.push(CandidateRoute {
                key: key.clone(),
                provider: attempt.label(),
                local,
                organization: if local {
                    Organization::Afrowave
                } else {
                    Organization::External
                },
                endpoint,
                account,
                authorization,
                available: true,
                context_tokens,
                tools: if supports_tools {
                    request.required_tools.clone()
                } else {
                    Vec::new()
                },
                supports_reasoning,
                languages: Vec::new(),
                cost,
            });
            attempts.insert(key, attempt);
        }
        let selection = match &request.selection {
            super::chat_recovery::ModelSelection::Automatic => Selection::Automatic,
            super::chat_recovery::ModelSelection::Prefer(id) => {
                Selection::Prefer(RouteKey::new(failed.connection.clone(), id.clone()))
            }
            super::chat_recovery::ModelSelection::Only(id) => {
                Selection::Only(RouteKey::new(failed.connection.clone(), id.clone()))
            }
        };
        let tried = request
            .tried
            .iter()
            .filter_map(|model| {
                self.attempt_for(model)
                    .map(|attempt| RouteKey::new(attempt.connection, model.clone()))
            })
            .collect();
        let participant = if request.participant.trim().is_empty() {
            self.chat_session.participant_identity()
        } else {
            request.participant.clone()
        };
        let language = if request.language.trim().is_empty() {
            self.settings.language.clone()
        } else {
            request.language.clone()
        };
        let requirements = TurnRequirements {
            participant,
            turn_id: request.turn_id,
            required_tools: request.required_tools.clone(),
            context_tokens: request
                .prompt_tokens
                .saturating_add(request.max_output_tokens),
            reasoning: request.reasoning,
            language,
            policy: if request.local_only || request.local_context {
                DestinationPolicy::LocalOnly
            } else {
                DestinationPolicy::AnyAuthorized
            },
            selection,
        };
        let request = HandoverRequest {
            requirements,
            failed: RouteKey::new(failed.connection.clone(), failed.model.clone()),
            old_attempt_drained: true,
            write_outcome: if request.write_unknown {
                WriteOutcome::Unknown
            } else {
                WriteOutcome::NoWrite
            },
            tried,
            pinned: false,
            budget: Budget {
                limit: None,
                spent: 0,
            },
            candidates,
        };
        match handover(&request) {
            HandoverOutcome::Continue { route, .. } => Ok(attempts.remove(&route)),
            HandoverOutcome::Wait { reason, .. } => Err(reason),
        }
    }

    /// Describe one catalogue model as a provider a turn can be sent to.
    pub(crate) fn attempt_for(&self, model: &str) -> Option<Attempt> {
        let catalogue = self.effective_catalogue();
        let entry = catalogue.models.iter().find(|entry| entry.id == model)?;
        let connection = catalogue
            .connections
            .iter()
            .find(|connection| connection.id == entry.connection_id)?;
        Some(Attempt {
            model: entry.id.clone(),
            connection: connection.id.clone(),
            engine: engine_label(connection.kind),
            local: rc_core::providers::model_locality(&catalogue, entry)
                .locality
                .is_on_device(),
            binding: rc_core::providers::resolve(&catalogue, model)
                .ok()
                .as_ref()
                .map(GenerationBinding::routed),
        })
    }

    /// Send the frozen request again, pinned to `target`.
    ///
    /// The pin is what stops the router from sending the retry straight back to the provider that just
    /// failed, which is the shape an infinite loop takes. A pin is a fact about this attempt, not a
    /// change of the owner's routing.
    pub(crate) fn recovery_resume(&mut self, target: &str) -> CommandOutcome {
        let Some(recovery) = self.chat_recovery.clone() else {
            return CommandOutcome::None;
        };
        if self.chat_is_running() {
            // Something else is answering. The recovery keeps its request, and the surface says so;
            // the owner's newer question is not overwritten by the older one.
            self.report(self.t("recovery.deferred"));
            return CommandOutcome::None;
        }
        let mut request = recovery.request.clone();
        if self.attempt_for(target).and_then(|attempt| attempt.binding) != recovery.current.binding
        {
            return self.chat_binding_unavailable();
        }
        request.connection = recovery.current.connection.clone();
        request.binding = recovery.current.binding.clone();
        if !request.tried.iter().any(|id| id == target) {
            request.tried.push(target.to_string());
        }
        if let Some(recovery) = &mut self.chat_recovery {
            recovery.resumed_once = true;
        }
        self.chat_recovery = None;
        self.report(self.tf("recovery.sending", &[("model", target)]));
        let outcome = self.chat_send_frozen(request, target.to_string());
        if matches!(outcome, CommandOutcome::Ok) {
            self.clear_queued_handover();
        }
        outcome
    }
}

/// The engine's own name for a provider kind, as the owner reads it.
pub(crate) fn engine_label(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Ollama => "Ollama",
        ProviderKind::Strata => "Strata",
        ProviderKind::LlamaCpp => "llama.cpp",
        ProviderKind::DeepSeek => "DeepSeek",
        ProviderKind::OllamaCloud => "Ollama Cloud",
        ProviderKind::LocalMaxxer => "LocalMaxxer",
        ProviderKind::OpenAiCompatible => "OpenAI-compatible",
    }
}

pub(crate) fn connection_label(connection: &rc_core::providers::ProviderConnection) -> String {
    if let Some(name) = connection
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        return name.to_string();
    }
    let account = connection
        .account
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&connection.id);
    format!("{} · {account}", engine_label(connection.kind))
}

impl Model {
    /// Report a lifecycle failure, routing it into the recovery when it belongs to one.
    ///
    /// A start that a request is waiting for must not end as a bare error: the request is still there,
    /// and what happens next is the difference between "ask again" and "answer anyway".
    pub(crate) fn report_service_failure_for(&mut self, connection: &str, failure: ServiceFailure) {
        let belongs = self
            .chat_recovery
            .as_ref()
            .is_some_and(|recovery| recovery.current.connection == connection);
        if belongs {
            self.recovery_service_failed(failure);
            return;
        }
        let detail = failure.detail();
        let text = self.tf(failure.key(), &[("detail", &detail)]);
        self.report_error(text);
    }
}
