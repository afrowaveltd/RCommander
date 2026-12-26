# LocalMaxxer native provider adapter (2026-12-26)

Upstream: [LocalMaxxer](https://github.com/LocalMaxxer/LocalMaxxer) (MIT,
LocalMaxxer contributors). RCommander integrates with the installed
`lmx-engine` as an external local process; no upstream source is copied.

## Investigated facts (upstream `main` + installed Windows 0.2.0)

- Installed engine: `C:/Program Files/LocalMaxxer/resources/engine/lmx-engine.exe`,
  `lmx-engine 0.2.0 (protocol 1)`.
- No documented HTTP API. The supported integration surface is framed JSON IPC on
  stdin/stdout: four-byte little-endian length, UTF-8 JSON object, 16 MiB maximum
  frame (`engine/src/ipc.rs`). Diagnostics go to stderr.
- Startup sends an automatic `hello` without the catalogue. An explicit
  `{"type":"hello","id":...}` returns `downloaded` and `model_state`.
- `load` (`model`, optional `context`, `variant`, `turbo`), `generate`
  (`id`, `model`, `messages`, `max_tokens`), `cancel` (`id`), `unload`, `probe`,
  `shutdown` are available. Generation emits `gen_start`, `tokens`
  (`text`, `think`), `done` (`cancelled`, `stats`) and `error`.
- Generation sampling in 0.2.0 comes from `effort` (`off` default); the IPC
  request has no temperature/top-p fields. The adapter therefore does not claim
  those controls and leaves `reasoning` `Unknown`.
- LocalMaxxer's own `agent` tools (desktop control/video/research) are **never**
  enabled by RCommander. The adapter sends only plain messages, refuses
  RCommander tool requests/history explicitly, and keeps RCommander's
  permissions, tools, approval flow and browser workspaces authoritative.
- Models live in LocalMaxxer's store (`%LOCALAPPDATA%/LocalMaxxer/models` on
  Windows); the engine receives it through `LMX_MODELS` when not already set.
  RCommander never downloads models or terminates an externally started app.

## Implemented (`crates/rc-llm/src/localmaxxer.rs`)

- `LocalMaxxerProvider` implementing the shared `Provider` trait:
  explicit executable path, optional models directory, engine ownership,
  handshake/version check, model listing and details (`local_weights=true`),
  `load`, streaming/non-streaming text generation, reasoning-field separation,
  usage/cached-token reporting, cancellation (sends `cancel`, drains the terminal
  frame, drops the engine if it does not answer to prevent stale events),
  timeout, engine crash reporting (with bounded stderr tail), `unload_model`,
  `probe_hardware`, `shutdown`, and `Drop` cleanup of only its own child.
- Frame writer/reader enforced to 16 MiB, rejecting truncated, oversized,
  non-UTF-8, malformed-JSON and non-object frames; partial reads are handled.
- 14 deterministic mock-IPC unit tests: round-trip/limits, missing executable,
  wrong identity/protocol, discovery locality and capability honesty, plain
  generation with Czech/multiline/reasoning/usage, tool refusal without side
  effects, load failure, crash, cancellation, successive ids + stale-frame
  rejection, unload/shutdown, hardware probe.
- Opt-in live checks in `crates/rc-llm/tests/localmaxxer_live.rs` (ignored).

## Verified on the owner's workstation

- Live handshake/discovery/probe: engine 0.2.0, model `qwen4-35b-a3b`,
  Ryzen 9 5950X (16C/32T), RX 6600 8 GB Vulkan, 128 GB RAM.
- Live bounded generation with the already installed `qwen4-35b-a3b` (Q8_0):
  `LMX-OK`, 31 prompt tokens, 4 answer tokens, total test 10.1 s including model
  load; process shut down cleanly. No model was downloaded.
- `cargo test -p rc-llm --lib localmaxxer` 14 passed; clippy `-D warnings` clean.

## Not yet wired

`ProviderKind::LocalMaxxer`, settings/connection UI, dispatch selection and
local-service lifecycle are not yet connected. The adapter is exported
(`rc_llm::LocalMaxxerProvider`) but an ordinary user cannot select it from the
desktop UI until that wiring lands. Benchmark measurements are not yet recorded
in a performance database.
