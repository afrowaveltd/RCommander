# Milestone 2B.1 — Background discovery and resource-aware verification

27 December 2026 · Implemented and fixture-verified on an isolated Windows profile; hosted CI
evidence is recorded in [ImplementationStatus.md](../ImplementationStatus.md). Scope and
acceptance matrix: [ProviderJobs-2026-12-27.md](ProviderJobs-2026-12-27.md).

No live provider was contacted, no paid inference was run, no model was downloaded, no real
LocalMaxxer or other local engine was started, and the owner's profile, wallet, models and
services were untouched. All worker tests use a deterministic loopback fixture, controlled
clock/barrier where needed and temporary profiles.

## 1. Interactive discovery is off the UI thread

New module: `crates/rcommander/src/model/provider_discovery_job.rs`.

- **Worker collects, owner applies.** A per-connection job starts `provider.list_models()` on
  the existing worker-thread helper (`WizardTask`, bounded to 15 s, above the provider's 5 s
  request timeout). The worker only returns in-memory `Vec<rc_llm::Model>` plus the observed
  listing source and `ProviderSurface`. It never touches `Model`, the live catalogue, settings,
  selection, or the evidence store.
- **Owner-thread validation.** On completion the owner checks the connection still exists and
  that the combined binding fingerprint (`EvidenceContext` hash + credential-generation token
  for authenticating kinds) and remote-permission policy match the attempt. Only then does it
  merge through existing `providers::observe` into a clone of the *current* catalogue (not an
  old snapshot); unrelated connections/models and owner choices survive. A changed endpoint,
  definition, credential binding (`invalidate_provider_key_statuses` / wallet change), disabled
  remote permission or removed connection marks the attempt `Stale` and publishes nothing.
  `providers::observe` keeps the existing policy for newly discovered models.
- **States and races.** `Running`, `CancelRequested`, `Stopped`, `Finished`, `Failed`,
  `TimedOut`, `Stale`. Duplicate clicks while `Running` return `Ok(())` without a second HTTP
  call. Cancel is immediate in the UI; a worker still unwinding is ignored, and a new attempt on
  the same connection supersedes the old receiver (the old worker only reads). Failed/unreachable
  listings leave existing models, manual models and owner choices untouched; manual models remain
  resolvable without discovery.
- **No provider I/O without an explicit action.** Opening, searching, rendering the Guide,
  resource overview and passive capability inspection create no discovery job and send no
  request. Tests assert request counts.

### Caller inventory

Interactive paths moved to `discover_models_background`:

- Setup Guide: `GuideAction::DiscoverConnection`, connection chapter Discover button, and
  `Model::setup_guide_localmaxxer_discover` (LocalMaxxer chapter).
- Providers view: row Discover action.
- Model Library: `Pending::Discover` and `Action::LibraryRepair(Repair::Discover)` (also used by
  workload repair).

Deliberately synchronous paths kept with their transaction boundaries:

- Options dialog draft discovery: `ui/dialogs.rs` calls `discover_connection_in` on the draft
  catalogue (not a live catalogue; must not publish an abandoned draft).
- Post-install refresh: `model/install.rs` calls `discover_connection_in` inside the install
  transaction on its working catalogue.
- Post-remove refresh: `model/remove.rs` calls `discover_connection_in` inside the removal
  transaction.
- Public compatibility helper `Model::discover_models` and `discover_connection_in` remain for
  those callers, CLI/tests and direct synchronous use. The UI no longer calls them for interactive
  listing.

## 2. Shared resource coordination for Test inference

### One coordinator and honest scope

`Model` now owns one `Arc<Mutex<ResourceCoordinator>>` (`resource_coordinator`). Verification
uses that instance for admission/recheck; `guide_resource_lines()` reads the same instance
(snapshot + overview + active reservation details: id, owner, agent, workload/probe scope,
provider, engine, model, RAM/VRAM estimate and context). The Guide explicitly displays the
process-local boundary. Existing chat/verification busy guards remain.

The standalone CLI `rcommander resources status [--json]` still constructs a fresh local
coordinator because it cannot see another process's reservations without a daemon (not added).
Its JSON now labels `"reservation_scope": "process_local"`,
`"cross_process_reservations_visible": false` and a `scope_note`, and the text output states
the same boundary. External GPU usage remains aggregate telemetry only.

### `ResourceCoordinator::recheck` defect and callers

Previously `recheck(id, snapshot)` returned `Ok(())` when no active reservation matched `id`.
Reviewed every caller: only the coordinator's own tests used it before 2B.1; the new
`ReservationLease::recheck` is the production path. It now returns
`ResourceBlock::ReservationMissing { reservation_id }` for unknown, released or cancelled
claims (message key `resources.block.reservation`). Regression test
`rechecking_a_missing_or_terminal_reservation_never_reports_success` was written before the
fix. `ReservationLease::recheck_before_dispatch` maps this to
`VerificationAdmissionBlock::MissingClaim` and the caller releases its own lease once and never
starts the worker. `release` is idempotent/terminal; double settlement is tested.

### Route classification (never URL-only)

`rc_runtime::verification_admission::classify_route` uses the existing resolved model binding
(`providers::resolve`) for generation:

- **Metadata**: no model and no memory reservation.
- **Local inference**: resolved on-device binding. It admits against the shared coordinator.
- **Cloud inference**: resolved remote binding, even when the endpoint is loopback (for example
  an Ollama cloud-marked model behind a local proxy). No local RAM/VRAM is reserved or measured
  as a gate, but remote permission (`allow_remote` or `allow_remote_models`), quota ledger,
  dispatcher, egress transport, bounded 1..=64 token generation, streaming/usage observation and
  evidence rules are unchanged. If remote permission is absent the test is refused, never
  silently treated as local.

No fallback switches model, provider, privacy boundary or payment method, and no external
engine is ever killed, unloaded or reconfigured.

### Local demand estimate and explicit unknown values

`estimate_local_demand(profile, snapshot)` reuses `rc_core::hardware::estimated_need_bytes`
(reported weights + configured context + existing runtime allowance/overhead) and records
provenance lines:

- provider-reported model size; configured/reported context;
- `rc-core` runtime allowance;
- no dedicated GPU → explicit CPU path via system RAM (`vram_bytes = Some(0)`, `may_use_cpu`);
- dedicated GPU with available VRAM → conservative single-request VRAM need if placed there;
- unknown weights → `ram_bytes = None` (never substituted with zero) → `UnknownDemand` block;
- no VRAM telemetry with a detected GPU → `vram_bytes = None` → separate
  `UnknownGpuTelemetry` block.

Blocked jobs offer **Wait / Defer / Cancel**. If the demand is unknown the job does not start;
waiting re-estimates from the current profile/snapshot and expires at the queue deadline.
No automatic CPU placement fallback is implemented because the current dispatcher has no
supported way to force an engine onto CPU; when a supported path exists it can be offered as a
choice without changing the no-fallback rule.

### Wait, Defer, Cancel semantics

`VerificationWait` is data only: attempt id, bounded deadline (120 s), next check time and
backoff `[1, 2, 4, 5, 5]` s. While `Blocked`/`WaitingResource`/`Deferred` there is no
`WizardTask`, no generation timeout, no reservation for the intent, no ledger lock and no
inference slot held. Wait wakes on bounded deterministic rechecks; Defer leaves the job ready
for an explicit later Test inference; Cancel invalidates the intent immediately. A waiting job
for metadata/cloud (e.g. busy shared inference guard) dispatches under its own policy once the
busy guard clears and never creates a local reservation.

On wake, `poll_waiting_verification` revalidates:

1. connection/model binding fingerprint and credential-generation token;
2. current authorization (`providers::resolve` succeeds; model enabled, connection enabled;
   remote permission for remote routes);
3. cancellation state (taken out of the job state machine; cancel cannot race a start);
4. shared chat/verification busy guards;
5. fresh snapshot/demand; one admission against the shared coordinator;
6. a second fresh snapshot read immediately before dispatch via
   `ReservationLease::recheck_before_dispatch` — pressure appearing between admission and
   dispatch fails with `PressureAppeared`; a missing/released claim fails with `MissingClaim`.
   On failure the lease is released once and the job returns to Blocked/waiting.

Budget/ledger availability is loaded fresh when the worker is spawned and the existing
dispatcher/ledger enforces token/quota admission and records bounded usage; ledger effects
already incurred remain even when a result is discarded. Duplicate polls in the same wake
window cannot dispatch twice because a successful admission moves the job to `Running` and
moves the lease into the worker.

### Worker lifecycle, scratch and evidence

- Each verification attempt gets a unique scratch path:
  `provider-evidence-job-<safe connection id>-attempt-<n>.json` from a process-monotonic
  attempt id (shared with discovery attempts). A `ScratchGuard` removes that exact file on
  normal return, error and unwind/panic. The worker loads evidence and health into memory before
  returning; only the owner thread merges it into the real store after revalidating the current
  binding. A cancelled or superseded attempt can neither overwrite nor remove a new attempt's
  evidence/scratch.
- A `ReservationLease` for a local generation is owned by the worker closure. UI cancellation
  only signals cancellation and stops watching; the reservation remains active in the shared
  coordinator until the worker actually exits (or unwinds). Retry is allowed immediately but
  admission sees the old claim and blocks until it is released. Verified by a barrier test:
  cancel A, start B on the same connection/model → B is `Blocked`, old claim count stays 1,
  release A → claim drops to 0, B waits and dispatches once; both scratch files are gone.
- States distinguish `CancelRequested`, `Stopped`, `Failed`, `TimedOut`, `Stale`, `Finished`,
  `Blocked`, `WaitingResource`, `Deferred`. The existing 1..=64 output bound is unchanged
  (`VerificationScope::bounded_generation`). No automatic replay after restart is added; a
  process exit ends in-memory reservations and workers naturally.

### UI and localization

- Setup Guide connection chapter and Providers view show verification state, block reason,
  localized Wait / Defer / Cancel buttons, cancellation/stopped/timed-out/stale distinction,
  reservation demand provenance at Full level, discovery state/message and Cancel discovery /
  retry while cancelling. The app update loop keeps repainting while a verification or discovery
  job is pending, cancelling or waiting for a scheduled resource recheck, so completion and wake
  admission do not require mouse/keyboard input.
- New strings were added to both locale trees (`locales/{en,cs,ar}.toml` and
  `crates/rc-i18n/locales/{en,cs,ar}.toml`); Arabic strings are RTL-safe plain text. `i18n_keys`
  passes all 5 checks.

## 3. Acceptance matrix evidence

Fixture tests live in `crates/rcommander/tests/provider_capability_inspection.rs` (22 tests
including 14 new 2B.1 tests) and headless unit tests in
`crates/rc-runtime/src/verification_admission.rs` (6 tests), plus
`resource_coordination::tests` (10 tests) and `provider_discovery_job` behavior.

| Fixture | Test evidence |
| --- | --- |
| Slow listing behind a test barrier | `background_discovery_is_responsive_coalesces_duplicate_clicks_and_cancels_late_results`: gated loopback handler; start returns <250 ms, `refresh_active()` works while blocked, duplicate start sends no second request, passive guide lines send none, cancel → CancelRequested → release → Stopped; no catalogue change. |
| Two instances, one definition / endpoint or credential change / unrelated edit | `discovery_failure_is_honest_and_stale_or_superseded_results_never_merge` (endpoint/dynamic flag changed mid-list → Stale), `credential_binding_change_mid_list_discards_the_listing` (wallet generation changed → Stale), `discovery_merge_preserves_unrelated_live_catalogue_edits` (unrelated connection/model survive plus listing merged). |
| Partial or failed listing | Same test: stopped server → Failed; existing manual model, manual_models choice and `providers::resolve` remain usable; server restarted for later stages. |
| Cancel A, run B, finish A last (discovery) | Same discovery test: cancel A with gate, start B fast, B Finished merges `other`, release A, A's late result cannot overwrite/remove B's models. |
| Cancel A, run B, finish A last (verification) | `cancelled_metadata_attempt_cannot_overwrite_or_remove_retried_evidence`: B merges evidence, A released last → B report/state/evidence byte-identical, no scratch leftovers. `cancel_and_immediate_retry_keep_old_claim_until_worker_exits_and_never_mix_scratch`: old running claim blocks retry until worker exit; retried inference succeeds; cleanup verified. |
| Busy device then available / Guide sees competing reservation | `setup_guide_resource_lines_show_live_reservations_from_the_shared_coordinator` (lines include live `chat-generation` reservation from the shared coordinator and scope boundary); `local_verification_wait_blocks_without_inference_reserves_once_and_dispatches_once`: zero chat requests while blocked and during first blocked wake, one after competitor release, duplicate wake polls dispatch once, reservation 0 after finish. |
| Defer, cancel, expiry, revoked grant, changed target | `deferred_and_cancelled_verifications_never_dispatch_automatically`, `waiting_verification_goes_stale_when_target_or_authorization_changes`, `waiting_verification_expires_without_dispatch_when_capacity_returns_later`; runtime `waiting_is_data_only_with_backoff_deadline_and_no_reservation`. |
| Pressure between admission and dispatch; missing/released claim; unknown GPU telemetry | Runtime `local_admission_reserves_once_and_rechecks_pressure_and_released_claims`, `recheck_before_dispatch_rejects_an_externally_released_claim_as_missing`, `unknown_demand_and_unknown_vram_telemetry_are_reported_separately_never_zeroed`; integration `unknown_local_demand_is_explicit_and_offers_choices_without_inference`. |
| Exit paths and routing | Runtime unit tests + integration wait/finish/cancel tests assert active reservation 0 after termination; `loopback_cloud_model_skips_local_resources_and_keeps_remote_permission_policy`: loopback cloud-marked model refused without remote permission, runs with permission despite zero local RAM/VRAM snapshot and reserves nothing; no local fallback; no process termination path added. |
| CLI scope boundary | `resources_status_cli_labels_its_process_local_scope_boundary`: JSON `reservation_scope=process_local`, `cross_process_reservations_visible=false`, active reservations 0, explanatory note. |

## 4. Verification record (final code `6ef013af813f58c8505f89b1e24caa9c59161be3`)

- `cargo fmt --all --check` — clean.
- `cargo clippy --locked --workspace --all-targets -- -D warnings` — exit 0.
- `cargo test --locked --workspace --no-fail-fast` (Windows 11, isolated `RCOMMANDER_CONFIG_DIR`)
  — **4518 passed / 0 failed / 45 ignored / 80 targets**, including full `ui_smoke`; no
  `rc-research` flake occurred in this run.
- Same full workspace in WSL Debian GNU/Linux 13, Rust 1.101.0, isolated profile/target —
  **4624 passed / 0 failed / 55 ignored / 80 targets**.
- Focused: `verification_admission` 6/6, `resource_coordination` 10/10,
  `provider_capability_inspection` 22/22, `i18n_keys` 5/5, setup-guide UI smoke 1/1,
  shared-resource Guide test 1/1.
- `CARGO_BUILD_JOBS=6 cargo build --locked --workspace --release` — exit 0 (first full build
  6m21s; final incremental rebuild 3m45s).
- Release CLI smoke on an isolated profile: `--version` (`commit 6ef013af813f`),
  `resources status --json` (`reservation_scope=process_local`,
  `cross_process_reservations_visible=false`), `providers guide-tree --json` (`ok/passive`),
  `providers list --json`, `config list --level=simple --json` all exit 0; owner
  `settings.toml` SHA-256 unchanged.
- Hosted CI on `6ef013af813f58c8505f89b1e24caa9c59161be3`:
  [Linux UI regressions run 52030234277](https://github.com/afrowaveltd/RCommander/actions/runs/52030234277)
  succeeded; [Quality gates run 52030234276](https://github.com/afrowaveltd/RCommander/actions/runs/52030234276)
  succeeded (Linux workspace format/tests/clippy/release and Windows authentication guard;
  opt-in SFTP/snapshot/artifact jobs skipped as configured). Earlier intermediate commit
  `ec68d4ff` had Linux UI success and a Quality gates run superseded by the newer push.
- Full details, counts, skips and residual gaps are recorded in
  [ImplementationStatus.md](../ImplementationStatus.md).

## 5. Honest gaps and follow-ups (not in 2B.1)

- No live provider, Strata desktop host, LocalMaxxer, Ollama or cloud service was contacted;
  only loopback fixtures. No paid/real inference, no model downloads, no engine starts.
- No cross-process resource daemon: another RCommander instance or external process's
  reservations are invisible except aggregate GPU telemetry; the CLI/Guide label this boundary.
- No durable/cross-restart job registry, parent/child task handoff, automatic resume/replay,
  agent-facing provider tools, AI Guide assistant, executable plugins, LocalMaxxer management
  plugin, resident-model movement or FamilyHouse cleanup were added (explicitly out of scope).
- No supported forced-CPU path is wired in the current dispatcher; a CPU-only machine has an
  explicit RAM-only demand, but a GPU machine with insufficient remaining VRAM shows
  Wait/Defer/Cancel rather than silently falling back to CPU.
- Unknown model demand blocks local inference with explicit provenance instead of guessing or
  reserving zero; manual models without a reported size need a reported size (or a future
  explicit override workflow) before local Test inference can be admitted.
- Remaining synchronous listing callers are named in §1; Options draft and post-install/remove
  transactions were intentionally left synchronous.
- `Model` holds one active provider verification at a time across all connections (existing
  2B guard); discovery allows one job per connection. Parallel verification across unrelated
  connections is not introduced here.
- Observed Strata surface remains in memory (persistence is a recorded follow-up), and the
  Guide-inline connection/model creation flow is unchanged.
