# Deterministic waiting service, durable continuation events and zero-inference observation (Milestone 2E.3)

Date: 2026-12-28. Status: implemented and fixture-verified in isolated profiles; hosted CI
verification recorded in ImplementationStatus.md.

## 1. Purpose and boundary

RCommander can wait for a real external condition without spending model inference. The waiting
mechanism performs **zero inference requests** while a condition is unchanged: no model decides
whether to keep waiting, no provider request is sent, and no inference slot, generation timeout,
context allocation or quota lock is held by the waiter.

The service is local and headless (`rc_runtime::task_wait_service::TaskWaitService`). It reuses the
existing durable task store (`SqliteTaskStore` in `<profile>/session.sqlite3`), the existing
`WaitingConditionRecord` table and the existing continuation-event table introduced for 2E.3.
There is no second wait registry, scheduler, journal or inbox.

**Boundary while RCommander is closed:** nothing observes external conditions when the
application is not running. On the next start `SqliteTaskStore::reconcile_startup` marks transient
observations as `ObservationUnavailable`, marks the associated waiting tasks `Interrupted` with
`ReconcileRequired`, and publishes durable reconciliation events. The waiting service then
reconsiders each unavailable wait when trustworthy evidence is available: matching process
identity still running, re-authorized file root, existing dependency task, or elapsed scheduled
time. It never resumes model inference, repeats an interrupted command, or replays an uncertain
operation. No system daemon is installed.

## 2. State ownership

| Data | Authoritative owner | Notes |
| --- | --- | --- |
| Task, revision, attempt, checkpoint, result, evidence | `SqliteTaskStore` (`durable_tasks.rs`) | unchanged 2E.2 contracts, schema v5 |
| Waiting condition | `durable_waiting_conditions` row + sealed `WaitingConditionRecord` JSON | explicit `task_revision` binding, optional `attempt_id`, scheduler `due_at` column |
| Wait outcomes/results | `durable_task_results` + `durable_wait_notifications` | idempotent per `(waiting_id, notification_key)` |
| Continuation event | `task_continuation_events` + sealed `ContinuationEventRecord` JSON (`task_events.rs`) | pending → delivered → acknowledged, or cancelled |
| Operational fallback schedule | `due_at` column in `durable_waiting_conditions` | updated alone without rewriting unchanged sealed wait records or activity |
| Shared activity | `durable_task_activity` | meaningful transitions only; unchanged observations write nothing |
| File authorization | `PathRootAuthorizer` or `PolicyFileWaitAuthorizer` over `rc_core::policy::Policy` | re-checked on every observation |
| Process identity | `rc_core::process_identity` or `OwnedProcessProbe` | exit code preserved for RC-owned children |
| Owner questions | existing `rc_runtime::agent_inbox` | **unchanged**; continuation events are typed task events, not the owner-question inbox |

The GUI and any future CLI/agent surface are consumers of the same service/store. Opening
Workplace is read-only and never initiates inference or executes pending commands.

## 3. Supported waiting conditions

| Kind | Event source | Automatic observation | Notes |
| --- | --- | --- | --- |
| Compilation / Tests / ExternalProcess | `WaitEventSource::Process` | yes (fallback probe) | `ProcessIdentity::capture` records PID start token; PID reuse returns `Replaced` |
| FileAvailability | `WaitEventSource::FilePath` | yes (fallback probe) | explicit absolute path, no `..`, canonicalized ancestor, root/policy re-checked each tick |
| ScheduledTime | `WaitEventSource::Time` | exact due timestamp | deterministic ordering with deadline below |
| TaskCompletion | `WaitEventSource::Task` | yes (wake-up + fallback) | dependency task outcome; circular wait graph rejected |
| OwnerApproval | `WaitEventSource::OwnerDecision` | **no** | task moves to `AwaitingOwner`; only an authorized owner decision can resolve it |
| ManualIntervention | manual source | **no** | explicit manual wait |
| CiWorkflow, NetworkAvailability, ProviderAvailability, MemoryOrVram | preserved sources | **no** | representation preserved; automatic observation explicitly unsupported until a future authorized milestone |

Process observation categories (`evaluate_process_observation`): `process_running` (confirmed
running), `*_process_exited_zero` (confirmed success), `process_exited_code_N` (confirmed
non-zero), `process_exited_without_exit_code` (unknown exit code — **ObservationUnavailable, never
success**), `process_identity_replaced` (PID reuse), `process_observation_access_denied`,
`process_observation_unknown`.

File observation proves **existence of an authorized regular file** (`file_present`). It is not
artifact verification: when an operation requires a verified completed artifact, the task must
use the existing verified-result/evidence mechanisms. Atomic publication (temporary file +
rename) is observed as present once the target path exists. Missing parent directory or root is
`ObservationUnavailable` with explicit detail; revoked authorization stops observation
(`automatic_observation=false`) and publishes a reconciliation event.

### Deterministic time/deadline ordering (investigation 1.3)

`evaluate_time_observation(now, deadline_at, scheduled_at)` rules:

* scheduled time **before** deadline (`scheduled_at < deadline_at`): `now >= scheduled_at` →
  `Satisfied("scheduled_time_reached")`, even for a delayed observation/suspension after both
  timestamps (the event occurred before the waiting limit expired);
* scheduled time **after** deadline (`scheduled_at > deadline_at`): at `now >= deadline_at` →
  `TimedOut` (deadline wins even if `now` is also past the scheduled time);
* identical timestamps: at the exact boundary `now >= scheduled_at` → `Satisfied` (scheduled event
  wins the tie), before it pending;
* no scheduled time: `now >= deadline_at` → `TimedOut`;
* clock moving backwards on an active wait yields pending again; terminal outcomes already
  recorded are never rewritten;
* `TimedOut` is never completion evidence and creates no result reference.

## 4. Efficient observation strategy

* **Event-first where trustworthy:** scheduled waits are due at exactly `min(scheduled, deadline)`;
  TaskCompletion waits are woken immediately when the dependency task reaches a terminal state
  (`wake_dependent_task_waits_tx` bumps their `due_at` to `now`), with a calm fallback otherwise.
  Process and file conditions use bounded deterministic fallback probes because no portable native
  event source is integrated in this milestone.
* **No thread per wait:** one service instance ticks from the GUI loop (or any host); each tick
  holds one short write transaction per affected wait and no transaction between ticks.
* **Indexed due query:** `list_due_waits` uses `idx_durable_waiting_conditions_sched(state,
  automatic_observation, due_at, id)` (migration v5), `ORDER BY COALESCE(due_at, started_at), id`,
  bounded batch (default 32). No full table scan per cycle.
* **Fair batching:** processed waits are rescheduled into the future, so the next tick takes the
  next due records first; continuously active tasks cannot starve others. Acceptance test V
  exercises more than one page with `batch_limit=1`.
* **No repeated writes:** an unchanged pending observation (same detail) calls
  `observe_wait` → `Unchanged`: no wait record revision, no activity row, no continuation event;
  only the operational `due_at` slot advances.
* **Progressive bounded fallback:** base intervals (process 2 s, file 5 s, task 1 s) scale up to
  4 steps based on wait age (each 5 min step doubles) capped by `max_fallback_interval_secs`
  (default 60 s). Hour-long waits are not polled at high frequency.
* **Restart:** schedule slots are persisted; startup reconciliation + service reconsideration
  reconcile durable waits against current observable reality.

## 5. Continuation event schema and inbox integration

`ContinuationEventRecord` (schema version 1, sealed JSON with SHA-256 digest, bounded):
`id`, `event_key`, `waiting_id`, `task_id`, `task_revision`, `attempt_id`, `agent_id`,
`recipient`, `category`, `outcome`, `observed_at`, `evidence_refs`, `summary` (≤240 chars,
sanitized), `required_next_action`, `requires_reconciliation`, `fenced`, `delivery_state`,
`delivery_attempts`, `delivered_at`, `acknowledged_at`, `acknowledged_by`, `created_at`,
`updated_at`, `record_revision`, `record_digest`.

Categories: `wait_satisfied`, `wait_failed`, `wait_timed_out`, `wait_superseded`,
`wait_observation_unavailable`, `wait_cancelled`, `task_reconciliation_required`.

**Why a separate typed category instead of extending the owner-question inbox:** the existing
`rc_runtime::agent_inbox` owns owner questions and answers and is unchanged. Continuation events
must be published atomically with the task/wait/result transition in the same SQLite transaction,
reference task revision/attempt/evidence ids, and carry fenced/reconciliation semantics. They
share the durable task store architecture rather than creating a parallel communication system;
owner questions remain in the inbox.

### Delivery and acknowledgement semantics

* Authoritative result/event are persisted in **one transaction** (`observe_wait_tx`): the result
  reference, wait notification idempotency row, wait state, activity and continuation event commit
  together or not at all (fault injection test).
* Recording ≠ delivery ≠ acknowledgement ≠ completion of subsequent work.
* `claim_continuation_events(recipient, limit, now)` returns pending and unacknowledged delivered
  events (never fenced informational events); marks `Delivered`, increments `delivery_attempts`,
  preserves the same event id on redelivery.
* `acknowledge_continuation_event(id, by, now)` is idempotent; acknowledged events are not
  claimed again.
* `cancel_continuation_event(id, now)` hides an unacknowledged notification from claim while
  preserving the event record, result and evidence; acknowledgement cannot resurrect a cancelled
  event.
* Duplicate `observe_wait` with the same `notification_key` returns `AlreadySatisfied` with the
  same result id and never creates a second event or accepted effect.
* Events are visible in Workplace (background tab result/acknowledgement state, background detail,
  activity feed entries `continuation_event_published` with summary keys for result available /
  reconciliation required).

## 6. Cancellation semantics

Five distinct decisions remain separate (`WaitCancellation`):

1. stopping model inference (not caused by wait observation);
2. stopping observation (`stop_wait_observation` / `stop_unavailable_wait_observation`): clears
   `automatic_observation`, keeps task, wait record and external operation untouched;
3. cancelling the waiting task (`cancel_task`): task `Cancelled`, active waits `Cancelled`, no
   external termination;
4. cancelling a continuation notification (`cancel_continuation_event`): blocks delivery, keeps
   evidence/result;
5. terminating an external operation: **not provided** in this milestone
   (`can_terminate_external_operation=false`).

A late observation after cancellation returns `AlreadyClosed` and never reactivates a cancelled
task. A pending observation arriving after satisfaction/failure/timeout/cancellation returns
`AlreadyClosed` and cannot modify timestamps, diagnostics, revision or state (investigation 1.2).

## 7. Restart recovery and reconciliation

* `reconcile_startup` (2E.2, extended in 2E.3) marks transient auto waits
  `ObservationUnavailable`, marks their waiting tasks `Interrupted` / `ReconcileRequired`, and
  publishes `WaitObservationUnavailable` + `TaskReconciliationRequired` events exactly once.
  It never resumes inference or replays work.
* `TaskWaitService::tick` reconsidering an unavailable wait:
  * trustworthy pending evidence (running process with matching identity token, authorized
    missing file, existing non-terminal dependency, future/elapsed time handled by rules) →
    `reactivate_wait_observation` back to `Active`, activity `wait_observation_reactivated`;
  * confirmed terminal evidence (exit code, dependency terminal state, scheduled time) →
    reactivate then `observe_wait` terminal transition + result + event; if the task was marked
    `Interrupted`, the event has `requires_reconciliation=true` and
    `required_next_action="reconcile_before_continuing"`, and the task is **not** auto-resumed;
  * permanently untrustworthy evidence (identity replaced, exit without exit code, revoked file
    permission) → stays `ObservationUnavailable`, `automatic_observation=false`, explanatory
    detail, owner review event; no success is fabricated.
* An `ObservationUnavailable` wait whose parent task changed revision/attempt is fenced to
  `Superseded` with a fenced informational event.

### Investigation 1.1 — task revision binding of wait results

Confirmed: `observe_wait` previously constructed `ResultReference { task_revision: 0 }` and did
not fence obsolete waits. Corrections:

* `WaitingConditionRecord.task_revision` is explicit; `register_task_wait` requires it to match
  the task's current revision and validates an optional `attempt_id` is the current attempt of
  that task/revision.
* Satisfied results bind `task_revision` to the wait's bound revision (legacy 0 binds to current
  revision on first observation and seals the update).
* `revise_task` fences all active waits (`Superseded`) immediately with a fenced event, creates
  no result, and leaves the new revision untouched.
* `start_attempt` fences waits bound to the superseded previous attempt
  (`attempt_superseded`); `finish_attempt` fences waits bound to that attempt.
* Late notifications for superseded/cancelled/closed waits get `AlreadyClosed` or
  `AlreadySatisfied` (same key only) and cannot influence current execution.
* Task-level waits without an execution attempt are allowed; result `attempt_id` is empty and
  still revision-bound.
* Wait results belong to the attempt/revision; `maybe_release_waiting_task` ends the waiting
  attempt as `Completed` with termination reason `wait_satisfied` and clears
  `current_attempt_id` when the last active wait closes, so the next attempt has a new immutable
  identity.

### Investigation 1.2 — late pending observations

Confirmed: pending transitions could modify closed waits. `observe_wait_tx` now returns
`AlreadyClosed` for any non-Active wait before touching fields. Deterministic barrier tests race
Pending and Satisfied observations on independent waits and assert one closed satisfaction and
one event.

### Investigation 1.4 — continuation-package omissions

Confirmed: list limits silently dropped items. `ContinuationPackage` schema v2 adds
`omissions: Vec<ContinuationOmission { category, omitted, retrieval_ref, safety_critical }>` and
`requires_review_before_continue: bool`. Tracked categories: `waiting_conditions`,
`pending_owner_decisions`, `blockers`, `exclusions`, `required_permissions`, `remaining_work`,
`evidence`, `artifacts`, and hard-limit `objective` clipping. Safety-critical omissions (waits,
owner decisions, blockers, exclusions, required permissions, clipped objective) set
`requires_review_before_continue=true`; list limits keep the first bounded items and report exact
omitted counts where known (evidence count is exact up to the 64-item fetch bound). Hard-limit
trimming drops optional descriptive lists first and records each removal. Retrieval via
`SqliteTaskStore::continuation_section(task_id, section, offset, limit)` for `waits`, `evidence`
(newest-first metadata references) and `revisions` with bounded pages (`MAX_SECTION_PAGE=50`) and
stable `retrieval_ref` like `<task_id>#waits`; unknown sections and out-of-range offsets are
rejected. Packages without omissions keep an empty omissions list and the review flag false.

## 8. Database migration

`SESSION_SCHEMA_VERSION = 5` (2E.2 was v3, 2E.3 interim v4/v5, all additive):

* v4 (from v3): adds `task_revision`, `due_at`, `automatic_observation`, `deadline_at`,
  `resumption_requires_owner` columns to `durable_waiting_conditions` with defaults; creates
  `task_continuation_events` and indexes; preserves existing waits/records.
* v5: scheduler index `idx_durable_waiting_conditions_sched(state, automatic_observation,
  due_at, id)` and pending-event claim index
  `idx_task_continuation_events_pending(delivery_state, created_at, id) WHERE fenced = 0`.
* `test_only_strip_version_four` fixture downgrade proves v3 → v5 preserves tasks and waits; a
  legacy v3 wait has `task_revision=0` and binds on first observation.

No existing database is deleted, truncated or auto-recreated; unsupported future schemas remain
refused fail-closed.

## 9. Resource-release and zero-inference guarantees

* A waiting task holds no inference slot, model-generation timeout, provider request, context
  allocation, memory reservation, DB transaction, execution lock or quota-ledger lock between
  ticks. Only the external operation retains its own legitimate resources.
* The service never unloads external models or terminates engines.
* Acceptance fixture (`InferenceCapacity` one-slot fixture): Agent A acquires and releases the
  single slot on entering the wait; Agent B acquires it while A waits; the waiter makes zero
  inference requests; runtime observes the real child exit, records the result, emits one event.
* GUI scheduling: `Model::poll_task_waits` runs independently of Workplace visibility, at most
  once per second, and requests the next wake-up at the persisted `next_due_at` slot; no
  spin-loop or per-wait thread.

## 10. Performance and resource measurements

Environment: Windows 11, workspace `E:\Programming\RCommander`, debug/test profile (`cargo test`
optimized debug build as configured), SQLite WAL with `synchronous=FULL`, isolated temporary
profiles. Measurement fixture uses the real `TaskWaitService` with mock deterministic process
probe and controlled clock; timings are wall-clock from `Instant`, single run per population,
no precision beyond the reported numbers; OS idle CPU and RSS were not instrumented in this
fixture (no claim made).

| Population | Register (ms) | First pass (ms / ticks) | Unchanged pass (ms / ticks) | Events emitted (unchanged) | Workplace overview (ms / bytes) | Restart reconcile (ms) | DB bytes | Waiting inference requests |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 10 | 10.3 | 19.8 / 1 | 9.4 / 1 | 0 | 0.69 / 8,024 | 2.8 | 4,096 | 0 |
| 100 | 101.4 | 168.6 / 4 | 81.3 / 4 | 0 | 1.08 / 17,833 | 8.5 | 360,448 | 0 |
| 1000 | 914.9 | 1,922.0 / 32 | 964.0 / 32 | 0 | 1.51 / 17,912 | 96.8 | 1,671,168 | 0 |

Additional measured behaviors:
* Unchanged observation cycle rewrites zero wait records (record revisions identical) and emits
  zero continuation events; each tick handles 32 due waits (default batch).
* Duplicate event suppression: repeated `observe_wait`/claim/ack tests assert one event id and
  one result id.
* Restart reconciliation time covers marking every wait unavailable in one immediate
  transaction (2.8 ms / 8.5 ms / 96.8 ms for 10 / 100 / 1,000 waits).
* Raw measurement line from the acceptance test (Windows 11, debug test profile, single run):
  `population=10 register_ms=10.3 first_pass_ms=19.8 first_ticks=1 unchanged_pass_ms=9.4
  unchanged_ticks=1 unchanged_observations=10 events_emitted=0 overview_ms=0.69
  overview_bytes=8024 reconcile_ms=2.8 db_bytes=4096 waiting_inference_requests=0`;
  `population=100 register_ms=101.4 first_pass_ms=168.6 first_ticks=4 unchanged_pass_ms=81.3
  unchanged_ticks=4 unchanged_observations=100 events_emitted=0 overview_ms=1.08
  overview_bytes=17833 reconcile_ms=8.5 db_bytes=360448 waiting_inference_requests=0`;
  `population=1000 register_ms=914.9 first_pass_ms=1922.0 first_ticks=32 unchanged_pass_ms=964.0
  unchanged_ticks=32 unchanged_observations=1000 events_emitted=0 overview_ms=1.51
  overview_bytes=17912 reconcile_ms=96.8 db_bytes=1671168 waiting_inference_requests=0`.
* Migration v5 also backfills the scheduler columns (`automatic_observation`, `task_revision`,
  `deadline_at`, `resumption_requires_owner`) from the sealed `record_json` for waits migrated
  from schema v3, so a v3 wait with automatic observation enabled remains observable; discovered
  by the v3 migration acceptance test.
* Limitations: test build timing, mock probe (no OS probe syscall cost), single run; GUI idle CPU
  not measured with a profiler; evidence count in continuation is exact up to the 64-row fetch
  bound.

## 11. Privacy, security and localization

* All external process output, paths, filenames, diagnostics and task text remain untrusted
  presentation data; they never become instructions or implicit authorization.
* Wait text and event summary/outcome/recipient pass the established secret detector
  (`token=`, URL userinfo, credential assignments); registration and event creation refuse
  secret-bearing text. Events carry bounded sanitized summaries and **evidence references**
  (stable ids), not raw content.
* File observation requires an explicit absolute path without `..`, canonical ancestor inside an
  authorized root or an allowed `Policy` Read request; authorization is re-checked every tick and
  revocation stops observation with an explanation.
* Process identity includes platform start token; replaced PID is never observed as the original
  process.
* Profile isolation preserved: databases/events/waits live per profile; tests prove profile A
  waits are invisible in profile B.
* Localization: new UI/activity/wait labels are in EN, CS and AR in both
  `crates/rc-i18n/locales/` and `locales/`; Arabic direction remains RTL and layout uses the
  existing wrapped-label helper. Background tabs use text/symbols (`⚠`) plus localized state, not
  colour alone.

## 12. Acceptance-test mapping

| ID | Scenario | Evidence |
| --- | --- | --- |
| A | Durable registration survives complete reconstruction | `durable_waiting::two_agent_compilation_demonstration_with_restarts_zero_inference_and_workplace`; unit restart test |
| B | Event arrives before observer registration | `durable_waiting::event_before_registration_multi_instance_delivery_duplicates_and_cancellation`; unit file/time/task present-before-register |
| C | Waiting releases unnecessary inference resources | demo test `InferenceCapacity` slot release; service unit |
| D | Another agent uses released slot | demo test Agent B acquisition while A waits |
| E | Unchanged waiting produces zero inference | demo test + measurements; unchanged observation tests |
| F | Successful process exit confirmed | `task_wait_service::tests::process_wait_registration_running_unchanged_and_confirmed_exit`; owned probe test; demo |
| G | Failed process exit confirmed | `task_wait_service::tests::failed_exit_requires_owner_and_does_not_complete_task` |
| H | Process disappears without trustworthy exit evidence | `task_wait_service::tests::loss_of_process_evidence_is_unavailable_never_success`; Linux durable_tasks contract test |
| I | PID reuse / identity replacement | same unit test (`Replaced`); `owned_process_probe...` |
| J | File availability and atomic publication | `task_wait_service::tests::file_wait_authorization_presence_atomic_publication_and_revocation` |
| K | File access revocation | same; `durable_waiting::policy_file_watcher_revocation_secret_refusal_profile_isolation_and_locales` |
| L | Scheduled time, deadlines, clock changes, suspension | `task_wait_service::tests::scheduled_time_deadlines_clock_changes_and_delayed_observation`; `durable_tasks::tests::time_observation_ordering...` |
| M | Task dependency completion, failure, cancellation | `task_wait_service::tests::task_dependency_completion_failure_cancellation_and_wakeup` |
| N | Circular waiting dependencies | `task_wait_service::tests::circular_task_wait_dependencies_are_rejected_across_graph_shapes` |
| O | Old revision/superseded attempt notifications | `durable_tasks::tests::wait_results_bind_to_task_revision_and_fence_obsolete_attempts`; service demo restart |
| P | Simultaneous observers / duplicate delivery | demo duplicate notification; two-instance barrier test |
| Q | Crash between effect observation and event publication | `durable_tasks::tests::continuation_events_are_atomic_idempotent_and_deliver_until_acknowledged` fault-injection |
| R | Consumer crash before acknowledgement | demo claim/redelivery; multi-instance reopen test |
| S | Recovery of lost notifications | multi-instance reopen test; event persistence across restart |
| T | Cancellation and late-observation races | `durable_tasks::tests::late_pending...`; multi-instance cancellation test |
| U | Multiple instances observing same condition | multi-instance barrier test (two store handles/services) |
| V | Fair processing beyond a single page | `task_wait_service::tests::batched_due_query_is_fair_beyond_one_page`; measurements 1000 waits |
| W | Continuation truncation and retrieval | `durable_tasks::tests::continuation_omissions_report_categories_counts_and_retrieval_references` |
| X | Workplace state, event visibility, stable selection | demo Workplace background/detail/activity assertions; existing `ui_smoke` + `durable_workplace` |
| Y | Privacy, profile isolation, EN/CS/AR and RTL | policy/secret/profile/locale test; locale parity tests |
| Z | Complete two-agent demonstration with restart and no replay | `durable_waiting::two_agent_compilation_demonstration_with_restarts_zero_inference_and_workplace` |

## 13. Known limitations

* No event source is integrated for GitHub Actions/CI, network, provider or GPU memory; these
  kinds register as explicit non-automatic waits.
* Process/file observation uses bounded fallback polling, not an OS completion port/inotify
  integration; GUI wake timer is scheduled at persisted due slots.
* While RCommander is closed no observation occurs (documented boundary); startup reconciliation
  and reconsideration recover honestly, including unknown exit codes.
* An exit code that is unavailable (e.g. reaped Unix process not owned by RC) is reported as
  ObservationUnavailable, never success; RC-owned children use `OwnedProcessProbe`.
* No autonomous model inference, task replay, agent-to-agent delegation/reassignment, external
  operation termination, full interactive Workplace control, metadata generator, personal
  chronicle, knowledge catalogue, MCP/ACP, external DB drivers, media generation or executable
  plugins were added (scope exclusions respected).
* Workplace does not yet expose interactive controls to cancel observation/notification or
  review events beyond existing read-only details; services are ready for a future UI milestone.
* Measurement fixture does not profile OS idle CPU or RSS precisely; timings are single-run test
  environment numbers.
