# P2 stabilization — shared process identity and durable wait recovery (2026-12-23)

## Cross-platform process identity

`rc_core::process_identity` is now shared by workload leases and WaitService:

* `ProcessIdentity { pid, started }` captures a creation token: Linux reads
  `/proc/<pid>/stat` starttime plus the kernel boot id and zombie exit code; Windows
  uses `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`, `GetProcessTimes` creation
  FILETIME, `WaitForSingleObject` and `GetExitCodeProcess` (access denial stays
  `AccessDenied`).
* `ProcessStatus` distinguishes `Running`, `Exited { exit_code }`, `Replaced`,
  `AccessDenied` and `Unknown`; only `Exited`/`Replaced` count as confirmed gone.
* Workload claim/renew holder strings carry `:id=<creation token>`; a live PID with a
  different token is `Replaced` and can be taken over after the lease TTL. Legacy
  claims without a token stay conservative (alive/unknown means held).
* WaitService `WaitKind::Process` stores the captured token. Process exit with code 0
  is success, non-zero is failure, and exit without an available code or a replaced
  identity yields `WaitOutcome::Unknown` — never automatic success. AccessDenied and
  Unknown remain pending.
* Existing `rc-core workload` dead-pid lease tests now use this observer; a new test
  verifies a forged creation token on the live PID is treated as replaced.

## Durable claim/resume/acknowledge lifecycle

WaitService adds `Claimed`, `Resuming` and `OutcomeUnknown` to the wait status model:

* `claim_ready(worker_id, lease_seconds)` atomically moves Ready to Claimed with a
  durable owner, lease expiry and fencing `claim_attempt` (events are not consumed).
* `mark_resuming`, `begin_external_effect(receipt)` and `record_resume_result`
  persist each recovery boundary. A reclaimed attempt whose external/charged effect
  started without a recorded result becomes `OutcomeUnknown` and is never auto-retried;
  an explicitly recorded result is reclaimed and acknowledged without repeating the
  effect.
* `acknowledge(worker, attempt)` consumes only the owning current attempt; a late
  worker whose lease was taken over gets `Conflict`.
* `resolve_outcome_unknown` records an explicit owner decision without retrying the
  operation. `cancel` only stops observation; it refuses to silently cancel a claimed
  or unknown wait.
* Composite waits `WaitAll`, `WaitAny`, `WaitQuorum`, `ContinueWith` evaluate only
  terminal/consumed child outcomes, preserve independent children, reject missing/
  duplicate dependencies and detect direct/indirect cycles. Cancellation does not
  cascade into shared children.

Verified locally: `rc-runtime agent_waits` **16/0**, `rc-core workload` **44/0**,
`rd-core process_identity` **4/0**. Crash coverage includes claim->crash, resume->
crash, external-effect->crash, result->ack crash, write failure before claim, timeout
vs success race, cancel vs completion race, duplicate event and fencing rejection.
