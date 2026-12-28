# Engineering assessment — designing our future working environment (Milestone 2E.2)

**Date:** 27 December 2026 · **Author:** Hermes (coding agent collaborating on RCommander)
**Status:** Documentation only, written after implementing Milestone 2E.2. It proposes no new
work and grants no new authority.

Following the 2E.1 assessment, statements keep four explicit kinds: **Verified fact** (checked
against the repository, tests or tool output), **Observation** (first-hand experience during
this implementation), **Recommendation** (a concrete proposal for a future bounded milestone)
and **Hypothesis** (plausible, not yet demonstrated). Statements about Hermes' own working
process describe observable behaviour and tool use, not provider internals.

## A. Agent workbench — what I need when starting or resuming

**Verified fact.** The durable task record and continuation package already answer: stable
task id, title, objective, state, current revision, responsible logical agent, parent/child
links, current attempt, latest checkpoint, latest verified result, waiting conditions,
evidence references, and the recommended next action (`crates/rc-runtime/src/task_continuation.rs`,
`crates/rc-runtime/src/durable_tasks.rs`). A representative continuation for the fixture tasks
serialises well inside 4 KiB because large evidence stays by reference.

**Recommendation — immediate (always in the first response).**
1. Objective and current scope, plus explicit exclusions.
2. Task state, revision, current attempt and whether the last attempt was interrupted or is
   awaiting reconciliation (never inferred from a summary).
3. Latest accepted checkpoint (`id`, one-line summary) and the last *verified* result.
4. Active blockers, pending owner decisions and the exact waiting condition with its last
   observation, if any.
5. The recommended next action and the workspace/repository revision it applies to.
6. Permission names the work requires (not credentials, not raw grants).

**Recommendation — discoverable on demand.**
- Full revision history and acceptance criteria (`list_revisions`).
- Attempt history including termination reasons and recovery classification.
- Evidence metadata and bounded content retrieval (`EvidenceStore::read_bounded`).
- Related proposal summaries and their 2E.1 review state.
- Parent/child task summaries and activity rows around the last confirmed step.

**Observation.** On resuming this milestone after context compaction, the handoff that worked
best was a small structured record with stable references (file paths, command ids, test
names, commit SHAs) plus an explicit list of what was *not* verified. Pasted logs and diffs
were large and stale; re-querying the repository was more reliable than reading them.
Transcripts were never authoritative.

**Hypothesis.** Most coding-task resumes need less than 2–4 KiB of structured state plus
targeted reads, because the workspace itself is the big external memory. Continuation packages
larger than that are usually a sign that summaries are duplicating evidence instead of
referencing it.

## B. Owner intervention during execution — without losing verified work

**Recommendation.** Keep every intervention as a durable, attributed event on the task rather
than an out-of-band message into a live model context:

| Owner intent | Safe mechanism | What must be preserved |
| --- | --- | --- |
| Ask what the agent is doing | Read-only question against the continuation package and latest activity; the answer is recorded as a descriptive activity row, not a state change | Nothing changes; question and answer are bounded text |
| Provide information | Append a referenced note/evidence item (`EvidenceStore`) and point the continuation at it | Prior revision, checkpoint and evidence remain immutable |
| Correct the objective | Create a new task revision (`revise_task`) with a `change_reason` | Old attempts/results stay readable but cannot satisfy or overwrite the new revision |
| Change priority | Ordered owner-side queue field, not a rewrite of task state | Existing waiting conditions and attempts are untouched |
| Pause | Explicit transition to `Paused` with a checkpoint first where possible | Checkpoint is durable before the pause is announced |
| Request a checkpoint | Agent or owner records a `CheckpointReference`; no attempt restart is required | Resume reads the checkpoint; the attempt history is not truncated |
| Transfer responsibility | Future milestone: fence the old attempt, reconcile uncertain effects, then start a new attempt bound to a new responsible agent | Old attempt stays `Interrupted`/terminal; parent keeps visibility |

**Verified fact.** 2E.2 already enforces the two key invariants behind that table: invalid
lifecycle transitions are rejected (`TaskError::InvalidTransition`), and a result from an
obsolete revision or attempt is refused (`lifecycle_rejects_invalid_transitions_and_revision_invalidates_stale_results`).
Reconciliation never starts a replacement attempt on startup.

**Recommendation.** Until a dedicated control surface exists, Workplace stays observational and
owner actions continue through the existing owner-controlled surfaces (Setup Guide, Security,
task record API). Do not add "reassign", "kill" or "inject instruction" buttons to activity
text; treat all displayed process titles and task text as untrusted data.

## C. Multiple cooperating agents

**Recommendation — share automatically (through the task store, not chat).**
- Task identity, title, objective, accepted revision and acceptance criteria.
- State, waiting conditions and recommended next action.
- Checkpoint ids/summaries and verified result references.
- Evidence *references* (id, label, digest, size) and permission names required for the next
  step.
- Who is responsible for which task and the parent/child dependency graph.

**Recommendation — keep private or restricted.**
- Model conversations, private reasoning, raw tool transcripts and unrestricted command output.
- Credentials, wallet contents, authorization headers and full configuration snapshots.
- Another profile's tasks; content-disclosure-restricted workspaces; evidence bodies beyond the
  caller's permission and byte bound.
- Draft attempts that have not been accepted as evidence or a result.

**Recommendation — conflict handling.**
1. One writer per task: attempts are the unit of ownership; a stale attempt cannot record a
   result after a revision change or after being fenced.
2. Duplicate work is detected by explicit supersession/relationship records and by stable task
   keys; the coordinator merges or cancels duplicates knowingly, never silently.
3. Unfinished work stays with the task and its parent, not with a conversational session. If a
   child attempt dies, the parent sees `Interrupted` + `ReconcileRequired` and remains
   responsible.
4. Conflicting file edits belong to the repository's normal review flow (diff/merge/owner
   decision), not to the task store; the task records the evidence and the verified result.
5. Results are accepted only through typed evidence mechanisms; a child completing its own
   assignment never marks the parent complete (verified by test I).

**Observation.** The parent/child schema and continuation already express delegation without
implementing autonomous spawning. That boundary is useful: it let this milestone deliver durable
relationships and validation without inventing an agent scheduler.

## D. Waiting and event-driven continuation — smallest useful next milestone

**Verified fact.** 2E.2 records typed waiting conditions (`WaitKind`, event source, wake policy,
deadline, next deterministic check, cancellation semantics), observes them with zero model
inference, keeps duplicate notifications idempotent, treats timeouts as non-completion, and
reports transient observations as `ObservationUnavailable` after restart.

**Recommendation for the next bounded milestone (working name: deterministic waiter).**
1. One local waiter (a background thread or scheduled OS task, no model call) that evaluates
   *deterministic* wait kinds already representable: process exit (via `rc_core::process_identity`),
   file availability, scheduled time, and another task's completion.
2. Persisted `next_check_at`; the waiter wakes only when due or when an event source signals.
   No inference slot is held while waiting.
3. On satisfaction/failure/timeout, record the outcome once (notification key) and produce a
   **continuation event** targeted at the task/owner surface — a durable inbox row, not a model
   call by itself.
4. If RCommander was closed, the first startup pass compares the last observation with current
   reality (process gone? file present? CI result fetchable only via explicit owner action) and
   emits either a verified change or `ObservationUnavailable`. It never auto-resumes model work.
5. Lost notifications are detected by comparing last known wait state with the source's current
   state; external services that are unreachable remain `ObservationUnavailable` with the last
   observation and timestamp, not "still running".
6. Owner approval waits remain `AwaitingOwner`; resumption requires an explicit owner action
   through an authorized surface.

**Hypothesis.** That waiter would remove most polling inference for compilation, tests, CI and
background commands while keeping the safety properties already tested: no replay, no false
completion, no hidden permission, and no model slot held during the wait.

## E. Knowledge retrieval — compact procedures for a query like `git push`

**Verified fact.** Repository guidance already lives in skills with small entry points and
linked references, loaded on demand; this milestone's continuation package follows the same
"small index + large evidence by reference" shape.

**Recommendation — retrieval flow for `git push`.**
1. The catalogue matches the query against procedure titles, triggers and scope tags, returning
   a compact list: id, one-line purpose, applicable environment (e.g. RCommander repo,
   Windows bash/MSYS vs POSIX), required permissions, last verified date, confidence/health.
2. The agent selects the procedure whose scope matches (this repository's `main`-branch,
   verify-then-push workflow, not a generic GitHub tutorial).
3. The entry response contains the short ordered checklist plus references to extended notes
   (hosted CI watch steps, recovery on push rejection). Details are fetched only if needed.
4. Execution stays inside the normal permission broker: a procedure can *request* a capability
   name, never grant one. The procedure records each executed step's evidence via existing
   evidence/receipt mechanisms.
5. After execution, the result is recorded against the procedure version: success/failure,
   environment, observed deviations and evidence id. A failed or superseded procedure becomes
   `needs_review`/`retired` (never silently deleted); corrections create a new version with a
   reason and keep the old one for audit.
6. Secrets and repository-specific private paths never enter procedure bodies; procedures store
   stable command shapes and setting *keys*, not credentials.

**Hypothesis.** A small SQLite table set (procedure/version/scope/permission-names/last result)
would be enough for the first catalogue; a separate knowledge graph is unnecessary now.

## F. Workplace usability review (implemented first version)

### 1. From a human observing several agents

**Useful (verified by implementation and UI smoke tests).**
- Agent strip with avatar fallback, state word + colour, task counts and last confirmed
  activity; idle agents clearly do not look busy.
- Background-operation tabs that show the awaited operation, owning task/agent and honest
  observation notes after restart.
- Bounded activity feed with confirmed vs descriptive badges and agent filtering that keeps
  the current selection stable while new events arrive.
- Task detail showing attempt history, latest checkpoint, evidence references and a compact
  continuation package with copy-to-clipboard; proposal detail reusing the 2E.1 read model and
  linking to the Setup Guide for decisions.

**Unnecessary complexity / risks to watch.**
- Too many raw ids in detail can overwhelm non-technical owners; keep the technical fields
  collapsible in a later polish pass.
- The narrow layout stacks activity above detail; a future version may prefer tabs there.

**Missing information / improvements.**
- No explicit "owner action" queue beyond awaiting proposals; pending owner decisions inside
  continuations are visible only in task detail.
- Evidence preview is reference-only in the UI (content is retrievable through the model API
  with a byte bound); a bounded preview dialog would help debugging.
- Waiting-condition next-check times and deadlines are present in data but not yet shown as
  relative countdowns.

### 2. From an agent whose work is being observed

**Useful.**
- The continuation package is exactly the resume surface an agent needs; it is derived from
  authoritative records rather than a separate summary that could drift.
- Honest states (`Interrupted`, `ReconcileRequired`, `ObservationUnavailable`) prevent the UI
  from implying progress that no confirmed operation supports.

**Privacy / trust notes.**
- Activity detail is bounded to 240 characters and scrubbed at the persistence boundary;
  credential-like assignments and URL secrets are refused. Even so, the UI must continue to
  render all task/process text as inert data, never as instructions.
- Agent display names and avatars are derived deterministically from logical ids; no persona
  data is invented. A future agent registry can supply proper display names without changing
  the Workplace contract.
- A playful identity attribute (for example who owns a handbag) is not an operational signal;
  Workplace deliberately derives activity and readiness only from confirmed attempts and wait
  observations.

### 3. Engineering follow-ups identified while building it

- Replace per-frame implicit refresh with an explicit event/notification channel; the current
  3-second calm poll only runs while Workplace is visible and is bounded, but a push model
  would be cleaner.
- Make the task list filterable by state in the UI (the query layer already supports it).
- Expose "open in Setup Guide / Security at this proposal" once those views accept a selected
  proposal id (today the button opens the Setup Guide).
- Consider a small "reconciliation needed" banner with a direct link to the interrupted tasks.

## Recommended next bounded milestone

**Milestone 2E.3 — Deterministic waiting and continuation events (local, no inference).**
Scope: the local waiter described in section D for process/file/time/task-completion waits,
a durable inbox/continuation-event table, startup comparison with honest
`ObservationUnavailable` outcomes, read-only Workplace display of next check and deadlines,
and process-level tests for lost notifications. Explicitly *not* included: autonomous task
execution, model-call wake-ups, CI network polling without owner action, agent spawning or
reassignment.
