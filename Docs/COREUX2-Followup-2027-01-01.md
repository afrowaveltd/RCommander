# CORE.UX.2 follow-up — protect the last good copy (2027-01-01)

## Basis and scope

Owner follow-up order after [CORE.UX.2](COREUX2-2027-01-01.md) (PR #111, squash `880d249d`).
Work started from `main` at `f203663d` on the short-lived branch
`feat/core-ux-2-followup`. The preserved untracked files `hermes-backup-2026-12-26-012521-ad77c0a0.zip`
and `package-lock.json` were left untouched.

Scope is recovery and concurrency hardening of the shared copy/move path. File operations remain
independent of AI, inference providers and Orders. No release, paid inference, model download,
external publication or unrelated CI was performed. CORE.UX is not declared complete.

## 1. Recover the previous destination before cleaning temporary files

**Reproduced.** `publish_staged` moved an existing destination to a temporary backup and then
renamed the staged replacement. A crash/failure between those renames left only the backup and the
stage; `reconcile_startup` and `clean_owned_temps` could delete the stage without first restoring
the previous destination. The same-volume rename path created an unpersisted backup name, so a
restart could not find it. The opposite window (after publication, before the success record) could
surface as a collision or replay an append.

**Changed.**

- Schema v21 adds `recovery_phase`, `stage_identity` and `published_snapshot` to
  `file_transfer_items` (additive; old rows read with defaults). Publication phases are persisted
  as intent (`staging`, `publishing`, `published`), not inferred from filenames.
- `publish_staged` and the durable queue accept a caller-owned, persisted backup path
  (`keep_backup_until_cleanup`). The durable queue persists that path before touching the
  destination.
- Stage ownership is recorded by exclusive creation (`create_new`) plus the created file's
  filesystem identity before bytes are written. Cleanup removes a stage only when its recorded
  identity still matches; a pre-existing unrelated file at that path is preserved and reported
  (`temp_path_conflict`).
- Backups are verified against the approved original destination snapshot (kind, length,
  identity and modification time), not by filename. The snapshot is rechecked immediately before
  the backup move and the moved backup is checked again. Same-volume moves use
  `same_volume_move_managed` with the same persisted backup path and checks.
- `reconcile_startup` (and resume validation) reconciles persisted intent with actual filesystem
  state **before** deleting anything. A proven backup is restored when the destination is absent.
  If the destination is occupied or the backup cannot be proven, both are preserved and the item
  becomes `recovery_conflict`/`recovery_uncertain` with paths in the message. Rollback failures are
  reported as `publication_rollback_failed` with the preserved backup path.
- The opposite publication boundary is handled without duplicating work: a confirmed append is
  verified as `original backup + source` and marked done without replay; a confirmed copy replace
  is verified against source snapshot/content and the confirmed destination snapshot; a completed
  same-volume rename is proven by source file identity. A move source is never deleted solely
  because bytes at the destination happen to match.
- Legacy v20 rows (phase `none`): a `Published` state with an existing source is not treated as
  proof of rename and is never allowed to delete the source. Unpersisted v20 same-volume backup
  candidates are listed for the user without guessing ownership.

**Tests proving it** (`crates/rc-runtime/src/file_transfers/tests.rs`, 34 total incl. 1 ignored
benchmark):
`interrupt_after_backup_restores_original_before_resume_and_resume_twice_is_idempotent`,
`failed_publication_followed_by_failed_rollback_preserves_backup_and_reports_it`,
`new_destination_created_during_recovery_is_preserved_with_original_backup`,
`pre_existing_unrelated_files_at_temporary_paths_are_preserved`,
`same_volume_move_backup_boundary_and_competing_destination_are_recoverable`,
`opposite_publication_boundary_does_not_replay_append_or_replace_for_v21_or_v20`,
`legacy_v20_pre_rename_publication_intent_never_deletes_equal_destination_source`,
`legacy_v20_same_volume_backup_candidates_are_reported_not_deleted_or_guessed`.

## 2. Bound source cleanup to verified work

**Reproduced.** The old directory-cleanup path trusted a root fingerprint/equality check and then
used recursive deletion. A child added after verification, or changed during cleanup, could be
deleted even though it was never copied; an unreadable directory could be mistaken for an empty
one.

**Changed.**

- Both the durable runtime walker (`cleanup_verified_runtime_dir`) and the shared operation-layer
  walker (`remove_verified_move_source`) remove only entries planned as successful with unchanged
  source snapshot, a still-valid destination identity/volume, and a `verify_tree_equal` match
  against their published counterpart.
- Unknown/new children, changed entries, unreadable directories, failed removals and directories
  that are not empty are retained and named. Directories are removed only when empty.
- A missing source is reconciled against the destination manifest (and published snapshot) rather
  than assumed success; absence is distinct from access/I/O errors and destination identity loss.
- Partial cleanup reports actual removed file/dir counts, retained entries and errors. Stop during
  cleanup leaves remaining source entries for explicit resume; restart resumes cleanup without
  re-copying.
- The old directory move root records partial cleanup failure and leaves both copies or remaining
  entries in place.

**Tests proving it:**
`new_child_after_verification_and_during_nested_cleanup_survives`,
`partial_cleanup_error_is_retained_and_reported_with_actual_counts`,
`stop_during_cleanup_and_restart_resume_completes_without_loss`,
`cleanup_distinguishes_missing_source_from_unreadable_source`.

## 3. Make the collision decision hold at publication

**Reproduced.** A destination created or changed after the initial collision check could be
overwritten at publication, and the hard-link publication fallback did not enforce no-clobber for
competing writers.

**Changed.**

- `TransferOptions.expected_target` carries the approved destination `FileState`; publication
  checks it before moving the original aside and again before the staged rename. Any mismatch is
  `target_changed` and the competing destination plus any proven backup are preserved.
- Create/rename publication keeps atomic no-clobber via hard link. A conservative fallback uses
  exclusive create (`create_new`) and refuses an existing/competing target; the fallback can be
  forced with `TransferFault::DisableHardLink` and is tested directly.
- Same-volume moves use the same expectation, backup-existence refusal, destination-occupancy
  check before rename, and rollback reporting.
- Publication observation hooks (`StagingComplete`, `BeforeBackupMove`, `BackupMoved`,
  `BeforeStageRename`, `StageRenamed`) are test-only deterministic barriers; no production hook
  is installed.

**Tests proving it:**
`destination_changed_while_staging_or_before_publication_preserves_competitor` (replace and
append, before backup and after backup), `rename_collision_after_planning_does_not_overwrite_new_target`,
`hard_link_unavailable_fallback_publishes_create_and_preserves_unrelated_target`,
`competing_workers_to_same_new_destination_preserve_winner` (shared-name race; distinct-name
copies complete independently).

## 4. Check what the user actually gets

**Reproduced.** The F5/F6 dialog path called `create_job` (planning plus SQLite persistence) on
the GUI thread. A deliberately delayed directory enumeration therefore blocked the dialog/model
frame. `priority_order()` showed list ordering, but the service has no capacity-constrained
dispatcher: each started job runs in its own worker. There is no standalone CLI copy command;
the MCP `copy`/`move` tools call `HostBridge::copy`, which previously ignored the transfer outcome
and reported source counts and zero bytes.

**Changed.**

- F5/F6 dialogs now call `Model::start_transfer_async`, which spawns a planning/persistence thread
  and returns immediately; `Model::poll_transfers` collects the created job on a later frame.
  `is_busy` includes pending plans so the window keeps repainting. Existing independent work,
  focus/selection and manager visibility are preserved. Closing the dialog does not cancel work.
- A test-only planning delay seam proved responsiveness; direct GUI/model work and an independent
  job complete while delayed planning is still in flight.
- **Priority is honestly display-only in this slice**: values are persisted, displayed and
  returned by `priority_order`, but there is no capacity limit or priority dispatcher, so priority
  does not preempt or reorder running workers. The docstring and help now say so; a focused test
  records concurrent service under no capacity gate. No second scheduler was introduced; a real
  dispatcher is a recorded follow-up.
- **MCP**: `HostBridge::copy` now uses `Model::run_transfer` (the same durable queue), returns an
  error on failure/collision instead of success, and reports actual succeeded file/dir/byte/skip
  counts. MCP exposes only source paths, destination, move and overwrite; verify, priority, rate
  limit, stop-on-error, pause/resume, grouped bulk actions, rename/append modes are unsupported
  and recorded as gaps.
- **Standalone CLI**: `rcommander` has no file copy/move command; only unrelated CLI surfaces
  exist. This remains a recorded parity gap (not newly added).
- Direct API (`Model::run_transfer` / `run_transfer_durable`), native GUI dialog/manager and MCP
  host copy are tested separately; none claims full parity.

**Tests proving it:**
`model::tests::f5_f6_dialog_planning_runs_off_gui_thread_and_independent_work_finishes`,
`agent_host::tests::mcp_copy_host_reports_real_counts_and_collision_errors`,
`priority_is_persisted_ordering_only_without_a_capacity_dispatcher`.

## 5. Localization

No new GUI controls were added. Six new durable failure codes shown by the existing grouped
exception panel were localized in EN/CS/AR in both locale trees (byte-identical):
`temp_path_conflict`, `publication_rollback_failed`, `recovery_conflict`, `cleanup_incomplete`,
`source_unavailable`, `source_changed_after_publish`. Existing RTL layout direction and
`i18n_keys` parity tests still govern the manager; no manual RTL screenshot pass was performed.

## Verification (final code)

Environment: Windows 11, stable Rust 1.99, isolated temporary profiles, `VCPKG_ROOT`/static
OpenSSL, `--offline --locked`.

- `cargo fmt --all --check` — exit 0.
- `cargo clippy --offline --locked --workspace --all-targets -- -D warnings` — exit 0.
- `cargo test --offline --locked --workspace` — exit 0: 101 suites, 5 034 passed, 0 failed,
  46 ignored.
- `cargo test --offline --locked --workspace --all-targets` — exit 0: 87 suites, 5 011 passed,
  0 failed, 46 ignored.
- `cargo check --offline --locked --workspace --target x86_64-pc-windows-gnu` — exit 0 (final
  incremental 14.5s; first run 1m51s).
- `cargo build --offline --locked --workspace --release` — exit 0 (final 6m36s; first run 7m16s).
- Focused `cargo test --offline --locked -p rc-runtime --lib file_transfers::tests::` — 33 passed,
  0 failed, 1 ignored (the existing benchmark; not rerun for this follow-up).
- Focused rcommander: `core_ux_acceptance` 2/2, `native_workflow` 4/4, `no_ai_file_manager` 9/9,
  `durable_waiting` 7/7, `i18n_keys` 7/7, `agent_host::tests` 8/8, `model::tests` 133/133.
- Locale parity: both locale trees byte-identical (`diff -rq locales crates/rc-i18n/locales` empty);
  six new failure-code keys added in EN/CS/AR in both trees.

One intermediate full workspace run hit the pre-existing transient
`orders::docs::tests::concurrent_initialization_and_concurrent_document_writes_do_not_corrupt_or_lose_changes`
failure; it passed immediately alone and the final full workspace run was green.

Hosted delivery: branch `feat/core-ux-2-followup` commits `578d750b` (implementation), `6d9d4895`
(docs), `5fc6d6aa` (partial-cleanup restart fix) and `3e8e2a85` (Unix test clippy literal);
PR #112; GitHub Actions "Quality gates" run `53204053845` on head `3e8e2a85` — **success**
(Linux workspace incl. fmt/tests/clippy/release and Windows authentication guard green; optional
jobs skipped); squash-merged into `main` as `ed453486`; main tree verified identical to the
tested PR head. References are also in [ImplementationStatus.md](../ImplementationStatus.md).

## Limits and remaining uncertainty

- Crashes in this follow-up are deterministic fault injection at publication/cleanup boundaries
  and simulated worker interruption; no real OS process kill/power-loss or new hardware
  disconnect test was performed. Hardware USB/network/HDD behavior remains as recorded for
  CORE.UX.2.
- Legacy v20 same-volume backups used an unpersisted name; after restart they are reported as
  preserved candidates, not automatically restored. v20 stages without a recorded identity are
  preserved, which can block retry with `temp_path_conflict` until reviewed.
- On a filesystem without working hard links, the fallback reserves the destination exclusively
  and streams staged bytes; a crash in the middle of that stream can leave a partial reserved
  destination. Recovery reports a conflict and preserves the stage/source; it never deletes the
  source or overwrites a competitor.
- Priority is display-only (no capacity dispatcher); MCP supports only copy/move subset controls;
  standalone CLI copy/move is unsupported.
- Accepted F5/F6 planning runs off-thread, but cancellation during an already-running directory
  enumeration is not instantaneous: once planning finishes the job is created and can be stopped
  through the manager. There is no second scheduler.
- Real manual GUI/RTL click-through was not performed in this headless verification session.
