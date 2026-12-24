# Hugging Face download core: streaming, review receipts and durable staging (2026-12-24)

## Implemented (headless `rc-huggingface::download`)

* **Review receipt** (`ReviewReceipt`): durable JSON under `<library>/.rc-receipts/`
  containing owner, operation, repo id, immutable commit, variant, exact files with
  sizes and authoritative sha256, licence + acknowledgement, portable library UUID,
  relative destination root, required bytes and expected free space, approved network
  scope (origins/max bytes/purpose), and a recorded result (state, transferred bytes,
  verified, published, completion time). No secrets, signed URLs or prompts. Validation
  rejects unacknowledged declared licences, missing identity, descriptor collision
  paths, and scope overflow. `reconcile(root)` compares approved intent with real files
  after restart (size + hash).
* **Streaming downloader** over an injected `DownloadTransport`/`DownloadBody`:
  - writes chunks directly to staging on the approved volume (`64 KiB` hashing buffer,
    constant RAM; no whole-artifact body);
  - 64-bit offsets throughout; `Content-Range` parser and resume rules tested beyond
    4 GiB (`5 GiB + 123` synthetic range/validator tests);
  - resume binding persisted in `.rc-part.json` (repo, commit, path, expected length,
    validator); mismatched binding discards partial;
  - HTTP 200 restarts safely, 206 validates start/length/content-range, 416 completes
    or restarts, 401/403/429/5xx map to typed waiting states without corrupting partial;
  - cancellation/pause keeps the partial file and state; resume sends Range + validator;
  - SHA-256 computed while streaming (existing complete destination reused only when
    size and hash match); digest mismatch deletes staging and never publishes; foreign
    destination files are never overwritten (collision);
  - per-target lock file prevents concurrent duplicate downloads; lock released on
    completion/error;
  - atomic publication via same-volume rename; descriptor update temp+rename only after
    every file is verified/published, preserving previous descriptor on failure;
  - progress callback includes state, current/total file counts, bytes, percentage
    inputs, current speed and ETA.
* `download_receipt` stages/verifies all files, updates portable `rc-model-library.json`
  with provenance/licence and records final `Completed`/waiting/failed result.

## Tests

`cargo test -p rc-huggingface download`: **5/0** — receipt persistence/validation/
reconciliation; cancel at 10/20 bytes → resume with Range 10-19 and validator → 206
stream → verify → atomic publish → descriptor discovery; 4 GiB+ range/resume rules,
ignored Range, invalid Content-Range, 401/429/5xx/416; digest mismatch no publish and
foreign file collision; concurrent target lock refusal/release. Total crate tests 25/0.

## Still not connected

* Desktop `EgressBroker` streaming adapter and background job manager are **not yet
  wired**; UI still cannot start a download. The headless transport trait was designed
  for that adapter, but the production adapter and UI lifecycle wiring are next.
* Crash-stale download lock recovery, multi-file rollback of already renamed files on
  descriptor failure, and interactive GUI/network verification remain open.
