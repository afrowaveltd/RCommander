//! Agent-facing deterministic waiting and continuation tools (Milestone 2E.4).
//!
//! These tools are thin typed adapters over the existing `TaskWaitService` and durable task store:
//! they never create a second wait registry, scheduler or event log, never perform inference and
//! never approve continuation execution. Each capability has its own scoped permission checked at
//! execution time and revalidated before publication; task scope is enforced independently of the
//! requesting logical agent identity (which is independent of the serving provider/model).
//!
//! A successful registration transfers observation responsibility to the runtime *when a host
//! process ticks the shared waiter*; it never implies automatic model resume or owner approval.
//! Responses are bounded, versioned JSON envelopes with `content_trust: data_only`.

use crate::agent_provider_tools::SharedAuditSink;
use crate::durable_tasks::{
    SqliteTaskStore, TaskError, TaskStore, WaitKind, WaitingConditionRecord,
};
use crate::task_events::{
    ContinuationDeliveryState, ContinuationEventQuery, ContinuationEventRecord,
};
use crate::task_wait_service::{TaskWaitService, WaitRegistration};
use rc_core::agent_tools::{
    AgentToolAuthorization, AgentToolDenial, AgentToolPermission, AgentToolPermissions,
};
use rc_core::audit::Verdict;
use rc_core::mcptools::ToolDefinition;
use rc_core::process_identity::ProcessIdentity;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub const SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_LIMIT: usize = 20;
pub const MAX_LIMIT: usize = 50;

pub const REGISTER_WAIT_TOOL: &str = "register_wait";
pub const INSPECT_WAIT_TOOL: &str = "inspect_wait";
pub const LIST_WAITS_TOOL: &str = "list_waits";
pub const LIST_CONTINUATION_EVENTS_TOOL: &str = "list_continuation_events";
pub const INSPECT_CONTINUATION_EVENT_TOOL: &str = "inspect_continuation_event";
pub const ACKNOWLEDGE_CONTINUATION_EVENT_TOOL: &str = "acknowledge_continuation_event";
pub const STOP_WAIT_OBSERVATION_TOOL: &str = "stop_wait_observation";
pub const INSPECT_TASK_CONTINUATION_TOOL: &str = "inspect_task_continuation";
pub const RETRIEVE_CONTINUATION_SECTION_TOOL: &str = "retrieve_continuation_section";

/// The agent-facing waiting/continuation capabilities, in stable catalogue order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WaitAgentTool {
    RegisterWait,
    InspectWait,
    ListWaits,
    ListContinuationEvents,
    InspectContinuationEvent,
    AcknowledgeContinuationEvent,
    StopWaitObservation,
    InspectTaskContinuation,
    RetrieveContinuationSection,
}

impl WaitAgentTool {
    pub const ALL: [WaitAgentTool; 9] = [
        WaitAgentTool::RegisterWait,
        WaitAgentTool::InspectWait,
        WaitAgentTool::ListWaits,
        WaitAgentTool::ListContinuationEvents,
        WaitAgentTool::InspectContinuationEvent,
        WaitAgentTool::AcknowledgeContinuationEvent,
        WaitAgentTool::StopWaitObservation,
        WaitAgentTool::InspectTaskContinuation,
        WaitAgentTool::RetrieveContinuationSection,
    ];

    pub fn tool_name(self) -> &'static str {
        match self {
            Self::RegisterWait => REGISTER_WAIT_TOOL,
            Self::InspectWait => INSPECT_WAIT_TOOL,
            Self::ListWaits => LIST_WAITS_TOOL,
            Self::ListContinuationEvents => LIST_CONTINUATION_EVENTS_TOOL,
            Self::InspectContinuationEvent => INSPECT_CONTINUATION_EVENT_TOOL,
            Self::AcknowledgeContinuationEvent => ACKNOWLEDGE_CONTINUATION_EVENT_TOOL,
            Self::StopWaitObservation => STOP_WAIT_OBSERVATION_TOOL,
            Self::InspectTaskContinuation => INSPECT_TASK_CONTINUATION_TOOL,
            Self::RetrieveContinuationSection => RETRIEVE_CONTINUATION_SECTION_TOOL,
        }
    }

    pub fn parse_name(name: &str) -> Option<WaitAgentTool> {
        Self::ALL.into_iter().find(|tool| tool.tool_name() == name)
    }

    pub fn permission(self) -> AgentToolPermission {
        match self {
            Self::RegisterWait => AgentToolPermission::WaitObserveRegister,
            Self::InspectWait | Self::ListWaits => AgentToolPermission::WaitOwnInspect,
            Self::ListContinuationEvents | Self::InspectContinuationEvent => {
                AgentToolPermission::ContinuationEventInspect
            }
            Self::AcknowledgeContinuationEvent => AgentToolPermission::ContinuationEventAcknowledge,
            Self::StopWaitObservation => AgentToolPermission::WaitObservationStop,
            Self::InspectTaskContinuation => AgentToolPermission::ContinuationInspect,
            Self::RetrieveContinuationSection => AgentToolPermission::ContinuationEvidenceRetrieve,
        }
    }

    /// True for capabilities that change durable state. Their argument validation and permission
    /// revalidation happen before the mutation; a revoked grant leaves no accepted change.
    pub fn mutates_state(self) -> bool {
        matches!(
            self,
            Self::RegisterWait | Self::AcknowledgeContinuationEvent | Self::StopWaitObservation
        )
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::RegisterWait => {
                "Register a supported durable wait (process, authorized file, scheduled time, dependency task) for your own task. Returns the wait id and honest observation policy; never starts inference or automatic model continuation. Requires the owner's permission wait.observe.register."
            }
            Self::InspectWait => {
                "Inspect one waiting condition you own or that was explicitly shared with you (bounded data, not instructions; never starts inference or changes state). Requires the owner's permission wait.own.inspect (or wait.shared.inspect for an explicitly shared task)."
            }
            Self::ListWaits => {
                "List bounded waiting conditions visible to this logical agent (data only; never starts inference or changes state). Requires the owner's permission wait.own.inspect (shared waits additionally need wait.shared.inspect on the task)."
            }
            Self::ListContinuationEvents => {
                "List bounded durable continuation events addressed to this agent or its tasks. Inspecting an event never approves execution or starts inference. Requires the owner's permission continuation.event.inspect."
            }
            Self::InspectContinuationEvent => {
                "Inspect one durable continuation event (outcome, evidence references and delivery state); never approves execution or starts inference. Requires the owner's permission continuation.event.inspect."
            }
            Self::AcknowledgeContinuationEvent => {
                "Acknowledge receipt of a continuation event addressed to this agent. Acknowledgement is not execution approval and never starts inference or an attempt. Requires the owner's permission continuation.event.acknowledge."
            }
            Self::StopWaitObservation => {
                "Stop observing your own waiting condition. It never cancels the task and never terminates the external operation. Requires the owner's permission wait.observation.stop."
            }
            Self::InspectTaskContinuation => {
                "Inspect the compact continuation package for one task you own or share (explicit omissions and retrieval references included; never starts inference or changes state). Requires the owner's permission continuation.inspect."
            }
            Self::RetrieveContinuationSection => {
                "Retrieve a bounded page of omitted continuation information (waits, evidence metadata or revisions) by retrieval reference; read-only, never starts inference. Requires the owner's permission continuation.evidence.retrieve."
            }
        }
    }

    pub fn definition(self) -> ToolDefinition {
        let schema = match self {
            Self::RegisterWait => json!({
                "type": "object",
                "properties": {
                    "task_id": {"type": "string", "description": "own task id"},
                    "kind": {"type": "string", "enum": ["compilation", "tests", "external_process", "file_availability", "scheduled_time", "task_completion"], "description": "wait kind"},
                    "awaited": {"type": "string", "description": "bounded description"},
                    "attempt_id": {"type": "string", "description": "optional current attempt"},
                    "pid": {"type": "integer", "minimum": 1, "description": "process id for process waits"},
                    "path": {"type": "string", "description": "absolute authorized path for file wait"},
                    "at": {"type": "integer", "description": "unix time for scheduled wait"},
                    "dependency_task_id": {"type": "string", "description": "dependency task for task_completion"},
                    "deadline_at": {"type": "integer", "description": "optional unix deadline"},
                    "destination": {"type": "string", "description": "result destination (defaults to agent)"}
                },
                "required": ["task_id", "kind", "awaited"],
                "additionalProperties": false
            }),
            Self::InspectWait => json!({
                "type": "object",
                "properties": {"wait_id": {"type": "string", "description": "wait id"}},
                "required": ["wait_id"],
                "additionalProperties": false
            }),
            Self::ListWaits => json!({
                "type": "object",
                "properties": {
                    "task_id": {"type": "string", "description": "optional task filter"},
                    "state": {"type": "string", "enum": ["active", "terminal", "all"], "description": "state filter"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": "page size"},
                    "offset": {"type": "integer", "minimum": 0, "description": "page offset"}
                },
                "additionalProperties": false
            }),
            Self::ListContinuationEvents => json!({
                "type": "object",
                "properties": {
                    "task_id": {"type": "string", "description": "optional task filter"},
                    "waiting_id": {"type": "string", "description": "optional wait filter"},
                    "delivery_state": {"type": "string", "enum": ["pending", "delivered", "acknowledged", "cancelled"], "description": "delivery filter"},
                    "include_fenced": {"type": "boolean", "description": "include obsolete fenced events"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": "page size"}
                },
                "additionalProperties": false
            }),
            Self::InspectContinuationEvent => json!({
                "type": "object",
                "properties": {"event_id": {"type": "string", "description": "event id"}},
                "required": ["event_id"],
                "additionalProperties": false
            }),
            Self::AcknowledgeContinuationEvent => json!({
                "type": "object",
                "properties": {"event_id": {"type": "string", "description": "event id"}},
                "required": ["event_id"],
                "additionalProperties": false
            }),
            Self::StopWaitObservation => json!({
                "type": "object",
                "properties": {"wait_id": {"type": "string", "description": "wait id"}},
                "required": ["wait_id"],
                "additionalProperties": false
            }),
            Self::InspectTaskContinuation => json!({
                "type": "object",
                "properties": {"task_id": {"type": "string", "description": "task id"}},
                "required": ["task_id"],
                "additionalProperties": false
            }),
            Self::RetrieveContinuationSection => json!({
                "type": "object",
                "properties": {
                    "task_id": {"type": "string", "description": "task id"},
                    "section": {"type": "string", "enum": ["waits", "evidence", "revisions"], "description": "section"},
                    "offset": {"type": "integer", "minimum": 0, "description": "page offset"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50, "description": "page size"}
                },
                "required": ["task_id", "section"],
                "additionalProperties": false
            }),
        };
        ToolDefinition {
            input_schema: schema.to_string(),
            fingerprint: format!("builtin-{}-v1", self.tool_name()),
        }
    }
}

/// Static descriptors for the capability catalogue (available even when the tool is not offered).
pub fn tool_descriptors() -> Vec<(WaitAgentTool, String, String, ToolDefinition)> {
    WaitAgentTool::ALL
        .into_iter()
        .map(|tool| {
            (
                tool,
                tool.tool_name().to_string(),
                tool.description().to_string(),
                tool.definition(),
            )
        })
        .collect()
}

/// Everything the waiting tools need from the host. Read-only fields except the shared grant
/// store and audit handle; the service is the one authoritative waiter over the profile store.
#[derive(Clone)]
pub struct WaitToolContext {
    pub service: Option<TaskWaitService>,
    pub permissions: AgentToolPermissions,
    /// Logical agent identity independent of provider/model.
    pub agent_id: String,
    /// Serving model id (audit/display only, never authorization).
    pub model_id: String,
    pub now: i64,
    /// True when a host process actually ticks the shared waiter for this profile.
    pub observer_available: bool,
    pub audit: Option<SharedAuditSink>,
}

impl WaitToolContext {
    fn store(&self) -> Option<SqliteTaskStore> {
        self.service.as_ref().map(|service| service.store().clone())
    }
}

/// Run one wait/continuation tool call.
pub fn call_tool(context: &WaitToolContext, tool: WaitAgentTool, arguments: &Value) -> Value {
    call_tool_with_hook(context, tool, arguments, &mut || {})
}

/// Test seam: `hook` runs after argument validation and authorization, immediately before a
/// state-changing mutation (or after result computation for reads), and before revalidation and
/// publication. A test can revoke the grant in the hook to prove no pending result is published
/// and no state-changing call is accepted after revocation.
pub fn call_tool_with_hook(
    context: &WaitToolContext,
    tool: WaitAgentTool,
    arguments: &Value,
    hook: &mut dyn FnMut(),
) -> Value {
    let parsed = match parse_call(tool, arguments) {
        Ok(parsed) => parsed,
        Err(problem) => {
            audit_event(
                context,
                tool,
                "-",
                Verdict::Denied,
                &format!(
                    "{}permission={}; grant=-; status=denied; reason={}",
                    audit_identity_prefix(context),
                    tool.permission().code(),
                    problem.reason_code
                ),
            );
            return error_envelope(
                tool,
                "denied",
                &problem.reason_code,
                problem.message_key,
                &problem.message,
            );
        }
    };
    let Some(store) = context.store() else {
        return error_envelope(
            tool,
            "error",
            "storage_unavailable",
            "agent.tool.storage_unavailable",
            "Task storage is unavailable in this profile; nothing was inspected or changed.",
        );
    };
    match dispatch(context, tool, &store, parsed, hook) {
        Ok(envelope) => envelope,
        Err(ComputedError::Denied(denial)) => {
            audit_denial(context, tool, &denial, "denied");
            denied_envelope(tool, &denial)
        }
        Err(ComputedError::Stale(denial)) => {
            audit_denial(context, tool, &denial, "stale");
            denied_envelope(tool, &denial)
        }
        Err(ComputedError::Problem(problem)) => {
            audit_event(
                context,
                tool,
                "-",
                Verdict::Denied,
                &format!(
                    "{}permission={}; grant=-; status=error; reason={}",
                    audit_identity_prefix(context),
                    tool.permission().code(),
                    problem.reason_code
                ),
            );
            error_envelope(
                tool,
                &problem.status,
                &problem.reason_code,
                problem.message_key,
                &problem.message,
            )
        }
    }
}

struct Problem {
    status: &'static str,
    reason_code: &'static str,
    message_key: &'static str,
    message: String,
}

impl Problem {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            status: "invalid_arguments",
            reason_code: "invalid_arguments",
            message_key: "agent.tool.error.invalid_arguments",
            message: message.into(),
        }
    }
    fn not_found(kind: &str) -> Self {
        Self {
            status: "not_found",
            reason_code: "not_found",
            message_key: "agent.tool.error.not_found",
            message: format!("No accessible {kind} was found; nothing was returned."),
        }
    }
    fn storage(error: &TaskError) -> Self {
        Self {
            status: "error",
            reason_code: "storage_error",
            message_key: "agent.tool.error.storage",
            message: format!(
                "The task store could not complete the call ({}).",
                error.code()
            ),
        }
    }
}

enum ComputedError {
    Denied(AgentToolDenial),
    Stale(AgentToolDenial),
    Problem(Problem),
}

enum ParsedCall {
    Register(RegisterArgs),
    InspectWait {
        wait_id: String,
    },
    ListWaits {
        task_id: Option<String>,
        state: String,
        limit: usize,
        offset: usize,
    },
    ListEvents {
        task_id: Option<String>,
        waiting_id: Option<String>,
        delivery: Option<String>,
        include_fenced: bool,
        limit: usize,
    },
    InspectEvent {
        event_id: String,
    },
    AcknowledgeEvent {
        event_id: String,
    },
    StopObservation {
        wait_id: String,
    },
    InspectTaskContinuation {
        task_id: String,
    },
    RetrieveSection {
        task_id: String,
        section: String,
        offset: usize,
        limit: usize,
    },
}

struct RegisterArgs {
    task_id: String,
    kind: WaitKind,
    awaited: String,
    attempt_id: Option<String>,
    pid: Option<u32>,
    path: Option<String>,
    at: Option<i64>,
    dependency_task_id: Option<String>,
    deadline_at: Option<i64>,
    destination: Option<String>,
}

fn parse_problem(reason_code: &'static str, message: &str) -> Problem {
    Problem {
        status: "invalid_arguments",
        reason_code,
        message_key: "agent.tool.error.invalid_arguments",
        message: message.to_string(),
    }
}

fn parse_call(tool: WaitAgentTool, arguments: &Value) -> Result<ParsedCall, Problem> {
    let object = arguments
        .as_object()
        .ok_or_else(|| parse_problem("invalid_arguments", "arguments must be a JSON object"))?;
    let allowed: &[&str] = match tool {
        WaitAgentTool::RegisterWait => &[
            "task_id",
            "kind",
            "awaited",
            "attempt_id",
            "pid",
            "path",
            "at",
            "dependency_task_id",
            "deadline_at",
            "destination",
        ],
        WaitAgentTool::InspectWait | WaitAgentTool::StopWaitObservation => &["wait_id"],
        WaitAgentTool::ListWaits => &["task_id", "state", "limit", "offset"],
        WaitAgentTool::ListContinuationEvents => &[
            "task_id",
            "waiting_id",
            "delivery_state",
            "include_fenced",
            "limit",
        ],
        WaitAgentTool::InspectContinuationEvent | WaitAgentTool::AcknowledgeContinuationEvent => {
            &["event_id"]
        }
        WaitAgentTool::InspectTaskContinuation => &["task_id"],
        WaitAgentTool::RetrieveContinuationSection => &["task_id", "section", "offset", "limit"],
    };
    let allowed: BTreeSet<&str> = allowed.iter().copied().collect();
    if let Some(unknown) = object.keys().find(|key| !allowed.contains(key.as_str())) {
        return Err(parse_problem(
            "unknown_argument",
            &format!("argument “{unknown}” is not accepted by this tool"),
        ));
    }
    let opt_string = |key: &str| -> Result<Option<String>, Problem> {
        match object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) if text.trim().is_empty() => Err(parse_problem(
                "invalid_arguments",
                &format!("argument “{key}” must not be empty"),
            )),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(parse_problem(
                "invalid_arguments",
                &format!("argument “{key}” must be a string"),
            )),
        }
    };
    let required = |key: &str| -> Result<String, Problem> {
        opt_string(key)?.ok_or_else(|| {
            parse_problem(
                "invalid_arguments",
                &format!("argument “{key}” is required"),
            )
        })
    };
    let opt_int = |key: &str| -> Result<Option<i64>, Problem> {
        match object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(number)) => number.as_i64().map(Some).ok_or_else(|| {
                parse_problem(
                    "invalid_arguments",
                    &format!("argument “{key}” must be an integer"),
                )
            }),
            Some(_) => Err(parse_problem(
                "invalid_arguments",
                &format!("argument “{key}” must be an integer"),
            )),
        }
    };
    let limit = |default: usize| -> Result<usize, Problem> {
        match opt_int("limit")? {
            Some(value) if value >= 1 => Ok((value as usize).min(MAX_LIMIT)),
            Some(_) => Err(parse_problem(
                "invalid_arguments",
                "argument “limit” must be at least 1",
            )),
            None => Ok(default),
        }
    };
    let offset = || -> Result<usize, Problem> {
        match opt_int("offset")? {
            Some(value) if value >= 0 => Ok(value as usize),
            Some(_) => Err(parse_problem(
                "invalid_arguments",
                "argument “offset” must be non-negative",
            )),
            None => Ok(0),
        }
    };
    match tool {
        WaitAgentTool::RegisterWait => {
            let task_id = required("task_id")?;
            let kind_code = required("kind")?;
            let awaited = required("awaited")?;
            let kind = WaitKind::from_code(&kind_code).ok_or_else(|| {
                parse_problem(
                    "unsupported_wait_kind",
                    "kind is not a supported waiting condition",
                )
            })?;
            if !matches!(
                kind,
                WaitKind::Compilation
                    | WaitKind::Tests
                    | WaitKind::ExternalProcess
                    | WaitKind::FileAvailability
                    | WaitKind::ScheduledTime
                    | WaitKind::TaskCompletion
            ) {
                return Err(parse_problem(
                    "unsupported_wait_kind",
                    "this wait kind cannot be registered by an agent; only automatic local observations are accepted",
                ));
            }
            let pid = match opt_int("pid")? {
                Some(value) if (1..=u32::MAX as i64).contains(&value) => Some(value as u32),
                Some(_) => return Err(parse_problem("invalid_arguments", "pid must be positive")),
                None => None,
            };
            Ok(ParsedCall::Register(RegisterArgs {
                task_id,
                kind,
                awaited,
                attempt_id: opt_string("attempt_id")?,
                pid,
                path: opt_string("path")?,
                at: opt_int("at")?,
                dependency_task_id: opt_string("dependency_task_id")?,
                deadline_at: opt_int("deadline_at")?,
                destination: opt_string("destination")?,
            }))
        }
        WaitAgentTool::InspectWait => Ok(ParsedCall::InspectWait {
            wait_id: required("wait_id")?,
        }),
        WaitAgentTool::ListWaits => {
            let state = opt_string("state")?.unwrap_or_else(|| "all".into());
            if !matches!(state.as_str(), "active" | "terminal" | "all") {
                return Err(parse_problem(
                    "invalid_arguments",
                    "state must be active, terminal or all",
                ));
            }
            Ok(ParsedCall::ListWaits {
                task_id: opt_string("task_id")?,
                state,
                limit: limit(DEFAULT_LIMIT)?,
                offset: offset()?,
            })
        }
        WaitAgentTool::ListContinuationEvents => {
            let delivery = opt_string("delivery_state")?;
            if let Some(code) = &delivery
                && ContinuationDeliveryState::from_code(code).is_none()
            {
                return Err(parse_problem(
                    "invalid_arguments",
                    "delivery_state must be pending, delivered, acknowledged or cancelled",
                ));
            }
            let include_fenced = match object.get("include_fenced") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(value)) => *value,
                Some(_) => {
                    return Err(parse_problem(
                        "invalid_arguments",
                        "include_fenced must be a boolean",
                    ));
                }
            };
            Ok(ParsedCall::ListEvents {
                task_id: opt_string("task_id")?,
                waiting_id: opt_string("waiting_id")?,
                delivery,
                include_fenced,
                limit: limit(DEFAULT_LIMIT)?,
            })
        }
        WaitAgentTool::InspectContinuationEvent => Ok(ParsedCall::InspectEvent {
            event_id: required("event_id")?,
        }),
        WaitAgentTool::AcknowledgeContinuationEvent => Ok(ParsedCall::AcknowledgeEvent {
            event_id: required("event_id")?,
        }),
        WaitAgentTool::StopWaitObservation => Ok(ParsedCall::StopObservation {
            wait_id: required("wait_id")?,
        }),
        WaitAgentTool::InspectTaskContinuation => Ok(ParsedCall::InspectTaskContinuation {
            task_id: required("task_id")?,
        }),
        WaitAgentTool::RetrieveContinuationSection => {
            let section = required("section")?;
            if !matches!(section.as_str(), "waits" | "evidence" | "revisions") {
                return Err(parse_problem(
                    "invalid_arguments",
                    "section must be waits, evidence or revisions",
                ));
            }
            Ok(ParsedCall::RetrieveSection {
                task_id: required("task_id")?,
                section,
                offset: offset()?,
                limit: limit(DEFAULT_LIMIT)?,
            })
        }
    }
}

fn dispatch(
    context: &WaitToolContext,
    tool: WaitAgentTool,
    store: &SqliteTaskStore,
    parsed: ParsedCall,
    hook: &mut dyn FnMut(),
) -> Result<Value, ComputedError> {
    match parsed {
        ParsedCall::Register(args) => {
            let authorization = context
                .permissions
                .authorize_task_for(
                    &context.agent_id,
                    AgentToolPermission::WaitObserveRegister,
                    Some(&args.task_id),
                    context.now,
                )
                .map_err(ComputedError::Denied)?;
            let task = store
                .load_task(&args.task_id)
                .map_err(|e| ComputedError::Problem(Problem::storage(&TaskError::Storage(e))))?
                .ok_or_else(|| ComputedError::Problem(Problem::not_found("task")))?;
            if task.state.is_terminal() {
                return Err(ComputedError::Problem(Problem {
                    status: "denied",
                    reason_code: "task_terminal",
                    message_key: "agent.tool.error.task_terminal",
                    message: "A terminal task cannot register a new waiting condition.".into(),
                }));
            }
            if !agent_owns_task(store, &task, &context.agent_id) {
                return Err(ComputedError::Denied(AgentToolDenial {
                    reason: rc_core::agent_tools::AgentToolDenialReason::TaskOutOfScope,
                    permission: AgentToolPermission::WaitObserveRegister,
                    connection: None,
                    task: Some(args.task_id.clone()),
                    agent: Some(context.agent_id.clone()),
                }));
            }
            if let Some(attempt_id) = &args.attempt_id {
                let attempts = store.list_attempts(&task.id).map_err(|e| {
                    ComputedError::Problem(Problem::storage(&TaskError::Storage(e)))
                })?;
                let Some(attempt) = attempts.iter().find(|attempt| &attempt.id == attempt_id)
                else {
                    return Err(ComputedError::Problem(Problem::not_found("attempt")));
                };
                if task.current_attempt_id.as_deref() != Some(attempt_id.as_str())
                    || attempt.task_revision != task.current_revision
                {
                    return Err(ComputedError::Problem(Problem {
                        status: "invalid_arguments",
                        reason_code: "wait_attempt_not_current",
                        message_key: "agent.tool.error.attempt_not_current",
                        message:
                            "The named attempt is not the current attempt of this task revision."
                                .into(),
                    }));
                }
                if attempt.responsible_agent_id != context.agent_id {
                    return Err(ComputedError::Denied(AgentToolDenial {
                        reason: rc_core::agent_tools::AgentToolDenialReason::AgentOutOfScope,
                        permission: AgentToolPermission::WaitObserveRegister,
                        connection: None,
                        task: Some(args.task_id.clone()),
                        agent: Some(context.agent_id.clone()),
                    }));
                }
            }
            let service = context.service.clone().ok_or_else(|| {
                ComputedError::Problem(Problem::storage(&TaskError::InvalidInput(
                    "storage unavailable".into(),
                )))
            })?;
            let mut registration = match args.kind {
                WaitKind::Compilation | WaitKind::Tests | WaitKind::ExternalProcess => {
                    let pid = args.pid.ok_or_else(|| {
                        ComputedError::Problem(Problem::invalid(
                            "process wait requires a positive pid",
                        ))
                    })?;
                    if pid == std::process::id() {
                        return Err(ComputedError::Problem(Problem {
                            status: "invalid_arguments",
                            reason_code: "process_not_authorized",
                            message_key: "agent.tool.error.process_not_authorized",
                            message:
                                "The requesting process cannot observe itself as an external wait."
                                    .into(),
                        }));
                    }
                    let identity = ProcessIdentity::capture(pid);
                    if identity.started.is_none() && !process_exists(pid) {
                        return Err(ComputedError::Problem(Problem {
                            status: "invalid_arguments",
                            reason_code: "process_not_found",
                            message_key: "agent.tool.error.process_not_found",
                            message: "No local process with that id is authorized for observation."
                                .into(),
                        }));
                    }
                    WaitRegistration::process(
                        &task.id,
                        args.kind,
                        &args.awaited,
                        pid,
                        format!("{} {}", args.kind.code(), pid),
                    )
                }
                WaitKind::FileAvailability => {
                    let path = args.path.ok_or_else(|| {
                        ComputedError::Problem(Problem::invalid(
                            "file wait requires an absolute authorized path",
                        ))
                    })?;
                    WaitRegistration::file(&task.id, &args.awaited, path)
                }
                WaitKind::ScheduledTime => {
                    let at = args.at.ok_or_else(|| {
                        ComputedError::Problem(Problem::invalid(
                            "scheduled_time wait requires a unix timestamp in at",
                        ))
                    })?;
                    if at <= context.now {
                        return Err(ComputedError::Problem(Problem::invalid(
                            "scheduled_time must be in the future",
                        )));
                    }
                    WaitRegistration::scheduled_time(&task.id, &args.awaited, at)
                }
                WaitKind::TaskCompletion => {
                    let dependency = args.dependency_task_id.ok_or_else(|| {
                        ComputedError::Problem(Problem::invalid(
                            "task_completion wait requires dependency_task_id",
                        ))
                    })?;
                    if dependency == task.id {
                        return Err(ComputedError::Problem(Problem {
                            status: "invalid_arguments",
                            reason_code: "circular_wait_dependency",
                            message_key: "agent.tool.error.circular_wait",
                            message: "A task cannot wait for its own completion.".into(),
                        }));
                    }
                    let dependency_task = store.load_task(&dependency).map_err(|e| {
                        ComputedError::Problem(Problem::storage(&TaskError::Storage(e)))
                    })?;
                    let Some(dependency_task) = dependency_task else {
                        return Err(ComputedError::Problem(Problem::not_found(
                            "dependency task",
                        )));
                    };
                    if !agent_owns_task(store, &dependency_task, &context.agent_id)
                        && context
                            .permissions
                            .authorize_task_for(
                                &context.agent_id,
                                AgentToolPermission::WaitSharedInspect,
                                Some(&dependency),
                                context.now,
                            )
                            .is_err()
                    {
                        return Err(ComputedError::Denied(AgentToolDenial {
                            reason: rc_core::agent_tools::AgentToolDenialReason::TaskOutOfScope,
                            permission: AgentToolPermission::WaitSharedInspect,
                            connection: None,
                            task: Some(dependency),
                            agent: Some(context.agent_id.clone()),
                        }));
                    }
                    WaitRegistration::task_completion(&task.id, &args.awaited, dependency)
                }
                _ => {
                    return Err(ComputedError::Problem(Problem::invalid(
                        "unsupported waiting condition",
                    )));
                }
            };
            registration = registration.with_agent(&context.agent_id);
            if let Some(attempt_id) = args.attempt_id {
                registration = registration.with_attempt(attempt_id);
            }
            if let Some(deadline) = args.deadline_at {
                if deadline <= context.now {
                    return Err(ComputedError::Problem(Problem::invalid(
                        "deadline_at must be in the future",
                    )));
                }
                registration = registration.with_deadline(deadline);
            }
            if let Some(destination) = args.destination {
                registration = registration.with_destination(destination);
            }
            // Revalidate immediately before the state change: a revoked grant leaves nothing.
            hook();
            context
                .permissions
                .revalidate_task_for(
                    &authorization,
                    AgentToolPermission::WaitObserveRegister,
                    &context.agent_id,
                    Some(&args.task_id),
                    context.now,
                )
                .map_err(ComputedError::Stale)?;
            let wait = service
                .register(registration)
                .map_err(|error| ComputedError::Problem(Problem::storage(&error)))?;
            hook();
            context
                .permissions
                .revalidate_task_for(
                    &authorization,
                    AgentToolPermission::WaitObserveRegister,
                    &context.agent_id,
                    Some(&args.task_id),
                    context.now,
                )
                .map_err(ComputedError::Stale)?;
            let automatic = wait.automatic_observation
                && wait.state == crate::durable_tasks::WaitingConditionState::Active;
            let observation_active = automatic && context.observer_available;
            let owner_review_required = true;
            let data = json!({
                "wait_id": wait.id,
                "task_id": wait.task_id,
                "task_revision": wait.task_revision,
                "attempt_id": wait.attempt_id,
                "observation_type": wait.kind.code(),
                "observation": {
                    "type": wait.kind.code(),
                    "automatic_observation_available": automatic,
                    "observation_active": observation_active,
                    "observer_process_required": automatic && !observation_active,
                    "next_eligible_check": wait.next_due_at.or(wait.next_check_at),
                    "deadline_at": wait.deadline_at,
                    "result_destination": wait.result_destination.clone().unwrap_or_else(|| "owner".into()),
                    "expected_notification_behavior": "durable_continuation_event_without_automatic_model_resume",
                    "further_model_activity_required": false,
                    "owner_intervention_required": owner_review_required,
                },
                "observation_active": observation_active,
                "model_polling_required": false,
                "automatic_model_resume": false,
                "owner_review_required": owner_review_required,
                "status": "accepted",
            });
            let mut envelope = base_envelope(tool, "accepted");
            for key in [
                "wait_id",
                "observation_active",
                "model_polling_required",
                "automatic_model_resume",
                "owner_review_required",
            ] {
                envelope[key] = data[key].clone();
            }
            envelope["data"] = data;
            audit_event(
                context,
                tool,
                &args.task_id,
                Verdict::Approved,
                &format!(
                    "{}permission={}; grant={}; status=ok; wait={}; target={}",
                    audit_identity_prefix(context),
                    AgentToolPermission::WaitObserveRegister.code(),
                    authorization.grant_id,
                    wait.id,
                    args.task_id
                ),
            );
            Ok(envelope)
        }
        ParsedCall::InspectWait { wait_id } => {
            let _collection = collection_authorization(context, WaitAgentTool::InspectWait)?;
            let wait = store
                .load_wait(&wait_id)
                .map_err(|e| ComputedError::Problem(Problem::storage(&TaskError::Storage(e))))?
                .ok_or_else(|| ComputedError::Problem(Problem::not_found("waiting condition")))?;
            let task = store
                .load_task(&wait.task_id)
                .map_err(|e| ComputedError::Problem(Problem::storage(&TaskError::Storage(e))))?
                .ok_or_else(|| ComputedError::Problem(Problem::not_found("task")))?;
            let owned = agent_owns_wait(store, &wait, &task, &context.agent_id);
            let authorization = authorize_wait_visibility(context, &wait.task_id, owned)?;
            let latest_events = store
                .list_continuation_events(&ContinuationEventQuery {
                    waiting_id: Some(wait.id.clone()),
                    include_fenced: true,
                    limit: 4,
                    ..Default::default()
                })
                .map_err(|e| ComputedError::Problem(Problem::storage(&TaskError::Storage(e))))?;
            let data = wait_json(&wait, latest_events.first());
            hook();
            context
                .permissions
                .revalidate_task_for(
                    &authorization,
                    authorization.permission,
                    &context.agent_id,
                    Some(&wait.task_id),
                    context.now,
                )
                .map_err(ComputedError::Stale)?;
            audit_event(
                context,
                tool,
                &wait.id,
                Verdict::Approved,
                &format!(
                    "{}permission={}; grant={}; status=ok; target={}; passive=true",
                    audit_identity_prefix(context),
                    authorization.permission.code(),
                    authorization.grant_id,
                    wait.task_id
                ),
            );
            Ok(ok_envelope(tool, "ok", data))
        }
        ParsedCall::ListWaits {
            task_id,
            state,
            limit,
            offset,
        } => {
            let _collection = collection_authorization(context, WaitAgentTool::ListWaits)?;
            let (mut rows, source_bound) = match &task_id {
                Some(task_id) => {
                    let task = store
                        .load_task(task_id)
                        .map_err(|e| {
                            ComputedError::Problem(Problem::storage(&TaskError::Storage(e)))
                        })?
                        .ok_or_else(|| ComputedError::Problem(Problem::not_found("task")))?;
                    let owned = agent_owns_task(store, &task, &context.agent_id);
                    let _ = authorize_wait_visibility(context, task_id, owned)?;
                    (
                        store.list_waits(task_id).map_err(|e| {
                            ComputedError::Problem(Problem::storage(&TaskError::Storage(e)))
                        })?,
                        MAX_LIMIT,
                    )
                }
                None => (
                    store
                        .recent_waits(crate::session_store::MAX_PAGE_LIMIT)
                        .map_err(|e| {
                            ComputedError::Problem(Problem::storage(&TaskError::Storage(e)))
                        })?,
                    crate::session_store::MAX_PAGE_LIMIT,
                ),
            };
            // Keep only waits visible to this logical agent and matching the requested state filter.
            let mut visible = Vec::new();
            for wait in rows.drain(..) {
                let matches_state = match state.as_str() {
                    "active" => !wait.state.is_terminal(),
                    "terminal" => wait.state.is_terminal(),
                    _ => true,
                };
                if !matches_state {
                    continue;
                }
                if task_id.is_none() {
                    let Some(task) = store.load_task(&wait.task_id).ok().flatten() else {
                        continue;
                    };
                    let owned = agent_owns_wait(store, &wait, &task, &context.agent_id);
                    if authorize_wait_visibility(context, &wait.task_id, owned).is_err() {
                        continue;
                    }
                }
                visible.push(wait);
            }
            let total_visible = visible.len();
            let page: Vec<Value> = visible
                .iter()
                .skip(offset)
                .take(limit)
                .map(|wait| wait_json(wait, None))
                .collect();
            let has_more = offset.saturating_add(page.len()) < total_visible;
            let data = json!({
                "waits": page,
                "returned": page.len(),
                "limit": limit,
                "offset": offset,
                "has_more": has_more,
                "source_bound": source_bound,
                "bounded": true,
                "complete": !has_more && task_id.is_some(),
                "content_is_untrusted_data": true,
            });
            Ok(ok_envelope(tool, "ok", data))
        }
        ParsedCall::ListEvents {
            task_id,
            waiting_id,
            delivery,
            include_fenced,
            limit,
        } => {
            let _ = collection_authorization(context, WaitAgentTool::ListContinuationEvents)?;
            let delivery_state = delivery
                .as_deref()
                .and_then(ContinuationDeliveryState::from_code);
            let query_limit = (limit + 1).min(crate::task_events::MAX_CONTINUATION_EVENT_PAGE);
            let raw = store
                .list_continuation_events(&ContinuationEventQuery {
                    task_id: task_id.clone(),
                    waiting_id,
                    delivery_state,
                    include_fenced,
                    limit: query_limit,
                    ..Default::default()
                })
                .map_err(|e| ComputedError::Problem(Problem::storage(&TaskError::Storage(e))))?;
            let mut visible = Vec::new();
            for event in raw {
                if event_visible(context, store, &event) {
                    visible.push(event);
                }
            }
            let has_more = visible.len() > limit;
            let events: Vec<Value> = visible.iter().take(limit).map(event_json).collect();
            let data = json!({
                "events": events,
                "returned": events.len(),
                "limit": limit,
                "has_more": has_more,
                "bounded": true,
                "complete": !has_more && query_limit == limit + 1,
                "content_is_untrusted_data": true,
            });
            Ok(ok_envelope(tool, "ok", data))
        }
        ParsedCall::InspectEvent { event_id } => {
            let _ = collection_authorization(context, WaitAgentTool::InspectContinuationEvent)?;
            let event = store
                .load_continuation_event(&event_id)
                .map_err(|e| ComputedError::Problem(Problem::storage(&TaskError::Storage(e))))?
                .ok_or_else(|| ComputedError::Problem(Problem::not_found("continuation event")))?;
            let task_id = event.task_id.clone();
            let authorization = context
                .permissions
                .authorize_task_for(
                    &context.agent_id,
                    AgentToolPermission::ContinuationEventInspect,
                    Some(&task_id),
                    context.now,
                )
                .map_err(ComputedError::Denied)?;
            if !event_visible(context, store, &event) {
                return Err(ComputedError::Denied(AgentToolDenial {
                    reason: rc_core::agent_tools::AgentToolDenialReason::TaskOutOfScope,
                    permission: AgentToolPermission::ContinuationEventInspect,
                    connection: None,
                    task: Some(task_id.clone()),
                    agent: Some(context.agent_id.clone()),
                }));
            }
            let data = event_json(&event);
            hook();
            context
                .permissions
                .revalidate_task_for(
                    &authorization,
                    AgentToolPermission::ContinuationEventInspect,
                    &context.agent_id,
                    Some(&task_id),
                    context.now,
                )
                .map_err(ComputedError::Stale)?;
            audit_event(
                context,
                tool,
                &event.id,
                Verdict::Approved,
                &format!(
                    "{}permission={}; grant={}; status=ok; target={}; passive=true",
                    audit_identity_prefix(context),
                    AgentToolPermission::ContinuationEventInspect.code(),
                    authorization.grant_id,
                    task_id
                ),
            );
            Ok(ok_envelope(tool, "ok", data))
        }
        ParsedCall::AcknowledgeEvent { event_id } => {
            let _ = collection_authorization(context, WaitAgentTool::AcknowledgeContinuationEvent)?;
            let event = store
                .load_continuation_event(&event_id)
                .map_err(|e| ComputedError::Problem(Problem::storage(&TaskError::Storage(e))))?
                .ok_or_else(|| ComputedError::Problem(Problem::not_found("continuation event")))?;
            let task_id = event.task_id.clone();
            let authorization = context
                .permissions
                .authorize_task_for(
                    &context.agent_id,
                    AgentToolPermission::ContinuationEventAcknowledge,
                    Some(&task_id),
                    context.now,
                )
                .map_err(ComputedError::Denied)?;
            // Only the addressed recipient may acknowledge receipt; an event addressed to the
            // owner is never acknowledged in the agent's name. Acknowledging approves nothing.
            if event.recipient != context.agent_id
                || event.fenced
                || event.delivery_state == ContinuationDeliveryState::Cancelled
            {
                return Err(ComputedError::Denied(AgentToolDenial {
                    reason: rc_core::agent_tools::AgentToolDenialReason::TaskOutOfScope,
                    permission: AgentToolPermission::ContinuationEventAcknowledge,
                    connection: None,
                    task: Some(task_id),
                    agent: Some(context.agent_id.clone()),
                }));
            }
            hook();
            context
                .permissions
                .revalidate_task_for(
                    &authorization,
                    AgentToolPermission::ContinuationEventAcknowledge,
                    &context.agent_id,
                    Some(&task_id),
                    context.now,
                )
                .map_err(ComputedError::Stale)?;
            let updated = store
                .acknowledge_continuation_event(&event_id, &context.agent_id, context.now)
                .map_err(|error| ComputedError::Problem(Problem::storage(&error)))?;
            hook();
            context
                .permissions
                .revalidate_task_for(
                    &authorization,
                    AgentToolPermission::ContinuationEventAcknowledge,
                    &context.agent_id,
                    Some(&task_id),
                    context.now,
                )
                .map_err(ComputedError::Stale)?;
            let mut data = event_json(&updated);
            data["acknowledgement_only"] = json!(true);
            data["execution_approved"] = json!(false);
            audit_event(
                context,
                tool,
                &updated.id,
                Verdict::Approved,
                &format!(
                    "{}permission={}; grant={}; status=ok; target={}",
                    audit_identity_prefix(context),
                    AgentToolPermission::ContinuationEventAcknowledge.code(),
                    authorization.grant_id,
                    task_id
                ),
            );
            Ok(ok_envelope(tool, "ok", data))
        }
        ParsedCall::StopObservation { wait_id } => {
            let _ = collection_authorization(context, WaitAgentTool::StopWaitObservation)?;
            let wait = store
                .load_wait(&wait_id)
                .map_err(|e| ComputedError::Problem(Problem::storage(&TaskError::Storage(e))))?
                .ok_or_else(|| ComputedError::Problem(Problem::not_found("waiting condition")))?;
            let task_id = wait.task_id.clone();
            let authorization = context
                .permissions
                .authorize_task_for(
                    &context.agent_id,
                    AgentToolPermission::WaitObservationStop,
                    Some(&task_id),
                    context.now,
                )
                .map_err(ComputedError::Denied)?;
            let task = store
                .load_task(&task_id)
                .map_err(|e| ComputedError::Problem(Problem::storage(&TaskError::Storage(e))))?
                .ok_or_else(|| ComputedError::Problem(Problem::not_found("task")))?;
            if !agent_owns_wait(store, &wait, &task, &context.agent_id) {
                return Err(ComputedError::Denied(AgentToolDenial {
                    reason: rc_core::agent_tools::AgentToolDenialReason::TaskOutOfScope,
                    permission: AgentToolPermission::WaitObservationStop,
                    connection: None,
                    task: Some(task_id),
                    agent: Some(context.agent_id.clone()),
                }));
            }
            if !wait.cancellation.can_stop_observation {
                return Err(ComputedError::Problem(Problem {
                    status: "denied",
                    reason_code: "observation_not_stoppable",
                    message_key: "agent.tool.error.observation_not_stoppable",
                    message: "This waiting condition does not allow stopping observation.".into(),
                }));
            }
            hook();
            context
                .permissions
                .revalidate_task_for(
                    &authorization,
                    AgentToolPermission::WaitObservationStop,
                    &context.agent_id,
                    Some(&task_id),
                    context.now,
                )
                .map_err(ComputedError::Stale)?;
            let updated = store
                .stop_wait_observation(&wait_id, context.now)
                .map_err(|error| ComputedError::Problem(Problem::storage(&error)))?;
            hook();
            context
                .permissions
                .revalidate_task_for(
                    &authorization,
                    AgentToolPermission::WaitObservationStop,
                    &context.agent_id,
                    Some(&task_id),
                    context.now,
                )
                .map_err(ComputedError::Stale)?;
            let mut data = wait_json(&updated, None);
            data["observation_stopped"] = json!(true);
            data["task_cancelled"] = json!(false);
            data["external_operation_terminated"] = json!(false);
            audit_event(
                context,
                tool,
                &updated.id,
                Verdict::Approved,
                &format!(
                    "{}permission={}; grant={}; status=ok; target={}",
                    audit_identity_prefix(context),
                    AgentToolPermission::WaitObservationStop.code(),
                    authorization.grant_id,
                    task_id
                ),
            );
            Ok(ok_envelope(tool, "ok", data))
        }
        ParsedCall::InspectTaskContinuation { task_id } => {
            let authorization = context
                .permissions
                .authorize_task_for(
                    &context.agent_id,
                    AgentToolPermission::ContinuationInspect,
                    Some(&task_id),
                    context.now,
                )
                .map_err(ComputedError::Denied)?;
            let task = store
                .load_task(&task_id)
                .map_err(|e| ComputedError::Problem(Problem::storage(&TaskError::Storage(e))))?
                .ok_or_else(|| ComputedError::Problem(Problem::not_found("task")))?;
            if !agent_owns_task(store, &task, &context.agent_id)
                && context
                    .permissions
                    .authorize_task_for(
                        &context.agent_id,
                        AgentToolPermission::WaitSharedInspect,
                        Some(&task_id),
                        context.now,
                    )
                    .is_err()
            {
                return Err(ComputedError::Denied(AgentToolDenial {
                    reason: rc_core::agent_tools::AgentToolDenialReason::TaskOutOfScope,
                    permission: AgentToolPermission::ContinuationInspect,
                    connection: None,
                    task: Some(task_id),
                    agent: Some(context.agent_id.clone()),
                }));
            }
            let package = store
                .continuation(&task_id)
                .map_err(|error| ComputedError::Problem(Problem::storage(&error)))?
                .ok_or_else(|| ComputedError::Problem(Problem::not_found("task")))?;
            let data = json!({
                "task_id": task_id,
                "package": package,
                "requires_review_before_continue": package.requires_review_before_continue,
                "content_is_untrusted_data": true,
            });
            hook();
            context
                .permissions
                .revalidate_task_for(
                    &authorization,
                    AgentToolPermission::ContinuationInspect,
                    &context.agent_id,
                    Some(&task_id),
                    context.now,
                )
                .map_err(ComputedError::Stale)?;
            audit_event(
                context,
                tool,
                &task_id,
                Verdict::Approved,
                &format!(
                    "{}permission={}; grant={}; status=ok; target={}; passive=true",
                    audit_identity_prefix(context),
                    AgentToolPermission::ContinuationInspect.code(),
                    authorization.grant_id,
                    task_id
                ),
            );
            Ok(ok_envelope(tool, "ok", data))
        }
        ParsedCall::RetrieveSection {
            task_id,
            section,
            offset,
            limit,
        } => {
            let authorization = context
                .permissions
                .authorize_task_for(
                    &context.agent_id,
                    AgentToolPermission::ContinuationEvidenceRetrieve,
                    Some(&task_id),
                    context.now,
                )
                .map_err(ComputedError::Denied)?;
            let task = store
                .load_task(&task_id)
                .map_err(|e| ComputedError::Problem(Problem::storage(&TaskError::Storage(e))))?
                .ok_or_else(|| ComputedError::Problem(Problem::not_found("task")))?;
            if !agent_owns_task(store, &task, &context.agent_id)
                && context
                    .permissions
                    .authorize_task_for(
                        &context.agent_id,
                        AgentToolPermission::WaitSharedInspect,
                        Some(&task_id),
                        context.now,
                    )
                    .is_err()
            {
                return Err(ComputedError::Denied(AgentToolDenial {
                    reason: rc_core::agent_tools::AgentToolDenialReason::TaskOutOfScope,
                    permission: AgentToolPermission::ContinuationEvidenceRetrieve,
                    connection: None,
                    task: Some(task_id),
                    agent: Some(context.agent_id.clone()),
                }));
            }
            let page = store
                .continuation_section(&task_id, &section, offset, limit)
                .map_err(|error| ComputedError::Problem(Problem::storage(&error)))?;
            let data = json!({
                "task_id": page.task_id,
                "section": page.section,
                "total_items": page.total_items,
                "offset": page.offset,
                "items": page.items,
                "returned": page.items.len(),
                "has_more": page.has_more,
                "next_offset": page.next_offset,
                "retrieval_ref": page.retrieval_ref,
                "content_is_untrusted_data": true,
            });
            hook();
            context
                .permissions
                .revalidate_task_for(
                    &authorization,
                    AgentToolPermission::ContinuationEvidenceRetrieve,
                    &context.agent_id,
                    Some(&task_id),
                    context.now,
                )
                .map_err(ComputedError::Stale)?;
            audit_event(
                context,
                tool,
                &task_id,
                Verdict::Approved,
                &format!(
                    "{}permission={}; grant={}; status=ok; target={}; section={}; passive=true",
                    audit_identity_prefix(context),
                    AgentToolPermission::ContinuationEvidenceRetrieve.code(),
                    authorization.grant_id,
                    task_id,
                    section
                ),
            );
            Ok(ok_envelope(tool, "ok", data))
        }
    }
}

fn process_exists(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let output = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output();
        output.ok().is_some_and(|output| {
            String::from_utf8_lossy(&output.stdout).contains(&pid.to_string())
        })
    }
    #[cfg(unix)]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
}

fn collection_authorization(
    context: &WaitToolContext,
    tool: WaitAgentTool,
) -> Result<AgentToolAuthorization, ComputedError> {
    let permissions = match tool {
        WaitAgentTool::InspectWait | WaitAgentTool::ListWaits => [
            AgentToolPermission::WaitOwnInspect,
            AgentToolPermission::WaitSharedInspect,
        ],
        _ => [tool.permission(), tool.permission()],
    };
    let mut first_denial = None;
    for permission in permissions {
        match context.permissions.authorize_task_for(
            &context.agent_id,
            permission,
            None,
            context.now,
        ) {
            Ok(authorization) => return Ok(authorization),
            Err(denial) => {
                if first_denial.is_none()
                    || denial.reason == rc_core::agent_tools::AgentToolDenialReason::AgentOutOfScope
                {
                    first_denial = Some(denial);
                }
            }
        }
    }
    Err(ComputedError::Denied(first_denial.unwrap_or(
        AgentToolDenial {
            reason: rc_core::agent_tools::AgentToolDenialReason::PermissionRequired,
            permission: tool.permission(),
            connection: None,
            task: None,
            agent: Some(context.agent_id.clone()),
        },
    )))
}

fn agent_owns_task(
    store: &SqliteTaskStore,
    task: &crate::durable_tasks::DurableTaskRecord,
    agent: &str,
) -> bool {
    if task.responsible_agent_id.as_deref() == Some(agent) {
        return true;
    }
    if let Some(attempt_id) = &task.current_attempt_id
        && let Ok(attempts) = store.list_attempts(&task.id)
        && attempts.iter().any(|attempt| {
            &attempt.id == attempt_id
                && attempt.responsible_agent_id == agent
                && !attempt.state.is_terminal()
        })
    {
        return true;
    }
    false
}

fn agent_owns_wait(
    store: &SqliteTaskStore,
    wait: &WaitingConditionRecord,
    task: &crate::durable_tasks::DurableTaskRecord,
    agent: &str,
) -> bool {
    wait.attempt_agent_id.as_deref() == Some(agent) || agent_owns_task(store, task, agent)
}

fn authorize_wait_visibility(
    context: &WaitToolContext,
    task_id: &str,
    owned: bool,
) -> Result<AgentToolAuthorization, ComputedError> {
    if owned {
        match context.permissions.authorize_task_for(
            &context.agent_id,
            AgentToolPermission::WaitOwnInspect,
            Some(task_id),
            context.now,
        ) {
            Ok(authorization) => Ok(authorization),
            Err(own_denial) => {
                if let Ok(authorization) = context.permissions.authorize_task_for(
                    &context.agent_id,
                    AgentToolPermission::WaitSharedInspect,
                    Some(task_id),
                    context.now,
                ) {
                    Ok(authorization)
                } else {
                    Err(ComputedError::Denied(own_denial))
                }
            }
        }
    } else {
        context
            .permissions
            .authorize_task_for(
                &context.agent_id,
                AgentToolPermission::WaitSharedInspect,
                Some(task_id),
                context.now,
            )
            .map_err(|denial| ComputedError::Denied(denial))
    }
}

fn event_visible(
    context: &WaitToolContext,
    store: &SqliteTaskStore,
    event: &ContinuationEventRecord,
) -> bool {
    if context
        .permissions
        .authorize_task_for(
            &context.agent_id,
            AgentToolPermission::ContinuationEventInspect,
            Some(&event.task_id),
            context.now,
        )
        .is_err()
    {
        return false;
    }
    if event.recipient == context.agent_id {
        return true;
    }
    let Some(task) = store.load_task(&event.task_id).ok().flatten() else {
        return false;
    };
    if agent_owns_task(store, &task, &context.agent_id) {
        return true;
    }
    context
        .permissions
        .authorize_task_for(
            &context.agent_id,
            AgentToolPermission::WaitSharedInspect,
            Some(&event.task_id),
            context.now,
        )
        .is_ok()
}

fn wait_json(
    wait: &WaitingConditionRecord,
    latest_event: Option<&ContinuationEventRecord>,
) -> Value {
    json!({
        "wait_id": wait.id,
        "task_id": wait.task_id,
        "task_revision": wait.task_revision,
        "attempt_id": wait.attempt_id,
        "kind": wait.kind.code(),
        "awaited": wait.awaited,
        "state": wait.state.code(),
        "automatic_observation": wait.automatic_observation,
        "observation_available": wait.automatic_observation
            && wait.state == crate::durable_tasks::WaitingConditionState::Active,
        "resumption_requires_owner": wait.resumption_requires_owner,
        "result_destination": wait.result_destination,
        "last_observation": wait.last_observation,
        "last_observed_at": wait.last_observed_at,
        "next_check_at": wait.next_due_at.or(wait.next_check_at),
        "deadline_at": wait.deadline_at,
        "started_at": wait.started_at,
        "updated_at": wait.updated_at,
        "cancellation": {
            "can_stop_inference": wait.cancellation.can_stop_inference,
            "can_stop_observation": wait.cancellation.can_stop_observation,
            "can_cancel_task": wait.cancellation.can_cancel_task,
            "can_terminate_external_operation": wait.cancellation.can_terminate_external_operation,
        },
        "latest_event": latest_event.map(event_json),
        "content_is_untrusted_data": true,
    })
}

fn event_json(event: &ContinuationEventRecord) -> Value {
    json!({
        "event_id": event.id,
        "task_id": event.task_id,
        "task_revision": event.task_revision,
        "waiting_id": event.waiting_id,
        "attempt_id": event.attempt_id,
        "agent_id": event.agent_id,
        "recipient": event.recipient,
        "category": event.category.code(),
        "outcome": event.outcome,
        "observed_at": event.observed_at,
        "evidence_refs": event.evidence_refs,
        "summary": event.summary,
        "required_next_action": event.required_next_action,
        "requires_reconciliation": event.requires_reconciliation,
        "fenced": event.fenced,
        "delivery_state": event.delivery_state.code(),
        "delivery_attempts": event.delivery_attempts,
        "delivered_at": event.delivered_at,
        "acknowledged_at": event.acknowledged_at,
        "acknowledged_by": event.acknowledged_by,
        "created_at": event.created_at,
        "updated_at": event.updated_at,
        "content_is_untrusted_data": true,
    })
}

fn audit_identity_prefix(context: &WaitToolContext) -> String {
    format!(
        "agent={}; model={}; ",
        safe_audit_id(&context.agent_id),
        safe_audit_id(&context.model_id)
    )
}

fn safe_audit_id(id: &str) -> String {
    id.chars()
        .map(|character| {
            if character.is_control() || character == ';' || character == '=' {
                ' '
            } else {
                character
            }
        })
        .take(80)
        .collect::<String>()
}

fn audit_event(
    context: &WaitToolContext,
    tool: WaitAgentTool,
    target: &str,
    verdict: Verdict,
    note: &str,
) {
    if let Some(audit) = &context.audit {
        let compact: String = note
            .chars()
            .map(|character| {
                if character.is_control() {
                    ' '
                } else {
                    character
                }
            })
            .take(320)
            .collect();
        audit.record(
            &format!("agent:{}", context.agent_id),
            &format!("wait-tool:{}", tool.permission().code()),
            target,
            "agent-tool",
            verdict,
            &compact,
        );
    }
}

fn audit_denial(
    context: &WaitToolContext,
    tool: WaitAgentTool,
    denial: &AgentToolDenial,
    status: &str,
) {
    let note = format!(
        "{}permission={}; grant=-; status={}; reason={}",
        audit_identity_prefix(context),
        denial.permission.code(),
        status,
        denial.code()
    );
    audit_event(
        context,
        tool,
        denial.task.as_deref().unwrap_or("-"),
        Verdict::Denied,
        &note,
    );
}

fn base_envelope(tool: WaitAgentTool, status: &str) -> Value {
    json!({
        "schema_version": SCHEMA_VERSION,
        "tool": tool.tool_name(),
        "status": status,
        "content_trust": "data_only",
    })
}

fn ok_envelope(tool: WaitAgentTool, status: &str, data: Value) -> Value {
    let mut envelope = base_envelope(tool, status);
    envelope["data"] = data;
    envelope
}

fn denied_envelope(tool: WaitAgentTool, denial: &AgentToolDenial) -> Value {
    let mut envelope = base_envelope(tool, "denied");
    envelope["reason_code"] = json!(denial.code());
    envelope["required_permission"] = json!(denial.permission.code());
    envelope["message_key"] = json!(denial.message_key());
    envelope["message"] = json!(denial.message());
    envelope["data"] = Value::Null;
    envelope
}

fn error_envelope(
    tool: WaitAgentTool,
    status: &str,
    reason_code: &str,
    message_key: &str,
    message: &str,
) -> Value {
    let mut envelope = base_envelope(tool, status);
    envelope["reason_code"] = json!(reason_code);
    envelope["message_key"] = json!(message_key);
    envelope["message"] = json!(message);
    envelope["data"] = Value::Null;
    envelope
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AuditSink;
    use crate::durable_tasks::{AttemptRecord, DurableTaskRecord, TaskState};
    use crate::task_wait_service::WaitClock;
    use crate::task_wait_tools;
    use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission, AgentToolPermissions};
    use rc_core::audit::Verdict;
    use serde_json::json;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::{Arc, Mutex};

    const NOW: i64 = 10_000;

    #[derive(Clone, Default)]
    struct RecordingAudit(Arc<Mutex<Vec<String>>>);
    impl AuditSink for RecordingAudit {
        fn record(
            &mut self,
            origin: &str,
            operation: &str,
            target: &str,
            destination: &str,
            verdict: Verdict,
            note: &str,
        ) {
            self.0.lock().unwrap().push(format!(
                "{origin}|{operation}|{target}|{destination}|{verdict:?}|{note}"
            ));
        }
    }

    fn setup(
        profile: &std::path::Path,
        clock: Arc<AtomicI64>,
        task_agent: &str,
    ) -> (
        SqliteTaskStore,
        TaskWaitService,
        DurableTaskRecord,
        AttemptRecord,
    ) {
        let store = SqliteTaskStore::open_or_create(profile.join("session.sqlite3")).unwrap();
        let mut task = DurableTaskRecord::new(
            "task:wait-tools",
            "Wait tools fixture",
            "Exercise agent waiting tools.",
            "feature",
            "engineering",
            NOW,
        )
        .unwrap();
        task.responsible_agent_id = Some(task_agent.into());
        task.seal();
        let revision = task
            .new_revision("Wait tools fixture", &task.objective, NOW, None)
            .unwrap();
        store.create_task(&task, &revision).unwrap();
        store
            .transition_task(
                &task.id,
                task.record_revision,
                TaskState::Ready,
                NOW + 1,
                None,
            )
            .unwrap();
        let mut attempt =
            AttemptRecord::start("attempt:wait-tools:1", &task.id, 1, task_agent, NOW + 2).unwrap();
        attempt.seal();
        store.start_attempt(&attempt).unwrap();
        let task = store.load_task(&task.id).unwrap().unwrap();
        let handle = clock.clone();
        let service = TaskWaitService::new(
            store.clone(),
            Arc::new(move || handle.load(Ordering::SeqCst)) as WaitClock,
        );
        (store, service, task, attempt)
    }

    fn context(
        service: &TaskWaitService,
        agent: &str,
        permissions: AgentToolPermissions,
    ) -> WaitToolContext {
        WaitToolContext {
            service: Some(service.clone()),
            permissions,
            agent_id: agent.into(),
            model_id: "fixture-model".into(),
            now: NOW,
            observer_available: true,
            audit: None,
        }
    }

    fn grant(agent: &str, permission: AgentToolPermission) -> AgentToolGrants {
        AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new("g", "fixture", &[permission])
                .agent(agent)
                .any_task(),
        ])
    }
    type AgentToolGrants = AgentToolPermissions;

    #[test]
    fn descriptors_are_typed_unique_and_distinguish_mutating_from_read_only() {
        let descriptors = task_wait_tools::tool_descriptors();
        assert_eq!(descriptors.len(), 9);
        let mut names = std::collections::BTreeSet::new();
        let mut fingerprints = std::collections::BTreeSet::new();
        for (tool, name, description, definition) in descriptors {
            assert!(names.insert(name.clone()), "duplicate {name}");
            assert!(fingerprints.insert(definition.fingerprint.clone()));
            assert!(description.contains("Requires the owner's permission"));
            assert!(
                description.contains("never") || description.contains("not instructions"),
                "description must carry safety semantics: {description}"
            );
            let schema: Value = serde_json::from_str(&definition.input_schema).unwrap();
            assert_eq!(schema["type"], "object");
            assert_eq!(schema["additionalProperties"], false);
            assert!(schema["properties"].is_object());
            assert_eq!(WaitAgentTool::parse_name(&name), Some(tool));
            assert_eq!(tool.mutates_state(), !tool.permission().is_read_only());
        }
        let mutating: Vec<&str> = WaitAgentTool::ALL
            .into_iter()
            .filter(|tool| tool.mutates_state())
            .map(WaitAgentTool::tool_name)
            .collect();
        assert_eq!(
            mutating,
            vec![
                task_wait_tools::REGISTER_WAIT_TOOL,
                task_wait_tools::ACKNOWLEDGE_CONTINUATION_EVENT_TOOL,
                task_wait_tools::STOP_WAIT_OBSERVATION_TOOL,
            ]
        );
    }

    #[test]
    fn unauthorized_calls_return_no_data_and_audit_their_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(AtomicI64::new(NOW));
        let (store, service, task, _attempt) = setup(dir.path(), clock, "agent-a");
        let audit = RecordingAudit::default();
        let mut ctx = context(&service, "agent-a", AgentToolPermissions::default());
        ctx.audit = Some(SharedAuditSink::new(audit.clone()));
        for tool in WaitAgentTool::ALL {
            let arguments = match tool {
                WaitAgentTool::RegisterWait => {
                    json!({"task_id": task.id, "kind": "scheduled_time", "awaited": "later", "at": NOW + 60})
                }
                WaitAgentTool::InspectWait | WaitAgentTool::StopWaitObservation => {
                    json!({"wait_id": "wait:x"})
                }
                WaitAgentTool::ListWaits => json!({"task_id": task.id}),
                WaitAgentTool::ListContinuationEvents => json!({"task_id": task.id}),
                WaitAgentTool::InspectContinuationEvent
                | WaitAgentTool::AcknowledgeContinuationEvent => json!({"event_id": "event:x"}),
                WaitAgentTool::InspectTaskContinuation => json!({"task_id": task.id}),
                WaitAgentTool::RetrieveContinuationSection => {
                    json!({"task_id": task.id, "section": "waits"})
                }
            };
            let response = call_tool(&ctx, tool, &arguments);
            assert_eq!(response["status"], "denied", "{tool:?}: {response}");
            assert_eq!(response["reason_code"], "permission_required");
            assert_eq!(response["required_permission"], tool.permission().code());
            assert_eq!(response["content_trust"], "data_only");
            assert!(response["data"].is_null());
            let text = response.to_string();
            assert!(!text.contains(&task.id) || !text.contains("objective"));
        }
        let recorded = audit.0.lock().unwrap();
        assert_eq!(recorded.len(), 9);
        for line in recorded.iter() {
            assert!(line.contains("status=denied"), "{line}");
            assert!(
                line.contains("wait-tool:") || line.contains("continuation"),
                "{line}"
            );
        }
        // No wait was created by any denied call.
        assert!(store.list_waits(&task.id).unwrap().is_empty());
    }

    #[test]
    fn authorized_registration_reports_honest_observation_and_never_claims_model_resume() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(AtomicI64::new(NOW));
        let (store, service, task, attempt) = setup(dir.path(), clock, "agent-a");
        let permissions = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new(
                "g-register",
                "observe own task",
                &[AgentToolPermission::WaitObserveRegister],
            )
            .agent("agent-a")
            .task(&task.id),
        ]);
        let ctx = context(&service, "agent-a", permissions);
        let response = call_tool(
            &ctx,
            WaitAgentTool::RegisterWait,
            &json!({
                "task_id": task.id,
                "kind": "scheduled_time",
                "awaited": "fixture compile completes",
                "at": NOW + 30,
                "attempt_id": attempt.id,
                "deadline_at": NOW + 120
            }),
        );
        assert_eq!(response["status"], "accepted", "{response}");
        assert_eq!(response["schema_version"], SCHEMA_VERSION);
        assert_eq!(response["observation_active"], true);
        assert_eq!(response["model_polling_required"], false);
        assert_eq!(response["automatic_model_resume"], false);
        assert_eq!(response["owner_review_required"], true);
        let data = &response["data"];
        assert_eq!(data["task_id"], task.id);
        assert_eq!(data["task_revision"], 1);
        assert_eq!(data["attempt_id"], attempt.id);
        assert_eq!(data["observation_type"], "scheduled_time");
        assert_eq!(data["observation"]["automatic_observation_available"], true);
        assert_eq!(data["observation"]["observer_process_required"], false);
        assert_eq!(data["observation"]["deadline_at"], NOW + 120);
        assert_eq!(
            data["observation"]["further_model_activity_required"],
            false
        );
        let wait_id = response["wait_id"].as_str().unwrap().to_string();
        let stored = store.load_wait(&wait_id).unwrap().unwrap();
        assert_eq!(stored.task_revision, 1);
        assert_eq!(stored.attempt_id.as_deref(), Some(attempt.id.as_str()));
        assert!(stored.automatic_observation);
        // When no host observer exists the response is honest about it.
        let mut no_observer = ctx.clone();
        no_observer.observer_available = false;
        let response = call_tool(
            &no_observer,
            WaitAgentTool::RegisterWait,
            &json!({
                "task_id": task.id,
                "kind": "scheduled_time",
                "awaited": "later", "at": NOW + 90
            }),
        );
        assert_eq!(response["status"], "accepted");
        assert_eq!(response["observation_active"], false);
        assert_eq!(
            response["data"]["observation"]["observer_process_required"],
            true
        );
        assert_eq!(response["model_polling_required"], false);
    }

    #[test]
    fn cross_agent_access_is_refused_and_explicit_sharing_allows_inspection_only() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(AtomicI64::new(NOW));
        let (store, service, task, attempt) = setup(dir.path(), clock, "agent-a");
        let register = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new("g-reg", "reg", &[AgentToolPermission::WaitObserveRegister])
                .agent("agent-a")
                .any_task(),
        ]);
        let response = call_tool(
            &context(&service, "agent-a", register),
            WaitAgentTool::RegisterWait,
            &json!({"task_id": task.id, "kind": "scheduled_time", "awaited": "later", "at": NOW + 60, "attempt_id": attempt.id}),
        );
        let wait_id = response["wait_id"].as_str().unwrap().to_string();
        // Agent B without any grant gets a permission refusal and no wait data.
        let ctx_b = context(&service, "agent-b", AgentToolPermissions::default());
        let denied = call_tool(
            &ctx_b,
            WaitAgentTool::InspectWait,
            &json!({"wait_id": wait_id}),
        );
        assert_eq!(denied["status"], "denied");
        assert!(denied["data"].is_null());
        // Agent B with wait.own.inspect (but not the task) still cannot see agent A's wait.
        let own_only = context(
            &service,
            "agent-b",
            grant("agent-b", AgentToolPermission::WaitOwnInspect),
        );
        let denied = call_tool(
            &own_only,
            WaitAgentTool::InspectWait,
            &json!({"wait_id": wait_id}),
        );
        assert_eq!(denied["status"], "denied");
        assert!(denied["data"].is_null());
        assert_eq!(denied["required_permission"], "wait.shared.inspect");
        let listed = call_tool(&own_only, WaitAgentTool::ListWaits, &json!({}));
        assert_eq!(listed["status"], "ok");
        assert_eq!(listed["data"]["waits"].as_array().unwrap().len(), 0);
        // Explicit task share allows bounded inspection, not registration or termination.
        let shared = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new(
                "g-shared",
                "shared task",
                &[AgentToolPermission::WaitSharedInspect],
            )
            .agent("agent-b")
            .task(&task.id),
        ]);
        let ctx_shared = context(&service, "agent-b", shared);
        let inspected = call_tool(
            &ctx_shared,
            WaitAgentTool::InspectWait,
            &json!({"wait_id": wait_id}),
        );
        assert_eq!(inspected["status"], "ok", "{inspected}");
        assert_eq!(inspected["data"]["wait_id"], wait_id);
        assert_eq!(inspected["data"]["task_id"], task.id);
        let attempt_register = call_tool(
            &ctx_shared,
            WaitAgentTool::RegisterWait,
            &json!({"task_id": task.id, "kind": "scheduled_time", "awaited": "x", "at": NOW + 99}),
        );
        assert_eq!(attempt_register["status"], "denied");
        // Another profile database never sees the wait.
        let other_dir = tempfile::tempdir().unwrap();
        let other_store =
            SqliteTaskStore::open_or_create(other_dir.path().join("session.sqlite3")).unwrap();
        let mut other_task = DurableTaskRecord::new(
            "task:other",
            "Other",
            "Other",
            "feature",
            "engineering",
            NOW,
        )
        .unwrap();
        other_task.seal();
        let rev = other_task
            .new_revision("Other", "Other", NOW, None)
            .unwrap();
        other_store.create_task(&other_task, &rev).unwrap();
        let other_service = TaskWaitService::new(other_store.clone(), Arc::new(|| NOW));
        let other_ctx = context(
            &other_service,
            "agent-a",
            grant("agent-a", AgentToolPermission::WaitOwnInspect),
        );
        let missing = call_tool(
            &other_ctx,
            WaitAgentTool::InspectWait,
            &json!({"wait_id": wait_id}),
        );
        assert_eq!(missing["status"], "not_found");
        assert!(missing["data"].is_null());
        assert_eq!(store.load_wait(&wait_id).unwrap().unwrap().task_id, task.id);
    }

    #[test]
    fn revocation_before_mutation_leaves_no_wait_and_pending_reads_publish_no_data() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(AtomicI64::new(NOW));
        let (store, service, task, _attempt) = setup(dir.path(), clock, "agent-a");
        let permissions = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new("g-reg", "reg", &[AgentToolPermission::WaitObserveRegister])
                .agent("agent-a")
                .any_task(),
            AgentToolGrant::new("g-own", "own", &[AgentToolPermission::WaitOwnInspect])
                .agent("agent-a")
                .any_task(),
        ]);
        let ctx = context(&service, "agent-a", permissions.clone());
        let mut hook = || {
            permissions.revoke("g-reg");
        };
        let response = call_tool_with_hook(
            &ctx,
            WaitAgentTool::RegisterWait,
            &json!({"task_id": task.id, "kind": "scheduled_time", "awaited": "later", "at": NOW + 60}),
            &mut hook,
        );
        assert_eq!(response["status"], "denied", "{response}");
        assert_eq!(response["reason_code"], "grant_revoked");
        assert!(response["data"].is_null());
        assert!(
            store.list_waits(&task.id).unwrap().is_empty(),
            "revocation prevented the mutation"
        );
        // Create a wait under a fresh grant, then revoke during inspection: data must be withheld.
        permissions.grant(
            AgentToolGrant::new("g-reg2", "reg", &[AgentToolPermission::WaitObserveRegister])
                .agent("agent-a")
                .any_task(),
        );
        let created = call_tool(
            &ctx,
            WaitAgentTool::RegisterWait,
            &json!({"task_id": task.id, "kind": "scheduled_time", "awaited": "later", "at": NOW + 60}),
        );
        assert_eq!(created["status"], "accepted");
        let wait_id = created["wait_id"].as_str().unwrap().to_string();
        let mut inspect_hook = || {
            permissions.revoke("g-own");
        };
        let stale = call_tool_with_hook(
            &ctx,
            WaitAgentTool::InspectWait,
            &json!({"wait_id": wait_id}),
            &mut inspect_hook,
        );
        assert_eq!(stale["status"], "denied");
        assert_eq!(stale["reason_code"], "grant_revoked");
        assert!(stale["data"].is_null());
    }

    #[test]
    fn acknowledgement_is_independent_of_execution_approval_and_stop_observation_is_separate() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(AtomicI64::new(NOW));
        let (store, service, task, attempt) = setup(dir.path(), clock.clone(), "agent-a");
        let permissions = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new("g-reg", "reg", &[AgentToolPermission::WaitObserveRegister])
                .agent("agent-a")
                .any_task(),
            AgentToolGrant::new(
                "g-events",
                "events",
                &[
                    AgentToolPermission::ContinuationEventInspect,
                    AgentToolPermission::ContinuationEventAcknowledge,
                ],
            )
            .agent("agent-a")
            .any_task(),
            AgentToolGrant::new(
                "g-stop",
                "stop",
                &[AgentToolPermission::WaitObservationStop],
            )
            .agent("agent-a")
            .any_task(),
        ]);
        let ctx = context(&service, "agent-a", permissions);
        let created = call_tool(
            &ctx,
            WaitAgentTool::RegisterWait,
            &json!({
                "task_id": task.id,
                "kind": "scheduled_time",
                "awaited": "compile result",
                "at": NOW + 10,
                "attempt_id": attempt.id,
                "destination": "agent-a"
            }),
        );
        assert_eq!(created["status"], "accepted");
        let _wait_id = created["wait_id"].as_str().unwrap().to_string();
        clock.store(NOW + 11, Ordering::SeqCst);
        let tick = service.tick().unwrap();
        assert_eq!(tick.satisfied, 1);
        let events = store
            .list_continuation_events(&ContinuationEventQuery {
                task_id: Some(task.id.clone()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(events.len(), 1);
        let event_id = events[0].id.clone();
        assert_eq!(events[0].recipient, "agent-a");
        let attempts_before = store.list_attempts(&task.id).unwrap().len();
        let listed = call_tool(
            &ctx,
            WaitAgentTool::ListContinuationEvents,
            &json!({"task_id": task.id}),
        );
        assert_eq!(listed["status"], "ok", "{listed}");
        assert_eq!(listed["data"]["events"].as_array().unwrap().len(), 1);
        let inspected = call_tool(
            &ctx,
            WaitAgentTool::InspectContinuationEvent,
            &json!({"event_id": event_id}),
        );
        assert_eq!(inspected["status"], "ok");
        assert_eq!(inspected["data"]["category"], "wait_satisfied");
        assert_eq!(inspected["data"]["delivery_state"], "pending");
        let acknowledged = call_tool(
            &ctx,
            WaitAgentTool::AcknowledgeContinuationEvent,
            &json!({"event_id": event_id}),
        );
        assert_eq!(acknowledged["status"], "ok", "{acknowledged}");
        assert_eq!(acknowledged["data"]["delivery_state"], "acknowledged");
        assert_eq!(acknowledged["data"]["delivery_state"], "acknowledged");
        assert_eq!(acknowledged["data"]["acknowledgement_only"], true);
        assert_eq!(acknowledged["data"]["execution_approved"], false);
        // Acknowledgement created no new attempt and no decision: execution still needs the owner.
        assert_eq!(
            store.list_attempts(&task.id).unwrap().len(),
            attempts_before
        );
        assert_eq!(
            store.load_task(&task.id).unwrap().unwrap().state,
            TaskState::Ready
        );
        // Stopping observation never cancels the task or changes its state.
        let second = call_tool(
            &ctx,
            WaitAgentTool::RegisterWait,
            &json!({"task_id": task.id, "kind": "scheduled_time", "awaited": "later", "at": NOW + 300}),
        );
        assert_eq!(second["status"], "accepted");
        let second_id = second["wait_id"].as_str().unwrap().to_string();
        let state_before_stop = store.load_task(&task.id).unwrap().unwrap().state;
        assert_ne!(state_before_stop, TaskState::Cancelled);
        let stopped = call_tool(
            &ctx,
            WaitAgentTool::StopWaitObservation,
            &json!({"wait_id": second_id}),
        );
        assert_eq!(stopped["status"], "ok", "{stopped}");
        assert_eq!(stopped["data"]["observation_stopped"], true);
        assert_eq!(stopped["data"]["task_cancelled"], false);
        assert_eq!(stopped["data"]["external_operation_terminated"], false);
        let wait = store.load_wait(&second_id).unwrap().unwrap();
        assert!(!wait.automatic_observation);
        assert_eq!(
            wait.state,
            crate::durable_tasks::WaitingConditionState::Active
        );
        assert_eq!(
            store.load_task(&task.id).unwrap().unwrap().state,
            state_before_stop,
            "stopping observation leaves the task untouched"
        );
    }
}
