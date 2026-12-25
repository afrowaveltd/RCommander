# Verified user-space llama.cpp runtime store and bounded helper (2026-12-25)

## Runtime store (`rc_runtime::runtime_store`)

- Layout under the profile's user-space store `<config_dir>/runtimes/llama.cpp/`:
  - `versions/<runtime>-<backend>-<manifest-digest12>/` with the verified
    package files, licence/notice files and `.rc-runtime-package.json`.
  - `runtime-pointer.json` containing `current` and `previous` version ids.
- `install_runtime_package` verifies the source package with
  `verify_runtime_package` before copying anything, copies into a staging
  directory, verifies the installed copy again, makes the executable runnable
  on Unix, atomically renames the staging directory into place and only then
  atomically updates the pointer. An existing version directory is never
  overwritten; identical reinstall is idempotent and a conflict is refused.
- `current_runtime` re-verifies the installed files every time; a tampered or
  incomplete installation returns an explicit `PackageInvalid` error instead of
  launching it. `rollback_runtime` verifies the previous version before
  switching, and switches back again on a second rollback.
- `installed_versions` lists installed version directories with active/previous
  markers and executable paths. Unsafe store roots (empty, filesystem root) and
  unsafe pointer version ids (`../`, separators) are refused.

## Bounded maintenance helper (`rc_runtime::maintenance::BoundedMaintenanceHelper`)

The helper accepts only `RuntimePackageInstall` requests and checks, before any
side effect, the approval binding (owner, machine, request id, kind, targets,
target digest, package version, expiry, single use), exact target equality with
the helper's user-space store root, owner identity, package version and the
runtime manifest digest. A request id is consumed before copying so neither a
replay nor a recreated helper instance can execute the same approval twice. It
never elevates privileges, runs a shell or writes outside the store root.

Desktop wiring (`DesktopBootstrapBackend`):

- `check_runtime` selects an explicit program override, then the verified
  installed runtime from the user store, then (if legacy discovery is enabled)
  a PATH/home llama.cpp build; otherwise it produces a typed
  `RuntimePackageInstall` request for a prepared package source
  (`RC_LLAMA_RUNTIME_PACKAGE` or `set_runtime_package_source`).
- `install_runtime` approves the request for the owner/machine, executes it via
  the bounded helper and probes the installed executable. Capabilities come
  from the real `--version` and `--list-devices` probe; GPU backend is reported
  only for a device the binary actually lists, otherwise CPU fallback.
- `runtime_versions` and `rollback_runtime_version` expose version listing and
  verified rollback with re-probe.
- The single-use id is retained on the backend so a replay through a fresh
  helper instance is still refused.

## Verification

- `cargo test --locked -p rc-runtime --lib runtime_store`: 4 passed.
- `cargo test --locked -p rc-runtime --lib maintenance`: 4 passed.
- `cargo test --locked -p rcommander --lib model::bootstrap_backend`: 8 passed,
  including installing v1, updating to v2, GPU/CPU device detection, rollback
  to v1 and replay refusal in the user store.
- `cargo clippy --locked -p rc-runtime -p rcommander --lib --tests -- -D warnings`: clean.

## Open

- No automatic network download/signature source for the runtime package yet:
  local builds or a prepared verified package directory must be supplied. The
  existing local llama.cpp build at `~/.unsloth/llama.cpp/build/bin` is detected
  by legacy discovery and probed honestly (0 GPU devices on this host).
- Rollback/update UI buttons and a separate privileged helper process are not
  wired; installation is user-space and needs no elevation.
