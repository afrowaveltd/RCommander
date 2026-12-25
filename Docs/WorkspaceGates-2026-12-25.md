# Local workspace gates and resource measurements (2026-12-25)

Tested revision: `96d4208` on `main` (working tree clean except the owner's
untracked `package-lock.json`, intentionally untouched). Host: Linux
6.12.122+deb13-amd64 x86_64, rustc/cargo 1.97.1. Cargo memory limits:
`CARGO_BUILD_JOBS=2 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
CARGO_PROFILE_DEV_CODEGEN_UNITS=16`. Isolated `RCOMMANDER_CONFIG_DIR` used for
test runs. Gates were run sequentially, never stacked.

| Gate | Command | Result | Duration | Peak used RAM | Peak swap used |
| --- | --- | --- | --- | --- | --- |
| Formatting | `cargo fmt --all --check` | exit 0 | — | — | — |
| Strict Clippy all targets | `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 | 23 s | ~9.1 GiB | 3.72 GiB |
| Workspace tests | `cargo test --locked --workspace` | exit 0 | 276 s | 10.63 GiB | 3.72 GiB |
| All targets | `cargo test --locked --workspace --all-targets` | exit 0 | 25 s | 8.48 GiB | 3.72 GiB |
| Release workspace build | `cargo build --locked --workspace --release` | exit 0 | 215 s | 10.27 GiB | 3.72 GiB |

Counts (summed programmatically from every `test result:` line):

- `cargo test --locked --workspace`: 74 binaries/sections, **4377 passed,
  0 failed, 51 ignored**.
- `cargo test --locked --workspace --all-targets`: 60 binaries, **4354 passed,
  0 failed, 51 ignored**.

Ignored tests are intentional opt-in/live/helper cases: 30 live provider/Strata
tests, 9 other live/opt-in (real model transcript, real GGUF opt-in, isolated
first-AI acceptance x2, SSH host-key live x2, `serve` helper, `render_snapshots`,
and the opt-in Chrome/UI cases), 5 process helper/kill tests, 4 live SFTP/SSH
tests and 3 installed-engine/app-server tests. The manually executed opt-in
tests in this pass were:

- `real_model_opt_in` (approved SmolLM2 Q8_0, no download): passed; 24 tokens,
  117 ms TTFT, 455 ms, ~52.7 tok/s, RSS ~502 MiB, qualification 3/5.
- `first_ai_acceptance::clean_profile...` and `::unavailable_model_disk...`:
  both passed (details in `Docs/FirstAiAcceptance-2026-12-25.md`).

Resource context: peak used RAM stayed at ~10–11 GiB with ~99–102 GiB free;
swap stayed flat at its pre-existing 3.7 GiB used. No simultaneous builds or
test suites were run. The earlier 96 GB report was not reproduced under this
measurement; no runaway cargo/rustc/llama-server process remained after gates
(checked with `pgrep`/`free`).

## Native Windows status

The configured Windows VM `192.168.1.27` (SLAVEK-WIN11) was unreachable during
this pass: ICMP got 0 replies, TCP/22 failed with no route, and no `vmware-vmx`
process was visible. Native Windows build/test/GUI acceptance therefore remains
**open/blocked**, not passed. Hosted Windows CI jobs on the latest pushed commit
are tracked separately in `ImplementationStatus.md`/`DevelopmentHandoff.md`.
