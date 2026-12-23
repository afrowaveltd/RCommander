# P2 — durable typed agent waits, first headless slice (2026-12-23)

## Design

* `rc_core::workload::Workload` gains additive serde-default fields: `waits`
  (`WaitRecord`), `task_outcomes` and `delivered_events`. The existing single workload
  journal remains the sole single-writer/atomic-publication/revision/crash-recovery
  owner; no second task ledger was created.
* `rc_runtime::agent_waits::WaitService` exposes:
  * `register(workload_id, task_id, agent_id, WaitKind, deadline)` — stable wait id,
    logical agent identity, idempotent duplicate registration;
  * `poll()` — deterministic evaluation against injected clock and verified local state;
  * `take_ready()` — atomically marks Ready→Consumed and returns each wake exactly once;
  * `cancel()` — stops observation only; external work and other waits stay untouched;
  * `complete_task()` — durable terminal outcome for dependent waits; same outcome is
    idempotent, incompatible outcome is a conflict;
  * `deliver_event()` — persisted delivered-event map; duplicate/late delivery cannot
    wake twice, and event-before-registration is observed deterministically.
* Typed kinds in this slice: `Delay`, `WaitUntil`, `File` presence, `Process` exit
  (Linux `/proc`; other platforms remain Unknown/Pending, never false success),
  `Agent` dependency and `Event`. Waiting performs zero model requests and blocks no
  model slot or OS thread per wait.
* Records hold identifiers, typed conditions/outcomes and short detail codes; free-form
  scrub still runs over workload records, and no credentials or prompt content are
  stored.

## Verified (7/0 in `rc_runtime::agent_waits`)

* Delay wait survives service restart, transitions once at the due controlled time,
  survives a second restart with Consumed state and no second wake.
* Event delivered before wait registration satisfies the later wait; duplicate
  delivery is `Duplicate` and does not increment wake generation.
* Pending wait times out at its deadline with `TimedOut` outcome and never becomes a
  success wake.
* File presence requires a real file; Linux child process exit is observed; unknown
  observations do not complete.
* Dependent agent task completion is durable, idempotent for the same outcome,
  conflict for a different outcome.
* Cancelling a wait leaves the external marker file and another pending wait untouched.
* Acceptance simulation: one inference slot, logical agent A/B, A waits 30 minutes
  while B uses the released slot and finishes its safe point; only A becomes ready
  after CI event; contexts stay workload-isolated; restart preserves Consumed state;
  model request counter stays 1 (no requests while waiting).

## Remaining P2 work

Full task state machine (Created/Queued/Ready/Running/WaitingFor*/Suspended/
Resuming/Cancelling/OutcomeUnknown), model/agent safe-point scheduler integration,
WaitForFileChange/WaitForProcess adapters across platforms, GitHub workflow/approval/
provider/quota/resource/user adapters with bounded backoff/rate limits, composite
WaitAll/WaitAny/WaitQuorum/ContinueWith/cycle detection/cancellation propagation,
unknown-external-result policy, task/workload board wait reason/timings UI and
generation telemetry exclusion integration.
