# Rust toolchain alignment — measured minimum supported versions

Status: **implemented** (manifest correction) on top of `c340ef2`.
Scope: declared `rust-version` values only. No dependency was downgraded,
no feature was removed and no source change was needed.

## What was wrong

The workspace declared `rust-version = "1.88"` in `[workspace.package]`, and every
crate inherited it. That value was not true for the whole workspace:

| Crate | Declared before | Actual requirement | Why |
| --- | --- | --- | --- |
| `rcommander` | 1.88 | **1.95** | `egui`/`eframe`/`epaint`/`emath`/`ecolor` 0.37 declare 1.95; `egui-winit`, `egui_glow`, `egui-wgpu`, `kittest` 0.5 likewise |
| `rc-archive` | 1.93 | 1.93 | `sevenz-rust2` 0.25.0 declares 1.93 (also `zip` 9.8.2 → 1.89) |
| `rc-viewer` | 1.88 | **1.89** | `zip` 9.8.2 declares 1.89 (added 2026-12-11 to read Word containers) |
| `rc-network`, `rc-runtime`, `rc-llm`, `rc-agent`, `rc-core`, `rc-remote`, `rc-git`, `rc-help`, `rc-i18n` | 1.88 | 1.88 or lower | `icu_*` 1.88 for `rc-git`; `hashbrown` 0.17.2 → 1.85 and `getrandom` 0.4.3 → 1.85 for `rc-core`/`rc-help`/`rc-i18n` |

So the manifest understated the requirement for the application and the archive
crate. A user on 1.88 would hit a confusing dependency error instead of a clear
"this needs 1.95" message.

## How it was measured

The declared minimum of every locked dependency was read from the crates.io
index (`rust_version` per released version), then intersected with
`cargo metadata`'s dependency graph for each workspace member. That produces a
per-crate closure maximum instead of guessing from the top-level manifest.

Reproduce:

```sh
cargo metadata --locked --format-version 1 > /tmp/meta.json
# Then take the largest `rust_version` over each member's dependency closure.
```

Measured maxima (dependency closure, workspace members excluded):

```text
  1.85   rc-core, rc-i18n, rc-help          (hashbrown 0.17.2, getrandom 0.4.3)
  1.88   rc-git                             (icu_provider 2.4.0)
  1.88   rc-network, rc-runtime, rc-llm     (icu_*, …, via rc-core)
  1.88   rc-agent, rc-remote, rc-viewer
  1.93   rc-archive                         (sevenz-rust2 0.25.0)
  1.95   rcommander                         (egui-winit 0.37.0)
```

## What was changed

1. `[workspace.package] rust-version` is now **1.95**: the honest value for the
   application, so a too-old toolchain gets a clear error instead of a dependency
   failure deep inside a build.
2. Every GUI-free library crate states its **own** explicit minimum instead of
   inheriting the application's:
   - `rc-core`, `rc-help`, `rc-i18n`, `rc-network`, `rc-runtime`, `rc-llm`,
     `rc-agent`, `rc-remote`, `rc-viewer`, `rc-git` → `1.88`
   - `rc-archive` → `1.93`
   - `rcommander` keeps `rust-version.workspace = true`.
3. Nothing else changed: no dependency version, no feature flag, no source.

### 2026-12-11 — `rc-viewer` moves to 1.89

Reading a `.docx` means reading a ZIP container of XML members, and this build
does that with the two libraries already in the lock rather than a second
parser: `zip` 9.8.2 (through `rc-archive`) and `quick-xml` 0.41.0 (through the
application crate). `quick-xml` declares 1.79; **`zip` declares 1.89**, which
is above what `rc-viewer` claimed.

`rc-viewer`'s manifest now says `rust-version = "1.89"` and its dependency list
carries the two crates. Nothing else in the workspace moved: the application
crate already required 1.95, `rc-archive` already required 1.93, and no other
crate gained a dependency. Measured from the extracted crate manifests under
`~/.cargo/registry/src/` on 2026-12-11, not from documentation.

The alternative — a separate `rc-office` crate keeping `rc-viewer` at 1.88 —
was rejected because it would split the document contract's extractors across
two crates for one MSRV step. See
[OfficeExtractionDesign-2026-12-11.md](OfficeExtractionDesign-2026-12-11.md).

Rationale for keeping the library crates at 1.88 rather than the measured 1.85:
1.88 is the value the previous collaborator verified, edition 2024 already floors
the whole workspace at 1.85, and a 1.88 declaration is a promise that has been
checked here. Lowering `rc-core`/`rc-i18n`/`rc-help` to 1.85 is technically
available (measured), but it is not claimed until a 1.85 verification run exists;
the manifests would then need to be re-checked for their own tests too.

## Verification actually run

```sh
# Library crates on the declared minimum toolchain:
rustup toolchain install 1.88.0
cargo +1.88.0 check --locked \
  -p rc-core -p rc-network -p rc-llm -p rc-agent -p rc-runtime \
  -p rc-help -p rc-i18n -p rc-remote -p rc-viewer -p rc-git
# → Finished dev profile. No warnings, no errors.

# The archive crate refuses 1.88, exactly as declared:
cargo +1.88.0 check --locked -p rc-archive
# → error: package `rc-archive@0.1.0` requires rustc 1.93
#          package `sevenz-rust2@0.25.0` requires rustc 1.93
#          package `zip@9.8.2` requires rustc 1.89

# Stable toolchain (1.97.1) still builds and lints the whole workspace:
cargo build --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
```

Hosted CI installs `stable` (`dtolnay/rust-toolchain@stable` and
`rustup toolchain install stable`), so the raised declaration does not change any
workflow, and no CI file needed editing.

## Recommendation

- Keep the workspace value at the application's real requirement. A workspace-wide
  `rust-version` is a statement about the workspace, and the GUI sets the ceiling.
- Keep the per-crate declarations for the reusable crates: they are what makes
  `rc-network`, `rc-runtime`, `rc-agent` and friends usable from an older
  toolchain by a different consumer (the future TUI, a CLI or an embedder).
- If a lower application MSRV is ever required, the correct move is a deliberate
  `egui`/`eframe` downgrade with its own evaluation, not a manifest edit.
  `rc-archive`'s 1.93 depends on `sevenz-rust2`; a downgrade there would need a
  feature-parity check for 7z support.
- Re-run the measurement after any dependency update; the closure maxima move
  silently otherwise.
