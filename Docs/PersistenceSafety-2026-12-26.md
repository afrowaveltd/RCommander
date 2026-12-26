# Persistence safety review — 2026-12-26

## Shared helper (`crates/rc-core/src/atomic_file.rs`)
- `write_validated_atomic(path, bytes, validate)`:
  1. validates serialized bytes before touching the destination;
  2. creates a unique temp file in the destination directory with `create_new`;
  3. writes, flushes, fsyncs and reads the temp file back byte-for-byte;
  4. attempts an atomic replacement without deleting the original;
  5. on replacement failure, moves the original to a unique `.bak` only if possible and
     restores it if installing the temp fails; reports `RecoveryRequired { backup, .. }`
     if restoration also fails, leaving the last valid copy at the backup path;
  6. removes the temp file on every failure and syncs the parent directory on success.
- `StoreLock::acquire(path)` gives stores a short cross-process lock file with stale-lock
  recovery (>30 s) and a bounded understandable `WouldBlock` timeout.
- `read_existing(path)` distinguishes “missing” from “present but unreadable/corrupt”.

Tests in `atomic_file::tests` cover validation failure, direct replace failure, backup
move failure, second replacement failure with restore, restore failure preserving a
recovery backup, successful replacement with cleanup and corrupt read handling.

## Agent SOUL store (`crates/rc-core/src/agent_soul.rs`)
- Replaced the old rename → remove-original → rename fallback with the shared helper.
- Added baseline-aware merge under the store lock so two store instances updating
  different profiles/selections/defaults do not lose each other's changes; conflicting
  edits keep the current writer's value and retain the other version in bounded history.
- Corrupt existing JSON returns an error instead of being reset to factory/empty.
- Regression tests: corrupted store not overwritten, two concurrent store instances
  both create profiles preserved after reload, validated save leaves no temp/lock/bak.

## ZIP archive mutation (`crates/rc-archive/src/mutate.rs`)
- **Root cause of Windows PermissionDenied:** `ZipBackend` (which owns an open
  `ZipArchive<BufReader<File>>` handle to the original archive) stayed alive until the
  function returned, while `NamedTempFile::persist` attempted to replace the original.
  On Windows a held read handle without delete sharing blocks replacement. The caller
  integration test also held a `Box<dyn ArchiveRead>` handle across mutation.
- Fix: explicitly `drop(backend)` before flush/sync/replace in both `add_to_zip` and
  `remove_from_zip`; flush + `sync_all` the temp before persist. The public API test now
  drops its reader before mutation, as the real UI must; held-handle refusal is covered
  by a dedicated regression test.
- Added tests: Unicode/Czech/emoji member round-trip, empty archive add/remove and
  cleanup, held-open-handle safe replacement/refusal, failed add temp cleanup, existing
  mutation tests preserved. `rc-archive` is green on Windows (134 lib + 4 integration).

## Additional risky patterns discovered (not rewritten in this slice)
These stores still use a temp-file rename with a remove-original-and-retry fallback or
unvalidated replacement and should migrate to `atomic_file` next:
- `crates/rc-runtime/src/browser_evidence.rs` (AB.4 evidence index)
- `crates/rc-runtime/src/browser_sessions.rs` (browser session registry)
- `crates/rc-runtime/src/context_regeneration.rs` (`RenewalTelemetryStore`)
- `crates/rc-core/src/handover_queue.rs` (queue save removes destination on rename failure)
- `crates/rcommander/src/model/room.rs`, `hf_bootstrap.rs`, `dir_picker.rs`
- `crates/rc-runtime/src/bootstrap_run.rs`
- `crates/rc-core/src/knowledge.rs` and `workload.rs` already avoid deleting the original,
  but do not validate read-back before replacement in all paths and should adopt the
  shared helper when convenient.
