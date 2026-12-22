//! CHAT.3a.1 live project transfer: actual transcript inventory, preview, owner
//! consent and provider dispatch for ordinary chat and the group room.

use super::chat::{ChatSession, Speaker, chat_system_instruction};
use super::room::room_system_prompt;
use super::{Model, Side};
use crate::model::CommandOutcome;
use crate::model::dialogs::{Dialog, TransferPreviewState};
use rc_core::chat_room::{Audience, ComposerChoice, Room};
use rc_core::providers::ProviderKind;
use rc_llm::Message;
use rc_runtime::project_transfer::{
    EntryKind, EntryRole, FitDecision, InventoryRequest, LookupAccess, LookupError,
    PreparedTransfer, ProjectEntry, ProjectInventory, SourceEntry, TransferCost,
    TransferDestination, TransferDisclosure, TransferDispatchError, TransferDispatchReceipt,
    TransferJournal, TransferMode, TransferPauseReason, TransferPreview, TransferRequest,
    begin_dispatch_transfer, build_inventory, complete_dispatch_transfer, prepare_transfer,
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

#[derive(Clone, Debug)]
pub struct TransferLookupState {
    pub inventory: ProjectInventory,
    pub destination: TransferDestination,
    pub source: TransferSource,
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
    for message in room.messages.iter().filter(|m| m.visible_to(participant)) {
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
        source.push(match message.audience {
            Audience::Public => SourceEntry::project(entry),
            Audience::Private(_) => SourceEntry::for_participants(entry, &[participant]),
        });
    }
    // A private message stays private to its listed participants; the room transcript only
    // ever sees messages this recipient may read.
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

fn estimate_tokens(inventory: &ProjectInventory, active: Option<&str>) -> u64 {
    let entries: usize = inventory
        .entries
        .iter()
        .map(|entry| entry.content.chars().count() + entry.id.len() + 16)
        .sum();
    let active = active.map_or(0, |text| text.chars().count());
    ((entries + active) as u64).div_ceil(4) + 64
}

struct ChatTransferTarget {
    model_name: String,
    account: String,
    local: bool,
    window: Option<u64>,
    supports_tools: bool,
    kind: ProviderKind,
    endpoint: String,
    provider: String,
}

impl Model {
    pub fn pending_transfer(&self) -> Option<&PendingTransfer> {
        self.pending_transfer.as_ref()
    }

    fn chat_transfer_target(&self) -> Result<ChatTransferTarget, String> {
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
            kind: resolved.kind,
            endpoint: resolved.base_url.clone(),
            provider: resolved.kind.label().to_string(),
        })
    }

    /// Build a live preview from the actual chat transcript for the selected destination.
    pub fn preview_chat_transfer(&mut self) -> CommandOutcome {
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
        if self.chat_is_private() {
            let message = self.t("ai.privacy.local_only");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let ChatTransferTarget {
            model_name,
            account,
            local,
            window,
            supports_tools,
            kind,
            endpoint,
            provider,
        } = match self.chat_transfer_target() {
            Ok(target) => target,
            Err(message) => {
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        if !local && !self.settings.agent.allow_remote_models {
            let message = self.t("dev.scope.remote_disabled");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        self.chat_session.ensure_conversation_id();
        let conversation_id = self.chat_session.conversation_id.clone();
        let participant = format!("chat:{conversation_id}");
        let language = self.settings.language.clone();
        let inventory = chat_inventory(
            &self.chat_session,
            &conversation_id,
            &participant,
            &account,
            &language,
            &model_name,
        );
        let prompt_tokens = estimate_tokens(&inventory, Some(&input));
        let now = chrono::Local::now().timestamp();
        let cost = if local {
            TransferCost::Free
        } else {
            let prices = self
                .effective_catalogue()
                .models
                .iter()
                .find(|profile| profile.model_id == model_name)
                .map(|profile| profile.prices_at(now))
                .unwrap_or_default();
            prices
                .estimate(prompt_tokens, 0, CHAT_OUTPUT_RESERVE)
                .map(TransferCost::Known)
                .unwrap_or(TransferCost::Unknown)
        };
        let tool_names = Vec::new();
        let destination = TransferDestination {
            conversation_id: conversation_id.clone(),
            task_id: format!("chat:{conversation_id}"),
            participant: participant.clone(),
            delegated_from: None,
            account: account.clone(),
            endpoint,
            provider: kind.label().to_string(),
            model: model_name.clone(),
            local,
            language_supported: true,
            reasoning_supported: false,
            tools: if supports_tools {
                tool_names.clone()
            } else {
                Vec::new()
            },
            context_window: window,
            disclosure: TransferDisclosure::FullProjectHistory,
            cost,
            budget_remaining: None,
        };
        let tool_specs = if supports_tools {
            self.tool_round()
                .tools
                .iter()
                .map(|tool| tool.spec())
                .collect()
        } else {
            Vec::new()
        };
        let request = TransferRequest {
            inventory,
            destination,
            system_instructions: chat_system_instruction(&self.chat_session.system, false, false),
            active_turn: Some(input.clone()),
            tool_specs,
            output_reserve_tokens: CHAT_OUTPUT_RESERVE,
            reasoning_reserve_tokens: 0,
        };
        let prepared = prepare_transfer(&request);
        if let Err(reason) = self.record_prepared_transfer(&prepared, now) {
            let message = self.tf("transfer.error.journal", &[("reason", &reason)]);
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let label = self.tf(
            "transfer.target.label",
            &[("provider", &provider), ("model", &model_name)],
        );
        self.transfer_lookup = Some(TransferLookupState {
            inventory: request.inventory.clone(),
            destination: request.destination.clone(),
            source: TransferSource::Chat,
        });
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

    /// Build a live preview from the actual room transcript visible to the addressed agent.
    pub fn preview_room_transfer(&mut self, participant: &str, prompt: &str) -> CommandOutcome {
        let prompt = prompt.trim().to_string();
        if prompt.is_empty() {
            let message = self.t("transfer.error.empty_input");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let Some(session) = &self.room_session else {
            let message = self.t("room.not_open");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        let Some(info) = session.room.participant(participant).cloned() else {
            let message = self.t("room.error.unknown");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        let binding = session.bindings.get(participant).cloned();
        if binding.is_none() {
            let message = self.tf("room.error.binding", &[("id", participant)]);
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let room = session.room.clone();
        let catalogue = self.effective_catalogue();
        let connection_id = binding
            .as_ref()
            .and_then(|binding| binding.connection().map(str::to_owned));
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
        let endpoint = binding
            .as_ref()
            .map(|binding| binding.endpoint().to_string())
            .or_else(|| {
                connection_id.as_deref().and_then(|id| {
                    catalogue
                        .connections
                        .iter()
                        .find(|connection| connection.id == id)
                        .map(|connection| connection.base_url.clone())
                })
            })
            .unwrap_or_default();
        let local = info.local
            || rc_core::providers::ProviderConnection::new("room", &endpoint).looks_local();
        if !local && !self.settings.agent.allow_remote_models {
            let message = self.t("dev.scope.remote_disabled");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let provider = binding
            .as_ref()
            .map(|binding| binding.provider().to_string())
            .unwrap_or_else(|| info.provider.clone());
        let window = profile.and_then(|profile| profile.effective_context_tokens());
        let language = self.settings.language.clone();
        let conversation_id = format!("room-{}", room.id);
        let inventory = room_inventory(&room, participant, &account, &language, &info.model);
        let prompt_tokens = estimate_tokens(&inventory, Some(&prompt));
        let now = chrono::Local::now().timestamp();
        let cost = if local {
            TransferCost::Free
        } else {
            profile
                .map(|profile| profile.prices_at(now))
                .unwrap_or_default()
                .estimate(prompt_tokens, 0, CHAT_OUTPUT_RESERVE)
                .map(TransferCost::Known)
                .unwrap_or(TransferCost::Unknown)
        };
        let destination = TransferDestination {
            conversation_id: conversation_id.clone(),
            task_id: format!("room:{}", room.id),
            participant: participant.to_string(),
            delegated_from: None,
            account: account.clone(),
            endpoint: endpoint.clone(),
            provider: provider.clone(),
            model: info.model.clone(),
            local,
            language_supported: true,
            reasoning_supported: false,
            tools: Vec::new(),
            context_window: window,
            disclosure: TransferDisclosure::FullProjectHistory,
            cost,
            budget_remaining: None,
        };
        let system = room_system_prompt(self, &info);
        let request = TransferRequest {
            inventory,
            destination,
            system_instructions: system,
            active_turn: Some(prompt.clone()),
            tool_specs: Vec::new(),
            output_reserve_tokens: CHAT_OUTPUT_RESERVE,
            reasoning_reserve_tokens: 0,
        };
        let prepared = prepare_transfer(&request);
        if let Err(reason) = self.record_prepared_transfer(&prepared, now) {
            let message = self.tf("transfer.error.journal", &[("reason", &reason)]);
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let label = self.tf(
            "transfer.target.label",
            &[("provider", &provider), ("model", &info.model)],
        );
        let source = TransferSource::Room {
            participant: participant.to_string(),
        };
        self.transfer_lookup = Some(TransferLookupState {
            inventory: request.inventory.clone(),
            destination: request.destination.clone(),
            source: source.clone(),
        });
        self.pending_transfer = Some(PendingTransfer {
            source,
            request,
            prepared,
            input: prompt,
            placement: None,
            target_label: label,
            target_model: info.model,
        });
        self.dialogs
            .push(Dialog::TransferPreview(TransferPreviewState::default()));
        CommandOutcome::Ok
    }

    pub fn cancel_pending_transfer(&mut self) -> CommandOutcome {
        let Some(pending) = self.pending_transfer.take() else {
            return CommandOutcome::None;
        };
        self.transfer_lookup = None;
        // A cancelled preview is recorded as such so the exact preview cannot silently dispatch.
        let path = self.config_dir().join("transfer-journal.json");
        let mut journal = TransferJournal::load(&path).unwrap_or_default();
        if journal.cancel_transfer(
            pending.prepared.record.digest.as_str(),
            chrono::Local::now().timestamp(),
        ) {
            let _ = journal.save_atomic(&path);
        }
        CommandOutcome::Ok
    }

    fn transfer_journal_path(&self) -> std::path::PathBuf {
        self.config_dir().join("transfer-journal.json")
    }

    fn record_prepared_transfer(
        &self,
        prepared: &PreparedTransfer,
        now: i64,
    ) -> Result<(), String> {
        let path = self.transfer_journal_path();
        let mut journal = if path.exists() {
            TransferJournal::load(&path)?
        } else {
            TransferJournal::new()
        };
        journal.record_prepared(prepared, now);
        journal.save_atomic(&path)
    }

    /// Approve the exact pending preview and hand its payload to the real provider path.
    pub fn confirm_pending_transfer(&mut self) -> CommandOutcome {
        let Some(pending) = self.pending_transfer.take() else {
            return CommandOutcome::None;
        };
        if self.chat_session.input.trim() != pending.input
            && matches!(pending.source, TransferSource::Chat)
        {
            let message = self.t("transfer.error.stale");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let now = chrono::Local::now().timestamp();
        let consent = match pending.prepared.approve_manual(now) {
            Ok(consent) => consent,
            Err(error) => {
                let message = transfer_error_text(self, &error);
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let journal_path = self.transfer_journal_path();
        let mut journal = match TransferJournal::load(&journal_path) {
            Ok(journal) => journal,
            Err(_) if !journal_path.exists() => TransferJournal::new(),
            Err(error) => {
                let message = self.tf("transfer.error.journal", &[("reason", &error)]);
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let conversation_key = pending.request.inventory.conversation_id.clone();
        let lease_owner = match &pending.source {
            TransferSource::Chat => "project-transfer",
            TransferSource::Room { participant } => participant.as_str(),
        };
        let store = self.handover_queue_store();
        let lease = match store.acquire(&conversation_key, lease_owner, now, 30) {
            Ok(lease) => lease,
            Err(error) => {
                let message = self.tf("transfer.error.claim", &[("reason", &error.to_string())]);
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let claim = rc_runtime::project_transfer::TransferWriterClaim {
            conversation_id: pending.request.inventory.conversation_id.clone(),
            task_id: pending.request.inventory.task_id.clone(),
            token: lease.token().to_string(),
            active: true,
        };
        let verifier = &store as &dyn rc_runtime::project_transfer::WriterClaimVerifier;
        let plan = begin_dispatch_transfer(
            &pending.request,
            &pending.prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(verifier),
            &mut journal,
            now,
        );
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                let message = transfer_error_text(self, &error);
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        if let Err(error) = journal.save_atomic(&journal_path) {
            let message = self.tf("transfer.error.journal", &[("reason", &error)]);
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let outcome = match &pending.source {
            TransferSource::Chat => {
                let Some(messages) = plan.messages.clone() else {
                    let message = self.t("transfer.error.stale");
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                };
                self.chat_session.approved_transfer = Some(ApprovedChatTransfer {
                    messages,
                    input: pending.input.clone(),
                    receipt: plan.receipt.clone(),
                });
                self.chat_send_from(pending.placement)
            }
            TransferSource::Room { participant } => {
                let Some(messages) = plan.messages.clone() else {
                    let message = self.t("transfer.error.stale");
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                };
                if let Some(session) = &mut self.room_session {
                    session.approved_transfer = Some(ApprovedRoomTransfer {
                        participant: participant.clone(),
                        prompt: pending.input.clone(),
                        messages,
                        receipt: plan.receipt.clone(),
                    });
                }
                match self.room_send(
                    ComposerChoice::PublicTo(participant.clone()),
                    &pending.input,
                ) {
                    Ok(_) => CommandOutcome::Ok,
                    Err(error) => {
                        if let Some(session) = &mut self.room_session {
                            session.approved_transfer = None;
                        }
                        self.report_error(&error);
                        CommandOutcome::Failed(error)
                    }
                }
            }
        };
        if matches!(outcome, CommandOutcome::Ok) {
            if let Err(error) = complete_dispatch_transfer(&mut journal, plan.receipt) {
                let message = transfer_error_text(self, &error);
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
            let _ = journal.save_atomic(&journal_path);
        }
        outcome
    }

    /// Look up an original at an exact revision after a reduced transfer, rechecking the live
    /// destination consent and conversation on every read.
    pub fn lookup_transfer_original(&self, id: &str, revision: u64) -> Result<String, LookupError> {
        let (inventory, destination, source) = if let Some(pending) = &self.pending_transfer {
            (
                &pending.request.inventory,
                &pending.request.destination,
                &pending.source,
            )
        } else if let Some(lookup) = &self.transfer_lookup {
            (&lookup.inventory, &lookup.destination, &lookup.source)
        } else {
            return Err(LookupError::PermissionDenied);
        };
        let access = LookupAccess {
            participant: destination.participant.clone(),
            account: destination.account.clone(),
            disclosure: destination.disclosure,
        };
        let mut authority =
            |_inventory: &ProjectInventory, _entry: &ProjectEntry, _access: &LookupAccess| {
                // Recheck live destination authorization and the still-open conversation on
                // every single lookup; the earlier inventory is never itself authority.
                if !destination.local
                    && (!self.settings.agent.allow_remote_models || self.chat_is_private())
                {
                    return Err(LookupError::PermissionDenied);
                }
                let live = match source {
                    TransferSource::Chat => {
                        !self.chat_session.conversation_id.is_empty()
                            && inventory.conversation_id == self.chat_session.conversation_id
                    }
                    TransferSource::Room { participant } => self
                        .room()
                        .is_some_and(|room| room.participant(participant).is_some()),
                };
                if !live {
                    return Err(LookupError::PermissionDenied);
                }
                Ok(())
            };
        let entry = rc_runtime::project_transfer::lookup_original(
            inventory,
            id,
            revision,
            &access,
            &mut authority,
        )?;
        Ok(entry.content.clone())
    }
}

fn transfer_error_text(model: &Model, error: &TransferDispatchError) -> String {
    model.t(error.code())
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
                .any(|e| e.content.contains("SOUKROMÁ"))
        );
    }
}
