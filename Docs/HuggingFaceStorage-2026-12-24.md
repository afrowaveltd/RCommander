# HF.3 portable model libraries and storage onboarding (2026-12-24)

## Implemented (headless `rc-huggingface::library`)

* Portable library descriptor `rc-model-library.json` on the model volume: version,
  portable UUID library identity, name, model entries with repo id/type, immutable
  commit, variant, quantization, relative file paths, sizes, sha256, license evidence
  and provenance only. Descriptor validation rejects malformed UUID/version, absolute
  or traversal paths, backslashes, control characters and case-insensitive collisions.
  No secrets, grants, absolute paths, hardware/runtime bindings or benchmarks are
  stored in the shared descriptor.
* Local profile storage config (`LocalStorageConfig`): multiple named roots, one
  default, per-job named override. Absolute roots and local volume fingerprints stay
  in this local config only (`save`/`load` atomic temp+rename).
* Onboarding choices modelled (`DefaultLibrary`, `ChooseFolder`, `UseExistingLibrary`,
  `Skip`) and plain-language size note (MB to hundreds of GB). `attach` initializes a
  new library only with explicit `create` consent, or adopts an existing descriptor.
* Reinstall/alternate mount: `reattach` reads the existing descriptor, preserves its
  UUID, accepts a new local root/fingerprint and never reinitializes or downloads.
  Duplicate UUIDs across local entries are refused as ambiguous.
* Fail-closed job target resolution: missing/unmounted root, missing default,
  read-only root, identity mismatch, changed volume fingerprint and insufficient space
  return typed errors. No fallback to the system disk or a temporary directory.
  Staging root is fixed under the approved library root (`.rc-staging`).
* Existing content: `verified_present` counts only files whose size and authoritative
  sha256 match; unknown digests are not treated as verified. Read-only runtime store
  scan (`scan_existing_store_read_only`) lists matching files without following
  symlinks and performs no writes to native Ollama/Strata stores.

## Tests

`cargo test -p rc-huggingface` **20/0** (5 new library tests): portable UUID/reinstall
reattach without absolute paths or secrets, one physical library at two mounts rejected
as duplicate, missing library/volume/no system-disk fallback, volume fingerprint change,
disk shortage, read-only/identity mismatch, descriptor case collision/unsafe path,
verified existing content, onboarding skip/named roots, read-only scan ignoring symlinks.

## Not yet implemented

* Desktop Model Library UI/dialog for the storage chooser/reattach flow is not yet
  wired; these are headless contracts used by tests only.
* No real volume fingerprint provider (OS mount/volume serial discovery) is wired yet;
  callers pass fingerprints from platform discovery later.
* Background download manager execution (staging writes, progress, pause/resume/cancel,
  atomic publish), desktop HF catalogue UI, real brokered network transport and actual
  HF.4 engine import/local test remain open.
