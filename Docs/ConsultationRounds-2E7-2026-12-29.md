# Milestone 2E.7 — Consultation rounds and independent peer opinions (2026-12-29)

Implementation assignment authorized by the owner on 2026-12-29. This layer builds on the
2E.5 external sessions and 2E.6 durable consultation conversations; it introduces no parallel
task engine, scheduler, permission registry, identity system or conversation database.

## 1. Purpose and boundaries

A consultation round lets several colleagues consider the same question independently, keep
their first-pass answers sealed until a designated disclosure point, then inspect the collected
responses and hold a bounded follow-up discussion. The mechanism records disagreement honestly:
it never manufactures consensus to close a round, and a majority vote is not treated as truth.

Deliberately not implemented here: SSH visitor service, public listeners, Token House rooms or
bookmarks, social conversations, participation rankings, compulsory participation, automatic
memory or task creation from a round, model inference, automatic agent replies, paid providers,
network transports, release publication, or any change to the owner's Hermes profile.

## 2. Data model (additive schema v9)

`SESSION_SCHEMA_VERSION = 9` in the same `<profile>/session.sqlite3`. Three new tables with
canonical JSON + SHA-256 digests and typed projection columns:

- `consultation_rounds` — round identity, state, mode, initiator, question/subject, shared
  context and evidence references, creation/deadline timestamps, limits, language, idempotency
  key, outcome and notes, disclosure/cancel metadata, record revision and digest.
- `consultation_round_participants` — one row per authorized participant binding the round to
  either exactly one ordinary 2E.6 consultation conversation (`conversation_id`) or the local
  owner; stores participant kind, agent id, external session id and state.
- `consultation_round_messages` — post-disclosure/owner entries: owner opinion, revision,
  clarification request/reply, challenge, evidence, agree, disagree; bounded body, evidence
  references, optional stance/position and `in_reply_to`; unique per round/sender/idempotency.

Older schema versions remain loadable through the existing ordered migration mechanism.

## 3. Domain service (`crates/rc-runtime/src/agent_consultation/rounds.rs`)

Each external participant receives exactly one ordinary 2E.6 consultation conversation whose
request body carries the shared question and authorized context. Participation works through the
existing conversation inbox/respond flow; no new transport or responder protocol exists.

- **Modes:** `independent` (responses sealed until disclosure) and `open` (responses visible
  while the round is open). Independent is the default for UI and CLI.
- **Participation states:** `invited`, `accepted`, `declined`, `deferred`, `answered`,
  `uncertain`, `insufficient_info`, `withdrawn`. Decline, defer, uncertainty, insufficient
  information and withdrawal are recorded as legitimate outcomes without penalty, reputation loss
  or hidden scheduling impact. An unavailable or missing participant never blocks other rounds.
- **Stances:** consultation replies accept optional `stance` (`answer`, `uncertain`,
  `insufficient_info`) and `position` (bounded label, only for `answer`). The 2E.6 message
  digest includes both fields so idempotent replay and conflicting reuse stay deterministic.
  Consultation conversations additionally accept `accept` and (where lifecycle allows,
  including after an answer) `withdraw`; work-request-style `result`/`fail` remain rejected.
- **Sealing:** before the disclosure point, participant views include only that participant's
  own responses; owner views exclude other participants' bodies, positions and analysis.
  Detail paths, listing, inbox, acknowledgement and owner inspection share one materialization
  path, and tests assert that no sealed body or position leaks through serialized views.
  Notification/log/summary surfaces never include sealed bodies.
- **Disclosure and follow-up:** the owner discloses an open round (or the deadline expires it).
  After disclosure, authorized participants and the owner can read all responses and post
  bounded follow-up entries — clarify, clarify_reply, challenge, evidence, agree, disagree or
  revise their own conclusion (preserving the original response and revision history). The
  discussion is bounded by `max_discussion_messages` (default 12, max 32) and revisions per
  participant (default 3, max 8). Targeted entries require a valid in-round target; posting
  never generates an automatic reply, task or inference.
- **Deterministic analysis:** `RoundAnalysis` counts answered/uncertain/insufficient/declined/
  deferred/withdrawn/not-responded participants, groups positions, lists minority positions and
  unresolved objections, and suggests an outcome:
  `converged` only when at least two participants answered, every answered participant chose a
  position, all agree and no objection is unresolved; `partial_disagreement` when a position has
  a plurality/majority with at least one dissenting or unresolved voice; otherwise `unresolved`;
  fewer than two answers gives `insufficient_evidence`. Closing validates the chosen substantive
  outcome against the analysis and refuses manufactured agreement. Cancellation, expiry and
  technical failure stay separate from intellectual outcomes; cancelling preserves records and
  stops pending conversations without claiming to terminate an external agent.
- **Limits and invariants:** up to 12 participants, title 120 chars, question 2,000 chars,
  8 context refs, bounded evidence refs, deadline 60 s–72 h, bounded payloads, idempotency and
  duplicate submission determinism, stale/foreign targets rejected, revoked/unapproved/missing
  sessions refused, round and participant authorization checked on every path, zero automatic
  inference (`automatic_inference: false` in views and accounting).
- **Restart and concurrency:** all state lives in SQLite; concurrent responses and restart
  recovery are covered by deterministic barrier tests, and `expire_rounds_due` handles deadlines
  without blocking unrelated rounds.

## 4. Interfaces

### Headless service

`AgentConsultationService` exposes owner and participant methods for creating, listing,
inspecting, disclosing, cancelling, closing, expiring rounds, submitting owner opinions,
posting follow-up entries and session-bound round views. Errors use the existing conversation
error taxonomy, including `round_not_found`, `round_forbidden`, `round_closed`,
`round_disclosed`, `round_not_ready`, `invalid_arguments`, `duplicate_message`,
`idempotency_conflict`, `conversation_expired`, `permission_required` and `session_revoked`.

### External MCP adapter (stdio only)

Two new versioned tools (25 total):

- `rc_consultation_round` — read one round (sealed to the caller until disclosure) or list the
  session's rounds; requires `external.consultation.receive`.
- `rc_consultation_round_message` — post one bounded follow-up entry after disclosure.

`rc_agent_respond` gains optional `stance`/`position` and the `withdraw` action. Inbox message
views now include `conversation_id` so an authenticated external participant can respond to the
round conversation it received. `external-mcp` remains stdio-only; `--http` stays a refusal.

### Owner CLI

`rcommander consultation-rounds list|inspect|create|disclose|close|cancel|expire|respond|message`.
Read-only commands are passive; every state change requires `--confirm`; `--json` returns a
stable envelope with `schema_version`, `command`, `ok`, `passive` and `data`/`error`.

### Workplace UI

Workplace gains a consultation-rounds section, a creation form (title, question, participants
selected from active external sessions holding consultation permission, owner participation,
independent/open mode, deadline, limits, shared context refs), a round detail view (question,
shared context/evidence, participants and availability, sealed notice, responses with stance/
position/revision/data-only marker, deterministic summary, outcome, cancellation reason,
discussion entries, localized notices) and owner actions: disclose, close with one of the four
substantive outcomes, cancel, submit an independent opinion (stance/position/text), and post a
discussion entry. Draft state is session-only and never persisted. EN/CS/AR keys exist in both
locale trees, which remain byte-identical; RTL layouts inherit the existing RTL mechanism.

## 5. Token House compatibility

Rounds are professional consultations and keep a strict boundary from private social spaces:
no automatic conversion of private conversations into work, no automatic personal memory
creation, no participation rankings, no compulsory social activity, no automatic disclosure of
private notes and no inference of emotional state from silence. The participant-binding and
sealing primitives are reusable later for voluntary social discussions without implementing
the SSH visitor service, public listeners or the complete Token House in this milestone.

## 6. Test evidence

Core tests (`crates/rc-runtime/src/agent_consultation/rounds/tests.rs`, 12 tests, isolated
temporary profile + real SQLite + deterministic clock, no network/inference):

- three independent participants sealed until disclosure; disagreement preserved; all bodies
  and positions absent from sealed participant/owner views;
- premature disclosure blocked across participant and owner paths (unauthorized/outsider and
  revoked session access included);
- duplicate submissions and idempotent replays deterministic, conflicting reuse rejected;
- concurrent responses from separate store connections with a barrier lose nothing; restart
  recovery preserves every response, revision and discussion entry;
- declined/deferred/uncertain/insufficient-info/withdrawn outcomes legitimate; owner as
  colleague; agreement validation refuses false convergence;
- revoked, missing and deadline-expired participation does not block other rounds or merge
  outcomes; expiry finalizes conversations and keeps records;
- bounded, deduplicated, targeted discussion; no automatic replies and no new tasks;
- limits validation and zero-inference accounting (`automatic_inference: false`, no task
  creation);
- open mode shares responses while independent mode stays sealed; session listing bound to the
  exact session; cancellation separate from intellectual outcome and preserves records.

Separate-process test (`crates/rcommander/tests/external_sessions_mcp.rs`,
`separate_process_consultation_rounds_flow_uses_mcp_and_owner_cli`): real `rcommander
external-mcp` child process + separate owner CLI process; two approved external fixtures and the
owner complete create → invite → accept/answer (stance/position) → owner independent opinion →
verify sealing → disclose → MCP round read with all responses → MCP follow-up challenge →
owner close with the suggested substantive outcome → closed-round follow-up refusal → CLI list.
The existing four 2E.5/2E.6 MCP tests remain green (tool count assertion updated to 25).

Existing regression suites: `agent_consultation::` 28 tests (16 2E.6 + 12 2E.7) pass;
`rcommander --test external_sessions_mcp` 5/5; `rcommander --test durable_workplace` 16/16
(including EN/CS/AR key parity); `rc-i18n` tests pass.

Workspace gates run on Windows 11, Rust 1.99.1, isolated `RCOMMANDER_CONFIG_DIR` profiles:
`cargo fmt --all --check`, `cargo test --locked --workspace`, `cargo test --locked --workspace
--all-targets`, `cargo clippy --locked --workspace --all-targets -- -D warnings`,
`cargo build --locked --workspace --release`. Results and CI status are recorded in
`ImplementationStatus.md` and `DevelopmentHandoff.md`.

## 7. Known limits and next step

- No live external model-driven participation: tests use deterministic compatible fixtures; no
  paid inference, no live Hermes conversation, no model-generated synthesis (optional synthesis
  is deliberately absent rather than adding an unapproved inference path).
- UI coverage is model/locale/regression tests plus the existing Workplace UI smoke; no new
  pixel snapshot for the round screens and no live GUI interaction test for the new form.
- Remote Token House visiting, SSH hosting, public listeners, social rooms, media attachments
  and automatic translation remain future work.
- Next dependency-ready step: owner review of the 2E.7 Workplace round screens and optional
  live Hermes verification guide for rounds (mirroring 2E.6), or a bounded continuation once
  Token House room/visiting scope is approved.
