> **Update 31 December 2026 (KIT.1).** Added `ExternalTaskType::Toolkit` with a typed bounded
> `toolkit_request` (prepare/add/return/replace/explain/recommend/reset/inspect/search/pins/
> presets/recommendation decisions/feedback) executed deterministically in the existing queued-task
> path with session preflight re-authorization. Tool count (30), permission catalogue and
> file-manager MCP separation are unchanged; toolkit selection grants no permission and executes no
> tool. See [Docs/Toolkits-KIT1-2026-12-31.md](Toolkits-KIT1-2026-12-31.md).
>
> **Update 31 December 2026 (ORD.3).** `rc_order` adds typed intervention actions
> (`deliver_events`, `mark_events_delivered`, `delivery_status`, `change_assess`,
> `change_withdraw`, `impact_report`, `adaptation_tests/implement/compatibility/verify/failure`,
> `task_dependency_add`, `task_complete`, `task_artifact_write`, `evidence_compat_review`) under the
> existing tool count and permission catalog; observe actions include delivery catch-up/status and
> impact reports, participate actions cover change/adaptation/evidence review. Delivery is distinct
> from acknowledgement; event/change/impact content remains data only. See
> [Docs/Orders-ORD3-2026-12-31.md](Orders-ORD3-2026-12-31.md).
>
> **Update 31 December 2026 (ORD.2).** `rc_order` now exposes standard Order documentation and
> structured issues through typed actions (`document_list/read/handover/create/write/sync/
> sync_all/remove/resolve_conflict/reset_block/upgrade_template`, `issue_list/add/update/
> set_status`); tool count and action-scoped permissions are unchanged from ORD.1. Document and
> issue content is data only. See [Docs/Orders-ORD2-2026-12-31.md](Orders-ORD2-2026-12-31.md).
>
> **Update 30 December 2026 (ORD.1).** Added external MCP tool `rc_order` for the shared Order
> workspace: **30 external tools total**, 3 new action-scoped permissions
> (`external.orders.observe`, `.participate`, `.manage`), **34 agent permissions total / 33
> grantable / 26 external-grantable**. Identity is derived only from the authenticated external
> session; order participants are resolved per order and revocation/removal takes effect on future
> reads, writes, events and exports immediately. Order content is data only. See
> [Docs/Orders-ORD1-2026-12-30.md](Orders-ORD1-2026-12-30.md).

# Milestone 2E.5 — External agent sessions and typed task interoperability (2026-12-28)

> **Update 30 December 2026 (AM.5/AM.6):** external MCP now also exposes `rc_memory` (29 tools
> total, 23 external-grantable permissions including `external.memory.read/write/forget/share`).
> The 20-operation / 2E.5 counts below describe that historical milestone; see
> [PersonalMemory-AM5-AM6-2026-12-30.md](PersonalMemory-AM5-AM6-2026-12-30.md).

Status: implemented and fixture-verified in isolated profiles; no live Hermes session, paid
provider, model download or owner-profile modification was used. English documentation; the
Czech handoff summary is provided in the conversation/DevelopmentHandoff.

## 1. What already existed and what this milestone adds

Reused without parallel infrastructure:

- `SqliteTaskStore` (`rc-runtime::durable_tasks`) and the profile-bound `session.sqlite3` with
  schema migrations, profile identity, sealed records (`record_json`, `record_digest`,
  `record_revision`), tasks, attempts, checkpoints, results, evidence and waits.
- The durable continuation event ledger (`rc-runtime::task_events` / `durable_tasks`), idempotent
  event keys, acknowledgement and recipient addressing. Two additive categories were added:
  `task_completed` and `task_failed`.
- The 2E.3 waiting service and 2E.4 agent waiting tools, continuation packages/sections, bounded
  evidence preview and permission-filtered tool contracts.
- `AgentToolGrant` / `AgentToolPermission` permission infrastructure, audit log and the existing
  `rc-agent` JSON-RPC/MCP message primitives.
- Standard-library local stdio transport; no network listener, no new dependency.

Added:

- `rc-runtime::external_sessions`: transport-independent `ExternalSessionService` with nine
  session states, owner approval/revocation/close, scope checks, idempotent typed submissions,
  deterministic execution, bounded evidence retrieval, wait tool access, event polling and
  acknowledgement, continuation inspection/sections, owner views and audit.
- Additive **schema v7** tables in the same profile database: `external_agent_sessions` and
  `external_task_submissions`, sealed JSON + SHA-256, record revision CAS and uniqueness
  `(client_id, idempotency_key)`.
- Five new permissions in `rc-core::agent_tools`: `external.task.submit`,
  `external.task.attach`, `external.task.detach`, `external.task.inspect`,
  `external.evidence.retrieve`, with localized labels/help. External scopes may also request the
  seven existing wait/continuation permissions (12 grantable in total); default is deny and the
  owner UI/CLI never widens the requested scope.
- `rcommander external-mcp`: a separate stdio MCP server (`rcommander-external`) publishing only
  the 20 external collaboration tools and two read-only resources. It is distinct from
  `rcommander mcp` (the file-manager MCP server) and exposes no filesystem, shell, panel or
  provider tools.
- `rcommander external-sessions`: headless owner CLI (`list`, `inspect`, `approve`, `reject`,
  `revoke`, `close`, `run-pending`) with versioned JSON envelopes and explicit `--confirm`.
- Workplace owner experience: session strip, progressive detail, approve exact scope/reject,
  revoke/close, state/origin/expiry/scope/task/waiting/pending summary, EN/CS/AR + RTL.

## 2. Architecture and ownership separation

Distinct identities recorded on a session: owner/profile (`profile_id`), logical agent
(`logical_agent_id`), external client (`client_id`), client instance
(`client_instance_id`), session id, serving provider/model (claimed, not verified), task id,
attempt id and permission grant id (`external-session:<session-id>`). A client never gains
permission by claiming a known agent name: a one-time random secret (`rcs_…`, stored only as a
SHA-256 digest) plus exact client/client-instance identity and owner approval are required.

Session lifecycle: `requested`, `awaiting_owner_approval`, `active`, `disconnected`, `expired`,
`revoked`, `closed`, `reconciliation_required`, `rejected`. Transport disconnection is distinct
from revocation/expiration/close and from task cancellation: disconnecting sets the session to
`disconnected` and never cancels or replays a durable task. Any authenticated operation other
than `session_status`/`handshake` requires an active, unexpired, unrevoked grant.

Session-bound scope: client, logical agent, profile, optional project/workspace, explicit task
ids or `allow_any_task` within the same agent (owner can also approve `any_task`), task types,
allowed operations, max submissions (≤32) and expiry (60 s – 24 h). Permissions are checked at
every call, before result/publication and again after wait-tool execution to detect revocation
during a call. An observation permission never authorizes execution; task access never implies
access to other tasks of the same agent. No credential store, wallet, raw database, agent private
memory or unrestricted filesystem is exposed.

## 3. Capability discovery and handshake

`handshake` is versioned (`schema_version: 1`, protocol `rcommander-external-agent` v1) and
side-effect free: no inference, provider calls, downloads or task execution. It reports protocol,
operation list, capabilities with states (`implemented`, `supported_but_unauthorized`,
`unavailable`, `disabled`, `unknown`), required permissions, granted scope, expiry, limits,
pagination, observation/continuation policy and recovery semantics. Schemas are omitted by
default and available on demand via `operation` or `include_schemas: true`. Unauthenticated
discovery reveals no client, agent, project, task or owner data. Capability states for
`remote_shell`, `model.autonomous_wakeup`, `network_listener` etc. are honest
`unavailable`/`disabled`; `owner.approval` is `external_client_allowed: false`.
The handshake also echoes `operation`, and the response size is bounded.

## 4. Typed task submission and attachment

Operations (20): `rc_handshake`, `rc_session_request`, `rc_session_status`, `rc_session_close`,
`rc_task_submit`, `rc_task_attach`, `rc_task_detach`, `rc_task_list`, `rc_task_inspect`,
`rc_task_attempt_inspect`, `rc_task_result`, `rc_evidence_get`, `rc_wait_register`,
`rc_wait_inspect`, `rc_wait_list`, `rc_wait_stop_observation`, `rc_events_poll`, `rc_event_ack`,
`rc_continuation_inspect`, `rc_continuation_section`.

Supported deterministic task types for this milestone (no command shell, no arbitrary
execution):

1. `capability_summary` — passive bounded summary of RCommander's external capabilities/limits.
2. `bounded_text_analysis` — deterministic byte/line/word statistics and SHA-256 digest over
   supplied text (≤16 KiB) treated strictly as data; output is statistics only, never a summary
   of instructions or a rewrite of raw content.
3. `toolkit` (KIT.1) — typed activity toolkit selection/discovery over the authorized capability
   catalogue (no inference, tool execution or permission grant).

External submission states: request received, accepted, awaiting approval (owner), queued,
running, waiting, completed, failed, rejected, uncertain. Acceptance is explicitly not
execution (`execution_started: false`, `execution_status: queued`); the task is queued in the
durable store (`Created → Ready`) and executed only by an explicit bounded `run-pending` call.
Each submission has a stable correlation id and idempotency key; duplicate key + identical
request returns the same task id (`duplicate_replay: true`), identical key + different content is
refused (`idempotency_conflict`), and the same key after connection loss never duplicates work.
Input containing credential-like material is rejected (`secret_material_rejected`). A crash or
interruption with an uncertain running marker is marked `uncertain` and never replayed.

## 5. Waiting, events and continuation

The external client uses the existing waiting service through permission-checked wrappers:
register an authorized wait (supported deterministic kinds only), inspect own/authorized waits
with honest observer policy (`automatic_model_resume: false`), inspect/list, stop observation
(does not cancel the task), poll events from a cursor, acknowledge idempotently, inspect the
continuation package and retrieve bounded missing sections by `retrieval_ref`.

Events are durable sealed ledger records; polling is bounded and only returns events for tasks
inside the session scope; acknowledgement is not execution approval
(`acknowledgement_is_not_execution_approval: true`, `execution_approved: false`) and preserves
evidence. Completion/failure events reuse the existing idempotent event key and recipient
(`logical_agent_id`); owner decisions remain inside RCommander. The external agent cannot
self-approve, change owner decisions, bypass disclosure/cost policy or turn an acknowledgement
into approval.

## 6. Recovery and reconnection matrix

| Scenario | Behaviour | Evidence |
|---|---|---|
| A. Client disconnects, RC continues | Session becomes `disconnected`; tasks/waits/attempts are unchanged; `run-pending` can execute queued task | `disconnect_reconnect_expiry_and_revocation_are_distinct_and_never_replay`, separate-process test |
| B. RC restarts, client stays | New `external-mcp`/CLI process reads same SQLite; credentials still valid if active; `rc_session_status` reports completed/queued/waiting/needs-owner/uncertain | separate-process test restarts MCP process |
| C. Both restart | Same as B plus client reconnects with stored credentials; no automatic replay | separate-process test |
| D. Reconnect after expiry | `session_expired`; state becomes `expired`; reconnect does not restore grant | expiry test |
| E. Revocation during operation | Every call re-verifies; wait tools re-check during and after execution; revoke denies pending result/continuation access | revocation tests; deterministic hook covers mid-wait-call |
| F. Result arrives while client absent | Durable result/evidence and pending event remain; retrieved on reconnect | separate-process test (client exited while task ran) |
| G. Same result twice | Same task id/result/evidence; duplicate event ack succeeds idempotently | idempotency/ack tests |
| H. Lost response, repeated submission | Same idempotency key returns same task id; no second task | duplicate submission tests |
| I. Task revision changes | Execution loads current task revision and creates the attempt/result at that revision; stale revision is never promoted | `revised_task_executes_current_revision_and_never_promotes_a_stale_revision` |
| J. Uncertain effect | `uncertain` submission marker with `reconciliation_required`; never auto-replayed; requires owner reconciliation | `uncertain_submission_is_marked_and_never_replayed` |

Reconnection status lists what completed, what queued/waiting, what needs new permission, what
needs owner intervention and what is uncertain; task details are omitted when inspect permission
is absent.

## 7. Transport adapter and real separate-process verification

Chosen transport: local **stdio** MCP because RCommander already has JSON-RPC primitives and the
milestone needs a real local client process with no network listener. ACP was assessed as a
separate agent-session control protocol; the task application contract is deliberately not tied
to MCP or ACP. `rcommander external-mcp` rejects any options (including `--http`/`--token` style
flags) and opens no listener.

Separate-process fixture test (`crates/rcommander/tests/external_sessions_mcp.rs`) starts the
real `rcommander external-mcp` binary, performs MCP `initialize`, `tools/list`, resource list,
handshake, session request, owner approval via the separate `rcommander external-sessions`
process, handshake with active scope, typed task submission, duplicate submission replay, client
shutdown, separate-process deterministic `run-pending`, new MCP process reconnect, session
status, result/evidence retrieval, event poll/ack and revocation denial. It uses temporary
profiles, real on-disk SQLite and no network/inference; the one-time secret is verified absent
from the SQLite file. A second in-process test verifies malformed JSON-RPC, unknown tools and
unauthenticated task-list refusal.

What is not verified: a live Hermes–RCommander connection. Hermes was not configured or invoked,
no real Hermes client session or upstream code/credentials were used; compatibility is
demonstrated by the deterministic fixture MCP client above. Remaining work for a live Hermes
trial: configuring Hermes with `rcommander external-mcp` in an isolated profile, owner approval
in Workplace/CLI, and observing its session/tool behaviour without modifying the owner's Hermes
configuration in this milestone.

## 8. Workplace and owner experience

Workplace adds an external-session strip and detail: client display name, logical agent,
requested vs granted permissions in human labels, requested task types, project/workspace scope,
expiry countdown, origin kind and verification source, transport/instance, provider/model,
notes/reasons, visible tasks, observed waits, results awaiting pickup, pending event count, and
action outcome notices. Owner controls: approve exact requested scope, reject, revoke, close.
Actions never widen scope; approve passes `None` (exact request). Narrow panels, detached window,
keyboard focus/wrapping, EN/CS/AR + RTL are preserved through the existing egui layout and locale
packs. Unknown origin facts are shown as recorded, not invented; the stdio adapter records
`local_process` / `local_stdio_transport`.

## 9. Security, privacy and tests

- Default deny; explicit requested and granted permissions; expiry; immediate revocation;
  per-call and pre-publication checks.
- Cross-profile binding (`profile_id`), cross-agent `agent_out_of_scope`, cross-task
  `task_out_of_scope`, project/workspace scope, default-deny evidence retrieval.
- `secret_material_rejected` for credential-like note/title/text input; one-time secret only in
  request response and hashed at rest; audit notes contain ids/codes, never secrets.
- Malicious text is data: statistics/digest only, no instruction text in summary/evidence.
- Bounded pages/limits: tasks 50, events 50, evidence window 4 KiB, text 16 KiB, owner lists 24/
  12/12, max 32 submissions/session, session 60 s–24 h.
- Locale completeness verified by rc-i18n tests for all new permission and Workplace keys.
- Schema v7 migration covered by existing migration tests plus fresh database creation.

Implemented tests (focused):

- `rc-runtime --lib external_sessions::tests`: **12 passed, 0 failed** — handshake/capability
  states, unsupported schema version, default deny/identity/cross-profile/scope, escalation
  refusal (`scope_widening`, `permission_not_grantable`), idempotency/conflict, deterministic
  execution/evidence/events/ack, cross-agent/task/project isolation, disconnect/reconnect/expiry/
  revocation, revocation stops wait/result access, waiting/continuation/stop-observation,
  uncertain never replayed, malicious text/secret rejection/bounds, stale revision, owner views
  and two concurrent clients.
- `rcommander --test external_sessions_mcp`: **3 passed** (separate-process flow, malformed/
  unauthenticated refusal, measurements).
- `rcommander --test durable_workplace workplace_external_session_owner_flow...`: **1 passed**.
- `rc-i18n --lib`: **68 passed** (locale key/placeholder completeness).

## 10. Measurements

Environment: Windows 11, debug test profile (`dev`/optimized debuginfo), isolated temporary
profile, warm local SQLite/SSD, single process, no network/inference; measured by
`interoperability_measurements_are_recorded_on_a_fixture_profile` in the test run above. These
are real measured values for this environment, not release or universal guarantees.

| Measurement | Measured |
|---|---|
| Compact unauthenticated handshake (MCP tool result) | 9,171 bytes |
| Active authenticated capability summary | 9,821 bytes |
| MCP `tools/list` payload (20 tools) | 11,155 bytes |
| Session request response / registration | 1,008 bytes, ~3.8 ms (earlier run ~4.9 ms) |
| 20 typed submissions | ~135 ms total (~6.7 ms each; earlier cold run ~440 ms / ~22 ms each) |
| Execute 20 queued deterministic tasks | ~200 ms total (~10 ms each; earlier run ~228 ms) |
| Result inspection | ~0.19 ms |
| Poll 20 events | ~1.1 ms |
| Create 24 pending sessions | ~27.6 ms (~1.15 ms each) |
| List owner views for 25 sessions | ~0.44 ms |
| 50 idle authenticated handshakes | ~5.8 ms total (~0.12 ms each) |

Measurements vary with SQLite warm-up/cache state; both observed ranges are shown where
relevant. Idle session overhead is dominated by storage/JSON verification; no background inference or
network activity exists. Larger session/task counts are bounded by per-page limits and the
32-submission session cap; 20 concurrent-session tasks and two concurrent clients were exercised
in tests. Release-build and long-running multi-thousand-session measurements were not performed.

## 11. Known limits and boundaries

- Only three deterministic task types (`capability_summary`, `bounded_text_analysis`, `toolkit`);
  no arbitrary shell, remote execution, model inference,
  delegation/reassignment, automatic wake-up, uncertain replay, public network listener, GPU/RAM
  management, distributed scheduler, personal chronicle, social rooms, SQL catalogue, executable
  plugins, media generation, Hermes/LocalMaxxer configuration changes, paid inference, model
  downloads or release publication.
- Live Hermes–RC interoperability is not claimed; only a real separate-process fixture MCP
  client/server exchange is verified. `rcommander external-mcp` is a local stdio subprocess
  adapter, not a network service.
- Deterministic execution is explicitly triggered by `run-pending` (CLI); the GUI does not yet
  run external submissions automatically. Owner approval is available in Workplace and CLI;
  an external client can never approve itself.
- Revocation during the exact middle of a blocking wait-tool call is enforced by a re-check hook
  and post-call checks; the deterministic tests cover revocation before/after and the hook path,
  but a timing-sensitive true concurrent race was not stress-tested.
- The prior Linux workspace failure in Quality gates run `52298843075` could not be inspected
  because job logs require repository admin; local WSL and the re-run CI on identical code
  passed, so it remains recorded as unreproduced, not assumed to be a flaky pass.
## KIT.2 typed capability Tasks (2026-12-31)

`ExternalTaskType::Capability` carries a typed `capability_request` over the external
collaboration MCP (separate from file-manager MCP), with operations for provider inventory,
routing, execution, missing-capability resolution and capability workshop lifecycle. Execution
reuses durable task identity, idempotency, attempts, bounded evidence and continuation; private
input is not echoed on refusal and Order/assignment scope is verified against authenticated
OrderService participation before routing or preflight. Full contract:
[CapabilityRouting-KIT2-2026-12-31.md](CapabilityRouting-KIT2-2026-12-31.md).
