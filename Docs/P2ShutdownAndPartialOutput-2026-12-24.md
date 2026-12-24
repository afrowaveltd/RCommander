# P2 orderly application shutdown and live partial output (2026-12-24)

## Implemented

* `Model::shutdown_agent_worker(timeout)` sets shutdown mode (no new rounds start),
  requests safe-boundary stop, cancels the in-flight `StreamControl`, and waits
  (bounded) for the background scheduler to settle durable state. `run_agent_tasks`
  refuses new work once shutdown begins; `poll_agent_jobs` no longer auto-dispatches
  Ready tasks in shutdown mode.
* App shutdown paths call it before releasing services: the orderly quit branch in
  `RCommanderApp::ui` (2 s bound) and `eframe::App::on_exit` (1.5 s bound).
* Cancellation during generation checkpoints partial text as `PARTIAL_OUTPUT` and pauses
  the task (`error = interrupted`). On restart the interrupted task stays Paused and is
  **not** automatically re-dispatched; an explicit Resume continues it.
* Live partial output: `SchedulerProgress`/`LiveTaskTelemetry` now carry a capped
  `partial_preview` (first 400 chars); the Task Board detail shows it while the task is
  running. EN/CS/AR key `agent.board.partial_output` in both locale trees.

## Verified

`model::agentflow` **13/0**:
* `orderly_shutdown_drains_generation_and_restart_resumes_without_duplicate_work`:
  streaming provider blocks after partial text → shutdown returns within bound with
  task Paused/interrupted and partial saved; fresh Model over same profile sees Paused
  without an automatic provider call; explicit Resume completes (`AFTER-RESTART`),
  provider calls exactly 2 (no duplicate work).
* `streaming_backend_reports_live_speed_phase_and_excludes_pre_content_wait`: now also
  asserts non-empty live `partial_preview`.

## Not done

* If a non-streaming provider ignores cancellation beyond the shutdown timeout, the
  worker is left to process exit and the task remains Ready at its last durable
  checkpoint (no forced rewrite of in-flight task state).
* Lease fencing per provider step, live partial output in the chat transcript itself,
  inbox history/filters/reminders/conditional approvals, external wait adapters and
  HF.1–HF.4 remain open.
