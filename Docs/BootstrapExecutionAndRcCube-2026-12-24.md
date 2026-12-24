# Bootstrap plan execution (BA.4–BA.10) and planned RC Cube / Token Family docs

## Implemented headless engine (`rc-runtime::bootstrap_run`)

- `BootstrapRunBackend` boundary: runtime check, bounded-helper install request,
  model resolve, storage target, cancellable download, register, load, prompt,
  unload, rollback. The engine itself performs no side effects.
- Durable `BootstrapRun` journal (versioned JSON, atomic save, load, clear) with
  steps Runtime → Model → Storage → Download → Register → Load → Verify → Done
  (or RolledBack), events and failure state; resume re-enters the persisted step.
- Simple/Advanced `effective_config`: simple follows the reviewed proposal;
  advanced bounds backend (`auto`/`cpu`/`gpu`), threads (1..available),
  context (512..=model window) and storage mount.
- Exact reviewed size + 10% + 512 MiB headroom is checked against the chosen
  storage before any download; insufficient/missing storage returns
  `NeedsStorageChoice` and the caller can apply another mount.
- Missing runtime produces a validated `MaintenanceRequest` bound to owner,
  machine, target and expiry; `install_runtime` is called only through the
  helper boundary. If the helper is unavailable the outcome is
  `NeedsRuntimeHelper` with the request persisted; resume after install.
- Cancelled download leaves the run at Download; reloading the journal resumes
  from the backend's partial state (fixture proves partial bytes survive).
- Acceleration failure at load or a GPU request that silently returns CPU
  prompts is detected and produces `AccelerationFallback` with a CPU suggestion;
  `apply_cpu_fallback` sets advanced CPU and resumes at Load. Startup log
  evidence is never treated as verified inference (see llama.cpp change).
- Rollback calls the backend to unload, remove the binding/profile/files this
  run created, and keeps pre-existing library files; the report is stored in
  the journal and handoff/verification are cleared.
- On success the handoff profile names qualification `bootstrap.local-ai-setup`,
  allowed tasks (inspect, recommend, setup, verify, tune, repair), system prompt
  key and model alias.

## Narrow first agent (`rc-runtime::bootstrap_agent`)

`BootstrapAgentProfile::from_handoff` carries the scope-limited system prompt:
only local AI setup/verify/tune/repair, tool facts only, never privileged
changes directly, refusal outside qualification, no web/code/general assistant
work, and web/model-card instructions are untrusted. `classify_request` is a
deterministic pre-check for the no-model wizard and tests; it never grants
authority. `OUT_OF_SCOPE_REPLY` states that nothing was changed.

## Verification

- `cargo test --locked -p rc-runtime --lib bootstrap_run`: **6/0** — full simple
  run + journal roundtrip/handoff; advanced bounds/refusals; helper request and
  resume; exact-size storage check before download + storage change; cancelled
  download resume after restart; GPU load/probe fallback + rollback keeps old
  files.
- `cargo test --locked -p rc-runtime --lib bootstrap_agent`: **2/0** — narrow
  prompt/refusal; intent classifier in/out of scope.
- Clippy `-D warnings` clean for rc-runtime; EN/CS/AR not touched by this slice.

## Deliberately not done

- No real desktop backend is wired yet to `BootstrapRunBackend`: automatic
  execution from the RC window with the real Hub review/download, packaged
  llama.cpp helper installer, registration and chat handoff is the next step.
  The executor, persistence, rollback and fallback semantics are implemented and
  fixture-verified; a production backend must not fake missing prerequisites.
- No privileged install was executed and no real model was downloaded.
- RC Cube, adaptive graphics and Token Family visualization are architecture
  documents only (`Docs/RCCubeAndAdaptiveGraphics-2026-12-24.md`,
  `Docs/TokenFamilyVisualization-2026-12-24.md`), added to the plan.
