# P2 background scheduler worker, safe stop and real telemetry (2026-12-23)

## Implemented

* `AgentScheduler::run_round_with_stop` checks a stop flag before each next provider
  step; a call already in progress finishes, checkpoints and is then not followed by
  another step. `run_round` remains the no-stop wrapper.
* Desktop `Model` now holds `AgentJob` and runs scheduler rounds on a named background
  thread (`rc-agent-scheduler`). `submit_agent_task`, `submit_agent_task_draft`,
  `answer_agent_inbox`, `run_agent_tasks` and task actions return immediately; the
  desktop polls `poll_agent_jobs()` in the frame loop (requesting repaints while the
  worker runs) and never blocks on provider transport. Stopping is a safe-boundary
  request via `stop_agent_worker()`; durable tasks not started stay Ready.
* `AgentTaskRecord` stores real measured telemetry: `started_at`, `waiting_since`,
  `waiting_ms`, `active_ms`, `speed_basis_points` (hundredths tok/s). Provider steps
  measure wall-clock duration around the actual `SchedulerProvider::run` call; waiting
  time accumulates from durable `waiting_since` on resume/pause/cancel/revise/settle.
  Telemetry is persisted through the existing workload journal (serde defaults keep
  old records readable).
* Task Board shows the real Speed (measured last step), Runtime (active provider time)
  and Waiting time (settled + live current waiting), a worker-running marker and a
  localized **Stop worker** button. Unavailable values remain `—`.
* EN/CS/AR keys for worker status/error/stop in both locale trees.

## Verification

`model::agentflow` **9/0**:
* blocking recording backend (350 ms) — `submit_agent_task` returns in <200 ms,
  snapshot/render stays <100 ms, worker later records `active_ms >= 300`, speed and
  `waiting_since`, task waits on event;
* stop worker — first 180 ms step completes and checkpoints, second queued Ready task
  is not started;
* existing A–F scenarios run through the background worker helper and pass.

`agent_scheduler::tests::real_step_telemetry_records_active_speed_and_settled_waiting_time`
verifies `waiting_ms == 5000` after a 5 s wait, non-zero active time, speed and start
timestamp. `rc-i18n` 68/0.

## Not done / limitations

* Streaming token chunks and live per-token speed are not wired through the scheduler
  protocol: the provider adapter is still the existing non-streaming `Backend::chat`
  step, so Speed is the measured last-step rate, not a live streaming ticker.
* Safe stop is between provider steps; an in-flight non-streaming provider call cannot
  be interrupted mid-call and completes/checkpoints first. True cancellation during a
  provider request requires streaming/control plumbing.
* Interactive GUI click-through G was not performed.
* Priority 2 inbox list/history/filter/reminders/conditional approval/wait adapters,
  HF.1–HF.4, and earlier CHAT.3b/P2/P4 items remain open. HF docs were read; no HF code
  was started because the P2 worker gate came first.
