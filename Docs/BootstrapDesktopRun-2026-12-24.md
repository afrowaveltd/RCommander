# First-run desktop execution, opt-in real model suite and visual observation foundations (2026-12-24)

## P1 — Desktop wiring of `BootstrapRunBackend`

- `rcommander::model::bootstrap_backend::DesktopBootstrapBackend` implements the
  executor boundary with real services on a worker thread:
  - runtime discovery (`RC_LLAMA_SERVER`, `PATH`, `~/.unsloth/llama.cpp/build/bin/llama-server`) and bounded `probe_llama_cpp`;
  - Hub `model_info` through the shared `EgressBroker` (`BrokerHubTransport`), variant selection by reviewed file name / quantization, explicit refusal of multi-file variants, private models without login and unknown size;
  - storage selection: existing library under the chosen mount with enough free space, otherwise an explicitly approved `bootstrap` library at `<mount>/rc-models` (attached + descriptor initialized + saved);
  - download through the existing receipt/staging/verification/publication pipeline (`download_receipt` + `BrokerDownloadTransport::for_receipt`, trusted download origins, token kept only at Hugging Face host);
  - GGUF header inspection, isolated binding store registration, supervised `LlamaServer` launch with context/threads/CPU-or-auto GPU, real prompt with reported tokens/first-token/tokens-per-second, unload/drop cleanup;
  - rollback unloads, marks only the created binding removed, removes only a file this run created, and updates the library descriptor; pre-existing files are kept.
- Desktop bridge in `model/hf_bootstrap.rs` + `ui/bootstrap_view.rs`: after plan
  approval a "Run approved setup" button starts/resumes on a background thread
  with progress, Cancel, Resume, CPU fallback offer, alternate storage choice,
  Rollback, persisted journal (`bootstrap-run.json`) reloaded after restart with
  backend hydration, and on completion records verification, attaches the local
  catalogue profile and opens the chat panel. EN/CS/AR keys added in both trees.
- Honest gaps: installing a verified distributable runtime package still requires
  the bounded maintenance helper, which is not implemented; without an existing
  `llama-server` the run reports `NeedsRuntimeHelper`/missing runtime without
  changing the host. Multi-file sharded starter models and chat routing to the
  narrow Bootstrap Agent prompt are not wired yet.

## P2 — Opt-in real GGUF integration suite

`crates/rcommander/tests/real_model_opt_in.rs` is `#[ignore]` by default and
requires `RC_ALLOW_MODEL_DOWNLOAD=1`, `RC_REAL_MODEL_REPO`,
`RC_REAL_MODEL_FILE`, `RC_REAL_MODEL_LICENSE`; optional `RC_REAL_MODEL_COMMIT`,
`RC_REAL_MODEL_TOKEN`, `RC_REAL_LLAMA_SERVER`, `RC_REAL_GPU=1`. It verifies
public status, license, Hub commit, digest presence, downloads into an isolated
temp profile/library, checks the GGUF header, writes an isolated binding, runs
real CPU streaming inference with reported tokens, cancellation, unload + port
release + reload, and optionally real GPU inference (only claims verified GPU
after a completion returns tokens). No default test downloads a model; the
opt-in suite compiles and has not been executed because the owner has not
approved a specific model download yet.

## P4 — Visual observation foundations (MolmoWeb-compatible)

`rc-runtime::visual`: `ViewportScreenshot` metadata (PNG base64, pixel size,
DPR, zoom, scroll, revision), `VisualObservation` bundle (DOM, typed elements,
accessibility nodes, screenshot), `choose_observation_mode` from verified model
capabilities, `model_point_to_page` mapping normalized 0..1000 model coordinates
through DPR/zoom/scroll, freshness rejection for stale screenshots before action,
`estimate_image_tokens` (patch grid) and `measure_visual_context` through
`ContextBudgetService`, and `RecordingVisualProvider` for deterministic scenarios.
Tests: visual 3/0. Chrome screenshot capture and point-click CDP command are not
yet wired into `browser_chrome`; accessibility extraction is also next.

## P3 / P5 status

- Agent Browser: real isolated Chrome backend exists with proxy-unaware loopback
  containment; production public-web egress via approved proxy, visible/headed
  mode, Task Board UI, live page/action overview and credential separation remain
  open.
- RC Cube: architecture and shortcut audit documented; no Cube state model or UI
  is implemented yet (fullscreen/focus and window restoration also not started).
