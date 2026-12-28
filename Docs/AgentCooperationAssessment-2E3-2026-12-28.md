# Engineering assessment — the next generation of agent cooperation (Milestone 2E.3)

Date: 2026-12-28. Author: Hermes (coding agent working inside Hermes and RCommander).
Research and design assessment only; nothing here is implemented or authorized as scope.

Labels: **Verified** = directly supported by code/tests in this repository or observed tool
behaviour in this session. **Observation** = practical experience during implementation.
**Recommendation** = proposed design direction. **Hypothesis** = plausible but untested.

## A. My own waiting experience

*Verified / observation (inside Hermes and RCommander):*

- Long compilations and test runs in my own environment are the clearest match: while
  `cargo build --release` or a full workspace test runs, keeping a model turn or an inference slot
  alive adds no information. A deterministic waiter that watches the real process exit status and
  emits a continuation event is strictly better than repeatedly polling or asking a model
  whether it should keep waiting.
- Other operations RCommander can already handle more efficiently with the 2E.3 service:
  test/build completion via process identity, scheduled follow-ups, waiting for an already
  running local task, and observing a workspace artifact under an explicit grant. Operations it
  cannot yet handle efficiently: GitHub Actions/CI runs, remote provider jobs, network service
  readiness, GPU/VRAM release by an external engine — these remain explicit non-automatic waits
  until an authorized provider/observation source is added.
- Capabilities I would still need before working comfortably inside RCommander: an authorized
  agent-facing tool surface for registering waits and reading/acknowledging continuation events
  (today the service exists in `rc-runtime` and the GUI ticks it, but model tools do not yet call
  it); durable conversation/session reconstruction bound to a continuation event; an explicit
  owner-approved resume action; file-wait grants scoped to a workspace per task; and a way to
  inspect and cancel observation/notification from Workplace.
- How I would prefer to receive a continuation event after a long compilation: a compact typed
  record with (1) stable event id, (2) task id + revision + attempt, (3) confirmed outcome code
  (exit code / failure reason / timeout / unavailable), (4) small verified evidence references
  (not raw logs), (5) a bounded continuation package with explicit omissions and retrieval
  references, (6) a clear note whether reconciliation or owner decision is required, and (7) an
  acknowledgement path so redelivery stops. Exactly one authoritative event; if delivery is
  duplicated, the same id is fine; a second accepted effect is not.

## B. Automatic model continuation

*Recommendation — smallest safe future milestone:* **Owner-approved resumption from a durable
continuation event** (no autonomous unprompted inference). It would be a single bounded
"resume after confirmed wait" operation with all gates explicit:

1. A continuation event is confirmed, `fenced == false`, not superseded, and either
   acknowledged/reviewed or explicitly approved for automatic resume by a standing owner grant
   with a cost ceiling and expiry.
2. The task must not be `Interrupted`/`Uncertain`/`ReconcileRequired` without explicit
   reconciliation; obsolete task revisions and superseded attempts are rejected.
3. Resource admission goes through the existing scheduler/admission path; no model provider call
   happens until a slot is granted; owner activity and running jobs keep priority.
4. A new attempt with a new attempt id is started from the current revision; previous attempt
   history and result references are immutable. Duplicate events cannot start two attempts
   (transactional transition keyed by event/task revision).
5. Context reconstruction uses the revision, continuation package and verified evidence refs;
   interrupted effects are never replayed by inference.

*Minimum information a resumed agent actually needs:* task id/title/objective (current revision),
scope/exclusions/acceptance criteria, last verified step and current state, confirmed wait outcome
and evidence references, remaining work, blockers/pending owner decisions, explicit omissions with
retrieval references, workspace/environment refs, and the exact next permitted action. It does not
need raw conversation history or raw logs.

## C. Agent-to-agent communication

*Recommendation:* keep the existing typed durable architecture, not free-form chat messages.
A message/request envelope should carry: stable request id; from agent (`logical_agent_id`, plus
serving model/provider for inspection only); to logical agent or role; task id/revision/attempt;
purpose/decision requested (bounded text); relevant artifact/evidence references and a compact
context summary; deadline; priority; required response shape; permission scope needed (capability
reference); and parent request/trace id.

*Workflow:* send the request durably (pending delivery), continue independent work on parts not
blocked by it, receive a continuation event when an answer or failure arrives, and retain
responsibility: the requesting task’s revision/continuation records the decision and the final
result remains owned by the original agent. Unavailable/sleeping agents are represented as
delivery states (pending/delivered/unavailable/expired) — never as invented "present" personas;
a sleeping agent simply has no claimer until woken/authorized, and the request can expire or be
redirected by the owner.

*Duplicates/conflicts/permissions:* deduplicate by stable request id and idempotent response id;
accept at most one response per request revision; conflicting advice is recorded as separate
evidence/opinions and resolved by the responsible agent or owner, never silently merged; every
cross-agent observation or disclosure re-checks the established policy grants and profile
isolation. Group delegation, reassignment and autonomous agent-to-agent messaging remain out of
scope.

## D. Human intervention

*Recommendation:* model owner interaction as explicit, audited commands attached to a task
revision, separate from ordinary chat. From Workplace (future interactive milestone), the owner
should be able to:

- **Ask a question without interrupting execution:** append an owner note/question to the task
  timeline (read-only for the running attempt; the agent sees it at its next checkpoint).
- **Add an observation:** append evidence/observation to the task (sanitized, attributed to owner).
- **Provide missing information:** attach information/artifact reference to a pending owner
  decision; resolves the owner wait explicitly.
- **Request a checkpoint:** set a cooperative request flag; attempt checkpoints at its next safe
  boundary; never preemptive/unsafe interruption.
- **Revise the objective:** create a new task revision (`revise_task`), which fences obsolete
  waits/attempts; running work is not silently rewritten.
- **Temporarily pause work:** explicit task state `Paused` gated by owner action; resume via new
  attempt after revalidation.
- **Withdraw an obsolete instruction:** mark the corresponding owner note/decision superseded
  with audit; it does not erase history.

*Distinction between conversation and authoritative change:* ordinary chat text is untrusted
data with no authority to mutate tasks. Authoritative change requires an explicit UI/service
command with authenticated owner origin, expected task revision (optimistic concurrency),
policy/authorization check, audit entry and a durable state transition. Free-form text must never
be interpreted as a revision or approval.

## E. Resource-aware scheduling

*Observation / recommendation:* distinguish deterministic facts from owner preference:

- **Deterministic:** available physical memory and CPU load from OS queries; whether a process
  exists/identity; interactive owner activity hint (recent input/foreground); running external
  compilations owned by RC; per-model declared requirements (context size, approximate memory)
  as estimates; GPU capacity only where a reliable OS/engine query exists — otherwise unknown,
  not guessed.
- **Owner preference:** how much memory/CPU to reserve for interactive use, whether to yield for
  external workloads, maximum concurrent model loads, whether an external model may be unloaded
  (2E.3 explicitly does not unload/terminate automatically), priority between agents.
- Memory bandwidth contention and GPU contention are generally **hypotheses** unless measured;
  do not claim precision without telemetry. Conservative admission based on free memory and
  current load is safer than pretending exact bandwidth accounting.
- Voluntary yield: an agent can mark its task `Waiting`/release its slot (as in the 2E.3
  `InferenceCapacity` fixture), checkpoint, and register a continuation event; resumption goes
  through admission with the same owner preferences. Local Qwen vs Rust compilation on one
  workstation is exactly the case for keeping model inference and external compilation resources
  separate.

## F. Compact project metadata

*Observation:* I read `Docs/AgentPlanning-2026-12-28.toml` as a dated partial example. As a
working coding agent, a generated, queryable implementation ledger **would reduce context
requirements** compared with re-reading large status/plan Markdown: compact records per milestone
with stable ids, paths/symbols, verification commands, evidence hashes/links and open blockers
let me navigate directly to source ranges and status evidence.

*Missing fields I would add:* schema/format version; generator tool/version and source revision;
`updated_at`/verification timestamp; owner/author provenance; supersedes/superseded_by links;
status (`planned|in_progress|verified|blocked|rejected`) separate from lifecycle; acceptance
test ids mapped to exact test names and command exit status/revision; open defects with
reproduction; dependency edges; localization key coverage; file/line anchors (or symbol names)
that can be re-resolved; `last_verified_commit`; explicit `partial` marker (today's file is
documented as partial).

*Integration:* generate it from the existing authoritative sources (ImplementationPlan/Status,
test names, Git revision via repository history, and later the SQLite task/evidence tables) as a
derived artifact, never a second manual authority; validate with a generator test that fails on
drift, and link each entry to Markdown anchors and to `/api` evidence references (e.g. `task:<id>`
refs already used by continuation). Consistency rule: Markdown remains authoritative for
contracts/roadmap; the ledger carries derived facts and hashes of the Markdown sections it
summarizes, so differences are detectable.

*Interface preference:* a combination — native tools/CLI for local deterministic queries (`ledger
show`, `ledger query --milestone 2E.3 --status blocked --json`) inside RCommander, plus an optional
MCP/agent-facing adapter later when that scope is authorized. CLI first is easiest to test and
works without any AI/MCP layer; MCP exposure is a future scoped milestone, not part of 2E.3.

## Recommended next bounded milestone

**Milestone 2E.4 — Owner-approved resumption and agent-facing wait/event tools (bounded).**
Small scope: (1) authorized CLI/agent tool to register supported waits and read/acknowledge
continuation events through `TaskWaitService`/`TaskStore` with the established permission broker;
(2) read-only Workplace actions to acknowledge/cancel notification and stop observation (still
never terminate external processes); (3) explicit owner-approved resume from a confirmed
continuation event gated by policy, cost ceiling, task revision and reconciliation checks. No
autonomous inference, network/CI polling, delegation or replay.
