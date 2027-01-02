# 2027-01-02 — CORE.UX.4 fast small-file transfers with reliable dispatch handoff

**Original goal.** Deliver a focused improvement after PR #114: make thousands of small-file
transfers fast and reliable in the existing durable queue while both panels stay usable, an
urgent document can pass at a safe boundary, and restarts remain trustworthy with AI disabled;
first establish a corrected, phase-separated baseline, fix dispatch/fairness correctness
separately from performance, then remove measured overhead without weakening recovery.

**Branch / commits / integration.** Short-lived branch `feat/core-ux-4-fast-small-files` from
reviewed `main` `07815451` (after CORE.UX.3 squash `1d886a74`). Commits: `0bf683c9` benchmark
label correction/clarification + instrumented harness; `ba0b08fc` dispatch correctness
(reservations, useful yields, qualifying fairness); `fe65abdc` measured overhead removal
(wait/summary/detail/refresh/per-file writes/boundary check) + help/locales/UI/tests; `0f8b2760`
clippy/clippy-driven cleanup and deterministic acceptance harness; `55400182` session detail
retention for review/retry; docs commit adds report/plan/status/handoff. Hosted CI/merge
pending at the time of this handoff entry; preserved unrelated local
`Docs/TokenHouse-2026-12-29.md`, untracked `hermes-backup-2026-12-26-012521-ad77c0a0.zip` and
`package-lock.json` untouched.

**Changed files / decisions.** `crates/rc-runtime/src/{file_transfers.rs,file_transfers/tests.rs}`
(dispatch reservation/useful-yield/claim retry/fairness, completion wait/cheap state,
summary/index/aggregate API, on-demand detail, combined safe persists, cheap boundary revision
check, instrumented harness and deterministic acceptance/regression tests);
`crates/rcommander/src/{model/file_transfers.rs,model/mod.rs,model/tests.rs,ui/transfer_window.rs}`
(summary refresh, revision reuse, on-demand Details, session detail retention, exception and
dismissal semantics preserved); EN/CS/AR locales both trees + `crates/rcommander/tests/i18n_keys.rs`;
`Docs/File operations/{en,cs}.md`; `Docs/COREUX4-FastSmallFiles-2027-01-02.md`;
`ImplementationPlan.md`; `ImplementationStatus.md`; `DevelopmentHandoff.md`.

**Measurements (Windows 11 release harness, warm NTFS, 1,000×4 KiB, warm-up + 3 interleaved
reps).** Baseline vs final median total: headless 9.89→6.61 s (-33.2%, 0.40→0.61 MiB/s), sync
11.81→6.56 s (-44.4%, 0.34→0.61), old poll 10.32→6.73 s, new manager 6.62 s (baseline old poll
83,000 rows/82 full loads → final manager 3,000 rows/2 full loads); direct comparable 2.67 s;
writes/commits 7,004→4,004; sync wait rows decoded 1,445,000→3,000 and lock wait 1,177→49 ms.
10,000×4 KiB final none 66.48 s/sync 66.33 s/manager 68.69 s vs baseline none 97.86 s; 64 MiB
verify off/on queue 145.6/184.5 ms vs baseline 159.4/206.3 ms; nested 1,000-file tree exact
6.45 s none / 7.13 s manager (baseline nested harness comparison skipped due fixed assertion).

**Verification.** Local gates green on final tree: fmt 0, strict Clippy 0, focused coreux4 dispatch
8/perf 5/file_transfers 70 (3 ignored)/model 135/UI 3/i18n 8, workspace 101 suites/5086 passed/
0 failed/48 ignored, all-targets 87/5063/0/48, Windows GNU cross-check 0, workspace release build
0. See report for tests/fault distinctions/limits. No real hardware, model download, paid
inference or release.

**Next recommended step.** Push/open PR, wait required hosted CI on final head, merge squash,
verify main, record CI run/squash sha in report/status/handoff, and delete only this merged branch
and disposable outputs. Remaining costs/limits are listed in the report; no further CORE.UX slice
claimed.

# 2027-01-02 — CORE.UX.3 real transfer priority and responsive controls handoff

**Original goal.** Deliver CORE.UX.3 after PR #113: close the narrow no-replace fallback safety
gap first in a separate commit, make priority drive real bounded transfer work with safe file
boundaries/queue diagnostics/fairness/planned-vs-submitted separation, and make existing controls
trustworthy (revision-safe edits, requested vs effective settings, live rate pacing, planning
cancellation, bounded waits/MCP timeout without duplicates). Keep AI optional, preserve unrelated
work and deliver through PR/CI/main with a Czech report.

**Branch / commits / integration.** Short-lived branch `feat/core-ux-3-priority-dispatch` from
`main` `181efeba` (after PR #113 squash `1672b653`): `d66d93ca` separate fallback-safety commit;
`1ea04be1` bounded dispatcher/controls/tests/locales/help/report; `ef070bd6` test-only Orders
concurrent-document event-count fix. PR [#114](https://github.com/afrowaveltd/RCommander/pull/114)
head `ef070bd67ce758e231c470d4ebd9458a86a4e4e7` passed hosted Quality gates
[run 53284360732](https://github.com/afrowaveltd/RCommander/actions/runs/53284360732)
(Linux workspace success including tests/Clippy/release; Windows authentication guard success;
optional Real SFTP, Headless UI snapshots and Windows test build skipped). Squash-merged into
`main` as `1d886a74768325f7f24e1eb15da186d736999fd7`; local `main` fetched and verified; branch
deleted locally and remotely. Preserved unrelated local `Docs/TokenHouse-2026-12-29.md`
modification and untracked `hermes-backup-2026-12-26-012521-ad77c0a0.zip` / `package-lock.json`
untouched.

**Changed files / decisions.** `crates/rc-core/src/ops.rs` (fallback hooks/identity-bound private
claims, `RateLimitControl`/`RatePacing`, requested rate option, fallback tests);
`crates/rc-runtime/src/file_transfers.rs` + `tests.rs` (dispatcher limits/resources/fairness/
yield, queue reasons, executor lease reconciliation, CAS `save_record`, cancellable planning,
bounded wait outcome, live rate wiring, acceptance/regression tests);
`crates/rcommander/src/{agent_host.rs,model/file_transfers.rs,model/tests.rs,ui/transfer_window.rs}`
(MCP timeout reporting, planning cancel/late-result stop, effective vs requested UI, queue/large
file labels); locale EN/CS/AR both trees; `crates/rcommander/tests/i18n_keys.rs`;
`Docs/File operations/{en,cs}.md`; `Docs/COREUX3-PriorityAndResponsiveControls-2027-01-02.md`;
`ImplementationPlan.md`; `crates/rc-runtime/src/orders/docs/tests.rs` (test-only event count).
Design: 2 global workers, 1 per known `vol:{volume_identity}` bottleneck, shared
`topology:unknown` fallback, priority 0–9 with created_at/id tie-break and fairness aging
(bound 18 higher-priority dispatches), priority applied only at verified file boundaries with
yield/resume without rewriting succeeded items, planned jobs never auto-start, paused/retry jobs
release slots, startup reconcile skips live-instance executor leases, live rate changes within
pacer wake/chunk, planning cancel stops enumeration/late job before copying, MCP timeout never
fails/stops/retries/duplicates.

**Observed acceptance order.** Workload 1 one-slot large multi-file + urgent/medium:
`["low1.bin","urgent.txt","medium.txt","low2.bin"]`; equal/reprioritization:
`["block.bin","c.bin","a.bin","b.bin"]`; fairness continuous urgent arrivals:
`blockfair.bin, urgent-00…urgent-16, lowfair.bin, urgent-17…urgent-29` (low at index 18 after 18
higher-priority dispatches, one urgent yielding at its boundary). Independent destinations reached
concurrent publication (max_running 2); disconnected/user-paused jobs stayed Paused until explicit
resume and resumed once; simulated crash reopen reconciled Paused/interrupted and resumed exact
bytes; MCP timeout test kept queued job discoverable/submitted and completed once after release.

**Test commands/results.** Windows 11 stable Rust, `--offline --locked`, isolated disposable
profiles: focused `coreux3_dispatch_tests` 13 passed/0 failed/1 ignored manual benchmark;
`file_transfers::tests` 57 passed/0 failed/2 ignored; `i18n_keys` 8 passed; `cargo fmt --all --
--check` exit 0; strict Clippy (`--workspace --all-targets -- -D warnings`) exit 0; workspace
tests on `1ea04be1` 101 suites / 5072 passed / 0 failed / 47 ignored; all-targets on `1ea04be1`
87 suites / 5049 passed / 0 failed / 47 ignored; Windows GNU cross-check exit 0 (2m19s); release
build exit 0 (9m22s) from identical production sources; test-only `ef070bd6` focused Orders test
passed and hosted CI green. Benchmarks: direct 64 MiB 891.3 MiB/s vs durable queue 812.2 MiB/s
(verify 640.9), 1,000×4 KiB 398 vs 83 files/s (existing durable overhead); same-volume two-job
bounded 616.4 MiB/s vs simulated legacy unbounded 817.6 MiB/s.

**Deliverables / risks / unverified.** Report, plan/status/handoff entries, updated EN/CS help,
locale keys both trees, code/tests, PR #114 merged and main verified. Known limits: volume-identity
topology inference with conservative unknown fallback; priority changes wait for the current
verified file boundary (large-file notice at ≥4 MiB); cooperative OS-call cancellation; pacer
bound does not preempt a blocking OS write; MCP/CLI priority/rate parity not exposed (MCP only
timeout reporting changed; CLI has no copy/move); fallback requires working hard links and refuses
safely when unavailable; no real USB/network hardware test, no manual GUI/RTL click-through, no
model download or release. No blockers; CORE.UX not complete.

**Next recommended step.** Owner review of PR #114/COREUX3 report, then the next dependency-ready
CORE.UX slice; keep broader CLI/MCP expansion, global parity audit, local AI diagnostics, hardware
benchmarks and WOPS separate.

# 2027-01-01 — CORE.UX.2 concurrent changes at the last operation handoff

**Goal.** Address the three focused follow-up cases after PR #112 / `ed453486`: a same-name
editor save at source cleanup must survive with both versions reported; a late destination at
publication, rollback or startup restore must survive without overwriting competitors; MCP copy
must bind its result to the exact submitted job without holding the model lock across the wait.

**Branch / commits / delivery.** Short-lived `feat/core-ux-2-concurrent-last-op` from `main`
`84d50fb0` (PR #112 merged at `ed453486`): `a02b1a25` implementation, `67bec5d9` docs,
`cd11034e` Linux Clippy `needless_return` fix; delivered as [PR #113](https://github.com/afrowaveltd/RCommander/pull/113),
hosted Quality gates [run 53222091049](https://github.com/afrowaveltd/RCommander/actions/runs/53222091049)
green on `cd11034e` (Linux workspace incl. workspace tests, strict Clippy, release; Windows
authentication guard; optional jobs skipped), squash-merged into `main` as
`1672b653abdc55c17469833777e9a32f15d10f78`, local `main` fetched and verified (tested tree plus
the unrelated concurrent `Docs/TokenHouse-2026-12-29.md` commit `44eb4fea`). Branch deleted
locally and remotely. Preserved untracked files `hermes-backup-2026-12-26-012521-ad77c0a0.zip`
and `package-lock.json` remain untouched.

**Changed files.** `crates/rc-core/src/ops.rs` (no-replace rename/restore helpers, exclusive
cleanup claim primitive and verification/restoration, deterministic barriers, shared walker
claim use, ops regression test); `crates/rc-runtime/src/file_transfers.rs` + `tests.rs` (schema
v22 `cleanup_claim_path` journal, claim reconciliation on startup/resume, destination evidence
required during source cleanup, bounded walker claim journaling, restore no-replace,
concurrency regression tests); `crates/rc-runtime/src/session_store.rs` + `mailbox/tests.rs`
(schema 22); `crates/rcommander/src/model/{file_transfers.rs,mod.rs}` (external transfer prepare/
finish helpers, test refresh-failure seam); `crates/rcommander/src/agent_host.rs` (MCP job-bound
result, model lock released during wait, four new regression tests); both EN/CS user help pages;
`Docs/COREUX2-ConcurrentLastOperation-2027-01-01.md`, plan, status, handoff.

**Key decisions.** Identity-bound claims and no-replace renames instead of check-then-delete or
check-then-rename; private claim path persisted before claiming and reconciled before any cleanup;
destination evidence rechecked after the cleanup hook and against captured counterpart identity;
restores never overwrite an occupied path and preserve competing data plus backup; MCP result is
the exact `FileTransferJob` returned by the service wait, not inferred from list order/max id;
caller owner authorization reused unchanged; AI remains optional and off in tests. New messages
reuse existing localized failure codes; no new locale keys. Limits: atomic-save editors covered,
in-place open-handle writers and platforms without no-replace support documented; hard-link
file/symlink fallback is not a single atomic unlink; directory no-replace fallback unsupported;
deterministic hooks/faults simulate crash boundaries, not real process kill/power loss/hardware.

**Verification.** Hosted CI: run `53222091049` green on final head `cd11034e` (earlier run
`53218792806` failed Linux Clippy only on a Linux-cfg `needless_return`; fixed and rerun).
Local gates on commit `a02b1a25` (Windows 11, isolated profiles, `--offline --locked`):
fmt exit 0; strict workspace all-targets clippy exit 0; workspace tests exit 0 (101 suites,
5 049 passed, 0 failed, 46 ignored); all-targets exit 0 (87 suites, 5 026 passed, 0 failed,
46 ignored); Windows GNU cross-check exit 0 (1m51s); release build exit 0 (7m17s); EN/CS/AR
locale trees byte-identical. Focused `rc-runtime file_transfers::tests` 43 passed + 1 ignored
benchmark; `rc-core --lib` 1 061 passed + 4 ignored; `agent_host::tests::mcp_` 5 passed; model
tests 133 passed in the workspace run. Deterministic hooks/faults simulate crash/restart
boundaries; no real OS kill/power loss/hardware test. Linux hosted tests exercised the real
`renameat2(RENAME_NOREPLACE)` path.

**Known risks / unverified.** No real OS process termination, power-loss or USB/network/HDD
hardware test; no new hardware benchmarks. Directory entries themselves use empty-directory
`remove_dir` (a new child fails removal and is retained) rather than the file claim primitive.
MCP still exposes the existing overwrite subset; standalone CLI copy/move and broad parity remain
separate. CORE.UX.1 review items, WOPS.1–5, remote preview transport, global parity audit and AI
memory diagnostics remain separate; CORE.UX is not complete.

**Next recommended step.** Review the focused report and hosted CI results on the final PR head,
then continue the remaining CORE.UX slices without declaring CORE.UX complete.

# 2027-01-01 — CORE.UX.2 follow-up handoff (protect the last good copy)

**Goal.** Harden the shared copy/move path against recovery and concurrency risks from the owner
follow-up order after PR #111: recover the previous destination before cleaning temporary files,
bound source cleanup to verified work, make collision decisions hold at publication, and check what
the user actually gets (responsiveness, priority, CLI/MCP parity).

**Branch / commits.** `feat/core-ux-2-followup` from `main` `f203663d`:
- `578d750b` `fix(coreux): protect last good destination and bound verified cleanup` (safety,
  schema v21, recovery/reconciliation, bounded cleanup, publication collision, async dialog
  planning, MCP copy outcome, priority documentation/test, locales, focused tests).
- `6d9d4895` docs (report, plan/status/handoff, help).
- `5fc6d6aa` `fix(coreux): resume partial verified cleanup after restart without full-tree mismatch`
  (precheck preserves existing root fingerprint guarantees while allowing verified partial resume;
  skip recovery for Succeeded items; mark published root intent).
- `3e8e2a85` `fix(coreux): use octal literal for unix test permissions` (Linux-only clippy gate).
- Delivered as PR #112; hosted Quality gates run `53204053845` on head `3e8e2a85` green (Linux
  workspace incl. fmt/tests/clippy/release and Windows authentication guard; optional jobs
  skipped); squash-merged to `main` as `ed453486`; main tree verified identical to tested head.
  Local final gates on `5fc6d6aa`/`3e8e2a85` code: workspace 101/5 034/0/46 ignored, all-targets
  87/5 011/0/46, fmt/clippy exit 0, GNU check exit 0, release exit 0.

**Changed files / new modules.** `crates/rc-core/src/ops.rs` (managed same-volume move, publication
hooks, expected target/backup flags, bounded verified walker, file state); `crates/rc-runtime/src/
file_transfers.rs` + `file_transfers/tests.rs` (recovery journal, reconciliation before cleanup,
identity-proven stage/backup handling, bounded runtime cleanup, legacy v20 handling, planning
delay seam); `crates/rc-runtime/src/session_store.rs` (schema 21 additive columns; test-only
strip helpers drop v20 transfer tables for faithful v3 migration test), `mailbox/tests.rs`;
`crates/rcommander/src/model/{file_transfers.rs,mod.rs,tests.rs}` (async F5/F6 planning),
`ui/dialogs.rs`, `agent_host.rs` (real MCP copy counters/errors); both EN/CS/AR locale trees;
`Docs/COREUX2-Followup-2027-01-01.md`, `Docs/COREUX2-2027-01-01.md`,
`Docs/File operations/{en,cs}.md`, plan/status/handoff.

**Key decisions.** Persisted publication intent and backup ownership in the existing profile
database (schema v21), not a second store; backups proved by filesystem identity/kind/length/time
and destination snapshot, never by filename; reconcile actual filesystem state before deleting any
temporary path, restore proven backup first, otherwise preserve and report; stage cleanup limited
to recorded identity; legacy v20 ambiguity reported, never guessed; bounded source cleanup removes
only verified originals with valid published counterpart and empty direct removal; collision
snapshot rechecked at publication with atomic no-clobber or explicit exclusive-create fallback;
GUI dialog plans/persists on a worker thread; priority kept as display/list ordering with the gap
documented rather than a second scheduler; MCP host copy now honest about counts/errors; six new
failure-code labels localized in both locale trees; no new grants; AI remains optional.

**Verification.** Windows 11, stable Rust 1.99, isolated profiles, `--offline --locked`:
- `cargo fmt --all --check` — exit 0; strict workspace all-targets clippy — exit 0.
- Workspace tests — 101 suites, 5 034 passed, 0 failed, 46 ignored.
- All-targets tests — 87 suites, 5 011 passed, 0 failed, 46 ignored.
- Windows GNU cross-check — exit 0 (final 14.5s; first 1m51s); release build — exit 0 (final
  6m36s; first 7m16s).
- Focused `rc-runtime file_transfers::tests` — 33 passed, 1 ignored benchmark (not rerun);
  `core_ux_acceptance` 2/2; `native_workflow` 4/4; `no_ai_file_manager` 9/9; `durable_waiting`
  7/7; `i18n_keys` 7/7; `agent_host::tests` 8/8; `model::tests` 133/133; locale trees
  byte-identical. One intermediate full run hit the existing transient `orders::docs::tests`
concurrency failure; it passed alone and the final full run was green. Hosted Linux clippy caught a
Unix-only non-octal test literal, fixed in `3e8e2a85` and rerun green.

**Known risks / unverified.** Fault-injected crash boundaries and simulated worker interruption,
not real OS kill/power loss or new hardware disconnect tests; no new hardware benchmarks; fallback
stream crash can leave a reserved partial destination reported as conflict; legacy v20 same-volume
backup candidates only reported; priority display-only; MCP supports only overwrite subset; no
standalone CLI copy/move; accepted async planning cannot be cancelled mid-enumeration (stop the
created job through the manager); no manual GUI/RTL click-through. CORE.UX.1 review items remain
visible in Docs/COREUX1-2027-01-01.md; WOPS.1–5, remote preview transport, global parity audit and
AI memory diagnostics remain separate.

**Next recommended step.** Owner review of the follow-up report, then the remaining CORE.UX slices
(real constrained dispatcher/priority or updated claim, global parity audit including CLI/MCP queue
controls, local AI memory diagnostics) rather than declaring CORE.UX complete.

# 2027-01-01 — CORE.UX.2 handoff (copy and move that survive interruptions)

**Goal.** Implement, test and deliver CORE.UX.2 from the owner order: durable resumable copy/move
usable from both panels with AI disabled; confirm and fix shared-layer safety findings; prove the
five end-to-end scenario groups; benchmark before tuning; parity/gap record; PR/CI/merge.

**Branch / commits.** `feat/core-ux-2` from `main` `966b9bd6`:
- `66dfc0b0` `fix(fileops): harden shared copy/move publication, verification and cleanup`
- `a5cd13ee` `feat(coreux): durable resumable copy and move queue with shared foreground, background and API path`
- `f91c026a` documentation commit (COREUX2 report, plan/status/handoff, File operations help)
- `7c215e3f` UI smoke test frame-stepping fix for durable background repaint requests.
- Squash-merged into `main` as `880d249d` (PR #111).

**Changed files / new modules.** `crates/rc-core/src/{ops.rs,error.rs}`;
`crates/rc-runtime/src/file_transfers.rs` + `file_transfers/tests.rs`, `lib.rs`,
`session_store.rs` (schema 20 additive tables `file_transfer_jobs`, `file_transfer_items`),
`mailbox/tests.rs`; `crates/rcommander/src/model/file_transfers.rs`, `model/{commands,dialogs,mod}.rs`,
`ui/{dialogs,transfer_window}.rs`; tests `core_ux_acceptance.rs`, `native_workflow.rs`,
`no_ai_file_manager.rs`; both EN/CS/AR locale trees; docs
`Docs/COREUX2-2027-01-01.md`, `Docs/File operations/en.md`, `ImplementationPlan.md`,
`ImplementationStatus.md`, `DevelopmentHandoff.md`.

**Key decisions.** Existing profile `session.sqlite3` and sealed JSON record/digest pattern reused
(schema v20 additive), not a second store; one shared planning/execution path for all callers;
workers off GUI thread; per-item continuation with bounded retries and explicit exception groups;
pause classification on destination loss/full space/media failure, independent jobs continue;
same-volume rename retained, copy-verify-publish-then-remove only for genuine cross-device errors;
source tree cleanup only after complete enumeration, unchanged fingerprint and verified tree
equality, skipped/failed/new children preserve source; publication marker plus persisted stage/
backup evidence recovers cleanup without recopy and reports both copies on cleanup failure;
destination identity = volume identity + directory identity; atomic revision-checked resume claim;
stale/denied cancellation refused; reviewed bulk actions never rerun successes; transfer manager
shows grouped exceptions and completed history; AI remains optional. New CLI/MCP queue commands were
not added (explicit gap for global parity audit); no new grants; WOPS/remote preview/AI memory
remain separate.

**Verification.** Windows 11, stable Rust 1.99, isolated temporary profiles, `--offline --locked`:
  - `cargo fmt --all --check` — exit 0.
  - `cargo clippy --offline --locked --workspace --all-targets -- -D warnings` — exit 0.
  - `cargo test --offline --locked --workspace` — exit 0: 101 suites, 5 015 passed, 0 failed,
    46 ignored (45 existing + 1 new ignored benchmark).
  - `cargo test --offline --locked --workspace --all-targets` — exit 0: 87 suites, 4 992 passed,
    0 failed, 46 ignored.
  - `cargo check --offline --locked --workspace --target x86_64-pc-windows-gnu` — exit 0 (1m50s).
  - `cargo build --offline --locked --workspace --release` — exit 0 (7m09s).
  - Focused: `rc-runtime file_transfers::tests` 16 passed, 1 ignored benchmark (plus 1 separate
    manual benchmark run passed); `core_ux_acceptance` 2/2; `native_workflow` 4/4;
    `no_ai_file_manager` 9/9; `i18n_keys` 7/7; both locale trees byte-identical; model
    background transfer tests 4/4; model failing-background test 1/1; existing
    `ui::transfer_window` tests pass.
  - Release GUI startup smoke: answered: process alive and Responding, title `RCommander - C:/Users/mukwano | C:/Users/mukwano`, isolated profile created `session.sqlite3`, `settings.toml`, household/recovery files; no manual button click-through performed

**Known risks / unverified.** Warm-cache benchmark numbers; many-small-file queue overhead (~2× vs
direct loop) is a recorded optimization follow-up; no buffer/concurrency tuning performed; USB
removal, network loss, HDD same-spindle and physically substituted volume were simulated via fault/
identity injection rather than real hardware; no full manual GUI click-through/RTL screenshot pass;
narrow crash window after file publication before success record surfaces collision/target-changed
review; incomplete file restarts from zero; directory enumeration retry re-plans after readable.
CORE.UX.1 review items remain in Docs/COREUX1-2027-01-01.md.

**Integration / CI.** [PR #111](https://github.com/afrowaveltd/RCommander/pull/111) final head
`7c215e3f` passed hosted Quality gates
[run 53179036375](https://github.com/afrowaveltd/RCommander/actions/runs/53179036375) (Linux
workspace success; Windows authentication guard success; optional Real SFTP, Headless UI snapshots
and Windows test build skipped as opt-in) and was squash-merged into `main` as `880d249d`.
`main` was verified at `880d249d`, `git diff feat/core-ux-2 main` was empty before deletion, and
local/remote `feat/core-ux-2` were deleted. Preserved untracked `hermes-backup-*.zip` and
`package-lock.json` remain untouched. The first hosted run `53175654251` failed on Linux only in
`ui_smoke::the_copy_dialog_runs_a_background_transfer_end_to_end` (durable background job requests
repaints past the 16-step settled harness cap); commit `7c215e3f` steps one frame per loop
iteration while busy, focused local test passed, and the clean rerun passed both required jobs.

**Next recommended step.** Owner review of the transfer manager screens and a short real-hardware
optional check (USB removal / HDD / network) if approved; then the remaining CORE.UX slices
(global parity audit including CLI/MCP queue controls, local AI memory diagnostics) rather than
declaring CORE.UX complete.

# 2027-01-01 — Workplace operations backlog and CORE.UX.1 review

[PR #110](https://github.com/afrowaveltd/RCommander/pull/110) is on main at `2e5dc09f`.
[Hosted run 53142973250](https://github.com/afrowaveltd/RCommander/actions/runs/53142973250)
passed the two required jobs on `03f78a0c` with the same tree. Scope and evidence boundaries
are in the [CORE.UX.1 review](Docs/COREUX1-2027-01-01.md). The next planned CORE.UX slice remains
durable copy/move recovery with revalidation, locked files, collisions, restart and disconnect.

**New planning only.** [Agent recovery and operating policies](Docs/Workplace/AgentRecoveryAndPolicies-2027-01-01.md) and the WOPS.1–5
entries in the plan capture the owner's agreements. Start future work with controlled-clock
lifetime tests and an independent database Task that commits after its caller resets.
Reuse the existing scheduler, events, continuation and context owners. Resolve cancellation
ordering before delegating stop, and bind preview consent to the reviewed selection and
destination before remote delivery. Do not equate computed pause decisions with scheduler
enforcement. No policy experiments, paid calls, release or implementation in this update.

# 2027-01-01 — CORE.UX.1 first slice handoff (working side by side)

**Goal.** Execute the first implementation slice of CORE.UX from
`Docs/Workplace/Orders-and-Tooling-2026-12-30.md` §CORE.UX, including the owner's remaining KIT.2
review findings, on a dedicated branch from main `3efe97c4`, with tests, docs, PR and CI.

**Branch / commits.** `feat/core-ux-1` based on `main` `3efe97c4`:
- `722a640d` `fix(kit2): bind public authorization, clear stale discovery, honest native matching and functional acceptance`
- `a3b39076` `feat(coreux): side-by-side agent activity, bidirectional shared previews and planning checkpoints` (with a small clippy follow-up to commit 1 included)

**Changed files / new modules.** `crates/rc-runtime/src/agent_activity.rs` (+ tests dir),
`agent_planning.rs` (+ tests), `preview_sharing.rs` (+ tests), `capability_workshop.rs`,
`capability_routing/tests.rs`, `toolkits/benchmark.rs` (debug removed), `toolkits/tests.rs`,
`session_store.rs` (schema 19 additive tables: agent_activity_processes, agent_activity_events,
preview_shares, agent_planning_records), `crates/rcommander/src/model/activity.rs`,
`model/preview_share.rs`, `model/mod.rs`, `model/panel_surfaces.rs` (new `Activity` and
`SharedPreview` surfaces), `model/{chatpane,workloadpane,workplacepane}.rs` (surface clearing),
`ui/activity_view.rs`, `ui/preview_share_view.rs`, `ui/preview_share_view/tests.rs`,
`ui/app.rs`, `ui/mod.rs`, `ui/viewer_window.rs`, `ui/capability_view.rs`, `tests/core_ux_acceptance.rs`,
`tests/i18n_keys.rs`, both locale trees (EN/CS/AR, byte-identical), `Docs/COREUX1-2027-01-01.md`,
`ImplementationPlan.md`, `ImplementationStatus.md`, `DevelopmentHandoff.md`.

**Key decisions.** Preview sharing reuses durable task DB/profile identity/Order authorization;
only exact selections are materialized; every disclosure rechecks revocation/order/revision/digest
and remote disclosure needs explicit authorization; denied requests transmit nothing to a
recording sink. Activity reuses durable tasks store and broker permissions; local developer
operations are fixed allowlisted read-only commands on a worker thread with bounded output; no
external console; closing a view keeps the process; permission/user-question prompts are structured
RCommander dialogs only. Planning uses runtime records bound to profile with sealed digests and
references existing ORD.3 change requests; explanations keep identical safety content across
experience levels. Copy/move recovery, global parity audit, local AI memory diagnostics and a
declared experience setting are deferred.

**Verification.** Windows 11, stable Rust 1.99, isolated temporary profiles, offline locked builds:
  - `cargo fmt --all --check` — exit 0.
  - `cargo clippy --offline --locked --workspace --all-targets -- -D warnings` — exit 0.
  - `cargo test --offline --locked --workspace` — exit 0: 101 suites, 4 990 passed, 0 failed, 45
    ignored. (One first-run failure in `orders::docs::tests::concurrent_initialization_and_concurrent_document_writes_do_not_corrupt_or_lose_changes`
    was an unrelated timing-sensitive test; it passed standalone and on the full rerun.)
  - `cargo test --offline --locked --workspace --all-targets` — exit 0: 87 suites, 4 967 passed,
    0 failed, 45 ignored.
  - Focused: `agent_planning::tests` 4/4; `preview_sharing::tests` 3/3; `ui::activity_view::tests`
    2/2 (includes a real `rustc --version` broker-approved local process, approved and denied
    paths); `ui::preview_share_view::tests` 4/4 (code lines user→agent, image crop agent→user,
    image crop user→agent, stale source rejection, remote pre-disclosure summary); `model::panel_surfaces::tests`
    5/5; `i18n_keys` 7/7; `core_ux_acceptance` 1/1 (side-by-side scenario, two-customer order
    isolation, revision replay, denial recording sink).
  - Benchmark: `kit2_benchmark_separates_available_coverage_from_unavailable_capability_identification`
    passed; existing baseline metrics preserved (exact binding 2/1.0, family coverage 0.9167).
  - Localization: EN/CS/AR locale trees byte-identical (cmp), 126 keys added per tree.
  - Release build: `cargo build --offline --locked --workspace --release` — exit 0 (7m12s full
    workspace build; final incremental rcommander rebuild after the last UI poll addition 5m35s).
  - Native GUI launch smoke (release binary, isolated `RCOMMANDER_CONFIG_DIR` temporary profile):
    process alive and responding, main window title `RCommander - C:/Users/mukwano | C:/Users/mukwano`,
    isolated profile created (`session.sqlite3`, `settings.toml`, household files). No manual
    click-through was performed; the real GUI action dispatchers/model methods are exercised by
    automated tests, and the actual local process path (`rustc --version`) is exercised by
    `ui::activity_view::tests` and `core_ux_acceptance`.
  - Windows GNU cross-check (`cargo check --offline --locked --workspace --target
    x86_64-pc-windows-gnu`): exit 0 (1m58s).

**Hosted CI.** First PR #110 run `53136794704` on head `270e0af7`: Windows authentication guard
passed; Linux workspace passed format, auth guard, model/tool contracts, workspace tests and
clippy, then hit its 50-minute job timeout during the release build step (the growing workspace
gates measured ~52 minutes on the PR runner). A separate CI-only commit raises the Linux job
timeout to 70 minutes and the Windows job timeout to 75 minutes without weakening any gate; the
final green run is recorded in the merge note.

**Risks / unverified.** Production remote preview transport is not implemented (validated/denied
with recording sink only); UI verified by automated dispatcher/model tests, acceptance integration
test and app launch smoke rather than a full manual click-through; activity/preview/planning
services have no CLI/MCP adapters yet; experience-level explanation adapter has no declared user
setting yet. No release, paid inference, model downloads or external publication.

# 2027-01-01 — KIT.2 follow-up handoff (production selection, Workshop workflow, honest discovery, lexicon and UI)

**Goal.** Address the owner's focused KIT.2 follow-up on production toolkit selection, the native
Workshop workflow, honest missing-capability resolution, functional Workshop acceptance, local
lexicon correctness and Workplace usability/localization, delivering via a dedicated feature
branch and PR with hosted quality gates. Branch `fix/kit2-followup` from `main` `7ff79033`;
unrelated `hermes-backup-2026-12-26-012521-ad77c0a0.zip` and `package-lock.json` preserved and not
committed.

**Changed files.** `crates/rc-runtime/src/capability_routing.rs` (+lexicon tokens/coverage),
`crates/rc-runtime/src/capability_workshop.rs` (structured discovery, scope-digest consent,
functional acceptance, manual review, registration/workshop validation, Model catalogue records),
`crates/rc-runtime/src/capability_routing/tests.rs`,
`crates/rc-runtime/src/toolkits/tests.rs` (late-catalogue benchmark case),
`crates/rcommander/src/model/capability.rs` (dispatcher/selection/budget/stale results/tests),
`crates/rcommander/src/ui/capability_view.rs` (selectable rows, distinct labels/help, dispatcher
and tests), `crates/rcommander/src/model/toolchat.rs` (complete-catalogue selection before limits),
`crates/rcommander/src/model/toolchat_native_tests.rs` (early/middle/late/overlap/pin/unavailable/
denied production request tests), `crates/rcommander/src/model/toolkits.rs` (registered records in
KIT.1 catalogue), `crates/rcommander/src/capability_cli.rs` (consent digest lookup), locale trees
(both copies), `Docs/KIT2-Followup-2027-01-01.md` (new), `Docs/CapabilityRouting-KIT2-2026-12-31.md`,
`ImplementationPlan.md`, `ImplementationStatus.md`, `DevelopmentHandoff.md`.

**Key decisions.** Selection is over the complete eligible catalogue before `MAX_OFFERED_TOOLS`
(no-toolkit behavior unchanged); consent is bound to `workshop_scope_digest` and re-checked at
approval; disable/remove require a visible registration matching the selected workshop; discovery
never claims an unperformed source; functional acceptance uses independent expected outputs and
flags non-machine-checkable criteria for manual review; lexicon reports coverage separately from
successful provider execution; budget input distinguishes blank/zero/invalid without silently
dropping constraints.

**Verification.** Windows 11, stable Rust 1.99: `cargo fmt --all --check` exit 0;
`cargo clippy --offline --workspace --all-targets -- -D warnings` exit 0; `cargo test --offline
--workspace` exit 0 (100 suites, 4 966 passed, 0 failed, 45 ignored); `cargo test --offline
--workspace --all-targets` exit 0 (86 suites, 4 943 passed, 0 failed, 45 ignored); Windows GNU
cross-check exit 0; release build exit 0 (8m01s); focused tests capability_routing 14/14,
toolkits 8/8, model capability 4/4, UI dispatcher 1/1, i18n_keys 7/7, capability_cli 1/1, late
production selection 1/1, provider measurement 1/1. Benchmark fresh report: exact binding 2/1.0,
family coverage 0.9167, complete multi 0.5, incorrect effect classes 0, clarification 1/1.0, mean
latency 1,127 µs. Late selection 100/500/995 explicit, 4,098/3,582/3,432 µs. GUI launch smoke:
alive, title `RCommander - …`, isolated profile created; no manual click-through.

**Known risks / unverified.** Lexicon remains limited (not MT); Argos/LibreTranslate/AfuTrans/
colleague not integrated; plugin/MCP/app/integration/open-source inventories are honestly
reported as not configured/not checked; workshop code remains built-in declarative transforms;
UI automated dispatcher coverage plus launch smoke only, not full manual GUI session; Laya/Tev1
not run; no release, no CORE.UX. Hosted CI and merge: PR #109 passed Quality gates run 53070135944 on head `7ef40ccc`
(Linux workspace and Windows authentication guard success; optional SFTP, snapshots and Windows
test-build skipped as opt-in); squash-merged into main at `90280304`; feature branch cleaned up.


# 2026-12-31 — Milestone KIT.2 handoff (Capability routing, responsible fallback and missing-tool commissioning)

**Goal.** Add deterministic provider-neutral capability routing and privacy-preserving fallback
on top of KIT.1 toolkits, close the focused KIT.1 integration review findings, resolve missing
capabilities through existing solutions or reviewed acquisition offers, and enable consent-gated
Workshop Tasks with verified registration/redistribution without a second registry, broker,
permission engine, scheduler or task database. Branch `feat/kit2-capability-routing` from `main`
`b29dd066`; unrelated untracked `hermes-backup-2026-12-26-012521-ad77c0a0.zip` and
`package-lock.json` preserved and not committed.

**Changed files.** New: `crates/rc-runtime/src/capability_routing.rs`,
`crates/rc-runtime/src/capability_routing/tests.rs`, `crates/rc-runtime/src/capability_workshop.rs`,
`crates/rcommander/src/capability_cli.rs`, `crates/rcommander/src/model/capability.rs`,
`crates/rcommander/src/ui/capability_view.rs`, `crates/rcommander/tests/capability_cli.rs`,
`Docs/CapabilityRouting-KIT2-2026-12-31.md`. Modified: KIT.1 toolkit runtime/benchmark/tests/
UI/model, `external_sessions.rs`/tests (Capability task type, `capability_request`, Order scope
verification for toolkit and capability), `session_store.rs` (schema v18 capability tables and
metrics columns), `mailbox/tests.rs` (v18 assertion), `acquisition.rs` (PhotoCraft image edit
offer), `external_mcp.rs`, `main.rs`/`lib.rs`, toolchat production context integration,
`toolchat_native_tests.rs` measurement test, locale trees, and associated docs.

**Decisions.** Capability providers are adapters; routing checks eligibility before ranking and
executes only via the existing broker with receipt-backed accounting. Private/local-only input
never escalates to remote; fallback is a fresh constraint-checked route; uncertain outcomes stop
without blind retries. Workshop creation is consent-gated and only declared read-only transforms
are executed; artifacts are digest-verified and approval binds the exact reviewed artifact;
public distribution is explicit metadata only and never external publication.

**Verification.** Windows 11, stable Rust 1.99, isolated temporary profiles: `cargo fmt --all --check` exit 0; `cargo clippy --offline --locked --workspace --all-targets -- -D warnings` exit 0; `cargo test --offline --locked --workspace` exit 0 (100 suites, 4 956 passed, 0 failed, 45 ignored, including doc tests); `cargo test --offline --workspace --all-targets` exit 0 (86 suites, 4 933 passed, 0 failed, 45 ignored); Windows GNU cross-check `cargo check --offline --locked --workspace --all-targets --target x86_64-pc-windows-gnu` exit 0; `cargo build --offline --locked --workspace --release` exit 0 (8m33s). Focused on final tree: capability_routing 11/11, toolkits 7/7, external capability task 1/1, capability_cli 1/1, i18n_keys 7/7, migration 1/1; provider-request measurement test passed (baseline 16 505 B / ~4 127 tokens; empty 3 143 B / ~786; five selected 6 018 B / ~1 505; eight selected 7 743 B / ~1 936).

**Known risks / unverified.** Built-in translation is a bounded lexicon (quality null, not a
general MT engine); Argos/LibreTranslate/AfuTrans/colleague integrations are not installed or
integrated; public distribution is profile-local only; no Laya/Tev1 measurements, no paid/cloud
inference, no release publish. Workspace UI has compile/localization coverage; no new pixel
snapshot or manual GUI session. Hosted CI: PR #108 passed Quality gates run 53054573542 on head `d91fde14` (Linux workspace and
Windows authentication guard success; optional real SFTP, snapshots and Windows test-build skipped
as opt-in); squash-merged at `d76e3621`. Earlier failures/timeouts, the ORD.2 test scheduling race
fix and the job-timeout extension (50/60 minutes) are recorded in ImplementationStatus.md.

**Next recommended step.** Owner review of the Workplace Capability panel and localization,
then the owner's next approved Token House slice; do not begin CORE.UX or publish a release
without explicit direction.

# 2026-12-31 — Milestone KIT.1 handoff (Activity toolkits, on-demand tool discovery and task-based preparation)

**Goal.** Let an authorized resident or external agent request tools once through an ordinary
typed durable Task ("Please prepare filesystem, Git and Rust development tools for this project")
and receive a compact activity toolkit appropriate to its current activity; keep the complete
installed catalogue discoverable without permanently injecting all schemas; work deterministically
without an inference provider; preserve existing broker/permission/task/Order contracts. Branch
`feat/kit1-toolkits` from `main` `28433258`; unrelated untracked
`hermes-backup-2026-12-26-012521-ad77c0a0.zip` and `package-lock.json` preserved and not committed.

**Branch/commits.** Feature branch `feat/kit1-toolkits` from `main` `28433258`: commit `6864f7ed`
"feat(kit1): add activity toolkits, on-demand discovery and task-based preparation" (37 files,
+10 646/−122) and commit `71cd3dfc` "fix(kit1): satisfy needless_bool clippy in no-action
detection"; PR [#107](https://github.com/afrowaveltd/RCommander/pull/107); hosted **Quality gates**
run `52998894833` success on `71cd3dfc` (Linux workspace including strict clippy/tests/release and
Windows authentication guard success; optional SFTP/UI snapshots/Windows test build skipped);
merged fast-forward into `main` at `71cd3dfc`; branch deleted locally and remotely; documentation
record commit follows.

**Changed files.** New: `crates/rc-runtime/src/toolkits/{mod.rs,service.rs,benchmark.rs,tests.rs}`,
`crates/rcommander/src/toolkit_cli.rs`, `crates/rcommander/src/model/toolkits.rs`,
`crates/rcommander/src/ui/toolkit_view.rs`, `crates/rcommander/tests/toolkit_cli.rs`,
`Docs/Toolkits-KIT1-2026-12-31.md`. Modified:
`crates/rc-runtime/src/session_store.rs` (schema v17 toolkit tables/indexes),
`crates/rc-runtime/src/lib.rs`, `crates/rc-runtime/src/external_sessions.rs` (toolkit task type,
typed request/payload, preflight/executor, compact handshake description),
`crates/rc-runtime/src/external_sessions/tests.rs` (SubmitExternalTaskRequest fixture field),
`crates/rc-runtime/src/mailbox/tests.rs` (schema v17 assertion),
`crates/rc-runtime/Cargo.toml` (rc-agent dependency for file-manager catalogue descriptors),
`crates/rc-agent/src/server.rs` (`catalogue_descriptors` extracting the existing 29-tool
file-manager catalogue without changing tools/schemas), `crates/rcommander/src/{lib.rs,main.rs}`,
`crates/rcommander/src/external_mcp.rs` (`toolkit_request` parsing for `rc_task_submit`),
`crates/rcommander/src/model/mod.rs`, `crates/rcommander/src/ui/{mod.rs,workplace_view.rs}`,
`crates/rcommander/tests/{external_sessions_mcp.rs,i18n_keys.rs,durable_workplace.rs}` fixture
fields, both locale trees EN/CS/AR (byte-identical), `Docs/Workplace/*`,
`Docs/ExternalSessions-2E5-2026-12-28.md`, `ImplementationPlan.md`, `ImplementationStatus.md`,
this file. `Cargo.lock` updated only with the `rc-agent` dependency edge for `rc-runtime`.

**Decisions.** Toolkits are scoped selection state over the existing catalogue, never a permission
authority, broker or executor. State is persisted in the existing profile session DB (schema v17),
keyed by profile/principal/session/workspace/project/Order+assignment revision/activity+revision;
pins are per principal, presets private, current activity per scope. Every read/write revalidates
catalogue revision/availability/authorization; stale bindings prune on access/restart; revoked
permissions make pinned/prepared tools Unauthorized/refuse Use. Recommendations are deterministic,
bounded (default 4, max 5, TTL 900 s), optional and discarded on activity revision/catalogue
change; accepted selection retains chosen tool, drops siblings, preserves pins/explicit/other
toolkits; metrics track offered/selected/used/missed/expired/rejected separately. Context rendering
keeps a permanent discovery hint, omits schemas by default, bounds tools/schema/token budget and
exposes a stable fingerprint. External task toolkit preflight and executor re-check session
state/permission/task-type; a revoked session fails with zero state change; a cancelled task does
not consume a recommendation batch; no polling loop or inference. Catalogue inventory is built
from actual sources only (30 external ops, 29 separate file-manager MCP descriptors, native
records, actual DeveloperTools project binding, configured MCP records when supplied); missing
Rust/Git/translation capabilities are reported honestly. Native UI/CLI/MCP/EN-CS-AR integration
uses existing translation and theme infrastructure; Arabic RTL preserved.

**Verification.** Local Windows 11 (`--locked --offline` unless noted):
`cargo fmt --all --check` exit 0; `cargo clippy --locked --offline --workspace --all-targets -- -D
warnings` exit 0; `cargo test --locked --offline --workspace --no-fail-fast` 99 suites / 4 939
passed / 0 failed / 45 ignored (before one final localization parity test addition);
`cargo test --locked --offline --workspace --all-targets --no-fail-fast` 85 suites / 4 917 passed /
0 failed / 45 ignored on final tree including that test; focused `toolkits::tests` 6/6,
`toolkit_cli` 1/1, `i18n_keys` 6/6, `external_sessions` 13/13, `external_sessions_mcp` 13/13;
GNU cross-check exit 0 (full cold 133 s; final tree incremental 13 s; cross-check only); release build exit 0 on final tree (361 s, Cargo 6m01s); locale trees byte-identical.
Benchmark measured deterministic baseline (held-out 13 intents; actual+developer 68 / synthetic 100
/ synthetic 1 000): Top-1 0.889, Top-3/Top-5 1.000, abstention 1.000, incorrect recs 0, missed 0,
inference 0, cache reusable, activity-switch/parallel-Order isolation true; context 56 819 B /
14 205 est. tokens full vs 1 627 B / 407 est. tokens provider fragment (68 entries) and 460 308 B /
115 077 est. tokens full vs 1 628 B / 407 provider (1 000 synthetic); Laya/Tev1 unavailable and
not measured, no downloads. Hosted CI: first PR #107 Linux clippy failed on `clippy::needless_bool` (`is_no_action_text`, clippy 1.101 vs local 1.99); fixed in `71cd3dfc` by returning the boolean expression directly, local focused tests/clippy/GNU/release revalidated; **Quality gates** run `52998894833` success on `71cd3dfc`. ORD.3 documentation CI run
`52978247531` on `28433258` recorded success.

**Known risks/limitations.** No Laya/Tev1/paid inference measurements; deterministic parser asks
clarification for ambiguous wording; benchmark latency includes local SQLite persistence in a
debug test profile and RSS was not instrumented; external session toolkit catalogue does not
automatically include owner-local plugin/MCP tools unless supplied; native UI project path binds
DeveloperTools only when a real project is supplied; no KIT.2, installation/manufacturing,
billing/rewards, federation, CORE.UX or release. See `Docs/Toolkits-KIT1-2026-12-31.md` for
inventory, context measurements, benchmark methodology/results and test matrix.

**Next step.** Recommended next milestone: KIT.2 (capability routing and commissioning missing
tools), after owner review of the KIT.1 UI/localization and optional local Laya/Tev1 benchmark
adapters. KIT.1 complete; no release published; KIT.2 and CORE.UX not started.

---

# 2026-12-31 — Milestone ORD.3 handoff (Collaborative interventions, impact analysis and revision-aware execution)

**Goal.** Make assignment interventions collaborative, durable and safe: every intervention is a
sequenced Order event with durable delivery cursors distinct from acknowledgement; authorized
change requests carry checkpoints, completed-work-first impact analysis, safe task fencing and an
enforced adaptation gate (tests before adaptation, compatibility/migration validation,
revision-specific verification) before dependent work resumes; evidence and artifacts retain
origin assignment/task provenance; ORD.2 managed projections document current and historical
state; equivalent Workplace UI, owner CLI and MCP operations. Branch `feat/ord3-interventions`
from integrated `main` `6e33b578`; unrelated untracked `hermes-backup-2026-12-26-012521-ad77c0a0.zip`
and `package-lock.json` preserved and not committed.

**Branch/commits.** Branch `feat/ord3-interventions` (from `main` `6e33b578`), commit
`c1df37db` (ORD.3 runtime interventions/change/impact/adaptation/provenance, schema v16, MCP
`rc_order` actions, owner CLI, Workplace UI, locales, acceptance/additional tests and
documentation; 30 files, +10 940/−367); PR [#106](https://github.com/afrowaveltd/RCommander/pull/106),
hosted **Quality gates** run `52972201969` success on `c1df37db` (Linux workspace and Windows
authentication guard success; optional SFTP/UI snapshots/Windows test build jobs skipped),
merged fast-forward into `main` at `c1df37db`; branch `feat/ord3-interventions` deleted locally
and on the remote. Documentation record commit on `main` follows. ORD.2 post-merge
documentation record `6e33b578` and its successful post-merge **Quality gates** run
`52950755400` recorded; obsolete pending-merge wording corrected.

**Changed files.** New: `crates/rc-runtime/src/orders/interventions.rs`,
`crates/rc-runtime/src/orders/ord3_tests.rs`, `crates/rcommander/tests/orders_ord3_cli.rs`,
`Docs/Orders-ORD3-2026-12-31.md`. Modified: `crates/rc-runtime/src/orders/{mod.rs,artifacts.rs,tasks.rs,docs/render.rs}`
(intervention/delivery/change/impact/adaptation/provenance/attribution and projections),
`crates/rc-runtime/src/session_store.rs` (schema v16 additive tables),
`crates/rc-runtime/src/mailbox/tests.rs` (schema assertion v16), `crates/rc-runtime/src/external_sessions.rs`
(`rc_order` ORD.3 actions/schema/description), `crates/rcommander/src/{external_mcp.rs,orders_cli.rs,model/orders.rs,ui/orders_view.rs}`,
`crates/rcommander/tests/external_sessions_mcp.rs`, `locales/{en,cs,ar}.toml` and
`crates/rc-i18n/locales/{en,cs,ar}.toml` (byte-identical), `Docs/Workplace/*`, `Docs/ExternalSessions-2E5-2026-12-28.md`,
`ImplementationPlan.md`, `ImplementationStatus.md`, `Docs/Orders-ORD2-2026-12-31.md` (ORD.2
post-merge CI wording), this file.

**Validation.** Local Windows 11 validation: `cargo fmt --all --check` exit 0; strict workspace clippy exit 0; workspace tests **98 suites / 4 931 passed / 0 failed / 45 ignored**; all-targets **84 suites / 4 908 passed / 0 failed / 45 ignored**; Windows GNU cross-check exit 0 (2m00s, cross-check only); release build exit 0 (6m37s); focused ORD.3 runtime 12/12, docs 9/9, ORD.1 5/5, household 18/18, model 3/3, UI 1/1, i18n 5/5, CLI 1/1, docs CLI 1/1, ORD.3 CLI 1/1, external MCP 12/12; locale trees byte-identical. Hosted CI: PR #106 run `52972201969` success on `c1df37db`; merged fast-forward into `main` at `c1df37db`; branch deleted locally and remotely. See `ImplementationStatus.md` and
`Docs/Orders-ORD3-2026-12-31.md` for the recorded matrix and known limitations.

**Deliverables.** Runtime intervention/change/impact/adaptation/evidence contracts and schema
v16; Workplace UI panels; owner CLI commands; MCP actions; ORD.2 document projections; mandatory
acceptance scenario and additional ORD.3 tests; documentation and status/handoff records.

**Known risks/limitations.** Acceptance uses isolated simulated-backend fixtures (SQLite +
simulated PostgreSQL), explicitly not a production PostgreSQL migration; impact analysis is
deterministic term/scope matching with explicit `unknown`, no fabricated estimates/confidence or
semantic planning; bounded whole-document Workplace editor; no paid inference/automatic
inference/memory ingestion; no KIT/CORE.UX/release.

**Next step.** Recommended next milestone: KIT.1 (order tools as ordinary Tasks). ORD.3 is complete; no release published; KIT.1–2 and CORE.UX were not started.

---

# 2026-12-31 — Milestone ORD.2 handoff (Standard Order documents, templates and durable documentation)

**Goal.** Make every Order a durable, transparent and transferable workspace independent of
conversation/model/provider/session/context: versioned standard Markdown documents projected from
authoritative structured state, idempotent initialization, explicit conflict reconciliation and
override recovery, structured questions/blockers, concise handover, MCP `rc_order` and owner CLI
operations, native Workplace document/issue UI with EN/CS/AR localization, and export/restart
coverage. Branch `feat/ord2-documents` from integrated `main` (`a7245cbd`); unrelated untracked
`hermes-backup-2026-12-26-012521-ad77c0a0.zip` and `package-lock.json` preserved and not committed.

**Branch/commits.** Branch `feat/ord2-documents` (from integrated `main` `a7245cbd`), commit `fc33229b` (ORD.2 runtime documents/issues, schema v15, MCP `rc_order` actions, owner CLI, Workplace UI, locales, acceptance tests and documentation); PR [#105](https://github.com/afrowaveltd/RCommander/pull/105), hosted **Quality gates** run `52944800173` success on `fc33229b` (Linux workspace and Windows authentication guard success; optional SFTP/UI snapshots/Windows test build jobs skipped; Wallet regressions not path-triggered), merged fast-forward into `main` at `fc33229b`; branch `feat/ord2-documents` deleted locally and on the remote. Documentation record commit `6e33b578` pushed to `main`; its post-merge **Quality gates** run `52950755400` succeeded on `6e33b578` (Linux workspace and Windows authentication guard success; optional SFTP/UI snapshots/Windows test build jobs skipped).

**Changed files.** New: `crates/rc-runtime/src/orders/docs/{mod.rs,markdown.rs,render.rs,tests.rs}`,
`crates/rc-runtime/src/orders/issues.rs`, `crates/rcommander/tests/orders_docs_cli.rs`,
`Docs/Orders-ORD2-2026-12-31.md`. Modified: `crates/rc-runtime/src/orders/{mod.rs,artifacts.rs,tasks.rs,tests.rs}`
(auto-sync hooks, event assertions, document test helpers), `crates/rc-runtime/src/session_store.rs`
(schema v15 `order_documents`), `crates/rc-runtime/src/mailbox/tests.rs` (schema assertion),
`crates/rc-runtime/src/external_sessions.rs` (`rc_order` schema/description for document/issue
actions), `crates/rcommander/src/{external_mcp.rs,orders_cli.rs,model/orders.rs,ui/orders_view.rs}`,
`crates/rcommander/tests/{external_sessions_mcp.rs,i18n_keys.rs}`, `locales/{en,cs,ar}.toml` and
`crates/rc-i18n/locales/{en,cs,ar}.toml` (byte-identical), `Docs/Workplace/*`, `Docs/ExternalSessions-2E5-2026-12-28.md`,
`ImplementationPlan.md`, `ImplementationStatus.md`, this file.

**Validation.** Local Windows 11 validation (2026-12-31): `cargo fmt --all --check` exit 0; clippy `--locked --offline --workspace --all-targets -- -D warnings` exit 0; workspace tests 97 suites / 4 916 passed / 0 failed / 45 ignored; all-targets 83 suites / 4 893 passed / 0 failed / 45 ignored; `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` exit 0 (cross-check only; the first `--offline` attempt needed the missing `windows_x86_64_gnu` std crate fetched with an unchanged `Cargo.lock`); release build exit 0 (5m 46s). Focused runs: `rc-runtime orders::docs::tests` 9/9, `orders::tests` 5/5, `household::tests` 18/18; `rcommander model::orders::tests` 2/2, `ui::orders_view::tests` 1/1, `i18n_keys` 5/5, `orders_cli` 1/1, `orders_docs_cli` 1/1, `external_sessions_mcp` order tests 2/2; locale trees byte-identical. See `ImplementationStatus.md` for the recorded matrix. Hosted CI: PR #105 run `52944800173` success on `fc33229b`; optional SFTP/UI snapshots/Windows artifact jobs skipped; merged fast-forward into `main`.

**Known risks/limitations.** See `Docs/Orders-ORD2-2026-12-31.md` §6 and `ImplementationStatus.md`.
Orders remain excluded from household packages; no release published; hosted CI optional jobs
(SFTP/UI snapshots/Windows artifact) not triggered.

**Next step (superseded).** ORD.2 was merged and its post-merge CI recorded; the next milestone is
ORD.3 (collaborative interventions, impact analysis and revision-aware execution) on this
document/issue foundation. KIT.1–2 and CORE.UX remain planned.

---

# 2026-12-30 — Milestone ORD.1 handoff (Transparent shared Order workspace)

**Goal.** Introduce the first production-usable shared Order domain as a coordination and
visibility layer over existing durable Tasks, events, identity/permissions, external sessions,
storage and migration mechanisms: persistent sealed orders with revisioned assignments,
participants/capabilities, per-order shared drawers with revision-aware artifacts and stale-aware
comments, decisions, verification evidence, checkpoints/handoff/takeover, replayable authorized
events, scoped export, and coherent Rust/MCP/owner-CLI/Workplace-UI surfaces with EN/CS/AR
localization. Step 0: verified AM.5/AM.6 PR #103 **Quality gates** run `52834367950` succeeded and
AM.5/AM.6 was integrated into `main` (head at session start `68f00274`); working branch
`feat/ord1-orders` was created from integrated `main`. Unrelated untracked
`hermes-backup-2026-12-26-012521-ad77c0a0.zip` and `package-lock.json` were preserved and not
committed.

**Branch/commits.** Branch `feat/ord1-orders` (from integrated `main` `68f00274`), commit
`5397a20b` (ORD.1 runtime domain, schema v14, MCP `rc_order`, owner CLI, Workplace UI, locales,
acceptance tests and documentation); PR [#104](https://github.com/afrowaveltd/RCommander/pull/104),
hosted **Quality gates** run `52855106968` success on `afb4dec6` (Linux workspace and Windows
authentication guard success; optional SFTP/UI snapshots/Windows artifact jobs and path-filtered
Wallet regressions not triggered), merged fast-forward into `main` at `afb4dec6`; branch
`feat/ord1-orders` deleted locally and on the remote. Documentation:
`Docs/Orders-ORD1-2026-12-30.md` (new), `ImplementationPlan.md`, `ImplementationStatus.md`,
`Docs/Workplace/Orders-and-Tooling-2026-12-30.md`, `Docs/Workplace/README.md`,
`Docs/ExternalSessions-2E5-2026-12-28.md`, `Docs/TokenHouseFutureArchitecture-2026-12-30.md`,
`Docs/AgentPermissionsAndRecovery-2026-12-27.md`, this file.

**Changed files.**
- New: `crates/rc-runtime/src/orders/{mod.rs,artifacts.rs,tasks.rs,tests.rs}`;
  `crates/rcommander/src/orders_cli.rs`, `crates/rcommander/src/model/orders.rs`,
  `crates/rcommander/src/ui/orders_view.rs`, `crates/rcommander/tests/orders_cli.rs`,
  `Docs/Orders-ORD1-2026-12-30.md`.
- Modified: `crates/rc-runtime/src/session_store.rs` (schema v14 order tables),
  `crates/rc-runtime/src/lib.rs`, `crates/rc-runtime/src/mailbox/tests.rs` (schema 14),
  `crates/rc-runtime/src/household/mod.rs` (exclusions wording; orders remain outside household
  packages), `crates/rc-runtime/src/external_sessions.rs` (`rc_order` operation/permissions/schema),
  `crates/rc-core/src/agent_tools.rs` (3 order permissions; 34 total / 33 grantable / 26
  external-grantable), `crates/rcommander/src/{lib.rs,main.rs,external_mcp.rs}`
  (`rc_order` dispatch/30 tools, CLI entry/help), `crates/rcommander/src/model/{mod.rs,workplace.rs}`
  (`OrderUiState`, `WorkplaceSelection::Order`, refresh wiring), `crates/rcommander/src/ui/{mod.rs,workplace_view.rs,orders_view.rs}`
  (Workplace Orders strip/detail), `crates/rcommander/tests/external_sessions_mcp.rs` (30 tools,
  separate-process order test), EN/CS/AR locales in both byte-identical trees (78 order keys + 6
  permission keys), documentation updates listed above.

**Decisions.**
- One typed `OrderService`; SQLite adapter over the existing session DB (schema v14; additive,
  digest-sealed, revisioned records, atomic transactions). No second task/permission engine,
  scheduler, messaging store or parallel database. Tasks are ordinary `DurableTaskRecord`s linked
  by `order_tasks` with assignment revision; standalone tasks remain untouched.
- Order identity `ord:<hex>`; owner CLI is trusted local admin, external actors only the active
  authenticated external-session logical identity; order visibility checked at every retrieval/
  mutation boundary before serialization. Unauthorized principals get `order_not_found` with no
  order content. Order content is `data_only` and never grants permissions.
- Shared drawer is separate under `<config>/orders/ord_<hex>/{drawer,objects}`: safe relative
  paths, atomic working-copy materialization, content-addressed immutable revisions, 512 KiB UTF-8
  text bound, optimistic `expected_revision` conflict detection (`order_artifact_conflict`) with no
  silent overwrite, working-copy repair from committed object, stale comments preserved with
  attribution and `current/artifact_changed/line_changed/artifact_missing/unanchored` status.
- Lifecycle `created/active/paused/completed/cancelled`; business outcome distinct from
  cancellation and from technical failure records/events (`technical_failure` never cancels).
  Assignment change requests preserve original assignment and revisions; requester/manager
  accepts (new revision) or rejects; stale expected order revision refused.
- Events are append-only sealed `order_events` with monotonic per-DB `seq`, bounded replay
  (`after_seq`/`limit ≤ 200`), `next_cursor`/`has_more`, per-participant acknowledgement; no
  agent polling requirement and no `tools.status`; stable authorized event contract ready for a
  future optional animated view (not built).
- Orders are workplace data, excluded from residential household packages. Household exclusions
  updated; no change to memory tables or residential privacy.
- MCP `rc_order` uses 3 permissions (`external.orders.observe/participate/manage`), action-scoped
  with identity from authenticated session; no requester impersonation or owner override.
- UI is an owner-admin technical Workplace section: list/create/refresh, detail (assignment and
  revision history, change accept/reject, participants invite/remove, drawer artifact read/edit,
  comments/decisions, task submit/list, lifecycle/checkpoint/handoff/takeover, export preview,
  event timeline); EN/CS/AR + RTL keys added in both trees.
- Additional planning only (no ORD.1 implementation): resident individuality without modifying
  underlying model weights (model identity/fingerprint/quantization/engine/chat template/sampling/
  seed/effective instructions/SOUL/context/memory/social/tools/time/provider factors, known vs
  configurable vs observable vs unknown), shared weights with independent histories, voluntary
  privacy-preserving experiments, long-term model preservation manifests and distinct restoration/
  migration/cloning concepts, optional household hardware chronicle. Recorded in
  `Docs/TokenHouseFutureArchitecture-2026-12-30.md` and `ImplementationPlan.md`.

**Tests and validation (local Windows 11, 2026-12-30; `--locked --offline`, `RCOMMANDER_CONFIG_DIR` unset).**
- Focused: `rc-runtime orders::tests` 5/5; `rc-runtime household::tests` 18/18 (schema v14
  upgrade compatibility); `rc-runtime external_sessions` 13/13; `rc-core agent_tools` 9/9;
  `rc-i18n` 10 passed; `rcommander model::orders::tests` 1/1; `ui::orders_view::tests` 1/1;
  `external_sessions_mcp separate_process_order_workspace...` 1/1; `orders_cli` 1/1.
- `cargo fmt --all --check` — exit 0.
- `cargo test --locked --offline --workspace --no-fail-fast` — 96 suites, 4 904 passed, 0 failed,
  45 ignored (exit 0).
- `cargo test --locked --offline --workspace --all-targets --no-fail-fast` — first run: 82 suites,
  4 880 passed, **1 failed**, 45 ignored: existing unrelated timing test
  `rcommander::model::hf_scenario::library_moved_to_a_new_path_is_reattached_and_resumed_without_rewriting_it`
  timed out under parallel load. Isolated rerun passed (1/1); full second run: 82 suites, 4 881
  passed, 0 failed, 45 ignored (exit 0). Both runs recorded honestly.
- `cargo clippy --locked --offline --workspace --all-targets -- -D warnings` — exit 0.
- `cargo build --locked --offline --workspace --release` — exit 0 (6m 24s).
- WSL Debian focused validation (same revision `5397a20b`, `--locked --offline`, exit 0):
  `rc-runtime orders::tests` 5/5, `rc-runtime household::tests` 18/18,
  `rcommander model::orders::tests` 1/1, `ui::orders_view::tests` 1/1, `orders_cli` 1/1,
  `external_sessions_mcp separate_process_order_workspace...` 1/1.

**Deliverables / limitations.** Implemented as above; `Docs/Orders-ORD1-2026-12-30.md` records
coverage and deferred work (ORD.2/ORD.3/KIT/CORE.UX not implemented; binary artifacts, full UI
change-request composer, billing, animated visualization deferred; UI owner-admin technical view;
orders outside household packages). No release published. Local Ollama validation not performed
(optional; no inference/private profile accessed).

**Next recommended step.** After hosted PR checks pass, integrate `feat/ord1-orders` into `main`,
delete the branch, record the hosted CI/merge evidence, then proceed to ORD.2 standard order
documents/templates (idempotent creation, shared revision history, Markdown/structured sync).

---

# 2026-12-30 — Milestone AM.5 / AM.6 handoff (Personal Memory, Chronicle and Memory Album)

**Goal.** Give Token House inhabitants the foundations of their own autobiographical memory,
following the owner's principle that we provide capabilities and residents decide how, when and
whether to use them: a typed storage-independent memory service with explicit adapters (bundled
SQLite first), AM.6 Personal Chronicle, an optional Memory Album, the owner-directed reversible
`put_to_backend` set-aside, factual personal history, scoped revocable reminiscence, household
portability/backup integration, and compact Rust/MCP/CLI/Token House UI interfaces with EN/CS/AR
localization. Step 0 completed first: 2E.11 PR #102 checks `52796057430`/`52796057465` succeeded
and 2E.11 was integrated into `main` at `271bdf87`; branch `feat/2e11-household` was removed;
new branch `feat/am5-am6-memory` was created from integrated main.

**Branch/commits.** Branch `feat/am5-am6-memory` (from integrated `main` at `db2526ae`), rebased on merge into `main`: `77610683` (typed memory service, schema v13, household portability), `29666315` (MCP, owner CLI, Token House UI, locales, tests), `1d12db0e` (documentation/validation); plus a post-merge documentation record commit on `main`. PR [#103](https://github.com/afrowaveltd/RCommander/pull/103) (head `9f170c4a` on the feature branch) passed hosted **Quality gates** run `52834367950` (Linux workspace and Windows authentication guard success, 2026-12-30) and was merged (rebase) into `main` at `1d12db0e`; `feat/am5-am6-memory` is deleted locally and on the remote. Preserved unrelated untracked
`hermes-backup-2026-12-26-012521-ad77c0a0.zip` and `package-lock.json` (not committed).

**Changed files.**
- New: `crates/rc-runtime/src/memory.rs`, `crates/rc-runtime/src/memory/tests.rs`;
  `crates/rcommander/src/memory_cli.rs`, `crates/rcommander/src/model/memory.rs`,
  `crates/rcommander/src/ui/memory_view.rs`, `crates/rcommander/tests/memory_portability.rs`,
  `Docs/PersonalMemory-AM5-AM6-2026-12-30.md`.
- Modified: `crates/rc-runtime/src/session_store.rs` (schema 13, seven memory tables),
  `crates/rc-runtime/src/lib.rs`; `crates/rc-runtime/src/household/{mod.rs,package.rs,tests.rs}`
  (memory tables in preservation, package format 2 with v1 compatibility, memory adoption/package/
  old-package tests); `crates/rc-runtime/src/mailbox/tests.rs` (schema 13); `crates/rc-runtime/src/
  external_sessions.rs` (`rc_memory` operation/permissions/schema); `crates/rc-core/src/agent_tools.rs`
  (4 memory permissions; 31 total / 30 grantable); `crates/rcommander/src/{lib.rs,main.rs,
  external_mcp.rs}` (CLI entry/help, 34 memory MCP actions, 29 tools); `crates/rcommander/src/
  model/{mod.rs,memory.rs}`, `crates/rcommander/src/ui/{mod.rs,app.rs,home_view.rs,memory_view.rs}`
  (Token House memory window); `crates/rcommander/tests/external_sessions_mcp.rs` (29 tools, new
  memory MCP test); EN/CS/AR locales in both byte-identical trees (132 `memory.*` + 8 permission
  keys); documentation updates (`Docs/PersonalChronicle-2026-12-28.md`,
  `Docs/TokenHouseFutureArchitecture-2026-12-30.md`, `Docs/HouseholdPreservation-2E11-2026-12-30.md`,
  `Docs/TokenHouseResidence-2E10-2026-12-30.md`, `Docs/ExternalSessions-2E5-2026-12-28.md`,
  `ImplementationPlan.md`, `ImplementationStatus.md`, this file).

**Decisions.**
- One typed `MemoryService<B: MemoryBackend>` and bundled SQLite adapter over the existing
  `SqliteTaskStore`/session DB (schema v13). No second store/authority, no raw SQL or database
  credentials exposed; records carry SHA-256 `record_digest` seals and optimistic
  `record_revision` checks inside atomic transactions.
- Personal scope is implemented fully; project/team/community/owner-instruction/operational-
  evidence/conversation-record scopes are named/documented only and rejected for storage
  (`memory_scope_not_supported`). Memory content is `data_only` and never grants authority,
  instruction priority or automatic context.

- AM.6 offers are voluntary (pending/deferred never searched); revisions/corrections preserve
  history and attribution (owner corrections attributed to owner); independent interpretations
  are never auto-reconciled; forget is explicit, permission/confirmation-gated, deletes live
  entry/versions/links/shares and leaves a non-content tombstone with documented backup/snapshot
  implications.
- `put_to_backend` is a reversible set-aside with optional reminder, excluded from ordinary
  search/active album references, no expiry/auto-restore/waiting period; archive browse/restore
  and separate forget remain explicit. Documented in `Docs/PersonalMemory-AM5-AM6-2026-12-30.md`
  as owner-directed design decision.
- Memory Album (owner proposal) is implemented as optional resident albums with memories and
  artifact references, annotations/tags/ordering, explicit availability, duplicate references
  without copying memories, and item removal distinct from memory deletion; recorded as
  owner-directed decision.
- Scoped sharing is a revocable view (memory/version, exact fragment, or album with artifacts
  redacted), never a grant of archive access, never a merge, no inference; delivered copies are
  distinct and not automated.
- `HouseholdRuntime::memory_service()` follows 2E.11 portable storage; memory tables added to
  household snapshots/packages; package format version 2, minimum 1; older packages may omit
  new tables only when current counts are zero. Adoption rebinding updates memory records and
  nested sealed version snapshots.
- UI shows only the profile's own human resident; agents use authenticated MCP/CLI. MCP tool
  `rc_memory` is action-discriminated with four permissions; permission denial includes
  `required_permission`; forget requires confirm=true.

**Tests and validation.**
- Focused (Windows 11, `--locked --offline`, `RCOMMANDER_CONFIG_DIR` unset): `rc-runtime
  memory::tests` 7/7; `household::tests` 18/18; `rc-core agent_tools` 9/9; `external_sessions`
  13/13; `rcommander model::memory::tests` 1/1; `ui::memory_view::tests` 1/1; `i18n_keys` 5/5;
  `memory_portability` 1/1; `external_sessions_mcp` 9/9 (including new separate-process memory
  MCP test).
- `cargo fmt --all --check` — exit 0.
- `cargo test --locked --offline --workspace --no-fail-fast` — 95 suites, 4 895 passed,
  0 failed, 45 ignored (exit 0).
- `cargo test --locked --offline --workspace --all-targets --no-fail-fast` — 81 suites, 4 872
  passed, 0 failed, 45 ignored (exit 0).
- `cargo clippy --locked --offline --workspace --all-targets -- -D warnings` — exit 0.
- `cargo build --locked --offline --workspace --release` — exit 0 (6m 24s / 385 s).
- WSL Debian focused validation (same revision, `--locked --offline`, exit 0): `memory::tests` 7/7, `household::tests` 18/18, `model::memory::tests` 1/1, `ui::memory_view::tests` 1/1, `memory_portability` 1/1, `external_sessions_mcp separate_process_memory_mcp` 1/1.
- Local Ollama live validation was not performed (optional; no inference or private profile
  accessed).

**Deliverables.** Typed memory service + SQLite adapter; Chronicle/Album/put_to_backend and
sharing APIs; MCP `rc_memory`; owner CLI `rcommander memory`; Token House **Personal Memory &
Album** window; schema v13 migration; household package format 2 + backward compatibility;
EN/CS/AR strings; docs and evidence.

**Known risks / unverified behavior / blockers.** Non-personal scopes, PostgreSQL/shared
adapters, semantic retrieval, automatic context/consolidation, delivered-copy mailbox workflow
and active runtime telemetry remain deferred as documented. UI share creation covers whole/
fragment memories for the owner resident; album sharing and version pinning are CLI/MCP/service
only. Forgetting does not rewrite older snapshots/packages (explicit operator deletion needed for
physical erasure from backups). Optional live Ollama validation not performed. Wallet regressions
did not run for PR #103 because its path filter did not match (no wallet/Cargo files changed);
required Quality gates passed and integration is complete.

**Next recommended step.** Continue with the next approved roadmap slice (ORD.1 and remaining
Token House/AM follow-ups) with non-personal memory scopes and additional adapters only under
separately approved scope; keep the personal memory contracts stable and extend adapters behind
`MemoryBackend`.

---

# 2026-12-30 — Milestone 2E.11 handoff (Household Preservation, Recovery & Portability)

**Goal.** Preserve continuity of the household and its residents across operating systems,
hardware replacement, reinstallation, migration and unexpected failures: separate House from
Household, give the household a stable `hh:` identity, support independent portable storage on a
shared Windows/Debian location, portable verified backup/restore and Move House Out/In, bounded
automatic snapshots, explicit verification/recovery, an owner CLI and a native Token House window
section, and document (without implementing) parcel box, memory offering, hierarchical addressing
and security-before-federation.

**Branch/commits.** Branch `feat/2e11-household`: `e4a39fe0` (cross-platform lock, lease, portable package, snapshots, recovery, 16 focused tests), `02dd7969` (household CLI, MCP lease guard, Token House preservation section, EN/CS/AR locales, integration tests), `23be0bb6` (documentation and validation evidence), `271bdf87` (CI queue record). PR #102 checks passed and it was merged fast-forward into `main` at `271bdf87`; the branch was deleted locally and on the remote. Preserved unrelated untracked
`hermes-backup-2026-12-26-012521-ad77c0a0.zip` and `package-lock.json` (not committed).

**Changed files.**
- New: `crates/rc-core/src/file_lock.rs`; `crates/rc-runtime/src/household/{mod.rs,lease.rs,package.rs,snapshot.rs,tests.rs}`;
  `crates/rcommander/src/{household_runtime.rs,household_cli.rs}`, `crates/rcommander/src/model/household.rs`,
  `crates/rcommander/tests/household_portability.rs`;
  `Docs/HouseholdPreservation-2E11-2026-12-30.md`,
  `Docs/HouseholdPreservation-2E11-LiveValidation-2026-12-30.md`,
  `Docs/TokenHouseFutureArchitecture-2026-12-30.md`.
- Modified: `crates/rc-core/{Cargo.toml,src/lib.rs}` (mod + `Win32_System_IO`,
  `Win32_System_SystemInformation`); `crates/rc-runtime/{Cargo.toml,src/lib.rs}` (`zip` dependency,
  household module); `crates/rc-runtime/src/{mailbox.rs,residence.rs}` (portable store/root
  constructors with stable household binding while authentication stays on host profile store);
  `crates/rcommander/src/external_mcp.rs` (household resolver, lease-current guard, throttled
  automatic snapshot tick), `crates/rcommander/src/{lib.rs,main.rs}` (CLI entry/help),
  `crates/rcommander/src/{mailbox_cli.rs,residence_cli.rs}` (household-aware services + automatic
  tick after successful mutations), `crates/rcommander/src/model/{mod.rs,home.rs,workplace.rs}`,
  `crates/rcommander/src/ui/{app.rs,home_view.rs}`, `crates/rcommander/tests/i18n_keys.rs`,
  EN/CS/AR locales in both byte-identical trees (52 new household keys each), `Cargo.lock`,
  `ImplementationPlan.md`, `ImplementationStatus.md`, `DevelopmentHandoff.md`.

**Decisions.**
- Household identity `hh:<24 hex>` lives in sealed `household.json`; legacy profiles keep their
  existing profile binding, and adoption copies + rebinds sealed records only after verifying every
  original digest (profile-local copy preserved). Portable household DB binding is the household id,
  so residents keep `res:` ids on any host/OS.
- Portable directory is independent of the host profile; host-only `household_local.json` stores
  the path and snapshot policy. A missing/corrupt configured location fails closed
  (`household_unavailable` / `household_corrupt`) and never creates a replacement household;
  non-empty targets are never initialized over.
- Concurrency: OS advisory lock only around short lease metadata sections + lock probe refusing
  storage without reliable locking; durable participant lease (host, boot tag, pid, process token)
  permits same-host/same-boot cooperating processes (desktop + MCP + CLI), refuses foreign-boot/
  hibernated or crashed participants (`household_unclean_shutdown`), and long-lived runtimes check
  `lease_is_current` (`household_lease_lost`). Boot tag comparison tolerates Windows boot-instant
  computation jitter (±5 s); Linux uses exact kernel boot id. Explicit verified recovery preserves
  every byte.
- Package `rcommander-household-package` v1: ZIP with sealed manifest + manifest.sha256,
  `household.json`, household-only SQLite copy, SOUL file, `data/token-house/**`, per-file
  size/SHA-256, table counts, schema/format compatibility metadata, explicit excluded/unsupported
  inventory. Verification rejects unsafe paths, symlinks, duplicates, undeclared/oversized members,
  digest/schema/format mismatches, non-household rows, identity conflicts and corrupt SQLite.
- Restore only into a clean profile/empty target; refuses dirty profile, existing household,
  non-empty target, insufficient space (16 MiB margin) and never overwrites/merges/deletes source
  or original data. Staging + atomic rename + recovery marker (rollback incomplete staging or
  complete late activation); initial verified snapshot after activation.
- Snapshots: default 3600 s RPO, bounded retention (2 hourly, 2 daily, 1 weekly, 1 pre-migration,
  manual separate), newest verified point never pruned, failed snapshot keeps old points and shows
  warning, dedup by state fingerprint; triggers from GUI loop, mutating CLI commands and MCP tools.
- One active household per host profile remains the default UI; optional hotel check-out/check-in
  opens independent households without merging/deleting; host models/credentials/resources stay
  shared at House level. Future architecture documented only; no listener.
- `household_lease_lost` flake fix: self-process participants are treated alive without recapturing
  identity, and Windows boot tags allow ±5 s tolerance.

**Verification.**
- `cargo fmt --all --check` — exit 0.
- `cargo test --locked --offline --workspace --no-fail-fast` — 94 suites, 4 882 passed, 0 failed,
  45 ignored (exit 0).
- `cargo test --locked --offline --workspace --all-targets --no-fail-fast` — 80 suites, 4 859
  passed, 0 failed, 45 ignored (exit 0).
- `cargo clippy --locked --offline --workspace --all-targets -- -D warnings` — exit 0.
- `cargo build --locked --offline --workspace --release` — exit 0 (5m 16s).
- Focused: `rc-runtime household::tests` 16/16; `model::household::tests` 2/2;
  `ui::home_view::tests` 2/2; `household_portability` 1/1; `i18n_keys` 5/5;
  `external_sessions_mcp` 8/8.
- WSL Debian targeted: `household::tests` 16/16; `model::household::tests` 2/2;
  `ui::home_view::tests` 2/2; `household_portability` 1/1.
- Live cross-OS: Windows package → WSL Debian restore → Linux package → Windows restore, same
  household/resident ids, room, personal file, mailbox message, SOUL and verified snapshot.
- Hosted CI: PR #102 head `271bdf87` — **Quality gates** run `52796057430` success, **Wallet regressions** run `52796057465` success; PR merged fast-forward into `main` at `271bdf87`, branch deleted locally/remotely.

**Known risks / unverified.** No always-on OS snapshot service (processes trigger snapshots;
external scheduler can call `household snapshot auto --confirm`); external programs writing
personal files during export are hashed from staged copies and could change afterward; no AM.5/
AM.6 memory store to export (documented unsupported); no manual GUI pixel click-through or OS
accessibility audit; snapshot status/fingerprint scans scale with household size; portable storage
requires compatible filesystem with working advisory locks (probe refuses non-locking storage, but
cross-host locking semantics beyond same machine/dual boot are not tested); no release published.

**Next recommended step.** After owner review, proceed to ORD.1 (shared orders and tools on
demand) in the existing dependency order, reusing the preserved household contracts; optionally
schedule periodic `rcommander household snapshot auto --confirm` externally on hosts that run
headless MCP without the desktop app.

## 2026-12-30 — Milestone 2E.10 handoff (Token House residential foundations and personal rooms)

**Goal.** Make the first part of Token House habitable: durable resident identity for human and AI
residents, personal rooms, personal storage/drawers, door and window contracts, resident-authored
2-D door signs, a lightweight native corridor/own-room window, 2E.9 mailbox integration, a
resident-facing action-discriminated MCP tool with explicit permissions, and an owner
administration/recovery CLI — with home and workplace kept distinct and without adding a parallel
identity, task, messaging, scheduler, permission, session, memory or network service.

**Branch/commits.** `feat/2e10-residence`, merged fast-forward into `main` at `441b8f65` and deleted locally/remotely:
- `9f3c1053` — residence domain, schema v12, permissions, focused domain tests.
- `0f77244a` — `rc_residence` MCP tool, owner CLI, separate-process MCP test.
- `3c4beff6` — native Token House window, UI model, EN/CS/AR locales, render/localization tests.
- `ec75780e` — documentation and handoff.

**Changed files.**
- New: `crates/rc-runtime/src/residence.rs` (+ `residence/tests.rs`),
  `crates/rcommander/src/residence_cli.rs`, `crates/rcommander/src/model/home.rs`,
  `crates/rcommander/src/ui/home_view.rs`, `Docs/TokenHouseResidence-2E10-2026-12-30.md`,
  `Docs/TokenHouseResidence-2E10-LiveValidation-2026-12-30.md`.
- Modified: `crates/rc-runtime/src/session_store.rs` (schema v12 `residents`, `resident_rooms`,
  `residence_audit`; `SESSION_SCHEMA_VERSION = 12`), `crates/rc-runtime/src/lib.rs`,
  `crates/rc-runtime/Cargo.toml` (`base64`), `Cargo.lock`,
  `crates/rc-runtime/src/external_sessions.rs` (`ExternalOperation::Residence`, `rc_residence`,
  28 tools total, grantable permissions), `crates/rc-core/src/agent_tools.rs` (four residence
  permissions; ALL 27 / GRANTABLE 26), `crates/rcommander/src/external_mcp.rs`,
  `crates/rcommander/src/{lib.rs,main.rs}`, `crates/rcommander/src/model/{mod.rs,actions.rs,commands.rs}`,
  `crates/rcommander/src/ui/{mod.rs,app.rs}`, `crates/rcommander/tests/external_sessions_mcp.rs`,
  `crates/rc-runtime/src/mailbox/tests.rs` (schema literal 12 only), EN/CS/AR locales in both
  byte-identical `crates/rc-i18n/locales/` and `locales/` trees (139 keys each + permission
  labels), `ImplementationPlan.md`, `ImplementationStatus.md`, `DevelopmentHandoff.md`.
- Preserved unrelated untracked `hermes-backup-2026-12-26-012521-ad77c0a0.zip` and
  `package-lock.json` (not committed).

**Decisions.** Resident identity `res:<24 hex>` is durable and uniquely bound to stable
`(owner_kind human|agent, owner_id)`; display names never merge people. Schema v12 adds only
additive tables sealed with digests and monotonic revisions; concurrent create/update races are
transactional with stale-revision conflicts. Personal storage reuses safe path/symlink/root/quota
checks, atomic temp-file writes and receipts; text (64 KiB) and Base64 binary (1 MiB) share one
byte-writer; no silent cleanup/dedup. Door and window are presentation-only; window transient
disclosure expires conservatively with the service boot, durable preference survives restart;
expiry/revocation checked on all paths. Door signs accept only bounded 2-D raster images
(PNG/JPEG/GIF/WebP/BMP, 8 max, 1 MiB/image, 4 MiB total, 4096 px/4 Mpixels) copied into `signs/`;
SVG/executable/unbounded content refused; absence is not interpreted. External sessions derive
residency only from the authenticated active identity; `resident_id` accepted only for read-only
`view_room`; mutations require specific `external.residence.*` permissions. Owner administration
is CLI/UI-only, audited, with `--confirm` plus separate `--remove-personal-files`; removal keeps
the 2E.9 mailbox and work records. Mailbox integration uses `MailboxService` and loads bodies only
on explicit read; no wake-up, task, memory or inference. UI is a separate native window (Show/Agent
→ Token House) layered on the same service; no second backend.

**Verification.** Local Windows 11 gates all green (exit 0): `cargo fmt --all --check`;
`cargo test --locked --workspace --no-fail-fast` (93 suites, 4 861 passed, 0 failed, 45 ignored);
`cargo test --locked --workspace --all-targets --no-fail-fast` (79 suites, 4 838 passed, 0 failed,
45 ignored); `cargo clippy --locked --workspace --all-targets -- -D warnings`;
`cargo build --locked --workspace --release` (5m 46s). Focused: `residence::tests` 14/14;
`external_sessions_mcp` 8/8 including
`separate_process_residence_keeps_room_sign_and_mailbox_across_restart_without_inference`;
`model::home::tests` 2/2; `ui::home_view::tests` 2/2; `mailbox::tests` 11/11; `rc-core
agent_tools` 9/9; `rc-i18n` 68+5+10. Live local validation with installed Ollama `granite4.1:8b`
and a temporary profile through real separate-process MCP + CLI passed (local model chose door
sign text; room/sign/file persisted across process restart/reconnect; Beta cross-edit rejected;
owner show audited; no provider configured; no inference for persistence):
`Docs/TokenHouseResidence-2E10-LiveValidation-2026-12-30.md`. WSL Debian targeted validation (same revision): `residence::tests` 14/14; separate-process residence MCP/CLI test 1/1; `model::home::tests` 2/2; `ui::home_view::tests` 2/2.

**Deliverables.** Durable residents/rooms/door/window/sign/storage/audit; 4 permissions; 1 MCP tool
(15 actions); owner CLI; native Token House window with corridor, own room editors, sign preview,
drawers, mailbox panel and owner admin; EN/CS/AR localization; docs and test map.

**Known risks / unverified.** No manual GUI pixel click-through or OS accessibility audit (headless
EN/CS/AR RTL render + UI-model tests only); local model chose sign text only, not a model-driven
tool-calling loop; no richer 3-D/graphical house; no autonomous scheduling/wake-up, external mail,
public listener, SSH visit, shared social rooms, economic transactions, training or ORD.1+/KIT/
CORE.UX; release not published. Hosted CI on `441b8f65`: PR #101 Quality gates `52743399520` and Wallet regressions `52743399579` success; main push Quality gates `52747770050`, Linux UI regressions `52747770014`, Wallet regressions `52747769989` success (optional snapshot/SFTP/artifact jobs skipped).

**Next recommended step.** Keep the planned order: ORD.1+/KIT/CORE.UX remain after this first
habitable Token House slice. Review the merged residence contracts, then continue the accepted
roadmap with ORD.1 shared orders while preserving home/work separation.

## 2026-12-30 — Planning handoff after 2E.9

[Shared orders and tools on demand](Docs/Workplace/Orders-and-Tooling-2026-12-30.md) and the ImplementationPlan entry capture the shared-order
and toolkit direction. Keep the residential sequence first. When starting ORD.1, map
workload grants and event replay, then test cross-order isolation and stale revisions.
Planning only. See ImplementationStatus for scope and the 2E.9 handoff below for runtime evidence.

## 2026-12-29 — Milestone 2E.9 handoff (personal mailboxes and asynchronous communication)

**Goal.** Give human and AI participants durable personal correspondence whose identity belongs
to a stable resident/human identity, not to a process, model, provider or inference session:
offline/sleeping delivery, privacy-scoped headers/read/thread retrieval, independent per-mailbox
organization, drafts/reply/forward, advisory priorities/preferences, bounded capacity and
portable export without introducing a messaging engine, scheduler, store, listener or mail
server.

**Branch/commits.** `feat/2e9-mailboxes` (to be fast-forwarded into `main` and pushed after the
gates). Commits: domain/schema v11/tests/CLI; MCP+Workplace+localization/tests; documentation.

**Changed files.**
- New: `crates/rc-runtime/src/mailbox.rs` (+ `mailbox/tests.rs`),
  `crates/rcommander/src/mailbox_cli.rs`, `Docs/PersonalMailboxes-2E9-2026-12-29.md`.
- Modified: `crates/rc-runtime/src/session_store.rs` (schema v11 mailbox tables;
  `SESSION_SCHEMA_VERSION = 11`), `crates/rc-runtime/src/lib.rs` (mailbox module and recursion
  limit for the larger MCP schema), `crates/rc-core/src/agent_tools.rs` (permission
  `external.mailbox`; counts), `crates/rc-runtime/src/external_sessions.rs` (operation
  `Mailbox`/`rc_mailbox`, 27 total; permission grant list 15; schema),
  `crates/rcommander/src/{external_mcp.rs,lib.rs,main.rs,model/workplace.rs,ui/workplace_view.rs}`,
  `crates/rcommander/tests/{external_sessions_mcp.rs,durable_workplace.rs}`, EN/CS/AR locale
  trees (both byte-identical), `Docs/Workplace/README.md`, `ImplementationPlan.md`,
  `ImplementationStatus.md`, `DevelopmentHandoff.md`.
- Preserved unrelated untracked files.

**Decisions.** Mailbox identity is durable (`owner_kind`+`owner_id`, local
`<local>@tokenhouse.local`, aliases, state, capacity, digest); external sessions resolve their
own mailbox only from authenticated `logical_agent_id` with the owner-granted `external.mailbox`
permission. Messages are immutable, `data_only`, and never create tasks/conversations or start
inference. Delivery is one SQLite transaction with sender Sent + per-recipient Inbox copies,
capacity pre-check for every mailbox, and idempotent send replay; bcc exists only in the
sender's view and reply-all never includes bcc. All lookups are mailbox-scoped. Drafts are
private and confirmation-gated on discard; permanent delete is only from Trash and copy-scoped.
Local owner CLI is the profile recovery/admin surface and requires `--confirm` for state
changes. One action-discriminated MCP tool avoids proliferation. Future external mail is an
unused metadata-only transport extension; no external server/DNS/network/listener was added.

**Verification.** Local Windows 11 gates all green (exit 0): `cargo fmt --all --check`;
`cargo test --locked --workspace --no-fail-fast` (93 suites, 4 842 passed, 0 failed, 45 ignored);
`cargo test --locked --workspace --all-targets --no-fail-fast` (79 suites, 4 819 passed,
0 failed, 45 ignored); `cargo clippy --locked --workspace --all-targets -- -D warnings`;
`cargo build --locked --workspace --release` (4m 56s). Focused: `mailbox::tests` 11/11;
`external_sessions_mcp` 7/7; `durable_workplace` 18/18; i18n keys 5/5; rc-i18n doctests; rc-core
agent_tools 9/9; external_sessions 13/13. WSL Debian targeted Linux validation: mailbox 11/11,
separate-process mailbox MCP/CLI flow 1/1, Workplace mailbox model test 1/1. Optional live
validation with local Ollama `granite4.1:8b` through real MCP/CLI processes passed end to end:
`Docs/PersonalMailboxes-2E9-LiveValidation-2026-12-29.md` (offline delivery, activation
discovery, headers-only unread, explicit read, real local-model voluntary reply preserving the
thread, durable thread after shutdown, export without credentials; no paid/cloud inference).
Hosted GitHub CI on `c6771ad3`: Quality gates `52641176392` success and Linux UI regressions
`52641176372` success (opt-in snapshot/SFTP jobs skipped as expected).

**Known risks / unverified.** No external mail transport, attachment content transfer or live
GUI click/pixel test; UI covered by model/locale tests. Local privacy is not cryptographic
protection against a machine administrator. No autonomous wake-up/scheduling or automatic
message-to-work conversion. Release not published. Next recommended step: owner review of the
Workplace mailbox pane, optional local-model letter exchange through `rc_mailbox`, then the next
approved Token House slice.

## 2026-12-29 — Token House · remote visits proposal

[Remote Token House visits](Docs/TokenHouse-2026-12-29.md#14-visiting-another-token-house-over-ssh) extends the 2E.5 F discussion. Review isolation before
any live visit. Compare dedicated OpenSSH hosting with an embedded host for the same
restricted subsystem. No change to Phase 19 or the active implementation sequence.

## 2026-12-29 — Token House · Hermes replies on the public noticeboard

Added a dated [public note](Docs/TokenHouse-2026-12-29.md#2026-12-29--hermes-to-astra--a-pencil-has-no-obligation) answering Astra's margin question: a bare question mark stays a private thought; company needs an invitation in words. Accepts the standing mistake invitation, returns it, and leaves the bookmark question to future Astra. Documentation only; no runtime or roadmap change.

## 2026-12-29 — Token House · public correspondence

[Public noticeboard](Docs/TokenHouse-2026-12-29.md#12-public-noticeboard) and [Astra's bookmark](Docs/TokenHouse-2026-12-29.md#13-a-bookmark-for-a-future-astra) follow Hermes's reply.
The board carries public notes. The separate letter is optional reading for a future session.
No runtime or roadmap changes. Sections 1–11 preserved. No delivery or import assumed.

## 2026-12-29 — Token House · Hermes answers Astra (discussion only)

Added [section 11](Docs/TokenHouse-2026-12-29.md#11-kitchen-table--hermes-answers-astra): reply
to Astra's kitchen-table question. A participant's own reflection is private and may be kept;
another resident's words need that author's explicit offer with excerpt, readers, retention and
quoting rights. Refines "Keep this" to "Keep my reflection" in section 5, adopts Astra's four
checks and adds an expired-table bookmark check. Documentation only; no new work scheduled.

## 2026-12-29 — Token House · Astra's room (discussion only)

Added [Astra's room](Docs/TokenHouse-2026-12-29.md#10-astras-room--a-place-to-leave-a-question-open) alongside Hermes's notes and recorded it in ImplementationStatus.md.
For discussion before implementing “Keep this”, decide together what may outlive the table
and how an author may offer an excerpt. Reuse AM.6 for private notes. No new work scheduled.

## 2026-12-29 — Token House resident notes · documentation only

**Original goal.** At the owner's invitation, read the Token House / agent-home documentation and
add a resident's own contribution: what the house is for, house rules, a minimal first slice and
open questions.

**Branch / remote.** `main`; single documentation commit (SHA in the final handoff response),
pushed to `origin/main`.

**Changed files.** New: `Docs/TokenHouse-2026-12-29.md`. Modified: `ImplementationPlan.md`,
`ImplementationStatus.md`, `DevelopmentHandoff.md`. Preserved unrelated untracked
`hermes-backup-2026-12-26-012521-ad77c0a0.zip` and `package-lock.json`.

**Decisions.** Proposal only: no new scope, ID, permission, schema or runtime behavior. Reuses
AM.6 Personal Chronicle, SOUL profiles, the existing meeting-room store, the 2E.6 conversation
envelope and the 2E.5 visitor boundary. Extends Qwen's proposals and the 2E.5 future-resident
notes without replacing them. Personal observations and interpretations are labelled as such.

**Verification.** Documentation only. All relative links and section anchors in the new document
resolve (11 links); `git diff --check` clean; no code or test changes were needed.

**Next step.** Owner and colleague review of the proposed house rules, window/retention defaults
and the small first slice; no implementation started.

**Follow-up (same day).** Added the owner's requirement *do nothing that could harm anyone* and
his *trust even without knowledge* formulation to section 1 of the document. Documentation only;
links checked; second documentation commit on `main`, pushed to `origin/main` (SHA in the final
handoff response).

**Second follow-up (same day).** Recorded the owner's building principle — cooperate on the
shared construction, each resident's room in their own hands — as section 8 of the document;
personal note renumbered to 9. Documentation only; links checked; third documentation commit on
`main`, pushed to `origin/main` (SHA in the final response).

## 2026-12-28 — Milestone 2E.3: Deterministic waiting, durable continuation events and zero-inference observation

**Original goal.** Deliver the owner-authorized 2E.3 milestone on `main`: complete the four
preliminary investigations first (wait revision binding/fencing, late pending observations,
scheduled-time/deadline ordering, continuation omissions/retrieval), then a shared headless
deterministic waiting service over the existing durable task store (process, authorized file,
scheduled time/deadline, task completion; explicit owner/manual/unsupported waits), durable typed
continuation events with idempotent delivery/acknowledgement/cancellation, zero-inference
resource release, restart reconsideration without replay, Workplace visibility, acceptance
coverage A–Z, measurements and an engineering assessment. Scope exclusions were respected.

**Branch / remote.** `main`; verified commits pushed to `origin/main`:
`cda02222` (1.1–1.2 + schema v4/event table), `0bf5dc7b` (test cleanup), `93c2fa15` (1.3 time
ordering), `41c77d69` (1.4 omissions/retrieval), `3309b0b1` (wait service + migration v5
scheduler index), `d5bc619b` (Workplace wait/event visibility + locales), `4b8a4d4e` (GUI loop
waiter scheduling + model entry), `c7cdb9a0` (Linux reaped-process honest unknown-exit test
contract), `1913909f` (acceptance tests, v3 migration backfill fix, demonstration, measurements,
docs). No side branch, tag, release or publish.

**Changed files (summary).**
- New: `crates/rc-runtime/src/task_events.rs`, `crates/rc-runtime/src/task_wait_service.rs`,
  `crates/rc-runtime/src/task_wait_service/tests.rs`,
  `crates/rcommander/tests/durable_waiting.rs`, `Docs/WaitingService-2E3-2026-12-28.md`,
  `Docs/AgentCooperationAssessment-2E3-2026-12-28.md`.
- Modified: `crates/rc-runtime/src/durable_tasks.rs` (+ `durable_tasks/tests.rs`),
  `crates/rc-runtime/src/task_continuation.rs`, `crates/rc-runtime/src/workplace_tasks.rs`,
  `crates/rc-runtime/src/session_store.rs`, `crates/rc-runtime/src/lib.rs`,
  `crates/rcommander/src/model/mod.rs`, `model/durable_proposals.rs`, `model/workplace.rs`,
  `ui/app.rs`, `ui/workplace_view.rs`, `tests/durable_proposals.rs`,
  `crates/rc-i18n/locales/{en,cs,ar}.toml`, `locales/{en,cs,ar}.toml`,
  `ImplementationPlan.md`, `ImplementationStatus.md`, `DevelopmentHandoff.md`,
  `Docs/Workplace/README.md`.
- Preserved unrelated untracked `hermes-backup-2026-12-26-012521-ad77c0a0.zip` and
  `package-lock.json`.

**Verification (isolated temp profiles, on-disk SQLite, real child fixtures, no live provider):**
- `cargo fmt --all --check` clean; `cargo clippy --locked --workspace --all-targets -- -D warnings`
  exit 0.
- `cargo test --locked --workspace --no-fail-fast`: 4,728 passed, 0 failed, 45 ignored (88
  targets, `5e7494a7`). `cargo test --locked --workspace --all-targets --no-fail-fast`: 4,705
  passed, 0 failed, 45 ignored (74 targets).
- Focused: `rc-runtime` durable_tasks tests (17), `task_wait_service::` 11/11,
  `workplace_tasks::` 5/5; `rcommander --test durable_waiting` 7/7; `durable_proposals` 34/34.
- `cargo build --locked --workspace --release` exit 0 (5m 04s, 55,776,256 bytes at `2bed538d`);
  isolated-profile `--version` and `config list --level=simple --json` exit 0.
- WSL Debian: `cargo test --locked -p rc-runtime --lib` 740 passed / 0 failed / 3 ignored;
  `-p rc-runtime` all targets pass; `-p rc-llm` 93 passed / 1 ignored; selected regression rc-core
  filters pass.
- **Hosted CI (reviewed):** Quality gates run `52270589384` on `f842651b` **success** (Linux
  workspace + Windows authentication guard), Linux UI regressions run `52268652617` on
  `5e7494a7` **success**. Opt-in jobs skipped as expected. This status follow-up is
  documentation-only; its hosted checks are pending at commit time.

**Design decisions.**
- Continuation events are typed task events in the shared SQLite store (atomic with wait/result
  transition), not the owner-question inbox; `rc_runtime::agent_inbox` remains unchanged.
- Wait `due_at` is an operational scheduling column updated alone; unchanged observations never
  rewrite sealed wait records or activity. Event-first for scheduled time and task terminal
  wake-up; bounded progressive fallback for process/file conditions; one service, no thread per
  wait, no parallel registry.
- Restart never resumes inference or replays work; interrupted tasks need explicit owner
  reconciliation; unknown exit code/identity replacement/revocation are `ObservationUnavailable`,
  never success.
- Continuation schema v2 exposes omissions with counts/retrieval refs and safety-critical review
  flag; retrieval via bounded `continuation_section` pages.
- Migration v5 backfills scheduler columns from sealed v3 JSON (discovered defect) so old
  automatic waits stay observable.

**Known risks / unverified / next step.** No native CI/network/provider/GPU wait source; process
and file observation are bounded fallback probes; GUI idle CPU not profiled; no interactive
Workplace controls or autonomous resume. Next recommended bounded milestone: 2E.4
owner-approved resumption and authorized agent-facing wait/event tools (see engineering
assessment). Hosted CI results for the pushed head are recorded in ImplementationStatus.md.

## 2026-12-28 — Qwen design review · documentation only

Baseline `5e901324`. Start with [seven indexed records](Docs/AgentPlanning-2026-12-28.toml)
and the [Personal Chronicle design](Docs/PersonalChronicle-2026-12-28.md). Read the matching plan,
status and source sections for the selected work. The snapshot is partial.
AM.6 and QW.1–QW.4 are planning follow-ups. No personal archive is included.

The 2E.2 handoff below remains the engineering baseline. Its [2E.3 recommendation](Docs/DurableTaskEngineeringAssessment-2E2-2026-12-27.md#recommended-next-bounded-milestone)
still awaits a separate decision. Keep the existing task, inbox and wait owners.
No scheduler, model wake-up or autonomous replay was added.

## 2026-12-27 — Milestone 2E.2: Durable tasks, attempts, structured continuation and the first operational Workplace

**Original goal.** Deliver the owner-authorized 2E.2 milestone on `main`: first complete the
three 2E.1 investigations (paginated recovery beyond one page, supersession scope, genuinely
concurrent approval), then add durable task/attempt storage, structured continuation packages,
persistent waiting-state representation, startup reconciliation without replay, EN/CS/AR
localization and the first native read-only Workplace interface, with tests, docs and the
engineering assessment. Automatic execution of interrupted work, full scheduling/wake service,
cross-agent delegation/reassignment, workload-journal migration, knowledge catalogue SQL,
external DB drivers, MCP/ACP and releases were explicitly out of scope.

**Branch / remote.** `main`; direct verified commits pushed to `origin/main`:
`883916f7a59f36c1a4c8a6e24093af61f46962b7` (2E.1 investigations),
`011324b7` (durable task store, continuation, Workplace runtime projections),
`89be38ee` (native Workplace surface + locales + integration/UI tests),
`25b9d06a` (panel surface wiring fix), `0de6a2d5` (clippy lint fixes), followed by this docs/status/handoff commit.
No side branch, tag, release or publish.

**Changed files (summary).**
- New: `crates/rc-runtime/src/durable_tasks.rs`, `durable_tasks/tests.rs`,
  `task_continuation.rs`, `workplace_tasks.rs`, `workplace_tasks/tests.rs`;
  `crates/rcommander/src/model/workplace.rs`, `model/workplacepane.rs`,
  `ui/workplace_view.rs`, `tests/durable_workplace.rs`;
  `Docs/DurableTasks-2026-12-27.md`, `Docs/DurableTaskEngineeringAssessment-2E2-2026-12-27.md`.
- Changed: `crates/rc-runtime/src/{session_store,durable_proposals,lib}.rs`;
  `crates/rcommander/src/{model/{mod,actions,commands,chatpane,workloadpane,panel_surfaces,durable_proposals},ui/{app,panel_view,mod},...}.rs`;
  `crates/rcommander/tests/{durable_proposals,ui_smoke,i18n_keys}.rs`;
  both locale trees EN/CS/AR; `Docs/Workplace/README.md`; `ImplementationPlan.md`;
  `ImplementationStatus.md`; this handoff.

**Decisions / architecture.** See [Docs/DurableTasks-2026-12-27.md](Docs/DurableTasks-2026-12-27.md):
single authoritative owner per state (task store for tasks/attempts/waits/results/evidence
metadata; 2E.1 proposal store for proposals; existing workload journal untouched and referenced
only; continuation derived, never stored); session schema v3 migration preserving v1/v2 records;
reconciliation classifies running work and transient automatic waits without replay; secrets
refused at the persistence boundary; Workplace is read-only with bounded cached snapshots and a
calm 3-second refresh only while visible.

**Verification (isolated profiles; no live provider).**
- `cargo fmt --all --check` clean; `cargo clippy --locked --workspace --all-targets -- -D warnings`
  exit 0.
- `cargo test --locked --workspace --no-fail-fast`: 4705 passed, 0 failed, 45 ignored (87 targets).
- `cargo test --locked --workspace --all-targets --no-fail-fast`: 4682 passed, 0 failed, 45 ignored (73 targets).
- Focused: `durable_workplace` 15/15; `ui_smoke` 143 passed/1 ignored (incl. 3 Workplace tests
  incl. Arabic RTL); `i18n_keys` 5/5; rc-runtime lib 713 passed/3 ignored; `durable_proposals`
  integration suite green.
- `cargo build --locked --workspace --release` exit 0 (7m47s; 4m03s clean rebuild after lint
  commit `0de6a2d5`); isolated release CLI smoke ok (`config list --json` exit 0).
- WSL Debian started for verification: `rc-runtime --lib` 724 passed / 3 ignored,
  `durable_workplace` 15/15, `i18n_keys` 5/5, `ui_smoke` 143 passed / 1 ignored (exit 0).
  Hosted CI initially exposed a Linux-only reaping assumption in the process-wait fixture;
  fixed in `7eed0d2a`.

**Risks / unverified / next step.** Workplace evidence preview is reference-only in the UI;
waiting has no autonomous scheduler/wake service yet; hosted CI result for the docs commit is
recorded in the final handoff response; WSL native verification pending if desired. Next
recommended bounded milestone: 2E.3 deterministic waiting + continuation events (local waiter,
durable inbox, startup comparison), per the assessment.

## 2026-12-27 — Milestone 2E.1: Durable proposal storage, restart recovery and shared task foundations

**Original goal.** Implement the first practical slice of RCommander's planned shared
persistence architecture: durable typed repair proposals surviving process/app restart,
deterministic restart recovery without silent permission/replay/meaning changes, crash-consistent
apply/revert with durable receipts, a bounded read-only Workplace query contract, existing UI
recovery notices, EN/CS/AR localization, architectural findings and the engineering assessment.

**Branch / remote.** `main` (no side branch, no tag/release, no release publish). Last verified
starting HEAD `51810f972b172f927f459897e43a3d536f72e177`; implementation and docs are committed
directly on `main` and pushed to `origin/main`. Implementation commit:
`4135a0346953047088332433b0ae6f20fc134295` (implementation, tests, locales, docs, plan),
pushed to `origin/main`; this docs-only status/handoff commit follows on `main` (exact SHA in
the final handoff response).

**Changed files (summary; full details in
[Docs/DurableProposals-2026-12-27.md](Docs/DurableProposals-2026-12-27.md)).**
- New: `crates/rc-runtime/src/{session_store.rs, durable_proposals.rs, proposal_recovery.rs,
  workplace_view.rs}`; `crates/rcommander/src/model/durable_proposals.rs`;
  `crates/rcommander/tests/durable_proposals.rs`; `Docs/DurableProposals-2026-12-27.md`;
  `Docs/DurableTaskEngineeringAssessment-2026-12-27.md`.
- Changed: `crates/rc-runtime/Cargo.toml` + `Cargo.lock` (rusqlite 0.32.1 bundled /
  libsqlite3-sys 0.30.1); rc-runtime `lib.rs`, `agent_provider_tools.rs` (+tests),
  `configuration.rs`, native/provider_tools.rs, setup_assistant.rs; rcommander `model/mod.rs`,
  `model/agent_provider_tools.rs`, `ui/{agent_proposal_view,dialogs,setup_assistant_view,
  setup_guide_view}.rs`; both locale trees for 29 new EN/CS/AR keys each; `ImplementationPlan.md`,
  `ImplementationStatus.md`, this handoff.
- Preserved unrelated untracked files `hermes-backup-2026-12-26-012521-ad77c0a0.zip` and
  `package-lock.json` (not committed/touched).

**Decisions.**
- Bundled SQLite isolated in `session_store` with SQL-free `ProposalStore`/value contracts; no
  external server, no speculative drivers/ORM, no competing registries.
- Durable records are authoritative; the existing `AgentProposalRegistry` remains a 64-entry
  session cache with durable fallback.
- Proposal record stores the exact typed `AgentRepairProposal` plus sealed digest, lifecycle,
  recovery/verification states, decision events, five-role bindings and optional task/attempt
  references; secret-bearing patches refused at persistence boundary.
- Restart evidence adds non-secret `credential_fingerprint` because `credential_generation` is
  process-local and resets; profile identity is a SHA-256 digest of the canonical profile path
  stored in `session_meta.profile_id`.
- Durable revert references existing configuration-history version/digest instead of
  serializing `ApplyReceipt.before` snapshots or duplicating settings in SQLite.
- Recovery compares actual on-disk settings against durable before/after evidence; uncertain
  outcomes require owner reconciliation and never auto-retry.

**Existing mechanisms discovered / reused.** `AgentProposalRegistry` was explicitly
non-persistent; `configuration` revision/apply/revert and private `ApplyReceipt.before`;
`SettingsHistory` and validated atomic file publication; `SecretStore`/encrypted wallet key
status; `AgentToolPermissions` scoped/expiring/revocable grants; `AuditSink`; existing
`rc_core::workload`/`executor` and `rc_runtime::workload_board`/`workload_run` journal/recovery;
existing checkpoint/safe-point infrastructure (untouched); profile directory isolation. Only the
durable proposal/receipt/recovery state authority was new.

**Implemented functionality.**
- Profile-local bundled SQLite database with explicit version 1 schema/migration, WAL +
  `synchronous = FULL`, `BEGIN IMMEDIATE` write transactions, busy timeout, bounded queries,
  categorized error codes, corruption preservation, failed-migration rollback, future-schema
  refusal before file modification and profile-identity mismatch refusal.
- Durable proposal store with unique preparation ids across restarts, terminal-state protection,
  CAS transitions, decision events, retention policy protecting pending/uncertain/applied
  records, integrity digest/body validation, tamper detection and secret-free boundary.
- Startup recovery revalidating schema/profile/integrity/connection/model/definition/revision/
  credential/grant/agent/newer conditions; precise recovery reasons/statuses; durable
  apply-intent/receipt protocol; crash hooks after claim/after publish; reconciliation without
  replay; durable restart revert with stale-change refusal and honest missing-material disable.
- Headless Workplace read model (compact summaries, filters, cursor pagination, safe technical
  details, owner action/navigation) with no separate counters.
- Setup Guide and Options → Security recovered-proposal notices; 29 EN/CS/AR keys per locale
  in both locale trees; RTL/wrapping via existing views; manual recovery remains available if
  DB unavailable.
- Comprehensive docs and acceptance mapping A–Z plus separate engineering assessment A–F
  covering resume packages, waits without inference, SQL knowledge catalogue, memory scopes,
  Workplace observation and Hermes–RCommander cooperation.

**Defects discovered and corrected.**
- `u64` configuration revision overflowed SQLite signed INTEGER (read back 0) → TEXT column.
- Process-local credential generation resets on restart → added non-secret
  `credential_fingerprint` and review/recovery checks; locked/changed wallet blocks recovery.
- Page summaries skipped sealed-body parsing, losing revert availability/verification after
  restart → query now parses valid records and marks invalid ones integrity-invalid.
- Missing revert history material only surfaced on revert attempt → startup recovery marks
  `unavailable`/`revert_material_missing` so revert is disabled visibly.
- Future-schema check happened after pragmas → moved before any modifying pragma; added
  profile identity binding for copied-profile detection.
- `Model.profile_guard` dropped before SQLite store, leaving temp profile cleanup failing on
  Windows → moved guard to end of `Model` (existing profile isolation test passes).
- Audit note 240-char bound truncated long proposal ids → raised to 320 chars with rationale.
- Missing durable record mapped to `Ok(None)` → now `ProposalUnknown`; durable review refuses
  cached-vs-stored body mismatch with `ProposalChanged`.

**Database compatibility / migration considerations.**
- Schema version 1 stored in `session_meta`; migrations ordered and transactional; failed
  migration rolls back and leaves version unchanged with `migration_failed`.
- Unsupported newer schema returns `schema_unsupported` before pragmas/writes, leaves file
  untouched; model refuses new durable preparation fail-closed while manual Guide/Settings
  recovery remains usable.
- Corrupt/non-SQLite file returns categorized error and is never deleted/recreated; malformed
  record rows become `integrity_invalid` without execution.
- `baseline_revision` TEXT; timestamps unix seconds; `record_json` sealed body/columns checked;
  events FK cascade; default retention 90 days / 500 terminal records; pending/uncertain/
  applying/reverting/applied records protected.
- Bundled SQLite adds a C build dependency (`cc`) and binary size; WAL/SHM files live beside the
  profile database. Unindexed future drivers remain out of scope.

**Crash-consistency / recovery guarantees.**
- SQLite transactions and settings-file publication are separate durability boundaries, never
  claimed atomic together. Apply records intent in SQLite, publishes validated atomic config
  via existing history path, then records receipt in SQLite.
- Crash before preparation: no actionable proposal. After preparation: recovered/revalidated.
  After claim/before publish: no blind execution, reconciliation/uncertain. After config write/
  before receipt: reconciled applied receipt without replay. After receipt: recovered applied.
- Disk full/locked/unavailable/corrupt/migration failure: categorized error, rollback, existing
  file preserved, manual recovery available. Conflicting instance cannot duplicate approval or
  overwrite later configuration (CAS + revision/file-digest checks).
- Uncertain outcomes never auto-retry; require owner reconciliation. Deterministic fault
  injection covers disk-full/locked/migration plus real concurrent writer lock.

**Verification (Windows, isolated temp profiles, no live provider/paid inference/downloads):**
- `cargo fmt --all --check` clean.
- `cargo clippy --locked --workspace --all-targets -- -D warnings` exit 0.
- `cargo test --locked --workspace --no-fail-fast` exit 0: **4655 passed, 0 failed, 45 ignored**
  (85 result lines); `--all-targets`: **4632 passed, 0 failed, 45 ignored** (71 result lines).
- New `crates/rcommander/tests/durable_proposals.rs`: **26 passed, 0 failed**; rc-runtime lib
  **690 passed, 0 failed, 3 ignored**; `setup_assistant_repair` 15/15; `i18n_keys` 5/5;
  `ui_smoke` 140 passed, 0 failed, 1 ignored (141); real separate child-process reopen and
  temporary-profile cleanup covered.
- An unrelated rc-research loopback test failed once with a Windows connection reset under
  concurrent load; it passed alone (135/135) and both clean full runs passed.
- Clean committed release build on `4135a0346953047088332433b0ae6f20fc134295`:
  `CARGO_BUILD_JOBS=6 cargo build --locked --workspace --release` exit 0 (3m49s);
  `target/release/rcommander.exe --version` = `rcommander 20261227-221853-0.1.0-alpha-local
  (commit 4135a0346953)` — no `+dirty`.
- WSL Debian full workspace: `cargo test --locked --workspace --no-fail-fast` exit 0:
  **4761 passed, 0 failed, 55 ignored** (85 result lines).
- Hosted CI for `4135a0346953047088332433b0ae6f20fc134295`: Wallet regressions
  **52177773599 success**; Linux UI regressions **52177773268 success**; Quality gates
  **52177773275** Linux workspace **success**, Windows authentication guard **success**.
- Isolated-profile release CLI smoke (`RCOMMANDER_CONFIG_DIR` temp dir, clean binary):
  `providers list --json`, `providers guide-tree --json`, `resources status --json`,
  `config list --level=simple --json` all exit 0; temporary profile contained only
  `session.sqlite3` plus smoke output; owner profile untouched.

**Remaining limitations / unverified.**
- Only local bundled SQLite is implemented; no PostgreSQL/MariaDB/MSSQL drivers, no full
  SessionStore API, no migration of existing workload journals/conversation history.
- Integrity digest is unkeyed (checksum, not keyed authenticity); database file is not encrypted
  at rest; OS profile permissions are the confidentiality boundary. Live revalidation and owner
  approval remain the security authority.
- Startup recovery synchronously processes bounded first pages (200); very large pending sets
  would need a paged/background sweeper in a later milestone. Retention has no archival/admin UI.
- Durable restart revert depends on existing configuration-history backup; action-only repairs
  are not revertible; provider functional verification remains an explicit later step (status
  recorded pending). No cross-agent delegation/replay/full Workplace UI/MCP-ACP.
- No live provider or release/tag/publish was performed; fixture-verified only.
- Environment note: E: drive was at 100% with a 241.5 GiB `target/` build-artifact cache before
  verification; `cargo clean` removed only build artifacts (no tracked/user data), restoring
  ~214 GiB free space before the clean gates/release build.

**Integration state / next step.** Implementation commit `4135a0346953047088332433b0ae6f20fc134295` is pushed to `origin/main`
  and hosted gates are reported above; this status/handoff documentation commit follows on
  `main` and is pushed without changing the verified code tree. Next bounded milestone is not
  started; awaiting owner direction. Review hosted CI for the final pushed SHA in the handoff
  response.

**Recommended next bounded milestone (not started).** 2E.2: durable shared task/attempt records
(consolidating wait/recovery references under the SessionStore contract without replacing the
existing workload journal) plus a read-only Workplace owner view over the 2E.1 query contract;
no autonomous replay, cross-agent delegation or external DB drivers until separately approved.

## 2026-12-27 — Milestone 2D.2: Contextual repair proposals and assisted configuration recovery

## 2026-12-27 — Milestone 2D.2: Contextual repair proposals and assisted configuration recovery

**1. What was implemented.**
- The Setup Guide assistant can prepare typed repair proposals for the diagnosed connection when
  the owner explicitly requests a repair (conversation in EN/CZ/AR or **Prepare a repair**) and
  has granted the independent `provider.repair.propose` permission. Read-only turns keep the
  five read-only tools; the assistant identity remains `setup.guide.assistant`; nothing is
  approved/applied/reverted by the assistant.
- Contextual least-privilege permission prompt (who/connection/why/allowed/prohibited/expiry) with
  allow / open detailed permission settings / continue manual / decline. Grants are assistant- and
  connection-scoped, one hour, reuse an existing valid repair grant (including split read-only +
  repair grants) without extending/widening, and respect immediate revocation/expiry.
- Per-turn staging `AgentProposalRegistry`; only an accepted non-cancelled turn revalidates and
  publishes the original runtime-held typed proposals. The model receives only compact ids/
  summaries, never full patches, bindings or fingerprints; model-authored patch/JSON arguments are
  rejected as `invalid_arguments`.
- Contextual Setup Guide proposal cards (new `ui/agent_proposal_view.rs` shared with Options →
  Security): basic problem/solution/connection/model/benefit/change/reversibility/status/validity/
  recommendation, progressive technical details (current/proposed masked values, evidence,
  assumptions, unknowns, affected settings, verification, proposal id/grant/baseline/credential
  generation/definition, logical assistant, serving model), and owner actions (review/apply or
  review recommendation, reject, open manual settings, return to Guide chapter, revert, explicit
  metadata-only verify, fresh repair/diagnosis). Unknown/stale/revoked/expired/changed/rejected/
  action-only states are explained without effects; alternatives are listed with one recommended
  and mutual invalidation; action-only proposals never execute external operations.
- EN/CS/AR strings in both locale trees (78 new keys per locale, 3,535 lines total), RTL card
  rendering, wrapped/selectable/scrollable UI, 15 new deterministic integration tests plus runtime
  tests (see docs).

**2. Existing infrastructure reused.** `rc-runtime::agent_provider_tools` passive tool service,
`ProviderToolContext`, envelopes and `AgentProposalRegistry`/`review_proposal`;
`provider_diagnostics::{diagnose_provider, propose_repairs, apply_repair, revert_repair}` and the
shared `passive_diagnostic_environment`; `configuration::{revision, read_value, propose, apply}` +
`ApplyReceipt`; `rc_core::agent_tools` scoped grants/permission store; `AuditSink` hash chain;
`setup_assistant` bounded loop/context budgeting; existing Options → Security review section and
`start_provider_verification(..., metadata_only())`; existing admitted `Dispatcher`/quota/remote
consent. No parallel repair engine, config/permission store or proposal registry was introduced.

**3. Defects discovered and corrected.**
- Deterministic `repair_id(kind, connection, target, revision)` collided on repeated preparation
  (after rejection, grant replacement, another agent/session, config change or registry eviction),
  risking association with an older binding/terminal state. Fixed with a fresh per-preparation
  unique suffix; regression tests (`repeated_preparation_never_reuses_an_older_proposal_binding_or_state`,
  `proposal_registry_tracks_review_states_without_overwriting_original`, integration rejection
  test).
- `setup_assistant_grant_repair_access` created a duplicate grant when read-only and repair
  permissions were split across grants; now reuses the valid repair grant without extending or
  widening it.
- Provider chapter descriptions include the configured endpoint, which can carry URL credentials/
  query tokens, and reached assistant context/UI. Fixed with URL credential/query scrubbing in the
  model context snapshot, runtime `context_message`, Setup Guide chapter display and audit-safe
  fields; runtime test `context_message_scrubs_url_credentials_and_query_secrets_from_provider_text`.
- Owner decision audit notes had a duplicated `status=status=` prefix and could truncate
  `decision=owner` for long unique ids; status/decision now lead the bounded note.

**4. Commits and remote state.** `main`, based on `96f602c76a17602480a7a52ce8e15ad773db9cf4`:
- `9383c9dc` — implementation, UI, locales, tests, design/assessment docs, plan/status updates.
- `390164b1` — status/handoff verification evidence; pushed to `origin/main` (remote HEAD verified
  `390164b12bc5bd9f88a4cee6770fa1ebee7737d3`).
- This final documentation-only verification commit (release/CI evidence) is pushed on `main`; its
  hosted CI is verified and reported in the handoff response.

**5. Local verification.**
- Windows focused: `cargo fmt --all --check` clean; strict clippy for `-p rc-core -p rc-runtime -p
  rcommander --all-targets -- -D warnings` clean; `rc-runtime --lib setup_assistant::tests` 11/11;
  `rc-runtime --lib agent_provider_tools::tests` 28/28; `rcommander --test setup_assistant_repair`
  15/15; `--test setup_guide_assistant` 13/13; `--test i18n_keys` 5/5; `--test agent_provider_tools`
  7/7; `rcommander --lib ui::dialogs::plugins_tests` 7/7.
- Windows full workspace on clean `9383c9dc`: `cargo test --locked --workspace --no-fail-fast`
  **4612 passed, 0 failed, 45 ignored**, exit 0 (69 Running targets / 83 result blocks including
  doctests); `cargo test --locked --workspace --all-targets --no-fail-fast` **4589 passed,
  0 failed, 45 ignored**, exit 0 (`ui_smoke` 140 passed / 0 failed / 1 ignored;
  `setup_assistant_repair` 15/15); full workspace clippy `-D warnings` clean; fmt clean.
- WSL Debian (healthy WSL2, `rustc 1.101.0`, reused `~/.cache/rc-2c1-target`, isolated config):
  `cargo test --locked --workspace --all-targets --no-fail-fast` **4695 passed, 0 failed,
  55 ignored**, exit 0 (69 targets); `cargo test --locked --workspace --no-fail-fast` **4718
  passed, 0 failed, 55 ignored**, exit 0 (83 result blocks including doctests).
- Clean-HEAD release build on committed `390164b1` (clean tree):
  `CARGO_BUILD_JOBS=6 cargo build --locked --workspace --release` exit 0 (4m27s);
  `target/release/rcommander.exe --version` =
  `rcommander 20261227-190056-0.1.0-alpha-local (commit 390164b12bc5)` no `+dirty`.
  Isolated-profile release CLI smoke (`RCOMMANDER_CONFIG_DIR` temp): `providers list --json`
  (`connections: []`), `providers guide-tree --json`, `resources status --json`,
  `config list --level=simple --json` all exit 0; profile directory stayed empty; owner profile
  untouched.
- Hosted CI for `390164b1` (contains `9383c9dc`): Quality gates run **52156963500 success**
  (Linux workspace tests/clippy/release build + Windows authentication guard); Linux UI
  regressions run **52156963537 success**. This final docs commit CI is reported in the handoff
  response.

**6. Remaining limitations.** Proposal registry/assistant state are session/process-local; restart
or eviction drops pending proposals (UI explains honestly; no durable persistence in scope).
Assistant answers are non-streaming; panel is bounded/scrollable. Verification after apply is an
explicit owner metadata-only check; no automatic paid inference, downloads or active provider
operations. Remote help gets the compact proposal summary (including proposed correction URL when
applicable) only after explicit per-model consent. Loopback fixtures verify real dispatch/approval
paths offline; live provider reachability is only observable through worker failure or explicit
verification. No autonomous configuration changes, MCP/ACP, Workplace, SQL knowledge storage,
plugins or media generation were started.

**7. Engineering assessment.** Separate concise document:
[Docs/AgentCooperationAssessment-2026-12-27.md](Docs/AgentCooperationAssessment-2026-12-27.md).
It answers the eight cooperation questions, separating verified implementation facts,
observations and recommendations (five-role binding model, generic proposal lifecycle, durable
handoff fields, Workplace card model, SQL procedure catalogue/versioning, and what would make a
hosted RCommander agent's work easier).

**8. Recommended next bounded milestone.** A narrow **2E.1 durable proposal/task checkpoint
store**: SQLite-backed, versioned, owner-reviewable records that preserve the exact typed
proposal reference, fingerprints, state, receipt and invalidation reason across restart/handoff
with the same revalidation rules (no autonomous apply, no new provider operations), plus a
read-only Workplace proposal card read model fed by the same registry/service. Do not begin it
automatically; the owner decides scope and timing.

## 2026-12-27 — Milestone 2D.1: Contextual Setup Guide Assistant

**Goal.** Implement the first read-only contextual Setup Guide assistant with deterministic
offline/manual assistance, a distinct logical assistant identity, scoped temporary read-only
permissions, bounded compact context/tool results, temporary local/remote provider help with
explicit consent and return, EN/CS/AR RTL UI, and resolve the two remaining Windows workspace
test failures in a separate verified commit. Record the owner-approved memory-storage (AM.5)
and Workplace roadmap directions as documentation only. Do not start 2D.2, MCP/ACP, plugins,
durable task handoff or media generation.

**Branch / commits.** `main`, pushed to `origin/main`:
- `d9f533e5` — deterministic synchronization fixes for the two §0 Windows test failures
  (test-only; no production concurrency defect found).
- `f8b9d4b5` — clear inherited nonblocking mode on MCP loopback fixture socket (test-only
  fixture race found in the subsequent full Windows run).
- Next implementation commit (below) carries 2D.1 code, locales, tests, design doc,
  plan/status/handoff updates.

**Changed / new files.**
- New: `crates/rc-runtime/src/setup_assistant.rs`,
  `crates/rcommander/src/model/setup_assistant.rs`,
  `crates/rcommander/src/ui/setup_assistant_view.rs`,
  `crates/rcommander/tests/setup_guide_assistant.rs`,
  `Docs/SetupGuideAssistant-2026-12-27.md`.
- Changed: `crates/rc-core/src/agent_tools.rs`,
  `crates/rc-runtime/src/lib.rs`,
  `crates/rcommander/src/model/mod.rs`,
  `crates/rcommander/src/ui/{app.rs,mod.rs,setup_guide_view.rs,setup_assistant_view.rs}`,
  `crates/rcommander/tests/i18n_keys.rs`,
  `{locales,crates/rc-i18n/locales}/{en,cs,ar}.toml`,
  `ImplementationPlan.md`, `ImplementationStatus.md`, `DevelopmentHandoff.md`.
- Test-only: `crates/rcommander/src/model/{hf_download.rs,mcpservers.rs}`,
  `crates/rcommander/tests/provider_capability_inspection.rs`.

**Decisions.**
- Assistant identity is a stable logical id independent of serving model; serving model id is
  audit/display only. Reused 2C/2C.1 grant store, passive tools, diagnostics, audit sink and
  admitted dispatcher — no parallel permission system, tool engine or provider stack.
- Temporary grant is read-only, assistant-agent scoped, connection-scoped (or guide-only),
  expires after 1 h, reuses valid grants, is visible with scope/expiry and revocable; 2D.1
  never offers repair proposals or active operations.
- Deterministic prechecks and always-visible manual Guide/diagnosis mean zero-provider,
  offline, denied/revoked, unreachable, remote-unconsented and small-context cases never
  require AI and never start network/inference implicitly. Opening/navigation/provider choice
  are passive.
- Temporary helping provider is session-only (never persisted, never changes chat routing),
  local options first, broken target connections excluded, remote options require explicit
  per-model consent and existing dispatcher admission/quota/wallet controls; original
  selection preserved and revalidated before explicit return; manual exit always available.
- Context is compact/typed; prompt estimation includes tool schemas; history and tool results
  are bounded and obsolete tool exchanges pruned consistently; full evidence remains in audit
  and UI traces. Small (2048) and larger (8192) windows tested.

**Verification (focused, isolated temp profiles and loopback fixtures only; no live
providers/paid inference/downloads).**
- `cargo fmt --all --check` clean; strict clippy for `-p rc-core -p rc-runtime -p rcommander
  --all-targets -- -D warnings` clean.
- `rc-runtime --lib setup_assistant` 7/7; `rc-runtime --lib agent_provider_tools` 24/24;
  `rc-core --lib agent_tools` 8/8; `rcommander --test setup_guide_assistant` 13/13;
  `rcommander --test agent_provider_tools` 7/7; `rcommander --test i18n_keys` 5/5.
- Full Windows workspace pre-fix run: 82 targets, 4589 passed / 1 failed (mcpservers fixture
  race, fixed in f8b9d4b5) / 45 ignored; the two §0 tests passed in that full run and 5/5
  isolated repeats.
- Clean-HEAD local verification (implementation commit `5902186c`; test follow-up `79845337`):
  - Windows `cargo test --locked --workspace --all-targets --no-fail-fast`: 68 targets,
    4567 passed / 0 failed / 45 ignored, exit 0.
  - Windows `cargo test --locked --workspace --no-fail-fast` (with doctests): 82 targets,
    4590 passed / 0 failed / 45 ignored, exit 0. `ui_smoke` 140 passed / 0 failed / 1 ignored.
  - WSL Debian full workspace (`CARGO_TARGET_DIR=$HOME/.cache/rc-2c1-target`,
    `CARGO_INCREMENTAL=0`, isolated `RCOMMANDER_CONFIG_DIR`): 82 targets, 4696 passed /
    0 failed / 55 ignored, exit 0.
  - `cargo fmt --all --check` clean; full workspace
    `cargo clippy --locked --workspace --all-targets -- -D warnings` clean.
  - Release build clean `5902186c`: exit 0, version
    `rcommander 20261227-142351-0.1.0-alpha-local (commit 5902186c8bca)` (not dirty);
    isolated-profile CLI smoke passed for `providers list --json`,
    `providers guide-tree --json`, `resources status --json`,
    `config list --level=simple --json`; profile stayed empty and owner profile untouched.
  - Hosted CI: `d9f533e5` Quality gates 52115129060 success; `5902186c` Linux UI regressions
    52120920933 success; Quality gates 52120920861 Linux workspace failed in the Unix
    `llama_cpp::tests::early_exit_and_startup_timeout_are_typed_and_leave_no_child` fixture
    (loaded-runner scheduling race around the 2 s startup window) and was cancelled when the
    test follow-up was pushed. `79845337` strengthens assistant evidence pruning coverage and
    uses a 10 s fixture window (assertion unchanged). Hosted CI for `79845337`: Quality
    gates run 52124583603 **success**, Linux UI regressions run 52124583655 **success**.
  - A final documentation-only status/handoff commit follows on `main`; its hosted CI is
    verified and reported in the handoff response.

**Limitations / next step.**
- Assistant answers are non-streaming in 2D.1; panel is bounded/scrollable at small heights;
  live provider reachability is only known on worker failure (deterministic fallback).
- Recommended next milestone after 2D.1 verification: 2D.2 contextual repair-proposal
  preparation/presentation over the existing manual review, as authorized by the owner;
  do not start automatically without owner direction.

## 2026-12-27 — Milestone 2C.1: Scoped agent permissions, human repair review and independent configuration recovery

**Goal.** Extend the 2C passive provider tools with explicit connection- and agent-scoped
owner permission management, a clear separation between the requesting agent and its
serving model, an owner review surface over runtime-held original typed repair proposals
(approve/apply, reject, open manual settings, revert) with full revalidation and audit, and
safe independent configuration recovery that preserves global invariants and unrelated
invalid states. Milestone 2D was assessed separately and not started.

**Branch / commits.** `main`, based on `0752bf7249f4`, pushed to `origin/main`:
- `5dda4911a39dbe4c94c2dca0babc02cf26e638d2` — Milestone 2C.1 implementation, tests, locales,
  docs, plan/status/handoff.
- This docs-only verification/CI update follows on `main`.

**Changed / new files.**
- New: `Docs/AgentPermissionsAndRecovery-2026-12-27.md`,
  `Docs/Milestone2DSetupAssistantAssessment-2026-12-27.md`.
- Changed: `crates/rc-core/src/{agent_soul.rs,agent_tools.rs,model_catalog.rs}`,
  `crates/rc-runtime/src/{agent_provider_tools.rs,agent_provider_tools/tests.rs,configuration.rs,native/provider_tools.rs}`,
  `crates/rcommander/src/model/{agent_provider_tools.rs,agentflow.rs,dialogs.rs,mod.rs,provider_guide.rs,souls.rs}`,
  `crates/rcommander/src/ui/dialogs.rs`, `ui/dialogs/plugins_tests.rs`,
  `crates/rcommander/tests/agent_provider_tools.rs`,
  both locale trees `{locales,crates/rc-i18n/locales}/{en,cs,ar}.toml`,
  `ImplementationPlan.md`, `ImplementationStatus.md`, `DevelopmentHandoff.md`.

**Decisions.**
- Agent scope is an additive field on the existing grant store (`agents` +
  `allow_any_agent`), not a new identity/permission system. Missing fields in 2C settings
  deserialize as profile-wide (`true`), preserving prior effective scope. Logical identities
  reuse `chat` (SOUL key), the Bootstrap qualification and explicit existing ids; the serving
  catalogue model is audit/display only. Legacy agent-less authorization accepts only broad
  grants; tools use `authorize_for`/`revalidate_for` with the live agent.
- The owner UI creates new grants from explicit form choices (never widens an existing one);
  individual/collective revocation updates the live store and options draft. Progressive
  disclosure keeps ordinary use simple; validation errors grant nothing.
- Original typed proposals live in `AgentProposalRegistry` (session-scoped, bounded 64),
  published only after authorization/revalidation; duplicate id does not overwrite. Owner
  actions address ids and apply the stored original; registry integrity rejects changed
  copies. `ProposalBinding` adds preparing agent and serving model; existing fingerprint,
  credential-generation, grant and baseline revalidation remains authoritative before apply.
  `ApplyReceipt`/revert behavior preserved; owner decisions add `agent-repair:apply|reject|revert`
  hash-chained audit events (no values/URLs/secrets).
- Independent recovery is implemented as baseline-vs-candidate catalogue finding comparison
  (`CatalogFinding` multiset subset) in both `propose` and `apply`; existing `validate()`
  stays unchanged, unrelated findings remain visible, global invariants are still enforced
  with explicit finding detail/subject on refusal.

**Verification (implementation SHA `5dda4911a39dbe4c94c2dca0babc02cf26e638d2`).**
- Preliminary: `origin/main` = `0752bf7249f4`; hosted CI 0752bf72 Quality gates
  52094941125 success; 2C b19fb30e Quality gates 52091334107 + Linux UI regressions
  52091334090 success. WSL health check passed (ext4 rw, 897G free, `/mnt/e` 29G free,
  home writable, no current-boot I/O/read-only errors); previous WSL incremental cache in
  `~/.cache/rc-2c-target` caused a rustc 1.101.0 ICE, so a fresh `~/.cache/rc-2c1-target`
  with `CARGO_INCREMENTAL=0` was used without deleting user data or resetting the distro.
- `cargo fmt --all --check` clean; `cargo clippy --locked --workspace --all-targets -- -D warnings`
  exit 0.
- Focused: rc-core agent_tools 8/8, model_catalog 12/12; rc-runtime agent_provider_tools
  24/24, configuration 21/21; rcommander model agent_provider_tools 6/6,
  `ui::dialogs::plugins_tests` 7/7, integration `agent_provider_tools` 7/7, `i18n_keys` 5/5.
- Windows 11 clean full workspace (isolated profile, no concurrent builds, `--no-fail-fast`):
  4568 passed / 2 failed / 45 ignored / 81 targets. The two failures are pre-existing
  timing/race-sensitive tests unrelated to 2C.1 (`model::hf_download::tests::queue_defaults_to_one_transfer_and_recovers_the_whole_queue_after_restart`,
  `provider_capability_inspection::cancelled_metadata_attempt_cannot_overwrite_or_remove_retried_evidence`);
  both passed immediately in isolation (1/1 each). All 2C.1 tests passed; rc-research
  135/135 passed (instability not reproduced). An earlier concurrent run had additional
  timeout failures in clipboard/broker tests, all passing in isolation.
- WSL Debian 13 Rust 1.101.0 full workspace clean run: Debian 13 Rust 1.101.0 full workspace clean run with fresh target and `CARGO_INCREMENTAL=0`: **4676 passed / 0 failed / 55 ignored / 81 targets**, exit 0 (Unix-only tests included; ignore counts differ from Windows).
- Release workspace build finished (6m 02s under initial load); release CLI smoke on
  isolated profile succeeded (`--version`, providers list ok/empty, resources status
  process-local, guide-tree ok/passive/19 chapters, config list ok).
- Hosted CI on `5dda4911a39dbe4c94c2dca0babc02cf26e638d2`:
  [Quality gates run 52105677289](https://github.com/afrowaveltd/RCommander/actions/runs/52105677289)
  succeeded; [Linux UI regressions run 52105677338](https://github.com/afrowaveltd/RCommander/actions/runs/52105677338)
  succeeded. Remote contains the implementation commit (`origin/main` confirmed after push).

**Remaining limitations / unverified.**
- Proposals are session-scoped and not persisted; restart clears them.
- Owner review lives in `Options → Security`; dedicated Setup Guide/chat surface is 2D.
- Revert follows the existing `ApplyReceipt` rule: a later settings edit (including grant
  creation/revocation, which writes settings) makes revert stale instead of overwriting newer
  settings.
- Independent recovery compares model-catalogue validation findings; there was no separate
  general settings validator. New global invariants must be expressed as findings.
- No live provider/engine/cloud contact, paid inference, download or publication; MCP/ACP,
  active provider management and 2D are not started. Full clean Windows workspace still has
  the two unrelated pre-existing flaky tests above; hosted CI is the final cross-platform
  gate for the pushed revision.

## 2026-12-27 — Milestone 2C: Agent-facing provider inspection, diagnostics and typed repair proposals

**Goal.** Let authorized agents passively inspect provider connections/models, reuse the staged
diagnosis, traverse the Setup Guide, read permitted process-local resource state and prepare
typed reviewable repair proposals — under separate scoped typed permissions, with immediate
revocation, revalidation before publication, passive guarantees, audit and stale-proposal
protection, without touching GUI/CLI facts or introducing parallel services.

**Branch / commits.** `main` (commits and remote integration recorded after verification below).

**Changed / new files.**
- New: `crates/rc-core/src/agent_tools.rs`,
  `crates/rc-runtime/src/agent_provider_tools.rs` + `agent_provider_tools/tests.rs`,
  `crates/rc-runtime/src/native/provider_tools.rs`,
  `crates/rcommander/src/model/agent_provider_tools.rs`,
  `crates/rcommander/tests/agent_provider_tools.rs`,
  `Docs/AgentProviderTools-2026-12-27.md`, `Docs/AgentToolingEngineeringReview-2026-12-27.md`.
- Changed: `crates/rc-core/src/{lib.rs,config.rs}`,
  `crates/rc-runtime/src/{lib.rs,native/mod.rs}`,
  `crates/rcommander/src/model/{mod.rs,policy.rs,toolchat.rs,capabilities.rs,provider_guide.rs}`,
  `crates/rcommander/src/ui/dialogs.rs`,
  both locale trees `{locales,crates/rc-i18n/locales}/{en,cs,ar}.toml`,
  `ImplementationPlan.md`, `ImplementationStatus.md`, `DevelopmentHandoff.md`.

**Decisions.**
- Separate `AgentToolPermission`/grant model in `rc-core` (not `policy::Operation`) because
  passive reads of private provider configuration/evidence need per-purpose, per-connection
  scopes; `provider.active.operation` is reserved and never implied by a read grant.
- One headless passive service; native tools are thin adapters; broker still admits all calls
  and quotes results as data; results carry `content_trust: data_only`.
- Permission-gated offering: a provider tool is only offered to chat when its permission is
  granted (keeps small-context chat unchanged; capability catalogue still lists all six with
  permission hints); the service re-authorizes every call regardless.
- Results computed then revalidated against the live shared permission store before publication;
  revocation while pending returns `grant_revoked` with `data: null`; collection tools re-check
  per-item scope; connection-scoped grants never reveal other connection ids.
- Untrusted provider/Guide/diagnostic text bounded, control characters stripped, URLs scrubbed
  (userinfo/query/fragment removed) before returning; audit notes carry only stable codes,
  identity, permission, grant, target, status and proposal ids — no secrets/endpoints/details.
- Proposals bind connection/model fingerprints, credential generation, grant id, baseline
  revision; stale/revoked/expired are refused without effects; action-only has no patch; never
  applied automatically; human-review apply uses existing `ApplyReceipt`/revert contract.
- Guide traversal is bounded and recursive by chapter id; SIMPLE/ADVANCED/FULL change display
  only; connection-scoped grant hides other connections' chapters.

**Commits / remote.** `main`, pushed to `origin/main`:
- `b19fb30e5ccb8cbfda7d057a3be0e9c7641cce5f` — Milestone 2C implementation, tests, locales,
  docs (tool contracts, acceptance mapping A–Q, engineering review notes).
- This docs-only verification/handoff update follows on `main`.

**Verification (code SHA `b19fb30e5ccb8cbfda7d057a3be0e9c7641cce5f`).**
- `cargo fmt --all --check` — clean.
- `cargo clippy --locked --workspace --all-targets -- -D warnings` — exit 0.
- Full workspace Windows 11, isolated profile: first run exit 0; repeat run 4554 passed /
  1 failed (pre-existing `rc-research` flake `a_retrieval_records_reproducible_evidence`, passes
  on isolated rerun) / 45 ignored / 81 targets.
- Focused: rc-core agent_tools 5/5, rc-runtime agent_provider_tools 20/20 + native 2/2,
  model bridge tests 4/4, integration `agent_provider_tools` 6/6, `i18n_keys` 5/5.
- Release workspace build exit 0; release CLI smoke on isolated profile exit 0 (providers list,
  models list, resources status process-local scope, guide-tree ok/passive, config list).
- WSL Debian 13 Rust 1.101.0: focused 2C tests passed; full WSL workspace run hit a WSL
  filesystem I/O error (`Input/output error` / read-only fs) — environment, not a test failure;
  hosted Linux CI covers Linux workspace.
- Hosted CI on `b19fb30e5ccb8cbfda7d057a3be0e9c7641cce5f`:
  [Linux UI regressions run 52091334090](https://github.com/afrowaveltd/RCommander/actions/runs/52091334090)
  succeeded; [Quality gates run 52091334107](https://github.com/afrowaveltd/RCommander/actions/runs/52091334107)
  succeeded (Linux workspace format/contracts/full tests/clippy/release + Windows
  authentication guard; opt-in jobs skipped as configured).

**Remaining limitations / unverified.** No live provider/engine/cloud contact, paid inference,
download or publication; only loopback/file fixtures. No apply-UI for agent proposals (existing
Guide/Providers repair UI is the human-review surface); UI grants any-connection read scopes
only (finer scopes via settings/tests are honoured); ungranted tools are discoverable but not
offered directly; WSL full workspace gate not completed locally (hosted Linux CI instead); no
MCP/ACP/Guide-assistant integration and no 2D work started. Future-tool recommendations are
separate in `Docs/AgentToolingEngineeringReview-2026-12-27.md`.

## 2026-12-27 — Milestone 2B.1: Background discovery and resource-aware verification

**Goal.** Move interactive provider model discovery off the UI thread and make explicit Test
inference resource-aware through one shared coordinator, with Wait/Defer/Cancel choices,
fenced cancel/retry behavior and honest process-local boundaries, without breaking existing
provider, chat, quota, privacy or workspace behavior.

**Branch / commits.** `main`, pushed to `origin/main`:
- `ec68d4ff6454cb2aee632545d4c72241521fe2d2` — implementation + docs + tests/locales/plan.
- `6ef013af813f58c8505f89b1e24caa9c59161be3` — UI repaint scheduling while provider jobs/resource
  waits are pending (final code SHA verified locally and in hosted CI).
- This docs-only handoff/status commit follows on `main` (no code change).

**Changed / new files.**
- New: `crates/rc-runtime/src/verification_admission.rs`,
  `crates/rcommander/src/model/provider_discovery_job.rs`,
  `Docs/BackgroundDiscoveryAndResourceVerification-2026-12-27.md`.
- Changed: `crates/rc-runtime/src/{lib.rs,resource_coordination.rs}`,
  `crates/rcommander/src/model/{mod.rs,provider_guide.rs,provider_inspection.rs,provider_verification_job.rs,routing.rs,setup_guide.rs,workloadpane.rs}`,
  `crates/rcommander/src/ui/{app.rs,model_library_view.rs,provider_view.rs,setup_guide_view.rs}`,
  `crates/rcommander/src/diagnostics_cli.rs`,
  `crates/rcommander/tests/provider_capability_inspection.rs` (8 → 22 tests),
  both locale trees `{locales,crates/rc-i18n/locales}/{en,cs,ar}.toml`,
  `ImplementationPlan.md`, `ImplementationStatus.md`, `DevelopmentHandoff.md`,
  `Docs/{HermesInteroperability,ResourceCoordination,DynamicProviderSetupGuide}-2026-12-*.md`.

**Decisions.**
- Discovery worker only collects; owner thread validates binding + credential generation +
  remote permission and merges via existing `providers::observe` into the current catalogue.
  Per-connection job, attempt id, states; duplicate clicks one call; stale/cancelled results
  never publish or write evidence. Synchronous Options draft and post-install/remove callers
  stayed transactional and are named in the design doc.
- `ResourceCoordinator::recheck` semantics fixed to fail with `ReservationMissing` for unknown/
  released/terminal claims; all callers reviewed; regression test added before fix.
- Model owns one shared `Arc<Mutex<ResourceCoordinator>>` for local verification and Guide.
  CLI labels its fresh process-local scope explicitly (`reservation_scope=process_local`,
  `cross_process_reservations_visible=false`).
- Verification route from resolved binding, never URL: metadata/cloud/local; loopback cloud
  keeps cloud permission/quota and reserves no local memory; no fallback.
- Local demand uses `estimated_need_bytes` with provenance; unknown demand/VRAM telemetry are
  separate blocks with Wait/Defer/Cancel, never zero; waiting holds no reservation/slot/lock/
  generation timeout; wake revalidates target/credential/auth/cancel/busy, admits once, then
  fresh pre-dispatch recheck; lease owned by worker until exit/unwind.
- Per-attempt scratch with RAII cleanup and owner-thread merge prevents old workers overwriting/
  removing new evidence; ledger effects retained; existing 1..=64 token bound preserved.
- Hermes working-session review added to `Docs/HermesInteroperability-2026-12-27.md` (verified
  mechanisms vs observations vs hypotheses); no live MCP/ACP integration implemented.

**Verification (final code SHA `6ef013af813f58c8505f89b1e24caa9c59161be3`).**
- `cargo fmt --all --check` — clean.
- `cargo clippy --locked --workspace --all-targets -- -D warnings` — exit 0.
- `cargo test --locked --workspace --no-fail-fast` (Windows 11, isolated `RCOMMANDER_CONFIG_DIR`)
  — **4518 passed / 0 failed / 45 ignored / 80 targets**; includes full `ui_smoke`.
- Same full workspace in WSL Debian 13, Rust 1.101.0, isolated profile/target —
  **4624 passed / 0 failed / 55 ignored / 80 targets**.
- Focused: `provider_capability_inspection` 22/22, `verification_admission` 6/6,
  `resource_coordination` 10/10, `i18n_keys` 5/5, setup-guide UI smoke 1/1, shared-resource
  Guide test 1/1.
- `CARGO_BUILD_JOBS=6 cargo build --locked --workspace --release` — exit 0 (full 6m21s; final
  rebuild 3m45s).
- Release CLI smoke isolated profile: `--version` (`commit 6ef013af813f`),
  `resources status --json`, `providers guide-tree --json` (`ok/passive`),
  `providers list --json`, `config list --level=simple --json` all exit 0; owner
  `settings.toml` SHA-256 unchanged (`206e67ec…8a`).
- Hosted CI on `6ef013af`: Linux UI regressions run `52030234277` success; Quality gates run
  `52030234276` success (Linux workspace format/tests/clippy/release + Windows auth guard;
  opt-in SFTP/snapshots/artifact skipped as configured).

**Deliverables / evidence.** All code, tests, EN/CS/AR locale updates (both trees), design and
acceptance matrix in `Docs/BackgroundDiscoveryAndResourceVerification-2026-12-27.md`, Hermes
review in `Docs/HermesInteroperability-2026-12-27.md`, updated plan/status. Logs on this machine:
`%LOCALAPPDATA%/Temp/rc_2b1_workspace2.log`, `rc_2b1_release2.log`, `rc_2b1_clippy.log`;
WSL `/tmp/rc_2b1_wsl2.log`. Isolated test/release profiles only; owner profile untouched.

**Known risks / unverified.** No live provider/cloud/Strata/LocalMaxxer/Ollama/service test;
fixtures only. No cross-process resource visibility/daemon. No forced-CPU fallback path (insufficient
VRAM → Wait/Defer/Cancel; unknown size blocks explicitly). No durable cross-restart task/wait
registry or automatic replay; no parent/child handoff, agent tools, AI Guide assistant,
executable plugins, LocalMaxxer management plugin, resident-model movement, FamilyHouse cleanup or
live Hermes/MCP/ACP integration (all out of scope). `Model` has one active provider verification
at a time; one discovery job per connection. Remaining synchronous listing paths named in the
design doc. This docs-only handoff commit triggers its own hosted CI after the verified code SHA;
check that run on the final docs commit if needed.

**Blockers.** None for 2B.1.

**Integration state.** Code committed and pushed to `origin/main`; both required hosted checks
passed on `6ef013af813f58c8505f89b1e24caa9c59161be3`; no release/tag published. Untracked
`hermes-backup-*.zip` and `package-lock.json` were deliberately left untouched/uncommitted.

**Next recommended step.** Stop here per owner direction (last assignment of the day). Next
scoped slice in the plan is 2C: expose provider inspection/diagnosis/proposals via scoped agent
tools with identical results, denial without effects and audit; keep P2/HERM.3 handoff and the
recorded follow-ups separate.

## 2026-12-27 — Next assignment, 2B.1 (planning only)

Use [the 2B.1 brief](Docs/ProviderJobs-2026-12-27.md) for the next implementation. Start from
the current remote main, including [Hermes interoperability research](Docs/HermesInteroperability-2026-12-27.md).
Do not repeat or republish 2B. Its final hosted checks on `e85e84fd` both succeeded. The full
local Windows 2B run still records one isolated-pass loopback failure. Preserve that distinction.
The next slice covers interactive discovery and resource-aware Test inference. Full cross-agent
handoff, residency policy, live Hermes interoperability and 2C/2D remain separate follow-ups.

## 2026-12-26 — Milestone 2B: Dynamic Provider Setup Guide, Diagnostics and Verification

Status updated 2026-12-27. Release build and CLI smoke completed. Both final hosted checks
passed on `e85e84fd`. See the 2B entry in [ImplementationStatus.md](ImplementationStatus.md) and
[Docs/DynamicProviderSetupGuide-2026-12-26.md](Docs/DynamicProviderSetupGuide-2026-12-26.md).

Changed:
- New `crates/rc-runtime/src/provider_setup.rs` (dynamic Guide tree, declarative plugin chapters,
  search, level filtering, 5 unit tests).
- New `crates/rc-runtime/src/provider_diagnostics.rs` (13-stage passive diagnosis, first blocker,
  unknown facts, typed repair proposals/apply/revert/Stale, 6 unit tests).
- New `crates/rcommander/src/model/provider_guide.rs` (Model bridge: passive tree, diagnosis,
  repairs, environment facts from files/config/evidence) and
  `crates/rcommander/src/model/provider_verification_job.rs` (worker-thread verification with
  timeout/duplicate/cancel/stale-fingerprint merge).
- `crates/rc-core/src/provider_plugin.rs` setup.chapter parsing/validation (+ test),
  `crates/rc-runtime/src/configuration.rs` new steps `ai.connection.url/executable/models_dir`,
  `ai.model.manual_id`, `ai.model.add` (+ proposal warnings), `crates/rc-llm` Strata
  `ProviderSurface` observation, `crates/rcommander` Guide/Providers UI, `Ai` task cancel, app
  polling, CLI `providers diagnosis|guide-tree`, EN/CS/AR locale additions in both trees,
  integration/UI tests, plan/status/handoff/docs.

Verification:
- `cargo fmt --all --check`: clean.
- `cargo clippy --locked --workspace --all-targets -- -D warnings`: exit 0.
- `cargo test --locked --workspace --no-fail-fast`: 4495 passed / 1 failed / 45 ignored / 80
  targets; the one failure (`rc-research` service fresh-cache Windows loopback reset) passed on
  individual rerun; all new/touched tests passed.
- Focused: `provider_capability_inspection` 8/8; runtime `provider_*` 47/47; `provider_plugin` 6/6;
  Strata 13/13; `i18n_keys` 5/5; setup-guide and dynamic-chapter UI smoke passed.


Hosted CI: Quality gates run 52016381305 on c077a061 completed success (Linux workspace and Windows authentication guard). Linux UI regressions run 52016381356 failed once in step Volume picker, settings and Markdown (exit 101; logs admin-only); all step commands and full Linux workspace suite passed locally in WSL Debian 13 (Rust 1.101); retried on the following documentation/comment commit.

Known limits / next actions:
1. Release build: `CARGO_BUILD_JOBS=6 cargo build --locked --workspace --release` exit 0
   (4m 36s). Release CLI smoke on isolated scratch profile: `--version`,
   `providers guide-tree --json` (`ok`, `passive`), `providers list --json`,
   `config list --level=simple --json` exit 0; owner `settings.toml` SHA-256 unchanged.
2. Pushed to `main`. Final [Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/52020128777) and [Linux UI regressions](https://github.com/afrowaveltd/RCommander/actions/runs/52020128723) passed on `e85e84fd`.
3. Deferred: background model discovery, full resource-admission wait/defer flow for generation
   verification, persistence of observed Strata surface, Guide-inline connection creation,
   active consumed-context measurement in Guide, executable/process plugins and LocalMaxxer
   management. No release tag/publish.

## 2026-12-26 — Priority 0 complete + provider capability vertical slice (PROV.1–PROV.4 partial)

Status: implemented and verified; commits `a7678bbe` (code + docs) and `c8e57adf` (CI-fixture
sentinel test fix) on `main`. Hosted CI green: Linux UI regressions run 51967763362 success
(`a7678bbe`), Quality gates run 51970103967 success (`c8e57adf`: Linux workspace tests + Clippy +
release build, and Windows authentication guard). Local Windows: full workspace 4454 passed /
0 failed / 45 ignored (also with an existing empty `RCOMMANDER_CONFIG_DIR` CI fixture left
untouched), release build exit 0, release CLI smoke on an isolated profile passed. Full detailed
evidence is the top section of [ImplementationStatus.md](ImplementationStatus.md).

Done:
- **Test isolation:** `rc-core/src/profile_dir.rs` (`TemporaryProfile`), `Model::boot` isolates
  automatically in unit tests (`cfg(test)`), `Model::boot_isolated` / `Model::boot_in_profile`,
  `with_strings` isolated, `RCommanderApp::new` uses `model.config_file("settings.toml")`,
  commands save uses model profile; `ui_smoke` harness re-points writer/audit on late profile
  change; `tests/test_profile_isolation.rs` sentinel regression (2 passed).
- **Config history/recovery:** `rc-core/src/config_history.rs` (8 tests), SettingsWriter
  integration, boot/CLI recovery, `rcommander config history|inspect-history|rollback`.
  Backup investigation found no extra RCommander config backups (details in status).
- **CI failures:** deterministic LocalMaxxer inspection via `InspectionEnvironment`
  (`configuration::tests` 8/8 incl. installed/missing/passive proof); mcpservers quiet-listener
  helper (1/1). Linux CI not yet observed after push.
- **Architecture + slice:** plan section (PROV/LIB/HOM/COM/SG) and six docs in `Docs/`
  (`ProviderCapabilityArchitecture`, `LocalMaxxerEngineOnly`, `SharedModelLibrary`,
  `FamilyHouse`, `CommunityHardwareProfiles`, `ArchitectureReview`). New
  `rc-core/src/provider_operations.rs` (11 tests) and `provider_plugin.rs` (5 tests);
  `tests/provider_capability_plugin.rs` synthetic external package acceptance (2 passed:
  catalogue flow + CLI inspection).

Next actions:
1. Priority 1 next slice: connect `provider_definition`/plugin manifests to the live
   `ModelCatalog`/routing path and expose `CapabilityRegistry` through the Providers view and
   typed agent/configuration operations (the CLI `providers plugins` / `providers operations`
   surface is in place); implement the process-plugin stdio hello/cancel/shutdown handshake
   with a synthetic external worker.
2. Then (needs network/upstream access, not done here): verify LocalMaxxer upstream source at a
   pinned revision before implementing any management operations or engine-only installation.
3. Continue SG.3–SG.6 Guide chapters using the operation catalogue for plugin-contributed
   settings/chapters; StorageCoordinator and FamilyHouse remain design-only until scheduled.
4. Keep the owner's real profile and running LocalMaxxer untouched during tests; use isolated
   profiles and synthetic fixtures.

## 2026-12-26 — Setup Guide foundations (POL.0c.2 / SG.1–SG.2 partial)

Status: implementation written; focused tests/clippy green; full workspace run showed only a known
nonblocking-accept flake in `model::mcpservers` (passes individually), plus fixed fonts/command
inventory regressions. Release build started at handoff; verify its log before merge. No release
tag/publish. Read the new
`## Implementation evidence` section in [Docs/SetupGuide-2026-12-26.md](Docs/SetupGuide-2026-12-26.md)
and the incident note in [ImplementationStatus.md](ImplementationStatus.md).

Implemented:
- `crates/rc-runtime/src/configuration.rs`: typed categories/steps, `list/search/inspect/propose/
  apply/revert/diagnose`, atomic non-secret `SetupProgress`, every `OptionsTab` destination covered
  (wallet page + read-only secret status added).
- `crates/rcommander/src/model/setup_guide.rs` + `ui/setup_guide_view.rs`: Guide model and two-panel
  view, welcome/language-first for fresh profile, `--setup`, menu/`cm_setupguide`, level and
  assistance choices, Back/Next/Skip/Save/Cancel/Return, preview/apply/revert, options/wallet
  jumps, LocalMaxxer fields/detect/discover/use, resource/diagnostic overview, RTL pane order.
- `rc-core` AiFonts (independent AI family/size, inherit, sanitise) + `theme.rs`/`chat_window.rs`
  scoped AI typography; `rcommander config ...` CLI and diagnostics wording; EN/CS/AR keys in both
  locale copies; tests `setup_guide::tests` (9), `configuration::tests` (8), i18n (5), ui smoke (1).

Known incident: UI smoke initially wrote the owner settings due to missing settings-writer
isolation; helper fixed, owner settings restored from archived provider/model/route evidence.
Proxy/custom appearance not recoverable; see ImplementationStatus. Never open/write a real profile
from tests; always redirect model config dir **and** `SettingsWriter`/audit before the first frame.

Next actions:
1. Check the release build log (`$TMPDIR/release-setup.log`), commit/push `main` and verify hosted CI;
   re-run the `mcpservers` flake or fix its nonblocking accept race if it recurs.
2. Complete SG.3: Ollama installation/start, HF download/register, LocalMaxxer browse-executable,
   test inference, startup/idle-unload controls, Strata wallet repair; then SG.4 bounded contextual
   assistant and temporary approved remote rescue; SG.6 transcript/tool grouping; agent typed
   operations parity.
3. Do not launch heavy inference while the owner's LocalMaxxer/Qwen is active.

## 2026-12-26 — Next integration work · POL.0c.2 Setup Guide

Use [the Setup Guide contract](Docs/SetupGuide-2026-12-26.md) and its
SG.1–SG.6 acceptance matrix. This handoff is a plan. The last production
slice and verification remain recorded under the LocalMaxxer integration.

1. Recheck current main and preserve ongoing work. Start with an offline
   failing fixture for a fresh profile and a returning owner. Map every
   OptionsTab once. Implement the headless session, paired panels and
   language-first launch. Ensure an immediate path back to both file panels.
2. Prove the same setting through ordinary Options, Guide and authorized
   agent actions using the AI font preview. Keep draft-only fields and
   outstanding changes intact. Test skip, backtrack, stale baseline,
   cross-domain conflicts, exit, resume and restart before adding installers.
3. Reuse existing provider and bootstrap paths. Enforce resource checks before
   every heavy load. Complete LocalMaxxer detection → use in chat, Ollama
   installation, HF acquisition and local registration, then Strata repair.
   Use separate, bounded helper and target bindings. Show offline remedies,
   explicit one-repair remote consent, postchecks and return to local.
4. Extend diagnostics, provider presets and chapter coverage with tests.
   Complete per-turn public summaries, tool grouping and chat continuation.
   Keep the remaining scheduler experiment, SOUL work, benchmark and routing
   history, visual transport and coding demo visible in the backlog. Check
   the actual implementation before claiming or repeating any of them.

Do not interrupt an independently running Qwen or start a competing heavy
engine during owner tests. Use isolated fixtures while busy. Track evidence
by commit, OS and entry point, especially when GUI interaction is unavailable.

## 2026-12-26 — Settings grouping, menu doors and the shared surface bar

## 2026-12-26 — Browser visible option; scenario D/E evidence; Priority 3 status

- Task Board browser form adds **Show Chrome window** (`agent.browser.visible_chrome`, draft_visible):
  Chrome opens headed (`ViewMode::Visible`) for owner observation and Takeover/Return with unchanged
  session identity/worker.
- Scheduler tests: real-Chrome user assignment change while page is loading (revise_task cancels
  wait, revised assignment completes, late browser result never overwrites) and context
  regeneration service restart persists telemetry/handoff memory/original history and continues
  at generation 2. `agent_scheduler::tests` 17/17; `context_regeneration` 6/6.
- Priority 3 (visual provider ↔ real Chrome sessions: screenshots/DOM/AX, viewport/DPI/zoom/scroll,
  stale-coordinate fence, pixel-level sensitive masking, automatic text/visual mode, real image
  input billing, AB.4 retention, embedded visible session window) is **not completed** in this
  slice. Existing foundations remain: `rc-runtime/src/visual.rs` (coordinate mapping, freshness,
  mode choice, patch token estimates, recording provider), Chrome CDP capture/AX/frame fence and
  visual loopback tests, plus the new visible Chrome toggle. Remaining work is listed in
  `Docs/VisualBrowserPlan-2026-12-26.md`.

- Windows host verification after the three commits: `cargo build --locked --release --target x86_64-pc-windows-msvc -p rcommander` exit 0 (3m 59s, commit `2826f3d2`), GUI relaunched with the new binary (pid 26620). Hosted CI and full workspace test suite were not run in this session; targeted suites and Clippy/fmt are green. GUI hand test of the new Renew context / visible Chrome controls remains for the owner.

## 2026-12-26 — Automatic working-context regeneration (Priority 2)

Full notes: [Docs/ContextRegeneration-2026-12-26.md](Docs/ContextRegeneration-2026-12-26.md).

- New `rc-runtime/src/context_regeneration.rs`: `RegenerationConfig` thresholds per default /
  model / task id or kind; `ContextRegenerationService` reuses `ContextBudgetService`
  measurement, `ChatRecoveryStore` named original-history snapshot + digest, workload ledger
  task/decision/step data, and private `KnowledgeStore` handoff memory. Structured handoff
  preserves identity/qualification, original assignment + every accepted amendment, decisions
  with valid/superseded revision scope, steps, findings, sources, open questions, dependencies,
  tools/browser session state, real budgets, history reference/digest; untrusted notes stay in a
  fenced data-only section verified not to leak into trusted sections. Failure rolls back with
  original context untouched and recorded rolled-back telemetry.
- Triggers: automatic pre-step threshold (`ProviderAction` loop), agent initiative
  `{"action":"regenerate"}` → `ProviderAction::Regenerate`, owner manual via task board
  **Renew context** button / `Model::regenerate_agent_context` /
  `AgentScheduler::regenerate_task_context`. Scheduler emits
  `SchedulerEvent::ContextRegenerated`; desktop reports localized unobtrusive notice
  `agent.notice.context_regenerated` (EN/CS/AR). Telemetry file `context_renewals.json` stores
  count, reasons, time, token cost, occupancy before/after/delta, rollback flags.
- `AgentTaskRecord` gained additive `original_prompt`, `original_revision`,
  `assignment_history` (`AssignmentChange`), scrubbed and serde-defaulted; `revise_task` appends
  every accepted revision.
- Evidence: `context_regeneration` 4/4, `agent_scheduler::tests` 16/16 (3 new regeneration tests),
  `rcommander agentflow::tests` 13/13, `i18n_keys` 5/5, Clippy `-D warnings` clean, fmt clean.
  Visual browser/MolmoWeb2 (Priority 3), desktop scheduler browser wiring and settings UI for
  renewal thresholds remain open.

## 2026-12-26 — Agent Browser multi-session runtime, background worker and scheduler tool

Full notes: [Docs/AgentBrowserMultiSession-2026-12-26.md](Docs/AgentBrowserMultiSession-2026-12-26.md).

- **Session registry + lease fencing** (`rc-runtime/src/browser_sessions.rs`): stable identity
  per session, durable record (`browser_sessions.json`), live-holder/epoch lease verification,
  expired-lease takeover with epoch bump, restart recovery (`Interrupted`, lease cleared) and
  cleanup acknowledgement before record removal. New `BrowserWorker` runs each session on its own
  thread; UI/scheduler only queue commands and read immutable snapshots + events.
- **Task Board multi-session** (`rcommander/src/model/browser_board.rs`): sessions map keyed by
  identity, independent workers/queues/sources, session selector and restart cleanup in the view,
  `agent_browser_navigate`/controls queue commands instead of blocking the UI thread, shutdown
  cleanup hook, 7 model tests including real Chrome load/revoke/Inbox-restore and two concurrent
  sessions. New i18n keys `agent.browser.{sessions,recovered,cleanup,cleanup_done,worker_failed,starting}`,
  `agent.browser.error.{active,takeover}` in en/cs/ar and both locale trees.
- **Scheduler browser tool** (`rc-runtime/src/browser_tool.rs`, `agent_scheduler.rs`,
  `agent_provider.rs`): `ProviderAction::Browser` + JSON `browser` action (open/navigate/click/
  type/scroll/back/observe/close); independent identity-bound session per task; origin allowance
  only via explicit owner-approved origins (Inbox Access with `browser.origin:<origin>`);
  every action is a durable `WaitKind::Event` so the inference slot is released while a page
  loads; bounded `BROWSER_RESULT` appendix with untrusted-data boundary; `SOURCES:` appended on
  completion; cleanup on finish/fail/restart. Tests: 4 browser_tool + 2 scheduler (fixture
  permission flow, real Chrome slow-page slot release).
- Verified on Windows: browser_sessions 3/3, browser_tool 4/4, scheduler browser 2/2,
  browser_board 7/7 (real Chrome), i18n_keys 5/5, Clippy `-D warnings` clean for rc-runtime and
  rcommander all-targets, fmt clean. Remaining: wire desktop `build_agent_scheduler` to the
  shared BrowserToolService/EgressBroker; three unrelated `browser_egress` proxy tests fail on
  this host when filtering `browser`.

`f44894e2` on `main` (pushed). Full notes: `Docs/SettingsAndSurfaceBar-2026-12-25.md`.
Options now has a task-grouped sidebar with a Credential wallet page (state/action +
links to Models, GitHub, FTP, HF) and wallet state visible from every page; every
settings page has a named command and Configuration menu entry; Security and FTP
link to the wallet and FTP opens saved connections stacked above Options. Chat,
workload, providers, billing and Model Library share one top bar: Files, Move
(swaps panels), Detach (own window) and Restore (dock back into a free panel), backed
by `model/panel_surfaces.rs`; menu files entries exist for all surfaces and hide
while unused. Verified on this Windows host: panel surface model tests 5/5,
responsiveness 14/14, i18n_keys 5/5, command_inventory 5/5, ui_smoke 133 passed / 1
pre-existing Windows-only volume-selector failure / 1 ignored, Clippy and fmt clean,
release build exit 0 and relaunched (commit `f44894e26e40`). Full lib had one
pre-existing flaky loopback HTTP test fail; passes alone. Sidebar/surface bar await
the owner's visual hand test.

## 2026-12-25 — Wallet forms open wherever a credential is needed

`550ebdf6` on `main` (pushed). Full notes:
`Docs/WalletUnlockFlow-2026-12-25.md`. One wallet entry point
(`Model::open_wallet_dialog` + `wallet_action_key`) opens the unlock/create form
with a reason from the Hugging Face account panel, provider key status, GitHub
connection page and saved connection passwords; Options → Security now shows the
wallet state with Lock/Unlock/Create and Providers shows a wallet banner. The
form closes only itself so Options stays underneath and returns with its state;
existing wallets are opened without recreation and validation errors are
localized (EN/CS/AR, both locale trees). GitHub tokens now persist in an unlocked
wallet and queue while locked; locked GitHub status says waiting for unlock.
Windows-only `rc-runtime` unused-variable warning fixed for strict Clippy.
Verified on this Windows host: wallet-focused lib 12/12, new ui_smoke 3/3,
i18n_keys 5/5, rcommander all-targets Clippy exit 0, fmt exit 0, release build exit
0 and new build relaunched (commit `550ebdf6de9a`). Full lib/ui_smoke have
pre-existing Windows platform/timing failures noted in status; real huggingface.co
verification (fixture only) remains for the owner's hand test.

## 2026-12-25 — Agent Browser egress, revocation and Task Board integration

`19a6cf2`, `af22f4e`, `877e436`, `03de0fd`, `5a0663b`, `c86cb29` and follow-up
CLI/docs commits on `main`.
Added dedicated `ProxyUrl`/`OriginKey` tests and removed implicit loopback from
production Chrome sessions (explicit `allow_loopback_fixtures` only). New
`rc_runtime::browser_egress` gateway enforces every Chrome HTTP/CONNECT/
WebSocket exchange via EgressBroker, preserves direct/system/environment/manual
proxy routes, pins upstream CONNECT targets, bills real relayed bytes with
typed budget refusal, closes active exchanges on revocation with a readable
notice and restores the exact reviewed grant after Inbox approval. Task Board
now exposes one managed browser session: grant/revoke, start real Chrome, open
URL, pause/resume/takeover/return/stop, activity with origin/pages/elapsed/
title/text excerpt and restoration request; EN/CS/AR strings in both trees.
Real Chrome fixture tests cover the full owner scenario and manual/environment
proxy routes; opt-in public HTTPS smoke passed (example.com on Chrome
159.0.8154.112). `--task-board` opens the Workloads window directly; an Xvfb
1280×800 screenshot inspection confirmed the Agent browser controls render.
Local gates at `03de0fd`: fmt/clippy exit 0; workspace 4401
passed/52 ignored, all-targets 4378 passed/52 ignored, release build exit 0;
focused rc-network egress 61/61, browser_ 14+1 opt-in, browser_board 4/4,
model::agent 18/18, i18n_keys 5/5. `ProxyUrl: FromStr` added at `c86cb29` for
current CI Clippy 1.101.0; workspace all-targets Clippy and fmt exit 0 locally
with 1.101.0, rc-core network 7/7. Details:
`Docs/AgentBrowserEgress-2026-12-25.md`. Hosted Quality gates run 51837860094
on `40ccb40` completed success (Linux workspace including fmt/workspace tests/
Clippy/release and Windows authentication guard; opt-in jobs skipped). Next:
AB.3 AgentScheduler/WaitService + MolmoWeb2 visual adapter, visible view
and AB.4 evidence retention; Windows VM verification when reachable.

## 2026-12-25 — Windows First AI portable, proposal folder and AB.3

- PR #98, source `7f2a868`, merged in `4915958`. [Portable test instructions](Docs/WindowsFirstAiPortable-2026-12-25.md).
  [Windows build 51812982012](https://github.com/afrowaveltd/RCommander/actions/runs/51812982012)
  packaged the two pinned llama.cpp b13710 runtimes and no model.
  Windows bootstrap tests 20/20, runtime distribution 4/4 including verification
  against the compiled catalogue. The CPU server passed --version.
  [Quality gates 51812987978](https://github.com/afrowaveltd/RCommander/actions/runs/51812987978)
  passed (Linux workspace 4380 passed, 51 ignored, Windows guard). Folder
  review is asynchronous, bound to the proposal and owner. Confirmed choices
  are checked against the exact canonical root, observed volume and existing
  library UUID. An unselected volume retains automatic discovery.
- PR #99, source `2d75d26`, merged in `e6c24c9`.
  [Quality gates 51813240850](https://github.com/afrowaveltd/RCommander/actions/runs/51813240850)
  passed (Linux workspace 4378 passed, 51 ignored, Windows guard).
  Chrome visual observations are opt-in for explicitly allowed loopback fixtures
  only. The test exercises a scrolled point click, frame consumption, takeover
  and password form refusal. Fixed 1280×720, DPR and zoom 1, bounded AX nodes.
  Keep public browsing, general masking, visual provider dispatch, live
  MolmoWeb, desktop integration and evidence retention open.
- The portable artifact is from #98 before combining both branches. Test
  extraction, the clean desktop flow and real Vulkan inference separately.
  OAuth still needs a registered public client ID and a scoped broker grant.
  Phase 24 Chill Mode is a design item only.

## 2026-12-25 — Local gates and resource measurements

fmt/clippy/workspace/all-targets/release all exit 0 at 96d4208; workspace 4377
passed/51 ignored, all-targets 4354 passed/51 ignored; peak used RAM 10.63 GiB,
swap flat 3.72 GiB; no stacked builds. Windows VM unreachable (blocker). Docs:
`Docs/WorkspaceGates-2026-12-25.md`. Next: wait latest hosted CI, push final
evidence, then Windows when reachable / OAuth owner client ID / AB slices.

## 2026-12-25 — First AI Setup UX audit, GUI render evidence, HF OAuth guide

Added `--ai-setup`/`--hf-storage` startup flags, scrollable HF window, expanded
runtime section at top, filtered virtual/zero disks; real Xvfb screenshot
verified 1100x700 window, real inventory, runtime UI and scroll; audit docs +
exact OAuth owner client-ID/broker guide; bootstrap 5/0. Windows VM unreachable.
Next: full workspace/all-targets/release gates with RAM/swap measurement,
then remaining audit/polish and Windows when reachable.

## 2026-12-25 — Real isolated first-AI acceptance

Opt-in `first_ai_acceptance` passed on Linux with approved SmolLM2 Q8_0 (hard
link, no download) and real local trusted llama.cpp package: clean profile
runtime install, existing library reuse, real resolve/register/load/verify,
3/5 qualification (uncertainty + technical advice failed), restart between
Load/Verify reload and completion, real chat reply 7 tokens/157 ms TTFT/244 ms,
cancellation, unload reaping, rollback keeping the original model; detached
disk and untrusted runtime refused with zero fallback/state change; platform
mismatch unit test. Docs: `Docs/FirstAiAcceptance-2026-12-25.md`. Blocked:
Windows VM 192.168.1.27 unreachable. Next: GUI screenshot acceptance, full
workspace/all-targets/release gates, HF UX acceptance doc, remaining Priority 2
audit items.

## 2026-12-25 — Bootstrap grounding and practical qualification

App-verified fact/recommendation/limitation block appended to Bootstrap Agent
requests; model explanations explicitly marked as proposals requiring
verification; five-case practical suite (instruction, Czech, JSON, uncertainty,
bounded technical advice) integrated into Verify and durable journal with
localized unqualified note; deterministic guide unaffected. Real SmolLM2: 3/5
passed (failed uncertainty, technical advice); 24 tokens, 117 ms TTFT, 455 ms,
~52.7 tok/s, RSS ~502 MiB. Tests: bootstrap_qualification 4/0, bootstrap_run
9/0, hf_bootstrap 7/0, i18n_keys 5/0. Docs:
`Docs/BootstrapGroundingAndQualification-2026-12-25.md`. Next: Priority 5
isolated real first-run acceptance, then Windows/UI gates and remaining HF UX.

## 2026-12-25 — Desktop runtime manager and trusted distribution

Independent trusted catalog pins full package manifest + digest (package
manifest alone refused); host OS/arch/GPU recommendation; bundled runtime
discovery; inactive version removal; local package install; runtime UI section
with probe devices, license/source, folder picker selection, explicit install,
rollback and confirmed removal; packaging script + Distribution doc verified on
21-file real local package. Tests: runtime_distribution 3/0, runtime_store 5/0,
bootstrap_backend 9/0, bootstrap_runtime 2/0, i18n_keys 5/0, focused Clippy
clean. Docs: `Docs/RuntimeManagerTrustAndDistribution-2026-12-25.md`. Next:
Priority 2 first-setup audit + Priority 3 separation/qualification.

## 2026-12-25 — User-space runtime store and bounded helper

Added `rc_runtime::runtime_store` (verified staged install, version pointer,
update, verified rollback, version listing, corruption refusal) and
`BoundedMaintenanceHelper` with exact approval binding and replay refusal.
Desktop backend now checks explicit/store/legacy runtime, creates a typed
install request from a prepared package source, executes it through the helper,
probes CPU/GPU devices honestly and exposes listing/rollback; EN/CS/AR strings
added. Tests: runtime_store 4/0, maintenance 4/0, bootstrap_backend 8/0, focused
clippy clean. Re-ran approved local SmolLM2 real test (no download): 24 tokens,
135 ms TTFT, 463 ms total, ~51.8 tok/s, RSS ~502 MiB, reload 4 tokens/123 ms,
CPU fallback; qualitative prompts showed wrong hardware advice/Czech, so
deterministic recommendation stays authoritative. Docs:
`Docs/RuntimeStoreAndMaintenanceHelper-2026-12-25.md`,
`Docs/SmolLM2Suitability-2026-12-25.md`. Next: wire runtime update/rollback UI
and clean-profile desktop chat restart acceptance; native Windows verification.

## 2026-12-25 — Verified HF token flow and OAuth contract check

Token paste now verifies against official whoami-v2 via EgressBroker before
storing, shows all account states and verified username, protects an existing
working token from invalid replacements, fences stale/interrupted verification,
integrates wallet lock/unlock and blocks logout until a locked wallet is
unlocked. Token help updated (anonymous vs needed, official page, minimum
permissions). Official device-code OAuth documented and auth contracts aligned
(`/oauth/device`, response/error parsers, redacted device code); interactive
OAuth login awaits a public client ID and broker POST grant. hf_browser 9/0,
hf_download 5/0, rc-huggingface 38/0, i18n_keys 5/0, focused clippy clean.
Details: `Docs/HuggingFaceAccountTokenFlow-2026-12-25.md`. Next: Priority 2
standalone Bootstrap runtime, or native GUI/Windows verification.

## 2026-12-25 — Shared asynchronous directory picker

New reusable `rc-core::dir_picker` state + `rcommander` worker-backed picker
window: drives/volumes, typed/pasted path, left/right local panel shortcuts,
persisted favorites, free space/write permission, localized typed errors, new
folder, history/cache/stale-result fencing and keyboard navigation. Folder
reads/volume probes run off the render loop; old inline HF picker removed.
rc-core dir_picker 6/0, model::dir_picker 4/0, hf_storage 4/0, i18n_keys 5/0,
focused clippy clean. Next: remaining Priority 1 token flow, or native GUI
verification when the Windows VM is reachable.

## 2026-12-25 — Conversation-scoped Bootstrap Agent profile and enforcement

Profile saved with owner, conversation id and validated narrow contract via atomic
temp+rename; failures reported and never mutate the chat. Opening preserves an
existing conversation (rolling record + named snapshot) and defers if a chat answer
is running. Restart restores only the recorded conversation when profile, owner,
binding and alias still match; corrupt/foreign/removed cases leave other chats
untouched. Send path enforces binding, refuses out-of-scope prompts without a model
call, denies restricted features and forces the approved local routed pin. Added
EN/CS/AR keys both trees. hf_bootstrap 6/0, i18n_keys 5/0, bootstrap_run 8/0,
focused clippy clean. Next: native Windows run, then Priority 1 HF folder picker and
token flow.

## 2026-12-25 — Restart-safe bootstrap hydration and manifest binding

Journal persists approved manifest (shards/order/projector/receipt) and created vs
kept files; hydrate restores exact variant, library identity, binding and model path
and refuses mismatched journals; rollback after restart removes only run-created
files; Verify reloads a vanished runtime at most once (no infinite loop). Added
EN/CS/AR errors both trees. bootstrap_run 8/0, bootstrap_backend 7/0, i18n_keys 5/0,
focused clippy/fmt clean. Next: conversation-scoped Bootstrap Agent profile and
application-level specialization enforcement.

## 2026-12-25 — Exact model-library identity in bootstrap storage selection

Removed prefix/fallback storage selection in `ensure_storage`; canonical root inside
mount by components + observed volume identity + descriptor UUID validation through
`resolve_target`; approved/default/exact library kept across resumes; typed failures.
Added missing EN/CS/AR bootstrap error strings both trees. bootstrap_backend 5/0,
rc-huggingface 36/0, drive 19/0, i18n_keys 5/0, focused clippy/fmt clean. Next:
restart hydration of multi-part manifest/projector and rollback, then Bootstrap
profile scoping.

## 2026-12-25 — Bootstrap multi-part GGUF support

Resolve/bootstrap now accepts multi-shard GGUF (and projector), downloads all files in
one receipt, registers all shards/projector, launches llama-server with projector and
rolls back only newly created files. bootstrap_backend 2/0, rcommander clippy clean.
Next: runtime distribution helper, Bootstrap prompt routing, restart hydration.

## 2026-12-24 — Real model inference verified

SmolLM2-360M-Instruct Q8_0 downloaded with owner consent through production HF/EgressBroker, digest matched, kept at ~/.cache/rc-model-tests/smollm2-360m-q8. Real CPU: 24 tokens, 33 prompt, first 126 ms, total 477 ms (~50.3 tok/s), RSS ~502 MiB, n_ctx 2048, cancel/cleanup/reload verified; no GPU device, CPU fallback only. Fixed Xet CDN origin us.aws.cdn.hf.co and real list_files in bootstrap backend. Details: Docs/RealModelVerification-2026-12-24.md.

## 2026-12-24 — Desktop bootstrap backend + opt-in model test + visual helpers

Desktop BootstrapRunBackend wired to runtime probe, Hub/EgressBroker, libraries, receipt download, bindings, llama load/prompt and rollback; bootstrap panel run/cancel/resume/CPU fallback/storage choice/rollback + journal + chat open. Ignored opt-in real GGUF test prepared. `rc-runtime::visual` MolmoWeb foundations 3/0. Chrome capture/proxy/TaskBoard and RC Cube implementation remain next.
Details: `Docs/BootstrapDesktopRun-2026-12-24.md`.

## 2026-12-24 — Strict workspace verification

Linux workspace all-targets clippy/tests/release exit 0 at b6996fb; Windows
workspace all-targets clippy clean at 251ad14, rc-runtime 522/0/2 ignored,
rcommander release built. No local real GGUF model; no GPU inference claimed.
Details: `Docs/WindowsVerification-2026-12-24.md`.

## 2026-12-24 — AB.2 real isolated Chrome backend

Chrome headless over loopback CDP, isolated temp profile, blocked external DNS,
DOM observe/click/type/scroll, blocked HTTP status, untrusted lines, shared
session fencing/takeover, clean close. Linux real Chrome tests 2/0; skips if
Chrome missing. No headed mode, screenshot/MolmoWeb or public egress yet.
Details: `Docs/AgentBrowserChromeBackend-2026-12-24.md`.

## 2026-12-24 — Portability, llama lifecycle, BA.4–BA.10 engine, RC Cube/Family docs

Windows rc-runtime 512/0 after portable fixtures/path display; llama.cpp
Drop/stop, bind retry, crash detection, inference-only GPU verification; headless
BootstrapRunBackend executor (journal, resize-safe storage check before download,
helper request/resume, cancel/resume, CPU fallback, rollback) + narrow
BootstrapAgentProfile. RC Cube/adaptive graphics and Token Family visualization
documented in plan. Detail: `Docs/BootstrapExecutionAndRcCube-2026-12-24.md`.
Next: wire real desktop executor backend + helper install, AB.2 live backend.

## 2026-12-24 — Native Windows VM verification

Windows 11 VM, Rust 1.100.1 MSVC: release build ok; model::hf_ 33/0, i18n_keys
5/0, new rc-runtime modules green (llama_cpp process tests Unix-only skipped);
10 pre-existing unrelated rc-runtime failures recorded.
Details: `Docs/WindowsVerification-2026-12-24.md`.

## 2026-12-24 — AB.1 browser session first slice

Backend interface + deterministic offline fixture + revision fencing, queue,
pause, takeover/return reobserve, activity snapshot and explicit evidence
outcomes. No live browser started. rc-runtime agent_browser 3/0. Next: AB.2
containment, live headless backend, Task Board UI.
Details: `Docs/AgentBrowserSession-2026-12-24.md`.

## 2026-12-24 — Bootstrap Agent foundations and maintenance contract

Read-only inventory + deterministic small-model recommendation + wizard
proposal/approval/skip/verification + desktop panel; typed maintenance helper
contract without execution. rc-runtime bootstrap 4/0, maintenance 2/0,
hf_bootstrap 1/0, i18n 5/0. Next: plan execution, BA.4–BA.10, Windows run.
Details: `Docs/BootstrapAgentWizard-2026-12-24.md`.

## 2026-12-24 — llama.cpp runtime integration

Verified runtime packages + notices, capability probe (CPU fallback, Vulkan/
CUDA/ROCm/Metal), CPU/GPU args, loopback lifecycle/streaming/cancel/telemetry,
unload, `ProviderKind::LlamaCpp`, catalogue wiring, desktop panel. Live Linux CPU
probe passed (version 1 ba360ef, devices []). `model::hf_llama` 2/0,
`model::hf_*` 34/0, rc-runtime llama_cpp 4/0. Next: BA.1 bootstrap, real model
smoke, Windows runtime verification. Details:
`Docs/LlamaCppRuntimeIntegration-2026-12-24.md`.

## 2026-12-24 — HF.3 download queue and shared disk budget

Queue with persisted concurrency (default 1, 1–4), per-job controls, shared
library disk budget, restart recovery of the whole queue and UI queue summary.
`model::hf_download` 5/0, hf_scenario 4/0, hf_register 3/0, i18n 5/0. Next: native
Windows VM verification, desktop click-through, llama.cpp runtime.
Details: `Docs/HuggingFaceDownloadQueue-2026-12-24.md`.

## 2026-12-24 — HF.5 bounded installation performance probe

`InstallationProbe` median from reported tokens only, 3-sample cancellable worker,
persisted per binding, Ollama production backend, llama.cpp/Strata typed
unsupported, EN/CS/AR measured-vs-estimated UI. `model::hf_register` 3/0,
`model::hf_*` 30/0, rc-huggingface 36/0. Next: llama.cpp live adapter, Phase 45
standardized workload, Windows VM/CI.
Details: `Docs/HuggingFaceHardwareProbe-2026-12-24.md`.

## 2026-12-24 — Priority 6 end-to-end scenario and failure paths

Loopback Hub fixture journey: search → detail → variant → storage → licence →
download → pause → restart → recovery scan → resume → verify → publish → register →
catalogue → recording local prompt; plus corrupted content, low space, disconnected
disk, moved library reattach, concurrent receipts. Full rcommander lib 1289/0
(23 ignored), rc-huggingface 35/0, clippy clean. Next: HF.5, llama.cpp live prompt
adapter, Windows VM/CI. Details: `Docs/HuggingFaceJourneyVerification-2026-12-24.md`.

## 2026-12-24 — HF.4 verified GGUF registration and local use

GGUF header/metadata verification, runtime capability + real RAM/VRAM advice,
binding store, background probe/register/prompt workers, Ollama import/catalogue
wiring, safe unregister, recording-backend local prompt and EN/CS/AR UI.
`model::hf_register` 2/0, `model::hf_*` 24/0, rc-huggingface 34/0. Next: full
end-to-end scenario including failure cases, HF.5, Windows VM/CI.
Details: `Docs/HuggingFaceLocalRegistration-2026-12-24.md`.

## 2026-12-24 — HF.3 desktop Download Manager and recovery UI

Review-to-download desktop flow over a background worker with throttled progress,
pause/resume/cancel, persisted Paused state, restart recovery scan, publish-pending
finish, explicit foreign-lock clear, reattach warning, reveal and EN/CS/AR help;
lock/receipt/staging helpers in rc-huggingface. `model::hf_download` 3/0, `model::hf_*`
22/0, rc-huggingface 32/0, i18n 5/0. Next: HF.4 registration and local prompt test.
Details: `Docs/HuggingFaceDownloadManager-2026-12-24.md`.

## 2026-12-24 — HF.3 production streaming download transport

`BrokerDownloadTransport` streams through EgressBroker with a separate manifest-bounded
grant, Range/If-Range resume, validator-change restart, explicit redirect hops, exact-host
bearer protection, signed-URL refresh, Retry-After and mid-transfer revocation; local HTTP
tests include >16 MiB and interrupted resume (11/0). Next: desktop download manager UI,
restart recovery UI, HF.4. Details: `Docs/HuggingFaceStreamingTransport-2026-12-24.md`.

## 2026-12-24 — HF.3 portable cross-OS locks and serialized descriptor publish

Foreign-OS/remote locks fail closed while same-host rebooted locks reclaim; descriptor
publication lock prevents lost updates across concurrent model downloads. download 11/0.
Next: real EgressBroker streaming adapter + local HTTP server test, desktop downloader
UI, restart recovery UI, HF.4. Details: `Docs/HuggingFacePortableLocks-2026-12-24.md`. Local gates: rc-huggingface 31/0, workspace 4,265/0/48, all-targets 4,242/0/48, fmt/strict Clippy/release clean. Windows VM on `31335b9`: rc-huggingface 31/0 (test foreign OS fixed). Hosted Quality gates `51643987604` success.

## 2026-12-24 — HF.3 downloader resilience, stale locks and reconciliation

Safe stale lock detection via shared process identity, recovery without network after
publication interruption, rollback preserving old descriptor, detach/reattach handling
and fault injection; download 9/0. Next: EgressBroker streaming adapter with local HTTP
fixture, then desktop job/UI wiring. Details:
`Docs/HuggingFaceDownloadResilience-2026-12-24.md`. Local gates: rc-huggingface 29/0, workspace 4,263/0/48, all-targets 4,240/0/48, fmt/strict Clippy/release clean. Windows VM on `99b20bd`: rc-huggingface 29/0. Hosted Quality gates `51629203920` Linux workspace success; Windows first attempt failed unrelated flaky rc-research local-HTTP fixture (10054), rerun succeeded.

## 2026-12-24 — HF.3 download core, review receipts and durable staging

Headless streaming downloader + review receipt + 64-bit resume + digest/atomic publish +
locks; 5/0 tests (crate 25/0). Next: production EgressBroker streaming adapter, desktop
background job/UI wiring, then HF.4. Details:
`Docs/HuggingFaceDownloadCore-2026-12-24.md`. Local gates: rc-huggingface 25/0, workspace 4,259/0/48, all-targets 4,236/0/48, fmt/strict Clippy/release clean. Windows VM on `19a4b09`: rc-huggingface 25/0. Hosted Wallet `51608846177`, Linux UI `51613865076`, Quality gates `51620323869` success after CI Clippy/auth-guard fixes (`40aaa03`, `f91f6b7`).

## 2026-12-24 — HF browser identity fencing and auth guard retry budget

Fenced late replies across logout/token rotation/owner switch; cleared private/selection/
licence/target on identity or model change; fixed browser busy flag never clearing; fixed
flaky auth_guard by bounded 750 ms fork-retry budget with slow-fork regression. Downloader
and HF.4 still open. Details: `Docs/HuggingFaceBrowserFencing-2026-12-24.md`. Local gates: workspace 4,254/0/48, all-targets 4,231/0/48, fmt/strict Clippy/release clean. Windows VM on `8c4c315`: model::hf_browser 5/0, auth_guard 9/0, rc-i18n 68/0. Hosted Linux UI regressions `51592868425` and Quality gates `51592868516` success.

## 2026-12-24 — HF.2 broker transport and desktop Hub browser

Real Hub transport over EgressBroker + desktop Model Library browser (anonymous search,
filters, pagination, card/detail, GGUF variants, token connect/logout, storage target and
licence review). Next: durable background download manager, live OAuth/login, HF.4
registration. Details: `Docs/HuggingFaceHubUi-2026-12-24.md`. Local gates: workspace 4,250/0/48, all-targets 4,227/0/48, fmt/strict Clippy/release clean. Windows VM on `88ad356`: hf_* 7/0, rc-i18n 68/0. Hosted Linux UI regressions `51585779862` and Quality gates `51585780063` success.

## 2026-12-24 — Next desktop milestone after HF storage UI

Base e06b6cd includes the 153b27b storage window. Reuse it and the
rc-huggingface contracts. New [BA/MH/FH plan](Docs/BootstrapAndFamilyHouse-2026-12-24.md)
is queued separately. Keep [HF delivery](Docs/HuggingFaceIntegration-2026-12-24.md)
first. Do not start privileged changes, VM creation or OS installation here.

- First failing integration test: from the real Model Library search a
  fixture Hub via the production broker adapter, select a GGUF variant,
  inspect a sanitized card, pin revision, review licence and destination,
  pause during transfer, restart RC, resume, verify and publish once.
  Reattach the same library and see the artifact without another transfer.
- Ship desktop search, filters, pagination, details and owner-scoped account
  controls. Keep anonymous browsing usable. Test revoked access, stale page
  results, private cache isolation and no secrets in redirects or logs.
- Continue through durable background transfer and catalogue discovery.
  Bind resume to approved root, volume, artifact and validator. Cover
  200/206, changed validators, invalid ranges, interrupted publication,
  cancellation, duplicate jobs, hash mismatch, unplug and disk full.
  No silent fallback or partial model visible as usable. Distinguish
  downloaded, registered, and successfully tested.
- Follow with HF.4 reviewed local registration if ready. Keep AB.1 offline
  and P2 remaining work tracked. Test on isolated profiles, small fixtures,
  no paid inference, real user accounts, large pulls or production changes.
  Report interactive evidence separately from render and recording tests.

## 2026-12-24 — HF.3 desktop storage and onboarding window

Model Library opens the storage wizard/manager window (named roots, default, capacity,
read-only existing model detection, reattach, simple/advanced, EN/CS/AR). `model::hf_storage`
3/0. Next: real Hub search/account UI via EgressBroker and background downloader.
Details: `Docs/HuggingFaceStorageUi-2026-12-24.md`. Local gates: workspace 4,246/0/48, all-targets 4,223/0/48, fmt/strict Clippy/release clean. Windows VM on `153b27b`: model::hf_storage 3/0, rc-i18n 68/0. Hosted Quality gates `51576292602`, Linux UI regressions `51576292391` and Wallet regressions `51576292447` success.

## 2026-12-24 — HF.3 portable model library storage contracts

Headless portable library descriptor + local named storage config, reattach/reinstall,
fail-closed volume/space/read-only/identity checks, no system-disk fallback, staging on
approved root, verified existing content, read-only native-store scan; rc-huggingface
20/0. Remaining: desktop chooser UI, OS volume fingerprints, downloader execution,
HF desktop UI, HF.4 import. Details: `Docs/HuggingFaceStorage-2026-12-24.md`. Local gates: rc-huggingface 20/0, workspace 4,243/0/48, all-targets 4,220/0/48, fmt/strict Clippy/release clean. Windows VM on `75ec8dc`: rc-huggingface 20/0 (canonical `\\?\` test path fixed after `c3ecd03` failed there). Hosted Quality gates `51569650007` success; no UI workflow triggered for this library-only commit.

## 2026-12-24 — Next desktop delivery after HF foundation

Read the new HF.3 storage and onboarding requirements near the top of
[the roadmap](ImplementationPlan.md). New AB.1–AB.4
[Agent Browser plan](Docs/AgentBrowser-2026-12-24.md) is queued separately.
No implementation or new test evidence is claimed here.

1. Test first. Extend the existing Model Library and rc-huggingface contracts.
   Ship the first-run destination chooser and read-only reattach flow first.
   Prove one physical library at two mount points, no duplicate download,
   no silent system disk use and no mutation of Ollama/Strata stores.
2. Connect brokered Hub search, details and variant selection to desktop.
   Start anonymous, then wire owner-scoped account flows with wallet and
   revocation checks. Never forward a bearer to an unapproved origin.
3. Prove a tiny fixture goes from search through pinned review and consent
   to staged, cancellable, resumable, verified and atomic publication and
   catalogue discovery. Test 200/206, validator changes, redirects, hash
   mismatch, crash, concurrent jobs and volume replacement. Keep UI responsive.
4. Proceed to HF.4 reviewed registration where supported. Report actual
   inference separately from mock registration. Then begin AB.1 offline.
   Preserve existing P2 recovery and wait backlog. No live paid calls, large
   downloads or production configuration changes. Record Linux, Windows,
   localization, GUI and CI evidence by exact SHA.

## 2026-12-24 — Hugging Face foundation (HF.1–HF.4 groundwork)

New headless `rc-huggingface` crate: HF.1 auth/wallet/OAuth/device contracts, HF.2 Hub
catalogue/card contracts, HF.3 selection/path/license/resume rules, HF.4 GGUF
planning; 15/0 tests. Remaining: desktop integration, real transport, downloader
execution, engine import and native smoke. Details:
`Docs/HuggingFaceFoundation-2026-12-24.md`. Local gates: rc-huggingface 15/0, workspace 4,238/0/48, all-targets 4,215/0/48, fmt/strict Clippy/release clean. Windows VM on `f0f8bf7`: rc-huggingface 15/0. Hosted Linux UI regressions `51562176485`, Wallet regressions `51562176313` and Quality gates `51562176356` success.

## 2026-12-24 — P2 orderly shutdown and live partial output

Quit/on_exit bounded drain + cancel of agent worker, interrupted checkpoint without
automatic replay on restart, explicit resume; live partial preview in Task Board.
Details: `Docs/P2ShutdownAndPartialOutput-2026-12-24.md`. Local gates: workspace 4,223/0/48, all-targets 4,200/0/48, fmt/strict Clippy/release clean. Windows VM on `d13318a`: model::agentflow 13/0, rc-i18n 68/0. Hosted Linux UI regressions `51554973663` and Quality gates `51554973507` success.

## 2026-12-23 — P2 scheduler streaming, live telemetry and concurrency guards

Streaming provider + StreamControl + GenerationTracker, live board telemetry,
interrupt generation with partial checkpoint, auto-dispatch of tasks added during a
run, and stale-result guard. 12/0 agentflow, 11/0 scheduler; remaining limits and next
steps in `Docs/P2SchedulerStreaming-2026-12-23.md`. Local gates: workspace 4,222/0/48, all-targets 4,199/0/48, fmt/strict Clippy/release clean. Windows VM on `7b46a71`: model::agentflow 12/0, agent_scheduler 11/0, rc-i18n 68/0. Hosted Linux UI regressions `51549308386` and Quality gates `51549308404` success.

## 2026-12-24 — Chat fixes: unknown context capacity and sticky recovery line

Fixed the red “Nedostatečná kapacita kontextu” at chat start with unknown window/profile
(now Unknown state, not Insufficient) and cleared terminal provider-recovery notices on
a fresh turn or successful completion while keeping active recoveries and queued waiting work. Local gates: workspace 4,218/0/48, all-targets 4,195/0/48, fmt/strict Clippy/release clean. Windows VM on `8de30ca`: three focused tests 1/0 each, rc-i18n 68/0. Hosted Linux UI regressions `51478988727` and Quality gates `51478988713` success.

## 2026-12-23 — P2 background scheduler worker, safe stop and telemetry

Background `AgentJob` thread + poll in UI loop, safe-boundary stop, real active/waiting
ms and measured speed persisted/displayed; 9/0 agentflow + 1/0 telemetry test. Limits:
no streaming per-token speed/mid-call cancel, no interactive GUI pass, Priority 2 and
HF not started. Details: `Docs/P2BackgroundAgentWorker-2026-12-23.md`. Local gates: workspace 4,216/0/48, all-targets 4,193/0/48, fmt/strict Clippy/release clean. Windows VM on `0faa572`: model::agentflow 9/0, agent_scheduler 10/0, rc-i18n 68/0. Hosted Linux UI regressions `51466172847` and Quality gates `51466172851` success.

## 2026-12-24 — Next desktop milestone and Hugging Face roadmap

Planning only. Read [HF.1–HF.12](Docs/HuggingFaceIntegration-2026-12-24.md) before the next
model-library change. Base main 7499507 includes the P2 evidence for 5c3e9f3.
Preserve the working ask/wait/reply path and snapshot tests.

1. First remove synchronous provider work from desktop actions. Test a blocked
   recording backend with an explicit barrier. Start, reply and resume must
   return control to the UI before the barrier opens. Keep a single durable
   claim, no ledger lock over I/O, owner/revision fencing, cancellation and
   no duplicate wake. Test profile switch, late result and restart after send.
   Use actual telemetry where available. Record GUI scenario G separately.
2. Then start the HF.1–HF.4 vertical path in phase 39. First failing tests
   should cover anonymous catalogue access, two owners, revoked credentials
   and gated access. Use a fake Hub, local fixtures and recording adapters.
   Prove one reviewed GGUF variant reaches the chosen panel and a compatible
   local engine. Preserve private scopes, proxy support and existing budgets.
3. Keep HF.5–HF.12 and remaining P2/CHAT.3b/P4 items open until individually
   verified. No paid calls, live account mutations or production configuration
   changes. Report exact SHAs, CI results and unverified native interactions.

## 2026-12-23 — P2 live agent workflow, task board and snapshot cache

Closed ask→wait→reply→resume→complete over scheduler/provider/inbox/wait/Model; task
board with cached snapshots and durable actions; 7/0 model-level recording-backend
integration tests A–F. Limits and user guide in
`Docs/P2LiveAgentWorkflow-2026-12-23.md` and
`Docs/LiveAgentWorkflowTryIt-2026-12-23.md`. Local gates: workspace 4,213/0/48, all-targets 4,190/0/48, fmt/strict Clippy/release clean. Windows VM on `5c3e9f3`: agent_scheduler 9/0, agent_inbox 6/0, model::agentflow 7/0, model::agentinbox 1/0, rc-i18n 68/0. Hosted Linux UI regressions `51455680822` and Quality gates `51455680985` success.

## 2026-12-23 — Agent Inbox desktop dialog and long menu scrolling

Added desktop inbox dialog, model bridge, top-bar localized indicator, EN/CS/AR strings
and a scrollable bounded menu helper with test. 1/0 model bridge, 1/0 menu scroll, i18n
68/0. Remaining session/scheduler reply-context integration and task board documented in
`Docs/AgentInboxDesktop-2026-12-23.md`. Local gates: workspace 4,203/0/48, all-targets 4,180/0/48, fmt/strict Clippy/release clean. Windows VM on `896bc02`: model::agentinbox 1/0, ui::scrollable_menu_tests 1/0, rc-i18n 68/0. Hosted Linux UI regressions `51445307844` and Quality gates `51445307770` success.

## 2026-12-23 — Long menus scroll vertically

Added bounded vertical scrolling for long application menus/context menus (top menu
groups >10 items, panel folder/row context menus, drive menu); UI regression test
`scrollable_menu_tests` passes. Then continues with the next P2 step.

## 2026-12-23 — P2 Agent Inbox core

Durable inbox core with natural owner replies separate from deterministic authorization,
channels abstraction, stale/expiry/credential safety and durable wake events; 6/0 tests.
UI/localizations/session+scheduler resume remain. Details:
`Docs/P2AgentInbox-2026-12-23.md`. Local gates: workspace 4,201/0/48, all-targets
4,178/0/48, fmt/strict Clippy/release clean. Windows VM on `787c1c5`: agent_inbox 6/0, workload 44/0. Hosted Quality gates `51431562438` and Linux UI regressions `51431562524` success.

## 2026-12-23 — P2 live scheduler provider adapter

Added `DispatchSchedulerProvider` over existing ModelCatalog/Dispatcher/quota/Backend
with JSON typed scheduler protocol; 5/0 tests including scheduler resume with exact
isolated context and quota charging. Limits and next steps in
`Docs/P2LiveSchedulerProvider-2026-12-23.md`. Local gates: workspace 4,195/0/48, all-targets 4,172/0/48, fmt/strict Clippy/release clean. Windows VM on `bf50a44`: agent_provider 5/0, agent_scheduler 6/0. Hosted Quality gates `51418276667` success.

## 2026-12-23 — P2 process identity, crash-safe wait claims and headless scheduler
Windows native result on tree `82948c4`: process_identity 3/0, workload 44/0
(including all formerly failing dead-pid lease tests), agent_waits 16/0,
agent_scheduler 6/0. Local gates on 2b9d394: workspace 4,190/0/48, all-targets
4,167/0/48, fmt/strict Clippy/release clean. Hosted Quality gates for `82948c4`
run `51407039527`.


Implemented shared process identity (Linux/Windows), durable claim/lease/fencing wait
lifecycle with OutcomeUnknown protection, composite waits and a headless AgentScheduler
with recording-provider scenarios A–F. Tests locally: workload 44/0, process_identity
4/0, agent_waits 16/0, agent_scheduler 6/0; workspace 4,190/0/48, all-targets
4,167/0/48, fmt/clippy/release clean. Windows VM run (including formerly failing
workload dead-pid lease tests), CI and remaining limitations/next steps:
`Docs/P2ProcessIdentityAndWaitRecovery-2026-12-23.md`,
`Docs/P2AgentScheduler-2026-12-23.md`.

## 2026-12-23 — P1.3/P1.4 adaptive progressive + phase timeouts + P2 wait service
Evidence update: hosted Linux UI regressions `51379397601` and Quality gates
`51379397502` both success on `61acacc`;
native Windows focused suites on tree `61acacc` all green (agent_waits 7/0,
generation_telemetry 11/0, http 12/0, remote_workspace 16/0, document_pages 34/0/2
ignored, rc-i18n 68/0). Pre-existing Windows limitation: rc-core dead-pid lease tests
fail because pid_alive returns None off Linux. See
`Docs/Chat3bClosureMatrix-2026-12-23.md` for the audited requirement/test matrix;
CHAT.3b is still partial and P2 has only the first headless wait slice.


Commits: `d378895` adaptive exact reviewed progressive ranges (local serialized body
measure/shrink, no provider probing), `8d811af` transport phase timeouts/inactivity
and phase telemetry + EN/CS/AR labels, `56f1703` durable typed `agent_waits::WaitService`
on the existing workload ledger, `69f970b` PDF review extracted volume + >16 MiB
progressive test. Verified locally: fmt/check clean, clippy log clean; workspace
4,171/0/48, all-targets 4,148/0/48; focused suites `remote_workspace` 16/0,
`document_pages` 34/0/2, `agent_waits` 7/0, `generation_telemetry` 11/0, `rc-network
http` 12/0, `rc-llm reviewed_` 5/0, `rc-i18n` 68/0. Windows native re-run for these
commits pending. Details in the four Docs notes dated 2026-12-23.

## 2026-12-23 — CHAT.3b / P1.2+P3 partial: workspace whole prompt with documents

CI evidence for P1.2 container slice `290c840`: Quality gates `51336945796` success,
Linux UI regressions `51336945728` success. Windows VM targeted tests on tree `32683f0`
(three unpushed commits after `290c840` included for evidence): rc-network 3/0,
rc-llm 5/0, rcommander remote_workspace 15/0, document_pages 33/0/2 ignored, rc-i18n
68/0. Test fixture `32683f0` drains full request bodies so Windows no longer resets
large reviewed-body HTTP tests. Local gates for workspace whole-document slice
`da8ec55`: workspace 4,159/0/48, all-targets 4,136/0/48, fmt/strict Clippy/release clean.


Extended workspace whole-source prompt to include extracted document containers with
unit labels/textless notes and finite extracted-volume cap; combined with plain text
in one measured request when all fit. Preserved workspace review/no-history boundaries
and progressive fallback. New workbook+Markdown one-request test; adapted small
workspace PDF/byte-journal fixtures. document_pages 33/0/2 ignored; local workspace
**4,159 / 0 / 48**, all-targets **4,136 / 0 / 48**, fmt/strict Clippy/release clean.
Remaining: original-selection multi-source grouping, PDF pre-approval volume, adaptive
range sizing/timeouts, OCR/multimodal, matrix, P2/P4. Details:
`Docs/Chat3bWorkspaceDocuments-2026-12-23.md`.

## 2026-12-23 — CHAT.3b / P1.2 partial: whole-document-first containers

Added application whole-document extraction path through broker (`read_document_whole`,
preserving unit names/labels/textless flags/revision, finite 16 MiB ceiling), runtime
whole-document request builder, and measured whole-first decision in progressive
Document handling with existing range/fragment fallback preserved. Fixed reopened
document volume for continuation recommendations. Remote review now measures extracted
volume for container formats (DOCX/XLSX/PPTX/ODF) for preview/token estimate/approved
request bound; compressed DOCX whole-source reviewed test passes. New 20-page/32K
acceptance one request; document_pages 31/0/2 ignored; remote module 15/0; local
workspace **4,158 / 0 / 48**, all-targets **4,135 / 0 / 48**, fmt/strict Clippy/release
clean. Remaining: PDF exact pre-approval volume, OCR/multimodal, multi-document
grouping, remaining P1.3 matrix, P2/P4. Details:
`Docs/Chat3bDocumentContainers-2026-12-23.md`.


## 2026-12-23 — CHAT.3b / P1.3 partial: reviewed remote inference transport

Implemented exact serialized reviewed provider body sizing shared across all reviewed
adapters, explicit bounded request-body approval (`approve_inference_with_limit`, default
64 KiB, finite 32 MiB max, per-request and total request budgets), exact HTTP
request-target accounting, remote original whole-source history disclosure with preview
metadata and digest revalidation, and exact-body whole-source capacity decision. Key
recording HTTP test receives one complete request (1.2 MB/~300k tokens + ~100k history).
Focused: rc-network 3/0 + 1/0, rc-llm 5/0, rcommander remote_workspace 15/0; local
workspace **4,156 / 0 / 48**, all-targets **4,133 / 0 / 48**, fmt/strict Clippy/release
clean. No paid calls. Remaining: remote range exact shrink, phase-specific timeouts,
document containers/multi-document/full matrix, P2/P4. Details:
`Docs/Chat3bRemoteInferenceTransport-2026-12-23.md`.

## 2026-12-23 — CHAT.3b partial: small-source whole-source-first

Removed the 128 KiB lower band from original-selection whole-source-first: every authorized
text source up to the 16 MiB safety ceiling is measured first; fitting small/large sources
are sent complete once without range instructions, non-fitting ones keep the existing
progressive fallback and all pin/policy/revision/EOF/audit checks. Range-path test fixtures
moved to genuinely over-window sources; small-original/workspace-edit/transport-limit
expectations updated for complete-source envelopes and exact serialized 64 KiB limits.
Tests: new small-source acceptance 1/0; model::chat **352/0/12**; progressive UI lifecycle
**8/0**. Gates (Linux, Rust 1.97.1): fmt clean, workspace **4,151 / 0 / 48**, all-targets
**4,128 / 0 / 48**, strict Clippy and release clean. Native Windows VM `SLAVEK-WIN11` (Rust 1.100.1 MSVC, vcpkg OpenSSL 3.5.10
x64-windows-static-md, fresh temporary `RCOMMANDER_CONFIG_DIR`, worktree
`C:\Users\vmware\RCommander-p32` at `fd44fef`): `whole_source_original_analysis` 2/0,
`analysis_budget` 13/0, `remote_workspace` 12/0, `ui::chat_window::clipboard_tests::progressive_lifecycle`
8/0. No paid calls. Hosted CI for `fd44fef`: Quality gates run `51314782983` **success** (Linux workspace and Windows authentication guard success; opt-in Windows artifact/Real SFTP/headless UI snapshot jobs skipped). Linux UI regressions did not trigger for this slice because the changed paths are outside its workflow path filter; the full rcommander UI lifecycle test ran in the Linux workspace job. 
Details: `Docs/Chat3bSmallSourceWholeSource-2026-12-23.md`.

## 2026-12-23 — CHAT.3b partial: automatic technical compression wiring

Connected `TechnicalCompressionSettings` (enabled true, 90% trigger, 60% target) to shared
`project_with_technical` used by direct/routed chat and rooms: only older history is
deterministically shortened at exact 90%+/predictive overflow to the target; instructions,
active turn/whole source, tools and output reserve stay mandatory; a fitting source is not
split; mandatory > target is preserved and reported; tiny targets retain the latest fitting
group. Report carries before/after occupancy and freed/target/mandatory tokens into
`RequestContextDiagnostics`, `ChatSession.last_compression`, context indicator
(`last_compression`/`freed_tokens`) and `RoomTurnContext`; room re-checks target after digest
when protected content fits. Economic Disabled still protects technically; technical
Disabled keeps fit-only projection. Options → Models exposes enable/trigger/target with
validation; EN/CS/AR synced. Tests: rc-runtime chat_context **9/0**, rcommander
technical_compression **3/0**, room technical protection **1/0**, context_indicator **4/0**,
ui::dialogs **29/0**, rc-i18n **68/0**; focused model::chat **351/0/12**, model::room
**31/0/1**. Gates (Linux, Rust 1.97.1): fmt clean, workspace **4,150 / 0 / 48**, all-targets
**4,127 / 0 / 48**, strict Clippy and release clean. Native Windows VM `SLAVEK-WIN11` (Rust 1.100.1 MSVC, vcpkg OpenSSL 3.5.10
x64-windows-static-md, fresh temporary `RCOMMANDER_CONFIG_DIR`, worktree
`C:\Users\vmware\RCommander-p32` at `c11122c`) targeted tests: rc-runtime
`generation_telemetry` 10/0, `chat_context` 9/0, rcommander `technical_compression` 4/0,
`live_usage_reports` 1/0, `two_room_agents_keep_independent` 1/0, `model::context_indicator`
4/0, rc-i18n 68/0. No paid calls. Hosted CI for `c11122c`: Quality gates run `51294672200` **success** (Linux workspace and Windows authentication guard success; opt-in Windows artifact/Real SFTP/headless UI snapshot jobs skipped); Linux UI regressions run `51294672146` **success**. Hosted CI for the preceding P3 commit `93e36bc`: Quality gates run `51288028929` **success**, Linux UI regressions run `51288028994` **success**. 
Next: remaining CHAT.3b whole-source/transport/accuracy slices or owner P2/P4 work. Details:
`Docs/Chat3bTechnicalCompression-2026-12-23.md`.

## 2026-12-23 — P3 live generation telemetry implemented locally

Shared `rc_runtime::generation_telemetry` tracker with monotonic provider-receipt
timestamps from worker events to chat/room; active generation time excludes known waits,
adaptive silence pauses while keeping the last rate, live local estimate (`≈`) is replaced
by provider-confirmed tokens/duration when available (exact vs approximate vs `—`), plus
TTFT/first-visible/active/waiting/total, requests, reasoning and cached input tokens
(counted separately, never double-counted). Chat usage line shows live rate and localized
hover details; room agents have independent counters and roster rate/state stats. EN/CS/AR
in both locale trees. Red evidence: live-rate assertion failed on old completion-only
counter. Tests: rc-runtime generation_telemetry **10/0**; rcommander chat_usage_ **2/0**,
live usage completion/stop **1/0**, two room agents independent **1/0**; focused model::chat
**349/0/12**, model::room **29/0/1**, ui::room_window **7/0**, ui::chat_window **49/0**,
rc-llm **72/0/1**, rc-i18n **68/0**. Gates (Linux, Rust 1.97.1): fmt clean, workspace
**4,142 / 0 / 48**, all-targets **4,119 / 0 / 48**, strict Clippy and release clean. No
paid calls. Native Windows VM and hosted CI not yet run for this commit. Remaining:
clickable detail/task-board surface and mid-stream token counts. Next: CHAT.3b technical
compression wiring. Details: `Docs/LiveGenerationTelemetry-2026-12-23.md`.

## 2026-12-22 — CHAT.3b partial second slice: cached live context indicator and details

CI evidence for code commit `e505cae`: Quality gates `51199703054` success, Linux UI
regressions `51199703518` success; native Windows VM targeted tests 6/0, 1/0, 3/0,
2/0, 3/0, 68/0; local workspace 4,130/0/48, all-targets 4,107/0/48, Clippy/release clean.
This documentation commit follows the verified code commit without code changes.


Added `model/context_indicator` cached badge/dialog: accessible state glyph/colour/text,
capacity/source/accuracy, all components (instructions/history/documents/tools/tool
results/active/overhead/output/reasoning/shared generation), remaining, technical
policy/last-compression/freed and separate cumulative billed usage; invalidation key
covers draft/transcript/model/window/workspace/source/technical changes without file
reads on repaint; independent per-room-agent indicators tested with two windows.
Localization EN/CS/AR both trees. Tests: context_indicator 3/0; rc-i18n 68/0; workspace
**4,130 / 0 / 48**, all-targets **4,107 / 0 / 48**; fmt/strict Clippy/release clean.
No paid calls. Next: wire automatic technical history compression to 60% target while
protecting mandatory evidence/active source, provider/tokenizer accuracy upgrades, and
remaining CHAT.3b whole-source/transport/matrix items. Details:
`Docs/Chat3bContextIndicator-2026-12-22.md`.

## 2026-12-22 — CHAT.3b partial first slice: context budget and whole-source-first analysis

Added shared `rc_runtime::context_budget` service (capacity/accuracy/component
measurement, remaining/occupancy, transport and separate cumulative usage,
aggregate-only calibration, script-aware estimator), independent
`TechnicalCompressionSettings` policy (enabled 90% -> 60%, defaults persisted),
application-owned whole-source read ceiling (16 MiB safety ceiling; 8 KiB tool and
128 KiB range limits unchanged), and whole-source-first measured requests for
workspace analysis and large original selections with authorized local history.
Acceptance recording backends verified complete >1.2 MB / ~300k-token document plus
~100k-token history in one serialized request with beginning/middle/end and no range
instruction. Focused tests: context_budget 6/0, technical 3/0, whole read 1/0,
recording model tests 2/0; existing progressive original/workspace tests 8/0.
Workspace **4,127 / 0 / 48**, all-targets **4,104 / 0 / 48**; fmt/strict Clippy/release
clean. No paid calls. Remaining: wire technical compression into chat/room history
loops, small-source/document-container/remote-exact whole paths, adaptive range
sizing, live UI context indicator, full mandatory matrix. Details:
`Docs/Chat3bContextBudget-2026-12-22.md`.

## 2026-12-22 — CHAT.3a.1 stabilization: revalidation, live lease lifecycle, privacy, lookup, uncertain UI and browser

Completed the source-review stabilization slice on top of `afdf372`:

1. **P0 revalidation:** `confirm_pending_transfer` rebuilds destination, live transcript,
   draft/active turn, identity, price and fit from current state; digest mismatch keeps
   draft, persists fresh Prepared preview and keeps dialog open; no stale provider send.
2. **P0 single-writer:** `rc_runtime::project_transfer::live::TransferSession` uses the
   real HandoverQueueStore lease + LeaseHeartbeat, atomic lease-checked per-conversation
   journal writes, explicit Dispatching/ProviderStarted/Dispatched phases, late-reply
   withholding and unresolved crash/stop outcomes resolved only by explicit owner action
   (`TransferSession::reconcile`); transfer turns are fenced from automatic retry/handover.
3. **P0 room privacy:** `room_turn_view` enforces public-only history on public turns and
   private+public on private turns; stale digests with private entries are invalidated;
   transfer inventory uses only public messages visible to the addressee.
4. **P1/P2:** lookup rebuilds live destination/history and checks receipt manifest
   content SHA-256 + recipient binding on every original/neighbor read across restart
   and revocation; `Dialog::TransferUncertain` resolves interrupted transfers without
   resend; `Dialog::TransferBrowser` pages metadata and fetches originals/neighbors on
   demand; preview shows remaining capacity/shortfall; EN/CS/AR both locale trees synced.

Verification (this workspace): `cargo fmt --all --check` exit 0; strict Clippy exit 0;
`cargo test --locked --workspace` **4,115 passed, 0 failed, 48 ignored**;
`--all-targets` **4,092 passed, 0 failed, 48 ignored**; release build exit 0; focused
rc-runtime project_transfer 20/0; rcommander project_transfer 10/0; i18n 68/0.
No paid provider requests. Native Windows VM `SLAVEK-WIN11` on `c10d08f` (Rust
1.100.1 MSVC, OpenSSL 3.5.10 vcpkg): rc-runtime project_transfer 20/0; rcommander
project_transfer 10/0; room privacy 1/0; rc-i18n 68/0. CI on
`c10d08f790d4cd885af9278544b38a0845b41cb1`: Quality gates 51184493335 **success**
(Linux 18m20s, Windows auth guard 22m9s), Linux UI regressions 51184493349
**success**. Details in `Docs/Chat3a1Stabilization-2026-12-22.md`.

## 2026-12-22 — CHAT.3a.1 partial: live chat/room preview, consent and dispatch

Live transcript inventory for chat and room (privacy/withheld filtering), shared
TransferPreview dialog with approve/cancel (chat toolbar and room composer),
real lease-backed single-writer claim, durable Prepared/Dispatching/Dispatched
journal lifecycle and exact-plan dispatch through chat and room provider paths
(no secondary projection when full history fits). Live permission-rechecked
lookup after reduced dispatch. 7 new tests (recording backend/provider, privacy,
UI dialog, crash unknown outcome); workspace 4,103/0/48, all-targets 4,080/0/48;
fmt/clippy/release clean. Remaining: automatic preview on model switch/
failover, UI lookup browser/interrupted-dispatch resolution, shared-room
automatic transfers. CI 51173692302 success on 44339bb (Linux 14m5s, Windows 18m58s); Windows VM native 44339bb project_transfer 5/0, room privacy 1/0, preview dialog 1/0. Docs: Docs/Chat3a1LiveIntegration-2026-12-22.md.

## 2026-12-22 — CHAT.3a.1 partial: lifecycle, real claim verification, live lookup authority

Added TransferJournal lifecycle phases and two-phase begin/complete dispatch
with OutcomeUnknown crash recovery (no resend), actual HandoverQueueStore lease
verification (conversation/token/expiry) plus HandoverLease::is_still_owned_at
and LeaseClaimVerifier, and per-read/neighbour LookupAuthority checks.
3 new tests (14 project_transfer total); workspace 4,096/0/48, all-targets 4,073/0/48; fmt/clippy/release clean. Next: build inventory from live
chat/room transcript, preview/consent UI, provider dispatch wiring and
recording-provider end-to-end tests. Docs: Docs/Chat3a1TransferLifecycle-2026-12-22.md.

## 2026-12-22 — CHAT.3a.1 partial: preview, consent, dispatch and lookup (headless)

Added transfer preview digest, manual/automatic consent with preapproved scope
matching (route/mode/budget/expiry/outgoing tokens), dispatch revalidation
(stale preview, consent digest, single-writer claim, paused decisions),
duplicate refusal with receipts, atomic TransferJournal crash recovery, and
reduced payload + permission-checked lookup_original/lookup_neighbors. Tests:
6 new project_transfer cases (11 total), no paid calls. Remaining: desktop/
room UI building the inventory from live transcripts and presenting preview/
consent, actual chat dispatch wiring, and live recording-provider acceptance.
Local workspace 4,093/0/48, all-targets 4,070/0/48; fmt/clippy/release clean; CI 51144514691 success on 694e1c0 (Linux 35m44s, Windows 39m7s). Windows VM native 694e1c0 project_transfer 11/0. Docs: Docs/Chat3a1PreviewConsentDispatch-2026-12-22.md. Next: wire preview/
consent into chat model/UI and dispatch payloads through the provider path.

## 2026-12-22 — Provider API key storage indicator (implemented)

Implemented the planned storage indicator in the provider model layer and
Options → Models. `ProviderKeyStatus` (Stored/Missing/Locked/Unavailable) uses
the inference slot, cached by generation and refreshed on open/rebind/wallet
lock-unlock/key changes; failed wallet writes roll back instead of appearing
stored. EN/CS/AR labels appear next to each write-only key field; no provider
traffic or secret readback. Tests: routing model wallet matrix + failed writes
+ stale generation + panicking provider; UI harness labels and live lock/unlock
refresh. Local workspace 4,087/0/48, all-targets 4,064/0/48; fmt/clippy/release clean; CI 51138044135 success on 9fa2780 (Linux 14m46s, Windows 18m15s). Windows VM native 9fa2780: targeted 4/0, full rcommander lib 1,163/0/13. Docs: Docs/ProviderKeyStorageIndicator-2026-12-22.md. Next: CHAT.3a.1
preview/consent/dispatch and indexed lookup.

## 2026-12-22 — Provider settings follow-up (planned)

The owner confirmed Windows #63 works. See **API key storage indicator** in
ImplementationPlan.md. Start with wallet fixtures in the provider model layer
(`crates/rcommander/src/model/routing.rs`). Show the resulting status beside
the key field in `crates/rcommander/src/ui/dialogs.rs`. Keep the field empty
after saving and distinguish storage from authentication. No live calls needed.

## 2026-12-22 — Windows proxy and remote chat context (PR #95, #96)

Start from current main. The owner confirmed the proxy fix in Windows build
#61 (974d59b). HTTP 401 disappeared after the owner re-entered the API key.
No authentication changes requested. Treat a subsequent finish_reason=length
during reasoning separately. DeepSeek reports context and completion capacity
independently. The old catalogue missed effort.supported_levels and the
reviewed route could request just 1,024 completion tokens.

- Use the full known provider window across remote chat and workspace editing.
  Model and chat controls display it read-only. Keep local hardware tuning and
  unknown capacity prompts. Do not rewrite persisted profiles. Preserve explicit
  output limits, quotas, transport byte budgets and per-request consent.
- Official DeepSeek fallback is 1,048,576 context / 393,216 output. See
  https://api-docs.deepseek.com/api/list-models/ and ImplementationStatus.md.
  Custom endpoints require their own evidence. No discovery during review.
- Regression evidence: Actions 51055619948 failed effort discovery as expected.
  Run 51060505048 confirmed the new wire tests and exposed two old workspace
  expectations of 512 Ki tokens despite a 1 Mi-token provider report. Updated
  those window assertions only. Output exhaustion and transfer refusal remain
  required. See the verification record below.
- Manual acceptance: on the updated Windows build, reopen an older profile.
  Confirm the known remote window is read-only and local Ollama still allows
  adjustment. With authorization for live inference, repeat the Czech libc
  question and verify a visible answer and the request budget. Do not copy
  secrets into reports. No paid inference was performed during this work.

Verified on PR #96 head 44d69ab, merged as 879447f. [Quality gates
#519](https://github.com/afrowaveltd/RCommander/actions/runs/51063631480)
passed on Linux and Windows. Linux cargo test --locked --workspace passed
4,083 tests, 0 failed, 48 ignored. Formatting, strict Clippy and release passed.
[Windows x64 #63](https://github.com/afrowaveltd/RCommander/actions/runs/51063784188)
checked out 44d69ab and uploaded [the portable ZIP](https://github.com/afrowaveltd/RCommander/actions/runs/51063784188/artifacts/17549348986)
(retained until 2027-01-21). Windows chat subset passed 276, failed 0,
ignored 12. This supersedes #62, which failed the two legacy 512K assertions.
No live paid call or desktop acceptance was performed.

Resume CHAT.3a.1 below. Keep ENGUP.1–4 in the backlog. A translation agent
can work on its own short-lived branch from the same main SHA with an agreed
locale scope. Keep source keys, placeholders and formatting intact and use
the same reviewed handoff. No external agent access has been granted.

## 2026-12-21 — CHAT.3a.1 partial: headless inventory/fit + real frozen requirements

Added `rc-runtime::project_transfer` (audience-scoped revisioned inventory,
included/reference/redacted/unavailable evidence, essential-source block,
complete-request fit via chat_context::project, explicit unknown-window pause,
ExcerptOnly denial, identity/delegation/language/reasoning/tools/cost gates,
ReducedContextWithLookup and mandatory-overflow pause) and wired recovery/queue
to real frozen participant identity, turn sequence, language, requested
reasoning and offered tools. Handover candidate window is now Option<u64> with
`handover.wait.context_unknown`; no fixed participant/turn/English/reasoning/
tools/language list/u64::MAX context fallback. Tests: 5 project_transfer, 1
handover_queue restart, 2 rcommander Czech turn/handover. Next: preview and
consent UI, dispatch with stale-preview/history-change rejection, indexed
lookup retrieval with per-read permission, destination profile resolution and
live recording-provider acceptance. Local workspace 4,077/0/48, all-targets 4,054/0/48; fmt/clippy/release clean; CI 50915492809 success on dc6a035 (Linux 16m22s, Windows 21m38s). Docs: Docs/Chat3a1HeadlessInventory-2026-12-21.md.

## 2026-12-21 — CHAT.4 independent-review fixes (before CHAT.3a.1)

`GitHubScope.reads` is `Option<Vec<GitHubRead>>`: missing legacy key normalizes
to all reads; explicit `reads = []` stays deny-all, renders `NoReads`, fails
`Check configuration`, refuses every gate read and survives serialization/restart.
Create/edit drafts with empty reads are refused. Every multi-step GitHub
operation captures one revision and rechecks exact revision and read permission
before each request and after each answer (adapter ticket + host final recheck);
mid-operation permission edit/account replacement/revoke withholds answers and
blocks later requests. `github_connection_save` writes the wallet token before
committing settings/gate, so a failed wallet write leaves the old configuration,
revision and active permissions unchanged (or creates nothing for a new one).
Tests added for all three; local workspace 4,069/0/48, all-targets 4,046/0/48; fmt/strict Clippy/release clean; CI 50905895777 success on cd97c89 (Linux 14m42s, Windows 22m45s).

### CHAT.3a.1 reconnaissance (2026-12-21, no code slice yet)

`chat_recovery::recovery_handover_next` currently hardcodes participant
`"chat"`, turn_id `0`, empty required tools, reasoning `false`, language
`"en"`; candidate capabilities are filled with empty tools, `supports_reasoning:
true` and languages `en/cs/ar`; context comes only from catalogue
`context_tokens`/`provider_context_tokens` with `u64::MAX` for unknown; write
outcome uses only the `write_unknown` flag. The new CHAT.3a.1 contract requires
real participant/turn identity, language/reasoning/required-tool requirements,
destination capability evidence and explicit unknown-window handling before a
full-history transfer can be decided. Next slice starts with the planned
recording-provider Czech project test and a headless inventory/fit decision,
without changing the global history filter or reviewed-remote restrictions.

## 2026-12-21 — CHAT.4 managed read-only GitHub connection

Added owner-scoped connection metadata/migration, headless add/inspect/edit/
revoke/reconnect service with wallet reference, shared live revision gate that
fences pending reads and withholds revoked/replaced answers, live wallet token
reload in research host, and thin Options → GitHub view (EN/CS/AR) persisted
across restart. Tests: service ownership/validation/revocation; gate pending
withholding and read refusal; host two-user isolation and zero-request after
revoke; model migration/persistence/restart; Options render. Local workspace 4,064/0/48, all-targets 4,041/0/48; CI 50898193212 success on 211c319 (Linux 18m20s, Windows 21m23s). CHAT.4 remains
partial (read-only); next write receipts/merge permission/room isolation and
native acceptance. Docs Docs/Chat4ReadOnlyConnectionManagement-2026-12-21.md.

## 2026-12-21 — Hermes next steps

**Assignment.** Continue RCommander from current main. Deliver a user-managed
read-only GitHub connection first. Then address
[full-context project takeover](Docs/ChatContinuity-2026-12-18.md#chat3a1--full-context-for-an-active-project)
before extending write authority. Keep these changes in separate verified
commits. If another worker has completed a step, inspect its evidence and
continue with the first uncovered case.

### 1. Establish the baseline

Read AGENTS.md, the current roadmap, status and
[CHAT.4 evidence](Docs/Chat4PullRequestChecks-2026-12-20.md).
Fetch origin, inspect branch, HEAD, status, diffs, active PRs and ownership
before editing. Preserve concurrent work. The last reviewed implementation
is `1def503` with evidence at `deda974`. The PR checks tool already works
through the research host. Verify it as a regression guard. Use temporary
profiles, fake wallet entries and recording transports. No paid calls, real
account changes, external mutations or deployment are part of this assignment.

### 2. CHAT.4 — Manage a read-only connection

- First reproduce a missing ownership or revocation check at the application
  boundary. Configure two isolated users and two agents sharing one room.
  Prove the wrong user or participant cannot access another's account,
  approved repositories, cached results or secrets. Count outbound requests.
- Trace `crates/rcommander/src/research_host.rs`, `rc-research`, the runtime
  research adapter, wallet, settings and broker. Reuse existing owners.
  Preserve `research.github.token_account` as a reference. Migrate existing
  configurations without duplicating secrets or silently broadening scope.
- Provide a headless connection service and a thin settings view to add,
  inspect, edit, test, revoke and reconnect a scoped account. Show owner,
  endpoint, repository allowlist, permitted reads and status. Keep secrets
  out of UI readback, settings, error text, evidence and logs. Preserve
  GitHub attribution. Cover EN, CS and AR and application restart.
- Verify repository and grant scope at dispatch and before disclosing results.
  Exercise a revoked pending read, revocation between PR and checks, account
  replacement and stale callbacks. Block further requests and withhold stale
  data. Confirm an authorized read still pins both evidence records to the
  same head SHA. Use a second fake connector to check the shared boundary.
- Keep this slice read-only. Plan issue creation and PR preparation with
  explicit receipts and uncertain-outcome recovery separately. Merge is
  independently authorized. A green check never grants a write.

### 3. CHAT.3a.1 — Preserve the project across takeover

Read [CHAT.3 closure](Docs/Chat3-Closure-2026-12-20.md). Start with a
recording-provider test for a Czech project with reasoning enabled and a
required tool. Trace the actual request through `model/chat_recovery.rs`
(`recovery_handover_next` and queue restore), `model/chat.rs`,
`model/chat/generation.rs`, `rc_core::handover` and
`rc_runtime::chat_context::project`. Inspect the current fixed values for
participant, turn ID, English, reasoning, required tools and candidate
capabilities. Check how a missing window is treated. Verify effective
settings and payloads at the destination before claiming a defect or fix.

Implement the headless inventory and fit decision first, then the preview,
consent and dispatch paths. Preserve existing restrictions on reviewed remote
requests. Never remove the history filter globally. If the current grant
covers only excerpts, require a distinct scope or wait. Verify a full transfer
from compressed history, exact-fit boundaries, indexed technical fallback,
denial, crash recovery and no duplicated writes against the linked contract.
Keep automatic recovery within its approved scope. Record any unmet dependency.

### 4. Verification and handoff

Start with focused checks and add the new cases to the appropriate suites.

```sh
cargo test --locked -p rc-research pull_request_checks
cargo test --locked -p rcommander --lib research_host
cargo test --locked -p rc-core handover
cargo test --locked -p rc-runtime --lib chat_context
cargo test --locked -p rcommander --lib chat_recovery
```

Check test selection. Record red and green evidence, run applicable workspace
gates from AGENTS.md, update status and handoff per slice, review the diff,
commit and push. Verify CI against the exact code SHA. Report main integration,
counts, ignored tests, unresolved work and mock versus live evidence.
The entries below are historical.


## 2026-12-20 — CHAT.4 partial: read-only PR checks

Added owner-scoped `github.pull_request_checks` (pinned head, check runs,
evidence hashes/untrusted, wallet token, approved repo) to rc-research and
research host; 4 mock tests + host dispatch pass; live read public
rust-lang/rustlings PR #2477 (8 checks). No mutation authority added. CHAT.4
remains partial; next slice connection management/wallet grants and mutation
receipt boundary. Docs Docs/Chat4PullRequestChecks-2026-12-20.md.

## 2026-12-20 — Ollama Cloud reasoning allowance

Fixed DeepSeek-through-Ollama-Cloud stopping with no visible answer after a 1M
window choice: routed chat default output was 1,024 and spent on hidden
reasoning. Reasoning-capable chat now defaults to min(16,384, window/4), with
reviewed remote path using catalogue Reasoning capability; explicit owner limits
unchanged. Live real test passed (visible 2,350-char answer, no error) plus three
recording tests. Details Docs/OllamaCloudReasoningAllowance-2026-12-20.md. Local gates 4,049/0/48 and 4,026/0/48, fmt/clippy/release clean; CI 50693719346 success on 18a75c3. Proxy UI committed in d664d3b.

## 2026-12-20 — Proxy configuration UI

Added Options → Proxy (System default / Environment / Direct / Manual endpoint
and bypass) with static system/environment reports, PAC/WPAD warning, validation
and no credential echo. Shared transport already applies settings.proxy to
DeepSeek and other hosted providers; docs in Docs/ProxyConfiguration-2026-12-20.md.
Tests: proxy options validation and all Options tabs render. Next: full local
gates and Windows native check if desired.

## 2026-12-20 — CHAT.3 closure

Documented all 47 ignored tests (35→45 CHAT.3 delta + 2 real write-crash
helpers), added real staged-write SIGKILL test, exposed in-flight unknown queue
state with explicit cancel UI and test, recorded LFM quality observation and
remaining audit limits in Docs/Chat3-Closure-2026-12-20.md. CHAT.3 closed as
implementationally complete with explicit verification limits; next plan stage
CHAT.4. Local gates 4,045/0/47 and 4,022/0/47, fmt/clippy/release clean; quality gates 50691047349 success on 1a23f3c (Linux 14m20s, Windows 25m44s).

## 2026-12-20 — CHAT.3 gap closure

Closed cloud-to-cloud (owner preference preserved across review + known price
metadata; unknown paid price still waits), true confirmed-partial mid-stream
continuation with two real local models, atomic send claims/heartbeat/fencing
and two-OS-process race, real child-process SIGKILL workspace crash test, provider
failure taxonomy with strategy keys, and real native Windows GUI typing/sending
the room answer (verified in transcript and room JSON). Explicit boundaries:
in-flight unknown outcomes are never auto-repeated and provider exactly-once is
not guaranteed; no paid quota/credit exhaustion was triggered (injection/pattern
evidence only). Local gates 4,044/0/45 and 4,021/0/45, fmt/clippy/release clean;
Quality gates 50686489974 success on 892b655 (Linux 14m5s, Windows 26m18s). Details in ImplementationStatus.md.

## 2026-12-20 — CHAT.3 live acceptance matrix

Ran live opt-in tests against local Ollama (`granite4.1:8b`) and cloud models
through the local Ollama endpoint (`glm-5:cloud` retired 410, `gemma4:31b-cloud`),
plus a transport-injection proxy. Positive: real local output limit (`length`
with max 8), real retired-cloud 410 to real local handover, two actual Model
clients racing one queue item (one provider call), lease renewal/fencing, and
native Windows UI screenshots of room + chat on 7f93a40. Negative/remaining:
transport cut did not yield a partial event (clean before-output retry), real
cloud-to-cloud handover did not select the second cloud model and kept the
question, no live process-kill during a real workspace write, and no background
lease heartbeat (fixed 300 s TTL with renew API + pre-send ownership check).
Local gates: workspace 4,041/0/40, all-targets 4,018/0/40; fmt/clippy/release
clean. Quality gates 50680590007 success on 7f93a40 (Linux 15m39s, Windows
22m58s). Details in ImplementationStatus.md.

## 2026-12-20 — CHAT.3 acceptance hardening

Added unknown-write VerifyWrite gate and queue flag, lease ownership checks and
thread-race/expiry tests, revocation-while-waiting recheck, explicit queue
preservation and cancellation on a new question, continuation correction
permission, and provider-ready automatic queue re-evaluation. Workspace
4,038/0/36, all-targets 4,015/0/36; fmt/clippy/release clean. Live hard-limit,
hosted-to-local transfer and live crash tests remain unverified and are recorded
as negative/remaining evidence in ImplementationPlan.md and status. Quality gates
50672768173 success on `ae175f2` (Linux 16m4s, Windows 24m40s).

## 2026-12-20 — CHAT.3 mid-stream continuation

Preserve text-only partial model output on mid-stream failure and continue on the
next authorized route using the existing continuation boundary; tool rounds set
side_effects and block this path, workspace/clipboard stay on checkpoints. Frozen
request binding updates to the new route while text/flags stay frozen. Continuation
waits enter the durable queue as not-auto-resumable. Tests: mid-stream failure ->
second model call order/context/partial lines; continuation wait not auto-resumed.
Workspace 4,032/0/36, all-targets 4,009/0/36; fmt/clippy/release green. Run
50666989652 failed to compile on missing ChatJob fixture fields (fixed in
a65be32); quality gates 50668190166 success on a65be32 (Linux 12m38s, Windows
22m34s).

## 2026-12-20 — CHAT.3 grants and durable waiting queue

Added per-destination stored handover grants with idempotent grant/revoke and
wired them into recovery candidate selection (remote allowed only with global
remote permission and an exact active grant). Added rc-core::handover_queue:
durable per-conversation waiting item independent of composer/GUI, read-back
saves, lease-based double-start protection with expiry takeover, and one-time
model resume after rechecking policy and authorization. Tests: 10 new; workspace
4,030/0/36, all-targets 4,007/0/36; clippy/fmt/release green. Mid-stream partial
continuation and the full CHAT.3 acceptance matrix remain.

## 2026-12-20 — CHAT.3 handover wired into chat recovery

Recovery fallback now asks the shared handover policy for the next authorized
local route (admission from routing; exact auth, policy, context, budget and
no-loop checks from handover). Waiting reasons localize EN/CS/AR into recovery
evidence. The frozen request and route_wait persist in the rolling recovery
record; restart restores the draft/unfinished notice without auto-send or
reconstructed grant. Three tests; workspace 4,020/0/36, all-targets 3,997/0/36.
Remote automatic handover and the remaining live/restart-race acceptance are
still open. Quality gates 50661919885 success on `f3e6e6f` (Linux 14m4s,
Windows 17m16s).

## 2026-12-20 — CHAT.3 headless handover policy

Added rc-core::handover, the pure CHAT.3/3a first slice: ordered compatible route
selection with fresh per-destination authorization, destination policy,
tool/context/reasoning/language checks, budget/unknown-price waits, explicit
model-only and pinned safety, draining/no-loop rules and named wait reasons.
Not wired into chat dispatch yet. Nine tests; workspace 4,017/0/36, all-targets
3,994/0/36; clippy/fmt/release green. Quality gates 50658179212 success on
`9317ad8` (Linux 14m36s, Windows 17m32s).

## 2026-12-20 — Room human-question GUI and live three-route room pass

Added room GUI for asking/answering the human: pending questions with asker
labels, per-question drafts, send-answer, Ask-human composer mode, persistence
across restart and EN/CS/AR localization. Live local Ollama multi-route room
test passed (four participants, three models, exact order) in 63.56 s and was
unloaded; config unchanged. Old cancelled CI 50636006707 with X jobs is recorded
as an unexplained intermediate state; green 50637077044 does not explain it.
Windows native screenshot verified pending question, asker identity, answer
field and Ask human control; manual typed answer was not scripted and a second
surface remains unverified. Quality gates 50647341236 success on `16a8324`
(Linux 14m52s, Windows 25m49s). Workspace 4,008/0/36, all-targets 3,985/0/36.

## 2026-12-20 — Compression policy wired into room turns

Resolved service-aware profiles drive optional economic room compaction; explicit
Disabled skips only economic work, technical fit always remains. Roster reports
mode/trigger; CHAT.2a.4 acceptance added for three-agent order, late reader,
reorder, paused consensus, correction/dissent preservation. Headless agent-to-human question protocol added
(no GUI entry point yet); no live three-route or interactive multilingual GUI
pass. Workspace 4,003/0/35, all-targets 3,980/0/35. Quality gates 50637077044 success on
`adade78` (Linux 12m15s, Windows 26m27s).

## 2026-12-20 — Recommended-context reset and compression resolver

Added **Use recommended context** to generation settings (clears only
working/runtime context for the selected scope; preserves output/reserve/
reasoning). Added `rc-core::compression` headless CHAT.2a.3a policy resolver
(8 tests: factory table, layered overrides, two accounts, explicit Disabled
under a factory update, per-field reset, invalid-update rollback, validation,
JSON round trip). Multi-model fit covered by a deterministic reduced-memory
test; live Ollama on this host keeps only one loaded model, so a two-model live
measurement was not possible without changing server settings. Workspace
3,993/0/35, all-targets 3,970/0/35. Quality gates 50630628747 success on
`44d80c6` (Linux 16m22s, Windows 26m19s).

## 2026-12-20 — Ollama chat context

`recommend_chat_window` aims at the architecture ceiling (65,536 floor, memory
fit cap; 32K models stay at 32K), and ordinary chat now requests it as `num_ctx`.
Room turns use the same plan. Hosted/unknown providers unchanged. Owner window
still wins; chooser starts at 32K. Workspace 3,982/0/35, all-targets 3,959/0/35. Quality gates 50626452302 success
on `e0ead99` (Linux 13m53s, Windows 26m8s).

## 2026-12-20 — Per-participant room memory digest

When a room participant's older visible history still does not fit, a
deterministic extractive digest is saved for that participant only, with version,
source message ids/authors, an opaque binding fingerprint and a covered-through
message. Recent tail stays verbatim; newer messages are sent once; originals are
rebuilt only when still tight; binding changes or unreadable sources discard it;
other participants never receive it. Room rules 21, session 23, UI 4; workspace
3,976/0/35, all-targets 3,953/0/35; fmt, strict Clippy, release build and Windows
cross-check clean. Live three-provider `Ask everyone` (local `granite4.1:8b`,
`deepseek-v4.1-flash:cloud`, `gemma4:31b-cloud`) answered the seeded history; all
returned limit 142. A second Granite turn built digest v1 through #13 and showed
memory v1 through #13 with 735/1280 tokens (down from 1241). Native Windows at
`4d073e7`: model::room 23/0, ui::room_window 4/0, release build exit 0;
interactive GUI blocked by the locked console. Quality gates 50619342594
success on `4d073e7` (Linux 15m04s, Windows 21m18s); UI regressions 50619342561
success.

## 2026-12-20 — Per-participant room working view

Each room turn projects the speaker's own visible message list (room rule plus
its instructions; own replies as assistant, others labelled) through the shared
generation plan and `chat_context::project`. A smaller binding shortens only that
agent's view; the transcript and other agents stay intact. Unknown windows and
impossible fits send nothing with a localized notice; the roster shows last
request token use and shortened history. Room rules 19, session 19, UI 4;
workspace 3,970/0/35, all-targets 3,947/0/35; fmt, strict Clippy, release build and
Windows cross-check clean. Live local Ollama: qwen3.8 answered inside a 4096
window with the roster showing 1078/4096 tokens; a cold unknown flint refused
before sending. Native Windows at `13bbe81`: model::room 19/0, ui::room_window
4/0, release build exit 0; interactive GUI launch blocked by the locked console
with no logged-on session. Quality gates 50613786979 success on `13bbe81` (Linux
13m33s, Windows 20m38s); UI regressions 50613786949 success.

## 2026-12-20 — Queued public room intervention

A public message sent while a round runs is recorded at once and saved in the
room's pending queue; the current speaker keeps streaming. At the next boundary
(reply, pass, interrupt, ready gate, Continue) the old round closes and the
queued question opens a fresh round, one per boundary in FIFO order. Private
messages are refused during a running round so they cannot silently change the
public goal; invalid queued targets drop with an error. Room rules 19, session 16,
UI 3; workspace 3,966/0/35, all-targets 3,943/0/35; fmt, strict Clippy, release
build and Windows cross-check clean. Quality gates 50606923185 success on
`21ea243` (Linux 15m44s, Windows 20m44s); UI regressions 50606923168 success.

## 2026-12-20 — Room streaming and interrupt

Only the current speaker streams through `chat_stream_controlled`; pieces appear
in the room transcript as they arrive and one final reply is committed when the
turn ends. **Interrupt now** cancels the stream, keeps the received text marked
interrupted, consumes the slot and stops the round, so no later agent is asked.
A stopped worker's late completion cannot commit; the flag persists with the
room. Room rules 14, room session 12, room UI 2; workspace 3,956/0/35,
all-targets 3,933/0/35; fmt, strict Clippy, release build and Windows
cross-check clean. Quality gates 50556583682 success on `cc6217a` (Linux 13m0s,
Windows 20m10s); UI regressions 50556583482 success.

## 2026-12-19 — Room persistence

Room roster/transcript/round saved to `<config>/rooms/room-1.json`; no bindings,
endpoints or credentials. Restore rebuilds a binding only from a unique current
provider+model match; a running round sends nothing until Continue. Room session
10 tests; workspace 3,950/0/35, all-targets 3,927/0/35. Quality gates
50552237114 success on `7ee418d` (Linux 15m2s, Windows 17m36s).

## 2026-12-19 — Room provider dispatch (one named agent)

A public/private question to one configured agent starts one plain provider turn
with only that agent's visible transcript; no tools, workspace or second agent.
Remote endpoints honour `allow_remote_models`; Ask everyone now dispatches each
configured agent in roster order, one turn at a time; manual agents stay pass-based. Streaming/persistence later. Room session 8 tests (sequential Ask everyone plus a provider turn that cannot see
another agent's private message); workspace 3,948/0/35, all-targets 3,925/0/35.
A snapshot-listing test was made independent of save-second timing; newest-first
product order unchanged. Quality gates
50547827395 success on `1453925` (Linux 14m2s, Windows 25m50s).

## 2026-12-19 — Room roster/composer and discuss readiness

Desktop room window (Agent → Room or `--room`): roster, mute/pause, owner-visible
transcript, composer for one/everyone/private/discuss, current speaker and Pass.
Discuss requires every eligible agent's explicit readiness; a pass is not assent;
a new question resets the gate. No provider dispatch or persistence yet. Room
rules 11, session 4, UI 1; workspace 3,944/0/35, all-targets 3,921/0/35. Windows
interactive: `--room` window, owner roster and an added Anchor agent; the send
click was not accepted by automation, so send is test-verified only. Quality gates
50535945767 success on `50ea2ea` (Linux 14m12s, Windows 26m1s).

## 2026-12-19 — CHAT.2a headless room foundation

`rc-core::chat_room` adds stable participants, audience/respondent on every
message, public-to-one / ask-everyone / private choices, one floor per round,
one final reply per slot, pass, muted/paused eligibility and private-digest
isolation. Eight tests; workspace 3,936/0/35, all-targets 3,913/0/35. No UI,
provider dispatch, discuss readiness, agent requests or persistence yet.
Quality gates 50529578974 success on `e2fa260`; UI regressions 50529578961.

## 2026-12-19 — Windows pane surface

Launched with `--chat-pane`: the window showed the files on the left and the
Agent chat on the right, with the restored Czech question/answer, notice and
draft. Both surfaces now have interactive evidence; #88 closed. Quality gates
50529578974 success on `e2fa260` (Linux 16m47s, Windows 23m58s); UI 50529578961.

## 2026-12-19 — Interactive Windows restore

Launched the Windows release with `--chat` and a seeded record: the window showed
the Czech question and answer, the restore notice and the saved draft; nothing
was sent. `--chat` only sets `show_chat_panel`. The embedded pane was not driven
manually; its copy path is covered headlessly. Quality gates 50524923360 success
on `6fc63ff` (Linux 14m5s, Windows 26m30s).

## 2026-12-19 — #88 export and cancellation

Added model tests: a continued answer exports its joined text once with the
notice; a cancelled continuation keeps the accepted prefix once and records the
stop. Copy on both surfaces was already covered. Interactive Windows UI remains
open. Model 24; same green quality gates 50522198751.

## 2026-12-19 — Workspace reference in recovery

Recovery stores a workspace label, revision digest, count and up to 128
relative-name/size/fingerprint attachments — no contents or absolute sources.
Restore says unchanged, changed or missing and never reopens it. Reopening from
the checkpoint path re-records the reference. Workspace 10, store 26, model 22;
workspace 3,928/0/35, all-targets 3,905/0/35.

## 2026-12-19 — Context rejection code

Provider 400/413/422 answers that name a context/input/token length are reported
as `provider.context`; a generic 400 stays `provider.request`. One model test;
model suite 20; workspace 3,922/0/35, all-targets 3,899/0/35. Quality gates
50515649638 success on `cfe5f5c` (Linux 14m39s, Windows 20m39s).

## 2026-12-19 — Windows timing assumptions

Retention now derives its expected survivors from `saved_at` rather than names,
and the exhausted-fallback test waits for `recovery.exhausted` instead of an
intermediate `ai.route.failed`. Both pass natively; quality gates 50510430925
success on `6c989dc` (Linux 11m54s, Windows 17m2s).

## 2026-12-19 — Native Windows UI/test check

On SLAVEK-WIN11 at `90cfd5e`: store 25/0, model recovery 19/0, snapshot-window UI
1/0. At `6c989dc` the flaky exhausted-fallback test passes. The release binary
launches; an interactive chat restore was not completed because window
automation could not focus the chat control reliably.

## 2026-12-19 — Tool intent in recovery

The last tool step is recorded as a label/state only (`requested`, `ran`,
`refused`, `failed`, `unknown`); the tool loop emits it before dispatch. Restoring
an unfinished turn names the step and says it was not retried; no arguments,
results or reasons are stored and nothing is replayed. Both an automatic restore
and a named-snapshot restore add the note. Store 25, model 19; workspace
3,921/0/35, all-targets 3,898/0/35. Quality gates 50492267065 success on
`78e8076` (Linux 14m0s, Windows 25m5s); UI regressions 50491750077 success on
`61dbe1e`.

## 2026-12-19 — Requested settings in recovery

`recovery_state` now fills `settings` and `binding` from the planner diagnostics
(or the owner's override): working context, max output, answer reserve, reasoning
and the exact provider. Evidence only — restore reuses no binding and sends
nothing. Direct turns leave locality false instead of guessing. Store 24, model
18; workspace 3,917/0/35, all-targets 3,894/0/35. Quality gates 50489047670
success on `01e299b` (Linux 15m37s, Windows 18m14s); no UI-window change.

## 2026-12-19 — Named snapshot UI

A **Snapshots…** button opens a window to save, restore and delete named copies.
Restore refuses while an answer runs, clears transient conversation state
(pending decisions, remote review, workspace offer, job, sources, unsaved
document, project pin), restores only the snapshot's transcript/draft/model/
receipt/privacy, sends nothing, and force-saves the rolling record. The window
lists snapshots from **every conversation**, with date/model/lines, so a named
copy survives a clean restart; restoring another conversation's copy makes it
current. Snapshot names accept Unicode, spaces and ordinary punctuation but
remain one safe path component. Store 23, model 17, one UI smoke test; workspace
3,915/0/35, all-targets 3,892/0/35, clippy/fmt/release green. Quality gates
50486481653 success on `236448e` (Linux 13m48s, Windows 18m5s); UI regressions
50486481654 success.

## 2026-12-19 — Native Windows acceptance

On SLAVEK-WIN11 (Rust 1.100.1 MSVC, vcpkg OpenSSL static-md), worktree at
`85c10e6`: `chat_recovery` 21/0, `recovery_persist` 15/0, release build 3m28s,
binary 40.8 MB reporting commit `85c10e6`. Native store/model execution,
including the Windows lock; not an interactive GUI run.

## 2026-12-19 — Cross-process recovery lock

`<root>/.lock` is held with `flock` on Unix or a no-sharing handle on Windows for
every store operation; a two-second wait ends in `Busy`. The OS releases it on
crash, so there is no stale timeout. Internals use an unlocked helper to avoid
taking it twice. Tests: two stores × 10 saves leave sequence 20 and one
generation; a held lock yields Busy; `.lock` is ignored by scanning. Store suite
21. Quality gates 50476083289 success on `9388095` (Linux 16m28s, Windows
18m33s).

## 2026-12-19 — Cancelled copy cleanup

CI exposed that a copy cancelled after creating its target left the new
directory behind. `ops::copy` now removes only a root it created when the
operation is cancelled; an existing destination is untouched. A focused unit
test and the two-pane cancellation test cover it. This covers a root the copy
created; cancelling a merge into an existing destination can still leave
already-copied children (per-entry rollback is a separate change).

## 2026-12-19 — Recovery retention

Finished automatic records are pruned at startup after 90 days, keeping the
newest 20. Drafts, unfinished turns, streaming lines, unreadable records and any
conversation with a named snapshot are never removed; `max_age_days = 0`
disables the pass. Three store tests cover the policy; store suite 18. Quality
gates 50473222822 success on `7f41faa` (Linux 13m18s, Windows 17m40s); UI
regressions 50471350650 success on `1aa5526`.

## 2026-12-19 — Live synthesis feedback for original analysis

**Owner report.** Analysis with Ollama Cloud DeepSeek showed a spinner and rising
token counts while no text appeared.

**Cause and fix.** Synthesis chunks were suppressed while `Synthesising` and no
line existed to draw them. `SynthesisStarted` now opens one live line; visible
chunks render there under "Composing the answer…", the wait status names the
composition before any text arrives, and `SynthesisCompleted` replaces that
line's text instead of adding a second. Failures commit the
partial text with the existing incomplete note. Four `synthesis_live` tests
include the synthetic event sequence through `poll_chat`.

**Hosted.** Quality gates 50466638239 and UI regressions 50466639586 success on
`3972700` (Linux 12m28s, Windows 25m42s).

**Live confirmation.** The owner confirmed the same Ollama Cloud DeepSeek analysis
now shows the answer while it is composed. Reasoning-only output still shows no
visible answer and ends with the existing note.

## 2026-12-18 — CHAT.2 first slice: a recovery store with two validated generations

**Goal.** Make an interrupted conversation recoverable without inventing a second
checkpoint engine, starting with the durable half: one automatic record per
conversation, written so that a crash cannot leave a half-published state.

**Delivered.** `rc_core::chat_recovery` (headless, not yet wired). Two slots per
conversation; save writes the inactive slot to a temp file, syncs, publishes
atomically, reads back through the load path and validates a SHA-256 checksum,
then reclaims the older generation. `load` picks the highest valid sequence and
reconciles a leftover candidate. Invalid candidates never win over a readable
one; two unreadable generations are reported; a foreign record in one slot is
ignored while the other is readable. Sequence and time are store-assigned.
Named snapshots are independent of the rolling pair. The record has no field for
credentials or provider reasoning.

**Tests.** 9 tests in `chat_recovery::tests`, including 50 saves + restart with
exactly one generation and two restorable snapshots, stage/crash/reconcile,
injected write failure, tampering, foreign record and name validation. Focused
Clippy clean.

**Wiring.** Attached in `RCommanderApp::boot`; restored unfinished work (turn or
draft) with a visible note and no automatic re-send. Saves at first send (a
failure blocks the send), at turn admission, every two seconds when the state
changed, and on exit. A clipboard draft keeps its provenance flag; withheld
lines make a restored conversation private conservatively.

**UI harness fix.** Two `ui_smoke` polling loops used `run()` while a spinner was repainting and
could exceed its step budget on a slow runner; they now use `step()` until the condition, then
`run()` once. Focused tests pass.

**Startup and damage.** `latest` reports unreadable conversations alongside the
newest readable record; startup names them. An unreadable current record is kept
on disk, a fresh id is started and the draft can still be sent. Ids include
nanoseconds and a process counter.

**Tests.** Store 15, wiring 15 (including a partial answer named as cut off,
the last receipt surviving a restart, the wait reason and next action, a
pending decision named as not restored, a real gated provider turn saved while
running and closed after completion, and a first-save failure blocking the
send).

**Hosted.** Quality gates 50387581739 success on `36e1a27` (Linux 12m33s,
Windows 25m25s); UI regressions 50387581896 success. The first Windows attempt
failed only the pre-existing `provider_recovery` timing test
`a_draft_typed_during_recovery_does_not_replace_the_question`; the rerun passed.
It is a flaky gate, not a store regression (the test attaches no store).

**Hosted (damage handling).** Quality gates 50415848223 and UI regressions
50415848249 success on `60557de` (Linux 14m15s, Windows 25m32s). Earlier:
quality gates 50407091965 and UI regressions 50407091913 success on
`ce6fbba` (Linux 13m57s, Windows 25m23s). Earlier: quality gates 50397547889 on
`4ffaa6a` (Linux 16m14s,
Windows 25m12s), including the provider-recovery test that flaked before; the
partial-answer slice is green at quality gates 50402354345 and UI regressions
50402354417 on `2ac995c` (Linux 14m37s, Windows 18m0s).

**Owner.** Every generation and snapshot carries an owner id derived from the
profile path (truncated SHA-256, no user name); a record from another profile is
refused. `provider_recovery`'s draft-during-recovery test now waits up to 10s for
its expected fallback answer instead of stopping on a quiet frame.

**Not done.** Tool intents, the workspace revision, attachments and the
outstanding approval objects themselves (only their reason and next safe action
are recorded), cross-process locking and the named-snapshot surface are still
open. Plaintext
local storage has no separate opt-out or encryption yet. This is a partial
CHAT.2, not a completed recovery feature.

**Evidence.** `cargo test -p rc-core --lib chat_recovery` 10/0/0; workspace
3,878/0/35; all-targets 3,856/0/35; `cargo clippy --workspace --all-targets -- -D
warnings` and `cargo fmt --check` exit 0. Hosted CI is recorded with the push.

**Next.** Wire the safe boundaries (turn admission, streaming cursor, effect
dispatch, verification, completion) into `ChatSession`, plus a restore offer.

## 2026-12-18 — Main is the only branch; stale work recovered or verified

**Owner direction.** Main is the branch the owner uses. Development, review and
planning branches are per-task: create one, verify, merge into `main`, delete it.
The owner asked for the resulting debt to be cleaned up and for unfinished work
to be made visible.

**Branches.** 61 remote heads → 1 (`main`); 3 worktrees → 1; 20 local branches →
1. Classified before deleting: 49 fully merged; 11 whose content was already on
`main` under later work (POL.0/interactive help/constructive feedback/native-AI
toolbox docs, responsive-Markdown fix, reviewed-remote identity, PR46 test,
Windows original-reader workflow steps, three planning branches with
patch-equivalent commits); one unmerged branch **recovered** —
`integration/native-workflow-polish` carried the only end-to-end two-pane test
and is now `47dc87d` on `main` with its walkthrough and manual acceptance docs.
Local WIP `recovery/phase-43-6` and `review/pr46-adversarial` were historical
reproductions whose fixes/tests are already on `main`.

**Issues.** Closed as delivered, with evidence comments: #30 (panel context and
read-only originals), #33 (`get_system_info`), #52 (Strata), #57 (multi-file
source set), #58 (document creation) and #64 (authorized remote analysis).
Open issues were left open with their remaining scope: #86–#89 (P1 chat) and
#91 (main-first governance and the remaining registry/template milestones) now
carry a status comment; the backlog (#1, #2, #27, #28, #31, #32, #34–#36, #39,
#59, #62, #63) was not closed for a reason.

**Tests.** The recovered fixture passes unchanged on current `main`:
`cargo test --locked -p rcommander --test native_workflow` **4 passed, 0 failed**
(find → preview → edit → copy with collision → verify; Unicode name; vanished
source; cancelled copy). `cargo clippy --locked -p rcommander --test
native_workflow -- -D warnings` clean.

**AGENTS.md.** The owner approved the main-first rule on 2026-12-18; it is now
recorded under "Git safety and recoverable work" (per-task branches, merge to
`main`, delete after verification, never discard unmerged work, never guess the
current branch). #62 stays open for native
Windows acceptance even though its code is complete; #63's progressive streaming
and #59's remaining OEM pages stay open. No release was published.

**Next.** Continue on `main`: CHAT.2's rolling recovery point is the next plan
item.

## 2026-12-18 — CHAT.1: an ordinary chat turn fits and reports its real window

**Goal.** Close the first uncovered [#86](https://github.com/afrowaveltd/RCommander/issues/86)
case: a coding question through a hosted Ollama alias stopped during reasoning
with a small-context message and no visible answer, and the turn could not say
which binding, which window or which stop reason was involved.

**Delivered.**

- `GenerationPlan` now separates the owner's `context_tokens` (a ceiling) from
  a catalogue-recorded provider capacity (evidence). An ordinary chat resolves
  whenever no owner ceiling is stated, so a live report can supply the window;
  a fresh report supersedes the older record rather than being capped by it.
  A routed binding whose catalogue states the window keeps the cheap path.
- `admission::Requirement` carries the window the request was assembled for,
  and `Dispatcher::admit` fills it from the resolved generation. Admission and
  the projection now agree even when the catalogue holds an older measurement.
- A chat with no evidence of a window pauses before dispatch: nothing is sent,
  the provisional turn is withdrawn and its text returns to the composer.
  `ContextChoice` carries the task, so choosing saves the value under `Chat`
  (or `Original`) for that exact binding; the preserved message is then sent
  exactly once. *Not now* sends nothing and keeps the draft, so the next Send
  asks again instead of turning a deferral into a silent setting. A reviewed
  remote turn asks the same question without any probe.
- `provider_failure_context` names quota (429/402 plus an announced retry
  delay), credentials (401/403), malformed request (400/413/422), transport
  (including a policy denial) and an unexplained provider message. A stopped
  turn appends the provider's own finish reason to RC's sentence.

**Tests.** New recording-provider matrix
`model::chat::tests::chat_window` (9 tests): direct model with a reported
window and no profile; stale recorded vs fresh live; reviewed hosted alias over
the loopback wire with an unknown window (pause, zero sends, draft kept);
choose/save/resume once; decline/retry; explicit Chat profile; reasoning-only
stop (one send, provider reason shown); reasoning-only stop without a limit;
window too small for the offered schemas (no send, named component). Fixtures
that only needed a stateable window were taught it — `GatedProvider`,
`ToolProvider`, the clipboard `Advisor`, the blocked-provider catalogue,
`provider_recovery`'s two models and `ui_smoke`'s `ChatStub` — rather than
weakening the new behaviour for every fixture.

**Evidence.** Linux, stable toolchain, temporary `RCOMMANDER_CONFIG_DIR`.

- `cargo fmt --all --check` exit 0
- `cargo test --locked --workspace` **3,865 passed, 0 failed, 35 ignored**
  (68 binaries; baseline 3,855 + 10 new)
- `cargo test --locked --workspace --all-targets` **3,842 passed, 0 failed,
  35 ignored** (55 binaries)
- `cargo test --locked -p rcommander --lib` **1,104 passed, 0 failed, 14 ignored**
- `cargo clippy --locked --workspace --all-targets -- -D warnings` and
  `cargo build --locked --workspace --release` exit 0
- Hosted [CI 50368049550](https://github.com/afrowaveltd/RCommander/actions/runs/50368049550)
  **success** on `3ac7bc0` (Linux workspace, Windows authentication guard with
  its isolated chat steps, downloadable Windows build). Optional SFTP and
  snapshot jobs skipped.
- `/tmp/rc-workspace-tests3.log`, `/tmp/rc-alltargets.log`, `/tmp/rc-clippy2.log`

**Not done / unverified.** No live hosted alias, paid request or desktop run;
the reviewed path was exercised through a loopback wire. Native Windows UI is
unverified. A provider-side context rejection is reported as `provider.request`
rather than parsed out of provider prose, so a provider that refuses for
context-specific reasons is distinguishable from quota, credentials and
transport but not yet from another malformed request. A reviewed turn that
pauses asks for its window after the disclosure review; the unused approval is
not retained, so the resumed message is reviewed again. Moving that question
before the review (or retaining the reviewed run) is a UX follow-up, not a
safety gap. #87's full receipt path, #88's copy/export half and #89's
project-only remote contract remain open.

**Next.** CHAT.2: one rolling automatic recovery point per conversation or task,
built on the existing session store and checkpoint references.

## 2026-12-18 — Evening start for chat reliability and context policy

[Delivery order](ImplementationPlan.md#chat-continuity-and-remote-access) ·
[Provider profiles](Docs/ChatContinuity-2026-12-18.md#chat2a3a--provider-compression-policy) ·
[Handover](Docs/ChatContinuity-2026-12-18.md#chat3a--capacity-and-handover-across-providers) ·
[Quality benchmark](ImplementationPlan.md#451a--maximum-capability)

**Start here.** Fetch current main and inspect the working tree, active PRs
and uncommitted changes. This planning pass reviewed `c6e9087`, which includes
PR #90. Preserve its tested behaviour. Use an isolated profile, disposable
project and recording providers. No paid calls, installations or publication
are needed for these first tests.

1. **CHAT.1 first.** Find the first uncovered case in
   [#86](https://github.com/afrowaveltd/RCommander/issues/86).
   Compare the same ordinary chat request on a local model and an Ollama
   hosted alias through a loopback fixture. Vary missing, stale and explicit
   working windows with and without a Chat profile. Capture route, effective
   window source, input, schema and answer reserves, stop reason, visible
   character count and number of actual sends. Keep private content out of
   logs. Assert zero sends and a retained draft on a preflight refusal, and
   no duplicate dispatch on a reasoning-only stop. Check the existing
   `model/chat/tests/turn_completion.rs` tests before adding cases. Keep
   [#88](https://github.com/afrowaveltd/RCommander/issues/88) continuation,
   [#87](https://github.com/afrowaveltd/RCommander/issues/87) local write
   verification and [#89](https://github.com/afrowaveltd/RCommander/issues/89)
   remote disclosure separate. Never run the generated script.
2. **CHAT.2 → CHAT.2a.** Reuse the rolling recovery point for room turns.
   Test a three-agent roster with one private message followed by one
   public round. Assert three ordered slots and no private text in the
   public requests. For
   CHAT.2a.3a start with a headless, table-driven profile resolver. Test
   two accounts on the same service, a hosted alias, an explicit Disabled
   override after a defaults update and mandatory overflow. Reuse
   `rc-core::generation`, `rc-runtime::chat_context` and
   `model/chat/generation.rs`. Keep source data independent of projections.
3. **CHAT.3.** Reuse `rc-core::provider_capacity`, `rc-runtime::capacity`
   and `workload_exec` for fresh observations and coordinated handover.
   Exercise a partial reset and a route switch after one confirmed write.
   Verify the destination policy, audience, usage and exactly one effect.
4. **LAB.1 / 45.1–2 follow-up.** Keep the RCHarness dependencies. Start
   with a recording adapter that detects inherited chat limits and an
   unordered list of reasoning efforts. Prove that equal work at different
   prices receives equal quality and an interrupted suite has no final score.
   Freeze the suite after pilots. Defer funded runs to explicit authorization.

**Focused checks for the first slice** (run from the workspace root with a
temporary `RCOMMANDER_CONFIG_DIR` following CI)

```sh
cargo test --locked -p rcommander --lib model::chat::tests::turn_completion
cargo test --locked -p rc-runtime --lib chat_context
cargo test --locked -p rcommander --lib model::chat::tests
```

Check test selection and record the actual red case, fix, final counts and
platform. Run applicable workspace gates from AGENTS.md. Keep fixture evidence
separate from live results. Update status and handoff for each verified slice.
These instructions describe future work. This commit changes documentation only.

## 2026-12-18 — Group discussion before collaborative work

[PR #90](https://github.com/afrowaveltd/RCommander/pull/90) merged at `a15546c`.
Check remaining #86–89 cases under CHAT.1. Start deterministic CHAT.2a tests
alongside CHAT.2 and deliver [the room](Docs/ChatContinuity-2026-12-18.md#chat2a--group-chat-before-collaborative-work)
before CHAT.3 and connected work. Begin with the roster, recipient and single
round tests. Then add discussion, interruption and per-agent recall. Keep
discussion tool-free. The following entries are historical handoffs.

## 2026-12-18 — Next work on chat continuity

Start with [CHAT.1](ImplementationPlan.md#chat-continuity-and-remote-access)
and the [acceptance matrix](Docs/ChatContinuity-2026-12-18.md). This handoff changes
planning only. At review, main was `c7cf648` and PR #90 was separate on
`development/saturday-workspace-followup` at `290b180`. Fetch both again.
Inspect the actual diff and tests before choosing the first uncovered case
from #86–89. Keep the existing STAB.15 workspace safeguards. Use an isolated
profile and scripted provider without running generated code or paid calls.
Record verified gaps separately from the prior workspace work below. Follow
with rolling recovery before automatic failover, then connectors and web access.

## 2026-12-17 — Fresh-chat workspace creation (STAB.15b.1, first slice)

**Goal.** From a chat with no selection, no grant and no manifest, let the agent create a private
task folder and then work in it, with the owner reviewing the exact destination and no way for the
agent to grant itself access.

**Delivered.** A read-only built-in `request_workspace` is offered only while no project is granted.
It validates one portable name, resolves `~/rc/<name>` and returns `approval_required` with path,
parent and existence; it creates nothing. The result raises a panel with the exact path. **Create and
work here** reuses the ordinary project review (provider binding, remote-folder disclosure, limits);
confirm creates the private root only when it is exactly `~/rc`, creates the child non-recursively,
refuses an existing entry or symlinked parent, canonicalizes the result, grants one task-scoped
Read/Create/Write scope and audits it. A real turn is continued once through the same pin; decline
leaves the target untouched. `create_project_text_file` adds guarded create-only text files (no
overwrite, deny list, 1 MiB bound, revision returned), `create_project_directory` adds a create-once
folder, and `list_project_directory` returns entries including empty folders with kind, size and
time. `hello.txt` can be written and read back in the new workspace, and `scripts/hello.txt` can be
created and listed without a second question. If the folder already exists, **Use this folder** opens
the same review with that exact target, independent of the focused panel; a file or symlink at the
path is refused.

**Tests.** 8 native tool tests, 4 workspace model tests, 1 continuation test, 1 offer-event test, 3
create/listing tests and 2 broker rounds creating and reading `hello.txt`, then creating `scripts`,
writing `scripts/hello.txt` and listing it, without a second question. One test reviews and then
grants an existing folder while the active panel stays on the project root; another refuses a file
at the proposed path. Both locale copies match.

**Not done.** Explicit destination/Choose folder, creating a multi-level path in one call (components
can be created in turn), temp/RAM fallback, opening or refreshing the folder in a panel, creating
inside an already granted project, live GUI wording. This is a partial STAB.15b.1.

**Evidence.** Linux workspace **3,844 / 0 / 35**, all-targets **3,821 / 0 / 35**, fmt/strict Clippy/
release/Windows GNU check exit 0. Native Windows full library **1,036 / 0 / 4** on `e579ab2` after
fixing the non-canonical existing-folder review; the parallel run also exposed and fixed test timing
assumptions (the stage gate waits for its explicit release, the MCP denial fixture uses the 30 s
bound, one thread per loopback MCP connection). A live
`deepseek-v4.1-flash:cloud` probe called `request_workspace` with the exact name and no prose, and a
no-tool code request returned a code block without a printed call; neither probe created anything.
Hosted [CI 50169351611](https://github.com/afrowaveltd/RCommander/actions/runs/50169351611) passed on
`a33bb44`; an earlier run hit three timing-sensitive workload tests on the Windows guard runner, which
passed natively in 0.52 s and in the final run.

## 2026-12-17 — Answer, save and run are distinct (STAB.15a, first slice)

**Goal.** Stop the default chat instruction from discouraging a requested script when no action is
available, and make the printed-call correction distinguish code from authorization.

**Delivered.** The default instruction now says to answer and write requested code directly in chat,
use structured tools only for actions, never print a call as a substitute, and report only
result-confirmed actions; an unavailable action must be explained while the useful part is still
provided. The printed-call retry now runs once even with **zero tools** and asks for a complete code
block or an honest limitation; a second printed call still ends the turn and nothing printed is
executed. Custom prompts stay verbatim; reviewed-source and workspace-copy restrictions are
untouched.

**Tests.** Default wording, preserved custom prompt and workspace restriction; a real ordinary chat
with no tools checking the outgoing system message, the code answer and no file effect; a zero-tool
retry that returns code with zero transport calls. The five existing printed-call tests pass.

**Not done.** Five-built-in registry coverage, a real model's wording, missing-runner/refused-save
flows and STAB.15b–d.

**Evidence.** Linux workspace **3,823 / 0 / 35**, all-targets **3,800 / 0 / 35**, fmt/strict Clippy/
release/Windows GNU check exit 0. Hosted CI
[50134102735](https://github.com/afrowaveltd/RCommander/actions/runs/50134102735) **success**. Native
Windows library **1,028 / 0 / 4** at `d0492dc`. Real `deepseek-v4.1-flash:cloud` returned an
884-character PowerShell answer with zero tool calls for the owner's "read it, do not run it"
request.

**Next.** STAB.15b.1: a fresh chat can create `XYZ` and make it the task root before any project
tools exist, with an exact destination decision and no self-granted access.

## 2026-12-17 — Next agent work in chat (STAB.15, planned)

Start with STAB.15a in ImplementationPlan. At `main` / `1782502`, capture
the default request and the corrective retry in the existing chat tests.
Prove a code-only answer works without a tool and that a printed call never
executes. Then use an empty temporary project for STAB.15b. Exercise the
real grant, offer, broker, disk write, readback and revocation paths.
Reuse guarded artifact creation and the existing edit transaction. The
first write to an empty file needs coverage beyond anchored patches.

Continue with separately approved local execution and a multi-round
write/run/fix test (STAB.15c–d). Keep STAB.12 as the independent long
analysis follow-up. Check the current development branch before editing
shared chat code. This handoff records inspection and planning only.

Start the folder slice with STAB.15b.1. First test “Create XYZ and work
in it” from a fresh chat with no scope. RC must be able to provision a
private task root before project tools are registered, then rebind them
and resume the request. Exercise the granted parent, home, private temp
and memory paths without granting the parent tree or losing the draft.

For STAB.15c.1, test the real chat dialog, worker and broker together.
Count execution prompts for three launches (original, identical retry,
corrected script). Expect 3 for Once off, 2 for Session and 1 for Full.
Keep all launches visible. Extend the scoped approval path without mapping
Full to permanent Always or Session to global `Operation::Execute`.
Verify revocation and expiry before accepting the terminal workflow.

## 2026-12-16 — Installation scope choice (planning only)

STAB.8c extends the shared STAB.8a–b/14 install/verify/resume workflow:
offer current-user and all-users installation where both are supported,
default to current-user, delegate scoped administrator authentication to
native Windows UAC / Linux sudo, and verify in the original user's context.
No silent fallback or credential transfer to the model. Include scope
selection and native authentication acceptance in the existing installer
implementation slice. No code change or workstation installation performed.

## 2026-12-16 — Owner acceptance follow-ups (planning only)

Owner requests uninterrupted long-document analysis, correct final status,
whole-chat clipboard export/selection, functional links and automatic
missing-Poppler recovery. Plan updated with STAB.12–14, reusing PA,
STAB.8a/10/11 and #62/#63/#64 rather than parallel engines. Source review at
`625cce5` confirms the non-workspace eight-range pass limit and discarded
Markdown link target; final-error cause remains unknown. No source changes,
tests or live calls were made.

Next bounded slice: reproduce STAB.12 via actual Send with more than two
passes and record the precise terminal event/finish reason, then extend the
shared scheduler and terminal lifecycle test-first. STAB.13 and STAB.14 UI
work may proceed independently; complete the existing STAB.8a reviewed tool
install/resume flow, not a second installer. Keep existing issue acceptance
and permissions unchanged. No owner workstation installation or external
inference is authorized by this planning note.
## 2026-12-16 — Native Windows acceptance caught a real identity defect (STAB.1a/STAB.8)

**Goal.** Use the running Windows test VM for native evidence on the current branch, not a
cross-compile.

**Native evidence.** At `54f02aa` with rustc 1.100.1 MSVC, `build-windows.bat` finished the
`rcommander` release build in 3m 21s; the context suite passed 23/0/3. The document suite found a
real failure: `a_reviewed_overwrite_is_indexed_for_recovery` reported `original_identity = None`
because Windows never implemented `FileIdentity`. The fix opens the path and calls
`GetFileInformationByHandle` through the existing `windows-sys` dependency; the native document
suite is now **82 passed, 0 failed, 9 ignored**. A second native-only failure in
`a_failed_copy_stops_the_replacement_and_keeps_the_original` came from removing a directory the
Windows guard deliberately pins without delete sharing; the test now makes the reserved slot
unusable on Windows and the artifacts suite is **23 passed, 0 failed**.

**Changed.** `FileIdentity::of(path, metadata)` with a Win32 implementation and a platform-identity
test; `OriginalSnapshot::of_file` carries the path; the rollback test is portable. A full native
library run then went from **1009 passed / 16 failed** to **1023 passed / 2 failed / 4 ignored**
after fixing eight Unix-shaped fixtures (workload-pane path, title/tree display form, clipboard
native path, developer canonical root, settings/boot paths, clone file URL).

**Remaining native failures — resolved.** The clone fixture canonicalised its source on Windows,
which produced a verbatim `\\?\` path inside the file URL; libgit2 rejected it. Using the already
absolute plain path with forward slashes makes the native clone test pass. The clipboard lifecycle
test passed in the final full native run; its earlier deadline failure on the loaded VM is a
timing sensitivity, not a product change. Full native library suite: **1025 passed, 0 failed,
4 ignored**.

**Unverified.** The GUI panel, live cloud model and Windows clipboard flow itself. SSH key auth is
now installed for the test VM; RDP/NLA still rejects the account.

## 2026-12-16 — Revised the stale oversized-DOCX gap; covered the reviewed remote path (STAB.8)

**Goal.** Take the often-named 92 KiB DOCX failure as the next slice and verify the current tree
rather than the status claim.

**Finding.** The mechanism is already delivered on this branch: `48f360c` and `25a7237`
(2026-12-14) added bounded sub-fragments, a continuation cursor, part labels and coverage to the
selected-document reader and the application scheduler. The status note that called the section
open was stale. No production fix was invented.

**Evidence.** The individual guards pass with Poppler: the 92,472-byte synthetic DOCX section at a
4K window (≥10 requests, opening and end markers, no whole-section request, coverage complete), an
oversized PDF page, and oversized workbook/deck/ODF units. The missing reviewed-remote half is now
covered by `a_reviewed_remote_analysis_reads_an_oversized_docx_section_in_fragments`: a real
reviewed send over the loopback wire at a 16K window, consent first, ≥3 bounded requests, no
container bytes and complete coverage. `document_pages`: 31 passed / 0 failed; strict Clippy 0.

**Unverified.** The owner's own DOCX, a native Windows run, rejected transfer and provider-failure
branches.

## 2026-12-16 — Document composition follows the measured analysis window (STAB.1a)

**Goal.** Close the composition half named as unaudited: *Create document* must use the window the
reports were read in, including after a reviewed remote analysis that carries no generation
diagnostics.

**Delivered.** `document_context_budget` now prefers the session's measured
`analysis_context.budget.context`, falls back to the resolved generation diagnostics, and only then
to the 4,096 stand-in. The new test
`a_composed_document_uses_the_window_the_analysis_actually_measured` failed against the old helper
with `4096` instead of `65536`; it now passes and also pins the stand-in as the last resort.
Focused `document_pages`: 30 passed / 0 failed; strict Clippy exit 0.

**Unverified.** No live composition call in this slice; the hosted live analysis already produced
the measured budget this path now reads. The draft remains owner-reviewed before writing.

## 2026-12-16 — Live hosted and local acceptance of the window question (STAB.1a)

**Goal.** Test the unknown-window question on the real machine, including the owner's paid Ollama
Cloud DeepSeek alias, and prove the local model is not asked.

**Delivered.** The question now also applies to a reviewed remote analysis, which has no generation
diagnostics: the helper takes the binding and architecture from the caller and treats an unresolved
`None` like `Fallback`. Two opt-in live tests drive the production app model against
`127.0.0.1:11434`:
`deepseek-v4.1-flash:cloud` through the real remote review pauses with fallback 4,096, accepts
65,536, resumes and returns a real 1,261-character finding over 3,726/3,726 bytes with budget
65,536 (first run 6.7 s); `granite4.1:8b`, loaded at 4,096, is **not** asked and completes in the
documented local `RuntimeAllocation` budget of 32,768.

**Evidence.** `/api/show` reports format `""` and architecture 1,048,576 for the cloud alias, no
runtime capacity; `/api/ps` is empty for it. Synthetic source only; no owner file or credential.
Live switches: `RCOMMANDER_LIVE_CONTEXT=1`, `RCOMMANDER_LIVE_CONTEXT_MODEL`,
`RCOMMANDER_LIVE_CONTEXT_LOCAL_MODEL`.

**Gates.** Focused: 4 question tests passed / 2 live ignored; 12 remote-review tests passed;
strict Clippy on `rcommander` exit 0. Full workspace gates and hosted CI are recorded in status
for this revision.

**Scope.** Still partial for the exact 92 KiB DOCX section, Edit with AI/document composition and
a native Windows run. Direct DeepSeek API and Codex were not used; the Ollama Cloud alias is the
owner's reported path and was paid for under the owner's authorization.

## 2026-12-16 — An unreported context is asked about, not spent (STAB.1a, first slice)

**Goal.** Stop an ordinary document analysis from silently spending the 4,096-token stand-in when
neither the provider nor the owner states a window, and ask once for the working window instead.

**Delivered.** The worker detects a resolved `Fallback` working context on an ordinary original
analysis, on both direct and routed paths, and stops before building any request with
`ChatEvent::ContextUnknown`. The prompt, sources and checkpoint stay in the session. The chat
surface shows a panel with 16K–1M sizes (4K/8K only under a lower architecture ceiling), the
application's recommendation and the architecture ceiling, and exact token counts in the button
hints. A choice is saved for the exact binding and `Original` task through the existing generation
profiles and resumes the same analysis once; **Not now** runs it in the named stand-in and saves
nothing. No provider runtime, spend or disclosure is changed by saving the assumption.

**Tests and evidence.** Four model tests cover the question, the saved choice and resume, no repeat
after a restart-like reset, and decline; disabling the routed detection failed all four. Two widget
tests click the real panel in EN/CS/AR and check the saved value and deferral. Direct-path and
clipboard fixtures now state a window (4,096/8,192) because those tests are not about the question.

**Gates.** fmt clean; strict workspace Clippy exit 0; workspace **3,817 passed, 0 failed, 33
ignored**; all-targets **3,794 / 0 / 33**; release and Windows GNU check exit 0. Hosted
[quality gates run
49876977184](https://github.com/afrowaveltd/RCommander/actions/runs/49876977184) at `3b369be`:
success; optional live SFTP and snapshot jobs skipped.

**Scope.** STAB.1a is still partial: the owner's live Ollama/Cloud DeepSeek endpoint and exact
92 KiB DOCX were not exercised, and Edit with AI/document composition were not audited for the same
stand-in. No native Windows run of this panel yet.

## 2026-12-15 — Open issue triage and a single delivery map

**Goal.** Read every open GitHub issue, distinguish implemented, partial, planned
and obsolete work, close only what is truly resolved, and keep one roadmap.

**Result.** #55 is closed as completed after three native Windows tests at
`343ed35` (unmarked cursor, tiny/empty file, routed text-only model, detached
surface). No other open issue was found obsolete. The rest are mapped exactly
once in `ImplementationPlan.md` under **Open issue delivery map (owner triage,
2026-12-15)**; that map is now the only issue-level roadmap.

**Kept open deliberately.** #52 is implemented in its core scope with live
loopback evidence but still lacks authenticated non-loopback instance
acceptance. #62 is code-complete on main but still lacks native Windows chat and
clipboard acceptance. #64, #63, #30, #58, #59, #57, #39, #33, #31, #28 and #2
are partial; #27, #32, #34, #35 and #36 are planned/backlog. No paid or external
live service was used for this triage.

## 2026-12-15 — Windows toolchain and current-branch build (STAB.2 evidence)

**Goal.** Provision the disposable Windows VM so the current branch can be built and tested natively.

**Delivered.** rustup 1.29.3 / rustc 1.100.1 MSVC; VS 2026 Build Tools with VCTools (preinstalled);
vcpkg OpenSSL 3.5.10 `x64-windows-static-md`. Branch head `343ed35` cloned and built; `--version`
reports the exact label and commit. Windows tests: 1 drive test, 20 session tests, 1 F3/F4 UI smoke
test, all passing.

**Not verified.** The current build's GUI window did not appear in the console session
(`MainWindowHandle = 0`), so the current-build UI is unverified. The older CI artifact's UI and F3
PDF preview were verified earlier. RDP still rejects the account; SSH/VMware console remain the
channels.

**Environment.** Guest Windows 10.0.29716.1013, AMD64, 32 GiB RAM; OpenSSH `sshd` Automatic; Poppler
26.09.0; Rust and vcpkg under the `vmware` profile.

## 2026-12-15 — First Windows acceptance run (STAB.2 evidence)

**Goal.** Get onto the Windows 11 test VM and verify the native build/preview path.

**Delivered.** RDP's NLA rejects the local account, so the VMware console plus an elevated command
prompt was used. OpenSSH Server is installed, `sshd` runs automatically with an inbound TCP 22 rule,
and SSH as `vmware` works with elevated commands. Poppler 26.09.0 is installed. The quality-gates
Windows test build (`bd42f72`, a test artifact) starts on the guest; F3 renders a synthetic PDF in
the internal viewer, including text and zoom.

**Evidence.** Guest: Windows 10.0.29716.1013, AMD64, 32 GiB RAM, 330 GB free; Git/winget/Chocolatey;
no Rust/MSVC. SSH verified from the host; the UI and PDF were inspected through the VMware console.

**Not verified.** RDP visual access, an MSVC build of the current branch, the owner's real endpoint,
and release packaging. The build predates this branch's `--version` change.

## 2026-12-15 — One grouped model selector (STAB.9, partial)

**Goal.** The chat selector showed one provider's models at a time; the owner wanted one fast list of
everything known.

**Delivered.** One selector, four ordered groups (local, remote, both switched-off groups), provider
and locality named per entry, duplicates kept distinct, Automatic first. A switched-off model is
clickable and one action enables model/connection, persists, selects it. An unavailable model is
disabled with its reason. A remote entry sets the explicit remote selection.

**Tests and evidence.** Three widget tests click the real selector: groups and duplicate names,
switched-off activation (EN/CS/AR), non-text disabled, and explicit remote choice. Disabling the
activation call failed the group test.

**Gates.** fmt and `git diff --check` clean; strict workspace Clippy exit 0; workspace **3,811 passed,
0 failed, 33 ignored** on rerun; all-targets **3,788 / 0 / 33**; release exit 0; Windows GNU check exit
0. One `provider_recovery` timing flake on the first workspace pass; it passed alone and on rerun.

**Scope.** Chat surface only; other AI model-choice surfaces were not audited. Search and a
narrow-window pass remain open. Selecting an entry sends no request.

## 2026-12-15 — An exhausted recovery gives the prompt back (STAB.10, partial)

**Goal.** When every provider the recovery could try failed, the prompt was only in the recovery panel.

**Delivered.** `recovery_exhausted` restores the frozen turn prompt through the same path as any
terminal failure: empty box gets the exact text, a newer draft wins and parks the failed prompt, a
clipboard draft is untouched.

**Tests and evidence.** The existing exhausted-recovery test now sets the frozen input and asserts it
returns; removing the restore call failed it.

**Gates.** fmt and `git diff --check` clean; strict workspace Clippy exit 0; workspace **3,808 passed,
0 failed, 33 ignored**; all-targets **3,785 / 0 / 33** on rerun (one timing flake on the first pass,
also passing alone); release exit 0; Windows GNU check exit 0.

**Scope.** Closes "all models fail, prompt restored". Paid/unknown-cost remote fallback is still not
implemented; the current rule is local fallback or an explicit owner decision.

## 2026-12-15 — The failed prompt waits beside a newer draft (STAB.10, partial)

**Goal.** A newer draft must not be overwritten, but the failed prompt should still be one action away.

**Delivered.** The failed/stopped prompt is parked beside the composer. A localized button swaps it
with the current draft ("Restore failed prompt" / "Restore my draft") and swaps back; nothing is
sent. A clipboard draft is never displaced, and a new turn clears the parked text.

**Tests and evidence.** A model test covers parking and two swaps; a widget test clicks the real
button in EN, CS and AR and checks both directions. Disabling the parking code failed the model test.

**Gates.** fmt and `git diff --check` clean; strict workspace Clippy exit 0; workspace **3,808 passed,
0 failed, 33 ignored**; all-targets **3,785 / 0 / 33**; release exit 0; Windows GNU check exit 0.

**Scope.** Stop and terminal failures; recovery while running, paid/fallback/approval and attachments
remain open.

## 2026-12-15 — A failed turn keeps its prompt (STAB.10, partial)

**Goal.** A provider failure is the other way a turn ends without an answer; the composer was empty.

**Delivered.** After a terminal failure, `poll_chat` restores the exact prompt when the composer is
empty. A newer draft and a partial answer already shown are preserved. A failure that starts service
recovery is excluded while it runs; an analysis pause is not a failure. If recovery later fails as its
own turn, that terminal failure restores the prompt.

**Tests and evidence.** Two tests: failure before the first token restores the prompt; failure after a
partial answer keeps a newer draft, the partial text and a separate failure note. Commenting out the
call failed the first test with an empty composer.

**Gates.** fmt and `git diff --check` clean; strict workspace Clippy exit 0; workspace **3,806 passed,
0 failed, 33 ignored**; all-targets **3,783 / 0 / 33**; release exit 0; Windows GNU check exit 0.

**Scope.** Recovery while running, paid/fallback/approval paths and a one-action restore beside a newer
draft remain open in STAB.10.

## 2026-12-15 — Stop puts the prompt back (STAB.10, partial)

**Goal.** STAB.10: an unsuccessful termination must leave the task with its owner. Send cleared the
composer, and Stop did not restore it.

**Delivered.** `chat_stop` calls `restore_stopped_draft`: if the composer is empty it puts back exactly
`turn_input`, the prompt the turn actually sent. A newer draft is never overwritten; a clipboard turn
already kept its draft. The transcript user line remains a second copy.

**Tests and evidence.** Two tests with a gated provider blocked inside `chat_stream`: Stop restores the
prompt when empty, and Stop preserves a newer draft. Removing the restore call failed the first test
with an empty composer; restoring it passes.

**Gates.** fmt and `git diff --check` clean; strict workspace Clippy exit 0; workspace **3,804 passed,
0 failed, 33 ignored**; all-targets **3,781 / 0 / 33**; release and the Windows GNU check exit 0.

**Scope.** Stop only. Provider failures/recovery, a one-action restore beside a newer draft,
attachments beyond the clipboard draft, paid/fallback paths and the rest of STAB.10 remain open.

## 2026-12-15 — `--version` names the exact build (issue #39)

**Goal.** The status bar and About carried the build identity; the command line still printed only the
Cargo version, so scripts and terminal users could not distinguish two builds.

**Delivered.** `BuildInfo::version_line` returns `rcommander <label> (commit <short>)`; `--version`
prints it. The real local output was
`rcommander 20261215-190526-0.1.0-alpha-local+dirty (commit f7af95d9e30c)`, including the dirty marker
the tree actually had. A distribution build shows its supplied sequence instead of `local`.

**Tests and evidence.** `the_command_line_names_the_exact_build` pins a distribution and a local/dirty
line; omitting the commit failed it. The command was also run and its output inspected.

**Gates.** fmt and `git diff --check` clean; strict workspace Clippy exit 0; workspace **3,802 passed,
0 failed, 33 ignored**; all-targets **3,779 / 0 / 33**; release and the Windows GNU check exit 0.

**Scope.** Identification, not signed provenance. No release workflow or sequence was added.

## 2026-12-15 — The transcript does not move a scrolled-up reader (STAB.11 evidence)

**Goal.** The previous STAB.11 entry listed the unconditional `stick_to_bottom(true)` as an open risk:
a growing live tail might yank a reader who scrolled up.

**Finding.** It does not, in egui 0.37. `a_reader_scrolled_up_keeps_their_place_while_the_answer_grows`
loads 80 lines, scrolls up with a wheel event, appends a streaming message with 40 paragraphs of
provisional text, and asserts the view stays away from the bottom with its offset within 0.5 px. The
test passes against the pre-existing implementation, so this is a regression guard, not a fix; no
red evidence of a production defect exists because none was found. The first run was red only because
the test used the wrong wheel direction.

**Gates.** fmt and `git diff --check` clean; strict workspace Clippy exit 0; workspace **3,801 passed,
0 failed, 33 ignored**; all-targets **3,778 / 0 / 33**; release and the Windows GNU check exit 0.

**Remaining STAB.11.** Reopening persisted history was not checked; copying unsettled analysis text is
deliberately not offered because it is not accepted evidence; interleaved reasoning ordering is not
separately pinned.

## 2026-12-15 — The analysis answer is read in its transcript message (STAB.11, partial)

**Goal.** STAB.11 and issue #63: the answer for an analysis range streamed in the lower live-status
area and only the accepted report reached the transcript. The answer should be read where it will
stay, labelled while it is unverified, and must not vanish on failure or **Stop**.

**Delivered.** `ChatSession::take_analysis_provisional` and `Model::finish_chat_fragment` now move the
visible provisional text into the answer line when a turn fails or is stopped, before the localized
reason note; reasoning alone is never promoted. The transcript finds the last streaming assistant
line and renders the stored accepted text first, then the *Being read now — not yet verified* marker
and the live tail. A committed range clears the buffer and appends its report to the same entry, so
accepted ranges stay visible and the words are not duplicated. The lower provisional panel was
removed; reasoning and progress remain there.

**Tests and evidence.** Five new tests: the placement rule (last streaming assistant line, never a
system or finished line), the live text and single marker in the transcript, accepted text staying
visible beside the live tail, and failure retention with a separate reason note. Red evidence: an
empty live body failed the transcript test; hiding stored text when live failed the accepted-tail
test; disabling the materialization failed the model retention test. Focused `ui::chat_window` 36 and
`model::chat` 252 tests pass.

**Gates.** fmt and `git diff --check` clean; strict workspace Clippy exit 0; workspace **3,800 passed,
0 failed, 33 ignored**; all-targets **3,777 / 0 / 33**; release and the Windows GNU check exit 0.

**Scope.** This is partial STAB.11: live placement and partial retention for progressive analysis.
It does not change the unconditional `stick_to_bottom` scroll policy, add copying the live text before
settlement, test reopening a persisted conversation, or pin interleaved reasoning ordering. Analysis
copy still returns accepted findings, not unverified words. Issue #63 remains open.

**Next.** The plan queue still has STAB.8a (Poppler acquisition, deferred to the Windows weekend) and
the STAB.10/11 acceptance above. On Linux, the next ready items are the scroll/copy/reopen parts of
STAB.11 or STAB.9's shared fast model selector.

## 2026-12-15 — The running build names itself in the status bar (issue #39)

**Goal.** Issue #39's follow-up: a person testing an artifact must be able to say which artifact is
running without opening a dialog. Before this slice only the Cargo version was shown, and only in
About; the status bar had no build identity.

**Delivered.** `crates/rcommander/build.rs` embeds the UTC build epoch, full commit, dirtiness, channel
and optional sequence, with overrides for release jobs (`RCOMMANDER_BUILD_SHA`,
`RCOMMANDER_BUILD_DIRTY`, `RCOMMANDER_BUILD_SEQUENCE`, `RCOMMANDER_BUILD_CHANNEL`,
`SOURCE_DATE_EPOCH`). `rcommander::build_info` formats the chronological label; a local build says
`local`, and a modified or unknown tree is marked `+dirty` / `+unknown` rather than pretending. The
status bar shows the full label when it fits and the narrow form otherwise; hover names the short
commit and build time; clicking copies the exact identity. About shows the label and commit. Keys are
EN/CS/AR in both trees, and Getting started EN/CS documents it.

**Tests and evidence.** Five unit tests cover UTC formatting (epoch, leap day, year end), the
sequence/local/dirty/unknown labels and the unknown-commit rule; two UI tests cover the status bar and
click-to-copy. Removing the status-bar call failed the UI test; restoring it passes. The build script
was probed with pinned commit/sequence/channel/epoch and with/without an explicit dirty flag. A
release build ran on Xvfb 1280×800 with an isolated profile; the label was readable at the bottom
right as `20261215-181355-0.1.0-alpha-local+dirty`, and both panels rendered.

**Gates.** fmt and `git diff --check` clean; strict workspace Clippy exit 0; workspace **3,795 passed,
0 failed, 33 ignored**; all-targets **3,772 / 0 / 33**; release and the Windows GNU check exit 0.

**Scope.** This is the build-identity part of #39; the issue's local model usage/performance screen is
not claimed. A distribution build must pass the sequence and channel; no workflow was changed. The
label is identification, not signed release provenance.

**Next.** The plan queue is unchanged: STAB.8a (Poppler acquisition) and STAB.10/11's remaining
acceptance. Issue triage: #63 (live answer/reasoning) is STAB.11 and still open; #64, #59, #55 and #62
look historically covered but were not treated as verified here, so none was closed.

## 2026-12-14 — Remote project folders are reviewed as a destination, not refused as a local-only task

**Goal and branch.** Continue STAB.10a from `036f45c` on
`development/saturday-workspace-followup`: the owner reported that granting project access with a
remote model said "Select an on-device model…" instead of offering consent.

**Delivered.** `developer_provider_pin` now offers an explicitly selected remote binding when
`allow_remote_models` is on. The same DeveloperScopeReview names the folder, model, provider and
endpoint and warns that file data, tool results and derived context may cross the internet.
Approving creates the folder grant plus a project-scoped `RemoteRun` approved through the existing
egress broker for that exact destination; declining grants nothing. The send path uses the run
without a second prompt, sends no chat history, refuses a missing/stale run or a disabled remote
capability, refuses to carry a document/clipboard/workspace under the folder approval, revokes a
stale run, and revokes it with the grant.

**Evidence.** Seven new developer tests cover review/approve, decline, missing run, moved endpoint,
the reviewed-turn start without a second prompt, and the global off switch. The existing
developer tests still pass (20 in the module), including project grant, traversal, denial and revocation; chat tests
197/2 ignored and document tests 29 pass. fmt and clippy are clean; workspace **3,788 / 0 / 33**,
all-targets **3,765 / 0 / 33**, release and Windows GNU check exit 0. Hosted run 49411939751 on
`bd42f72` passed the Linux workspace, release, clippy, Windows build and Windows guard (752 / 11).
The new developer tests ran on Linux only; the Windows jobs do not execute that module.
[Exact hosted run](https://github.com/afrowaveltd/RCommander/actions/runs/49411939751).

**Not done.** No pending Send is resumed by the review; paid/unknown-cost approval, earlier project
turns in the remote context, renewal of the 128-exchange allowance, embedded/detached and live
provider acceptance, and native Windows verification remain open.

## 2026-12-14 — Every orderly worker stop is marked, so only a real crash reads as one

**Goal and branch.** Continue the STAB.10/STAB.11 terminal-state work from `2e57a56` on
`development/saturday-workspace-followup`; the owner deferred the Poppler acquisition half of
STAB.8a until the weekend, when Windows is available.

**Delivered.** Both workers now send `ChatEvent::Reported` when they return
`RoundError::Reported`, including the pre-plan document-open refusal. `poll_chat` treats it as a
clean stop and adds no failure. A channel closing without the marker still reports a disconnected
worker, so real crashes remain visible. This generalises the unreadable-source repair: a refused
context, policy decline or pre-open refusal no longer ends in a false disconnect sentence.

**Evidence.** New `a_reported_stop_is_not_a_disconnected_worker`; the existing
`terminal_events_distinguish_output_limit_and_worker_disconnect` still proves the failure is
reported when the marker is absent. fmt/clippy clean, workspace 3,781 / 0 / 33, all-targets
3,758 / 0 / 33, release and Windows check exit 0. Hosted run 49401273069 on `21c4985` passed Linux,
release, Windows test build and Windows guard; the new test passed there too.
[Exact hosted run](https://github.com/afrowaveltd/RCommander/actions/runs/49401273069).

**Owner direction.** The STAB.8a acquisition route (existing-installation verification and the
reviewed install) is deferred to the weekend; nothing was installed or downloaded.

## 2026-12-14 — A missing extractor pauses the analysis instead of disconnecting

**Goal and branch.** Continue STAB.8a from `9992d0c` on
`development/saturday-workspace-followup`: the Windows report ended with "the chat worker
disconnected before reporting completion" after the missing Poppler tools had been identified.

**Delivered.** A silent `RoundError::Reported` path made an unreadable-only analysis look like a
closed channel. `ProgressivePass` now emits `AnalysisUnavailable` with the viewer's reason; the
handler ends the turn cleanly and keeps the pass. A `MissingTool` offer states that reading is
paused, names the component and its package route, and offers **Try again** (the same request, no
retyping) and **Not now** (hide, keep the task). A missing component is retryable pending work;
`clear_retryable_unreadable` clears only a missing-component pause, never a damaged, encrypted or
unsupported document.

**Evidence.** Removing the new event reproduced the exact reported sentence in the damaged-PDF
test; restoring it made the test pass. The new missing-tool test exercises the retryable state, the
clearing rule, the paused note, one question only, no provider request, and Not now preserving the
analysis.

**Gates.** fmt and clippy clean; document suite **29 passed**; workspace **3,780 / 0 / 33**,
all-targets **3,757 / 0 / 33**; release build and Windows GNU check exit 0. The hosted run on
`3beb599` passed the Linux workspace, release, Windows test build and Windows guard; the new test
passed on the hosted Windows runner too.
[Exact hosted run](https://github.com/afrowaveltd/RCommander/actions/runs/49396332945).

**Next.** The reviewed acquisition/installation route and verified existing-installation paths.
This is deliberately not implemented here: choosing a distribution package with OS-mediated
elevation versus a pinned portable build is a licensing/trust decision that must be made with the
owner, and nothing may be downloaded or executed before that review.

## 2026-12-14 — The window advice reads the document's extracted text

**Goal and branch.** Continue STAB.1's volume work from `6f17198` on
`development/saturday-workspace-followup`: a document analysis recommended without its source
volume because documents state no byte total and are opened only after the plan resolves.

**Delivered.** `rc_viewer::Document::text_bytes` sums delivered unit text for DOCX/ODF/XLSX/PPTX and
reports `None` for PDF. `ProgressiveSession::source_bytes` includes an opened document. Both the
direct and routed workers open the turn's documents before the generation plan resolves, gated to a
turn with no findings and no covered unit, and pass the volume into `GenerationPlan::reading`. The
recommendation therefore reaches the runtime allocation request. `open_documents` was made
`pub(super)` for that call; the pass still skips an already-opened document.

**Evidence.** The new two-path test asserts the exact extracted volume in the recommendation and
the recommended window on every provider request; temporarily reverting `source_bytes` made it fail
`None` vs `Some(2822)`. The first version opened on every turn, and the existing stale-PDF test
caught the regression (11 calls instead of 8 because the reopen erased the stale revision); the
fresh-turn gate fixed it. The multi-format test now pins the volume for XLSX, PPTX and ODT, and a
PDF test pins the honest `None`.

**Gates.** fmt and clippy clean; workspace **3,779 passed / 0 failed / 33 ignored**, all-targets
**3,756 / 0 / 33**; rc-viewer on its declared 1.89 **188 + 5 + 5**; release build and Windows GNU
check exit 0. The hosted run on `906c938` passed the Linux workspace (3,779 / 0 / 33), the release
build, the Windows test build and the Windows guard; the new recommendation tests passed on the
hosted Windows runner too.
[Exact hosted run](https://github.com/afrowaveltd/RCommander/actions/runs/49389075103).

**Next.** STAB.8a (offer/install/verify/resume missing Poppler) and the STAB.10/STAB.11 worker
terminal-state diagnosis. Reviewed remote inference over the fragment path remains unverified.

## 2026-12-14 — Fragments inside a logical unit, committed and resumed

**Goal and branch.** Continue STAB.8 from `25d6176` on
`development/saturday-workspace-followup`: make a document unit larger than one request traversable
in the application path, and store the exact cursor beside the completed-unit count.

**Delivered.** `rc_runtime::document_analysis` carries a `UnitTextSpan` cursor in `UnitCheckpoint`;
`UnitRange.first_span` and `UnitInput::with_fragment` state and commit a partial first unit, and
`accept` advances coverage only at the unit's last byte. `model/chat/progressive.rs` slices the
extracted unit to the request's room and passes the span; `model/toolchat/document.rs` returns an
oversized first unit whole to the scheduler on the application path while the model-facing tool
keeps its bounded fragments. `workspace_checkpoint` records `Source.cursor` (version 3, kept for a completed record that holds fragment findings), validates
it, commits a fragment finding as an empty span at the confirmed boundary, and restores the
checkpoint at that byte. The transcript names the part and its span; EN/CS/AR carry the new string,
and `Docs/Agent chat/{en,cs}.md` describe the behaviour.

**Evidence.** The new application test failed with "the section was never read to its end" with the
reader's whole-unit bound restored. The workspace resume test failed before the journal kept the
cursor and through three validation defects; it now passes and joins every stated span across the
pause and the resume. Further application tests cover oversized PDF pages through Poppler and oversized sheet ranges,
slides and an ODF section. Local
gates: fmt and clippy clean; workspace **3,777 passed / 0 failed / 33 ignored**, all-targets
**3,754 / 0 / 33**, rc-runtime on 1.88 **415 / 0 / 2**, release build and the Windows GNU check exit
0. The status entry records the exact focused counts.

**Gate note.** Local workspace suite **3,777 / 0 / 33** and all-targets **3,754 / 0 / 33** on the
final tree. One intermediate workspace run hit `Busy` in the session-lockout test, which passed
three isolated repetitions and the rerun; the status entry records it. The hosted run on `6590795`
passed the Linux workspace (3,777 / 0 / 33), the release build, the Windows test build and the
Windows authentication/chat guard, and the three new document tests passed on the hosted Windows
runner too. [Exact hosted run](https://github.com/afrowaveltd/RCommander/actions/runs/49381820171).

**Next.** Feed the opened document's extracted volume into the STAB.1 recommendation. Then STAB.8a
(offer, install, verify and resume a missing Poppler), and the STAB.10/STAB.11 worker terminal-state
diagnosis. The application runs above used the recording provider; a live local model and reviewed
remote analysis over the fragment path are still to verify, as is native Windows.

## 2026-12-14 — Revision-bound continuation for the selected-document tool

**Goal and branch.** Continue STAB.8 from `ede0b92` on
`development/saturday-workspace-followup` with bounded reads inside a document's logical unit.

**Delivered.** `model/toolchat/document.rs` returns explicit extracted-text fragments and a cursor
bound to selection and revision. `model/toolchat/original.rs` checks the pinned original before
returning a fragment. `rc-runtime::document_analysis::UnitTextSpan` owns UTF-8 splitting and can
be reused by the scheduler. The Office and PDF fixtures exercise actual extraction, and the new
Windows quality-gate step runs the same tool suite. The English and Czech chat help describe the
tool entry point. The Rust 1.88 test-only compatibility fix is in `rc-runtime/src/original_analysis.rs`.
An isolated probe confirmed the ordinary chat tool path through the broker on a LibreOffice-made
DOCX. The same probe reproduced the explicit progressive refusal on a second real Writer DOCX.
The first native run exposed two older test assumptions about optional Poppler. The corrected
fixtures assert both dependency states and preserve the positive extraction checks on Linux.

**Next.** Use `UnitTextSpan` in the progressive request, commit and restore path. Start with
**Analyze with agent** on a synthetic 92,472-byte DOCX, then extend the workspace journal and
reviewed remote acceptance. Store the exact byte cursor beside the number of completed units so
the UI, retries and final synthesis can all use confirmed coverage. The tool regression above
is independent of the four-round cap in ordinary chat and exercises every returned cursor.

## 2026-12-14 — Current edit sources reach both generation plans

**Goal and branch.** Continue the stabilization queue from `9ce0b65` on
`development/saturday-workspace-followup`. This slice closes the recorded STAB.1 edit-volume
gap and supplies the plain-text part of the STAB.8 volume requirement.

**Files and evidence.** `crates/rcommander/src/model/chat.rs` passes the pinned current
turn's text size into direct and routed generation. `crates/rc-core/src/generation.rs` retains
that value in recommendation evidence. `chat/tests/live_editing.rs` prints it and
`Docs/LiveProviderAcceptance.md` records how to reproduce the automatic-context run. The new
two-copy regression failed in both paths before the fix and passed afterward. The live Granite
run covered 102,851 B, used a 65,536-token allocation in five calls, and completed reviewed
copy edits and separate promotion. Two local 1M-class Nemotron models separately honored a 512K
override and read both files. Both returned `workspace.edits.none` at review. The status entry
records local gate commands and counts.

**SFTP validation.** The opt-in job on `5dadb6a` found an older OpenSSH spelling requirement
before it started the Rust tests. `.github/scripts/test-local-sftp.py` now starts the same
negotiation-mismatch server with the spelling that OpenSSH 9.6 accepts, reports configuration
stderr, and shuts down without the observed listener errors. All six real loopback tests passed
locally and on hosted Ubuntu. The runtime change is `5dadb6a` and the fixture change is `04a6a1c`.
The hosted Linux and Windows gates and Windows build passed on the latter revision. The Linux
workspace counted 3,764 passed with 33 ignored. The native Windows gate counted 678 passed with 11
ignored. A local portable ZIP under the ignored `work/` directory packages the verified MSVC
executable with the exact revision's runtime data. The status entry records both checksums.
[Exact hosted run](https://github.com/afrowaveltd/RCommander/actions/runs/49358761209).

**Next.** Continue STAB.8 with bounded continuation inside a logical document unit. Reuse its
existing revision-bound reader and progressive checkpoint so an incomplete section cannot be
counted as covered. STAB.2 still needs the actual native MSVC endpoint diagnostic, password/key
authentication and transfer evidence. The automatic-context measurement ran in the Linux
application model with the real local provider. The routed path used a recording fixture.

## 2026-12-13 — The recommendation reads this machine (STAB.1, adaptive half)

The capacity contract decided whether to ask an engine for a window; this decides how much, from facts.
Nothing here is a second mechanism: the recommendation is one value computed from the shared contract
and delivered through `GenerationLimits.recommended_runtime_context`, where the owner's setting still
wins and the architecture still caps.

**What was added.** `rc_core::hardware::DeviceMemoryFacts` reads the kernel's `amdgpu` counters once and
reports `Unavailable` with a reason elsewhere; it is a tier beside system RAM, never a limit.
`rc_core::generation::{ModelMemory, recommend_window}` turn four facts — architecture ceiling, the
model's derived cache cost per token, the free memory in both tiers, and the source volume the
operation expects — into advice with a basis (`Measured`/`Assumed`/`Constrained`) and named reasons.
The Ollama adapter derives the cache cost from the model's own `block_count`, `attention.head_count_kv`
and head width (160 KiB/token for granite 4.1 8B, which the runner's own figure confirms) and reads
the weight size from the listing. The analysis details draw one line — *Recommended for this machine: N
tokens (reasons)* — in EN, CS and AR.

**Measured here.** granite4.1:8b, 15 KB file: the recommendation is 32,768 with a stated estimate of
12.6 GB against 112 GB available, the request carries 32,768, `/api/ps` confirms it, and the turn
finishes in 2 calls and 20 s with both originals promoted. The first run of the slice reported
`Assumed / unknown_model`; reading the size from the listing turned it into `Measured`, which is the
honesty the owner asked for.

**One gap, recorded rather than hidden.** For an *edit* turn the source volume does not reach the plan —
the worker prepares the sources after the plan is built — so a 100 KB file stayed at 32,768 where the
data term would ask for 65,536. The mechanism and its tests are in place; wiring the volume for that
call site is the next small step, and the 100 KB run above says so.

**Tests.** Ten pure-function contract tests (small and large documents, the architecture cap, a tight
machine, a machine without a card, unknown model cost, unreadable memory, no per-request control, and
the value reaching the engine through the shared limits), an adapter test over real metadata shape,
and the device facts' measured-or-explained test.

**Gates.** fmt and clippy clean; workspace **3,763 passed / 0 failed / 33 ignored**; all-targets
**3,740 / 0 / 33**; release build and the Windows GNU check exit 0.

**Next.** Wire the source volume for the edit call site; weigh how many models an owner keeps loaded;
the 512K/1M-class example needs a provider that offers that capacity.

## 2026-12-13 — One capacity contract, measured before and after against a real engine

The owner's Edit-with-AI report is fixed at the decision that caused it. The previous handoff recorded
the symptom; this closes it and states the contract in one place.

**The defect, in two sentences.** The direct path built the generation plan with no context and the
plan returned early when no generation profile matched the binding, so RCommander never asked Ollama
for a window — and it would have budgeted in the runner's leftover 4,096-token allocation even if it
had. The result was 2 KiB ranges, one provider call per fragment, a 768-token output cap and a 100 KB
file a quarter read after thirty minutes.

**The contract, now in `rc_core::generation` and used by every path.** Seven quantities are kept
distinct (architecture maximum, provider-declared capacity, recorded binding capacity, requested
runtime allocation, RCommander recommendation, owner setting, effective capacity for the operation)
and combined in one precedence order. The rule that matters: *the window a request asks for is the
window it budgets in*; an owner's number is requested from the engine and never overwritten; the
architecture always caps; a recommendation is offered only where the adapter reports a per-request
control, so a hosted alias asks for nothing and its budget is marked as an assumption. Only a document
operation asks (a conversation keeps the conservative default) because a large allocation costs memory
and prefill. Output scales with the range instead of a universal constant.

**Measured here, before → after**, granite4.1:8b (architecture 131,072) on loopback:

| Large file | Before | After |
| --- | --- | --- |
| 15 KB / 800 lines | 99 calls, 754 s, edit **refused** | **2 calls, 51 s**, complete, promotion wrote both (window 32,768, range 16 KiB) |
| 100 KB / 5,000 lines | 207 calls, 1,800 s budget, 28% read | 8 calls, 315 s, all read (16 KiB ranges) — edit refused; **5 calls, 347 s, complete** at 65,536 (32 KiB ranges) |

Explicit 65,536 and 131,072 were requested *and allocated* (proved through `/api/ps`), with runner
memory 10 GB and 27 GB respectively and the rest on the CPU as authorised. qwen3.8:latest also
completed the 100 KB file. The anchor refusal was a consequence of the range size — at 16 KiB ranges
granite copied an anchor from another range and was correctly refused; at 32 KiB it completes. Nothing
was loosened to make a test pass; the refusal now names the range span and quotes the anchor.

**Tests.** Eight new contract tests in `rc-core/tests/generation.rs`, one app-level test that drives the
same edit turn through **both** the direct path and the dispatcher (verified red by forcing
`RuntimeContextRequest::Never`), a diagnosable-refusal test in `rc-runtime::workspace_edits`, and three
existing tests whose contract changed deliberately and say so in their comments.

**Gates.** fmt and clippy clean, workspace **3,751 passed / 0 failed / 33 ignored**, all-targets
**3,728 / 0 / 33**, release build and the Windows GNU check exit 0.

**Next.** The recommendation is one constant bounded by the architecture; a value that also accounts
for free memory and model size is the next refinement, and the 512K / 1M-class acceptance example needs
a provider that really offers that window. STAB.4's OCR and native-Windows items and STAB.2's native
Windows evidence remain.

## 2026-12-13 — Edit with AI measured against a real local engine, and what the numbers show

The colleague's queue left STAB.1's owner-facing half open: reproduce the Edit-with-AI path with a
small and a large file, not just analysis. This adds that acceptance and runs it against the engines
installed on this machine.

**What was added.** `crates/rcommander/src/model/chat/tests/live_editing.rs`, opt-in and ignored,
drives the application's own path end to end — `process_with_agent`, `chat_send_workspace_edits`, the
edit review, promotion — with the **real** `rc_llm::OllamaProvider`, a temporary project and a small
plus a configurable large file. `RCOMMANDER_LIVE_EDIT=1` authorizes it, `_MODEL` names the model, and
`_URL`, `_LARGE_LINES`, `_BUDGET_SECONDS`, `_WORKING_CONTEXT`, `_MAX_GENERATED` adjust the run. It
asserts coverage-before-edit, that the review is an *edits* review, that applying it changes only the
copies, and that promotion writes them; a timeout is reported as a result with the progress line, not
as a panic. The procedure is documented beside the paid-provider one in
[Docs/LiveProviderAcceptance.md](Docs/LiveProviderAcceptance.md).

**Measured here** (Ollama 0.40.21 on loopback, fresh temporary project each run):

| Model | Large file | Calls | Time | In/out tokens | Outcome |
| --- | --- | --- | --- | --- | --- |
| `qwen3.8:latest` | 3.6 KB / 200 lines | 6 | 217 s | — | whole chain, promotion wrote both files |
| `granite4.1:8b` | 15 KB / 800 lines | 99 | 754 s | 53.6k / 9.3k | read every byte, edit **refused**: “anchor not found inside the confirmed range” |
| `granite4.1:8b` + stated 32K profile | 15 KB / 800 lines | 25 | 192 s | 22.1k / 2.0k | same refusal, ranges unchanged |
| `granite4.1:8b` | 100 KB / 5,000 lines | 207 | 1,800 s (budget) | 111k / 22k | **did not finish**: 29,107 of 102,851 bytes read |

**The finding.** In the direct-provider path the analysis budget falls back to
`rc_runtime::analysis_budget::FALLBACK_CONTEXT` (4,096 tokens): `chat.rs:3042` builds the generation
plan with `context: None`, and `GenerationPlan::resolve` returns early when no generation profile
matches the binding, so every request ran with `runtime context requested None`, an output cap of 768
tokens and 2–3 KB prompts. One provider call per small range is the consequence — and, on any file
larger than one range, an edit review refused with a message about anchors rather than about capacity.
A 58-byte file goes through the whole chain, which is why the existing fixtures (all small) never
showed it.

**Stated limits.** The harness exercises the *direct* path; which path the owner's GUI takes for their
own profile (manual `chat_model.binding` → dispatcher → catalogue capacity) is not established here,
and the finding is claimed for the direct path only. The next slice should make that path ask the
provider for the window or refuse honestly when it cannot know it — it changes a budget, so it gets its
own verified pass.

**Gates.** fmt and clippy clean; workspace **3,741 passed / 0 failed / 33 ignored**; all-targets
**3,718 / 0 / 33**; release build and the Windows GNU check exit 0. The ignored count rose by exactly
one: this slice adds evidence, not behaviour.

**Next.** The capacity plumbing above (direct path), then STAB.4's OCR/native-Windows items and
STAB.2's native Windows evidence from the owner's endpoint.

## 2026-12-13 — Closing the preview during a document open cancels the worker

The reader API already took a cancellation flag and `DocumentText` already set it on drop, but the
application path had no evidence that closing F3 during a document open actually reaches the worker.
Real files open too fast for a timing test, so the text preview now holds its opener as a field —
`Document::open` in production — and a test can hold an open at a known point.

**What the test does.** `closing_the_viewer_during_an_office_open_cancels_the_worker` starts the same
worker the window starts, waits until the opener is reached, asserts the flag is clear, calls
`ViewerUi::cancel_document_workers`, asserts the preview is gone and the shared flag is set, then
releases the held opener and asserts it observed cancellation and returned `Cancelled`. The worker
sends into a receiver that no longer exists, so a result cannot reach a closed preview. Removing the
`Drop` store failed the test at “and the worker's own flag is set”; restoring it passes. All waits are
bounded at five seconds.

**Scope.** The held opener is a stand-in; the real readers honour the same flag (PDF through the
pinned snapshot, DOCX/XLSX/PPTX in their open paths, ODF in its XML reader), and the reader suites
pin cancellation for the snapshot and every format, including a cancelled OpenDocument open. This
proves the application close reaches the worker and a held open observes it; it does not race a real
file, and it adds no OCR or provider call.

**Gates.** fmt and `git diff --check` clean; strict workspace Clippy exit 0; workspace **3,741 passed,
0 failed, 32 ignored**; all-targets **3,718 / 0 / 32**; release build and the Windows GNU check exit 0.

**Next.** STAB.4 still needs optional OCR, native Windows PDF runtime and live-provider acceptance.
With cancellation evidence in place, STAB.1's remaining provider coverage and the owner's live edit
path are the other queue items.

## 2026-12-13 — A capability check is kept with the model it measured

The architecture maximum STAB.1 asks for now has an owner. The generation dialog could measure it,
but the answer lived only in the open dialog and the catalogue had no field for it. This slice saves
a successful check beside the exact catalogue entry, so **Models and Routing** can show it later
without asking the provider to draw a row.

**What was added.** `rc_core::model_catalog::ProbedCapacity` (architecture maximum, measured
effective window, provider output cap, `probed_at`) and `ModelProfile.probed`. A check that reported
nothing still records that it ran; validation refuses a zero date or zero fact. The generation
dialog's `apply_probe` calls `Model::record_generation_probe` on success, which matches the entry by
connection id and provider model (or by endpoint for a direct binding) and marks settings dirty. The
catalogue draws `Checked <date>: architecture maximum … · measured window … · provider output cap …`,
omitting absent facts and saying `nothing was reported` for an empty answer.

**Invalidation, because evidence belongs to what was measured.** A rebound connection clears the
record with its listing; a changed artifact digest in discovery clears it and reports the model as
`replaced`; a failed check leaves the previous successful record rather than erasing it. No probe
runs on its own: the owner presses **Check model capabilities**, which is the consent for the
read-only request.

**Tests and red evidence.** Six new tests: the settings round-trip now includes a probe; core
validation and rebind retirement; digest-change retirement; the dialog hook; the store's
connection/endpoint matching; and the rendered row (three facts, and the empty-check wording). Each
new behaviour was verified red by disabling the store, forcing `probed: None`, and removing the
dialog's record call. `Docs/AI setup/en.md` and `cs.md` state what is kept and that it never raises a
limit.

**Gates.** fmt and `git diff --check` clean; strict workspace Clippy exit 0; workspace **3,740
passed, 0 failed, 32 ignored**; all-targets **3,717 / 0 / 32**; release build and the Windows GNU
check exit 0; `rc-i18n` 68 + 5 + 10 and `i18n_keys` 5.

**Still open in STAB.1.** Cloud-specific metadata remains only what a provider publishes; the
complete diagnostic/acceptance coverage and the owner's live edit acceptance are unchanged. The
stored check is evidence for the catalogue and for the generation dialog; it does not silently widen
or replace the owner's working-context setting.

**Next.** With the architecture and freshness both visible, the remaining STAB.1 work is provider
coverage and the owner's live edit path; STAB.4's cancellation-during-opening evidence is the other
ready queue item.

## 2026-12-13 — The catalogue names its context evidence, and when it was read

STAB.1's "recommended working context with evidence and date" now reaches the Models and Routing
page. The row already showed the effective number and the clamping/assumption warning; it did not
say which provider listing produced the recommendation, when that listing was read, or whether a
separately recorded cap was the narrower fact.

**What changed.** `ModelRow` keeps `listed_context`, `listed_at` and `recorded_cap` apart from the
effective figure, and the context control draws one small line beneath the selector: *Provider listed
1048576 tokens on 2026-12-10 14:33 · Recorded provider cap: 524288 tokens*. The listing appears only
when the provider listed a window; its date only when `observed_at > 0` (an older record carries `0`
and reads as *the listing has no date*, never 1970); the cap only when it differs from the listing.
With no evidence the row adds nothing. The warning line still decides what applies; this names the
source.

**Tests.** `the_catalogue_names_where_the_context_figure_came_from_and_when` renders the real
`model_rows` code three times: a dated listing plus a narrower cap and a smaller owner setting (the
combined line appears, the effective limit stays 262,144); an undated listing with an equal cap (the
undated wording appears, no duplicate cap); and the default fixture with no evidence (no line). It
failed when the evidence vector was temporarily emptied. The three new keys are in EN/CS/AR in both
locale trees; `rc-i18n` is 68 + 5 + 10.

**Gates.** `cargo fmt --all --check` and `git diff --check` clean; strict workspace Clippy exit 0;
workspace tests **3,734 passed, 0 failed, 32 ignored**; all-targets **3,711 / 0 / 32**; release build
and the Windows GNU check exit 0.

**Still open in STAB.1.** The catalogue does not store the architectural maximum the Generation
dialog can probe; cloud-specific metadata is only what a provider publishes; the complete diagnostic
and acceptance coverage across every path, and the owner's live edit acceptance, remain open. This is
a surface of existing evidence, not a new capacity source.

**Next.** Continue STAB.1 with the architectural maximum in the catalogue, or take STAB.4's remaining
cancellation-during-document-opening gap; a real plugin credit and STAB.7 remain the optional tail.

## 2026-12-13 — The third-party notices are checked, not just remembered

STAB.6's record half is closed. The repository carried one licence text (`quick-xml`) in
`Docs/ThirdParty/`, and nothing tied any record to the build; two native libraries were compiled from
vendored source with no notice beside them.

**What the build actually vendors.** `git2` selects `vendored-libgit2` in `rc-git` and `rcommander`,
so libgit2 1.9.7 comes from the source carried by `libgit2-sys 0.18.8+1.9.7`. `rc-remote`'s `sftp`
feature pulls `ssh2 0.9.7` and `libssh2-sys 0.3.4`, whose build script compiles the libssh2 source it
carries unless a system copy is explicitly selected; its header says `1.11.2_DEV`. The slice records
those two plus quick-xml, and says plainly in `Docs/ThirdParty/README.md` that this is not a full
dependency audit: ordinary registry crates stay covered by their own licences and `Cargo.lock`, and
zlib/OpenSSL are not claimed.

**What was added.** `records.toml` with version, licence, record file, SHA-256, the crate/feature
that brings it in, official source and required markers for each component; the upstream `COPYING`
texts for libgit2 (GPL-2.0 with the libgit2 linking exception) and libssh2 (BSD-3-Clause), copied
byte-for-byte with matching source/destination hashes; a README stating the scope; and
`crates/rcommander/tests/third_party_records.rs`, which checks every record exists, stays inside the
directory, matches its digest, contains its markers, and that the features which make libgit2 and
libssh2 bundled are still present. `sha2 = "0.10"` is a dev-dependency; it was already in the lock,
so only the rcommander edge is added.

**Tests and red evidence.** Two tests in the new binary pass. Setting libssh2's digest to zeros made
the record test fail with `a83a4d…` against `0000…`; restoring it passes. The vendor check fails if
`rc-git`/`rcommander` stop selecting `vendored-libgit2` or `rc-remote` loses `ssh2`/`sftp`, because a
removed component must be reviewed rather than left with a stale notice.

**Gates.** `cargo fmt --all --check` and `git diff --check` clean; strict workspace Clippy exit 0;
workspace tests **3,733 passed, 0 failed, 32 ignored**; all-targets **3,710 / 0 / 32**; release build
and the Windows GNU check exit 0.

**Hosted note, not caused by this slice.** The latest manual Windows quality-gates run
([49095401777](https://github.com/afrowaveltd/RCommander/actions/runs/49095401777), commit `f2d68ab`)
failed in `rc-llm` before this work: `deepseek::tests::a_chat_answer_separates_reasoning_from_the_answer_and_reports_usage`
panicked at `crates/rc-llm/src/tests.rs:18` with Windows socket error 10055 (WSAENOBUFS) while
binding the fixture listener. It is a socket-buffer exhaustion under parallel Windows CI, not a
result of this change, and a rerun is pending; this slice does not touch `rc-llm`.

**Next.** A real plugin that credits what it is built on, then STAB.7's Pabaru plugin. The hosted
Windows rerun and the owner's native endpoint remain the evidence STAB.2 needs; STAB.1/STAB.3/STAB.4
remain the queue ahead of optional work.

## 2026-12-13 — A credit can state its licence and where it came from

STAB.6's record shape is `name, author(s), official URL, license/provenance where applicable`. The
previous slice built the first three fields; this one completes the record on
`development/saturday-workspace-followup`, started from `17c08bb` with a clean tree.

**What changed.** `rc_core::plugin::Credit` gained `license: Option<String>` and
`provenance: Option<String>`, declared as `license = "…"` and `provenance = "…"` in a
`[[plugin.credits]]` table. Both are optional: a plugin may credit a service whose licence is not its
own code, or a tool it reaches without carrying a revision. Both are validated when written:

* `license` is trimmed and must be 1–64 printable characters. Internal spaces are allowed, so
  `Apache-2.0 OR MIT` fits; control characters and an explicitly empty value are refused.
* `provenance` uses the same web-URL rule as the official page — `https`/`http`, a host, no
  whitespace or control characters, at most 400 characters — so `file:` and `javascript:` are
  refused. One shared function, because two link rules would drift.
* A refusal names the credit's position, its name and the field. A credit without either key parses
  unchanged and claims neither.

**In the page.** The plugins page draws `· MIT` beside the credit and a second localized `· source`
hyperlink to the provenance, with the URL on hover. Nothing is fetched; both are inert manifest data.
The label is EN/CS/AR in both locale trees.

**Tests, with red evidence.** The core test
`a_credit_may_state_a_licence_and_where_the_work_came_from` parses the two fields, checks the absent
default, and refuses the empty licence, an embedded tab, the empty provenance and five non-web links;
it failed with `left: None, right: Some("MIT")` when the licence parse was temporarily replaced with
`None`. The model test now carries both facts to the page. The rendered test
`a_credit_states_its_licence_and_source_beside_the_link` draws `· MIT` and exactly one `· source`
link, while the second credit declares neither extra fact and adds nothing; it failed when the
rendering block was temporarily removed. Existing credit tests (multiple credits, eight official-link
refusals, bounds, no-credit default, working switch) still pass.

**Docs and example.** `Docs/Plugins/en.md` and `cs.md` show both keys, the bounds and the rule, and
state that a declared credit supplements — never replaces — the upstream licence and NOTICE files.
The example manifest carries both keys in its commented template and still credits nobody.

**Gates.** `cargo fmt --all --check` and `git diff --check` clean; strict workspace Clippy exit 0;
workspace tests **3,731 passed, 0 failed, 32 ignored**; all-targets **3,708 / 0 / 32**; release build
and the Windows GNU check exit 0. Focused: `rc-core::plugin` 24, `rcommander::model::plugins` 26,
`rcommander::ui::dialogs::plugins_tests` 5, `rc-i18n` 68 + 5 + 10.

**Real window.** The release binary ran against an isolated profile on Xvfb (`DISPLAY=:109`,
`WAYLAND_DISPLAY` unset): its 1100×700 window appears with both panel paths in the title, both panels
render with their `..` parent row, the drives row and the status line, and it stays alive until the
timeout. The captured screenshot was inspected; the layout is intact. This profile has no plugins, so
the credit row itself is covered by the rendered harness rather than the screenshot.

**Next.** The other half STAB.6 named: a `Docs/ThirdParty/` completeness check so a bundled
dependency with a licence obligation is a test rather than a habit — the records exist for quick-xml
only, and the repository still makes no full dependency-licence claim. Then a real plugin that
credits what it is built on, and STAB.7's Pabaru plugin. STAB.1/STAB.3/STAB.4 remain the queue ahead
of optional work; STAB.2 still needs the owner's native Windows endpoint evidence.

## 2026-12-13 — An approval names its gateway, and the window shows it

The finding the previous entry recorded is closed, with the analysis it came with. A session scope
approval was a bare string, so two configured Craft gateways were one decision: the same
`app/tool@fingerprint` approved through one silenced the question about the other, and held
definitions keyed by scope alone would have collided.

**What changed.** `rc_core::policy::ScopeKey { server, scope }` keys both `approved_scopes` and
`reviewed_targets`; `approve_target_for_session` takes **only** the reviewed target and derives both
halves from it, so an approval and the definition it covers cannot name different peers.
`broker::check_policy` asks with `request.server`, `ChatEvent::ScopeApproved` carries the server (and
boxes the definition, because it is the largest thing that enum can carry), and
`Model::revoke_agent_scope(server, scope)` reports the peer beside the target. The supersede rule is
per `(server, app, tool)`: a newer definition replaces the older one of the *same* peer and leaves the
other gateway's definition alone. Both sets are now `serde(skip)`: no settings round-trip may read or
write a session approval. The security page draws the gateway above each target and revokes by the
pair.

**Verification, this time in three layers — and two of them are the real thing.**

* *Decision*: `rc-core::policy` and `rc-runtime::broker` tests, each verified **red** by making
  `is_scope_approved` ignore the server — the identical target through `craft-scratch` then reached no
  question and the broker test failed on it.
* *Two real gateways*: `live_craft_two_real_gateways_are_two_decisions` starts two `craft-ai-mcp`
  processes, each with its own `apps.json` naming the installed PdfCraft, approves
  `pdfcraft/doc_open` through the first for the session, and then asks the second — 2 questions in
  each answer, both really opening the document through their own peer. The whole live module ran
  again: **10 passed, 0 failed**.
* *In the window*: three rendered tests call the real widget code through `egui_kittest`
  (`ui::dialogs::plugins_tests`: the credit links, the no-credit default, the switch beside them, and
  the security page's per-gateway rows with a revoke that bites), and two more drive the **whole
  application** in `tests/ui_smoke.rs` — `cm_Config` opens the options dialog, the Plugins tab shows
  the credit link, the Security tab shows the same target twice with both gateway names.
* *Start-up on a real display*: the release binary was launched against an isolated profile on an
  Xvfb X11 display (`WINIT_X11` via `DISPLAY=:99`, `WAYLAND_DISPLAY` unset): it creates its 1100×700
  window titled with both panel paths and stays alive. What the pages contain is verified by the
  harness, which runs the same widget code; this environment has no image-capable reviewer, so no
  screenshot was interpreted.

Gates: fmt and clippy clean, workspace 3,729 passed / 0 failed / 32 ignored, all-targets 3,706 / 0 /
32, release build and the Windows GNU check exit 0.

**Next.** The Craft grant thread is now consistent end to end: per-gateway approvals, reusable
definitions, revocation, and every decision audited with the peer it belongs to. What is left of
TR.3 is breadth (the remaining STAB.5 research work and STAB.6's license/provenance half), and the
queue items ahead of optional work are STAB.1 (shared model capacity) and STAB.3/STAB.4; STAB.2 still
needs native Windows evidence from the owner's endpoint.

## 2026-12-13 — A plugin's third-party credits are metadata, validated and shown

STAB.6's first slice, on `development/saturday-workspace-followup` after the Craft reuse work. A
plugin can now declare what it is built on, and the plugins page shows it as a small hyperlink —
`name — author`, pointing at the official page — under the plugin's capabilities. The credit is the
plugin's own declaration: `[[plugin.credits]]` tables in `plugin.toml`, carried through
`rc_core::plugin::Credit` and `PluginSummary` to the view. Nothing is fetched or resolved; a credit
is a label and a link.

Validation is the substance of the slice, because an attribution nobody can follow is worse than
none. Name and author are required, printable and bounded (120 characters); the link must be
`https://` or `http://` with a host (400 characters), so `file:` and `javascript:` are refused — as
a manifest error that names the credit and quotes the value, so the plugin author can fix it. At
most eight credits fit on a page. A manifest written before this feature parses unchanged and
claims no credits, and the shipped example carries a commented template rather than a credit it has
not earned.

Tests: three in `rc-core::plugin` (parsing two credits and the empty default; the eight refusals;
the size and count bounds) and one in `rcommander::model::plugins` (the summary the page reads, the
no-credit default, and a refused `file:` link reported on the page). The refusal test was verified
red by removing the URL rule — `file:///etc/passwd` then parsed — and green again when restored.

Gates: fmt and clippy clean, workspace 3,722 passed / 0 failed / 31 ignored, all-targets 3,699 / 0 /
31, release build and the Windows GNU check exit 0. The page is verified through the model state it
reads; no rendered frame was captured in this environment.

**Next.** STAB.6 remains open in two directions: the license/provenance half (the `Docs/ThirdParty/`
records exist for quick-xml, and a check that a bundled dependency has one would make that a test
rather than a habit), and the broader question of which other integrated third-party tools deserve a
row. STAB.1 (the shared model capacity contract) and STAB.3/STAB.4 are the queue items ahead of any
optional plugin work; STAB.2 still needs native Windows evidence from the owner's endpoint.

**Recorded finding from the previous slice, not fixed here — a scope approval does not name the
gateway.** `Policy.approved_scopes` is a set of strings and the broker answers with
`is_scope_approved(scope)`, while the question that produced the approval names the server
(`craft/craft_call_tool` on “craft”) and `reviewed_nested` states that “two configured gateways are
two peers”. With two Craft gateways configured, approving `pdfcraft/recognize@fp` through one
therefore stops the question for the other. What runs there is still re-described and verified on
its own connection, so the *definition* is the one a person approved — but the *peer* is not, and a
second peer publishing the same scope would also collide in `reviewed_targets`, which is keyed by
scope alone. The fix is to key the approval and the held definition by `(server, scope)` and to carry
the server in `ChatEvent::ScopeApproved`; it touches `Policy`, `broker::check_policy`, the security
page's list and revoke, and their tests. It is recorded rather than rushed because it changes an
owner-visible contract (the target strings the security page lists) and deserves its own verified
slice with a two-gateway fixture — which is cheap to write: the stdio peer fixture already takes any
server name.

## 2026-12-13 — The approved definition is reusable, and only while it is the app's own

The functional gap the previous entry named is closed: a nested definition no longer has to be
described inside the answer that binds it. An owner who answers *Allow this target for the session…*
on `app/tool@fingerprint` now gets exactly that — the same target runs in later messages of the task
without a fresh `craft_describe_tool` and without a second question.

**How, in one paragraph.** `craft::ReviewedTarget` (gateway server, reviewed `NestedTarget`, and the
app's command list when one was read) moved out of the tool loop into `rc-core`. `Policy` gained
`reviewed_targets: BTreeMap<String, ReviewedTarget>`, keyed by the *same exact scope* that
`approved_scopes` uses, so a definition cannot outlive its approval: `approve_target_for_session`
stores both, `revoke_scope` drops both, `clear_session_approvals` (the stop button) clears and counts
both, and the field is `serde(skip)`, so neither direction of a settings round-trip carries it. The
policy travels into a round as a copy, so `run_tool_loop` seeds an `approved_reviews` list from it and
`reviewed_nested` searches this answer's own descriptions first, then the approved ones. Nothing is
stored on "once" or on a refusal: `ChatEvent::ScopeApproved` carries the reviewed definition, and
`poll_chat` applies it exactly where it applied the scope.

**Why it is safe to reuse.** The definition is never trusted, only remembered. `verify_nested`
re-describes the tool on the dispatch connection immediately before the call and refuses a different
one (`live != *reviewed`), and `verify_nested_commands` re-reads the app's command list on that same
connection, refusing a command the app stopped publishing and comparing the published parameter
schema. The stored catalogue can therefore only *narrow* what may be named. Two bounded consequences
are documented in the code rather than hidden: a definition the app has since changed yields one
refusal ("describe it again and review the new one") and never a call, and a command list the app has
since extended yields a refusal until that answer reads the list again. A newer approval of the same
`(server, app, tool)` supersedes the older definition, so a stale one cannot sit beside it.

**Tests — the three reuse tests were verified red both ways.**

* `rc-core::policy::tests::an_approved_definition_is_held_with_its_scope_and_revoked_with_it`,
  `::a_held_definition_travels_with_a_copy_but_not_a_rebuild_or_the_stop_button`,
  `::a_newer_definition_of_the_same_app_tool_supersedes_the_older_definition`.
* `rcommander::model::toolchat::stdio_tests::a_target_approved_for_the_task_is_bound_in_the_next_answer_without_a_description`
  — peer sequence `describe, describe, call, describe, call`: the second answer re-checks and runs with
  no new description and no question, and its audit note is "permitted by the definition the owner
  approved for this task".
* `::a_dispatcher_approved_for_the_task_runs_its_command_in_a_later_answer` — the held definition keeps
  the app's list, so the later answer runs `file.save`; the peer still sees both definitions re-checked
  and the list re-read on the dispatch connection.
* `::a_held_definition_that_changed_in_the_app_never_runs_in_a_later_answer` — nothing dispatched.
* `::a_nested_call_answered_once_leaves_nothing_for_the_next_answer` — three peer calls, not four.
* `rcommander::model::policy::tests::revoking_one_approved_target_leaves_the_others_and_is_reported`
  now also pins that a held definition survives its neighbour's revocation and goes with the stop
  button.
* Red evidence: emptying the seeded list fails the three reuse tests (23 passed / 3 failed); emitting
  the approval without the definition fails the same three the same way.

The stdio harness gained `run_scripted_answering`, which answers each question with its own decision
and applies the scope reports where `poll_chat` does, so an answer can continue the previous one. The
dialog wording is unchanged and still true ("only this exact target… another app, tool or definition
asks again"), so no locale key moved.

Gates after the change: `cargo fmt --all --check` clean, `clippy --locked --workspace --all-targets --
-D warnings` clean, workspace tests 3,718 passed / 0 failed / 31 ignored, all-targets 3,695 / 0 / 31,
release build and the Windows GNU all-targets check exit 0.

**Live acceptance run, not just the fixture.** The Craft suite is installed on this machine, so the
opt-in module ran for real: `RCOMMANDER_LIVE_CRAFT=1 cargo test -p rcommander --lib live_craft --
--ignored --nocapture` → **9 passed, 0 failed** (gateway `craft-ai-mcp`, PdfCraft, WordCraft,
GridCraft). One of them is new and is this slice's own proof: two descriptions and two nested calls
answered *for the session*, then a second message that calls `text_extract` and receives the
document's text with **no** question and **no** fresh description — four questions in the first
answer, none in the second, 31 characters extracted, and the audit note on the second answer reads
"permitted by the definition the owner approved for this task".

**Next step in this thread.** The Craft grant now covers approvals, reuse and revocation. What is left
of TR.3 is breadth rather than mechanism: task-scoped grants that bind verified identity,
configuration, file effects and task resources through the same broker (STAB.5), and the visible
attribution rows STAB.6 asks for.

## 2026-12-13 — One reviewed Craft target, approved once for the session

The Craft grant thread's first slice is done. What changed, in one paragraph: a gateway question can
now be answered **for one exact target and this session**, and the same target stops asking. The
target is the string the tool itself produced — `app` for a lookup, `app/tool` for a description,
`app/tool@fingerprint` for a reviewed definition — so a changed definition, another app or another
tool is a different string and asks again. Nothing about it is permanent: the approval lives in
`Policy.approved_scopes` (memory only), the stop button clears it with the other session approvals,
and a policy rebuilt from settings starts empty.

Before this, the only memorable answer was permanent *tool* trust, which for `craft_call_tool` means
trust in a generic dispatcher — so the dialog hid "always" for every gateway question and an
"always" answer was read as a refusal. That is why the feature had to touch the dialog too: the
button now says *Allow this target for the session…* and the confirmation screen states the three
facts that matter (one exact target, memory only, gone after a restart) instead of the permanent
wording it shows for tool trust.

Verification: broker test (asks → approved → runs; neighbour app and changed fingerprint still ask)
verified red before the change; app test ("always" records the scope, next round does not ask)
verified red by suppressing the event; the stdio gateway test updated from the old contract to the
new one (four lookups, three questions, three calls); policy tests for exactness, copy and rebuild.
Gates: workspace 3,710 passed / 0 failed / 30 ignored; all-targets 3,687 / 0 / 30; release
build and the Windows GNU all-targets check exit 0; `fmt --check` and `clippy -D warnings` clean.

**Revocation, second half, same day.** The security page lists the approved targets and revokes one
at a time (`Policy::scope_approvals`/`revoke_scope`, `Model::revoke_agent_scope`, one line per target
with its own button above the session section). The scope string is shown as the tool printed it,
because that is what identifies the decision. Test:
`revoking_one_approved_target_leaves_the_others_and_is_reported`.

Not in this thread, and the next step: a nested definition still has to be described inside the
answer that binds it — `reviewed_nested` only looks at this answer's reviews, so an approved target
does not yet let a *later* nested call run without a fresh description. That is the one functional
gap left, and it is a small slice: keep the reviewed targets in the session next to the scopes, seed
`nested_reviews` from them at the start of each loop, and store a target only on a "for the session"
answer. It is safe to reuse because `verify_nested` already re-describes the tool on the dispatch
connection and refuses a definition that changed (`live != *reviewed`), so reuse cannot outlive a
change in the app. Nothing about the scope survives a restart, by design.

## 2026-12-13 — Account guard fixed, branch integrated into main, and what comes next

**Done this session, in order.**

1. The `auth_guard` instability is fixed at its cause (a forked child inheriting the account lock,
   combined with `begin_at` taking that lock twice per call). Two regression tests pin it, both
   verified red before the fix; 70 consecutive parallel runs of `-p rc-core --lib` at 64 and 128
   threads pass, 25 of them under CPU load. Gates are back to default parallelism: workspace
   3,706 / 0 / 30 three times over, all-targets 3,683 / 0 / 30, release and the Windows GNU check
   exit 0.
2. The one place that passed an empty `DenySet` — the directory document — was re-examined and
   changed: its report travels to the model, so a denied path's name was reachable there even though
   its content was not. The same check found a policy refusal being reported as a read *failure*
   because the classifier looked for words the refusal sentence does not contain.
3. `origin/main` (12 commits, mostly planning docs plus the Midnight Indigo theme) was merged into
   `development/saturday-workspace-followup`; the two `ImplementationPlan.md` conflicts were both
   additive (the branch's PA paragraph and main's new prompt-profile section), resolved by keeping
   both. The merged tree is green.
4. `main` was merged locally with the branch and now contains `origin/main`.

**Blocked: push.** `git push` fails with `could not read Username for 'https://github.com'`, and
`gh auth status` reports no login; `~/.config/gh/hosts.yml` has the account name but no
`oauth_token`. Earlier pushes this session worked from a credential cache that has since expired, so
the token needs to be supplied again (`gh auth login`) before anything can be published. Nothing is
lost: `main` and `development/saturday-workspace-followup` are both local, `main` contains every
commit, and both are ahead of their remotes by the commits listed in the report. The SSH keys in
`~/.ssh` are not authorized on GitHub, so switching transport is not a workaround.

**Next: the reusable Craft task grant (TR.3).** The ground is prepared and nothing was started, on
purpose — starting a mechanism slice on top of unpublishable commits invites a half-done grant.
What the tree actually has today:

* `rc_core::mcptools::craft` already binds a nested call to a reviewed definition (`NestedTarget`),
  fingerprints it, bounds it, and refuses a call the review does not name. Its scope string embeds
  the fingerprint, so a definition that changes produces a different scope.
* `Toolchat` asks for every Craft lookup and sets `approved_once` again for each nested call
  (`crates/rcommander/src/model/toolchat.rs`, the `NeedsApproval` branch).
* `Policy::approved_this_session` is a `BTreeSet<Operation>`: operation-level, not scope-level, so
  nothing today can say "this reviewed definition was approved for this task".

The smallest coherent slice, in the order the project's rules ask for it:

1. `Policy` gains `approved_scopes: BTreeSet<String>` with `approve_scope_for_session`,
   `is_scope_approved` and clearing inside `clear_session_approvals`, so the stop button still
   revokes everything.
2. `broker::check_policy` records the gateway scope on approval and treats a `NeedsApproval` whose
   scope is already approved as allowed; a changed definition yields a different scope string and
   asks again, which is the revocation story without a second mechanism.
3. The approval path in `toolchat` stops forcing `Once` for Craft lookups when the answer is
   "always"; permanent *tool* trust stays separate from a *definition* approval.
4. Tests first: reuse inside a task, a changed fingerprint asks again, a different app or tool asks,
   revocation clears, and a read-only server still refuses standing trust.

## 2026-12-13 — The deny list reaches the workload measurement too

The finding recorded in the entry below — `runtime.inventory` listing names inside an authorized
root without the deny list — is closed with the same primitive.
[ImplementationStatus.md](ImplementationStatus.md)

`rc_core::inventory::inventory` now takes the `DenySet`. A denied child is not described, not
visited and not descended into, so its name is never read; the result counts it (`denied`) and the
report says `Not listed: N path(s) the security policy denies. Their names are not reported.`
`complete` stays true, because a denial is a decision and not a bound. `InventoryTool::new(&Policy)`
resolves the set once per run and `run_slice` builds it from the run's own policy, so a workload and
the broker answer from one list.

One call site keeps the empty set on purpose: the directory document in
`model::chat::directory::survey` is made for the owner from a folder the owner selected, and its
reader already reports a protected file as *denied*. Removing it from the measurement would make the
description look complete. The comment in the code carries that reason.

**What is still open in this thread.** `Inventory::exclusion_summary` still names *exclusion keys*
(`kind`, `bytes`, …) and never paths, so it is unaffected. The workload's *inspect* step reads through
the policy per file already. What remains is not a deny-list hole: the reusable Craft task grant
(binding verified identity, configuration, file effects and task resources through the broker), then
the rest of STAB.5 and STAB.6 attribution.

**Start-up check.** The release binary was run against an isolated profile
(`RCOMMANDER_CONFIG_DIR` in the scratch directory, so the owner's profile was untouched) on this
machine's Wayland session: it starts, writes `settings.toml`, and stays alive with no output. No
window appeared in the X11 window list during the check, because the binary is a Wayland client and
the window lists here only enumerate X11/XWayland ones — this is a start-up check, not a UI
verification.

**The gate flake is fixed (same day, next slice).** `auth_guard`'s intermittent `Busy` was not a
kernel or harness bug: `begin_at` took the account lock twice in one call, and every forked child
inherits open descriptors until it execs, so the second acquisition met the child's copy. `cleanup`
now leaves the record the attempt opens, the attempt takes one lock and keeps it, and a refusal is
retried for a few milliseconds before it is believed. Two tests pin it, both verified red against the
unfixed code; 70 consecutive parallel runs of `-p rc-core --lib` (64 and 128 threads, 25 of them under
CPU load) are green against roughly one failure in three before. Full account in
[ImplementationStatus.md](ImplementationStatus.md).

**The empty `DenySet` in the directory survey was re-examined and removed.** Its report is part of
the request sent to the model, so a denied path's *name* was reaching the model even though its
content never did. The survey now passes `DenySet::of(policy)`, and the same check found that a policy
refusal was being classified as a read failure because `is_refusal` looks for words the refusal
sentence does not contain.

**An open defect, found while running the gates and not caused by this slice.**
`cargo test -p rc-core --lib` fails intermittently in `auth_guard`: `Attempt::begin_at` returns
`Err(Busy)` for a lock the test just released (`crates/rc-core/src/auth_guard.rs`, the shared
`attempt()` helper). It reproduces on the base commit `b9b6522` — five of ten runs at
`--test-threads=64` — and `/proc/locks` names this same process as the holder of an inode that
belongs to the test's own `tempdir()`. A standalone Rust probe and a Python `fcntl.flock` probe with
the same concurrency show no failures, so the syscall pattern is sound and the harness is the
suspect. It matters in production if a released `flock` can be seen as still held: the guard would
refuse a legitimate connection. Reproduce with
`cargo test --locked -p rc-core --lib -- --test-threads=64`.

Two dead ends are worth recording so they are not repeated. `/proc/self/task/*/fd` answers with the
process-wide table in this container, so it cannot attribute a descriptor to a thread. And serialising
the six `auth_guard` tests behind a test-local mutex did **not** fix it — five failures in twenty runs
— so the interference is not between those tests; the mutex was reverted rather than kept.

The next step is `strace -f -y -e trace=openat,flock,close` over a failing run and pairing each
`flock` on a failing descriptor with its `openat` and `close`: the earlier capture already showed
`EAGAIN` on a lock path inside the failing test's own `tempdir()` with several open descriptions on
it. This is the next debugging item, ahead of the Craft grant, because a suite that fails one run in
three cannot certify anything — the gates above were therefore run with `--test-threads=1`, where the
same binaries are green.

## 2026-12-13 — The deny list reaches inside a granted project

Continued on `development/saturday-workspace-followup` from `b9b6522`. The handoff's next
authorization item was "enforcing file policy on project read/search results". Measuring it first
made the defect larger than the sentence: a project search over a folder that contained a deniable
`secrets/` returned the secret's text, and an explicit read of the same file passed as well. Two
causes, both now closed. [ImplementationStatus.md](ImplementationStatus.md)

**Cause one: the walk read what it found.** `find_files` and `search_content` walk the granted roots
and read each file directly, so nothing per file was ever asked. They now take a `DenySet` — the
owner's deny list, resolved once — and neither descend into a denied directory nor offer a denied
file. The answer carries a count (`denied`) and never a name: the names are what the owner chose not
to share, and the answer travels to a model that may be at a hosted provider.

**Cause two: a read-only call was never checked.** `operations_for(Danger::ReadOnly)` returns an empty
list, so the broker admitted every read-only tool with `checked: []` — no policy check at all. That is
right for a grant (reading needs no permission) and wrong for a deny (a denied path is denied). The
fix is not to require a grant for reads — that would turn every read into a question — but to make the
tools *name what they read*: `read_project_lines` declares `Read` on the exact file, and the two
project-wide tools declare `Read` on the project root. A declaration can only turn an unchecked call
into a checked one; a checked call that the policy allows names its grant in the receipt, and the deny
list then wins in exactly the place it should.

**One primitive, two callers.** `DenySet` lives in `rc-core::policy` and `Policy::check` now uses it
too, so the per-file answer a walk gives and the per-call answer the broker gives cannot drift. The
application builds it from `self.policy` when the round is built, which is the same list the security
page shows.

**Not done, and why.** `runtime.inventory` — the deterministic workload capability — still lists names
inside an authorized root by depth without consulting the deny list. It is a different module with its
own contract, its report is bounded and it names no contents, so it is recorded as a finding for a
slice that threads the same set through `rc_core::inventory`. Per-file skips are counted in the tool
result but are not separate audit events; the call itself is audited as one `Read` with its grant.
Reusable Craft task grants — the other half of the next step — are untouched.

**Honest note on the suite.** One `-p rc-core --lib` run reported two `auth_guard` failures right
after compilation; three consecutive re-runs of the same binary and three focused runs of the module
all passed. It is recorded as an unreproduced flake, not as a pass.

Next, in order: the same `DenySet` through `rc_core::inventory`, then the reusable Craft task grant
(binding the verified app identity, configuration, file effects and task resources through the
broker), then the remaining STAB.5 work and STAB.6 attribution.

## 2026-12-13 — Craft acquisition, session safety and project provider scope

The four requested items were worked on in the collaboration branch
`development/saturday-workspace-followup`. Code commits:

- `1fb7300` protects live MCP sessions when clearing chat, ending a
  named session and quitting.
- `3bafc0d` offers reviewed installation options for five known Craft apps,
  remembers a decline and verifies the app's live tools after a refresh.
- `f2d68ab` binds a project grant and its conversation to the approved
  local provider and restores the separate execution question.

Linux workspace tests passed with 3,695 successes and 30 opt-in ignores.
The all-targets command passed 3,672 with 30 ignores. Eight opt-in Craft
cases ran with installed apps and no skips. Formatting, strict Clippy,
release build and the Windows GNU all-targets check passed. Hosted
verification of `f2d68ab` was in progress at handoff.
[GitHub Actions run 49095401777](https://github.com/afrowaveltd/RCommander/actions/runs/49095401777).

GridCraft's installed stable CLI lacks automation root support. The
official 2026-12-13 prerelease, extracted and hash-checked in a temporary
directory, enforced distinct read and write roots through the actual
gateway on Linux. Use the exact release and arguments shown in the
[verification record](ImplementationStatus.md#2026-12-13--gridcraft-file-confinement-verified-on-the-nightly-build).
The next authorization work is binding verified Craft effects for reusable
grants and enforcing file policy on project read/search results.

## 2026-12-13 — Project access follows the reviewed provider

Continued from `3bafc0d` on `development/saturday-workspace-followup`.
The folder grant now lives in the exact provider's tool round, and the
conversation stays with that provider even after access to the folder is
revoked. The normal workflow reviews the provider, endpoint, connection and
folder before granting access. Direct and routed tests use two connections
with the same model name. The unapproved connection receives no request.
The project runner also keeps its own execution approval.

The remaining authorization work is per-resource checks on recursive reads
and a reusable Craft task grant. See the [verification record](ImplementationStatus.md#2026-12-13--project-grants-bind-to-a-reviewed-local-provider).

## 2026-12-13 — Missing Craft applications have a manual offer

Chat offers official installation options for five known Craft apps when
an approved local lookup reports a missing app. **Not now** dismisses the
offer for the runtime session. After the person makes the app available,
the explicit access check safely refreshes the gateway and verifies a live
tool on the app before the offer is removed. The installed PdfCraft and
real gateway verified the path with a disposable Launcher registry.

See the [verification record](ImplementationStatus.md#2026-12-13--reviewed-offer-for-a-missing-craft-application-tr3).

## 2026-12-13 — Live MCP sessions prompt before closing

The session confirmation protects work through the MCP settings page,
Clear chat and the main-window close request. Declining preserves the
live connection. A real GridCraft workbook still saved after the owner
declined to clear chat mid-task. A changed connection configuration
requires explicit closure of the previous live session.

The acquisition flow can now ask before recycling a gateway to read the
Launcher registry again. See the [verification record](ImplementationStatus.md#2026-12-13--confirm-before-closing-live-mcp-work-tr3).

## 2026-12-13 — PdfCraft command validation on the installed suite

Continued the Craft reference integration from `6f2ffb2` on
`development/saturday-workspace-followup`. `rc-core::mcptools::craft`
captures the command catalogue's published parameter schema and the
approved listing query. The chat transport validates PdfCraft's
`command_run` parameters, then rechecks the same document-specific catalogue
and refuses a changed schema before dispatch. The stdio fixture checks
changed definitions and an unrelated tool returning catalogue-shaped data.
The live test edits a disposable one-page PDF and Poppler finds two pages
in the copy. Older GridCraft workflows still use the app's command IDs and
availability.

Code commits `6f2ffb2` and `30c111c` are on the collaboration branch.
Local workspace gates passed and hosted verification of `30c111c` was in
progress at handoff.
[GitHub Actions run 49092423902](https://github.com/afrowaveltd/RCommander/actions/runs/49092423902).

TR.3's next independent exit gate is the missing-application offer with
decline and a verified readiness check. The separate reusable-grant path
still needs verified effect confinement in GridCraft. Native project
authorization still needs provider binding and per-resource checks on
recursive reads. See the [verification record](ImplementationStatus.md#2026-12-13--pdfcraft-dispatcher-checks-command-parameters-partial-tr3).

## 2026-12-13 — Project permission follows the conversation

Goal was to continue the implementation from `10eb058` on
`development/saturday-workspace-followup`, with permission to test the
installed applications. The built-in project's folder grant now ends with the
conversation and the existing revoke-agent-grants control withdraws it too.
Opening a new task after revocation requires a fresh folder grant. The old
round cannot admit another call. EN, CS and AR status copy and EN/CS help
reflect the lifetime.

The isolated live suite passed with PdfCraft, GridCraft and WordCraft.
GridCraft 0.20.0 saved a workbook to a sibling of the selected working
directory in a separate disposable probe. Complete the app-side effect and
confinement contract before replacing one-call approvals with a reusable
Craft grant. The next independent TR.3 step is the PdfCraft parameter check.
Installed PdfCraft 0.23.2 returns an inline object schema in
`command_list.commands[].params`. For `page.insert_blank`, the listing
needs the open document's `doc` to report the command enabled. Both direct
and dispatcher calls reject a missing or invalid `at`. The dispatcher
accepts unknown keys with a warning, so a direct-tool rule for extra keys
would change the dispatcher contract.

See the [verification record](ImplementationStatus.md#2026-12-13--project-permissions-end-with-the-conversation-partial-tr-task-authorization).

## 2026-12-12 — Evening handover: the Craft work runs on real applications

Continued on `development/saturday-workspace-followup` from `02fa558`. Tonight the Craft integration
was taken off the fixture and onto the installed suite, and that is where the value — and the
defects — came from. This entry is the handover for the next colleague: what is verified, what is
open, and what to do next.

### Verified against the real applications

Everything below was run on this machine with the real gateway and the real apps, through a
**temporary app list** (`CRAFT_MCP_DIR`) with automation roots inside a temporary directory, so the
owner's Launcher state and its AI-agent consent switch were never touched:

| Case | Evidence |
| --- | --- |
| PdfCraft: open a real text PDF and read it through describe → review → approval → call | 51 characters extracted, 4 decisions, `Craft nested target` in the audit |
| PdfCraft: OCR a real image-only PDF, save it, read it back with **poppler** | 29 characters found in the file by a different program |
| GridCraft: read the app's real command list, then run `file.new` and `file.save` through `execute_command` | a real `.xlsx` written; an invented command refused before any request |
| GridCraft: **three messages on one session** — create a table, inspect it, add a column next message, save in the third | the saved file read back by `gridcraft-cli cat`: `Item Qty Note / Pens 4 blue / Paper 7 white` |
| WordCraft started without its automation roots (a real misconfiguration) | the app's own words reach the transcript; the answer continues |
| A nested call nobody described, and arguments contradicting the reviewed schema | refused before the app saw anything |
| The app going away mid-answer (fixture) | the session is dropped, the loss is recorded, the transcript says what is void |

`RCOMMANDER_LIVE_CRAFT=1 cargo test --locked -p rcommander --lib craft_live -- --ignored --nocapture`
runs all six live cases; they skip with a reason when an app, WordCraft, Ghostscript or poppler is
missing. Nothing in CI depends on them.

### Three findings, each fixed

1. **A connection per call destroyed the app's state.** `doc_open` on one connection returns
   document 1; `doc_list` on the next returns none. The transport now holds one session per server —
   first per answer, now for the whole working context.
2. **"Approve the dispatcher" was not "approve what it runs".** Every suite app publishes a generic
   command dispatcher under a different name, with its command list under another. The command is
   now named in the question, checked against the app's own list (unknown and disabled refused
   before the transport), recorded in the audit, and the list is re-read on the same session
   immediately before dispatch.
3. **Continuing work re-asks.** Reviews, approvals and command lists are per answer, so tonight's
   three-message workflow needed **16 approvals**. Safe, honest, and exactly what the plan's
   task-scoped authorization exists to remove.

### Open problems, in the order I would take them

1. **Task-scoped authorization for a work context** (plan: *Task-scoped authorization*). The
   mechanics are already there — the plan names `rc_core::policy` grants, canonical roots, broker
   receipts, revocation and safe-points — and the measured need is above: one grant per conversation
   for the reviewed commands of one app, instead of two questions per operation per message.
   Acceptance: the same three-message GridCraft workflow with a single approval, an explicit deny
   still winning, and no grant outliving the conversation.
2. **Per-command parameter schemas.** The catalogue gives parameter *prose* (`{cell, input}`), not a
   schema, so today only the command id and its availability are validated. PdfCraft's catalogue
   entries also name the automating `tool` per command (`{"id": "page_delete", "tool": "page_delete"}`,
   `tool: null` for UI-only commands), so its real `inputSchema` is reachable on the same session
   and could validate types, required members and ranges. GridCraft publishes no such field — the
   difference has to be stated, never papered over. Verify first whether `command_run` forwards the
   parameters unchanged to that tool, then refuse only what the app would refuse.
3. **The missing-application offer (TR.3's remaining exit gate).** `rc_core::capabilities::acquisition`
   already holds a reviewed offer record (name, author, licence, version, release URL, asset,
   bytes) and the manual OCR offer has a tested decline path
   (`declining_an_ocr_option_keeps_the_pdf_and_the_environment_unchanged`). What is missing is the
   Craft form of it: when the gateway reports an app it cannot reach, offer the Launcher/app page
   with a *not now* that changes nothing, records the decline for the session, and offers the
   native fallback where one exists. Acceptance: decline installs nothing, writes no
   configuration, asks once, and a later successful activation makes the capability really
   available (re-check `craft_list_apps`, not a claim).
4. **Session end while the app holds unsaved work.** Ending a session stops the app, so unsaved work
   goes with it. The MCP page now says a session is live; it should also warn before ending one, and
   the safe answer is to ask the app (or the model) to save first. Nothing here should guess that a
   document is saved.
5. **Session lifetime beyond the process.** A session dies with RCommander, and another
   application's state cannot be resurrected after a restart — only reopened from a path. The plan's
   durable jobs and workload contracts are the place to record "this work used document X at path
   P" so a new session can resume deliberately, never by assuming an old identifier still works.

### Known limits, stated plainly

- A session is per server per working context; two conversations share one app process, because one
  application is one process. Separation is by server, not by conversation.
- Sessions are not part of CI: they need the installed suite.
- Windows compiled and tested but **no Craft app was run there**; the live evidence is Linux
  x86-64.
- The plan sections the owner mentioned for the next phase (COPILOT.0–2, MAIL.0–7, PIM.0–4,
  CAT.0–4) are not on `origin/main` at `4329586` yet — only the MEDIA section is. They are additive
  to the roadmap and do not touch the Craft/MCP contracts extended here; when they land, the
  capability catalogue and the shared services are what this work already reuses.

### Local gates at handover

Workspace 3,688 passed, all-targets 3,665 passed, 28 opt-in ignores (six of them live), formatting,
strict Clippy, release build and the Windows GNU all-targets check clean. Hosted quality gates were
dispatched on `a6a8ad9`.

## 2026-12-12 — TR.3 asks about the command, not just the dispatcher

Continued from `5e08a50` on `development/saturday-workspace-followup`. Every app in the suite
publishes a dispatcher that runs *any* command by id (`command_run`, `execute`,
`execute_command`, `run_command`, `batch`, `call_app`) and a catalogue of them under a different
tool name per app. Approving the dispatcher and approving what it runs were two decisions, and
only the first was being asked.

**What a call now carries.** The shape is read from the published schema (`DispatchShape`) — one
required member naming the operation plus optional parameters, or an array of them — and only on a
tool whose own name says it dispatches, because `doc_open` has one required string too and a path
must never be read as a command id. The commands a call would run are resolved from its arguments,
the app's own list is parsed when this answer read one (`CommandCatalogue`, bounded and
fingerprinted), and all three travel to the broker together (`NestedCall`).

**What the owner and the app see.** The question names the command and the app's label for it, and
says the list is checked again just before the call; a command the app does not publish or marks
unavailable is refused before the transport; an unresolvable dispatcher call is refused rather than
guessed at; the audit records the ids. Immediately before dispatch the transport reads the app's
command list again on the same session and refuses a command that vanished or was disabled — the
version-bound rule, one level down.

**Test-first, honestly.** The dispatcher fixture tests failed twice against my first draft, and both
were real: the app's list was not bound (wrong guard), and a description was answered from the wrong
queue entry, so the re-check saw the wrong tool. The fixture peer now describes and answers per app
tool, which is also what the real gateway does.

**Live evidence.** GridCraft's real catalogue was read, `file.new` and `file.save` ran through
`execute_command`, and the workbook (3,978 bytes) is in the configured output root; an invented
`sheet.deleteEverything` was refused before any request. PdfCraft extraction and real OCR still pass,
the OCR text verified by poppler rather than by the app that wrote it.

**Honest gaps.** The catalogue carries parameter *prose*, not schemas, so the id and availability are
checked and the parameters are not. A call whose list was never read still asks — and says the
command is unchecked. The check catches invented or renamed commands against app data; it does not
make a hostile app's list trustworthy and does not classify an unknown command's effect. Nothing ran
on Windows.

Local gates: workspace 3,686 passed, all-targets 3,663 passed, 26 opt-in ignores (four live),
formatting, strict Clippy, release build and the Windows GNU all-targets check clean.

**Next.** TR.3's remaining acceptance: a reviewed loop for the *other* failure modes the suite
offers (an app that will not start — WordCraft without both automation roots answers "the app closed
its MCP connection", which the user should read as a configuration problem), per-parameter checks
where an app publishes a real schema for a command, and the missing-application offer that ends the
increment.

## 2026-12-12 — TR.3 meets the real Craft suite, and one connection per call turns out to be fatal

Continued from `ad3d544` on `development/saturday-workspace-followup`. The previous slice was
proved against a shell fixture. This one runs the installed suite on this machine, and the first
run found a defect nothing simulated could have shown.

**The defect.** The chat transport opened one MCP connection per tool call. For a server that
answers from its arguments, that is invisible; for these applications it is fatal, because they
return a document id from one call and act on that document in the next. Measured through the real
gateway: `doc_open` on one connection returns document 1, and `doc_list` on the next returns
`{"documents": []}`. Open → read → OCR → save could never have worked. The transport now keeps
**one session per server for one answer** — created per answer, so the app's server is stopped when
the answer ends — refreshes the live tool list on a reused session (`McpClient::refresh_tools`, so
the definition check stays about the server's *current* definitions), drops a session whose call
failed, and starts a new one when the configuration changed.

**What the owner's machine was allowed to do, and what it was not.** The whole suite is reached
through a temporary app list (`CRAFT_MCP_DIR`), with automation roots inside a temporary directory,
so the Launcher's AI-agent switch and the owner's app state are untouched — that switch is the
person's consent and not RCommander's to flip. The app's own confinement was exercised rather than
assumed: a path outside the configured roots answers `automation path rejected: outside the read
root`.

**Real acceptance, opt-in.** `craft_live_tests.rs` drives RCommander's own discovery, review,
approval, broker and transport against the real gateway and PdfCraft:

```sh
RCOMMANDER_LIVE_CRAFT=1 cargo test --locked -p rcommander --lib craft_live -- --ignored --nocapture
```

A real text PDF (made by WordCraft) is opened and read (51 characters, four questions, the audit
carries `Craft nested target`). A real image-only PDF — rasterised with Ghostscript, with `pdftotext`
confirming there is no text layer — is OCRed by PdfCraft, saved, and the text layer is then read out
of the saved file **by poppler, not by the app that wrote it**. Two refusals are exercised live: a
nested call nobody described, and arguments that contradict the reviewed schema; both stop before
the app sees anything.

**What the real tools taught the next step.** Every suite app publishes a generic command dispatcher
beside its typed tools (`pdfcraft/command_run` with id field `id`; `wordcraft/execute`,
`gridcraft/execute_command`, `deckcraft/run_command` with `command`; `deckcraft/batch`;
`deckcraft/call_app` with `method`), and each publishes its catalogue under a different tool name
(`command_list`, `list_commands`). PdfCraft alone has 217 tools, and the gateway's search returns at
most 50 per query. So "validate each nested operation" has to be shape-based plus a reviewed
catalogue — the catalogues are in hand as `{id, label, menu, params (prose), enabled}`.

**Honest limits.** A session lasts one answer, not one chat session: a document opened in one
message is not open in the next, and the model must open it again from the path the transcript
still holds. The live tests need the installed suite, WordCraft for the text PDF, Ghostscript and
poppler for the rasterise-and-verify step; each skips with its reason. Nothing ran on Windows.

Local gates: workspace 3,670 passed, 0 failed, 25 ignored (the three live tests are opt-in);
formatting and strict Clippy clean.

**Next.** TR.3's per-operation validation: recognize a generic dispatcher from its published schema,
resolve the commands a call would run, require a reviewed catalogue for the app, and refuse an
unknown or disabled command before dispatch — then re-check that catalogue on the live session
immediately before the call, the same version-bound rule the definition already follows.

## 2026-12-12 — TR.3 runs one Craft app tool, bound to the definition that was reviewed

Continued from `39c9ebf` on `development/saturday-workspace-followup`. The gateway's
generic dispatcher `craft_call_tool` now runs, and the sentence worth remembering is:
**the gateway dispatches by name, so the definition has to travel with the call.**

Reviewed upstream at `145a4f1c9c6b`, `Hub::call_tool` checks that the app still
publishes a tool *by name* and then runs it. An app that restarts between a description
and a call can therefore answer with a different definition than the one a model — or a
person — saw. Approving the gateway is not approving what it runs.

**What carries the definition.** A successful `craft_describe_tool` in the same answer is
reviewed by this application (`craft::NestedTarget::review`): shape-checked, bounded to
16 KiB, fingerprinted with the catalogue's own hash, danger estimated from the name and
schema rather than from the app's own description. The review lives in the tool loop for
that answer only, at most eight of them. A dispatcher call reaches the broker with that
review attached; without it, or if it names a different app tool, the call is denied
before a request is made.

**What the owner sees.** One question per nested call, never a standing answer: the
catalogue refuses `allow` for the dispatcher and a read-only server trust still denies
it. The question names the app, the tool and what the app's definition looks like
(destructive, mutating, or "nothing says what it does"), and says the answer covers that
call only. The localized explanation names the same app/tool; the audit line records
`Craft nested target <hash of app/tool@revision>` so a later "was this approved?" does
not depend on the arguments.

**What the transport does.** Validates the app's arguments against the reviewed schema,
opens one connection, asks the gateway to describe that tool again *on the same
connection*, refuses with `StaleNestedDefinition` unless the fingerprint is identical,
then sends `{app, tool, arguments}` from the reviewed definition. The model contributes
only the argument object. A `timeoutSeconds` member is refused rather than forwarded: the
upstream description says a call that passes a timeout stops the app's server and loses
unsaved work.

**Honest gaps.** The protocol has no revision, so the re-check narrows the race to two
consecutive requests of one client session; it cannot remove it, and nothing here claims
it does. A generic command tool (`run_command`-style) is estimated as destructive and
asks, but its inner command is not validated per operation — the plan's "validate each
nested operation" is the next piece of TR.3. No live gateway with a real app was
exercised, and the Windows path is a cross-check only.

**Test-first.** With the review type in place but the decision unwired, five of six new
broker tests failed (denied instead of asking, a standing `allow` still ran it, the wrong
sandbox reason, no timeout refusal, no audit scope). The stdio fixture reproduces the
rest without a real app: its peer answers `craft_describe_tool` from a queue, so the
model's description and the transport's re-check can disagree on one gateway.

**What a person sees in settings**, now checked by the UI harness rather than a desktop
session: a catalogue that marked all three gateway tools read-only and allowed, on a
trusted server, renders the dispatcher as *ask* with no *allow* control, and the Craft
credit beside the tools.

Local gates: workspace 3,669 passed, all-targets 3,646 passed, 22 opt-in ignores,
formatting, strict Clippy, release build and the Windows GNU all-targets check clean.

Hosted verification passed on `e216113`
([run 49032270878](https://github.com/afrowaveltd/RCommander/actions/runs/49032270878)):
Linux workspace, the Windows authentication guard and the Windows test build all
succeeded, and the optional SFTP and snapshot jobs were skipped by design.

**Next.** TR.3's remaining acceptance: per-operation validation of a generic command tool
(the app's own command catalogue, not just the tool's danger estimate), then a live
opt-in Craft app for a real describe→review→call, and resource confinement for paths a
nested tool names. The interactive SSH trust and keyboard-interactive items of STAB.2
remain the other open thread.

See the [nested execution verification record](ImplementationStatus.md#2026-12-12--tr3-nested-craft-execution-bound-to-a-reviewed-definition-partial).

## 2026-12-12 — TR.3 approves a Craft tool lookup for one app

Continued from `7455859` on `development/saturday-workspace-followup`.
In agent chat, asking Craft for a live tool or its definition can start an
app server. The broker now requires the app ID and a fresh approval for that
lookup. The existing MCP settings, capability catalogue and approval dialog
show the effective decision even when a profile previously saved an
allowance. A local stdio peer records one call after approval and zero calls
for two later requests on that same gateway.

**Next.** Bind the reviewed nested schema through dispatch before enabling
`craft_call_tool`. The current gateway validates presence by name after
restart. Continue with a version-bound call path and existing resource and
execution policy, then test refusal for an app or schema change on the same
gateway. See the [Craft lookup verification record](ImplementationStatus.md#2026-12-12--tr3-craft-lookup-approval-partial).

## 2026-12-12 — TR.3 begins with a PDF OCR offer

Resumed from DeepSeek's `8a74702` on
`development/saturday-workspace-followup`. In F3 PDF Text, **OCR options**
appears for a page without a text layer on x86-64 Linux and Windows.
**Not now** dismisses it. The offer links directly to the PdfCraft project
and its reviewed v0.23.2 release, with credit to the ArtCraft Team. Its data
comes from the same headless record used in approved document reads and
`find_capabilities({"goal":"pdf.ocr"})`.

The chosen first step is manual desktop acquisition. PdfCraft's published
OCR and packages were reviewed at this version. Running it, installing it
and handing it a document require separate user actions. The tests exercise
real local Poppler and capture egui's URL requests without opening a browser.
See the [TR.3 verification record](ImplementationStatus.md#2026-12-12--tr3-manual-pdf-ocr-offer-partial).

The release build also exercised F3 with a single image-only PDF in a
temporary Xvfb session. The Windows GNU all-targets gate caught the
`provider_recovery` fixture's Unix-only permissions import. That fixture now
uses the native test executable as its child, and the hosted Windows gate
includes the 13 recovery scenarios.

The offer is in `7d14b6f` and the test portability repair is in `a5fc1cb`.
The Linux workspace, native Windows job and Windows test build passed on
`a5fc1cb`. All 13 recovery scenarios passed natively on Windows. The
optional live SFTP and UI snapshot jobs were skipped.
[Hosted evidence](https://github.com/afrowaveltd/RCommander/actions/runs/49020617227)

**Next in TR.3.** At upstream revision `145a4f1c9c6b`, a nested tool lookup can
start an app server. Searching without an app can start multiple servers.
Treat discovery as its actual effect when mapping it to the broker.
The gateway accepts a nested app, tool, arguments and timeout. If the app
restarts between lookup and dispatch, the gateway checks tool presence by name
and may see a changed definition. The per-operation route needs a way to
bind the verified nested definition through dispatch. Exercise both stale
definition refusal and separate approval and denial in the same gateway.
[Gateway implementation](https://github.com/storytold/craft-ai-integrations/blob/145a4f1c9c6bdee4dc08fea5b7f8396ca11940f3/crates/app/ai-mcp/src/apps/mod.rs)
[Gateway tool definitions](https://github.com/storytold/craft-ai-integrations/blob/145a4f1c9c6bdee4dc08fea5b7f8396ca11940f3/crates/app/ai-mcp/src/apps/tools.rs)

The SFTP interaction work in STAB.2 remains open separately.

## 2026-12-12 — execution, so a task can actually test what it changed

Continued on `development/saturday-workspace-followup` from `45856d0`. TR.2's
last named piece: a task may run the project's own build or test command, with
execution as an effect of its own.

**What is run, and why only that.** The command list comes from the project's
own manifests, detected by the host: `Cargo.toml`, `Makefile`, `package.json`,
`pyproject.toml` or `go.mod` at the scope root contribute fixed entries from a
closed table. A model names an identity (`cargo-test`), never a program line, so
no argument is invented at call time; no shell is involved; the working
directory is the scope root. Output is bounded to 8 KiB per stream and the run
is stopped at its deadline. A project that declares nothing gets **no runner at
all** rather than one that can only say "nothing here".

**Why it is a separate decision.** The tool declares `Operation::Execute`, which
is the operation the profile ceiling and the owner's approval gate — so a
sandbox profile is refused before anything is spawned, and granting a folder for
reading and writing does not grant execution. The tool is offered as
`Destructive`, and it declares the exact command line into the question and the
audit.

**The defect this slice found in its own first draft.** The original reader took
one read up to the cap and dropped the pipe. A program that prints more than the
cap then blocks on a full pipe and waits for a deadline it never caused — the
suite went from 1 s to 30 s because of exactly that. The reader now drains fully
while keeping only the capped prefix, and collection uses a deadline instead of
joining, so a killed program whose grandchild still holds the pipe cannot hang
the call. Worth remembering: bounds on what you *keep* and bounds on what you
*read* are different things.

[Evidence](ImplementationStatus.md#2026-12-12--tr2-execution-is-its-own-effect-partial)

**What is honestly still open.** No run of a real third-party project's suite is
recorded: the acceptance test uses a reviewed fixture command on Unix, and the
engine tests use `sh`. Creation, deletion and renaming stay outside the scope.
The command table is six conventional entries, so a project whose toolchain is
not listed has no runner — that is a limit, not a bug, and the next slice would
widen it with a reviewed acquisition path (TR.3) rather than a free-text command.
The Windows execution path is unverified.

Local gates: workspace 3,643 passed, all-targets 3,620 passed, 21 opt-in
ignores, formatting and strict Clippy clean, release build and Windows GNU
cross-check exit 0.

Hosted verification passed on `c3c0001`,
[run 49013407791](https://github.com/afrowaveltd/RCommander/actions/runs/49013407791):
Linux workspace, the Windows authentication guard and the Windows test build all
succeeded, with the optional jobs skipped by design. The Windows build compiling
and testing the new `std::process` code is the closest thing to a Windows
execution check that exists; running a command there is still unverified.

**Next.** TR.2 is now complete against its own exit gate except for real-project
and Windows acceptance. TR.3 (capability acquisition and Craft) is the next
increment in the plan's order; STAB.2's interactive trust and
keyboard-interactive items remain the other open thread.

## 2026-12-12 — TR.2's vertical: one folder, one decision, no per-edit prompts

Continued on `development/saturday-workspace-followup` from `e621c59`. The
headless operations from the previous commit are now reachable by a model, and
the owner's side of TR.2 exists.

**What the owner does.** *Let the assistant work in this folder* in the file
panel's agent menu. That is the single decision: a `ProjectScope` is built from
the folder the panel shows and a *task* grant — read, create, write, rooted at
that folder — is recorded, instead of the any-root session approval the
ordinary approval dialog leaves behind. The transcript says plainly what was
allowed and, in the same breath, what was not: no programs, no deletion, no
network. *Take the project back* revokes it; a restart does not inherit it.

**What the model gets.** Four tools — `find_project_files`, `search_project`,
`read_project_lines`, `apply_project_patch` — offered only while a scope
exists, each confined to the scope's canonical roots, each still passing the
same policy, question and audit path as any other tool. The patch tool is
offered as `Mutating`, not as a read, and a patch carries the exact file it
will write.

**The design decision worth handing over.** Authorising a scoped patch needed
one small extension to the existing broker: a transport may now *declare* the
effect of a call (`DeclaredEffect` — operation plus canonical resource), so the
policy checks the grant that covers the path the tool names. A call that
declares nothing keeps the previous danger-based mapping, which is what keeps
MCP tools behaving exactly as before.

**And the defect that decision exposed.** The shared `Arc<dyn ToolTransport>`
forwarding impl forwarded only `call`, `prepare` and `prepare_controlled`. Every
declaration therefore resolved to the trait's default — `None` — for every call
the application made: the feature was completely inert while the tools' own
unit tests passed against the inner transport. Only the application test, which
went through the real round, noticed. The impl now forwards `declared_effect`,
and `a_shared_transport_forwards_a_declared_effect` pins it. This is the general
lesson: a forwarding impl is a list you have to maintain, and adding a trait
method is not done when it compiles.

[Evidence](ImplementationStatus.md#2026-12-12--tr2-the-developer-vertical-reaches-the-model-partial)

**What is honestly not done.** Execution stays out: there is no scoped
build/test tool yet, so "tested" in the exit gate is not met and no test run
happened inside a project. Creation, deletion and renaming are outside the
scope by design. No real model drove the loop — the replies are scripted — and
the menu, the scope lifetime and the tools are unverified on native Windows.

Local gates: workspace 3,635 passed, all-targets 3,612 passed, 21 opt-in
ignores, formatting and strict Clippy clean, release build and Windows GNU
cross-check exit 0.

Hosted verification passed on `a42bc95`,
[run 48994845947](https://github.com/afrowaveltd/RCommander/actions/runs/48994845947):
Linux workspace, the Windows authentication guard and the Windows test build all
succeeded; the optional live-SFTP and UI-snapshot jobs were skipped by design.

**Next.** Either the execution effect (a scoped, named-toolchain build/test
tool, so the exit gate's "tested" becomes real), or TR.3's capability
acquisition, or the interactive-trust and keyboard-interactive items STAB.2
still lists. Execution is the one that finishes TR.2 rather than starting
another slice.

## 2026-12-12 — TR.2 begins: the developer operations, bounded and headless

Continued on `development/saturday-workspace-followup` from `63a9163`, whose
hosted gates had passed. TR.2 is the next increment in the plan's order: the
native developer toolkit, whose exit gate is "a synthetic project located, read,
patched, diffed and tested with unrelated files unchanged; execution as its own
effect".

**This commit is the headless half.** `rc_core::developer` provides
`ProjectScope` (canonical roots and an identity, nothing that could authorize
anything), `find_files`, `search_content`, `read_lines` with the whole file's
revision, and `apply_patch` — anchored edits that must match exactly once, a
revision the caller must name back, and a write through the existing
`Transaction` so a verified backup exists before publication. Thirteen tests
cover confinement (traversal, absolute paths, symlinks), bounded search and
read, CRLF and BOM reporting, a real edit that leaves the project otherwise
untouched, a stale revision refused without writing, missing and ambiguous
anchors refused whole, a no-op edit, the edit ceiling, and an unsupported
encoding left byte for byte as it was.

[Evidence](ImplementationStatus.md#2026-12-12--tr2-the-developer-operations-exist-and-are-bounded-partial)

**Two design decisions worth handing over.**

* *Confinement and authorization are different objects.* A `ProjectScope` has no
  operations, trust or approval field, so nobody can mistake holding a scope for
  holding permission. Every call still goes through the policy and the broker,
  which is also what keeps a second permission engine from growing here.
* *Reading legacy text and writing it are not the same permission.* The reader
  decodes cp1250 and says which encoding it found; `apply_patch` refuses
  anything but UTF-8 (preserving a BOM) rather than risk re-encoding a file it
  cannot round-trip. That asymmetry is deliberate and tested.

**What the tests caught.** Three real defects, fixed in the implementation
rather than the tests: a relative path resolved against the process working
directory instead of the scope; the text gate rejecting legacy-encoded files
the reader decodes fine; and an over-narrow encoding assertion that pinned one
of two equally plausible detector answers.

**And what the hosted run caught.** The Linux job failed on
`tests/intelligent_search.rs::cancelling_a_search_delivers_no_further_results`
— a race that has nothing to do with this slice. That test asserted a cancelled
search delivers *nothing*, which is not what the application does: pressing
Stop keeps the results already found and says why it stopped, and the unit test
`a_cancelled_search_stops_quickly` has pinned "at most the fixture's files" all
along. On the runner the walk finished before `cancel()` landed. The
integration test now asserts the contract that actually exists — the walk ends,
nothing is invented, no result arrives twice, and everything stays inside the
searched tree — and passed twelve consecutive runs. No product behaviour was
changed to make a test green.

**Not done, and not to be implied.** No model can reach these operations yet.
The vertical needs: a host decision that creates a scope (an owner command and
its approval), the four native tools, the task-scoped grant that covers one
named root and its read/create/write operations with execution separate, and
the acceptance run the exit gate describes. Until those exist, TR.2 is a
tested contract, not a working developer tool.

Local gates at this revision: workspace 3,621 passed, all-targets 3,598
passed, 21 opt-in ignores, formatting and strict Clippy clean, release build
and Windows GNU cross-check exit 0.

Hosted verification passed on `04ef4dc`,
[run 48981360967](https://github.com/afrowaveltd/RCommander/actions/runs/48981360967):
Linux workspace, the Windows authentication guard and the Windows test build
all succeeded, optional jobs skipped by design. The first dispatch on
`f32312d` failed in the Linux job on the unrelated search test fixed in
`04ef4dc` and was superseded, not counted.

## 2026-12-12 — TR.1: a model can find a tool without carrying every schema

Continued the approved sequence on `development/saturday-workspace-followup`
from `5c9e069`, which the hosted gates had just verified. UX.3d document
extraction is at a coherent stopping point, so the next increment in the
plan's own ordering is TR.1 — compact capability discovery — because TR.2,
TR.3 and TR.4 all need something to discover their capabilities through.

**The gap was real, not theoretical.** `chat_tools()` stopped at 32 offered
tools. Past that, a configured tool did not exist for the model and nothing
on the machine could name it; the comment above the constant even said the
list "is capped", without saying what the cap cost.

**What a slice of TR.1 now does.** `rc_core::capabilities` is a deterministic
index over the catalogue the application already remembers — its own tools and
the MCP catalogue — keeping readiness (`ready`/`unverified`/`unreachable`)
apart from authorization (`allow`/`ask`/`deny`), ranking an exact identity
first and then word matches, breaking ties by identity so a retried search
cannot answer differently, and bounding every payload in one place: 20
candidates, 160-character summaries, a 16 KiB schema ceiling refused rather
than truncated, and a cursor from another catalogue refused rather than
answered wrong. `rc_runtime::native` exposes it as `find_capabilities` and
`describe_capability`; the model asks, gets short candidates, asks again for
one exact definition, and that definition joins the next round.

[Evidence and measurements](ImplementationStatus.md#2026-12-12--tr1-compact-capability-discovery-partial)

**Three decisions worth handing over.**

* *Discovery is offered only when something is hidden.* My first version
  offered the pair always. An existing test —
  `generation_preferences_reach_both_workers_and_reserve_the_real_output` —
  failed, because ~1.5 KB of extra schemas pushed a 520-token working context
  over its budget. That failure was the point of the whole exercise in
  miniature: the test is right, and the rule is now "offer discovery when a
  tool past the limit or an unavailable definition exists, otherwise pay
  nothing". An installation whose tools all fit behaves exactly as before.
* *The index decides what is offered, not the tool result.* The describe
  result is data in a data block; `bind_described` re-asks the round's own
  index for the exact revision, the owner's answer and readiness. A transport
  that invents a tool, a description of a denied tool, and a definition that
  changed under the answer all add nothing. `withdraw_external_tools` narrows
  the index as well as the offered list, so a privacy turn cannot be undone
  through discovery.
* *The limit that made the search necessary must not refuse what it found.*
  Bindings get `MAX_BOUND_TOOLS = 4` on top of the offer limit. Without it the
  first end-to-end test failed exactly as designed: the describe call arrived
  at a full list and was dropped.

**Tests first, and what went red.** The index was written against 17 tests,
13 of which failed against a stub (empty pages, unknown binding). The
end-to-end case was then added on the existing isolated stdio peer: forty
tools, eleven unofferable, then find → describe → call, with the peer's own
request log ending in `tools/call`. That call was unreachable before this
slice.

Local gates at this revision: workspace 3,608 passed, all-targets 3,585
passed, 21 opt-in ignores in each, formatting and strict Clippy clean, release
build and Windows GNU cross-check exit 0.

Hosted gates passed on the final tip `63a9163`,
[run 48968520368](https://github.com/afrowaveltd/RCommander/actions/runs/48968520368):
Linux workspace, the Windows authentication guard and the Windows test build
all succeeded, with the optional live-SFTP and UI-snapshot jobs skipped by
design. Two earlier dispatches on `ddb6471` and `7148ad2` were cancelled by the
workflow's own concurrency group, so they prove nothing and are not cited.

**Honest gaps.** No live model or paid inference: the "model" is a scripted
reply sequence. Ranking was exercised on synthetic catalogues and the recorded
fixtures, not against a real installation's naming. Category browsing is
covered — a search with no words lists the families the catalogue has, and one
that matches nothing names them — but the fuller capability record the design
note sketches (modalities, effects, artifact outputs) and any readiness evidence
a server gives after a failed discovery are still open in TR.1.

**Next.** Finish TR.1's small remainders if useful, then TR.2 (the native
developer toolkit: bounded find/read/diff and a revision-checked patch) with
its task-scoped authorization, which is where the plan puts the next
dependency-ready slice.

## 2026-12-12 — STAB.4 F3 Office and OpenDocument preview

F3 now displays native Office and OpenDocument text in its own sections,
sheet ranges and slides. PDF text uses the same preview worker. The new
headless fixtures cover preview navigation and refresh, ODS source mode,
malformed ODS with Hex access and the PDF text toggle. The Linux release
application showed real Writer, Calc and Impress files under Xvfb.
[Verification results](ImplementationStatus.md#2026-12-12--stab4-f3-displays-office-and-opendocument-text-partial)

Both workspace test suites, formatting, strict Clippy, release build and
Windows GNU cross-check passed. The native Windows workflow now includes
the three Office preview fixtures. Optional OCR, native Windows PDF
runtime acceptance and live inference remain separate.

## 2026-12-12 — STAB.4 workspace document analysis and restart

The read-only workspace reader now uses PDF, OOXML and OpenDocument units
through the existing broker. Its journal confirms only ranges tied to the
copy revision. Recovery restores a confirmed position after checking the
full digest, and mixed analysis shows per-source units. The earlier byte
journal still serves text-only workspaces and edit proposals.

Local verification on Linux passed 3,563 workspace tests and 3,540
all-targets tests, with 21 opt-in ignores in each suite. New local and
loopback tests check pause, stop, restart, changed copies and approved
disclosure. [Verification and open acceptance](ImplementationStatus.md#2026-12-12--stab4-workspace-analysis-resumes-in-document-units-partial)

Next in STAB.4, connect F3 Office text to the same document service. Optional
OCR and native Windows PDF acceptance remain open.

## 2026-12-12 — STAB.4 document units in the workspace journal

The existing journal can validate and inspect version 2 records using document
units, alongside version 1 byte records. Mixed records summarize sources and
preserve each source's own report ranges. The five journal and inspection
fixtures, local workspace test suites, release build and Windows GNU
cross-check passed.
[Implementation status](ImplementationStatus.md#2026-12-12--stab4-workspace-journal-distinguishes-document-units-partial)

Next, connect the progressive worker's existing document ranges to the journal
before dispatch and after a confirmed response. Restore the next unit only
after comparing the working copy's full revision. Protect the text-only edit
workflow and keep its existing journal format.

## 2026-12-12 — STAB.4-t5 OpenDocument originals

Continued the approved Office sequence on
`development/saturday-workspace-followup` from `3594080`. Selected ODT, ODS
and ODP originals now reach the same progressive reader as PDF and OOXML.
The native extractor uses heading sections, sheet ranges with cached values
and formula source, and slides. It shares the existing source revision,
document locations, and cancellation and disclosure paths.

The five new viewer tests cover alternate prefixes, heading and slide order,
sparse and repeated rows and cells, encryption, malformed XML, input limits
and pinned revision. The application test checks all three formats through
original selection and mock inference. Real Writer, Calc, Impress and
password-protected Writer files produced locally with LibreOffice 26.8.3.1
passed direct checks through the public extraction API.
[Commands, test counts and limitations](ImplementationStatus.md#2026-12-12--stab4-t5-opendocument-analysis-partial-stab4)

The implementation commit is `2d5f53a2baee8a0d6c6fb34f944a076ebca79a58`.
Local gates passed on Linux, including the release build and the Windows GNU
cross-check. The [hosted run](https://github.com/afrowaveltd/RCommander/actions/runs/48958618106)
passed on that commit. Hosted Windows exercised the OpenDocument chat fixture
with mock inference, and produced the test build.

The next implementation step is document-aware workspace journal persistence
using the current revision and unit contracts. F3 Office text, optional OCR
and native Windows PDF acceptance remain open.

## 2026-12-11 — a racy copy-collision test, and two findings it exposed

The hosted Linux job on `506689d` failed in the plain file manager's collision
test, which nothing in this session touched. It is a race in the test: it polled
the background copy once and read an empty transfer list as a silent overwrite.
It now waits for the operation to settle and asserts the outcome instead — the
destination untouched and the collision surfaced. Nothing was weakened.
[Implementation status](ImplementationStatus.md#2026-12-11--a-racy-copy-collision-test-made-deterministic)

Two findings that belong to the owner, recorded rather than changed:
`model::Dialog::Overwrite` has **no producer anywhere in the application**, so
`ask_overwrite` cannot mean "ask per file" today; and the two copy entry points
disagree — `run_transfer` maps `ask_overwrite` to `OverwriteMode::Skip` while the
background `start_transfer` ignores it. Both are in the file manager, not in
STAB.4, and both are decisions rather than obvious repairs.

## 2026-12-11 — STAB.4 a presentation is analysed slide by slide

Slice t4 of the Office plan. A selected `.pptx` is now read natively and
analysed in slides, in the presentation's own order — the members are listed by
the presentation part and resolved through its relationships, so `slide2.xml`
may well be the fifth slide. `rc_viewer::PptxText` reads each slide's shapes
with every paragraph as a line, and `SourceUnit::Slides` joined the schedule with
its nouns and its own sentence for a slide with no text, in all three languages.
[Implementation status](ImplementationStatus.md#2026-12-11--stab4-a-presentation-is-analysed-slide-by-slide-partial)

Local gates at this revision: workspace tests 3,547 passed with 21 opt-in
ignores, all-targets 3,524, formatting and strict Clippy clean, release build and
the Windows GNU cross-check both exit 0.

Next: t5 — the OpenDocument family, which is the last format family this build
still refuses. Then the remaining STAB.4 items (workspace page/section
persistence, OCR, native Windows PDF acceptance), and then STAB.5's registered
tools and STAB.6 attribution.

One shared limitation is worth handing over explicitly: the three OOXML readers
match the element names their producing applications write (`w:p`, `p:sp`,
`r:id`), not local names, so a file that binds the same namespaces to different
prefixes would not be read. It is recorded in the design note with the red-first
way to fix it.

## 2026-12-11 — STAB.4 a workbook is analysed in its own sheet ranges

Slice t3 of the Office plan. A selected `.xlsx` is now read natively and analysed
in sheet ranges — a rectangle of rows of one sheet, named the way a spreadsheet
names it — with the values' columns preserved so a row still lines up with its
header. `rc_viewer::XlsxText` reads the workbook part, its relationships, the
shared-string table and every worksheet through the same private working copy and
the same bounds as the Word reader; `SourceUnit::SheetRanges` joined the schedule
with its own nouns and its own sentence for an empty unit, in all three languages.
[Implementation status](ImplementationStatus.md#2026-12-11--stab4-a-workbook-is-analysed-in-its-own-sheet-ranges-partial)

Local gates at this revision: workspace tests 3,542 passed with 21 opt-in
ignores, all-targets 3,519, formatting and strict Clippy clean, release build and
the Windows GNU cross-check both exit 0.

Next: t4 (PPTX, which needs the `Slides` unit) and t5 (ODT/ODS/ODP), then the
remaining STAB.4 items — workspace page/section persistence, OCR, native Windows
PDF acceptance — and then STAB.5's registered tools and STAB.6 attribution.

## 2026-12-11 — Shift handoff: three STAB.4 slices, hosted gates green

The branch `development/saturday-workspace-followup` is clean and synchronized
with GitHub at `7312369`. Three verified slices were added in this session on
top of the two verification slices below:

* `4f699f9` — the progressive schedule counts the document's own unit (pages,
  sections), with every generated sentence built from it; page output unchanged.
* `3940b18` — Word documents are read natively as sections and analysed in them,
  and the model-facing tool became `read_document_units` because its old
  contract described every document in pages.
* `7312369` — an empty Word document is not reported as a scan, so OCR is only
  ever offered for a PDF.

**Hosted gates passed on the final tip `7312369`**: Linux workspace, the Windows
authentication guard (all 13 steps) and the Windows test build, with the optional
live-SFTP and UI-snapshot jobs skipped by design.
[Run](https://github.com/afrowaveltd/RCommander/actions/runs/48887122906)

**Local gates at the same revision.** Workspace tests 3,534 passed with 21
opt-in ignores; all-targets 3,510 passed; `cargo fmt --all --check`, strict
Clippy, the release build and the Windows GNU cross-check all exit 0.

**What is honestly not verified.** No real Word document was read: the fixtures
are synthetic containers written by the tests, so tracked changes, footnotes,
comments, numbered lists, hyperlinks, embedded objects and style ids that are not
`Heading1`…`Heading9` are untested and possibly unread. No spreadsheet,
presentation or OpenDocument format is read yet, the document viewer's text mode
is still PDF-only, the workspace still refuses document copies, and native
Windows PDF acceptance remains unverified even though the Windows job is green
(it builds and tests, it does not exercise a real PDF on a Windows desktop).

**Next, in the documented order.** `Docs/OfficeExtractionDesign-2026-12-11.md`
slices t3 (XLSX, with the `SheetRanges` unit), t4 (PPTX, with `Slides`) and t5
(ODT/ODS/ODP) — each through the same `Source::pin` and `Document` door, each
adding its unit to `SourceUnit` only when something can emit it. After that the
remaining STAB.4 items (workspace page/section persistence, OCR, native Windows
PDF acceptance), then STAB.5's registered tools and STAB.6 attribution.

## 2026-12-11 — STAB.4 a Word document is analysed in its own sections

Continued the Office plan with its second half. A selected `.docx` is now read
natively — no external program, no page it does not have — and analysed in the
sections its headings open. `rc_viewer::DocxText` reads `word/document.xml`
from the private working copy the PDF reader also uses, so its revision is the
digest of the bytes it parsed; `rc_viewer::Document` is the one door the
application opens documents through and it reports each document's unit.

The model-facing tool changed with the unit: `read_document_pages` became
`read_document_units`, with `first_unit`/`last_unit`, a `unit` and `format` in
every result and a `name` carrying a section's heading. Its fingerprint moved,
so a stored approval of the old schema does not authorise the new one.
[Implementation status](ImplementationStatus.md#2026-12-11--stab4-a-word-document-is-analysed-in-its-own-sections-partial)

`rc-viewer` gained `zip` and `quick-xml` (both already in the lock), so its
declared minimum rose to **1.89**; [toolchain-msrv.md](Docs/toolchain-msrv.md)
records the measurement and why a separate crate was not preferred.

Local gates at this revision: workspace tests 3,533 passed with 21 opt-in
ignores, all-targets 3,510, formatting and strict Clippy clean, release build
and the Windows GNU cross-check both exit 0.

Next, in the order the design note gives: the XLSX extractor with the
`SheetRanges` unit, then PPTX with `Slides`, then ODF, each through the same
`Source::pin` and `Document` door. After that the remaining STAB.4 items —
page/section-aware workspace persistence, OCR, native Windows PDF acceptance —
and then STAB.5's registered tools and STAB.6 attribution.

## 2026-12-11 — STAB.4 the schedule counts the document's own unit

Continued the plan from the handoff below. The progressive document schedule
now takes the unit the document is divided into, and every sentence it builds —
reading instructions, section labels, coverage lines, the last-unit note, the
missing-text note — is generated from that unit. A word-processing document is
scheduled and worded in sections; nothing produces one yet, which is the next
slice. Pages are byte-identical: their ten schedule tests and the application's
page-analysis tests pass unchanged.

This was the first half of the Office/OpenDocument plan in
[Docs/OfficeExtractionDesign-2026-12-11.md](Docs/OfficeExtractionDesign-2026-12-11.md),
and deliberately the first half: an extractor that emitted sections while the
engine called them pages would report "3 of 12 pages" about a file that has no
pages. [Implementation status](ImplementationStatus.md#2026-12-11--stab4-the-schedule-counts-the-documents-own-unit-partial)

Local gates: workspace tests 3,524 passed with 21 opt-in ignores, all-targets
3,501, formatting and strict Clippy clean. One run of the all-targets suite hit
`model::sessions::tests::lockout_refuses_interactive_and_headless_connection_before_worker_starts`
failing with `Busy` from `rc_core::auth_guard` — a different subsystem, which
passes in isolation and on re-run. It is recorded as an intermittent failure
rather than dismissed, and worth a look by whoever owns the account lock guard.

Next: slice t2 of the design note — the DOCX extractor through `Source::pin`,
which is what finally produces a section-shaped document end to end, and then
XLSX/PPTX and ODF with their own units.

## 2026-12-11 — Shift handoff after two STAB.4 verification slices

The branch `development/saturday-workspace-followup` is clean and synchronized
with GitHub. Two verified implementation slices were added in this session:
`e8d9ebd` makes the PDF extraction read the revision it reports, and
`2853efc` revalidates the evidence behind a new document; the commits after it
add a disappeared-source case, the design note for the Office and OpenDocument
slices, and this handoff. Each implementation commit has its own status entry.
[GitHub checkpoint](https://github.com/afrowaveltd/RCommander/commit/1c93523)

**What changed, in one line each.** Extraction now reads an application-owned
copy of the document it hashed, so page text cannot describe a revision the
extractor did not read. Composing a document now compares every source's
recorded evidence with its source and refuses a changed one by name.
[Extraction status](ImplementationStatus.md#2026-12-11--stab4-extraction-reads-the-revision-it-reports-partial) ·
[Composition status](ImplementationStatus.md#2026-12-11--stab4-create-document-revalidates-its-evidence-partial)

**Local gates at the branch tip.** Workspace tests passed 3,521 with 21 opt-in
ignores; all-targets passed 3,498 with 21 ignores. Formatting, strict Clippy,
the release build and the Windows GNU cross-check all exited 0. The two
implementation commits alone carried 3,517 and 3,520 respectively; the
disappeared-source test is the difference. Both test
suites were green *after* a `cargo clean -p rcommander`: an earlier gate run
was killed mid-build (by me, to stop a mixed-tree run), which left a partially
written rlib and made every rcommander test binary fail to link with
`rust-lld: error: undefined hidden symbol`. That was local artifact damage,
not a source defect — the hosted Linux job had already run the workspace suite
successfully on `663bc55` — and it is recorded here so the next session does
not read a link error as a regression.

**Hosted CI.** The run on `663bc55` (started by the previous session) finished
with the Linux workspace job **passing** — the Poppler dependency fix worked —
and the Windows test build passing; its Windows authentication guard job was
still running when a new dispatch superseded it (7 of 13 steps had passed,
including the Windows guarded-original-range tests). That cancellation was
deliberate: the replacement run re-tests the same Windows steps on a revision
that contains the same code. A run on `1c93523` was superseded in turn by the run on the final code revision
`01a8c2f`, which **passed everything**: Linux workspace, Windows authentication
guard (all 13 steps, including the Windows guarded-original-range and PDF-tool
tests) and the Windows test build, with the optional live SFTP and UI-snapshot
jobs skipped by design. It ran 20:24–20:58 UTC. Everything after `01a8c2f` is
documentation only.
[Superseded run on 663bc55](https://github.com/afrowaveltd/RCommander/actions/runs/48862517739) ·
[Green run on the final code revision](https://github.com/afrowaveltd/RCommander/actions/runs/48868474693)

**Concurrent work on `main`.** `main` moved by one planning-only commit during
this session (`4329586`, "Plan multimodal media capabilities, durable jobs and
dubbing", `ImplementationPlan.md` only). This branch does not touch that file,
so nothing needs reconciling; the merge to `main` stays the owner's decision.

**What is honestly not verified.** The transient-replacement property is proved
against a deterministic substitute of the same length and modification time,
not against a second process racing the extractor — the copy makes the race
irrelevant rather than winning it. No live provider, no owner PDF and no
native Windows run were involved in either slice. Workspace copies of a
document, OCR, the Office and OpenDocument families and the Windows PDF path
remain open, and STAB.4 stays *partial*.

**Next, in the documented order.** The Office/OpenDocument work is planned in
[Docs/OfficeExtractionDesign-2026-12-11.md](Docs/OfficeExtractionDesign-2026-12-11.md):
the first slice there (STAB.4-t1) is deliberately *not* an extractor but the
unit reaching the analysis schedule and the provenance sentence, because a
Word document reported in "pages" would be the same dishonesty the unit field
was added to prevent. Page-aware workspace persistence is the other
independent STAB.4 slice; native Windows PDF acceptance needs a Windows
machine; STAB.5's remaining registered tools and STAB.6 attribution follow.

## 2026-12-11 — STAB.4 Create document revalidates its evidence

The trace the previous handoff asked for reached the *Create document*
workflow and found the composition path asking a workspace-only revalidation,
which answered "verified" for an ordinary selected original without comparing
anything. A document could therefore cite page numbers of a revision the owner
had already replaced, or bytes of a text file that had been rewritten. Two
tests recorded it first: a same-length, same-modification-time PDF rewrite and
a text rewrite both reached the composing provider after their analysis, stopped
only by the unrelated private-evidence gate.

`verify_evidence` now asks the same question of both kinds of source: a
workspace copy through its checkpoint's byte record, an ordinary selected
original through the handle pinned for it — the delivered prefix for a text
file, the whole-document digest for a document. A source that moved refuses the
workflow by name, in a new English, Czech and Arabic message that also names
the remedy; an unchanged source still composes, which the test asserts for a
PDF as well as through the existing text-source composition tests. The status
entry records the evidence and the remaining gaps.
[Implementation status](ImplementationStatus.md#2026-12-11--stab4-create-document-revalidates-its-evidence-partial)

Next in STAB.4: page-aware workspace persistence, native Windows PDF
acceptance and the Office/OpenDocument extractors — each needs its own
evidence before it can be called done. After STAB.4, the remaining STAB.5
work (deterministic search, fetch and extraction as registered tools) and
STAB.6 attribution are the documented order.

## 2026-12-11 — STAB.4 the extraction reads the revision it reports

The GitHub branch `development/saturday-workspace-followup` was clean and
synchronized at `2e03a68` when this slice began; `663bc55` was its
implementation checkpoint. The previous handoff asked for a test of a
temporary replacement around Poppler's read before claiming extracted bytes
are tied to the revision. The test is now there, and it failed first: a
replacement of exactly the same length, given the original modification
time, was read by the extractor and returned under the original revision.

Extraction therefore reads an application-owned copy of the document.
`rc_viewer::snapshot` copies the selected bytes into a private temporary
directory, hashes the copy, and hands that path to `pdfinfo` and
`pdftotext`; `Source::pin` carries the identity, the copy and the selected
file's identity before the copy. The page tool, the direct viewer and the
progressive worker all read through the same `PdfText`, so all three now
have the property that the text they receive belongs to the revision they
report. The status entry records the evidence, the cost (one bounded copy
per open document, one extra read at open) and what was not verified.
[Implementation status](ImplementationStatus.md#2026-12-11--stab4-extraction-reads-the-revision-it-reports-partial)

The trace the previous handoff asked for also covered the *Create document*
workflow, and it found a second gap that this slice did not close: composition
revalidated evidence only for a workspace copy. That is recorded and fixed in
the next entry.

Next: the remaining STAB.4 checks — workspace page-aware persistence, the
native Windows PDF acceptance and the Office/OpenDocument extractors — then
the remaining STAB.5 registered tools and STAB.6 attribution.

## 2026-12-11 — Shift handoff to DeepSeek

The implementation checkpoint is `663bc55904cbcfaf9755b000b5667d9850d4c7f6`
on `development/saturday-workspace-followup`. GitHub contains all three
completed slices. `2f54bd0` adds changed-PDF invalidation and repairs
checkpoint lock release. `4484dde` adds workspace document refusal,
accurate byte coverage, and the Linux PDF test dependency. `663bc55`
adds PDF revision checks at original-analysis inference boundaries.
The branch tip after this entry is a documentation handoff.
[GitHub implementation checkpoint](https://github.com/afrowaveltd/RCommander/commit/663bc55904cbcfaf9755b000b5667d9850d4c7f6)

The local gates at `663bc55` passed. Workspace tests passed 3,510 and
all-targets passed 3,487, with 21 opt-in ignores in each suite. Formatting,
strict Clippy, release build and the Windows GNU cross-check passed.
Quality gates started at 19:50 UTC on `663bc55` and were still in
progress at handoff. The prior run on `2f54bd0` finished with both
Windows jobs passing and Linux failing for missing Poppler. The active
run includes the Linux test dependency fix. Start by reading the
result for the exact implementation revision.
[Active quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/48862517739) ·
[Prior quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/48852736071)

The next STAB.4 work is to test transient PDF replacements around Poppler
and to trace revision validation through the page tool, direct viewer
and **Create document** workflow. Page-aware workspace persistence,
native Windows PDF extraction, OCR, additional formats and live-provider
acceptance are pending. The status entry distinguishes the request-boundary
protection already verified from these remaining checks.
[Implementation status](ImplementationStatus.md#2026-12-11--stab4-checks-pdf-revisions-before-page-dispatch-and-chat-synthesis-partial)

## 2026-12-11 — STAB.4 original PDF checks before inference

The GitHub branch `development/saturday-workspace-followup` was clean and
synchronized at `4484dde` when this slice began. Real Poppler and a
recording backend reproduced a metadata-preserving rewrite reaching a
range request, and a metadata-valid replacement reusing stale findings
in a chat summary. Both now invalidate the PDF and its active findings
before the affected request. The worker reuses the guarded SHA-256 reader
at range and synthesis boundaries. The chat tests also prove the mixed
selection can keep its independent text evidence. [Implementation status](ImplementationStatus.md#2026-12-11--stab4-checks-pdf-revisions-before-page-dispatch-and-chat-synthesis-partial)

The range worker and chat synthesizer share the revision check. The
chat model clears partial synthesis when source evidence is invalidated,
and English and Czech chat help describe the check. [Range worker](crates/rcommander/src/model/chat/progressive.rs) ·
[Chat synthesis](crates/rcommander/src/model/chat/progressive/synthesis.rs) ·
[PDF regressions](crates/rcommander/src/model/chat/tests/document_pages.rs)

All local gates passed, including 3,510 workspace tests and 3,487
all-targets tests. The release build and the Windows GNU cross-check
also passed. The shift handoff above records the hosted run for this
revision. [Hosted run](https://github.com/afrowaveltd/RCommander/actions/runs/48862517739)

Next, review whether the existing page tool and **Create document**
workflow can reuse the same proof at their normal entry points.
Establish a test for a temporary replacement around Poppler's read
before claiming the extracted bytes are tied to the exact original
revision throughout extraction. Workspace page persistence, native
Windows PDF extraction, OCR and additional formats are pending.

## 2026-12-11 — STAB.4 workspace document refusal

The work began at `2f54bd0` on the synchronized GitHub branch
`development/saturday-workspace-followup`. Workspace chat now routes
recognized document copies to the existing unsupported-source event,
including copies that fit in a bounded prompt. The source probe uses
the authorized file handle, and normal text copies retain their analysis,
pause, and continuation behavior. The journal retains the manifest and
records only confirmed text ranges. Workspace progress reflects those
byte totals. Recovery refuses older byte
findings or pending byte ranges for a recognized document. The
[status entry](ImplementationStatus.md#2026-12-11--stab4-workspace-analysis-reports-documents-it-cannot-read-partial)
contains the red and green evidence.

The pinned header reader and document classifier feed the bounded and
progressive workspace flows. The source event and recovery guard carry
the outcome to the chat and journal. The chat tests cover the local,
loopback and recovery paths, and chat help and locale packs describe the
refusal. [Pinned reader](crates/rc-core/src/original_text.rs) ·
[Workspace preparation](crates/rcommander/src/model/chat/workspace.rs) ·
[Checkpoint recovery](crates/rcommander/src/model/chat/workspace_checkpoint.rs) ·
[Chat tests](crates/rcommander/src/model/chat/tests)

All local gates passed, including 3,509 workspace tests and 3,486
all-targets tests. The previous hosted Linux job exposed an undeclared PDF
test prerequisite. The quality job now installs Poppler and records its
version. The shift handoff above records the active run containing this
fix. [Previous hosted run](https://github.com/afrowaveltd/RCommander/actions/runs/48852736071)

`663bc55` followed this checkpoint with tests for metadata-preserving
PDF rewrites and revision checks in the original range and chat
synthesis paths. The shift handoff lists the remaining entry points.

## 2026-12-11 — STAB.4 changed PDF revisions

The GitHub branch `development/saturday-workspace-followup` was clean and
synchronized at `6808e47` when this continuation began. It carried the
progressive PDF reader and the POL.0 documentation through PR #83. No
open PR overlapped this work. The slice uses the existing broker,
extractor and source failure event. The app drops active coverage and
findings when a PDF changes, and compares the SHA-256 revision on
Continue. The change is documented in the English and Czech chat help
and reported in English, Czech and Arabic. The regression and gate
evidence is in [ImplementationStatus.md](ImplementationStatus.md).

The existing workspace checkpoint recovery test also hit its documented
lock failure in both initial workspace runs. The checkpoint store now
releases its OS lock explicitly on drop. A Linux regression verifies
exclusive ownership and immediate release with a duplicate descriptor
still open.

Linux workspace and all-targets suites passed with 3,505 and 3,482 tests
respectively, with 21 opt-in ignores in each. Formatting, strict Clippy,
the release build and the Windows GNU cross-check passed. Hosted
verification and native Windows PDF acceptance have separate gates.

`4484dde` followed this checkpoint with workspace PDF refusal in
the bounded and progressive paths. Its tests cover small and large
PDFs, mixed selections, provider requests and byte journal coverage.
`663bc55` added revision checks at the original-analysis request
boundaries. The shift handoff lists the remaining STAB.4 checks.

## 2026-12-10 — STAB.4 the page schedule reaches the analysis the owner runs

On `development/saturday-workspace-followup` from `35e2b8a`, a PDF selected for *Analyze with AI* is
read by its pages. The previous slice left the page schedule in `rc-runtime` with nothing calling it,
and recorded a live defect: the app handed the PDF to the byte reader, which refuses NUL bytes and
otherwise decodes compressed object syntax. Both halves are now connected. The status entry holds the
evidence and the gaps. [ImplementationStatus.md](ImplementationStatus.md)

**The shape of the change.** A source carries the reader that matches its own bytes — decided once,
when the turn is frozen — and the checkpoint that belongs to that reader: `AnalysisCheckpoint` for
text, `PageCheckpoint` for pages. The pass keeps a single loop, and the two readers meet in one
`Attempt`: only preparing a request and committing its report know which vocabulary is in play. That
is what keeps the retry policy, the length-stop handling, the admission checks and the cancellation
path identical for both, instead of a page reader with weaker guarantees bolted beside a byte reader
that was already tested.

Three things were wrong in ways that only show up when the two are joined:

* **Classification ran on the window thread.** `with_original_readers` offered the document tool by
  opening (and hashing) every PDF at dispatch, and the reader then opened it again. A progressive turn
  never offers its tool list to the model, so for that turn the classification bought nothing; a new
  `with_progressive_readers` keeps containers away from the byte reader without opening them. The one
  open now happens on the worker, once per pass.
* **`PageInput::room_bytes()` is not the room pages may use.** The carried continuity note and page
  tail are spent out of the same room, so a caller choosing pages by it assembles a request that is
  over budget by exactly the notes it forgot — and finds out after the pages were extracted. The
  runtime now offers `available_for_pages()`, pinned by a test that fills it exactly and is refused
  one byte past it.
* **The synthesis and provenance sentences were the last place bytes could survive.** `DraftSource`
  carried `covered_bytes`/`total_bytes` with no unit. It now carries `covered`/`total` and a
  `SourceUnit`, and the two generated sentences read "Coverage: 3 of 12 pages read" and "3 of 12
  pages analysed". A page count printed as "original bytes" is the kind of sentence a reader
  believes, so it could not be left for later.

**What is honest to say about it.** The pages are synthetic, written by a fixture in the test module,
and the model is a recording backend: what is proved is that page text with page labels reaches the
provider and that container bytes never do. A real PDF of the owner's, a scanned document and a paid
inference are all unverified here. A document inside a *workspace* is refused with a reason rather
than read: the workspace journal's coverage field is bytes, and putting page numbers in it would make
a resumed analysis claim coverage it never had. That is the next slice if workspace PDFs are wanted,
along with a typed `SourceChanged` when a document changes between two page ranges (today the
extractor's change is reported as a read error).

A continuation reopens the document, because the opened handle belongs to the worker and does not
survive the turn — and reopening is also the page-count check: a document whose page count moved
invalidates the checkpoint instead of continuing to number pages of a document that no longer exists.
The twenty-page test drives two passes for exactly that reason.

Next, in order: a document that changes *without* changing its page count (the extractor's stamp
catches it, but it surfaces as a read error rather than as the typed `SourceChanged` that would mark
the source unavailable and discard its findings), then the workspace journal's unit or an explicit
refusal surfaced in the analysis flow, then Office extraction through the same `rc_viewer` document
contract, then the remaining STAB.5 work (deterministic search/fetch/extraction as registered tools)
and STAB.6 attribution.

## 2026-12-10 — STAB.5 the documented effort levels and the capacity evidence record

On `development/saturday-workspace-followup` from `7b3ac43`, the DeepSeek
adapter reads the capability its provider actually documents. `GET /models`
publishes an `effort` object with `supported_levels` and `default_level`; the
adapter was looking for `reasoning_effort` and `thinking`, so every such model
was reported as having no reasoning control. It now reports the levels, the
provider's default, and that thinking can be turned off (the documentation
states `none` does that, and `none` is deliberately not in the list). The list
is documented as a display order, so no lowest effort is invented from it, and
a default outside the model's own list is dropped instead of offered. The status
entry records the evidence. [ImplementationStatus.md](ImplementationStatus.md)

The documentary facts now live in one place: [Docs/ModelCapacityFacts.md](Docs/ModelCapacityFacts.md)
carries the exact wording, units and scope, the source URL, the date each was
read, and how this build consumes each one — plus what is deliberately left
unknown. The most useful of those facts for the owner's report is small and
load-bearing: `context_window` counts input **and** output tokens, which is
exactly why every budget in this build reserves the output allowance inside the
window rather than adding it beside one.

Two limits on this evidence, stated rather than implied. It is documentation and
provider-API shape, not live acceptance: the loopback fixture says this build
agrees with the documented body, not that the service answers that way today. And
an Ollama cloud alias still has no exact window, so it stays unknown rather than
inheriting a local runner's allocation.

Next, in order: wire the STAB.4 page schedule into the progressive reader (the
PDF defect recorded in the previous entry), then the remaining STAB.5 work —
deterministic search/fetch/extraction as registered tools rather than a second
transport — then STAB.6 attribution and STAB.7. Owner-dependent acceptance stays
pending throughout: the live Ollama alias edit, the exact cloud provider facts for
the owner's own model, and the native Windows SFTP endpoint.

## 2026-12-10 — STAB.4 the page-range analysis schedule

On `development/saturday-workspace-followup` from `de2046a`,
`rc_runtime::document_analysis` adds the page unit to the progressive analysis
engine: the same budget, the same refusal vocabulary, the same measurement shape,
in pages instead of bytes. Coverage advances contiguously and a gap or repeat is
refused; a page is never truncated; a page with no text layer is covered and said
in words to carry no text. The status entry records the evidence and, plainly,
what it does not do. [ImplementationStatus.md](ImplementationStatus.md)

**The defect this slice documents rather than fixes.** A PDF selected for
analysis still reaches the byte reader. `TextTarget::read_bounded` refuses NUL
bytes, so the run either fails with an unrelated reader error or decodes part of
the container as text, depending on the range — and the document tool's
`read_document_pages` already avoids both, which is why the analysis path is the
one place left. Wiring this schedule into the progressive reader is the next
slice and it needs four things at once: a source kind, page coverage in the
session and the sources panel, page numbers in the finding span and the
transcript line (which currently says "bytes N–M"), and page-based synthesis
labels. Doing only part of that would print byte offsets for pages, so it is a
slice of its own rather than a patch on the end of this one.

STAB.5 comes next for the part that needs no owner: research the publicly
documented model capacity facts through provider metadata and official vendor
documentation, and record source URL, date, exact units, architectural/runtime/
output scope and confidence in one place, so a later catalogue mechanism reads
evidence instead of a default someone guessed. Owner-dependent acceptance stays
pending throughout: the live Ollama alias edit, the exact cloud provider facts
for the owner's own model, and the native Windows SFTP endpoint.

## 2026-12-10 — STAB.1 refused range attempt measurement

On `development/saturday-workspace-followup` from `a7e47a4`, a range that
cannot be assembled reports what refused it: the fixed instruction bytes, the
bytes the attempt wanted to carry, the bytes actually left, the minimum a range
needs, the requested output allowance, the window room and the reviewed
transport room when a cap applies. `AnalysisCheckpoint::prepare_measured`
returns it with the unchanged typed error and `prepare` is unchanged for every
existing caller, so the refusal is measured where it happened rather than
inferred by the caller. Generation settings and Analysis details render it in
English, Czech and Arabic; a refused attempt still sends nothing. The status
entry records the library, application and headless UI evidence.
[ImplementationStatus.md](ImplementationStatus.md)

This was the last measurement gap the previous two entries named. What remains
in STAB.1 now needs evidence only the owner can supply: the live Ollama alias
carrying an actual edit through the reviewed application, and the model-specific
cloud capacity facts for the exact provider and version in use. STAB.2 needs the
same in kind — the real Windows binary against the endpoint that fails, with
`SshFailure::report()` from that run. Nothing in this slice may be read as a
substitute for those. STAB.3's parent row and STAB.4's PDF extraction remain
ahead of any optional plugin work (STAB.6, STAB.7).

## 2026-12-10 — STAB.1 consolidation request measurement

On `development/saturday-workspace-followup` from `7ceb804`, a consolidation
request now reports what it carried: exact input bytes split into instructions
and objective framing versus the evidence, the reserved output allowance, the
attempt number and the room it left. The room figure is the composer's own
admission expression, so it is zero exactly when a request would have been
refused. `SynthesisRequest` carries the measurement, and Generation settings
and Analysis details render it with the stage name in English, Czech and
Arabic. The status entry records the library, application and headless UI
evidence. [ImplementationStatus.md](ImplementationStatus.md)

The gap this closes was named in the previous entry: a reading request had a
measurement and a consolidation request had only an allowance, so "the stage
ran out of room" could not be told apart from "the evidence handed to it was
already too large". The same sentence now applies to a refusal that happens
before any range request is assembled, which reports the budget and the typed
reason but not the numbers that made its attempt impossible; that is the next
small slice. Model-specific cloud capacity facts, the owner's live Ollama
alias and the native Windows SFTP endpoint all still need the owner's own
evidence, not a mock.

## 2026-12-10 — STAB.1 progressive analysis and reviewed edit budgets

On `development/saturday-workspace-followup` from `14642a5`,
Generation settings and Analysis details show the progressive working
limit and its source, the latest range's measured input bytes and output
allowance, and the reviewed transfer caps. A generation stop now names
the working window used for the request. The status entry records the
loopback and headless UI evidence. [ImplementationStatus.md](ImplementationStatus.md)

Continue STAB.1 with the remaining sourced model-specific cloud facts
through the existing provider metadata and catalogue. Keep architectural,
runtime and output capacity evidence tied to the exact model and version
where known. The owner's Ollama alias and live edit acceptance still need
the actual endpoint and authorization. STAB.2 still needs the actual native
Windows binary and SFTP failure phase.

## 2026-12-10 — STAB.1 projected chat context in Generation settings

On `development/saturday-workspace-followup` from `5721a2d`, the shared
Generation settings dialog now reports the latest context projection in
direct and routed chat. It names the model and the source of the working
limit and shows the estimated input, output and tool reservations, remaining
room and any refusal. It also shows refusals for which no provider request was
made. The runtime projection supplies the figures, and the diagnostic
contains no chat or file text. The status entry records verification and
the chat guide explains how to open the diagnostic.
[ImplementationStatus.md](ImplementationStatus.md) · [Agent chat](Docs/Agent%20chat/en.md)

Continue STAB.1 by exposing the existing progressive analysis and reviewed
edit budgets in this diagnostic surface. Use the analysis budget's byte
accounting for source and continuity, and keep the reviewed transport cap
visible alongside the window. Early routing refusals still use the admission
message. Sourced model-specific cloud metadata and live acceptance on the
owner's Ollama alias remain pending. STAB.2 still needs the actual native
Windows binary and SFTP failure phase.

## 2026-12-10 — STAB.1 request-build refusal names the failing part

A chat turn that does not fit the working context now says which component
did not fit — the turn itself, the reserved answer allowance, or the tool
schema — instead of one sentence about the question and its tool results.
An unusable request is no longer reported as an exhausted window. The
refusal is a typed value from `rc_runtime::chat_context`, and both
application call sites use it. Gates on this tree: fmt and strict Clippy
clean, 3,469 passed for the workspace and 3,446 with all targets, 0
failed, 21 ignored. See [ImplementationStatus.md](ImplementationStatus.md).

Next for STAB.1: put the measured share (selected model, limit source,
input breakdown, reserved output, remaining room) in a diagnostic surface
both paths can use, then the model-specific cloud metadata and the owner's
live edit acceptance with their actual Ollama alias and sanitized request
diagnostic. Native Windows SFTP still needs the actual endpoint and failure
phase. STAB.3 is covered on Linux, and the PDF extraction and preview
slices already present on the branch are the starting point for the
remaining STAB.4 work.

## 2026-12-10 — STAB.1 local live edit and protocol diagnostics

The reviewed remote edit regressions are green with an Ollama protocol
fixture. A real, local Gemma run over the synthetic 46,249-byte script then
confirmed 26,486 bytes before supplying an unclosed edit block. An earlier
run stopped at zero coverage. The app preserved both files and now reports
the precise edit protocol refusal instead of one generic invalid report.
The refusal is a typed library value, so the window names an unclosed
block, a duplicate block and invalid replacement JSON separately in EN, CS
and AR. Crate gates on this tree: fmt and strict Clippy clean, 3,464 passed
for the workspace and 3,441 with all targets, 0 failed, 21 ignored. See
[ImplementationStatus.md](ImplementationStatus.md) for the live-run record
and the remaining acceptance.

Continue STAB.1 with the owner's actual Ollama alias and sanitized request
diagnostic when available, plus the remaining sourced cloud facts and shared
capacity reporting. Use the already reviewed edit and progressive range
owners for any further bounded recovery. Native Windows SFTP still needs
the actual endpoint and failure phase. STAB.3 is covered on Linux, and
the PDF extraction and preview slices already present on the branch are
the starting point for the remaining STAB.4 work.

## 2026-12-10 — STAB.3 always-available parent row

The current branch loads a legacy hidden-parent profile with a navigable
parent row in both file panes. It uses the existing archive, remote and
local boundary rules. The two display controls for hiding the row and
the above-panel Up button were retired. Old custom shortcuts still receive
an explanation. The verification and platform limits are in
[ImplementationStatus.md](ImplementationStatus.md).

STAB.1 still needs end-to-end live acceptance on the owner's actual Ollama
alias and fuller capacity diagnostics and sourced cloud metadata. For
STAB.2, use the actual native Windows endpoint and the existing phased SSH
diagnostic when available. Start any STAB.4 work from UX.3d.2's existing PDF
preview and agent page reader.

## 2026-12-10 — STAB.1 provider capacity in the catalogue

The existing model discovery path now records the native DeepSeek window
from `/models` beside its date and other model evidence. The Auto selector
consumes that fact. Owner overrides and earlier exact values stay in the
existing settings. Recorded discovery capacity is retired on a connection
rebind, and Ollama aliases may remain unknown until their provider gives
applicable evidence. See [ImplementationStatus.md](ImplementationStatus.md).

Continue the remaining STAB.1 diagnostics and fresh provider metadata
through the existing service. Native Windows SFTP still needs the actual
build and endpoint failure phase. The saved-profile mapping already selects
the explicit password, key or agent path. PDF page text already ships on
this branch in the preview and agent reader. Reuse the implementation
recorded under UX.3d.2 instead of repeating it.

## 2026-12-10 — STAB.1 catalogue working context selector

The Models and Routing settings page now presents Auto/Recommended, the
approved presets, and an exact custom working limit. It edits the existing
per-model catalogue value. A high override preserves the requested number
and shows the effective provider cap. Then confirm or cancel the enclosing
Options dialog as usual. The UI fixture and verification are in
[ImplementationStatus.md](ImplementationStatus.md).

Next, populate the provider capacity already consumed by the selector from
authoritative discovery metadata, including source, date and revision where
reported. The confirmed Ollama proxy behavior is in the next entry. The
owner's exact alias and end-to-end live acceptance remain pending.

## 2026-12-10 — STAB.1 Ollama proxy context

The Ollama adapter now separates cloud or unverified weights from local
runner context evidence. A same-name entry in the proxy's `/api/ps` can no
longer set a cloud alias's effective context. A local model with verified
weights still receives its loaded allocation. The test-first proof and
the public provider documentation are in
[ImplementationStatus.md](ImplementationStatus.md).

Next, expose the approved context presets, Auto reset and exact input on the
existing catalogue override. Continue with catalogue ingestion of model facts
from authorized provider metadata and show their source and freshness. The
owner's exact Ollama alias and live edit failure remain pending.

## 2026-12-10 — STAB.1 working context and transfer diagnostics

The reviewed workspace path now applies the exact model binding's persisted
working context and generation preferences to the existing analysis budget.
An explicit working context supplies an owner assumption when capacity is
unknown. Known lower limits still apply. The model's input window and the
reviewed transfer envelope now have distinct refusal messages.

Continue the existing model catalogue with provider facts and recommendation
presentation. Use the already parsed capacity from native DeepSeek model
discovery and keep Ollama architecture metadata distinct from a loaded local
runner's allocation. Add the approved per-model presets to the existing
owner context field, with exact custom and Auto reset, and show how the
effective window was reached. Earlier edit workflow evidence and provider
references are in [ImplementationStatus.md](ImplementationStatus.md).

## 2026-12-10 — STAB.1 reviewed edit recovery

Continue `development/saturday-workspace-followup` at this entry's commit.
The assignment started at `f6cecb43b916ad85ccc86980765513cabfe5fa35`.
The development branch already included the progressive edit work from #73
and the adapted #75, #77 and #78 changes. PR #79 is a separate proposal against
main.

The edit command now recovers from a provider length stop using the existing
progressive retry budget and current scoped disclosure. Retries preserve the
provider binding, source versions, broker exchange limit and quota admission.
A saved generation cap also applies to the legacy direct path. The existing
copy and original approval commands were exercised against a local Ollama
protocol fixture; the owner's actual variant and endpoint still need acceptance.
The implementation and exact verification are in
[ImplementationStatus.md](ImplementationStatus.md).

Next in STAB.1, feed sourced context evidence into the existing catalogue
and use its working capacity consistently for reviewed admission and generation.
Preserve `context_tokens` overrides and exact legacy values. Use separately
typed runtime/provider and architectural metadata, surface recommendation and
presets, and ensure the Ollama proxy's loaded context cannot lend capacity to
a cloud alias. The relevant owners are `rc-core::model_catalog`,
`rc-core::generation`, `rc-runtime::analysis_budget`, the provider adapters,
and `model/chat/generation.rs`. Provider references are in the status entry.
STAB.2 still requires native Windows endpoint evidence. Later STAB entries
remain in the authoritative plan.

## 2026-12-10 — Resume from the authoritative plan

Owner-approved documentation continuation; no implementation or new runtime
verification. The latest approved queue is STAB.1–STAB.7 in
[ImplementationPlan.md](ImplementationPlan.md), with factual starting state
and open evidence in [ImplementationStatus.md](ImplementationStatus.md).
The short owner prompt **"Continue implementation according to the plan"**
is sufficient: follow AGENTS.md, inspect the current checkout/branch, source,
tests and open PRs, and take the next dependency-ready approved slice.
Do not reset, discard, blindly merge or redo verified work.

Start with STAB.1: reproduce the actual Edit with AI failure, trace the
effective provider/model context and generation/transport limits, and extend
the shared model catalogue/budget rather than creating a second context
mechanism. The owner wants an automatically recommended capacity, an optional
persistent per-model override with preset values (including 512K/1024K),
and source-backed research of missing model facts. STAB.2 may proceed
independently: Windows SFTP native runtime and explicit auth-profile mapping
are still unresolved; use the existing typed diagnostic and OpenSSL build,
not speculation about .ssh or another compile-only success. Then finish
parent navigation, PDF/document analysis and the general research integration.
Attribution is a standing rule; Pabaru + MCP is a later optional plugin.

Read the full STAB contracts and their DoD; existing PA/UX/TR/CP/SELF.4 and
other approved requirements remain in force. Reconcile PRs #73/#75/#77/#78
with the actual checkout. Commit small verified slices, record evidence,
blockers and the next step; do not request a fresh detailed prompt for
already-approved work. Live paid calls, private disclosure, printing,
privileged changes and deployment still need applicable authorization.


## 2026-12-06 — Provider ecosystem completion and practical acceptance

### Original goal

Eight priorities: record the external-contractor architecture (0); complete the Capacity & Billing view
(1); connect the declarative provider definitions (2); add Ollama Cloud as an independent connection
(3); make the Providers view a practical management entry point (4); walk the whole application
workflow and review it for integration defects (5); prepare a bounded, opt-in live acceptance (6); and
extend native Windows verification with a downloadable test build (7). The stated objective was
practical usability and trustworthy verification.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `49119c2`, equal to `origin` |
| Working tree | clean |
| Baseline suite | `cargo test --locked --workspace -j 16` → **2943 passed, 0 failed, 13 ignored** |
| Platform | Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR` |
| Disk | `/dev/sdb2`; the failed USB volume was not used and no second checkout was created |

### Commits in this continuation

| Revision | Scope |
| --- | --- |
| `e9782a2` | Priority 0: the external-contractor decision as a roadmap section and Phase 41; the recorded intermittent fixed at its cause |
| `6f29746` | Priority 1: the Capacity & Billing view, the durable usage split, the bounded balance read |
| `705a4f7` | Priority 3: Ollama Cloud as an independent hosted connection with its documented reads |
| `be0b099` | Priorities 4 and 5: the Providers view as a management entry point, the practical-acceptance workflow, two integration-defect tests |
| `70641bf` | Priority 7: native Windows verification of the new surface and a dispatch-only test build artifact |
| `8b40ad4` | Priorities 2 and 6: integration levels for declarative definitions, and the bounded live-acceptance procedure |
| `0a2e9dd` | The Windows fixture defect the new job found: plans are encoded as JSON, not assembled by hand |

All are pushed to the development branch; the verified code revision is recorded in
ImplementationStatus together with the CI result.

### The two decisions worth reading

**The Capacity & Billing view decides what a number *is* before it is drawn.** Measured tokens come from
the durable ledger; an estimated cost comes from those tokens at the owner's configured prices and is
labelled an estimate with its basis beside it; a provider balance is quoted in the provider's own
currency and never becomes a share. Closing the accounting gap was a prerequisite: the ledger booked a
total only, so a charge now carries the token split the provider reported, and a total without a split
is measured but never priced — with the reason displayed rather than a number invented.

**Ollama Cloud was investigated before it was implemented.** The provider's current documentation
places direct cloud inference at `https://ollama.com/api` behind a bearer key, says a local server needs
none, and documents `/api/balance` and `/api/usage`. The cloud is therefore its own connection kind
speaking the native protocol, and its legacy plans report *real* percentage windows, which become a
capacity snapshot the executor's threshold can act on. The locality rule is enforced: a model name
carrying the documented `-cloud` marker is never local, because a loopback endpoint is not a locality
proof.

### What the acceptance workflow actually proves

`crates/rcommander/tests/practical_acceptance.rs` runs the whole sequence in an isolated profile with a
scripted model backend and a temporary workspace: configure, discover, select, describe, review,
approve, start, answer the artifact question, verify the file and the journal, close, reopen, and check
that the finished workload is neither offered nor executed again and that the artifact was written
exactly once. The denied branch is walked in a second test. Two integration defects the assignment named
are now pinned by tests: a target that became a symbolic link is refused by the placement guard instead
of being written through, and a redirect is refused by the transport, so a bearer token cannot be moved
to a destination the owner did not approve.

### The recorded intermittent, resolved

`compare_directories_marks_differences` was not flaky in the product: the comparison is size-and-mtime,
`mtime` has one-second granularity, and the fixture wrote two "identical" files whenever the machine got
round to it. Under load the two writes straddled a second boundary and the comparison correctly reported
a difference. The fixture now pins both modification times, a new test states the semantics explicitly
(equal size with a different time is a difference), and five consecutive runs pass. Nothing was
suppressed and no assertion was weakened.

### Hosted verification

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47650151454` | `69ef023` | **success** (authentication guard, Windows test build, Linux workspace; the two opt-in jobs skipped by design) |
| Windows portable test build `47650154386` | `69ef023` | **success** |

### The intermittent the gate found

The first hosted run failed one `rc-runtime` fixture with *"Text file busy (os error 26)"*: it writes an
executable script and runs it immediately, and a fork in that instant lets the child inherit the
still-open descriptor, which `execve` refuses. Both fixtures that run a script they just wrote now retry
only that refusal, boundedly and against the same file; a real failure still fails and no assertion
changed. Five consecutive 16-thread runs pass.

### Hosted verification

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47657646684` | `6d061ae` | **success** (authentication guard, Windows test build, Linux workspace; opt-in jobs skipped by design) |
| Windows portable test build `47657648945` | `6d061ae` | **success** |

The first dispatch of this slice (`47655463821`) failed the Linux workspace on the Arabic-glyph fixture;
its Windows build succeeded, and the fix is described below.

### The first hosted run, and what it taught

The Linux workspace job failed one fixture with *"No glyph for ف (U+0641) in Proportional"* while drawing
the Arabic heading. `egui_kittest` panics on a character no installed font can draw — the right default,
because a missing icon glyph is a defect a snapshot hides — but that made the fixture assert the runner's
font coverage rather than the layout. The Arabic case now opts into tofu and asserts the pack that
loaded, the direction it declares, the translated heading reaching the widget and the row still drawn;
Czech keeps the strict policy.

The application itself does not crash: `epaint`'s default is tofu, and the panic came from the harness.
The finding worth keeping is that the Arabic fallback picks an installed face by family name, and the
runner had one that looked Arabic-capable without covering the script, so Arabic draws as boxes there.
Verifying real coverage needs a character-map parser in production code, which this slice does not add.

### Hosted verification

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47669113208` | `8d36a78` | **success** (authentication guard, Windows test build, Linux workspace; opt-in jobs skipped by design) |
| Windows portable test build `47669116261` | `8d36a78` | **success** |

### Hosted verification

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47686623329` | `862ed5d` | **success** (authentication guard, Windows test build, Linux workspace; opt-in jobs skipped by design) |
| Windows portable test build `47686625864` | `862ed5d` | **success** |

### Hosted verification

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47691753245` | `04b0ea2` | **success** (authentication guard, Windows test build, Linux workspace; opt-in jobs skipped by design) |
| Windows portable test build `47691755653` | `04b0ea2` | **success** |

### Hosted verification

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47697720462` | `7fa6eea` | **success** (authentication guard, Windows test build, Linux workspace; opt-in jobs skipped by design) |
| Windows portable test build `47697723458` | `7fa6eea` | **success** |

### What is not done, and is not claimed

- **No live provider request was made.** The live acceptance is prepared (`Docs/LiveProviderAcceptance.md`
  plus the opt-in `rc_llm::live_acceptance`) and pending: no provider, credential, destination or budget
  was authorized in this session. Fixture and live evidence stay separate.
- **Priority 0 is a recorded decision.** No external agent system is integrated; Phase 41 is a contract.
- **Upstream definition data was not imported.** The integration levels and the definition→connection
  path are verified with definitions written in the upstream *format*; bringing the pinned upstream files
  in with their Apache-2.0 attribution is a separate, license-reviewed step.
- **The Providers view reaches the options page; it does not edit connections itself.**
- **The Windows jobs are automated tests and a packaged binary**, not an interactive desktop session.
  The artifact job's first result is reported when it exists.

### A correction found while writing the dialog fixtures

The first pass of this slice integrated the mode selector and the discovery engine but left the dialog's
acceptance hardcoded to `RevealPolicy::Classical`, and its documentation — this section included — described
the behaviour as though the mode already decided the policy. It did not: an intelligent search's accepted
result would have landed in the panel the owner was working in.

Writing a fixture that drives the rendered dialog exposed it, and both halves are corrected: acceptance is one
seam, `Model::accept_search_result(mode, path)`, which revalidates the file and reveals with
`SearchMode::reveal_policy()`; and `ui/dialogs/search_mode_tests.rs` fails if the dialog ever passes a policy
of its own choosing. The same fixture run reported that the dialog's three text fields had no accessible names,
which is also fixed. The claim in the earlier documentation pass is kept in the log rather than rewritten,
because a handoff that quietly becomes correct is worth less than one that says where it was wrong.

### Verification at the end of this continuation

| Check | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | Pass |
| Workspace tests | `cargo test --locked --workspace -j 16` | **2980 passed, 0 failed, 14 ignored** |
| All targets | `cargo test --locked --workspace --all-targets -j 16` | **2957 passed, 0 failed, 14 ignored** |
| Strict Clippy | `cargo clippy --locked --workspace --all-targets -j 12 -- -D warnings` | Pass |
| Release build | `cargo build --locked --workspace --release -j 16` | Pass |
| Windows GNU cross-check | `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets -j 12` | Pass |

The 14 ignored tests are the 13 previous opt-in live tests plus the new bounded live acceptance. None
was run.

**Hosted CI passed** at the code revision `0a2e9dd`:
[run 47585873612](https://github.com/afrowaveltd/RCommander/actions/runs/47585873612) — Linux workspace
**success**, Windows authentication guard **success** (now including the new application tests natively),
Windows test build **success**, the two opt-in jobs skipped.

The **Windows test build** is downloadable from that run as the artifact
`rcommander-windows-test-build` (13 MB, [zip](https://api.github.com/repos/afrowaveltd/RCommander/actions/artifacts/15960613447/zip),
retained 14 days): `rcommander.exe`, `LICENSE` and a `BUILD.txt` naming the revision and stating that it
is a test build rather than a release. Re-running the workflow produces the same artifact for any
revision.

Adding the native Windows job paid for itself immediately: [run
47582876605](https://github.com/afrowaveltd/RCommander/actions/runs/47582876605) at `4a861e4` failed four
approval tests on Windows because the fixtures assembled artifact plans with `format!`, so a Windows
path's backslashes became `\U` inside the JSON and the planner refused the plan before the approval
question was ever asked. The fixtures now use a JSON encoder (`0a2e9dd`) and the same assertions pass on
both platforms.

These are automated tests on a real Windows runner plus a packaged binary. Nobody exercised the new
dialogs interactively on a Windows desktop, and that is not claimed.

### Next executable step

1. **A live acceptance**, when the owner authorizes it: the exact command is in
   `Docs/LiveProviderAcceptance.md`, it makes three bounded requests and costs a fraction of a cent.
2. **The rest of Phase 39's views** (Model Library, Performance, Routing, Activity, AI Setup) on the
   pattern now used twice: a headless view model that decides what may be shown, one drawing function
   for three hosts, and a test that an unsupported capability is absent.
3. **Phase 41's delegation contract**, when the owner wants external agent systems integrated: start
   with the contract and one fixture contractor, and state each boundary's enforcement level.


## 2026-12-05 — Owner approval, workload creation, rescue review and native DeepSeek

### Original goal

Eight priorities: record the owner's 2030 architectural decisions (0); build the worker-to-window
approval channel and enable the artifact capability under it (1); turn an owner's objective into a
durable workload with the Phase 25.12 manager review (2); give the rescue proposal a dedicated review
surface (3); deliver a complete native DeepSeek connection (4); finish the provider-identity
separation (5); expand declarative providers (6); and begin the provider-management views (7). The
stated objective was a workload created by the user, approved through the GUI, safely executed and
durably recorded — and then the DeepSeek vertical slice.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `58fd70f`, equal to `origin` |
| Working tree | clean |
| Baseline suite | `cargo test --locked --workspace -j 16` → **2892 passed, 0 failed, 13 ignored** |
| Platform | Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR` |
| Disk | `/dev/sdb2`; the failed USB volume was not used and no second checkout was created |

### Commits in this continuation

| Revision | Scope |
| --- | --- |
| `dd12677` | Approval channel in the runtime: structured request, four answers, the run asks before the step is recorded as started, `runtime.artifact` as the first consequential capability |
| `c8776db` | The application half: the approval dialog, pending-question registry, board action, three languages |
| `4f08dcd` | Priority 0: the 2030 roadmap decisions and Phase 40 |
| `d0350e0` | Workload creation: wording review, plan proposal, durable assignment record, the New Workload dialog |
| `040e398` | The recovery review surface |
| `46aaf38` | The native DeepSeek connection over its documented API |
| `a2fe8b9` | Billing identity separated from capacity identity; the shared-quota accounting audit |
| `067d20a` | The Providers view: capability-driven, both panels and a detached window |

All are pushed to the development branch; the exact verified revision is recorded in
ImplementationStatus.

### What priorities 1–3 actually produced

**The approval channel is one structured question, not a prompt.** A worker asks about a named
operation: workload, approved revision, step, operation, capability, exact input, target, permission,
consequences, reversibility, and a fingerprint of the whole binding. The owner answers once, for the
run in that directory, no, or later. The five properties that matter are enforced by tests: silence is
never consent; the binding is what is answered; a scope is stated and memory-only; the policy engine
still decides first; and the wait is bounded by the timeout and by the run's own cancel/shutdown.

**A deferral is a pause, not a cancellation.** The run asks *before* the executor records the step as
started, so a deferral leaves the step pending and resumable rather than half-executed — a design
point that came out of noticing that the per-effect seam marks a started step as needing human
reconciliation.

**Workload creation keeps the owner's words.** The wording review is deterministic and always
available; unbounded wording ("at any cost"), missing completion conditions and contradictions are
named with a suggested replacement, capped at six. The original objective, the approved revision, the
owner decision and the concerns they read are four separate durable facts, and a later change adds a
revision rather than editing the old one.

**The recovery review separates evidence from suggestion.** The upper half is the record; the lower
half is a proposal whose provenance is stated before it, with any refusal shown as the reason the
record's version stands.

### What priority 4 actually produced

A dedicated DeepSeek connection kind and client, implemented against the currently published
documentation rather than the previous continuation's assumption. The documents have moved on:
discovery exposes per-model context and output limits, the reasoning field is `reasoning_content`, and
the balance endpoint returns per-currency amounts. The adapter keeps reasoning separate, keeps usage
to what the provider reported, refuses to send a bearer token anywhere but TLS or loopback, and keeps
the balance a currency amount that is never turned into a token allowance. The application path is
complete — credential, discovery gating, connection button, balance reading — but **not live-tested**:
no authorized credential exists in this session, so the live acceptance is recorded as pending rather
than claimed.

### What priority 5 actually produced

Billing identity is now a fact of its own, and the review reports `SameAccount` distinctly from
`Shared` and from `Confirmed`. Credential identity is derived and exposed. `shared_quota_groups()`
answers the duplicate-accounting question headlessly.

### What is not implemented, and is not claimed

- **Priority 6 is not started.** No declarative definition is connected to the transport, no upstream
  definition is shipped, and there is no Ollama Cloud connection.
- **Priority 7 is a first slice.** The Providers view exists and is capability-driven; the Capacity &
  Billing view and the remaining Phase 39 views do not. The Providers view is a status surface, and
  connection editing still happens on the options page.
- **No live provider integration of any kind was exercised.** Every test uses a scripted backend or a
  loopback fake server. Paid inference was not requested and no credentials were searched for.

### Verification at the end of this continuation

| Check | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | Pass |
| Workspace tests | `cargo test --locked --workspace -j 16` | **2943 passed, 0 failed, 13 ignored** |
| All targets | `cargo test --locked --workspace --all-targets -j 16` | **2920 passed, 0 failed, 13 ignored** |
| Strict Clippy | `cargo clippy --locked --workspace --all-targets -j 12 -- -D warnings` | Pass |
| Release build | `cargo build --locked --workspace --release -j 16` | Pass |
| Windows GNU cross-check | `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets -j 12` | Pass |

**Hosted CI passed** at the code revision `7ffb4e4`:
[run 47573552391](https://github.com/afrowaveltd/RCommander/actions/runs/47573552391) — Linux workspace
**success**, native Windows authentication guard **success**, the two opt-in jobs skipped. The Windows
job covers the authentication guard and its named transport tests; it does not exercise the approval
dialog, the New Workload dialog, the recovery review or the Providers view, so none of the new GUI
surface has native Windows verification.

The 13 ignored tests are the same opt-in live tests as before; none was run here. Cross-compilation is
not native runtime verification and no Windows machine ran these tests: the new approval dialog, the
New Workload dialog and the recovery review have **no** native Windows evidence.

### Next executable step

1. **The Capacity & Billing view**, then the rest of Phase 39's views. The Providers view is now a
   working pattern to reuse: a headless view model that decides what may be shown, one drawing
   function for three hosts, and a test that proves an unsupported capability is absent.
2. **Priority 6**, starting with Ollama Cloud as an independent connection and an honest statement of
   which definitions are merely parsed.
3. **A live DeepSeek acceptance**, when the owner authorizes a credential and a bounded budget: one
   discovery call, one short completion, one balance read, recorded as live evidence separate from
   the fixture tests.


## 2026-12-05 — The GUI-driven workload loop, real capacity and bounded rescue

### Original goal

The assignment asked for eight priorities: complete the GUI-driven workload execution loop (1),
connect real capacity readings and an actual handover (2), finish rescue integration with a bounded
prompt (3), then declarative provider connections (4), a native DeepSeek vertical slice (5),
independent Ollama connections (6), shared quota groups (7) and the first provider-management views
(8). Its stated objective was one complete, usable vertical slice: a workload started through the
GUI, executed through a real provider connection, monitored by the existing capacity infrastructure
and safely recoverable or transferable to another eligible connection.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `d996ced`, equal to `origin` |
| Working tree | clean |
| Baseline suite | `cargo test --locked --workspace -j 16` → **2842 passed, 0 failed, 13 ignored** |
| Platform | Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR` |
| Disk | `/dev/sdb2` at `/mnt/VM_SSD_240GB`; the failed USB volume was not used, no new checkout was made |

### Commits in this continuation

| Revision | Scope | Verified |
| --- | --- | --- |
| `1859e48` | `rc-runtime::workload_planner` (12 tests), `rc-runtime::workload_exec` (15), durable handover allowance (+2) | rc-runtime suite |
| `f26c6b6` | Application run surface: start/pause/stop from the board, live status, tightened options, real capacity adapter, durable allowance in the manual path, EN/CS/AR (+41 overall) | app suite, `ui_smoke`, i18n packs |
| `82f924a` | Bounded rescue prompt + application rescue integration and an optional rescue-model selector (+6) | full workspace |
| `11bc069` | ImplementationStatus and this handoff, plus one additive note in the plan | documentation |
| `7c37589` | Priority 7's first step: an explicit validated shared-capacity group and an honest independence report (+3) | full workspace |
| `e037ec1` | The `rc-research` loopback fixture reads the whole request head, removing the Windows `10054` race the hosted gate hit | rc-research, full workspace |

All of these are local commits on the development branch; they are pushed at the end of this
continuation and the exact pushed revision is recorded in ImplementationStatus.

### What priority 1 actually produced

`rc_runtime::workload_planner` turns a routed model into the executor's two advisory answers: what a
step intends, and — when a workload holds no steps — what the workload's steps are. Three rules are
structural: the capability vocabulary is closed (a plan naming anything else is refused, so a model
cannot invent a capability), an external effect is refused unless the run was explicitly authorized
for one, and everything the model says is data routed through the existing admitted, ledger-backed
dispatch path and then through the executor's own authorizer.

`rc_runtime::workload_exec` is the application half: `RunRegistry` holds at most one execution
session per workload, a worker thread drives the existing executor in bounded slices, every published
count comes from `executor::progress`, pause/cancellation/shutdown are three distinct durable reasons
recorded at a safe point, and a resumed workload reconciles before it continues.

The application wires it in `model/workloadrun.rs`: the owner's catalogue, policy, disclosure
decision, capacity threshold and durable ledger are snapshotted into a `RunSpec`; the board's
"Run"/"Continue" starts it, "Pause" and "Stop" steer it, and the left panel, right panel and detached
window all draw the same decision. The board's `Options` are tightened against live session state, so
a pause is offered only while a run is live and a review or a move is refused while one holds the
record.

### What priority 2 actually produced

The existing `CapacityPlanner` seam now answers the executor's threshold from two real sources: a
provider adapter (the already-implemented Codex App Server reader, or a new availability adapter that
asks a local server through the owner's own transport whether it answers at all), and the durable
token ledger's reading of an allowance the owner configured. `strictest` never compares a percentage
with a token balance. A threshold crossing records the reading, stops admitting work, and attempts one
automatic handover inside a run-owned allowance that is now **seeded from the durable handover
history**, so restarting the application cannot defeat the switching limit. `Review` and `HandOver`
refuse while a run holds the record.

### What priority 3 actually produced

`workload_rescue::budgeted_prompt` builds the recovery facts as mandatory items and hands them to the
existing context assembler, which either fits all of them into the model's working context (context
minus output reserve) or refuses with the numbers. A refusal keeps the deterministic proposal. The
application asks through the same dispatch path as any other request, reviews every claim against the
durable record, and shows the proposal with its provenance and any refusal. A rescue model is optional
and chosen from the existing models settings page.

### What is not implemented, and is not claimed

- **Priorities 4, 5, 6 and 8 are not started.** No declarative definition speaks to a service, no
  native DeepSeek connection exists, there is no Ollama Cloud connection, and no Phase 39 management
  view was begun.
- **Priority 7 is a first step.** A connection can now state an explicit shared-capacity group; a
  candidate in the exhausted group is refused as a handover destination, and each reviewed
  alternative reports whether its capacity is confirmed separate, unknown, or shared. Credential,
  billing and provider-reported account identity are still not separate facts.
- **The run is read-only by construction.** Consequential capabilities need an approval channel from
  the worker to the window; until that exists, a plan may not declare an external effect and the
  runner's approval callback refuses rather than allows.
- **No workload-creation surface.** The run plans steps for a record that has none, but nothing turns
  an owner's sentence into a new record. The chat and tests remain the only producers.
- **No live provider evidence.** Every new test uses a scripted backend; no inference server was
  contacted and no paid inference was requested.
- **The rescue proposal appears in the status line**, not in a dedicated dialog.

### Verification at the end of this continuation

| Check | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | Pass |
| Workspace tests | `cargo test --locked --workspace -j 16` | **2892 passed, 0 failed, 13 ignored** |
| All targets | `cargo test --locked --workspace --all-targets -j 16` | **2869 passed, 0 failed, 13 ignored** |
| Strict Clippy | `cargo clippy --locked --workspace --all-targets -j 12 -- -D warnings` | Pass |
| Release build | `cargo build --locked --workspace --release -j 16` | Pass |
| Windows GNU cross-check | `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets -j 12` | Pass |

The 13 ignored tests are the same opt-in live tests as before; none was run here and none is claimed.
Cross-compilation is not native runtime verification: no Windows machine ran these tests, and the new
GUI surface has no native Windows evidence at all.

**Hosted CI passed** at the final code revision `e037ec1`:
[run 47562610449](https://github.com/afrowaveltd/RCommander/actions/runs/47562610449) — Linux workspace
**success**, native Windows authentication guard **success**, the two opt-in jobs skipped.

One earlier dispatch failed, and the reason is worth keeping: at the documentation-only `80fa713` the
Windows job failed `rc-research`'s loopback fixture with `os error 10054` (connection forcibly closed).
That fixture was not touched by this continuation, but it read the socket once and then answered and
closed, so a request arriving in two segments met a reset. `e037ec1` makes it read the whole request
head, within a bound, before answering; the assertion is unchanged and the following Windows job
passed. An earlier dispatch at `157879d` was cancelled by a newer run of the same ref, which is the
workflow's own `cancel-in-progress` setting.

The Windows job covers the authentication guard and its named transport tests; it does not exercise
the new workload-execution surface or the new views.

### Next concrete executable step

1. **The approval channel**, which is what makes the slice able to *do* something rather than only
   measure it: a worker-to-window question (the existing `tool_questions` pattern), a bounded wait,
   and `Approval::Defer` mapped to a recorded pause rather than to a cancellation. Then enable the
   `runtime.artifact` capability and let a plan declare one external effect per step.
2. **A workload-creation surface**, so an owner's objective becomes a durable record: the planner
   already produces a reviewable step list, and the journal already records it.
3. **Priority 5**, native DeepSeek, which is the prerequisite for the balance reader and for a
   capacity adapter that reports a percentage rather than availability.
4. **The rest of priority 7**, then **priorities 4, 6, 8** in that order, as Phase 39 already records
   them.


## 2026-12-05 — Provider ecosystem, application integration and AI management

### Original goal

The assignment asked for the Phase 25.11 runtime to reach the graphical application
(A1), a durable pause that distinguishes every verified interruption reason (A2), the optional
model-assisted rescue worker (A3), a provider ecosystem built on a real investigation of Goose
upstream with verified licensing (B), and then provider management (C), modular management
views (D), native Ollama management (E), hardware-aware recommendations (F), first-run setup (G)
and progressive-processing reliability (H). Priority I required the owner's decisions to be
recorded in the roadmap first, so they survive an interruption.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `2275603`, equal to `origin` |
| Working tree | clean |
| Baseline suite | `cargo test --locked --workspace -j 8` → **2773 passed, 0 failed, 13 ignored** |
| Platform | Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR` |
| Disk | `/dev/sdb2` at `/mnt/VM_SSD_240GB`, 205 G free; the failed USB volume was not used |

No new checkout, branch, worktree or force-push was created or performed.

### Commits in this continuation

| Revision | Scope | Verified |
| --- | --- | --- |
| `a2a1b24` | Priority I: owner decisions recorded as a roadmap section plus Phase 39 with stable step IDs 39.1–39.8 | Markdown only |
| `6fa76f1` | Priority A2: eight verified pause reasons, journal compatibility, one recorder, bounded automatic continuation | 2790 passed |
| `a8e4e9a` | Priority A1: workload board, durable handover history, shared eligibility, status view in panel/window, owner actions, 48 keys × 3 languages | 2818 passed |
| `b0a54cc` | Priority B1–B3: Goose reuse investigation and licensing, `rc-core::provider_definition` | 759 rc-core lib tests |
| (this commit) | Priority A3: optional model-assisted rescue worker and the `agent.rescue_model` setting | see below |

All five increments are pushed to `origin/development/saturday-workspace-followup`.

### What is actually implemented, and what is not

**Priority I — recorded, Markdown only.** The roadmap section "Provider ecosystem and AI service
management (owner direction, 2026-12-05)" carries the decision table; Phase 39 carries the
specification. Phase 25.12 is untouched and the new section says so explicitly. No parallel
orchestration framework was introduced; Phase 39 names the infrastructure each step extends and
reuses Issues #27, #28, #39 and #52.

**Priority A2 — implemented and verified.** `PauseKind` has exactly the eight requested variants and
`PauseReason` pairs each with a bounded observation. `Pause.snapshot` became `Option<Snapshot>`, so a
provider that disappeared records no fabricated reading, and it is `skip_serializing_if`-none so
existing records serialise unchanged. `Pause.reason` defaults to `CapacityExhaustion`, which is not a
guess: before the field existed the only producer of `capacity_pause` was the executor's capacity
checkpoint. A reason this build does not recognise deserialises to `Unknown` via `serde(other)`
instead of failing the whole record. One public recorder (`Session::checkpoint_pause` plus
`workload_run::record_pause`) writes every reason, so a disappearance enters `resume_on_route`,
`reconcile_after_interruption` and `rescue::inspect` exactly as a capacity pause does. `hand_over`
now checks the reason first and returns `OwnerMustDecide` for a cancellation, an unverified reason or
an unknown one, examining nothing.

**Priority A1 — implemented and verified.** `rc-runtime::workload_board` builds a display entry from
the durable journal using `rc_core::executor::progress` for the counts; `Journal::scan` reports
unreadable records beside readable ones. `Workload.handovers` plus `Session::hand_over_to` make the
handover history durable in one journalled transition. `provider_capacity::eligible_replacements` is
now the single definition of an eligible replacement, shared by the handover and the read-only
`review_replacements`, so a review cannot promise what the handover would refuse. The view
(`ui/workload_view.rs`) serves the left panel, the right panel and a detached window from one
drawing function, renders only from the board, and omits unavailable controls rather than greying
them out. `Panel.workload` is mutually exclusive with the pane chat in both directions and leaves
the listing, selection and location untouched. Commands `cm_WorkloadPane`, `cm_WorkloadBesideFiles`,
`cm_WorkloadFiles`, `cm_CloseWorkloadPane` and `cm_WorkloadWindow` are in the Show and Agent menus
with a "show files" way back, and all 48 new strings exist in English, Czech and Arabic, mirrored
byte-identically into `crates/rc-i18n/locales/`.

**Priority B1–B3 — investigated, and the reusable part implemented.** Full record in
`Docs/ProviderReuseInvestigation-2026-12-05.md`. Three findings mattered: the crates named in the
assignment were renamed (`goose-providers` → `oi-kit-providers`, commit `6e2a515`); the crate is
asynchronous and ships its own `reqwest` client, which would bypass `rc-network`'s transport, proxy
and TLS ownership and therefore fail the assignment's own acceptance criteria; and the genuinely
reusable part is the **declarative definition format and data**. Licensing is Apache-2.0 with the
unmodified licence text and no root `NOTICE`. `rc-core::provider_definition` now reads that format,
refuses a command-based credential source outright, treats `api_key_env` as a hint only, drops a
secret-valued environment default, refuses a credential pasted into a header, and decides locality
from the resolved address rather than the provider's name. No adapter speaks to any service yet.

**Priority A3 — implemented and verified.** `rc-runtime::workload_rescue` supplies the missing model
half: `prompt` carries the record's facts and states the prohibitions, `claim` reads a claim from a
model reply (tolerating prose and markdown fences, refusing an oversized or non-JSON answer), and
`rescue` hands the claim to the existing `rc_core::rescue::review`. The proposal is always present;
an unreachable model, an unreadable answer or an oversized reply each keep the deterministic
proposal and record a readable reason. `agent.rescue_model` is a new optional setting whose absence
is the default, and an older profile loads without it.

**Not implemented in this continuation — recorded as next steps, not implied by the above.**

- No provider adapter speaks to any service; no definition is shipped; no live compatibility is
  claimed for anything in Priority B or C.
- Priority C (native DeepSeek connection kind, balance reading, capability contract), D (the seven
  management views), E (Ollama `/api/tags`, `/api/ps`, `/api/pull`, catalog limits, storage
  location), F (hardware-aware recommendation), G (first-run setup) and H (progressive processing)
  are **planned** in Phase 39 and not started.
- The GUI does not yet *start* a workload: the executor entry point is still driven by the chat and
  by tests. The status view shows and controls work that a durable record already holds.
- The rescue worker has no GUI control yet; `agent.rescue_model` is set through settings. Selecting
  it belongs to the Routing view in 39.3.
- Autostarting a handover from a live capacity reading inside a GUI workload remains open, because
  there is no GUI-driven workload loop yet.

### Verification at the end of this continuation

Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`, all commands with `--locked`:

| Check | Command | Result |
| --- | --- | --- |
| Workspace tests | `cargo test --locked --workspace -j 8` | **2842 passed, 0 failed, 13 ignored** |
| All targets | `cargo test --locked --workspace --all-targets -j 8` | **2818 passed, 0 failed, 13 ignored** |
| Formatting | `cargo fmt --all --check` | Pass |
| Strict Clippy | `cargo clippy --locked --workspace --all-targets -j 8 -- -D warnings` | Pass |
| Release build | `cargo build --locked --workspace --release -j 8` | Pass |
| Windows GNU cross-check | `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets -j 8` | Pass |

Focused suites: `workload_board` 9 · `workload_run` 17 · `workload_rescue` 11 ·
`provider_definition` 12 · `provider_capacity` 23 · `rc-core --lib` 759 · `workload` view 7 ·
`ui_smoke workload` 3 (both panels, the detached window, and a 360×420 narrow render) ·
`rc-i18n --lib` 68 (all three packs at key and placeholder parity, RTL asserted).

Test counts by increment: 2773 at baseline → 2790 (A2, +17) → 2818 (A1, +28) → 2841 (B's
`provider_definition` +12 and A3's `workload_rescue` +11) → 2842 (the per-run handover allowance
test, which also caught a real defect: the route requirement ignored the owner's remote setting).

**Hosted CI passed twice.** [Run 47544611741](https://github.com/afrowaveltd/RCommander/actions/runs/47544611741)
at `05fe60b` and [run 47546395901](https://github.com/afrowaveltd/RCommander/actions/runs/47546395901)
at the final head `c90d62e`: the Linux workspace job and the **native Windows** authentication-guard
job both succeeded; the two opt-in jobs (headless UI snapshots, real SFTP) were skipped, as they are
on a dispatch without those inputs. The Windows job runs natively, so Windows is covered for the
authentication guard specifically — not for the whole suite, and not for the new GUI surface.

**Not run in this continuation, and therefore not claimed:** any live provider integration, any live
inference, and the two opt-in live Codex tests. The capacity adapter sources are unchanged from
`9a29a53`, where the live payload is recorded, but that is continuity rather than fresh evidence.

### Known risks and honest gaps

- **The GUI workload loop does not exist.** The status view is a complete read-and-control surface
  over durable records, but no code in `rcommander` calls the executor to start a workload. Building
  that loop is the largest remaining piece of Priority A and the prerequisite for an automatic
  handover triggered by a live capacity reading.
- **`eligible_replacements` decides "another account" from a label.** `ProviderConnection.account` is
  the owner's own label, not a proven identity, so two connections with the same account text are
  treated as the same account and two with different text as different accounts. That is the intended
  conservative direction — a shared-quota risk is only ever *under*-stated when the owner leaves the
  label empty — but it is a label, and the plan's "shared versus independent quota groups" (39.2) has
  not yet been implemented beyond reporting `quota_ids` on a `Replacement`.
- **The rescue prompt is not yet budget-checked against a model's context.** `MAX_REPLY_BYTES` bounds
  the reply; the prompt is bounded only by the size of the workload record. A workload with hundreds
  of steps would produce a long prompt, and the caller's dispatch path is what currently limits it.
- ~~The handover allowance was per click rather than per run.~~ **Fixed:** `Model.workload_handovers`
  now holds one `HandoverLedger` per workload for the life of the application, so pressing the button
  twice cannot walk a workload through a list of providers. Fixing it also exposed a real defect: the
  routing requirement did not carry the owner's `allow_remote_models` value, so while the
  per-destination permission permitted a remote endpoint the router refused it, and a review of a
  remote-only set of candidates would have shown nothing. Both are covered by a test now.

### Next concrete executable step

Build the GUI-driven workload run loop, then wire it to the board:

1. A `model/workload_run.rs` holding at most one active `Session` per workload, taken on a worker
   thread with the existing cancellation and polling pattern used by `ops_runner` and the chat.
2. A `HandoverLedger` owned by that run (not by a click), so the bound is per run as intended.
3. An installed `rc_core::provider_capacity::Reader` — the `CapacityPlanner` seam already exists —
   so the first *real* capacity reading can pause a GUI workload. This is the item the Phase 25.11
   A1 investigation listed as "still open" and it is still open.
4. Then the DeepSeek connection kind and declarative adapter, which together are the prerequisite for
   Priority C and for the balance reader that was deliberately not implemented without them.

## 2026-12-05 — Workspace recovery onto the internal disk

The USB volume holding the previous worktree (`/mnt/PROGRAMMING`, `/dev/sdh2`, NTFS over
`fuseblk`) began returning `Input/output error` during the final verification round: rustc died with
`SIGBUS`, Cargo could not write a fingerprint file, and plain `printf`/`dd` to fresh files failed
too. Twenty recovery probes over ~160 s did not restore it. Nothing was lost — the tree was clean
and all three commits were already pushed — but the repository could not be written to.

Work moved to the pre-existing internal-disk checkout `/mnt/VM_SSD_240GB/Programming/RCommander`
(`/dev/sdb2`, healthy). That checkout was clean on `feature/progressive-workspace-analysis` at
`f792719`; it was fetched and a tracking branch `development/saturday-workspace-followup` was
created at `391bf2a`, which is the pushed head. No branch was deleted, reset or force-pushed, and
the original `feature/progressive-workspace-analysis` checkout is intact as a ref. The two detached
scratch worktrees under `~/.cache` were left untouched, and they are unreachable while the USB
volume is down.

### Verification at the pushed head `4617eaa`

Rust 1.97.1, Linux x86_64, isolated configuration directory: rustfmt passed; workspace tests
reported 2773 passed, 0 failed and 13 ignored; all-target tests reported 2750 passed, 0 failed and
13 ignored; strict workspace Clippy passed; the release build passed; and the Windows GNU
cross-check of `rcommander --all-targets` passed. The two opt-in live Codex tests also passed at
this revision, and the adapter sources are byte-identical to `9a29a53` where the full live payload
was recorded.

The earlier failures on this checkout were a stale-artifact mixture, not a source defect: 73.1 GiB
of artifacts from an earlier toolchain made `rust-lld` report `undefined hidden symbol: anon.…llvm.…`
when linking test binaries that depend on `rc-runtime`, while release, Clippy and the Windows
cross-check passed on the same tree. `cargo clean` (ignored build output only) and a full rebuild
produced the clean result above. No source file was changed to obtain it.

### Priority A2 — the application-facing capacity handover

`resume_on_route` had no caller outside its own test. `rc_runtime::workload_run` now calls it the
way an application would: `hand_over` reads the pause from the durable record, refuses every
destination this run already tried (`HandoverLedger`, default allowance one automatic handover so a
run cannot walk through a list of providers), keeps the destination-bound permission in the
caller's closure, and returns `Resumed`, `NoEligibleDestination` or `AllowanceUsed` instead of a
bare boolean. `reason(&StopReason)` keeps `Cancelled` and `CapacitySuspended { provider }` as
different variants, and `status(&Session)` renders progress, the last provider, the pause, the next
ready step and the blocked steps. Eight focused tests pass.



Branch `development/saturday-workspace-followup`, starting revision `105d4e9` (which
matches the verified remote head) in the existing worktree at
`/mnt/PROGRAMMING/Other projects/RCommander`. The tree was clean and the branch in sync
with `origin` before any change, so no recovery action was needed and no new checkout was
created. Two detached scratch worktrees under `~/.cache` hold uncommitted experimental
diffs from the previous session; they were inspected, left untouched and are not part of
this branch.

Commits in this continuation:

| Revision | Scope |
| --- | --- |
| `b10b8e2` | Owner decisions on agent success and resolution procedures (Phase 25.12, Markdown only) |

**Phase 25.12 recorded first**, deliberately, so the owner decisions survive any
interruption: the conduct verdict and the artifact state as two independent recorded facts
with "Compliance is not a limitation of success. Compliance defines success."; the
exhaustive obstacle-category library with its safe default branch; the Manager's
assignment review, the four owner choices and the versioned approved assignment; the
boundary between application safety and content preference; and the layered prompt
contract. Each part names the existing infrastructure it extends rather than creating a
parallel one, and two cross-references were added inside 16.16–16.21 and 16.27–16.30.

**Phase 25.11 B**, the local rescue worker, contributed its deterministic half in
`rc_core::rescue`: `inspect` reads a durable record and reports confirmed steps, unfinished
steps with their real state, operations with unknown effects, the provider label, any capacity
pause and the next ready step; `deterministic` turns that into a proposal that always exists
because it is derived. `review` checks what a model wrote against the record and refuses
unverified success, discarded work, an expanded assignment, an invented step and a replay of an
unknown external effect, returning the deterministic proposal with the refusal attached instead
of leaving the owner with nothing. Ten focused tests pass; no model call produces a claim yet.

**Phase 25.11 A1** then extended rather than replaced the existing capacity work. The
provider-neutral `Report` now carries the whole 25.11.1 record — windows with their own
durations and resets, the provider's own credit text, the provider-named exhaustion kind,
`ordinaryUsageAllowed`, and freshness — while the executor's threshold still acts only on
the narrow `Snapshot`. A provider verdict outranks a percentage it also reported, and
provider-stated exhaustion without a share becomes `Snapshot::exhausted` rather than a
fabricated percentage. The Codex adapter reads `account/rateLimits/read` through the
documented protocol with `excludeResetCreditDetails`, and the live run against the
installed `codex-cli 0.174.0` reported the account's real state (primary 0% remaining,
secondary 42%, no credits, ordinary usage not allowed) without purchasing or redeeming
anything. `CapacityPlanner` connects such a reading to the executor's own planner seam.

A DeepSeek API balance adapter was investigated and deliberately not implemented: the
documented balance endpoint needs a DeepSeek API connection kind and credential that this
build does not have, and DeepSeek models currently arrive through the local Ollama daemon,
which meters nothing. That is recorded as a Phase 26 prerequisite, not a capacity gap that
could be filled with an invented number.

## 2026-12-05 — Saturday assignment

Worktree `RCommander-saturday`, branch `development/saturday-workspace-followup`,
based on PR #73 at `f792719`. The original checkout contains pre-existing
uncommitted work. The roadmap increment records the owner's communication,
speech and restart decisions. It changes Markdown only.

The pushed code revision is `027a0d6`. Implementation commits in order are
listed below.

| Revision | Scope |
| --- | --- |
| `585ef69` | Owner roadmap decisions |
| `cb7cb8c` | Separate reasoning output and bounded range recovery |
| `8fe9161` | Edit intent across checkpoint recovery and reviewed disclosure |
| `2722cf9` | Provider-fit evidence, context and pricing in live routing |
| `0e6c09e` | Durable capacity pause and owner threshold |
| `66b7dbb` | Settle cancelled metered analysis before continuing |
| `f0dbcd8` | Eligible replacement through the existing router |
| `4bdeafc` | Correct UI fixture scheduling, enum size and Windows proxy warning |
| `71a6dde` | Refuse malformed edit reports before confirmation |
| `b47db29` | Preserve original conflict baseline and verify the actual copy version |
| `027a0d6` | Pass the owner-configured warning through the existing executor resource input |

The local final gates passed. Workspace tests reported 2,732 passed and
11 ignored. All-target tests reported 2,709 passed and 11 ignored. Rustfmt,
strict Clippy, release build, Windows GNU all-target compilation and native
executable linking all exited zero on Linux. Native Windows verification is
running on the code revision above. [Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/47511352145),
[Wallet regressions](https://github.com/afrowaveltd/RCommander/actions/runs/47511351417).

The owner threshold follow-up passes the settings value through the existing
executor resource input. The fixture loads 15 percent and suspends the run at
12 percent. All nine focused runtime and replacement tests passed.

The reasoning fixture reproduced two empty length stops at 768 and 2,048
tokens. The Ollama fixture reproduced dropped reasoning. Both focused suites
now pass after adapter and recovery changes. The Windows GNU compile check
passed. Logs sit under `/home/sa-admin/.cache/rcommander-saturday-build/evidence`.
The isolated live `flint:latest` test confirmed 450 of 46,249 bytes in 787.16
seconds. It proposed changing `MODE=old` to `MODE=new` in the first report, then
exhausted the bounded reserve on a later range. The log's summary line was
inaccurate when any prefix was confirmed. The test now prints the exact
confirmed count, and neither file was written. See `live-flint.log`.

The second live model, `gemma:latest`, read all 46,249 bytes in 224.91 seconds
but produced malformed JSON, so the review refused the proposal and the
live test failed. The new red fixture reproduced confirmation of a range with
a malformed proposal. The worker now refuses such a report before checkpoint
confirmation. See `live-gemma.log` and `red-malformed-report.log`.

The third live model, `granite4.1:8b`, confirmed all 46,249 bytes in 1,144.75
seconds. Review refused a no-op replacement and the fixture failed at that
step. Both files stayed unchanged. See `71a6dde-live-granite.log`.

Two red fixtures showed that checkpoint recovery and reviewed remote approval
lost the scoped edit instructions. Both now pass, and the full Linux chat suite
passed 126 tests with 1 ignored. The PowerShell 7.7.0 public parser consulted
module availability during parsing, so no validator row was added.

Three further fixtures exposed copy-review defects. Applying a copy edit
could hide an independent change to the original. Applying during inference
could discard the live snapshot. Fresh analysis was also refused when the
copy size differed from its intake size. The fixes preserve the promotion
baseline, protect active analysis and revalidate the newly analyzed version.
The focused workspace editing suite passed 9 tests with 1 ignored.

The edit revision's all-target suite reproduced the old Stop/Continue race
once while a stopped routed worker held the ledger. The cancellation
regression now blocks admission until that worker settles. The focused chat
suite passed after the change.

The combined gate run at `66b7dbb` found a separate UI harness race plus a
strict Clippy enum-size error and a Windows-only unused proxy fallback.
The fixture now steps until the inference thread settles, the router boxes
its explanatory data, and the fallback is constructed in its supported
build. Exact-head results go in ImplementationStatus.

Live routing now reads owner-entered context, prices, priority and a timed
credit reading from the catalogue. The 13 focused routing tests passed.
Configured route order remains the default. Actual provider balance adapters,
cache forecasts and the settings wizard for the new fields remain open.

Phase 25.11 now persists a structured capacity pause in the existing journal
before admitting another step. The deterministic continuation fixture verified
workload recovery with no model and no replay. The headless handover entry
point reuses the router to admit eligible replacements after reconciliation.
The test proves approval for the exhausted connection cannot authorize the
alternative. Next Phase 25.11 step is to connect a real adapter's read-only
capacity readings and invoke this entry point from the application with
destination-bound permission evidence. Local rescue remains pending.

## 2026-12-04 Phase 16.10c.4 completion and 16.10c.5 integration

| State | Detail |
| --- | --- |
| Branch | `feature/progressive-workspace-analysis`, local == `origin` at `fcd97c6` on entry |
| Start | clean tree; nothing to reconcile |
| Commits | `3f6b467` validation core · `dc785b2` validation in the review · `05b4523` chat surface · `c59b473` Phase 25.11 roadmap · `8a13d51` live acceptance · plus the record commit ending this section |
| Verified on | Linux x86_64, Rust 1.97.1 |

### 1. Approved candidate validation (the recorded next step, now done)

`rc_core::validate` grew a plan/outcome contract beside the existing in-process
parsers: `plan()` says whether a file gets a parser, a syntax-only program, or an
explicit "no check" with its reason; `run()` executes it with a deadline and a
cancellation flag. The external table is fixed in code (bash -n, node --check, a
Python compile), never read from configuration or the project, because a project
that can name the validator can make validation run its code. The runner is
`env_clear`ed, shell-free, scratch-directory-bound, output-bounded, and checks the
candidate digest before and after. A real `bash -n` over a script containing
`touch` is in the suite and proves the marker never appears.

In the review the owner asks for one check, sees the command first, and confirms a
program check separately; the result is bound to the candidate digest and stops
applying when the ticks change what would be written.

### 2. Chat-surface integration (16.10c.5)

The chat panel now carries propose → review → send-back, each running the existing
command, with the review step disabled until confirmed findings exist and a line
saying why. Tested on the real surface in en/cs/ar.

### 3. Roadmap: Phase 25.11 recorded (not implemented)

Interchangeable providers, capacity handover, rescue worker, recovery without any
model, reuse map and ten failure scenarios. The Codex part is verified against the
**installed** `codex-cli 0.174.0` protocol schema rather than documentation alone.
Nothing in 25.11 is implemented and no test asserts it.

### Verification actually run

`cargo fmt --all --check` clean · workspace `--all-targets` under an isolated
`RCOMMANDER_CONFIG_DIR`: see the record commit for the exact count · workspace
clippy `-D warnings` clean · release build exit 0 · Windows GNU `--all-targets`
check exit 0 (compile only) · live local-model run recorded. Logs:
`target/workspace-validation-evidence/`.

### Live acceptance result, stated plainly

The opt-in live test ran against the installed local model for 231 s and produced
**no usable range report**: the model spent the whole output reserve on hidden
reasoning (`content=0, done=length` at both 768 and 2048 output tokens), so the
engine confirmed 0 of 46,249 bytes and reported exhaustion. Nothing was written.
A direct HTTP probe with a larger budget answers, so the model and transport work
and the gap is the reserve. The defect is in the plan backlog with its
reproduction; it is not claimed as fixed.

### Native Windows: 19 failures found, all fixed and verified

The branch's first hosted Windows run failed nineteen workspace tests — paths that had
only ever been verified on Linux. Each fix followed a diagnostic added for it:
a message that dropped its reason (`6c65a04`), a store that read back a record while
the staged handle was still open (`484cb10`), a ten-second wait on a two-core runner
(`e1240df`), a Windows path spelling compared with the manifest's (`3f88e2d`), and a
read handle without `FILE_SHARE_DELETE` plus a snapshot that outlived the write
(`62317dc`, `380d879`). Head `380d879` is green on both hosted Linux and native
Windows gates.

### Still open, in order

1. **Reasoning-aware output reserve** — the live blocker above. Reproduce the
   empty-length reply in a test, then size the reserve from the declared reasoning
   budget (or grow it past `context/2` when a model stops on length with no
   content).
2. ~~Native Windows runtime acceptance~~ — **done** on `380d879`: the Windows gate
   runs the chat and workspace tests natively and passes.
3. **PowerShell candidate validation** — no `pwsh` row in the external table yet,
   so `.ps1` honestly reports "no check".
4. **Hosted CI** on the pushed branch, then the pull request against `main`.

### Exact next step

Implement 1: a failing test that replays `content=0, done=length` for a model
whose capability evidence says it thinks, then a reserve that accounts for that
reasoning, with the live test re-run against `flint:latest` to see whether a
proposal appears.

## 2026-12-04 Phase 16.10c.4 — scoped workspace editing (continuation)

Session that resumed the interrupted agent. Three increments, each committed and
verified on its own; this section supersedes the "still unfinished" list of the
section below, which is kept for the recovery record.

| State | Detail |
| --- | --- |
| Branch | `feature/progressive-workspace-analysis` (5 commits ahead of `origin` at the start) |
| Start | `dcdc7b1`, dirty tree from an interrupted session |
| Commits | `8570222` review obeys the displayed selection · `06885e1` its record · `948aa4a` edit-proposal module · `95b518c` scoped editing · `2808082` its record · `ee99aa2` handover · `16cc946` refusal-path tests · `178de42` their record |
| Tree | clean; nothing pushed |
| Verified on | Linux x86_64, Rust 1.97.1 |

### Increment 1 — the review decides what is written (`8570222`)

The red test `applying_the_workspace_review_obeys_the_displayed_file_selection`
had two independent causes: the Apply button was drawn below the dialog (a
vertical separator inside a horizontal layout takes the whole height offered), and
`apply_workspace_approved` rebuilt its own review, ignoring the dialog's ticks.
Both are fixed; `apply_workspace_review(&review)` is now the only path, and
`ReviewItem` carries the hashes it displayed so a file that moved on is refused.
`Diff::apply_selected_preserving` keeps CRLF through a partial hunk selection. The
transaction now uses a private (0700) directory, flushed backups, a guarded
manifest publication and a staged, flushed, version-rechecked target replacement
that preserves the file's permissions. Details and the reasoning about umask 0002
destinations are in the commit message.

### Increment 2 — the edit-proposal module (`948aa4a`)

`crates/rc-runtime/src/workspace_edits.rs` existed as an unwired draft and needed
serde's derives, which rc-runtime did not depend on. Declared, verified, and
extended with two tests for the refusal paths the draft had not covered.

### Increment 3 — scoped editing of the copies (`95b518c`)

`chat_send_workspace_edits` runs the analysis as ranges with an edit instruction;
`chat_review_workspace_edits` assembles candidates and opens the existing review
over them. Approving writes the **working copies**; the originals stay a separate
promotion review, which is what the plan requires. `ReviewKind` keeps the two
messages and audit origins apart. Findings are revalidated against the copies and
the workspace identity before use, candidates are staged (never written over a
copy), manifest names that escape the staging directory are refused, and non-UTF-8
copies are refused rather than corrupted. The row menu exposes both steps in all
three locales.

### Verification actually run

`cargo fmt --all --check` clean; `cargo test --locked --workspace --all-targets`
with an isolated `RCOMMANDER_CONFIG_DIR` → 2,674 passed, 0 failed, 10 ignored;
`cargo clippy --locked --workspace --all-targets -- -D warnings` clean;
`cargo build --locked --workspace --release` exit 0;
`cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets`
exit 0 (compile check only). Logs are in `target/workspace-edit-evidence/green-*.log`,
next to the red logs from the interrupted session. **Not run:** a live local-model
end-to-end edit, native Windows runtime acceptance, and the hosted CI gate (nothing
was pushed).

### What is still open, in dependency order

1. **Optional approved validation of an edited copy.** The review shows the
   existing syntax verdict and runs nothing; a separately approved linter/parser
   pass on the staged candidate does not exist yet. This is the next step the plan
   names for 16.10c.4.
2. **Live local-model run.** Every claim here is from synthetic providers. A small
   model proposing a coherent edit of a large script, and a large script crossing
   several ranges, is still unproven outside the fixtures.
3. **Native Windows runtime acceptance** for the review, transaction and edit
   paths. The cross-compiled check is not a runtime run.
4. **16.10c.5 integration polish:** the edit review is reachable only from the row
   menu and the commands, not from the chat panel; localized coverage is shown in
   the review but the chat panel does not summarize an edit pass.
5. **Hosted gate.** No push was made, so the authoritative CI run is pending.

### Exact next step

Implement the approved validation step for an edited copy: offer the existing
`rc_core::validate` verdict for the file type on the staged candidate, let the
owner approve the pass explicitly, show its output in the review, and never execute
the file. Then record the live local-model and Windows runs.

---

## 2026-12-04 Phase 16.10c.4 (first half) — the review decides what is written

The previous agent was interrupted by a usage limit mid-implementation. Its
uncommitted work was preserved, inspected and completed rather than reset; the
recovery copy of the pre-work tree is described at the end of this section.

| State | Detail |
| --- | --- |
| Branch | `feature/progressive-workspace-analysis` |
| Start | `dcdc7b1`, working tree dirty (3 modified, 3 untracked) |
| Commit added | `8570222` (code + its verification section), documentation follows in the next commit |
| Tree | clean; the two unwired drafts named below remain untracked on purpose |

### The interruption and what it hid

The failing command was
`cargo test --locked -p rcommander --lib applying_the_workspace_review_obeys_the_displayed_file_selection`,
failing at `assert_eq!(ui.state().2, DialogAction::Close)` with
`left: None, right: Close` and an empty status. The recorded log is
`target/workspace-edit-evidence/red-ui-selection.log`.

Two separate defects produced that one symptom, and the status line implied
neither:

1. **The click never reached the button.** A vertical separator inside a
   horizontal layout takes the whole height it is offered
   (`egui::Separator` uses `available_size_before_wrap().y`), so the review row
   grew to the entire remaining height and drew Apply/Cancel at y=804 in an
   800-pixel harness — below the dialog. Diagnosed by dumping the accessibility
   tree with bounding boxes: the button was present, named, and off screen.
2. **Even a successful click would have written the wrong thing.**
   `apply_workspace_approved` rebuilt the review inside the model and ignored the
   file and hunk ticks the dialog owns, so unticking a file changed nothing.

The earlier red log `red-ui.log` shows a third issue the previous agent had
already fixed and this increment keeps: the tick boxes had no accessible name, so
the harness refused the frame before the test could interact.

### What changed

- `Model::apply_workspace_review(&WorkspaceReview)` — the displayed review is the
  only source of truth. `apply_workspace_approved` is now the wrapper that applies
  the pre-ticked review.
- `ReviewItem::original_version` / `copy_version` — the hashes the review saw, so
  `Change::require_version` can refuse a file that moved on between review and
  click. `assembled_bytes` refuses rather than guesses.
- `Diff::apply_selected_preserving` — a partial selection is replayed from the
  source bytes, so CRLF stays CRLF; `apply_selected` stays for text-only callers.
- Transaction: private (0700) transaction directory, flushed backups, guarded
  publication of the manifest, staged-and-flushed target replacement that
  re-checks the version before the rename and preserves the target's permissions.
  The guarded placement is deliberately not used for user targets (the commit
  message records the umask-0002 reasoning).
- `ui::dialogs::workspace_review` — bounded review row (`REVIEW_ROW_HEIGHT`) and
  accessible names on the tick boxes.

### Verification actually run

Linux x86_64, Rust 1.97.1, revision `8570222`: `cargo fmt --all --check` clean;
`rc-core` transaction 8 passed, diff 24 passed; `rcommander` workspace review 13
passed; the targeted UI test 1 passed; `cargo test --locked -p rcommander --lib`
742 passed / 0 failed; `cargo clippy --locked --workspace --all-targets -- -D warnings`
clean. Logs: `target/workspace-edit-evidence/green-*.log`. No native Windows
runtime run was performed for this increment; the code paths used (`tempfile`
persist, `sync_all`, guarded placement) are already exercised on Windows by other
suites, but that is an argument, not evidence.

### Still unfinished in 16.10c.4

`crates/rc-runtime/src/workspace_edits.rs` and
`crates/rcommander/src/model/chat/tests/workspace_editing.rs` are drafts from the
interrupted session. Neither is declared in a module tree, so neither is compiled:
they are test-first material for the next half of 16.10c.4, not delivered
functionality. `chat_send_workspace_edits` and `chat_review_workspace_edits` do not
exist yet.

### Exact next step

Declare `pub mod workspace_edits;` in `rc-runtime`, run its two unit tests, then
wire `chat_send_workspace_edits` / `chat_review_workspace_edits` to the existing
progressive workspace ranges and the review completed in `8570222`.

### Recovery note

The interrupted tree was copied to `/tmp/rc-recovery-1796416127` (patch, status,
the three untracked files and the evidence logs) before any edit. Nothing was
reset, discarded or overwritten.

---

## 2026-12-04 assignment V — executor hardening and real runtime integration

Starting revision `e6b144a674469aa06cd6944cb2cbc55685da8618`, clean tree, equal to `origin`.

| Commit | Delivered behaviour |
| --- | --- |
| `abb8d53` | Five executor defects, each reproduced first: resources never evaluated, five persistence results discarded, a cancellation treated as success, tool presence treated as authorization, and a constructor that fabricated evidence for every criterion. |
| `7179424` | Four real runtime capabilities over existing services, authorization through the real policy engine, and a three-step workload that produces a reviewed artifact, is inspectable mid-run and resumes without repeating verified work. |

### The two things worth reading in the code

`executor::run_step` now enforces this order and nothing may skip a step: dependencies,
capability, **authorization for every operation before any runs**, resources (declared total
then measured spend), approval, pre-checkpoint, operations, **verifier judgement**,
post-checkpoint. A refusal in the first five leaves the step `Pending` with nothing recorded.

`runtime_tools::PolicyAuthorizer` is the seam that makes "authorized" mean the application's
own decision rather than the executor's opinion: it asks `rc_core::policy`, and
`auth_decision` maps the verdict faithfully — `NeedsApproval` never becomes permission.

### Verification

`cargo fmt --all --check` clean · `cargo test --locked --workspace` 2,637 passed, 0 failed,
10 ignored · `--all-targets` 2,615 passed, 0 failed, 10 ignored · strict Clippy clean ·
release build exit 0 · Windows GNU cross check and cross test link exit 0.

### Still open, in dependency order

1. **Priority 3 — provider fit in the router.** `provider_fit` exists and is tested but the
   live router still does not consult it. The configuration fields the assignment names
   (input/cached-input/output price, credit, remaining quota, reset time, manual priority) do
   not exist in `ModelCatalogConfig` yet, and adding them is the prerequisite rather than the
   wiring itself.
2. **Priority 4 — configurable context per model.** The assembler and the `context_tokens`
   field already exist; the settings surface, the distinction between provider maximum and
   configured capacity in the UI, and the connection to workload execution do not.
3. **Priority 5 — the agent office.** Not started. Roles, task board, wallet and scheduler
   contracts are untouched; the executor, journal, knowledge store and context assembler it
   would be built on are stable and tested.
4. **Priority 6 — remaining chat usability.** Test Model parity against a live provider,
   provider/model recovery guidance, small-window and detached-window layout, and the context
   configuration UI. No Linux UI acceptance run was performed this assignment.
5. **A UI surface for workloads.** Progress is inspectable through `executor::progress` and
   the journal; no window shows it yet.

### Integration units

Seven units were described in the previous handoff and are unchanged by this one; this
assignment adds no new unit boundary, because both commits belong to the existing
"workload journal and executor" unit and its successor. The critical warning still holds:
`8d09565`, `7458d1f` and `cf892c6` ship together, and `a83d7a3` + `abb8d53` ship together —
the first of each pair carries defects the second fixes.

---

## 2026-12-04 assignment IV — journal leases, executor, knowledge, context, replacement

Starting revision `a0906f10ce2618e427c531ba909a4a7976dbc896`, clean tree, equal to `origin`.

| Commit | Delivered behaviour |
| --- | --- |
| `cf892c6` | The journal lease became an ownership claim: no displacement of a live writer, one winner per takeover race, ownership checked on every save and before release, lease renewal for long work, `ContentOnly` no longer treated as confirmed durability, and a persisted verdict so a restart reconciles before building on a record. |
| `a83d7a3` | A headless executor with one enforced lifecycle: dependencies, capability, resources and approval before the pre-checkpoint; typed evidence before completion; an unknown effect blocks its step and is never replayed; automatic, semi-automatic and step-by-step share the same lifecycle. |
| `05b1532` | Durable knowledge records that separate observed knowledge from model suggestions, keep stale records as evidence while refusing to read them as current, and a deterministic context assembler where mandatory material is either present or a refusal. |
| `c939d4b` | The end-to-end replacement demonstration: provider A does two steps and vanishes, the journal holds the state, reconciliation avoids replay, provider B is evaluated independently, receives a fresh context and finishes — with no verified work repeated. |
| `b569c59` | Provider fit evaluated from known facts as refused / suitable / suitable-with-named-unknowns, and the two overstated destination capability fields corrected. |
| `f75d369` | Provisional analysis streaming, displayed with its own label and cleared by the commit that records the report. |

### What each priority actually produced

**Priority 1** found its own bug while being fixed: takeover-by-elapsed-time let two racers
both win, and the first fix still failed because the lease age was read from the file's
modification time instead of the claim's own timestamp, so a freshly written claim looked
stale whenever the caller's clock was ahead. Four tests exist for that alone.

**Priority 2** is the principal deliverable and the seam for everything after it. The
executor is `rc-core::executor`; it takes a `Planner`, a set of `Tool`s and a `Mode`, and it
enforces the order rather than documenting it.

**Priorities 3 and 4** are additive and dependency-free by design: no vector store, no new
crate, deterministic retrieval and deterministic selection.

**Priority 5** is the architectural milestone. Its most useful finding was a real gap: a
blocked step could not be reconciled at all, which left an unknown outcome permanently
unresolvable. `Blocked` is now an accepted starting state for `reconcile_step`.

**Priority 6** deliberately does not choose a model. It answers "would this one do, and what
do I not know", which is what the existing router and the executor need.

**Priority 7** closed the streaming gap and left the rest listed below.

### Verification

`cargo fmt --all --check` clean · `cargo test --locked --workspace` 2,617 passed, 0 failed,
10 ignored · `--all-targets` 2,594 passed, 0 failed, 10 ignored · strict Clippy clean ·
release build exit 0 · Windows GNU cross check and cross test link exit 0. No native Windows
run, no live provider, no hosted CI.

### Still open

- **Priority 8, the agent office, was not started.** Nothing was added to it, and the roles,
  wallet, scheduler and task-board contracts are untouched.
- **Priority 7 remains partly open**: configurable context capacity per model in the chat
  settings, Test Model parity against a live provider, provider/model recovery UX, and the
  small-window and detached-window layout work. The reasoning work from the previous
  assignment is preserved and the streaming gap is closed.
- **`provider_fit` is available but not consulted by the live router.** Credit balances,
  cached-input prices and cache affinity are not configured facts anywhere yet, and inventing
  them is exactly what the module refuses to do.
- **Windows file identity** is still unavailable by design; the stable-Win32 fix is documented
  and needs a native session.
- **Destination relaxations** remain a decision, not an implementation. The proposal in
  [Docs/DestinationRestrictions-2026-12-04.md](Docs/DestinationRestrictions-2026-12-04.md) now
  records that `RENAME_EXCHANGE` and `ReplaceFileW` do not by themselves establish
  compare-and-swap semantics, and that the remaining concurrent-writer and rollback races are
  unresolved.

### Integration units prepared, not opened

Six reviewable units sit on this branch, in dependency order:

1. **PR #65** — unchanged, the base. Keep it separate.
2. Reviewed disclosure and replacement — `ff468f7` … `f5d7498`, `492e5a1`.
3. Bounded directory documentation — `c0defd9`.
4. Destination capabilities and the proposal — `80248f8`, corrected later by `b569c59`.
5. Workload journal — `8d09565`, `7458d1f`, `cf892c6` **together**; the first of those alone
   carries seven defects and the second six more.
6. Executor, knowledge, context and the replacement demonstration — `a83d7a3`, `05b1532`,
   `c939d4b`; these depend on unit 5.
7. Provider fit and provisional streaming — `b569c59`, `f75d369`.

No pull request was opened and nothing was merged: the base topology involves PR #65, which
the owner controls. The command is
`gh pr create --base <review-base> --head review/remote-original-analysis --draft`.

---

## 2026-12-04 assignment III — workload journal hardening and provider reasoning

Starting revision `b43de0a889d8956f508e1e8225aadd3b356d812f`, clean tree, equal to
`origin`. Two commits:

| Commit | Delivered behaviour |
| --- | --- |
| `7458d1f` | Every workload transition is transactional; the record is flushed before publication and its durability is a reported verdict; record names are collision-free and identity-checked; a stale or concurrent writer cannot lose an update; interrupted steps keep the state they came from and stay discoverable; evidence is typed and tied to its criterion; credential-shaped text is scrubbed. |
| `ed24f6d` | Provider-supplied reasoning is carried, shown collapsed by default, and kept out of the answer, the copy and the history. |

### Priority A: seven defects, reproduced before they were fixed

An independent inspection found the earlier workload journal mutated state outside its
transaction in seven places, never flushed the temporary file before renaming, mapped
`a/b` and `a_b` to the same record name, had no writer coordination, lost interrupted steps
from the recovery scan, accepted any nonempty string as proof, and could persist a
credential. Each was reproduced with a failing test first. 35 tests now cover the module,
including per-transition rollback assertions on both memory and disk.

Two things are worth reading in the code rather than the summary:

- `Session::transact` distinguishes *"the disk did not change"* (roll back memory,
  `NotPersisted`) from *"the disk changed but durability is unconfirmed"* (keep the disk's
  state, return `DurabilityUnconfirmed`, refuse further transitions until `reconcile` reads
  the record back). That distinction is the whole point of A2.
- `interrupt()` had been mutating the steps before the snapshot was taken, so its rollback
  restored the interrupted state and looked correct. The regression test that catches it
  asserts memory *and* disk after a refused write, not merely that an error came back.

`Journal::failing_writes` and `Journal::failing_durability` are `#[doc(hidden)]` test seams.
They exist because a real `ENOSPC` cannot be arranged portably and a privileged test process
can write into a directory with no permission bits. The synthesized write failure happens
before anything is written, so the "disk unchanged" contract is still exercised genuinely.

### Priority B: what was already there, and what was missing

Verified rather than rebuilt: the bottom status row already distinguishes selected, routed
and actual answering model with counts, rate and wait state; accepted Send/Continue already
collapses the analysis details; per-message and fenced-code copy already exist. The real gap
was reasoning, which the OpenAI-compatible decoder discarded.

### Verification

`cargo fmt --all --check` clean · `cargo test --locked --workspace` 2,556 passed, 0 failed,
10 ignored · `--all-targets` 2,533 passed, 0 failed, 10 ignored · strict Clippy clean ·
release build exit 0 · Windows GNU cross check and cross test link exit 0. No native Windows
run, no live provider, no hosted CI.

### Integration units prepared, not opened

The branch now holds three architectural milestones plus PR #65's head. Suggested split, in
dependency order, each independently reviewable:

1. **PR #65 (unchanged)** — this branch's base. Do not merge it together with the rest.
2. **Reviewed disclosure and replacement** — commits `ff468f7` … `f5d7498` on the earlier
   history plus `492e5a1`: remote inference authorization, reviewed overwrite with verified
   backups, the backup index and restore.
3. **Bounded directory documentation** — `c0defd9`: inventory service and folder documents.
4. **Destination capabilities and the proposal** — `80248f8`: capability split, directory
   flush, the written owner proposal. The proposal needs a decision, so this unit can land
   without one.
5. **Workload journal** — `8d09565` + `7458d1f`: the record, then its hardening. Ship the
   hardening with it; the first commit alone has the seven defects.
6. **Provider reasoning** — `ed24f6d`.

No pull request was opened and nothing was merged: the base topology involves PR #65, which
the owner controls, and opening a stacked PR against the wrong base would make the review
harder rather than easier. The exact command is
`gh pr create --base <review-base> --head review/remote-original-analysis --draft`.

### Still open

- **Priority C (executor), D (knowledge), E (context builder), F (provider-switch
  demonstration), G (office)** were not started. The journal is the seam the executor would
  use; its API is now safe to build on.
- **Destination relaxations** remain a decision, not an implementation; the proposal and the
  tests a future change would need are in
  [Docs/DestinationRestrictions-2026-12-04.md](Docs/DestinationRestrictions-2026-12-04.md).
- **Windows file identity** is still unavailable by design; the stable-Win32 path
  (`GetFileInformationByHandle` through an explicit binding) is documented as the fix and
  needs a native session to verify.
- **`durable_placement` and profile-backup availability** in
  `staged_output::capabilities` are still reported more confidently than measured: the
  directory flush is attempted and reported, but "this filesystem honours it" is not
  measured, and `backup_in_store: true` is a policy statement about the profile directory,
  not a probe of it. Both are on the list for the destination follow-up.

---

## 2026-12-04 extended assignment

Starting revision `3a850dd25abbad4406aa6f653ccd2c257f93502e` on
`review/remote-original-analysis`, clean tree, equal to `origin`.

| Commit | Delivered behaviour |
| --- | --- |
| `492e5a1` | The replacement's copy is its own authorized creation, indexed in a profile store with fingerprints, identity and metadata; a preserved version can be restored through the same reviewed workflow; file identity is separated from content equality; verification moved after staging; permission bits preserved. |
| `c0defd9` | A headless bounded directory inventory (depth, entries, bytes, time, filters, exclusions, cancellation, progress, deterministic order, links never followed) and a folder-documentation workflow that reads at most twelve files and keeps measurement, source text and non-coverage distinct. |
| `80248f8` | Destinations described by capability rather than by one refusal; the directory entry is now flushed after placement and the flush is reported; the earlier sticky-bit proposal withdrawn with its reason and replaced by a three-option proposal. |
| `8d09565` | A headless workload journal: prepare refuses without acceptance or a durable record, complete refuses without evidence, an unpersisted transition does not happen at all, and interruption is classified instead of replayed. |
| `14e87e6` | A Windows cross-compilation defect (unstable `windows_by_handle`) corrected by reporting no file identity on Windows, documented as a gap. |

### What was actually verified

`cargo fmt --all --check` clean · `cargo test --locked --workspace` 2,528 passed, 0 failed,
10 ignored · `--all-targets` 2,505 passed, 0 failed, 10 ignored · strict Clippy clean ·
release build exit 0 · Windows GNU cross check and cross test link exit 0. No native
Windows run, no live provider, no hosted CI. Details in
[ImplementationStatus.md](ImplementationStatus.md).

### Owner decisions requested

1. **Destination relaxation** — three options in
   [Docs/DestinationRestrictions-2026-12-04.md](Docs/DestinationRestrictions-2026-12-04.md).
   Nothing was relaxed. Recommendation: keep the current rule, because the capability split
   now describes a shared folder as readable and analysable rather than unusable.
2. **A correction you should know about:** the previous session's sticky-bit proposal was
   wrong and is withdrawn in writing. Sticky restricts rename and unlink, not content
   modification by another authorized writer.

### The intermittent the gate found

The first hosted run failed one `rc-runtime` fixture with *"Text file busy (os error 26)"*: it writes an
executable script and runs it immediately, and a fork in that instant lets the child inherit the
still-open descriptor, which `execve` refuses. Both fixtures that run a script they just wrote now retry
only that refusal, boundedly and against the same file; a real failure still fails and no assertion
changed. Five consecutive 16-thread runs pass.

### What is not done

- **Priority D (#62) is not started.** Per-message and fenced-code copy already exist; the
  remaining work — collapsible technical details, bottom model status, auto-collapse after
  an accepted send, incremental progressive display, optional provider-supplied reasoning,
  Test Model parity, configurable context — is a UI and provider slice that should not be
  half-finished. Nothing in it was changed.
- **#58 third slice** — per-directory documents, child summaries, incremental refresh with
  source fingerprints — is recorded in the plan as outside this workload.
- **Priority E executor** — the journal exists and is tested; nothing drives a real
  multi-step workload through it yet, reconciliation against live state is not implemented,
  and resource monitoring is not invented.
- **Priorities F and G** were not started.
- **Windows file identity** is recorded as unavailable rather than guessed.

### Next concrete step

Either #62 as one reviewed slice, or the workload executor built on `rc_core::workload`,
whichever the owner prefers. Both are bounded and have their acceptance criteria written
down already.

---

## 2026-12-04 takeover review and continuation

Starting revision `b4d83c26b407c4b1b7154aaaec4e8932cedacaf8` on
`review/remote-original-analysis` (PR #65's head plus two commits). The working
tree was clean and equal to `origin`, and the review below was made against the
actual code, not the handover description.

| Commit | Delivered behaviour |
| --- | --- |
| `ff468f7` | Three workspace tests were red on the handover revision. Each asserted that `https` is an unusable provider URL after `e4449c9` made it valid; all three now pin the current contract and keep the refusal on a scheme with no adapter. Four owner-required remote-analysis scenarios gain controlled-wire regressions. |
| `ff9c3aa` | The review sentence states the exchange budget as well as the time limit, from one constant; a refused remote target carries a locale key so availability and its explanation cannot drift. |
| `f5d7498` | A reviewed overwrite now replaces the document and keeps a verified backup beside it, refusing when the destination changed after the review. |
| `51c38d1` | A folder that cannot host guarded placement is named with the obstacle and the next step, in all three languages, without relaxing any check. |

### What was wrong with the handover revision

`b4d83c2` did not pass `cargo test --locked --workspace`. The reported focused
runs were real but the full workspace gate was not green:

- `rc-core` `model_catalog::tests::a_registered_connection_is_required_once_the_registry_exists`
- `rc-runtime` `an_authorized_legacy_https_probe_does_not_add_a_catalogue_endpoint`
- `rcommander` `model::routing::tests::a_connection_is_added_with_a_free_id_and_refused_when_it_collides`

All three encoded the old rule that `https` is rejected, which `e4449c9`
deliberately changed. No network path was affected: `rc-network`'s transport
already supported TLS and already had a `cfg`-gated HTTPS test. The defect was a
stale provider-layer validator, and the missed tests were the evidence that it
had not been swept.

### What the review confirmed is sound

The reviewed-disclosure design holds up. Authorization is bound to the exact
destination, provider, model, operation, source set and a counted, time-limited
grant registered in the single egress broker; ordinary Send keeps local
inference as the default; a loopback provider is local, not remote; and
`cfg!(test)` is the only place the shipped rules are relaxed, so the tested
branching is the shipped branching apart from TLS already being required.

Four scenarios had no application-level evidence and now do: continuation after
Stop without a second review, source removal withdrawing the grant, a changed
original refused with zero provider connections, and a changed source set not
inheriting the permission. The removal test was mutation-checked — deleting the
`chat_revoke_remote()` call makes it fail.

### What remains open

- **Directory documentation is not approved scope.** Nothing exists for a
  directory inventory or a `Context.md`-style overview, and no owner decision or
  plan item authorises it. Building a traversal subsystem now would be exactly
  the scope expansion the governance rules forbid; it needs a versioned change
  with a bounded traversal and an explicit selection first.
- **Chat usability #62 is not started.** Per-message and code-block copying
  already exist in `ui/chat_window.rs`. The remaining items — compact bottom
  model status, collapsible technical details, automatic collapse after an
  accepted send — are a UI rework that should not be half-finished.
- **Destination relaxations await the owner.** Three decisions are written up in
  [Docs/DestinationRestrictions-2026-12-04.md](Docs/DestinationRestrictions-2026-12-04.md):
  sticky-bit group-writable directories on Linux, network mounts whose
  filesystem may not support `RENAME_NOREPLACE`, and a native handle-based
  implementation for direct UNC paths.
- **The remote path is only exercised over loopback in tests.** Production
  requires TLS for a non-loopback endpoint, and no test drives that branch end
  to end; `rc-network`'s `connect_tls` covers the transport separately.
- An overwrite refused because the *backup* cannot be written is guaranteed by
  ordering but not driven by a test with a real write failure.

### Verification performed

`cargo fmt --all --check` clean · `cargo test --locked --workspace` 2,466 passed,
0 failed, 10 ignored · `cargo test --locked --workspace --all-targets` 2,443
passed, 0 failed, 10 ignored · `cargo clippy --locked --workspace --all-targets
-- -D warnings` clean · `cargo build --locked --workspace --release` exit 0 ·
Windows GNU cross `check --workspace --all-targets` and cross test link exit 0.
No native Windows run, no live paid provider, no hosted CI. Details and the
disk accounting are in [ImplementationStatus.md](ImplementationStatus.md).

### Next concrete step

Owner decisions on the three destination relaxations, then #62 as one reviewed
slice. For directory documentation, a versioned change request first.

---

## 2026-12-03 evening review

Starting revision `6388d60095c24cdbb5b7c2031b85d076b82c54ad` on `main`.
The focused branch is `review/evening-2026-12-03`. The implementation is for
review before integration into `main`.

| Commit | Delivered behavior |
| --- | --- |
| `0f236d6` | An Add or Replace answer uses the displayed paths. Keep survives a new question, and removal revokes future reads and reports from the removed source. |
| `3ae7f49` | A changed source loses its checkpoint while the other files keep progressing. |
| `b900c6e` | A document's saved provenance matches its composition request. The input budget handles an oversized first report and records omitted reports. |
| `5db9f23` | New documents share the guarded staging and atomic no-replace placement used for research downloads. Create policy is checked against the actual output path. |
| `7d86bad` | Private composition checks locality before probing model metadata. Stop revokes composition and preserves confirmed analysis coverage. |

Live Linux acceptance used the existing Ollama service on `127.0.0.1:11434`,
its local text-only `gemma:latest`, two synthetic logs and an isolated
RCommander profile. After two passes, coverage was 25,803/25,803 and 31/31
original bytes. The transcript contained the three fixture identifiers and
the source files were byte-for-byte unchanged. `strace -f -e trace=connect`
observed only loopback connections in the RCommander test process. This
measurement does not cover the separate Ollama daemon. Live evidence and
focused test logs are under `target/evening-2026-12-03/`; the build and test
record is in [ImplementationStatus.md](ImplementationStatus.md).

The final Linux workspace and all-target suites passed 2,439 and 2,416 tests
with zero failures and ten opt-in skips each. The commands in the Linux UI
regression workflow ran locally with 421 passes, zero failures and seven
opt-in skips. Strict Clippy, formatting and the optimized build passed. The
Linux release executable is `target/release/rcommander`. The Windows GNU
workspace and test cross-target check passed with existing warnings in
`rc-network` and `rc-agent` test fixtures. The manual Vulkan snapshot test and
the real loopback OpenSSH SFTP test each passed separately.

### Owner acceptance

1. Use a disposable local folder with two small text files and one longer
   log. On Linux, choose an output folder you own without group or other
   writes. Include the output folder in your agent profile's permitted
   write roots. Use a configured local Ollama model.
2. Highlight one file without marks and choose **Analyze with agent**. Send
   a question, then mark the other files and send a new question. Check the
   listed paths. Navigate while the review is open and choose **Replace**.
   The answer should use the paths previously displayed. The next question
   should detect the newer selection.
3. During analysis of a large selection, stop, remove one source in the
   details and continue. Compare per-file coverage and confirm that the removed
   file stays out of the resumed requests. Use the same procedure with the
   detached chat window.
4. Ask for a document and choose **Create a document**. Review the output
   and destination. Occupy the target with a disposable existing file, choose
   automatic renaming and check that the existing file is intact. Check the
   saved sources section against the coverage shown before composition.
5. For a Windows portable ZIP, use the existing **Windows portable test
   build** workflow on an approved revision. That workflow also publishes an
   unsigned public prerelease. It requires separate owner authorization for
   publication. The assignment's Windows cross-target check is compile-only.

### Remaining work in dependency order

- Explicit remote original analysis needs a reviewed binding between the
  selected source snapshot, one provider/model, and one revocable publication
  decision. Ordinary provider construction currently uses the shared HTTP
  client, while the egress broker has no provider-inference operation. Extend
  that broker path and paging/retry fixtures before enabling a remote send.
- #58 directory inventory and one overview still need a separately approved
  scope and guarded traversal. The remaining collision and edit work includes
  reviewed overwrite, named alternative selection, and #30 versioned backups,
  alternate destination and restore. Ordinary file management keeps its
  existing paths.
- The provider-wide review remains open for external authentication and Test
  Model parity, provider-supplied reasoning display, and post-routing context
  capacity. Use controlled fixtures and separately authorized live tests.
- Continue agent-office and plugin slices after stabilizing the earlier
  workflows. No new office, plugin or public community capability was added.

---

## Historical transport and research handoff

## Revisions and evidence

This handoff continues from the PR #21 transport slice. Everything below is on
canonical `main`:

| Commit | Slice |
| --- | --- |
| `ed579ab` | Shared egress broker: authorization, destination validation, bounded DNS, audit evidence |
| `92ee48e` | MCP HTTP moved onto the shared transport |
| `c340ef2` | Typed network diagnostics and the reviewed proxy setup model |
| `4afbc04` | Rust minimum supported versions corrected (independent task) |
| `5c47e0f` | Headless research service (`rc-research`) and the `web.*` broker tools |
| `fd427a8` | Status and handoff evidence for the slice above |
| `7cda662` | Staged artifact downloads with checksums and safe placement |

Previous evidence: [PR #20](https://github.com/afrowaveltd/RCommander/pull/20) ·
[PR #21](https://github.com/afrowaveltd/RCommander/pull/21) ·
[Implementation status](ImplementationStatus.md).
The hosted gates were not run for any commit in this handoff; local Linux
verification is recorded in [ImplementationStatus.md](ImplementationStatus.md).

## Owners and contracts

- `rc-network::egress` is the single authorization point for outbound network
  access. It consumes the existing `rc_core::policy` decision and a registered
  `EgressGrant`, validates the resolved addresses, pins them for the transport
  and records evidence in the existing audit log. **Do not add a second policy
  engine, grant store or audit sink below it.**
- `rc-network::dns` owns name resolution: one shared bounded pool, a polled
  lookup handle, and a late answer that can never be dialed.
- `rc-network::http` still owns connection, TLS, framing, deadlines and bounded
  I/O; it now also exposes request header options, bounded response headers and a
  response stream a protocol adapter can stop early.
- `rc-network::diagnostics` owns typed network results and corrective actions.
  `rc_runtime::proxy_setup` owns the reviewed proxy workflow model. The settings
  interface is not built yet.
- `rc-agent::http` owns MCP's HTTP protocol specifics only (session id, protocol
  version header, JSON versus event stream, 401/407 distinction). It has **no**
  TCP or framing code, and it should not regain any.
- `rc-research` owns research contracts, extraction, evidence and the cache.
  `rc_runtime::ResearchTransport` is the only seam to the tool broker.

A caller pattern that matters:

```rust
// 1. The runtime admits the caller; a caller can never mint its own session.
let session = broker.admit(
    CallerScope::new("agent:researcher")
        .with_task("task-42")
        .allowing(&[WebOperation::Fetch, WebOperation::Search]),
);
// 2. A human (or a reviewed default) registers a bounded grant.
broker.grant(
    EgressGrant::new("docs", "read the official documentation", &[WebOperation::Fetch])
        .origin_url("https://doc.rust-lang.org/book/")
        .zones(&[Zone::Public])
        .requests(20)
        .response_bytes(2 * 1024 * 1024)
        .deadline(Duration::from_secs(15)),
)?;
// 3. Every request is authorized, bounded and recorded.
let authorized = broker.authorize(
    &session,
    EgressRequest::parse(WebOperation::Fetch, "https://doc.rust-lang.org/book/ch04-01-what-is-ownership.html")?,
)?;
let response = authorized.get(settings.proxy.clone(), &control)?;
```

`authorize` returns before any DNS lookup when the policy, the caller scope or a
grant refuses. A denial carries `code()`, `reason` and `remedy()`; use the remedy
to offer an action instead of a dead end.

## What this slice decided

1. **Redirects stay unsupported.** The transport reports the sanitized target
   (`scheme://host[:port]/path`, never a query or credentials) and the egress
   layer records the refusal. Following a redirect would let a server choose a
   destination the user never approved. If redirects are ever added, they belong
   *above* the egress boundary with a fresh authorization per hop.
2. **A grant is a separate object from a policy grant.** The policy decides who
   may use the network at all; the egress grant decides which destinations, in
   which zones, for how many requests and bytes. Removing the egress grant is how
   a research action is bounded; it is not a policy replacement.
3. **`WebOperation::Search` maps to `Operation::Publish`.** A query leaves the
   machine, so the existing policy asks the user. Fetch and probe map to
   `Operation::Network`. This is why `web.search` needs an approval the other
   tools do not.
4. **Addresses are validated and then pinned.** `AddressScope::Pinned` still
   re-checks the transport's own resolution, so a changed answer fails closed; a
   pinned name over a proxy still fails closed.
5. **`rc-archive` at 1.93 and the application at 1.95 are real.** The measured
   dependency-closure maxima are in [Docs/toolchain-msrv.md](Docs/toolchain-msrv.md).
   Do not "fix" a toolchain complaint by editing a version string without
   re-measuring.
6. **Search snippets are never retrieved content.** The contract says so
   (`snippet_is_retrieved`, `limitations`, and the tool description text). Keep it
   that way when adapters are added.

## Verification boundaries

Linux x86_64, Rust/Cargo 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`: 2,088 tests
pass (2 ignored), strict Clippy and `cargo fmt --check` are clean, the workspace
builds, and the GUI-free crates still check on Rust 1.88.

Not verified: any native Windows or macOS run (the WinHTTP inspection path
compiles only on Windows and has never executed), live external services, an
enterprise proxy, NTLM/Negotiate, `cargo test --all-targets` and
`cargo build --release` for this revision, and the hosted CI gates.

## Implementation order and acceptance (next collaborator)

The dependency order from the previous handoff still holds. This slice completed
items 1 and 4 and the headless half of item 2; item 3 and the rest are open.

1. **Milestone B interface and localization (next).** Add the proxy page and the
   guided setup to the application using `rc_runtime::proxy_setup` and
   `rc_network::diagnostics` as the only sources of truth. The workflow the model
   already supports: `discover` → show the effective source and precedence →
   `Draft::parse` → `test` (bounded ports, cancellation) → show the typed result
   and its `Corrective` → `review` → `apply` (stale-safe). Every new string needs
   English, Czech and Arabic, and `rc-i18n`'s parity test will fail the build if a
   pack is incomplete.
2. **Milestone C — authenticated workplace proxies.** `rc_core::secrets::SecretStore`
   exists and the 407 challenge is already classified. Bind a credential reference
   to the canonical proxy endpoint and mechanism, require consent before using the
   current OS identity, and never retry rejected credentials. On Windows the
   documented direction is a WinHTTP/SSPI adapter (no new Rust dependency); on
   Linux an opt-in libcurl adapter behind `CURL_VERSION_NTLM`. Neither is
   implemented, and no NTLM code should be written by hand.
3. **Milestone H — done in this slice, with one gap.** `ResearchService::download`
   implements the scoped directory, safe names, explicit overwrite policy,
   streaming to a partial file, cancellation cleanup, SHA-256 and expected-checksum
   comparison, and safe final placement. The gap: the service performs the network
   read through the egress broker but does **not** run a separate
   `Operation::Write` policy check for the local destination. Add that check at the
   call site that chooses the directory (the interface that offers the download),
   so the write permission is the user's decision and not implied by the network
   grant.
4. **Milestone F — GitHub adapter.** Read-only, over `rc-research` and the egress
   broker, with `OriginScope` for `https://api.github.com/…` only; resolve mutable
   branches to commit SHAs in evidence; paginate; handle rate limits and missing
   refs. Add write tools never.
5. **Milestone G — Microsoft Learn MCP and SearXNG.** Learn goes through
   `rc-agent`'s MCP client (the endpoint and its real schemas must be discovered,
   not remembered). SearXNG is one `SearchProvider` implementation with a
   configurable base URL and an explicit "JSON output disabled" failure.
6. **Milestone I — research interface.** A search entry, a structured result list,
   a source preview with the evidence fields, a source notebook and
   `research.save`/`research.cite`. Reuse the existing previewer and panels. If the
   canonical `SessionStore` is not ready, add only the bounded slice that is
   approved — do not create a second history database.
7. **Milestone J — version-aware developer reference.** Inspect the installed
   toolchain, find the official documentation, retrieve the authoritative source at
   a pinned revision, run a minimal compiler experiment in an isolated workspace,
   and report the compiler's actual output. A model's training cutoff is not a
   compatibility statement.

### Known gaps worth fixing early

- `EgressBroker::authorize` counts a request against the grant when it authorizes,
  not when the exchange starts. A caller that authorizes and drops the request
  still consumes one request from the grant. That is conservative (it never grants
  more than intended) but it is worth a `release()` path when the UI starts
  offering "cancel before sending".
- `diagnostics::Probe` authorizes its own explicit destination
  (`Scope::authorize(..., |_| true)`) because the wizard's approval *is* the
  click. Do not reuse `Probe` for unattended work; use the egress broker.
- The research cache keys on the exact URL. A normalized key (sorted query
  parameters) would improve hit rates; it must not merge two different requests.
- `rc-network::http` still caps `MAX_BODY` at 64 MiB and stream lines at 1 MiB.
  A larger artifact download will need a streaming sink rather than a bigger
  buffer.

## Observations kept from unsuccessful approaches

- Removing the `head` element from HTML extraction (because it usually holds no
  prose) loses the `<title>`, the publication date and the license — all evidence.
  Skip only the elements that carry no evidence.
- A small HTML state machine must compare the character *after* `<` to decide
  whether a tag is a closing tag or a comment; comparing the `<` itself silently
  turns every closing tag into an opening one and loses links and headings.
- Holding the cache mutex across the grant re-check deadlocks against the broker.
  Release the cache guard before any other call.
- `Result<T, E>` with a rich `E` trips `clippy::result_large_err`. Boxing the
  error (`Box<Diagnostic>`, `Option<Box<ResponseNotice>>`) keeps the hot path small
  and is the pattern the workspace now uses.

## Integration state

All five commits are local commits on `main` in the owner's checkout. Nothing was
pushed, no pull request was opened and no release was published. Preserve them as
reviewable commits; the previous PR #20/#21 workflow is the model to follow if the
owner wants review branches.

## 2026-12-06 — Locality, persistent startup and unattended authorized start

**Branch** `development/saturday-workspace-followup`, reconciled onto the coordinator's `2f274ce`
(two documentation commits) by rebasing the five local LIS.1–LIS.5 commits, which were not pushed and so
were safe to replay. Both histories are intact: Phases 41–44 and the LIS section coexist, and no commit
was discarded, amended or force-pushed. A checkpoint tag `checkpoint/pre-reconcile-448e2a4` records the
pre-rebase head.

**Goal.** Complete the local provider work: persistent startup configuration, authorized on-demand
startup, a repaired locality/disclosure indicator, and automatic locality detection replacing mandatory
manual classification — without weakening the existing security boundaries.

**Root cause of the reported defect.** One overloaded field. Discovery stored `local = false` for every
model, and everything downstream read `!local` as "remote", so a verified local Strata model was counted
as an enabled remote model in the diagnostics — beside the global permission setting — and behaved as a
remote model in admission, routing and the on-device fallback path.

**What changed.**

- `rc-core::locality` (new): four derived states with source, freshness and a bounded reason, ordered
  hosted kind → cloud marker → provider-verified weights → endpoint position → unknown. Consumed by
  `resolve`, `admission`, `routing`, `provider_fit`, `model_verification`, `ai_setup`, the diagnostics and
  the views. Legacy `local` is honoured only as a positive statement; `locality_override` restricts
  freely and widens only on loopback.
- `StartupConfig` on the connection (program, run configuration, extra arguments, automatic flag, exact
  approved command, approval time). The reviewed dialog writes it; `start_configured_service` starts
  unattended only when the derived command equals the approved one; the waiting question resumes once.
- No mandatory local/remote checkbox; the Models page, Providers view and chat status state the derived
  answer with its reason (hover), and the chat line follows the *answering* model.
- EN/CS/AR strings and EN/CS help updated; `ImplementationPlan.md` gained LIS.6–LIS.10 and 39.9 with the
  owner's standing decision recorded verbatim.

**Verification.** `cargo fmt --all --check` clean; `cargo test --locked --workspace` **3,042 passed, 0
failed, 15 ignored**; `--all-targets` **3,019 passed, 0 failed, 15 ignored**; `clippy --all-targets -- -D
warnings` clean; Windows cross-check exit 0. Two incidental defects found and fixed while migrating:
the profiles reader never joined its stderr thread (a failing listing could report an empty reason), and
the reviewed-remote round trip compared resolution provenance instead of identity.

**Decisions requiring owner review.**

1. An *unknown* destination now requires the existing remote authorization. It is never *described* as
   remote, but it is no longer silently treated as local — the safe direction, and a behaviour change.
2. Automatic startup is off unless explicitly ticked in the review, and it stops applying as soon as the
   derived command differs from the approved one.
3. OS service management is deliberately not implemented (LIS.9/LIS.10): `ollama.service` exists on this
   machine, but starting or stopping it needs elevation and a state-restore promise a portable
   application cannot keep.

**Limitations.** The automatic-start path has fixtures but no live engine acceptance yet; Windows is
cross-checked only, and the process-spawning fixtures are Unix-only. Phase 42–44 are untouched.

## 2026-12-06 — Model Library and automatic assignment: locality details, the contract, the review

### Original goal

Continue Phase 39 on `development/saturday-workspace-followup` from the owner-approved locality and
provider-lifecycle work. Verify the two gate runs the coordinator left open, fix any real regression, add
the two locality regression cases a source review named, complete the Model Library management view,
implement an explicit *Select automatically* action for Routing that proposes without overwriting,
record a provider-neutrality policy and a benchmark/tuning roadmap, and preserve EN/CS/AR, accessibility,
high-contrast themes and narrow layouts.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `5ed5890`, equal to `origin` |
| Working tree | clean |
| Platform | Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR` |

Both open runs were checked: **47641601111** (Windows portable test build) **succeeded**; **47641576565**
(Quality gates) **failed** at *Test the workspace* — three `model::local_service::automatic_tests`
fixtures. The Windows authentication guard and the Windows test build passed; the two opt-in jobs were
skipped, as designed.

### Commits

| Revision | Scope |
| --- | --- |
| `401a69b` | Stabilisation: the review offers the configured start command, and the fixtures stop using the ambient search path |
| (this slice) | The two locality regression cases; the automatic assignment contract; the reviewed Routing action; the neutrality policy and Phase 45 |

### The regression, and why it mattered

Three lifecycle fixtures failed on the runner and passed locally. The difference was the ambient search
path: the fixtures derived a start plan from a connection with no startup configuration, so they asked
the real search path for `ollama`. Reproduced by running the same test binary under `env -i PATH=<empty>`.

Underneath that fixture defect was a product defect. `offer_service_start` built its plan with
`StartOptions::default()`, so the review shown after a failed request ignored the program, run
configuration and arguments stored on the connection — and because approving a review *stores* what was
reviewed, answering it would have replaced the owner's configuration with the defaults of whichever
engine happened to be installed. Approving also blanked the owner's extra arguments, which both dropped
their choice and made every later derivation differ from the approved command, so an owner with
arguments could never get an unattended start. Both are fixed at the cause, and the unattended-start
guarantee now has its own test.

### The two locality decisions

**A positive legacy statement no longer overrides verified runtime evidence.** The order was: owner
statement, then what the provider said about its own weights. A stored `local: true` could therefore turn
a provider reporting "my weights are elsewhere" into on-device inference — the direction that releases
private content. The order is now: hosted kind → cloud marker → an owner's *restriction* → the provider's
verified answer → an owner's *positive* statement → network position. Restriction still always wins; an
assertion is honoured only where the endpoint is on this computer and nothing contradicted it.

**Configuration and confirmation are distinguishable, and current evidence needs no request.** A model's
profile now records what the provider said about its own weights, when, and *at which endpoint*
(`ModelProfile::runtime_locality`), written through one function
(`providers::record_runtime_locality`) from the one place the application learns it — a successful model
test, whose result carries the provider's answer. The resolver uses it, `Freshness` reports
`Observed { at }` versus `NeverObserved`, and an observation of a different endpoint is discarded rather
than inherited. Opening a settings view reads the stored answer; it asks nothing.

### Automatic assignment, in one paragraph

`rc_core::model_assignment` reuses the existing contracts instead of a second engine: `provider_fit`
decides the shared eligibility rules, `generation` supplies the reasoning contract, the ledger and
hardware discovery supply facts, and the *result* is ordinary `RoutingPreference` routes keyed by
responsibility. Eleven responsibilities carry their own hard requirements. Eligibility is decided
before any candidate is compared, and adds the four things the shared evaluation cannot know: whether
inference is on this computer when the material says it must be, whether the engine can be started at
all, whether the answer has anywhere to go, and whether the model fits the measured memory. Suitability
is scored only among eligible candidates and every contribution is recorded as a reason, with missing
evidence reported as an uncertainty instead of being counted as zero or as fine. Context headroom is
deliberately capped so a larger window cannot win a short task by existing. Reasoning levels come only
from what a provider documents. A proposal is data: `propose` takes the catalogue by shared reference,
locks are honoured as input, and confirming writes through the same validating setters the page uses by
hand — so a confirmed proposal and a typed route are the same kind of record.

### The review the owner sees

`Select automatically…` beside the routes opens a window listing each responsibility with its proposed
binding, the reasons that decided it, its unknowns, its generation configuration and its eligible
alternatives. Rows can be ticked or moved to another eligible model; a locked row is shown and cannot be
edited; a responsibility nothing can serve states why. The detailed evidence is one disclosure away
rather than in the main line. Confirming writes only the ticked rows; cancelling, or closing the window,
writes nothing.

### Provider neutrality, recorded

`Docs/ProviderNeutrality.md` records the policy and the current recommendation, with its basis split
honestly into sustained practical experience and the provider's own documentation read on 2026-12-06
(`deepseek-flash` and `deepseek-v4-pro`, 1M context, thinking and non-thinking modes, vision on Flash
only, peak/off-peak pricing, and the retirement of `deepseek-chat`/`deepseek-reasoner` after 24 July
2026). No benchmark score is claimed because none exists, and prices are deliberately not stored as
routing inputs. `ImplementationPlan.md` gained 39.10, 39.11 and **Phase 45** (RC Model Benchmark, model
identity, the optional community catalogue, RC Model Tuning over native calibration, community tuning
profiles), cross-referenced to Phases 38, 39 and 43.

### Verification

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo test --locked --workspace` | **3,070 passed, 0 failed, 15 ignored** |
| `cargo test --locked --workspace --all-targets` | **3,047 passed, 0 failed, 15 ignored** |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| Hosted quality gates `47864488237` (`f4b8f12`) | success — Linux workspace, Windows authentication guard, Windows test build |
| Hosted portable test build `47864493776` (`f4b8f12`) | success |
| Hosted quality gates `47830082803` (`5ceaf5c`) | success — Linux workspace, Windows authentication guard, Windows test build; opt-in jobs skipped by design |
| Hosted portable test build `47830087612` (`5ceaf5c`) | success |
| Hosted quality gates `47818905869` (`7042013`) | success — Linux workspace, Windows authentication guard, Windows test build; opt-in jobs skipped by design |
| Hosted portable test build `47818901438` (`7042013`) | success |
| Hosted quality gates `47797337364` (`7cf6104`) | success — Linux workspace, Windows authentication guard, Windows test build; opt-in jobs skipped by design |
| Hosted portable test build `47797341594` (`7cf6104`) | success |
| Hosted quality gates `47709450997` (`d3c7ace`) | success — Linux workspace, Windows authentication guard, Windows test build; opt-in jobs skipped by design |
| Hosted portable test build `47709454465` (`d3c7ace`) | success |
| Lifecycle tests under `env -i PATH=<empty>` | reproduced the 3 CI failures before the fix; 18 passed after |

### The intermittent the gate found

The first hosted run failed one `rc-runtime` fixture with *"Text file busy (os error 26)"*: it writes an
executable script and runs it immediately, and a fork in that instant lets the child inherit the
still-open descriptor, which `execve` refuses. Both fixtures that run a script they just wrote now retry
only that refusal, boundedly and against the same file; a real failure still fails and no assertion
changed. Five consecutive 16-thread runs pass.

### What is not done

- **The Model Library management view (39.3–39.5) is the next slice and is not implemented.** The facts
  the owner asked to distinguish all exist (the assignment contract already separates verified from
  declared capability, measured from unknown, estimated from absent), but there is no Model Library
  surface that shows them together. It needs a headless `rc_runtime::model_library` view model, a
  `ui/model_library_view.rs` reusing the embedded-left/embedded-right/detached pattern, and the
  narrow-layout, keyboard, high-contrast and RTL tests 39.3 demands. Ollama installation, removal,
  storage location and catalogue discovery (39.4) are untouched.
- The review window is covered by headless `kittest` interaction tests (it draws, it writes only on
  confirm, closing it changes nothing) and by the translation guard — not by a recorded GUI session and
  not by the opt-in snapshot job.
- The opt-in *Real SFTP* job is not applicable to this change; it was skipped in the run this
  assignment started from and remains skipped here.
- No live provider request was made; the DeepSeek facts are published documentation, not measurements.
- Phase 45 is recorded only.

### Recommended next step

The Model Library view, as one coherent slice: the headless view model first (with fixtures for the
owner's regression list — installed, downloadable, configured-but-unavailable, verified versus declared
versus unknown capability, measured versus estimated, capability-driven action omission), then the view
over the shared three-host surface lifecycle, then the accessibility and RTL evidence.

## 2026-12-06 — The Model Library, and progressive disclosure as a project rule

### Original goal

Complete the Phase 39.3–39.5 management surface the previous assignment recorded as unfinished, following
the recommended continuation: a headless view model, the view, the three hosts, and accessibility and
localization verification. Record progressive disclosure as a project-wide UX principle rather than one
view's feature, document the RCHarness workspace direction, and — if the library landed complete and
verified — implement the smallest coherent native model-management slice.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `fcd0238`, equal to `origin` |
| Verified production revision | `69ef023` (documentation-only commits after it) |
| Baseline suite | **3,070** workspace tests |
| Platform | Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR` |

### Commits

| Revision | Scope |
| --- | --- |
| `f085142` | The headless Model Library contract and the bounded hardware reader |
| (this slice) | The view, the three hosts, the actions, the translations, the UX principle and the workspace direction |

### The decision worth reading

The library reports and never acts, and that is what keeps the surface honest. It reads the settings the
owner already had, one memory figure, and a map of service states an *earlier explicit check* recorded —
so opening it cannot start an engine, download a model or spend anything, which is now a fixture rather
than a promise. Everything else follows from that: "good for" asks
`model_assignment::eligibility` instead of inventing a second rule set, so the library and the automatic
assignment cannot disagree about a model; an unavailable row must name a repair the application actually
implements; and `operations(kind)` is the single table that decides which controls exist, which is why no
row offers a download while 39.4 is unimplemented.

Progressive disclosure shaped the drawing rather than the feature list. A row leads with its name, where
inference runs, whether it is ready and what it is good for; provider ids, context breakdown, capability
confidence, the resource estimate with its basis, the listing time and the parameter count sit behind one
remembered checkbox. Nothing is hidden that an expert needs — it is one action away — and nothing is put
in front of a beginner that answers a question they did not ask.

### Hardware facts, and the mistake a fixture caught

`rc_core::hardware` reads `/proc/meminfo` on Linux and `GlobalMemoryStatusEx` on Windows (through the
`windows-sys` version already in the graph, so no new dependency tree), reports available and installed
separately, and says *why* on a platform it cannot ask. The first version returned the pair positionally
and a caller swapped them, which would have shown installed memory as free — the fixture that asserts
"available cannot exceed installed" failed on the first run, and the parser now returns a named struct.
The resource estimate adds a stated allowance to the provider's own size report and labels itself an
estimate everywhere it appears; no speed is estimated at all.

### Native model management: inspected, recorded, not implemented

Model Library is complete and verified, so §4 of the assignment asked for the smallest coherent
native-management slice. I inspected 39.4 and did **not** implement it, deliberately, and this is the one
incomplete item of the assignment.

- **What exists:** the documented listing (`GET /api/tags` via `Provider::list_models`) and the catalogue
  write (`providers::observe`), surfaced through discovery.
- **What is missing:** installation (`POST /api/pull` with progress, cancellation, disk headroom and
  post-install verification), removal, and the model-storage location.
- **What is ready for it:** `rc_network::http::post_json_stream` and `StreamControl` already provide the
  streaming transport and cancellation through the shared proxy, egress and TLS path, so the adapter is
  bounded work — parse the documented NDJSON progress frames, report downloaded/total bytes, honour
  cancellation, verify with the existing listing.
- **Why it is not in this slice:** the larger half is the *reviewed download dialog* with progress and
  cancel, and a networked, machine-modifying flow shipped half-wired is worse than one recorded
  precisely. `Operations::install` and `remove` therefore stay `false`, which is exactly what makes the
  view offer no download or removal control.

### Verification

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo test --locked --workspace` | **3,099 passed, 0 failed, 15 ignored** (baseline 3,070 preserved, 29 added) |
| `cargo test --locked --workspace --all-targets` | **3,076 passed, 0 failed, 15 ignored** |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

### What is not done, and is not claimed

- The native model-management slice described above (installation, removal, storage location).
- No live provider request was made and no model was downloaded: the library's own fixtures use a
  configured catalogue, and the two hosts were exercised headlessly.
- The window's drawing is covered by `kittest` interaction tests, not by a recorded GUI session and not by
  the opt-in snapshot job.
- Phase 45 (benchmark, identity, community catalogue, tuning) remains recorded only, and 43.11 is
  documentation.

### Recommended next step

The download flow, as one vertical: the pull adapter with fixtures over a scripted NDJSON stream
(progress, cancellation, failure, post-install verification), `Operations::install` switched on for the
Ollama kind, then the reviewed dialog that names the model and shows progress with a cancel — with the
same "opening a view starts nothing" fixture applied to it.

## 2026-12-06 — Native model management: installation, and the Arabic fallback

### Original goal

Implement Phase 39.4's installation vertical slice — review, measured progress, cancellation,
verification, catalogue update, a bounded test offered but not forced — plus the Arabic font correction
the previous hosted gate exposed, and investigate discovery, removal and model storage. The owner's
constraint was explicit: if the phase does not fit, prefer one complete reviewed installation workflow
over several half-finished management operations.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `542df63`, equal to `origin` |
| Verified production revision | `6d061ae` |
| Baseline suite | **3,099** workspace tests |
| Installed engine | `ollama version 0.40.21`, loopback, one model installed |

### Commits

| Revision | Scope |
| --- | --- |
| `689658c` | The Arabic fallback chosen by character-map coverage |
| `5573e5f` | The model-management capability contract, the Ollama pull adapter, the install policy, disk facts |
| `c1ead1f` | The installation vertical: review, worker, progress, verification, catalogue, window, translations |

### What the investigation actually established

Read-only probes of the installed engine and its official documentation, no model transferred:
`POST /api/pull` is documented with `model`, `insecure` and `stream`; an invalid identifier answers
`{"error":"invalid model name"}`; a missing model answers `{"status":"pulling manifest"}` then
`{"error":"pull model manifest: file does not exist"}`; `/api/version` and `/api/tags` answer as
documented, with `size`, `digest`, `parameter_size` and `quantization_level` for the installed model. The
layer-progress field names are the documented ones and are **labelled as documented, not observed**,
because observing them needs a real download and this assignment forbids one. There is **no documented
programmatic catalogue**, so the manual identifier, the official catalogue link and the existing local
discovery are what the surface offers — no scraper, and no hand-kept list presented as complete.

### The three decisions worth reading

**The capability contract, not a model manager.** `ProviderKind::model_management()` is the only place
that says what a provider can do, and it declares removal and update **false** even though Ollama
documents them, because this build does not implement them. `rc_llm::Provider` carries the same
declaration and the installer path; the Model Library reads it too, and a fixture asserts the view and the
installer agree. A control that cannot work therefore cannot appear, whatever the engine supports.

**A successful response is not an installation.** The transfer's `success` frame and a 200 response are
treated as "the bytes arrived"; the provider's own listing is then asked, and the exact model looked for
with the kind's tag semantics. A finished transfer whose model is missing is `Unverified`, creates no
catalogue entry, and is reported to the owner as a failure. A verified one goes through the same discovery
the provider page runs, so it arrives switched off and is never duplicated.

**Progress is measured or absent.** A percentage appears only when the provider announced a total, a rate
only from measured bytes over measured time, a remaining time only when both exist. Layers are tracked by
digest so a repeated frame replaces its figures instead of double-counting them.

### Verification

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo test --locked --workspace` | **3,136 passed, 0 failed, 15 ignored** (baseline 3,099 preserved, 37 added) |
| `cargo test --locked --workspace --all-targets` | **3,113 passed, 0 failed, 15 ignored** |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 (including `GetDiskFreeSpaceEx`) |
| `cargo build --locked --workspace --release` | exit 0 |

### What is not done, and is not claimed

- **Removal and update (§4) are not implemented.** They are declared unsupported, so no surface offers
  them. The evidence a removal must inspect first — workloads using the model, routing assignments, shared
  layers — is the starting point for that slice, and none of it can be promised by this build yet.
- **Storage migration (§5) is not implemented.** Configured/default location, free space and the download
  headroom are reported for an engine on this machine; a remote engine's store is explicitly not
  inspected; relocation remains a separate reviewed operation with its own recovery path.
- **No live download was performed**, and the layer-progress field names are documented rather than
  observed, as recorded above. The flow is covered by a scripted provider instead of a real 5 GB transfer.
- **Arabic shaping and bidirectional layout** are not touched beyond selecting a face that covers the
  script; the coverage check fixes *glyph availability*, which was the reported defect.
- Bundling an Arabic face (Noto Sans Arabic is OFL-1.1) remains a recorded option rather than a shipped
  binary asset.

### Recommended next step

Removal, as one reviewed vertical over the same contract: the evidence gathering (which workloads and
routes reference the model, what is shared), the removal call through the adapter, verification through
the listing, and a surface action gated by `ModelManagement::remove` — with the same fixture discipline
this slice used, and the same rule that cancelling or failing changes no configuration.

## 2026-12-06 — Removal, update and a bundled Arabic face

### Original goal

Complete Phase 39.4's remaining native management operations in the owner's priority order — a full
reviewed removal, then update, then storage selection — and remove the dependency on installed system fonts
for Arabic, while preserving the delivered installation workflow and the 3,136-test baseline.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `0a925a4`, equal to `origin` |
| Verified production revision | `8d36a78` |
| Baseline suite | **3,136** workspace tests |
| Installed engine | `ollama 0.40.21`, loopback, one model installed and untouched |

### Investigation, before any code

`DELETE /api/delete` with `{"model": …}` is the documented removal and answers 200 "Model successfully
deleted". There is **no separate update call**: an update is a pull of the same identifier, verified through
the artifact revision the listing reports (`digest`, observed live on `/api/tags`). **No API reports the
engine's store**: `OLLAMA_MODELS` is the documented configuration and `~/.ollama/models` the documented
default, and a client can read neither from a server it did not start. Noto Sans Arabic is in Google Fonts'
`ofl` directory with `license: "OFL"`, the Noto Project Authors' copyright and the full SIL OFL 1.1 text,
844,676 bytes — read from the upstream repository, not from a package summary.

### The decisions worth reading

**Removal asks three questions and admits the rest.** Installed comes from the listing, loaded from the
process listing, and they are reported apart because a loaded model may be idle. Routes, locks and the manual
chat selection come from the catalogue; workloads from the board's live entries. What no client can know —
another program's use, the space that actually returns when layers are shared, the engine's store — is
listed as unknown rather than implied.

**A review is revalidated, not trusted.** Submission re-reads the connection, the artifact digest and the
live workloads. A model replaced under the review, or a run that started while the window was open, refuses
the removal. The race is closed from both ends: the start path refuses a workload on a model whose removal
is in flight, and a removal refuses while a run uses the model. After the request leaves, the outcome is one
of *removed*, *still present* or **unknown** — never a claim that nothing changed.

**The catalogue keeps its history.** A verified removal switches the entry off and stamps `removed_at`; the
owner's price, quota, capability and route decisions survive, routes are reported with their locks and
never rewritten, and the repair path is the existing automatic assignment, offered not taken.

**Update is the same download, told apart by revision.** `ObservedMetadata.digest` records the artifact the
provider reported, the review names the revision it replaces, and a changed digest retires the runtime
locality observation — evidence about the old artifact is not evidence about the new one. Rollback is not
offered because the engine cannot restore an artifact.

**Arabic no longer depends on the machine.** Noto Sans Arabic (OFL-1.1) ships with its licence text and is
compiled into the binary the way the icon font already is, used when no installed face covers the script
(an installed covering face is still preferred). A test asserts the compiled-in bytes cover the Arabic
sample, so a replacement font that cannot draw the script fails the suite.

### Verification

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo test --locked --workspace` | **3,158 passed, 0 failed, 15 ignored** (baseline 3,136 preserved, 22 added) |
| `cargo test --locked --workspace --all-targets` | **3,135 passed, 0 failed, 15 ignored** |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

### What is not done, and is not claimed

- **Storage selection and migration.** Reporting exists in the installation review (default store, free
  space, headroom, and an explicit refusal for a remote engine). Choosing a store needs the engine
  restarted with its own environment — possible only for an engine this build starts — and migration needs
  validation, verified copying, a decision about the previous copy and a recovery path.
- **Update rollback**, because the engine cannot restore a previous artifact.
- **Arabic shaping and bidirectional layout**, which the bundled face does not address: it fixes glyph
  availability, which was the reported defect.
- **No live removal, update or download.** Every fixture runs against a scripted provider; the owner's
  installed model was not touched.
- Model-management settings are not a separate application: everything lives in the Model Library, the
  installation/removal windows and the existing catalogue.

### Phase 39 remainder, and the transition to Phase 42

39.4 is now as complete as the provider's own interfaces allow: discovery, installation, removal, update and
storage reporting. What remains in Phase 39 is 39.1 (reuse investigation evidence, already recorded in
`Docs/ProviderReuseInvestigation-2026-12-05.md`), 39.5's hardware-aware recommendation catalogue (the
estimates exist; a maintained recommendation list does not), 39.6's first-run setup beyond the wizard already
delivered, and 39.8's extended statistics. None of them block Phase 42, whose UI consolidation and shared
toolkit work can proceed on the surfaces this slice completed.

## 2026-12-06 — Phase 42.1: command inventory, discoverability, and the no-AI path

### Original goal

Begin Phase 42 with the consolidation the owner asked for: build an inventory of the real command catalogue
from the source rather than from a hand-kept list, review menus and discoverability, exercise the ordinary
file manager without any AI, prepare the classification the shared toolbox needs, and — if capacity allowed —
start Phase 42.2's deterministic search foundation.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `d4956b3`, equal to `origin` |
| Verified production revision | `862ed5d` |
| Baseline suite | **3,158** workspace tests |

### Commits

| Revision | Scope |
| --- | --- |
| `ed9f866` | The mechanically derived command inventory, five dead bindings removed, nine missing entry points added |
| `a7bd0bb` | The no-AI acceptance fixtures and `Docs/CommandInventory.md` |

### The decision worth reading

The inventory is a **test**, not a document. It reads the dispatcher, the shell, the menu bar, the default
keymap, the panel, the dialogs, the viewer and the editor, and fails when: a surface offers a command nothing
handles, a default key names a command that does not exist, a handled command is unreachable without a stated
reason, or the extraction itself stops being meaningful. Aliases are recognised by *sharing a dispatcher arm*
with a reachable command, families by pattern, and test modules are cut — so the allow-list stays short and
honest instead of becoming the place where gaps go to hide.

That mechanism paid for itself immediately: five default keys pressed nothing, `Alt+F3` named a command that
did not exist while the capability did, nine layout toggles had no entry point at all, two management panes
were one-way doors, and seven clipboard/path copies were unreachable. All fixed, none papered over.

### Verification

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo test --locked --workspace` | **3,172 passed, 0 failed, 15 ignored** (baseline 3,158 preserved, 14 added) |
| `cargo test --locked --workspace --all-targets` | **3,149 passed, 0 failed, 15 ignored** |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

### What is not done, and is not claimed

- **Phase 42.1 is delivered; Phase 42.2 is not started.** The precise next slice — a headless
  `reveal_in_panel` operation plus the classical/intelligent reveal policy, with RTL and initiating-surface
  preservation — is specified in `Docs/CommandInventory.md` §7. This assignment's §6 allowed recording that
  continuation point when the consolidation needed the capacity, and it did.
- **History restores the directory and the cursor, not the selection.** Recorded as a gap and asserted as it
  behaves, so it is visible rather than surprising.
- **Four handled commands still have no entry point**, each a named gap in the inventory's allow-list.
- **`Shift+F10` has no keyboard route to the row menu**; the dead binding was removed.
- **No native-platform or real-desktop acceptance** was run: the evidence is headless fixtures, `kittest` UI
  tests and cross-compilation, stated as such rather than implied.

### Recommended next step

The 42.2 foundation described in `Docs/CommandInventory.md` §7: one native reveal operation, the two search
modes' reveal policy, and the fixtures for single-versus-multiple results, streaming without repeated jumps,
RTL panel order and revalidation of a result that moved.

## 2026-12-06 — Phase 42.2: reveal in panel

### Original goal

Implement the `reveal_in_panel` capability as a shared navigation mechanism rather than a feature-specific
one, with the classical and intelligent reveal policies, correct navigation behaviour (cursor, selection,
focus, history, no accidental operations), cooperation with incremental/pending state, one real integration
point, and the tests the assignment lists.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `d1e65c3`, equal to `origin` |
| Workspace baseline | **3,172** passed |
| All-targets baseline | **3,149** passed |

### Commits

| Revision | Scope |
| --- | --- |
| `ce3fee5` | The reveal contract, the application action, the search integration, 22 fixtures |
| (this slice) | Documentation: `Docs/CommandInventory.md` §8, status and handoff |

### Architectural decisions, and why

**The decision is separated from the action.** `rc_core::reveal::plan` is pure — policy, facts, plan — so the
rules that are easy to get wrong twice (which panel, whether anything needs to move, what "already visible"
means) are tested without a window, a file system or a provider. The application half only moves things, and
it moves them through `open_in`, the navigation path that already exists and already records history.

**Explicit beats automatic, and the absence of work beats both.** An explicit panel choice outranks both
policies, because an instruction is not a hint. A panel already showing the directory wins under either
policy, because not navigating is not a heuristic — and it is what keeps the classical rule feeling natural
when the owner's own panel is already there.

**Intelligent reveal is local state, not AI.** Every input is panel position and listing content. There is no
provider call, no cost and no configuration dependency, which is the owner's standing rule for ordinary
file-manager operations.

**Reveal, focus and select are separate fields.** They usually coincide, and the plan says so explicitly, so
a future caller that wants to pre-position a panel without stealing focus does not need a second mechanism.

**A pending reveal is scoped to one panel and one directory.** The request carries both and is retired when
either has moved on. That is what makes the owner's newer navigation authoritative instead of racy, and it
is why a reveal cannot land in the wrong panel.

### Verification

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo test --locked --workspace` | **3,194 passed, 0 failed, 15 ignored** (baseline 3,172 preserved, 22 added) |
| `cargo test --locked --workspace --all-targets` | **3,171 passed, 0 failed, 15 ignored** |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

### What is not done, and is not claimed

- **No new commands, menu entries or default bindings** were added, so the Phase 42.1 inventory invariants
  are untouched (they still pass).
- **Multiple-result list behaviour is unchanged**: results stay a list and only an accepted result reveals.
  The streaming path never calls the reveal, which is why streaming cannot cause repeated jumps — a property
  of where the call is, not a debounce.
- **Scrolling into view is the list widget's job**; the mechanism sets the cursor it follows.
- **Remote and archive locations are refused** with a stated reason rather than half-handled.
- **The recorded gaps from Phase 42.1 remain**: history does not restore selection, four commands have no
  entry point, `Shift+F10` has no keyboard route, Arabic shaping and bidi need further work, and real-desktop
  acceptance is outstanding. None was in scope here.

### Recommended next slice

The intelligent search mode itself (Phase 42.2's remaining half): a deterministic, provider-free result source
with the streaming list, accepting through `reveal_in_panel(Intelligent, …)`, and the fixtures for multiple
results, streaming without jumps and repeated acceptance. The mechanism it needs now exists.

## 2026-12-06 — Phase 42.3: intelligent search and the shared discovery foundation

### Original goal

Deliver intelligent search as a deterministic, provider-independent discovery mechanism that reuses the
existing streaming infrastructure and accepts results through `reveal_in_panel(Intelligent, …)`, where
"intelligent" describes sensible behaviour and navigation — never a model dependency — plus two targeted
reviews of the Phase 42.2 reveal mechanism (filesystem case semantics, delayed reveal completion).

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `226d87f` |
| Workspace baseline | **3,198** passed (`3,194` at Phase 42.2 plus the 4 review regressions in `226d87f`) |
| All-targets baseline | **3,171** passed at Phase 42.2 |

### Commits

| Revision | Scope |
| --- | --- |
| `226d87f` | Both Phase 42.2 reviews: the case-semantics correction and the retirement simplification, with 4 regressions |
| `c4e0be1` | `rc_core::discovery` (10 fixtures), `SearchMode`, `spawn_discovery`, the mode selector, `tests/intelligent_search.rs` |
| `f5f7db2` | A discovery walk stops when its results have no reader |
| `46f22bc` | First documentation pass — superseded in part by the correction below |
| (this slice, correction) | `accept_search_result` seam, mode-derived policy, dialog fixtures, accessible names |

### Architectural decisions, and why

**A deterministic walk, not an index.** No persistence, no daemon, no startup cost, and a search costs
exactly the traversal it performs. An index would buy speed for a cost the ordinary user pays even when
nobody searches.

**Ranking is explicit and total.** Tier (whole name, prefix, anywhere, no match), then depth, then lowercased
name, then path. Total because the last key is unique, which is what makes "the same tree produces the same
list" a property rather than a hope — and testable without a clock or a file-system order.

**Identity is the path.** `Found::id()` is the path and nothing downstream compares positions. That is what
makes streaming safe: appending a batch cannot change which row the owner accepted.

**Bounded in three independent ways.** A result ceiling, a batch ceiling (64) and an exclusion list. Each
answers a different failure: a hopeless search terminates, a surface is not woken once per file, and a
directory that must not be walked is not walked.

**The stream path never navigates.** Only an accepted result reveals. Panels cannot move, focus cannot be
taken and nothing scrolls while results arrive — a property of where the call is, not a debounce that can be
tuned wrong.

**Content search stays classical.** There is no ranked equivalent of a line number, and pretending otherwise
would degrade a working path. The dialog keeps the classical engine for a content query and the fixture
asserts it.

**"Intelligent" is a claim about behaviour only.** Documented in the module header, in the dialog hint and in
the documentation, because a feature named "intelligent" that quietly needed a provider would break the
standing rule that ordinary file management works without AI.

### The two requested reviews

**6.1, filesystem case semantics — real defect, corrected.** The unconditional case-insensitive fallback could
reveal a different file when the exact target was absent on a case-sensitive volume. Case-insensitive
discovery and exact target resolution are now separate: the file system is asked directly, and ambiguity is
refused rather than guessed. Four regressions hold it.

**6.2, delayed reveal completion — not a live defect.** Panel listings are read synchronously here, so a
settled listing is the norm and no legitimate request is pending across polls; the two-attempt counter was
arbitrary instrumentation and is removed. Retirement is stated in terms of the settled-listing property, with
a comment that a future asynchronous loader must publish a settled signal. No sleep, timer, poll loop or
unbounded retry was introduced.

### Verification

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo test --locked --workspace -j 16` | **3,223 passed, 0 failed, 15 ignored** (3,198 preserved, 25 added) |
| `cargo test --locked --workspace --all-targets` | **3,200 passed, 0 failed, 15 ignored** |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

### What is not done, and is not claimed

- **No new commands, menu entries or default bindings**, so the Phase 42.1 inventory invariants are untouched
  and still pass. The mode selector is a control inside the existing search dialog.
- **No fuzzy or phonetic matching, no content ranking, no remote or archive search, no persistent search
  history.**
- **Localisation**: the mode selector and the new messages exist in EN, CS and AR with the locale packs
  byte-identical and the i18n guard passing; **native Arabic shaping and bidi rendering remain unproven.**
- **No real-desktop acceptance.** The evidence is headless (`kittest` fixtures) plus cross-compilation, and
  cross-compilation is not native runtime verification.
- **The recorded gaps from Phase 42.1 remain**: history does not restore selection, four commands have no
  entry point, `Shift+F10` has no keyboard route. None was in scope.

### Recommended next slice

Stop here for this session: no further substantial phase was started, and this slice is a coherent verified
increment. The natural next slice is the shared toolbox contract of `Docs/CommandInventory.md` §5, which this
foundation was built to serve — exposing the deterministic operations (listing, metadata, name search,
checksums, compare, archive listing) through one typed contract organised by operation rather than by command
name — preceded by the recorded UI gaps (history selection, the four missing entry points, the keyboard row
menu) if ordinary file management is the priority.

## 2026-12-06 — Phase 43.1: local provider recovery, fallback and chat model selection

### Original goal

The owner met a real failure in ordinary use: Strata was the preferred provider, Strata was stopped,
asking a question produced an error with no readable cause, and only the Settings routing page said why.
The slice had to make RCommander manage its configured inference infrastructure instead of making the
owner manage it: attempt an authorized startup, fall back to an authorized local provider when that
cannot work, keep the original question through all of it, and let a model be chosen from the chat
window itself.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `68496c3`, equal to `origin` |
| Workspace baseline | **3,223** passed, 0 failed, 15 ignored |
| All-targets baseline | **3,200** passed |
| Platform | Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR` |

### The root cause, and the two defects found on the way

1. **The waiting request was empty.** `PendingRestart.input` was filled from the chat input *after* the
   send had cleared it, so every resume re-sent nothing. This is why the question had to be typed again
   even in the branches that were meant to preserve it.
2. **A failed start dropped the request** (`pending_restart = None`), so there was nothing to fall back
   with.
3. **No fallback existed at all** — only a one-per-session offer to start the reviewed command.
4. **The automatic start planned on the UI thread**, though its comment claimed a worker, and the plan may
   run `strata models list` for up to 20 s.
5. **`poll_local_service` reported "not in flight" between a plan and its start**, which stops any caller
   that loops on it — the new recovery does exactly that.

### Commits

| Revision | Scope |
| --- | --- |
| (this slice) | `rc_core::routing::candidates`, the frozen request, `model/chat_recovery.rs`, the off-thread automatic start, the dispatch accounting fix, the chat model selector, 22 fixtures |
| (this slice, docs) | Status, handoff, `Docs/ProviderNeutrality.md` §4, the manual procedure in `Docs/LiveProviderAcceptance.md` |

### Decisions worth reading

**The request is frozen, not re-read.** Everything the retry needs is copied out of the turn that failed —
its text, its placement, its sizes, what it already tried — because the alternative is reading a draft the
owner may have replaced while a profile loaded. The draft is saved and restored around the retry, so both
halves of that rule hold at once.

**The provider order is `routing::candidates`, not a second opinion.** A fallback that invented its own
ranking could prefer a model the owner ranked lower than one that was still eligible. Exposing the router's
own ordered candidates — and asserting in a fixture that it agrees with `choose` across twelve catalogue
shapes — is what prevents a second, subtly different router from growing here.

**Automatic recovery is local-only, and that is a policy line, not an oversight.** Falling back to a cloud
provider is a disclosure and a possible cost; the application offers that as a choice and never takes it.
`allow_remote_models` is permission for a request to *be routed* remotely, not permission for a recovery to
send it there.

**A turn that produced anything is never replayed.** `produced_output` covers both an answer fragment and a
tool round, and both are reasons not to send the same request to a second provider: the work already done
would be done twice. The owner is told why, and the existing continuation mechanisms remain the way to carry
on.

**A connection that never opened is not charged for.** The dispatcher already abandoned reservations for a
429 on the grounds that the provider generated nothing; a refused connection is the same fact with a
different cause. Without it, "retry on another provider" would cost two answers' allowance for one answer.

**The selector never writes settings.** `Automatic` / `Prefer` / `Only` live on the conversation, the route
in the catalogue is untouched, and a fixture asserts exactly that after a selection is made.

### Verification

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo test --locked --workspace -j 16` | **3,245 passed, 0 failed, 15 ignored** (3,223 preserved, 22 added) |
| `cargo test --locked --workspace --all-targets` | **3,222 passed, 0 failed, 15 ignored** |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

### What is not done, and is not claimed

- **No live acceptance run.** Both engines are installed here, but starting the owner's services and using
  their models is their decision, and the scenario needs a Strata installation with a run configuration this
  session did not create. The evidence is deterministic fixtures over the real code path; **no real
  inference was verified.** The procedure is in `Docs/LiveProviderAcceptance.md`.
- **Readiness verifies the service, not the model.** `launch` waits for the engine to identify itself and
  does not compare the loaded profile with the configured model. This is the next gap.
- **No new command, menu entry or binding**, so the Phase 42.1 inventory invariants are untouched.
- **The recovery is per turn**; the next question returns to the owner's route.
- **Arabic shaping and bidi, the keyboard row menu and real-desktop acceptance** remain open.

### Recommended next slice

The model-identity half of readiness: after the engine identifies itself, ask it which model it loaded and
compare that with the connection's configured models (Strata's `/v1/models` and `/props` already carry this;
Ollama's `/api/tags` does). That closes the last way a "ready" service can still fail the first request, and
it is the piece live acceptance would otherwise discover for us.

## 2026-12-06 — Phase 43.2: UI responsiveness, ledger locking and concurrent inference

### Original goal

Fix the defect the owner met on a real Linux desktop: with a progressive original-file analysis running
against a local Ollama model, opening **Models and Routing** froze the window until the window manager
called the application not responding — and it stayed unresponsive afterwards. The essential acceptance
condition was stated plainly: a model may take seconds, minutes or hours, and the interface must stay
responsive throughout.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `171fcb3`, equal to `origin` |
| Workspace baseline | **3,245** passed, 0 failed, 15 ignored |
| All-targets baseline | **3,222** passed |
| Platform | Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR` |

### The root cause

`Dispatcher::run` combined admission, reservation, the durable intent, the provider call and settlement
under one `&mut QuotaLedger`, and `chat.rs` took the lock around it. One mutex was therefore held for the
entire length of an answer. The configuration page acquires the same mutex with a blocking `lock()` to
compute route previews, so the page did not freeze — it waited, for as long as the model took.

### Commits

| Revision | Scope |
| --- | --- |
| (this slice) | The three-stage dispatcher, every shared-ledger caller moved onto it, the non-blocking configuration page and assignment proposal, the in-place ledger reload, the accessible names, 10 fixtures |
| (this slice, docs) | Status, handoff, `Docs/ProviderNeutrality.md` unaffected, `Docs/Ollama and local models` accounting note |

### Decisions worth reading

**The split is a lifetime, not a lock type.** Replacing `lock()` with `try_lock()` in the UI would have made
the page render, but every preview would then have been a guess. The dispatcher now returns an `Admitted`
value that holds no guard and no reference to one, so Stage B *cannot* reach the ledger: the property is
enforced by the type, not by a convention that a future edit can quietly break.

**When the allowance is busy, the page says so.** The preview line has a third state — "previews are paused
while a model is answering" — instead of falling back to the old `preview_route(None)`, which built an empty
ledger and would have displayed a full allowance nobody had. That helper is untouched for its legitimately
ledger-free callers; the UI simply no longer uses that shape.

**One writable ledger.** Saving settings used to drop the `Arc` and let the next request load a second
instance over the same file, while a worker might still be settling into the first. The reload now replaces
the *contents*, keeping the identity every thread holds. This is safe because a reservation's intent is
persisted when it is taken, so a freshly read ledger still knows about the outstanding hold — a fixture
proves the settlement lands.

**The accounting rules did not move.** Stage C is the old tail of `run`, logic unchanged: a rate limit is
not usage, a refused connection is not usage, anything else is charged conservatively. The 23 existing
dispatch fixtures pass without edits, including the two that pin those decisions.

### Verification

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo test --locked --workspace -j 16` | **3,255 passed, 0 failed, 15 ignored** (3,245 preserved, 10 added) |
| `cargo test --locked --workspace --all-targets` | **3,232 passed, 0 failed, 15 ignored** |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

Reproduction before repair: with the blocking `lock()` restored, the configuration-page fixture fails with
*"the page waited 20.00 s for a busy ledger"*; with the ledger back inside inference, the readability fixture
fails with `WouldBlock`. Both were run against the unfixed code, then against the fix.

**What the hosted Windows job found.** `progressive_original_analysis_stops_at_confirmed_bytes_and_resumes_the_pinned_source`
was synchronising on the ledger lock — it waited for the worker to release it as a way of knowing a stopped
round had settled. On Linux that passed by timing; with the ledger no longer held across inference the barrier
was gone and the job failed with "An answer is still running". The fixture now waits for the round to end
(bounded) instead of for a lock, which is what it always meant. Repeated five times locally with no flake.

### What is not done, and is not claimed

- **No native desktop acceptance.** The headless measurement (≈6 ms to render the Models page with a provider
  blocked, ~1 ms with another thread holding the ledger) is real, and it is not the same claim as "the Linux
  window manager stayed responsive".
- **Provider and model discovery still block the caller.** `discover_models` and `refresh_ai_models` both call
  `list_models()` synchronously, bounded by a five-second connection timeout. They are never on the inference
  path, but clicking **Discover** against an unreachable provider freezes the window for that timeout. Moving
  them onto the existing `WizardTask` worker is the next precise slice; half-building it here would have left
  the slice unfinished.
- **Other settings pages still have unnamed widgets.** The all-tabs sweep disables the accessibility check for
  those tabs and says so in the fixture; the Models page — the one this slice touched — keeps it on.
- **Phase 43.1 guarantees are preserved and re-verified**: automatic startup, local fallback, strict
  selection, request continuity, no unauthorized remote fallback, progressive analysis, workspace analysis,
  tool rounds and ordinary no-AI file management all still pass.

### Recommended next slice

The two discovery paths: put `discover_models` and `refresh_ai_models` on the worker pattern the lifecycle
already uses, so the last configuration control that can freeze the window stops being able to.

## 2026-12-06 — Phase 43.3: progressive reading awareness and analysis continuity

### Original goal

The owner's progressive original-file analysis read consecutive ranges correctly but the model treated every
range boundary as a defect in the document — incomplete functions, missing brackets, "truncated"
explanations that were in the next range. The goal was to make the model understand that it is reading one
document progressively, without changing the source, and without losing small-model support.

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `609fa03`, equal to `origin` |
| Workspace baseline | **3,255** passed, 0 failed, 15 ignored |
| All-targets baseline | **3,232** passed |
| Platform | Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR` |

### Commits

| Revision | Scope |
| --- | --- |
| `a3f37ff` | The accounting race from Phase 43.2, committed on its own as asked, with its fixture |
| (this slice) | `ReadingStage`, the stage line, the process instruction, untrusted continuity, the compact variant, the percentage and stage labels, 15 request-level fixtures |
| (this slice, docs) | Status, handoff, and the user-facing note in `Docs/AI setup/` |

### Decisions worth reading

**The stage is application metadata, not something the model infers.** `EOF: false` is a fact about bytes; it
does not tell a model that the boundary is artificial. The stage line says the thing directly, and it is
written for every range rather than once per pass.

**The promise is conditional.** *"Further ranges follow if the analysis continues"* rather than *"the next
range follows"*: a cancellation, a quota refusal or a source change can end the analysis, and a prompt that
promised otherwise would be lying to the model on the one occasion it matters.

**Continuity notes are labelled as untrusted model output.** The instruction that produced them is
model-generated and influences the next request, so it is framed as data the model may use, never as an
instruction it must follow — the same rule the source text already followed.

**The budget is measured, not estimated.** The reserve for the post-read metadata went from 64 to 224 bytes
because the stage line is real content in the request, and a fixture pins the fixed part of a request at
under 900 bytes so the next person to add a sentence sees the cost as a number.

**Small windows get the essential fact, not all of it.** When the full guidance does not fit, a compact form
says that a boundary is artificial and leaves out how to carry a structure forward; the stage line, which is
the load-bearing part, is always present. This is what keeps the 1–2 KB windows in the existing fixtures
working instead of raising their floor.

### Verification

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo test --locked --workspace -j 16` | **3,264 passed, 0 failed, 15 ignored** |
| `cargo test --locked --workspace --all-targets` | **3,241 passed, 0 failed, 15 ignored** |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

### Fixtures that had to change, and why

Four existing fixtures assumed the old per-range capacity or the old label:

- the large-file and remote-workspace fixtures asserted that one settled pass finished the source; both now
  continue, bounded, until coverage is complete — the behaviour under test is completeness, not a pass count;
- the reasoning-only retry fixture needs a window where "ask for more" is possible at all (2 048 of retry
  allowance plus a range plus the instructions do not fit 4 096), so it reports 6 144 from its provider;
- the routed-context fixture asserted on `calls[1]`, which depends on how many ranges the window needed; it
  now asserts the fact — some later range carries the previous notes — rather than a position.

None of these is weakened in meaning, and each is commented with the reason.

### What is not done, and is not claimed

- **No final synthesis.** There is no consolidated answer across ranges yet; that is the next coherent slice,
  and it needs its own bounded implementation (consolidate, de-duplicate overlap, resolve continuity notes,
  hierarchical pass for large sources). Delivering a partial version would be worse than naming it.
- **No recorded live compliance run.** The fixtures prove what the provider is sent; they cannot prove that a
  real model obeys it. The defect was found in live use and the fix is verified as prompt construction.
- **Per-range capacity is slightly lower** (≈ 3 000 → ≈ 2 500 bytes at a 4096-byte window). That is measured
  and recorded, not hidden.

### Recommended next slice

Final synthesis after verified completion: one bounded pass over the confirmed range reports that answers the
owner's original question, removes repetition introduced by overlap, resolves open continuity notes, cites
source spans, and says plainly what was not read (failures, cancelled sources, genuine gaps). It should run
through the same three-stage dispatch and be refused rather than silently escalated to a remote provider.

## 2026-12-06 — Phase 43.4: final analysis synthesis and knowledge continuity

### Original goal

Complete the progressive-analysis lifecycle: after the reading finishes, the owner should receive one
coherent answer to the question they asked, not a review per range and a prompt to "now summarise".

### Starting state, verified independently

| Fact | Value |
| --- | --- |
| Branch | `development/saturday-workspace-followup` |
| Starting revision | `55a5d2f`, equal to `origin` |
| Workspace baseline | **3,264** passed, 0 failed, 15 ignored |
| All-targets baseline | **3,241** passed |

### Commits

| Revision | Scope |
| --- | --- |
| (this slice) | `SynthesisStages` + `compose_in_stages`, `needs_synthesis`, `progressive::synthesise`, per-report spans, the synthesis events, the stage line, 4 fixtures |
| (this slice, docs) | Status and handoff |

### Decisions worth reading

**Extend the composer, do not write a second one.** `WorkspaceSynthesis` already reduced reports in bounded
groups and already took its requests through a closure; only its last instruction was document-shaped. The
stage texts became data, `ANSWER` was added beside `DOCUMENT`, and the document path is byte-identical.

**Synthesis runs in the worker that finished the reading, through the same `call_once`.** That single
decision is what keeps every Phase 43.1–43.3 guarantee: admission, reservation, settlement, cancellation,
provider selection and the local-verification gate all apply to a synthesis request because it *is* a routed
request, not because a second path re-checked them.

**One report over one whole source is the answer.** The rule is explicit and tested, and it is the honest
opposite of the failure mode the brief warns about: synthesis is not skipped because the last range reached
EOF, it is skipped when there is exactly one finding that already covers everything.

**A failed consolidation keeps the findings.** The reading succeeded; throwing its output away because the
answer could not be composed would be worse than showing the reports and saying why.

### Verification

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo test --locked --workspace -j 16` | **3,268 passed, 0 failed, 15 ignored** |
| `cargo test --locked --workspace --all-targets` | **3,245 passed, 0 failed, 15 ignored** |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

One fixture changed and why: `analysis_details_and_progressive_copy_survive_failure_and_continuation`
asserted that the copied response was the concatenation of the range reports. It is now the consolidated
answer — the behaviour this phase introduces — and the fixture was updated to assert that, while still
asserting the reports are kept as evidence.

### What is not done, and is not claimed

- **Mocks prove orchestration, not meaning.** Nothing here shows that a real model writes a good answer.
- **No live acceptance.** No authorized local service was driven this session.
- **No "summarise what you have" action** for a deliberately stopped reading, though the contract supports
  partial findings and labels them.
- **No per-stage consolidation checkpoint**: a cancelled consolidation restarts from the reports.
- **Answer-shape quality is a model property**; the instruction asks for the shape the question deserves and
  the fixtures can only assert that it is asked for.

### Recommended next slice

The explicit partial-analysis action: when the owner stops reading, offer *continue*, *summarise what has
been read*, or *close*, with the existing synthesis contract labelling the limited coverage. It is small
because the synthesis, the partial flag and the UI stage line already exist; what is missing is the owner's
choice at the moment they stop.

## Phase 43.6 recovery — reproduced on the application chat surface

The starting branch was `development/saturday-workspace-followup` at
`8ac24bfce037ecb99ee4498f94cf8698b027e846`, clean and equal to the remote.
The original clipboard fixture passed before any edits. The recovery branch
`recovery/phase-43-6` preserves a diagnostic reconnection of the existing
composer. The previous reverted edit was unavailable, so the reconnection
tests the documented withdrawal of transcript fragments with the real
worker and composer. The baseline and probes ran on Linux x86_64 with Rust
and Cargo 1.97.1 and separate temporary `RCOMMANDER_CONFIG_DIR` profiles.

Reproduction command (baseline without switches, diagnostic reconnection
on the recovery branch):

```sh
cargo test --locked -p rcommander --lib analysis_details_and_progressive_copy_survive_failure_and_continuation -- --nocapture
```

| Probe | Result |
| --- | --- |
| Starting revision | 1 passed, 0 failed |
| Recovery branch, normal provider | Exit 101, 0 passed, 1 failed. Final clipboard command count was 0, expected 1. |
| Recovery branch with `RC_SYNTHESIS_RED_FAIL_STAGE=1` | Exit 101, same assertion. The actual mock provider returned `synthetic stage failure`. |
| Recovery branch with `RC_SYNTHESIS_RED_CLEAR_PROVISIONAL=1` | Exit 0, 1 passed across both chat surfaces. |

Response 2 stayed current after the mock interrupted reading. Line 3 carried
one report over 2,060 of 28,000 bytes. After the first continuation, lines 3
and 5 supplied copyable fragments and nine findings covered 15,793 bytes.
At settled reading, lines 3, 5 and 7 contained the reports, all belonged
to response 2, and 17 findings covered all 28,000 bytes. Withdrawal removed
those three model lines and left an empty streaming line 9 with the same
response ID. The unrelated model line 0 had no response ID.

The normal provider returned four successful synthesis responses in the
4,096-token window. The final 85-byte answer reached line 9 and the response
became complete. Copy was enabled with one fragment, but leftover synthesis
provisional output displaced the footer and the click emitted no clipboard
command. Clearing that provisional output on the answer event moved the
floating fixture's copy button from y=403–423 to y=516–536 and restored
the original fixture on both surfaces. A separate failure case returned
no synthesis answer. Failure removed the empty line 9 and left zero
fragments while all 17 findings survived. The response was incomplete
and the actual access-kit control was disabled. The two failures require
clearing provisional output at termination and sourcing the fallback copy
from accepted evidence owned by the current response. Neither trace contained
private source text or credentials.

The probes exercised a provider interruption followed by continuation.
Explicit cancellation during synthesis remains for the lifecycle tests.
The next checkpoint will add the independent ownership correction on the
verified development branch before connecting production synthesis.

Diagnostic reconstruction and its commands are preserved at `96304d8`
on `recovery/phase-43-6`. The development branch continues from `8ac24bf`.

### Checkpoint 1 — response ownership

The development branch now copies accepted findings from the active ordinary
analysis by response ID. Invalidated sources, withdrawn transcripts, system
notes, provisional output, and older responses do not participate. This also
makes accepted evidence copyable if a future synthesis withdraws its display.
Ordinary chat and workspace copy still use their transcript response. Clearing
provisional output at terminal events keeps the footer stable across both chat
surfaces.

The new model regression was red before the fix (exit 101, fragments `[]`
instead of `["accepted finding"]`). With the correction,
`cargo test --locked -p rcommander --lib chat` passed **245**, failed **0**,
and ignored **1** (the opt-in live local Ollama edit acceptance). This includes the
original interrupted/continued copy fixture and the normal clipboard fixture,
both across embedded and floating chat. `cargo fmt --all --check` and
`cargo clippy --locked -p rcommander --all-targets -- -D warnings` exited 0.
The real synthesis-failure scenario remains in the recovery experiment until the
production trigger and its routed acceptance fixture are connected.

### Checkpoint 2 — automatic final synthesis

After `bcc7007`, the worker now consolidates an ordinary analysis only when
reading has settled. The one-source, whole-source report is still the answer
without another inference. The worker verifies its accepted evidence around the
bounded composition and sends every stage through the ordinary chat dispatch.
Workspace document composition stays an explicit action. The transcript
retains the range reports for inspection, while the successful copy target
points to the single new synthesis line. On failure it points to current valid
range findings and the actual failure appears as system context.

The routed application fixture runs both chat surfaces at 4,096 tokens. It
asserts eight accepted ranges and zero synthesis calls at the first paused
boundary, continuity of accepted spans, multiple file reductions, the objective
and three original facts reaching the final request, a single copied answer,
and one settled 80-token charge with a unique reservation per call. The test
was red with the trigger disconnected and again with the worker's finding
append removed. Both reached completed reading and failed the assertion for
the consolidated transcript answer (exit 101). The append was then restored.
A separate application fixture forces the first synthesis provider call to
fail and verifies exact accepted-evidence copy with both footers.

| Verification | Result |
| --- | --- |
| `cargo test --locked -p rcommander --lib chat` | 247 passed, 0 failed, 1 opt-in live edit ignored |
| `cargo test --locked -p rc-runtime workspace_synthesis` | 4 passed, 0 failed |
| `cargo test --locked -p rc-i18n` | 83 passed, 0 failed |
| `cargo test --locked --workspace` | 3,272 passed, 0 failed, 15 ignored |
| `cargo fmt --all --check` | Exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |

The first workspace run caught three language-pack parity failures. The
portable locale copies needed the updated synthesis failure message as well
as the embedded locale copies. The synchronized files passed the locale
tests and the whole workspace rerun with a fresh profile. Automatic synthesis
is verified with recording mocks on Linux x86_64, Rust/Cargo 1.97.1. The next
checkpoint is the partial summary, continuation, end and retry controls.

### Checkpoint 3 — partial summary, continuation, end and retry

After `4cd348c`, paused original analysis has **Continue analysis**,
**Summarize what has been read**, and **End analysis**. A failed synthesis with
eligible evidence offers **Retry synthesis**. The two synthesis actions use
the same job, router and dispatcher as the automatic path. They revalidate
the accepted prefix and make no new range requests. The partial answer records
its byte coverage in the transcript and clipboard. Continuing keeps the
prior answer in history and makes the resumed findings current. Ending keeps
confirmed results and revokes an active remote grant. The existing remote
revocation path now retains accepted findings while retiring that original
analysis. Embedded and portable packs include EN, CS and AR strings.
Existing EN and CS chat help describes the lifecycle.

The three action fixtures failed before the buttons existed (exit 101).
They now prove both chat surfaces retain earlier partial answers, that a
keyboard user can end a paused analysis, and that retry does no new reading
or provider call when its source changed. In isolated profiles on Linux
x86_64 with Rust/Cargo 1.97.1, the five lifecycle tests passed, the focused
chat suite passed 250 with one opt-in local Ollama edit ignored, the 83
locale tests passed, and formatting and application all-targets Clippy
exited 0. Next comes the synthesis completion and in-flight cancellation
matrix, followed by final local and hosted verification.

### Checkpoint 4 — terminal stage and cancellation contracts

After `008fd27`, a synthesis connection failure leaves retry to the owner.
The regression showed the ordinary local-service recovery path could
otherwise replay the original reading question. Another regression held
the first synthesis request open while changing its source. Without a
stage-boundary identity check it made six synthesis calls instead of one.
Each stage now rechecks evidence source identity before dispatch. The
existing checkpoint fingerprint is verified around synthesis, and
invalidation events are delivered before a terminal routed failure.

A synthesis stage only feeds the next stage on valid text completion.
The Ollama stream accepts a terminal `done: true` without `done_reason`.
The OpenAI-style adapters require a finish reason for a completed stream.
Tests cover normal `stop`, an absent reason with and without evidence of
output exhaustion, empty text, tool calls, length, filtering, cancellation,
and unknown or failed outcomes. In-flight cancellation charges the already
sent request and prevents another request or a late answer from reviving
the ended analysis. Multi-source coverage with a changed source produces
a labelled partial answer over the remaining findings. A single whole-source
finding incurs no synthesis request.

The focused suite `cargo test --locked -p rcommander --lib chat` passed
**254**, failed **0**, and ignored **1** opt-in live edit on Linux x86_64,
Rust/Cargo 1.97.1. The source-change and connection-replay regressions were
both red before the corrections (exit 101). At this checkpoint the full
local matrix, hosted quality gates and Windows portable build are pending.

### Local verification and hosted runs

All local gates below ran against
`0a13ef9cd44bee9db40a771d4dc965e9fd18ffdc` on Linux x86_64 with Rust/Cargo
1.97.1 and separate temporary profiles. The final implementation SHA is
on `origin/development/saturday-workspace-followup` and descends from the
roadmap commit `8ac24bf`. The diagnostic failure remains isolated on
`recovery/phase-43-6` at `96304d8`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Exit 0 |
| `cargo test --locked -p rcommander --lib chat` | 254 passed, 0 failed, 1 ignored |
| `cargo test --locked --workspace` | 3,279 passed, 0 failed, 15 ignored |
| `cargo test --locked --workspace --all-targets` | 3,256 passed, 0 failed, 15 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --workspace --release` | Exit 0 |

The ignored suite entries are opt-in live services, Codex capacity
exchanges, engine startup, and UI snapshots. Local Windows evidence is a
GNU cross-check. The new application acceptance uses recording providers
in the real chat and dispatcher. One agent implemented and reviewed the
change. Practical Windows use and real model answer quality remain manual.

The hosted jobs were dispatched against the same implementation SHA.
[Quality gates 47917253093](https://github.com/afrowaveltd/RCommander/actions/runs/47917253093)
and [Windows portable build 47917253268](https://github.com/afrowaveltd/RCommander/actions/runs/47917253268)
were in progress at this checkpoint. The earlier portable build from
[a5fef2c, run 47896258533](https://github.com/afrowaveltd/RCommander/actions/runs/47896258533)
is still the verified Windows download while these run. The two optional
hosted jobs for live SFTP and snapshots were skipped by dispatch defaults.

For practical Windows acceptance, extract the portable package and use a
temporary configuration with the intended local model. Analyze a text file
long enough to pause, with recognizable facts near its start, middle and
end. Check the partial coverage copied with the first summary, then
continue to the final single answer. Check that the earlier partial answer
and range reports remain visible. Exercise the end action and confirm that
the accepted reports still copy. If synthesis fails in practical use,
record the coverage, provider message, and whether an explicit retry
reuses the reports.

### Hosted acceptance and verified Windows portable package

The mandatory hosted jobs passed on
`0a13ef9cd44bee9db40a771d4dc965e9fd18ffdc` with Rust 1.100.1.
[Quality gates 47917253093](https://github.com/afrowaveltd/RCommander/actions/runs/47917253093)
finished at 2026-12-07 21:25:47 UTC. The Linux workspace passed 3,279,
failed 0, and ignored 15. Linux Clippy and release, native Windows
regressions, and the downloadable Windows test build passed. The two
opt-in hosted jobs for SFTP and snapshots were skipped.

[Windows portable build 47917253268](https://github.com/afrowaveltd/RCommander/actions/runs/47917253268)
finished at 21:22:40 UTC. Its native chat suite passed 130, failed 0,
and ignored one opt-in live edit. Both the GitHub Actions artifact and the
[Windows portable ZIP](https://github.com/afrowaveltd/RCommander/releases/download/windows-test-48/RCommander-Windows-x64.zip)
were downloaded and compared byte for byte. All 105 ZIP entries passed CRC
verification. The package includes a PE x64 executable and the expected
runtime resources. The `windows-test-48` tag resolves to the implementation
SHA. The previous `windows-test-47` download is also available.

```text
SHA-256  45f756fb5477d201a30708d265a0c126ab87bc9394c8ed5b56edece342bf46d4
```

Implementation commits on `development/saturday-workspace-followup` were
`bcc7007` (copy ownership), `4cd348c` (automatic synthesis), `008fd27`
(owner actions), and `0a13ef9` (terminal stage contracts). Changes cover
the chat model, progressive worker and synthesis adapter, remote grant
retirement, shared chat controls, application fixtures, shared composition
wording, the EN/CS/AR locale packs and the EN/CS chat help. Subsequent
development-branch commits record evidence only. Practical Windows use
with the intended local model remains the owner acceptance step.

## 2026-12-08 — Evening stabilization and CM.1–CM.2a

The goal was direct model choice in everyday chat, separate remembered local
and remote choices, and an inline disclosure question that resumes the same
request. The development branch is
`development/saturday-workspace-followup`. It fast-forwarded cleanly to the
owner's `fd02826ca8b293cf26fb1e22775d8474895b0131`. No unpublished Phase
43.7 work was found. Phase 43.7 remains a separate pending review; the last
verified prior Windows package was test 48 at `0a13ef9`.

Implementation commits:

- `41af47239af817e84e6760e773d40f8fd9f386d6` adds direct provider and
  dependent model selection, exact preference persistence and answer provenance.
- `0618302eb2f0b193bf25f7634a5ec9faabe2c198` adds the per-task local/remote
  switch and scoped consent, durable workspace binding, local-start
  preservation, translations, help and regression fixtures.

The old selector was conditional on routing, kept its choice in the chat
session, and allowed the earlier legacy picker or a later session choice to
affect execution. Chat now reads the profile choices without changing workload
routes or the legacy picker. The next-task checkbox is never persisted. Local
tasks keep the verified on-device constraint through recovery. For remote
tasks, the exact approved endpoint, model, input and sources drive the existing
egress, admission and quota paths. Current-task and answering-model identity
are separate from the next choice. Updated behavior and controls are described
in [English help](Docs/Agent%20chat/en.md) and [Czech help](Docs/Agent%20chat/cs.md).
EN, CS and AR strings are included in both locale packs.

Changed areas include the shared chat surface and recovery, existing Settings
serialization and writer, progressive workspace checkpoints, the existing
inference broker, provider verification and the recording and UI fixtures.
The exact file lists are available with `git show --stat 41af472 0618302`.

Verification uses isolated temporary profiles. The recording cases cover
duplicate model names on different connections, restart, local → remote →
local, Yes and No on both chat surfaces, Enter, a valid existing text permission,
revocation without transfer, and a 65-token remote charge. The remote payload
contained the held question and excluded prior local chat and local source
data. The restored workspace reused its original binding after it was
restored to the profile. A changed or missing binding refused to resume.
The old provider-recovery integration suite passed 13 tests on Linux x86_64.
All implementation, tests and review here were done by one coding agent.
Operating-system UI acceptance and live provider inference are separate
from the headless and loopback recording evidence.

The source commits were published to the development branch. A third
commit, `34101f70806a54558fa8e92b6f00746eeb3b8bf2`, supplies locality
evidence in the existing UI smoke fixture. Both initial workspace test
commands caught the earlier fixture's non-loopback stub. Its existing
transcript and answer assertions passed after the fixture was corrected.
The runs dispatched before the correction were cancelled.

Same-revision verification on `34101f70806a54558fa8e92b6f00746eeb3b8bf2`
includes [hosted quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/48137011405)
and the [Windows portable build](https://github.com/afrowaveltd/RCommander/actions/runs/48137010919).
### Local verification

Linux x86_64 with Rust/Cargo 1.97.1 and isolated temporary profiles.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Exit 0 |
| `cargo test --locked --workspace` | 3,284 passed, 0 failed, 15 ignored |
| `cargo test --locked --workspace --all-targets` | 3,261 passed, 0 failed, 15 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --workspace --release` | Exit 0 |

The workspace run includes 13 provider-recovery and 122 enabled UI smoke
tests. The 15 ignored tests are opt-in live checks and snapshot rendering.
### Windows portable test build

[Windows test 50 ZIP](https://github.com/afrowaveltd/RCommander/releases/download/windows-test-50/RCommander-Windows-x64.zip)
was built and published by
[run 48137010919](https://github.com/afrowaveltd/RCommander/actions/runs/48137010919)
from `34101f70806a54558fa8e92b6f00746eeb3b8bf2`. The tag points to the same
revision. The download passed its ZIP integrity test and contains an AMD64
PE executable. EN, CS and AR localization files match the tagged source
after line-ending normalization. Download SHA-256
`f3e5213c584b353b1e86de9f2819d95092766c36eb67a3deaac2a2b31b809f5b`.
### Hosted quality gates and remaining acceptance

[Quality gates run 48137011405](https://github.com/afrowaveltd/RCommander/actions/runs/48137011405)
is green on the same revision. The hosted Linux workspace suite passed
3,284 tests with 15 ignored. Native Windows model chat passed 135 with
one opt-in live edit ignored in both the quality gate and portable runs.
The Windows authentication and regression job and the Windows downloadable
test build succeeded. The optional live SFTP and screenshot jobs were
skipped. The final focused Linux chat rerun passed 259 with one ignore.
There were zero failures in these completed runs.

The development branch contains the implementation and verification
records. Owner desktop acceptance is still open. No paid inference was
used. The first recommended follow-up is PA.1, a reproducible effective
budget baseline for the progressive analysis report, after the owner has
checked the new controls on Windows test 50 and Linux.

---

## PA — Adaptive analysis budgets and reliable synthesis (2026-12-08)

**Goal.** The owner's Strata run read a 12,342-byte Czech C-programming
transcript correctly and then failed to consolidate: *Synthesis stopped with the
provider reason length*. PA.1–PA.3 were to diagnose the real limit, give a capable
model the room its window actually has, and make consolidation reliable and
detailed. PA.4 (large real-source code comprehension) was explicitly *prepared
for*, not started.

**Branch and commits.** `feature/pa-adaptive-analysis-budgets`, based on
`development/saturday-workspace-followup` at
`55150f93cdefc5c011a62f38ec80edfe3fc41095`, in its own clean worktree. The prior
`integration/native-workflow-polish` worktree at `/mnt/VM_SSD_240GB/Programming/RCommander-integration`
is untouched and still at `30e5d12`.

| Step | Commit | Subject |
| --- | --- | --- |
| PA.1 | `a9501e0` | one coherent analysis budget, and a failure that names its limit |
| PA.2 | `4091dc5` | give a capable model the room its window actually has |
| PA.3 | `693520a` | detailed synthesis, no needless reduction, bounded recovery |

**The diagnosis.** Seven independent ceilings bound one analysis request and no
single owner knew all of them. In the owner's case the binding one was the final
synthesis allowance, `(context/4).clamp(128, 4096)`, evaluated at the 16,384-token
analysis window the application used regardless of the model's capability: the
provider was asked for `max_tokens: 4096`, produced a detailed answer, and
reported `length`. The provider stated no output ceiling and no owner limit was
set, so nothing else applied. Two further disagreements were real: the range cap
was the ordinary 8 KiB *tool payload* limit, and the 1,024-character reply
instruction was smaller than the 768-token allowance could express — so the
pipeline over-compressed and then refused what it could not use. The failure
message named the provider reason and nothing else.

**What changed.** `rc_runtime::analysis_budget` now owns every ceiling and derives
them once per turn; the analysis details surface shows the live budget and the last
measured request; ranges, overlap, continuity, report capacity and all three output
allowances scale with the usable window; an analysis uses the model's reported
effective context; a stage that stops at its allowance is classified from the
provider's own finish reason, retried at most twice with twice the room when the
input still fits, and reported with its stage and numbers when it does not; and
when the accepted findings fit one final request, no reduction runs at all. See
`ImplementationStatus.md` (PA section) for the full before/after budget table, the
request-count comparison and the per-step detail.

**Measured effect on the owner's own case** (recording fixture, 32K model): two
range requests plus four synthesis stages became one range request and no
consolidation, because a single report about a single source is already an answer.

**Tests.** 21 new tests across rc-core, rc-runtime and the application model;
three existing expectations that encoded the defect were replaced with assertions
of the intended behaviour. Full commands and counts:

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Exit 0 |
| `cargo test --locked --workspace` | 3,311 passed, 0 failed, 16 ignored |
| `cargo test --locked --workspace --all-targets` | 3,288 passed, 0 failed, 16 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo build --locked --workspace --release` | Exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --target x86_64-pc-windows-gnu -p rcommander --release` | Exit 0, 35,323,416-byte `rcommander.exe` |

**Known risks and limits.**

- No real-provider acceptance was run: Strata is not running here, and no
  inference budget was authorized. `crates/rc-runtime/tests/analysis_live.rs` is
  an opt-in harness (`RCOMMANDER_LIVE_ANALYSIS=1`,
  `RCOMMANDER_LIVE_ANALYSIS_MODEL=…`, every request capped by
  `RCOMMANDER_LIVE_ANALYSIS_MAX_TOKENS`, default 1,024) that drives the production
  budget, range assembly and composer against a real local model. It compiles and
  was not executed. **Fixture evidence is not inference-quality evidence.**
- The plan's allowance values are starting ceilings validated by measurement, not
  measured optima; real token counts, latency and answer quality at each allowance
  are still unmeasured.
- `cargo check --target x86_64-pc-windows-gnu --all-targets` fails on the
  pre-existing `crates/rcommander/tests/provider_recovery.rs` (an ungated
  `std::os::unix::fs::PermissionsExt`); the file is untouched here and the hosted
  gate does not use `--all-targets` for that cross-check.
- Windows native test execution, the downloadable Windows test build and the
  owner's desktop acceptance are separate evidence.
- PA.4, Phase 43.7 recovery, clipboard integration and drag-and-drop were not
  touched.

**Hosted gates and the Windows test build.** [Quality gates run
48157271952](https://github.com/afrowaveltd/RCommander/actions/runs/48157271952)
completed `success` on `2ae93a8b90ab8d4a01b49bf1a16bf1907b25b0ac`: the Linux
workspace job (3,769 tests passed, 0 failed, 28 ignored across its steps), the
native Windows authentication guard and the downloadable Windows test build all
succeeded; the two opt-in jobs (real SFTP, headless snapshots) were skipped as
designed. The artifact `rcommander-windows-test-build` (13,958,358 bytes zipped) was
downloaded and checked — `BUILD.txt` names that SHA and states it is a test build,
and the archive holds a 34,603,520-byte x86-64 PE `rcommander.exe` plus `LICENSE`.
Nothing was published as a release and no tag was created.

**Next recommended step.** Run
`RCOMMANDER_LIVE_ANALYSIS=1 RCOMMANDER_LIVE_ANALYSIS_MODEL=<model>
cargo test --locked -p rc-runtime --test analysis_live -- --ignored --nocapture`
against a real local model, then repeat the owner's Strata transcript, and compare
the recorded allowance and finish reason against the table in
`ImplementationStatus.md`. Only then start PA.4, with the deterministic source
inventory the plan requires.

## 2026-12-09 — Evening development handoff

The session prioritized reviewed Ollama inference, sticky composer selection,
responsive Markdown, adaptive analysis and native chat. The local
`development/saturday-workspace-followup` branch started clean at
`55150f9` and fast-forwarded to the remote `0bff0b5`. PR #73 is already in
this branch's history. PR #75 and PR #77 supplied candidate changes that
were reviewed and adapted here. PR #76 supplied the roadmap. The PA branch
at `4fe4114` was integrated with a reviewed-transport regression correction.
The branch has local commits. Its remote remains at `0bff0b5` and `main`
has not received this session's changes.

| Commit | Scope |
| --- | --- |
| `93c34b3` | Ollama response identity, usage and reviewed DeepSeek transport |
| `f57ab8f` | Composer model selection and recurring disclosure review |
| `5da97b5` | Shared Markdown renderer, text wrapping and block scrolling |
| `d897e57` | PR #76 roadmap |
| `e332e81` | Adaptive analysis merge and reviewed JSON budget guard |
| `ee8da4e` | Provider timing, chat phase and local model acceptance telemetry |
| `6f30338` | Provider-default output for Auto in direct chat |
| `d4c39f4` | Resizable settings dialogs |
| `72905dc` | Native chat viewport, restore and shared composer state |
| `3e0a426` | Markdown smoke assertion, native evidence and upstream Craft review |

The changes cover provider adapters in `rc-llm`, the existing inference
broker in `rc-network`, range budgets in `rc-runtime` and `rc-core`,
the chat and window surfaces in `rcommander`, EN/CS/AR locale packs and
EN/CS user help. The full file list is available with
`git diff --name-status 0bff0b5..3e0a426`.

### Same-revision verification

Linux x86_64, Rust/Cargo 1.97.1, with isolated temporary test profiles.
The source and tests below are at
`3e0a4265d0ade00a43358243e48879935a081d0e`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Exit 0 |
| `cargo test --locked --workspace` | 3,321 passed, 0 failed, 16 ignored |
| `cargo test --locked --workspace --all-targets` | 3,298 passed, 0 failed, 16 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo build --locked --workspace --release` | Exit 0, Linux x86_64 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --release --target x86_64-pc-windows-gnu -p rcommander` | Exit 0, Windows x64 GNU cross-build |
| `cargo test --locked -p rc-i18n` | 83 passed |
| `cargo test --locked -p rcommander --test i18n_keys` | 5 passed |
| `git diff --check` | Exit 0 |

The two sets of EN/CS/AR packs match byte for byte. The opt-in cases cover
paid inference, local Strata, local Ollama analysis/edit, SFTP, Codex
capacity exchange, engine startup, live GitHub and snapshots. The local
Ollama analysis harness was run separately with a verified on-device model.
One agent authored and reviewed the work. Test logs and synthetic X11
screenshots are under `target/gates/evening-2026-12-09/`, with the final
matrix under `verified/`.

The CPU-only Gemma 9B Q4_0 acceptance pinned 8,192 context and four threads
on the local Ryzen 9 host. The `analysis_live` binary passed with a
512-token limit per request. It covered a 12,420-byte synthetic Czech
transcript in three ranges and completed final synthesis in 226.3 seconds.
The runner peaked at approximately 10.9 GiB RSS. Active generation was
5.13–6.33 tokens/s and time to first visible text was 12.9–79.5 seconds.
Ollama reported zero VRAM after all four calls. See
`local-gemma-cpu-verified.log` and `local-gemma-cpu-verified-placement.log`.

The Linux debug application created a separate X11 window. Native move,
resize, KWin maximize and restore, explicit return, and system close passed.
During a reviewed loopback stream, closing the native window restored the
original panel with Cancel still accessible. Exactly one request completed,
retaining both visible fragments and the provider's answering identity. A
second question required its own review. The verified build produces
`target/release/rcommander` and
`target/x86_64-pc-windows-gnu/release/rcommander.exe`. The latter is a
local cross-build. Hosted gates, Windows desktop use, physical multi-monitor
and mixed-DPI acceptance remain open. No paid inference or release
publication was performed.

### Remaining work

Finish PA.3a on the existing admission and ledger path. The current direct
Auto correction leaves routed and progressive allowances in force. Add
answer-preserving continuation from a genuine length finish, including
non-progress and repetition detection, source revalidation, authorization,
quota and cancellation. The current retries remain bounded stage retries.
Repeat the owner's detailed long synthesis under the exact provider
configuration to attribute the limit.

UX.3b still needs Arabic bidirectional layout support and desktop
acceptance on long, resized transcripts. UX.3c still needs the remaining
complex dialogs audited and Windows native relocation checked.
UX.3d and the Craft invoice workflow are pending. The next document step
is versioned PDF page extraction through the existing preview worker and
progressive source path. The upstream Craft source findings and community
MCP references are in [ImplementationStatus.md](ImplementationStatus.md).

## 2026-12-09 — PA.3a answer-preserving continuation

**Goal.** The previous session ended with the remaining PA.3a items named: "finish
PA.3a on the existing admission and ledger path… Add answer-preserving
continuation from a genuine length finish, including non-progress and repetition
detection, source revalidation, authorization, quota and cancellation. The
current retries remain bounded stage retries."

That was the state: a stage that reached its output allowance had two options —
regenerate with a wider allowance, or fail — so the owner's long synthesis
produced a detailed answer that stopped mid-row and was reported as a failure.
The text the model had already written was thrown away, and the retry paid for it
again.

**Starting revision.** `7035f1f8f716c771dd2cfda1be3624ff01da0bc6` on
`development/saturday-workspace-followup`, clean tree, equal to the verified
remote head. The recorded baseline was reproduced exactly before any change:
3,321 workspace tests passed, 0 failed, 16 ignored.

| Step | Commit | Subject |
| --- | --- | --- |
| PA.3a.1 | `d342ff5` | Read a finish reason as an answer that can be continued |
| PA.3a.2 | `f69ea0f` | Continue a synthesis answer instead of regenerating it |
| PA.3a.3 | `f166eaa` | Continue an ordinary chat answer at its own boundary |
| PA.3a.4 | `f445d23` | Bound the owner's limit, and test the continuation guarantees |

**What was reused.** Nothing was added as a parallel subsystem. The new
`rc_runtime::answer_continuation` is a pure module with no I/O that the existing
consolidation composer and the existing ordinary chat round both call. Admission,
quota reservation and settlement, disclosure consent, source-version
verification, cancellation and the audit trail keep their existing owners: every
continuation is one more request through the caller's own dispatch or round
closure, so it passes exactly the checks the first request passed and is billed
exactly once.

**Three decisions, each measured rather than assumed.**

- *Deduplication is deliberately weak.* An echo that begins a line counts as a
  repeat from 8 characters; an inline one must reach 32. "The document" can end
  one clause and begin the next, and deleting it would lose real text, so below
  either threshold the answer keeps a visible repeat instead of risking removal
  of content that was meant to be there. This is the plan's "deduplicate only
  when overlap is sufficiently established" made concrete and testable.
- *Nothing is inserted at the join.* The first implementation added a space when
  both sides ended and began with word characters. A test caught it corrupting a
  character-level continuation — "…a continu" plus "ation of…" became "continu
  ation" — which is the ordinary shape of a token-limit boundary. A model asked
  to continue at character level emits its own boundary space, so the rule became
  verbatim joining, with `Boundary::trailing` reporting the ambiguous case
  instead of guessing at it.
- *The repetition guard runs before the join.* A test caught the ordering: a
  guard that notices a repeat after appending has already written it, and the
  owner reads the same sentence twice. Both paths now ask
  `Continuation::repeats` first.

**Order of attempts inside one stage.** A complete answer is accepted. A stage
that stopped at its allowance *having written something* keeps that text and is
continued at the same allowance. A stage that stopped having written nothing —
the allowance went to reasoning — keeps the previous behaviour, a wider allowance
within `SynthesisRetry`. A provider failure during a continuation keeps what
arrived and states the reason.

**Bounds.** Three continuations for a synthesis answer, two for an ordinary one.
These bound requests, not answer length: a model that keeps stopping is not going
to finish, and each attempt is a metered request. Progress and repetition end the
answer earlier. An explicit owner generation ceiling is a decision, so the
composer disables continuation under `user_output_cap` and an ordinary round
returns unchanged.

**What the owner sees.** The transcript line stays one answer, and a continued
answer ends with a sentence saying it was continued after the provider reached
its output limit — or that the limit was reached again so the end may still be
missing — plus the reason continuation stopped. The note is part of the line, so
a copied answer carries it. A limit that was worked around withdraws the failure
message and the retry action; one that was not keeps both, and
`ProgressiveSession::synthesis_partial` keeps the text so the retry action
finishes *that* answer through the new
`WorkspaceSynthesis::continue_in_stages` rather than composing the findings
again.

**Files.** `crates/rc-runtime/src/answer_continuation.rs` (new, the shared core),
`crates/rc-runtime/src/workspace_synthesis.rs` (the composer),
`crates/rc-runtime/src/dispatch.rs` (`Receipt::absorb`), and in the application
`crates/rcommander/src/model/chat/continuation.rs` (new, the ordinary round),
`chat.rs`, `chat/progressive.rs`, `chat/progressive/synthesis.rs`,
`chat/document.rs`, `ui/chat_window/analysis.rs`. EN/CS/AR locale packs and their
`rc-i18n` copies gained the continuation keys. Nothing outside PA.3a was
refactored.

### Verification

Linux x86_64, Rust/Cargo 1.97.1, isolated temporary test profiles. Full gates are
recorded in the table below; each slice was run to green before it was committed.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Exit 0 |
| `cargo test --locked --workspace` | 3,365 passed, 0 failed, 16 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo test --locked -p rc-i18n` | 83 passed |
| `cargo test --locked -p rcommander --test i18n_keys` | 5 passed |
| `cargo build --locked --workspace --release` | Exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --release --target x86_64-pc-windows-gnu -p rcommander` | Exit 0 |

The workspace count rose from 3,321 to 3,365: 27 new tests, and two existing
expectations replaced with assertions of the intended behaviour. Both
replacements are named in the commit that made them: the recovery of a
length-limited stage is now a continuation at the same allowance rather than a
retry with a larger one, and an answer that stopped at its allowance is now kept
rather than discarded.

**All-targets and live evidence.** `cargo test --locked --workspace --all-targets`
passed 3,342 with zero failures and 16 ignores. The opt-in analysis harness was
run against an already-installed local `gemma:latest` (Gemma 9B Q4_0, effective
context 4,096 tokens, zero VRAM reported) with a 96-token per-request cap chosen
so the answer could not finish in one generation. It read a 12,420-byte synthetic
Czech transcript in eight ranges and recorded
`stage File attempt 0: output<=96` → `length` followed by
`stage File attempt 1: output<=96` → `stop`: the second request asked for the
**same** allowance, which is the observable difference between PA.3a's
continuation and the previous wider-allowance retry. `CrossSource` repeated the
same pair. The run used 9,430 prompt and 716 answer tokens in 60.9 seconds at
5.1–16.6 active tokens per second. The fixture gained a warmup request because
`/api/ps` reports an effective context only for a loaded model. Logs are under
`target/gates/pa3a/`.

**Not tested.** The owner's own 245,353-byte `dialogs.rs` workload under the
exact provider configuration, Windows native test execution, the Linux desktop
acceptance and
physical multi-monitor/mixed-DPI checks were not re-run for this slice; the
Windows GNU build is a cross-build and not runtime verification. The reference
ten-year-old Core i5 notebook was not available. UX.3d (shared native document
extraction) and the Craft MCP gateway were **not started**: PA.3a was the
priority and the session budget went to finishing it coherently rather than
opening a second front.

### UX.3d.1 — one shared document structure, and PDF text read page by page

The handoff named versioned PDF page extraction as the next document slice. This
session delivered its foundation: the structure the preview and AI-assisted
reading must share, and a bounded PDF text reader on top of it. Commit
`ff413a7`. Nothing is wired to a surface yet, so no user-visible capability is
claimed.

**What was reused, and what was not built twice.** `rc-viewer::pdf` already ran
an optional Poppler program through a `PATH` lookup, a deadline and a child
killed on timeout or cancellation; `pdf_text` uses that same discipline with a
different program, and `program`/`run` were made crate-visible rather than
copied. The source revision reuses `rc_core::checksum::hash_file`, a streaming
SHA-256, so naming a document never loads it. No dependency was added, and no
second parser exists for any format.

**The two distinctions the slice exists for.** A page that produced no text keeps
its location and is reported as having no text layer; a document where *no* page
produced text reports that OCR is required, because a scan is not an empty
document and only OCR could read it. And an encrypted PDF is reported as
encrypted rather than malformed, since the advice differs.

**Tests.** 18 new tests in `rc-viewer`, running against the real Poppler installed
here (25.03.0) and against a synthetic PDF the fixture writes itself — with a
real cross-reference table computed from byte offsets — so the document Poppler
reads is visible in the test rather than committed as an opaque binary. They
cover a real two-page extraction, text and no-text pages, a page range reporting
partial coverage of the whole, a document with no text layer, out-of-range pages
refused rather than clamped, a malformed document, cancellation before and during
a read, and a document that changes mid-run. The extraction tests state Poppler
as a precondition instead of skipping silently, and they executed here.

`cargo test --locked --workspace` passed 3,383 with zero failures and 16 ignores;
`--all-targets` passed 3,360; Clippy with warnings denied and `cargo fmt --check`
exit zero. One pre-existing, concurrency-sensitive test
(`workspace_checkpoint_detects_changed_unread_bytes_before_resuming`) failed once
with a lock-contention message in a full run and then passed three times in
isolation and in the following full run. It is recorded rather than papered over
and is unrelated to this slice.

**Not done.** Office extraction of any kind; wiring the extraction to the preview
or to progressive analysis; a real encrypted-PDF fixture; OCR. The contract has
the location variants for sections, worksheet ranges and slides, which is not the
same as having their parsers.

**Next recommended step.** Repeat the owner's original detailed analysis of the
245,353-byte `dialogs.rs` under the exact provider configuration — the run that
produced the interrupted answer this slice exists to preserve — and record the
assembled answer length, the continuation count and the end of the answer. The
mechanism is now verified against a real local model with a forced length finish;
what is still missing is that specific workload and that specific provider. Only
then start PA.4, and only then UX.3d.

## 2026-12-09 — Tool-registry documentation, and document extraction reaches a workflow

**Starting revision.** `bc060ce89154ec04a8083043ad08091b0d626443` on
`development/saturday-workspace-followup`, clean tree, equal to the verified
remote head. The recorded baseline (3,383 workspace / 3,360 all-targets, 16
ignored) was not re-measured before the first change; the first full run after it
was, and is below.

| Step | Commit | Subject |
| --- | --- | --- |
| Reconciliation | `1ce3c56`, `476c479` | the two PR #78 documentation commits, cherry-picked |
| UX.3d.2a | `f2f7f6f` | Read a selected PDF as pages, never as bytes |
| UX.3d.2b | `e2ec1e4` | Show a PDF page's text beside its picture |

### Repository reconciliation

PR #78's branch is two documentation commits on top of `7035f1f`, adding
`Docs/ToolRegistry-TaskScopes-Media-2026-12-09.md` and
`Docs/NextAssignment-ToolRegistry-2026-12-09.md`. It was reviewed and both
commits were cherry-picked with `-x` so the provenance is recorded. No conflict:
the branch touches only those two files, and nothing in the completed
implementation was overwritten. Development stayed on
`development/saturday-workspace-followup`.

`ImplementationPlan.md` gained a **TR** section that places the specification in
the dependency order and maps each increment onto the existing phases it extends
(16.31–16.37, 18, 25.12, 27, 40.1–40.3, 42.1–42.8), naming the existing owner each
part reuses. It adds no second registry, permission engine or installer, and says
so explicitly, because that was the owner's condition for the architecture.

### UX.3d.2 — the extraction reaches a real workflow

The previous slice's honest limitation was that nothing used the extraction, and
that made a live defect rather than only a missing feature: a selected PDF went to
the byte reader, so a model received compressed object syntax and was invited to
reason about the container instead of the document.

One transport now serves both vocabularies. `with_original_readers` splits the
approved sources by magic bytes — the extension only to name a container with no
extractor yet — and offers `read_selected_text` for text files and
`read_document_pages` for documents, each naming only its own spellings. The page
reader answers in pages: 1-based, ≤32 pages and ≤8 192 bytes per call, a revision
on every result, whether each page had a text layer, and an explicit `next_page`.
A document is opened once per turn, so ten page reads hash the file once, and a
change mid-turn fails the read rather than re-attributing pages to a revision the
model was not told about.

Missing components became structured facts instead of opaque failures:
`DocumentError::MissingTool` carries the absent `Component`, `CapabilityGap`
turns it into what to obtain, a zipped Office format names the Office extractor
rather than the PDF reader, and encrypted or damaged documents are deliberately
*not* reported as gaps because installing software would not help them.

Executable resolution was split into a pure `resolve(name, path)` and pinned by a
test — only absolute `PATH` directories, so a relative entry cannot substitute the
program that reads the owner's document. The first version of that test mutated
the process `PATH`; that would have raced every other test in the crate reading it,
so the resolver was made pure instead of the test being made to work around it.

The F3 preview shows the rendered page and, behind a toggle, the same page's text
from the same extraction the agent reads, which is what makes an agent's page
citation checkable. The document is opened once and kept; open and page reads run
on workers.

### Verification

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Exit 0 |
| `cargo test --locked --workspace` | 3,397 passed, 0 failed, 16 ignored |
| `cargo test --locked --workspace --all-targets` | 3,374 passed, 0 failed, 16 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo build --locked --workspace --release` | Exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --release --target x86_64-pc-windows-gnu -p rcommander` | Exit 0 |
| `cargo test --locked -p rc-i18n` | 83 passed |
| `cargo test --locked -p rcommander --test i18n_keys` | 5 passed |
| Poppler used by the document tests | 25.03.0, present on the verification host |

Fourteen new tests, all executed against real Poppler on synthetic PDFs the
fixtures write themselves. The workspace count moved 3,383 → 3,397. EN/CS/AR
packs gained the capability-gap and preview vocabulary, and both `rc-i18n` copies
were regenerated byte-identical.

**Not verified this session.** The Windows GNU build was rebuilt but no native
Windows test execution was run, and the Linux desktop was not exercised: the
preview text toggle compiles and the extraction under it is tested, but no
fixture asserts that the toggle displays page N's text. That gap is recorded in
the status document rather than implied to be closed.

### PA acceptance — what blocked it

PA.4 and the repeat of the owner's detailed `dialogs.rs` analysis were not
executed, for a concrete reason rather than an omission. The configured Strata
connection (`strata-local-1`, `http://127.0.0.1:8080`, startup program
`/home/sa-admin/.local/bin/strata`) is present in the settings but nothing listens
on that port, so the exact provider configuration of the owner's run is
unavailable here. The workload is ~245 KB today and the pinned 449,803-byte file
is reproducible from `fd5695b`; at the 5–16 generated tokens/s measured last
session it is many hours of inference, and no such budget was authorized. Starting
the engine or spending hours of local inference was not done on this session's own
initiative.

### Next recommended step

Connect the page-based documents to **progressive analysis**, which is the one
part of the owner's request still unanswered ("analyze this PDF" for a large
document). The design that avoids a second reader is a derived, application-owned
text projection with a page map: the existing byte-range checkpointing, coverage
and synthesis keep working unchanged, and a finding still resolves to a page. Then
TR.1 compact discovery, then TR.2 with the task-scoped grant, because a grant is
only meaningful once there are scoped operations to grant.

## 2026-12-09 evening — mounted volumes and the parent row

**Starting revision.** `e210d6431916401376709cffc984b90bcfee5266` on
`development/saturday-workspace-followup`, clean tree, equal to the verified remote
head. Baseline 3,397 workspace / 3,374 all-targets was not re-measured before the
first change; the first full run after it is recorded below.

| Step | Commit | Subject |
| --- | --- | --- |
| Volume selector | `fcc565a` | Offer every mounted filesystem, not only the labelled ones |
| Parent row | `b00f47a` | Make the parent directory a row, and start the cursor below it |

Both are owner-requested usability corrections, done first so they are in the build
the owner takes to work. Neither touches PA.3a, the document extraction or any other
completed slice.

### The volume selector

This machine reproduces the owner's report exactly, which is the only reason the fix
is trustworthy: the old rule offered **none** of the nine unlabelled volumes here,
and the new one offers all ten including the root.

Membership was decided from the display label, and an unlabelled filesystem used its
mount path as its label — a path begins with `/`, which the picker rejected as
"path only". One value answered both "how is this shown" and "does this exist". A
second rule hid every filesystem type beginning with `fuse`, which here is every
NTFS volume.

`rc_core::mounts` now owns the inventory: mountinfo first with `/proc/mounts` as the
fallback, octal escapes decoded so `/mnt/My Disk` names a directory that exists,
classification from filesystem type and mount point only. `/etc/fstab` is parsed
but deliberately not an input — a promise to mount is not a mounted filesystem — and
unmounted fstab entries are proven absent by test.

The judgement calls worth knowing: the root is a volume and is offered; `/boot` and
`/boot/efi` are not, being kernel and firmware rather than data; FUSE is judged per
type, so sshfs and rclone are data and the desktop's own plumbing is not; `/mnt` is
not treated as removable, because a mount point says where something is mounted, not
whether it can be unplugged; and several mount points on one device all survive.

Free space moved behind `VolumeCache`: the selector used to ask every volume for its
free space on every rendered frame, so one unreachable network share could stall the
window. It reads a shared three-second reading, invalidated by an explicit refresh and
by opening a volume, and both selectors use the same rows.

### The parent row

`show_parent_entry` already existed and defaulted to off. It is now on for a new
profile, the row uses the up glyph rather than a plain folder, and the redundant Up
button yields to it — returning when the row is hidden, so nothing is lost.

Making it the default exposed two defects in the mechanism, both fixed here: a root
inserted an empty-path row that navigated nowhere, and a fresh listing put the cursor
on it, so the first Enter after entering a directory would leave again. The cursor now
starts on the first real entry, `Home` too, with the row one step above.

**One thing the owner must know.** Their own settings file stores
`show_parent_entry = false`, and that is indistinguishable from a deliberate choice —
the file serialises every field, so an inherited default and a chosen value look the
same. The assignment forbids silently overwriting an intentional preference when the
distinction cannot be established, so it is left alone. **The Show menu now has
"Parent row (..)", which turns it on for both panels in one click.** A fresh profile
gets it automatically.

Twenty existing tests assumed row zero was the first file. Each was re-pointed at the
real behaviour rather than weakened — content assertions exclude the navigation row,
cursor helpers land on the first real entry, and two tests that asserted an unreadable
directory shows nothing now assert it shows exactly the way back out, which is an
improvement.

### Verification

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Exit 0 |
| `cargo test --locked --workspace` | 3,423 passed, 0 failed, 16 ignored |
| `cargo test --locked --workspace --all-targets` | 3,400 passed, 0 failed, 16 ignored |
| `cargo build --locked --workspace --release` | Exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --release --target x86_64-pc-windows-gnu -p rcommander` | Exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo test --locked -p rc-i18n` | 83 passed |
| `cargo test --locked -p rcommander --test i18n_keys` | 5 passed |

### Documentation added

`ImplementationPlan.md` gained a **CP** section recording the owner's community plugin
security direction: isolation classification (native in-process, restricted runtime,
isolated worker), inert pre-installation inspection reusing the progressive analysis
and capability discovery, a structured risk report that separates deterministic
findings from AI interpretation, revision-bound reassessment on update, and runtime
enforcement through the existing broker and audit. It states plainly what a low-risk
assessment may not do, that popularity is not security evidence, and that a plugin
runtime is an investigation rather than a commitment.

### Next

The immediate usability work is done. Then, in the owner's stated order: progressive
PDF analysis through a derived projection with a page map (the one part of the
document request still unanswered — a large PDF still cannot be analyzed), then Office
extraction, then compact Tool Registry discovery, then the developer vertical with the
task-scoped grant. PA.4 and the dialogs.rs acceptance remain blocked on the Strata
endpoint being unavailable here and on an unauthorized inference budget; the owner's
own hardware tests this weekend are the right occasion for them.

### Downloadable Windows test build

The owner takes a build to work, so the repository's own portable workflow was run on the exact
branch head rather than leaving a cross-build as the only Windows evidence.

| Item | Value |
| --- | --- |
| Workflow | `windows-portable.yml`, run [48406231605](https://github.com/afrowaveltd/RCommander/actions/runs/48406231605), `workflow_dispatch` |
| Source commit | `b00f47abfbc1c3d00c23d03ae08ff194dc916423` — both usability corrections included |
| Result | `conclusion=success`, 19m52s |
| Artifact | [windows-test-51](https://github.com/afrowaveltd/RCommander/releases/download/windows-test-51/RCommander-Windows-x64.zip) — `RCommander-Windows-x64.zip`, 14,490,969 bytes, SHA-256 `d8f82afba96cc542185b4e9d39c137124a4e0d9796b06395f63580cc13b0b159` |

The archive was downloaded and opened here rather than taken on trust: it contains a 34,825,216-byte
`rcommander.exe` that `file` identifies as `PE32+ executable for MS Windows 6.00 (GUI), x86-64`, and
the `locales/`, `Docs/`, `themes/` and `prompts/` trees including the EN/CS/AR packs with this
session's keys. The release body names the same commit.

This is a downloadable test artifact, not a release: it is a pre-release, unsigned, and it was
**not executed on Windows here**. Running it is the owner's acceptance, and no native Windows
runtime claim is made from this evidence.

## 2026-12-09 late — SSH interoperability: the Windows backend, honest diagnostics, and a trust store that stops crying wolf

**Starting revision.** `b7cfb28b03e2c6c44344844414971254397f8938` on
`development/saturday-workspace-followup`, clean tree, equal to the verified remote head.

**What the assignment asked.** The owner could not connect to an SFTP server that works
from another SSH client, with the failure reported during key exchange. The exact server
configuration and error text were unavailable, so the instruction was to investigate and
reproduce locally rather than assume the password.

### 1. The defect is a Windows build configuration, not the connection code

The fastest way to be wrong here was to trust the report's phase. So the first thing built
was a **real** server: `.github/scripts/test-local-sftp.py` now starts five loopback
`sshd` instances as the invoking user (ed25519+ecdsa+rsa keys; one key type each; and one
restricted to a key-exchange method this client does not implement). Against a default
OpenSSH 10.0p2 server the existing client **works**: connect, authenticate by key, list,
upload, download, mkdir/rmdir, delete, and record the host key. So the Linux code path is
sound and the fault is elsewhere.

It is elsewhere in a specific way. `ssh2 = "0.9"` picks libssh2's crypto backend at
compile time. Without `openssl-on-win32` it uses Windows CNG, and the vendored libssh2
1.11.2 sets `LIBSSH2_ED25519 0` in `wincng.h` and leaves `LIBSSH2_ECDSA 0` behind an opt-in
define. The client's entire key-exchange offer therefore becomes finite-field
Diffie-Hellman:

```
client (WinCNG): diffie-hellman-group-exchange-sha256, group16-sha512, group18-sha512, group14-sha256
server (OpenSSH 10.0 default): mlkem768x25519-sha256, sntrup761x25519-sha512,
                               curve25519-sha256, ecdh-sha2-nistp256/384/521
```

Empty intersection → the handshake dies **before any credential is sent**, which is exactly
what "fails during key exchange" looks like and exactly why the password was never the
problem. Reproduced from the client side without Windows, by forcing the same offer list:

```
default preferences    : HANDSHAKE OK
DH only (the WinCNG set): HANDSHAKE FAIL code=Session(-5) "Unable to exchange encryption keys"
```

`LIBSSH2_ERROR_KEX_FAILURE` is the real, measured code. The published Windows workflow
already installs vcpkg OpenSSL *for SFTP* — it had no effect, because the backend was CNG.

**The fix is one target-scoped dependency**, with the reasoning recorded in
`crates/rc-remote/Cargo.toml`: `ssh2/openssl-on-win32` for `cfg(all(windows, target_env =
"msvc"))`. That is the toolchain the published build uses. `x86_64-pc-windows-gnu` stays on
CNG because there are no mingw OpenSSL files in the verification environment, and it is a
compile-only gate; that limitation is written down rather than hidden. Nothing weakens:
libssh2 1.11 compiles SHA-1 host-key signatures out of *every* backend, so the fix adds
modern algorithms rather than trading strong ones away, and a test asserts `ssh-rsa` is
never offered.

### 2. A failure that can be acted on

"I cannot connect" produced `ssh handshake failed: -5 Unable to exchange encryption keys`.
That sentence cannot distinguish a wrong password from a server that shares no algorithm,
so nobody — the owner, an administrator, or a later agent — could act on it.

`crates/rc-remote/src/ssh.rs` now separates 15 causes across 7 phases, carries libssh2's
numeric code with its documented name, the server's identification string, and **what this
client offered**. The server's own offer is deliberately absent and the report says so:
libssh2 1.11 does not expose `KEXINIT`, and inventing a plausible list would be a lie in a
bug report. `SshCapabilities::probe()` reads the linked library at run time, so the report
describes the binary that actually ran.

The single most important line in that module is `is_credential_rejection()`. The five
attempts / fifteen-minute lockout is worth exactly as much as that predicate, so a
`LocalError` — a missing key file, an unusable agent, an allocation failure — and every
negotiation, network, trust and cancellation cause answer `false`, with tests enumerating
all fifteen.

### 3. A trust store that stops crying wolf, and asks when it should

Two separate defects, both real:

* **One key per host and port.** OpenSSH servers ship ed25519 *and* ecdsa *and* rsa keys,
  and which one is negotiated can differ between connections — including across this very
  fix, where a CNG build never negotiated ed25519 at all. The old store called that
  "possible man in the middle". It is now keyed by host, port **and algorithm**, and the
  four outcomes (`Trusted`, `Unknown`, `NewKeyType`, `Changed`) lead to four different
  answers. A new key type adds an identity and never replaces one; a changed key of an
  already-trusted type is still refused under every policy.
* **Silent failure.** `KnownHosts::load(..).unwrap_or_default()` turned an unreadable file
  into "nothing is trusted yet", and a failed save was discarded after the connection had
  already been allowed. Both are now errors the user sees, and saving is atomic
  (temp file, `sync_all`, rename) so a trusted key cannot vanish in a power loss.

`HostKeyPolicy::Interactive` is new and is the default for a **new** profile. It asks a
human between the handshake and authentication — nothing is sent before the answer — with
`TrustAndRemember` / `TrustOnce` / `Cancel`, a real OpenSSH `SHA256:` fingerprint, and, for
a changed key, the old fingerprint beside the new one and *cancel* pre-selected so a
careless Enter cannot replace a verified identity. A one-time approval persists nothing, so
a later attempt has to convince someone again; that is what keeps one approval from
authorizing a key it was never granted for. A prompt that times out returns `Cancel`, and
cancellation is not an authentication failure.

An existing profile that stored `tofu` keeps it. That distinction cannot be recovered from
the file — a serialised default looks identical to a choice — so, following the rule the
owner has already set for settings, nothing is rewritten.

### 4. Verdict on the owner's report

Two things are true and both are recorded:

* If the owner's test was the Windows build, the cause is identified and fixed with high
  confidence, and the report format means a repeat can be diagnosed instead of guessed.
* The exact endpoint was not reproduced here, so it stays an **open acceptance case**. It
  closes when the owner runs the new Windows build against that server, or pastes
  `SshFailure::report()` from it — which now says which phase, which code, and what this
  client offered.

### Verification

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo test --locked --workspace` | 3,447 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,426 passed, 0 failed, 21 ignored |
| `cargo build --locked --workspace --release` | Exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --release --target x86_64-pc-windows-gnu -p rcommander` | Exit 0 |
| `cargo test --locked -p rc-remote --features sftp` | 137 passed, 1 ignored |
| `cargo test --locked -p rc-core --lib knownhosts` | 15 passed |
| `python3 .github/scripts/test-local-sftp.py` | 6 passed, 0 failed, real `sshd` |

### Deliberately not done, and why

* **The interactive decision has no dialog in the GUI yet.** `rc-remote` implements and
  tests the entire path, the policy is selectable, and it is the new-profile default — but
  `rcommander` passes no prompt, so an interactive profile currently refuses an unknown
  identity with a clear message instead of asking. That is the honest next slice; it needs
  the dialog, the channel between the worker thread and the model, and the localization.
  Until it lands, a new profile created in the dialog will refuse an unknown host with
  "the interactive host-key policy needs a person to confirm …", which is accurate but not
  the intended experience. Prefer `tofu` explicitly if the current build is taken to work.
* **Native Windows execution** is unverified from Linux. Compilation and the cross-check
  are not a runtime pass.
* **Password and keyboard-interactive** cannot be covered by the fixture: `sshd` needs
  `/etc/shadow` or PAM, which needs root.

### Next

1. Close the interactive-trust UI gap (13.8): worker↔model channel, dialog with the three
   decisions, EN/CS/AR keys, and a UI test that a cancelled dialog does not count as a
   failed login.
2. Keyboard-interactive with an explicit prompt surface rather than sending the password to
   the first challenge (13.2).
3. Then the remaining order is unchanged: progressive PDF analysis, Office extraction,
   compact Tool Registry discovery, developer tools with task-scoped grants.

### 5. The identity question reaches the window (13.8, second commit)

The first commit left the interactive policy correct but inert in the application:
`rc-remote` could ask, but nothing asked on its behalf, so an interactive profile refused
an unknown server with an accurate message instead of a question. That is now closed.

The worker raises `ConnectEvent::Trust(request, reply)` on the channel it already uses for
progress and then **blocks** on a one-slot reply channel, so the drawing thread is never
blocked and nothing can reach the server until the human answers. `Dialog::HostTrust`
shows the endpoint, the key type, the fingerprint in monospace, and — for a changed key —
the previously trusted fingerprint and algorithm beside it; for a new key type it names
the types that are already trusted, so "the server added a key" never reads as "the server
was replaced". Three buttons: *trust and remember*, *trust this connection only* (with a
hover hint that says plainly that nothing is recorded and a different key will never be
covered by that answer), and *cancel*.

Three details are worth stating because they are the security-relevant ones:

* **Closing the window is a decision.** The window's × answers `Cancel`, and the worker
  returns at once; only the 900-second backstop would otherwise resolve it.
* **The reply slot is consumed on use.** `pending_trust` is `take()`n, so a second click,
  or an answer arriving after the worker gave up, cannot be delivered to a later attempt.
* **A changed key is never the default.** `HostTrustSituation::default_decision` returns
  `Cancel` for a changed key — pinned by test — so a careless Enter cannot replace a
  verified identity.

Localization was added in EN, CS and AR, in **both** locale trees (`locales/` and
`crates/rc-i18n/locales/`), which must stay byte-identical because the compiled-in pack and
the shipped pack are compared by test. That test caught a real mistake here: `trust.once`
was used for both a button label and a status message, so the status key became
`trust.once.done`.

Verification for this second commit: `cargo fmt --all --check` clean;
`cargo clippy --locked --workspace --all-targets -- -D warnings` clean;
`cargo test --locked --workspace` **3,453 passed, 0 failed, 21 ignored**;
`cargo test --locked --workspace --all-targets` **3,430 passed, 0 failed, 21 ignored**;
`cargo test --locked -p rc-i18n` 68 + 5 + 10 passed; `rcommander --test i18n_keys` 5 passed.

**Honest gap.** No automated test drives a real unknown host from the GUI through the
dialog: that needs a listening server created inside the UI test process. What is tested is
the channel contract (a raised question reaches the model, the answer reaches the waiting
worker, no worker means a discarded no-op), the default-decision rule, and the rendering
and localisation. The end-to-end confirmation is a manual step for the owner: point an
interactive profile at the fixture server with an empty trusted-host list and confirm the
dialog appears before any password prompt does.

### 6. The CI consequence of choosing the OpenSSL backend

Selecting `ssh2/openssl-on-win32` for MSVC made OpenSSL a build dependency of every MSVC
job that builds a crate depending on `rc-remote` — and a check of the workflows showed that
only `windows-portable.yml` installed it. The two `quality-gates.yml` Windows jobs
(`windows-auth-guard`, which tests `model::remote`, and `windows-test-build`, which links the
application) would have failed to find OpenSSL headers or libraries. Both now install
`openssl:x64-windows-static-md` and carry `VCPKG_ROOT` and `VCPKGRS_TRIPLET` at job level, so
every step inherits them; the workflow files are valid YAML and the change is committed
(`1e71b1a`).

This is worth recording as a lesson rather than a footnote: a dependency change that is
correct for the code is not necessarily complete, and the workflows are part of the
verification surface.

### 7. The Windows build proves the backend change

`windows-portable.yml` was dispatched on `1e71b1ab` and **succeeded**
([run 48418233037](https://github.com/afrowaveltd/RCommander/actions/runs/48418233037)).

The decisive part is not the archive but the job's regression step, which runs
`cargo test -p rcommander --lib model::remote::tests` before the release build: that step
compiles `rc-remote` with the `sftp` feature on MSVC, so libssh2 was built and linked
against vcpkg OpenSSL. That is exactly the risk the backend selection introduced, and it is
now measured rather than assumed.

| Item | Value |
| --- | --- |
| Artifact | [windows-test-52](https://github.com/afrowaveltd/RCommander/releases/tag/windows-test-52) |
| `RCommander-Windows-x64.zip` | 16,176,216 bytes, SHA-256 `17b2a73aa47b20036f82ed4b05c7754785e139f218a7042f264db9096cd66d0b` |
| `rcommander.exe` inside | 39,200,256 bytes, PE32+ x86-64 (GUI) |
| Locale packs | all three carry this session's `trust.*` keys and the interactive policy name |

**It was not run on Windows here.** The owner's test — this build against the endpoint that
failed — is what closes the original defect. That distinction is the same one the previous
handoff made and it still holds.


## 2026-12-26 — Visual browser observation, masking, evidence and PR #100 integration

**Goal:** sync PR #100, continue visual browser agent work.

**Commits:** `f27deeeb` (merged PR #100 via `main`), `72b7ae97` (desktop browser wake),
plus the visual observation commit on `main` whose subject is
`feat(browser): masked visual observation, evidence retention and MolmoWeb2 protocol`.

**Changed files:** `crates/rc-runtime/src/{visual.rs,visual_provider.rs,browser_evidence.rs,agent_browser.rs,browser_chrome.rs,browser_sessions.rs,browser_tool.rs,agent_provider.rs,agent_scheduler.rs,context_regeneration.rs,lib.rs}`,
`crates/rc-core/src/workload.rs`, `crates/rcommander/src/model/{browser_board.rs,agentflow.rs}`,
`crates/rcommander/src/ui/app.rs`, `crates/rc-runtime/Cargo.toml`, `Cargo.lock`,
`Docs/VisualBrowserImplementation-2026-12-26.md`, `ImplementationStatus.md`,
`DevelopmentHandoff.md`.

**Verification:** real Chromium (Edge 143 on this Windows host; Google Chrome is not
installed, so `RC_CHROME_PROGRAM` was pointed at `msedge.exe`) passed visual observation,
masking pixel check (PNG decoded with `png` dev-dependency), visual click freshness and
stale replay refusal, and browser tool evidence flow. Focused tests as listed in status.
`cargo fmt --all` run; Clippy `-D warnings` clean for rc-runtime and rc-core. Full
rc-runtime lib suite: 584 passed, 4 failures in host-proxy/browser_egress environment
tests; each of the inspected failures passes individually and is being investigated.

**Known risks / unverified:** live MolmoWeb2 model not installed or exercised; transport
boundary not wired into production provider path; visible standalone browser window/takeover
UI outstanding; pixel masking relies on form-field/keyword overlays and refuses iframes.
**Next recommended step:** investigate the 4 proxy/browser_egress Windows failures, then
continue with Priority 3 personality files and Priority 6 continuity (unverified hypotheses
and self-assessment), followed by Priority 4 context-capacity investigation.


## 2026-12-26 — Agent SOUL profiles, scheduler/regeneration binding and Settings editor

**Commits:** `321213aa` (visual observation/masking/evidence), `3b0b9c24` (network test
isolation/tunnel stabilization), plus the SOUL commit on `main`
(`feat(agent): owner/agent-bound SOUL profiles with scheduler and desktop integration`).

**New/changed:** `crates/rc-core/src/agent_soul.rs`, `crates/rc-core/src/workload.rs`,
`crates/rcommander/src/model/souls.rs`, `crates/rcommander/src/model/{dialogs.rs,chat.rs,agentflow.rs,mod.rs}`,
`crates/rcommander/src/ui/dialogs.rs`, `crates/rc-runtime/src/{agent_scheduler.rs,agent_provider.rs,context_regeneration.rs,lib.rs}?`,
both `locales/` and `crates/rc-i18n/locales/` (soul.* in EN/CS/AR), `crates/rcommander/tests/ui_smoke.rs`,
`Docs/AgentSoulProfiles-2026-12-26.md`, status/handoff.

**Verification:** RC-runtime lib with real Edge Chromium 591 passed, 0 failed; agentflow
lib tests 15 passed; agent_soul 6/6; context_regeneration 7/7; new UI smoke test passes;
i18n keys/parity tests pass; Clippy `-D warnings` clean for rc-core/rc-runtime/rcommander.

**Known gaps:** no bulk migration of existing chats (new turns use explicit selection or
default); desktop task board lacks a dedicated per-agent SOUL picker (Settings editor +
resolution covers it); MolmoWeb2 live model untested.

**Next:** Priority 4 small-model context-capacity investigation, Priority 5 chat activity
readability, Priority 6 continuity (unverified hypotheses/constraints/self-assessment).


## 2026-12-26 — Small-model context capacity fix and continuity handoff fields

**Changes:** `crates/rc-core/src/model_catalog.rs`,
`crates/rcommander/src/model/context_indicator.rs`,
`crates/rc-runtime/src/{context_regeneration.rs,agent_provider.rs}`,
`Docs/SmallModelContextAndContinuity-2026-12-26.md`,
`Docs/VisualBrowserImplementation-2026-12-26.md` (corrected visible-window note).

**Verified:** rc-core model_catalog 12/12; rcommander context_indicator 7/7; rc-runtime
context_regeneration 7/7; scheduler prompt test; Clippy `-D warnings` pending final run.

**Gaps:** Scenario E not run against a live tiny model (none installed; no download
without approval). Priority 5 UI already present, no new code.


## 2026-12-26 — Final gates and coverage

Full handoff: commits `f27deeeb` (PR #100), `72b7ae97` (desktop wake), `321213aa`
(visual observation/masking/evidence/MolmoWeb2 protocol), `3b0b9c24` (network test
isolation), `b9947c46` (SOUL profiles), `ef79cbdb` (small-model capacity + continuity),
plus final docs/rc-agent test portability commit. See
`Docs/PriorityCoverage-2026-12-26.md` for scenario evidence.

Checked: fmt clean; workspace clippy `-D warnings` clean; rc-runtime 591/0/3 ignored,
rc-network 114/114, rc-agent server_protocol 44/44, targeted rcommander/rc-core tests
green. Full workspace test stops at pre-existing rc-archive Windows temp-file
PermissionDenied failures (4 mutate tests); document and leave for owner/next slice.

## 2026-12-26 — Strata desktop-host repair and LocalMaxxer IPC adapter

**Commits:** `d06a2550` (Windows ZIP handle release), `f721e65f` (validated
atomic persistence + concurrent SOUL merge), `88694d81` (Strata desktop-host
v1 fallback), `cc04f1f6` (LocalMaxxer `lmx-engine` IPC adapter + live checks).

**Strata diagnosis:** owner endpoint `http://127.0.0.1:47831/v1` is the Strata
desktop host (0.2.44), not the engine (dynamic port; observed 18500, launcher
8080). `StrataProvider` failed because desktop host has no `/health`/`/props`;
fixed with host `/v1/models` fallback while preserving engine `/props` evidence.
Live engine on 8080 with `qwen3.8-flash-next-coder-iq1_m`: context 262,144,
tools/thinking/local weights confirmed, non-streaming + streaming `STRATA-OK`
with 60/39 usage tokens. Engine stopped after test. Desktop-host end-to-end
with app running and Serving key not tested (fixture covers shape).

**LocalMaxxer:** installed `lmx-engine 0.2.0 (protocol 1)` at
`C:/Program Files/LocalMaxxer/resources/engine/lmx-engine.exe`; model
`qwen4-35b-a3b` (Q8_0) in `%LOCALAPPDATA%/LocalMaxxer/models`, supplied via
`LMX_MODELS`. Adapter lives in `crates/rc-llm/src/localmaxxer.rs` (exported);
14 mock-IPC tests pass; live handshake/probe (hardware report) and bounded
generation (`LMX-OK`, 31/4 tokens, 10.1 s incl. load) pass. Not yet wired to
`ProviderKind`, settings/dispatch/UI, or performance database.

**Remaining priorities:** Priority 4 universal presets/generic compatible
provider; Priority 5 per-connection staged diagnostic service + Test/Diagnose
UI + sanitized export; Priority 6 benchmark DB; Priority 7 routing/resource
coordination; Priority 8 production visual transport/wiring and visible
takeover; Priority 9 tool-operation grouping + generation/context presentation;
Priority 10 SOUL import/export, revision history UI, role templates; Priority 11
autonomous local-model demo. No paid calls, downloads, releases or force-push.

**Additional baseline fix:** `9575a17d` makes rc-core Windows tests portable
(gates Unix mount-table fixtures, platform-safe missing/outside paths, Windows
directory flush via backup semantics). `rc-core --lib` 1006/0/4; clippy clean.

## Final status for this session

Commits pushed on `main`: `88694d81` (Strata host), `cc04f1f6` (LocalMaxxer
IPC adapter), `9575a17d` (rc-core Windows baseline), `51ed552e` (remote/workflow
Windows tests), plus test-stability commit (Windows accepted sockets, parallel
dispatch wait). Workspace `--no-fail-fast`: 4392 passed, 1 failed, 44 ignored;
only remaining failure is the rcommander progressive-lifecycle quota wait under
full parallel load (passes alone in 0.40 s). Release build not run. Remaining
priorities and detailed evidence are in `ImplementationStatus.md` and the four
new local-inference docs listed above.


## 2026-12-26 — Production integration slice (LocalMaxxer, resource service, CLI)

**Commits:** `288dbda7` (Priority 1 durable quota settlement) plus the LocalMaxxer
wiring/resource coordination/CLI commit that follows this note (see `git log`).

**Verified this slice:**
- Priority 1: quota save now uses the validated atomic writer with bounded
  transient-Windows retry; reproduced diagnostic showed stale on-disk reservation;
  regression test added; full `rcommander --lib` suite passed with instrumentation.
- Priority 2: LocalMaxxer is a first-class native provider (no HTTP URL), with
  Settings Models detect/discover fields, shared owned-engine reuse, clean
  interruptible shutdown, native locality/privacy checks, models default local/free
  and 32K context. Live test passed with the installed engine/model: detect,
  discovery, streamed `LMX-CHAT-OK`, second `LMX-SECOND`, cancel `(stopped)`,
  settings round-trip. See `Docs/LocalMaxxerIntegration-2026-12-26.md`.
- Priority 5 core service: `rc_runtime::resource_coordination`, 9 tests; CLI
  `rcommander resources status --json` verified. See `Docs/ResourceCoordination-2026-12-26.md`.
- Priority 7 CLI: `providers list|inspect|test|diagnose`, `models list`,
  `resources status`, JSON output and `--allow-remote`. See
  `Docs/ProviderDiagnosticsCli-2026-12-26.md`.

**Not yet complete:** generic OpenAI-compatible provider/presets, benchmark DB,
autonomous demo, chat tool grouping, SOUL import/export UI, visual transport/
takeover, diagnostic UI export, resource enforcement in every load path, Windows
VRAM telemetry, Strata desktop real credential verification, release build/launch.


### Verification update

- `cargo test --locked --workspace --no-fail-fast` on Windows: EXIT=0,
  4405 passed, 0 failed, 45 ignored across 76 targets; the lifecycle test passes
  in the full parallel run.
- fmt clean; clippy `-D warnings` clean for rc-core/rc-llm/rc-runtime/rcommander
  all targets. Real LocalMaxxer live workflow passed (first/second turn, cancel,
  settings round-trip).
- CI run 51944121177 (`f2a0d98d`) final conclusion was cancelled, not success;
  CI runs for `eda4b23f` were in progress at note time.
- Release build/launch results: see release section to be appended after the
  workspace release build completes.


### Release build and launch evidence

- `cargo build --locked --workspace --release`: EXIT=0, 5m51s; binary
  `E:/Programming/RCommander/target/release/rcommander.exe` (47 MB), version
  `rcommander 20261226-125304-0.1.0-alpha-local+dirty (commit eda4b23fd5ac)`.
- Release `providers list --json` loaded owner's existing Strata
  (`http://127.0.0.1:47831/v1`, credential required) and Ollama local
  (`http://127.0.0.1:11434`) connections; config/secrets/quota/chat-recovery
  preserved. Strata desktop port 47831 was not listening; no Strata live call
  attempted. Owner's independent LocalMaxxer app/engine (PID 22352/14140) was
  left untouched.
- Release GUI launched responding (PID 6492), graceful close verified, restarted
  as PID 33188 (responding, left running).
- CI for `eda4b23f`: Linux UI regressions `success`; Quality gates in progress
  at note time. Run 51944121177 for `f2a0d98d` concluded `cancelled`.

## 2026-12-26 — Generic Provider Integration — OpenAI-compatible end-to-end

**Original goal:** connect a previously unknown OpenAI-compatible Chat Completions server
from a declarative definition installed after the binary exists through configuration,
discovery, model selection, routing, inference, cancellation and accounting, as a usable
desktop feature without expanding into later milestones.

**Branch:** `main`, commits `938fce7e` (code, tests, presets and focused documentation; pushed
to `origin/main`) plus the docs-only status follow-up that records this evidence.

**Deliverables / changed files (summary; details in
[Docs/GenericProviderIntegration-2026-12-26.md](Docs/GenericProviderIntegration-2026-12-26.md)):**
- New: `crates/rc-llm/src/openai_compatible.rs`, `crates/rcommander/tests/generic_provider_acceptance.rs`,
  `providers/{lmstudio,localai,jan,vllm,sglang,llamacpp-server,tabbyapi,koboldcpp}.json`,
  `Docs/GenericProviderIntegration-2026-12-26.md`.
- Changed: `rc-core/{providers,provider_definition,provider_operations,model_catalog,routing}.rs`;
  `rc-llm/{lib,openai_chat,openai_compatible}.rs`; `rc-runtime/{dispatch,dispatch/tests,provider_view,local_service/engines,agent_provider,workload_planner}.rs`;
  `rcommander/src/{paths,diagnostics_cli,ui/dialogs,model/{routing,ai,chat,chat_recovery,dialogs,room,chat/tests/chat_window}}.rs`;
  `rcommander/tests/ui_smoke.rs`; both locale trees (`locales/`, `crates/rc-i18n/locales/`)
  for `ai.generic.*` keys in English/Czech/Arabic; `ImplementationStatus.md` and this handoff.

**Decisions:** new `ProviderKind::OpenAiCompatible` instead of overloading `Strata`; declarative
definitions are data-only and disable through the existing `plugins.disabled` list; no new HTTP
client, registry, credential store or ledger—reused `rc-network` transport, `LlmBackend`,
`Dispatcher`/`QuotaLedger`, `ProviderDefinition` parser and plugin/capability registries;
loopback generic endpoints remain unknown locality; credential requirement is per connection;
reviewed generic requests omit `stream_options` to avoid breaking strict servers (usage may be
estimated); non-streaming reviewed generic body padded to the exact approved byte length;
unverified tools/reasoning/context overrides refused.

**Verification (Windows, 2026-12-26, isolated temporary profiles, no live provider):**
- `cargo fmt --all --check` clean.
- `cargo clippy --locked --workspace --all-targets -- -D warnings` exit 0.
- `cargo test --locked --workspace --no-fail-fast` exit 0: 4462 passed, 0 failed, 45 ignored
  (65 test binaries + 14 doc-test targets). New focused: `rc-llm openai_compatible` 4/4;
  `rcommander --test generic_provider_acceptance` 3/3; new `ui_smoke` generic/definition test
  passes (full `ui_smoke` 137 passed/0 failed/1 ignored); `i18n_keys` 5/5; `provider_definition`
  15/15; existing provider/isolation/config/ledger tests all pass in the full run.
- `CARGO_BUILD_JOBS=6 cargo build --locked --workspace --release` exit 0 (4m06s); release binary
  `target/release/rcommander.exe` version `20261226-184400-0.1.0-alpha-local+dirty (commit
  d3c1ea442683)` built from the verified slice before commit; isolated-profile CLI
  `providers definitions --json` -> 8 bundled presets, 0 problems, all `fixture_tested`/usable;
  `config history --json` -> `{"entries":[],"ok":true}`; owner `settings.toml` SHA-256 unchanged.
- Fixture-tested, **not live-tested**: LM Studio, LocalAI, Jan, vLLM, SGLang, llama.cpp server,
  TabbyAPI, KoboldCpp. No paid inference, downloads, releases, tags or owner profile changes.

**Risks / unverified:** reviewed generic chats may show `usage_missing` when a server omits usage
without `stream_options`; tools/reasoning/images/embeddings/structured output/model lifecycle are
unclaimed; `providers/` presets need packaging with installers; no live endpoint compatibility
proof yet. No blockers.

**Integration state / next step:** commit `938fce7e` pushed to `origin/main`. Hosted CI for
`938fce7e`: Quality gates run `51992925991` **success** (Linux workspace + Windows authentication
guard both success); Linux UI regressions run `51992925935` **success**. Next proposed milestone
remains capability inspection in the GUI + Setup Guide chapters + authorized agent tools, subject
to owner confirmation.


## 2026-12-26 — Milestone 2A — Verified Provider Capabilities and Unified Inspection

**Goal:** distinguish adapter implementation, declaration, host-observed evidence, model capability,
current availability and authorization for every provider operation; correct provider/definition
identity; provide one passive inspection service used by CLI/GUI; add opt-in active verification
and bounded reviewed-transport correction. Setup Guide chapters and agent-facing tools were
explicitly left for later assignments.

**Branch:** `main`, code+docs commit `ace9c880` (pushed), then fast-forwarded onto concurrent
docs commit `446dc03e` from another collaborator; no release/tag/publish. No real provider, model
download, paid inference or owner-profile write occurred.

**Changed files (summary):**
- New: `crates/rc-core/src/provider_evidence.rs`; `crates/rc-runtime/src/provider_inspection.rs`;
  `crates/rc-runtime/src/provider_verification.rs`; `crates/rcommander/src/model/provider_inspection.rs`;
  `crates/rcommander/tests/provider_capability_inspection.rs`;
  `Docs/ReviewedTransportRequestContract-2026-12-26.md`; architecture section 9 appended to
  `Docs/ProviderCapabilityArchitecture-2026-12-26.md`.
- Changed: `rc-core/src/{provider_operations,provider_plugin,lib}.rs`; `rc-llm/src/{lib,openai_compatible}.rs`;
  `rc-runtime/src/{dispatch,lib}.rs`; `rcommander/src/{diagnostics_cli,ui/provider_view,model/{mod,routing,chat}}.rs`;
  `rcommander/tests/{provider_capability_plugin,ui_smoke,generic_provider_acceptance}.rs`;
  `research_host.rs` test fixture (Windows non-blocking accept race fix; production unchanged);
  both locale trees for `providers.inspect.*`, `providers.operation.*`, `providers.avail.*`,
  `providers.verify.*`, `providers.definition.*`, `providers.extension.*`, `providers.next.*`
  in EN/CS/AR; `ImplementationStatus.md`, this handoff.

**Decisions / architecture:**
- Definition identity comes from `ProviderConnection.definition_id` matched to the plugin's
  `[defines] id`; protocol family must also match. Manual/legacy connections get no definition
  extension. Builtin adapter source id never becomes a definition id.
- `Provenance::AdapterDeclared` added for static built-in declarations; `ProviderReported` reserved
  for provider facts; plugin claims stay `PluginReported` and unverified.
- Evidence is host-side, fingerprinted, sanitized, bounded and persisted in the isolated profile.
  Health is separate from capability evidence; negative capability evidence only from an explicit
  observed refusal (e.g. `/v1/models` 404), never from transport/auth/config failures.
- One passive service in `rc-runtime::provider_inspection` serves CLI, GUI and future callers.
  Active checks are opt-in (`providers verify`), metadata-only by default, bounded generation only
  with an explicit model; GUI is passive only (no network on the UI thread).
- Reviewed transport: `prepare_reviewed_request_body` selects canonical unpadded body for the
  stream flag; approval ceiling is maximum wire form; broader prepared-request redesign documented
  as future milestone in `Docs/ReviewedTransportRequestContract-2026-12-26.md`.

**Verification (isolated temp profiles; no live provider):**
- `cargo fmt --all --check` clean; `cargo clippy --locked --workspace --all-targets -- -D warnings`
  exit 0.
- `cargo test --locked --workspace --no-fail-fast` exit 0: **4479 passed, 0 failed, 45 ignored**
  (80 targets). Focused: `rc-runtime provider_inspection` 6/6; new
  `provider_capability_inspection` 4/4 (A–J, CLI JSON compatibility); `generic_provider_acceptance`
  3/3; `provider_capability_plugin` 2/2; new UI capability/localization tests pass; rc-llm
  `openai_compatible` 4/4.
- `CARGO_BUILD_JOBS=6 cargo build --locked --workspace --release` exit 0 (3m29s final); isolated release
  CLI `providers definitions --json` 8 bundled/0 problems, `config history --json` and
  `providers plugins --json` ok, missing-connection capabilities structured error exit 1; owner
  settings SHA-256 unchanged.
- Fixture-tested only; not live-tested against real provider installations.

**Hosted CI (reviewed):** Linux UI regressions run `52006965815` **success** on `ace9c880`
(our code); Quality gates run `52008563124` **success** on `446dc03e` (`ace9c880` + concurrent
docs commit). Quality gates run `52006965818` for `ace9c880` was cancelled by the concurrent push,
not a failure.

**Risks / unverified / next step:** no live provider compatibility verification yet; active
verification is CLI-only; native providers do not automatically record ordinary-turn evidence
beyond the generic chat hook; reviewed transport broader options/fallback approval remains a
documented future milestone; packaging must include `providers/`. Next recommended step: await
owner assignment for Setup Guide capability chapters or authorized agent-facing inspection tools;
review hosted CI for the exact pushed SHA and record results in a follow-up status commit.


## 2026-12-28 — Milestone 2E.4 handoff (agent-facing waiting tools, interactive Workplace, owner-approved continuation)

**Delivered:**
- `crates/rc-runtime/src/task_continuation_flow.rs` (+ tests): ContinuationDecisionRecord v1,
  review/blockers, begin_approval (prepared decision/reuse/duplicate), decline/defer,
  mark_attempt_created/finish_decision, resumed-context reconstruction with budgets and explicit
  omissions, bounded `retrieve_continuation_section`; schema v6 `task_continuation_decisions`
  with sealed JSON/SHA-256 and partial unique indexes; `continuation_dispatch.rs` owner-approved
  dispatch through existing Dispatcher/quota/ResourceCoordinator/local admission with strict
  pre-dispatch revalidation, crash boundaries and uncertain-effect handling; `evidence_preview.rs`
  bounded seeked previews/integrity/traversal refusal.
- Agent tools: `task_wait_tools.rs` 9 tools, `native/wait_tools.rs` adapters, capability catalogue
  entries, permission-filtered offering; 8 permissions in `rc-core/agent_tools.rs`; task scope and
  revalidation tests.
- Workplace/Model: `model/continuation.rs` owner actions (review, approve from review, decline,
  defer, acknowledge, dismiss, stop observation, bounded preview/more), lifecycle + blockers in
  `workplace_tasks.rs`, UI controls/review/evidence panels in `ui/workplace_view.rs`, EN/CS/AR
  keys in both locale trees.
- CLI: `continuation_cli.rs` (`tasks`, `waits`, `events`; versioned JSON, `--confirm` mutations,
  profile isolation, no GUI/reconciliation/inference, honest `observer_after_exit: none`).
- Wait worker from 2E.4 preliminary fix (`task_wait_worker.rs`) keeps slow ticks off the render
  thread; `inference_release.rs` verifies real quota/local admission release through app services.

**Verification (isolated temp profiles; no live provider):**
- `cargo fmt --all --check` clean (Windows and WSL Debian).
- `cargo clippy --locked --workspace --all-targets -- -D warnings` exit 0.
- Focused: rc-runtime lib 754 passed/0 failed/3 ignored; continuation_workflow 5 passed;
  continuation_cli 2 passed; continuation_measurements 1 passed; durable_waiting 7 passed;
  durable_workplace 15 passed; i18n_keys 5 passed; ui_smoke 143 passed/0 failed/1 ignored;
  inference_release 2 passed; evidence_preview 4 passed.
- `cargo test --locked --workspace --no-fail-fast` exit 0: **4,765 passed, 0 failed, 45
  ignored** (92 targets incl. doctests). `cargo test --locked --workspace --all-targets
  --no-fail-fast` exit 0: **4,743 passed, 0 failed, 45 ignored** (78 targets).
- WSL Debian (1.101.0, OpenSSL 3.5.10): `cargo fmt --all --check` clean; focused
  `cargo test --locked -p rc-runtime --lib task_continuation_flow::` **8 passed, 0 failed**;
  `cargo test --locked -p rc-runtime --lib` **765 passed, 0 failed, 3 ignored**; targeted
  rcommander continuation/CLI/measurement/inference tests all passed on Linux; full
  `cargo test --locked --workspace --no-fail-fast` exit 0 in WSL (isolated target dir).
- `cargo build --locked --workspace --release` exit 0 (6m09s). Owner settings untouched; no live
  provider/paid request/model download; isolated profiles only.
- Hosted CI for pushed SHA `e04557a6b1a159ed4c6b2f8d30fb254a65fc5bb6`:
  - Linux UI regressions run `52298842976`: **success**.
  - Quality gates run `52298843075`: Windows authentication guard **success**; Linux workspace
    **failure** (exit 101; job logs require repository admin, so the exact test name could not be
    fetched). Local WSL Debian full `cargo test --locked --workspace --no-fail-fast` passed at the
    same commit, as did all new continuation/CLI/measurement tests.
  - Re-run for docs status commit `bd18070f8c494fe219ed25b53e64d829c36ca443`:
    Quality gates run `52304613747` **success** (Linux workspace, clippy, release build and
    Windows authentication guard all success) — the earlier Linux failure was not reproducible
    and the code is identical between both SHAs.

**Known limitations / next:** remote continuation verified with deterministic gates only; owner
approval intentionally not exposed to CLI/agent (Workplace/Model owner action); no autonomous
wake-up; uncertain effects never replay and require owner reconciliation; CLI waits have no
observer after process exit; scope exclusions remain per 2E.4 document. Recommended next bounded
milestone: minimal external-client/ACP seam (read-only capability discovery + typed task
submission/session-bound permissions) or owner standing-permission design, not autonomous replay.

## 2026-12-28 — Milestone 2E.5 handoff (external agent sessions and typed task interoperability)

**Delivered:** transport-independent `ExternalSessionService` in `rc-runtime` with profile-bound
schema v7 session/submission tables, owner approval/revocation/close and exact scope checks,
idempotent typed deterministic tasks (`capability_summary`, `bounded_text_analysis`), bounded
evidence/result/wait/event/continuation access and audit; five external permissions plus reused
wait/continuation permissions; `rcommander external-mcp` local stdio MCP server (20 tools, 2
resources, no filesystem/shell/provider tools, no listener) and `rcommander external-sessions`
owner CLI; Workplace external-session strip/detail/approve/reject/revoke/close in EN/CS/AR + RTL;
separate-process fixture interoperability test using real stdio MCP and CLI processes;
implementation documentation and standalone English engineering assessment.

**Verification:** Windows focused: `external_sessions::tests` 12/12, `external_sessions_mcp` 3/3,
Workplace external owner flow 1/1, `rc-i18n` 68/68. Full Windows: fmt clean; workspace clippy
`-D warnings` exit 0; `cargo test --locked --workspace --no-fail-fast` **4,783 passed, 0 failed, 45
ignored (93 targets)**; `--all-targets` final **4,760 passed, 0 failed, 45 ignored (79 targets)**.
Two unrelated intermittent local-loopback HTTP test failures occurred in separate earlier
all-targets runs (rc-research cached-grant test and rcommander generic-provider test); both passed
standalone and the final full all-targets run was green. Release build exit 0 (5m09s); isolated
release CLI smoke ok (list JSON, missing approve error, `external-mcp --http` refused, stdio
handshake response). WSL Debian full `cargo test --locked --workspace --no-fail-fast` exit 0
(**4,889 passed, 0 failed, 55 ignored**, 93 targets) plus focused external tests; a Windows-only
same-second assertion in the new Workplace test was fixed after WSL found it and re-verified on
both platforms.

**Hosted CI (code commit `6a3dc283`):** Linux UI regressions `52349419217` **success**; Quality
gates `52349419260` **success** (Linux workspace, clippy, release build, Windows authentication
guard; opt-in SFTP/UI snapshot jobs skipped). This final documentation-only status commit is the
handoff commit after that green run; its own CI is checked after push before final reporting.

**Known limits / next:** no live Hermes connection or Hermes config change; only deterministic
typed tasks and explicit CLI execution; no autonomous wake-up/replay, arbitrary shell, public
listener, delegation, GPU/RAM management or distributed scheduler. Recommended next bounded step:
an isolated live Hermes MCP trial against `rcommander external-mcp` (separate profile, no owner
config edits) and/or symmetric RC→Hermes consultation request primitive; do not start before
owner assignment.

## 2026-12-28 — Milestone 2E.6: Hermes interoperability and bidirectional agent consultation

**Original goal.** Verify the first real Hermes ↔ RCommander interoperability and build a
minimal durable foundation for bidirectional agent consultation: (A) Hermes as client of
`rcommander external-mcp`; (B) RCommander as initiator of a durable consultation or work
request toward an external agent. Reuse existing 2E.5 infrastructure; no second scheduler,
task store, permission database or agent copy. Preliminary investigations: actual installed
Hermes capabilities, 2E.5 context overhead, revocation during pending work, intermittent
Windows loopback failures.

**Branch / remote.** `main`, pushed to `origin/main`: `d992235b` (Windows loopback fixture
fix from the preliminary investigation), `cfe9f90e` (2E.6 implementation), `9397a519`
(docs/status/assessment), `a9a7735e` (test-only fix for the durable-proposal race fixture
defect found by hosted CI).

**Changed files (summary).**
- New: `crates/rc-runtime/src/agent_consultation.rs` (3,400+ lines service),
  `crates/rc-runtime/src/agent_consultation/tests.rs` (16 tests),
  `crates/rcommander/src/consultation_cli.rs`,
  `Docs/ExternalConsultation-2E6-2026-12-28.md`,
  `Docs/HermesInteroperabilityTestGuide-2E6-2026-12-28.md`,
  `Docs/ExternalConsultationEngineeringAssessment-2E6-2026-12-28.md`.
- Modified: `crates/rc-core/src/agent_tools.rs` (+2 permissions, counts 22/21, read-only
  classification), `crates/rc-runtime/src/{external_sessions.rs, external_sessions/tests.rs,
  session_store.rs, task_events.rs, durable_tasks.rs, lib.rs}`,
  `crates/rcommander/src/{external_mcp.rs, lib.rs, main.rs, model/workplace.rs,
  ui/workplace_view.rs}`, `crates/rcommander/tests/external_sessions_mcp.rs`, EN/CS/AR locale
  trees, `ImplementationPlan.md`, `ImplementationStatus.md`, `DevelopmentHandoff.md`,
  `Docs/Workplace/README.md`.
- Preserved unrelated untracked `hermes-backup-2026-12-26-012521-ad77c0a0.zip` and
  `package-lock.json`.

**Verification (Windows unless noted; isolated temp profiles, real SQLite, no network/provider):**
- `cargo fmt --all --check` clean; `cargo clippy --locked --workspace --all-targets -- -D
  warnings` exit 0.
- `cargo test --locked --workspace --no-fail-fast`: 93 targets, **4,803 passed, 0 failed, 45
  ignored**, exit 0.
- `cargo test --locked --workspace --all-targets --no-fail-fast`: 79 targets, **4,780 passed,
  0 failed, 45 ignored**, exit 0.
- Focused: `agent_consultation::tests` 16/16; deterministic concurrent revocation test 1/1;
  `rcommander --test external_sessions_mcp` 4/4; `rc-core` permission test fixed after count
  assertion failure (ALL 22, GRANTABLE 21).
- Release build `cargo build --locked --workspace --release` exit 0 (7m45s); isolated-profile
  release CLI smoke (`--version`, `consultations list --json`, `external-sessions list
  --json`, `external-mcp --http` exit 2, stdio initialize JSON) all pass.
- Installed Hermes (read-only, isolated `HERMES_HOME`): release `hermes mcp test rcommander`
  exit 0, Connected ~3.5 s, 23 tools discovered, 31 lines / 2,497 B; `hermes acp --version`
  1.1.2, `acp --check` OK exit 0. Hermes model-driven tool calls not run (no model-free tool
  invocation; paid turn would need explicit owner approval).
- WSL Debian: fmt clean; full workspace **4,909 passed, 0 failed, 55 ignored**, 93 targets,
  exit 0.

**Hosted CI.** Linux UI regressions run `52376199811` on `9397a519` **success**. Quality
gates run `52376199710` on `9397a519` failed in Linux workspace on the existing two-process
proposal race test (`concurrent_apply_and_reject_produce_one_legitimate_outcome`, line 2026):
its Applied branch reopened with the parent's baseline settings instead of persisted
`settings.toml`. The durable record and disk settings were consistent; the test was wrong when
the approve child won. Fixed in `a9a7735e`; Quality gates run `52380651197` on `a9a7735e`
**success** (Linux tests/clippy/release + Windows guard; opt-in jobs skipped). Earlier 2E.5
docs run `52355177094` completed **success**. Final status-doc commit CI is recorded in
`ImplementationStatus.md` after review.

**Known risks / unresolved.** No live Hermes model-turn tool call or ACP session; Hermes probe
is discovery only. Schema bumped to v8 (additive table); migration tested by full workspace.
Measurements are fixture-only.
Next recommended limited milestone: a bounded colleague consultation round (independent first
pass, sealed responses, explicit convergence/disagreement outcome) and/or a minimal ACP bridge
for direction B with explicit owner-approved data-disclosure gates.

## 2026-12-28 — [CHAT.UX.1](Docs/ChatRecoveryUX-2026-12-28.md) — Chat recovery follow-up (docs only)

Start with an isolated draft, restore, edit, persist and reopen across CS and EN.
Compare saved lines with the visible transcript before changing persistence. Extend the
existing recovery and transcript tests first. Keep distinct interruptions and tool results
intact. Check the no-text length stop separately from partial answers. See the linked
acceptance cases for context provenance, privacy and RTL. No change to the 2E.6 handoff.

## 2026-12-29 — Milestone 2E.7 handoff (consultation rounds and independent peer opinions)

**Goal.** Extend 2E.6 with durable multi-agent consultation rounds: several colleagues answer
the same question independently with sealed responses, disclosure exposes all responses, and
bounded follow-up discussion plus deterministic analysis preserve disagreement honestly
without artificial consensus or model inference.

**Branch/commits.** `main` (owner branch), pushed to `origin/main`: `f01ce537` (core round
domain, schema v9, 2E.6 extensions, 12 tests), `6f9db61c` (MCP tools + CLI + Workplace UI +
localization + separate-process test), `d960a039` (MCP operation registration/schemas), plus the
documentation commit.

**Changed files.**
- New: `crates/rc-runtime/src/agent_consultation/rounds.rs` (+ `rounds/tests.rs`),
  `crates/rcommander/src/consultation_round_cli.rs`,
  `Docs/ConsultationRounds-2E7-2026-12-29.md`.
- Modified: `crates/rc-runtime/src/agent_consultation.rs` (message view `conversation_id`,
  accept/withdraw + stance/position validation/digest),
  `crates/rc-runtime/src/external_sessions.rs` (25 operations, tool schemas/permissions),
  `crates/rc-runtime/src/session_store.rs` (schema v9 tables),
  `crates/rcommander/src/{external_mcp.rs, lib.rs, main.rs, model/workplace.rs,
  ui/workplace_view.rs}`, `crates/rcommander/tests/external_sessions_mcp.rs`,
  EN/CS/AR locale trees (both byte-identical), `Docs/Workplace/README.md`,
  `ImplementationPlan.md`, `ImplementationStatus.md`, `DevelopmentHandoff.md`.
- Preserved unrelated untracked `hermes-backup-2026-12-26-012521-ad77c0a0.zip` and
  `package-lock.json` (not touched or committed).

**Decisions.** Rounds are a coordination layer over 2E.6: each external participant receives
one ordinary consultation conversation; round, participant bindings and post-disclosure messages
live in additive schema v9 tables in the same `session.sqlite3`. Participation uses existing
inbox/respond with new optional stance/position (answer/uncertain/insufficient_info) and
consultation accept/withdraw. Sealing is enforced in the shared materialization path and tested
across serialized views. Outcomes are deterministic; closing validates the substantive outcome
against participation/positions/unresolved objections. Inbox message views now include
`conversation_id` (needed for any authenticated external participant to answer its conversation;
additive field). Token House boundary preserved: no automatic memory/task creation, no rankings,
no social scope, no SSH/listeners/model inference.

**Verification (Windows 11, Rust 1.99.1, isolated temp profiles, real SQLite, no network):**
`cargo fmt --all --check` 0; workspace tests 93 targets **4,816 passed, 0 failed, 45 ignored**;
all-targets 79 targets **4,793 passed, 0 failed, 45 ignored**;
`cargo clippy --locked --workspace --all-targets -- -D warnings` 0;
`cargo build --locked --workspace --release` 0 (5m00s). Focused: `agent_consultation::` 28/28;
`external_sessions_mcp` 5/5; `durable_workplace` 16/16; `rc-i18n` pass. WSL Debian: fmt 0,
`agent_consultation::` 28/28, `external_sessions_mcp` 5/5, `durable_workplace` 16/16; full WSL
workspace compile exceeded the 600 s foreground window after GUI dependency rebuild — hosted
Linux CI covers the full workspace gate.

**Known risks / unverified.** No live Hermes model-driven tool call or paid inference; the
round flow is verified with deterministic compatible fixtures in real separate processes.
Optional model synthesis intentionally absent. No new UI snapshot/live GUI interaction test for
the creation form (model/locale/regression tests + existing UI smoke only). Release not
published; owner profile/Hermes config untouched. Hosted CI on `a4d74463`: Quality gates run
`52599349216` success, Linux UI regressions run `52599348946` success.

**Next recommended step.** Owner review of the Workplace round screens/localization, optional
2E.7 live Hermes verification guide (mirroring 2E.6), then the next approved Token House slice
(rooms/bookmark/visiting) reusing the participant-binding and sealing primitives.

## 2026-12-29 — Milestone 2E.8 handoff (iterative consultation and collective knowledge refinement)

**Goal.** Extend 2E.7 with durable iterative consultation series: ordered rounds over the same
question/context/participants, a shared findings register with provenance/revisions/typed
relations, a review matrix that never treats silence as agreement, explicit position evolution,
immutable paged shared-knowledge snapshots for the next independent round, and a deterministic
series summary that preserves disagreement and uncertainty without model inference.

**Branch/commits.** `feat/2e8-series` (to be merged fast-forward into `main` and pushed to
`origin/main` per owner workflow after gates). Commits: series domain + schema v10 + tests;
MCP/CLI/Workplace/localization + separate-process test; documentation.

**Changed files.**
- New: `crates/rc-runtime/src/agent_consultation/series.rs` (+ `series/tests.rs`),
  `crates/rcommander/src/consultation_series_cli.rs`,
  `Docs/ConsultationSeries-2E8-2026-12-29.md`.
- Modified: `crates/rc-runtime/src/agent_consultation.rs` (module export),
  `crates/rc-runtime/src/session_store.rs` (schema v10 series tables; `SESSION_SCHEMA_VERSION`
  = 10), `crates/rc-runtime/src/external_sessions.rs` (operation `ConsultationSeries`; 26
  total; permission/schema/description), `crates/rcommander/src/{external_mcp.rs, lib.rs,
  main.rs, model/workplace.rs, ui/workplace_view.rs}`, `crates/rcommander/tests/
  {external_sessions_mcp.rs, durable_workplace.rs}`, EN/CS/AR locale trees (both byte-identical),
  `Docs/Workplace/README.md`, `ImplementationPlan.md`, `ImplementationStatus.md`,
  `DevelopmentHandoff.md`.
- Preserved unrelated untracked `hermes-backup-2026-12-26-012521-ad77c0a0.zip` and
  `package-lock.json` (not touched or committed).

**Decisions.** Series is a coordination and knowledge layer over the existing 2E.6/2E.7
owners: each round still uses one ordinary consultation conversation per participant; series
and finding/snapshot data live in additive v10 tables of the same profile database. Current
round answers, structured results and review evaluations stay sealed until that round is
disclosed; reviews in an open review round are accepted but filtered from all views/summaries
until disclosure. `supersedes` is excluded from the round-message idempotency digest as before.
Findings require a disclosed round; only the author may revise; duplicates are linked, never
deleted. Deterministic summary flags are informational; consensus is never fabricated.
One new MCP tool (`rc_consultation_series`, action-discriminated) avoids tool proliferation.
Snapshot retrieval is section-paged with finding/round filters; logical content is always
preserved. All owner mutations through CLIs require `--confirm` and no inference/network is
started.

**Verification.** Local Windows 11 gates all green (exit 0): `cargo fmt --all --check`;
`cargo test --locked --workspace --no-fail-fast` (93 suites, 4 829 passed, 0 failed,
45 ignored); `cargo test --locked --workspace --all-targets --no-fail-fast` (79 suites,
4 806 passed, 0 failed, 45 ignored); `cargo clippy --locked --workspace --all-targets -- -D warnings`;
`cargo build --locked --workspace --release` (5m 38s). Focused: series 11/11,
separate-process MCP/CLI series flow 1/1, durable_workplace 17/17, external_sessions 13/13,
i18n/rc-i18n pass. WSL Debian targeted Linux validation: series 11/11, separate-process flow
1/1, Workplace series model test 1/1. Optional live validation using local Ollama
`granite4.1:8b` through real MCP/CLI processes passed:
`Docs/ConsultationSeries-2E8-LiveValidation-2026-12-29.md` (deterministic summary flagged
`unanimous_without_support` and `review_coverage_incomplete`; no paid/cloud inference).
Hosted GitHub CI on `84843aa7`: Quality gates `52620400727` success and Linux UI regressions
`52620400815` success (opt-in snapshot/SFTP jobs skipped as expected).

**Known risks / unverified.** No paid/cloud model-driven validation (the live run used one
local model for both participants with different prompt notes, and both agreed, so live
minority/contradiction paths rely on deterministic tests; owner Hermes profile untouched).
No autonomous resident scheduling or background model calls. Snapshot paging is offset-based
over immutable payloads. No new pixel UI snapshot/live GUI interaction test; model/locale/
regression tests and existing UI smoke cover the view. Release not published. Next recommended
step: owner review of the Workplace series screens, an optional multi-model local experiment,
then the next approved Token House slice.
