# Native Windows VM verification — HF.3–HF.5, llama.cpp, Bootstrap, AB.1

## Follow-up 2026-12-24 (portability, strict Clippy, release)

- All 10 earlier `rc-runtime` lib failures were test/platform portability, not
  product logic: local_service fixtures now install platform-suffixed `.exe`
  program names, workspace proposals strip the Windows `\\?\` verbatim prefix
  from displayed paths, and the deny-set test passes a canonical path as its
  contract requires.
- Windows VM reruns after the fixes:
  - `cargo test --locked -p rc-runtime --lib`: **522 passed, 0 failed, 2 ignored**
    (commit `b6996fb`), including llama.cpp lifecycle tests that apply on
    Windows and all new bootstrap run/agent tests.
  - `cargo clippy --locked --workspace --all-targets -- -D warnings`: **clean**
    at commit `251ad14`; fixed Windows-only warnings in `rc-core` (drive/home
    return forms, unused `mounted_now`, executable bool), `rc-network` (boxed
    TLS `Wire` variant), `rc-runtime` (Unix-only test module gate),
    `rc-agent`/`rc-huggingface` test fixture warnings, and the desktop
    Unix-only llama test module.
  - `cargo build --locked --release -p rcommander`: **success** at commit
    `251ad14`.
- `browser_chrome` tests run and return early when Chrome is not installed on
  the VM; no live Chrome launch is claimed there (real Chrome tests are on the
  Linux host, Chrome 159).

## Initial verification on commit 9eb1c4a

Environment: `SLAVEK-WIN11` (192.168.1.27), Windows 11, Rust 1.100.1 MSVC,
worktree `C:\Users\vmware\RCommander-hf` at commit `9eb1c4a` (includes all new
code through the Windows path-canonicalization test fix), vcpkg OpenSSL
3.5.10 x64-windows-static-md, shared target cache.

## Results

- `cargo build --locked --release -p rcommander` — **success** (5m58s); the only
  warning was a dead-code warning for the Linux `/proc/cpuinfo` feature parser on
  non-Linux, fixed in the following commit (`1a6ea86`).
- `cargo test --locked -p rcommander --lib model::hf_` — **33 passed, 0 failed**.
  This covers HF transport concurrency/retry/redirect, browser fencing/storage,
  download queue + shared budget + restart recovery, register/benchmark, scenario
  search→prompt, bootstrap wizard. The two failures found on the first Windows
  run were test-only path comparisons (`\\?\` verbatim prefix and `/` vs `\`);
  product paths were canonical and correct. Both were fixed to compare
  canonicalized paths and re-run green.
- `cargo test --locked -p rcommander --test i18n_keys` — **5 passed, 0 failed**.
- New `rc-runtime` modules on Windows:
  - `llama_cpp` — 2/0 (package manifest/digest/licence and device parsing + CPU/GPU
    args; Unix fake-process lifecycle tests are `cfg(unix)` and skipped here).
  - `bootstrap` — 4/0 (including real read-only Windows inventory collection).
  - `maintenance` — 2/0 (platform-neutral safe target tests).
  - `agent_browser` — 3/0 (offline fixture, stale revision, block/redirect,
    takeover fencing, reobserve, isolation).
- Full `cargo test -p rc-runtime --lib` on Windows: 502 passed, 10 failed, 2
  ignored. The 10 failures are pre-existing, outside the new modules:
  `local_service` tests expect `strata`/`ollama` programs installed on the host,
  and `native::workspace`/`native::developer` tests compare non-canonicalized
  Windows paths. None involve the new llama.cpp/bootstrap/maintenance/AB code.

## Not verified on Windows

- Live `llama-server.exe` launch/stream (no Windows llama.cpp binary was built or
  downloaded; Unix fake-server process tests are skipped).
- Real GUI click-through; headless model-level scenario and release compile only.
- A live browser backend (AB.1 is offline-fixture only on both platforms).
