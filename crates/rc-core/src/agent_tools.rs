//! Scoped permissions for agent-facing inspection tools (Milestone 2C).
//!
//! The ordinary [`crate::policy`] engine answers what an agent may do to the filesystem and the
//! network. The provider/setup/resource inspection tools added in 2C are all passive reads, so
//! the file policy alone would let any read request reach private configuration and evidence.
//! This module is the separate, typed permission primitive those tools check at execution time:
//!
//! * **One permission per capability.** Inspecting the provider inventory does not imply
//!   inspecting one connection, reading diagnostics, traversing the Setup Guide, reading resource
//!   state or preparing a repair proposal. Every check names the exact permission.
//! * **Read grants never imply an active operation.** `ProviderActiveOperation` is its own scope
//!   and no read tool ever asks for it or satisfies it.
//! * **Grants mirror the existing policy grant shape.** They have a stable id, an owner-readable
//!   label, an optional expiry, a revocation flag and an explicit target scope. The target scope
//!   is the connection id (or "any connection"); a grant without a connection scope cannot cover
//!   a target-scoped call.
//! * **Revalidation is part of the contract.** A tool checks the permission before computing a
//!   result and checks the same authorization again right before publishing it. The store is
//!   shared (`Arc<Mutex<…>>`), so revoking in the UI is visible to a worker thread immediately and
//!   a pending result is replaced by a denial instead of being returned.
//!
//! Nothing here performs I/O, grants itself or contacts anything: it answers one question about
//! a grant list the owner controls.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// Stable logical identity of the Setup Guide contextual assistant. It is independent of
/// whichever model currently serves it and is granted its own scoped permissions (2D.1).
pub const SETUP_ASSISTANT_AGENT_ID: &str = "setup.guide.assistant";

/// One independently grantable capability of the agent-facing tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AgentToolPermission {
    /// List authorized provider connections and their passive status.
    #[serde(rename = "provider.inventory")]
    ProviderInventory,
    /// Inspect one authorized connection and optional model (declared vs verified capabilities).
    #[serde(rename = "provider.inspect")]
    ProviderInspect,
    /// Read staged diagnostic evidence and repair-oriented diagnosis for one connection.
    #[serde(rename = "provider.diagnostics")]
    ProviderDiagnostics,
    /// Traverse the dynamic Setup Guide tree through its headless builder.
    #[serde(rename = "setup.guide.inspect")]
    SetupGuideInspect,
    /// Read permitted process-local resource state and reservations.
    #[serde(rename = "resource.inspect")]
    ResourceInspect,
    /// Prepare typed repair proposals. Never applies anything.
    #[serde(rename = "provider.repair.propose")]
    ProviderRepairPropose,
    /// Reserved for future explicit active operations (verification, discovery, applying a
    /// repair). No read grant implies it and no 2C tool checks it as satisfied.
    #[serde(rename = "provider.active.operation")]
    ProviderActiveOperation,
    /// Inspect waiting conditions owned by the requesting logical agent.
    #[serde(rename = "wait.own.inspect")]
    WaitOwnInspect,
    /// Inspect waits explicitly shared with the requesting logical agent (a grant naming the task).
    #[serde(rename = "wait.shared.inspect")]
    WaitSharedInspect,
    /// Register authorized local observations (process, file, time, dependency task).
    #[serde(rename = "wait.observe.register")]
    WaitObserveRegister,
    /// Stop observing a wait without cancelling its task or terminating external work.
    #[serde(rename = "wait.observation.stop")]
    WaitObservationStop,
    /// Inspect durable continuation events addressed to the requesting agent or its tasks.
    #[serde(rename = "continuation.event.inspect")]
    ContinuationEventInspect,
    /// Acknowledge receipt of a continuation event. Never approves execution.
    #[serde(rename = "continuation.event.acknowledge")]
    ContinuationEventAcknowledge,
    /// Inspect the compact continuation package of a task.
    #[serde(rename = "continuation.inspect")]
    ContinuationInspect,
    /// Retrieve omitted evidence/waits/revisions through bounded continuation sections.
    #[serde(rename = "continuation.evidence.retrieve")]
    ContinuationEvidenceRetrieve,
    /// Submit a supported typed deterministic task through an owner-approved external session.
    #[serde(rename = "external.task.submit")]
    ExternalTaskSubmit,
    /// Attach an owner-approved external session to an existing authorized task.
    #[serde(rename = "external.task.attach")]
    ExternalTaskAttach,
    /// Detach an external session from a task without cancelling or modifying the task.
    #[serde(rename = "external.task.detach")]
    ExternalTaskDetach,
    /// Inspect tasks, attempts and results within the external session's authorized scope.
    #[serde(rename = "external.task.inspect")]
    ExternalTaskInspect,
    /// Retrieve bounded evidence content for an authorized external session task.
    #[serde(rename = "external.evidence.retrieve")]
    ExternalEvidenceRetrieve,
    /// Receive and answer owner-approved consultations addressed to this external agent.
    #[serde(rename = "external.consultation.receive")]
    ExternalConsultationReceive,
    /// Receive bounded work requests and accept, decline, defer or report on them.
    #[serde(rename = "external.work_request.receive")]
    ExternalWorkRequestReceive,
    /// Use this external session's own durable personal mailbox (correspondence only).
    #[serde(rename = "external.mailbox")]
    ExternalMailbox,
    /// Inspect this external session's own durable resident record and personal room state.
    #[serde(rename = "external.residence.inspect")]
    ExternalResidenceInspect,
    /// Arrange this external session's own room: door, window, sign, presentation and preferences.
    #[serde(rename = "external.residence.room")]
    ExternalResidenceRoom,
    /// View voluntarily shared household information (corridor, shared signs and open windows).
    #[serde(rename = "external.residence.household")]
    ExternalResidenceHousehold,
    /// Manage this external session's own authorized personal storage namespace.
    #[serde(rename = "external.residence.storage")]
    ExternalResidenceStorage,
    /// Read and search this external session's own personal memory, albums and factual time history.
    #[serde(rename = "external.memory.read")]
    ExternalMemoryRead,
    /// Create, revise, link, retire, set aside or restore this session's own personal memories and albums.
    #[serde(rename = "external.memory.write")]
    ExternalMemoryWrite,
    /// Explicitly forget selected personal memory records (destructive, confirmation-gated).
    #[serde(rename = "external.memory.forget")]
    ExternalMemoryForget,
    /// Create and revoke scoped shared views of selected personal memories, fragments or albums.
    #[serde(rename = "external.memory.share")]
    ExternalMemoryShare,
    /// Observe orders this external session participates in (read timeline, artifacts, comments,
    /// export); revoked participants lose future reads immediately.
    #[serde(rename = "external.orders.observe")]
    ExternalOrdersObserve,
    /// Participate in an order: comments, shared-drawer edits, task submission/evidence and handoff.
    #[serde(rename = "external.orders.participate")]
    ExternalOrdersParticipate,
    /// Manage an order: create, invite/remove participants, lifecycle and assignment revisions.
    #[serde(rename = "external.orders.manage")]
    ExternalOrdersManage,
}

impl AgentToolPermission {
    /// Every defined permission, in the stable order used by the UI and tests.
    pub const ALL: [AgentToolPermission; 34] = [
        AgentToolPermission::ProviderInventory,
        AgentToolPermission::ProviderInspect,
        AgentToolPermission::ProviderDiagnostics,
        AgentToolPermission::SetupGuideInspect,
        AgentToolPermission::ResourceInspect,
        AgentToolPermission::ProviderRepairPropose,
        AgentToolPermission::ProviderActiveOperation,
        AgentToolPermission::WaitOwnInspect,
        AgentToolPermission::WaitSharedInspect,
        AgentToolPermission::WaitObserveRegister,
        AgentToolPermission::WaitObservationStop,
        AgentToolPermission::ContinuationEventInspect,
        AgentToolPermission::ContinuationEventAcknowledge,
        AgentToolPermission::ContinuationInspect,
        AgentToolPermission::ContinuationEvidenceRetrieve,
        AgentToolPermission::ExternalTaskSubmit,
        AgentToolPermission::ExternalTaskAttach,
        AgentToolPermission::ExternalTaskDetach,
        AgentToolPermission::ExternalTaskInspect,
        AgentToolPermission::ExternalEvidenceRetrieve,
        AgentToolPermission::ExternalConsultationReceive,
        AgentToolPermission::ExternalWorkRequestReceive,
        AgentToolPermission::ExternalMailbox,
        AgentToolPermission::ExternalResidenceInspect,
        AgentToolPermission::ExternalResidenceRoom,
        AgentToolPermission::ExternalResidenceHousehold,
        AgentToolPermission::ExternalResidenceStorage,
        AgentToolPermission::ExternalMemoryRead,
        AgentToolPermission::ExternalMemoryWrite,
        AgentToolPermission::ExternalMemoryForget,
        AgentToolPermission::ExternalMemoryShare,
        AgentToolPermission::ExternalOrdersObserve,
        AgentToolPermission::ExternalOrdersParticipate,
        AgentToolPermission::ExternalOrdersManage,
    ];

    /// The permissions a read-only inspection surface may expose for granting.
    pub const READ_ONLY: [AgentToolPermission; 6] = [
        AgentToolPermission::ProviderInventory,
        AgentToolPermission::ProviderInspect,
        AgentToolPermission::ProviderDiagnostics,
        AgentToolPermission::SetupGuideInspect,
        AgentToolPermission::ResourceInspect,
        AgentToolPermission::ProviderRepairPropose,
    ];

    /// The permissions the owner UI may grant. Active provider operations remain reserved and are
    /// never offered; waiting/continuation permissions are separate, least-privilege capabilities.
    pub const GRANTABLE: [AgentToolPermission; 33] = [
        AgentToolPermission::ProviderInventory,
        AgentToolPermission::ProviderInspect,
        AgentToolPermission::ProviderDiagnostics,
        AgentToolPermission::SetupGuideInspect,
        AgentToolPermission::ResourceInspect,
        AgentToolPermission::ProviderRepairPropose,
        AgentToolPermission::WaitOwnInspect,
        AgentToolPermission::WaitSharedInspect,
        AgentToolPermission::WaitObserveRegister,
        AgentToolPermission::WaitObservationStop,
        AgentToolPermission::ContinuationEventInspect,
        AgentToolPermission::ContinuationEventAcknowledge,
        AgentToolPermission::ContinuationInspect,
        AgentToolPermission::ContinuationEvidenceRetrieve,
        AgentToolPermission::ExternalTaskSubmit,
        AgentToolPermission::ExternalTaskAttach,
        AgentToolPermission::ExternalTaskDetach,
        AgentToolPermission::ExternalTaskInspect,
        AgentToolPermission::ExternalEvidenceRetrieve,
        AgentToolPermission::ExternalConsultationReceive,
        AgentToolPermission::ExternalWorkRequestReceive,
        AgentToolPermission::ExternalMailbox,
        AgentToolPermission::ExternalResidenceInspect,
        AgentToolPermission::ExternalResidenceRoom,
        AgentToolPermission::ExternalResidenceHousehold,
        AgentToolPermission::ExternalResidenceStorage,
        AgentToolPermission::ExternalMemoryRead,
        AgentToolPermission::ExternalMemoryWrite,
        AgentToolPermission::ExternalMemoryForget,
        AgentToolPermission::ExternalMemoryShare,
        AgentToolPermission::ExternalOrdersObserve,
        AgentToolPermission::ExternalOrdersParticipate,
        AgentToolPermission::ExternalOrdersManage,
    ];

    /// Stable machine-readable code (also used in audit notes and denial results).
    pub fn code(self) -> &'static str {
        match self {
            AgentToolPermission::ProviderInventory => "provider.inventory",
            AgentToolPermission::ProviderInspect => "provider.inspect",
            AgentToolPermission::ProviderDiagnostics => "provider.diagnostics",
            AgentToolPermission::SetupGuideInspect => "setup.guide.inspect",
            AgentToolPermission::ResourceInspect => "resource.inspect",
            AgentToolPermission::ProviderRepairPropose => "provider.repair.propose",
            AgentToolPermission::ProviderActiveOperation => "provider.active.operation",
            AgentToolPermission::WaitOwnInspect => "wait.own.inspect",
            AgentToolPermission::WaitSharedInspect => "wait.shared.inspect",
            AgentToolPermission::WaitObserveRegister => "wait.observe.register",
            AgentToolPermission::WaitObservationStop => "wait.observation.stop",
            AgentToolPermission::ContinuationEventInspect => "continuation.event.inspect",
            AgentToolPermission::ContinuationEventAcknowledge => "continuation.event.acknowledge",
            AgentToolPermission::ContinuationInspect => "continuation.inspect",
            AgentToolPermission::ContinuationEvidenceRetrieve => "continuation.evidence.retrieve",
            AgentToolPermission::ExternalTaskSubmit => "external.task.submit",
            AgentToolPermission::ExternalTaskAttach => "external.task.attach",
            AgentToolPermission::ExternalTaskDetach => "external.task.detach",
            AgentToolPermission::ExternalTaskInspect => "external.task.inspect",
            AgentToolPermission::ExternalEvidenceRetrieve => "external.evidence.retrieve",
            AgentToolPermission::ExternalConsultationReceive => "external.consultation.receive",
            AgentToolPermission::ExternalWorkRequestReceive => "external.work_request.receive",
            AgentToolPermission::ExternalMailbox => "external.mailbox",
            AgentToolPermission::ExternalResidenceInspect => "external.residence.inspect",
            AgentToolPermission::ExternalResidenceRoom => "external.residence.room",
            AgentToolPermission::ExternalResidenceHousehold => "external.residence.household",
            AgentToolPermission::ExternalResidenceStorage => "external.residence.storage",
            AgentToolPermission::ExternalMemoryRead => "external.memory.read",
            AgentToolPermission::ExternalMemoryWrite => "external.memory.write",
            AgentToolPermission::ExternalMemoryForget => "external.memory.forget",
            AgentToolPermission::ExternalMemoryShare => "external.memory.share",
            AgentToolPermission::ExternalOrdersObserve => "external.orders.observe",
            AgentToolPermission::ExternalOrdersParticipate => "external.orders.participate",
            AgentToolPermission::ExternalOrdersManage => "external.orders.manage",
        }
    }

    /// Localization key for the owner-facing name of the permission.
    pub fn label_key(self) -> &'static str {
        match self {
            AgentToolPermission::ProviderInventory => "agent.tools.permission.inventory",
            AgentToolPermission::ProviderInspect => "agent.tools.permission.inspect",
            AgentToolPermission::ProviderDiagnostics => "agent.tools.permission.diagnostics",
            AgentToolPermission::SetupGuideInspect => "agent.tools.permission.guide",
            AgentToolPermission::ResourceInspect => "agent.tools.permission.resources",
            AgentToolPermission::ProviderRepairPropose => "agent.tools.permission.repair",
            AgentToolPermission::ProviderActiveOperation => "agent.tools.permission.active",
            AgentToolPermission::WaitOwnInspect => "agent.tools.permission.wait_own_inspect",
            AgentToolPermission::WaitSharedInspect => "agent.tools.permission.wait_shared_inspect",
            AgentToolPermission::WaitObserveRegister => "agent.tools.permission.wait_register",
            AgentToolPermission::WaitObservationStop => "agent.tools.permission.wait_stop",
            AgentToolPermission::ContinuationEventInspect => {
                "agent.tools.permission.continuation_event_inspect"
            }
            AgentToolPermission::ContinuationEventAcknowledge => {
                "agent.tools.permission.continuation_event_acknowledge"
            }
            AgentToolPermission::ContinuationInspect => {
                "agent.tools.permission.continuation_inspect"
            }
            AgentToolPermission::ContinuationEvidenceRetrieve => {
                "agent.tools.permission.continuation_evidence_retrieve"
            }
            AgentToolPermission::ExternalTaskSubmit => {
                "agent.tools.permission.external_task_submit"
            }
            AgentToolPermission::ExternalTaskAttach => {
                "agent.tools.permission.external_task_attach"
            }
            AgentToolPermission::ExternalTaskDetach => {
                "agent.tools.permission.external_task_detach"
            }
            AgentToolPermission::ExternalTaskInspect => {
                "agent.tools.permission.external_task_inspect"
            }
            AgentToolPermission::ExternalEvidenceRetrieve => {
                "agent.tools.permission.external_evidence_retrieve"
            }
            AgentToolPermission::ExternalConsultationReceive => {
                "agent.tools.permission.external_consultation_receive"
            }
            AgentToolPermission::ExternalWorkRequestReceive => {
                "agent.tools.permission.external_work_request_receive"
            }
            AgentToolPermission::ExternalMailbox => "agent.tools.permission.external_mailbox",
            AgentToolPermission::ExternalResidenceInspect => {
                "agent.tools.permission.external_residence_inspect"
            }
            AgentToolPermission::ExternalResidenceRoom => {
                "agent.tools.permission.external_residence_room"
            }
            AgentToolPermission::ExternalResidenceHousehold => {
                "agent.tools.permission.external_residence_household"
            }
            AgentToolPermission::ExternalResidenceStorage => {
                "agent.tools.permission.external_residence_storage"
            }
            AgentToolPermission::ExternalMemoryRead => {
                "agent.tools.permission.external_memory_read"
            }
            AgentToolPermission::ExternalMemoryWrite => {
                "agent.tools.permission.external_memory_write"
            }
            AgentToolPermission::ExternalMemoryForget => {
                "agent.tools.permission.external_memory_forget"
            }
            AgentToolPermission::ExternalMemoryShare => {
                "agent.tools.permission.external_memory_share"
            }
            AgentToolPermission::ExternalOrdersObserve => {
                "agent.tools.permission.external_orders_observe"
            }
            AgentToolPermission::ExternalOrdersParticipate => {
                "agent.tools.permission.external_orders_participate"
            }
            AgentToolPermission::ExternalOrdersManage => {
                "agent.tools.permission.external_orders_manage"
            }
        }
    }

    /// Localization key for the one-line owner explanation of the permission.
    pub fn help_key(self) -> &'static str {
        match self {
            AgentToolPermission::ProviderInventory => "agent.tools.permission.inventory.help",
            AgentToolPermission::ProviderInspect => "agent.tools.permission.inspect.help",
            AgentToolPermission::ProviderDiagnostics => "agent.tools.permission.diagnostics.help",
            AgentToolPermission::SetupGuideInspect => "agent.tools.permission.guide.help",
            AgentToolPermission::ResourceInspect => "agent.tools.permission.resources.help",
            AgentToolPermission::ProviderRepairPropose => "agent.tools.permission.repair.help",
            AgentToolPermission::ProviderActiveOperation => "agent.tools.permission.active.help",
            AgentToolPermission::WaitOwnInspect => "agent.tools.permission.wait_own_inspect.help",
            AgentToolPermission::WaitSharedInspect => {
                "agent.tools.permission.wait_shared_inspect.help"
            }
            AgentToolPermission::WaitObserveRegister => "agent.tools.permission.wait_register.help",
            AgentToolPermission::WaitObservationStop => "agent.tools.permission.wait_stop.help",
            AgentToolPermission::ContinuationEventInspect => {
                "agent.tools.permission.continuation_event_inspect.help"
            }
            AgentToolPermission::ContinuationEventAcknowledge => {
                "agent.tools.permission.continuation_event_acknowledge.help"
            }
            AgentToolPermission::ContinuationInspect => {
                "agent.tools.permission.continuation_inspect.help"
            }
            AgentToolPermission::ContinuationEvidenceRetrieve => {
                "agent.tools.permission.continuation_evidence_retrieve.help"
            }
            AgentToolPermission::ExternalTaskSubmit => {
                "agent.tools.permission.external_task_submit.help"
            }
            AgentToolPermission::ExternalTaskAttach => {
                "agent.tools.permission.external_task_attach.help"
            }
            AgentToolPermission::ExternalTaskDetach => {
                "agent.tools.permission.external_task_detach.help"
            }
            AgentToolPermission::ExternalTaskInspect => {
                "agent.tools.permission.external_task_inspect.help"
            }
            AgentToolPermission::ExternalEvidenceRetrieve => {
                "agent.tools.permission.external_evidence_retrieve.help"
            }
            AgentToolPermission::ExternalConsultationReceive => {
                "agent.tools.permission.external_consultation_receive.help"
            }
            AgentToolPermission::ExternalWorkRequestReceive => {
                "agent.tools.permission.external_work_request_receive.help"
            }
            AgentToolPermission::ExternalMailbox => "agent.tools.permission.external_mailbox.help",
            AgentToolPermission::ExternalResidenceInspect => {
                "agent.tools.permission.external_residence_inspect.help"
            }
            AgentToolPermission::ExternalResidenceRoom => {
                "agent.tools.permission.external_residence_room.help"
            }
            AgentToolPermission::ExternalResidenceHousehold => {
                "agent.tools.permission.external_residence_household.help"
            }
            AgentToolPermission::ExternalResidenceStorage => {
                "agent.tools.permission.external_residence_storage.help"
            }
            AgentToolPermission::ExternalMemoryRead => {
                "agent.tools.permission.external_memory_read.help"
            }
            AgentToolPermission::ExternalMemoryWrite => {
                "agent.tools.permission.external_memory_write.help"
            }
            AgentToolPermission::ExternalMemoryForget => {
                "agent.tools.permission.external_memory_forget.help"
            }
            AgentToolPermission::ExternalMemoryShare => {
                "agent.tools.permission.external_memory_share.help"
            }
            AgentToolPermission::ExternalOrdersObserve => {
                "agent.tools.permission.external_orders_observe.help"
            }
            AgentToolPermission::ExternalOrdersParticipate => {
                "agent.tools.permission.external_orders_participate.help"
            }
            AgentToolPermission::ExternalOrdersManage => {
                "agent.tools.permission.external_orders_manage.help"
            }
        }
    }

    /// Parse a stable code. Unknown text returns `None` rather than a weaker default.
    pub fn parse_code(code: &str) -> Option<AgentToolPermission> {
        AgentToolPermission::ALL
            .into_iter()
            .find(|permission| permission.code() == code.trim())
    }

    /// True for the passive read permissions this milestone implements.
    pub fn is_read_only(self) -> bool {
        !matches!(
            self,
            AgentToolPermission::ProviderActiveOperation
                | AgentToolPermission::WaitObserveRegister
                | AgentToolPermission::WaitObservationStop
                | AgentToolPermission::ContinuationEventAcknowledge
                | AgentToolPermission::ExternalTaskSubmit
                | AgentToolPermission::ExternalTaskAttach
                | AgentToolPermission::ExternalTaskDetach
                | AgentToolPermission::ExternalConsultationReceive
                | AgentToolPermission::ExternalWorkRequestReceive
                | AgentToolPermission::ExternalMailbox
                | AgentToolPermission::ExternalResidenceRoom
                | AgentToolPermission::ExternalResidenceStorage
                | AgentToolPermission::ExternalMemoryWrite
                | AgentToolPermission::ExternalMemoryForget
                | AgentToolPermission::ExternalMemoryShare
                | AgentToolPermission::ExternalOrdersParticipate
                | AgentToolPermission::ExternalOrdersManage
        )
    }
}

/// One time-limited owner grant for agent-facing tool capabilities.
///
/// The shape intentionally matches [`crate::policy::Grant`]: a stable id for audit and
/// revocation, a human label, an expiry and a `revoked` flag kept after revocation so an audit
/// line can explain the refusal. The target scope is a connection id list, or
/// [`AgentToolGrant::any_connection`] for a grant that covers every configured connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentToolGrant {
    /// Stable id; revocation and audit refer to this exact grant.
    pub id: String,
    /// Owner-readable purpose (`"chat diagnostics"`).
    #[serde(default)]
    pub label: String,
    /// Capability scopes this grant covers. A grant normally carries one; a set is kept so an
    /// owner may combine explicit scopes without making one imply another.
    #[serde(default)]
    pub permissions: BTreeSet<AgentToolPermission>,
    /// Connections this grant covers. Empty with `allow_any_connection` covers all connections.
    #[serde(default)]
    pub connections: Vec<String>,
    /// Cover every configured connection, present and future.
    #[serde(default)]
    pub allow_any_connection: bool,
    /// Agent identities this grant covers. Empty with `allow_any_agent` covers every agent in
    /// this profile (the 2C legacy semantics).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    /// Cover every agent in this profile, present and future.
    ///
    /// A grant saved by 2C has no such field; it was profile-wide (one built-in chat agent), so
    /// a missing value deserialises as `true` rather than silently narrowing existing grants.
    /// A newly constructed grant defaults to the same profile-wide scope until narrowed with
    /// [`AgentToolGrant::agent`] / [`AgentToolGrant::agents`]; the owner UI always selects a
    /// scope explicitly.
    #[serde(default = "legacy_allow_any_agent")]
    pub allow_any_agent: bool,
    /// Task ids this grant covers for wait/continuation tools. Empty with `allow_any_task`
    /// covers every task; an explicit list also marks those tasks as explicitly shared for
    /// `wait.shared.inspect`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<String>,
    /// Cover every task in this profile. Legacy grants without the field keep their broad scope.
    #[serde(default = "legacy_allow_any_task")]
    pub allow_any_task: bool,
    /// Unix timestamp after which the grant is dead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<i64>,
    /// Set when the owner revoked it; kept so the audit log can explain the refusal.
    #[serde(default)]
    pub revoked: bool,
}

fn legacy_allow_any_agent() -> bool {
    true
}

fn legacy_allow_any_task() -> bool {
    true
}

impl AgentToolGrant {
    /// A grant for one or more exact permissions, with no connection scope until one is added.
    ///
    /// The agent scope stays profile-wide (`allow_any_agent: true`) until narrowed with
    /// [`AgentToolGrant::agent`] or [`AgentToolGrant::agents`]. This preserves the effective
    /// scope of every 2C grant; the owner-facing form chooses the agent scope explicitly.
    pub fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        permissions: &[AgentToolPermission],
    ) -> Self {
        AgentToolGrant {
            id: id.into(),
            label: label.into(),
            permissions: permissions.iter().copied().collect(),
            connections: Vec::new(),
            allow_any_connection: false,
            agents: Vec::new(),
            allow_any_agent: true,
            tasks: Vec::new(),
            allow_any_task: true,
            expires: None,
            revoked: false,
        }
    }

    /// Restrict the grant to one connection id.
    pub fn connection(mut self, connection: impl Into<String>) -> Self {
        let connection = connection.into();
        if !self.connections.contains(&connection) {
            self.connections.push(connection);
        }
        self
    }

    /// Cover every configured connection instead of a fixed list.
    pub fn any_connection(mut self) -> Self {
        self.allow_any_connection = true;
        self
    }

    /// Restrict the grant to one agent identity, replacing any broader agent scope.
    pub fn agent(mut self, agent: impl Into<String>) -> Self {
        self.allow_any_agent = false;
        self.agents.clear();
        let agent = agent.into();
        if !agent.is_empty() {
            self.agents.push(agent);
        }
        self
    }

    /// Restrict the grant to an explicit list of agent identities.
    pub fn agents<I, S>(mut self, agents: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allow_any_agent = false;
        self.agents.clear();
        for agent in agents {
            let agent = agent.into();
            if !agent.is_empty() && !self.agents.contains(&agent) {
                self.agents.push(agent);
            }
        }
        self
    }

    /// Cover every agent in this profile (explicit broader group).
    pub fn any_agent(mut self) -> Self {
        self.allow_any_agent = true;
        self.agents.clear();
        self
    }

    /// True when this grant's agent scope covers `agent`.
    pub fn allows_agent(&self, agent: &str) -> bool {
        if self.allow_any_agent {
            return true;
        }
        !agent.is_empty() && self.agents.iter().any(|known| known == agent)
    }

    /// Restrict the grant to one task id, replacing any broader task scope.
    pub fn task(mut self, task: impl Into<String>) -> Self {
        self.allow_any_task = false;
        self.tasks.clear();
        let task = task.into();
        if !task.is_empty() {
            self.tasks.push(task);
        }
        self
    }

    /// Restrict the grant to an explicit list of task ids.
    pub fn tasks<I, S>(mut self, tasks: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allow_any_task = false;
        self.tasks.clear();
        for task in tasks {
            let task = task.into();
            if !task.is_empty() && !self.tasks.contains(&task) {
                self.tasks.push(task);
            }
        }
        self
    }

    /// Cover every task in this profile (explicit broader scope).
    pub fn any_task(mut self) -> Self {
        self.allow_any_task = true;
        self.tasks.clear();
        self
    }

    /// True when the grant's task scope covers `task`. `None` is a collection-level check: a
    /// grant scoped to explicit task ids still covers the collection so results can be filtered.
    pub fn allows_task(&self, task: Option<&str>) -> bool {
        if self.allow_any_task {
            return true;
        }
        match task {
            None => !self.tasks.is_empty(),
            Some(task) => !task.is_empty() && self.tasks.iter().any(|known| known == task),
        }
    }

    /// True when the grant explicitly names this task (never satisfied by a broad `any_task`
    /// grant). Used for shared-wait inspection where an explicit share is required.
    pub fn explicitly_shares_task(&self, task: &str) -> bool {
        !task.is_empty() && self.tasks.iter().any(|known| known == task)
    }

    /// True when this grant covers `permission`, `agent` and `connection` at `now`.
    pub fn covers_for(
        &self,
        permission: AgentToolPermission,
        agent: &str,
        connection: Option<&str>,
        now: i64,
    ) -> bool {
        self.covers(permission, connection, now) && self.allows_agent(agent)
    }

    /// Expire the grant after the given unix timestamp.
    pub fn until(mut self, expires: i64) -> Self {
        self.expires = Some(expires);
        self
    }

    pub fn with_revoked(mut self, revoked: bool) -> Self {
        self.revoked = revoked;
        self
    }

    /// True when the grant is usable at `now`.
    pub fn is_active(&self, now: i64) -> bool {
        !self.revoked && self.expires.is_none_or(|expires| now < expires)
    }

    /// True when this grant is active, carries `permission` and covers `connection`.
    ///
    /// A call without a connection target (for example the resource overview or the Setup Guide
    /// traversal) is covered by any active grant carrying the permission; the connection scope
    /// only narrows target-scoped calls.
    pub fn covers(
        &self,
        permission: AgentToolPermission,
        connection: Option<&str>,
        now: i64,
    ) -> bool {
        if !self.is_active(now) || !self.permissions.contains(&permission) {
            return false;
        }
        match connection {
            None => true,
            Some(id) => {
                self.allow_any_connection || self.connections.iter().any(|known| known == id)
            }
        }
    }
}

/// Why a tool call was refused by the scoped permission primitive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentToolDenialReason {
    /// No grant carries this permission.
    PermissionRequired,
    /// A grant carries the permission, but not for this connection target.
    TargetOutOfScope,
    /// A grant carries the permission, but not for this task target.
    TaskOutOfScope,
    /// A grant carries the permission, but not for the requesting agent.
    AgentOutOfScope,
    /// The grant that covered this permission was revoked.
    GrantRevoked,
    /// The grant that covered this permission expired.
    GrantExpired,
}

impl AgentToolDenialReason {
    pub fn code(self) -> &'static str {
        match self {
            AgentToolDenialReason::PermissionRequired => "permission_required",
            AgentToolDenialReason::TargetOutOfScope => "target_out_of_scope",
            AgentToolDenialReason::TaskOutOfScope => "task_out_of_scope",
            AgentToolDenialReason::AgentOutOfScope => "agent_out_of_scope",
            AgentToolDenialReason::GrantRevoked => "grant_revoked",
            AgentToolDenialReason::GrantExpired => "grant_expired",
        }
    }

    /// Localization key for a human-readable explanation.
    pub fn message_key(self) -> &'static str {
        match self {
            AgentToolDenialReason::PermissionRequired => "agent.tool.deny.permission_required",
            AgentToolDenialReason::TargetOutOfScope => "agent.tool.deny.target_out_of_scope",
            AgentToolDenialReason::TaskOutOfScope => "agent.tool.deny.task_out_of_scope",
            AgentToolDenialReason::AgentOutOfScope => "agent.tool.deny.agent_out_of_scope",
            AgentToolDenialReason::GrantRevoked => "agent.tool.deny.grant_revoked",
            AgentToolDenialReason::GrantExpired => "agent.tool.deny.grant_expired",
        }
    }
}

/// A structured refusal: names the permission and target, never includes protected data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentToolDenial {
    pub reason: AgentToolDenialReason,
    pub permission: AgentToolPermission,
    pub connection: Option<String>,
    /// Task target for wait/continuation tools, when the call named one.
    pub task: Option<String>,
    /// Requesting agent identity, when the refusal is about the agent scope or for audit.
    pub agent: Option<String>,
}

impl AgentToolDenial {
    pub fn code(&self) -> &'static str {
        self.reason.code()
    }

    pub fn message_key(&self) -> &'static str {
        self.reason.message_key()
    }

    /// Bounded English explanation for a model. Safe to return: it repeats only the permission
    /// code and the connection id the model already named.
    pub fn message(&self) -> String {
        let permission = self.permission.code();
        match (&self.reason, &self.connection) {
            (AgentToolDenialReason::PermissionRequired, _) => format!(
                "The owner has not granted the permission “{permission}”. Ask the owner to grant \
                 it in Options → Security; nothing was inspected, contacted or changed."
            ),
            (AgentToolDenialReason::TargetOutOfScope, Some(connection)) => format!(
                "The permission “{permission}” does not cover connection “{connection}”. Ask the \
                 owner for a grant that includes this connection; nothing was inspected, \
                 contacted or changed."
            ),
            (AgentToolDenialReason::TargetOutOfScope, None) => format!(
                "The permission “{permission}” does not cover this target. Ask the owner for a grant that includes it; nothing was inspected, contacted or changed."
            ),
            (AgentToolDenialReason::TaskOutOfScope, _) => format!(
                "The permission “{permission}” does not cover this task. Ask the owner for a grant that includes the task (or explicitly shares it); nothing was inspected, contacted or changed."
            ),
            (AgentToolDenialReason::AgentOutOfScope, _) => format!(
                "The permission “{permission}” is not granted to this agent. Ask the owner for a \
                 grant that includes this agent; nothing was inspected, contacted or changed."
            ),
            (AgentToolDenialReason::GrantRevoked, _) => format!(
                "The grant for permission “{permission}” was revoked. No result was published and \
                 nothing was inspected, contacted or changed."
            ),
            (AgentToolDenialReason::GrantExpired, _) => format!(
                "The grant for permission “{permission}” expired. Ask the owner to renew it; \
                 nothing was inspected, contacted or changed."
            ),
        }
    }
}

/// The exact authorization one call obtained at execution time.
///
/// Kept and passed back to [`AgentToolPermissions::revalidate`] before the computed result is
/// published, so a revocation or change between the check and publication is caught.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentToolAuthorization {
    pub permission: AgentToolPermission,
    pub connection: Option<String>,
    /// Task target for wait/continuation tools, when the call named one.
    pub task: Option<String>,
    pub grant_id: String,
}

/// The shared owner grant list the tools consult on every call.
///
/// Clones share the same state: the UI revokes in one clone and a chat worker checks in another,
/// which is what makes revocation immediate for subsequent calls and pending results.
#[derive(Clone, Debug)]
pub struct AgentToolPermissions {
    inner: Arc<Mutex<Vec<AgentToolGrant>>>,
}

impl Default for AgentToolPermissions {
    fn default() -> Self {
        AgentToolPermissions::from_grants(Vec::new())
    }
}

impl AgentToolPermissions {
    pub fn from_grants(grants: Vec<AgentToolGrant>) -> Self {
        AgentToolPermissions {
            inner: Arc::new(Mutex::new(grants)),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<AgentToolGrant>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A snapshot of every grant, active or not, in insertion order.
    pub fn snapshot(&self) -> Vec<AgentToolGrant> {
        self.lock().clone()
    }

    /// Replace the whole list (settings load/apply). This is owner configuration, not a tool
    /// grant: a revoked grant stays revoked only if the settings still carry the flag.
    pub fn replace_from_grants(&self, grants: Vec<AgentToolGrant>) {
        *self.lock() = grants;
    }

    /// Add or replace a grant by id.
    pub fn grant(&self, grant: AgentToolGrant) -> String {
        let id = grant.id.clone();
        let mut grants = self.lock();
        grants.retain(|existing| existing.id != id);
        grants.push(grant);
        id
    }

    /// Revoke one grant by id. It stays in the list so audit can name it.
    pub fn revoke(&self, id: &str) -> bool {
        let mut grants = self.lock();
        match grants.iter_mut().find(|grant| grant.id == id) {
            Some(grant) => {
                grant.revoked = true;
                true
            }
            None => false,
        }
    }

    /// Revoke every active grant; returns how many changed.
    pub fn revoke_all(&self) -> usize {
        let mut grants = self.lock();
        let mut changed = 0;
        for grant in grants.iter_mut() {
            if !grant.revoked {
                grant.revoked = true;
                changed += 1;
            }
        }
        changed
    }

    /// Check one operation at execution time for a known requesting agent.
    ///
    /// The agent identity is independent of the model serving it: a grant scoped to agent A
    /// works for A under any model and never for agent B under the same model.
    pub fn authorize_for(
        &self,
        agent: &str,
        permission: AgentToolPermission,
        connection: Option<&str>,
        now: i64,
    ) -> Result<AgentToolAuthorization, AgentToolDenial> {
        self.authorize_inner(Some(agent), permission, connection, now)
    }

    /// Backward-compatible one-shot check without an agent identity.
    ///
    /// Only a grant that explicitly covers every agent (`allow_any_agent`) can satisfy this, so
    /// an agent-scoped grant is never silently treated as broad. Tools always call
    /// [`Self::authorize_for`] with the live requesting agent.
    pub fn authorize(
        &self,
        permission: AgentToolPermission,
        connection: Option<&str>,
        now: i64,
    ) -> Result<AgentToolAuthorization, AgentToolDenial> {
        self.authorize_inner(None, permission, connection, now)
    }

    fn authorize_inner(
        &self,
        agent: Option<&str>,
        permission: AgentToolPermission,
        connection: Option<&str>,
        now: i64,
    ) -> Result<AgentToolAuthorization, AgentToolDenial> {
        let grants = self.lock();
        let matching: Vec<&AgentToolGrant> = grants
            .iter()
            .filter(|grant| grant.permissions.contains(&permission))
            .collect();
        let agent_matches = |grant: &&AgentToolGrant| match agent {
            Some(agent) => grant.allows_agent(agent),
            None => grant.allow_any_agent,
        };
        let active = matching.iter().find(|grant| {
            agent_matches(grant)
                && grant.covers(permission, connection, now)
                && agent.is_none_or(|agent| grant.covers_for(permission, agent, connection, now))
        });
        if let Some(active) = active {
            return Ok(AgentToolAuthorization {
                permission,
                connection: connection.map(str::to_string),
                task: None,
                grant_id: active.id.clone(),
            });
        }
        let denial = |reason| AgentToolDenial {
            reason,
            permission,
            connection: connection.map(str::to_string),
            task: None,
            agent: agent.map(str::to_string),
        };
        if matching.is_empty() {
            return Err(denial(AgentToolDenialReason::PermissionRequired));
        }
        let agent_targeted: Vec<&&AgentToolGrant> = matching
            .iter()
            .filter(|grant| agent_matches(grant))
            .collect();
        if agent_targeted.is_empty() {
            return Err(denial(AgentToolDenialReason::AgentOutOfScope));
        }
        let could_cover = |grant: &&AgentToolGrant| match connection {
            None => true,
            Some(id) => {
                grant.allow_any_connection || grant.connections.iter().any(|known| known == id)
            }
        };
        let targeted: Vec<&&AgentToolGrant> = agent_targeted
            .iter()
            .copied()
            .filter(|grant| could_cover(grant))
            .collect();
        if targeted.iter().any(|grant| grant.revoked) {
            return Err(denial(AgentToolDenialReason::GrantRevoked));
        }
        if targeted
            .iter()
            .any(|grant| grant.expires.is_some_and(|expires| now >= expires))
        {
            return Err(denial(AgentToolDenialReason::GrantExpired));
        }
        Err(denial(AgentToolDenialReason::TargetOutOfScope))
    }

    /// Check one task-scoped operation at execution time for a known requesting agent.
    ///
    /// The task scope is an independent target dimension: a grant limited to specific tasks
    /// never covers another task. `WaitSharedInspect` additionally requires the grant to name the
    /// task explicitly (a broad `any_task` grant does not share another agent's waits).
    pub fn authorize_task_for(
        &self,
        agent: &str,
        permission: AgentToolPermission,
        task: Option<&str>,
        now: i64,
    ) -> Result<AgentToolAuthorization, AgentToolDenial> {
        let grants = self.lock();
        let matching: Vec<&AgentToolGrant> = grants
            .iter()
            .filter(|grant| grant.permissions.contains(&permission))
            .collect();
        let denial = |reason| AgentToolDenial {
            reason,
            permission,
            connection: None,
            task: task.map(str::to_string),
            agent: Some(agent.to_string()),
        };
        if matching.is_empty() {
            return Err(denial(AgentToolDenialReason::PermissionRequired));
        }
        let agent_targeted: Vec<&AgentToolGrant> = matching
            .iter()
            .copied()
            .filter(|grant| grant.allows_agent(agent))
            .collect();
        if agent_targeted.is_empty() {
            return Err(denial(AgentToolDenialReason::AgentOutOfScope));
        }
        let task_ok = |grant: &AgentToolGrant| {
            if permission == AgentToolPermission::WaitSharedInspect {
                match task {
                    Some(task) => grant.explicitly_shares_task(task),
                    None => !grant.tasks.is_empty() || grant.allow_any_task,
                }
            } else {
                grant.allows_task(task)
            }
        };
        let targeted: Vec<&AgentToolGrant> = agent_targeted
            .iter()
            .copied()
            .filter(|grant| task_ok(grant))
            .collect();
        let active = targeted.iter().find(|grant| grant.is_active(now));
        if let Some(active) = active {
            return Ok(AgentToolAuthorization {
                permission,
                connection: None,
                task: task.map(str::to_string),
                grant_id: active.id.clone(),
            });
        }
        if targeted.iter().any(|grant| grant.revoked) {
            return Err(denial(AgentToolDenialReason::GrantRevoked));
        }
        if targeted
            .iter()
            .any(|grant| grant.expires.is_some_and(|expires| now >= expires))
        {
            return Err(denial(AgentToolDenialReason::GrantExpired));
        }
        Err(denial(AgentToolDenialReason::TaskOutOfScope))
    }

    /// Re-check a task-scoped authorization immediately before publishing a result.
    pub fn revalidate_task_for(
        &self,
        authorization: &AgentToolAuthorization,
        permission: AgentToolPermission,
        agent: &str,
        task: Option<&str>,
        now: i64,
    ) -> Result<(), AgentToolDenial> {
        let denial = |reason| AgentToolDenial {
            reason,
            permission,
            connection: None,
            task: task.map(str::to_string),
            agent: Some(agent.to_string()),
        };
        if authorization.permission != permission || authorization.task.as_deref() != task {
            return Err(denial(if authorization.permission != permission {
                AgentToolDenialReason::PermissionRequired
            } else {
                AgentToolDenialReason::TaskOutOfScope
            }));
        }
        let grants = self.lock();
        let Some(grant) = grants
            .iter()
            .find(|grant| grant.id == authorization.grant_id)
        else {
            return Err(denial(AgentToolDenialReason::GrantRevoked));
        };
        if grant.revoked {
            return Err(denial(AgentToolDenialReason::GrantRevoked));
        }
        if grant.expires.is_some_and(|expires| now >= expires) {
            return Err(denial(AgentToolDenialReason::GrantExpired));
        }
        if !grant.allows_agent(agent) {
            return Err(denial(AgentToolDenialReason::AgentOutOfScope));
        }
        if !grant.permissions.contains(&permission) {
            return Err(denial(AgentToolDenialReason::PermissionRequired));
        }
        let task_ok = if permission == AgentToolPermission::WaitSharedInspect {
            match task {
                Some(task) => grant.explicitly_shares_task(task),
                None => !grant.tasks.is_empty() || grant.allow_any_task,
            }
        } else {
            grant.allows_task(task)
        };
        if !task_ok {
            return Err(denial(AgentToolDenialReason::TaskOutOfScope));
        }
        Ok(())
    }

    /// Re-check an authorization obtained earlier, for the exact requesting agent, immediately
    /// before publishing a result.
    ///
    /// Revocation, expiry, a removed grant, a changed target or a changed agent scope all fail
    /// here. A pending result must be discarded rather than returned when this fails.
    pub fn revalidate_for(
        &self,
        authorization: &AgentToolAuthorization,
        permission: AgentToolPermission,
        agent: &str,
        connection: Option<&str>,
        now: i64,
    ) -> Result<(), AgentToolDenial> {
        self.revalidate_inner(authorization, permission, Some(agent), connection, now)
    }

    /// Backward-compatible re-check without an agent identity; only a broad grant can match.
    pub fn revalidate(
        &self,
        authorization: &AgentToolAuthorization,
        permission: AgentToolPermission,
        connection: Option<&str>,
        now: i64,
    ) -> Result<(), AgentToolDenial> {
        self.revalidate_inner(authorization, permission, None, connection, now)
    }

    fn revalidate_inner(
        &self,
        authorization: &AgentToolAuthorization,
        permission: AgentToolPermission,
        agent: Option<&str>,
        connection: Option<&str>,
        now: i64,
    ) -> Result<(), AgentToolDenial> {
        let denial = |reason| AgentToolDenial {
            reason,
            permission,
            connection: connection.map(str::to_string),
            task: None,
            agent: agent.map(str::to_string),
        };
        if authorization.permission != permission
            || authorization.connection.as_deref() != connection
        {
            return Err(denial(if authorization.permission != permission {
                AgentToolDenialReason::PermissionRequired
            } else {
                AgentToolDenialReason::TargetOutOfScope
            }));
        }
        let grants = self.lock();
        let Some(grant) = grants
            .iter()
            .find(|grant| grant.id == authorization.grant_id)
        else {
            return Err(denial(AgentToolDenialReason::GrantRevoked));
        };
        if grant.revoked {
            return Err(denial(AgentToolDenialReason::GrantRevoked));
        }
        if grant.expires.is_some_and(|expires| now >= expires) {
            return Err(denial(AgentToolDenialReason::GrantExpired));
        }
        let agent_ok = match agent {
            Some(agent) => grant.allows_agent(agent),
            None => grant.allow_any_agent,
        };
        if !agent_ok {
            return Err(denial(AgentToolDenialReason::AgentOutOfScope));
        }
        if !grant.covers(permission, connection, now)
            || agent.is_some_and(|agent| !grant.covers_for(permission, agent, connection, now))
        {
            return Err(denial(AgentToolDenialReason::TargetOutOfScope));
        }
        Ok(())
    }

    /// Convenience for a one-shot check for a known agent.
    pub fn is_granted_for(
        &self,
        agent: &str,
        permission: AgentToolPermission,
        connection: Option<&str>,
        now: i64,
    ) -> bool {
        self.authorize_for(agent, permission, connection, now)
            .is_ok()
    }

    /// Convenience for a one-shot check; only a broad grant can satisfy it.
    pub fn is_granted(
        &self,
        permission: AgentToolPermission,
        connection: Option<&str>,
        now: i64,
    ) -> bool {
        self.authorize(permission, connection, now).is_ok()
    }

    /// Every grant that carries `permission`, for the owner-facing security page.
    pub fn grants_for(&self, permission: AgentToolPermission) -> Vec<AgentToolGrant> {
        self.lock()
            .iter()
            .filter(|grant| grant.permissions.contains(&permission))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> i64 {
        1_000
    }

    #[test]
    fn each_permission_is_granted_separately_and_read_never_implies_active() {
        let permissions = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new(
                "g-inventory",
                "inventory",
                &[AgentToolPermission::ProviderInventory],
            )
            .any_connection(),
            AgentToolGrant::new(
                "g-inspect",
                "inspect",
                &[AgentToolPermission::ProviderInspect],
            )
            .connection("ollama"),
            AgentToolGrant::new(
                "g-diagnostics",
                "diagnostics",
                &[AgentToolPermission::ProviderDiagnostics],
            )
            .connection("ollama"),
            AgentToolGrant::new(
                "g-guide",
                "guide",
                &[AgentToolPermission::SetupGuideInspect],
            )
            .any_connection(),
            AgentToolGrant::new(
                "g-resources",
                "resources",
                &[AgentToolPermission::ResourceInspect],
            )
            .any_connection(),
            AgentToolGrant::new(
                "g-repair",
                "repair",
                &[AgentToolPermission::ProviderRepairPropose],
            )
            .connection("ollama"),
        ]);
        assert!(permissions.is_granted(
            AgentToolPermission::ProviderInventory,
            Some("other"),
            now()
        ));
        assert!(permissions.is_granted(
            AgentToolPermission::ProviderInspect,
            Some("ollama"),
            now()
        ));
        assert!(permissions.is_granted(AgentToolPermission::SetupGuideInspect, None, now()));
        assert!(permissions.is_granted(AgentToolPermission::ResourceInspect, None, now()));
        // Every read grant, including all of them combined, never satisfies an active operation.
        assert_eq!(
            permissions
                .authorize(
                    AgentToolPermission::ProviderActiveOperation,
                    Some("ollama"),
                    now()
                )
                .unwrap_err()
                .reason,
            AgentToolDenialReason::PermissionRequired
        );
        assert_eq!(
            permissions
                .authorize(
                    AgentToolPermission::ProviderInventory,
                    Some("ollama"),
                    now()
                )
                .unwrap()
                .grant_id,
            "g-inventory"
        );
        // Removing one permission's grant does not weaken another.
        assert!(permissions.revoke("g-inventory"));
        assert!(!permissions.is_granted(
            AgentToolPermission::ProviderInventory,
            Some("ollama"),
            now()
        ));
        assert!(permissions.is_granted(
            AgentToolPermission::ProviderInspect,
            Some("ollama"),
            now()
        ));
    }

    #[test]
    fn a_connection_outside_the_grant_is_refused_without_revealing_other_connections() {
        let permissions = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new(
                "g-inspect-a",
                "inspect a",
                &[AgentToolPermission::ProviderInspect],
            )
            .connection("provider-a"),
        ]);
        let allowed = permissions
            .authorize(
                AgentToolPermission::ProviderInspect,
                Some("provider-a"),
                now(),
            )
            .unwrap();
        assert_eq!(allowed.grant_id, "g-inspect-a");
        let denied = permissions
            .authorize(
                AgentToolPermission::ProviderInspect,
                Some("provider-b"),
                now(),
            )
            .unwrap_err();
        assert_eq!(denied.reason, AgentToolDenialReason::TargetOutOfScope);
        assert_eq!(denied.code(), "target_out_of_scope");
        assert_eq!(denied.permission, AgentToolPermission::ProviderInspect);
        assert!(!denied.message().contains("provider-a"));
        // A grant without a connection scope covers nothing target-scoped.
        let unscoped = AgentToolPermissions::from_grants(vec![AgentToolGrant::new(
            "g-unscoped",
            "unscoped",
            &[AgentToolPermission::ProviderInspect],
        )]);
        assert_eq!(
            unscoped
                .authorize(
                    AgentToolPermission::ProviderInspect,
                    Some("provider-a"),
                    now()
                )
                .unwrap_err()
                .reason,
            AgentToolDenialReason::TargetOutOfScope
        );
    }

    #[test]
    fn revocation_is_immediate_for_follow_up_calls_and_pending_results() {
        let permissions = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new(
                "g-inspect",
                "inspect",
                &[AgentToolPermission::ProviderInspect],
            )
            .connection("ollama"),
        ]);
        let worker = permissions.clone();
        let authorization = worker
            .authorize(AgentToolPermission::ProviderInspect, Some("ollama"), now())
            .unwrap();
        // A result was computed under this authorization; the owner revokes before publication.
        assert!(permissions.revoke("g-inspect"));
        let pending = worker
            .revalidate(
                &authorization,
                AgentToolPermission::ProviderInspect,
                Some("ollama"),
                now(),
            )
            .unwrap_err();
        assert_eq!(pending.reason, AgentToolDenialReason::GrantRevoked);
        assert_eq!(
            worker
                .authorize(AgentToolPermission::ProviderInspect, Some("ollama"), now())
                .unwrap_err()
                .reason,
            AgentToolDenialReason::GrantRevoked
        );
        // A grant cannot be used for another permission or another connection.
        let other = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new("g", "g", &[AgentToolPermission::ProviderInspect])
                .connection("ollama"),
        ]);
        let auth = other
            .authorize(AgentToolPermission::ProviderInspect, Some("ollama"), now())
            .unwrap();
        assert_eq!(
            other
                .revalidate(
                    &auth,
                    AgentToolPermission::ProviderDiagnostics,
                    Some("ollama"),
                    now()
                )
                .unwrap_err()
                .reason,
            AgentToolDenialReason::PermissionRequired
        );
        assert_eq!(
            other
                .revalidate(
                    &auth,
                    AgentToolPermission::ProviderInspect,
                    Some("other"),
                    now()
                )
                .unwrap_err()
                .reason,
            AgentToolDenialReason::TargetOutOfScope
        );
    }

    #[test]
    fn expired_grants_fail_closed_and_revoke_all_marks_every_open_grant() {
        let permissions = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new(
                "g-until",
                "temporary",
                &[AgentToolPermission::ResourceInspect],
            )
            .any_connection()
            .until(500),
            AgentToolGrant::new("g-open", "open", &[AgentToolPermission::ResourceInspect])
                .any_connection(),
        ]);
        let expired = permissions
            .authorize(AgentToolPermission::ResourceInspect, None, now())
            .expect("the open grant still covers the permission");
        assert_eq!(expired.grant_id, "g-open");
        // Only the expired grant alone fails with the expired reason.
        let only_expired = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new(
                "g-until",
                "temporary",
                &[AgentToolPermission::ResourceInspect],
            )
            .any_connection()
            .until(500),
        ]);
        assert_eq!(
            only_expired
                .authorize(AgentToolPermission::ResourceInspect, None, now())
                .unwrap_err()
                .reason,
            AgentToolDenialReason::GrantExpired
        );
        assert_eq!(permissions.revoke_all(), 2);
        assert_eq!(permissions.revoke_all(), 0);
    }

    #[test]
    fn grants_round_trip_through_settings_shaped_serde_without_losing_state() {
        let grants = vec![
            AgentToolGrant::new(
                "g-1",
                "owner diagnostics",
                &[
                    AgentToolPermission::ProviderDiagnostics,
                    AgentToolPermission::ProviderRepairPropose,
                ],
            )
            .connection("ollama")
            .connection("strata")
            .until(9_999),
            AgentToolGrant::new(
                "g-2",
                "revoked inventory",
                &[AgentToolPermission::ProviderInventory],
            )
            .any_connection()
            .with_revoked(true),
        ];
        let text = serde_json::to_string(&grants).unwrap();
        let restored: Vec<AgentToolGrant> = serde_json::from_str(&text).unwrap();
        assert_eq!(restored, grants);
        let permissions = AgentToolPermissions::from_grants(restored);
        assert!(permissions.is_granted(
            AgentToolPermission::ProviderDiagnostics,
            Some("strata"),
            100
        ));
        assert_eq!(
            permissions
                .authorize(AgentToolPermission::ProviderInventory, Some("x"), 100)
                .unwrap_err()
                .reason,
            AgentToolDenialReason::GrantRevoked
        );
        assert_eq!(
            permissions
                .grants_for(AgentToolPermission::ProviderInventory)
                .len(),
            1
        );
    }

    #[test]
    fn agent_scoped_grant_allows_only_named_agents_and_legacy_grants_stay_profile_wide() {
        let permissions = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new(
                "g-chat",
                "chat only",
                &[AgentToolPermission::ProviderInspect],
            )
            .connection("ollama")
            .agent("chat"),
        ]);
        let now = 1_000;
        assert!(permissions.is_granted_for(
            "chat",
            AgentToolPermission::ProviderInspect,
            Some("ollama"),
            now
        ));
        assert_eq!(
            permissions
                .authorize_for(
                    "other-agent",
                    AgentToolPermission::ProviderInspect,
                    Some("ollama"),
                    now
                )
                .unwrap_err()
                .reason,
            AgentToolDenialReason::AgentOutOfScope
        );
        // The legacy agent-less authorize never treats an agent-scoped grant as broad.
        assert_eq!(
            permissions
                .authorize(AgentToolPermission::ProviderInspect, Some("ollama"), now)
                .unwrap_err()
                .reason,
            AgentToolDenialReason::AgentOutOfScope
        );
        let message = permissions
            .authorize_for(
                "other-agent",
                AgentToolPermission::ProviderInspect,
                Some("ollama"),
                now,
            )
            .unwrap_err()
            .message();
        assert!(message.contains("provider.inspect"));
        assert!(
            !message.contains("chat"),
            "the refusal must not reveal another agent id: {message}"
        );

        // Old 2C JSON has no agent fields and stays profile-wide (it was already broad).
        let legacy: AgentToolGrant = serde_json::from_value(serde_json::json!({
            "id": "g-legacy",
            "label": "legacy",
            "permissions": ["provider.inspect"],
            "connections": ["ollama"],
            "allow_any_connection": false,
            "expires": null,
            "revoked": false
        }))
        .unwrap();
        assert!(legacy.allow_any_agent);
        let restored = AgentToolPermissions::from_grants(vec![legacy]);
        assert!(restored.is_granted_for(
            "anything",
            AgentToolPermission::ProviderInspect,
            Some("ollama"),
            now
        ));

        // A narrowed grant round-trips with its explicit agents and never covers anyone else.
        let scoped = AgentToolGrant::new("g-two", "two", &[AgentToolPermission::ResourceInspect])
            .any_connection()
            .agents(["agent-a", "agent-b"]);
        let encoded = serde_json::to_value(&scoped).unwrap();
        assert_eq!(encoded["allow_any_agent"], false);
        assert_eq!(encoded["agents"], serde_json::json!(["agent-a", "agent-b"]));
        let decoded: AgentToolGrant = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, scoped);
        let two = AgentToolPermissions::from_grants(vec![decoded]);
        assert!(two.is_granted_for("agent-a", AgentToolPermission::ResourceInspect, None, now));
        assert!(!two.is_granted_for("agent-c", AgentToolPermission::ResourceInspect, None, now));
        // Explicit broad selection clears the specific list.
        let broad = AgentToolGrant::new(
            "g-all-agents",
            "all",
            &[AgentToolPermission::ResourceInspect],
        )
        .any_connection()
        .agent("agent-a")
        .any_agent();
        assert!(broad.allow_any_agent);
        assert!(broad.agents.is_empty());
        assert!(broad.allows_agent("agent-z"));
    }

    #[test]
    fn revalidation_tracks_agent_scope_changes_and_independent_revocation() {
        let permissions = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new(
                "g-a",
                "agent a",
                &[
                    AgentToolPermission::ProviderDiagnostics,
                    AgentToolPermission::ProviderInventory,
                ],
            )
            .connection("ollama")
            .agent("agent-a"),
            AgentToolGrant::new(
                "g-b",
                "agent b",
                &[AgentToolPermission::ProviderDiagnostics],
            )
            .connection("ollama")
            .agent("agent-b"),
        ]);
        let now = 1_000;
        let authorization = permissions
            .authorize_for(
                "agent-a",
                AgentToolPermission::ProviderDiagnostics,
                Some("ollama"),
                now,
            )
            .unwrap();
        assert_eq!(authorization.grant_id, "g-a");
        assert!(
            permissions
                .revalidate_for(
                    &authorization,
                    AgentToolPermission::ProviderDiagnostics,
                    "agent-a",
                    Some("ollama"),
                    now
                )
                .is_ok()
        );
        // The same authorization cannot be revalidated for another agent.
        assert_eq!(
            permissions
                .revalidate_for(
                    &authorization,
                    AgentToolPermission::ProviderDiagnostics,
                    "agent-b",
                    Some("ollama"),
                    now
                )
                .unwrap_err()
                .reason,
            AgentToolDenialReason::AgentOutOfScope
        );
        // Revoking agent A's grant leaves agent B's independent grant untouched.
        assert!(permissions.revoke("g-a"));
        assert_eq!(
            permissions
                .revalidate_for(
                    &authorization,
                    AgentToolPermission::ProviderDiagnostics,
                    "agent-a",
                    Some("ollama"),
                    now
                )
                .unwrap_err()
                .reason,
            AgentToolDenialReason::GrantRevoked
        );
        assert!(permissions.is_granted_for(
            "agent-b",
            AgentToolPermission::ProviderDiagnostics,
            Some("ollama"),
            now
        ));
        // Expiry is reported for the requesting agent and fails closed.
        let expiring = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new("g-exp", "expiring", &[AgentToolPermission::ProviderInspect])
                .connection("ollama")
                .agent("agent-a")
                .until(2_000),
        ]);
        assert_eq!(
            expiring
                .authorize_for(
                    "agent-a",
                    AgentToolPermission::ProviderInspect,
                    Some("ollama"),
                    2_000
                )
                .unwrap_err()
                .reason,
            AgentToolDenialReason::GrantExpired
        );
    }

    #[test]
    fn settings_with_2c_grants_load_without_silently_narrowing_or_broadening_them() {
        let mut settings = crate::config::Settings::default();
        let mut encoded = serde_json::to_value(&settings).unwrap();
        encoded["agent"]["agent_tool_grants"] = serde_json::json!([
            {
                "id": "legacy-grant",
                "label": "2C owner grant",
                "permissions": ["provider.inventory", "provider.inspect"],
                "connections": ["ollama"],
                "allow_any_connection": false,
                "expires": null,
                "revoked": false
            }
        ]);
        settings = serde_json::from_value(encoded).unwrap();
        assert_eq!(settings.agent.agent_tool_grants.len(), 1);
        let grant = &settings.agent.agent_tool_grants[0];
        assert!(grant.allow_any_agent);
        assert!(grant.agents.is_empty());
        let permissions =
            AgentToolPermissions::from_grants(settings.agent.agent_tool_grants.clone());
        assert!(permissions.is_granted_for(
            "chat",
            AgentToolPermission::ProviderInventory,
            Some("ollama"),
            100
        ));
        assert!(permissions.is_granted_for(
            "any-future-agent",
            AgentToolPermission::ProviderInspect,
            Some("ollama"),
            100
        ));
        // Saving and loading keeps the explicit profile-wide marker instead of losing it.
        let round_trip: crate::config::Settings =
            toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert!(round_trip.agent.agent_tool_grants[0].allow_any_agent);
        assert_eq!(
            round_trip.agent.agent_tool_grants,
            settings.agent.agent_tool_grants
        );
    }

    #[test]
    fn wait_permissions_are_independent_and_task_scope_is_enforced() {
        let permissions = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new(
                "g-register",
                "observe own task",
                &[AgentToolPermission::WaitObserveRegister],
            )
            .agent("agent-a")
            .task("task:one"),
            AgentToolGrant::new(
                "g-inspect",
                "inspect own waits",
                &[AgentToolPermission::WaitOwnInspect],
            )
            .agent("agent-a")
            .any_task(),
            AgentToolGrant::new(
                "g-shared",
                "shared wait",
                &[AgentToolPermission::WaitSharedInspect],
            )
            .agent("agent-b")
            .task("task:shared"),
        ]);
        let now = 100;
        assert!(
            permissions
                .authorize_task_for(
                    "agent-a",
                    AgentToolPermission::WaitObserveRegister,
                    Some("task:one"),
                    now
                )
                .is_ok()
        );
        // Task scope is independent: a grant for task:one never covers task:two.
        let denied = permissions
            .authorize_task_for(
                "agent-a",
                AgentToolPermission::WaitObserveRegister,
                Some("task:two"),
                now,
            )
            .unwrap_err();
        assert_eq!(denied.code(), "task_out_of_scope");
        // Another agent never inherits the grant.
        assert_eq!(
            permissions
                .authorize_task_for(
                    "agent-b",
                    AgentToolPermission::WaitObserveRegister,
                    Some("task:one"),
                    now
                )
                .unwrap_err()
                .code(),
            "agent_out_of_scope"
        );
        // Separate permissions: registering never implies inspecting other waits/events.
        assert_eq!(
            permissions
                .authorize_task_for(
                    "agent-a",
                    AgentToolPermission::ContinuationEventInspect,
                    Some("task:one"),
                    now
                )
                .unwrap_err()
                .code(),
            "permission_required"
        );
        assert_eq!(
            permissions
                .authorize_task_for(
                    "agent-a",
                    AgentToolPermission::WaitSharedInspect,
                    Some("task:one"),
                    now
                )
                .unwrap_err()
                .code(),
            "agent_out_of_scope"
        );
        // Inspecting own waits covers the collection and the named task.
        assert!(
            permissions
                .authorize_task_for(
                    "agent-a",
                    AgentToolPermission::WaitOwnInspect,
                    Some("task:two"),
                    now
                )
                .is_ok()
        );
        // Shared inspection requires an explicit task share; a broad any-task grant is not enough.
        assert!(
            permissions
                .authorize_task_for(
                    "agent-b",
                    AgentToolPermission::WaitSharedInspect,
                    Some("task:shared"),
                    now
                )
                .is_ok()
        );
        let broad = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new(
                "g-broad",
                "broad shared",
                &[AgentToolPermission::WaitSharedInspect],
            )
            .agent("agent-c")
            .any_task(),
        ]);
        assert_eq!(
            broad
                .authorize_task_for(
                    "agent-c",
                    AgentToolPermission::WaitSharedInspect,
                    Some("task:shared"),
                    now
                )
                .unwrap_err()
                .code(),
            "task_out_of_scope"
        );
        // Expiry and revocation are reported without exposing task data.
        let expiring = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new("g-exp", "expiring", &[AgentToolPermission::WaitOwnInspect])
                .agent("agent-a")
                .until(50),
        ]);
        assert_eq!(
            expiring
                .authorize_task_for(
                    "agent-a",
                    AgentToolPermission::WaitOwnInspect,
                    Some("task:one"),
                    now
                )
                .unwrap_err()
                .code(),
            "grant_expired"
        );
        let auth = permissions
            .authorize_task_for(
                "agent-a",
                AgentToolPermission::WaitOwnInspect,
                Some("task:one"),
                now,
            )
            .unwrap();
        assert!(
            permissions
                .revalidate_task_for(
                    &auth,
                    AgentToolPermission::WaitOwnInspect,
                    "agent-a",
                    Some("task:one"),
                    now
                )
                .is_ok()
        );
        assert_eq!(
            permissions
                .revalidate_task_for(
                    &auth,
                    AgentToolPermission::WaitOwnInspect,
                    "agent-a",
                    Some("task:other"),
                    now
                )
                .unwrap_err()
                .code(),
            "task_out_of_scope"
        );
        // New mutating permissions are grantable but not classified as read-only.
        assert!(!AgentToolPermission::WaitObserveRegister.is_read_only());
        assert!(!AgentToolPermission::ContinuationEventAcknowledge.is_read_only());
        assert!(AgentToolPermission::WaitOwnInspect.is_read_only());
        assert_eq!(AgentToolPermission::GRANTABLE.len(), 33);
        assert_eq!(AgentToolPermission::ALL.len(), 34);
        assert!(AgentToolPermission::ExternalOrdersObserve.is_read_only());
        assert!(!AgentToolPermission::ExternalOrdersParticipate.is_read_only());
        assert!(!AgentToolPermission::ExternalOrdersManage.is_read_only());
        assert!(AgentToolPermission::ExternalMemoryRead.is_read_only());
        assert!(!AgentToolPermission::ExternalMemoryWrite.is_read_only());
        assert!(!AgentToolPermission::ExternalMemoryForget.is_read_only());
        assert!(!AgentToolPermission::ExternalMemoryShare.is_read_only());
        assert!(!AgentToolPermission::ExternalTaskSubmit.is_read_only());
        assert!(!AgentToolPermission::ExternalTaskAttach.is_read_only());
        assert!(!AgentToolPermission::ExternalTaskDetach.is_read_only());
        assert!(AgentToolPermission::ExternalTaskInspect.is_read_only());
        assert!(AgentToolPermission::ExternalEvidenceRetrieve.is_read_only());
        assert!(!AgentToolPermission::ExternalConsultationReceive.is_read_only());
        assert!(!AgentToolPermission::ExternalWorkRequestReceive.is_read_only());
        assert!(AgentToolPermission::ExternalResidenceInspect.is_read_only());
        assert!(!AgentToolPermission::ExternalResidenceRoom.is_read_only());
        assert!(AgentToolPermission::ExternalResidenceHousehold.is_read_only());
        assert!(!AgentToolPermission::ExternalResidenceStorage.is_read_only());
    }
}
