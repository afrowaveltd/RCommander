# Engineering assessment for durable work and Hermes–RCommander cooperation

Companion assessment to Milestone 2E.1 (documentation only, 2026-12-27).

This assessment distinguishes four kinds of statements so future milestones do not mistake one
for another:

- **Verified fact** — checked against this repository, its tests or documented tool contracts.
- **Observation from working inside Hermes** — direct practical experience of this coding
  agent's environment, not a claim about hidden provider internals.
- **Recommendation** — a proposed RCommander requirement or design direction.
- **Hypothesis** — plausible but unverified; needs a bounded experiment.

## A. Resuming my own work after an unexpected shutdown

**Verified fact.** In this repository the durable knowledge that actually lets a new context
continue is a small handoff plus a clean checkout: branch/HEAD, `git status`, changed files,
the plan/status entry, exact test commands and their last results, and the next bounded action.
The repository itself is the large durable store; conversation is only a cache.

**Observation from working inside Hermes.** The most valuable compact record after an
interruption is not a transcript. It is a structured work item containing:

1. objective and explicit scope boundaries;
2. current revision/branch and working-tree state (dirty paths, untracked files that must be
   preserved);
3. the last verified passing command and its evidence path, plus known failing/unrun checks;
4. the smallest next action and the acceptance check that will prove it;
5. a short list of decisions already made and alternatives rejected;
6. stable references (issue/spec section, file paths, symbols, command IDs) rather than pasted
   file contents;
7. blockers requiring a human decision.

Pasted logs and giant diffs are worse than references: they go stale, crowd the context window
and obscure the next action. I revisit original sources when needed (map first, then targeted
ranges, then definitions), and keep durable evidence outside the context window.

**Recommendation (minimum durable information package for RCommander).** A task/attempt record
should contain:

- identity: task id, attempt id, parent/objective revision, logical agent id, serving model id;
- state: lifecycle state, last-known safe point, recovery classification, explicit next action,
  waiting reason (machine code + bounded arguments);
- references: workspace/profile identity, configuration revision, required grant ids/fingerprint,
  checkpoint id (existing checkpoint authority), evidence/receipt ids, changed-path manifest and
  commit/revision where relevant;
- verification: commands/checks run, exit status, counts, artifact references (not raw logs);
- constraints: scope non-goals, approval requirements, stop conditions;
- blockers/decisions needed.

Structured records should hold identity/state/references and small decisions. Large artifacts
(logs, diffs, test output, source maps) should be referenced by stable id and retrieved only
when needed. Secrets must never be in this package; store a credential-slot fingerprint or a
reference to the encrypted credential store. A transcript summary is optional and never
authoritative.

**Hypothesis.** A ~1–4 KiB structured resume record plus repository/test references is enough
for most coding tasks; tasks involving ambiguous human intent will still need an owner decision
or a short clarification, and that should be recorded as a wait rather than guessed.

## B. Working without unnecessary inference

**Observation from working inside Hermes.** Much apparent "agent thinking" is really waiting on
external state: a build, CI job, file, network endpoint, GPU/VRAM availability, another agent,
or a human decision. Polling with a model in the loop wastes tokens and can duplicate work.
The environment gives better results when waits are explicit conditions and the agent is woken
by a state change.

**Recommendation.** Model every wait as a first-class durable record with:

- `wait_kind` and machine-readable condition (e.g. process exit, file digest/mtime predicate,
  CI run id + conclusion, network reachability policy, resource reservation threshold, peer
  message/lease, owner decision id);
- owner, scope, deadline/timeout and backoff policy (deterministic, bounded);
- why the task is blocked and what exact event resumes it;
- cancellation and revalidation rules.

When a task enters a wait, release model resources (finish the turn, free any model slot),
persist the record and wake only when the event occurs. On wake, revalidate the condition and
the task's preconditions before doing inference; if nothing relevant changed, do not call the
model. Compilation/CI waits are deterministic checks first; a model is used only to interpret
failure output or make a decision. VRAM waits use the existing resource coordinator/reservation
mechanism rather than polling a model. Owner-decision waits surface as a compact Workplace
item and never expire silently into an autonomous choice.

**Verified fact in current repository.** Existing workload wait/recovery infrastructure already
expresses capacity pauses, owner cancellation, file/process waits and deterministic
handover history (existing `workload_run`/`workload_board` tests). Milestone 2E.1 adds durable
proposal waiting-for-owner records; consolidating all wait kinds into one SessionStore table is
future work, not a reason to duplicate the current journal.

**Hypothesis.** A single wake-up dispatcher with idempotent condition checks can serve
compilation, CI, files, network, resources and peer messages; the main risk is missed or
duplicated events, which requires leases/idempotency keys and a reconciliation sweep.

## C. Knowledge catalogue

**Recommendation.** For a step such as "Git push", prefer a compact SQL-backed search returning
several verified procedure candidates, then retrieve the one selected procedure in full (steps,
preconditions, verification, rollback, provenance). Do not inject full manuals into context by
default.

Useful fields: stable procedure id/version; title and intent tags; applicability filters
(platform, shell, tool/version range, repository type, required permissions, risk class,
offline/online); preconditions and post-checks; typed input parameters; bounded step summary;
evidence/provenance (source, version, date, verification result); compatibility/supersession
links; success/failure counters only as telemetry, not truth; last verified timestamp and
environment fingerprint; trust level (owner-authored, project-verified, imported,
model-proposed).

An unsuccessful procedure should be corrected by creating a new version (immutable history),
not overwriting the old one. Mark the old version `superseded` or `deprecated` with a reason,
link the replacement, and keep the failure evidence. Retire procedures that are unsafe or
obsolete; never silently delete evidence referenced by a completed task. Search ranking should
prefer verified, compatible, recently-confirmed procedures, but must return uncertainty when
compatibility cannot be established.

**Verified fact.** RCommander currently has typed Setup Guide chapters, provider definitions,
documentation and skills, but no general SQL knowledge catalogue; Milestone 2E.1 intentionally
does not implement one. Hermes' own skill mechanism is a working example of compact trigger
metadata plus on-demand full procedure retrieval.

**Hypothesis.** A catalogue with ~10 structured fields and full procedure text retrieved on
selection will reduce context use while improving repeatability, provided verification claims
are evidence-backed and stale entries are visibly marked.

## D. Shared and private memory

**Recommendation.** Distinguish memory scopes explicitly in the data model and query contract,
not just by convention:

| Scope | Owner/visibility | Examples | Default storage |
| --- | --- | --- | --- |
| Personal agent memory | one logical agent, private | working preferences, learned pitfalls | local SQLite, agent-scoped |
| Shared team knowledge | authorized group | procedures, conventions, verified playbooks | optional shared PostgreSQL + local cache |
| Project knowledge | repository/project | build commands, architecture notes, decision records | project-scoped local store; optional shared mirror |
| Temporary working context | current task/attempt | scratch notes, partial plans | local, TTL/evictable |
| Durable operational evidence | task/audit authority | receipts, verification results, decisions | authoritative local store; never model-editable |
| Owner-private information | owner only | personal settings, credentials references, private notes | local encrypted/OS-protected, never shared by default |

Every record should carry scope, owner/project id, sensitivity class, provenance (who wrote it
and from what evidence), timestamps and optional expiry. Agents query only scopes they are
authorized for; authorization is checked server-side, not by prompt instructions.

**Local SQLite and optional PostgreSQL cooperation.** Keep local SQLite as the always-available
offline store and source of truth for local tasks, secrets references, owner-private data and
uncertain effects. Treat PostgreSQL as an optional shared replica/collaboration layer for
explicitly shared scopes, never as a silent replacement for local authority. Use explicit sync
records (stable ids, version/ETag or monotonic sequence, origin instance, tombstones) and
conflict rules (owner-local wins for owner-private data; append-only for evidence; explicit
conflict records for shared edits). Do not attempt transparent multi-master merge of arbitrary
memory rows.

**When shared storage is unavailable.** Local work continues. Agents mark shared writes as
pending/queued or refuse them with a clear reason; reads use a clearly labelled local cache
with age; never fabricate a successful shared write. On reconnect, reconcile idempotently and
surface conflicts to the owner. Secrets and owner-private scopes never replicate automatically.

**Hypothesis.** A capability-scoped memory API plus a small sync journal is sufficient for
single-owner multi-device use; multi-owner collaborative editing and CRDT semantics are a
larger design that should not be inferred from this milestone.

## E. Workplace from the observed agent's perspective

**Observation from working inside Hermes.** When observed, an agent benefits from the owner
seeing: current objective, what it is waiting on, which tool/permission it is using, what it
has verified, what is uncertain, and what decision is needed. It does **not** benefit from
showing raw chain-of-thought, hidden provider internals or every intermediate failed attempt.

**Recommendation — useful to expose.** Task title/objective, logical agent and serving model,
lifecycle/status, current step and safe-point summary, waiting reason and required owner
action, permissions/grants in effect (ids/scopes, never secrets), evidence/receipt links,
verification status, changed files/resources summary, pending approvals/reconciliation,
timestamps and recovery state. Provide "safe technical details on demand" rather than dumping
them into the default card.

**Keep private.** API keys and credential material, private model reasoning, full raw
conversations, unrelated owner files, sensitive paths/URLs, other users' data, internal
security tokens, and draft speculation not presented as fact.

**Owner intervention without losing responsibility for previous work.** Entering a task should
create an owner message/decision event, not overwrite the task's objective. Pausing records an
owner-initiated pause with reason and preserves the last safe point. Changing an objective
creates a new revision/attempt linked to the previous one (old work and evidence remain
inspectable and attributable). Reassigning an agent creates a handoff record with previous and
new agent roles, scope, pending waits and any authority that must be re-approved; previous
approvals do not automatically transfer. Questions are messages tied to task/attempt; answers
are recorded as owner decisions. The owner should always see who did what, under which
objective revision and grant.

**Verified fact.** Milestone 2E.1's Workplace contract already provides compact summaries,
bounded filtering/pagination, on-demand technical details and explicit required owner actions
without implementing the full UI.

## F. Cooperation between Hermes and RCommander

**Recommendation — minimum durable contracts.**

1. **Launch/attach.** Hermes starts RCommander with an explicit profile/config-dir and receives a
   machine-readable handshake: protocol/schema versions, capabilities, active profile id,
   readiness and a session/instance id. No secret passed on the command line.
2. **Capability inspection.** RCommander exposes a versioned, read-only capability catalogue
   (tools, permissions required, supported data types, limits) plus health/availability;
   Hermes inspects before asking. Capabilities are declarative data, not inferred from UI.
3. **Bounded task request.** A request record contains requester identity, goal, scope
   boundaries, inputs/artifact references, required permissions, deadline/cost bounds, output
   schema and acceptance checks. RCommander accepts, rejects or requests clarification; it
   never treats a request as blanket permission.
4. **Assistance request from RCommander to Hermes.** A symmetric task/handoff envelope with a
   correlation id and explicit authority boundary; permissions remain per environment and are
   never inherited across delegation.
5. **Disconnection safety.** Assign each task an idempotency key and attempt/lease. Both sides
   persist intent before effect and receipt after effect. On reconnect, exchange attempt states
   and reconcile; unknown outcomes stay `uncertain` for owner review, never automatic retry.
   Heartbeats/leases detect dead peers; leases expire without granting new authority.
6. **Owner visibility.** One result contract (status, evidence references, changed-resource
   summary, verification, open decisions) readable from either environment; the owner can see
   which environment executed which step and where uncertainty remains.

**Verified facts.** RCommander has durable workload history and now durable proposals/receipts;
Hermes has a real tool/browser/terminal environment and skills, and can launch CLIs and read
files. There is no verified MCP/ACP implementation in RCommander yet. Hermes-side observations
are from this working environment; no claim is made about private provider internals.

**Hypotheses requiring investigation.** Cross-environment event delivery (push vs polling),
capability negotiation schema, shared task store vs message bridge, and multi-instance
conflict behaviour need bounded experiments before commitment. The safest first slice is a
file/CLI-based versioned task envelope with one explicit owner profile and no shared database,
then add transport adapters.

## Summary table

| Topic | Verified / observed | Recommended next step | Hypothesis to test |
| --- | --- | --- | --- |
| Resume package | Small structured handoff + repository/test refs works well | Define typed task/attempt resume record | 1–4 KiB sufficient for most coding tasks |
| Waits | Existing workload waits exist; rest is observation | Unify wait kinds behind idempotent wake conditions | One dispatcher serves all wait types |
| Knowledge catalogue | No general RC catalogue yet | Compact SQL search + full procedure retrieval | Better repeatability with evidence-backed versions |
| Memory scopes | Not yet modelled across RC | Scope/owner/sensitivity fields + local-first sync journal | Local SQLite + optional PG sufficient for owner/team use |
| Workplace | Contract exists in 2E.1 | Render compact cards + explicit owner actions | Owners intervene without losing history |
| Hermes–RC cooperation | Both have durable capabilities; no MCP/ACP yet | Versioned bounded task envelope + lease/reconciliation | CLI/file bridge first; transport adapters later |
