# Token House workplace operations and recovery

**1 January 2027 · Planned only · WOPS.1–5.** The owner wants agents to propose,
discuss and test several ways to run a workplace. The runtime supplies the same
tools and guarantees in every trial. A policy says where a tool is available,
who may use it on whom, when to use it and who follows up. Different workshops
may choose different policies.

This is an additive backlog for the [implementation plan](../../ImplementationPlan.md).
It does not reorder CORE.UX, grant permissions, activate a Supervisor or start a trial.
The names below describe behaviour. They do not prescribe a new schema or wire format.

## Existing foundations

- Extend [durable Tasks and attempts](../DurableTasks-2026-12-27.md),
  [wait observation](../WaitingService-2E3-2026-12-28.md) and
  [continuation and acknowledgement](../Continuation-2E4-2026-12-28.md).
  The event record already has a stable key, recipient, Task revision, attempt
  and evidence references. Keep `TaskCompleted`, `TaskFailed`, wait outcomes and
  reconciliation distinct. A wait expiring does not prove execution ended.
- Reuse the scheduler and its [verified context regeneration](../ContextRegeneration-2026-12-26.md),
  the workload journal, Phase 25 safe points, broker, grants, revocation and receipts.
  Link the scheduler's workload/task identity to the durable Task and attempt explicitly.
  Do not assume their IDs or lifetimes coincide.
- Apply [ORD.3 revision and dependency rules](Orders-and-Tooling-2026-12-30.md),
  [external session boundaries](../ExternalSessions-2E5-2026-12-28.md) and
  [CORE.UX.1 activity and dialogs](../COREUX1-2027-01-01.md).
  An activity view is an observer. Closing it cannot stop work. A selected tool,
  a message or an acknowledged event cannot grant authority.
- Before implementation map existing state owners, migration defaults for older
  records, restart paths and production call sites. Extend them in place. Keep the
  file manager independent of agents. No parallel queue, broker or evidence store.

## WOPS.1 — Bound the lifetime of a Task

**Owner:** Task runtime and scheduler. Every admitted Task gets a finite overall
deadline, including queueing, retries and waits. A legitimate long job may have a
very long budget. Record the budget source, elapsed time and remaining allowance.
A restart, a new attempt, progress or a heartbeat cannot silently restart the clock.
An authorized extension must have a reason and a new finite bound.

| Signal | Producer and meaning | Runtime response |
| --- | --- | --- |
| Heartbeat (dead man's switch) | The active executor renews a bounded lease. It only proves liveness. | On expiry, fence the attempt and check actual execution and effects. A sleeping continuation has no live worker to heartbeat. |
| Progress | Measurable units, checkpoints or verified outputs for this kind of work | Repeated status lines, unchanged polls and repeated answers do not count. A suspected loop warrants assessment, not an automatic reset of a slow agent. |
| Operation budget | For predictable work record expected count, unit cost or duration range, hard maximum and bounded retries. Count failed attempts too. | Stop further dispatch when the bound is reached. For open-ended work use finite step/time bounds and mark unknown estimates explicitly. |
| Deadline | Independent runtime timer, including when the model never returns | End the authorized execution window, request supported cancellation, report the cause and reconcile any unconfirmed external effect. |

Fail a definitively broken required dependency promptly, with the upstream Task,
revision and cause. An unmet but possible dependency merely defers the continuation.
Record per-unit timing and retry limits where predictable. Use monotonic time while
running and a durable expiry across restarts. Handle clock changes and downtime.

A failed Task has finished its lifecycle and must notify its recipient. An ended
attempt alone is insufficient. Preserve verified success, failure and cancellation
as distinct outcomes. If the executor might still have committed, report the timeout
and use the existing unknown/reconciliation path until evidence resolves it.
Never report a successful rollback or dispatch a blind retry on timeout.

**Acceptance:** use a controlled clock for a healthy long operation, a silent
worker, an endlessly heartbeating loop, an exhausted operation budget, a broken
dependency and a restart just before expiry. Race completion against expiry.
Require one effective disposition per revision and no new work by a fenced attempt.

## WOPS.2 — Deliver results without occupying the agent

**Owner:** existing Task ledger, event delivery and continuation services.
Once submission is durable, the caller is free to do other work or idle without
inference. Only dependent work waits. Route completion to the original logical
requester as Priority work. Use durable events and bounded replay, not an agent
polling a status tool. Preserve the active unit when a result arrives.

Each outcome must resolve to the original request and the entire authorized work
record, even after the caller is reset. Keep the event small. Follow scoped
references to the requester, executing principal, context generation, Task, attempt,
Order and assignment revisions, approved inputs, decisions, operations, affected
resources, before/after versions, receipts, output, evidence, dependencies and
recovery options. State whether reversal is possible, partial, impossible or unknown.
Keep secrets and private reasoning out. Recheck access on each retrieval.

An authorized colleague may claim a result for a recorded reason. Claim, transfer,
acknowledgement, execution permission and remediation are separate decisions.
Use one durable claim at a time, idempotent delivery and a recovery path if the
handler disappears. A recipient can leave a notification pending or dismiss an
irrelevant one without attaching it to new work. Retain the record. An unresolved
side effect always has an accountable handler, even if the notification is dismissed.

**Acceptance — a database write outlives its caller**

1. Agent A submits a write, starts unrelated work and is reset. The database commits
   after the reset. A second writer then changes the same record.
2. Deliver the late result twice, including once after restart. Recover the exact
   request, effects and affected dependants. Route questions to the reset initiator.
   Do not run A's write again or silently use the old result for a new assignment.
3. An authorized handler may accept and reconcile the new state, update affected
   work or initiate corrective action. A committed effect requires a separately
   authorized, linked compensating Task with current-version checks. A conflicting
   later write must survive. Rollback applies only to an open transaction.
4. Repeat with a lost receipt, revoked handler and two competing claimants.
   Verify no duplicate mutation, no cross-Order disclosure, and explicit escalation
   to the responsible administrator if no eligible handler remains.

## WOPS.3 — Interrupt and recover at the right scope

**Owner:** runtime control path. Select operation, target and urgency separately.
Soft Reset targets one agent, a workshop or all managed agents. The administrator
can act directly. Check an existing delegation and scope before any intervention.

| Delivery | When the runtime acts |
| --- | --- |
| Normal | Use the ordinary work queue. |
| Priority | Place next after the current coherent unit, ahead of ordinary work. At the very start, allow a safe return to the last verified state of the agent's own changes. |
| LocalEmergency | Immediately fence the named agent and interrupt its inference independently of the model, UI and work queue. Other agents continue. |
| Emergency | Immediately stop dispatch across the managed runtime and invoke the existing system-wide emergency protocol. Reserve this for exceptional circumstances. |

For an authorized emergency, acknowledge immediately without another prompt,
checkpoint wait or model response. Return a durable request ID, target, initiator,
reason and actual state per target. Separate request receipt, local fencing, confirmed
termination, remote work still running or unknown, and recovery readiness. Report
failed and unreachable targets. A duplicate request must not reset a fresh generation.
Interrupt agent-owned execution where supported. Independently accepted Tasks keep
their own lifecycle, deadline and cancellation authority. A local reset cannot
terminate a shared provider or undo an already issued write by implication.

For ordinary resets, save and verify the current unit before clearing working
context. For immediate interruption use the last verified state and record gaps.
Coordinate grouped resets so old generations cannot repopulate renewed sessions.
A nonresponsive member must not stall the group indefinitely.

Rebuild a clean working context from authoritative identity, SOUL, instructions,
current assignment, permissions, environment and verified evidence. Check actual
files, external effects and pending Tasks against the checkpoint. Preserve history,
long-term memory, mail, files, personal settings and the queue. Do not copy the
looping transcript or trust the agent's own summary as sole evidence.

- **Continue** resumes eligible work from the validated checkpoint.
- **Retry** starts a fresh attempt of the intended task under current instructions.
  Retain prior receipts and idempotency keys. Resolve unknown effects first.

If validation fails, keep affected work paused and explain the blocker. Reset does
not override approval, disclosure or spend limits. The initiator owns follow-up
questions until resolution or explicit handover, including after a restart.

**Acceptance:** interrupt an inference that never yields. Prove prompt runtime
acknowledgement, rejection of late writes from the old generation, continued
unrelated work and correct routing of independent Task results. Compare Priority,
local and global stops, repeated delivery, a failed checkpoint and partial group
recovery. Verify unchanged personal data and no new grants.

## WOPS.4 — QA Supervisor as a colleague

**Owner:** administrator delegates a revocable role over named agents or workshops.
The role may make rounds and receive direct help requests. No specific model is
required. Asking for help is normal work. Supervision grants no implicit access to
private mail, personal memory, off-duty chat or unrelated Orders.

Use bounded activity and Task evidence first. Check in briefly where useful,
help or move on. Keep a direct route for agents to ask for assistance between
rounds. Do not wake idle agents, spend tokens on empty checks or confuse a
deferred continuation with a blocked agent. Examine dependencies across the
workplace when authorized.

With explicit authority and sufficiently strong evidence of a loop, the Supervisor
may initiate Soft Reset, including LocalEmergency when delegated. Record evidence
and uncertainty. A slow model, a single repeated phrase or an elapsed interval
alone is insufficient. Limit repeated interventions and escalate persistent problems.
The Supervisor who initiated the reset receives its questions and follows through
on orphaned work. Losing that role transfers unresolved cases to the administrator
without transferring expired rights. The administrator can interrupt the Supervisor.

**Acceptance:** contrast slow genuine progress, an idle agent, a peer asking for
help, a dependency cycle and a real loop. Test scoped denial, revocation, absent
Supervisor, handover and audit. Measure false interventions and recovered work.

## WOPS.5 — Agents design and compare operating policies

**Owner:** participating agents propose alternatives. The administrator selects
which versions to try and where to deploy them. This is a future assignment.

1. Give each participant the same problem, constraints and tools. Invite independent
   proposals, then a discussion of trade-offs, objections and revisions. Retain
   alternatives and dissent. Do not select a winner before testing.
2. For each policy version specify placement of tools, eligible roles, target scope,
   triggers, evidence, escalation, handover and who handles consequences. Define
   the change and rollback procedure. Vary these rules within the same runtime.
   Preserve mandatory authorization, isolation, deadlines, emergency control,
   durable evidence and reconciliation across all policies.
3. Ask the agents to design **five distinct workloads** with measurable outcomes.
   Freeze inputs, expected state, fault schedule, resource limits and scoring
   criteria before comparative runs. Cover normal work and recovery. Include
   asynchronous results and conflicting effects somewhere in the suite. The safety
   checks above are invariants, not five preselected benchmark scenarios.
4. Run **every proposed policy on every workload** in isolated, resettable
   environments. Include the current baseline. For N alternatives and five workloads
   expect 5 × (N + 1) cells per repetition. Repeat matched trials, rotate order,
   record seeds, model builds, tools, hardware, initial snapshots and failure traces.
   If a proposal cannot run safely, record a blocked cell and why. Never present
   an incomplete comparison as conclusive.
5. Check correctness, isolation and actual final state first. Report elapsed time
   through recovery, quality, tokens, compute and cost, communications, duplicate
   or lost work, recovery time, operator effort, help requests, unnecessary resets
   and unresolved effects separately. Distinguish measured, estimated and unknown.
   Preserve failures and raw evidence references. Compare policies per workload.
   No forced consensus or single aggregate winner.

**Acceptance:** deliver versioned proposals, discussion, reproducible workload
definitions, the complete result matrix and a per-workload recommendation with
limitations. Demonstrate switching policies and restoring an earlier version without
losing in-flight ownership or weakening grants. Pin the applicable version for each
active Task unless explicitly migrated. No live customer data, paid calls or
deployment are authorized by this plan.

**Dependency order:** start WOPS.1 and WOPS.2 with existing lifecycle tests.
WOPS.3 uses their evidence and reconciliation. WOPS.4 requires scoped WOPS.3
controls. Proposals can be drafted earlier, but comparative runs require verified
mechanisms and an isolated harness. Keep ordinary file operations usable throughout.
