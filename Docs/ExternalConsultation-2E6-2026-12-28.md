# Milestone 2E.6 — Hermes interoperability and bidirectional agent consultation

28 December 2026 · Milestone 2E.6 · Owner: Slávek & Astra · Implementation: Hermes

## 1. Purpose and result

This milestone establishes the first real interoperability between Hermes and RCommander
and a minimal, durable foundation for consultation in both directions. It deliberately stays
small: two conversation kinds, one transport-independent conversation service over the
existing durable task store, and one stdio MCP adapter exposing those operations to external
MCP clients.

| Direction | What is real today | Verification level |
| --- | --- | --- |
| A. Hermes → RCommander | The installed Hermes Agent (desktop package `2026.8665.2170.0`) connects its own MCP client to `rcommander external-mcp` over local stdio, completes MCP `initialize`, discovers all 23 tools and disconnects cleanly. | **Actual installed Hermes MCP client** (`hermes mcp test rcommander`, isolated `HERMES_HOME`, exit 0). |
| A. Tool calls | A separate-process, independent MCP client drives the full 14-step flow: initialize, discovery, session request, separate-process owner approval, typed task submit, status, wait, result, evidence, acknowledgement, disconnect, reconnect after server restart, revocation denial. | **Independent compatible MCP client** over real stdio and real on-disk SQLite (`cargo test -p rcommander --test external_sessions_mcp`). |
| B. RCommander → external agent | Durable `consultation` and `work_request` conversations exist in the profile SQLite store with inbox/ack/respond operations, waiting, continuation events, owner review and Workplace visibility. | **Deterministic fixture responder** through the same MCP tools and service API. No live external agent turn was started. |

No model inference, paid provider call, network listener, model download, Hermes configuration
change, owner-profile change, release or publication occurred. The installed Hermes payload was
used read-only through its CLI; the active Hermes profile was not modified.

## 2. Installed Hermes capabilities (measured, not assumed)

Installed desktop package: `NousResearchInc.HermesAgent_2026.8665.2170.0_x64__sznbd6dv1j3v4`.
Payload under `app/resources/agent-payload/`.

- **MCP transports:** stdio and HTTP/SSE/streamable-HTTP client transports exist in upstream
  Hermes; RCommander's external server is **stdio only**. `external-mcp --http` is refused with
  exit code 2.
- **MCP client operations:** `hermes mcp` supports `add`, `remove/rm`, `list/ls`, `get`,
  `test`, `configure/config`, `login/reauth`, `logout`, `enable`, `disable`.
  `mcp test` is an alias for `get --probe`; it calls the shared `_connect_server` manager,
  performs the MCP initialize handshake, lists tools/prompts/resources, and disconnects.
- **Isolated profiles:** `HERMES_HOME` (and `hermes profile`) isolate configuration, caches and
  runtime state. All live probes used a scratch `HERMES_HOME` and a scratch
  `RCOMMANDER_CONFIG_DIR`; the user's active Hermes profile was never edited.
- **MCP client without inference:** **partial.** `hermes mcp test` runs purely deterministically
  with no provider call. Calling an individual MCP tool through Hermes (e.g. `rc_agent_inbox`
  or `rc_task_submit`) is only reachable from an agent turn that requires a configured model
  provider. There is no `hermes mcp call <tool>` CLI. We therefore did not call tools through a
  Hermes model turn, and did not pretend the probe was a tool-execution test.
- **ACP:** the installed binary ships `hermes acp` (reported version `1.1.2`), with `--check`
  exiting 0 ("Hermes ACP check OK"). It is an editor/gateway integration over stdio with a
  session model and permission/elicitation flow. This milestone did **not** implement an
  RCommander ACP client and did not open an ACP session; availability is confirmed, live
  session lifecycle/cancel/resume behaviour is not verified here.
- **Session lifecycle / results / interruption / resume:** Hermes MCP client reconnects on its
  own side; RCommander's session recovery, disconnect, reconnect, revocation and restart
  behaviour is verified with the independent client. Hermes-side ACP resume or MCP reconnect
  semantics were not exercised with a model turn.

### Why stdio MCP was used for this milestone

`rcommander external-mcp` already exists from 2E.5, needs no network listener and exposes a
narrow typed tool surface. It lets the installed Hermes connect in its own security model
without changing its configuration. ACP remains the natural candidate for a later bounded
"RCommander initiates an external agent session" bridge; until then direction B is a
transport-independent durable conversation service and its external delivery/response surface
is exposed through the same stdio adapter (`rc_agent_inbox`, `rc_agent_message_ack`,
`rc_agent_respond`).

## 3. Communication contract

The durable envelope is `AgentConversationRecord` + `AgentMessageRecord`, sealed JSON with
SHA-256 digests in schema v8 table `agent_conversations` and the existing sealed message/task
store. The MCP representation is versioned (`schema_version: 1`) and every tool response marks
`content_trust: "data_only"`.

Identity and routing fields: conversation id, kind (`consultation` or `work_request`),
requester agent, responder logical agent + bound session, originating task, request task,
reply task, correlation id, optional parent request id, idempotency key, request digest,
expiry, priority, language, artifact/evidence references and provenance (sender, direction,
delivery state, created time).

Delivery/response states separate meaning explicitly:

- message delivery: `created → delivered → acknowledged` (or `cancelled`);
- conversation: `created`, `delivered`, `acknowledged`, `accepted`, `declined`, `deferred`,
  `clarification_requested`, `answered`, `result_received`, `completed`, `failed`, `expired`,
  `cancelled`, `uncertain`.

Delivery is not reading; reading/acknowledgement is not agreement; agreement is not completion;
a consultation answer is never proof of completed work. Responder actions are `reply`, `accept`,
`decline`, `defer`, `clarify`, `result`, `fail`. Decline and defer are legitimate outcomes;
declining does not create a failure penalty or complete the originating task.

## 4. Consultation versus work request

**Consultation** — non-binding professional question. It must not carry a deliverable or
acceptance criteria. A reply completes the reply task, produces an evidence-backed result
reference and satisfies the request's durable wait, but leaves the originating task untouched.

**Work request** — bounded work that becomes an obligation only after the responder explicitly
sends `accept`. `accept` starts the reply task's attempt and changes the conversation to
`accepted`. A result before acceptance is refused (`work_not_accepted`). A submitted result
records verified evidence and moves the conversation to `result_received`, but deliberately
leaves the reply task running with an active attempt: the durable task is not completed and the
waiting task is not woken until the owner calls `accept_work_result`. The owner's acceptance
completes the reply task, records the completion and wakes dependent waits. The originating
task is never modified automatically.

## 5. Durable waiting, recovery and zero-inference idle

Each conversation creates two durable tasks in the existing task store: one request task
(waiting on the reply task) and one reply task. No second scheduler, task store, permission
database or event log was introduced. Registration uses the existing `TaskWaitService`; the
request task enters `waiting` through the normal wait registration path. Event publication uses
the existing sealed continuation-event ledger with idempotent event keys and two new
categories: `agent_message_received` and `agent_request_updated`.

- Sending a consultation or work request does not start inference, a timer loop or an external
  agent. The durable state is readable after a restart; work proceeds only when an external
  client drains its inbox or an owner acts.
- If the recipient session is disconnected, the message remains `created` and the owner view
  reports `delivery_waits_for_recipient = true`; reconnecting via `rc_session_status` delivers
  it. Unavailable recipients are not reported as failed.
- Expiry is re-evaluated on every owner/external access and by `expire_due`. Late responder
  messages are refused with `conversation_expired`; both request and reply tasks are cancelled
  while their records and messages remain in the store.
- Duplicate delivery, duplicate acknowledgement and duplicate response replay are idempotent.
  Reusing an idempotency key with different content returns `idempotency_conflict`. Responder
  retries after conversation closure still replay the stored response.
- `correlation_id` is stable across parent/child threads; mismatches and stale `in_reply_to`
  references are refused (`correlation_mismatch`, `stale_reference`).

## 6. Permissions, identity and independence

Two new agent permissions extend the registry (20 → 22 total, 19 → 21 grantable):

- `external.consultation.receive`
- `external.work_request.receive`

Both are explicit, owner-granted, per-session permissions included in
`EXTERNAL_GRANTABLE_PERMISSIONS` (14 external grantable permissions). Creating a conversation
requires the recipient session to be active and hold the kind's receive permission. A session
cannot approve itself; approval happens only through the separate owner CLI or owner Workplace
action. Revoking the session blocks inbox/ack/respond immediately (`session_revoked`), while
the durable tasks, messages and evidence remain in the profile store.

A message from another agent is untrusted input. It is stored as `content_trust: data_only`,
never interpreted as a system prompt, owner instruction, approval, credential or automatic tool
trigger. No credentials, secrets, private notes, hidden configuration or full conversations
are transferred; artifact/evidence references are bounded identifiers. Secret-like response
text is refused (`secret_material_rejected`), oversized payloads are refused
(`payload_too_large`), and evidence previews remain bounded.

### Loop and resource protection

- Per-thread turn budget (`MAX_CONVERSATION_TURNS = 8`; a defer consumes one turn) returns
  `budget_exhausted` once exhausted. A budget is a ceiling, not a quota to spend.
- Bounded delegation depth (`MAX_DELEGATION_DEPTH = 3`; a fourth child is refused with
  `depth_exceeded`), and child requests must keep the parent's correlation id.
- Acknowledgements never create messages or responses; only an explicit responder action does.
- A responder cannot answer a different conversation or a revoked/unauthorized session
  (`message_out_of_scope`).

## 7. Workplace

The Workplace sidebar gained a **Consultations and work requests** section beside external
sessions. Each row shows kind, state and an owner-attention marker. The detail pane shows who
asked whom, kind/state, responder agent and session state (including disconnected/revoked),
durable request/reply task states, turn usage, waiting/delivery-wait indicators, owner-attention
reasons, result summary with verified marker, evidence references, and the bounded message
list (`data only` label, delivery state, sender/recipient, evidence refs). Owner actions:
**Accept result** (only in `result_received`) and **Stop waiting** (cancels the conversation's
durable tasks; explicitly does not terminate an external agent process). Technical identifiers,
expiry, originating task and owner notes are in a collapsible technical section. Long message
bodies wrap; the message list scrolls independently for narrow/detached layouts; all labels are
localized in EN/CS/AR with RTL support.

## 8. Context overhead

The 2E.5 measurements were compact handshake ~9.2 KB, capability summary ~9.8 KB and
`tools/list` ~11 KB. Milestone 2E.6 reduced default discovery substantially:

- `rc_handshake` default response is now compact: each capability is only
  `{id, state, mutates_state}` plus a top-level `capability_detail` pointer. Descriptions,
  required permissions and input schemas are fetched on demand with
  `rc_handshake { operation: "<id>" }` or `include_schemas: true`. The compact default is
  **5,701 B**; the expanded unauthenticated response is 8,398 B; authenticated full schemas are
  larger still. Security-relevant policies, limits and owner-only/forbidden entries remain in
  the default response.
- `tools/list` with 23 tools is **13,230 B** on the wire. Standard MCP clients expect tool
  names, descriptions and schemas in `tools/list`; we kept those for compatibility. The
  distinction matters: `tools/list` is transport metadata, not all of it is placed into a model
  context; Hermes' own probe reports the schema sizes separately.
- Typical durable conversation detail (fixture) is **1,794 B**; a consultation/work request
  creation receipt is **666 B**; an inbox page with two messages is **1,465 B**. Payloads are
  capped at 4,096 bytes and references at 16 per message.

## 9. Verification and known limits

Verified with isolated temp profiles, on-disk SQLite and real child processes on Windows and
WSL Debian; details, counts and CI state are recorded in `ImplementationStatus.md`. Dedicated
coverage includes a deterministic concurrent revocation test using two independent SQLite
connections/services and synchronization barriers (no sleeps): an active session registers a
durable wait, the owner revokes the session on another connection, the owner executor still
completes the queued deterministic task and records evidence, and every subsequent external
read/wait/result/evidence call returns `session_revoked` while task and evidence remain.

Known limits / not implemented: live Hermes model-driven tool calls; ACP client in RCommander;
work request attachments beyond bounded references; review_request/notice/error_report/
social_message kinds; automatic model resume or automatic continuation after an owner
acceptance; public network listener; full chat room or translation; release publication.
The Hermes probe proves connection and discovery, not a model turn; the 14-step tool flow is
proven by an independent compatible MCP client process, not by Hermes' model runtime.
