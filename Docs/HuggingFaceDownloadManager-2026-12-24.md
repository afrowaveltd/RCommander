# Hugging Face desktop Download Manager (HF.3)

Owner direction, 2026-12-24. Priority 2 (desktop downloader) and the first half of
Priority 3 (portability/recovery UI) and Priority 5 (plain-language help in the
browser window).

## What changed

- **Headless recovery helpers** (`rc-huggingface::download`):
  - `TargetLockState`, `inspect_target_lock`, `clear_foreign_target_lock`:
    foreign-OS/machine, malformed/legacy, live and stale locks are distinguished;
    foreign/malformed locks are never removed automatically and only clear with an
    explicit `confirmed = true` owner decision. A live same-host lock refuses even
    with confirmation (`AlreadyInProgress`).
  - `list_receipts`, `discard_staging`, `remove_receipt`: restart scanning and
    explicit cancel/discard. Published files and the portable descriptor are never
    deleted by discard.
  - `AlreadyInProgress` maps to `WaitingForStorage`; a complete partial file is
    verified/published without an invalid range request; a refused `416` restarts
    from zero.
- **Desktop Download Manager bridge** (`model/hf_download.rs`):
  - `hf_review_download` builds a review from the selected variant, projector,
    destination library, licence acknowledgement, free space and existing content;
    it reports one localized blocker (variant/target/licence/gated auth/space).
  - `hf_download_start` persists the `ReviewReceipt` synchronously, then runs
    `download_receipt` on a `rc-hf-download` worker thread. Progress events are
    throttled (state change, ≥256 KiB or ≥200 ms) and the UI loop only drains them.
  - Pause cancels the worker and persists `DownloadState::Paused` so a restart
    offers a safe resume; cancel stops the worker, removes staging and the receipt
    record, never published models; resume resolves the library by portable
    `library_id` (so a reattached library under a new path works) and re-uses the
    approved receipt/budget.
  - `hf_download_scan` lists owner-scoped receipts from all available configured
    libraries in a `rc-hf-recovery` worker, reconciles real files, staging and the
    descriptor, and reports the lock state.
  - `hf_download_resume_publish` finishes an interrupted publication without
    network; `hf_download_discard` removes only partial staging/receipt;
    `hf_download_clear_lock` requires the owner's explicit checkbox;
    `hf_download_reveal` reveals the published file/folder in the right panel.
  - Logout, token rotation, owner switch and late worker replies are identity-fenced
    (worker cancelled, private review/job/recovered metadata cleared, stale events
    dropped).
- **Policy fix:** opening the Model Library or explicitly searching/downloading now
  approves the policy `Network` operation for the session
  (`hf_allow_network`). The bounded egress grant and per-hop broker authorization
  remain the destination/budget decision, so the default sandbox profile no longer
  blocks owner-initiated Hub access.
- **Desktop UI** (`ui/hf_download_view.rs`, embedded in the Hub browser window):
  review card (files, sizes, free space before/after, target, unknown-hash warning,
  licence status, advanced per-file rows with hash availability), one primary
  **Download** button, progress bar with bytes/percent/file/speed/ETA, Pause /
  Resume / Cancel / Open model location, recovery list with resume, finish
  publication, reveal, confirmed discard and confirmed foreign-lock clearing,
  unavailable-library warning with **Open storage and reattach**, rescan button and
  the contextual plain-language guide (GGUF, quantization, shards/projector, gated
  licence, download vs registration vs loading).
- **Localization:** 96 new EN/CS/AR keys in both `locales/` and
  `crates/rc-i18n/locales/`; the outdated "download manager is not connected"
  string was replaced.

## Verification

- `cargo test --locked -p rc-huggingface`: **32/0** (new lock/receipt/discard test).
- `cargo test --locked -p rcommander --lib model::hf_`: **22/0**.
  New `model::hf_download` **3/0**:
  1. licence/space blockers, background start returns in <100 ms while a 120 ms
     delayed server transfers, verification, publication and descriptor entry;
  2. pause keeps staging, simulated restart rescans to `Resumable`, foreign lock
     reported and refused without confirmation, cleared explicitly, resume
     completes and publishes;
  3. cancel removes staging/receipt, logout during transfer stops the worker,
     clears job/review and drops late events without publishing.
- `cargo test --locked -p rcommander --test i18n_keys`: **5/0**;
  `cargo test --locked -p rc-i18n`: **10/0**.
- `cargo clippy --locked -p rcommander --lib --tests -- -D warnings`: clean.

## Deliberately not done / unverified

- Interactive egui click-through and screenshot inspection of the new section
  (model tests drive the same methods; a native window pass is still pending).
- A direct model-level test of `hf_download_resume_publish`; the headless
  publish-pending recovery is covered in `rc-huggingface`.
- Native Windows run and hosted CI for this revision.
- HF.4 registration/local prompt, HF.5 advice, full end-to-end scenario and the
  Agent Browser/Family House/FamilyNet plans remain next.
