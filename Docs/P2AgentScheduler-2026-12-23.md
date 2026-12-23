# P2 headless asynchronous agent scheduler (2026-12-23)

## Implementation

`rc_runtime::agent_scheduler::AgentScheduler` extends the existing workload ledger
(additive `AgentTaskRecord` field) with one inference slot headless execution:

* Logical agent identity (`agent_id`), project/task identity, provider binding name and
  a per-task isolated working-context checkpoint are persisted with each task; a model
  binding is resolved only when a task runs, never stored as a credential.
* Ready tasks are selected by explicit priority then fair updated/task order. The
  scheduler runs one synchronous provider step (`SchedulerProvider`), checkpoints the
  updated context and releases the slot when the provider returns a typed wait.
* Typed provider actions: `Wait` (creates a durable WaitService wait), `Complete`,
  `Fail`, and `WaitAll` delegation over dependent tasks. Dependent results are appended
  only after every target records a terminal outcome; main agents perform no provider
  call while waiting.
* Same-model pauses keep a model logically loaded (`model_loads` stays 1); switching
  model increments the counter. Authorization and provider-binding existence are
  rechecked on every dispatch/resume; revocation fails the task without a provider call.
* Restart/recovery uses WaitService claims/acknowledgements; a crash after claim before
  resume is reclaimed after lease expiry with fencing, so the provider runs once without
  duplicating an already acknowledged effect.

## Verified scenarios (6/0 in `agent_scheduler`)

A. One agent/model/slot, two projects: A waits on CI, B runs and checkpoints, event
   wakes A with its exact context, one provider call per step, zero calls while waiting,
   duplicate CI event is refused and causes no extra run.

B. Three logical agents share one local model: independent contexts/tokens, priority
   dispatch, one model load.

C. Main agent delegates three tasks via WaitAll; two finish, third waits for user
   input; main consumes no provider call/token while waiting; after event third finishes,
   all outcomes/results reach main and it resumes to completion.

D. RC stopped while waiting; event delivered while stopped; restart claims/acks,
   restores saved context and runs provider once; second run does nothing.

E. Crash between claim and resume: expired lease reclaimed with new attempt, provider
   runs once, old worker acknowledgement is rejected.

F. Authorization revoked and provider binding removed while waiting: task fails with
   `authorization_denied` / `provider_binding_unavailable`; provider is not called.

## Remaining P2 work

Dedicated UI task-board wait/detail controls, adapters for FileChange/GitHub workflow/
provider/quota/resource/user/approval with bounded polling/backoff, real Chat provider
adapter wiring beyond the headless provider trait, richer task state machine states
(Created/Queued/Suspended/Cancelling/OutcomeUnknown board mapping), cross-platform
process observation validation on Windows VM, and full safe-point integration with
existing workload_exec/session store.
