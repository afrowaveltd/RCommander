# Hugging Face browser identity fencing and auth guard stability (2026-12-24)

## Priority 0 fixes

* `HfBrowserUi` now carries a bound owner, auth epoch and job id. Every search/detail
  reply is delivered in an identity-fenced envelope (`HfJobDone { job_id, owner,
  auth_epoch, result }`); `poll_hf_browser` discards replies whose owner, epoch or job
  id no longer matches. Logout, token rotation and owner/profile change increment the
  epoch, cancel the in-flight `StreamControl` (propagated into `BrokerHubTransport`),
  drop the receiver and clear page/detail/card/files/variants/selection/licence/target.
* Starting a new model/detail request immediately clears the previous model info,
  card, files, variants, selected variant, licence acceptance and destination, while
  preserving pager cursor history. Search start clears the old page; detail completion
  resets licence acceptance. `busy` now clears on every completion/error/disconnect
  (previously a completed job left the browser permanently busy).
* A stale/owner-switched reply shows localised `hf.error.stale_identity` and never
  publishes private metadata, model cards or file lists.

## Flaky auth guard investigation

`rc-core::auth_guard` used a fixed six-attempt (~12 ms) retry window for transient
`Busy` from a forked child holding an inherited lock descriptor. Under parallel load a
child's fork→exec window exceeded 12 ms and the attempt was falsely refused. Replaced
with a bounded 150 ms busy budget (cleanup keeps a 6 ms budget); real concurrent
authentication still holds the lock for its network round trip and is refused after the
budget. Added deterministic regression `a_slow_fork_exec_window_still_does_not_refuse_a_new_attempt`
(25 ms inherited hold); repeated parallel module runs pass.

## Tests

* `model::hf_browser` **5/0**: token wallet/logout; logout during pending private detail
  discards queued reply and clears state; token rotation/owner switch invalidate pending
  reply; stale-epoch forged reply is fenced; new model request clears revision/licence/
  selection/destination and preserves pager; busy clears after result.
* `rc-core::auth_guard` **9/0** (repeated 3× at 8 threads).

## Still open

Streaming download manager, durable download lifecycle, atomic publishing, HF.4
registration and live interactive GUI/network verification remain open.
