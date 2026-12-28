# Agent-facing waiting tools, interactive Workplace and owner-approved continuation — Milestone 2E.4

Date: 2026-12-28. Status: implemented and fixture-verified in an isolated profile; no live provider,
paid request, model download or owner-profile change was used. Autonomous model wake-ups remain a
future milestone.

Labels used in this document: **Verified** = covered by an automated test or measured fixture in
this repository; **Observation** = measured result from this working copy; **Recommendation** =
proposed direction, not implemented scope; **Hypothesis** = plausible but untested.

## 1. Existing mechanisms discovered

**Verified from the repository:**

- `rc_runtime::durable_tasks::SqliteTaskStore` is the single authoritative durable task store over
  the profile's SQLite session database (WAL, `synchronous = FULL`, sealed JSON + SHA-256 digest,
  stable error categories, schema version checked before migration). `TaskWaitService`,
  `WorkplaceOperationalService`, `review`/continuation packages and the new continuation flow all
  read and write through it; no parallel database or event registry was introduced.
- `rc_runtime::task_wait_service::TaskWaitService` owns deterministic waiting: revision/attempt
  binding, process identity, authorized file observation, scheduled time/deadline, task completion
  dependency, explicit owner/manual waits, bounded scheduling and restart reconsideration. It emits
  typed durable continuation events in the same transaction as the wait/result transition.
- `rc_runtime::task_events` defines durable continuation events: pending → delivered →
  acknowledged/cancelled, idempotent redelivery of the same event id, fencing of obsolete events,
  reconciliation events and bounded evidence references.
- `rc_runtime::task_continuation` builds the compact continuation package from authoritative
  records with explicit omissions, safety-critical flags and bounded retrieval references.
- `rc_core::agent_tools` owns scoped `AgentToolPermission`/`AgentToolGrant`; execution-time
  authorization and `revalidate` before publication already existed for provider/setup/resource
  tools. `AgentToolPermission::ALL` previously had 7 permissions; 8 waiting/continuation
  permissions were added as independent least-privilege capabilities.
- `rc_runtime::agent_provider_tools` / `rc_runtime::native::provider_tools` established the thin
  `NativeTool` adapter pattern, `Danger::ReadOnly` vs `Mutating`, capability discovery descriptors
  and logical-agent identity independent of serving provider/model.
- `rc_runtime::dispatch::Dispatcher`, `rc_core::quota::QuotaLedger`, `rc_core::admission` and
  `rc_runtime::resource_coordination::ResourceCoordinator` are the existing inference admission,
  quota reservation/settlement and local resource lease infrastructure. Provider dispatch uses
  the application `LlmBackend` (proxy/TLS/credential boundary); no alternative inference path was
  added.
- `rc_runtime::workplace_tasks::WorkplaceOperationalService` is the read-only Workplace projection;
  `crates/rcommander/src/ui/workplace_view.rs` is the native panel/detached window; `Model` owns
  the session database, profile path, chat audit and background worker lifecycle.

## 2. Preliminary investigation findings

### 2.1 Waiting-service performance and GUI responsiveness

**Observation (fixture, 200 scheduled waits, 7 bounded ticks):**

- First batch examined 32 due conditions in ~72 ms; the full pass over 200 waits took ~414 ms
  (~2.1 ms per wait). An unchanged follow-up tick took ~0.049 ms and changed nothing.
- The 2E.3 measurement over 1,000 waits (~1.9 s across ~32 ticks, ~60 ms per batch) matches this
  shape: SQLite transactions and filesystem/process observation inside a tick can visibly stall
  the render thread when triggered synchronously from `poll_task_waits`.

**Architecture chosen — Verified:**

- `crates/rcommander/src/model/task_wait_worker.rs` is one bounded worker thread per process
  (`TaskWaitWorker`) around the **same** `TaskWaitService::tick()`. The GUI requests a tick only
  when due; `poll_task_waits` drains finished results non-blockingly and requests the next tick
  when one is due. There is no thread per waiting condition, no second waiting engine, no scheduler
  daemon and no mandatory system service.
- `task_wait_tick_in_flight()` keeps the UI repaint timer alive while a tick runs; the worker's
  unit test proves the GUI `poll_task_waits` call returns immediately during a deliberately slow
  observation and that a second tick is never queued while one is in flight. A synchronous
  `service.tick()` fallback remains for headless/test models without a worker so 2E.3 deterministic
  tests keep their exact timing.
- Event-first scheduling (`next_wait_due_at`, persisted due slots), bounded observation batches,
  clean worker shutdown on drop and zero inference on unchanged waits are preserved.

### 2.2 Real inference-resource release

**Verified by `crates/rcommander/tests/inference_release.rs`:**

- An agent entering a legitimate external wait releases the real `Dispatcher` quota reservation and
  local `ResourceCoordinator` admission capacity through the application-facing services, not only
  through a standalone fixture. The test uses a controlled clock, a deterministic provider and an
  isolated temp profile, then demonstrates a second authorized request can use the released
  capacity. Waiting does not retain model-generation capacity, provider execution slots, quota
  ledger holds or database transactions.

### 2.3 Evidence completeness and bounded retrieval

**Verified:**

- Continuation packages distinguish `exact`, `at_least` and `unknown` omission completeness, with
  `returned`, `omitted`, `total_known` (optional), `known_minimum`, `further_retrieval` and
  `retrieval_ref`. A partial bounded query can no longer be rendered as complete.
- `ContinuationEvidenceCoverage` reports evidence returned/omitted/known total/complete separately
  from the evidence reference list; the 64-record retrieval bound never claims completeness.
- Safety-critical categories (waiting conditions, blockers, pending owner decisions, exclusions,
  required permissions) are flagged `safety_critical` when omitted, set
  `requires_review_before_continue`, and block approval until reviewed. Exact totals are obtained
  from bounded store counts (e.g. `count_evidence`) rather than unbounded row loads.

## 3. Architecture selected

**Verified:**

1. **One waiting service, one store, one event ledger.** All new surfaces are adapters over
   `TaskWaitService`, `SqliteTaskStore` and `task_events`.
2. **Typed agent tools in `rc_runtime::task_wait_tools`** with a shared `WaitToolContext`, static
   capability descriptors in `capabilities.rs`, native adapters in `native/wait_tools.rs`, and
   offered-tool filtering in `model/agent_wait_tools.rs` by scoped grants.
3. **Durable owner decision record** in a new additive schema v6 table
   `task_continuation_decisions` (sealed JSON + SHA-256 digest, compare-and-swap record revision,
   partial UNIQUE index for one `prepared` decision per event, global UNIQUE attempt id). The
   original attempt, event, evidence and decision history are never overwritten.
4. **Approval flow in `rc_runtime::task_continuation_flow` and `continuation_dispatch`:**
   review → validate mandatory conditions → prepare decision + preallocated new attempt id →
   create new attempt with its own stable id → reconstruct compact context → revalidate event,
   task revision, attempt, binding, gate (credential/disclosure/workspace/permission), cost ceiling
   → admit local resource lease (when local) → admit/reserve quota through `Dispatcher` →
   recheck immediately before dispatch → durably mark `dispatched` → call ordinary provider
   `Backend` → settle ledger → record checkpoint/attempt/decision state → release lease.
5. **Workplace is an owner surface over the same services:** owner actions call model methods
   (`Model::owner_*`, `Model::approve_continuation*`), never UI text scraping; lifecycle states are
   presentation projections; every action revalidates and refreshes from durable truth.
6. **Bounded evidence previews in `rc_runtime::evidence_preview`:** explicit byte window using
   `Seek`/`Read`, SHA-256 verification only for files up to 256 KiB (`not_verified_large`
   otherwise), path traversal refusal outside the evidence root, control-character stripping,
   `content_trust: data_only`.
7. **Headless CLI opens the task store directly** without booting the GUI, running startup
   reconciliation or starting inference; read-only inspection is separated from `--confirm`
   mutations.

## 4. Implemented functionality

### 4.1 Agent-facing deterministic waiting tools

`rc_runtime::task_wait_tools` exposes 9 tools (descriptors in the capability catalogue, offered
only when the covering scoped permission exists):

| Tool | Purpose | Permission | Read/Write |
| --- | --- | --- | --- |
| `register_wait` | Register supported authorized wait (process, authorized file, scheduled time, dependency task) with revision/attempt binding | `wait.observe.register` | mutating |
| `inspect_wait` | Inspect own or explicitly shared wait | `wait.own.inspect` / `wait.shared.inspect` | read-only |
| `list_waits` | Bounded visible waits | `wait.own.inspect` / `wait.shared.inspect` | read-only |
| `list_continuation_events` | Bounded events addressed to agent/tasks | `continuation.event.inspect` | read-only |
| `inspect_continuation_event` | Inspect one event (outcome, evidence refs, delivery state) | `continuation.event.inspect` | read-only |
| `acknowledge_continuation_event` | Confirm receipt only (not execution approval) | `continuation.event.acknowledge` | mutating |
| `stop_wait_observation` | Stop observing own wait (never cancels task or terminates external work) | `wait.observation.stop` | mutating |
| `inspect_task_continuation` | Compact continuation package with omissions/retrieval refs | `continuation.inspect` | read-only |
| `retrieve_continuation_section` | Bounded page of omitted waits/evidence/revisions | `continuation.evidence.retrieve` | read-only |

**Registration response (Verified):** returns `status: "accepted"`, stable wait id, task id,
revision, attempt id where applicable, observation type/availability, next eligible check,
deadline, result destination, expected notification behavior
(`durable_continuation_event_without_automatic_model_resume`), `further_model_activity_required`,
`owner_intervention_required`, `model_polling_required: false`, `automatic_model_resume: false`.
A successful registration transfers observation responsibility to the runtime only while a host
process ticks the shared waiter; it never implies automatic model continuation.

**Permission model (Verified):** the 8 wait/continuation permissions are independent grants
(`AgentToolPermission::ALL` = 15, `GRANTABLE` = 14 excluding `ProviderActiveOperation`). Observing
a wait never implies starting/terminating the operation, changing the task objective, approving
configuration, triggering another agent, starting inference or spending money. Task scope is
checked via `authorize_task_for` / `revalidate_task_for`; logical agent identity is checked
independently of serving model; revocation is immediate and pending reads publish no data; refusal
codes (`permission_required`, `agent_out_of_scope`, `task_out_of_scope`, `grant_revoked`,
`grant_expired`) carry localized messages and the required permission code without leaking
inaccessible task content.

### 4.2 CLI integration

Headless commands (implemented in `crates/rcommander/src/continuation_cli.rs`, documented in
`rcommander --help`):

```
rcommander tasks list [--state S] [--recipient A] [--limit N] [--json]
rcommander tasks inspect <task_id> [--json]
rcommander tasks continuation <task_id> [--json]
rcommander tasks continuation-section <task_id> <section> [--offset N] [--limit N] [--json]

rcommander waits list [--task ID] [--state S] [--limit N] [--json]
rcommander waits inspect <wait_id> [--json]
rcommander waits register --task <id> --kind scheduled_time|file_availability|external_process|task_completion|owner_approval
    (--at T | --after-seconds N | --path P | --pid N | --dependency ID | --decision-id ID)
    --awaited TEXT [--confirm] [--json]
rcommander waits stop-observation <wait_id> --confirm [--json]

rcommander events list [--task ID] [--recipient A] [--state pending|delivered|acknowledged|cancelled] [--include-fenced] [--limit N] [--json]
rcommander events inspect <event_id> [--json]
rcommander events acknowledge <event_id> --confirm [--json]
rcommander events cancel <event_id> --confirm [--json]
```

**JSON envelope (stable, versioned):**

```json
{
  "schema_version": 1,
  "command": "tasks.list",
  "ok": true,
  "passive": true,
  "data": { "...": "..." }
}
```

Errors: `{"schema_version":1,"command":"...","ok":false,"error":{"code":"...","message":"..."}}`;
exit 0 success, 1 operational refusal/failure, 2 usage. Mutations require `--confirm` and return
`passive: false`; missing confirmation returns `confirmation_required` without changing storage.
Profile isolation uses `RCOMMANDER_CONFIG_DIR` (verified by a test that a second directory sees
neither tasks nor events). Read-only commands never boot the GUI, never reconcile startup and
never infer. A CLI-registered wait is durable, but **no observer is active after the CLI process
exits** (`observation_active: false`, `observer_after_exit: "none"`); observation resumes only in
a process that runs the waiting service (e.g. the GUI). Stopping observation never terminates an
external process; cancelling an event preserves the underlying wait/result/evidence.

### 4.3 Interactive Workplace — first owner controls

`crates/rcommander/src/ui/workplace_view.rs` now exposes bounded owner actions inside the
existing background detail; all are backed by `Model` methods using the durable stores:

- inspect a waiting condition, latest confirmed observation, lifecycle state and pending
  continuation blockers;
- acknowledge a continuation event (receipt only; never authorizes execution);
- dismiss/cancel a notification while preserving the event row, evidence and result;
- stop observing a wait (leaves the task and external operation untouched);
- request continuation review (read-only projection);
- inspect the continuation review (agent, objective, revision, previous attempt, confirmed wait
  outcome, last accepted checkpoint, proposed next action, provider/model, local/remote,
  estimated resources, privacy/cost consequences, credential status, blockers, omissions);
- approve an eligible continuation, decline, or defer;
- inspect bounded evidence previews and retrieve more bounded content.

**Lifecycle states (text + icon + color, accessible):** Waiting, Observation active, Observation
unavailable, Result available, Awaiting acknowledgement, Awaiting owner decision, Ready for
continuation, Continuation blocked, Reconciliation required, Continued, Superseded. Selection is
stable across refreshes (`WorkplaceSelection::Background`), narrow layouts keep the existing
single-column layout, detached/panel hosts share the same drawing code and RTL strings are
preserved. Clear semantics are textually explained: stop observing ≠ cancel task ≠ terminate
external process; dismiss notification preserves evidence; acknowledgement ≠ approval.

### 4.4 Bounded evidence preview

`owner_preview_evidence(evidence_id, offset, max_bytes)` uses
`rc_runtime::evidence_preview::preview_evidence`, shows `evidence_id`, kind/label, size, offset,
returned bytes, excerpt, further-content flag, reported exit status (only from authoritative wait
observation codes), digest presence and explicit verification/integrity status
(`digest_verified`, `integrity_failed`, `not_verified_large`, `reference_only`). The excerpt is
labelled untrusted data; control characters are stripped; traversal outside the evidence root is
refused. A 1 MiB fixture log returned 2,048 bytes in ~4 ms with `not_verified_large` integrity and
`further_content_available: true` (no whole-file load).

### 4.5 Explicit owner-approved continuation

**Review + validation (Verified):** `review_continuation` reports eligibility, blockers,
omissions, bounded evidence previews, provider plan (if the task has a resolvable serving model)
and decision history. Mandatory checks include event identity/state/fencing/cancellation,
actionable category, task existence/state/revision/current attempt/active waits, attempt history
binding, reconciliation/uncertain states, safety-critical omissions, pending owner decisions,
existing accepted/unfinished decisions.

**Approval lifecycle:** `begin_approval` creates a durable sealed `prepared` decision with a
preallocated new attempt identity; repeated approval reuses it; a completed decision returns
`already_completed`; an in-progress decision returns `in_progress`; an uncertain decision blocks
with `uncertain_effect_requires_reconciliation`. Decisions that were blocked before an attempt
existed clear the preallocated attempt id so a corrected explicit approval can proceed; any
attempt already created keeps its identity and history.

**Dispatch:** `approve_and_dispatch` revalidates event, task revision, attempt, package safety,
provider/model binding (exact identity, connection, locality — never substituted), gate checks
(credential validity, remote disclosure authorization, workspace availability, permission),
cost ceiling, local resource admission via `ResourceCoordinator`, quota reservation via existing
`Dispatcher`, and a final recheck immediately before the provider call. On refusal it releases
the lease, abandons the quota reservation and never calls the provider. On success it durably
marks `dispatched` before calling the provider backend, settles the ledger, records a checkpoint
and completes the new attempt; the task returns to `Ready` with the original attempt/evidence
preserved.

**Context reconstruction (Verified):** `build_resumed_context` produces a compact prompt from
authoritative task revision, wait outcome, package fields, omissions and retrieval refs; it
distinguishes task-record statements from verified wait outcomes and marks all quoted content as
untrusted data, tells the agent not to repeat the verified external operation, progressively
trims optional sections for small budgets, and refuses with `context_budget_insufficient` rather
than silently dropping critical information. A 200-wait fixture package was 3,887 bytes; the
reconstructed prompt was 1,631 bytes (~408 estimated tokens) with explicit omission references.

**Failure/restart/uncertain execution (Verified):**

- Crash after approval but before durable preparation: prepared decision or absence; explicit
  re-approval converges on the same decision id/attempt id (no duplicate attempt).
- Crash after preparation but before dispatch: prepared decision reused; attempt creation is
  idempotent; if startup reconciliation marked the running attempt `Interrupted`, an explicit
  retry refuses with reconciliation/continuation-in-progress instead of replaying.
- Crash/response loss after the durable `dispatched` mark: decision becomes `uncertain`, attempt
  `Unknown`, task `Unknown`; approval returns `uncertain_effect_requires_reconciliation`; no
  automatic replay. Missing responses are treated as possible charges, not "no cost".
- Refusals before dispatch leave the task `Ready`, attempt `Failed` with a stable reason, and
  release resource/quota reservations; decision history records `blocked`.
- Application restart never auto-resumes a task; only explicit owner approval creates the next
  attempt.

**Duplicate prevention:** durable decision uniqueness (partial index on one `prepared` decision
per event), compare-and-swap record revisions, unique attempt id, state checks returning
`already_completed`/`in_progress`, and deterministic tests with two store handles racing approval
and duplicate completion.

### 4.6 Schema and persistence

- `SESSION_SCHEMA_VERSION` 5 → 6 additive migration creates `task_continuation_decisions`
  (columns include sealed `record_json` + `record_digest`, `record_revision`, owner, provider,
  model, local, cost ceiling, note, block code, dispatch outcome, timestamps) and four indexes:
  event lookup, task lookup, unique `prepared` per event, unique attempt id. Existing v1–v5
  migration tests still pass; no existing database is deleted/truncated/recreated.
- `CONTINUATION_SCHEMA_VERSION` 2 → 3 for omission completeness/evidence coverage fields.
- `EVIDENCE_PREVIEW_SCHEMA_VERSION = 1`.

## 5. Performance measurements

**Observation (deterministic fixture, Windows working copy, debug test profile; representative,
not a benchmark guarantee):**

| Measurement | Fixture | Result |
| --- | --- | --- |
| Waiting first observation pass | 200 scheduled waits, bounded batches of 32 | 7 ticks, ~414–425 ms total; first batch ~72 ms (~2.1 ms/wait) |
| Unchanged waiting tick | same population, no due changes | ~0.05 ms, `changed = false`, zero inference |
| Event list (20) | 40 events | ~0.29–0.45 ms |
| Review projection | one event incl. package/decisions | ~1.3–2.0 ms |
| Continuation preparation | review + refused begin_approval (safety omissions) | ~1.0–1.9 ms |
| Context package / prompt | 200 waits, 12 exclusions, safety omissions | package 3,887 B; prompt 1,631 B; ~408 tokens |
| Wait tool schema overhead | 9 tools, descriptions + JSON schemas | 4,828 B ≈ 1,207 tokens; ~134 tokens/tool |
| Storage after fixture | 40 tasks / 200 waits / 40 events | DB ~766 KB; evidence file 1 MiB |
| Evidence preview | 1 MiB log, default 2 KiB window | ~4 ms; returned 2,048 B; `not_verified_large`; further content available |
| Unchanged inference count | unchanged waiting ticks | **0** |

GUI polling during slow observation is covered by the worker test (poll returns immediately and
no second tick queues). Measurements vary with machine load; the bounds asserted in tests are
generous regression ceilings.

## 6. Privacy and security boundaries

- No secret material is stored in continuation decisions, events, evidence previews, audit
  details or CLI output; decision text fields reject credential-like assignments and control
  characters. Provider credential values are never read by the flow; the gate only receives
  availability codes (`configured`, `not_required`, `missing`, `locked`, `unavailable`).
- Remote continuation requires `allow_remote_models` and a ready credential; the review shows
  explicit remote disclosure consequences; refusal never substitutes a local model or provider.
- Evidence previews respect the evidence root, refuse path traversal, bound bytes and never load
  large files wholly; excerpts are labelled untrusted data and never rendered as instructions.
- CLI mutating commands require explicit `--confirm`; read-only inspection is marked `passive:
  true`; profile isolation is explicit via `RCOMMANDER_CONFIG_DIR`; the CLI does not run startup
  reconciliation or open the GUI.
- Ordinary file management remains independent of AI, providers, waiting services and the task
  database (existing `no_ai_file_manager` acceptance test unchanged and green).

## 7. Acceptance-test mapping

| ID | Scenario | Deterministic coverage |
| --- | --- | --- |
| A | Large waiting populations preserve GUI responsiveness | `task_wait_worker.rs::background_worker_keeps_the_gui_poll_non_blocking_during_slow_observations`, `continuation_measurements.rs` (200 waits/unchanged ticks) |
| B | Actual inference-resource release through application integration | `crates/rcommander/tests/inference_release.rs` (2 tests) |
| C | Accurate evidence counts and partial-result disclosure | `task_continuation.rs` tests + `task_continuation_flow::tests::resumed_context_fits_small_budgets_or_refuses_and_shows_omission_refs`, `continuation_measurements.rs` |
| D | Permission-gated agent tool discovery | `continuation_workflow.rs::permission_gated_wait_tool_discovery_registration_and_revocation_through_the_model`, `task_wait_tools.rs::unauthorized_calls_return_no_data_and_audit_their_refusal`, `capabilities.rs` catalogue test |
| E | Authorized wait registration through real tool dispatch | `permission_gated_wait_tool_discovery...` (Model tool dispatch), `task_wait_tools.rs::authorized_registration_reports_honest_observation_and_never_claims_model_resume` |
| F | Cross-agent and cross-profile access refusal | `task_wait_tools.rs::cross_agent_access_is_refused_and_explicit_sharing_allows_inspection_only`, `continuation_workflow.rs` cross-task denial, `continuation_cli.rs::cli_mutations_require_confirmation_and_profile_isolation_holds` |
| G | Immediate revocation during pending operation | `task_wait_tools.rs::revocation_before_mutation_leaves_no_wait_and_pending_reads_publish_no_data`, `continuation_workflow.rs` revoke_all |
| H | CLI and native tool contract consistency | `crates/rcommander/tests/continuation_cli.rs` (2 tests, JSON envelopes, same IDs/states) |
| I | Accepted waits require zero model polling | `task_wait_tools.rs::authorized_registration...`, `continuation_measurements.rs` unchanged tick `inference_calls=0` |
| J | Independent agent obtains released capacity | `inference_release.rs`, `continuation_workflow.rs::two_agent_wait_review_continuation_demonstration_and_failures` |
| K | Result acknowledgement remains independent of execution approval | `continuation_workflow.rs::owner_review_acknowledge...`, `task_wait_tools.rs::acknowledgement_is_independent_of_execution_approval_and_stop_observation_is_separate` |
| L | Notification dismissal preserves evidence | `continuation_workflow.rs::dismissal_preserves_evidence_and_stop_observation_never_terminates_external_work` |
| M | Stopping observation does not terminate external work | same test + `task_wait_tools.rs` stop-observation test |
| N | Bounded authorized evidence preview | `evidence_preview.rs` (4 tests), `continuation_workflow.rs::owner_review_acknowledge...`, `continuation_measurements.rs` |
| O | Explicit owner-approved continuation | `continuation_workflow.rs::owner_review...`, `continuation_dispatch::tests::approved_continuation_reconstructs_context_and_dispatches_through_existing_services` |
| P | Changed task revision blocks obsolete continuation | `continuation_workflow.rs::negative_owner_continuation_scenarios_are_explicit_and_dispatch_nothing`, `task_continuation_flow::tests::changed_revision_and_safety_critical_omissions_block_approval` |
| Q | Changed provider, credentials or permissions block dispatch | `continuation_workflow.rs` wrong binding/model/locality, `continuation_dispatch::tests::changed_binding_gate_refusal_and_cost_ceiling_block_without_calling_the_provider`, `gate_revocation_immediately_before_dispatch_abandons_reservations` |
| R | Resource or cost admission failure | `continuation_dispatch::tests::resource_admission_failure_blocks_without_attempt_left_running`, `continuation_workflow.rs` cost ceiling |
| S | Duplicate approval and concurrent application instances | `task_continuation_flow::tests::concurrent_approval_from_two_store_handles_creates_one_decision`, `duplicate`, `continuation_dispatch::tests::crash_boundaries...` |
| T | Small-context reconstruction and progressive retrieval | `task_continuation_flow::tests::resumed_context_fits_small_budgets_or_refuses_and_shows_omission_refs` |
| U | Safety-critical omissions prevent unsafe continuation | `changed_revision_and_safety_critical_omissions_block_approval`, `continuation_measurements.rs` safety review flag |
| V | Crash immediately before and after dispatch | `continuation_dispatch::tests::crash_boundaries_never_create_duplicate_attempts_or_replay_uncertain_effects` |
| W | Uncertain effects never replay automatically | same test (uncertain response, explicit retry refused) |
| X | Workplace owner controls and stable selection | `continuation_workflow.rs::owner_review...` (selection/lifecycle/actions), `ui_smoke.rs` Workplace narrow/RTL/rendering tests |
| Y | Privacy, localization, RTL and existing UI regression coverage | `i18n_keys.rs` (5 tests incl. EN/CS/AR parity), `ui_smoke.rs` (143 passed, 1 ignored, incl. Arabic RTL + narrow Workplace), `no_ai_file_manager.rs` |
| Z | Complete two-agent wait, review and continuation demonstration | `continuation_workflow.rs::two_agent_wait_review_continuation_demonstration_and_failures` |

## 8. Known limitations / scope exclusions

- Autonomous model wake-ups, unattended task replay, agent-to-agent delegation, reassignment,
  autonomous external network/CI polling, arbitrary process termination, full Workplace messaging,
  Personal Chronicle, knowledge catalogue, metadata generator, MCP/ACP interoperability, external
  database drivers, media generation and executable plugins were **not** started.
- Approval is exposed through the owner Workplace and `Model` service; the headless CLI exposes
  inspection, acknowledgement, cancellation and wait registration, not owner continuation approval
  (owner approval is intentionally an explicit interactive/owner action in this milestone).
- Remote provider continuation is gated by `allow_remote_models` + credential availability and was
  verified with deterministic fixture gates/backends; no live paid or remote provider was called
  (scope prohibition).
- `build_provider_plan` estimates local resources with the current machine snapshot; estimates are
  informational and re-admission uses the authoritative `ResourceCoordinator` at dispatch time.
- The context estimator uses `chars/4`; progressive trimming/refusal is conservative, not a
  tokenizer-exact count, and very small budgets produce an explicit blocked state.
- Waiting conditions remain the 2E.3 supported set; GitHub CI/network readiness/engine VRAM release
  remain explicit manual/non-automatic waits.
- CLI `waits register` has no live observer after process exit by design (documented in output and
  this file); a running host (GUI) is required to tick observation.
- A decision interrupted after durable `dispatched` is never replayed and requires owner
  reconciliation; there is no automatic reconciliation UI beyond existing recovery states.
- Measurements are from the local deterministic fixture and debug test profile; they are not
  release-hardware benchmarks.

## 9. Verification summary (this working copy)

- `cargo fmt --all --check`: clean.
- `cargo clippy --locked --workspace --all-targets -- -D warnings`: exit 0.
- Full workspace: `cargo test --locked --workspace --no-fail-fast` exit 0 (**4,765 passed, 0
  failed, 45 ignored**); `--all-targets` exit 0 (**4,743 passed, 0 failed, 45 ignored**).
- Focused tests: `rc-runtime` 754 lib tests passed; `rcommander --test continuation_workflow` 5
  passed; `continuation_cli` 2 passed; `continuation_measurements` 1 passed; `durable_waiting` 7
  passed; `durable_workplace` 15 passed; `i18n_keys` 5 passed; `ui_smoke` 143 passed/1 ignored.
- Full workspace: 4,765 passed/0 failed/45 ignored (92 targets incl. doctests); all-targets:
  4,743 passed/0 failed/45 ignored (78 targets); `cargo build --locked --workspace --release`
  exit 0; WSL Debian fmt clean and `task_continuation_flow::` 8 passed. Release/hosted CI
  details recorded in `ImplementationStatus.md` / `DevelopmentHandoff.md`.
