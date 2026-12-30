# Household Preservation, Recovery & Portability — Milestone 2E.11 (2026-12-30)

Status: implemented, verified on Windows and WSL Debian, merged to `main` (see evidence section
and `DevelopmentHandoff.md` for the exact commits and gate results).

## 1. House and Household

- **House** — the host installation: RCommander binary, hardware, installed local models,
  providers, host configuration, credentials/API keys/wallet entries/tokens, locally granted
  permissions and workplace records. It stays on the machine and is never part of a household
  package.
- **Household** — the portable community: stable residents, personal rooms, door/window/sign
  state, personal belongings in `token-house/`, mailbox identities/messages/recipients/drafts/
  preferences, SOUL profiles (`agent_souls.json`) and their audit history. It has a stable
  `hh:<24 hex>` identity in `household.json` (format version + digest), independent of path, OS,
  installation or provider.

New hosts open an existing household with `HouseholdRuntime::open_portable`; residents keep their
`res:<24 hex>` identities because the household database is bound to the household id (not to a
host profile path). Legacy 2E.9/2E.10 data stays compatible: by default the household is
profile-local with the existing profile binding, and an explicit, non-destructive
`storage set <path> --adopt-profile --confirm` copies it into portable storage while preserving
the profile-local copy. Rebinding during copy verifies every sealed record first, then rewrites the
`profile_id` binding and digest to the household id.

## 2. Independent Household Storage

Host-local setting: `<profile>/household_local.json` (`storage_path`, snapshot policy and
host-local snapshot bookkeeping only). The portable directory is independent of the general
RCommander profile and can live on a shared NTFS/ext4 partition used by Windows 11 and Debian.

Portable layout:

```
<household>/
  household.json                 sealed HouseholdManifest (hh: id, display name, format, digest)
  household.sqlite3              household-owned tables only; work tables empty
  token-house/residents/<id>/…   personal rooms, storage and signs
  agent_souls.json               SOUL profiles (when present)
  snapshots/                     verified snapshots + index.json
  .household.lock                OS advisory lock (short metadata critical sections only)
  .household-lease.json          durable participant lease (host, boot tag, pid, process token)
```

Safety rules:

- **No replacement households.** A configured path that is missing, not a directory, unreadable,
  corrupt or lacking a manifest fails with `household_unavailable` / `household_corrupt`; nothing
  is created in its place.
- **No initialization over data.** `create_portable_household` refuses any non-empty directory;
  `storage set` refuses directories with unrelated content.
- **Concurrent writers.** `flock(LOCK_EX|LOCK_NB)` on Unix and `LockFileEx` on Windows guard the
  lease read/update critical section. A probe immediately re-attempts the lock and refuses storage
  (`household_locking_unavailable`) when exclusive locking is not actually enforced (e.g. some
  network/FAT-like setups). The OS lock is never held for a user-facing operation and vanishes on
  crash by design.
- **Hibernation / dual boot / crash detection.** Because OS locks vanish, a durable lease records
  each participant's host label, boot tag, pid and process creation token. Opening a household
  with a participant from another boot/host or a dead/recycled process is refused with
  `household_unclean_shutdown` and an explanation. Same-boot cooperating processes (desktop app +
  external MCP process, CLI) are allowed to share the household; their lease entries are
  reference counted and cleaned when each exits. A long-lived process also re-checks its lease
  participant (`lease_is_current`) before household work, so a resumed hibernation that missed
  another boot's recovery is refused with `household_lease_lost` instead of writing stale state.
- **Explicit recovery.** `household recover --confirm`, `HouseholdRuntime::open_portable(...,
  recover=true)`, `--recover` and the window's **Verify and recover** run SQLite `quick_check` and
  sealed-record verification before clearing stale participants; every byte of data is preserved.
- **Interrupted migrations.** A host-local marker `household_restore_pending.json` records an
  in-flight restore with its staging directory. Startup/`status`/`recover` rolls back incomplete
  staging (removing only the clearly named `.household.restore-*` sibling) or, if atomic
  activation already placed a valid manifest at the target, completes activation.

## 3. Inventory of Persistence Mechanisms

### Included (household-owned)

| Mechanism | Location | Export/restore |
|---|---|---|
| Residents, rooms, audit | SQLite `residents`, `resident_rooms`, `residence_audit` | sealed rows copied and rebound |
| Mailbox identity/aliases | SQLite `mailbox_identities`, `mailbox_aliases` | copied |
| Mailbox correspondence | SQLite `mailbox_messages`, `mailbox_recipients`, `mailbox_items`, `mailbox_drafts`, `mailbox_preferences`, `mailbox_idempotency` (attachments are inline JSON inside these records) | copied |
| Personal belongings, default folders, door signs | `<household>/token-house/residents/<id>/…` including `signs/` | copied file-by-file with SHA-256; symlinks/special files refused |
| SOUL profiles | `<household>/agent_souls.json` | copied when present |
| Household manifest | `<household>/household.json` | copied and cross-checked against package manifest |

### Explicitly excluded (House / machine / unrelated)

- Host settings, UI preferences, configuration, provider/model selection, installed models.
- Credentials: API keys, wallet entries, tokens, external-session grants and locally granted
  permissions.
- Workplace tasks, task revisions/attempts/relationships/evidence/results, proposals, continuation
  records, waiting conditions, notifications and activity.
- External agent sessions/submissions and consultations/conversation records.
- Local snapshots and stale staging/lock files (snapshots are separate recovery points; a
  pre-migration snapshot is created before relocation, not embedded inside the package).
- Plugins, browser profiles, caches and any unrelated profile file.

### Unsupported / not implemented

- AM.5/AM.6 pluggable personal memory store and Personal Chronicle persistence: not implemented in
  this codebase, so there is nothing to export; SOUL private-memory namespace references travel
  with SOUL profiles only. This is documented rather than silently omitting an existing store.
- External mail transport/federation state and any network listeners.
- Unknown files that a future version might add: package verification refuses undeclared members
  and household tables outside the known household set must be empty (`verify_package` checks this
  to prevent accidentally exporting workplace rows).

A package never contains secrets from the host. Restore therefore only needs RCommander itself:
missing models/providers/credentials become a visible configuration requirement, not a failure to
recover residents, rooms, mail, files or SOUL profiles. The preview states this explicitly.

## 4. Portable Backup Format

`rcommander-household-package` format version 1 is a ZIP archive:

```
manifest.json            PackageManifest (format/version, package_id, created_at, household
                         id/display/created/format, source_session_schema_version, contents
                         tables+files+directories, excluded, unsupported, snapshot metadata)
manifest.sha256          lowercase SHA-256 of the exact manifest.json bytes
household.json           sealed HouseholdManifest
data/household.sqlite3
data/agent_souls.json    (when present)
data/token-house/...     (files and declared directories, including empty ones)
```

Every member has declared size and SHA-256 in the manifest. Verification checks: archive
readability, entry count/size bounds, duplicate/unsafe paths (absolute, `..`, drive, control),
symlink/special Unix modes, manifest digest, format/schema compatibility (newer schema/format ->
`household_package_unsupported`), household manifest consistency, member sizes/digests, SQLite
binding identity, `quick_check`, household table counts, empty non-household tables, and every
sealed record's digest/binding.

## 4a. Personal memory integration (AM.5/AM.6, 30 December 2026)

The household package and snapshot tables now include `memory_entries`, `memory_versions`,
`memory_offers`, `memory_albums`, `memory_links`, `memory_shares` and `memory_tombstones`
(session schema 13). `HOUSEHOLD_PACKAGE_VERSION` is **2**; package format **1** remains accepted.
An older 2E.11 package manifest may omit the newer memory tables only while the migrated current
household has zero rows in them (`tables_compatible`), so older packages restore safely and a
crafted old package cannot hide memory rows. Portable adoption rebinds sealed memory records and
tombstones and the nested sealed snapshot inside `memory_versions`. Restoration stages next to
the destination, verifies all sealed digests/table counts/schema compatibility and activates by
atomic rename; it preserves resident/memory ids and non-content tombstones, excludes credentials
and workplace/session data as before. Details: [PersonalMemory-AM5-AM6-2026-12-30.md](PersonalMemory-AM5-AM6-2026-12-30.md).

## 5. Move House Out / Move House In

**Move House Out** (`household move-out <package> --confirm`, window button, model
`household_move_out`): creates a verified pre-migration snapshot, copies the household into a
sibling staging directory, hashes every file, writes the manifest and archive to a temporary
sibling, re-verifies the entire package, then renames it into place. Existing destinations are
refused (`household_package_exists`). The original household and snapshots are untouched.

**Move House In** (`household move-in <package> [--target-storage <path>] --confirm`, preview,
window button): runs explicit confirmation, verifies the entire package, refuses dirty profiles
(active household storage or legacy profile household data) and non-empty targets
(`household_restore_conflict`), checks free space including a 16 MiB margin
(`household_insufficient_space`), extracts into a staging sibling while re-verifying every member,
verifies the staged SQLite database and sealed records, atomically renames it to the target,
activates host config, and creates an initial verified recovery snapshot. It never overwrites,
merges or replaces existing identities or households; the source package and original household
are never deleted. Rollback is available through staging cleanup or the recovery marker.

## 6. Automatic Snapshots and Retention

- Automatic tick: GUI update loop (throttled 60 s), headless MCP after tool calls, and mutating
  owner CLI commands trigger `automatic_tick`. A snapshot is created only when the state
  fingerprint changed (household tables, manifest, personal file path/size/mtime, SOUL bytes) and
  the configured interval elapsed (default 3600 s ≈ 1 h RPO; allowed 60 s–7 days).
- Deduplication: an automatic snapshot matching the latest fingerprint is not duplicated.
- Retention (bounded defaults): 2 newest hourly automatic points, 2 newest daily representatives,
  1 newest weekly representative, 1 verified pre-migration point, manual snapshots kept
  separately/unbounded. The newest verified recovery point is always retained, and pruning runs
  only after a new snapshot has been fully verified and indexed.
- A failed snapshot records `last_snapshot_error`, keeps all older snapshots intact and appears as
  a visible warning in status and the Token House window. Status exposes health, timestamps, age
  versus target, integrity/availability, storage bytes, count and directory.
- Snapshots are verified packages readable with the same `household verify` logic; manual
  snapshots and snapshot verification/config are available in CLI and the window.

## 7. Consistency and Failure Recovery

- SQLite writes use existing transactional stores; export copies all household tables in one
  source read and one destination transaction, rebinding sealed records only after verifying their
  original digests. Personal files are copied through symlink-refusing recursion; files changed
  during export are detected by re-hashing the staged copies before packaging.
- Staging + atomic rename + verification markers cover interrupted export/import and application
  termination during migration.
- Tested failure classes (synthetic households, temporary profiles only): interrupted import
  markers (rollback and late completion), truncated/corrupted packages, missing storage devices,
  unsupported schema/format versions, duplicate/existing household targets, unsafe archive paths
  and symlink members, insufficient disk space (seam), failed snapshot preserving the previous
  recovery point, restoration into a clean profile without any provider/model, and preservation
  of mailbox messages, drafts, room state, personal files and stable identities. A live comparison
  restored state against the original is recorded in the handoff/validation notes.
- Known limits: SQLite WAL files are not copied directly; each export opens a consistent read
  snapshot through SQLite, writes a fresh standalone database, checkpoints it and switches the
  staged copy to rollback-journal mode (`journal_mode = DELETE`) so no WAL/SHM sidecar can enter
  the archive as an unlisted member; every verification and extraction also re-checks the sealed
  manifest digest before reading members. Files are not locked against
  concurrent mutation by external programs during export; changed bytes after the staged copy are
  possible only by external writers outside RCommander. Snapshot ticks happen while an RCommander
  process (desktop/MCP/CLI) runs; there is no always-on OS service yet.

## 8. Optional Multiple Households (House as Hotel)

The architecture keeps one active household per host profile (the normal default UI shows one
house). Each household is a self-contained directory with its own manifest, database, files, SOUL
and lease; switching is an explicit host-local config change and never merges data:

- `rcommander household check-out --confirm` verifies the active household, creates a verified
  pre-migration snapshot, closes the runtime/lease and leaves the directory untouched.
- `rcommander household check-in <path> --confirm` opens an existing independent household (or
  creates an empty one at an empty path). The previous household stays preserved on disk.
- Host equipment, local models, credentials and permissions stay shared at the House level; only
  household-owned state is separated per directory.

No multi-household list or hotel controls are added to the main UI.

## 9. User Experience

- Native GUI: Token House window → **Household preservation and portability** section showing
  identity, storage mode/path, counts, lease state, snapshot health/age/bytes/warnings, storage
  location form with explicit confirmation and adopt-profile opt-in, Move House Out / Verify /
  Preview / Move House In controls, preview conflicts/requirements, snapshot policy fields,
  snapshot-now and verify/recover. EN, CS and AR strings are localized in both locale trees.
- Owner CLI: `rcommander household status|recover|check-out|check-in|storage show|storage set|
  move-out|verify|preview|move-in|snapshots|snapshot now|snapshot verify|snapshot config|list`,
  all with `--json` and confirmation gates. Ordinary users get plain explanations and stable
  codes rather than database internals.

## 10. Future Architecture — Documented Only

Parcel box, memory offering, hierarchical Token House addressing and security-before-federation
are recorded in `Docs/TokenHouseFutureArchitecture-2026-12-30.md` and the roadmap section of
`ImplementationPlan.md`. None of them is implemented in 2E.11; in particular no external listener
or automatic memory/instruction ingestion is opened.

## Evidence

Verification commands, counts, WSL results and hosted CI runs are recorded in
`DevelopmentHandoff.md` and `ImplementationStatus.md` for this milestone. Primary evidence:
- `cargo test -p rc-runtime --lib household::tests` (16 focused domain/package/snapshot/lease tests)
- `cargo test -p rc-runtime --lib` (840 tests before 2E.11 additions; rerun full workspace gate)
- `cargo test -p rcommander --test household_portability` (separate-process owner CLI workflow)
- `cargo test -p rcommander --lib model::household::tests` and `ui::home_view::tests`
- Windows workspace gate + WSL Debian targeted suites + hosted CI.
