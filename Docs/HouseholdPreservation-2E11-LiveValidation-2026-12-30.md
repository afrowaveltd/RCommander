# Household Preservation 2E.11 — Live Validation (2026-12-30)

All work used temporary synthetic profiles and households; no owner data was touched. No network
listener or external mail transport was opened.

## Windows → Debian → Windows package round trip

Purpose: demonstrate real cross-OS portability and a successful restore comparing restored state
with the original, using the real `rcommander` binary on each side and a shared package file.

Synthetic household created on Windows 11 (separate process):

- household `hh:71569dc71155a98c4317f09e`
- resident `res:344b63ad9a1bcae75f3a9a10` ("Alpha"), room "Alpha's room"
- personal file `Personal/keepsake.txt` = `from Windows to Linux and back`
- mailbox `mbx:82f5f43cc94863c7`, message subject `Cross-OS letter`
- SOUL file `agent_souls.json`

Windows `household move-out` produced `win-to-linux.rchh` (18,317 bytes, manifest valid,
`files: 3`, household id verified). WSL Debian opened the same package from shared storage:

1. `household preview` → `can_restore: true`, requirements include separate host
   model/provider/credential configuration.
2. `household move-in --confirm` → activated household id `hh:71569dc71155a98c4317f09e`.
3. `household status` → portable mode, residents 1, mailboxes 1, messages 1, personal files 1,
   verified snapshot available.
4. `residence list/show` → same resident id and room name "Alpha's room".
5. `residence storage-read` → `from Windows to Linux and back`.
6. `mailbox list-messages` → message subject `Cross-OS letter`.
7. `household move-out --confirm` on Debian produced `linux-to-win.rchh` (files 3) back in shared
   scratch storage.

Windows 11 then opened `linux-to-win.rchh` in a clean temporary profile:

1. `household preview` → `can_restore: true`.
2. `household move-in --confirm` → same household id, `activated: true`.
3. `household status` → residents 1, mailboxes 1, messages 1, personal files 1, verified snapshot
   available.
4. Same resident id, room description/name, personal file content, message subject and SOUL file
   were present after the round trip.

Observed summary from the Linux side:

```json
{
  "linux_restored_household": "hh:71569dc71155a98c4317f09e",
  "linux_residents": 1,
  "linux_messages": 1,
  "linux_files": 1,
  "linux_snapshot_available": true,
  "exported_back": "/mnt/c/.../crossos/linux-to-win.rchh",
  "export_files": 3
}
```

Windows side after importing the Linux-produced package:

```json
{
  "windows_after_roundtrip": "hh:71569dc71155a98c4317f09e",
  "residents": 1,
  "mailboxes": 1,
  "messages": 1,
  "personal_files": 1,
  "snapshot_available": true
}
```

Both packages and both temporary hosts remain preserved after the test; nothing was automatically
deleted, merged or replaced.

## Windows 11 verification (2026-12-30)

Environment: Rust stable toolchain, Windows 11, `--locked --offline`, `RCOMMANDER_CONFIG_DIR`
unset (temporary profiles created by each test), vcpkg static OpenSSL environment as used by the
workspace.

- `cargo fmt --all --check` — exit 0.
- `cargo test --locked --offline --workspace --no-fail-fast` — 94 suites, 4 882 passed, 0 failed,
  45 ignored (exit 0).
- `cargo test --locked --offline --workspace --all-targets --no-fail-fast` — 80 suites, 4 859
  passed, 0 failed, 45 ignored (exit 0).
- `cargo clippy --locked --offline --workspace --all-targets -- -D warnings` — exit 0.
- Focused: `rc-runtime household::tests` 16/16; `rcommander model::household::tests` 2/2;
  `ui::home_view::tests` 2/2; `household_portability` 1/1; `i18n_keys` 5/5;
  `external_sessions_mcp` 8/8.
- Release build recorded in `DevelopmentHandoff.md`.

## WSL Debian targeted validation

Same repository revision and `--locked --offline`:

- `cargo test -p rc-runtime --lib household::tests` — 16 passed, 0 failed.
- `cargo test -p rcommander --lib model::household::tests` — 2 passed, 0 failed.
- `cargo test -p rcommander --lib ui::home_view::tests` — 2 passed, 0 failed.
- `cargo test -p rcommander --test household_portability` — 1 passed, 0 failed (separate-process
  owner CLI workflow including check-out/check-in, non-destructive export, preview, restore,
  snapshot verify/config and recovery).

## Failure classes exercised (Windows focused tests)

Synthetic households and temporary profiles only:

- Interrupted export: simulated failure after archive write leaves no destination/temp file and
  source integrity intact; next export succeeds.
- Interrupted import/application termination: recovery marker with partial staging is rolled back
  (only `.household.restore-*` removed); marker after atomic rename completes activation;
  previous data preserved.
- Insufficient disk space: restore seam refuses with `household_insufficient_space` before any
  target is created.
- Corrupted/truncated packages: rejected without extraction.
- Unsafe archive paths (absolute, traversal) and symlink member: refused as
  `household_archive_unsafe`; duplicate names are rejected by the archive writer/verifier checks.
- Unsupported schema/format versions: `household_package_unsupported` / invalid manifest.
- Missing storage device: configured path renamed/unmounted → `household_unavailable`, no
  replacement directory created; reattaching opens the exact original household.
- Existing/duplicate households: non-empty target and profile with legacy data refused; existing
  target household manifest unchanged.
- Failed automatic snapshot: previous verified recovery point retained and still verifiable;
  warning and `last_error` visible; next healthy tick clears error.
- Cross-boot/hibernation lease: foreign-boot participant refuses open (`household_unclean_shutdown`);
  explicit recovery preserves data; lost participant token detected by `lease_is_current`.
- Recovery without original provider/model: clean-profile restore and preview requirements.
- Preservation of mailbox messages, drafts, room state, personal files, SOUL file and stable
  `res:` identities compared against the original.
