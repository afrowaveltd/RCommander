//! CHAT.3a.1 headless project-transfer inventory and fit decision.
//!
//! This module is deliberately pure: it assembles a revisioned inventory of the
//! authorized project history, remeasures the complete request against a destination's
//! explicit window and returns a fit decision. No network, provider or settings write
//! happens here. An unknown window is never treated as unlimited; an excerpt-only
//! disclosure grant cannot silently become full project-history permission.

use crate::chat_context::{ProjectionError, WindowShare, framed_prompt_tokens, project};
use rc_llm::{Message, Role, ToolSpec};

pub const INVENTORY_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryRole {
    User,
    Assistant,
    System,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryAudience {
    Project,
    Private,
    Participants(Vec<String>),
    Accounts(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryAccess {
    Included,
    ReferenceOnly,
    Redacted(String),
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceRevision {
    pub branch: String,
    pub revision: String,
    pub changed_files: Vec<String>,
    pub verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectInventory {
    pub version: u32,
    pub revision: u64,
    pub conversation_id: String,
    pub task_id: String,
    pub source_participant: String,
    pub source_model: String,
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
        language: request.language,
        reasoning: request.reasoning,
        required_tools: request.required_tools,
        source_compressed_view: request.source_compressed_view,
        entries,
        workspace: request.workspace,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferDisclosure {
    FullProjectHistory,
    ExcerptOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferCost {
    Free,
    Known(u64),
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OmissionReason {
    ReferenceOnly,
    Redacted(String),
    Unavailable(String),
    Capacity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Omission {
    pub id: String,
    pub revision: u64,
    pub reason: OmissionReason,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug, PartialEq, Eq)]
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
    } else if destination.participant != inventory.source_participant {
        match &destination.delegated_from {
            Some(previous) if previous == &inventory.source_participant => {}
            _ => paused = Some(TransferPauseReason::ParticipantMismatch),
        }
    } else if destination.delegated_from.is_some() {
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
                .filter(|message| {
                    included_entries.iter().any(|entry| {
                        entry.essential
                            && message
                                .content
                                .contains(&format!("[{} r{} ", entry.id, entry.revision))
                    })
                })
                .cloned()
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
            let projected = projection.messages;
            // `project` drops older groups; mark the dropped authorized entries as capacity
            // omissions, while keeping their original content available through lookup.
            for entry in &included_entries {
                let marker = format!("[{} r{} ", entry.id, entry.revision);
                if !projected
                    .iter()
                    .any(|message| message.content.contains(&marker))
                {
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
                messages: None,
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
        assert!(reduced.messages.is_none());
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
}
