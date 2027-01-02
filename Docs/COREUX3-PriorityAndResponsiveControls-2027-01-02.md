# CORE.UX.3 — Real transfer priority and responsive controls (2027-01-02)

## Basis and scope

Focused slice after [PR #113](https://github.com/afrowaveltd/RCommander/pull/113) /
`181efeba` (previous squash `1672b653`), on short-lived branch
`feat/core-ux-3-priority-dispatch` from `main` `181efeba`. The preserved untracked files
`hermes-backup-2026-12-26-012521-ad77c0a0.zip` and `package-lock.json` were left untouched.
All fixtures use isolated disposable directories and temporary profiles. File transfers remain
fully usable with AI disabled; no provider, model download, paid call, external publication or
release is involved.

Two commits close the requested slice before the documentation commit:

1. `d66d93ca` — CORE.UX.3: make no-replace fallback preserve concurrent replacements (the
   narrow safety gap, kept as a separate first commit).
2. The implementation commit on this branch — bounded transfer dispatcher, live controls,
   planning cancellation, bounded waits, UI/locale/help updates and acceptance tests.

## 1. No-replace fallback safety gap (result)

**Finding reproduced.** The Linux scratch experiment was reproduced deterministically in Rust
against the actual fallback by adding a test-only, prefix-scoped fallback control
(`set_no_replace_fallback_for_test`, hooks `AfterLink`, `BeforeSourceRemoval`,
`BeforePrivateCleanup`) and routing `rename_no_replace` through the fallback while forced. The old
sequence `hard_link(from, to)` followed by unlink-by-name had two intervals: an editor atomic
replacement of the source name after link success could be unlinked while the link/claim named
the older version, and a competing destination introduced before rollback/cleanup could be
removed by a blind name-based unlink. A hard link proves identity only at link time; a second
pathname check alone leaves another interval.

**Fix.** Native Linux `renameat2(RENAME_NOREPLACE)` and Windows `MoveFileExW` without replace
remain the efficient primary path. Where the hard-link fallback is required:

- after `hard_link`, capture the linked object's identity/kind (`entry_identity`/`entry_kind`),
- move the source name to an exclusively reserved private same-directory sibling
  (`unique_absent_private_sibling`, never overwriting an unrelated occupant),
- compare the object actually moved against the linked identity; if a newer version was moved
  there by the concurrent rename, restore that newer version to the source path with a
  no-replace-preserving path and keep the linked version at the destination, reporting both
  locations instead of deleting either,
- run the private-cleanup barrier and re-verify before removing only the private entry;
- on any failure, rollback preserves both the public/competing destination and the source
  version; no public source, competing destination or rollback name is ever blindly unlinked.

When hard links / the required safe operation are unavailable, the fallback fails safely with
the limitation reported and data preserved rather than falling back to a blind unlink.

**Proving tests.**

- `rc-core::ops` tests: `no_replace_fallback_normal_rename_removes_source_and_keeps_no_private_files`,
  `no_replace_fallback_preserves_editor_replacement_after_link`,
  `no_replace_fallback_failed_source_removal_preserves_competing_destination`,
  `no_replace_fallback_rollback_does_not_delete_our_link_when_source_removal_fails`,
  `no_replace_fallback_competing_replacement_before_private_cleanup_preserves_both`.
- Runtime durable-move regression
  `fallback_claim_source_replacement_preserves_both_and_recovers_after_reopen`: forces the
  fallback for a cross-device move, atomically replaces the source with version 2 at
  `AfterLink`, asserts exact bytes for both versions, a journaled `cleanup_claim_path` holding
  version 1, and after reopening the profile + `reconcile_startup` removes only the matching
  private duplicate while reporting `source_changed_after_publish` with both paths. Legacy
  v20–v22 recovery tests remain green.

## 2. Real transfer priority and bounded dispatch

**Finding reproduced first.** The old
`priority_is_persisted_ordering_only_without_a_capacity_dispatcher` test documented that
`priority_order()` only sorted the list and that a second started job immediately spawned its
own concurrent worker without preemption or waiting. That test was replaced by
`priority_is_a_bounded_dispatcher_not_a_display_order`.

**Design (reused `FileTransferService`, no second scheduler).**

- Global cap `DEFAULT_MAX_ACTIVE_WORKERS = 2`, per-bottleneck cap `DEFAULT_MAX_PER_RESOURCE = 1`.
- Bottleneck keys are `vol:{volume_identity}` for every source volume and the destination volume
  (`compute_bottleneck_keys`); distinct drive letters alone do not prove independent hardware.
  Any path whose volume identity is unknown maps to the shared conservative key
  `"topology:unknown"` so two jobs never both assume an unproven independent device. Jobs with
  unrelated known destinations can use the remaining global slot concurrently.
- Scale stays 0–9 (9 highest). Deterministic selection: effective priority (requested priority
  plus aging), then oldest `created_at`, then lowest job id. Aging adds one level per
  `FAIRNESS_SKIPS_PER_LEVEL = 2` times a job is genuinely passed over by a job with strictly
  higher requested priority, capped at 9. Equal-priority jobs keep creation order and cannot
  mutually boost/ping-pong. A job selected with accumulated fairness boost keeps that boost for
  that run so it is not immediately preempted at its first boundary. Bound: a waiting job is
  guaranteed a turn after at most 18 higher-priority dispatch decisions (or earlier by creation
  order), demonstrated by the fairness test.
- Priority edits on running jobs are applied only at verified file boundaries (after publication,
  rollback and source cleanup are complete); a yielded job keeps its succeeded items/finished
  files, returns to `Queued` submitted, and resumes at the next item without recopying.
  Queued edits re-evaluate dispatch immediately. No automatic cancellation or recopy occurs.
- Queue diagnostics: `FileTransferJob.queue_reason` reports `planned`, `waiting_retry`,
  `waiting_higher_priority`, `waiting_capacity`, `waiting_bottleneck:<keys>`, or
  `waiting_large_file:<bytes>` when the blocking running job's current item is at least
  `LARGE_FILE_BOUNDARY_NOTICE_BYTES = 4 MiB`. The manager shows the reason and a plain large-file
  notice that priority changes wait for the next verified file boundary.
- A planned job is separated from explicit submission (`submitted`): previews and planned jobs
  never start merely because capacity frees; only explicit start/resume/yield enqueue them.
  Paused, retry-backoff and device-unavailable jobs release scarce slots when safe; resume
  revalidates permissions, destination/source identities, target decisions and Order revision.
- Durable executor lease + `instance_id` + live-process checks: startup reconciliation does not
  mistake a live worker in another service instance for a crashed one; simulated interruption
  still reconciles conservatively to Paused/interrupted.

**Acceptance workloads (deterministic barriers/controlled byte budgets, real dispatcher).**

1. **One slot, large photo job + urgent document.** Capacity (1, 1), low-priority multi-file job
   publishes `low1.bin`, blocks at a publication barrier, medium.txt and urgent.txt are
   submitted while it runs. Observed publication order:
   `["low1.bin", "urgent.txt", "medium.txt", "low2.bin"]`. The low job resumed at item 2 with
   both items succeeded and `low1.bin` published exactly once (no duplicate write); the urgent
   job's queue reason was `waiting_bottleneck:…`. Equal-priority/reprioritization test observed
   `["block.bin", "c.bin", "a.bin", "b.bin"]` (C raised to 9 while queued; A/B equal 5 in
   creation order).
2. **Two independent destinations.** With simulated independent keys and limits (2, 1), both
   jobs reached publication concurrently (two-party barrier observed `max_running == 2`). A
   destination-lost job released its slot, paused with reason `destination_lost`, the unrelated
   job completed, and the failed job stayed Paused until explicit resume after clearing the
   fault; resume completed both files once. A user-paused multi-file job published only its
   in-flight file, left the next file absent, stayed paused while another job used the freed
   slot, then resumed once without recopying `r1.bin` (publication count 1).
3. **Fairness + live rate limit.** 30 urgent (priority 9) arrivals while an older priority-0 job
   waited behind a gated blocker: observed order
   `blockfair.bin, urgent-00…urgent-16, lowfair.bin, urgent-17…urgent-29` — low published at
   index 18 after 18 higher-priority dispatches (the 18th urgent yielded at its boundary to the
   equal effective-priority older low job). Live rate tests on real staging pacing verified:
   lowering 1 MiB/s → 128 KiB/s on a 256 KiB file delayed remaining bytes ≥ 0.8 s; raising
   128 KiB/s → 8 MiB/s on a 512 KiB file finished < 2 s; removing the limit mid-512 KiB job
   finished < 2 s; removing a 32 KiB/s throttle after 5 of 100 small files finished the rest
   < 5 s; persisted requested+effective settings survived reopening the profile; pause and stop
   during a 64 KiB/s throttled file completed within the 1.2 s test bound.
4. **Planning cancel, queued stop, competing resumes, reopen.** Cancellation between directory
   entries (hook after 4 entries) returned `transfer_cancelled` with zero jobs/target files;
   cancellation during a 900 ms slow plan returned in < 400 ms with no job. A late planning result
   blocked at a post-commit hook was stopped by the cancelled planning thread and never started
   copying (model test). Stop while queued prevented publication after capacity freed; a planned
   job remained unsubmitted and absent. Existing two-instance resume claim test stayed green;
   reopening the profile while a worker was live left the job Running (executor lease owned by the
   live instance, reconcile returned no recovery), and simulated interruption reconciled to
   Paused/interrupted then resumed to exact bytes with no temp files.
5. **Concurrent GUI + MCP.** Automated test submitted a GUI planning job and an MCP copy
   concurrently: both jobs completed with exact per-job counts (1 file, 5 bytes each) and both
   files correct. MCP timeout override (150 ms) against a capacity-blocked queued job returned an
   error naming the exact job id/state, kept the job discoverable/submitted, created no duplicate,
   did not fail/stop it; releasing the blocker let it complete once. Model lock was free while
   waiting. Existing locked-second-file 999-of-1,000, v20–v22 recovery, late-writer and
   editor-save regressions remain green.

## 3. Trustworthy controls

- **Lost updates/revision regression.** `save_record` now performs an optimistic CAS
  (`UPDATE … WHERE id/profile/revision = expected`) and returns `transfer_revision_conflict` on a
  stale edit; `edit_record_with_retry` reloads and reapplies mutations with up to 32 attempts;
  worker progress, pause/stop, priority and rate edits never overwrite newer records or resurrect
  completed work. `set_priority` applies on the next boundary (queued immediately); live
  `set_rate_limit` updates the running pacer and `effective` settings immediately while
  `options` holds the requested value. `EffectiveJobSettings` exposes requested vs effective in
  the UI. Test `stale_saves_are_rejected_and_live_edits_are_not_lost_or_resurrect_completed_work`
  interleaves worker progress, priority/rate edits, a stale save and a post-completion stale
  resurrection attempt.
- **Live rate pacing.** `RateLimitControl` inside `TransferOptions` is shared with the running
  worker; `RatePacing` re-baselines on limit change and wakes every ≤20 ms, so lowering, raising
  and removing take effect within one pacer wake plus one staging chunk without retroactive debt.
  Tests cover throttled large file (lower/raise/remove), many small files, persistence after
  restart, and responsive pause/stop.
- **Planning cancellation.** `create_job_cancellable` checks a `CancelToken` before work, between
  directory entries, after OS fingerprints, around planning delays (10 ms slices) and before the
  persistence transaction; the GUI worker passes a token, exposes plan ids, adds a Cancel-plan
  control, and if cancellation races a post-commit result the worker calls `request_stop` and the
  model never activates or copies it. A single blocking OS call cannot be interrupted mid-call;
  cancellation takes effect as soon as it returns and no late result starts copying.
- **Bounded waits.** `wait_for_job_timeout` polls without blocking on a worker join before the
  deadline; `wait_for_job` keeps its 120 s compatibility while returning the current snapshot.
  `TransferWaitOutcome::TimedOut { job, still_active }` keeps jobs discoverable by id. MCP copy
  reports `transfer job #id is still <state> (wait timed out after …s); it was not stopped, failed
  or duplicated` and never retries or duplicates; PR #113's exact job binding and short model
  lock duration are preserved.
- **UI/locales/help.** Transfer manager shows planning rows with Cancel plan, queue reason,
  requested vs effective priority/rate, large-file notice, and keeps focus/panels; EN/CS/AR keys
  exist in both `crates/rc-i18n/locales` and `locales` trees (plus AR RTL assertion).
  `Docs/File operations/{en,cs}.md` updated. No permission expansion; MCP/CLI parity is not
  claimed for priority/rate controls (standalone CLI has no copy/move; MCP copy still exposes
  overwrite only except the corrected wait-timeout reporting).

## 4. Measurements (real local storage, disposable profiles)

Hardware/toolchain: Windows 11, AMD Ryzen 9 5950X (32 threads), stable Rust, isolated temporary
profiles/roots on the available local NTFS storage; OS page cache not dropped; `--offline
--locked`. These are real local filesystem measurements, not USB/network/hardware-unplug tests.

- Existing manual disposable benchmark (`benchmark_baseline_vs_queue_disposable`): 64 MiB file —
  direct operation-layer copy without verify **0.072 s = 891.3 MiB/s**; durable queue job without
  verify **0.079 s = 812.2 MiB/s** (dispatch return 78.8 ms); queue with verify on **0.100 s =
  640.9 MiB/s**; cross-device queue copy 64 MiB **0.090 s = 712.9 MiB/s**; 1,000 × 4 KiB files —
  direct baseline **2.512 s = 398 files/s** vs durable queue **12.062 s = 83 files/s** (per-item
  durable journal/database overhead in the pre-existing queue path; not a dispatcher regression and
  not tuned in this slice).
- New manual disposable same-volume dispatch benchmark
  (`benchmark_dispatch_same_volume_disposable`): two 32 MiB jobs to the same volume — default
  bounded dispatcher (2 global, 1 per volume) **0.104 s = 616.4 MiB/s** vs legacy-equivalent
  unbounded limits (64,64, simulation of the old concurrent behavior in the same build) **0.078 s
  = 817.6 MiB/s**. Same-volume serialization intentionally trades some page-cache throughput for
  bounded contention and predictable priority at the next file boundary.

**2027-01-02 — CORE.UX.4 measurement-label clarification (historical values retained).** Review
for CORE.UX.4 found two mislabelled fields in `benchmark_baseline_vs_queue_disposable`, not a
change to the recorded runs: (1) `dispatch_return=78.8ms` was computed after `wait()` returned, so
it measured submission-start plus waiting for the whole 64 MiB job, not the synchronous
`start_job` return; the benchmark now times `start_job` alone (`submit_return`) and `wait`
separately. (2) the `many_small_1000x4KiB queue=12.062s` timer started after `create_job`, so it
measured execution after planning/persistence, not total queue latency; the benchmark now reports
`create_plan_persist` separately from `queue_execution_after_create`. The original numbers above
(2.512 s direct vs 12.062 s queue) remain as historical measurements and are not treated as a
controlled attribution of the cause; CORE.UX.4 establishes a phase-separated, instrumented
baseline on the reviewed main before tuning.
- Automated responsiveness evidence from passing tests: GUI planning returns < 250 ms during a
  700 ms delayed enumeration; independent job finishes < 300 ms while that plan is in flight;
  planning cancel during a 900 ms delay < 400 ms; pause/stop under 64 KiB/s throttle < 1.2 s;
  live rate changes within documented pacer/chunk bounds.
- Automated UI/model tests, simulations and manual benchmark commands are distinguished above;
  no manual GUI click-through/RTL screenshot verification was performed, no real USB unplug or
  network loss, no model download and no release publication.

## 5. Limitations and unverified boundaries

- Bottleneck topology is inferred from `volume_identity`; two distinct volume ids on the same
  physical device are treated as independent, while unknown topology is conservatively shared.
  No physical topology probing was added.
- Priority changes never interrupt publication/rollback/source cleanup; a running file can delay
  the next job until its verified file boundary. The UI reports a large-file notice at ≥ 4 MiB,
  but the actual delay is the remaining time of that file.
- Fairness guarantees progress after at most 18 higher-priority dispatches (aging cap); a
  fairness-boosted job keeps its boost for that run and may finish its remaining items before a
  later-arriving equal/higher-priority job.
- Live rate changes act within one 20 ms pacer wake and one staging chunk, but an OS write call
  itself is not preemptable and may exceed that bound on a stalled device.
- Planning cancellation is cooperative between directory entries/OS calls; a single blocking
  filesystem call finishes before cancellation is observed. A late persisted job is stopped and
  never started, but may briefly appear as Stopped history.
- MCP exposes no priority/rate/pause controls; only its wait-timeout reporting changed. Standalone
  CLI still has no copy/move command.
- The no-replace hard-link fallback requires working hard links; where unavailable the safe
  operation refuses and preserves data with a reported limitation. The separate exclusive-create
  streaming publication fallback retains the documented partial-reservation recovery limit.
- Simulated independent devices/disconnects use test bottleneck keys/fault injection, MCP timeout
  uses a 150 ms test override, and fairness/rate/pause bounds are asserted in automated tests.
  Real USB, network share, HDD seek behavior and large-scale benchmark tuning remain out of scope;
  broader CLI/MCP expansion, global parity, local AI diagnostics and WOPS stay separate.

## 6. Verification

Local gates ran on the implementation tree `1ea04be1` (with separate fallback safety commit
`d66d93ca` before it); the only later code change `ef070bd6` is test-only: it counts both
`document_initialized` and `document_adopted` in the existing Orders concurrent-document test
after hosted Linux exposed that legitimate adoption interleaving (no product behavior changed;
focused local test passed and hosted CI re-ran green on `ef070bd6`). Windows 11, stable Rust,
`--offline --locked`, isolated temporary profiles/directories:

- Focused `cargo test --offline --locked -p rc-runtime --lib coreux3_dispatch_tests` — 13 passed,
  0 failed, 1 ignored manual benchmark; full `file_transfers::tests` — 57 passed, 0 failed,
  2 ignored manual benchmarks (final tree `ef070bd6`).
- `cargo test --offline --locked -p rcommander --test i18n_keys` — 8 passed (locale parity across
  both EN/CS trees and new EN/CS/AR both-tree key test + AR RTL assertion).
- `cargo fmt --all -- --check` — exit 0; strict Clippy after test-only fix — exit 0.
- `cargo clippy --offline --locked --workspace --all-targets -- -D warnings` — exit 0.
- `cargo test --offline --locked --workspace` — exit 0: **101 suites, 5072 passed, 0 failed,
  47 ignored** (`1ea04be1`).
- `cargo test --offline --locked --workspace --all-targets` — exit 0: **87 suites, 5049 passed,
  0 failed, 47 ignored** (`1ea04be1`).
- `cargo check --offline --locked --workspace --all-targets --target x86_64-pc-windows-gnu` —
  exit 0 (2m19s); `cargo build --offline --locked --workspace --release` — exit 0 (9m22s) on the
  identical production sources (`1ea04be1`; `ef070bd6` touched only a test file).
- Hosted PR #114 head `ef070bd67ce758e231c470d4ebd9458a86a4e4e7`: Quality gates
  [run 53284360732](https://github.com/afrowaveltd/RCommander/actions/runs/53284360732) completed
  successful (Linux workspace including tests/Clippy/release; Windows authentication guard
  successful; optional Real SFTP, Headless UI snapshots and Windows test build skipped). Earlier
  run `53283351296` on `1ea04be1` failed Linux only on the existing Orders concurrent-document
  event-count test; the test-only fix above made the rerun green. Squash-merged into `main` as
  `1d886a74768325f7f24e1eb15da186d736999fd7`; local/remote `main` fetched and verified; branch
  deleted locally and on the remote.
