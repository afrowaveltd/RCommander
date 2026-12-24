# llama.cpp local runtime integration

Owner direction, 2026-12-24. Priority 2.

## Headless runtime (`rc-runtime::llama_cpp`)

- **Verified runtime package**: `RuntimePackage` / `RuntimePackageSpec`,
  `build_runtime_package` and `verify_runtime_package` hash every shipped file
  (size + SHA-256), require a pinned runtime version, target OS/architecture,
  backend, executable, MIT licence identifier, upstream URL and non-empty notice
  files. Unsafe relative paths, missing files, missing/empty notices and
  tampered bytes are typed `PackageInvalid` errors; manifests never contain
  absolute paths. Licence and notice material lives in
  `packaging/llama-runtime/` (`LICENSE`, `THIRD_PARTY_NOTICES.md`, `README.md`).
- **Capability probe**: `probe_llama_cpp(program, timeout)` runs bounded
  `--version` and `--list-devices` and parses actual reported devices
  (`Vulkan0`, `CUDA0`, `ROCm0`, `Metal` …). CPU fallback is always reported
  when the binary runs; GPU backends are never inferred from file names.
- **CPU fallback and GPU selection**: `GpuSelection::{CpuOnly, Auto, Device}`,
  `select_gpu`; `llama_server_args` references the model in place (`-m <gguf>`),
  adds `--mmproj`, `--ctx-size`, `--threads`, `--alias`, `--parallel`,
  `--no-webui`, and uses `-ngl 0 --device none` for CPU or `-ngl 99 --device
  <reported id>` for a selected GPU.
- **Lifecycle**: `LlamaServer::launch` spawns a private loopback-only
  `llama-server` on an ephemeral port, redirects logs to a local file, waits for
  `/health` with bounded timeout and cancellation, kills the child on failure or
  cancel, and `unload()` stops it and releases memory. It prepends the executable
  directory to `LD_LIBRARY_PATH` (Linux) / `PATH` (Windows) so a redistributable
  package with libraries next to the binary works without system changes.
  GPU acceleration is claimed (`used_gpu`) only when the engine log mentions the
  selected device id; otherwise `gpu_requested` is recorded and CPU fallback is
  reported.
- **Streaming, cancellation, telemetry**: `LlamaEndpoint::chat_stream` speaks
  `/v1/chat/completions` over the shared bounded HTTP client with SSE parsing,
  per-chunk callbacks, `StreamControl` cancellation, and returns text, prompt
  and answer token counts, first-token latency, total time and cancellation flag.

## Provider and catalogue integration

- New `ProviderKind::LlamaCpp` (`llama-cpp`) with `serves_local_inference`,
  exact model-id matching, `ModelManagement { discover: true, … }` and default
  loopback URL. `rc-llm::LlamaCppProvider` lists `/v1/models`, streams
  Chat Completions, supports the reviewed/brokered path and is constructed by
  the dispatcher. `ServiceClass::LlamaCppLocal` disables compression like other
  local services.
- Desktop `model/hf_llama.rs`: local preferences (`hf_llama.json`: program path,
  context window, CPU/auto GPU), background capability probe, background load
  and prompt workers, streaming text, cancellation, telemetry (first token,
  total, tokens/s, token counts, backend, context), bounded 3-sample performance
  probe stored on the binding, safe unload, identity fencing and visible
  catalogue wiring: loading adds/updates an enabled `llama-cpp-local`
  connection + local `ModelProfile`; unloading disables both. Missing library,
  non-GGUF file and failed start produce typed localized errors.
- Desktop UI `ui/hf_llama_view.rs` inside the registration panel: program path,
  context, GPU opt-in, runtime probe/version/reported devices, CPU fallback
  notice, per-binding Load/Unload, prompt/stream/cancel, telemetry line,
  performance probe and last-probe speed. EN/CS/AR strings in both locale trees.

## Verification

- `cargo test --locked -p rc-runtime --lib llama_cpp`: **4/0** — package
  manifest/licence/tamper tests, device parsing + CPU/GPU args, controlled fake
  server lifecycle with token streaming/telemetry/unload, early-exit typed error.
- `cargo test --locked -p rcommander --lib model::hf_llama`: **2/0** — CPU
  fallback loads the GGUF directly from the library (no copy), persists context,
  streams a reply, records telemetry and a 3-sample probe, wires and disables the
  catalogue; Auto mode requests Vulkan and claims it only after the run log
  confirms `Vulkan0`.
- `cargo test --locked -p rcommander --lib model::hf_`: **34/0**; `i18n_keys`: **5/0**.
- `cargo clippy --locked -p rc-runtime --all-targets -- -D warnings` and
  `rcommander --lib --tests` and `rc-llm --all-targets`: clean.
- **Live Linux probe** of the locally built CPU llama.cpp binary
  (`~/.unsloth/llama.cpp/build/bin/llama-server`, `RC_LLAMA_SERVER=… cargo test
  -p rc-runtime --test llama_cpp_live`): `version=1 (ba360ef)`, `devices=[]`,
  CPU fallback selected successfully. This build has no GPU backend, so live
  Vulkan/CUDA acceleration was not executed; GPU paths are tested with a
  controlled fake server and the exact device/args logic.

## Deliberately not done / unverified

- No real model inference was run in this session (no large download; local
  build has no bundled model). Streaming inference was exercised against the
  controlled fake server, and the real binary was probed live.
- A real redistributed package binary is not committed; manifest assembly and
  verification are tested with controlled packages and the notice files are
  present.
- Windows runtime build/launch is not verified yet (Linux only live probe).
- BA.1 bootstrap bundling (small setup model and bundled CPU runtime inside RC)
  is the next step, not claimed here.
