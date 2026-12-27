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
}

impl AgentToolPermission {
    /// Every defined permission, in the stable order used by the UI and tests.
    pub const ALL: [AgentToolPermission; 7] = [
        AgentToolPermission::ProviderInventory,
        AgentToolPermission::ProviderInspect,
        AgentToolPermission::ProviderDiagnostics,
        AgentToolPermission::SetupGuideInspect,
        AgentToolPermission::ResourceInspect,
        AgentToolPermission::ProviderRepairPropose,
        AgentToolPermission::ProviderActiveOperation,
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
        !matches!(self, AgentToolPermission::ProviderActiveOperation)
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
                "The permission “{permission}” does not cover this target. Ask the owner for a \
                 grant that includes it; nothing was inspected, contacted or changed."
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
                grant_id: active.id.clone(),
            });
        }
        let denial = |reason| AgentToolDenial {
            reason,
            permission,
            connection: connection.map(str::to_string),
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
}
