# P2 Live Agent Workflow and desktop task board (2026-12-23)

## Closed communication loop

`AgentTaskRecord` carries additive owner, conversation ID, task revision, scope digest
and active assignment, scrubbed before persistence. `AgentScheduler` now owns an
`AgentInbox` over the same workload journal and supports:

* provider protocol action `ask` (kinds, prompt, description, expected answer, options,
  permission scope labels, dedupe key, optional expiry): creates a durable inbox request
  (stable ID bound to owner/agent/project/conversation/task/checkpoint/revision/scope),
  registers a WaitService event `inbox:<request_id>` and releases the inference slot;
* on a claimed wake, the exact inbox reply (`USER_REPLY[<id>]: …`) is appended once to
  that task's saved context before the next provider step; no other task's context is
  read or written; duplicate answers/wakes cannot repeat the provider call;
* withdrawn/expired/invalidated/cancelled requests pause the task instead of resuming
  it without a decision;
* durable task actions: `pause_task`, `resume_task`, `cancel_task`, `set_priority`,
  `revise_task` (increments revision, appends `TASK_REVISED[revision=N]`, cancels the old
  wait and invalidates the stale inbox request with `task_revision_changed`);
* authorization and provider binding are rechecked before every dispatch/resume;
  removed binding fails the task with `provider_binding_unavailable`, and no provider
  call happens.

`DispatchSchedulerProvider` gained `ask` JSON protocol parsing and `from_shared` to use
the application's existing shared `QuotaLedger`; catalogue resolution, admission,
receipts, backend transport and default-false remote policy are unchanged.
`AgentInbox::invalidate_request` marks an open request stale and delivers a failed wake.

## Desktop model/UI

* `Model::submit_agent_task` / `submit_agent_task_draft` create a bound durable task and
  run a scheduler round; `run_agent_tasks` resumes ready tasks; `answer_agent_inbox`
  validates against the **current durable task revision/scope**, saves the reply,
  resumes the scheduler with the reply in context, and refreshes the snapshot.
* Task board in the workload view: new-task form (project, agent, binding, conversation,
  prompt), virtualized `show_rows` task list with agent/project/task/status/waiting/
  provider/context/tokens/priority, and a detail area with checkpoint/context, result,
  error, attempts/tokens/priority, and Pause/Resume/Cancel/priority±/Answer pending/
  Update assignment actions. Unavailable metrics (speed, waiting time, runtime) show
  `—`; context occupancy is estimated tokens / catalogue capacity when known.
* Shared snapshot cache (`AgentUiState`) scans the journal only when invalidated, when
  the owner/profile source changes, or after TTL (default 1 s); normal rendering and
  repeated `agent_snapshot()` calls perform no disk work. The top-bar inbox indicator
  and inbox list/dialog use this snapshot. Actions force invalidation; external process
  changes are picked up on TTL expiry/refresh.
* EN/CS/AR keys for the task board and states in both localization trees.

## Verified (recording backend, real Model + dispatch + scheduler + inbox + wait)

`model::agentflow` **7/0**:
* A — question, natural answer reaches scheduler context, original task completes;
  duplicate answer refused with no extra provider call.
* B — A waits on user, B uses the released slot and completes, A resumes with its own
  context.
* C — restart keeps the question, answer resumes once, further restart does nothing.
* D — assignment revision invalidates stale request; stale answer cannot approve;
  provider receives only new assignment.
* E — foreign owner cannot view/answer; removed provider binding prevents provider call
  and task becomes Failed.
* F — repeated snapshot reads and 10 UI board renders with 120 tasks do not reread the
  journal; external change is picked up after TTL; profile directory change invalidates.
* F2 — cached snapshot refresh on profile source change.

Other targeted local tests: `model::agentinbox` 1/0, `agent_inbox` 6/0,
`agent_scheduler` 9/0, `agent_provider` 5/0, `agent_waits` 16/0, `rc-i18n` 68/0,
`ui::workload_view` 7/0, `ui::scrollable_menu_tests` 1/0.

## Not done / limitations (do not claim)

* Interactive GUI pass G was not performed in this environment; UI coverage is model
  rendering tests (`egui::Context::run_ui`), not a clicked desktop session.
* Scheduler execution runs synchronously in the Model action; a slow network provider
  blocks that call until it returns (no background scheduler worker yet).
* Task history shows checkpoint/attempts/result/error, not a full event log; speed,
  active runtime and waiting time are intentionally `—`.
* Open related chat/project button, OutcomeUnknown resolution UI, limited conditional
  approval, timed reminder (`WaitForUser`/delay), wait adapters (GitHub/file/provider/
  quota/resource), handover/streaming/cancellation through scheduler, multi-document and
  P4 remain open.
