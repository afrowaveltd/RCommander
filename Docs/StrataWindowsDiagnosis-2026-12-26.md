# Strata on Windows — diagnosis and repair (2026-12-26)

## Installed environment

- Strata desktop **0.2.44**; Strata control **0.1.94**; engine installed under
  `C:/Users/mukwano/AppData/Local/Strata/install`.
- Installed model: `qwen3.8-flash-next-coder-iq1_m` (model files on `F:`).
- RCommander connection configured by the owner:
  `http://127.0.0.1:47831/v1`.
- `47831` is the **Strata desktop host** (web UI + OpenAI-compatible proxy),
  not the inference engine. The engine is started by the desktop app on a
  per-launch port (the observed previous run used `18500`; the install launcher
  uses `8080`). Strata was not running when this investigation began.
- Strata's engine API is OpenAI-compatible Chat Completions (`/v1/models`,
  `/v1/chat/completions`), plus `/health`, `/props`; the desktop host serves
  `/api/health`, `/v1/models` and `/v1/chat/completions` but **not** `/health`
  or `/props`. The desktop host's `/v1` route uses the Strata Serving API key;
  the direct engine uses the per-launch key (our direct test launch had none).

## What was wrong

`StrataProvider` required the engine-only `/health` document (`service: strata`,
`status: ok`, `loaded: true`, `model`, `max_context`) before it would look at
`/v1/models`. Pointed at the owner's desktop host URL (`:47831/v1`), `/health`
returned 404, so discovery failed with a generic connection error before any
inference request was attempted. Engine and desktop both otherwise speak the
same compatible Chat Completions protocol.

## Correction

`crates/rc-llm/src/strata.rs` now:

- Probes `/health`; a 404/405 or a non-JSON success falls back to the desktop
  host's OpenAI-compatible `/v1/models`, while a JSON health response naming a
  different service is still refused (impostor test preserved).
- In host mode reads only `owned_by: "strata"` entries with
  `status.value: "loaded"`; derives context from `context_length` / `meta.n_ctx`
  (provider-reported) and keeps `tools=false`, `reasoning=Unknown` because the
  host provides no `/props` template evidence. Tool requests are refused without
  contacting the endpoint rather than silently claiming tool support.
- Keeps the direct-engine path (including `/props`, local-weight proof, tools
  and thinking evidence) unchanged and preferred.
- Lists all loaded host models (deduplicated) and matches an exact requested id
  for `exact`, `model_loaded` and `list_models`.
- Added regression test
  `strata_desktop_host_v1_surface_is_detected_without_engine_health_or_props`.

## Live verification (direct engine, port 8080, model already installed)

Started `serve/server.py --engine strata` with the owner's installed model;
no download, no paid inference. Result:

- `/health`: `strata`, loaded, `context=262144`, `images=true`, `api_key=false`.
- `StrataProvider` live test: `local_weights=true`, capabilities
  `completion`, `tools`, `thinking`; effective context 262,144 tokens;
  max generated 262,136.
- Non-streaming chat (`max_tokens=96`, `reasoning_effort=none`):
  content `STRATA-OK`, 60 prompt tokens, 39 answer tokens, 119 reasoning chars.
- Streaming chat with `include_usage`: content `STRATA-OK`, usage present
  (60/39), terminal event received.
- Engine was stopped after the test; no Strata process left running.

## Still unverified / limitations

- Real end-to-end call through the Strata **desktop host** (`:47831/v1`) with
  the desktop app running and its Serving API key was not performed (the app was
  closed during verification); host shape is covered by a deterministic fixture
  test. If RCommander reports 401 there, re-enter the Strata Serving API key for
  the connection (the wallet slot is bound to the exact endpoint).
- Live tool-call round trip through RCommander was not sent; `/props` confirmed
  tool template support.
- Visual/image request support is declared by Strata (`images=true`) but not
  exercised by a visual request.
- Desktop host dynamic port is why a manually copied URL becomes stale after a
  restart; using the direct engine endpoint (`strata status` / launcher port) is
  preferable for stable agent/tool use.
