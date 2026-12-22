//! CHAT.3a.1 live project transfer: actual transcript inventory, revalidated preview,
//! owner consent, lease-held provider dispatch and live permission-checked lookup for chat
//! and group rooms.

use super::chat::{ChatSession, Speaker, chat_system_instruction};
use super::room::room_system_prompt;
use super::{Model, Side};
use crate::model::CommandOutcome;
use crate::model::dialogs::{
    Dialog, TransferBrowserState, TransferPreviewState, TransferUncertainState,
};
use rc_core::chat_room::{Audience, ComposerChoice, Room};
use rc_llm::Message;
use rc_runtime::project_transfer::live::{self, TransferSession, TransferSessionError};
use rc_runtime::project_transfer::{
    EntryAccess, EntryKind, EntryRole, FitDecision, InventoryRequest, LookupAccess, LookupError,
    PreparedTransfer, ProjectEntry, ProjectInventory, SourceEntry, TransferCost,
    TransferDestination, TransferDisclosure, TransferDispatchReceipt, TransferLifecycleRecord,
    TransferMode, TransferPauseReason, TransferPreview, TransferRequest, build_inventory,
    prepare_transfer,
};

const CHAT_OUTPUT_RESERVE: u64 = 1024;

/// What the approved chat payload replaces in the next send.
#[derive(Clone, Debug)]
pub struct ApprovedChatTransfer {
    pub messages: Vec<Message>,
    pub input: String,
    pub receipt: TransferDispatchReceipt,
}

/// What the approved room payload carries into the next room turn.
#[derive(Clone, Debug)]
pub struct ApprovedRoomTransfer {
    pub participant: String,
    pub prompt: String,
    pub messages: Vec<Message>,
    pub receipt: TransferDispatchReceipt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferSource {
    Chat,
    Room { participant: String },
}

#[derive(Clone, Debug)]
pub struct PendingTransfer {
    pub source: TransferSource,
    pub request: TransferRequest,
    pub prepared: PreparedTransfer,
    pub input: String,
    pub placement: Option<Side>,
    pub target_label: String,
    pub target_model: String,
}

impl PendingTransfer {
    pub fn preview(&self) -> &TransferPreview {
        &self.prepared.record.preview
    }

    pub fn decision(&self) -> &FitDecision {
        &self.prepared.record.decision
    }

    pub fn mode(&self) -> Option<TransferMode> {
        self.prepared.record.mode()
    }

    pub fn digest(&self) -> &str {
        &self.prepared.record.digest
    }

    pub fn paused_reason(&self) -> Option<&TransferPauseReason> {
        self.prepared.record.pause_reason()
    }

    pub fn can_approve(&self) -> bool {
        self.prepared.record.mode().is_some()
    }
}

/// A live lease-held provider turn. It is kept until the provider confirms a result or the
/// internal path fails before the provider starts.
pub(crate) struct ActiveTransfer {
    pub session: TransferSession,
}

#[derive(Clone, Debug)]
pub struct TransferLookupState {
    pub digest: String,
    pub source: TransferSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferBrowserRow {
    pub id: String,
    pub revision: u64,
    pub author: String,
    pub role: EntryRole,
    pub kind: EntryKind,
    pub included: bool,
    pub omission_reason: Option<rc_runtime::project_transfer::OmissionReason>,
    pub lookup_available: bool,
}

/// The receiving participant of a live project inventory is the same logical participant
/// continuing work; chat uses its conversation identity, the room uses the addressed agent.
fn chat_inventory(
    session: &ChatSession,
    conversation_id: &str,
    destination_participant: &str,
    destination_account: &str,
    language: &str,
    source_model: &str,
) -> ProjectInventory {
    let mut source = Vec::new();
    let mut first_user = true;
    for line in &session.lines {
        if line.text.is_empty() {
            continue;
        }
        let entry = match line.speaker {
            Speaker::User => {
                let lower = line.text.to_lowercase();
                let correction = ["oprav", "correction", "instead", "místo", "misto"]
                    .iter()
                    .any(|needle| lower.contains(needle));
                let kind = if first_user {
                    EntryKind::Requirement
                } else if correction {
                    EntryKind::Correction
                } else {
                    EntryKind::Exchange
                };
                let mut entry = ProjectEntry::included(
                    format!("chat-{}", line.seq),
                    1,
                    kind,
                    EntryRole::User,
                    "owner",
                    line.text.clone(),
                );
                if first_user || correction {
                    entry = entry.essential();
                }
                first_user = false;
                entry
            }
            Speaker::Model => {
                let mut entry = ProjectEntry::included(
                    format!("chat-{}", line.seq),
                    1,
                    if line.streaming {
                        EntryKind::PartialText
                    } else {
                        EntryKind::Exchange
                    },
                    EntryRole::Assistant,
                    "assistant",
                    line.text.clone(),
                );
                if line.streaming {
                    entry = entry.partial();
                }
                entry
            }
            Speaker::System => continue,
        };
        source.push(if line.is_withheld() {
            SourceEntry::private(entry)
        } else {
            SourceEntry::project(entry)
        });
    }
    build_inventory(
        InventoryRequest {
            revision: session.turn_sequence.max(1),
            conversation_id: conversation_id.to_string(),
            task_id: format!("chat:{conversation_id}"),
            source_participant: destination_participant.to_string(),
            source_model: source_model.to_string(),
            source_account: "local".to_string(),
            destination_participant: destination_participant.to_string(),
            destination_account: destination_account.to_string(),
            language: language.to_string(),
            reasoning: false,
            required_tools: Vec::new(),
            source_compressed_view: false,
            workspace: None,
        },
        source,
    )
}

fn room_inventory(
    room: &Room,
    participant: &str,
    destination_account: &str,
    language: &str,
    source_model: &str,
) -> ProjectInventory {
    let mut source = Vec::new();
    let mut first_owner = true;
    // Transfer previews are public `PublicTo` room questions: only public messages may enter
    // the inventory, even when the addressed agent can privately read more. A later public
    // answer must never inherit a prior private aside.
    for message in room
        .messages
        .iter()
        .filter(|m| m.visible_to(participant) && matches!(m.audience, Audience::Public))
    {
        let role = if room
            .participant(&message.author)
            .is_some_and(|p| p.kind == rc_core::chat_room::ParticipantKind::Owner)
        {
            EntryRole::User
        } else {
            EntryRole::Assistant
        };
        let is_owner = role == EntryRole::User;
        let kind = if is_owner && first_owner {
            first_owner = false;
            EntryKind::Requirement
        } else if message.interrupted {
            EntryKind::PartialText
        } else {
            EntryKind::Exchange
        };
        let mut entry = ProjectEntry::included(
            format!("room-msg-{}", message.id),
            1,
            kind,
            role,
            message.author.clone(),
            message.text.clone(),
        );
        if kind == EntryKind::Requirement {
            entry = entry.essential();
        }
        if message.interrupted {
            entry = entry.partial();
        }
        source.push(SourceEntry::project(entry));
    }
    build_inventory(
        InventoryRequest {
            revision: room.messages.len() as u64 + 1,
            conversation_id: format!("room-{}", room.id),
            task_id: format!("room:{}", room.id),
            source_participant: participant.to_string(),
            source_model: source_model.to_string(),
            source_account: "local".to_string(),
            destination_participant: participant.to_string(),
            destination_account: destination_account.to_string(),
            language: language.to_string(),
            reasoning: false,
            required_tools: Vec::new(),
            source_compressed_view: false,
            workspace: None,
        },
        source,
    )
}

struct ChatTransferTarget {
    model_name: String,
    account: String,
    local: bool,
    window: Option<u64>,
    supports_tools: bool,
    endpoint: String,
    provider: String,
    prices: Option<rc_core::model_catalog::TokenPrices>,
}

fn receipt_matches_request(receipt: &TransferDispatchReceipt, request: &TransferRequest) -> bool {
    let destination = &request.destination;
    receipt.conversation_id == request.inventory.conversation_id
        && receipt.task_id == request.inventory.task_id
        && receipt.source_participant == request.inventory.source_participant
        && receipt.destination_participant == destination.participant
        && receipt.destination_participant == request.inventory.receiving_participant
        && receipt.destination_account == destination.account
        && receipt.destination_account == request.inventory.receiving_account
        && receipt.destination_endpoint == destination.endpoint
        && receipt.destination_provider == destination.provider
        && receipt.destination_model == destination.model
        && destination.disclosure == TransferDisclosure::FullProjectHistory
}

impl Model {
    pub fn pending_transfer(&self) -> Option<&PendingTransfer> {
        self.pending_transfer.as_ref()
    }

    fn chat_transfer_target(&self, now: i64) -> Result<ChatTransferTarget, String> {
        let catalogue = self.effective_catalogue();
        let selection = self.model_selection();
        let requested = selection.named().map(str::to_owned);
        let profile = if let Some(id) = requested.as_deref()
            && let Some(profile) = catalogue.models.iter().find(|model| model.id == id)
        {
            profile.clone()
        } else if let Some(profile) = catalogue.models.iter().find(|model| model.enabled) {
            profile.clone()
        } else {
            return Err(self.t("transfer.error.no_model"));
        };
        let resolved = rc_core::providers::resolve(&catalogue, &profile.id)
            .map_err(|_| self.t("transfer.error.no_model"))?;
        let account = catalogue
            .connections
            .iter()
            .find(|connection| connection.id == resolved.connection_id)
            .and_then(|connection| connection.account.clone())
            .filter(|account| !account.trim().is_empty())
            .unwrap_or_else(|| resolved.connection_id.clone());
        let capabilities = profile.effective_capabilities();
        let tools = capabilities.contains(&rc_core::model_catalog::Capability::ToolCalling);
        Ok(ChatTransferTarget {
            model_name: resolved.provider_model.clone(),
            account,
            local: resolved.local,
            window: profile.effective_context_tokens(),
            supports_tools: tools,
            endpoint: resolved.base_url.clone(),
            provider: resolved.kind.label().to_string(),
            prices: (!resolved.local).then(|| profile.prices_at(now)),
        })
    }

    /// Rebuild the full chat transfer request from the current live transcript and destination.
    fn build_chat_transfer_request(
        &self,
        active: Option<&str>,
    ) -> Result<(TransferRequest, String, String), String> {
        let active = match active {
            Some(text) if text.trim().is_empty() => {
                return Err(self.t("transfer.error.empty_input"));
            }
            Some(text) => Some(text.trim().to_string()),
            None => None,
        };
        if self.chat_is_private() {
            return Err(self.t("ai.privacy.local_only"));
        }
        let now = chrono::Local::now().timestamp();
        let target = self.chat_transfer_target(now)?;
        if !target.local && !self.settings.agent.allow_remote_models {
            return Err(self.t("dev.scope.remote_disabled"));
        }
        if self.chat_session.conversation_id.trim().is_empty() {
            return Err(self.t("transfer.error.stale"));
        }
        let conversation_id = self.chat_session.conversation_id.clone();
        let participant = format!("chat:{conversation_id}");
        let language = self.settings.language.clone();
        let inventory = chat_inventory(
            &self.chat_session,
            &conversation_id,
            &participant,
            &target.account,
            &language,
            &target.model_name,
        );
        let tool_specs = if target.supports_tools {
            self.tool_round()
                .tools
                .iter()
                .map(|tool| tool.spec())
                .collect()
        } else {
            Vec::new()
        };
        let first_cost = if target.local {
            TransferCost::Free
        } else {
            TransferCost::Unknown
        };
        let mut request = TransferRequest {
            inventory,
            destination: TransferDestination {
                conversation_id: conversation_id.clone(),
                task_id: format!("chat:{conversation_id}"),
                participant: participant.clone(),
                delegated_from: None,
                account: target.account.clone(),
                endpoint: target.endpoint.clone(),
                provider: target.provider.clone(),
                model: target.model_name.clone(),
                local: target.local,
                language_supported: true,
                reasoning_supported: false,
                tools: Vec::new(),
                context_window: target.window,
                disclosure: TransferDisclosure::FullProjectHistory,
                cost: first_cost,
                budget_remaining: None,
            },
            system_instructions: chat_system_instruction(&self.chat_session.system, false, false),
            active_turn: active.clone(),
            tool_specs,
            output_reserve_tokens: CHAT_OUTPUT_RESERVE,
            reasoning_reserve_tokens: 0,
        };
        if !target.local {
            let first = prepare_transfer(&request);
            let prompt_estimate = first
                .record
                .preview
                .projected_outgoing_tokens
                .saturating_sub(CHAT_OUTPUT_RESERVE);
            request.destination.cost = target
                .prices
                .and_then(|prices| prices.estimate(prompt_estimate, 0, CHAT_OUTPUT_RESERVE))
                .map(TransferCost::Known)
                .unwrap_or(TransferCost::Unknown);
        }
        let label = self.tf(
            "transfer.target.label",
            &[
                ("provider", &target.provider),
                ("model", &target.model_name),
            ],
        );
        Ok((request, label, target.model_name))
    }

    /// Build a live preview from the actual chat transcript for the selected destination.
    pub fn preview_chat_transfer(&mut self) -> CommandOutcome {
        if let Some(record) = self.chat_uncertain_transfer() {
            self.dialogs
                .push(Dialog::TransferUncertain(TransferUncertainState {
                    source: TransferSource::Chat,
                    record,
                }));
            return CommandOutcome::Ok;
        }
        if self.chat_is_running() {
            let message = self.t("ai.chat.busy");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let input = self.chat_session.input.trim().to_string();
        if input.is_empty() {
            let message = self.t("transfer.error.empty_input");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        self.chat_session.ensure_conversation_id();
        let (request, label, model_name) = match self.build_chat_transfer_request(Some(&input)) {
            Ok(value) => value,
            Err(message) => {
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let now = chrono::Local::now().timestamp();
        let prepared = prepare_transfer(&request);
        if let Err(reason) = self.record_prepared_transfer(&request, &prepared, now) {
            let message = self.tf("transfer.error.journal", &[("reason", &reason)]);
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        self.pending_transfer = Some(PendingTransfer {
            source: TransferSource::Chat,
            request,
            prepared,
            input,
            placement: None,
            target_label: label,
            target_model: model_name,
        });
        self.dialogs
            .push(Dialog::TransferPreview(TransferPreviewState::default()));
        CommandOutcome::Ok
    }

    /// Rebuild the full room transfer request for a public addressed turn.
    fn build_room_transfer_request(
        &self,
        participant: &str,
        active: Option<&str>,
    ) -> Result<(TransferRequest, String, String), String> {
        let active = match active {
            Some(text) if text.trim().is_empty() => {
                return Err(self.t("transfer.error.empty_input"));
            }
            Some(text) => Some(text.trim().to_string()),
            None => None,
        };
        let Some(session) = &self.room_session else {
            return Err(self.t("room.not_open"));
        };
        let Some(info) = session.room.participant(participant).cloned() else {
            return Err(self.tf("room.error.unknown", &[("id", participant)]));
        };
        let Some(binding) = session.bindings.get(participant).cloned() else {
            return Err(self.tf("room.error.binding", &[("id", participant)]));
        };
        let room = session.room.clone();
        let catalogue = self.effective_catalogue();
        let connection_id = binding.connection().map(str::to_owned);
        let profile = catalogue.models.iter().find(|model| {
            model.enabled
                && model.model_id == info.model
                && connection_id
                    .as_deref()
                    .is_none_or(|id| model.connection_id == id)
        });
        let account = connection_id
            .as_deref()
            .and_then(|id| catalogue.connections.iter().find(|c| c.id == id))
            .and_then(|connection| connection.account.clone())
            .filter(|account| !account.trim().is_empty())
            .or_else(|| connection_id.clone())
            .unwrap_or_else(|| "default".into());
        let endpoint = binding.endpoint().to_string();
        let local = info.local
            || rc_core::providers::ProviderConnection::new("room", &endpoint).looks_local();
        if !local && !self.settings.agent.allow_remote_models {
            return Err(self.t("dev.scope.remote_disabled"));
        }
        let provider = binding.provider().to_string();
        let window = profile.and_then(|profile| profile.effective_context_tokens());
        let language = self.settings.language.clone();
        let conversation_id = format!("room-{}", room.id);
        let inventory = room_inventory(&room, participant, &account, &language, &info.model);
        let now = chrono::Local::now().timestamp();
        let prices = (!local).then(|| {
            profile
                .map(|profile| profile.prices_at(now))
                .unwrap_or_default()
        });
        let mut request = TransferRequest {
            inventory,
            destination: TransferDestination {
                conversation_id: conversation_id.clone(),
                task_id: format!("room:{}", room.id),
                participant: participant.to_string(),
                delegated_from: None,
                account: account.clone(),
                endpoint,
                provider: provider.clone(),
                model: info.model.clone(),
                local,
                language_supported: true,
                reasoning_supported: false,
                tools: Vec::new(),
                context_window: window,
                disclosure: TransferDisclosure::FullProjectHistory,
                cost: if local {
                    TransferCost::Free
                } else {
                    TransferCost::Unknown
                },
                budget_remaining: None,
            },
            system_instructions: room_system_prompt(self, &info),
            active_turn: active,
            tool_specs: Vec::new(),
            output_reserve_tokens: CHAT_OUTPUT_RESERVE,
            reasoning_reserve_tokens: 0,
        };
        if !local {
            let first = prepare_transfer(&request);
            let prompt_estimate = first
                .record
                .preview
                .projected_outgoing_tokens
                .saturating_sub(CHAT_OUTPUT_RESERVE);
            request.destination.cost = prices
                .and_then(|prices| prices.estimate(prompt_estimate, 0, CHAT_OUTPUT_RESERVE))
                .map(TransferCost::Known)
                .unwrap_or(TransferCost::Unknown);
        }
        let label = self.tf(
            "transfer.target.label",
            &[("provider", &provider), ("model", &info.model)],
        );
        Ok((request, label, info.model))
    }

    /// Build a live preview from the public room transcript visible to the addressed agent.
    pub fn preview_room_transfer(&mut self, participant: &str, prompt: &str) -> CommandOutcome {
        if let Some(record) = self.room_uncertain_transfer() {
            self.dialogs
                .push(Dialog::TransferUncertain(TransferUncertainState {
                    source: TransferSource::Room {
                        participant: participant.to_string(),
                    },
                    record,
                }));
            return CommandOutcome::Ok;
        }
        let prompt = prompt.trim().to_string();
        if prompt.is_empty() {
            let message = self.t("transfer.error.empty_input");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let (request, label, model) =
            match self.build_room_transfer_request(participant, Some(&prompt)) {
                Ok(value) => value,
                Err(message) => {
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                }
            };
        let now = chrono::Local::now().timestamp();
        let prepared = prepare_transfer(&request);
        if let Err(reason) = self.record_prepared_transfer(&request, &prepared, now) {
            let message = self.tf("transfer.error.journal", &[("reason", &reason)]);
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let source = TransferSource::Room {
            participant: participant.to_string(),
        };
        self.pending_transfer = Some(PendingTransfer {
            source,
            request,
            prepared,
            input: prompt,
            placement: None,
            target_label: label,
            target_model: model,
        });
        self.dialogs
            .push(Dialog::TransferPreview(TransferPreviewState::default()));
        CommandOutcome::Ok
    }

    pub fn cancel_pending_transfer(&mut self) -> CommandOutcome {
        let Some(pending) = self.pending_transfer.take() else {
            return CommandOutcome::None;
        };
        let conversation = pending.request.inventory.conversation_id.clone();
        if let Ok(Some(mut journal)) = live::load_journal(&self.config_dir(), &conversation)
            && journal.cancel_transfer(
                pending.prepared.record.digest.as_str(),
                chrono::Local::now().timestamp(),
            )
        {
            let _ = journal.save_atomic(&live::journal_path(&self.config_dir(), &conversation));
        }
        CommandOutcome::Ok
    }

    fn record_prepared_transfer(
        &self,
        request: &TransferRequest,
        prepared: &PreparedTransfer,
        now: i64,
    ) -> Result<(), String> {
        let conversation = &request.inventory.conversation_id;
        let mut journal = live::load_journal(&self.config_dir(), conversation)?.unwrap_or_default();
        journal.record_prepared(prepared, now);
        journal.save_atomic(&live::journal_path(&self.config_dir(), conversation))
    }

    fn transfer_error_text(&self, error: &TransferSessionError) -> String {
        match error {
            TransferSessionError::Journal(reason) => {
                self.tf("transfer.error.journal", &[("reason", reason)])
            }
            TransferSessionError::Claim(reason) => {
                self.tf("transfer.error.claim", &[("reason", reason)])
            }
            other => self.t(other.code()),
        }
    }

    /// Latest unresolved transfer for the current chat conversation, for explicit owner review.
    pub fn chat_uncertain_transfer(&self) -> Option<TransferLifecycleRecord> {
        if self.chat_session.conversation_id.is_empty() {
            return None;
        }
        TransferSession::uncertain(&self.config_dir(), &self.chat_session.conversation_id)
            .ok()
            .flatten()
    }

    /// Latest unresolved transfer for the open room conversation, for explicit owner review.
    pub fn room_uncertain_transfer(&self) -> Option<TransferLifecycleRecord> {
        let room = self.room()?;
        TransferSession::uncertain(&self.config_dir(), &format!("room-{}", room.id))
            .ok()
            .flatten()
    }

    /// Explicitly close an interrupted transfer without resending it. A later attempt needs a new
    /// preview and fresh consent.
    pub fn resolve_uncertain_transfer(
        &mut self,
        source: &TransferSource,
        digest: &str,
    ) -> CommandOutcome {
        let conversation = match source {
            TransferSource::Chat => {
                if self.chat_session.conversation_id.is_empty() {
                    return CommandOutcome::Failed(self.t("transfer.error.stale"));
                }
                self.chat_session.conversation_id.clone()
            }
            TransferSource::Room { .. } => match self.room() {
                Some(room) => format!("room-{}", room.id),
                None => return CommandOutcome::Failed(self.t("room.not_open")),
            },
        };
        match TransferSession::reconcile(
            &self.config_dir(),
            &conversation,
            digest,
            chrono::Local::now().timestamp(),
        ) {
            Ok(()) => CommandOutcome::Ok,
            Err(error) => {
                let message = self.transfer_error_text(&error);
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Approve the exact pending preview after rebuilding the live request; any relevant change
    /// invalidates the old consent, keeps the draft and offers the updated preview.
    pub fn confirm_pending_transfer(&mut self) -> CommandOutcome {
        let Some(pending) = self.pending_transfer.take() else {
            return CommandOutcome::None;
        };
        let now = chrono::Local::now().timestamp();
        let rebuilt = match &pending.source {
            TransferSource::Chat => {
                let input = self.chat_session.input.trim().to_string();
                if input.is_empty() {
                    let message = self.t("transfer.error.stale");
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                }
                self.build_chat_transfer_request(Some(&input))
            }
            TransferSource::Room { participant } => {
                self.build_room_transfer_request(participant, Some(&pending.input))
            }
        };
        let (request, target_label, target_model) = match rebuilt {
            Ok(value) => value,
            Err(message) => {
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let prepared = prepare_transfer(&request);
        if prepared.record.digest != pending.prepared.record.digest {
            if let Err(reason) = self.record_prepared_transfer(&request, &prepared, now) {
                let message = self.tf("transfer.error.journal", &[("reason", &reason)]);
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
            self.pending_transfer = Some(PendingTransfer {
                source: pending.source,
                request,
                prepared,
                input: pending.input,
                placement: pending.placement,
                target_label,
                target_model,
            });
            let message = self.t("transfer.error.stale");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let consent = match prepared.approve_manual(now) {
            Ok(consent) => consent,
            Err(error) => {
                let message = self.transfer_error_text(&TransferSessionError::Dispatch(error));
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let mut session = match TransferSession::open(
            &self.config_dir(),
            &request,
            &prepared,
            &consent,
            &[],
            now,
        ) {
            Ok(session) => session,
            Err(error) => {
                let message = self.transfer_error_text(&error);
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let messages = match session.begin(now) {
            Ok(messages) => messages,
            Err(error) => {
                let message = self.transfer_error_text(&error);
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let receipt = session.receipt().clone();
        let source = pending.source.clone();
        self.transfer_turn_fenced = true;
        self.active_transfer = Some(ActiveTransfer { session });
        let outcome = match &source {
            TransferSource::Chat => {
                let input = self.chat_session.input.trim().to_string();
                self.chat_session.approved_transfer = Some(ApprovedChatTransfer {
                    messages,
                    input,
                    receipt,
                });
                let outcome = self.chat_send_from(pending.placement);
                if !matches!(outcome, CommandOutcome::Ok) {
                    self.chat_session.approved_transfer = None;
                    self.cancel_active_transfer_before_provider(now);
                }
                outcome
            }
            TransferSource::Room { participant } => {
                if let Some(room) = &mut self.room_session {
                    room.approved_transfer = Some(ApprovedRoomTransfer {
                        participant: participant.clone(),
                        prompt: pending.input.clone(),
                        messages,
                        receipt,
                    });
                }
                match self.room_send(
                    ComposerChoice::PublicTo(participant.clone()),
                    &pending.input,
                ) {
                    Ok(_) if self.room_job_running() => CommandOutcome::Ok,
                    Ok(_) => {
                        if let Some(room) = &mut self.room_session {
                            room.approved_transfer = None;
                        }
                        self.cancel_active_transfer_before_provider(now);
                        let message = self.t("transfer.error.stale");
                        self.report_error(&message);
                        CommandOutcome::Failed(message)
                    }
                    Err(error) => {
                        if let Some(room) = &mut self.room_session {
                            room.approved_transfer = None;
                        }
                        self.cancel_active_transfer_before_provider(now);
                        self.report_error(&error);
                        CommandOutcome::Failed(error)
                    }
                }
            }
        };
        if matches!(outcome, CommandOutcome::Ok) {
            self.transfer_lookup = Some(TransferLookupState {
                digest: prepared.record.digest.clone(),
                source,
            });
        }
        outcome
    }

    fn cancel_active_transfer_before_provider(&mut self, now: i64) {
        if let Some(active) = self.active_transfer.take() {
            let mut session = active.session;
            let _ = session.cancel_before_provider(now);
        }
        self.transfer_turn_fenced = false;
    }

    /// Called when the internal send path actually starts a provider request.
    pub(crate) fn transfer_round_started(&mut self, now: i64) -> Result<(), String> {
        let Some(active) = self.active_transfer.as_mut() else {
            return Ok(());
        };
        let result = active.session.provider_started(now);
        match result {
            Ok(()) => Ok(()),
            Err(error) => Err(self.transfer_error_text(&error)),
        }
    }

    /// Called when the provider turn terminates. Completion is stored only for a confirmed result;
    /// a failure before the provider started closes safely, a provider-started failure stays
    /// unresolved for explicit owner review.
    pub(crate) fn transfer_turn_finished(&mut self, success: bool, now: i64) -> Option<String> {
        self.transfer_turn_fenced = false;
        let active = self.active_transfer.take()?;
        if success {
            match active.session.complete(now) {
                Ok(()) => None,
                Err(error) => Some(self.transfer_error_text(&error)),
            }
        } else {
            let mut session = active.session;
            match session.cancel_before_provider(now) {
                Ok(()) => None,
                Err(TransferSessionError::StaleReview) => None,
                Err(error) => Some(self.transfer_error_text(&error)),
            }
        }
    }

    /// Rebuild the currently permitted request for this source/digest and check the receipt's
    /// recipient binding. Historical receipts never grant read authority on their own.
    fn live_lookup_request(
        &self,
        source: &TransferSource,
        digest: &str,
        receipt: Option<&TransferDispatchReceipt>,
    ) -> Option<TransferRequest> {
        match receipt {
            Some(receipt) => {
                let request = match source {
                    TransferSource::Chat => self.build_chat_transfer_request(None).ok()?.0,
                    TransferSource::Room { participant } => {
                        self.build_room_transfer_request(participant, None).ok()?.0
                    }
                };
                if receipt.preview_digest != digest || !receipt_matches_request(receipt, &request) {
                    return None;
                }
                Some(request)
            }
            None => {
                let pending = self.pending_transfer.as_ref()?;
                if &pending.source != source || pending.prepared.record.digest != digest {
                    return None;
                }
                let request = match source {
                    TransferSource::Chat => {
                        let input = self.chat_session.input.trim();
                        if input.is_empty() {
                            return None;
                        }
                        self.build_chat_transfer_request(Some(input)).ok()?.0
                    }
                    TransferSource::Room { participant } => {
                        self.build_room_transfer_request(participant, Some(&pending.input))
                            .ok()?
                            .0
                    }
                };
                if prepare_transfer(&request).record.digest != digest {
                    return None;
                }
                Some(request)
            }
        }
    }

    /// Open the paged transfer history browser for chat or the open room.
    pub fn open_transfer_browser(&mut self, source: TransferSource) -> CommandOutcome {
        self.dialogs
            .push(Dialog::TransferBrowser(TransferBrowserState::new(source)));
        CommandOutcome::Ok
    }

    /// One page of transfer manifest rows. Never loads the transcript or full content.
    pub fn transfer_browser_rows(
        &self,
        source: &TransferSource,
        offset: usize,
        limit: usize,
    ) -> Vec<TransferBrowserRow> {
        let limit = limit.clamp(1, 50);
        if let Some(pending) = &self.pending_transfer
            && &pending.source == source
        {
            let preview = pending.preview();
            let rows: Vec<TransferBrowserRow> = pending
                .request
                .inventory
                .entries
                .iter()
                .map(|entry| {
                    let included = preview
                        .included_entry_ids
                        .iter()
                        .any(|(id, revision)| id == &entry.id && *revision == entry.revision);
                    TransferBrowserRow {
                        id: entry.id.clone(),
                        revision: entry.revision,
                        author: entry.author.clone(),
                        role: entry.role,
                        kind: entry.kind,
                        included,
                        omission_reason: preview
                            .omissions
                            .iter()
                            .find(|omission| {
                                omission.id == entry.id && omission.revision == entry.revision
                            })
                            .map(|omission| omission.reason.clone()),
                        lookup_available: matches!(entry.access, EntryAccess::Included),
                    }
                })
                .collect();
            return rows.into_iter().skip(offset).take(limit).collect();
        }
        let conversation = match source {
            TransferSource::Chat => self.chat_session.conversation_id.clone(),
            TransferSource::Room { .. } => match self.room() {
                Some(room) => format!("room-{}", room.id),
                None => return Vec::new(),
            },
        };
        if conversation.is_empty() {
            return Vec::new();
        }
        let Ok(Some(journal)) = live::load_journal(&self.config_dir(), &conversation) else {
            return Vec::new();
        };
        let Some(receipt) = journal.receipts.last() else {
            return Vec::new();
        };
        receipt
            .manifest
            .iter()
            .skip(offset)
            .take(limit)
            .map(|entry| TransferBrowserRow {
                id: entry.id.clone(),
                revision: entry.revision,
                author: entry.author.clone(),
                role: entry.role,
                kind: entry.kind,
                included: entry.included,
                omission_reason: entry.omission_reason.clone(),
                lookup_available: entry.lookup_available,
            })
            .collect()
    }

    /// Total manifest entries for the current transfer history page control.
    pub fn transfer_browser_len(&self, source: &TransferSource) -> usize {
        if let Some(pending) = &self.pending_transfer
            && &pending.source == source
        {
            return pending.request.inventory.entries.len();
        }
        let conversation = match source {
            TransferSource::Chat => self.chat_session.conversation_id.clone(),
            TransferSource::Room { .. } => match self.room() {
                Some(room) => format!("room-{}", room.id),
                None => return 0,
            },
        };
        if conversation.is_empty() {
            return 0;
        }
        live::load_journal(&self.config_dir(), &conversation)
            .ok()
            .flatten()
            .and_then(|journal| {
                journal
                    .receipts
                    .last()
                    .map(|receipt| receipt.manifest.len())
            })
            .unwrap_or(0)
    }

    /// Select one manifest row, fetching only that exact original and its authorized neighbors.
    pub fn transfer_browser_select(
        &self,
        state: &mut TransferBrowserState,
        id: &str,
        revision: u64,
    ) {
        state.selected = Some((id.to_string(), revision));
        state.neighbors.clear();
        match self.lookup_transfer_original(id, revision) {
            Ok(content) => state.detail = Some(content),
            Err(error) => {
                state.detail = None;
                state.error = Some(self.t(error.code()));
            }
        }
        match self.lookup_transfer_neighbors(id, revision, 1, 1) {
            Ok(entries) => state.neighbors = entries,
            Err(error) => {
                if state.error.is_none() {
                    state.error = Some(self.t(error.code()));
                }
            }
        }
    }

    fn lookup_binding(
        &self,
    ) -> Option<(
        TransferRequest,
        TransferSource,
        String,
        Option<TransferDispatchReceipt>,
    )> {
        if let Some(pending) = &self.pending_transfer {
            let digest = pending.prepared.record.digest.clone();
            let request = self.live_lookup_request(&pending.source, &digest, None)?;
            return Some((request, pending.source.clone(), digest, None));
        }
        let root = self.config_dir();
        let mut candidates: Vec<(TransferSource, String)> = Vec::new();
        if let Some(lookup) = &self.transfer_lookup {
            candidates.push((lookup.source.clone(), lookup.digest.clone()));
        }
        if !self.chat_session.conversation_id.is_empty()
            && let Ok(Some(journal)) = live::load_journal(&root, &self.chat_session.conversation_id)
            && let Some(receipt) = journal.receipts.last()
        {
            candidates.push((TransferSource::Chat, receipt.preview_digest.clone()));
        }
        if let Some(room) = self.room() {
            let conversation = format!("room-{}", room.id);
            if let Ok(Some(journal)) = live::load_journal(&root, &conversation)
                && let Some(receipt) = journal.receipts.last()
            {
                candidates.push((
                    TransferSource::Room {
                        participant: receipt.destination_participant.clone(),
                    },
                    receipt.preview_digest.clone(),
                ));
            }
        }
        for (source, digest) in candidates {
            let conversation = match &source {
                TransferSource::Chat => self.chat_session.conversation_id.clone(),
                TransferSource::Room { .. } => match self.room() {
                    Some(room) => format!("room-{}", room.id),
                    None => continue,
                },
            };
            if conversation.is_empty() {
                continue;
            }
            let Ok(Some(journal)) = live::load_journal(&root, &conversation) else {
                continue;
            };
            let Some(receipt) = journal.receipt_for_digest(&digest).cloned() else {
                continue;
            };
            if let Some(request) = self.live_lookup_request(&source, &digest, Some(&receipt)) {
                return Some((request, source, digest, Some(receipt)));
            }
        }
        None
    }

    fn lookup_parts(
        &self,
    ) -> Result<
        (
            TransferRequest,
            TransferSource,
            String,
            Option<TransferDispatchReceipt>,
            LookupAccess,
        ),
        LookupError,
    > {
        let (request, source, digest, receipt) =
            self.lookup_binding().ok_or(LookupError::PermissionDenied)?;
        let access = LookupAccess {
            participant: request.destination.participant.clone(),
            account: request.destination.account.clone(),
            disclosure: request.destination.disclosure,
        };
        Ok((request, source, digest, receipt, access))
    }

    fn authorize_live_read(
        &self,
        source: &TransferSource,
        digest: &str,
        receipt: Option<&TransferDispatchReceipt>,
        access: &LookupAccess,
        entry: &ProjectEntry,
    ) -> Result<(), LookupError> {
        let fresh = self
            .live_lookup_request(source, digest, receipt)
            .ok_or(LookupError::PermissionDenied)?;
        if fresh.destination.participant != access.participant
            || fresh.destination.account != access.account
            || fresh.destination.disclosure != access.disclosure
            || fresh.destination.conversation_id
                != receipt
                    .map(|receipt| receipt.conversation_id.clone())
                    .unwrap_or_else(|| fresh.destination.conversation_id.clone())
        {
            return Err(LookupError::PermissionDenied);
        }
        let current = fresh
            .inventory
            .entries
            .iter()
            .find(|candidate| candidate.id == entry.id && candidate.revision == entry.revision)
            .ok_or(LookupError::PermissionDenied)?;
        if current.content != entry.content || !matches!(current.access, EntryAccess::Included) {
            return Err(LookupError::PermissionDenied);
        }
        if let Some(receipt) = receipt {
            let manifest = receipt
                .manifest
                .iter()
                .find(|row| row.id == entry.id && row.revision == entry.revision)
                .ok_or(LookupError::PermissionDenied)?;
            if !manifest.lookup_available
                || manifest.author != entry.author
                || manifest.role != entry.role
                || manifest.kind != entry.kind
                || manifest.content_digest
                    != rc_runtime::project_transfer::transfer_content_digest(&entry.content)
            {
                return Err(LookupError::PermissionDenied);
            }
        }
        Ok(())
    }

    /// Look up one original at its exact revision. Every call rebuilds the live request and
    /// rechecks current destination permission, recipient binding, visibility and revision.
    pub fn lookup_transfer_original(&self, id: &str, revision: u64) -> Result<String, LookupError> {
        let (request, source, digest, receipt, access) = self.lookup_parts()?;
        let entry = {
            let mut authority =
                |_inventory: &ProjectInventory, entry: &ProjectEntry, checked: &LookupAccess| {
                    if checked != &access {
                        return Err(LookupError::PermissionDenied);
                    }
                    self.authorize_live_read(&source, &digest, receipt.as_ref(), &access, entry)
                };
            rc_runtime::project_transfer::lookup_original(
                &request.inventory,
                id,
                revision,
                &access,
                &mut authority,
            )?
        };
        self.authorize_live_read(&source, &digest, receipt.as_ref(), &access, entry)?;
        Ok(entry.content.clone())
    }

    /// Look up an exact original plus its authorized neighbors under the same live checks.
    pub fn lookup_transfer_neighbors(
        &self,
        id: &str,
        revision: u64,
        before: usize,
        after: usize,
    ) -> Result<Vec<ProjectEntry>, LookupError> {
        let (request, source, digest, receipt, access) = self.lookup_parts()?;
        let entries = {
            let mut authority =
                |_inventory: &ProjectInventory, entry: &ProjectEntry, checked: &LookupAccess| {
                    if checked != &access {
                        return Err(LookupError::PermissionDenied);
                    }
                    self.authorize_live_read(&source, &digest, receipt.as_ref(), &access, entry)
                };
            rc_runtime::project_transfer::lookup_neighbors(
                &request.inventory,
                id,
                revision,
                before,
                after,
                &access,
                &mut authority,
            )?
        };
        for entry in &entries {
            self.authorize_live_read(&source, &digest, receipt.as_ref(), &access, entry)?;
        }
        Ok(entries.into_iter().cloned().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::chat_room::{Audience, Participant, ParticipantKind, RoomMessage};

    fn participant(id: &str, kind: ParticipantKind) -> Participant {
        Participant::new(
            id,
            id,
            if kind == ParticipantKind::Owner {
                "owner"
            } else {
                "agent"
            },
            "model",
            "ollama",
            true,
        )
    }

    #[test]
    fn room_inventory_keeps_private_messages_out_of_another_participants_transfer() {
        let mut room = Room::new("room-private");
        room.add_participant(participant("owner", ParticipantKind::Owner))
            .unwrap();
        room.add_participant(participant("agent-a", ParticipantKind::Agent))
            .unwrap();
        room.add_participant(participant("agent-b", ParticipantKind::Agent))
            .unwrap();
        room.messages.push(RoomMessage {
            id: 1,
            author: "owner".into(),
            audience: Audience::Public,
            respondent: None,
            reply_to: None,
            round: None,
            text: "Veřejná otázka".into(),
            interrupted: false,
        });
        room.messages.push(RoomMessage {
            id: 2,
            author: "owner".into(),
            audience: Audience::Private(vec!["agent-b".into()]),
            respondent: None,
            reply_to: None,
            round: None,
            text: "TAJNÉ JEN PRO B".into(),
            interrupted: false,
        });
        room.messages.push(RoomMessage {
            id: 4,
            author: "owner".into(),
            audience: Audience::Private(vec!["agent-a".into(), "owner".into()]),
            respondent: None,
            reply_to: None,
            round: None,
            text: "SOUKROMÉ PRO A".into(),
            interrupted: false,
        });
        room.messages.push(RoomMessage {
            id: 3,
            author: "agent-b".into(),
            audience: Audience::Private(vec!["agent-b".into()]),
            respondent: None,
            reply_to: None,
            round: None,
            text: "SOUKROMÁ ODPOVĚĎ B".into(),
            interrupted: false,
        });
        let inventory = room_inventory(&room, "agent-a", "default", "cs", "m1");
        let ids: Vec<_> = inventory.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["room-msg-1"]);
        assert!(
            !inventory
                .entries
                .iter()
                .any(|e| e.content.contains("TAJNÉ"))
        );
        assert!(
            !inventory
                .entries
                .iter()
                .any(|e| e.content.contains("SOUKROMÁ") || e.content.contains("SOUKROMÉ"))
        );
    }
}
