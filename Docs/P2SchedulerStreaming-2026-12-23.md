# P2 streaming scheduler provider, live telemetry and concurrency guards (2026-12-23)

## Implemented

* `SchedulerProvider::run_controlled` (default falls back to `run`) passes an
  `rc_llm::StreamControl` and a live `SchedulerProgress` callback (phase code,
  `GenerationStats`, partial chars).
* `DispatchSchedulerProvider` now streams through the existing `Backend::chat_stream`
  inside the same admitted `Dispatcher` execute path (same catalogue/admission/quota/
  receipts). It shares `GenerationTracker` semantics with chat: `round_started`,
  `content` (visible vs reasoning), `Metrics` merge, `finish_round`, `complete`,
  `interrupt`. Partial text is accumulated; on cancellation it returns
  `ProviderAction::Interrupted { partial }` instead of a failure.
* `AgentScheduler::run_round_streaming` accepts the control and progress callback;
  provider `Interrupted` saves the partial output as `PARTIAL_OUTPUT` in the task
  context and pauses the task (`error = interrupted`) without failing or auto-retrying.
  Telemetry from streaming stats distinguishes waiting (pre-content/load/TTFT) from
  active generation; speed comes from `GenerationStats.rate` (active generation only),
  falling back to wall-clock measurement for non-streaming providers.
* Background Model worker owns an `Arc<StreamControl>` and shared live telemetry.
  `Model::interrupt_agent_generation()` cancels the in-flight provider generation
  (distinct from `stop_agent_worker()` safe-boundary stop, task Pause and Cancel);
  `agent_live_telemetry(workload, task)` feeds the Task Board detail with live phase,
  partial chars, active speed, active time and waiting time while running.
* Task Board header exposes **Stop worker** and **Interrupt generation**; detail shows
  live/measured speed, runtime, waiting time and phase. EN/CS/AR keys in both trees.
* A Ready task submitted while a worker is already running is automatically dispatched
  when the current round returns (`poll_agent_jobs` starts the next round).
* Stale-result guard: when a provider result arrives after the task revision changed or
  the task was paused/cancelled, it is not applied; only its actual token charge is
  recorded (`TaskStaleResult`), and the newer revision continues automatically.

## Verified locally

`model::agentflow` **12/0** including:
* streaming backend emits chunks after 160 ms pre-content delay: live telemetry observed
  with a real rate and generating phase; persisted task has non-zero measured speed,
  active time and waiting time >= 100 ms for pre-content wait;
* interrupt generation: partial text preserved as `PARTIAL_OUTPUT`, task Paused/
  `interrupted`, backend called exactly once (no auto retry);
* task submitted during a running worker is picked up automatically (2 calls, both
  completed);
* blocking non-streaming backend still returns submit in <200 ms with wait counted as
  waiting rather than active speed.

`agent_scheduler` **11/0** including `late_provider_result_cannot_overwrite_revised_or_cancelled_task`:
concurrent revise while provider blocked → stale result discarded, actual tokens
charged, new revision dispatched and completed. `rc-i18n` 68/0.

## Not done / limitations

* Streaming chunks are consumed internally for tracker/telemetry; partial text is not
  streamed into a chat transcript or Task Board result preview yet.
* Safe application shutdown mid-generation is not yet a coordinated drain/cancel; the
  worker thread is detached and the task stays durable Ready/Paused per last completed
  checkpoint. Lease/claim fencing on provider steps and cross-process cancellation
  races remain open.
* HF.1–HF.4, inbox list/history/filter/reminders/conditional approvals, wait adapters,
  timeline/OutcomeUnknown UI and earlier CHAT.3b/P4 items were not started in this
  slice.
