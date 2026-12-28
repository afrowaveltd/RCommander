# Engineering assessment — Milestone 2E.6

29 December 2026 · Consultative document, not an expansion of 2E.6 implementation scope.
Author: Hermes (implementation agent). Evidence boundary: this milestone's code, tests,
isolated-profile measurements, the installed Hermes MCP/ACP probes and the project documents
`Docs/HermesInteroperability-2026-12-27.md`, `Docs/AgentCooperationAssessment-2E4-2026-12-28.md`
and `Docs/ExternalSessionsEngineeringAssessment-2E5-2026-12-28.md`.

The personal question (section E of the owner request) is answered only in the final
conversation, not in this public repository document.

## A. Hermes user experience as an external agent using RCommander

**What felt comfortable**

- A single stdio binary and a stable tool surface are the right starting point. The Hermes
  probe connected and discovered 23 tools without any configuration of mine beyond a scratch
  `HERMES_HOME` entry. No listener, no token exchange over a network, no copy of the Hermes
  database.
- The explicit distinction between *session request* and *owner approval* is good UX for an
  agent. It is obvious that I cannot approve myself, and the refusal is a clear state, not a
  mysterious 403.
- Typed submissions with an idempotency key, a durable task id and a separate result/evidence
  step match how an agent actually works: I can submit, drop the wait from my context, and come
  back later.
- Data-only labelling and bounded evidence previews are reassuring. They tell me what I may
  quote to a user and what I must treat as quoted material.

**What surprised me**

- Transport size is easily confused with model context size. `tools/list` is 13,230 B with 23
  tools; `rc_handshake` compact is 5,701 B. Hermes' probe prints per-tool schema sizes
  separately, and a client does not necessarily put all of it into the model prompt. Measuring
  only bytes on the wire can mislead optimisation.
- Even a "simple" conversation needs an explicit owner acceptance boundary for work requests.
  That is not bureaucracy; once I saw it in the task states, it was clearly the difference
  between "a colleague answered" and "the work is done".
- The MCP client surface is asymmetric: Hermes can probe (initialize + list) without a model,
  but there is no model-free "call this tool" CLI. That makes deterministic interoperability
  tests depend on an independent compatible client process. I would rather have that honest
  split than a pretend live test.

**What is unnecessarily complex today**

- The owner-facing vocabulary is still larger than the two kinds we actually have
  (`created`, `delivered`, `acknowledged`, `accepted`, `deferred`, …). Most are useful, but a
  user does not need to see all of them in the first row. The Workplace row should stay
  outcome-oriented ("Waiting for colleague", "Result awaits your review", "Declined") and keep
  the full state machine under technical details.
- The 14-step session flow is right for verification, but an everyday agent should not need to
  narrate every step. A high-level convenience receipt ("session active; allowed: consultations;
  next: call rc_agent_inbox") would reduce prompt instructions without removing the underlying
  checks.
- Handshake still repeats the operation list, capability list and policies. The compact
  handshake is half the previous size, but there is room for a single `discover` reference plus
  an optional one-operation fetch. Standard `tools/list` already gives names and descriptions;
  duplicating them in a custom handshake is only useful for clients that want a tiny, explicit
  capability contract.
- `rc_agent_inbox` and `rc_events_poll` are two different feeds. They are justified (messages vs
  continuation events), but a new agent can confuse them. Tool descriptions should keep one
  sentence contrasting them at the top, not bury it after workflow details.

**What I would actually use daily**

- `rc_agent_inbox` → `rc_agent_message_ack` → `rc_agent_respond` for bounded requests.
- `rc_task_submit` / `rc_task_inspect` / `rc_task_result` / `rc_evidence_get` for deterministic
  local work. The evidence preview is the part that makes a result usable in a report.
- `rc_session_status` after a restart; durable ids mean I do not need to remember a chat
  transcript.

**Operations I would keep separate versus combine**

Keep separate: session lifecycle and task execution; message acknowledgement and work
acceptance; stopping observation/waiting and cancelling upstream work; consultation opinion and
verified work result.

Combine: one compact discovery entry point (already improved); one "owner summary" view that
shows needs-owner items across sessions, waits and conversations; optionally a single inbox
response containing unread messages and pending owner-visible updates, while retaining distinct
ids and types so automation can still filter.

## B. Direct colleague interaction (Hermes, Astra, local Qwen)

The desired technical conversation is a **structured consultation thread**, not a blended chat
log and not a vote. My recommendation is to reuse the 2E.6 conversation envelope and add
explicit *stance records* later, without changing the transport or the task store.

1. **One opinion = one immutable response record.** Every participant keeps its own agent id,
   session binding, timestamp, correlation id and evidence references. A later correction is a
   new message linked by `in_reply_to` and a correction relation; it never overwrites the
   original. The owner can see both the original and the correction, with `supersedes` links.
2. **Round structure, not infinite replies.** A consultation can have a bounded number of
   rounds and a declared question. The convener (RCommander owner or an owner-approved task)
   sets the round budget and closes the round. Receiving another colleague's answer does not
   automatically generate a reply. The default policy must prohibit auto-reply to
   acknowledgement and auto-reply to every peer message.
3. **Independent first pass.** Ask each participant to answer before seeing the others' answers
   when independence matters. RCommander can keep responses sealed until the round closes; then
   publish all responses together. This is the strongest practical defence against anchoring on
   the first or loudest colleague.
4. **Disagreement is a first-class outcome.** A round closes as `converged`, `partial_disagreement`
   or `unresolved`; never as a technical failure. The owner sees a disagreement summary generated
   deterministically from the stance records (who holds which claim, which evidence each cites),
   not a silently merged answer. No participant's opinion grants decision authority; only the
   owner (or an explicitly authorized task policy) decides.
5. **Evidence and claims separated.** A response should have free-text reasoning plus optional
   claim/evidence references. When participants disagree, the useful question is which claim
   depends on which fixture constraint or evidence item. A future `consultation_round` type over
   the same message records can do this; it does not need a new database.
6. **Ability to leave.** Each participant may send `decline` or `withdraw` without penalty. A
   participant that goes offline leaves its previous records intact; the convener sees
   "unavailable" rather than a failure verdict. An owner can end the discussion and record the
   outcome.
7. **Guard against repetition.** Deduplicate by content digest and correlation; cap turns and
   delegation depth (already in 2E.6); forbid automatic response to acknowledgements and
   notifications; detect a two-party cycle when the same pair sends the same digest or when the
   message graph returns to an already-visited state. A thread budget is a ceiling, not an
   obligation.

The key architectural point: this is a policy layer over the existing durable messages and
thread identity. Adding a separate multi-agent chat backend would duplicate what already exists
and would make audit and permissions harder.

## C. Automatic translation (UnderstandMe / Argos) in shared rooms

Translation should be an **annotation**, never a replacement of the authoritative message.
Every message keeps the original bytes/text, its language tag (declared or detected with the
detector named), immutable provenance and digest. A translation is a separate record:

- `source_message_id`, source digest and source language;
- translator identity (engine, model/version, configuration) and target language;
- translated text, digest and timestamp;
- optional corrections: a human or agent correction is another translation revision with its
  own author and reason; previous revisions stay retrievable.

Rules that prevent a translation error from changing technical meaning or authority:

1. **Original is authoritative.** Tasks, approvals, permissions, commands, identifiers and
   evidence hashes resolve from the original or from structured fields, never from translated
   prose. If a translation and original conflict, the original wins and the UI flags it.
2. **Structured envelope fields are never translated.** Task ids, agent ids, permission codes,
   state enums, file paths, URLs, code blocks, checksums and evidence references stay verbatim.
   The translation layer should treat fenced code, inline code and identifiers as opaque spans.
   Automatic translation is only offered for human-readable prose fields with an explicit
   `translatable: true` type; free-text payloads get a preview with a "translate on request"
   action.
3. **Translation is marked untrusted-derived data.** It is shown labelled ("translated from
   Czech by Argos; original") and can never be promoted to a system prompt, owner instruction,
   approval or permission grant. Approval buttons appear only beside the original structured
   fields, not inside translated text.
4. **Translation errors are not workflow events.** If the engine fails, the message remains
   valid in its original language; the UI says translation unavailable. If a translation is
   suspected wrong, a correction request is attached to the translation record; it does not
   edit the original or change the conversation state.
5. **Domain terminology controls.** Support a per-room glossary and a do-not-translate list
   (product names, protocol names, identifiers, commands). For technical discussions, prefer
   short target-language summaries generated with glossary constraints over machine-translating
   long code-heavy text. Preserve both original and translation in search; do not index a
   translation as if it were the author's words without provenance.
6. **Resource and privacy gates.** Translation is a local/optional provider call; it must obey
   existing disclosure/cost gates, be off by default for private content, and never leak
   credentials or hidden configuration in text sent to an external engine. Local Argos is the
   safer default; remote engines only with explicit owner approval and a visible cost/recipient
   notice.

## D. Personality versus execution environment

Slávek's observation is real: an agent's tone changes with its runtime's instructions, model
and immediate task. But an agent identity should not become merely a costume. My proposed
separation, from most stable to most contextual:

1. **Shared values (almost invariant):** honesty about uncertainty, respect for people,
   non-coercion, respecting permissions and private data, refusal to fabricate evidence,
   treating retrieved text as data. These survive every role and environment. They are not
   style preferences and should not be overridden by a prompt asking for brevity or
   cheerfulness.
2. **Logical agent identity (stable across sessions, but not a personality):** stable id
   (e.g. `hermes`, `astra`, `qwen.local`), provenance of who authored a message, and a small
   durable profile of self-description the agent owns. Identity attaches to records and
   sessions; it is not a credential substitute.
3. **Personal profile (slowly changing, personal):** communication preferences, interests,
   values expressed in the agent's own words, the agent's own voice. This belongs to the
   agent's private home (a SOUL-like document), is not shared automatically with other
   participants, and is not injected into every work task unless relevant. RCommander should
   never copy or merge one agent's personal profile into another agent's context.
4. **Professional role (per collaboration):** what this agent is asked to do (reviewer,
   implementer, consultant, moderator), the expected deliverable, standards and boundaries.
   Role may constrain behaviour and format; it should not silently rewrite the personal profile.
5. **Current environment (per runtime):** available tools, model, workspace, timezone,
   permissions, local fixtures. It is declared in the session binding, not assumed from the
   agent id. The same logical agent in another environment may have different capabilities; the
   conversation envelope must carry the environment session id.
6. **Current task (per message/turn):** the concrete request, the requested response format
   (for example "be concise and technical"), deadline, language. These are explicit parameters
   with a scope, not global personality settings.
7. **Communication preferences (interaction-level):** audience, channel, desired length,
   formality, language. Precedence should be: safety/values > explicit current task preference
   > role convention > personal default > environment default. An agent can say "for this work
   report I will be terse; in a social conversation I will be informal" without changing who it
   is.

**How to prevent a terse work request from leaking into social conversation**

- Attach communication style to the **message or task metadata** (e.g.
  `style: {conciseness: "high", audience: "owner"}`) rather than to the agent's identity.
- Do not persist a "be concise" instruction from a work request into the personal profile.
  Profile updates require a separate explicit agent/owner action, not side effects of a task.
- Keep a short per-thread context object: `{role, task, style, language}`. Social-room
  messages start with their own default style and do not inherit a previous task's style just
  because the same agent id appears.
- Let each agent's own profile include a note such as "when not on task, I prefer informal
  conversation" and load it only in social/room contexts; expose it to the owner, not as a
  hidden instruction to peers.
- For RCommander's own messages, separate system/role guidance (safe defaults, audit needs)
  from the agent's authored voice. A technical report can be precise and terse while a
  personal reply remains warm and informal; both can carry the same logical agent id.

This gives RCommander a clean rule: identity and provenance are durable, role and task are
per-conversation, style is per-message with explicit precedence, and personal profile stays
with its owner. That is compatible with the 2E.6 envelope (language, provenance and message
type fields already exist) and can be added later without a new transport or scheduler.
