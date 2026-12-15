//! The model-to-tool broker (Phase 16.31–32, first vertical).
//!
//! A model naming a tool is a *request*, not an action. This module is the one place between a
//! proposal and a call, and its whole reason to exist is the sentence the roadmap's stage B gate
//! asks for: **a denial performs no call**.
//!
//! The order is deliberate, and each step can only make the answer stricter:
//!
//! 1. **The owner's standing answer.** A tool the owner refused is refused here; a tool the owner
//!    wants to be asked about cannot run without an answer. Hard policy denials are checked
//!    before asking, so a dialog cannot imply an impossible approval.
//! 2. **The policy.** The tool's danger class becomes the operations it implies (a mutating tool
//!    *executes*; a tool that reaches the network also *reaches the network*), and the ordinary
//!    policy engine decides. An owner who allowed the tool has, in effect, pre-approved exactly
//!    those operations — and the deny list and the privilege profile still win over that, which is
//!    the policy's own documented rule for pre-approvals.
//! 3. **The call.** Only a decision that survived both steps reaches the transport, and only then
//!    does a receipt say the transport was invoked.
//!
//! Everything is audited, including the refusals: the audit line is what lets a person answer
//! "why did the model not do that?" after the fact.

use rc_core::audit::{AuditLog, Verdict};
use rc_core::mcptools::craft::GatewayTool;
use rc_core::mcptools::{Danger, ToolTrust};
use rc_core::policy::{Decision as PolicyDecision, Denial, Operation, Policy, Request};
use serde_json::Value;

/// One tool call a model proposed, with the facts the broker needs to judge it.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCallRequest {
    /// Stable id of this attempt, so the receipt and the audit line refer to the same thing.
    pub request_id: String,
    /// Which MCP server the tool belongs to.
    pub server: String,
    pub tool: String,
    /// Arguments exactly as the model produced them; the broker does not interpret them.
    pub arguments: Value,
    /// What the catalogue says the tool may do. `None` and `Danger::Unknown` are treated the same.
    pub danger: Option<Danger>,
    /// Whether the server connection requires network permission.
    pub reaches_network: bool,
    /// The owner's standing answer for this tool, including the implicit "ask" of an unknown one.
    pub trust: ToolTrust,
    /// The host received the owner's one-time approval for these exact arguments.
    pub approved_once: bool,
    /// Which model proposed the call.
    pub model: String,
    /// Provider connection resolved by the dispatcher, when the call came from routed chat.
    pub connection_id: Option<String>,
    /// The reviewed nested operation a generic gateway call may dispatch.
    ///
    /// A gateway such as the Craft one runs another application's tool by name, so its arguments
    /// alone cannot say what will run. This carries the exact definition a person reviewed, the
    /// commands this call would run, and the app's own command list when this answer read one; a
    /// nested call that does not name a reviewed definition is refused.
    pub nested: Option<rc_core::mcptools::craft::NestedCall>,
}

impl ToolCallRequest {
    /// A call from a model, with no catalogue knowledge: it will ask.
    pub fn new(
        request_id: impl Into<String>,
        server: impl Into<String>,
        tool: impl Into<String>,
        arguments: Value,
    ) -> ToolCallRequest {
        ToolCallRequest {
            request_id: request_id.into(),
            server: server.into(),
            tool: tool.into(),
            arguments,
            danger: None,
            reaches_network: false,
            trust: ToolTrust::Ask,
            approved_once: false,
            model: "model".to_string(),
            connection_id: None,
            nested: None,
        }
    }

    /// How this call appears in the audit log and in a refusal message.
    pub fn label(&self) -> String {
        format!("{}/{}", self.server, self.tool)
    }

    pub fn origin(&self) -> String {
        agent_origin(&self.model, self.connection_id.as_deref())
    }

    /// The exact scope of a gateway operation, when this call can name one.
    ///
    /// A lookup names one app, or one app and tool. A nested call names the reviewed definition it
    /// may run — which its own arguments cannot express, because the gateway dispatches by name and
    /// the definition a person approved is held by this application, not by the model. `Err` means
    /// the call cannot say what it would run, so nothing may be sent.
    pub fn gateway_scope(&self) -> Result<Option<String>, String> {
        let Some(tool) = GatewayTool::from_name(&self.tool) else {
            return Ok(None);
        };
        if tool != GatewayTool::Call {
            return tool
                .lookup_target(&self.arguments)
                .map(Some)
                .map_err(str::to_string);
        }
        let Some(nested) = &self.nested else {
            return Err(
                "Craft nested execution requires the described definition of the app tool it names; call craft_describe_tool for that app and tool first"
                    .to_string(),
            );
        };
        // The review has to name this call's app and tool, its arguments have to be the app's own
        // object, and no timeout may be forwarded.
        nested
            .target
            .app_arguments(&self.arguments)
            .map_err(str::to_string)?;
        // Every operation this call would run is named and checked against the app's own list
        // before anything can be sent. An unchanged definition is not enough: a dispatcher's
        // definition says which commands are *possible*, not which one this call runs.
        nested.check()?;
        Ok(Some(nested.target.scope()))
    }
}

/// Quote each routed identity component so names containing `@` remain distinguishable.
pub fn agent_origin(model: &str, connection_id: Option<&str>) -> String {
    match connection_id {
        Some(connection) => format!(
            "agent:{}@{}",
            serde_json::json!(model),
            serde_json::json!(connection)
        ),
        None => format!("agent:{model}"),
    }
}

/// Where a broker decision is recorded.
///
/// The app's audit log is owned by the thread that owns the model, while a chat worker thread is
/// the one that makes tool decisions — so the decision is written through this trait, which the
/// caller implements as either "write it here" or "forward it to the owner of the log". Opening a
/// second writer on the same file would break the hash chain the log exists for.
pub trait AuditSink {
    fn record(
        &mut self,
        origin: &str,
        operation: &str,
        target: &str,
        destination: &str,
        verdict: Verdict,
        note: &str,
    );
}

impl AuditSink for AuditLog {
    fn record(
        &mut self,
        origin: &str,
        operation: &str,
        target: &str,
        destination: &str,
        verdict: Verdict,
        note: &str,
    ) {
        AuditLog::record(self, origin, operation, target, destination, verdict, note);
    }
}

/// The only thing the broker needs from an MCP client, so the whole authorization path is testable
/// without a server, a socket or a child process.
/// What a call will do, when the transport can say so precisely.
///
/// A tool that acts on one named path knows both the operation and the resource, and saying so lets
/// the policy check *that* path instead of guessing an execution from a danger estimate. A transport
/// that cannot classify a call precisely says nothing, and the broker keeps its conservative
/// mapping — an undeclared call is never treated as narrower than it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredEffect {
    /// The operation the call performs on the resource.
    pub operation: rc_core::policy::Operation,
    /// The path the operation acts on.
    pub resource: std::path::PathBuf,
}

pub trait ToolTransport: Send + Sync {
    /// Run one tool. The broker calls this **only** after it has allowed the call.
    fn call(&self, server: &str, tool: &str, arguments: &Value) -> Result<Value, String>;

    /// The effect this exact call declares, when the transport can resolve one.
    ///
    /// This is a declaration by the host's own adapter, not a claim by a remote server: it is what
    /// lets a task-scoped grant cover a path a tool names, instead of every mutating call looking
    /// like an execution. Returning `None` keeps the danger-based mapping.
    fn declared_effect(
        &self,
        _server: &str,
        _tool: &str,
        _arguments: &Value,
    ) -> Option<DeclaredEffect> {
        None
    }

    /// Verify and prepare a call after policy allows it, without invoking the tool. The
    /// returned operation can own the same connection used for verification.
    fn prepare<'a>(&'a self, request: &'a ToolCallRequest) -> Result<PreparedToolCall<'a>, Denial> {
        Ok(Box::new(|| {
            self.call(&request.server, &request.tool, &request.arguments)
        }))
    }

    /// Prepare a call with the caller's cancellation handle.
    fn prepare_controlled<'a>(
        &'a self,
        request: &'a ToolCallRequest,
        _control: &rc_network::http::StreamControl,
    ) -> Result<PreparedToolCall<'a>, Denial> {
        self.prepare(request)
    }
}

pub type PreparedToolCall<'a> = Box<dyn FnOnce() -> Result<Value, String> + 'a>;

/// What the broker decided and what it did about it.
#[derive(Clone, Debug, PartialEq)]
pub enum ToolOutcome {
    /// Refused. Nothing was sent to any server.
    Denied {
        denial: Denial,
        receipt: ToolReceipt,
    },
    /// Waiting for the owner. Nothing was sent.
    NeedsApproval {
        question: String,
        receipt: ToolReceipt,
    },
    /// The transport returned this result.
    Ran { result: Value, receipt: ToolReceipt },
    /// The transport reported an error. Any external effect is unknown.
    Failed { error: String, receipt: ToolReceipt },
}

impl ToolOutcome {
    /// True when the transport was asked to do something.
    pub fn called(&self) -> bool {
        matches!(self, ToolOutcome::Ran { .. } | ToolOutcome::Failed { .. })
    }

    pub fn receipt(&self) -> &ToolReceipt {
        match self {
            ToolOutcome::Denied { receipt, .. }
            | ToolOutcome::NeedsApproval { receipt, .. }
            | ToolOutcome::Ran { receipt, .. }
            | ToolOutcome::Failed { receipt, .. } => receipt,
        }
    }
}

/// The evidence of one tool-authorization decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolReceipt {
    pub request_id: String,
    pub server: String,
    pub tool: String,
    /// The model that proposed the call.
    pub model: String,
    pub connection_id: Option<String>,
    /// The operations the broker checked, in the order it checked them.
    pub checked: Vec<Operation>,
    /// The grant that allowed the call, when a grant did (an owner's tool permission is not one).
    pub grant: Option<String>,
    /// The verdict written to the audit log.
    pub verdict: Verdict,
    /// True only when the transport was actually asked.
    pub called: bool,
}

/// The operations a danger class implies.
///
/// A read-only tool implies none of the file operations (the paths are inside the server, not on
/// this machine); a mutating one implies running something; a destructive or unknown one implies
/// running something *and* reaching whatever the server reaches. Reaching the network is added
/// whenever the server is not on this machine, whatever the tool claims.
pub fn operations_for(danger: Option<Danger>, reaches_network: bool) -> Vec<Operation> {
    let mut operations = match danger {
        Some(Danger::ReadOnly) => Vec::new(),
        Some(Danger::Mutating) => vec![Operation::Execute],
        // `Unknown` is never read as harmless: it is treated exactly like `Destructive`.
        Some(Danger::Destructive) | Some(Danger::Unknown) | None => vec![Operation::Execute],
    };
    if reaches_network && !operations.contains(&Operation::Network) {
        operations.push(Operation::Network);
    }
    operations
}

/// Whether a profile offers an operation at all.
///
/// The policy engine decides whether an *offered* operation is granted, asked about or refused.
/// The ceiling itself is the profile's: the sandbox profile shares a workspace and nothing else, so
/// execution and network access are not something it can be talked into by a tool permission.
pub fn profile_offers(profile: rc_core::policy::Profile, operation: Operation) -> bool {
    use rc_core::policy::Profile;
    match operation {
        Operation::Privileged => profile == Profile::Privileged,
        Operation::Execute | Operation::Publish | Operation::Network => profile != Profile::Sandbox,
        Operation::Read
        | Operation::Write
        | Operation::Create
        | Operation::Delete
        | Operation::Rename => true,
    }
}

/// The profile's label, for a question the owner has to read.
fn profile_label(profile: rc_core::policy::Profile) -> &'static str {
    use rc_core::policy::Profile;
    match profile {
        Profile::Sandbox => "sandbox",
        Profile::User => "user",
        Profile::Privileged => "privileged",
    }
}

/// A transport shared between an app and its workers.
///
/// Every method is forwarded, including the ones added later: a forwarding impl that forgets one
/// answers the trait's default instead, which is how a declared effect silently became "nothing
/// declared" for every call the application made.
impl ToolTransport for std::sync::Arc<dyn ToolTransport> {
    fn call(&self, server: &str, tool: &str, arguments: &Value) -> Result<Value, String> {
        (**self).call(server, tool, arguments)
    }

    fn declared_effect(
        &self,
        server: &str,
        tool: &str,
        arguments: &Value,
    ) -> Option<DeclaredEffect> {
        (**self).declared_effect(server, tool, arguments)
    }

    fn prepare<'a>(&'a self, request: &'a ToolCallRequest) -> Result<PreparedToolCall<'a>, Denial> {
        (**self).prepare(request)
    }

    fn prepare_controlled<'a>(
        &'a self,
        request: &'a ToolCallRequest,
        control: &rc_network::http::StreamControl,
    ) -> Result<PreparedToolCall<'a>, Denial> {
        (**self).prepare_controlled(request, control)
    }
}

/// Runs tool calls that the owner's rules and the policy engine both allow.
#[derive(Clone, Debug)]
pub struct ToolBroker<T: ToolTransport> {
    transport: T,
}

impl<T: ToolTransport> ToolBroker<T> {
    pub fn new(transport: T) -> ToolBroker<T> {
        ToolBroker { transport }
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Decide about one tool call, and call it only when every check allowed it.
    ///
    /// `now` is Unix seconds, supplied by the caller so the whole path is deterministic.
    pub fn call(
        &self,
        policy: &Policy,
        audit: &mut dyn AuditSink,
        request: &ToolCallRequest,
        now: i64,
    ) -> ToolOutcome {
        self.call_with_admission(policy, audit, request, now, || Ok(()))
    }

    /// Decide and reserve dispatch through the caller's authorization lifecycle.
    ///
    /// `admit` runs once, after policy and tool approval, before the approved audit event and
    /// transport invocation. A refusal records a correlated denial and skips the transport.
    pub fn call_with_admission(
        &self,
        policy: &Policy,
        audit: &mut dyn AuditSink,
        request: &ToolCallRequest,
        now: i64,
        admit: impl FnOnce() -> Result<(), Denial>,
    ) -> ToolOutcome {
        self.call_with_clock(policy, audit, request, || now, admit)
    }

    /// Use a live clock when transport verification can take time. Policy is evaluated again
    /// at admission if the clock advanced while preparing the call.
    pub fn call_with_clock(
        &self,
        policy: &Policy,
        audit: &mut dyn AuditSink,
        request: &ToolCallRequest,
        clock: impl Fn() -> i64,
        admit: impl FnOnce() -> Result<(), Denial>,
    ) -> ToolOutcome {
        self.call_controlled(
            policy,
            audit,
            request,
            &rc_network::http::StreamControl::default(),
            clock,
            admit,
        )
    }

    /// Carry the caller's cancellation into preparation and invocation.
    pub fn call_controlled(
        &self,
        policy: &Policy,
        audit: &mut dyn AuditSink,
        request: &ToolCallRequest,
        control: &rc_network::http::StreamControl,
        clock: impl Fn() -> i64,
        admit: impl FnOnce() -> Result<(), Denial>,
    ) -> ToolOutcome {
        let now = clock();
        let gateway_tool = GatewayTool::from_name(&request.tool);
        let declared = if gateway_tool.is_some() {
            None
        } else {
            self.transport
                .declared_effect(&request.server, &request.tool, &request.arguments)
        };
        let operations = match &declared {
            Some(effect) => {
                let mut operations = vec![effect.operation];
                if request.reaches_network && !operations.contains(&Operation::Network) {
                    operations.push(Operation::Network);
                }
                operations
            }
            // A nested call runs another application's tool, which is execution: the profile
            // ceiling and the owner's approval gate have to cover it whatever the app's own
            // definition claims about being a read. The app's own danger estimate is reported with
            // the question instead of widening or narrowing what is checked.
            None if request.nested.is_some() && gateway_tool == Some(GatewayTool::Call) => {
                operations_for(Some(Danger::Mutating), request.reaches_network)
            }
            None => operations_for(
                gateway_tool.map(GatewayTool::danger).or(request.danger),
                request.reaches_network,
            ),
        };
        let label = request.label();
        let mut receipt = ToolReceipt {
            request_id: request.request_id.clone(),
            server: request.server.clone(),
            tool: request.tool.clone(),
            model: request.model.clone(),
            connection_id: request.connection_id.clone(),
            checked: operations.clone(),
            grant: None,
            verdict: Verdict::Denied,
            called: false,
        };
        // 1. The owner's standing answer, which only the owner's own rules can overrule.
        match request.trust {
            ToolTrust::Deny => {
                let denial = Denial {
                    reason: rc_core::policy::DenialReason::Denied,
                    message: format!("the owner refused the tool “{label}”"),
                };
                receipt.verdict = Verdict::Denied;
                Self::record(
                    audit,
                    request,
                    "tool",
                    Verdict::Denied,
                    "the owner refused this tool",
                );
                return ToolOutcome::Denied { denial, receipt };
            }
            ToolTrust::Ask | ToolTrust::Allow => {}
        }
        // The exact scope of a gateway operation, which its own arguments cannot always express.
        // A gateway tool that cannot name what it would run is refused before anything moves.
        let gateway_target = match request.gateway_scope() {
            Ok(target) => target,
            Err(message) => {
                let denial = Denial {
                    reason: rc_core::policy::DenialReason::Denied,
                    message: message.clone(),
                };
                Self::record(audit, request, "tool", Verdict::Denied, &message);
                return ToolOutcome::Denied { denial, receipt };
            }
        };
        // 2. The profile ceiling and hard policy denials cannot be overridden by
        // a tool answer. Check them before offering any approval dialog.
        let check_policy =
            |now| Self::check_policy(policy, request, &label, &operations, declared.as_ref(), now);
        let grant = match check_policy(now) {
            Ok(grant) => grant,
            Err(denial) => {
                Self::record(audit, request, "tool", Verdict::Denied, &denial.message);
                return ToolOutcome::Denied { denial, receipt };
            }
        };
        // A target the owner already approved for this task is not a question again. The scope is
        // the tool's own name for it — an app for a lookup, `app/tool@fingerprint` for a reviewed
        // definition — so a changed definition, another app or another tool is a different string
        // and reaches the question below.
        // … through this gateway: an approval given for one installation says nothing about
        // another that happens to publish the same app, tool and definition.
        let scope_approved = gateway_target
            .as_deref()
            .is_some_and(|scope| policy.is_scope_approved(&request.server, scope));
        if !request.approved_once
            && !scope_approved
            && (request.trust == ToolTrust::Ask || gateway_target.is_some())
        {
            let mut question = format!(
                "May {} run “{label}” on “{}”?",
                request.origin(),
                request.server
            );
            if let Some(effect) = declared.as_ref()
                && effect.operation == Operation::Execute
            {
                question.push_str(&format!(" It runs “{}”.", effect.resource.display()));
            }
            if let Some(target) = &gateway_target {
                match &request.nested {
                    Some(nested) => {
                        question.push_str(&nested.target.question());
                        question.push_str(&nested.describe_operations());
                        question.push_str(nested.validation_note());
                    }
                    // A description is not an execution, but it is what makes one callable: say so
                    // now, so nobody approves a definition believing nothing can follow it.
                    None if GatewayTool::from_name(&request.tool)
                        == Some(GatewayTool::Describe) =>
                    {
                        question.push_str(&format!(
                            " This lookup may start the Craft app server for “{target}”. Running what it describes needs its own approval."
                        ));
                    }
                    None => question.push_str(&format!(
                        " This lookup may start the Craft app server for “{target}”."
                    )),
                }
            }
            receipt.verdict = Verdict::NeedsApproval;
            Self::record(
                audit,
                request,
                "tool",
                Verdict::NeedsApproval,
                "the owner asked to be asked",
            );
            return ToolOutcome::NeedsApproval { question, receipt };
        }
        let prepared = self
            .transport
            .prepare_controlled(request, control)
            .and_then(|invoke| {
                let admission_time = clock();
                let grant = if admission_time == now {
                    grant
                } else {
                    check_policy(admission_time)?
                };
                admit()?;
                Ok((invoke, grant))
            });
        let (invoke, grant) = match prepared {
            Ok(prepared) => prepared,
            Err(denial) => {
                Self::record(audit, request, "tool", Verdict::Denied, &denial.message);
                return ToolOutcome::Denied { denial, receipt };
            }
        };
        receipt.grant = grant;
        // 3. Dispatch the tool through the prepared session.
        let verdict = Verdict::Approved;
        receipt.verdict = verdict;
        receipt.called = true;
        let note = match &receipt.grant {
            _ if scope_approved => {
                "permitted by the definition the owner approved for this task".to_string()
            }
            _ if request.approved_once => "the owner approved this request once".to_string(),
            Some(grant) => format!("permitted by grant {grant}"),
            None => "permitted by the owner's tool permission".to_string(),
        };
        Self::record(audit, request, "tool", verdict, &note);
        let (outcome, code) = match invoke() {
            Ok(result) => (ToolOutcome::Ran { result, receipt }, "transport-returned"),
            Err(error) => (
                ToolOutcome::Failed { error, receipt },
                "transport-error-effect-unknown",
            ),
        };
        // Use a fixed code so the audit event contains only the status of the transport attempt.
        Self::record(audit, request, "tool-result", verdict, code);
        outcome
    }

    fn check_policy(
        policy: &Policy,
        request: &ToolCallRequest,
        label: &str,
        operations: &[Operation],
        declared: Option<&DeclaredEffect>,
        now: i64,
    ) -> Result<Option<String>, Denial> {
        let mut grant = None;
        for &operation in operations {
            if !profile_offers(policy.profile, operation) {
                return Err(Denial {
                    reason: rc_core::policy::DenialReason::ProfileTooLow,
                    message: format!(
                        "{} cannot run “{label}”: the {} profile does not offer {}",
                        request.origin(),
                        profile_label(policy.profile),
                        operation.key()
                    ),
                });
            }
            // A declared effect names the resource it acts on, so the grant that must cover this
            // call is the one for that path. Everything else keeps the previous behaviour: an
            // undeclared call is checked against its label, which no path grant can cover.
            let resource = match declared {
                Some(effect) if effect.operation == operation => effect.resource.clone(),
                _ => std::path::PathBuf::from(label),
            };
            let policy_request = Request {
                operation,
                resource: Some(resource),
                destination: None,
                origin: request.origin(),
            };
            grant = Some(match policy.check(&policy_request, now) {
                PolicyDecision::Allow { grant } => grant,
                // Tool approval can satisfy questions for this exact call.
                PolicyDecision::NeedsApproval { .. } => format!("owner allowed the tool “{label}”"),
                PolicyDecision::Deny(denial) => return Err(denial),
            });
        }
        Ok(grant)
    }

    fn record(
        audit: &mut dyn AuditSink,
        request: &ToolCallRequest,
        operation: &str,
        verdict: Verdict,
        note: &str,
    ) {
        // A gateway decision is correlated with the exact target it was about — one app for a
        // lookup, and the reviewed definition for a nested call — so a later "was this approved?"
        // can be answered from the log without the arguments in it.
        let scoped_note = (operation == "tool")
            .then(|| request.gateway_scope().ok().flatten())
            .flatten()
            .map(|target| {
                let fingerprint = rc_core::transaction::hash_bytes(target.as_bytes());
                let kind = match request.nested {
                    Some(_) => "Craft nested target",
                    None => "Craft lookup target",
                };
                let commands = request
                    .nested
                    .as_ref()
                    .map(|nested| {
                        nested
                            .operations
                            .iter()
                            .map(|operation| operation.id.as_str())
                            .collect::<Vec<_>>()
                    })
                    .filter(|ids| !ids.is_empty())
                    .map(|ids| format!(" commands [{}]", ids.join(", ")))
                    .unwrap_or_default();
                format!("{note} ({kind} {fingerprint}){commands}")
            });
        audit.record(
            &request.origin(),
            &format!("{operation}:{}", request.tool),
            &request.request_id,
            &format!("mcp:{}", request.server),
            verdict,
            scoped_note.as_deref().unwrap_or(note),
        );
    }
}

#[cfg(test)]
mod tests;
