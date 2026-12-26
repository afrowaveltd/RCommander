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
