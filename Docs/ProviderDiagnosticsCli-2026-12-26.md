# Provider diagnostics and command-line access (2026-12-26)

Headless diagnostics live in `crates/rcommander/src/diagnostics_cli.rs` and are
exposed through the existing `rcommander` binary (same settings/profile as the
desktop app; no window is opened):

```text
rcommander providers list [--json]
rcommander providers inspect <id> [--json]
rcommander providers test <id> [--json] [--allow-remote]
rcommander providers diagnose <id> [--json] [--allow-remote]
rcommander models list [--json]
rcommander resources status [--json]
```

- HTTP connections are queried only through the existing adapter/transport;
  process-based LocalMaxxer uses its native IPC and never attempts an HTTP
  connection.
- Read-only diagnostics never download models, run inference or read secret
  values. A non-loopback HTTP connection requires an explicit `--allow-remote`
  before even a read-only model listing; otherwise it is refused.
- Exit codes: `0` success, `1` command/provider failure, `2` usage error.
- `providers diagnose` additionally reads loaded state, context capacity and
  per-model size/listed metadata where the adapter provides it. For LocalMaxxer
  the output notes that it is a native text provider without native tool calling.
- `resources status` uses the shared resource coordinator overview.

Verified on Windows with the built debug binary:

- `rcommander resources status --json` returned logical CPUs `32`, measured RAM
  available/total, `vram_source: memory.unavailable` with its reason, zero
  reservations.
- `providers list/inspect/test/diagnose` and `models list` are implemented and
  compile clean; an isolated-profile test configuration is recommended for any
  owner run because diagnostics read the real settings file.
- The GUI Settings/Providers views do not yet embed the same diagnostic report or
  a sanitized export button; that UI integration is remaining work.
