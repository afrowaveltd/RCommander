# llama.cpp runtime distribution and bundling

RCommander accepts a llama.cpp runtime package only when its full manifest and
manifest digest appear in the separately shipped trusted catalog
(`crates/rc-runtime/trusted-runtimes.json`, compiled into the app). The
`.rc-runtime-package.json` file inside a package directory is untrusted input
and by itself is never sufficient for installation.

## Packaging a release build

Build llama.cpp upstream for each supported OS/arch/backend, then run:

```sh
python3 scripts/package-llama-runtime.py \
  --source /path/to/llama.cpp/build/bin \
  --license-file /path/to/llama.cpp/LICENSE \
  --notice /path/to/THIRD_PARTY_NOTICES.md \
  --version <runtime-version> \
  --backend cpu \
  --spdx MIT \
  --upstream-url https://github.com/ggml-org/llama.cpp \
  --source-url https://github.com/ggml-org/llama.cpp/releases/download/... \
  --source-revision <commit> \
  --out dist/llama-runtime \
  --catalog crates/rc-runtime/trusted-runtimes.json \
  --bundle-root dist/runtimes/llama.cpp
```

The script copies the executable, its shared libraries and the licence/notice
files, computes every file digest and the canonical manifest digest, writes the
package directory, and prints the trusted-catalog entry. Review the catalog diff
and commit it with the release; never accept a catalog entry generated from an
unreviewed binary. The catalog is the independent trust anchor, not the
manifest shipped next to the files.

## Bundling with RCommander

Packages passed to `--bundle-root` are laid out as
`runtimes/llama.cpp/<package-id>/`. Place that directory next to the
RCommander executable in the distributed archive. On first setup
`DesktopBootstrapBackend` scans `runtimes/llama.cpp/` next to the executable,
selects the recommended trusted package for the host OS, architecture and
detected GPU vendors (CUDA/Vulkan/ROCm/Metal, CPU fallback), and installs it
into the per-user store `<config_dir>/runtimes/llama.cpp/`.

For local acceptance or packaging checks, an independently produced trusted
catalog file can be supplied with `RC_RUNTIME_TRUST_CATALOG=/path/to/catalog.json`.
The catalog file must live outside the package directory.

## Installed layout and lifecycle

- `<config_dir>/runtimes/llama.cpp/versions/<id>/` — verified files, notices
  and `.rc-runtime-package.json`.
- `<config_dir>/runtimes/llama.cpp/runtime-pointer.json` — active version and
  rollback target.
- Installing a new version keeps the previous installed version; rollback
  verifies the previous version before switching; inactive versions can be
  removed from the runtime manager after confirmation. The active version is
  never removed directly.
- Every install is user-space, verified before and after copying, and runs
  through the bounded maintenance helper with an approved single-use request.

The tracked catalog is empty. The [Windows first AI test workflow](../../.github/workflows/windows-first-ai.yml)
stages two pinned archives and generates the catalog in the build workspace
before compiling the test executable. See the [acceptance checklist](../../Docs/WindowsFirstAiPortable-2026-12-25.md).
Ordinary builds do not download these archives.
