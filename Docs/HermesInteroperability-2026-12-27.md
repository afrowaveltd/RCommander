# Hermes Agent and RCommander working together

27 December 2026 · Research and proposed acceptance tests for HERM.0/3/8/10,
PEER.1/2/4–7 and P2 in the [implementation plan](../ImplementationPlan.md).

**Owner direction.** Make [Hermes Agent by Nous Research](https://github.com/NousResearch/hermes-agent)
an optional collaborator in both directions. RC can ask Hermes to take a bounded assignment.
Hermes can ask RC for authorized tools, evidence or a follow-up task. Each remains useful on its
own. Keep the existing office, task board, approvals and provider selection.

**Evidence boundary.** Source review of Hermes [`03c5a0cd`](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/LICENSE)
and RC [`e85e84fd`](https://github.com/afrowaveltd/RCommander/tree/e85e84fde8af877582ac8e957afd33162957561b).
The links below pin the upstream revision. The installed desktop version and an end-to-end
connection have not been tested. The proposed bridge has no implementation in this change.
Credit Nous Research visibly wherever the integration is offered. Preserve applicable notices
if reusing software. No upstream code, credentials or assets are included here.

## Two directions, two responsibilities

| Caller and purpose | Candidate interface | What to verify first |
| --- | --- | --- |
| RC assigns a task to Hermes | RC acts as an Agent Client Protocol (ACP) client. Hermes documents [`hermes acp` over stdio](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/apps/docs/content/en/developer-guide/programmatic-integration.md#L21-L35). | Check the selected executable and profile, run the dependency check in isolation, negotiate session, progress, permission, cancellation and resume support individually. |
| Hermes uses an RC tool | Hermes acts as an [MCP client](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/apps/docs/content/en/user-guide/features/mcp.md). RC already exposes a [stdio MCP server](../README.md#mcp-integration). | Discover actual schemas and test a small read-only tool set on disposable data. The headless server has its own model. Do not assume it mirrors the user's open desktop panels. |
| Hermes asks RC to own longer work | Proposed typed submission and result operations over the existing office and workload service. | Confirm authorization, stable task identity, result routing and retry behaviour before advertising them. An ordinary file tool or chat reply does not establish this capability. |

A useful first experiment combines the first two rows in **one session**. A compatible ACP
client can supply an RC MCP server in the session request. Check Hermes's
[session-scoped MCP support](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/apps/docs/content/en/user-guide/features/acp.md#L59-L80)
and [resume handling](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/acp_adapter/gateway_server.py#L411-L435) for the actual gateway.
On a gateway advertising `acp-session-mcp-v1`, resupply the matching specification after a
restart. A changed binding requires a new session. Executables and paths resolve on the
gateway host. Never assume a Windows path, a WSL path and a remote path identify the same data.
If the feature is missing, test a separately configured MCP client or leave tool sharing off.

Start with [`rcommander mcp --no-ask`](../crates/rcommander/src/main.rs#L165-L229) in an
isolated profile and filesystem fixture. This refuses destructive approvals. It does not confine
reads to a project, restrict Hermes's other tools or isolate a remote machine. Limit the
[exposed tools](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/apps/docs/content/en/reference/mcp-config-reference.md#L115-L129),
enforce scope at the host, and verify denial before exposing real data. Inspect the actual
session tool list, including inherited servers. Never pass a blanket approval or copy a keychain.
A peer that cannot enforce a required boundary is ineligible for that assignment.

## What Hermes teaches us about waiting

| Observed upstream behaviour | Application to RC |
| --- | --- |
| [Desktop process tracking](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/apps/desktop/src/app/chat/composer/status-stack/use-background-process-sync.ts#L9-L20) includes silent processes. The UI can refresh a visible running row without invoking a model. | Show the job, its owner and whether automatic continuation is armed separately. A background count cannot answer all three questions. |
| [Repeated quiet waits](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/apps/docs/content/en/user-guide/features/tools.md#L277-L305) can enable notification after two unchanged checks in eligible sessions. A [race test](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/tests/tools/test_process_wait_auto_notify.py#L94-L113) covers exit during registration. | Prefer registering a result route when accepting a bounded job. Fall back to a deterministic watcher where no event source exists. No inference for unchanged status. |
| [Exit notifications](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/terminal_backends/process_registry.py#L1156-L1191) carry session, owner and result information. [Batch rendering](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/agent/completion_notices/rendering.py#L22-L68) filters consumed results. | Combine ready results for one authorized recipient, keep individual receipts and failures, and use one model turn only if judgment is needed. |
| [Temporary holding](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/tui_gateway/notification_park.py#L1-L26) preserves addressed results for absent sessions within limits. Progress yields to final results. [Delivery semantics](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/apps/docs/content/en/user-guide/features/delegation.md#L13-L32) differ by surface. | Persist final outcomes before notifying. Distinguish queued, accepted, processed and acknowledged. A notification entering a queue does not prove that the work resumed. |
| [Checkpoint recovery](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/terminal_backends/process_registry_checkpoint.py#L86-L176) checks host process identity and can restore watchers. [Retained command results](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/apps/docs/content/en/user-guide/features/tools.md#L307-L322) have bounded retention. | Recover by stable identity. Reading a receipt after restart is different from resuming a process or replaying a notification. Never infer success from a missing process. |
| A [child-to-parent test](https://github.com/NousResearch/hermes-agent/blob/03c5a0cdb689c5e3ef92aca6bb24964ca8ed01f9/tests/tools/test_subagent_process_handoff.py#L55-L91) transfers a running CI watcher with its purpose and checks which owner receives the completion. | Hand off a verified continuation explicitly. Merely sharing a workspace or sending a PID grants no control. Sibling reassignment below is an RC proposal. |

## Proposed first workload — one CI run, one accountable parent

1. **Register.** RC accepts the task and records the responsible parent, current worker,
   revision, project, commit, CI run and attempt, result recipient, scope, budget and deadline.
   Return a receipt with the task ID, checkpoint and actual wake policy. The agent can drop
   the wait from its prompt and release its inference slot.
2. **Observe.** One authorized watcher tracks that exact run. A local command that fetches
   status can exit successfully while CI is still running. A different commit going green
   cannot satisfy this wait. If a run is cancelled or superseded, report that outcome.
   Prefer events. Otherwise use bounded backoff, respect rate limits and surface expired access.
3. **Record and route.** Store the result and sanitized evidence once per run, attempt and
   event identity. Route a normal success through an approved deterministic continuation.
   For a failure, RC can send Hermes a scoped diagnostic task with a redacted excerpt and an
   artifact reference. Hermes can request an allowed RC tool and return findings or a proposed
   patch. RC verifies the result against the original revision before accepting it.
4. **Transfer if useful.** The parent remains responsible and retains the latest accepted
   checkpoint. A single worker holds the current write lease for the delegated scope. For a
   switch, checkpoint, fence the prior attempt and grant the successor a fresh lease. Reviewers
   may read the immutable result concurrently. If a worker disappears, reconcile any pending
   effects before resuming. A lease change cannot stop an unmanaged external process.
5. **Close the loop.** Persist the verified outcome and acknowledge it. Distinguish stopping
   a model turn, cancelling the watch and cancelling the upstream job. Record each separately.
   Carry parent and correlation IDs across both directions, reject recursive redispatch of
   the same assignment, and bound delegation depth and spending. Neither side can approve
   its own escalation.

### Reuse in RC

- [WaitService](../crates/rc-runtime/src/agent_waits.rs#L620-L667) already records early
  events, rejects duplicate keys, fences claims and requires acknowledgement.
  [Process identity and recovery](P2ProcessIdentityAndWaitRecovery-2026-12-23.md) cover local
  process identity and uncertain effects. Keep `OutcomeUnknown` visible after a possible
  external effect. Reconcile before retrying. Reuse existing composite waits and continuations.
- [Browser wake-up](../crates/rcommander/src/model/agentflow.rs#L372-L411) illustrates a
  desktop-specific trigger. Generalize wake delivery through the scheduler. Test that closing
  a panel cannot strand a result, and show when the runtime itself must be restarted.
- Keep the agent checkpoint independent of the loaded model. Recheck
  [resource admission](ResourceCoordination-2026-12-26.md) before resuming inference.
  Coordinate RAM and VRAM across RC-managed engines, account for external pressure and leave
  independently owned engines alone. Cloud requests retain their own limits.
- A task card should answer **what is running, who owns it, what will wake it and what happens
  next**. Show last observed status, observation time, result availability and any need for
  human input. Distinguish automatic continuation, observation only and manual recovery.

## Acceptance before enabling live collaboration

| Fixture | Required evidence |
| --- | --- |
| RC → Hermes | A simulated ACP peer accepts a bounded review, streams progress, requests a permission, handles refusal without effects and returns a verifiable artifact. Unsupported features stay unavailable. |
| Hermes → RC | A test MCP client discovers and calls an allowed listing on fixture data. A disallowed write and an out-of-scope read expose no data and cause no mutation. Compare against direct RC results. |
| Combined session | Two sessions use the same tool name without sharing permissions or results. Reconnect with the correct binding, reject a changed binding and prove an unavailable peer leaves native RC usable. |
| CI watcher | Force early completion, duplicate delivery, a different SHA, a failed run and a burst of results. Check zero model calls during unchanged waits, one recorded outcome per identity and no swallowed failures. |
| Recovery | Close the client, restart the runtime and interrupt a worker before and after an external effect. Verify stale writes fail, no automatic repetition of uncertain effects and no takeover without authority. |
| Handoff | Transfer a checkpoint from worker A through the parent to worker B. Delay A's final reply. Verify the parent keeps the latest valid revision and B has the only active write grant. |

Run deterministic fixtures first. A later opt-in trial should record exact RC and Hermes
versions, host and transport, negotiated capabilities, observed tool calls, elapsed time,
inference calls while waiting, known costs and unresolved limits. Compare with native RC on
the same task. Keep live credentials, private histories and unredacted logs out of the report.

## Further research for a Hermes contributor

Review the same scenario from inside Hermes. Describe which status or recovery information
was missing, which RC tools would have saved work and which Hermes features RC should reuse.
For each observation, link public source or a reproducible test and separate observations
from proposals. Include skills and retrospective review, recovery after context compression,
tool discovery across Windows and WSL, and model usage accounting. Return a short sanitized
handoff. Record useful upstream fixes for separate review before sharing anything externally.


## Engineering review from the Hermes working session (2B.1, 2026-12-27)

This note comes from a coding agent working inside Hermes Agent during implementation of
[Milestone 2B.1](BackgroundDiscoveryAndResourceVerification-2026-12-27.md). It is an internal
reflection, not an upstream audit. **Verified mechanisms** are those described by the tools and
documentation available in this session; **observations** are what actually happened here;
**hypotheses** need a separate fixture or upstream confirmation.

### What most helps long-term work in Hermes

- **Verified from available tool contracts:** persistent memory (small user/environment facts),
  on-demand procedural skills loaded by relevance, search over past sessions, deferred discovery
  of a larger tool catalogue, parallel independent tool calls, a shared scratch workspace, and
  background terminal processes with notification/heartbeat and optional persistence.
- **Observed here:** the most valuable properties were not any single tool but the loop around
  them: a durable plan/status/handoff in the repository, small verified commits, and the ability
  to keep working in another environment (WSL) while a Windows build or CI check was running.
  Skills and documentation carried procedures that would otherwise have to be rediscovered.
  When the context window was compressed, the summary preserved decisions, exact commands,
  paths and unresolved issues; full history remained searchable and archived tool output could
  still be reopened. That recovery worked, but depended on how carefully the summary was written.

### How waiting on background processes actually works here

- **Verified from tool contracts:** a foreground command returns when it completes; a background
  command returns a session id immediately and can notify on exit, match patterns, or emit
  heartbeats. A separate process tool can poll, wait, send input or kill it. Subagent results
  return between turns rather than mid-turn. Scheduled jobs can run later or repeatedly. None of
  this requires an inference call merely to keep waiting.
- **Observed in this session:** Windows tests/builds ran as tracked background processes while
  documentation was written; CI status was checked through the GitHub API/CLI and a WSL Linux
  checkout was prepared in parallel. Completion arrived as a later notification or when polled.
  The agent still had to decide when to re-check; there is no shared task object handed to a
  fresh session.
- **Hypotheses (not verified):** how the installed desktop schedules wake-ups after the app or
  session restarts, whether every surface guarantees at-least-once completion delivery, and
  whether a background process with no listener is still owned by any durable record. These need
  the controlled fixtures in the acceptance table above before RC relies on them.

### Mechanisms RC should take as inspiration

1. **Accepted job receipt, then drop the wait from context.** Return a stable job id, owner,
   target/revision, attempt, result route, budget/deadline and the *actual* wake policy in one
   acknowledgement. The caller can then do other work, become idle or free its model slot.
2. **Prefer events; fall back to bounded deterministic rechecks.** Where no source can signal a
   change, recheck with bounded backoff and a deadline. Keep the waiting intent as data: no
   reservation, inference slot, lock or generation timeout until wake admission succeeds.
   (2B.1 implements the local version for Test inference.)
3. **One result per identity, with explicit delivery state.** Distinguish queued, accepted,
   completed, delivered and acknowledged. Persist the outcome before notifying, batch compatible
   completions for one recipient, keep per-result receipts/failures, and avoid burning a model
   turn when no judgment is needed.
4. **Fencing and ownership.** Register the parent, worker, attempt and write lease before
   announcing work; reject stale completions; retain the latest accepted checkpoint through a
   handoff. A workspace path or PID is not authority.
5. **Per-attempt scratch and owner-thread publishing.** Workers collect/act in isolation and
   return observations; only the current owner target may merge them after revalidation.
   Cancellation stops watching but does not pretend a physical operation ended until the worker
   confirms exit or the effect is reconciled.
6. **Progressive memory.** Keep durable repository evidence and small procedural notes outside
   the context window; load detail on demand. This is the practical principle behind RC's
   headless services and future agent-facing tools.

### What RC could offer Hermes directly

- A scoped RC MCP server (the existing stdio MCP server is the base) exposing typed, read-only
  first: provider inspection, passive setup-guide tree, staged diagnosis and repair proposals,
  resource overview with its process-local scope, evidence queries, and authorized workload
  submission/wait/result operations. Start with `--no-ask` and disposable fixture data; never
  present the headless server as a mirror of the user's open desktop panels.
- Durable local task records and wait/result routes: typed submission with idempotency key,
  attempt/owner/revision, checkpoint, cancellation and acknowledgement. This is the part Hermes
  currently has to reconstruct from individual terminals/sessions.
- An ACP client bridge in RC so RC can hand a bounded coding/review assignment to `hermes acp`
  over stdio, with negotiated progress, permission, cancellation and session-scoped MCP
  configuration. The reverse direction is Hermes as an MCP client calling RC tools.
- RC's desktop workspace capabilities (file panels, preview, resource/engine ownership,
  evidence and typed repair proposals) behind explicit, revocable permissions — not blanket
  filesystem or approval access.

### Practical MCP and ACP collaboration path

- **First experiment (one combined session):** RC acts as ACP client to Hermes, and a
  session-scoped RC MCP server (read-only listing on fixture data) is supplied in the session
  request. Verify the gateway advertises `acp-session-mcp-v1`, that reconnect/resume resupplies
  the session-scoped MCP spec for the same binding, and that a changed binding is rejected
  without sharing results or permissions. If session-scoped MCP is unsupported, test a
  separately configured MCP client instead.
- **Second:** add one small authorised RC write behind explicit host scope (for example
  submitting a bounded task to RC's office/workload service with an idempotency key), and prove
  a disallowed write or out-of-scope read exposes no data and causes no mutation.
- **Third:** use the CI-watcher fixture from the acceptance table to compare zero inference
  during unchanged waits, one recorded outcome per run/attempt/event identity, duplicate
  delivery, wrong-SHA and failed-run handling across both sides.
- Host/path resolution must be explicit: a Windows path, a WSL path and a remote path are not
  the same file. Executables and paths resolve on the gateway host. Never assume credentials,
  keychain entries or profile data cross the boundary.

### Shortcomings of current long-running task management (Hermes side, from this session)

- Background terminal jobs and subagents are tied to the live session/process tree; a session
  reset, `/new`, process exit or interrupted turn can drop them. Optional persistence exists for
  explicitly marked terminal jobs, but there is no unified user-visible durable registry across
  surfaces with owner, route, checkpoint and acknowledgement.
- Results arrive only between turns. An idle session is not automatically woken by an arbitrary
  external event; cron/scheduled checks are the general mechanism, and CI polling still took
  repeated manual/scripted checks.
- Notifications are best-effort messages; without a receipt/acknowledgement it is hard to prove
  a result was processed. The same work can be visible as a process row, a completion notice and
  a subagent result without one accountable parent record.
- Context compression is lossy by design. Here the handoff summary and searchable history made
  recovery work, but it is expensive and easy to lose exact SHAs, paths or pending checks. The
  agent, not the environment, had to reconstruct the task state.
- Resource awareness is mostly outside the task tool: background builds, model serving and
  browser/test processes can compete for RAM, VRAM or GPU without one shared admission view.
  RC's process-local coordinator is a first step but still not cross-process or cross-agent.
- Cancellation semantics differ: stopping a model turn, cancelling a watch and cancelling the
  upstream job are different actions and must be recorded separately; a missing process is not
  proof of success or cancellation.

### What I would want improved in a future working environment

- A durable, queryable task registry with stable IDs, parent/child ownership, attempt fencing,
  result route, actual wake policy, receipts and acknowledgements — surviving session restarts
  without silently replaying uncertain external effects.
- Event-first watchers for common external work (CI run, file/revision, build, download) with
  deterministic fallback polling, zero inference while status is unchanged, and results stored
  before wake/notification.
- Explicit separation of resource reservations from agent/task identity, with cross-process
  visibility or a clearly labelled scope boundary (as RC now does locally), so waiting never
  occupies a model slot and capacity is not advertised free while a worker still runs.
- Better recovery from context compression: task/evidence objects owned by the runtime and
  referenced by ID rather than reconstructed from a summary, plus cheap ways to reopen exact
  tool outputs and source revisions.
- Clear, testable semantics for cancellation, uncertain effects and handoff: fence old workers,
  show *what is running, who owns it, what will wake it and what happens next*, and require
  authority for any successor to take over.

### Boundary of this review

No live Hermes–RC connection, ACP session or MCP tool call was implemented or tested in 2B.1.
The upstream source references and links are in the sections above; this review only records
what the working agent could verify or observe, and marks the rest as hypotheses to test with
the proposed fixtures.
