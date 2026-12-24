# HGF download resilience, stale locks and crash reconciliation (2026-12-24)

## Implemented (`rc-huggingface::download`)

* Lock files now store the owner's `ProcessIdentity` (pid + creation token) and a random
  token. Acquisition reclaims a lock **only** when `ProcessIdentity::status()` proves
  `Exited`/`Replaced`; a live owner, `AccessDenied`, `Unknown` or malformed lock fails
  closed. `LockGuard::drop` removes only its own token, so a slow cleanup cannot delete
  a lock taken over by a new operation.
* `ReviewReceipt::reconcile_full(root, staging)` compares receipt intent, verified
  files, staging bytes and the portable descriptor: `Complete`, `PublishPending`
  (all files verified but descriptor not updated), `Resumable` (pending receipt/partial
  work), or `NeedsUserDecision` (failed/cancelled or unverifiable remnants).
* `finalize_publish` verifies all receipt files on disk (size + authoritative sha256),
  updates only the matching model entry, preserves every other existing model and writes
  the descriptor atomically. `recover_receipt` completes a `PublishPending` recovery
  without any network transfer.
* `rollback_unpublished` moves receipt-matching renamed files into
  `.rc-rollback/<receipt_id>/` while preserving the previous descriptor; it refuses to
  move files of an already-published model and never touches foreign files.
* `DownloadFault::FailBeforeDescriptor` / `download_receipt_with_fault` gives
  deterministic fault injection between file publication and descriptor update.
* Detached target volume (`library_root` missing) waits/fails with
  `StorageUnavailable` before writing anything and never redirects to another disk;
  reattach at the same mapping resumes/completes from the receipt/staging.
* Added `DownloadState::PublishPending`.

## Tests

`rc-huggingface::download` **9/0**:
stale lock reclaimed only for confirmed-dead pid while live/malformed locks are not
stolen and token ownership is respected; fault before descriptor update keeps previous
descriptor intact and preserves an existing old model; recovery publishes without a
second network call; rollback moves unpublished files and refuses published models;
detached/reattached target volume; failed+staging unknown state requires owner decision.
Crate total **29/0**.

## Still open

* Production `EgressBroker` streaming adapter with safe CDN/Xet redirects, validator /
  reacquired URL handling and local HTTP server test is **not yet implemented**.
* Desktop background job manager/UI download controls and end-to-end desktop scenario
  remain open, as does HF.4.
