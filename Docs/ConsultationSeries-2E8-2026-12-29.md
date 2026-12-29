# Consultation series and collective knowledge refinement — Milestone 2E.8

Date: 2026-12-29
Status: implemented, fixture-verified and documented; hosted CI recorded in
`ImplementationStatus.md`.
Scope: iterative, durable consultation **series** built directly on the 2E.6 consultation
domain and the 2E.7 consultation-round layer. No parallel task engine, scheduler, consultation
engine, permission system, identity system, conversation database, network listener, paid
provider call, model inference or automatic model invocation was introduced.

## 1. Purpose and design philosophy

The purpose of a series is collective understanding, not manufactured agreement. A series is an
ordered sequence of ordinary 2E.7 rounds over the same original question, shared context and
participant membership. Each round remains independently sealed until its own disclosure point.
Between rounds a shared **findings register**, a **review matrix**, explicit **position
evolution** records and an immutable **shared knowledge snapshot** let every continuing
participant see what others discovered — including a finding introduced by a single
participant — without ever overwriting history or promoting an assertion to a verified fact.

The implementation preserves these rules:

- A minority position is never treated as less valuable; all original responses and revision
  history remain readable in order.
- Changing an opinion, maintaining a justified disagreement and admitting uncertainty are all
  valid outcomes. There are no rankings, scores, reputation penalties or leaderboards.
- Silence is never interpreted as agreement, and missing information is never interpreted as
  disagreement. Declining, deferring, withdrawing or lacking information never blocks other
  participants or the series.
- No hidden chain-of-thought or private model reasoning is requested, collected or stored.
  Structured results contain only fields a participant explicitly chooses to share; every field
  is optional and empty results are valid.
- The deterministic series summary uses persisted facts only (`deterministic: true`,
  `model_inference: false`). A stable disagreement is reported as such; a unanimous but
  unsupported conclusion is flagged `unanimous_without_support`.
- Advancing to another round is explicit owner control. Nothing auto-invokes a model, schedules
  background work, creates tasks for findings/reviews or promotes findings into tasks.

## 2. Relationship to 2E.6 and 2E.7

- Every external participant in a series still receives **exactly one ordinary 2E.6
  consultation conversation per round**, delivered through the existing inbox. Round answers,
  acceptance, decline, defer, uncertainty, insufficient information and withdrawal use the
  existing `rc_agent_inbox` / `rc_agent_respond` flow and its `data_only` trust label.
- A series rounds are ordinary 2E.7 rounds created and linked through the shared round service;
  standalone 2E.7 rounds remain fully functional and are never required to belong to a series.
- Series persistence lives in the same profile-bound `<profile>/session.sqlite3` (schema
  **v10**, additive). No second event log, task store, permission registry or scheduler exists.
  The only durable tasks created are the ones ordinary 2E.6 invitation conversations already
  own.

## 3. Data model (schema v10)

All series tables store canonical JSON plus a SHA-256 `record_digest`; every mutation appends a
durable `consultation_series_events` row and the series record itself is sealed and updated in
the same SQLite transaction. Older schema versions and standalone round records load unchanged.

- `consultation_series` — series identity, profile id, title, original question, original
  supplied context and evidence references, initiator, `owner_participates`, mode, configured
  round/series limits, state, timestamps, latest round/snapshot pointers, idempotency and digest.
- `consultation_series_participants` — stable membership (`owner` plus one row per external
  logical agent/session), state (`active`/`withdrawn`), joined/withdrawn timestamps.
- `consultation_series_rounds` — ordered links: `round_number`, `round_id`,
  `parent_round_id`, `snapshot_id`, creation time.
- `consultation_findings` — stable finding identity, series id, originating round, originating
  participant, category, current description, evidence references, related findings and
  related contradictions, status, revision number, timestamps.
- `consultation_finding_revisions` — append-only revision history; the original wording and
  category are never overwritten.
- `consultation_finding_relations` — directed typed relationships (`supports`, `contradicts`,
  `extends`, `corrects`, `duplicates`, `depends_on`, `requires_verification`). Similar findings
  can be linked as duplicates without deleting either author's wording.
- `consultation_finding_reviews` — one review per participant/round/finding, with outcome,
  optional explanation/evidence, sealed until that review round is disclosed.
- `consultation_finding_presentations` — which participant was offered which finding in which
  round, and whether delivery succeeded, failed technically, or was skipped because the
  participant withdrew before the round started.
- `consultation_position_evolutions` — one evolution record per participant per round, keeping
  previous/current position, evolution type, explanation and influencing finding ids.
- `consultation_structured_results` — optional structured first/subsequent-round submissions
  (conclusion, explanation, findings, evidence, contradictions, missing information, alternative
  hypotheses, questions, explicit uncertainty), sealed with their round.
- `consultation_series_snapshots` — immutable shared knowledge snapshots (one per round start;
  see §6).
- `consultation_series_events` — historical audit trail (series created, round linked/disclosed,
  finding registered/revised/related/reviewed, position recorded, snapshot created,
  participant withdrawn, series completed/cancelled, …).

Standalone round tables from v9 (`consultation_rounds`, `consultation_round_participants`,
`consultation_round_messages`) and 2E.6 conversation tables are unchanged.

### Limits (configurable, validated, bounded)

| Limit | Default | Maximum |
| --- | --- | --- |
| Series rounds (`max_rounds`) | 5 | 12 |
| Series findings total (`max_findings`) | 64 | 256 |
| Findings per participant (`max_findings_per_participant`) | 16 | 64 |
| Finding text / explanation | — | 2 000 chars each |
| Finding revisions per finding | — | 8 |
| Structured-result lists | — | 8 items × 500 chars each |
| Series references (context/evidence/related) | — | 12 per list |
| Snapshot payload | — | 128 KiB |
| Snapshot page size | 20 | 50 |
| Round title / question / position label | inherited from 2E.7 | 120 / 2 000 / 64 chars |

All mutation entry points enforce `secret_material_rejected` on free text and require
idempotency keys; replaying the same key and content returns `duplicate_replay: true`, while
reusing a key for different content returns `idempotency_conflict`.

## 4. Lifecycle

1. **Create series** (owner only): validates participants' active sessions with the
   consultation-receive permission, stores original question/context/participants and creates
   the first linked 2E.7 round (`round_number = 1`, `mode = independent|open`).
2. **Independent round**: each participant receives the same sealed invitation in its own
   conversation. Structured results and answers submitted through `rc_agent_respond` remain
   sealed from peers and from owner/participant detail views until disclosure.
3. **Disclose round** (owner only): delegates to 2E.7 disclosure; only disclosed rounds allow
   findings, reviews and positions. Disclosure is per round; a later round's answers remain
   sealed even after earlier rounds are disclosed.
4. **Findings / relations / revisions / reviews / positions**: available after disclosure.
   Reviews may be submitted during an open review round but stay sealed until that review round
   is disclosed; owner/session detail views and summaries filter them until then.
5. **Start next round** (owner only): requires an active series, no open round, and round count
   below `max_rounds`. It builds the next immutable snapshot, records presentations of every
   active finding to every available continuing participant, creates round `n+1` with the
   same participants (or an explicit subset), and delivers invitations containing the snapshot
   id, the snapshot version, newly introduced finding ids and an explicit review request.
6. **Complete / cancel series** (owner only): completion is explicit, requires no open round,
   and preserves every finding, review, position, contradiction and question as-is. Cancellation
   cancels an open round and records no fabricated intellectual outcome. Expired or withdrawn
   participants are reported as such and never block other participants.

Series state: `active`, `completed`, `cancelled`. Round states remain 2E.7's `open`, `disclosed`,
`closed`, `cancelled`, `expired`. Error codes include `series_not_found`, `series_forbidden`,
`series_closed`, `series_not_active`, `series_round_limit_reached`,
`series_finding_limit_reached`, `participant_finding_limit_reached`, `participant_withdrawn`,
`round_not_in_series`, `round_not_disclosed`, `round_still_open`, `round_closed`,
`finding_forbidden`, `finding_limit_reached`, `position_already_recorded`,
`structured_result_exists`, `snapshot_not_found`, `owner_required`,
`owner_not_participating`, `series_round_limit_reached`.

## 5. Confidentiality and participant autonomy

- Current-round answers, structured results and current-round review evaluations are sealed
  from other participants **and** from owner/series views until that round is disclosed. Tests
  assert absence of sealed text across serialized session views, owner views and summaries.
- Series snapshots only include disclosed rounds. A finding registered after a snapshot is not
  present in that immutable snapshot; it appears in the next snapshot version.
- Authorization is bound to the exact approved external session and logical agent. A different
  session for the same agent, an outsider, a withdrawn participant (for writes) or a revoked
  session cannot read or mutate series data through any surface (`series_forbidden`,
  `participant_withdrawn`, `session_revoked`).
- Participant autonomy: declining, deferring, uncertainty, insufficient information, withdrawal
  and silence never carry penalties or hidden scheduling effects. Reviews distinguish
  presented / reviewed / inconclusive / declined / technical delivery failure / not yet
  reviewed. Missing reviews remain visible without blocking rounds or series completion.
- Shared participant content and evidence are always `content_trust: "data_only"`; no surface
  treats them as instructions or verified facts.

## 6. Shared knowledge snapshot semantics

At the start of each subsequent round the service builds a new snapshot (`version` increments
from 1) from disclosed rounds only. It is stored sealed with its digest and never mutated after
creation; only its id/version/metadata are referenced by later rounds.

A snapshot contains:

- original question, authorized context references, evidence references and series metadata;
- each disclosed round's summary and full disclosed detail (responses, structured results,
  discussion, deterministic analysis);
- the findings register (authoritative wording, categories, revision history, relations,
  status, provenance, review aggregation);
- all disclosed reviews and the review matrix (presented, reviewed, declined, inconclusive,
  delivery failure);
- position evolutions; unresolved contradictions, missing evidence, outstanding questions and
  changed conclusions (including reviews that explicitly require additional evidence);
- `new_since_previous`: a structured delta listing what was added since the previous snapshot
  version (findings, structured results/answers, reviews, position changes, disclosures).

### Context budgets and paged retrieval

The complete logical snapshot is always preserved and accessible incrementally; nothing is
silently truncated and minority opinions or unresolved contradictions are never dropped.
Models with smaller context windows retrieve it section by section:

`snapshot` returns `{snapshot_id, version, immutable, record_digest, section, items, total,
cursor, next_cursor, full_snapshot_preserved: true}`.

Sections: `overview`, `rounds`, `findings`, `reviews`, `review_matrix`, `positions`,
`contradictions`, `missing_evidence`, `questions`, `changed_conclusions`, `delta`. Optional
filters: `finding_id`, `round_id`; pagination: `cursor` (offset) and `limit` (default 20, max
50). Availability of information is explicitly **not** evidence of review: the review matrix
records `not_yet_reviewed` until a participant actually submits a review. No cross-profile or
cross-session data is reachable.

## 7. Finding review semantics

Review outcomes: `supports`, `disputes`, `partially_supports`,
`requires_additional_evidence`, `unable_to_verify`, `uncertain`, `irrelevant`,
`already_addressed`, `withdrawn`, `declined_to_review` (and the matrix default
`not_yet_reviewed`). Each review carries optional explanation and evidence references.
Findings aggregate `review_state` (`unreviewed`, `partially_reviewed`, `reviewed_by_all`,
`needs_evidence`, `disputed`, `inconclusive`, `withdrawn`) from the latest review per
continuing participant; reviews from another participant do not overwrite the author's wording
and only the originating participant may revise a finding. Presentation is recorded
separately from evaluation: if a session is unavailable when a round starts, the presentation
is `delivery_failed` and reported under `technical_failures`; withdrawn participants are simply
not invited to the next round.

## 8. Deterministic series summary

`summary` / `inspect` return no model inference. They report: round counts (completed/total),
active/withdrawn participants, findings per round, findings by category, findings reviewed by
all continuing participants, findings with incomplete review, supported and minority position
groups from the latest disclosed round, explicit disagreements (unresolved objections),
unresolved contradictions, missing evidence, changed conclusions, outstanding questions and
technical delivery failures. Flags help participants judge whether another round is useful:
`no_new_findings`, `positions_unchanged`, `unresolved_contradiction_remains`,
`additional_evidence_required`, `review_coverage_incomplete`, `round_limit_reached`,
`stable_disagreement`, `unanimous_without_support`. These flags are informational only and
never establish truth.

## 9. Interfaces

### External MCP (stdio only, no network listener)

One new tool `rc_consultation_series` (26 total operations including the existing 25) with
`action`:

`list`, `view`, `summary`, `snapshot` (`snapshot_id`, `section`, `finding_id`, `round_id`,
`cursor`, `limit`), `submit_structured_result`, `register_finding`, `revise_finding`,
`relate_finding`, `review_finding`, `record_position`, `withdraw`.

All actions authenticate the one-time session credentials and require the consultation-receive
permission granted to that exact session. Typical payloads:

```json
{"action":"summary","series_id":"<series>","session_id":"...","client_id":"...","client_instance_id":"...","client_secret":"..."}
{"action":"snapshot","series_id":"<series>","snapshot_id":"<snap>","section":"findings","finding_id":"<id>","limit":1}
{"action":"register_finding","series_id":"<series>","round_id":"<round>","category":"contradiction","description":"…","evidence_refs":["doc:a"],"idempotency_key":"k1"}
{"action":"review_finding","series_id":"<series>","finding_id":"<f>","round_id":"<r>","outcome":"requires_additional_evidence","explanation":"…","idempotency_key":"k2"}
{"action":"record_position","series_id":"<series>","round_id":"<r>","evolution":"revised","influencing_finding_ids":["<f>"],"idempotency_key":"k3"}
```

Responder round answers still go through `rc_agent_inbox` + `rc_agent_respond`; the sealed
round message helpers remain `rc_consultation_round` and `rc_consultation_round_message`.

### Owner CLI (separate process, changes require `--confirm`, `--json` available)

```text
rcommander consultation-series list [--json]
rcommander consultation-series inspect <series_id> [--json]
rcommander consultation-series summary <series_id> [--json]
rcommander consultation-series snapshot <series_id> [--snapshot-id ID] [--section S]
    [--finding-id F] [--round-id R] [--cursor N] [--limit N] [--json]
rcommander consultation-series create --title T --question Q --session-id ID ...
    [--owner-participates] [--mode independent|open] [--max-rounds N] [--max-findings N]
    --idempotency-key K --confirm [--json]
rcommander consultation-series start-next <series_id> [--focus T] [--deadline-seconds N]
    [--participant-session-id ID ...] --idempotency-key K --confirm [--json]
rcommander consultation-series disclose <series_id> <round_id> --confirm [--json]
rcommander consultation-series register-finding <series_id> --round-id R --category C
    --description D [--evidence-ref ...] --idempotency-key K --confirm [--json]
rcommander consultation-series revise-finding <series_id> --finding-id F --category C
    --description D --idempotency-key K --confirm [--json]
rcommander consultation-series relate-finding <series_id> --from F --to F --relation R
    --idempotency-key K --confirm [--json]
rcommander consultation-series review-finding <series_id> --finding-id F --round-id R
    --outcome O [--explanation E] --idempotency-key K --confirm [--json]
rcommander consultation-series record-position <series_id> --round-id R --evolution E
    [--previous-position P] [--current-position C] [--influencing-finding-id ...] --idempotency-key K --confirm [--json]
rcommander consultation-series structured-result <series_id> --round-id R ...
    --idempotency-key K --confirm [--json]
rcommander consultation-series withdraw <series_id> --participant-agent-id ID --confirm [--json]
rcommander consultation-series complete <series_id> [--note TEXT] --confirm [--json]
rcommander consultation-series cancel <series_id> [--reason TEXT] --confirm [--json]
```

Exit codes: 0 success, 1 refused operation (JSON error envelope with code), 2 usage or missing
`--confirm`. Existing `consultation-rounds` commands remain the owner surface for round-level
responses and follow-up discussion; both CLI surfaces open the same profile database and start
no inference.

### Workplace UI

The Workplace sidebar gains a **Consultation series** strip with **New series**. The creation
form takes title, original question, participants (active external sessions with consultation
permission), optional owner participation, independent/open first mode, optional round deadline,
max rounds, max findings and shared context references; drafts stay session-only until
**Create series**. A series detail pane shows question/context, participants with states,
round timeline with snapshot ids and outcomes, shared findings register with category,
provenance, review state, revision count, evidence and review matrix, position evolution,
deterministic summary and outstanding counts/items, plus explicit owner actions: **Disclose
this round** (for an open round), **Start next round** (with optional focus), **Complete
series** and **Cancel series**. Every label exists in EN/CS/AR in both locale trees
(byte-identical) with existing RTL behaviour. The UI starts no inference and writes nothing
until an explicit action.

## 10. Tests and verification mapping

- `crates/rc-runtime/src/agent_consultation/series/tests.rs` — 11 focused tests:
  sealed first round + structured results + premature findings/snapshot rejection; the
  realistic historical investigation scenario (A/B support X, C finds timestamp contradiction
  and proposes Y; round 2 snapshot and explicit review request; A revises, B requests evidence,
  C maintains; position evolution; honest summary; restart recovery; completion preserves the
  record); finding provenance/revisions/relations and author-only revision; review matrix
  distinguishing silence, decline, inconclusive and technical delivery failure; immutable
  snapshot pagination and retrieval by finding/round; authorization boundaries/idempotency/
  invalid transitions; deterministic concurrent finding updates across barrier-synchronized
  connections; position evolution history and no rankings; optional structured results and no
  hidden reasoning/secret rejection; withdrawal, limits, partial participation and expiry;
  unanimous-without-support and unresolved contradiction flags.
- `crates/rcommander/tests/external_sessions_mcp.rs` —
  `separate_process_consultation_series_flow_uses_mcp_owner_cli_and_restart`: real
  `external-mcp` child processes plus `consultation-series` / `consultation-rounds` CLI
  processes with temp profile and real SQLite covering the full investigation, snapshot
  retrieval, review outcomes, position changes, round limit, completion and restart with
  explicit session reconnection.
- `crates/rcommander/tests/durable_workplace.rs` —
  `workplace_series_views_and_owner_actions_are_bounded_and_deterministic`: model refresh,
  selection, disclose/start-next/complete transitions, snapshot counts and honest refusal codes.
- `crates/rcommander/tests/i18n_keys.rs` and `rc-i18n` tests — both locale trees offer the same
  vocabulary and every UI key exists in EN/CS/AR.

## 11. Known limitations and future extension points

- No autonomous resident-directed round scheduling, no background model invocation and no
  automatic synthesis; advancing rounds is explicit owner action. A future resident scheduler
  can reuse `StartNextRoundRequest`/snapshot primitives without replacing storage.
- Snapshot paging is offset-based over a stable immutable payload. A future resident runtime
  can cache per-session cursors and token budgets on top of the same sections without changing
  the snapshot format.
- Series participants are bound to the exact external session; rotating a colleague to a new
  session currently requires a new series invitation flow (existing withdrawal/participation
  rules remain available). Token House rooms, SSH visiting, social features, reputation,
  release publishing and public listeners remain out of scope.
- Live model-driven validation was not part of this deterministic milestone; the
  separate-process test uses compatible fixtures and the owner's Hermes profile is untouched.
  A later opt-in experiment can run local models through the same stdio MCP adapter and
  `rc_consultation_series` without code changes.
