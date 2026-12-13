//! Broker tests: the whole point is what does **not** happen.

use super::*;
use std::sync::Mutex;

/// A transport that records every call it is asked to make.
struct RecordingTransport {
    calls: Mutex<Vec<(String, String, Value)>>,
    answer: Result<Value, String>,
}

impl RecordingTransport {
    fn answering(result: Value) -> RecordingTransport {
        RecordingTransport {
            calls: Mutex::new(Vec::new()),
            answer: Ok(result),
        }
    }

    fn failing(error: &str) -> RecordingTransport {
        RecordingTransport {
            calls: Mutex::new(Vec::new()),
            answer: Err(error.to_string()),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

impl ToolTransport for RecordingTransport {
    fn call(&self, server: &str, tool: &str, arguments: &Value) -> Result<Value, String> {
        self.calls
            .lock()
            .unwrap()
            .push((server.to_string(), tool.to_string(), arguments.clone()));
        self.answer.clone()
    }
}

fn audit(dir: &tempfile::TempDir) -> AuditLog {
    AuditLog::new(dir.path().join("audit.log"), true)
}

/// A policy that lets the owner do things on this machine, as the app builds it.
fn permissive() -> Policy {
    let mut policy = Policy::for_user_profile(None);
    policy.approve_for_session(Operation::Execute);
    policy.approve_for_session(Operation::Network);
    policy
}

fn read_call() -> ToolCallRequest {
    ToolCallRequest {
        danger: Some(Danger::ReadOnly),
        trust: ToolTrust::Allow,
        ..ToolCallRequest::new(
            "call-1",
            "files",
            "list_dir",
            serde_json::json!({"path": "/"}),
        )
    }
}

fn mutating_call() -> ToolCallRequest {
    ToolCallRequest {
        danger: Some(Danger::Mutating),
        ..read_call()
    }
}

#[test]
fn a_scope_approved_for_the_task_is_not_asked_again() {
    // TR.3's reusable grant: the owner approves one exact target — here the lookups for one app —
    // and the same request stops asking. The scope is the one the tool itself produced, so a
    // different app, and a definition whose fingerprint changed, still reach the question.
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let request = ToolCallRequest {
        danger: Some(Danger::ReadOnly),
        trust: ToolTrust::Allow,
        ..ToolCallRequest::new(
            "craft-lookup",
            "craft",
            "craft_find_tools",
            serde_json::json!({"app": "pdfcraft", "query": "OCR"}),
        )
    };
    let scope = request.gateway_scope().unwrap().unwrap();
    assert_eq!(scope, "pdfcraft");

    // Nothing approved: it asks.
    assert!(matches!(
        broker.call(&permissive(), &mut log, &request, 1_795_780_800),
        ToolOutcome::NeedsApproval { .. }
    ));

    // The owner approves this exact scope for the task; the same call now runs without a question.
    let mut policy = permissive();
    policy.approve_scope_for_session("craft", &scope);
    let outcome = broker.call(&policy, &mut log, &request, 1_795_780_800);
    let ToolOutcome::Ran { receipt, .. } = outcome else {
        panic!("an approved scope must run, got {outcome:?}");
    };
    assert_eq!(broker.transport().call_count(), 1);
    assert_eq!(receipt.verdict, rc_core::audit::Verdict::Approved);

    // Another *gateway* is another decision even for the exact same target: two configured
    // gateways are two peers, and the question a person answered named one of them.
    let elsewhere = ToolCallRequest {
        danger: Some(Danger::ReadOnly),
        trust: ToolTrust::Allow,
        ..ToolCallRequest::new(
            "craft-scratch-lookup",
            "craft-scratch",
            "craft_find_tools",
            serde_json::json!({"app": "pdfcraft", "query": "OCR"}),
        )
    };
    assert_eq!(
        elsewhere.gateway_scope().unwrap().as_deref(),
        Some(scope.as_str()),
        "the target string is identical; only the peer differs"
    );
    assert!(
        matches!(
            broker.call(&policy, &mut log, &elsewhere, 1_795_780_800),
            ToolOutcome::NeedsApproval { .. }
        ),
        "an approval for one gateway must not answer for another"
    );
    assert_eq!(
        broker.transport().call_count(),
        1,
        "and nothing was sent to the other gateway"
    );

    // Another app is another decision, and so is another tool of the same app.
    for (tool, arguments) in [
        (
            "craft_find_tools",
            serde_json::json!({"app": "figcraft", "query": "OCR"}),
        ),
        (
            "craft_describe_tool",
            serde_json::json!({"app": "pdfcraft", "tool": "recognize"}),
        ),
    ] {
        let request = ToolCallRequest {
            danger: Some(Danger::ReadOnly),
            trust: ToolTrust::Allow,
            ..ToolCallRequest::new("craft-other", "craft", tool, arguments)
        };
        assert!(
            matches!(
                broker.call(&policy, &mut log, &request, 1_795_780_800),
                ToolOutcome::NeedsApproval { .. }
            ),
            "a scope approval must not widen to a neighbour: {tool}"
        );
    }

    // The definition case, which is the one that matters: approve `app/tool@fingerprint`, then hand
    // the same app and tool a definition whose schema changed. The fingerprint moves with it, so
    // the call is a different decision and asks.
    let definition = |schema: serde_json::Value| {
        serde_json::json!({
            "name": "recognize",
            "description": "does something",
            "inputSchema": schema,
            "annotations": {"readOnlyHint": true},
        })
    };
    let reviewed = rc_core::mcptools::craft::NestedTarget::review(
        "pdfcraft",
        "recognize",
        &definition(
            serde_json::json!({"type": "object", "properties": {"page": {"type": "integer"}}}),
        ),
    )
    .unwrap();
    let mut policy = permissive();
    policy.approve_scope_for_session("craft", reviewed.scope());
    let nested = |target: rc_core::mcptools::craft::NestedTarget| ToolCallRequest {
        danger: Some(Danger::ReadOnly),
        trust: ToolTrust::Allow,
        nested: Some(rc_core::mcptools::craft::NestedCall::direct(target)),
        ..ToolCallRequest::new(
            "craft-nested",
            "craft",
            "craft_call_tool",
            serde_json::json!({"app": "pdfcraft", "tool": "recognize", "arguments": {"page": 1}}),
        )
    };
    assert!(
        matches!(
            broker.call(&policy, &mut log, &nested(reviewed.clone()), 1_795_780_800),
            ToolOutcome::Ran { .. }
        ),
        "the exact definition the owner approved runs"
    );
    let changed = rc_core::mcptools::craft::NestedTarget::review(
        "pdfcraft",
        "recognize",
        &definition(
            serde_json::json!({"type": "object", "properties": {"page": {"type": "integer"}, "dpi": {"type": "integer"}}}),
        ),
    )
    .unwrap();
    assert_ne!(
        changed.scope(),
        reviewed.scope(),
        "a changed schema moves the scope"
    );
    assert!(
        matches!(
            broker.call(&policy, &mut log, &nested(changed), 1_795_780_800),
            ToolOutcome::NeedsApproval { .. }
        ),
        "a definition that changed is asked about again"
    );
}

#[test]
fn craft_discovery_with_standing_trust_still_asks_to_start_the_named_app() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let request = ToolCallRequest {
        danger: Some(Danger::ReadOnly),
        trust: ToolTrust::Allow,
        ..ToolCallRequest::new(
            "craft-lookup",
            "craft",
            "craft_find_tools",
            serde_json::json!({"app": "pdfcraft", "query": "OCR"}),
        )
    };
    let outcome = broker.call(&permissive(), &mut log, &request, 1_795_780_800);
    let ToolOutcome::NeedsApproval { question, receipt } = outcome else {
        panic!("Craft discovery may launch an app, got {outcome:?}");
    };
    assert!(question.contains("pdfcraft"), "{question}");
    assert_eq!(receipt.checked, [Operation::Execute]);
    assert_eq!(broker.transport().call_count(), 0);

    let approved = ToolCallRequest {
        approved_once: true,
        ..request
    };
    assert!(
        broker
            .call(&permissive(), &mut log, &approved, 1_795_780_800)
            .called()
    );
    assert_eq!(broker.transport().call_count(), 1);
    assert_eq!(
        broker.transport().calls.lock().unwrap()[0].2,
        approved.arguments
    );
    let events = log.read();
    let scope = rc_core::transaction::hash_bytes(b"pdfcraft");
    assert!(events[0].note.contains(&scope));
    assert!(events[1].note.contains(&scope));
    assert_eq!(events[2].note, "transport-returned");
}

#[test]
fn a_description_says_that_what_it_describes_needs_its_own_approval() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let describe = ToolCallRequest::new(
        "craft-describe",
        "craft",
        "craft_describe_tool",
        serde_json::json!({"app": "pdfcraft", "tool": "recognize"}),
    );
    let ToolOutcome::NeedsApproval { question, .. } =
        broker.call(&permissive(), &mut log, &describe, 0)
    else {
        panic!("a description asks");
    };
    // A person approving a description has to know that it makes a call possible.
    assert!(question.contains("pdfcraft/recognize"), "{question}");
    assert!(question.contains("needs its own approval"), "{question}");

    let find = ToolCallRequest::new(
        "craft-find",
        "craft",
        "craft_find_tools",
        serde_json::json!({"app": "pdfcraft", "query": "OCR"}),
    );
    let ToolOutcome::NeedsApproval { question, .. } =
        broker.call(&permissive(), &mut log, &find, 0)
    else {
        panic!("a search asks");
    };
    assert!(question.contains("pdfcraft"), "{question}");
    assert!(
        !question.contains("needs its own approval"),
        "a search describes nothing that could run: {question}"
    );
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn craft_fanout_and_unbound_nested_dispatch_are_denied_before_the_transport() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    for (tool, arguments) in [
        ("craft_find_tools", serde_json::json!({"query": "OCR"})),
        (
            "craft_describe_tool",
            serde_json::json!({"app": "  ", "tool": "recognize"}),
        ),
        (
            "craft_call_tool",
            serde_json::json!({"app": "pdfcraft", "tool": "recognize", "arguments": {}}),
        ),
    ] {
        let request = ToolCallRequest {
            danger: Some(Danger::ReadOnly),
            trust: ToolTrust::Allow,
            approved_once: true,
            ..ToolCallRequest::new("craft-unresolved", "craft", tool, arguments)
        };
        assert!(
            matches!(
                broker.call(&permissive(), &mut log, &request, 1_795_780_800),
                ToolOutcome::Denied { .. }
            ),
            "{tool}"
        );
    }
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn craft_lookup_with_once_approval_still_obeys_policy_and_an_explicit_deny() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let mut request = ToolCallRequest {
        danger: Some(Danger::ReadOnly),
        trust: ToolTrust::Allow,
        approved_once: true,
        ..ToolCallRequest::new(
            "craft-lookup",
            "craft",
            "craft_describe_tool",
            serde_json::json!({"app": "pdfcraft", "tool": "pdf.info"}),
        )
    };
    assert!(matches!(
        broker.call(&Policy::restrictive(), &mut log, &request, 1_795_780_800),
        ToolOutcome::Denied { .. }
    ));
    request.trust = ToolTrust::Deny;
    assert!(matches!(
        broker.call(&permissive(), &mut log, &request, 1_795_780_800),
        ToolOutcome::Denied { .. }
    ));
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn a_permitted_read_tool_runs_and_returns_a_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!(["a.txt"])));
    let outcome = broker.call(&permissive(), &mut log, &read_call(), 1_795_780_800);
    let ToolOutcome::Ran { result, receipt } = outcome else {
        panic!("a read-only tool the owner allowed runs, got {outcome:?}");
    };
    assert_eq!(result, serde_json::json!(["a.txt"]));
    assert_eq!(receipt.request_id, "call-1");
    assert_eq!(receipt.server, "files");
    assert_eq!(receipt.tool, "list_dir");
    assert!(
        receipt.checked.is_empty(),
        "a read-only local tool implies no operation"
    );
    assert!(receipt.called);
    assert_eq!(receipt.verdict, Verdict::Approved);
    assert_eq!(broker.transport().call_count(), 1);
    let text = std::fs::read_to_string(log.path()).unwrap();
    assert!(
        text.contains("list_dir"),
        "the decision is in the audit log: {text}"
    );
}

#[test]
fn the_asking_model_is_named_in_the_question_and_the_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    // A question the owner reads has to say who is asking.
    let asked = ToolCallRequest {
        model: "tiny:1b".into(),
        ..mutating_call()
    };
    let ToolOutcome::Ran { receipt, .. } = broker.call(&permissive(), &mut log, &asked, 0) else {
        panic!("the user profile may execute with the owner's tool permission");
    };
    assert_eq!(receipt.model, "tiny:1b");
    // Under the sandbox the same call is denied: asking would imply approval could widen it.
    let outcome = broker.call(&Policy::restrictive(), &mut log, &asked, 0);
    let ToolOutcome::Denied { denial, .. } = outcome else {
        panic!("the sandbox refuses, got {outcome:?}");
    };
    assert!(denial.message.contains("tiny:1b"), "{denial:?}");
    assert!(denial.message.contains("files/list_dir"), "{denial:?}");
    let events = log.read();
    assert_eq!(events.len(), 3);
    assert!(events.iter().all(|event| event.origin == "agent:tiny:1b"));
}

#[test]
fn a_tool_the_owner_refused_performs_no_call() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let refused = ToolCallRequest {
        trust: ToolTrust::Deny,
        ..mutating_call()
    };
    let outcome = broker.call(&permissive(), &mut log, &refused, 0);
    let ToolOutcome::Denied { denial, receipt } = outcome else {
        panic!("a refused tool is denied, got {outcome:?}");
    };
    assert!(
        denial.message.contains("files/list_dir"),
        "{}",
        denial.message
    );
    assert!(!receipt.called);
    assert_eq!(
        broker.transport().call_count(),
        0,
        "nothing may reach the server"
    );
}

#[test]
fn a_tool_the_owner_wants_to_be_asked_about_never_calls_before_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let asked = ToolCallRequest {
        trust: ToolTrust::Ask,
        ..mutating_call()
    };
    let outcome = broker.call(&permissive(), &mut log, &asked, 0);
    let ToolOutcome::NeedsApproval { question, receipt } = outcome else {
        panic!("an ask asks, got {outcome:?}");
    };
    assert!(question.contains("files/list_dir"), "{question}");
    assert!(!receipt.called);
    assert_eq!(receipt.verdict, Verdict::NeedsApproval);
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn a_tool_nobody_answered_for_asks_instead_of_running() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    // `ToolCallRequest::new` is exactly the case of a model naming a tool the catalogue has never
    // seen: it asks, and it does not run.
    let outcome = broker.call(
        &permissive(),
        &mut log,
        &ToolCallRequest::new("c", "srv", "new_tool", serde_json::json!({})),
        0,
    );
    assert!(matches!(outcome, ToolOutcome::NeedsApproval { .. }));
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn the_owner_permission_covers_the_operations_the_tool_implies() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(
        serde_json::json!({"ok": true}),
    ));
    let outcome = broker.call(&permissive(), &mut log, &mutating_call(), 0);
    let ToolOutcome::Ran { receipt, .. } = outcome else {
        panic!("an allowed mutating tool runs, got {outcome:?}");
    };
    assert_eq!(receipt.checked, vec![Operation::Execute]);
    assert!(receipt.called);
}

#[test]
fn the_sandbox_profile_never_runs_a_mutating_tool_on_a_tool_permission() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    // The sandbox profile shares a workspace and nothing else; a tool permission recorded under a
    // wider profile cannot be talked into execution there.
    let outcome = broker.call(&Policy::restrictive(), &mut log, &mutating_call(), 0);
    let ToolOutcome::Denied { denial, receipt } = outcome else {
        panic!("the sandbox denies instead of asking, got {outcome:?}");
    };
    assert_eq!(denial.reason, rc_core::policy::DenialReason::ProfileTooLow);
    assert!(denial.message.contains("sandbox"), "{denial:?}");
    assert!(
        denial.message.contains("agent.op.execute"),
        "the operation is named: {denial:?}"
    );
    assert!(!receipt.called);
    assert_eq!(broker.transport().call_count(), 0);
    // A read-only tool implies no operation at all, so it is not gated by the same rule.
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let outcome = broker.call(&Policy::restrictive(), &mut log, &read_call(), 0);
    assert!(
        outcome.called(),
        "a read-only tool has nothing to approve: {outcome:?}"
    );
}

#[test]
fn a_profile_ceiling_denies_even_before_a_tool_approval() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let remote = ToolCallRequest {
        reaches_network: true,
        trust: ToolTrust::Ask,
        ..read_call()
    };
    let outcome = broker.call(&Policy::restrictive(), &mut log, &remote, 0);
    assert!(matches!(outcome, ToolOutcome::Denied { .. }));
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn a_tool_reaching_the_network_also_needs_the_network_operation() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let remote = ToolCallRequest {
        reaches_network: true,
        ..read_call()
    };
    let outcome = broker.call(&permissive(), &mut log, &remote, 0);
    let ToolOutcome::Ran { receipt, .. } = outcome else {
        panic!("the owner allowed network access, got {outcome:?}");
    };
    assert_eq!(
        receipt.checked,
        vec![Operation::Network],
        "a read-only tool on another machine still reaches the network"
    );
    // The sandbox profile does not offer network access, so the same call is stopped.
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let outcome = broker.call(&Policy::restrictive(), &mut log, &remote, 0);
    assert!(
        !outcome.called(),
        "no network access means no call: {outcome:?}"
    );
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn an_unknown_danger_is_never_read_as_harmless() {
    assert_eq!(
        operations_for(None, false),
        operations_for(Some(Danger::Unknown), false)
    );
    // `Unknown` is treated exactly like `Destructive`, never like `ReadOnly`.
    assert_eq!(
        operations_for(Some(Danger::Unknown), false),
        operations_for(Some(Danger::Destructive), false)
    );
    assert!(operations_for(Some(Danger::ReadOnly), false).is_empty());
    assert_eq!(
        operations_for(Some(Danger::ReadOnly), true),
        vec![Operation::Network]
    );
}

#[test]
fn a_failing_transport_says_the_call_was_attempted() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::failing("the server went away"));
    let outcome = broker.call(&permissive(), &mut log, &read_call(), 0);
    let ToolOutcome::Failed { error, receipt } = outcome else {
        panic!("a transport failure is reported, got {outcome:?}");
    };
    assert!(error.contains("went away"), "{error}");
    assert!(
        receipt.called,
        "the receipt records the attempt to use the transport"
    );
    assert_eq!(broker.transport().call_count(), 1);
    let events = log.read();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].operation, "tool:list_dir");
    assert_eq!(events[1].operation, "tool-result:list_dir");
    assert_eq!(events[1].target, events[0].target);
    assert_eq!(events[1].destination, events[0].destination);
    assert_eq!(events[1].origin, events[0].origin);
    assert_eq!(events[1].verdict, events[0].verdict);
    assert_eq!(events[1].note, "transport-error-effect-unknown");
    assert!(rc_core::audit::verify(log.path()).is_intact());
}

#[test]
fn result_audit_does_not_copy_tool_payloads_or_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::failing("secret-error-fixture"));
    let request = ToolCallRequest {
        arguments: serde_json::json!({"password": "secret-argument-fixture"}),
        ..read_call()
    };
    broker.call(&permissive(), &mut log, &request, 0);
    let broker = ToolBroker::new(RecordingTransport::answering(
        serde_json::json!({"password": "secret-result-fixture"}),
    ));
    broker.call(&permissive(), &mut log, &request, 0);
    let contents = std::fs::read_to_string(log.path()).unwrap();
    assert!(!contents.contains("secret-"));
    assert_eq!(log.read().len(), 4);
}

#[test]
fn outcome_events_keep_the_chain_intact_with_sanitized_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!(null)));
    let request = ToolCallRequest {
        model: "named\tmodel".into(),
        server: "notes\r\nserver".into(),
        tool: "list\nnotes".into(),
        ..read_call()
    };
    let outcome = broker.call(&permissive(), &mut log, &request, 0);

    assert!(outcome.called());
    let events = log.read();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].operation, "tool:list notes");
    assert_eq!(events[1].operation, "tool-result:list notes");
    for event in events {
        assert_eq!(event.origin, "agent:named model");
        assert_eq!(event.destination, "mcp:notes  server");
        assert_eq!(event.target, outcome.receipt().request_id);
        assert_eq!(event.verdict, outcome.receipt().verdict);
    }
    assert_eq!(
        rc_core::audit::verify(log.path()),
        rc_core::audit::ChainState::Intact { events: 2 }
    );
}

#[test]
fn revocation_at_admission_refuses_an_answered_tool_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!(null)));
    let mut request = read_call();
    request.trust = ToolTrust::Ask;
    let pending = broker.call_with_admission(&permissive(), &mut log, &request, 0, || {
        panic!("a pending question cannot reserve dispatch admission")
    });
    assert!(matches!(pending, ToolOutcome::NeedsApproval { .. }));

    request.trust = ToolTrust::Allow;
    let outcome = broker.call_with_admission(&permissive(), &mut log, &request, 0, || {
        Err(Denial {
            reason: rc_core::policy::DenialReason::Denied,
            message: "authorization was revoked".into(),
        })
    });
    assert!(matches!(outcome, ToolOutcome::Denied { .. }));
    assert!(!outcome.receipt().called);
    assert_eq!(broker.transport().call_count(), 0);
    let events = log.read();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].verdict, Verdict::NeedsApproval);
    assert_eq!(events[1].verdict, Verdict::Denied);
    assert_eq!(events[1].operation, "tool:list_dir");
    assert_eq!(events[1].target, events[0].target);
    assert_eq!(events[1].note, "authorization was revoked");
}

#[test]
fn revocation_during_transport_verification_prevents_invocation() {
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct VerifyingTransport {
        revoked: AtomicBool,
        invoked: AtomicBool,
    }
    impl ToolTransport for VerifyingTransport {
        fn call(&self, _: &str, _: &str, _: &Value) -> Result<Value, String> {
            self.invoked.store(true, Ordering::Release);
            Ok(Value::Null)
        }

        fn prepare<'a>(
            &'a self,
            request: &'a ToolCallRequest,
        ) -> Result<PreparedToolCall<'a>, Denial> {
            self.revoked.store(true, Ordering::Release);
            Ok(Box::new(|| {
                self.call(&request.server, &request.tool, &request.arguments)
            }))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(VerifyingTransport::default());
    let outcome = broker.call_with_admission(&permissive(), &mut log, &read_call(), 0, || {
        if broker.transport().revoked.load(Ordering::Acquire) {
            return Err(Denial {
                reason: rc_core::policy::DenialReason::Denied,
                message: "authorization was revoked during verification".into(),
            });
        }
        Ok(())
    });
    assert!(matches!(outcome, ToolOutcome::Denied { .. }));
    assert!(!broker.transport().invoked.load(Ordering::Acquire));
    let events = log.read();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].verdict, Verdict::Denied);
}

#[test]
fn a_grant_expiring_during_verification_prevents_invocation() {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicI64, Ordering};

    struct ClockAdvancingTransport(AtomicI64);
    impl ToolTransport for ClockAdvancingTransport {
        fn call(&self, _: &str, _: &str, _: &Value) -> Result<Value, String> {
            panic!("expired grant must prevent transport invocation");
        }

        fn prepare<'a>(
            &'a self,
            _request: &'a ToolCallRequest,
        ) -> Result<PreparedToolCall<'a>, Denial> {
            self.0.store(20, Ordering::Release);
            Ok(Box::new(|| self.call("", "", &Value::Null)))
        }
    }

    let mut policy = Policy::for_user_profile(None);
    policy.grant(
        rc_core::policy::Grant::new("expires", "fixture", &[Operation::Execute])
            .any_root()
            .until(15),
    );
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(ClockAdvancingTransport(AtomicI64::new(10)));
    let admitted = Cell::new(false);
    let outcome = broker.call_with_clock(
        &policy,
        &mut log,
        &mutating_call(),
        || broker.transport().0.load(Ordering::Acquire),
        || {
            admitted.set(true);
            Ok(())
        },
    );

    let ToolOutcome::Denied { denial, receipt } = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!(denial.reason, rc_core::policy::DenialReason::Expired);
    assert!(!receipt.called);
    assert!(!admitted.get());
    assert_eq!(log.read()[0].verdict, Verdict::Denied);
}

#[test]
fn every_decision_is_audited_even_the_ones_that_did_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let refused = ToolCallRequest {
        request_id: "refused".into(),
        trust: ToolTrust::Deny,
        ..read_call()
    };
    broker.call(&permissive(), &mut log, &refused, 0);
    let asked = ToolCallRequest {
        request_id: "asked".into(),
        trust: ToolTrust::Ask,
        ..read_call()
    };
    broker.call(&permissive(), &mut log, &asked, 0);
    broker.call(&permissive(), &mut log, &read_call(), 0);
    let text = std::fs::read_to_string(log.path()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "three decisions and one outcome: {text}");
    assert!(lines[0].contains("denied"), "{}", lines[0]);
    assert!(lines[1].contains("needs-approval"), "{}", lines[1]);
    assert!(lines[2].contains("approved"), "{}", lines[2]);
    let events = log.read();
    assert_eq!(events[0].target, "refused");
    assert_eq!(events[1].target, "asked");
    assert_eq!(events[2].target, "call-1");
    assert_eq!(events[3].operation, "tool-result:list_dir");
    assert_eq!(events[3].target, events[2].target);
    assert_eq!(events[3].destination, events[2].destination);
    assert_eq!(events[3].origin, events[2].origin);
    assert_eq!(events[3].verdict, events[2].verdict);
    assert_eq!(events[3].note, "transport-returned");
    // The chain is intact, so the log is evidence and not just text.
    assert!(rc_core::audit::verify(log.path()).is_intact());
}

/// One app tool definition, reviewed the way the chat records it after `craft_describe_tool`.
fn nested_target(tool: &str, schema: serde_json::Value) -> rc_core::mcptools::craft::NestedTarget {
    rc_core::mcptools::craft::NestedTarget::review(
        "pdfcraft",
        tool,
        &serde_json::json!({"name": tool, "description": "an app tool", "inputSchema": schema}),
    )
    .expect("a reviewable definition")
}

fn nested_call(
    nested: Option<rc_core::mcptools::craft::NestedTarget>,
    arguments: serde_json::Value,
) -> ToolCallRequest {
    ToolCallRequest {
        nested: nested.map(rc_core::mcptools::craft::NestedCall::direct),
        ..ToolCallRequest::new("craft-call", "craft", "craft_call_tool", arguments)
    }
}

/// One app's generic dispatcher, as the suite publishes it, with the commands a call would run.
fn dispatcher_call(
    operations: Option<Vec<rc_core::mcptools::craft::NestedOperation>>,
    catalogue: Option<rc_core::mcptools::craft::CommandCatalogue>,
    arguments: serde_json::Value,
) -> ToolCallRequest {
    use rc_core::mcptools::craft::{NestedCall, NestedTarget};
    let target = NestedTarget::review(
        "gridcraft",
        "execute_command",
        &serde_json::json!({
            "name": "execute_command",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "params": {"type": "object"},
                },
                "required": ["command"],
            },
        }),
    )
    .expect("a dispatcher definition");
    assert!(target.dispatch.is_some(), "the fixture is a dispatcher");
    let call = NestedCall {
        target,
        operations: Vec::new(),
        catalogue,
    };
    // `arguments` here are the app tool's own arguments; the wire call carries them nested.
    let operations = match operations {
        Some(operations) => operations,
        None => call.resolve(&arguments).expect("resolvable arguments"),
    };
    ToolCallRequest {
        nested: Some(NestedCall { operations, ..call }),
        ..ToolCallRequest::new(
            "craft-dispatch",
            "craft",
            "craft_call_tool",
            serde_json::json!({
                "app": "gridcraft",
                "tool": "execute_command",
                "arguments": arguments,
            }),
        )
    }
}

#[test]
fn a_nested_call_asks_once_for_the_exact_app_tool_and_then_runs() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(
        serde_json::json!({"ok": true}),
    ));
    let target = nested_target("recognize", serde_json::json!({"type": "object"}));
    let request = nested_call(
        Some(target.clone()),
        serde_json::json!({"app": "pdfcraft", "tool": "recognize", "arguments": {"page": 1}}),
    );

    let ToolOutcome::NeedsApproval { question, receipt } =
        broker.call(&permissive(), &mut log, &request, 1_795_780_800)
    else {
        panic!("a nested call always asks first");
    };
    // The question has to say what runs and how far the answer reaches; a person approving the
    // gateway has not approved an app tool.
    assert!(question.contains("pdfcraft"), "{question}");
    assert!(question.contains("recognize"), "{question}");
    assert!(question.contains("this call only"), "{question}");
    assert_eq!(receipt.checked, [Operation::Execute]);
    assert_eq!(broker.transport().call_count(), 0);

    let approved = ToolCallRequest {
        approved_once: true,
        ..request.clone()
    };
    let ToolOutcome::Ran { receipt, .. } = broker.call(&permissive(), &mut log, &approved, 0)
    else {
        panic!("an approved nested call runs");
    };
    assert_eq!(receipt.checked, [Operation::Execute]);
    let calls = broker.transport().calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].2,
        serde_json::json!({"app": "pdfcraft", "tool": "recognize", "arguments": {"page": 1}}),
        "the transport receives the app tool's own arguments, not a rewritten call"
    );
}

#[test]
fn a_standing_allowance_for_the_gateway_never_authorizes_a_nested_call() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    // The owner allowed the gateway tool earlier, or a profile stored it: neither answers the
    // question of what the app tool will do.
    let request = ToolCallRequest {
        trust: ToolTrust::Allow,
        danger: Some(Danger::ReadOnly),
        ..nested_call(
            Some(nested_target(
                "search_notes",
                serde_json::json!({"type": "object"}),
            )),
            serde_json::json!({"app": "pdfcraft", "tool": "search_notes", "arguments": {}}),
        )
    };
    assert!(matches!(
        broker.call(&permissive(), &mut log, &request, 0),
        ToolOutcome::NeedsApproval { .. }
    ));
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn the_sandbox_profile_refuses_a_nested_call() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    // A nested call runs another application's tool: execution, which the sandbox profile does not
    // offer, whatever the app's own definition claims about itself.
    let request = ToolCallRequest {
        approved_once: true,
        ..nested_call(
            Some(nested_target(
                "search_notes",
                serde_json::json!({"type": "object"}),
            )),
            serde_json::json!({"app": "pdfcraft", "tool": "search_notes", "arguments": {}}),
        )
    };
    let ToolOutcome::Denied { denial, receipt } =
        broker.call(&Policy::restrictive(), &mut log, &request, 0)
    else {
        panic!("the sandbox denies instead of asking");
    };
    assert_eq!(denial.reason, rc_core::policy::DenialReason::ProfileTooLow);
    assert!(!receipt.called);
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn a_nested_call_without_its_reviewed_definition_is_denied() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    for (label, request) in [
        (
            "nothing described",
            nested_call(
                None,
                serde_json::json!({"app": "pdfcraft", "tool": "recognize", "arguments": {}}),
            ),
        ),
        (
            "a different app tool than the reviewed one",
            nested_call(
                Some(nested_target(
                    "recognize",
                    serde_json::json!({"type": "object"}),
                )),
                serde_json::json!({"app": "gridcraft", "tool": "export", "arguments": {}}),
            ),
        ),
    ] {
        let request = ToolCallRequest {
            approved_once: true,
            ..request
        };
        let ToolOutcome::Denied { denial, receipt } =
            broker.call(&permissive(), &mut log, &request, 0)
        else {
            panic!("{label}: a nested call has to name the reviewed definition");
        };
        assert!(!receipt.called, "{label}");
        assert!(!denial.message.is_empty(), "{label}");
    }
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn a_nested_call_that_asks_for_a_timeout_is_refused_before_the_transport() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    // The gateway stops the app's server when a call reaches its deadline, losing unsaved work in
    // a session without a window; that is not a decision this call may take on its own.
    let request = ToolCallRequest {
        approved_once: true,
        ..nested_call(
            Some(nested_target(
                "recognize",
                serde_json::json!({"type": "object"}),
            )),
            serde_json::json!({
                "app": "pdfcraft",
                "tool": "recognize",
                "arguments": {},
                "timeoutSeconds": 30
            }),
        )
    };
    let ToolOutcome::Denied { denial, .. } = broker.call(&permissive(), &mut log, &request, 0)
    else {
        panic!("a timeout is not forwarded");
    };
    assert!(denial.message.contains("timeout"), "{}", denial.message);
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn nested_decisions_are_correlated_with_the_reviewed_definition() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let target = nested_target("recognize", serde_json::json!({"type": "object"}));
    let scope = rc_core::transaction::hash_bytes(target.scope().as_bytes());
    let request = nested_call(
        Some(target),
        serde_json::json!({"app": "pdfcraft", "tool": "recognize", "arguments": {}}),
    );
    broker.call(&permissive(), &mut log, &request, 0);
    let approved = ToolCallRequest {
        approved_once: true,
        ..request
    };
    broker.call(&permissive(), &mut log, &approved, 0);
    let events = log.read();
    assert!(events[0].note.contains(&scope), "{}", events[0].note);
    assert!(events[1].note.contains(&scope), "{}", events[1].note);
    assert!(events[0].note.contains("nested"), "{}", events[0].note);
}

#[test]
fn a_dispatcher_call_names_the_command_it_would_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let catalogue = rc_core::mcptools::craft::CommandCatalogue::parse(
        "list_commands",
        &serde_json::json!([{"id": "cell.set", "label": "Enter text"}, {"id": "file.save"}]),
    )
    .unwrap();
    let request = dispatcher_call(
        None,
        Some(catalogue),
        serde_json::json!({"command": "cell.set", "params": {"cell": "B2", "input": 4}}),
    );
    let ToolOutcome::NeedsApproval { question, .. } =
        broker.call(&permissive(), &mut log, &request, 0)
    else {
        panic!("a nested call asks");
    };
    // A person approving this has to read which command it runs, not just which tool.
    assert!(question.contains("cell.set"), "{question}");
    assert!(question.contains("Enter text"), "{question}");
    assert!(
        question.contains("checked again just before the call"),
        "{question}"
    );

    let approved = ToolCallRequest {
        approved_once: true,
        ..request
    };
    assert!(broker.call(&permissive(), &mut log, &approved, 0).called());
    let events = log.read();
    let nested_note = events
        .iter()
        .find(|event| {
            event.operation == "tool:craft_call_tool" && event.verdict == Verdict::Approved
        })
        .map(|event| event.note.clone())
        .expect("an approved nested decision");
    assert!(
        nested_note.contains("commands [cell.set]"),
        "the audit names the command: {nested_note}"
    );
}

#[test]
fn a_command_the_app_does_not_publish_or_marks_disabled_never_reaches_the_transport() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let catalogue = rc_core::mcptools::craft::CommandCatalogue::parse(
        "list_commands",
        &serde_json::json!([
            {"id": "cell.set", "label": "Enter text"},
            {"id": "file.save", "label": "Save", "enabled": false},
        ]),
    )
    .unwrap();
    for (command, expected) in [
        ("sheet.deleteEverything", "publishes no command"),
        ("file.save", "unavailable right now"),
    ] {
        let request = ToolCallRequest {
            approved_once: true,
            ..dispatcher_call(
                None,
                Some(catalogue.clone()),
                serde_json::json!({"command": command}),
            )
        };
        let ToolOutcome::Denied { denial, receipt } =
            broker.call(&permissive(), &mut log, &request, 0)
        else {
            panic!("{command} must be refused");
        };
        assert!(denial.message.contains(expected), "{}", denial.message);
        assert!(!receipt.called);
    }
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn a_dispatcher_call_without_a_read_command_list_asks_and_says_it_is_unchecked() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    let request = dispatcher_call(None, None, serde_json::json!({"command": "cell.set"}));
    let ToolOutcome::NeedsApproval { question, .. } =
        broker.call(&permissive(), &mut log, &request, 0)
    else {
        panic!("an unchecked command still asks");
    };
    assert!(
        question.contains("has not read the app's command list"),
        "{question}"
    );
    assert_eq!(broker.transport().call_count(), 0);
}

#[test]
fn a_dispatcher_call_that_cannot_name_its_commands_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = audit(&dir);
    let broker = ToolBroker::new(RecordingTransport::answering(serde_json::json!({})));
    // The host could not resolve the arguments into operations — an id its shape cannot carry is
    // one reason, an unreadable batch is another. Nothing runs on a guess.
    for arguments in [
        serde_json::json!({"command": "cell.set"}),
        serde_json::json!({"command": "/usr/bin/rm -rf /"}),
    ] {
        let request = ToolCallRequest {
            approved_once: true,
            ..dispatcher_call(Some(Vec::new()), None, arguments)
        };
        let ToolOutcome::Denied { denial, .. } = broker.call(&permissive(), &mut log, &request, 0)
        else {
            panic!("an unresolved dispatcher call is refused");
        };
        assert!(denial.message.contains("commands"), "{}", denial.message);
    }
    assert_eq!(broker.transport().call_count(), 0);
}
