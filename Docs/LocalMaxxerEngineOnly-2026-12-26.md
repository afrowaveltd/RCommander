# LocalMaxxer as the first reference provider module (engine-only option)

**PROV.5 · Owner direction · 26 December 2026 · Planned (existing integration preserved)**

Upstream project: <https://github.com/LocalMaxxer/LocalMaxxer> (engine is a standalone Rust
program; the desktop application is a separate Electron app). Attribution stays visible in the
UI and third-party records; no upstream code is vendored here.

## What already works (preserved, verified earlier)

See [LocalMaxxerIntegration-2026-12-26](LocalMaxxerIntegration-2026-12-26.md) and
`crates/rc-llm/src/localmaxxer.rs`:

- RCommander launches `lmx-engine` directly as a supervised child over framed stdin/stdout
  JSON (protocol 1). It never attaches to, signals or terminates an independently running
  LocalMaxxer application.
- Connection kind `ProviderKind::LocalMaxxer` stores `executable` and `models_dir` separately
  from `base_url`; locality is `OnDevice` by native executable identity; no credential is
  required.
- Implemented engine messages in the adapter today: `hello` (version/protocol/engine identity),
  `probe`/`probe_result` (GPU/hardware + models summary), `load`, `unload`, `model_state`,
  `generate`, `gen_start`, `tokens`, `done`, `cancel`, `error`, `shutdown`. Discovery reuses an
  owned engine without loading a model; chat streaming, cancellation and quota settlement work;
  native tool calling is not advertised and provider desktop/agent tools are never enabled.
- Existing tests: `rc-llm` localmaxxer 15 mock IPC tests; live opt-in workflow against the
  installed engine (see doc). Not re-run in this session to avoid disturbing an external
  LocalMaxxer process/model.

## Two installation scenarios (target)

### A. Existing installation (must stay first-class)

1. Detect the installed engine passively (file existence only during inspection; a bounded
   `hello` probe only on an explicit action) — `default_localmaxxer_executable()` already
   proposes the standard paths and `LOCALMAXXER_ENGINE`.
2. Detect or let the owner select the existing models directory
   (`default_localmaxxer_models_dir()`, `LMX_MODELS`); never create a second copy.
3. Discover existing models and variants through the engine; reuse the existing files; do not
   download duplicates.
4. Respect independently owned applications and processes: never adopt, stop or reconfigure a
   LocalMaxxer desktop app the owner launched.

### B. Engine-only installation (planned, not implemented)

Investigate and document a supported path to install or build **only** the engine and its
runtime dependencies:

- Verify upstream licence, build requirements (Rust toolchain, platform libraries), release
  packaging and hashes at a pinned upstream revision.
- Package integrity and provenance recorded before installation; keep upstream attribution.
- Do not require Electron or Node.js for normal RCommander inference.
- Do not remove or modify an existing LocalMaxxer installation; offer engine-only as a separate
  approved action with a reviewed plan.
- Model-specific licences are shown before downloading any model.

## Capabilities to verify upstream before claiming

The following observations are hypotheses until checked against the selected upstream revision
(`engine/src/main.rs`, `ipc.rs`, `runtime.rs`, `catalog.rs`, `gmodel.rs`, `tuner.rs`,
`app/src/main/main.ts`, `downloads.ts`). They are **not implemented or claimed** yet:

- Engine version/protocol (already reported by `hello`).
- Model discovery and variants/quantization selection (discovery exists; variant switching and
  quantization selection are not exposed in the adapter yet).
- Effective context, turbo mode and maximum-speed mode — **turbo and maximum speed are
  different features**; turbo may need a separate drafter model; actual loaded variant and
  active turbo state must be verified from the engine rather than assumed.
- CPU threads, idle unload (`idle_unload_secs`), config messages, memory reporting.
- Hardware probe (probe exists), RAM/VRAM reporting, benchmarking.
- Model loading/unloading (exists) and reasoning effort/limits where the engine actually
  supports them.
- Optional speech recognition, speech synthesis and image generation through the engine only
  if verified present and explicitly enabled by the owner.
- Model downloads currently live partly in the Electron desktop app; RCommander must only claim
  download/install operations after implementing and testing them itself.
- Expert usage statistics may be written alongside model files by upstream; RCommander must not
  read/merge them without an explicit purpose and owner visibility.

Do not assume arbitrary GGUF files are accepted by the engine; verify catalog rules.

## Hard boundaries

- Never enable LocalMaxxer's independent desktop-control, filesystem, browser or autonomous
  agent tools. RCommander remains authoritative for agent actions and permissions.
- Never start a competing heavy inference engine blindly; reuse resource admission and the
  existing shared-engine pool (`rc_llm::localmaxxer::shared_provider`).
- All management operations are contributed through the provider operation catalogue
  ([ProviderCapabilityArchitecture](ProviderCapabilityArchitecture-2026-12-26.md)) so the core
  does not add per-vendor branches.

## First objective

A working, independently extensible LocalMaxxer management integration: existing installation
reuse and passive/declared capabilities first; engine-only installation only after upstream
licence/build/model-format verification and a reviewed installation plan.
