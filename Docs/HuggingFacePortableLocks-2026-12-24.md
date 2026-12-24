# Portable library locks and concurrent descriptor publication (2026-12-24)

## Implemented

* Download/staging lock files now carry owner host and OS next to pid + creation
  token. Automatic stale reclamation happens only when the lock belongs to the same
  host and same OS and `ProcessIdentity::status()` proves `Exited`/`Replaced`.
* A lock written under another OS (dual-boot Windows ↔ Debian), by another machine on
  a shared network library, or by a legacy lock without machine identity is **never**
  stolen from local PID absence: acquisition fails closed (`AlreadyInProgress`).
  Same-host/same-OS lock with an old boot/creation token is safely reclaimable.
  Explicit owner cleanup remains the only way to clear a foreign/malformed lock.
* Portable library descriptor publication is serialized with `.rc-library.lock`
  (same host/OS/process-identity rules, bounded wait) around read-modify-write in
  `finalize_publish`. Two concurrent publications of different models now preserve
  both entries and cannot lose an update.
* Tests: foreign OS/remote host/legacy lock not stolen; rebooted local identity stale
  reclaim; concurrent publication of two different models keeps both in
  `rc-model-library.json` and releases the library lock.

## Still open

Production EgressBroker streaming adapter with local HTTP fixture, desktop download
manager/UI, restart recovery UI and HF.4 registration remain open.
