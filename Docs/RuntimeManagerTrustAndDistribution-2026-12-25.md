# Runtime manager, trusted catalog and distribution pipeline (2026-12-25)

## Trust anchor

`rc_runtime::runtime_distribution::TrustedRuntimeCatalog` is compiled into the
app from `crates/rc-runtime/trusted-runtimes.json` and separately pins each
accept package's **full manifest** and **manifest SHA-256**. A package's own
`.rc-runtime-package.json` is used only to look up a matching trusted entry;
all installation metadata and file digests come from the catalog. A package
with an unknown manifest, a swapped manifest or a modified file is refused
before any copy. `RC_RUNTIME_TRUST_CATALOG` can point to an independently
produced catalog file for packaging/acceptance checks (not the package folder).

Host selection (`recommended_for_host`) filters by OS/architecture and chooses
the best available backend from detected GPU vendors: NVIDIA → CUDA → Vulkan →
CPU, AMD → ROCm → Vulkan → CPU, other GPU → Vulkan → CPU, no GPU → CPU, macOS
→ Metal → CPU. Bundled directories next to the executable
(`runtimes/llama.cpp/<package-id>/`) are scanned automatically.

## Runtime management

- `runtime_store::remove_runtime_version` removes only inactive version
  directories (symlink/unsafe path refused), refuses the active version and
  clears the rollback pointer when the previous version is removed.
- Desktop backend adds `install_offered_runtime`, `install_local_runtime_package`,
  `remove_runtime_version`, `recommended_runtime_entry`,
  `runtime_capabilities` and `set_system_runtime_discovery`; every install goes
  through the trusted catalog, host OS/arch check, single-use approval and the
  bounded helper.
- Desktop UI `bootstrap_view` now shows a runtime section: probed runtime
  version/backend/device list, recommended trusted package with target/license/
  source/revision, install/update offered package, folder-button for a local
  package (via the shared asynchronous directory picker), explicit install
  button, installed versions with active/rollback-target markers, verified
  rollback and two-step confirmed removal of inactive versions. Messages and
  errors are localized in EN/CS/AR in both locale trees.
- `RuntimeManagerUi` model layer has focused tests for clean-profile missing
  state, catalog recommendation and folder selection not installing anything
  until explicit confirmation; untrusted selection is refused with zero store
  changes.

## Distribution pipeline

`scripts/package-llama-runtime.py` packages an actual built llama.cpp directory
(executable + shared libraries + licence/notices + provenance), writes the
manifest and a canonical manifest SHA-256 matching Rust's
`runtime_package_digest`, appends a catalog entry, and optionally copies the
package into a bundled `runtimes/llama.cpp/<id>/` layout.
`packaging/llama-runtime/Distribution.md` documents the release flow.
A real local packaging run produced 21 files from the existing local llama.cpp
build and its package verified against the emitted catalog entry via
`TrustedRuntimeCatalog::verify_source` (temporary verification test, removed
after the run). The committed catalog remains empty until reviewed release
artifacts are built; no binaries were fabricated or committed.

## Verification

- `cargo test --locked -p rc-runtime --lib runtime_distribution`: 3 passed.
- `cargo test --locked -p rc-runtime --lib runtime_store`: 5 passed.
- `cargo test --locked -p rcommander --lib model::bootstrap_backend`: 9 passed.
- `cargo test --locked -p rcommander --lib model::bootstrap_runtime`: 2 passed.
- `cargo test --locked -p rcommander --test i18n_keys`: 5 passed.
- Focused strict Clippy `-p rc-runtime -p rcommander --lib --tests -- -D warnings`: clean.
