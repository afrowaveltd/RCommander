# CORE.UX.2 — Concurrent changes at the last filesystem operation (2027-01-01)

## Basis and scope

Focused follow-up order after PR #112 (squash `ed453486`; review baseline `84d50fb0`).
Work is on short-lived branch `feat/core-ux-2-concurrent-last-op` from `main` `84d50fb0`.
The preserved untracked files `hermes-backup-2026-12-26-012521-ad77c0a0.zip` and
`package-lock.json` were left untouched. All fixtures use isolated temporary profiles and files.

Scope is the three reported last-operation cases. File operations remain independent of AI,
inference providers and Orders. Scheduling, new adapters, broad parity, performance tuning,
AI diagnostics and WOPS.1–5 stay separate. CORE.UX is not declared complete.

## 1. A replacement at the same source path must survive

**Observed before the change.** `remove_source_after_publish` and
`cleanup_verified_runtime_dir` verified the source and published counterpart, called the cleanup
hook and then unlinked by pathname. The order's seed test reproduced the defect: an editor
atomic save at that boundary replaced the source with version 2, RC removed version 2 while the
destination kept version 1, and the job could finish without reporting both versions. A changed
destination at the same boundary also allowed the source to be deleted. The shared
`rc-core` walker had the same verify-then-unlink interval.

**Changed.**

- New shared primitive `ops::remove_verified_file_object` claims a file/symlink by an exclusive
  same-directory rename to a private name (`renameat2(RENAME_NOREPLACE)` on Linux,
  `MoveFileExW` without replace on Windows; hard-link-plus-unlink fallback for files and symlinks
  where the platform/filesystem reports no-replace unsupported). It then re-checks the claimed
  object's identity, kind, length and modification time against the verified snapshot and verifies
  its content against the published counterpart **before** removing the private entry. On any
  mismatch, changed/missing counterpart or cancellation the claimed object is restored to the
  original path with a no-replace rename; if that path is occupied, the claimed object is kept at
  the private path and a conflict is reported with both locations. A pre-existing unrelated file
  at the private path is never overwritten.
- Schema v22 adds additive `file_transfer_items.cleanup_claim_path`. The runtime persists the
  private path before claiming (single-file and directory child items). Startup reconciliation and
  resume validation inspect a persisted claim before deleting anything: a matching duplicate is
  removed only while the published counterpart verifies; a mismatch is restored or preserved and
  reported; a newer version at the original source path is preserved and reported.
- `remove_source_after_publish` now requires valid destination evidence (`target_verified`) even
  when the source still exists, verifies the destination again after the cleanup hook, and reports
  where both versions are. Directory cleanup removes only verified files; directories are removed
  only when empty (`remove_dir`), so a new child added at the hook fails the directory removal and
  leaves the source directory intact.
- Existing shared cleanup bounds remain: only entries in the verified snapshot with a valid
  published counterpart are candidates; uncertain/new/changed entries stay; absent is distinct
  from access/I/O errors; stop/cancel restores the claimed object and resumes safely.

**Tests proving it.**

- `crates/rc-runtime/src/file_transfers/tests.rs`:
  `editor_save_at_source_cleanup_survives` (exact order seed adapted),
  `editor_save_at_nested_child_cleanup_survives`,
  `changed_destination_before_source_cleanup_keeps_source`,
  `same_content_destination_identity_change_keeps_source`,
  `stop_at_source_cleanup_with_editor_save_preserves_both_across_restart`,
  `remove_source_after_publish_requires_verified_destination_when_source_exists`,
  `cleanup_claim_journal_restores_mismatch_and_preserves_conflicts`.
- `crates/rc-core/src/ops.rs` (`coreux2_tests`):
  `verified_claim_preserves_same_path_replacement_and_changed_destination`.
- Retained prior regressions: newly added sibling preservation, nested cleanup, changed/missing
  source, stop during cleanup, restart and repeated resume.

**Limits.** An editor that writes in place through an already-open handle after the verified
claim cannot be prevented on Unix from writing to the claimed/unlinked inode; atomic-save editors
that replace the directory entry are the covered case. On Windows a rename/delete denied by an
open handle leaves the source retained and reported. Filesystems without no-replace support use
the file/symlink hard-link fallback; directory no-replace fallback is reported unsupported rather
than replaced. Open-writer/in-place and real OS kill/power-loss cases were not hardware-tested.

## 2. A late destination must survive publication and rollback

**Observed before the change.** `BeforeStageRename` ran before the final existence check, and
the actual publication (`publish_staged`), same-volume move (`same_volume_move_managed`), rollback
and startup restore used replacing `std::fs::rename`. A barrier after the final existence check
showed a competing file created there was overwritten by the stage rename; a competing file at
the rollback/restore barrier was overwritten by the backup restore. Startup restore could
overwrite data arriving at the original path after the pre-check.

**Changed.**

- Added test-only `PublicationPoint::AfterFinalExistenceCheck` immediately after the final check
  and before changing the directory entry for copy replace, copy no-clobber, and same-volume move,
  plus `PublicationPoint::BeforeRestoreRename` before rollback/startup restores. Production leaves
  the hooks unset.
- All publication, backup, same-volume move and restore renames use `ops::rename_no_replace`;
  `ops::restore_backup_no_replace` is shared by rollback and runtime startup recovery. An
  `AlreadyExists` result never overwrites: the stage/source or backup is preserved and the
  occupied target is reported (`publication_rollback_failed`, `recovery_conflict`, or
  `target_changed`/publication error as applicable). Same-volume and copy backups are also moved
  no-replace, protecting a competitor at a temporary backup path.
- Startup recovery restores a proven backup only when the original path is free; if occupied, the
  backup and the occupying data both survive and the item is marked `recovery_conflict`. Rollback
  failure and conflict messages name the preserved backup path. Legacy v20 and existing
  hard-link-disabled, Append and rollback-failure behavior are retained.

**Tests proving it.**

- `crates/rc-runtime/src/file_transfers/tests.rs`:
  `late_competitor_after_final_check_survives_publication_and_restart` (F5 copy replacement and
  F6 same-volume move, with restart and repeated resume),
  `rollback_restore_race_preserves_competitor_and_backup`,
  `startup_restore_race_preserves_competitor_and_backup`.
- Existing recovery/publication regressions rerun, including
  `interrupt_after_backup_restores_original_before_resume_and_resume_twice_is_idempotent`,
  `failed_publication_followed_by_failed_rollback_preserves_backup_and_reports_it`,
  `new_destination_created_during_recovery_is_preserved_with_original_backup`,
  `opposite_publication_boundary_does_not_replay_append_or_replace_for_v21_or_v20`,
  `same_volume_move_backup_boundary_and_competing_destination_are_recoverable`,
  `pre_existing_unrelated_files_at_temporary_paths_are_preserved`, and the hard-link-disabled /
  Append cases.

**Limits.** On unsupported platforms/filesystems the file/symlink hard-link fallback is not a
single atomic replace-with-unlink; a crash between its link and source unlink can leave both
names, which recovery preserves and reports as a conflict rather than deleting. Directory
no-replace fallback is unsupported and reported. Fault injection reproduces deterministic crash
boundaries; it is not real process termination, power loss or USB/network hardware testing.

## 3. Bind the MCP result to the submitted job

**Observed before the change.** `HostBridge::copy` chose the highest visible job id from the
model's refreshed job list after `model.run_transfer` returned. A later queued/failed job B created
before A refreshed made A report B's counts (0 files, 0 bytes in the regression), a failed model
refresh could make the result unavailable, and the shared model mutex was held across the entire
planning/execution/wait so UI and cancellation could not acquire it.

**Changed.**

- `Model::prepare_external_transfer` validates and snapshots service, caller authorization,
  request and timestamp under a brief lock. `HostBridge::copy` then creates the durable job,
  starts it and waits for that exact job id **outside** the model lock, and passes the exact
  `FileTransferJob` returned by the service wait to `Model::finish_external_transfer`, which
  updates the model/report under a brief lock. `host_op_result_from_job` derives counts and the
  result directly from that finished job; identity is never inferred from display order or a
  global maximum id. Caller permissions and the existing authorization path are unchanged.
- The test-only after-wait hook moved to the MCP path for deterministic ordering tests. Existing
  sync dialog `Model::run_transfer_durable` behavior is preserved; terminal reporting is shared.
- The model lock is released while waiting, so UI refresh and cancellation can run; a cancelled
  MCP move returns an error and keeps the source entry.

**Tests proving it.**

- `crates/rcommander/src/agent_host.rs`:
  `mcp_copy_result_is_bound_to_submitted_job_not_highest_id` (later queued and failed jobs with
  different sizes/counts), `mcp_copy_result_survives_failed_model_refresh`,
  `mcp_copy_releases_model_lock_during_wait_and_can_be_cancelled`,
  `mcp_failed_copy_reports_its_own_error_with_later_jobs_present`, plus the existing
  `mcp_copy_host_reports_real_counts_and_collision_errors`.

**Limits.** MCP still exposes the existing overwrite subset; no new MCP queue controls or
adapters were added. A failed model refresh does not change the returned exact job result, but
the visible list may remain stale until the next successful refresh. Caller permissions are the
existing owner authorization; no new grants were introduced.

## Localization and documentation

No new failure-code keys were required; the new messages use existing localized codes
(`source_changed_after_publish`, `verification_failed`, `both_copies_remain`,
`recovery_conflict`, `recovery_uncertain`, `publication_rollback_failed`, `target_changed`) whose
EN/CS/AR labels already exist in both `locales/` and `crates/rc-i18n/locales/`. Both locale trees
remain byte-identical and the i18n parity test covers the keys. User help (`Docs/File operations/`)
and plan/status/handoff record the new concurrent-save guarantee and the limits above.

## Verification

Windows 11, isolated temporary profiles, `--offline --locked`, commit `a02b1a25` on branch
`feat/core-ux-2-concurrent-last-op`:

- `cargo fmt --all --check` — exit 0.
- `cargo clippy --offline --locked --workspace --all-targets -- -D warnings` — exit 0.
- `cargo test --offline --locked --workspace` — exit 0: **101 suites, 5 049 passed, 0 failed,
  46 ignored**.
- `cargo test --offline --locked --workspace --all-targets` — exit 0: **87 suites, 5 026 passed,
  0 failed, 46 ignored**.
- `cargo check --offline --locked --workspace --target x86_64-pc-windows-gnu` — exit 0 (1m51s).
- `cargo build --offline --locked --workspace --release` — exit 0 (7m17s).
- EN/CS/AR locale trees (`locales/` vs `crates/rc-i18n/locales/`) — byte-identical (`diff`
  exit 0).
- Focused: `rc-runtime file_transfers::tests` 43 passed, 1 ignored benchmark; `rc-core --lib`
  1 061 passed, 4 ignored; `agent_host::tests::mcp_` 5 passed; `model::tests` 133 passed
  (included in the workspace run). Tests use deterministic hooks, barriers and fault injection
  in disposable profiles; they cover application-level state reload/reopen, not a real OS process
  kill, power loss or hardware USB/network/HDD test. No paid inference, model download, release
  or external publication was performed.

## Hosted CI and delivery

- [PR #113](https://github.com/afrowaveltd/RCommander/pull/113) final head
  `cd11034e402c45086ba2ed42dc8937a3f7ff757d` passed hosted Quality gates
  [run 53222091049](https://github.com/afrowaveltd/RCommander/actions/runs/53222091049)
  (`Linux workspace` success including workspace tests, strict Clippy and release build;
  `Windows authentication guard` success; optional Real SFTP, Headless UI snapshots and Windows
  downloadable test build skipped as opt-in).
- The first hosted attempt [run 53218792806](https://github.com/afrowaveltd/RCommander/actions/runs/53218792806)
  on head `67bec5d9` passed Linux tests but failed Linux Clippy only on a Linux-cfg
  `needless_return` in `rename_no_replace`; fixed in `cd11034e`, rerun green. Linux workspace tests
  on the final code exercised the real `renameat2(RENAME_NOREPLACE)` claim/publication path.
- Squash-merged into `main` as `1672b653abdc55c17469833777e9a32f15d10f78`
  (`CORE.UX.2: preserve concurrent changes at the last filesystem operation (#113)`).
  `main` was fetched and verified: our code and documentation tree matches tested head
  `cd11034e`; the only additional `main` file is the unrelated concurrent
  `Docs/TokenHouse-2026-12-29.md` commit `44eb4fea`. Short-lived branch deleted locally and on
  the remote. Preserved untracked files untouched. No release, paid inference, model download or
  external publication was performed. CORE.UX is not complete.
