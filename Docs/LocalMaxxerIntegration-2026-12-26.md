# LocalMaxxer production integration (2026-12-26)

## User flow verified with the real installed engine

1. Add a **LocalMaxxer** connection in **Settings → Models**. The connection has no
   HTTP URL: its endpoint is the owner-approved engine executable
   (`C:/Program Files/LocalMaxxer/resources/engine/lmx-engine.exe` by default on
   this Windows machine) and an optional models directory
   (`%LOCALAPPDATA%/LocalMaxxer/models`). **Detect engine** performs a bounded
   handshake/probe and shows `LocalMaxxer 0.2.0 (protocol 1)`, the GPU and the
   downloaded models; it never loads a model or starts the independent desktop app.
2. **Discover** lists downloaded models through `lmx-engine`. Native LocalMaxxer
   models are recorded as local/free with the engine's default 32,768-token working
   context prefilled (owner can change it in the model's context setting).
3. Select the model in the ordinary chat selector (`activate_and_select_model`
   enables the model/connection and pins the routed binding). Send Czech, English,
   Unicode, Markdown or multiline text; responses stream, usage settles in the quota
   ledger and cancellation works through the existing chat stop action.
4. Closing RCommander saves the connection (kind, executable, models directory) and
   discovered model settings; no secret material or HTTP URL is synthesized.

## Wiring and lifecycle

- `ProviderKind::LocalMaxxer` (`localmaxxer`, aliases `lmx`, `local-maxxer`):
  native process provider, local by construction (`Locality::OnDevice`,
  `LocalitySource::NativeExecutable`), model discovery only, no credential needed.
- `ProviderConnection` stores `executable` and `models_dir` separately from
  `base_url` (`base_url` stays empty). `endpoint_identity()` returns the executable
  path; URL normalization is skipped for this kind. Existing HTTP connections keep
  their previous configuration and credential slots.
- `LlmBackend::provider_for_connection` / `provider(resolved)` build the shared
  `LocalMaxxerProvider`. One RCommander-owned engine is reused per
  `(executable, models_dir)` runtime configuration; different model directories do
  not share. Independently running LocalMaxxer applications are never attached to,
  signalled or terminated. RCommander shutdown cancels an in-flight generation and
  closes only its own child processes.
- Privacy checks recognise native providers (`provider_endpoint_is_local`) instead
  of misclassifying an executable path as a remote URL. Private conversations,
  clipboard drafts and workspace reading therefore work with LocalMaxxer.
- Model details are honest: `completion` only, `local_weights=true`, native tool
  calling is not advertised and tool definitions/history are refused without
  sending anything to the engine. Provider-owned desktop/agent/research/video tools
  are never enabled (`agent` is never sent).
- Discovery/UI/capabilities: settings row displays executable/models directory and
  provider view shows the executable as the endpoint. The engine version, protocol,
  hardware and models are shown by Detect; model context is shown by discovery.
  Automatic startup/idle unload controls are not exposed because the engine has no
  stable per-connection setting for them in this slice; process ownership is clean
  and shutdown is explicit. Browse buttons are not present; paths are prefilled by
  detection and can be edited manually.

## Verification evidence

- `cargo test --locked -p rc-llm --lib localmaxxer`: 15 passed (14 mock IPC tests +
  shared-engine reuse/shutdown test).
- `cargo test --locked -p rc-core --lib providers::tests::localmaxxer` and
  `quota::tests`: pass; LocalMaxxer native identity/locality and durable
  settlement covered.
- `cargo test --locked -p rcommander --test localmaxxer_workflow -- --ignored --nocapture`:
  passed against the installed `lmx-engine 0.2.0` and `qwen4-35b-a3b` (Q8_0) on
  this workstation. Observed: detect summary `LocalMaxxer 0.2.0 (protocol 1) ·
  models: qwen4-35b-a3b · GPU: AMD Radeon RX 6600`; discovery `lmx:qwen4-35b-a3b`;
  first chat reply `LMX-CHAT-OK` (251 tokens charged, receipt
  `chat-31164-1-r1`); second turn `LMX-SECOND`; long generation cancelled with
  `(stopped)` after `chat_stop`; settings round-trip preserved kind/executable,
  local flag and context 32,768. Test used an isolated temporary profile and
  stopped its owned engine afterwards.
- Not manually verified in the graphical window in this session; the flow is
  exercised through the same `Model`/UI-facing commands (`new_connection_of_kind`,
  `add_catalogue_connection`, `detect_localmaxxer`, `discover_models`,
  `activate_and_select_model`, `chat_send`, `chat_stop`) and the Settings widgets
  compile/are covered by the existing UI smoke suite. Owner manual confirmation
  remains recommended.
