# CORE.UX.4 — Fast small-file transfers with reliable dispatch (2027-01-02)

## 1. Goal and reviewed baseline

Focused slice on top of CORE.UX.3 (`main` `1d886a74768325f7f24e1eb15da186d736999fd7`, PR
[#114](https://github.com/afrowaveltd/RCommander/pull/114), Quality gates run
`53284360732`). Branch `feat/core-ux-4-fast-small-files` starts from reviewed `main`
`07815451`/squash `1d886a74`; unrelated local `Docs/TokenHouse-2026-12-29.md`, untracked
`hermes-backup-*.zip` and `package-lock.json` were preserved and never staged.

Goal: copying a project with thousands of small files must stay responsive in both panels, let
an urgent document through, and remain trustworthy after a restart, with AI optional/disabled.
No new CLI/MCP commands, broader parity, AI diagnostics, WOPS, release, paid inference, model
download or real device unplug were added or used.

## 2. Baseline before tuning

The old `benchmark_baseline_vs_queue_disposable` labels were corrected in commit `0bf683c9`
and a dated clarification was added to
[Docs/COREUX3-PriorityAndResponsiveControls-2027-01-02.md](COREUX3-PriorityAndResponsiveControls-2027-01-02.md),
retaining its historical 2.512 s / 12.062 s values. Those figures mixed create/persist phases
and wait time; they were not treated as proof that the journal alone caused the gap.

Controlled instrumented harness (`benchmark_coreux4_instrumented_disposable`, release test
binary, Windows 11, warm NTFS temp profile, 1,000 × 4 KiB files, `verify=false`, matching
options and exact-content/one-publication assertions in every mode). Same input tree,
metadata policy, collision policy, profile, release build and cache conditions. Times are
milliseconds; `direct` is a raw `ops_copy` loop (no planning/journal), queue totals include
planning+persist; overlapping intervals are reported separately rather than summed.

Baseline on `main` `1d886a74` (4 measured runs; range):

| mode | total ms | MiB/s | create+plan+persist ms | submit return ms | queue delay ms | first publish ms | last publish ms | terminal ms | wait call ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| direct | 3887–3987 (median 3899) | 1.00 | — | — | — | — | — | — | — |
| none (headless, no waiter) | 11666–12641 (median 12340) | 0.32–0.34 (median 0.33) | 256–301 | 5.9–11.7 | see log | see log | see log | 11373–12380 | 0 |
| sync (`wait_for_job`) | 13941–16557 (median 15900) | 0.24–0.28 (median 0.24) | 201–317 | — | — | — | — | 13736–16230 | 13736–16230 |
| poll (list_jobs ~120 ms) | 11769–13256 (median 12992) | 0.30–0.34 (median 0.31) | 213–264 | — | — | — | — | 11551–12986 | 0 |

Baseline execution counters (representative run 2):

| mode | SQL reads | item rows decoded | job records decoded | writes | commits | read lock wait ms | write lock wait ms | item loads | full job loads | wait poll reads |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| none | 2011 | 3000 | 2008 | 7004 | 7004 | 2.61 | 122.01 | 3 | 2 | 0 |
| sync | 5367 | 1,681,000 | 3686 | 7004 | 7004 | 1979.20 | 125.66 | 1681 | 1680 | 1679 |
| poll | 2318 | 105,000 | 2110 | 7004 | 7004 | 153.10 | 121.83 | 105 | 104 | 0 |

Interpretation: the durable engine wrote/committed about 7 times per small file (dominant
engine cost vs 3.9 s direct copy), while the synchronous wait path additionally decoded the
whole 1,000-item job ~1,680 times (1.68 M item rows, ~2 s read-lock wait), and the open manager
decoded 105 full job snapshots per run. These were measured causes, not assumptions.

## 3. Correctness and dispatch fixes (commit `ba0b08fc`)

- **In-flight dispatch reservation.** `dispatch_try_start` selects under the dispatch mutex,
  reserves global and bottleneck capacity in a `reserved` map before releasing the mutex, then
  performs the durable claim outside the lock; the reservation is converted to a running slot
  only after a successful claim and released on any failure. Tests hold A between selection and
  claim and submit B from another thread for both one global slot and a shared-volume cap:
  the cap holds throughout (max concurrent workers 1), no slow I/O is under the dispatcher lock.
- **Claim failure / cancellation / launch failure.** A priority edit racing the claim changes
  the persisted revision; the claim fails, the still-submitted eligible job is requeued with its
  accumulated skips and runs once. Pause or stop between reservation and claim releases the
  reservation and lets the next job run. A failed worker launch reverts the durable Running
  claim to Queued (executor cleared), releases the slot and gives the job another bounded turn.
- **Useful yields only.** `should_yield_for_higher_priority` checks whether the candidate is
  actually blocked by the current job's slot/volume and whether releasing the current job alone
  would unblock it, accounting for other running/reserved jobs. With two slots A on X, B on Y,
  urgent C on Y: A finishes all files with no yield/reload/restart while B owns Y; after B
  reaches its boundary it yields once, C publishes next, then B resumes once. A retry-delayed
  urgent candidate causes no yield and accumulates no skips.
- **Fairness clarified in code, tests and help.** A skip is qualifying only when the waiting
  job is submitted, retry-due and fits capacity while a strictly higher requested-priority job
  runs ahead of it; activity on an unrelated blocked volume or during retry backoff does not
  age it. Priority 0 reaches effective 9 after 18 qualifying skips, but that is progress, not an
  unconditional 18-dispatch deadline: an older priority-9 backlog wins the `created_at` tie
  (test: low created after 20 older priority-9 jobs publishes after all 20 at index 21), while
  newer arrivals created after the low job lose that tie.

## 4. Overhead removed without weakening recovery (commit `fe65abdc`)

- **Wait path.** `wait_for_job_timeout` now awaits a completion condvar with a cheap
  state/submitted check and 50 ms bounded cross-instance fallback; it loads the exact job once
  when finished (or at deadline) instead of calling `load_job_internal` every 5 ms. Completion
  notifications are sent on record saves and worker exit. Deadline semantics, exact job id and
  MCP timeout behavior are preserved. Cross-instance wait test verifies bounded fallback and
  exact result.
- **Manager refresh.** New `FileTransferJobSummary`/`list_job_summary_index`/`get_job_summary`
  aggregate item counts/bytes in SQL and overlay live progress; the model refreshes a cheap
  index and summaries, reuses unchanged completed history by revision, keeps only bounded
  on-demand detail cache (failed items/expanded rows), loads exact detail when pressing the new
  Details toggle, retains exact detail for jobs started in this session until dismissal (so
  review/exception/retry flows keep working without loading boot history trees), and preserves
  grouped exception actions, dismissal semantics and history ordering. `transfer_window` renders summaries and requests details on demand. No unbounded
  caches were added.
- **Per-file journal/writes.** Removed a duplicate staging intent persist already written by
  the outer loop immediately before item execution (retained for the rare same-volume-move
  cross-device phase change), and combined the post-publish terminal-success update with the
  published marker when no backup exists; when replacing an existing target, the published
  marker is still persisted before removing the proven backup, then terminal success is saved
  once. Crash invariants preserved: durable intent before filesystem changes, on-created stage
  identity, durable publishing phase before publication, verified publication before source
  cleanup/backup deletion, exclusive claims, revision CAS, rollback and v20–v22 recovery.
- **Boundary checks.** `apply_boundary_settings` performs one cheap PK `state/revision` query
  per verified file boundary and decodes no JSON when the revision did not change; a real
  priority edit still applies once through the existing CAS path. `should_yield` returns before
  loading records when no queued candidate exists.

## 5. Before/after measurements

Release test binary built from baseline `main` and the final branch, Windows 11, warm NTFS
temp profile, 1,000 × 4 KiB, identical harness, one warm-up each and three measured repetitions
in alternating order (`base, final, final, base, base, final`). Medians (range); MiB/s is median.
`poll` keeps the old `list_jobs` full-list path to isolate engine cost apples-to-apples; the
final build additionally runs `manager` (the new summary/index/on-demand path) to measure the
open manager. `direct` is copy-loop-only and has no create/persist phase; queue totals include
create/plan/persist.

| mode | baseline median ms (range) | final median ms (range) | change | baseline MiB/s | final MiB/s |
| --- | --- | --- | --- | --- | --- |
| direct | 2670.3 (508.1; first cold rep) | 2672.1 (217.7) | comparable | 1.50 | 1.50 |
| none (headless) | 9888.8 (196.3) | 6605.9 (97.5) | -33.2% (1.50× faster) | 0.40 | 0.61 |
| sync (wait_for_job) | 11813.4 (145.8) | 6564.8 (65.7) | -44.4% (1.80× faster) | 0.34 | 0.61 |
| poll (old list_jobs, same API) | 10319.0 (333.2) | 6729.8 (17.0) | -34.8% (1.53× faster) | 0.39 | 0.60 |
| manager (new summary path) | n/a (old manager ≈ poll above) | 6623.8 (11.0) | -35.8% vs baseline poll | — | 0.61 |

Phase medians (ms) for `none` / `sync`, baseline → final: create+plan+persist 197.8 → 199.2
(unchanged); submit return 5.1 → 4.5; queue delay 0.0 → 0.0 (single job, slot immediately
available); first publish 7.9 → 6.5 (none) / 9.0 → 6.5 (sync); last publish 9681.1 → 6397.0
(none) / 11606.8 → 6361.9 (sync); terminal 9687.5 → 6401.2 (none) / 11617.4 → 6368.4 (sync);
sync wait call 11617.4 → 6368.4. Intervals overlap (first/last publish include queue delay and
execution; terminal includes submit-to-end; total includes create/persist) and are not summed.
Direct vs durable queue median ratio fell from 3.70× to 2.47×; durable overhead above direct
fell from ~7218 ms to ~3934 ms (-45.5%) while keeping 4 durable commits per simple file.

Representative execution counters, baseline `m1_base` → final `m1_final`:

| mode | reads | records decoded | item rows decoded | writes | commits | read lock wait ms | write lock wait ms | full job loads | wait polls / summary loads |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| none | 2011 → 1011 | 2008 → 8 | 3000 → 3000 | 7004 → 4004 | 7004 → 4004 | 2.86 → 1.63 | 71.94 → 39.90 | 2 → 2 | 0 |
| sync | 4895 → 1116 | 3450 → 8 | 1,445,000 → 3000 | 7004 → 4004 | 7004 → 4004 | 1177.33 → 48.73 | 74.97 → 39.16 | 1444 → 2 | wait polls 1443 → 105 |
| poll (old path) | 2252 → 1171 | 2088 → 61 | 83,000 → 56,000 | 7004 → 4004 | 7004 → 4004 | 400.40 → 26.46 | 70.59 → 40.88 | 82 → 55 | job_list_calls 81 → 54 |
| manager (final) | 1173 | 62 | 3000 | 4004 | 4003 | 26.12 | 40.07 | 2 | job_list_calls 54, summary loads 54 |

The final sync path still makes 105 cheap primary-key state checks over ~6.4 s (50 ms bounded
cross-instance fallback); it no longer decodes a single job/item row while waiting. The manager
path still performs 54 SQL aggregate summaries for the active job over the run, but decodes only
3,000 item rows total (initial work load + one terminal exact load) vs 83,000 in baseline poll.
Per-file writes/commits fell from 7,004 to 4,004 (4 per simple non-replacing file = durable
staging intent, on-created stage identity, publishing phase, combined published+terminal).

Additional acceptance workloads (release harness, isolated temp dirs, exact contents and
one-publication assertions kept in every mode):

- **10,000 × 4 KiB small files.** Baseline `none` 97.86 s (0.41 MiB/s), direct 26.52 s; final
  `direct` 26.96 s (1.4 MiB/s), `none` 66.48 s (0.61 MiB/s, 1.47× faster than baseline queue),
  `sync` 66.33 s (0.61, wait call 64.35 s), `manager` 68.69 s (0.59; create+plan+persist
  1.98 s). Final `none` counters: 10,011 reads, 40,004 writes/commits, 30,000 item rows decoded
  (initial/terminal only), 8 record decodes, 10,000 boundary checks; `manager`: 30,000 rows
  decoded total, 529 summary loads, 529 index calls; `sync`: 1,079 cheap state checks, 30,000
  rows decoded total, 812 ms read-lock wait (no full-job polling).
- **64 MiB control, Verify off and on.** Single warm release run, baseline → final: verify off
  queue none 159.4 → 145.6 ms total (terminal 142.9 → 133.4 ms, 447.9 → 479.7 MiB/s), direct
  96.5 → 113.9 ms (warm-cache variance); verify on queue none 206.3 → 184.5 ms total (terminal
  192.3 → 171.3 ms, 332.7 → 373.7 MiB/s), direct 106.8 → 125.4 ms. Both verify-off and
  verify-on queue runs kept exact 64 MiB content/length and no temp files; execution used 8
  writes/commits.
- **Nested mixed tree.** Final release run: 1,000 files totalling 1,014,020 bytes across nested
  directories (1,026 items incl. 26 directories), exact tree file count/bytes and no temp files
  verified, one publication per file: `none` 6.45 s (0.16 MiB/s, create+persist 223 ms, 4,056
  writes/commits), `manager` 7.13 s (0.14 MiB/s, 58 summary loads, 3,078 item rows decoded
  total). The baseline release binary predated this CORE.UX.4 harness's nested assertion fix
  (it expected `succeeded_items == files` while nested jobs correctly count directory items
  too), so no baseline nested timing is claimed; the harness assertion was corrected in the
  final source and the final nested run passed.


## 6. Acceptance and safety evidence

- Deterministic tests: reservation/cap/claim races (`coreux4_dispatch_tests` 8 tests),
  notification/wait/cross-instance counters and summary aggregation (`coreux4_perf_tests`),
  changed publish-persist boundary reopen/resume test, existing CORE.UX.3 dispatch tests and
  all 70 `file_transfers::tests` (including 999-of-1,000 locked-file, rate edits, planning
  cancel, pause/stop, competing destination, editor replacements, fallback claims, cleanup
  claims and v20–v22 recovery) passed on Windows.
- Model tests: 135 passed, including new summary refresh/detail-on-demand test proving zero
  full job loads and zero decoded item rows during repeated manager refresh and exactly one
  detail load on expansion; UI transfer-window tests passed; EN/CS/AR locale parity test
  passed with new detail/item-state keys in both locale trees.
- Urgent-document deterministic integration test: 5 completed history jobs + 80-file large job
  on one slot, publication gate holds first file, urgent priority-9 document submitted while
  waiting; after release observed order is `large-00.bin, urgent.txt, large-02…79` (urgent
  published at next verified boundary), large job resumed once, exact contents and history
  summaries intact.
- Recovery: existing v20–v22, interrupted-backup/stage-rename, rollback and cleanup-claim tests
  passed; new boundary test seeds the exact persisted state after published marker + backup
  removal before terminal-success write, reopens the profile (Paused/interrupted), verifies
  target/source bytes and no temp files, resumes once to Completed without recopying.
- Fault distinction: all interruption/reopen tests are simulated persistence/barrier faults in
  an isolated temp profile; no real power-loss, USB unplug, network loss or manual GUI/RTL
  click-through was performed. No model/paid inference used; AI remains optional.

## 7. Limitations and remaining costs

- Each small file still needs durable journal commits for crash-safe stages (measured 4 writes
  per simple non-replacing copy after this slice), so the durable queue remains slower than a
  raw direct copy; disabling durability/verification was not done.
- Summary SQL still aggregates item rows inside SQLite for the active job on each refresh (not
  decoded/materialized into Rust); completed history is reused by revision. Details are loaded
  synchronously only on exception/Details expansion.
- Bottleneck topology remains volume-identity based (conservative shared fallback for unknown
  topology); priority applies at verified file boundaries, never inside publication/rollback/
  cleanup; OS calls are cooperatively cancellable; MCP/CLI priority/rate parity not exposed.
- Harness direct comparison for nested tree is skipped (queue copies directory tree; direct
  flat loop is file-based); nested acceptance verifies exact tree counts/bytes via queue.
- Wall-clock thresholds remain outside ordinary CI; release benchmark numbers are local
  machine observations on warm OS cache, not universal performance guarantees.

## 8. Five-minute safe walkthrough

1. Ensure AI is disabled/unused; create disposable temp source with ~1,000 small files and a
   separate empty destination folder; keep both panels visible.
2. Start the large copy in background at priority 1 (or default); watch progress, queue reason
   and Details toggle; both panels remain usable.
3. Add a small `urgent.txt` job to the same destination with priority 9; observe it becomes
   waiting behind capacity/bottleneck, then starts at the next verified file boundary, while
   the large job automatically resumes without rewriting finished files (Details shows item
   states; no duplicate publication).
4. Change a live rate limit/priority on a queued/running job; requested vs effective fields
   update; pause/stop remain responsive. Add completed history and refresh the manager: only
   summaries update, Details loads full rows on demand.
5. Close/reopen the profile mid-run or after a simulated interruption; verify queue shows
   interrupted/paused state, then resume and confirm exact file contents, no temporary leftovers
   and unchanged completed history.

## 9. Local verification

Windows 11, stable Rust, `--offline --locked`, isolated temporary profiles, release benchmark
binary built from baseline and final trees:

- `cargo fmt --all -- --check`: exit 0 (7 s).
- `cargo clippy --offline --locked --workspace --all-targets -- -D warnings`: exit 0 (23 s).
- Focused: coreux4 dispatch 8 passed; coreux4 perf 5 passed; `file_transfers::tests` 70 passed,
  0 failed, 3 ignored (manual benchmarks); model tests 135 passed including new summary/detail
  test; transfer-window tests 3 passed; `i18n_keys` 8 passed (EN/CS/AR both trees).
- `cargo test --offline --locked --workspace`: 101 suites, 5086 passed, 0 failed, 48 ignored,
  exit 0 (586 s; includes doc tests).
- `cargo test --offline --locked --workspace --all-targets`: 87 suites, 5063 passed, 0 failed,
  48 ignored, exit 0 (278 s).
- `cargo check --offline --locked --workspace --all-targets --target x86_64-pc-windows-gnu`:
  exit 0 (147 s).
- `cargo build --offline --locked --workspace --release`: exit 0 (545 s).
- Hosted CI and merge: [CI RESULT]

[DELIVERY]

