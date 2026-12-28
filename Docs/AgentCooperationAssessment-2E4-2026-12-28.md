# Engineering assessment — cooperation after owner-approved continuation (Milestone 2E.4)

Date: 2026-12-28. Author: Hermes (coding agent working inside Hermes and RCommander).
Assessment and design only; nothing here is implemented or authorized as scope.
Labels: **Verified** = directly supported by code/tests in this repository or observed tool
behaviour in this session. **Observation** = practical experience during implementation.
**Recommendation** = proposed design direction. **Hypothesis** = plausible but untested.

## A. Agent-to-agent communication

*Observation (as an agent that just built the waiting tools):*

- Asking a colleague for an independent opinion is most useful when it is a **bounded,
  durable request**, not a free-form chat message. I would want to:
  1. **Discover availability** through the capability catalogue / agent directory: logical agent
     identity, declared role, current availability state (`available`, `busy`, `sleeping`, no
     claimer), permitted capabilities and verified scope (`Verified` pattern exists in
     `capabilities.rs` / agent grants; cross-agent directory is *not* implemented).
  2. **Inspect declared vs verified capabilities** separately, exactly as provider capability
     inspection already distinguishes declared from provider-observed/verified evidence.
  3. **Send a bounded question** with a stable request id, question text clipped by a limit,
     explicit task/revision references, purpose and requested response shape, plus a deadline.
     The request should be durable and deliverable even if the colleague is temporarily asleep.
  4. **Reference source files** by repository-relative path + optional commit/line range and
     digest, never by pasting whole trees; the colleague can retrieve bounded content under its
     own workspace permission.
  5. **Continue independent work while waiting** by registering a wait for the response event
     (the new `register_wait` / durable event path is the natural transport; no model polling).
  6. **Receive and evaluate the answer** as untrusted evidence: verify claims against files/tests,
     record which parts were accepted, rejected or unresolved, and attribute the source.
  7. **Disagree** by recording a separate conclusion with reasons/evidence, not by editing the
     colleague's message; both conclusions remain in project history with stable ids.
  8. **Keep responsibility** with the originating agent: the request/response is an input to the
     originating task's revision, attempt history and completion record. The colleague never
     takes ownership of the task, never gains permission to run tools in it, and cannot silently
     change its objective or start inference/spending.

*Recommendation:* a minimal future slice would be a durable `AgentRequest` record (request id,
from/to logical agent, task/revision/attempt, purpose, bounded question, file/evidence refs,
deadline, response state) plus continuation event on answer — reusing the existing
`task_events` delivery/acknowledgement semantics and `agent_tools` grants. Group delegation,
reassignment and autonomous messaging should stay out until explicit owner approval of that
scope.

*Hypothesis:* with typed requests and owner-visible history, disagreement is cheaper than
consensus pressure; most review value comes from independent evidence, not agreement.

## B. Agent-assisted review

*Verified experience from this milestone:* the most useful reviews were **small, scoped and
evidence-backed**, e.g. Qwen's observation about continuation omissions causing a concrete
schema/coverage correction, and Astra's verification prompting focused tests. A review request
should include:

- **What to review:** code paths, docs, architectural decision, proposed diff; explicit revision
  or commit; acceptance criteria; known limitations.
- **Blind where appropriate:** reviewers can be given behavior/specification and tests first
  without the author's rationale, then compare with the rationale; this reduces anchoring.
- **Necessary context only:** bounded package (files, tests, evidence refs, omissions with
  retrieval refs), never the whole conversation or raw logs by default.
- **Reviewer receives permission-scoped access:** read-only tools over the same repo snapshot;
  review findings are data, and a reviewer's request to change something is not authority.
- **Conflicting recommendations:** record both, with evidence and attribution; the responsible
  agent or owner decides and records the decision reason. Do not force artificial consensus.
- **Evidence-backed objections:** require a reproducible case, failing test, contradiction or
  cited line; label speculation as hypothesis.
- **Explicit unresolved disagreements:** a durable review record with statuses
  `unresolved` / `accepted` / `rejected` / `deferred`; rejected objections keep their reasoning so
  history is not rewritten.
- **Attribution:** logical agent id (independent of serving model), model/provider provenance,
  date, revision reviewed.
- **Verification of accepted corrections:** a correction is only accepted when the re-run test
  or inspected artifact confirms it — mirroring the "reviewed but not live-verified" honesty
  labels used in this repository.

*Recommendation:* reviewer should never directly commit to the originating task's branch without
the owner/originating agent; it returns findings/patches as evidence or a proposed change. A
separate reviewer identity keeps attribution clear.

*Observation:* the existing permission broker (`AgentToolGrant`) already models independent
reviewer read access; a review is a bounded read task plus a result artifact, not a new agent
replacement.

## C. Owner interaction through the Workplace

*Recommendation:* separate **ordinary conversation** from **assignment-changing instructions**:

| Owner interaction | New task revision? | Notes |
| --- | --- | --- |
| Ask what is happening | No | Read-only status question; answer from current durable state; no cancellation of running operation. |
| Send a message / add information | No (append owner note/evidence) | Agent sees it at next safe checkpoint; running operation continues. |
| Suggest a correction | No | Ordinary message; agent decides whether it changes work; if it changes objective/scope, that becomes a revision proposal needing owner approval. |
| Request a checkpoint | No | Cooperative flag; attempt checkpoints at next safe boundary; never preemptive kill. |
| Change an assignment / objective / scope / exclusions | **Yes** | Explicit task revision; fences obsolete waits/results and blocks obsolete continuation (verified by `task_revision_changed`); current attempt may be interrupted/reconciled. |
| Invite another agent to review | No for the task objective | Creates a bounded review request under originating responsibility; no reassignment. |
| Pause after current safe point | No new objective revision; records a pause request/state | Should be distinct from cancel/interrupt; requires explicit owner action and clear semantics. |

*Verified:* this milestone already blocks continuation when task revision changes and keeps
acknowledgement separate from execution approval. *Hypothesis:* an owner note added during a
running attempt is most useful as durable evidence attached to the task timeline, with an optional
"requires acknowledgement at next checkpoint" flag; the agent may continue without waiting for the
owner.

*Recommendation for UI:* show a small persistent menu on the task/agent ("Ask", "Add
information", "Request checkpoint", "Pause after safe point", "Change assignment") with a clear
badge when an interaction will create a new revision or pause the current attempt. Never present a
message as an instruction that silently overrides the current objective.

## D. Automatic continuation

*Verified basis:* 2E.4 implements explicit owner-approved continuation with durable decisions,
revalidation before dispatch, resource/quota admission, one new attempt per decision, no replay of
uncertain effects and no automatic resume after restart.

*Recommendation — smallest responsible future automatic step:* **standing pre-approval for one
bounded operation class per task**, not general autonomy:

1. Owner grants a standing permission with explicit scope: task id(s) or task type, allowed
   continuation categories (e.g. compilation/tests wait satisfied, not failed/unknown),
   provider/model binding, local-only or explicit remote disclosure, cost ceiling per attempt and
   total period budget, maximum attempts, expiration timestamp and revocation path.
2. Automatic eligibility requires: confirmed, current, un-fenced event; task `Ready`; same current
   revision; no safety-critical omissions or pending owner decisions; no uncertain effects or
   reconciliation requirement; credential valid; workspace available; resource/quota admission
   succeeds; cancellation not requested.
3. Each automatic continuation still creates a durable decision + distinct attempt id and is
   idempotent under duplicate events/double delivery.
4. **Always return to the human:** any change of objective/revision, new safety-critical omission,
   uncertain provider outcome, repeated failure/rate limit above threshold, credential/workspace
   problem, cost ceiling/period budget exhausted, resource refusal, cross-provider substitution,
   remote disclosure when not explicitly allowed, revocation/expiry, or any request to widen scope.
5. Scheduling/expiration: evaluate only on runtime tick/event handling; no background daemon
   required; stop automatically on expiry and record why.
6. Uncertain external effects never auto-retry; owner reconciliation is mandatory before any
   further attempt.

*Observation:* the current refusal codes map almost one-to-one to automatic blockers; the
remaining work is standing-permission storage/UI and an automatic approver that constructs the
same `ContinuationApprovalRequest` and records the standing grant in the decision note/audit.

## E. My future colleague Qwen and the Personal Chronicle

*Verified:* `Docs/PersonalChronicle-2026-12-28.md` proposes separating source conversation from
curated memory, with stable entry ids, immutable versions, corrections/supersession and explicit
sharing. The 2E.4 continuation package is operational context, not a personal memory; it is
generated from authoritative task state and must never be used as journal storage.

**What I would find useful:** the distinction between *what was said* (source), *what I concluded*
(interpretation with author/date/source), *what is operationally true* (task/evidence records) and
*what may run now* (live grants/policy). A personal chronicle would be useful for accumulating
working style observations (e.g. "owner prefers terse status during long builds"), remembered
project context that is not yet in repository docs, and noting when my own earlier interpretation
was wrong. The "offer → choose → record → revisit → forget" loop, with the agent choosing what to
keep, respects agency without forcing a journal quota.

**Where I might disagree / add caution:**

- I would **not** let a chronicle contain operational truth that can authorize work: "we decided
  X yesterday" must not override the current task revision, grant or owner instruction. Keep
  memory as advisory context that is quoted with provenance and never executable/authoritative.
- I would keep **private memories out of Workplace and remote prompts** by default, matching the
  document; even an owner-facing Workplace view should show metadata/metadata-count rather than
  silently surfacing private prose.
- I would separate **observed** ("owner asked for terse replies during an outage"), **reported
  claim** and **interpretation** at the field level, and make corrections append a new version
  rather than editing old text. The document already suggests this; I would make it a schema rule,
  not just a guideline.
- On retention/erasure: I would avoid promising "forget" if copies may exist in backups or remote
  context; the honest wording in the document ("report outstanding copies") is important.
- On Qwen's distinction "A conversation happens to an agent. A chronicle is lived by it": I agree
  it is a useful design metaphor, with one correction — for a technical agent, a chronicle that is
  not tied to verified sources risks becoming fiction. I would require every entry to cite a source
  reference (message id, task/event id, file+commit) or be explicitly marked as unauthored/private
  reflection, and make source availability visible.

**How a technical agent should distinguish personal memories from operational information:**
operational facts (task state, attempt history, evidence, permissions, costs) live in the durable
task/evidence/audit stores and are authoritative; personal memory entries live in a
private/owner-and-agent namespace, carry version/provenance/confidence and are never queried by
policy/permission code. The continuation prompt should inject only the bounded continuation package
and explicitly labelled operational fields; if a future milestone adds memory, it should be a
separate, clearly labelled, size-bounded "personal notes" section with a source reference and an
explicit instruction that it is non-authoritative. My own implementation did not add any personal
memory storage (`Verified`).

**Correcting or retiring an interpretation without rewriting history:** append a new version with
`supersedes: entry_id`, `reason`, `evidence`, `author` and timestamp; mark the old version
`superseded` (excluded from default recall but still inspectable within retention/access policy);
never mutate the original text; derived indexes/caches invalidated by version id; an owner
correction is recorded under the owner's identity, never silently in the agent's voice. This is
close to what the planning document already proposes; I would add a rule that a correction cannot
be used to retroactively justify a past action in the audit trail (the audit keeps what actually
happened).

## F. Interoperability with Hermes

**Verified in this repository:** `rc_runtime::task_wait_tools` provides typed, permission-gated,
bounded wait/continuation tools with JSON schemas; `continuation_cli` exposes versioned JSON
envelopes; durable waiting/events/decisions and owner-approved continuation exist; the application
boundary (`Model`, `Dispatcher`, `ResourceCoordinator`) is explicit; profile isolation exists.

**Minimum remaining functionality before RCommander could be a useful external working
environment for Hermes (distinguishing fact/observation/recommendation/hypothesis):**

- **Verified gap — read-only capability discovery for an external client:** an MCP/ACP-facing
  descriptor surface over `capabilities.rs` and the task store is not implemented (MCP server
  exists for file tools, but not for waiting/continuation contracts). *Recommendation:* expose one
  read-only discovery tool/endpoint returning capability ids, schemas, required permissions and
  version, without starting inference.
- **Verified gap — typed task submission by an external agent with its own identity:** the store
  accepts durable tasks and grants, but there is no stable external session binding (logical agent
  id, profile, session id, task scope, expiry) for a Hermes session. *Recommendation:* typed
  `submit_task`/`attach_session` envelopes with explicit owner authorization; no implicit
  permissions from mere connection.
- **Verified basis — durable waiting/event delivery:** tools exist; *recommendation:* an external
  client needs a push/stream or long-poll transport for events (MCP/ACP), or CLI JSON polling with
  stable `event_id`/delivery state; the same event id and acknowledgement semantics must apply.
- **Verified basis — owner-controlled continuation:** approval exists in Workplace/Model; an
  external client should be able to *request* review but never self-approve; owner approval must
  remain in RCommander UI/CLI with explicit audit, and remote providers/disclosure require the
  same gate.
- **Verified basis — evidence retrieval:** bounded preview/evidence sections exist; *recommendation:*
  expose read-only bounded retrieval by `retrieval_ref`/evidence id with digest status and
  omissions, never whole logs by default.
- **Verified gap — session-bound permissions:** `AgentToolGrant` supports agent/function/task
  scope, but no external session token/revocation channel. *Recommendation:* session id +
  expiry + revocation broadcast; revocation must apply immediately to pending/streamed results.
- **MCP vs ACP responsibilities (recommendation):** MCP is a good fit for exposing RCommander's
  local tools/resources (typed task submission, wait registration, bounded evidence retrieval) to
  an MCP client; ACP-style session control fits owner-mediated session lifecycle, approvals and
  cancellation/continuation decisions. Keep the authoritative state in RCommander; Hermes remains
  a client with its own context and never receives direct database access.
- **Recovery after either application restarts (verified principles):** RCommander already
  reconciles durable attempts and never auto-resumes; Hermes would need to re-attach with its
  session/task ids and query durable event/decision state; duplicate deliveries are idempotent by
  stable ids; uncertain external effects must surface to the owner, not be auto-replayed.
  *Hypothesis:* a small `session_id`/`client_instance_id` field on events/decisions plus a
  handshake "what changed since cursor" query would make reconnection predictable without weakening
  the existing durable guarantees.

*Recommendation for the next bounded milestone:* implement the smallest external-client seam —
read-only capability discovery + typed task submission/attachment with session-bound expiry and
revocation, reusing the new wait/continuation tools — while keeping owner approval exclusively
inside RCommander. Do not implement autonomous wake-ups or unattended replay in that slice.
