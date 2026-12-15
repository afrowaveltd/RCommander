//! Capability policy for everything with side effects (Phase 16.0).
//!
//! The engine is deliberately small and deterministic: a *request* (operation + canonical
//! resource + destination) is checked against a *policy* (profile + grants) and yields one of
//! three answers — allowed, denied with a reason, or "ask the user first".
//!
//! Two rules shape the whole module:
//!
//! * **Deny wins.** A grant never overrides an explicit deny, and an expired or revoked grant
//!   fails closed.
//! * **Canonical resources only.** A grant names real paths; checking resolves symlinks and
//!   refuses `..` escapes, so a grant for `/home/me/project` cannot be reached through
//!   `/tmp/link-to-project/../..`.
//!
//! The policy is a permission scope, not an operating-system boundary: it decides what the
//! *application* lets the agent do. Real isolation is Phase 20's business.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// How much the agent may do at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// Only the directories granted to the task, and only reading unless told otherwise.
    #[default]
    Sandbox,
    /// What the logged-in user may do — still through the tool layer, still audited.
    User,
    /// Everything, with every privileged operation behind an approval.
    Privileged,
}

impl Profile {
    pub fn key(self) -> &'static str {
        match self {
            Profile::Sandbox => "agent.profile.sandbox",
            Profile::User => "agent.profile.user",
            Profile::Privileged => "agent.profile.privileged",
        }
    }

    /// Parse the settings value; anything unknown falls back to the safest profile.
    pub fn parse(text: &str) -> Profile {
        match text.trim().to_ascii_lowercase().as_str() {
            "user" => Profile::User,
            "privileged" => Profile::Privileged,
            _ => Profile::Sandbox,
        }
    }
}

/// What a request wants to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Read,
    Write,
    Create,
    Delete,
    Rename,
    /// Run a program or script.
    Execute,
    /// Send data somewhere else (upload, push, HTTP POST).
    Publish,
    /// Reach the network at all (model providers, package downloads).
    Network,
    /// Do something only an administrator may do.
    Privileged,
}

impl Operation {
    pub fn key(self) -> &'static str {
        match self {
            Operation::Read => "agent.op.read",
            Operation::Write => "agent.op.write",
            Operation::Create => "agent.op.create",
            Operation::Delete => "agent.op.delete",
            Operation::Rename => "agent.op.rename",
            Operation::Execute => "agent.op.execute",
            Operation::Publish => "agent.op.publish",
            Operation::Network => "agent.op.network",
            Operation::Privileged => "agent.op.privileged",
        }
    }

    /// Operations that change something (the ones worth an approval).
    pub fn is_mutating(self) -> bool {
        matches!(
            self,
            Operation::Write
                | Operation::Create
                | Operation::Delete
                | Operation::Rename
                | Operation::Execute
                | Operation::Publish
                | Operation::Privileged
        )
    }
}

/// Where the data goes. A write inside the sandbox and an upload to a server are very
/// different risks, so the destination is part of the decision, not an afterthought.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Destination {
    /// A path on this machine.
    Local(PathBuf),
    /// A remote host and path.
    Remote { host: String, path: String },
}

impl Destination {
    pub fn describe(&self) -> String {
        match self {
            Destination::Local(path) => path.display().to_string(),
            Destination::Remote { host, path } => format!("{host}:{path}"),
        }
    }
}

/// One time-limited permission.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    /// Stable id, so a grant can be revoked by name and followed in the audit log.
    pub id: String,
    /// Human readable purpose (`"translate locales"`).
    pub label: String,
    pub operations: BTreeSet<Operation>,
    /// Roots the grant covers. An empty list with `allow_any_root` means "everywhere", which
    /// only `User` and `Privileged` profiles may hold.
    pub roots: Vec<PathBuf>,
    /// Cover every path (used by the `User` profile's implicit read grant).
    pub allow_any_root: bool,
    /// Unix timestamp after which the grant is dead.
    pub expires: Option<i64>,
    /// Set when the user revoked it; kept so the audit log can explain the refusal.
    pub revoked: bool,
}

impl Grant {
    pub fn new(id: impl Into<String>, label: impl Into<String>, operations: &[Operation]) -> Self {
        Grant {
            id: id.into(),
            label: label.into(),
            operations: operations.iter().copied().collect(),
            roots: Vec::new(),
            allow_any_root: false,
            expires: None,
            revoked: false,
        }
    }

    pub fn root(mut self, root: impl Into<PathBuf>) -> Self {
        self.roots.push(root.into());
        self
    }

    pub fn any_root(mut self) -> Self {
        self.allow_any_root = true;
        self
    }

    pub fn until(mut self, timestamp: i64) -> Self {
        self.expires = Some(timestamp);
        self
    }

    /// True when the grant is usable at `now`.
    pub fn is_active(&self, now: i64) -> bool {
        !self.revoked && self.expires.map(|expires| now < expires).unwrap_or(true)
    }
}

/// A capability check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub operation: Operation,
    /// Resource the operation acts on (for file operations).
    pub resource: Option<PathBuf>,
    /// Where the result goes, when that differs from the resource.
    pub destination: Option<Destination>,
    /// Who asked (an agent name, a tool name, `"ui"` for a human action).
    pub origin: String,
}

impl Request {
    pub fn read(resource: impl Into<PathBuf>, origin: impl Into<String>) -> Request {
        Request {
            operation: Operation::Read,
            resource: Some(resource.into()),
            destination: None,
            origin: origin.into(),
        }
    }

    pub fn write(
        resource: impl Into<PathBuf>,
        destination: impl Into<PathBuf>,
        origin: impl Into<String>,
    ) -> Request {
        Request {
            operation: Operation::Write,
            resource: Some(resource.into()),
            destination: Some(Destination::Local(destination.into())),
            origin: origin.into(),
        }
    }

    /// Deleting a path.
    pub fn delete(resource: impl Into<PathBuf>, origin: impl Into<String>) -> Request {
        Request {
            operation: Operation::Delete,
            resource: Some(resource.into()),
            destination: None,
            origin: origin.into(),
        }
    }

    /// Publishing to somewhere outside this machine (a push, an upload); the resource is a label.
    pub fn publish(label: impl Into<String>, origin: impl Into<String>) -> Request {
        Request {
            operation: Operation::Publish,
            resource: Some(PathBuf::from(label.into())),
            destination: None,
            origin: origin.into(),
        }
    }

    pub fn execute(command: impl Into<String>, origin: impl Into<String>) -> Request {
        Request {
            operation: Operation::Execute,
            resource: Some(PathBuf::from(command.into())),
            destination: None,
            origin: origin.into(),
        }
    }

    pub fn privileged(action: impl Into<String>, origin: impl Into<String>) -> Request {
        Request {
            operation: Operation::Privileged,
            resource: Some(PathBuf::from(action.into())),
            destination: None,
            origin: origin.into(),
        }
    }
}

/// Why a request was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Denial {
    /// Machine-readable reason, for tests and the audit log.
    pub reason: DenialReason,
    /// What to show the user.
    pub message: String,
}

/// The kinds of refusal the engine distinguishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DenialReason {
    /// No grant covers this operation on this resource.
    NoGrant,
    /// An explicit deny list won.
    Denied,
    /// The grant exists but has expired or was revoked.
    Expired,
    /// The path left the granted roots (symlink or `..`).
    OutsideRoot,
    /// The profile is too low for the operation.
    ProfileTooLow,
    /// The path could not be resolved at all.
    Unresolvable,
    /// The approved MCP tool definition or its configured server changed.
    StaleToolDefinition,
    /// The nested app tool a reviewed gateway call named changed, or stopped being published.
    ///
    /// Distinct from [`DenialReason::StaleToolDefinition`] because the two ask for different work:
    /// the gateway itself has not changed, so the description a person reviewed has to be read
    /// again while the gateway's own approval stands.
    StaleNestedDefinition,
}

impl DenialReason {
    pub fn key(self) -> &'static str {
        match self {
            DenialReason::NoGrant => "agent.deny.no_grant",
            DenialReason::Denied => "agent.deny.denied",
            DenialReason::Expired => "agent.deny.expired",
            DenialReason::OutsideRoot => "agent.deny.outside_root",
            DenialReason::ProfileTooLow => "agent.deny.profile",
            DenialReason::Unresolvable => "agent.deny.unresolvable",
            DenialReason::StaleToolDefinition | DenialReason::StaleNestedDefinition => {
                "agent.deny.denied"
            }
        }
    }
}

/// The answer to a [`Request`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow {
        /// Which grant allowed it, for the audit log.
        grant: String,
    },
    NeedsApproval {
        /// What the user would be approving.
        reason: String,
    },
    Deny(Denial),
}

impl Decision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Decision::Allow { .. })
    }

    pub fn is_denied(&self) -> bool {
        matches!(self, Decision::Deny(_))
    }
}

/// The deny list, resolved once, so a caller that must check many paths under one policy does not
/// canonicalise the same entries for each of them.
///
/// A walk over a project asks the same question about every file it meets. Answering it through
/// [`Policy::check`] would canonicalise every entry of the deny list per file — and would also
/// re-derive the grants, which cannot differ between two files inside one granted root. The deny
/// list *can* differ per file, and it is the part that must win over a grant, so it is the part a
/// walk carries with it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DenySet {
    entries: Vec<PathBuf>,
}

impl DenySet {
    /// The deny list of `policy`, each entry resolved the way [`Policy::check`] resolves it.
    pub fn of(policy: &Policy) -> DenySet {
        DenySet {
            entries: policy
                .deny_paths
                .iter()
                .map(|denied| canonical_for_check(denied).unwrap_or_else(|| denied.clone()))
                .collect(),
        }
    }

    /// A set over these paths, resolved the same way. For a caller whose denials do not come from a
    /// [`Policy`] — a fixture, or a project that protects one of its own folders.
    pub fn resolved(paths: impl IntoIterator<Item = impl Into<PathBuf>>) -> DenySet {
        DenySet {
            entries: paths
                .into_iter()
                .map(|path| {
                    let path = path.into();
                    canonical_for_check(&path).unwrap_or(path)
                })
                .collect(),
        }
    }

    /// True when this canonical path is one of the denied paths or lies under one.
    pub fn denies(&self, canonical: &Path) -> bool {
        self.entries
            .iter()
            .any(|denied| canonical.starts_with(denied))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The resolved entries, for a report or a test.
    pub fn entries(&self) -> &[PathBuf] {
        &self.entries
    }
}

/// The whole policy: a profile, the grants, and the explicit deny list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub profile: Profile,
    pub grants: Vec<Grant>,
    /// Paths that are never touched, whatever a grant says (`~/.ssh`, `.git` internals, …).
    pub deny_paths: Vec<PathBuf>,
    /// Operations that always need an approval, even when a grant covers them.
    pub require_approval: BTreeSet<Operation>,
    /// Operations the human **permanently** pre-approved, with the note they gave.
    ///
    /// This is the "allow always" answer of the approval dialog: it is deliberately the only
    /// place where an approval-worthy operation can run without a question, it survives a
    /// restart, and it is visible and revocable in the security page. The deny list still wins
    /// over it and the profile still caps it — a `sandbox` policy cannot pre-approve an elevated
    /// command it would never offer.
    pub preapproved: BTreeMap<Operation, String>,
    /// Operations the user approved for the rest of **this run** ("allow for this session").
    ///
    /// In memory only: a restart asks again, which is what "this session" means. Revoking the
    /// session grants clears it, so the stop button also stops these.
    #[serde(default, skip_serializing)]
    pub approved_this_session: BTreeSet<Operation>,
    /// Exact scopes the owner approved for this task, each under the gateway that answered.
    ///
    /// An operation approval says "may write" or "may execute"; this says something narrower and
    /// more useful about a gateway: *this reviewed definition*, or *this app's lookups*, and no
    /// other. The scope a Craft nested call produces carries the fingerprint of the definition a
    /// person read, so an app that changes its tool produces a different scope and is asked about
    /// again — revocation by construction rather than by a second mechanism.
    ///
    /// The gateway is part of the key because two configured gateways are two peers: the answer a
    /// person gave about one installation says nothing about another that happens to publish the
    /// same app, tool and definition.
    ///
    /// `serde(skip)` like the definitions: a session approval is memory, and no settings round-trip
    /// may read or write one.
    #[serde(skip)]
    pub approved_scopes: BTreeSet<ScopeKey>,
    /// The reviewed definitions some of those scopes cover, under the same key.
    ///
    /// A scope is a string, and a string cannot be dispatched: a nested call is bound to the
    /// definition a person read, which this application holds rather than the model. Keeping it
    /// beside the scope is what lets a *later* answer in the same task run the reviewed tool
    /// without describing it again — the definition is only ever reused, never trusted, because the
    /// transport re-describes the tool on the connection that would run it and refuses a changed
    /// one. Like the scopes, it is session-only, it travels with a copy of the policy into a round,
    /// and it is revoked with its scope.
    ///
    /// `serde(skip)` rather than `skip_serializing` because the definitions are held data, not
    /// configuration: neither direction of a settings round-trip may carry them.
    #[serde(skip)]
    pub reviewed_targets: BTreeMap<ScopeKey, crate::mcptools::craft::ReviewedTarget>,
}

/// One exact target approved for this run, and the gateway the approval was given through.
///
/// It is the key of an approval rather than a formatted string because both halves are load-bearing:
/// the scope names *what* may run, and the server names *where*. Approving one peer's installation
/// must not answer a question about another's, even when the definition's fingerprint matches.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ScopeKey {
    /// The configured gateway that answered, exactly as the round names it.
    pub server: String,
    /// The target exactly as the tool itself named it (`app`, `app/tool`, `app/tool@fingerprint`).
    pub scope: String,
}

impl ScopeKey {
    pub fn new(server: impl Into<String>, scope: impl Into<String>) -> ScopeKey {
        ScopeKey {
            server: server.into(),
            scope: scope.into(),
        }
    }
}

impl std::fmt::Display for ScopeKey {
    /// `server · scope`, for the one place that shows both: the list of what is approved.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} · {}", self.server, self.scope)
    }
}

impl Policy {
    /// The safest policy: sandbox profile, no grants, nothing runs.
    pub fn restrictive() -> Policy {
        Policy {
            profile: Profile::Sandbox,
            grants: Vec::new(),
            deny_paths: Vec::new(),
            require_approval: [
                Operation::Execute,
                Operation::Publish,
                Operation::Privileged,
            ]
            .into_iter()
            .collect(),
            preapproved: BTreeMap::new(),
            approved_this_session: BTreeSet::new(),
            approved_scopes: BTreeSet::new(),
            reviewed_targets: BTreeMap::new(),
        }
    }

    /// Allow an operation for the rest of this run.
    pub fn approve_for_session(&mut self, operation: Operation) {
        self.approved_this_session.insert(operation);
    }

    /// Allow one exact scope — a reviewed definition, or one app's lookups — through one exact
    /// gateway, for the rest of this run. It is remembered by the name the tool itself produced,
    /// never by a model's spelling of it, so approving one definition cannot approve a neighbour.
    pub fn approve_scope_for_session(
        &mut self,
        server: impl Into<String>,
        scope: impl Into<String>,
    ) -> bool {
        self.approved_scopes.insert(ScopeKey::new(server, scope))
    }

    /// Approve one exact scope **and** keep the definition it names for the rest of this run.
    ///
    /// This is the "allow this target for the session" answer about a nested gateway call. The
    /// definition and the approval are stored together because neither is useful alone: the scope
    /// answers "may this run without asking", the definition answers "what exactly is it". The
    /// gateway and the scope are both taken from the reviewed target, so a caller cannot approve one
    /// target while holding another's definition.
    ///
    /// One definition per app tool per gateway is held — a newer approval of the same app tool
    /// supersedes an older one, so a stale definition cannot stay reachable beside the one the app
    /// now publishes. Bounded by confirmed answers a person gave, not by anything a model can
    /// generate.
    pub fn approve_target_for_session(
        &mut self,
        reviewed: crate::mcptools::craft::ReviewedTarget,
    ) -> bool {
        let key = ScopeKey::new(reviewed.server.clone(), reviewed.target.scope());
        // One app tool of one gateway has one definition in force. A *different* gateway is a
        // different peer and keeps its own.
        self.reviewed_targets.retain(|held_key, held| {
            held_key == &key
                || held_key.server != key.server
                || held.target.app != reviewed.target.app
                || held.target.tool != reviewed.target.tool
        });
        self.reviewed_targets.insert(key.clone(), reviewed);
        self.approved_scopes.insert(key)
    }

    /// True when this exact scope was approved for this run **through this gateway**.
    pub fn is_scope_approved(&self, server: &str, scope: &str) -> bool {
        self.approved_scopes.contains(&ScopeKey::new(server, scope))
    }

    /// The targets approved for this run, in a stable order, for the page that lets the owner take
    /// one back without dropping the others.
    pub fn scope_approvals(&self) -> impl Iterator<Item = &ScopeKey> {
        self.approved_scopes.iter()
    }

    /// The definitions approved for this run, by the key that approved them, in a stable order.
    ///
    /// This is what an answer seeds its own reviews from, so a task that approved one reviewed
    /// definition does not have to describe it again for every message.
    pub fn reviewed_targets(
        &self,
    ) -> impl Iterator<Item = (&ScopeKey, &crate::mcptools::craft::ReviewedTarget)> {
        self.reviewed_targets.iter()
    }

    /// The definition approved for this run under this key, if one is held.
    pub fn reviewed_target(
        &self,
        server: &str,
        scope: &str,
    ) -> Option<&crate::mcptools::craft::ReviewedTarget> {
        self.reviewed_targets.get(&ScopeKey::new(server, scope))
    }

    /// Take back one approved target; false when it was not approved through this gateway.
    ///
    /// The definition goes with the approval: a target nobody approved must not stay bindable.
    pub fn revoke_scope(&mut self, server: &str, scope: &str) -> bool {
        let key = ScopeKey::new(server, scope);
        self.reviewed_targets.remove(&key);
        self.approved_scopes.remove(&key)
    }

    /// Forget every session approval (the "stop everything" button).
    pub fn clear_session_approvals(&mut self) -> usize {
        let count = self.approved_this_session.len() + self.approved_scopes.len();
        self.approved_this_session.clear();
        self.approved_scopes.clear();
        self.reviewed_targets.clear();
        count
    }

    /// True when an operation was approved for this run by the user.
    pub fn is_approved_this_session(&self, operation: Operation) -> bool {
        self.approved_this_session.contains(&operation)
    }

    /// Mark an operation as permanently pre-approved by the human.
    ///
    /// Returns false when the profile could never offer that operation anyway, which keeps a
    /// stored pre-approval from quietly widening the profile's ceiling.
    pub fn preapprove(&mut self, operation: Operation, note: impl Into<String>) -> bool {
        if operation == Operation::Privileged && self.profile != Profile::Privileged {
            return false;
        }
        self.preapproved.insert(operation, note.into());
        true
    }

    /// Drop a stored pre-approval.
    pub fn unforgive(&mut self, operation: Operation) -> bool {
        self.preapproved.remove(&operation).is_some()
    }

    /// True when the human pre-approved this operation permanently.
    pub fn is_preapproved(&self, operation: Operation) -> bool {
        self.preapproved.contains_key(&operation)
    }

    /// A policy for the `user` profile with the usual deny list.
    pub fn for_user_profile(home: Option<&Path>) -> Policy {
        let mut policy = Policy {
            profile: Profile::User,
            grants: vec![
                Grant::new(
                    "user-read",
                    "read anything the user can read",
                    &[Operation::Read, Operation::Network],
                )
                .any_root(),
            ],
            ..Policy::restrictive()
        };
        if let Some(home) = home {
            policy.deny_paths.push(home.join(".ssh"));
            policy.deny_paths.push(home.join(".gnupg"));
        }
        policy
    }

    /// Add or replace a grant by id.
    pub fn grant(&mut self, grant: Grant) -> &mut Self {
        self.grants.retain(|existing| existing.id != grant.id);
        self.grants.push(grant);
        self
    }

    /// Revoke a grant; it stays in the list so the audit log can name it.
    pub fn revoke(&mut self, id: &str) -> bool {
        match self.grants.iter_mut().find(|grant| grant.id == id) {
            Some(grant) => {
                grant.revoked = true;
                true
            }
            None => false,
        }
    }

    /// Check a request at `now` (unix seconds).
    pub fn check(&self, request: &Request, now: i64) -> Decision {
        // 0. A privileged operation always needs its own approval, whatever the profile —
        //    the point of the profile is to *offer* it, never to run it silently.
        if request.operation == Operation::Privileged && self.profile != Profile::Privileged {
            return Decision::Deny(Denial {
                reason: DenialReason::ProfileTooLow,
                message: format!(
                    "“{}” needs elevated privileges, which the {} profile does not offer",
                    request.origin,
                    match self.profile {
                        Profile::Sandbox => "sandbox",
                        Profile::User => "user",
                        Profile::Privileged => "privileged",
                    }
                ),
            });
        }

        // 1. Canonicalise the resource when it *is* a path. For `Execute`, `Privileged`,
        //    `Publish` and `Network` the resource may be a command or a label, so only its
        //    text is kept.
        let resource = match &request.resource {
            Some(path) if resource_is_path(request.operation) => match canonical_for_check(path) {
                Some(path) => Some(path),
                None => {
                    return Decision::Deny(Denial {
                        reason: DenialReason::Unresolvable,
                        message: format!("cannot resolve {}", path.display()),
                    });
                }
            },
            other => other.clone(),
        };

        // 1b. A local destination is a second resource: writing *into* the sandbox from
        //     outside it (or out of it) is exactly the case a grant must not silently allow.
        let destination_path = match &request.destination {
            Some(Destination::Local(path)) => match canonical_for_check(path) {
                Some(path) => Some(path),
                None => {
                    return Decision::Deny(Denial {
                        reason: DenialReason::Unresolvable,
                        message: format!("cannot resolve the destination {}", path.display()),
                    });
                }
            },
            _ => None,
        };

        // 2. Both endpoints are protected, including a not-yet-created local
        // destination. A pre-approval must never bypass an explicit deny.
        let denials = DenySet::of(self);
        for path in [resource.as_deref(), destination_path.as_deref()]
            .into_iter()
            .flatten()
        {
            if denials.denies(path) {
                return Decision::Deny(Denial {
                    reason: DenialReason::Denied,
                    message: format!("{} is on the deny list", path.display()),
                });
            }
        }

        // 2b. A permanent pre-approval runs the operation without a question. It comes after the
        //     deny list (which always wins) and before the grants (a pre-approval is explicit
        //     where a grant is an assumption).
        if let Some(note) = self.preapproved.get(&request.operation) {
            return Decision::Allow {
                grant: format!("preapproved: {note}"),
            };
        }
        // "Allow for this session" is the same idea with a shorter lifetime.
        if self.approved_this_session.contains(&request.operation) {
            return Decision::Allow {
                grant: "approved for this session".to_string(),
            };
        }

        // 3. Collect the grants that could cover the operation.
        let mut covering: Vec<&Grant> = Vec::new();
        let mut expired: Option<&Grant> = None;
        for grant in &self.grants {
            if !grant.operations.contains(&request.operation) {
                continue;
            }
            if !grant.is_active(now) {
                if grant.roots.is_empty() || resource_covers(grant, resource.as_deref()) {
                    expired = Some(grant);
                }
                continue;
            }
            if resource_covers(grant, resource.as_deref())
                && (destination_path.is_none()
                    || resource_covers(grant, destination_path.as_deref()))
            {
                covering.push(grant);
            }
        }

        if covering.is_empty() {
            if let Some(grant) = expired {
                return Decision::Deny(Denial {
                    reason: DenialReason::Expired,
                    message: format!("the grant “{}” has expired or was revoked", grant.label),
                });
            }
            // An operation without a path (`publish`, `execute`, `network`) cannot be covered by
            // a path grant, so "no grant" here does not mean "refused" — it means nobody has
            // pre-allowed it, which is exactly what the human should decide. Falling through to
            // the approval gate is what makes the dialog reachable for a push at all.
            if !resource_is_path(request.operation) {
                return Decision::NeedsApproval {
                    reason: format!(
                        "{} wants to {} {}",
                        request.origin,
                        request.operation.key(),
                        resource
                            .as_ref()
                            .map(|path| path.display().to_string())
                            .unwrap_or_else(|| "something".to_string())
                    ),
                };
            }
            // A path operation without a grant is refused — never silently widened.
            return Decision::Deny(Denial {
                reason: DenialReason::NoGrant,
                message: format!(
                    "no grant covers {} on {}",
                    request.operation.key(),
                    resource
                        .as_ref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "this resource".to_string())
                ),
            });
        }

        // 4. Anything the policy marks as approval-worthy goes to the user first.
        if self.require_approval.contains(&request.operation)
            || (request.operation == Operation::Privileged)
        {
            return Decision::NeedsApproval {
                reason: format!(
                    "{} wants to {} {}",
                    request.origin,
                    request.operation.key(),
                    resource
                        .as_ref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "something".to_string())
                ),
            };
        }

        Decision::Allow {
            grant: covering[0].id.clone(),
        }
    }
}

impl Policy {
    /// Build the policy from the `[agent]` settings section.
    ///
    /// `fallback_roots` is used when no sandbox root is configured (the other panel's
    /// directory), so a fresh installation starts working without a detour through the
    /// options dialog.
    pub fn from_settings(agent: &crate::config::Agent, fallback_roots: &[PathBuf]) -> Policy {
        let profile = Profile::parse(&agent.profile);
        let mut policy = Policy {
            profile,
            grants: Vec::new(),
            deny_paths: agent.deny_paths.iter().map(PathBuf::from).collect(),
            require_approval: agent
                .require_approval
                .iter()
                .filter_map(|name| parse_operation(name))
                .collect(),
            preapproved: BTreeMap::new(),
            approved_this_session: BTreeSet::new(),
            approved_scopes: BTreeSet::new(),
            reviewed_targets: BTreeMap::new(),
        };
        for entry in &agent.preapproved {
            if let Some(operation) = parse_operation(&entry.operation) {
                policy.preapprove(operation, entry.label.clone());
            }
        }
        if policy.require_approval.is_empty() {
            // An empty list must not become "no approvals at all"; the safe default stays.
            policy.require_approval = [
                Operation::Execute,
                Operation::Publish,
                Operation::Privileged,
            ]
            .into_iter()
            .collect();
        }
        let mut roots: Vec<PathBuf> = agent.sandbox_roots.iter().map(PathBuf::from).collect();
        if roots.is_empty() {
            roots = fallback_roots.to_vec();
        }
        match profile {
            Profile::Sandbox => {
                if !roots.is_empty() {
                    policy.grant(
                        Grant::new(
                            "sandbox",
                            "the workspace the user shared",
                            &[
                                Operation::Read,
                                Operation::Write,
                                Operation::Create,
                                Operation::Delete,
                                Operation::Rename,
                            ],
                        )
                        .root(roots[0].clone()),
                    );
                }
            }
            Profile::User | Profile::Privileged => {
                policy.grant(
                    Grant::new(
                        "user-read",
                        "read anything the user can read",
                        &[Operation::Read, Operation::Network],
                    )
                    .any_root(),
                );
                for root in &roots {
                    policy.grant(
                        Grant::new(
                            format!("workspace-{}", root.display()),
                            "the workspace the user shared",
                            &[
                                Operation::Write,
                                Operation::Create,
                                Operation::Delete,
                                Operation::Rename,
                            ],
                        )
                        .root(root.clone()),
                    );
                }
                if profile == Profile::Privileged {
                    // The privileged profile *offers* elevation and publication; both stay in
                    // the approval list, so the grant only decides that the user is asked
                    // rather than refused outright.
                    policy.grant(
                        Grant::new(
                            "elevated",
                            "administration",
                            &[
                                Operation::Privileged,
                                Operation::Execute,
                                Operation::Publish,
                            ],
                        )
                        .any_root(),
                    );
                }
            }
        }
        policy
    }
}

/// Parse an operation name from the settings file.
pub fn parse_operation(name: &str) -> Option<Operation> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "read" => Operation::Read,
        "write" => Operation::Write,
        "create" => Operation::Create,
        "delete" => Operation::Delete,
        "rename" => Operation::Rename,
        "execute" | "exec" => Operation::Execute,
        "publish" => Operation::Publish,
        "network" => Operation::Network,
        "privileged" | "sudo" => Operation::Privileged,
        _ => return None,
    })
}

/// True when the operation's resource is a filesystem path.
fn resource_is_path(operation: Operation) -> bool {
    matches!(
        operation,
        Operation::Read
            | Operation::Write
            | Operation::Create
            | Operation::Delete
            | Operation::Rename
    )
}

/// True when `grant` covers `resource`.
fn resource_covers(grant: &Grant, resource: Option<&Path>) -> bool {
    match resource {
        None => true,
        Some(resource) => {
            if grant.allow_any_root {
                return true;
            }
            grant.roots.iter().any(|root| {
                let root = canonical_for_check(root).unwrap_or_else(|| root.clone());
                resource == root.as_path() || resource.starts_with(&root)
            })
        }
    }
}

/// Resolve a path the way the filesystem would, tolerating a missing last component.
///
/// `..` is resolved by `canonicalize` itself; when the path does not exist yet, the closest
/// existing ancestor is canonicalised and the rest appended, which is what a write is about
/// to create.
pub fn canonical_for_check(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    if let Ok(resolved) = std::fs::canonicalize(path) {
        return Some(resolved);
    }
    let mut ancestor = path.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match ancestor.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => {
                if let Some(name) = ancestor.file_name() {
                    rest.push(name.to_os_string());
                }
                ancestor = parent.to_path_buf();
                if let Ok(resolved) = std::fs::canonicalize(&ancestor) {
                    let mut out = resolved;
                    for part in rest.iter().rev() {
                        out.push(part);
                    }
                    return Some(out);
                }
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        (dir, root)
    }

    fn sandbox(root: &Path) -> Policy {
        let mut policy = Policy::restrictive();
        policy.grant(
            Grant::new(
                "task",
                "the task's folder",
                &[Operation::Read, Operation::Write],
            )
            .root(root)
            .until(now() + 3600),
        );
        policy
    }

    fn now() -> i64 {
        chrono::Local::now().timestamp()
    }

    #[test]
    fn a_grant_covers_its_root_and_nothing_else() {
        let (_dir, root) = temp();
        let policy = sandbox(&root);
        let inside = root.join("notes.md");
        assert!(
            policy
                .check(&Request::read(&inside, "agent"), now())
                .is_allowed()
        );
        let outside = std::env::temp_dir().join("elsewhere.txt");
        let decision = policy.check(&Request::read(&outside, "agent"), now());
        assert!(decision.is_denied(), "{decision:?}");
        match decision {
            Decision::Deny(denial) => assert!(
                matches!(
                    denial.reason,
                    DenialReason::NoGrant | DenialReason::OutsideRoot
                ),
                "{denial:?}"
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_symlink_cannot_leave_the_granted_root() {
        let (_dir, root) = temp();
        let outside = std::env::temp_dir().join(format!("rc-policy-secret-{}", std::process::id()));
        std::fs::write(&outside, "secret").unwrap();
        let link = root.join("shortcut");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&outside, &link).is_ok();
        #[cfg(not(unix))]
        let made = false;
        if made {
            let policy = sandbox(&root);
            let decision = policy.check(&Request::read(&link, "agent"), now());
            assert!(
                decision.is_denied(),
                "a symlink out of the sandbox must be refused: {decision:?}"
            );
        }
        let _ = std::fs::remove_file(&outside);
    }

    #[test]
    fn dotdot_cannot_escape_either() {
        let (_dir, root) = temp();
        let policy = sandbox(&root);
        let sneaky = root.join("..").join("..").join("etc").join("passwd");
        assert!(
            policy
                .check(&Request::read(&sneaky, "agent"), now())
                .is_denied(),
            "…/../.. must not reach outside the root"
        );
    }

    #[test]
    fn a_scope_approved_for_the_task_is_remembered_by_its_exact_name() {
        // An operation approval says "may run"; a scope approval says "this reviewed definition".
        // Approving one must never approve a neighbour, and the stop button must revoke both.
        let mut policy = Policy::for_user_profile(None);
        let approved = "pdfcraft/recognize@6f1c";
        assert!(policy.approve_scope_for_session("craft", approved));
        assert!(policy.is_scope_approved("craft", approved));
        assert!(
            !policy.is_scope_approved("craft", "pdfcraft/recognize@9ab2"),
            "a changed definition"
        );
        assert!(
            !policy.is_scope_approved("craft", "pdfcraft"),
            "the app is not the definition"
        );
        assert!(
            !policy.is_scope_approved("craft", "figcraft/rename@6f1c"),
            "another app"
        );
        assert!(
            !policy.is_scope_approved("craft", "pdfcraft/export@6f1c"),
            "another tool"
        );
        assert!(
            !policy.is_scope_approved("craft-scratch", approved),
            "another gateway is another peer, even for the same target"
        );
        assert!(
            !policy.is_approved_this_session(Operation::Write),
            "a scope is not an operation approval"
        );

        // One target can be taken back on its own; the rest stay approved.
        let other = "figcraft/rename@7c2d";
        policy.approve_scope_for_session("craft", other);
        let mut listed: Vec<String> = policy
            .scope_approvals()
            .map(|key| key.to_string())
            .collect();
        listed.sort_unstable();
        let mut expected = vec![format!("craft · {approved}"), format!("craft · {other}")];
        expected.sort_unstable();
        assert_eq!(listed, expected);
        assert!(policy.revoke_scope("craft", approved));
        assert!(
            !policy.revoke_scope("craft", approved),
            "revoking twice is not a second success"
        );
        assert!(!policy.is_scope_approved("craft", approved));
        assert!(
            policy.is_scope_approved("craft", other),
            "a neighbour keeps its approval"
        );
        assert!(
            !policy.revoke_scope("craft-scratch", other),
            "another gateway has nothing to revoke"
        );

        // The stop button clears both kinds, and reports how much it dropped.
        policy.approve_for_session(Operation::Write);
        assert_eq!(
            policy.clear_session_approvals(),
            2,
            "one scope and one operation"
        );
        assert!(!policy.is_scope_approved("craft", other));
        assert!(!policy.is_approved_this_session(Operation::Write));
    }

    #[test]
    fn a_scope_approval_survives_a_copy_but_not_a_rebuild_from_settings() {
        // A round is built from a copy of the policy; the approval has to travel with it, and a
        // fresh policy built from settings must not inherit it (an approval belongs to one run).
        let mut policy = Policy::for_user_profile(None);
        policy.approve_scope_for_session("craft", "pdfcraft/recognize@6f1c");
        let copy = policy.clone();
        assert!(copy.is_scope_approved("craft", "pdfcraft/recognize@6f1c"));
        let rebuilt = Policy::from_settings(&crate::config::Agent::default(), &[]);
        assert!(!rebuilt.is_scope_approved("craft", "pdfcraft/recognize@6f1c"));
    }

    /// One reviewed app-tool definition, as a gateway description produces it.
    fn reviewed_target(
        app: &str,
        tool: &str,
        page_type: &str,
    ) -> crate::mcptools::craft::NestedTarget {
        let published = serde_json::json!({
            "name": tool,
            "description": "does something",
            "inputSchema": {
                "type": "object",
                "properties": {"page": {"type": page_type}},
            },
        });
        crate::mcptools::craft::NestedTarget::review(app, tool, &published)
            .expect("a reviewable definition")
    }

    #[test]
    fn an_approved_definition_is_held_with_its_scope_and_revoked_with_it() {
        // The scope says *which* target may run without a question; the definition says what that
        // target was, and a later answer needs the second one to bind a nested call. They are
        // stored together and taken back together: one decision, one revocation.
        let target = reviewed_target("pdfcraft", "recognize", "integer");
        let scope = target.scope();
        let mut policy = Policy::for_user_profile(None);
        assert!(
            policy.reviewed_targets().next().is_none(),
            "nothing is held before an approval"
        );
        assert!(
            policy.approve_target_for_session(crate::mcptools::craft::ReviewedTarget {
                server: "craft".into(),
                target: target.clone(),
                catalogue: None,
            })
        );
        assert!(
            policy.is_scope_approved("craft", &scope),
            "approving the definition approves the target it names"
        );
        let stored = policy
            .reviewed_target("craft", &scope)
            .expect("the definition is held");
        assert_eq!(stored.target, target);
        assert_eq!(stored.server, "craft");
        assert_eq!(
            policy
                .reviewed_targets()
                .map(|(key, _)| key.to_string())
                .collect::<Vec<_>>(),
            vec![format!("craft · {scope}")]
        );
        // A neighbour is a different decision and holds no definition of its own; so is the same
        // target read through another gateway, which is another peer.
        let changed = reviewed_target("pdfcraft", "recognize", "string");
        assert_ne!(changed.scope(), scope);
        assert!(policy.reviewed_target("craft", &changed.scope()).is_none());
        assert!(policy.reviewed_target("craft-scratch", &scope).is_none());
        assert!(
            !policy.is_scope_approved("craft-scratch", &scope),
            "an approval names the gateway as well as the target"
        );

        // Taking back the target takes the definition with it, which is what makes a revoked
        // approval impossible to reuse.
        assert!(policy.revoke_scope("craft", &scope));
        assert!(!policy.is_scope_approved("craft", &scope));
        assert!(policy.reviewed_target("craft", &scope).is_none());
        assert!(policy.reviewed_targets().next().is_none());
    }

    #[test]
    fn a_held_definition_travels_with_a_copy_but_not_a_rebuild_or_the_stop_button() {
        // A round is built from a copy of the policy, so the definition has to travel with it. It
        // must not survive a rebuild from settings, and the stop button must clear it beside the
        // scope it belongs to.
        let target = reviewed_target("pdfcraft", "recognize", "integer");
        let scope = target.scope();
        let mut policy = Policy::for_user_profile(None);
        assert!(
            policy.approve_target_for_session(crate::mcptools::craft::ReviewedTarget {
                server: "craft".into(),
                target: target.clone(),
                catalogue: None,
            })
        );
        let copy = policy.clone();
        assert_eq!(
            copy.reviewed_target("craft", &scope)
                .map(|held| &held.target),
            Some(&target)
        );
        let rebuilt = Policy::from_settings(&crate::config::Agent::default(), &[]);
        assert!(
            rebuilt.reviewed_targets().next().is_none(),
            "an approval belongs to one run"
        );

        policy.approve_for_session(Operation::Write);
        assert_eq!(
            policy.clear_session_approvals(),
            2,
            "one scope with its definition, and one operation"
        );
        assert!(policy.reviewed_targets().next().is_none());
        assert!(!policy.is_scope_approved("craft", &scope));
    }

    #[test]
    fn a_newer_definition_of_the_same_app_tool_supersedes_the_older_definition() {
        // An app that changed its tool produces a different scope, so a later answer must bind to
        // the definition the person approved last: the older definition is not reachable beside it,
        // and an answer that looked one up by app and tool could never find the stale one first.
        let older = reviewed_target("pdfcraft", "recognize", "integer");
        let newer = reviewed_target("pdfcraft", "recognize", "string");
        assert_ne!(older.scope(), newer.scope());
        let review = |server: &str, target: crate::mcptools::craft::NestedTarget| {
            crate::mcptools::craft::ReviewedTarget {
                server: server.to_string(),
                target,
                catalogue: None,
            }
        };
        let mut policy = Policy::for_user_profile(None);
        policy.approve_target_for_session(review("craft", older.clone()));
        policy.approve_target_for_session(review("craft", newer.clone()));
        let held: Vec<String> = policy
            .reviewed_targets()
            .map(|(key, _)| key.to_string())
            .collect();
        assert_eq!(
            held,
            vec![format!("craft · {}", newer.scope())],
            "one definition per app tool and gateway"
        );
        assert!(policy.reviewed_target("craft", &older.scope()).is_none());
        // The approval of the old target is still the owner's answer about that exact definition,
        // which is what the scope string names; only the definition it can no longer meet is gone.
        assert!(policy.is_scope_approved("craft", &older.scope()));
        assert!(policy.is_scope_approved("craft", &newer.scope()));

        // Another gateway keeps its own definition for the same app tool: two peers, two answers.
        policy.approve_target_for_session(review("craft-scratch", older.clone()));
        assert!(
            policy
                .reviewed_target("craft-scratch", &older.scope())
                .is_some(),
            "one gateway's approval does not replace another's definition"
        );
        assert!(policy.reviewed_target("craft", &older.scope()).is_none());
    }

    #[test]
    fn a_resolved_deny_set_answers_the_same_question_for_a_walk() {
        // The walk asks this once per file, so the entries are resolved once and compared as paths.
        let (_dir, root) = temp();
        std::fs::create_dir_all(root.join("secrets")).unwrap();
        std::fs::write(root.join("secret-notes.txt"), "allowed\n").unwrap();
        // A spelling the filesystem would resolve, given as it is: it must still be understood.
        let spelling = root.join("secrets").join("..").join("secrets");
        let denials = DenySet::resolved([spelling.clone()]);
        assert_eq!(denials.entries(), [root.join("secrets")]);
        assert!(denials.denies(&root.join("secrets").join("key.pem")));
        assert!(denials.denies(&root.join("secrets")));
        assert!(
            !denials.denies(&root.join("secret-notes.txt")),
            "a shared prefix is not a subtree"
        );
        assert!(!denials.denies(&root));
        assert!(DenySet::default().is_empty());
        // The same answer the whole-policy check gives, so the two cannot drift.
        let mut policy = Policy::restrictive();
        policy.deny_paths.push(spelling);
        assert!(DenySet::of(&policy).denies(&root.join("secrets").join("key.pem")));
        assert!(
            policy
                .check(
                    &Request::read(root.join("secrets").join("key.pem"), "agent"),
                    now()
                )
                .is_denied()
        );
    }

    #[test]
    fn deny_wins_over_a_grant_and_expired_grants_fail_closed() {
        let (_dir, root) = temp();
        let mut policy = sandbox(&root);
        let secrets = root.join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();
        policy.deny_paths.push(secrets.clone());
        let decision = policy.check(&Request::read(secrets.join("key.pem"), "agent"), now());
        match decision {
            Decision::Deny(denial) => assert_eq!(denial.reason, DenialReason::Denied),
            other => panic!("{other:?}"),
        }

        // An expired grant refuses even inside its own root.
        let mut expired = Policy::restrictive();
        expired.grant(
            Grant::new("old", "yesterday", &[Operation::Read])
                .root(root.clone())
                .until(now() - 10),
        );
        let decision = expired.check(&Request::read(root.join("a.txt"), "agent"), now());
        match decision {
            Decision::Deny(denial) => assert_eq!(denial.reason, DenialReason::Expired),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_revoked_grant_stops_working_immediately() {
        let (_dir, root) = temp();
        let mut policy = sandbox(&root);
        assert!(
            policy
                .check(&Request::read(root.join("x"), "agent"), now())
                .is_allowed()
        );
        assert!(policy.revoke("task"));
        let decision = policy.check(&Request::read(root.join("x"), "agent"), now());
        assert!(decision.is_denied(), "{decision:?}");
    }

    #[test]
    fn destructive_and_publication_actions_need_an_approval() {
        let (_dir, root) = temp();
        let mut policy = sandbox(&root);
        // Give the agent everything, then check the approval gate still asks.
        policy.grant(
            Grant::new(
                "all",
                "everything",
                &[
                    Operation::Execute,
                    Operation::Publish,
                    Operation::Privileged,
                ],
            )
            .any_root(),
        );
        policy.profile = Profile::Privileged;
        for request in [
            Request::execute("rm -rf build", "agent"),
            Request::privileged("systemctl restart apache2", "agent"),
            Request {
                operation: Operation::Publish,
                resource: Some(root.join("index.html")),
                destination: Some(Destination::Remote {
                    host: "example.com".into(),
                    path: "/var/www/index.html".into(),
                }),
                origin: "agent".into(),
            },
        ] {
            match policy.check(&request, now()) {
                Decision::NeedsApproval { .. } => {}
                other => panic!("{request:?} → {other:?}"),
            }
        }
    }

    #[test]
    fn the_profile_caps_what_an_approval_could_unlock() {
        let (_dir, root) = temp();
        let mut policy = sandbox(&root);
        policy.grant(Grant::new("p", "elevate", &[Operation::Privileged]).any_root());
        let decision = policy.check(&Request::privileged("mount", "agent"), now());
        match decision {
            Decision::Deny(denial) => assert_eq!(denial.reason, DenialReason::ProfileTooLow),
            other => panic!("{other:?}"),
        }
        // Raising the profile turns the same request into an approval, not a silent run.
        policy.profile = Profile::Privileged;
        assert!(matches!(
            policy.check(&Request::privileged("mount", "agent"), now()),
            Decision::NeedsApproval { .. }
        ));
    }

    #[test]
    fn a_path_that_cannot_be_resolved_is_refused() {
        let policy = Policy::restrictive();
        let decision = policy.check(&Request::read("", "agent"), now());
        match decision {
            Decision::Deny(denial) => assert_eq!(denial.reason, DenialReason::Unresolvable),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_user_profile_reads_freely_but_does_not_write_silently() {
        let (_dir, root) = temp();
        let policy = Policy::for_user_profile(Some(&root));
        assert!(
            policy
                .check(
                    &Request::read(std::env::temp_dir().join("x"), "agent"),
                    now()
                )
                .is_allowed()
        );
        assert!(
            policy
                .check(
                    &Request::write(root.join("a"), root.join("b"), "agent"),
                    now()
                )
                .is_denied(),
            "writing needs its own grant"
        );
    }

    #[test]
    fn a_grant_only_covers_the_operations_it_names() {
        let (_dir, root) = temp();
        let mut policy = Policy::restrictive();
        policy.grant(Grant::new("ro", "read only", &[Operation::Read]).root(root.clone()));
        assert!(
            policy
                .check(&Request::read(root.join("a"), "agent"), now())
                .is_allowed()
        );
        assert!(
            policy
                .check(
                    &Request::write(root.join("a"), root.join("a"), "agent"),
                    now()
                )
                .is_denied()
        );
    }

    #[test]
    fn switching_the_panel_does_not_widen_the_scope() {
        // The policy has no idea which pane is focused: the same request is judged the same
        // way whatever the UI is showing.
        let (_dir, root) = temp();
        let policy = sandbox(&root);
        let outside = std::env::temp_dir().join("somewhere-else");
        assert!(
            policy
                .check(&Request::read(&outside, "agent"), now())
                .is_denied()
        );
        assert!(
            policy
                .check(&Request::read(root.join("inside"), "agent"), now())
                .is_allowed()
        );
    }

    #[test]
    fn a_pre_approval_runs_the_operation_without_a_question() {
        let (_dir, root) = temp();
        let mut policy = sandbox(&root);
        // A push has no path grant and always asks, so it is the honest test case.
        let push = Request::publish("git://example/repo.git", "agent");
        assert!(matches!(
            policy.check(&push, now()),
            Decision::NeedsApproval { .. }
        ));
        assert!(policy.preapprove(Operation::Publish, "I said so"));
        assert!(policy.check(&push, now()).is_allowed());
        assert!(policy.is_preapproved(Operation::Publish));
        // And it can be taken back.
        assert!(policy.unforgive(Operation::Publish));
        assert!(!policy.is_preapproved(Operation::Publish));
        assert!(matches!(
            policy.check(&push, now()),
            Decision::NeedsApproval { .. }
        ));
    }

    #[test]
    fn the_deny_list_still_wins_over_a_pre_approval() {
        let (_dir, root) = temp();
        let mut policy = sandbox(&root);
        let secret = root.join("secrets");
        policy.deny_paths.push(secret.clone());
        assert!(policy.preapprove(Operation::Delete, "delete whatever"));
        assert!(
            policy
                .check(&Request::delete(secret.join("key"), "agent"), now())
                .is_denied(),
            "a pre-approval cannot unlock the deny list"
        );
    }

    #[test]
    fn denied_destination_wins_over_grant_and_all_approval_modes() {
        let (_dir, root) = temp();
        let mut policy = sandbox(&root);
        let protected = root.join("vault");
        std::fs::create_dir_all(&protected).unwrap();
        let source = root.join("ordinary.txt");
        std::fs::write(&source, "fixture").unwrap();
        policy.deny_paths.push(protected.clone());

        let blocked = Request::write(&source, protected.join("new.txt"), "agent");
        let allowed = Request::write(&source, root.join("vault-copy.txt"), "agent");
        for mode in 0..3 {
            match mode {
                1 => policy.approve_for_session(Operation::Write),
                2 => {
                    policy.clear_session_approvals();
                    assert!(policy.preapprove(Operation::Write, "fixture"));
                }
                _ => {}
            }
            match policy.check(&blocked, now()) {
                Decision::Deny(denial) => assert_eq!(denial.reason, DenialReason::Denied),
                other => panic!("protected destination allowed: {other:?}"),
            }
            assert!(policy.check(&allowed, now()).is_allowed());
        }
    }

    #[cfg(unix)]
    #[test]
    fn denied_destination_is_checked_after_resolving_symlink() {
        let (_dir, root) = temp();
        let mut policy = sandbox(&root);
        let protected = root.join("vault");
        std::fs::create_dir_all(&protected).unwrap();
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&protected, &alias).unwrap();
        policy.deny_paths.push(protected);
        let blocked = Request::write(root.join("ordinary.txt"), alias.join("new.txt"), "agent");
        match policy.check(&blocked, now()) {
            Decision::Deny(denial) => assert_eq!(denial.reason, DenialReason::Denied),
            other => panic!("protected destination allowed: {other:?}"),
        }
    }

    #[test]
    fn a_pre_approval_cannot_widen_the_profile_ceiling() {
        let (_dir, root) = temp();
        let mut policy = sandbox(&root);
        assert!(
            !policy.preapprove(Operation::Privileged, "root everything"),
            "the sandbox profile never offers elevated work"
        );
        assert!(!policy.is_preapproved(Operation::Privileged));
        // The profile that does offer it can store the decision.
        let mut privileged = Policy::from_settings(
            &crate::config::Agent {
                profile: "privileged".to_string(),
                ..Default::default()
            },
            &[],
        );
        assert!(privileged.preapprove(Operation::Privileged, "root"));
        assert!(privileged.is_preapproved(Operation::Privileged));
    }

    #[test]
    fn pre_approvals_come_from_the_settings_and_survive_a_round_trip() {
        let (_dir, root) = temp();
        let mut agent = crate::config::Agent {
            preapproved: vec![crate::config::Preapproval {
                operation: "publish".to_string(),
                label: "the user allowed pushes".to_string(),
                created: 1_700_000_000,
            }],
            ..Default::default()
        };
        let policy = Policy::from_settings(&agent, std::slice::from_ref(&root));
        assert!(policy.is_preapproved(Operation::Publish));
        assert_eq!(
            policy
                .preapproved
                .get(&Operation::Publish)
                .map(String::as_str),
            Some("the user allowed pushes")
        );
        // The settings keep the entry, so a restart remembers the decision.
        let text = toml::to_string_pretty(&agent).unwrap();
        assert!(text.contains("preapproved"), "{text}");
        let back: crate::config::Agent = toml::from_str(&text).unwrap();
        assert_eq!(back.preapproved, agent.preapproved);
        // An unknown operation name is ignored instead of failing the whole settings file.
        agent.preapproved.push(crate::config::Preapproval {
            operation: "teleport".to_string(),
            label: String::new(),
            created: 0,
        });
        let policy = Policy::from_settings(&agent, &[root]);
        assert_eq!(policy.preapproved.len(), 1, "only known operations count");
    }

    #[test]
    fn the_profiles_and_operations_are_serialisable_and_parse_safely() {
        assert_eq!(Profile::parse("privileged"), Profile::Privileged);
        assert_eq!(Profile::parse("USER"), Profile::User);
        assert_eq!(Profile::parse("nonsense"), Profile::Sandbox);
        let policy = sandbox(Path::new("/tmp"));
        let text = toml::to_string_pretty(&policy).unwrap();
        let back: Policy = toml::from_str(&text).unwrap();
        assert_eq!(back, policy);
        assert!(Operation::Delete.is_mutating());
        assert!(!Operation::Read.is_mutating());
    }
}
