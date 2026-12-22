//! CHAT.3a.1 headless project-transfer inventory and fit decision.
//!
//! This module is deliberately pure: it assembles a revisioned inventory of the
//! authorized project history, remeasures the complete request against a destination's
//! explicit window and returns a fit decision. No network, provider or settings write
//! happens here. An unknown window is never treated as unlimited; an excerpt-only
//! disclosure grant cannot silently become full project-history permission.

use crate::chat_context::{ProjectionError, WindowShare, framed_prompt_tokens, project};
pub mod live;

use rc_llm::{Message, Role, ToolSpec};
use serde::{Deserialize, Serialize};

pub const INVENTORY_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum EntryKind {
    Requirement,
    Correction,
    Decision,
    RejectedApproach,
    FailedAttempt,
    TestResult,
    ArtifactRevision,
    OpenQuestion,
    ConfirmedEffect,
    PendingOperation,
    PartialText,
    Exchange,
    WorkspaceRevision,
}

impl EntryKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Requirement => "requirement",
            Self::Correction => "correction",
            Self::Decision => "decision",
            Self::RejectedApproach => "rejected_approach",
            Self::FailedAttempt => "failed_attempt",
            Self::TestResult => "test_result",
            Self::ArtifactRevision => "artifact_revision",
            Self::OpenQuestion => "open_question",
            Self::ConfirmedEffect => "confirmed_effect",
            Self::PendingOperation => "pending_operation",
            Self::PartialText => "partial_text",
            Self::Exchange => "exchange",
            Self::WorkspaceRevision => "workspace_revision",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryRole {
    User,
    Assistant,
    System,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryAudience {
    Project,
    Private,
    Participants(Vec<String>),
    Accounts(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryAccess {
    Included,
    ReferenceOnly,
    Redacted(String),
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectEntry {
    pub id: String,
    pub revision: u64,
    pub kind: EntryKind,
    pub role: EntryRole,
    pub author: String,
    pub content: String,
    pub access: EntryAccess,
    /// Essential evidence blocks continuation when its content is unavailable.
    pub essential: bool,
    pub partial: bool,
    pub attachment: Option<String>,
}

impl ProjectEntry {
    pub fn included(
        id: impl Into<String>,
        revision: u64,
        kind: EntryKind,
        role: EntryRole,
        author: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            revision,
            kind,
            role,
            author: author.into(),
            content: content.into(),
            access: EntryAccess::Included,
            essential: false,
            partial: false,
            attachment: None,
        }
    }

    pub fn essential(mut self) -> Self {
        self.essential = true;
        self
    }

    pub fn partial(mut self) -> Self {
        self.partial = true;
        self
    }

    pub fn with_attachment(mut self, attachment: impl Into<String>) -> Self {
        self.attachment = Some(attachment.into());
        self
    }

    /// True when the entry is visible to this receiving participant/account.
    pub fn visible_to(&self, participant: &str, account: &str, audience: &EntryAudience) -> bool {
        match audience {
            EntryAudience::Project => true,
            EntryAudience::Private => false,
            EntryAudience::Participants(ids) => ids.iter().any(|id| id == participant),
            EntryAudience::Accounts(ids) => ids.iter().any(|id| id == account),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceEntry {
    pub entry: ProjectEntry,
    pub audience: EntryAudience,
}

impl SourceEntry {
    pub fn project(entry: ProjectEntry) -> Self {
        Self {
            entry,
            audience: EntryAudience::Project,
        }
    }

    pub fn private(entry: ProjectEntry) -> Self {
        Self {
            entry,
            audience: EntryAudience::Private,
        }
    }

    pub fn for_participants(entry: ProjectEntry, participants: &[&str]) -> Self {
        Self {
            entry,
            audience: EntryAudience::Participants(
                participants.iter().map(|id| (*id).to_string()).collect(),
            ),
        }
    }

    pub fn for_accounts(entry: ProjectEntry, accounts: &[&str]) -> Self {
        Self {
            entry,
            audience: EntryAudience::Accounts(
                accounts.iter().map(|id| (*id).to_string()).collect(),
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRevision {
    pub branch: String,
    pub revision: String,
    pub changed_files: Vec<String>,
    pub verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInventory {
    pub version: u32,
    pub revision: u64,
    pub conversation_id: String,
    pub task_id: String,
    pub source_participant: String,
    pub source_model: String,
    /// Audience this inventory was built for; every later lookup rechecks it.
    pub receiving_participant: String,
    pub receiving_account: String,
    pub language: String,
    pub reasoning: bool,
    pub required_tools: Vec<String>,
    pub source_compressed_view: bool,
    pub entries: Vec<ProjectEntry>,
    pub workspace: Option<WorkspaceRevision>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InventoryRequest {
    pub revision: u64,
    pub conversation_id: String,
    pub task_id: String,
    pub source_participant: String,
    pub source_model: String,
    pub source_account: String,
    pub destination_participant: String,
    pub destination_account: String,
    pub language: String,
    pub reasoning: bool,
    pub required_tools: Vec<String>,
    pub source_compressed_view: bool,
    pub workspace: Option<WorkspaceRevision>,
}

/// Build the revisioned inventory for one receiving participant and account. Entries not
/// visible to that audience never enter the inventory, so a private marker cannot leak
/// into a later preview, lookup index or payload.
pub fn build_inventory(request: InventoryRequest, source: Vec<SourceEntry>) -> ProjectInventory {
    let entries = source
        .into_iter()
        .filter(|item| {
            item.entry.visible_to(
                &request.destination_participant,
                &request.destination_account,
                &item.audience,
            )
        })
        .map(|item| item.entry)
        .collect();
    ProjectInventory {
        version: INVENTORY_VERSION,
        revision: request.revision,
        conversation_id: request.conversation_id,
        task_id: request.task_id,
        source_participant: request.source_participant,
        source_model: request.source_model,
        receiving_participant: request.destination_participant,
        receiving_account: request.destination_account,
        language: request.language,
        reasoning: request.reasoning,
        required_tools: request.required_tools,
        source_compressed_view: request.source_compressed_view,
        entries,
        workspace: request.workspace,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferDisclosure {
    FullProjectHistory,
    ExcerptOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferCost {
    Free,
    Known(u64),
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferDestination {
    pub conversation_id: String,
    pub task_id: String,
    pub participant: String,
    /// On delegation, the previous agent identity; both identities are recorded.
    pub delegated_from: Option<String>,
    pub account: String,
    pub endpoint: String,
    pub provider: String,
    pub model: String,
    pub local: bool,
    pub language_supported: bool,
    pub reasoning_supported: bool,
    pub tools: Vec<String>,
    /// `None` is an unknown window, never an unlimited one.
    pub context_window: Option<u64>,
    pub disclosure: TransferDisclosure,
    pub cost: TransferCost,
    pub budget_remaining: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TransferRequest {
    pub inventory: ProjectInventory,
    pub destination: TransferDestination,
    pub system_instructions: String,
    /// Current turn when it is not already the last inventory entry.
    pub active_turn: Option<String>,
    pub tool_specs: Vec<ToolSpec>,
    /// Total output allowance; reasoning is counted inside this shared budget once.
    pub output_reserve_tokens: u64,
    pub reasoning_reserve_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OmissionReason {
    ReferenceOnly,
    Redacted(String),
    Unavailable(String),
    Capacity,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Omission {
    pub id: String,
    pub revision: u64,
    pub reason: OmissionReason,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupReference {
    pub id: String,
    pub revision: u64,
    pub kind: EntryKind,
    pub role: EntryRole,
    pub author: String,
    pub tokens: u64,
    pub essential: bool,
    pub partial: bool,
    pub attachment: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferPauseReason {
    UnknownContextWindow,
    ConversationMismatch,
    TaskMismatch,
    ParticipantMismatch,
    ExcerptOnlyGrant,
    MissingEssentialSource(String),
    LanguageUnsupported,
    ReasoningUnsupported,
    MissingTool(String),
    ReasoningBudgetDoesNotFit,
    UnknownPrice,
    BudgetExceeded,
    MandatoryOverflow {
        shortfall_tokens: u64,
        component: crate::chat_context::WindowShortfall,
    },
}

impl TransferPauseReason {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownContextWindow => "handover.pause.unknown_context",
            Self::ConversationMismatch => "handover.pause.conversation",
            Self::TaskMismatch => "handover.pause.task",
            Self::ParticipantMismatch => "handover.pause.participant",
            Self::ExcerptOnlyGrant => "handover.pause.excerpt_only",
            Self::MissingEssentialSource(_) => "handover.pause.missing_source",
            Self::LanguageUnsupported => "handover.pause.language",
            Self::ReasoningUnsupported => "handover.pause.reasoning",
            Self::MissingTool(_) => "handover.pause.tool",
            Self::ReasoningBudgetDoesNotFit => "handover.pause.reasoning_budget",
            Self::UnknownPrice => "handover.pause.unknown_price",
            Self::BudgetExceeded => "handover.pause.budget",
            Self::MandatoryOverflow { .. } => "handover.pause.mandatory_overflow",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FitDecision {
    FullHistory,
    ReducedContextWithLookup {
        shortfall_tokens: u64,
        lookup: Vec<LookupReference>,
    },
    Paused {
        reason: TransferPauseReason,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferPreview {
    pub conversation_id: String,
    pub task_id: String,
    pub source_participant: String,
    pub destination_participant: String,
    pub delegated_from: Option<String>,
    pub destination_account: String,
    pub destination_endpoint: String,
    pub destination_provider: String,
    pub destination_model: String,
    pub language: String,
    pub reasoning_required: bool,
    pub required_tools: Vec<String>,
    pub inventory_revision: u64,
    pub source_compressed_view: bool,
    pub disclosure: TransferDisclosure,
    pub stored_history_tokens: u64,
    pub projected_outgoing_tokens: u64,
    pub working_context_tokens: Option<u64>,
    pub usable_tokens: Option<u64>,
    pub reserved_output_tokens: u64,
    pub reasoning_reserve_tokens: u64,
    pub tool_schema_tokens: u64,
    pub tool_result_reserve_tokens: u64,
    pub instructions_tokens: u64,
    pub active_turn_tokens: u64,
    pub history_tokens: u64,
    pub omissions: Vec<Omission>,
    pub included_entry_ids: Vec<(String, u64)>,
    /// Space left in the target window after this exact projected outgoing request.
    #[serde(default)]
    pub remaining_context_tokens: Option<u64>,
    /// How much the original authorized history exceeded the target window (reduced transfers).
    #[serde(default)]
    pub shortfall_tokens: Option<u64>,
    pub estimated_cost: TransferCost,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TransferFit {
    pub decision: FitDecision,
    pub preview: TransferPreview,
    /// The exact complete payload only when the decision is `FullHistory`.
    pub messages: Option<Vec<Message>>,
}

fn message_with_provenance(entry: &ProjectEntry) -> Message {
    let role = match entry.role {
        EntryRole::User => Role::User,
        EntryRole::Assistant => Role::Assistant,
        EntryRole::System => Role::System,
    };
    let partial = if entry.partial { " partial" } else { "" };
    let attachment = entry
        .attachment
        .as_ref()
        .map(|reference| format!(" attachment={reference}"))
        .unwrap_or_default();
    let content = format!(
        "[{} r{} {}{}{}] {}",
        entry.id,
        entry.revision,
        entry.kind.label(),
        partial,
        attachment,
        entry.content
    );
    match role {
        Role::User => Message::user(content),
        Role::Assistant => Message::assistant(content),
        Role::System => Message::system(content),
        Role::Tool => Message::user(content),
    }
}

/// Remeasure the complete authorized request and decide whether the full history fits,
/// technical reduction with lookup is required, or continuation must pause.
pub fn decide_transfer(request: &TransferRequest) -> TransferFit {
    let inventory = &request.inventory;
    let destination = &request.destination;
    let mut omissions = Vec::new();
    let mut lookup = Vec::new();
    let mut messages = vec![Message::system(request.system_instructions.clone())];

    let mut paused = None;
    if inventory.conversation_id != destination.conversation_id {
        paused = Some(TransferPauseReason::ConversationMismatch);
    } else if inventory.task_id != destination.task_id {
        paused = Some(TransferPauseReason::TaskMismatch);
    } else if inventory.receiving_account != destination.account
        || inventory.receiving_participant != destination.participant
        || destination.delegated_from.as_ref()
            != (destination.participant != inventory.source_participant)
                .then_some(&inventory.source_participant)
    {
        paused = Some(TransferPauseReason::ParticipantMismatch);
    } else if destination.disclosure != TransferDisclosure::FullProjectHistory {
        paused = Some(TransferPauseReason::ExcerptOnlyGrant);
    } else if !destination.language_supported {
        paused = Some(TransferPauseReason::LanguageUnsupported);
    } else if inventory.reasoning && !destination.reasoning_supported {
        paused = Some(TransferPauseReason::ReasoningUnsupported);
    } else if let Some(missing) = inventory
        .required_tools
        .iter()
        .find(|tool| !destination.tools.iter().any(|available| available == *tool))
    {
        paused = Some(TransferPauseReason::MissingTool(missing.clone()));
    } else if inventory.reasoning
        && request.reasoning_reserve_tokens > request.output_reserve_tokens
    {
        paused = Some(TransferPauseReason::ReasoningBudgetDoesNotFit);
    }

    // Collect the authorized entries in original order. An essential entry whose content is
    // redacted, reference-only or unavailable blocks continuation before any measurement.
    let authorized = &inventory.entries;
    let active_from_entries = request.active_turn.is_none();
    let mut included_entries: Vec<&ProjectEntry> = Vec::new();
    for entry in authorized {
        lookup.push(LookupReference {
            id: entry.id.clone(),
            revision: entry.revision,
            kind: entry.kind,
            role: entry.role,
            author: entry.author.clone(),
            tokens: message_with_provenance(entry)
                .content
                .chars()
                .count()
                .div_ceil(4) as u64
                + 4,
            essential: entry.essential,
            partial: entry.partial,
            attachment: entry.attachment.clone(),
        });
        match &entry.access {
            EntryAccess::Included => included_entries.push(entry),
            EntryAccess::ReferenceOnly => {
                if entry.essential {
                    paused.get_or_insert_with(|| {
                        TransferPauseReason::MissingEssentialSource(entry.id.clone())
                    });
                } else {
                    omissions.push(Omission {
                        id: entry.id.clone(),
                        revision: entry.revision,
                        reason: OmissionReason::ReferenceOnly,
                    });
                }
            }
            EntryAccess::Redacted(reason) => {
                if entry.essential {
                    paused.get_or_insert_with(|| {
                        TransferPauseReason::MissingEssentialSource(entry.id.clone())
                    });
                } else {
                    omissions.push(Omission {
                        id: entry.id.clone(),
                        revision: entry.revision,
                        reason: OmissionReason::Redacted(reason.clone()),
                    });
                }
            }
            EntryAccess::Unavailable(reason) => {
                if entry.essential {
                    paused.get_or_insert_with(|| {
                        TransferPauseReason::MissingEssentialSource(entry.id.clone())
                    });
                } else {
                    omissions.push(Omission {
                        id: entry.id.clone(),
                        revision: entry.revision,
                        reason: OmissionReason::Unavailable(reason.clone()),
                    });
                }
            }
        }
    }
    if active_from_entries {
        if let Some(last) = included_entries.pop() {
            messages.extend(
                included_entries
                    .iter()
                    .map(|entry| message_with_provenance(entry)),
            );
            messages.push(message_with_provenance(last));
            included_entries.push(last);
        } else {
            messages.push(Message::user("Continue the current project.".to_string()));
        }
    } else {
        messages.extend(
            included_entries
                .iter()
                .map(|entry| message_with_provenance(entry)),
        );
        messages.push(Message::user(
            request.active_turn.clone().unwrap_or_default(),
        ));
    }
    let current = messages.len().saturating_sub(1).max(1);
    let prior = &messages[1..current];
    // Common preview fields, filled below when the window is known.
    let full_prompt_tokens = framed_prompt_tokens(&messages);
    let mut preview = TransferPreview {
        conversation_id: inventory.conversation_id.clone(),
        task_id: inventory.task_id.clone(),
        source_participant: inventory.source_participant.clone(),
        destination_participant: destination.participant.clone(),
        delegated_from: destination.delegated_from.clone(),
        destination_account: destination.account.clone(),
        destination_endpoint: destination.endpoint.clone(),
        destination_provider: destination.provider.clone(),
        destination_model: destination.model.clone(),
        language: inventory.language.clone(),
        reasoning_required: inventory.reasoning,
        required_tools: inventory.required_tools.clone(),
        inventory_revision: inventory.revision,
        source_compressed_view: inventory.source_compressed_view,
        disclosure: destination.disclosure,
        stored_history_tokens: full_prompt_tokens,
        projected_outgoing_tokens: full_prompt_tokens,
        working_context_tokens: destination.context_window,
        usable_tokens: None,
        reserved_output_tokens: request.output_reserve_tokens,
        reasoning_reserve_tokens: request.reasoning_reserve_tokens,
        tool_schema_tokens: 0,
        tool_result_reserve_tokens: 0,
        instructions_tokens: 0,
        active_turn_tokens: 0,
        history_tokens: framed_prompt_tokens(prior),
        omissions: omissions.clone(),
        included_entry_ids: included_entries
            .iter()
            .map(|entry| (entry.id.clone(), entry.revision))
            .collect(),
        remaining_context_tokens: None,
        shortfall_tokens: None,
        estimated_cost: destination.cost,
    };

    // Cost/budget checks are independent of the window once a route has a price.
    if paused.is_none() {
        match destination.cost {
            TransferCost::Unknown if !destination.local => {
                paused = Some(TransferPauseReason::UnknownPrice);
            }
            TransferCost::Known(cost) => {
                if let Some(remaining) = destination.budget_remaining
                    && cost > remaining
                {
                    paused = Some(TransferPauseReason::BudgetExceeded);
                }
            }
            _ => {}
        }
    }

    let Some(window) = destination.context_window else {
        return finish(
            paused.unwrap_or(TransferPauseReason::UnknownContextWindow),
            preview,
            None,
        );
    };
    let projection = project(
        &messages,
        current,
        window,
        request.output_reserve_tokens,
        &request.tool_specs,
    );
    match projection {
        Err(ProjectionError::Incomplete) => finish(
            TransferPauseReason::MandatoryOverflow {
                shortfall_tokens: 0,
                component: crate::chat_context::WindowShortfall::Turn,
            },
            preview,
            None,
        ),
        Err(ProjectionError::TooSmall { share, shortfall }) => {
            fill_share(&mut preview, share);
            finish(
                paused.unwrap_or(TransferPauseReason::MandatoryOverflow {
                    shortfall_tokens: share.occupied().saturating_sub(window),
                    component: shortfall,
                }),
                preview,
                None,
            )
        }
        Ok(projection) => {
            let share = projection.share;
            fill_share(&mut preview, share);
            preview.usable_tokens = Some(share.remaining());
            let full_history = framed_prompt_tokens(prior);
            let full_occupied = share
                .required()
                .saturating_add(share.reserved_output)
                .saturating_add(share.tool_schema)
                .saturating_add(share.tool_result_reserve)
                .saturating_add(full_history);
            preview.projected_outgoing_tokens = full_occupied;
            preview.remaining_context_tokens = Some(window.saturating_sub(full_occupied));
            preview.history_tokens = full_history;
            preview.included_entry_ids = included_entries
                .iter()
                .map(|entry| (entry.id.clone(), entry.revision))
                .collect();
            if let Some(reason) = paused {
                return finish(reason, preview, None);
            }
            if full_occupied <= window {
                return TransferFit {
                    decision: FitDecision::FullHistory,
                    preview,
                    messages: Some(projection.messages),
                };
            }
            // When mandatory evidence alone cannot fit, report the shortfall instead of
            // pretending that reducing older context can help.
            let essential_prior: Vec<Message> = prior
                .iter()
                .zip(&included_entries)
                .filter(|(_, entry)| entry.essential)
                .map(|(message, _)| message.clone())
                .collect();
            let essential_occupied = share
                .required()
                .saturating_add(share.reserved_output)
                .saturating_add(share.tool_schema)
                .saturating_add(share.tool_result_reserve)
                .saturating_add(framed_prompt_tokens(&essential_prior));
            if essential_occupied > window {
                return finish(
                    TransferPauseReason::MandatoryOverflow {
                        shortfall_tokens: essential_occupied - window,
                        component: crate::chat_context::WindowShortfall::Turn,
                    },
                    preview,
                    None,
                );
            }
            // Technical fallback keeps every essential entry and the active turn exactly, and
            // leaves the remaining authorized entries reachable through the lookup index.
            let mut reduced_input = Vec::with_capacity(essential_prior.len() + 2);
            if let Some(system) = messages.first() {
                reduced_input.push(system.clone());
            }
            reduced_input.extend(essential_prior.iter().cloned());
            if let Some(active) = messages.last() {
                reduced_input.push(active.clone());
            }
            let reduced_current = reduced_input.len().saturating_sub(1).max(1);
            let reduced_projection = project(
                &reduced_input,
                reduced_current,
                window,
                request.output_reserve_tokens,
                &request.tool_specs,
            );
            let Ok(reduced_projection) = reduced_projection else {
                return finish(
                    TransferPauseReason::MandatoryOverflow {
                        shortfall_tokens: essential_occupied - window,
                        component: crate::chat_context::WindowShortfall::Turn,
                    },
                    preview,
                    None,
                );
            };
            fill_share(&mut preview, reduced_projection.share);
            preview.projected_outgoing_tokens = reduced_projection.share.occupied();
            preview.remaining_context_tokens = Some(reduced_projection.share.remaining());
            preview.shortfall_tokens = Some(full_occupied - window);
            let projected = reduced_projection.messages;
            preview.included_entry_ids.clear();
            for (index, entry) in included_entries.iter().enumerate() {
                if entry.essential || index >= prior.len() {
                    preview
                        .included_entry_ids
                        .push((entry.id.clone(), entry.revision));
                } else {
                    preview.omissions.push(Omission {
                        id: entry.id.clone(),
                        revision: entry.revision,
                        reason: OmissionReason::Capacity,
                    });
                }
            }
            TransferFit {
                decision: FitDecision::ReducedContextWithLookup {
                    shortfall_tokens: full_occupied - window,
                    lookup,
                },
                preview,
                messages: Some(projected),
            }
        }
    }
}

fn fill_share(preview: &mut TransferPreview, share: WindowShare) {
    preview.usable_tokens = Some(share.remaining());
    preview.instructions_tokens = share.instructions;
    preview.active_turn_tokens = share.active_turn;
    preview.reserved_output_tokens = share.reserved_output;
    preview.tool_schema_tokens = share.tool_schema;
    preview.tool_result_reserve_tokens = share.tool_result_reserve;
    preview.history_tokens = share.history;
}

fn finish(
    reason: TransferPauseReason,
    preview: TransferPreview,
    share: Option<WindowShare>,
) -> TransferFit {
    if let Some(share) = share {
        let mut preview = preview;
        fill_share(&mut preview, share);
        return TransferFit {
            decision: FitDecision::Paused { reason },
            preview,
            messages: None,
        };
    }
    TransferFit {
        decision: FitDecision::Paused { reason },
        preview,
        messages: None,
    }
}

// ---------------------------------------------------------------- preview / consent / dispatch

pub const TRANSFER_PROTOCOL_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferMode {
    FullHistory,
    ReducedContextWithLookup,
}

impl TransferMode {
    pub fn code(self) -> &'static str {
        match self {
            Self::FullHistory => "handover.mode.full_history",
            Self::ReducedContextWithLookup => "handover.mode.reduced_lookup",
        }
    }
}

/// What the owner is shown and approves. The digest binds the exact inventory, destination,
/// payload, disclosure, reserves and fit decision, so any change invalidates the preview.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransferPreviewRecord {
    pub version: u32,
    pub digest: String,
    pub inventory_revision: u64,
    pub decision: FitDecision,
    pub preview: TransferPreview,
}

impl TransferPreviewRecord {
    pub fn mode(&self) -> Option<TransferMode> {
        match self.decision {
            FitDecision::FullHistory => Some(TransferMode::FullHistory),
            FitDecision::ReducedContextWithLookup { .. } => {
                Some(TransferMode::ReducedContextWithLookup)
            }
            FitDecision::Paused { .. } => None,
        }
    }

    pub fn pause_reason(&self) -> Option<&TransferPauseReason> {
        match &self.decision {
            FitDecision::Paused { reason } => Some(reason),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreparedTransfer {
    pub record: TransferPreviewRecord,
    pub messages: Option<Vec<Message>>,
    pub lookup: Vec<LookupReference>,
}

impl PreparedTransfer {
    pub fn approve_manual(
        &self,
        approved_at: i64,
    ) -> Result<TransferConsent, TransferDispatchError> {
        if let Some(reason) = self.record.pause_reason() {
            return Err(TransferDispatchError::Paused(reason.clone()));
        }
        Ok(TransferConsent::Manual {
            preview_digest: self.record.digest.clone(),
            approved_at,
        })
    }

    pub fn approve_automatic(
        &self,
        scope: &PreapprovedTransferScope,
        now: i64,
    ) -> Result<TransferConsent, TransferDispatchError> {
        if let Some(reason) = self.record.pause_reason() {
            return Err(TransferDispatchError::Paused(reason.clone()));
        }
        if scope.expires_at.is_some_and(|expires| now > expires) {
            return Err(TransferDispatchError::ScopeExpired);
        }
        if !scope.matches(self, now) {
            return Err(TransferDispatchError::ScopeMismatch);
        }
        Ok(TransferConsent::Automatic {
            scope_id: scope.id.clone(),
            preview_digest: self.record.digest.clone(),
            approved_at: now,
        })
    }
}

/// Explicit manual consent, or automatic consent restricted to a pre-approved scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferConsent {
    Manual {
        preview_digest: String,
        approved_at: i64,
    },
    Automatic {
        scope_id: String,
        preview_digest: String,
        approved_at: i64,
    },
}

impl TransferConsent {
    pub fn preview_digest(&self) -> &str {
        match self {
            Self::Manual { preview_digest, .. } | Self::Automatic { preview_digest, .. } => {
                preview_digest
            }
        }
    }

    pub fn approved_at(&self) -> i64 {
        match self {
            Self::Manual { approved_at, .. } | Self::Automatic { approved_at, .. } => *approved_at,
        }
    }
}

/// A pre-approved automatic takeover allowance. A remembered route preference is not a scope;
/// the destination, transfer mode, disclosure and budget must all match.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreapprovedTransferScope {
    pub id: String,
    pub conversation_id: String,
    pub task_id: String,
    pub source_participant: String,
    pub destination_participant: String,
    pub account: String,
    pub endpoint: String,
    pub provider: String,
    pub model: String,
    pub mode: TransferMode,
    pub disclosure: TransferDisclosure,
    pub max_cost: Option<u64>,
    pub max_outgoing_tokens: Option<u64>,
    pub expires_at: Option<i64>,
}

impl PreapprovedTransferScope {
    pub fn matches(&self, prepared: &PreparedTransfer, now: i64) -> bool {
        if self.expires_at.is_some_and(|expires| now > expires) {
            return false;
        }
        let preview = &prepared.record.preview;
        let Some(mode) = prepared.record.mode() else {
            return false;
        };
        if self.mode != mode
            || self.disclosure != TransferDisclosure::FullProjectHistory
            || preview.disclosure != self.disclosure
            || preview.conversation_id != self.conversation_id
            || preview.task_id != self.task_id
            || preview.source_participant != self.source_participant
            || preview.destination_participant != self.destination_participant
            || preview.destination_account != self.account
            || preview.destination_endpoint != self.endpoint
            || preview.destination_provider != self.provider
            || preview.destination_model != self.model
        {
            return false;
        }
        let cost_ok = match preview.estimated_cost {
            TransferCost::Free => true,
            TransferCost::Known(cost) => self.max_cost.is_none_or(|max| cost <= max),
            TransferCost::Unknown => false,
        };
        if !cost_ok {
            return false;
        }
        self.max_outgoing_tokens
            .is_none_or(|max| preview.projected_outgoing_tokens <= max)
    }
}

/// A single-writer claim rechecked immediately before dispatch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferWriterClaim {
    pub conversation_id: String,
    pub task_id: String,
    pub token: String,
    pub active: bool,
}

/// Authoritative check that the presented single-writer token is still the live holder.
/// `HandoverQueueStore` verifies the exact on-disk lease token, conversation and deadline.
pub trait WriterClaimVerifier {
    fn still_holds(&self, conversation: &str, task_id: &str, token: &str, now: i64) -> bool;
}

impl WriterClaimVerifier for rc_core::handover_queue::HandoverQueueStore {
    fn still_holds(&self, conversation: &str, _task_id: &str, token: &str, now: i64) -> bool {
        self.lease_is_held_by(conversation, token, now)
    }
}

/// Adapter that verifies a held `HandoverLease` directly (token, conversation and deadline).
pub struct LeaseClaimVerifier<'a> {
    pub lease: &'a rc_core::handover_queue::HandoverLease,
}

impl WriterClaimVerifier for LeaseClaimVerifier<'_> {
    fn still_holds(&self, conversation: &str, _task_id: &str, token: &str, now: i64) -> bool {
        self.lease.conversation() == conversation
            && self.lease.token() == token
            && self.lease.is_still_owned_at(now)
    }
}

/// One metadata row of the delivered transfer, used by the paged history browser. Content is
/// never duplicated here; it is fetched through the live permission-checked lookup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferManifestEntry {
    pub id: String,
    pub revision: u64,
    pub author: String,
    pub role: EntryRole,
    pub kind: EntryKind,
    pub included: bool,
    #[serde(default)]
    pub omission_reason: Option<OmissionReason>,
    pub lookup_available: bool,
    /// SHA-256 of the exact original content at this id/revision; lookup refuses changed text.
    #[serde(default)]
    pub content_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferDispatchReceipt {
    pub version: u32,
    pub transfer_id: String,
    pub preview_digest: String,
    pub inventory_revision: u64,
    pub conversation_id: String,
    pub task_id: String,
    pub source_participant: String,
    pub destination_participant: String,
    pub destination_account: String,
    pub destination_endpoint: String,
    pub destination_provider: String,
    pub destination_model: String,
    pub mode: TransferMode,
    pub outgoing_messages: usize,
    pub history_tokens: u64,
    pub projected_outgoing_tokens: u64,
    pub lookup_entries: usize,
    pub estimated_cost: TransferCost,
    pub dispatched_at: i64,
    /// Evidence of past effects carried with the transfer; never replayed.
    pub carried_receipts: Vec<String>,
    /// Ordered metadata manifest of included and omitted entries (no content).
    #[serde(default)]
    pub manifest: Vec<TransferManifestEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferPhase {
    Prepared,
    Approved,
    /// Handed to the internal send path; the provider request has not been started yet.
    Dispatching,
    /// The provider request was actually started; its result is not confirmed yet.
    ProviderStarted,
    /// The provider result was confirmed and the receipt stored.
    Dispatched,
    Cancelled,
}

/// Durable lifecycle record for one prepared transfer. It carries identity, digest, phase and
/// timestamps only: no credentials, provider reasoning or conversation content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferLifecycleRecord {
    pub version: u32,
    pub transfer_id: String,
    pub preview_digest: String,
    pub inventory_revision: u64,
    pub conversation_id: String,
    pub task_id: String,
    pub destination_participant: String,
    pub destination_account: String,
    pub destination_endpoint: String,
    pub destination_provider: String,
    pub destination_model: String,
    pub mode: Option<TransferMode>,
    pub phase: TransferPhase,
    pub prepared_at: i64,
    pub approved_at: Option<i64>,
    pub dispatch_started_at: Option<i64>,
    #[serde(default)]
    pub provider_started_at: Option<i64>,
    pub dispatched_at: Option<i64>,
    pub receipt: Option<TransferDispatchReceipt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferJournal {
    pub version: u32,
    pub receipts: Vec<TransferDispatchReceipt>,
    #[serde(default)]
    pub transfers: Vec<TransferLifecycleRecord>,
}

impl Default for TransferJournal {
    fn default() -> Self {
        Self {
            version: TRANSFER_PROTOCOL_VERSION,
            receipts: Vec::new(),
            transfers: Vec::new(),
        }
    }
}

fn transfer_id_for_digest(digest: &str) -> String {
    format!("transfer-{}", &digest[..digest.len().min(16)])
}

fn lifecycle_record(prepared: &PreparedTransfer, at: i64) -> TransferLifecycleRecord {
    let preview = &prepared.record.preview;
    TransferLifecycleRecord {
        version: TRANSFER_PROTOCOL_VERSION,
        transfer_id: transfer_id_for_digest(&prepared.record.digest),
        preview_digest: prepared.record.digest.clone(),
        inventory_revision: prepared.record.inventory_revision,
        conversation_id: preview.conversation_id.clone(),
        task_id: preview.task_id.clone(),
        destination_participant: preview.destination_participant.clone(),
        destination_account: preview.destination_account.clone(),
        destination_endpoint: preview.destination_endpoint.clone(),
        destination_provider: preview.destination_provider.clone(),
        destination_model: preview.destination_model.clone(),
        mode: prepared.record.mode(),
        phase: TransferPhase::Prepared,
        prepared_at: at,
        approved_at: None,
        dispatch_started_at: None,
        provider_started_at: None,
        dispatched_at: None,
        receipt: None,
    }
}

impl TransferJournal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn receipt_for_digest(&self, digest: &str) -> Option<&TransferDispatchReceipt> {
        self.receipts
            .iter()
            .find(|receipt| receipt.preview_digest == digest)
    }

    pub fn record(&mut self, receipt: TransferDispatchReceipt) {
        self.receipts.push(receipt);
    }

    pub fn lifecycle_for_digest(&self, digest: &str) -> Option<&TransferLifecycleRecord> {
        self.transfers
            .iter()
            .find(|record| record.preview_digest == digest)
    }

    pub fn lifecycle_for_id(&self, transfer_id: &str) -> Option<&TransferLifecycleRecord> {
        self.transfers
            .iter()
            .find(|record| record.transfer_id == transfer_id)
    }

    /// Remember the preview as prepared (without downgrading a later phase).
    pub fn record_prepared(
        &mut self,
        prepared: &PreparedTransfer,
        at: i64,
    ) -> &TransferLifecycleRecord {
        if let Some(index) = self
            .transfers
            .iter()
            .position(|record| record.preview_digest == prepared.record.digest)
        {
            if matches!(self.transfers[index].phase, TransferPhase::Cancelled) {
                self.transfers[index] = lifecycle_record(prepared, at);
            }
            return &self.transfers[index];
        }
        self.transfers.push(lifecycle_record(prepared, at));
        self.transfers.last().expect("just pushed")
    }

    /// Record explicit approval for a dispatchable preview. A cancelled or already dispatching
    /// transfer cannot be re-approved in place.
    pub fn record_approval(
        &mut self,
        prepared: &PreparedTransfer,
        consent: &TransferConsent,
        at: i64,
    ) -> Result<(), TransferDispatchError> {
        if let Some(reason) = prepared.record.pause_reason() {
            return Err(TransferDispatchError::Paused(reason.clone()));
        }
        if consent.preview_digest() != prepared.record.digest {
            return Err(TransferDispatchError::ConsentDigestMismatch);
        }
        if let Some(index) = self
            .transfers
            .iter()
            .position(|record| record.preview_digest == prepared.record.digest)
        {
            match self.transfers[index].phase {
                TransferPhase::Dispatched => {
                    let receipt = self.transfers[index]
                        .receipt
                        .clone()
                        .or_else(|| self.receipt_for_digest(&prepared.record.digest).cloned());
                    return Err(match receipt {
                        Some(receipt) => {
                            TransferDispatchError::AlreadyDispatched(Box::new(receipt))
                        }
                        None => TransferDispatchError::ConsentRequired,
                    });
                }
                TransferPhase::Dispatching | TransferPhase::ProviderStarted => {
                    return Err(TransferDispatchError::OutcomeUnknown(Box::new(
                        self.transfers[index].clone(),
                    )));
                }
                TransferPhase::Cancelled => return Err(TransferDispatchError::Cancelled),
                TransferPhase::Prepared | TransferPhase::Approved => {
                    self.transfers[index].phase = TransferPhase::Approved;
                    self.transfers[index].approved_at = Some(at);
                    return Ok(());
                }
            }
        }
        let mut record = lifecycle_record(prepared, at);
        record.phase = TransferPhase::Approved;
        record.approved_at = Some(at);
        self.transfers.push(record);
        Ok(())
    }

    /// Explicit cancellation before dispatch. A dispatching transfer may already have reached
    /// the provider and cannot be cancelled blindly; its outcome remains unknown.
    pub fn cancel_transfer(&mut self, digest: &str, at: i64) -> bool {
        let Some(record) = self
            .transfers
            .iter_mut()
            .find(|record| record.preview_digest == digest)
        else {
            return false;
        };
        if matches!(
            record.phase,
            TransferPhase::Prepared | TransferPhase::Approved
        ) {
            record.phase = TransferPhase::Cancelled;
            record.approved_at = record.approved_at.or(Some(at));
            return true;
        }
        false
    }

    /// Record that the provider request actually started. Only a live, lease-held
    /// Dispatching record can advance; an already started or completed record is never rewound.
    pub fn mark_provider_started(
        &mut self,
        digest: &str,
        now: i64,
    ) -> Result<(), TransferDispatchError> {
        let Some(record) = self
            .transfers
            .iter_mut()
            .find(|record| record.preview_digest == digest)
        else {
            return Err(TransferDispatchError::ConsentRequired);
        };
        match record.phase {
            TransferPhase::Dispatching => {
                record.phase = TransferPhase::ProviderStarted;
                record.provider_started_at = Some(now);
                Ok(())
            }
            TransferPhase::ProviderStarted | TransferPhase::Dispatched => Err(
                TransferDispatchError::OutcomeUnknown(Box::new(record.clone())),
            ),
            TransferPhase::Prepared | TransferPhase::Approved | TransferPhase::Cancelled => {
                Err(TransferDispatchError::ConsentRequired)
            }
        }
    }

    /// Close a transfer that was handed to the internal path but never reached the provider.
    pub fn cancel_dispatching(&mut self, digest: &str, _now: i64) -> bool {
        let Some(record) = self
            .transfers
            .iter_mut()
            .find(|record| record.preview_digest == digest)
        else {
            return false;
        };
        if record.phase == TransferPhase::Dispatching {
            record.phase = TransferPhase::Cancelled;
            return true;
        }
        false
    }

    /// Owner reconciliation of an interrupted transfer: close it without resending.
    /// Only an unresolved Dispatching/ProviderStarted record may be abandoned.
    pub fn reconcile_uncertain(
        &mut self,
        digest: &str,
        now: i64,
    ) -> Result<TransferLifecycleRecord, TransferDispatchError> {
        let Some(record) = self
            .transfers
            .iter_mut()
            .find(|record| record.preview_digest == digest)
        else {
            return Err(TransferDispatchError::ConsentRequired);
        };
        if !matches!(
            record.phase,
            TransferPhase::Dispatching | TransferPhase::ProviderStarted
        ) {
            return Err(TransferDispatchError::ConsentRequired);
        }
        record.phase = TransferPhase::Cancelled;
        record.dispatched_at = Some(now);
        Ok(record.clone())
    }

    /// Load a durable journal (no credentials, grants or reasoning are stored).
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        let journal: Self = serde_json::from_str(&text).map_err(|error| error.to_string())?;
        if journal.version != TRANSFER_PROTOCOL_VERSION {
            return Err("unsupported transfer journal version".into());
        }
        Ok(journal)
    }

    /// Persist atomically with a unique sibling temporary file, full write, fsync and rename.
    pub fn save_atomic(&self, path: &std::path::Path) -> Result<(), String> {
        use std::io::Write;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temporary = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), unique));
        let text = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        let result = (|| -> Result<(), String> {
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temporary)
                .map_err(|error| error.to_string())?;
            file.write_all(&text)
                .and_then(|()| file.sync_all())
                .map_err(|error| error.to_string())?;
            drop(file);
            std::fs::rename(&temporary, path).map_err(|error| error.to_string())?;
            #[cfg(unix)]
            if let Some(parent) = path.parent() {
                std::fs::File::open(parent)
                    .and_then(|directory| directory.sync_all())
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TransferDispatchPlan {
    pub receipt: TransferDispatchReceipt,
    pub preview: TransferPreview,
    pub messages: Option<Vec<Message>>,
    pub lookup: Vec<LookupReference>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferDispatchError {
    Paused(TransferPauseReason),
    ConsentRequired,
    ConsentDigestMismatch,
    ScopeExpired,
    ScopeMismatch,
    StalePreview { approved: String, current: String },
    WriterClaimRequired,
    WriterClaimMismatch,
    OutcomeUnknown(Box<TransferLifecycleRecord>),
    Cancelled,
    AlreadyDispatched(Box<TransferDispatchReceipt>),
}

impl TransferDispatchError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Paused(_) => "handover.dispatch.paused",
            Self::ConsentRequired => "handover.dispatch.consent_required",
            Self::ConsentDigestMismatch => "handover.dispatch.consent_changed",
            Self::ScopeExpired => "handover.dispatch.scope_expired",
            Self::ScopeMismatch => "handover.dispatch.scope_mismatch",
            Self::StalePreview { .. } => "handover.dispatch.stale_preview",
            Self::WriterClaimRequired => "handover.dispatch.claim_required",
            Self::WriterClaimMismatch => "handover.dispatch.claim_mismatch",
            Self::OutcomeUnknown(_) => "handover.dispatch.outcome_unknown",
            Self::Cancelled => "handover.dispatch.cancelled",
            Self::AlreadyDispatched(_) => "handover.dispatch.already_dispatched",
        }
    }
}

fn transfer_digest(request: &TransferRequest, fit: &TransferFit) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"rc-chat3a1-transfer-v1");
    let update = |hasher: &mut Sha256, bytes: &[u8]| {
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    update(
        &mut hasher,
        &serde_json::to_vec(&request.inventory).unwrap_or_default(),
    );
    update(
        &mut hasher,
        &serde_json::to_vec(&request.destination).unwrap_or_default(),
    );
    update(&mut hasher, request.system_instructions.as_bytes());
    update(
        &mut hasher,
        request.active_turn.as_deref().unwrap_or("").as_bytes(),
    );
    update(
        &mut hasher,
        &serde_json::to_vec(&request.tool_specs).unwrap_or_default(),
    );
    hasher.update(request.output_reserve_tokens.to_le_bytes());
    hasher.update(request.reasoning_reserve_tokens.to_le_bytes());
    update(
        &mut hasher,
        &serde_json::to_vec(&fit.decision).unwrap_or_default(),
    );
    update(
        &mut hasher,
        &serde_json::to_vec(&fit.preview).unwrap_or_default(),
    );
    if let Some(messages) = &fit.messages {
        update(
            &mut hasher,
            &serde_json::to_vec(messages).unwrap_or_default(),
        );
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Prepare one preview, fit decision and digest binding the complete exact transfer.
pub fn prepare_transfer(request: &TransferRequest) -> PreparedTransfer {
    let fit = decide_transfer(request);
    let digest = transfer_digest(request, &fit);
    let lookup = match &fit.decision {
        FitDecision::ReducedContextWithLookup { lookup, .. } => lookup.clone(),
        _ => Vec::new(),
    };
    PreparedTransfer {
        record: TransferPreviewRecord {
            version: TRANSFER_PROTOCOL_VERSION,
            digest,
            inventory_revision: request.inventory.revision,
            decision: fit.decision,
            preview: fit.preview,
        },
        messages: fit.messages,
        lookup,
    }
}

fn validate_dispatch(
    request: &TransferRequest,
    prepared: &PreparedTransfer,
    consent: Option<&TransferConsent>,
    scopes: &[PreapprovedTransferScope],
    claim: Option<&TransferWriterClaim>,
    verifier: Option<&dyn WriterClaimVerifier>,
    now: i64,
) -> Result<PreparedTransfer, TransferDispatchError> {
    let current = prepare_transfer(request);
    if let Some(reason) = current.record.pause_reason() {
        return Err(TransferDispatchError::Paused(reason.clone()));
    }
    if current.record.digest != prepared.record.digest {
        return Err(TransferDispatchError::StalePreview {
            approved: prepared.record.digest.clone(),
            current: current.record.digest,
        });
    }
    let consent = consent.ok_or(TransferDispatchError::ConsentRequired)?;
    if consent.preview_digest() != current.record.digest {
        return Err(TransferDispatchError::ConsentDigestMismatch);
    }
    if consent.approved_at() > now {
        return Err(TransferDispatchError::ConsentDigestMismatch);
    }
    if let TransferConsent::Automatic { scope_id, .. } = consent {
        let scope = scopes
            .iter()
            .find(|scope| &scope.id == scope_id)
            .ok_or(TransferDispatchError::ConsentRequired)?;
        if scope.expires_at.is_some_and(|expires| now > expires) {
            return Err(TransferDispatchError::ScopeExpired);
        }
        if !scope.matches(&current, now) {
            return Err(TransferDispatchError::ScopeMismatch);
        }
    }
    let claim = claim.ok_or(TransferDispatchError::WriterClaimRequired)?;
    let verifier = verifier.ok_or(TransferDispatchError::WriterClaimRequired)?;
    if !claim.active
        || claim.token.trim().is_empty()
        || claim.conversation_id != request.inventory.conversation_id
        || claim.task_id != request.inventory.task_id
        || !verifier.still_holds(&claim.conversation_id, &claim.task_id, &claim.token, now)
    {
        return Err(TransferDispatchError::WriterClaimMismatch);
    }
    Ok(current)
}

/// SHA-256 binding of original content for manifest/lookup verification.
pub fn transfer_content_digest(content: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(content.as_bytes()))
}

fn content_digest(content: &str) -> String {
    transfer_content_digest(content)
}

fn build_plan(
    request: &TransferRequest,
    current: &PreparedTransfer,
    now: i64,
) -> Result<TransferDispatchPlan, TransferDispatchError> {
    let mode = current
        .record
        .mode()
        .ok_or(TransferDispatchError::ConsentRequired)?;
    let preview = current.record.preview.clone();
    let carried_receipts = request
        .inventory
        .entries
        .iter()
        .filter(|entry| {
            matches!(
                entry.kind,
                EntryKind::ConfirmedEffect | EntryKind::ArtifactRevision
            )
        })
        .map(|entry| format!("{}@{}", entry.id, entry.revision))
        .collect();
    let receipt = TransferDispatchReceipt {
        version: TRANSFER_PROTOCOL_VERSION,
        transfer_id: transfer_id_for_digest(&current.record.digest),
        preview_digest: current.record.digest.clone(),
        inventory_revision: request.inventory.revision,
        conversation_id: request.inventory.conversation_id.clone(),
        task_id: request.inventory.task_id.clone(),
        source_participant: request.inventory.source_participant.clone(),
        destination_participant: request.destination.participant.clone(),
        destination_account: request.destination.account.clone(),
        destination_endpoint: request.destination.endpoint.clone(),
        destination_provider: request.destination.provider.clone(),
        destination_model: request.destination.model.clone(),
        mode,
        outgoing_messages: current.messages.as_ref().map_or(0, Vec::len),
        history_tokens: preview.history_tokens,
        projected_outgoing_tokens: preview.projected_outgoing_tokens,
        lookup_entries: current.lookup.len(),
        estimated_cost: preview.estimated_cost,
        dispatched_at: now,
        carried_receipts,
        manifest: request
            .inventory
            .entries
            .iter()
            .map(|entry| {
                let included = preview
                    .included_entry_ids
                    .iter()
                    .any(|(id, revision)| id == &entry.id && *revision == entry.revision);
                let omission_reason = preview
                    .omissions
                    .iter()
                    .find(|omission| omission.id == entry.id && omission.revision == entry.revision)
                    .map(|omission| omission.reason.clone());
                TransferManifestEntry {
                    id: entry.id.clone(),
                    revision: entry.revision,
                    author: entry.author.clone(),
                    role: entry.role,
                    kind: entry.kind,
                    included,
                    omission_reason,
                    lookup_available: matches!(entry.access, EntryAccess::Included),
                    content_digest: content_digest(&entry.content),
                }
            })
            .collect(),
    };
    Ok(TransferDispatchPlan {
        receipt,
        preview,
        messages: current.messages.clone(),
        lookup: current.lookup.clone(),
    })
}

/// Phase 1 of a dispatch: validate everything, persist the `Dispatching` transition in the
/// journal and return the exact plan. The caller persists the journal, sends the payload, and
/// then calls `complete_dispatch_transfer`. A crash after this point leaves `Dispatching`,
/// which must be verified rather than automatically repeated.
#[allow(clippy::too_many_arguments)]
pub fn begin_dispatch_transfer(
    request: &TransferRequest,
    prepared: &PreparedTransfer,
    consent: Option<&TransferConsent>,
    scopes: &[PreapprovedTransferScope],
    claim: Option<&TransferWriterClaim>,
    verifier: Option<&dyn WriterClaimVerifier>,
    journal: &mut TransferJournal,
    now: i64,
) -> Result<TransferDispatchPlan, TransferDispatchError> {
    let current = validate_dispatch(request, prepared, consent, scopes, claim, verifier, now)?;
    if let Some(receipt) = journal.receipt_for_digest(&current.record.digest) {
        return Err(TransferDispatchError::AlreadyDispatched(Box::new(
            receipt.clone(),
        )));
    }
    if let Some(record) = journal
        .lifecycle_for_digest(&current.record.digest)
        .cloned()
    {
        match record.phase {
            TransferPhase::Dispatched => {
                if let Some(receipt) = record.receipt {
                    return Err(TransferDispatchError::AlreadyDispatched(Box::new(receipt)));
                }
                return Err(TransferDispatchError::AlreadyDispatched(Box::new(
                    build_plan(request, &current, now)?.receipt,
                )));
            }
            TransferPhase::Dispatching | TransferPhase::ProviderStarted => {
                return Err(TransferDispatchError::OutcomeUnknown(Box::new(record)));
            }
            TransferPhase::Cancelled => return Err(TransferDispatchError::Cancelled),
            TransferPhase::Prepared | TransferPhase::Approved => {}
        }
    }
    let plan = build_plan(request, &current, now)?;
    if let Some(record) = journal
        .transfers
        .iter_mut()
        .find(|record| record.preview_digest == current.record.digest)
    {
        record.phase = TransferPhase::Dispatching;
        record.dispatch_started_at = Some(now);
        record.approved_at = consent
            .map(TransferConsent::approved_at)
            .or(record.approved_at);
    } else {
        let mut record = lifecycle_record(&current, now);
        record.phase = TransferPhase::Dispatching;
        record.approved_at = consent.map(TransferConsent::approved_at);
        record.dispatch_started_at = Some(now);
        journal.transfers.push(record);
    }
    Ok(plan)
}

/// Phase 2 of a dispatch: mark the exact transfer plan as completed and persist its receipt.
pub fn complete_dispatch_transfer(
    journal: &mut TransferJournal,
    receipt: TransferDispatchReceipt,
) -> Result<(), TransferDispatchError> {
    let Some(record) = journal
        .transfers
        .iter_mut()
        .find(|record| record.transfer_id == receipt.transfer_id)
    else {
        return Err(TransferDispatchError::ConsentRequired);
    };
    if record.preview_digest != receipt.preview_digest {
        return Err(TransferDispatchError::ConsentDigestMismatch);
    }
    match record.phase {
        TransferPhase::Dispatching | TransferPhase::ProviderStarted => {
            record.phase = TransferPhase::Dispatched;
            record.dispatched_at = Some(receipt.dispatched_at);
            record.receipt = Some(receipt.clone());
        }
        TransferPhase::Dispatched => {
            if record.receipt.as_ref() != Some(&receipt) {
                return Err(TransferDispatchError::AlreadyDispatched(Box::new(
                    record.receipt.clone().unwrap_or(receipt),
                )));
            }
        }
        TransferPhase::Prepared | TransferPhase::Approved | TransferPhase::Cancelled => {
            return Err(TransferDispatchError::ConsentRequired);
        }
    }
    if journal
        .receipt_for_digest(&receipt.preview_digest)
        .is_none()
    {
        journal.receipts.push(receipt);
    }
    Ok(())
}

/// Atomic headless dispatch: validate, mark Dispatching and immediately complete the plan
/// with its receipt. Callers that actually send to a provider should use
/// `begin_dispatch_transfer`, persist, send, then `complete_dispatch_transfer`.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_transfer(
    request: &TransferRequest,
    prepared: &PreparedTransfer,
    consent: Option<&TransferConsent>,
    scopes: &[PreapprovedTransferScope],
    claim: Option<&TransferWriterClaim>,
    verifier: Option<&dyn WriterClaimVerifier>,
    journal: &mut TransferJournal,
    now: i64,
) -> Result<TransferDispatchPlan, TransferDispatchError> {
    let plan = begin_dispatch_transfer(
        request, prepared, consent, scopes, claim, verifier, journal, now,
    )?;
    complete_dispatch_transfer(journal, plan.receipt.clone())?;
    Ok(plan)
}

// ---------------------------------------------------------------- indexed original lookup

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LookupAccess {
    pub participant: String,
    pub account: String,
    pub disclosure: TransferDisclosure,
}

/// Current-permission check performed on every lookup, including each neighbour read.
/// Implementations revalidate the live destination grant, disclosure scope or revocation
/// state instead of trusting the inventory that was built earlier.
pub trait LookupAuthority {
    fn authorize(
        &mut self,
        inventory: &ProjectInventory,
        entry: &ProjectEntry,
        access: &LookupAccess,
    ) -> Result<(), LookupError>;
}

impl<F> LookupAuthority for F
where
    F: FnMut(&ProjectInventory, &ProjectEntry, &LookupAccess) -> Result<(), LookupError>,
{
    fn authorize(
        &mut self,
        inventory: &ProjectInventory,
        entry: &ProjectEntry,
        access: &LookupAccess,
    ) -> Result<(), LookupError> {
        self(inventory, entry, access)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LookupError {
    PermissionDenied,
    DisclosureNotPermitted,
    NotFound,
    RevisionMismatch { requested: u64, found: u64 },
    ReferenceOnly,
    Redacted(String),
    Unavailable(String),
}

impl LookupError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::PermissionDenied => "handover.lookup.permission",
            Self::DisclosureNotPermitted => "handover.lookup.disclosure",
            Self::NotFound => "handover.lookup.not_found",
            Self::RevisionMismatch { .. } => "handover.lookup.revision",
            Self::ReferenceOnly => "handover.lookup.reference_only",
            Self::Redacted(_) => "handover.lookup.redacted",
            Self::Unavailable(_) => "handover.lookup.unavailable",
        }
    }
}

fn check_lookup_access(
    inventory: &ProjectInventory,
    access: &LookupAccess,
) -> Result<(), LookupError> {
    if access.disclosure != TransferDisclosure::FullProjectHistory {
        return Err(LookupError::DisclosureNotPermitted);
    }
    if access.participant != inventory.receiving_participant
        || access.account != inventory.receiving_account
    {
        return Err(LookupError::PermissionDenied);
    }
    Ok(())
}

/// Read one authorized original at its exact revision. Permission is checked on every read
/// against the receiving participant/account and disclosure scope, never inferred from an old link.
pub fn lookup_original<'a>(
    inventory: &'a ProjectInventory,
    id: &str,
    revision: u64,
    access: &LookupAccess,
    authority: &mut impl LookupAuthority,
) -> Result<&'a ProjectEntry, LookupError> {
    check_lookup_access(inventory, access)?;
    let entry = inventory
        .entries
        .iter()
        .find(|entry| entry.id == id)
        .ok_or(LookupError::NotFound)?;
    if entry.revision != revision {
        return Err(LookupError::RevisionMismatch {
            requested: revision,
            found: entry.revision,
        });
    }
    authority.authorize(inventory, entry, access)?;
    match &entry.access {
        EntryAccess::Included => Ok(entry),
        EntryAccess::ReferenceOnly => Err(LookupError::ReferenceOnly),
        EntryAccess::Redacted(reason) => Err(LookupError::Redacted(reason.clone())),
        EntryAccess::Unavailable(reason) => Err(LookupError::Unavailable(reason.clone())),
    }
}

/// Adjacent authorized passages around one exact revision, each still inside the inventory's
/// audience. Used by Reduced context with look-up after restart.
pub fn lookup_neighbors<'a>(
    inventory: &'a ProjectInventory,
    id: &str,
    revision: u64,
    before: usize,
    after: usize,
    access: &LookupAccess,
    authority: &mut impl LookupAuthority,
) -> Result<Vec<&'a ProjectEntry>, LookupError> {
    let target = lookup_original(inventory, id, revision, access, authority)?;
    let index = inventory
        .entries
        .iter()
        .position(|entry| std::ptr::eq(entry, target))
        .ok_or(LookupError::NotFound)?;
    let start = index.saturating_sub(before);
    let end = (index + 1)
        .saturating_add(after)
        .min(inventory.entries.len());
    let mut selected = Vec::new();
    for entry in &inventory.entries[start..end] {
        if !matches!(entry.access, EntryAccess::Included) {
            continue;
        }
        authority.authorize(inventory, entry, access)?;
        selected.push(entry);
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        id: &str,
        revision: u64,
        kind: EntryKind,
        role: EntryRole,
        content: &str,
    ) -> ProjectEntry {
        ProjectEntry::included(id, revision, kind, role, "owner", content)
    }

    fn inventory() -> ProjectInventory {
        let source = vec![
            SourceEntry::project(
                entry(
                    "m1",
                    1,
                    EntryKind::Requirement,
                    EntryRole::User,
                    "Build the release report in Czech and keep every correction.",
                )
                .essential(),
            ),
            SourceEntry::project(entry(
                "m2",
                2,
                EntryKind::Correction,
                EntryRole::User,
                "Oprava: částka je 1 250 Kč, ne 1 520 Kč; použij tuto hodnotu ve všech souhrnech.",
            )),
            SourceEntry::private(entry(
                "m-private",
                1,
                EntryKind::Exchange,
                EntryRole::User,
                "PRIVATE MARKER: unrelated secret aside that must never cross this transfer.",
            )),
            SourceEntry::project(entry(
                "m3",
                2,
                EntryKind::RejectedApproach,
                EntryRole::Assistant,
                "Rejected approach: a PDF-only export was refused because the client needs CSV too.",
            )),
            SourceEntry::project(entry(
                "m4",
                3,
                EntryKind::ArtifactRevision,
                EntryRole::Assistant,
                "Artifact report.csv revision 3 contains the corrected total 1 250 Kč; tests pass.",
            )),
            SourceEntry::project(entry(
                "m5",
                4,
                EntryKind::ArtifactRevision,
                EntryRole::Assistant,
                "Artifact report.pdf revision 4 was regenerated from report.csv revision 3.",
            )),
            SourceEntry::project(
                entry(
                    "m6",
                    1,
                    EntryKind::ConfirmedEffect,
                    EntryRole::Assistant,
                    "Write receipt: report.csv was saved after the owner approved the replacement.",
                )
                .partial(),
            ),
            SourceEntry::project(entry(
                "m7",
                1,
                EntryKind::OpenQuestion,
                EntryRole::User,
                "Should the final invoice include the VAT breakdown?",
            )),
        ];
        build_inventory(
            InventoryRequest {
                revision: 9,
                conversation_id: "cz-project".into(),
                task_id: "task-report".into(),
                source_participant: "agent-a".into(),
                source_model: "old-model".into(),
                source_account: "account-a".into(),
                destination_participant: "agent-a".into(),
                destination_account: "account-a".into(),
                language: "cs".into(),
                reasoning: true,
                required_tools: vec!["files.write".into()],
                source_compressed_view: true,
                workspace: Some(WorkspaceRevision {
                    branch: "task/report".into(),
                    revision: "abc1234".into(),
                    changed_files: vec!["report.csv".into()],
                    verified: true,
                }),
            },
            source,
        )
    }

    fn destination(window: Option<u64>) -> TransferDestination {
        TransferDestination {
            conversation_id: "cz-project".into(),
            task_id: "task-report".into(),
            participant: "agent-a".into(),
            delegated_from: None,
            account: "account-a".into(),
            endpoint: "http://127.0.0.1:11434".into(),
            provider: "ollama".into(),
            model: "next-model".into(),
            local: true,
            language_supported: true,
            reasoning_supported: true,
            tools: vec!["files.write".into()],
            context_window: window,
            disclosure: TransferDisclosure::FullProjectHistory,
            cost: TransferCost::Free,
            budget_remaining: None,
        }
    }

    fn request(inventory: ProjectInventory, window: Option<u64>) -> TransferRequest {
        TransferRequest {
            inventory,
            destination: destination(window),
            system_instructions:
                "You are taking over an active project. Preserve confirmed facts exactly.".into(),
            active_turn: None,
            tool_specs: vec![ToolSpec::new(
                "files.write",
                "Write a workspace file",
                serde_json::json!({"type":"object","properties":{"path":{"type":"string"},"body":{"type":"string"}}}),
            )],
            output_reserve_tokens: 512,
            reasoning_reserve_tokens: 256,
        }
    }

    #[test]
    fn full_authorized_history_survives_compressed_source_and_exact_fit_boundary() {
        let mut inventory = inventory();
        inventory.entries[1]
            .content
            .push_str(&" opakování".repeat(200));
        let mut request = request(inventory, Some(1_000_000));
        let large = decide_transfer(&request);
        assert_eq!(large.decision, FitDecision::FullHistory);
        let messages = large.messages.as_ref().expect("full payload");
        let payload = messages
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for id in ["m1", "m2", "m3", "m4", "m5", "m6", "m7"] {
            assert!(payload.contains(&format!("[{id} r")), "missing {id}");
        }
        assert!(payload.contains("1 250 Kč"));
        assert!(payload.contains("partial"));
        assert!(!payload.contains("PRIVATE MARKER"));
        assert!(large.preview.source_compressed_view);
        assert_eq!(large.preview.language, "cs");
        assert!(large.preview.reasoning_required);
        assert_eq!(large.preview.required_tools, vec!["files.write"]);
        assert_eq!(large.preview.inventory_revision, 9);
        assert_eq!(large.preview.source_participant, "agent-a");
        assert!(large.preview.omissions.is_empty());

        let share = large.preview;
        let exact = share.projected_outgoing_tokens;
        request.destination.context_window = Some(exact);
        let at_exact = decide_transfer(&request);
        assert_eq!(at_exact.decision, FitDecision::FullHistory);
        assert_eq!(at_exact.preview.projected_outgoing_tokens, exact);
        request.destination.context_window = Some(exact - 1);
        let over = decide_transfer(&request);
        assert!(
            !matches!(over.decision, FitDecision::FullHistory),
            "one token over must not be accepted as full history: {:?}",
            over.decision
        );
    }

    #[test]
    fn an_unknown_window_is_explicit_and_never_treated_as_unlimited() {
        let result = decide_transfer(&request(inventory(), None));
        assert_eq!(
            result.decision,
            FitDecision::Paused {
                reason: TransferPauseReason::UnknownContextWindow
            }
        );
        assert_eq!(result.preview.working_context_tokens, None);
        assert_eq!(result.preview.usable_tokens, None);
        assert!(result.messages.is_none());
    }

    #[test]
    fn reduced_transfer_keeps_lookup_references_and_mandatory_overflow_pauses() {
        let large = decide_transfer(&request(inventory(), Some(1_000_000)));
        let full = large.preview.projected_outgoing_tokens;
        // A window smaller than the full history but large enough for instructions, the active
        // turn, essential m1, tools, reserves and some history offers reduced context with lookup.
        let mut request = request(inventory(), Some(full.saturating_sub(50)));
        let reduced = decide_transfer(&request);
        let FitDecision::ReducedContextWithLookup {
            shortfall_tokens,
            lookup,
        } = reduced.decision
        else {
            panic!("expected reduced context, got {:?}", reduced.decision);
        };
        assert!(shortfall_tokens > 0);
        assert!(
            lookup
                .iter()
                .any(|entry| entry.id == "m2" && entry.kind == EntryKind::Correction)
        );
        assert!(lookup.iter().any(|entry| entry.id == "m3"));
        assert!(lookup.iter().any(|entry| entry.id == "m6" && entry.partial));
        let reduced_payload = reduced.messages.as_ref().expect("reduced payload");
        let reduced_text = reduced_payload
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(reduced_text.contains("[m1 r1 requirement]"));
        assert!(reduced_text.contains("[m7 r1 open_question]"));
        assert!(!reduced_text.contains("[m2 r2 correction]"));
        assert!(
            reduced
                .preview
                .omissions
                .iter()
                .any(|item| item.id == "m2" && item.reason == OmissionReason::Capacity)
        );

        // A window that cannot hold the mandatory instructions, active turn, tool schema and
        // reserves pauses instead of claiming a reduced transfer can work.
        request.destination.context_window = Some(64);
        let blocked = decide_transfer(&request);
        assert!(
            matches!(
                blocked.decision,
                FitDecision::Paused {
                    reason: TransferPauseReason::MandatoryOverflow { .. }
                }
            ),
            "{:?}",
            blocked.decision
        );
        assert!(blocked.messages.is_none());
    }

    #[test]
    fn disclosure_identity_language_reasoning_tools_and_sources_are_gated() {
        let mut request = request(inventory(), Some(1_000_000));
        request.destination.disclosure = TransferDisclosure::ExcerptOnly;
        assert!(matches!(
            decide_transfer(&request).decision,
            FitDecision::Paused {
                reason: TransferPauseReason::ExcerptOnlyGrant
            }
        ));
        request.destination.disclosure = TransferDisclosure::FullProjectHistory;
        request.destination.participant = "stranger".into();
        assert!(matches!(
            decide_transfer(&request).decision,
            FitDecision::Paused {
                reason: TransferPauseReason::ParticipantMismatch
            }
        ));
        request.destination.participant = "agent-a".into();
        request.destination.language_supported = false;
        assert!(matches!(
            decide_transfer(&request).decision,
            FitDecision::Paused {
                reason: TransferPauseReason::LanguageUnsupported
            }
        ));
        request.destination.language_supported = true;
        request.destination.reasoning_supported = false;
        assert!(matches!(
            decide_transfer(&request).decision,
            FitDecision::Paused {
                reason: TransferPauseReason::ReasoningUnsupported
            }
        ));
        request.destination.reasoning_supported = true;
        request.destination.tools.clear();
        assert!(matches!(
            decide_transfer(&request).decision,
            FitDecision::Paused {
                reason: TransferPauseReason::MissingTool(ref tool)
            } if tool == "files.write"
        ));
        request.destination.tools.push("files.write".into());

        // A required source whose content is unavailable blocks continuation; a non-essential
        // reference is an explicit omission, not silently treated as read content.
        let mut broken_inventory = inventory();
        broken_inventory.entries[0].access = EntryAccess::Unavailable("file removed".into());
        let mut broken = request.clone();
        broken.inventory = broken_inventory;
        assert!(matches!(
            decide_transfer(&broken).decision,
            FitDecision::Paused {
                reason: TransferPauseReason::MissingEssentialSource(ref id)
            } if id == "m1"
        ));
        let mut reference_inventory = inventory();
        reference_inventory.entries[2].access = EntryAccess::ReferenceOnly;
        let mut reference = request.clone();
        reference.inventory = reference_inventory;
        let result = decide_transfer(&reference);
        assert!(matches!(result.decision, FitDecision::FullHistory));
        assert!(
            result
                .preview
                .omissions
                .iter()
                .any(|item| item.id == "m3" && item.reason == OmissionReason::ReferenceOnly)
        );
        let payload = result
            .messages
            .unwrap()
            .iter()
            .map(|message| message.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!payload.contains("Rejected approach"));
    }

    #[test]
    fn delegation_records_both_identities_and_an_unknown_price_of_a_remote_route_waits() {
        let mut request = request(inventory(), Some(1_000_000));
        request.destination.participant = "agent-b".into();
        request.destination.delegated_from = Some("agent-a".into());
        request.inventory.receiving_participant = "agent-b".into();
        let result = decide_transfer(&request);
        assert_eq!(result.decision, FitDecision::FullHistory);
        assert_eq!(result.preview.source_participant, "agent-a");
        assert_eq!(result.preview.destination_participant, "agent-b");
        assert_eq!(result.preview.delegated_from.as_deref(), Some("agent-a"));

        request.destination.local = false;
        request.destination.cost = TransferCost::Unknown;
        assert!(matches!(
            decide_transfer(&request).decision,
            FitDecision::Paused {
                reason: TransferPauseReason::UnknownPrice
            }
        ));
        request.destination.cost = TransferCost::Known(500);
        request.destination.budget_remaining = Some(100);
        assert!(matches!(
            decide_transfer(&request).decision,
            FitDecision::Paused {
                reason: TransferPauseReason::BudgetExceeded
            }
        ));
    }

    struct AllowAll;
    impl LookupAuthority for AllowAll {
        fn authorize(
            &mut self,
            _inventory: &ProjectInventory,
            _entry: &ProjectEntry,
            _access: &LookupAccess,
        ) -> Result<(), LookupError> {
            Ok(())
        }
    }

    struct RevocableAuthority {
        revoked: bool,
        checks: usize,
    }
    impl LookupAuthority for RevocableAuthority {
        fn authorize(
            &mut self,
            _inventory: &ProjectInventory,
            _entry: &ProjectEntry,
            _access: &LookupAccess,
        ) -> Result<(), LookupError> {
            self.checks += 1;
            if self.revoked {
                Err(LookupError::PermissionDenied)
            } else {
                Ok(())
            }
        }
    }

    struct TestVerifier;
    impl WriterClaimVerifier for TestVerifier {
        fn still_holds(&self, conversation: &str, _task_id: &str, token: &str, _now: i64) -> bool {
            conversation == "cz-project" && token == "lease-1"
        }
    }

    fn manual_claim() -> TransferWriterClaim {
        TransferWriterClaim {
            conversation_id: "cz-project".into(),
            task_id: "task-report".into(),
            token: "lease-1".into(),
            active: true,
        }
    }

    #[test]
    fn preview_binds_exact_history_and_dispatch_refuses_stale_or_duplicate_transfers() {
        let request = request(inventory(), Some(1_000_000));
        let prepared = prepare_transfer(&request);
        assert_eq!(prepared.record.mode(), Some(TransferMode::FullHistory));
        assert_eq!(prepared.record.digest.len(), 64);
        assert_eq!(prepared.record.inventory_revision, 9);
        let consent = prepared.approve_manual(100).unwrap();
        let mut journal = TransferJournal::new();
        let claim = manual_claim();
        let plan = dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&TestVerifier),
            &mut journal,
            100,
        )
        .unwrap();
        assert_eq!(plan.receipt.mode, TransferMode::FullHistory);
        assert_eq!(plan.receipt.preview_digest, prepared.record.digest);
        assert_eq!(plan.receipt.conversation_id, "cz-project");
        assert!(!plan.receipt.carried_receipts.is_empty());
        assert_eq!(journal.receipts.len(), 1);
        let messages = plan.messages.expect("full payload");
        assert!(
            messages
                .iter()
                .any(|message| message.content.contains("1 250 Kč"))
        );

        // A retry of the same approved transfer is not dispatched a second time.
        let error = dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&TestVerifier),
            &mut journal,
            101,
        )
        .unwrap_err();
        assert!(matches!(error, TransferDispatchError::AlreadyDispatched(_)));
        assert_eq!(journal.receipts.len(), 1);

        // History changed during review: the exact old preview is stale and nothing dispatches.
        let mut changed = request.clone();
        changed.inventory.revision = 10;
        changed.inventory.entries[1].content.push_str(" nová změna");
        let mut fresh_journal = TransferJournal::new();
        let error = dispatch_transfer(
            &changed,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&TestVerifier),
            &mut fresh_journal,
            102,
        )
        .unwrap_err();
        assert!(matches!(error, TransferDispatchError::StalePreview { .. }));
        assert!(fresh_journal.receipts.is_empty());
        // Destination changed after preview is also stale.
        let mut moved = request.clone();
        moved.destination.endpoint = "https://other.example/v1".into();
        let error = dispatch_transfer(
            &moved,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&TestVerifier),
            &mut fresh_journal,
            102,
        )
        .unwrap_err();
        assert!(matches!(error, TransferDispatchError::StalePreview { .. }));
        assert!(fresh_journal.receipts.is_empty());
    }

    #[test]
    fn refusal_missing_consent_and_writer_claim_failures_leave_source_and_journal_intact() {
        let request = request(inventory(), Some(1_000_000));
        let prepared = prepare_transfer(&request);
        let before = request.clone();
        let mut journal = TransferJournal::new();
        let claim = manual_claim();
        let error = dispatch_transfer(
            &request,
            &prepared,
            None,
            &[],
            Some(&claim),
            Some(&TestVerifier),
            &mut journal,
            100,
        )
        .unwrap_err();
        assert_eq!(error, TransferDispatchError::ConsentRequired);
        let consent = prepared.approve_manual(100).unwrap();
        let error = dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            None,
            Some(&TestVerifier),
            &mut journal,
            100,
        )
        .unwrap_err();
        assert_eq!(error, TransferDispatchError::WriterClaimRequired);
        let inactive = TransferWriterClaim {
            active: false,
            ..claim.clone()
        };
        let error = dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&inactive),
            Some(&TestVerifier),
            &mut journal,
            100,
        )
        .unwrap_err();
        assert_eq!(error, TransferDispatchError::WriterClaimMismatch);
        let wrong_conv = TransferWriterClaim {
            conversation_id: "another".into(),
            task_id: claim.task_id.clone(),
            token: claim.token.clone(),
            active: claim.active,
        };
        let error = dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&wrong_conv),
            Some(&TestVerifier),
            &mut journal,
            100,
        )
        .unwrap_err();
        assert_eq!(error, TransferDispatchError::WriterClaimMismatch);
        assert!(journal.receipts.is_empty());
        assert_eq!(
            request, before,
            "refusal leaves the source request untouched"
        );
        let wrong_digest = TransferConsent::Manual {
            preview_digest: "not-the-preview".into(),
            approved_at: 100,
        };
        let error = dispatch_transfer(
            &request,
            &prepared,
            Some(&wrong_digest),
            &[],
            Some(&claim),
            Some(&TestVerifier),
            &mut journal,
            100,
        )
        .unwrap_err();
        assert_eq!(error, TransferDispatchError::ConsentDigestMismatch);
        assert!(journal.receipts.is_empty());
    }

    #[test]
    fn automatic_takeover_requires_a_matching_preapproved_scope_mode_budget_and_expiry() {
        let mut request = request(inventory(), Some(1_000_000));
        request.destination.local = false;
        request.destination.cost = TransferCost::Known(25);
        request.destination.budget_remaining = Some(100);
        let prepared = prepare_transfer(&request);
        let mut scope = PreapprovedTransferScope {
            id: "scope-1".into(),
            conversation_id: "cz-project".into(),
            task_id: "task-report".into(),
            source_participant: "agent-a".into(),
            destination_participant: "agent-a".into(),
            account: "account-a".into(),
            endpoint: "http://127.0.0.1:11434".into(),
            provider: "ollama".into(),
            model: "next-model".into(),
            mode: TransferMode::FullHistory,
            disclosure: TransferDisclosure::FullProjectHistory,
            max_cost: Some(50),
            max_outgoing_tokens: Some(10_000),
            expires_at: Some(200),
        };
        let consent = prepared.approve_automatic(&scope, 100).unwrap();
        let mut journal = TransferJournal::new();
        let claim = manual_claim();
        let scope_mismatch = {
            let mut wrong = scope.clone();
            wrong.model = "different-model".into();
            prepared.approve_automatic(&wrong, 100).unwrap_err()
        };
        assert_eq!(scope_mismatch, TransferDispatchError::ScopeMismatch);
        let expired = {
            let mut wrong = scope.clone();
            wrong.expires_at = Some(50);
            prepared.approve_automatic(&wrong, 100).unwrap_err()
        };
        assert_eq!(expired, TransferDispatchError::ScopeExpired);
        let budget = {
            let mut wrong = scope.clone();
            wrong.max_cost = Some(5);
            prepared.approve_automatic(&wrong, 100).unwrap_err()
        };
        assert_eq!(budget, TransferDispatchError::ScopeMismatch);
        let mode = {
            let mut wrong = scope.clone();
            wrong.mode = TransferMode::ReducedContextWithLookup;
            prepared.approve_automatic(&wrong, 100).unwrap_err()
        };
        assert_eq!(mode, TransferDispatchError::ScopeMismatch);
        // No preapproved scope (only a remembered route preference) cannot authorize.
        let remembered_only = dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&TestVerifier),
            &mut journal,
            100,
        )
        .unwrap_err();
        assert_eq!(remembered_only, TransferDispatchError::ConsentRequired);
        // A scope that is not the approved one also cannot widen the consent.
        let wrong_scope_consent = TransferConsent::Automatic {
            scope_id: "unknown-scope".into(),
            preview_digest: prepared.record.digest.clone(),
            approved_at: 100,
        };
        let error = dispatch_transfer(
            &request,
            &prepared,
            Some(&wrong_scope_consent),
            &[scope.clone()],
            Some(&claim),
            Some(&TestVerifier),
            &mut journal,
            100,
        )
        .unwrap_err();
        assert_eq!(error, TransferDispatchError::ConsentRequired);
        let plan = dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[scope.clone()],
            Some(&claim),
            Some(&TestVerifier),
            &mut journal,
            100,
        )
        .unwrap();
        assert_eq!(plan.receipt.estimated_cost, TransferCost::Known(25));
        scope.mode = TransferMode::ReducedContextWithLookup;
        assert!(!scope.matches(&prepared, 100));
    }

    #[test]
    fn reduced_dispatch_keeps_mandatory_facts_and_lookup_rechecks_permission_every_read() {
        let large = prepare_transfer(&request(inventory(), Some(1_000_000)));
        let full_tokens = large.record.preview.projected_outgoing_tokens;
        let request = request(inventory(), Some(full_tokens - 50));
        let prepared = prepare_transfer(&request);
        let FitDecision::ReducedContextWithLookup { lookup, .. } = &prepared.record.decision else {
            panic!("expected reduced decision: {:?}", prepared.record.decision);
        };
        assert!(lookup.iter().any(|entry| entry.id == "m2"));
        let consent = prepared.approve_manual(100).unwrap();
        let mut journal = TransferJournal::new();
        let claim = manual_claim();
        let plan = dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&TestVerifier),
            &mut journal,
            100,
        )
        .unwrap();
        assert_eq!(plan.receipt.mode, TransferMode::ReducedContextWithLookup);
        assert_eq!(plan.receipt.lookup_entries, lookup.len());
        let payload = plan.messages.expect("reduced payload");
        let text = payload
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("[m1 r1 requirement]"));
        assert!(text.contains("[m7 r1 open_question]"));
        assert!(!text.contains("[m2 r2 correction]"));

        let inventory = &request.inventory;
        let access = LookupAccess {
            participant: "agent-a".into(),
            account: "account-a".into(),
            disclosure: TransferDisclosure::FullProjectHistory,
        };
        let m2 = lookup_original(inventory, "m2", 2, &access, &mut AllowAll).unwrap();
        assert!(m2.content.contains("1 250 Kč"));
        let neighbors = lookup_neighbors(inventory, "m2", 2, 1, 1, &access, &mut AllowAll).unwrap();
        assert!(neighbors.iter().any(|entry| entry.id == "m2"));
        assert_eq!(
            lookup_original(
                inventory,
                "m2",
                2,
                &LookupAccess {
                    participant: "stranger".into(),
                    ..access.clone()
                },
                &mut AllowAll
            )
            .unwrap_err(),
            LookupError::PermissionDenied
        );
        assert_eq!(
            lookup_original(
                inventory,
                "m2",
                2,
                &LookupAccess {
                    account: "other-account".into(),
                    ..access.clone()
                },
                &mut AllowAll
            )
            .unwrap_err(),
            LookupError::PermissionDenied
        );
        assert_eq!(
            lookup_original(
                inventory,
                "m2",
                2,
                &LookupAccess {
                    disclosure: TransferDisclosure::ExcerptOnly,
                    ..access.clone()
                },
                &mut AllowAll
            )
            .unwrap_err(),
            LookupError::DisclosureNotPermitted
        );
        assert_eq!(
            lookup_original(inventory, "m2", 1, &access, &mut AllowAll).unwrap_err(),
            LookupError::RevisionMismatch {
                requested: 1,
                found: 2
            }
        );
        assert_eq!(
            lookup_original(inventory, "m-private", 1, &access, &mut AllowAll).unwrap_err(),
            LookupError::NotFound
        );
        // A redacted or unavailable original is refused on lookup, never silently returned.
        let mut altered = inventory.clone();
        altered.entries[2].access = EntryAccess::Redacted("owner removed".into());
        assert_eq!(
            lookup_original(&altered, "m3", 2, &access, &mut AllowAll).unwrap_err(),
            LookupError::Redacted("owner removed".into())
        );
        altered.entries[2].access = EntryAccess::Unavailable("source missing".into());
        assert_eq!(
            lookup_original(&altered, "m3", 2, &access, &mut AllowAll).unwrap_err(),
            LookupError::Unavailable("source missing".into())
        );
        altered.entries[2].access = EntryAccess::ReferenceOnly;
        assert_eq!(
            lookup_original(&altered, "m3", 2, &access, &mut AllowAll).unwrap_err(),
            LookupError::ReferenceOnly
        );
    }

    #[test]
    fn crash_recovery_journal_prevents_duplicate_dispatch_and_keeps_no_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transfer-journal.json");
        let request = request(inventory(), Some(1_000_000));
        let prepared = prepare_transfer(&request);
        let consent = prepared.approve_manual(100).unwrap();
        let mut journal = TransferJournal::new();
        let claim = manual_claim();
        let plan = dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&TestVerifier),
            &mut journal,
            100,
        )
        .unwrap();
        journal.save_atomic(&path).unwrap();
        let restored = TransferJournal::load(&path).unwrap();
        assert_eq!(restored.receipts, vec![plan.receipt.clone()]);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("PRIVATE MARKER"));
        assert!(!text.contains("api_key"));
        assert!(!text.contains("authorization"));
        assert!(!text.contains("sk-secret"));

        // After restart, retrying the approved transfer finds the receipt and does not dispatch.
        let mut restored = restored;
        let error = dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&TestVerifier),
            &mut restored,
            200,
        )
        .unwrap_err();
        assert!(matches!(error, TransferDispatchError::AlreadyDispatched(_)));
        assert_eq!(restored.receipts.len(), 1);

        // A crash before any dispatch leaves no receipt; one later dispatch is allowed.
        let fresh_path = dir.path().join("fresh.json");
        let fresh = TransferJournal::new();
        fresh.save_atomic(&fresh_path).unwrap();
        let mut loaded = TransferJournal::load(&fresh_path).unwrap();
        assert!(loaded.receipts.is_empty());
        assert!(
            dispatch_transfer(
                &request,
                &prepared,
                Some(&consent),
                &[],
                Some(&claim),
                Some(&TestVerifier),
                &mut loaded,
                300,
            )
            .is_ok()
        );
        assert_eq!(loaded.receipts.len(), 1);
    }

    #[test]
    fn unknown_window_excerpt_only_and_missing_essential_never_produce_a_consent_or_dispatch() {
        let mut journal = TransferJournal::new();
        let claim = manual_claim();
        for paused_request in [
            request(inventory(), None),
            {
                let mut request = request(inventory(), Some(1_000_000));
                request.destination.disclosure = TransferDisclosure::ExcerptOnly;
                request
            },
            {
                let mut request = request(inventory(), Some(1_000_000));
                request.inventory.entries[0].access = EntryAccess::Unavailable("removed".into());
                request
            },
        ] {
            let prepared = prepare_transfer(&paused_request);
            assert!(prepared.record.mode().is_none());
            assert!(prepared.messages.is_none());
            assert!(matches!(
                prepared.approve_manual(100),
                Err(TransferDispatchError::Paused(_))
            ));
            assert!(matches!(
                dispatch_transfer(
                    &paused_request,
                    &prepared,
                    None,
                    &[],
                    Some(&claim),
                    Some(&TestVerifier),
                    &mut journal,
                    100
                ),
                Err(TransferDispatchError::Paused(_))
            ));
            assert!(journal.receipts.is_empty());
        }
    }

    #[test]
    fn actual_lease_holder_is_verified_and_unknown_crash_outcome_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let store = rc_core::handover_queue::HandoverQueueStore::new(dir.path().join("queue"));
        let request = request(inventory(), Some(1_000_000));
        let prepared = prepare_transfer(&request);
        let consent = prepared.approve_manual(100).unwrap();
        let lease = store.acquire("cz-project", "writer-a", 100, 30).unwrap();
        let claim = TransferWriterClaim {
            conversation_id: "cz-project".into(),
            task_id: "task-report".into(),
            token: lease.token().into(),
            active: true,
        };
        let path = dir.path().join("journal.json");
        let mut journal = TransferJournal::new();
        let plan = begin_dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&store),
            &mut journal,
            110,
        )
        .unwrap();
        assert_eq!(
            journal
                .lifecycle_for_digest(&prepared.record.digest)
                .unwrap()
                .phase,
            TransferPhase::Dispatching
        );
        assert!(journal.receipts.is_empty());
        journal.save_atomic(&path).unwrap();

        // Crash while dispatching: reload reports an unknown outcome and never starts a second send.
        let mut restored = TransferJournal::load(&path).unwrap();
        let error = begin_dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&store),
            &mut restored,
            111,
        )
        .unwrap_err();
        assert!(matches!(error, TransferDispatchError::OutcomeUnknown(_)));
        assert!(restored.receipts.is_empty());
        complete_dispatch_transfer(&mut restored, plan.receipt.clone()).unwrap();
        assert_eq!(
            restored
                .lifecycle_for_digest(&prepared.record.digest)
                .unwrap()
                .phase,
            TransferPhase::Dispatched
        );
        restored.save_atomic(&path).unwrap();
        let reloaded = TransferJournal::load(&path).unwrap();
        assert_eq!(reloaded.receipts, vec![plan.receipt.clone()]);
        let mut reloaded = reloaded;
        let error = dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&store),
            &mut reloaded,
            112,
        )
        .unwrap_err();
        assert!(matches!(error, TransferDispatchError::AlreadyDispatched(_)));

        // An expired lease taken over by another writer invalidates the old holder's token.
        let lease_a = store.acquire("other-conv", "writer-a", 100, 10).unwrap();
        assert!(store.lease_is_held_by("other-conv", lease_a.token(), 105));
        assert!(!store.lease_is_held_by("other-conv", lease_a.token(), 111));
        let lease_b = store.acquire("other-conv", "writer-b", 112, 30).unwrap();
        assert!(!store.lease_is_held_by("other-conv", lease_a.token(), 113));
        assert!(store.lease_is_held_by("other-conv", lease_b.token(), 113));
        assert!(!LeaseClaimVerifier { lease: &lease_a }.still_holds(
            "other-conv",
            "task",
            lease_a.token(),
            113
        ));
        assert!(LeaseClaimVerifier { lease: &lease_b }.still_holds(
            "other-conv",
            "task",
            lease_b.token(),
            113
        ));
    }

    #[test]
    fn lifecycle_records_prepared_approved_cancelled_and_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lifecycle.json");
        let request = request(inventory(), Some(1_000_000));
        let prepared = prepare_transfer(&request);
        let consent = prepared.approve_manual(100).unwrap();
        let mut journal = TransferJournal::new();
        assert_eq!(
            journal.record_prepared(&prepared, 90).phase,
            TransferPhase::Prepared
        );
        journal.record_approval(&prepared, &consent, 100).unwrap();
        assert_eq!(
            journal
                .lifecycle_for_digest(&prepared.record.digest)
                .unwrap()
                .phase,
            TransferPhase::Approved
        );
        journal.save_atomic(&path).unwrap();
        let mut restored = TransferJournal::load(&path).unwrap();
        assert_eq!(
            restored
                .lifecycle_for_digest(&prepared.record.digest)
                .unwrap()
                .phase,
            TransferPhase::Approved
        );
        let claim = manual_claim();
        let plan = begin_dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&TestVerifier),
            &mut restored,
            101,
        )
        .unwrap();
        assert!(!restored.cancel_transfer(&prepared.record.digest, 102));
        complete_dispatch_transfer(&mut restored, plan.receipt).unwrap();

        // A cancelled transfer cannot be dispatched or silently re-approved.
        let mut cancelled = TransferJournal::new();
        cancelled.record_prepared(&prepared, 90);
        assert!(cancelled.cancel_transfer(&prepared.record.digest, 95));
        let error = cancelled
            .record_approval(&prepared, &consent, 100)
            .unwrap_err();
        assert_eq!(error, TransferDispatchError::Cancelled);
        let error = begin_dispatch_transfer(
            &request,
            &prepared,
            Some(&consent),
            &[],
            Some(&claim),
            Some(&TestVerifier),
            &mut cancelled,
            101,
        )
        .unwrap_err();
        assert_eq!(error, TransferDispatchError::Cancelled);
        assert!(cancelled.receipts.is_empty());
    }

    #[test]
    fn lookup_rechecks_live_permission_on_every_read_and_neighbour() {
        let inventory = inventory();
        let access = LookupAccess {
            participant: "agent-a".into(),
            account: "account-a".into(),
            disclosure: TransferDisclosure::FullProjectHistory,
        };
        let mut authority = RevocableAuthority {
            revoked: false,
            checks: 0,
        };
        assert!(lookup_original(&inventory, "m2", 2, &access, &mut authority).is_ok());
        assert_eq!(authority.checks, 1);
        let neighbors =
            lookup_neighbors(&inventory, "m2", 2, 1, 1, &access, &mut authority).unwrap();
        assert!(neighbors.len() >= 2);
        assert!(
            authority.checks > 2,
            "each returned neighbour was checked live"
        );
        let before_revoke = authority.checks;
        authority.revoked = true;
        assert_eq!(
            lookup_original(&inventory, "m2", 2, &access, &mut authority).unwrap_err(),
            LookupError::PermissionDenied
        );
        assert_eq!(authority.checks, before_revoke + 1);
        assert_eq!(
            lookup_neighbors(&inventory, "m2", 2, 1, 1, &access, &mut authority).unwrap_err(),
            LookupError::PermissionDenied
        );
        assert_eq!(authority.checks, before_revoke + 2);
    }

    fn valid_delegation() -> TransferRequest {
        let mut request = request(inventory(), Some(1_000_000));
        request.destination.participant = "agent-b".into();
        request.destination.delegated_from = Some("agent-a".into());
        request.inventory.receiving_participant = "agent-b".into();
        request
    }

    #[test]
    fn valid_delegation_still_checks_every_independent_authorization_and_fit_rule() {
        let base = valid_delegation();
        assert_eq!(
            prepare_transfer(&base).record.mode(),
            Some(TransferMode::FullHistory)
        );

        let mut wrong_account = base.clone();
        wrong_account.inventory.receiving_account = "other-account".into();
        assert_eq!(
            prepare_transfer(&wrong_account).record.pause_reason(),
            Some(&TransferPauseReason::ParticipantMismatch)
        );
        let mut wrong_recipient = base.clone();
        wrong_recipient.inventory.receiving_participant = "agent-c".into();
        assert_eq!(
            prepare_transfer(&wrong_recipient).record.pause_reason(),
            Some(&TransferPauseReason::ParticipantMismatch)
        );
        let mut missing_delegation = base.clone();
        missing_delegation.destination.delegated_from = None;
        assert_eq!(
            prepare_transfer(&missing_delegation).record.pause_reason(),
            Some(&TransferPauseReason::ParticipantMismatch)
        );
        let mut spurious_delegation = request(inventory(), Some(1_000_000));
        spurious_delegation.destination.delegated_from = Some("agent-a".into());
        assert_eq!(
            prepare_transfer(&spurious_delegation).record.pause_reason(),
            Some(&TransferPauseReason::ParticipantMismatch)
        );
        let mut excerpt = base.clone();
        excerpt.destination.disclosure = TransferDisclosure::ExcerptOnly;
        assert_eq!(
            prepare_transfer(&excerpt).record.pause_reason(),
            Some(&TransferPauseReason::ExcerptOnlyGrant)
        );
        let mut language = base.clone();
        language.destination.language_supported = false;
        assert_eq!(
            prepare_transfer(&language).record.pause_reason(),
            Some(&TransferPauseReason::LanguageUnsupported)
        );
        let mut reasoning = base.clone();
        reasoning.inventory.reasoning = true;
        reasoning.destination.reasoning_supported = false;
        assert_eq!(
            prepare_transfer(&reasoning).record.pause_reason(),
            Some(&TransferPauseReason::ReasoningUnsupported)
        );
        let mut tools = base.clone();
        tools.destination.tools.clear();
        assert_eq!(
            prepare_transfer(&tools).record.pause_reason(),
            Some(&TransferPauseReason::MissingTool("files.write".into()))
        );
        let mut window = base.clone();
        window.destination.context_window = None;
        assert_eq!(
            prepare_transfer(&window).record.pause_reason(),
            Some(&TransferPauseReason::UnknownContextWindow)
        );
        let mut price = base.clone();
        price.destination.local = false;
        price.destination.cost = TransferCost::Unknown;
        assert_eq!(
            prepare_transfer(&price).record.pause_reason(),
            Some(&TransferPauseReason::UnknownPrice)
        );
        let mut budget = base.clone();
        budget.destination.local = false;
        budget.destination.cost = TransferCost::Known(500);
        budget.destination.budget_remaining = Some(100);
        assert_eq!(
            prepare_transfer(&budget).record.pause_reason(),
            Some(&TransferPauseReason::BudgetExceeded)
        );
        let mut missing = base;
        missing.inventory.entries[0].access = EntryAccess::Unavailable("removed".into());
        assert_eq!(
            prepare_transfer(&missing).record.pause_reason(),
            Some(&TransferPauseReason::MissingEssentialSource("m1".into()))
        );
    }

    #[test]
    fn reduced_preview_reports_actual_payload_ids_omissions_size_and_shortfall_structurally() {
        let mut inventory = inventory();
        // User text deliberately contains a marker-like substring for another entry. The
        // preview must classify by entry identity/revision, never by searching message text.
        inventory.entries[0].content =
            "Keep this exact requirement. Quoted literal: [m2 r2 correction] is only text.".into();
        let full = decide_transfer(&request(inventory.clone(), Some(1_000_000)));
        assert_eq!(full.decision, FitDecision::FullHistory);
        let full_tokens = full.preview.projected_outgoing_tokens;
        let stored_full = full.preview.stored_history_tokens;
        let window = full_tokens - 50;
        let request = request(inventory, Some(window));
        let reduced = decide_transfer(&request);
        let FitDecision::ReducedContextWithLookup {
            shortfall_tokens,
            lookup,
        } = &reduced.decision
        else {
            panic!("expected reduced: {:?}", reduced.decision);
        };
        assert!(*shortfall_tokens > 0);
        assert!(*shortfall_tokens <= full_tokens - window + 64);
        assert_eq!(lookup.len(), 7, "all authorized entries stay reachable");
        let preview = &reduced.preview;
        assert_eq!(preview.stored_history_tokens, stored_full);
        assert!(preview.projected_outgoing_tokens <= window);
        assert!(preview.projected_outgoing_tokens < full_tokens);
        assert_eq!(
            preview.usable_tokens,
            Some(window - preview.projected_outgoing_tokens)
        );
        assert!(!preview.included_entry_ids.iter().any(|(id, _)| id == "m2"));
        assert!(preview.included_entry_ids.iter().any(|(id, _)| id == "m1"));
        assert!(
            preview
                .omissions
                .iter()
                .any(|o| o.id == "m2" && o.reason == OmissionReason::Capacity)
        );
        let messages = reduced.messages.as_ref().expect("reduced payload");
        let current = messages.len().saturating_sub(1).max(1);
        assert_eq!(
            preview.history_tokens,
            framed_prompt_tokens(&messages[1..current])
        );
        let accounted = preview.included_entry_ids.len()
            + preview
                .omissions
                .iter()
                .filter(|o| o.reason == OmissionReason::Capacity)
                .count();
        assert_eq!(
            accounted, 7,
            "every authorized entry is either sent or omitted"
        );
    }

    #[test]
    fn a_300k_token_history_fits_a_million_window_and_one_token_shortfall_is_measured() {
        let mut inventory = inventory();
        inventory.entries.extend((0..300).map(|index| {
            ProjectEntry::included(
                format!("bulk-{index}"),
                1,
                EntryKind::Exchange,
                EntryRole::Assistant,
                "assistant",
                format!("Bulk record {index}: {}", "obsah ".repeat(660)),
            )
        }));
        let mut request = request(inventory, Some(1_000_000));
        let full = decide_transfer(&request);
        assert_eq!(full.decision, FitDecision::FullHistory);
        assert!(full.preview.stored_history_tokens > 300_000);
        assert!(full.preview.history_tokens > 290_000);
        assert!(
            full.preview
                .included_entry_ids
                .iter()
                .any(|(id, _)| id == "bulk-299")
        );
        assert_eq!(full.preview.omissions.len(), 0);
        let full_tokens = full.preview.projected_outgoing_tokens;

        request.destination.context_window = Some(full_tokens);
        assert_eq!(decide_transfer(&request).decision, FitDecision::FullHistory);
        request.destination.context_window = Some(full_tokens - 1);
        let reduced = decide_transfer(&request);
        let FitDecision::ReducedContextWithLookup {
            shortfall_tokens, ..
        } = reduced.decision
        else {
            panic!("expected reduced at one token over: {:?}", reduced.decision);
        };
        assert_eq!(shortfall_tokens, 1);
        assert!(reduced.preview.projected_outgoing_tokens < full_tokens);
        assert!(reduced.preview.omissions.iter().any(|o| o.id == "bulk-0"));
        assert!(
            !reduced
                .preview
                .included_entry_ids
                .iter()
                .any(|(id, _)| id == "bulk-0")
        );
        assert!(
            reduced
                .preview
                .included_entry_ids
                .iter()
                .any(|(id, _)| id == "bulk-299")
        );
    }
}
