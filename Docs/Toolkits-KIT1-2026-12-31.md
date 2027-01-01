# KIT.1 — Activity toolkits, on-demand tool discovery and task-based preparation

Date: 2026-12-31. Status: implemented and locally verified; merged with KIT.1 as described in
`ImplementationStatus.md` and `DevelopmentHandoff.md`.

## 1. Objective and architecture

An authorized resident or external agent can request:

> "Please prepare filesystem, Git and Rust development tools for this project."

The request is one ordinary typed durable Task (`task_type = "toolkit"`, with a typed
`toolkit_request` object). Completion uses the existing durable task/evidence/event path. The agent
receives a compact activity toolkit over the authorized capability catalogue; complete tool
definitions stay discoverable on demand without permanent full-catalogue injection. Deterministic
discovery alone is sufficient and no inference provider is required.

A toolkit is **selection state over the existing capability catalogue**. Preparing a toolkit never:

- executes a selected tool, shell, Git command or package installation;
- reads or modifies project files or Git state;
- changes permissions or expands existing grants;
- opens a network connection, creates credentials or starts inference.

Every actual invocation still uses the existing broker, policy, approval, task-scope and audit
path. Revoked permissions take effect immediately even for pinned or previously prepared tools.

### Modules

- `crates/rc-runtime/src/toolkits/mod.rs` — transport-independent `ToolkitCatalogue`, deterministic
  family/keyword/identity resolution, availability classification (`Available`, `Unavailable`,
  `Unauthorized`, `Unknown`, `Stale`), and typed catalogue views.
- `crates/rc-runtime/src/toolkits/service.rs` — persistent `ToolkitService` over the existing
  profile SQLite database; all operations, lifecycle, recommendations, pins, presets, feedback
  metrics and compact provider-context rendering.
- `crates/rc-runtime/src/toolkits/benchmark.rs` — reproducible held-out deterministic benchmark
  harness, optional replaceable `RecommendationModelAdapter` boundary and synthetic 100/1,000-entry
  catalogue generator.
- `crates/rc-runtime/src/session_store.rs` — additive **schema v17** tables:
  `toolkit_states`, `toolkit_current`, `toolkit_recommendations`, `toolkit_presets`,
  `toolkit_pins`, `toolkit_metrics` with indexes. Existing tables and migrations v1–v16 are
  preserved; `SESSION_SCHEMA_VERSION = 17`.
- `crates/rc-runtime/src/external_sessions.rs` — `ExternalTaskType::Toolkit` (3 deterministic task
  types total), bounded `toolkit_request` schema, typed submission payload, session preflight and
  executor branch in the existing queued-task runner.
- `crates/rcommander/src/toolkit_cli.rs` — owner CLI `rcommander toolkit <operation>`.
- `crates/rcommander/src/model/toolkits.rs`, `ui/toolkit_view.rs`,
  `ui/workplace_view.rs` — native Workplace toolkit panel and model actions.
- `crates/rcommander/src/external_mcp.rs` — `rc_task_submit` accepts `task_type: "toolkit"` plus a
  typed `toolkit_request`; the 30-tool external MCP catalogue and permission catalogue are
  unchanged.

## 2. Actual catalogue inventory

The inventory is built from actual sources, never fabricated:

- `ToolkitCatalogue::runtime_default()` builds from:
  - the 30 `ExternalOperation` entries (verified: `ExternalOperation::ALL.len() == 30`), source
    `external_collaboration`, with their existing permission requirements;
  - the separate file-manager MCP descriptors from `rc_agent::server::catalogue_descriptors(true,
    true)`, source `file_manager_mcp` (29 tools at baseline), including conditional Git tools;
  - native built-in descriptors available without a live GUI profile (1 baseline entry).
- `ToolkitCatalogue::with_records(Model::catalogue_records())` in the native application adds the
  existing native built-in/provider/wait tools and configured/registered MCP server tools from the
  owner's actual catalogue records; existing ids win and nothing is invented.
- `ToolkitCatalogue::with_developer_tools(ProjectScope, backups_root)` adds native
  `DeveloperTools` entries only when an actual `DeveloperTools` binding produces them for a real
  project directory. Without such a binding, Rust project compilation/execution is reported as
  missing rather than claimed available.

Measured `runtime_default()` inventory (CLI `toolkit inventory`, temporary profile):

| Field | Measured value |
| --- | --- |
| Total entries | 60 |
| Installed | 60 |
| Available (native owner context) | 60 |
| External collaboration operations | 30 |
| File-manager MCP tools | 29 |
| Native baseline tools | 1 |
| Sources | native 1, external_collaboration 30, file_manager_mcp 29 |
| Families (overlapping counts) | collaboration 30, development 13, document 11, filesystem 32, git 8, mailbox 1, network 3, orders 1, rust_development 2 |
| Catalogue revision | `84fd31194083c342d7043ddfe747ab64e14cbbaa2b674f2a9e4fb2b44287198b` |

With an actual temporary Cargo project binding, 8 `DeveloperTools` entries were added (68 entries in
the benchmark fixture); a locally configured translation plugin added one more entry (69). The
external collaboration and file-manager catalogues remain separate sources and transports:
discovery never exposes a tool through another transport and never grants access to its
implementation.

## 3. Toolkit ownership, lifecycle and storage

Toolkit identity is keyed by:

- profile id and authenticated principal id;
- session id (external sessions use the approved session; owner native/CLI surface uses the owner
  namespace);
- workspace ref, project ref, optional Order id and assignment revision;
- activity id and activity revision.

A principal may work concurrently on multiple activities and multiple Orders: each
`(scope, activity_id)` has its own `toolkit_states` record. Pins belong to
`(profile, principal)` and appear in all activities, while presets belong to
`(profile, principal)` and are private. The current activity pointer is stored per scope in
`toolkit_current`.

Records carry `schema_version`, monotonic `record_revision`, `record_digest` (SHA-256 over the
sealed record) and `updated_at`. JSON is parsed and its digest verified on load; corruption fails
closed with `toolkit_storage_corrupt`. On restart or any state access, bindings are revalidated
against the current catalogue revision:

- an unchanged definition keeps the binding;
- a removed tool or changed definition revision prunes the binding and reports it in
  `pruned_tools`;
- availability, authorization, readiness and schema compatibility are recomputed on every view;
- an increased `activity_revision` invalidates older offered recommendations for that activity;
  a lower revision is refused with `toolkit_activity_stale`.

The ORD shared artifact drawer is not modified: toolkit state is agent working selection, not an
Order deliverable.

## 4. Typed Task operations

`ExternalTaskType::Toolkit` accepts a bounded `toolkit_request` (max 8 KiB request text, max 32
tool tokens, no unknown fields). Operations:

`inspect`, `inventory`, `search`, `describe`, `prepare`, `add`, `return`, `replace`, `explain`,
`recommend`, `reset`, `pin`, `unpin`, `use`, `accept_recommendation`, `reject_recommendation`,
`switch_activity`, `save_preset`, `list_presets`, `apply_preset`, `delete_preset`, `metrics`.

Durable Task identity, idempotency keys, duplicate replay/conflict, completion events, bounded
result summaries and evidence retrieval reuse the existing 2E.5 paths. Toolkits run inside the
existing queued-task executor; there is no toolkit scheduler, messaging system or status-polling
loop. A session is re-authorized before execution; a revoked session fails the submission with
`session_revoked` and leaves the toolkit unchanged. Request text is preserved verbatim as
`data_only`; it is never interpreted as instructions to the service.

An empty toolkit remains recoverable: `inspect` returns an explicit compact discovery hint and an
agent can explicitly request tools again (`prepare`/`add`/`search`/`describe`). External MCP agents
can submit another toolkit task at any time; the native UI and owner CLI expose the same actions.

## 5. Explicit requests, negation and clarification

Resolution order:

1. Exact qualified tool identity (`server__tool`) or unique bare tool name resolves without
   inference.
2. Known family tokens (filesystem, git, rust_development/rust, development/development tools,
   document, translation, network, mailbox, orders, collaboration) expand deterministically from
   the catalogue.
3. Natural-language family aliases and deterministic negation clauses are parsed; negation removes
   families such as "Do not give me network tools", "filesystem tools, but read-only" restricts to
   `Danger::ReadOnly`.
4. A deterministic keyword/category fallback handles remaining meaningful text.
5. Ambiguous or empty requests return `needs_clarification` with up to five bounded family options
   and never mutate the toolkit. Unrecognized/no-action phrases ("I am only discussing PostgreSQL.
   Do not prepare anything.") return `no_action = true`.

Explicit tool tokens take precedence over automatic expansion and negation. A family or tool that
is missing is reported in `missing`; an installed capability that requires owner-granted
permissions the actor lacks is reported in `unauthorized` with its permission codes. No tool is
manufactured or silently substituted.

## 6. Recommendations, feedback and privacy

Recommendations are optional, bounded and deterministic:

- default batch 4, maximum 5; TTL 900 seconds;
- computed from explicit intent/activity, current catalogue, authorized availability, selected
  state and exclusion of already effective tools/pins; no hidden model reasoning and no inference;
- explicit selections and pins are never removed by a recommendation;
- accepting validates the batch, selected tool, catalogue revision, activity revision and expiry;
  it retains the chosen tool, removes unused sibling offers, and preserves explicit selections,
  pins and other toolkits;
- rejecting, invalid selections, cancelled tasks and expired/invalidated offers are tracked and do
  not consume the batch;
- delayed recommendations from an obsolete activity revision or changed catalogue are invalidated
  and refused.

Feedback counters are stored per `(profile, principal, tool_id)` in `toolkit_metrics`:
`offered`, `selected`, `used`, `missed`, `expired`, `rejected`. Selection (`accept`) and actual
use (`use`) are separate; `missed` records requested capabilities with no available match;
`expired` includes unused siblings and TTL expiry; `rejected` records explicit rejections. Only tool
identifiers and technical counters are stored; conversation content, hidden reasoning, memory and
unrelated histories are not collected. Reporting is opt-in through the explicit `metrics`
inspection operation. An agent is never penalized for requesting more tools, rejecting a
suggestion or reporting an unavailable capability.

## 7. Context-management strategy

- `Inspect`/`Search`/`Explain`/`Describe` are compact by default; schemas are not included in the
  toolkit view (only `schema_bytes`/`revision`). `Describe` returns one exact schema on demand and is
  a zero-side-effect read.
- `ToolkitService::render_provider_context` renders a bounded provider fragment with:
  - a permanent compact `discovery_hint` (so an empty toolkit still has a way to request tools);
  - at most `max_tools` (default 8, clamped 1–20);
  - schemas only when `include_schemas = true`, bounded by `max_schema_bytes`;
  - an optional `token_budget` using the existing `context_budget::estimate_text_tokens`; overflow
    is omitted and reported (`omitted_tools`, `omitted_schemas`, `budget_exhausted`);
  - a stable `context_fingerprint` over toolkit id, activity revision, catalogue revision, bound
    revisions and membership; unchanged state yields identical bytes/fingerprint so provider
    prompt caching can be preserved.
- `context` summary reports measured JSON byte counts and estimated token counts separately,
  including full catalogue bytes vs compact toolkit view bytes.

Measured context footprint (benchmark fixture, 68 entries; token counts are estimates from
`context_budget::estimate_text_tokens` over measured JSON, bytes are measured):

| Representation | Measured bytes | Estimated tokens |
| --- | --- | --- |
| Full catalogue injection (all summaries + schemas) | 56 819 | 14 205 |
| Compact discovery search (≤5 results, no schemas) | 2 578 | 645 |
| Prepared filesystem toolkit view (compact, no schemas) | 30 994 | 7 748 |
| Rendered provider fragment (max 8 tools, no schemas, discovery hint) | 1 627 | 407 |
| Recommendation view (4 candidates, metadata only) | 1 915 | 479 |

## 8. Mandatory acceptance and regression coverage

`crates/rc-runtime/src/toolkits/tests.rs` contains the mandatory two-agent scenario (Agent A Rust
Order; Agent B translation Order) covering: durable Task creation and completion events; no polling
or inference; only appropriate tools per agent; honest missing/unauthorized reporting; no
execution or permission change; pinning; temporary documentation activity; returning unrelated
tools while keeping the pin; discarding a delayed recommendation from an obsolete activity
revision; Agent B isolation; permission revocation even for pinned tools; restart revalidation and
stale pruning; empty toolkit recovery and re-request by both agents. A separate test covers one
resident working on two Orders simultaneously with assignment-revision scoping.

Additional tests cover duplicate submissions, idempotency conflict, cancelled preparation and
cancelled recommendation acceptance, session revocation while queued, no-action conversation,
missing inference provider (all results report `inference_used: false`), concurrent toolkit
modifications (two threads, both additions retained), overlapping membership and pins, private
presets, cross-profile/cross-Order/principal isolation, stale schemas/catalogue changes,
recommendation expiry/rejection/invalid selection, manual preferences overriding predictions,
context budget exhaustion and cache fingerprint stability, zero-side-effect discovery, external
MCP/file-manager MCP separation, EN/CS/AR key parity and existing ORD.1–3 compatibility. All
fixtures use isolated temporary profiles, on-disk SQLite and deterministic clocks.

## 9. Benchmark methodology and measured results

Harness: `crates/rc-runtime/src/toolkits/benchmark.rs`. Reproduce with:

```sh
cargo test -p rc-runtime --lib toolkits::tests::benchmark -- --nocapture
```

- **Dataset**: 13 held-out evaluation intents defined before measurement (`default_heldout_cases`)
  covering exact tool requests, natural-language descriptions, multiple required capabilities,
  ambiguity, negation, no-action conversation, unavailable tool, similar names and conditional
  availability. The set was not used to tune ranking.
- **Strategies**: deterministic catalogue lookup (baseline) measured through the real
  `ToolkitService` and profile SQLite store with a fresh owner context per case. Laya and Tev1
  model adapters were not configured/available in this environment; no model was downloaded,
  started or billed and no model measurements are claimed. `RecommendationModelAdapter` is an
  optional, replaceable boundary for a future local benchmark.
- **Catalogues**: actual runtime catalogue plus actual native developer tools for a temporary
  Cargo project and no translation plugin (68 entries); reproducible synthetic catalogues of 100
  and 1,000 entries generated deterministically by extending the real catalogue with realistic
  names, summaries, families and schemas.
- **Metrics**: Top-1/Top-3/Top-5 coverage on expected-answer cases (9), correct abstention on
  abstention cases (4), incorrect recommendations (excluded-family or spurious candidates), missed
  useful capabilities, clarification count, per-case latency (microseconds, includes real service
  + SQLite persistence), context bytes/tokens (bytes measured, tokens estimated), inference calls,
  retries, cache fingerprint reuse, activity-switch isolation and parallel-Order isolation.
- **Environment**: Windows 11, Rust stable debug test profile, local host, single run on
  2026-12-31; absolute latency is environment-dependent. Process RSS was not instrumented; memory
  is approximated by measured serialized catalogue bytes and shallow struct bytes.

Measured deterministic baseline (2026-12-31, one run):

| Catalogue | Entries | Top-1 | Top-3 | Top-5 | Correct abstention | Incorrect recs | Missed caps | Clarifications | Mean / p50 / p95 latency (µs) | Inference calls | Cache reusable | Activity switch isolated | Parallel Orders isolated |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Actual + developer (fixture) | 68 | 0.889 | 1.000 | 1.000 | 1.000 | 0 | 0 | 1 | 939.1 / 1072 / 1674 | 0 | true | true | true |
| Synthetic | 100 | 0.889 | 1.000 | 1.000 | 1.000 | 0 | 0 | 1 | 995.6 / 1192 / 1682 | 0 | true | true | true |
| Synthetic | 1 000 | 0.889 | 1.000 | 1.000 | 1.000 | 0 | 0 | 1 | 2987.0 / 3057 / 8453 | 0 | true | true | true |

The single Top-1 miss is `similar_git_log` ("Show me recent Git commits with git_log."):
`git_log` was ranked second behind `git_commit` within the batch, so Top-3/Top-5 remained covered.

Measured context comparison across catalogue sizes:

| Catalogue | Full injection bytes / est. tokens | Compact discovery bytes / tokens | Provider fragment bytes / tokens | Recommendation view bytes / tokens | Serialized catalogue bytes | Shallow struct bytes |
| --- | --- | --- | --- | --- | --- | --- |
| Actual + developer (68) | 56 819 / 14 205 | 2 578 / 645 | 1 627 / 407 | 1 915 / 479 | 56 819 | 35 234 |
| Synthetic (100) | 70 653 / 17 664 | 2 578 / 645 | 1 627 / 407 | 1 915 / 479 | 70 653 | 49 317 |
| Synthetic (1 000) | 460 308 / 115 077 | 2 579 / 645 | 1 628 / 407 | 1 915 / 479 | 460 308 | 446 137 |

The provider fragment stays bounded (about 1.6 KB / 407 estimated tokens) while the full
catalogue grows to 460 KB / 115,077 estimated tokens at 1,000 entries, demonstrating the context
efficiency goal for smaller models.

**Unavailable environments.** Laya and Tev1 adapters and any paid inference provider were
unavailable/not configured; their measurements are reported as unavailable with a reproducible
harness, not fabricated.

## 10. Native UI, CLI and MCP

- **Workplace UI**: a `Toolkit` button in the Workplace opens the native Activity toolkit window
  (`ui/toolkit_view.rs`). It shows current activity/revision/record revision, context byte/token
  summary, effective tools with availability, membership labels (explicit/recommended/pinned),
  danger, family, permission requirements and actions (Use, Describe, Pin/Unpin, Return), missing
  and unauthorized capabilities, pruned stale bindings, recommendations with Select/Reject,
  catalogue search results, one-tool description/schema, inventory counts, feedback metrics,
  personal presets (save/apply/delete), pending toolkit Tasks and the latest operation notice. All
  controls are ordinary egui widgets with keyboard focus/tab navigation and existing theme colors;
  labels are localized in EN/CS/AR using existing translation infrastructure and RTL-safe layout.
- **Owner CLI**: `rcommander toolkit <operation>` supports every operation with `--project PATH`
  to bind actual native developer tools, `--activity`, `--activity-revision`, `--text`, repeatable
  `--tool`, `--tool-id`, `--query`, `--limit`, `--max-batch`, `--recommendation`, `--preset`,
  `--order`, `--assignment-revision` and always-JSON output. Mutations require `--confirm`;
  read-only inspect/search/describe/inventory/explain/list-presets/metrics do not. Covered by
  `crates/rcommander/tests/toolkit_cli.rs` in a separate process with a temporary profile.
- **MCP**: existing `rc_task_submit` accepts `task_type: "toolkit"` with `toolkit_request`; the
  session must be approved for the `toolkit` task type and `external.task.submit`; results/evidence
  use existing bounded `rc_task_result` / `rc_evidence_get`; owner/agent namespace isolation is
  demonstrated in a separate-process MCP test. No new external MCP tool was added (30 unchanged);
  file-manager MCP remains a separate transport catalogue.

## 11. Validation and recovery

See `ImplementationStatus.md` and `DevelopmentHandoff.md` for final local validation counts,
cross-check/release/hosted CI references. Final local checks: formatting exit 0, strict clippy exit
0, workspace tests 99 suites / 4 939 passed / 0 failed / 45 ignored, all-targets 85 suites / 4 917
passed / 0 failed / 45 ignored, Windows GNU cross-check exit 0 (cross-check only), release build
exit 0 (361 s final tree). Hosted **Quality gates** PR #107 run `52998894833` succeeded on
`71cd3dfc`; merged fast-forward into `main`; no release published. Focused tests: `toolkits::tests` 6/6,
`toolkit_cli` 1/1, `i18n_keys` 5/5, `external_sessions` 13/13, new MCP toolkit test 1/1. Recovery
behavior is covered by restart/revalidation/stale-pruning tests, digest verification, corrupted
record fail-closed behavior through schema constraints, idempotent duplicate submission replay and
uncertain-submission handling inherited from 2E.5 (no automatic replay).

## 12. Known limitations and follow-ups

- Laya/Tev1/hybrid model measurements are not available in this environment; the optional adapter
  boundary and benchmark harness are present, and no model was downloaded or started.
- Deterministic resolution is alias/keyword/family based, not a general natural-language
  understanding model; ambiguous or novel wording asks a concise clarification instead of guessing.
- Process RSS was not instrumented; memory reporting uses measured serialized/shallow catalogue
  footprint.
- `Runtime default` external session catalogue includes the 30 external operations, 29 file-manager
  MCP descriptors and native baseline; live registered plugin/MCP tools are included when the
  native caller supplies `Model::catalogue_records()` (Workplace UI) or a caller injects a catalogue
  (`ExternalSessionService::with_toolkit_catalogue`). A default external session does not see
  arbitrary owner-local plugin tools unless that catalogue is supplied; this is conservative and
  prevents cross-boundary exposure.
- Benchmark latency includes local SQLite persistence in the debug test profile and is not a
  production performance guarantee.
- No automatic tool installation, tool fabrication, capability routing/manufacturing (KIT.2),
  billing, rewards, household federation, CORE.UX or release publication was started.

Recommended next milestone: **KIT.2 — capability routing and commissioning missing tools**, after
owner review of the KIT.1 UI/localization and optional local Laya/Tev1 benchmark adapters.
## KIT.2 integration review corrections (2026-12-31)

See [CapabilityRouting-KIT2-2026-12-31.md](CapabilityRouting-KIT2-2026-12-31.md) §1. Compact
provider context is now integrated into production `Model` chat tool rounds for active toolkits
(including empty toolkits retaining only the discovery pair), never alongside the complete
catalogue; measured request bytes are recorded there. `Use` remains metadata-only but no longer
increments executed/used metrics; execution accounting requires broker receipts and separates
offered/selected/explicit_requested/attempted/authorized/executed/failed/cancelled/rejected.
Benchmark exact-mention precedence, read-only effect-class filtering, round-robin multi-family
coverage, strict expected bindings and fresh held-out cases were added while preserving the
original benchmark. Fingerprint equality is no longer described as a prompt-cache hit. Workplace
toolkit reasons/notices are localized EN/CS/AR and Order scope supplied to external toolkit
tasks is verified against OrderService participation and current assignment revision.
