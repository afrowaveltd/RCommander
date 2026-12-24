# Hugging Face download queue (HF.3 stabilization)

Owner direction, 2026-12-24. Priority 1: stabilize HF.3–HF.5.

## What changed

- **Queue with configurable concurrency** (`model/hf_download.rs`):
  - `HfDownloadUi.jobs: Vec<HfDownloadJob>` holds queued, active and recent jobs
    in submission order; each job has `job_id`, `library_id` and `publish_only`.
  - `HfDownloadPrefs { version, max_concurrent }` is stored locally in
    `config_dir/hf_download.json`; the default is **1** active transfer and the
    owner can choose 1–4 (`hf_download_set_concurrency`).
  - Starting a download with no free slot queues the receipt; `pump_queue` starts
    jobs in order as slots free up, including recovered publish-only jobs.
  - Per-job controls: `hf_download_pause_job`, `hf_download_cancel_job`,
    `hf_download_resume_job`; the focused-job methods used by review/register
    remain compatible. Queued cancellation removes staging and receipt without
    touching published files.
  - Multiple workers share one event channel; progress/finish events carry
    `job_id`, stale identity/epoch events are fenced, and a dropped channel marks
    only active jobs failed.
- **Shared library disk budget**: `hf_download_budget_ok` sums the remaining bytes
  of every non-terminal, non-paused job in the same library plus the new demand
  and compares it with live free space (`rc_core::drive::free_space`). A shortfall
  blocks start with `hf.download.block.queue_space`; queued jobs that later exceed
  the budget stay `WaitingForStorage` with that reason instead of starting.
- **Restart recovery of the whole queue**: receipts are persisted at start; after
  a restart `hf_download_scan` shows every receipt and
  `hf_download_resume_all_recovered` enqueues all `Resumable` / `PublishPending`
  ones (skipping foreign/malformed locks) within the saved concurrency limit and
  shared budget. The queue advances automatically as jobs finish.
- **Desktop UI** (`ui/hf_download_view.rs`): queue header with active/queued/limit
  summary and Advanced +/- concurrency controls, per-job progress/state/ETA and
  Pause/Resume/Cancel/Open location actions, **Resume all recoverable** in the
  recovery section.
- **Localization:** 8 new EN/CS/AR keys in both locale trees.

## Verification

- `cargo test --locked -p rcommander --lib model::hf_download`: **5/0**.
  New tests:
  1. default concurrency 1 queues the second download; raising the limit to 2
     starts both and persists the preference; pausing both, dropping the app and
     rescanning yields two `Resumable` receipts; `resume_all_recovered` completes
     both automatically and the descriptor lists both files;
  2. a huge waiting job makes `hf_download_budget_ok` report
     `hf.download.block.queue_space`, excluding that job clears the warning, and
     `hf_download_start` refuses the new transfer without adding a job.
- `model::hf_scenario` 4/0, `model::hf_register` 3/0, `i18n_keys` 5/0.
- clippy `-- -D warnings` clean for rcommander lib+tests.

## Not yet done

- Native Windows VM run of the new desktop parts.
- Full desktop click-through/screenshot verification.
- Shared disk budget is checked at queue admission/start and before each start;
  it is not re-evaluated while a job is already downloading (the transport's own
  free-space check and typed `InsufficientSpace` still apply).
