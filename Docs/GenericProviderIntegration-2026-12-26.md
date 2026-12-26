# Generic Provider Integration — OpenAI-compatible Chat Completions

Date: 2026-12-26
Status: implemented and fixture-verified on Windows; no live provider was contacted.

This document is the detailed reference for the generic provider milestone (PROV.1).
Authoritative status stays concise in [ImplementationStatus.md](../ImplementationStatus.md);
this page records architecture, examples, compatibility evidence, troubleshooting and
known limitations.

## 1. Architecture

One protocol implementation serves every OpenAI-compatible Chat Completions server.
A provider definition, a bundled preset, or a direct owner-entered connection only
supplies configuration; none of them recompiles RCommander.

| Layer | Owner | Responsibility |
| --- | --- | --- |
| Protocol adapter | `rc-llm/src/openai_compatible.rs` (`OpenAiCompatibleProvider`) | `GET /v1/models` (optional), `POST /v1/chat/completions`, SSE streaming and non-streaming fallback, optional `Authorization: Bearer`, error mapping, usage and context parsing |
| Provider kind | `rc-core/src/providers.rs` (`ProviderKind::OpenAiCompatible`) | Stable `openai-compatible` id, connection validation, locality and credential rule, model-id matching |
| Connection configuration | `ProviderConnection` in `rc-core/src/providers.rs` | Existing identity/endpoint/account fields plus optional `display_name`, `definition_id`, `requires_auth`, `supports_streaming`, `dynamic_models`, `timeout_seconds`, `generation_timeout_seconds`, `manual_models`; all optional and defaulted so old `providers.toml`/`settings.toml` files still load |
| Provider definition | Existing `rc-core/src/provider_definition.rs` (Goose-compatible JSON) | Parse/validate definitions; `Engine::OpenAi` maps to `OpenAiCompatible`; `ProviderDefinitionCatalog::load_in` discovers bundled presets and profile definitions; `definition_plugin_id` integrates the existing disabled-plugin switch |
| Discovery / routing / UI | `rcommander/src/model/routing.rs`, `ui/dialogs.rs` | Discover/list/merge models, test connection, add manual model, select and route through ordinary chat paths |
| Dispatch / accounting / privacy | Existing `rc-runtime/src/dispatch.rs`, `rc-core/src/quota.rs`, `rc-network` | Existing quota ledger, reservation and settlement; `connection.needs_credential()` per connection; reviewed egress path unchanged; credentials bound to kind + connection id + endpoint |

### Separation preserved

- **Protocol implementation**: one Rust adapter, `OpenAiCompatibleProvider`.
- **Provider definition**: data-only JSON files in `providers/` (bundled) or
  `<profile>/providers/` (owner-installed). Later directories override a bundled
  definition with the same id. Malformed files appear as catalog problems and never
  remove working definitions or connections.
- **Connection instance**: a `ProviderConnection` row; two instances of the same
  definition have distinct ids, endpoints, accounts and credential slots.
- **Optional management extension**: not required for ordinary compatible chat. A
  provider-specific plugin (`ProviderPluginCatalog`) is unrelated to inference.
- **Model identity**: catalogue model id (`<connection>:<model id>`) is the routing
  and accounting identity; the server-reported `model` alias is accepted by the generic
  adapter without replacing the requested identity.

### Definition discovery and disabling

- Bundled presets: repository data directory `providers/*.json`.
- Owner-installed definitions: `<profile>/providers/*.json` (install after the
  binary is built; no rebuild or restart of the binary is needed for the catalog to
  see the file).
- A definition can be disabled without editing it by adding
  `provider-definition:<id>` to the existing settings `plugins.disabled` list.
  Existing connections keep working when their definition is removed, disabled or
  incompatible; the UI warns and never substitutes another provider or endpoint.
- A definition grants no permissions: it cannot execute code, contact providers by
  itself, read credentials or spend quota. `api_key_env`/`headers`/auth commands stay
  refused by the existing definition parser; secrets live in the existing encrypted
  credential store and are entered/stored through the owner UI.

### Privacy, credentials and accounting

- A loopback generic endpoint is **not** assumed on-device inference: a localhost
  service may forward to a cloud model. `OpenAiCompatible` stays out of the
  `is_local_kind` list; the existing owner egress decision (`allow_remote_models` or
  reviewed remote access) applies. Locality can be declared by the owner with the
  existing locality override.
- Bearer tokens are sent only to a loopback endpoint or `https://`; redirects are
  refused by the shared HTTP transport so an `Authorization` header cannot follow a
  redirect. Provider error text never includes the key.
- The existing `QuotaLedger`/`Dispatcher` is reused unchanged: provider-reported usage
  is charged once; omitted usage settles the conservative reservation and sets
  `usage_missing` on the receipt; interrupted streams are settled honestly.
- Unknown pricing is not converted to free inference: owner-entered prices remain
  owner data; nothing invents a price or balance.

## 2. Supported protocol and honest capability matrix

Implemented and fixture-tested for `OpenAiCompatible`:

| Capability | State | Notes |
| --- | --- | --- |
| Base URL normalisation (`host`, `/v1`, `/v1/chat/completions`) | Supported, fixture-tested | `openai_compatible::api_base` |
| `GET /models` discovery | Supported, fixture-tested | 404/405/501 with static/manual models falls back to those ids; without any model id it returns an actionable "no model discovery" message |
| Static / manual model identifiers | Supported, fixture-tested | Definition `models` or owner `manual_models`; merged with dynamic listing; manual add creates a catalogue model |
| Non-streaming Chat Completions | Supported, fixture-tested | Used when connection streaming is switched off (also reviewed plain path) |
| Streaming Chat Completions (SSE) | Supported, fixture-tested | Requests `stream_options.include_usage` on the direct path; retries once without it when a server rejects 400/422 mentioning `stream_options` |
| Cancellation | Supported, fixture-tested | Shared `StreamControl` aborts the socket; ledger charges the reservation with `usage_missing` when no final usage arrived |
| Unicode / multiline content | Supported, fixture-tested | Fixture returns Czech text and a newline; streamed and non-streamed |
| Token usage | Conditional | Provider-reported when present; otherwise reservation settlement with `usage_missing`. Reviewed generic requests omit `stream_options` to avoid breaking servers that reject it, so reviewed turns may be marked estimated |
| Context capacity | Conditional | Only explicit listing fields (`context_length`, `max_model_len`) are recorded; none is fabricated |
| Generation limits | Supported | `max_tokens` from the existing request builder; `max_output_tokens == Some(0)` and runtime-context overrides are refused rather than guessed |
| Model selection / routing / session restoration | Supported, fixture-tested | Ordinary `activate_and_select_model`, routing, settings save/load and credential store unlock |
| Timeouts | Supported | Per-connection `timeout_seconds` and `generation_timeout_seconds`, falling back to adapter defaults |
| Tools, reasoning controls, images, embeddings, structured output, model load/unload, context resizing | Not claimed | Explicitly refused or declared unsupported/unknown in `provider_operations::builtin::openai_compatible()` |

## 3. Configuration examples

### Owner settings (`settings.toml`, `[agent.model_catalog]`)

```toml
[[agent.model_catalog.connections]]
id = "fixture-generic"
kind = "openai-compatible"
base_url = "http://127.0.0.1:1234/v1"
display_name = "LM Studio"
definition_id = "lm-studio"
requires_auth = false
supports_streaming = true
dynamic_models = true
timeout_seconds = 120
generation_timeout_seconds = 600
manual_models = []
enabled = true
```

The same connection can be created with **Settings → Models and routing → Add
OpenAI-compatible** without any definition. Credentials are never written into this
file; they go through the existing wallet/key form.

### Connecting an unknown server through the GUI

1. Open **Settings → Models and routing** and scroll to **Generic OpenAI-compatible
   providers**.
2. Click **Add OpenAI-compatible**, set the base URL (for example
   `http://127.0.0.1:5000` or `http://127.0.0.1:5000/v1`), and optionally a name.
3. Open **Advanced** for timeout, streaming, discovery, auth requirement and manual
   model identifiers.
4. Store a key if required, then click **Test connection** (lists models without
   changing the catalogue) and **Discover**.
5. Enable a discovered model (or type a model id and click **Add model**), then select
   it in the chat model picker.

### Declarative definition example (`providers/localai.json` shape)

```json
{
  "name": "localai",
  "engine": "openai",
  "display_name": "LocalAI",
  "description": "LocalAI's OpenAI-compatible API (default port 8080). Fixture-tested protocol shape; not live-verified in this build.",
  "base_url": "http://127.0.0.1:8080/v1",
  "requires_auth": false,
  "supports_streaming": true,
  "dynamic_models": true,
  "timeout_seconds": 120,
  "setup": {"docs_url": "https://localai.io"}
}
```

Install by copying the JSON into `<profile>/providers/<name>.json`; it becomes
selectable under **Add from definition** without rebuilding RCommander. A static
definition can declare `models: [{"name": "my-model", "context_limit": 8192}]` with
`dynamic_models: false`; its ids are usable without `/v1/models`.

## 4. Bundled presets and compatibility evidence

Bundled presets are documentation-informed defaults, **fixture-tested protocol
shapes only; none is live-verified in this build**:

| Preset | Engine | Default base URL | Auth | Notes / unverified assumptions |
| --- | --- | --- | --- | --- |
| LM Studio | openai | `http://127.0.0.1:1234/v1` | optional | default port from upstream docs; usage field timing not live-checked |
| LocalAI | openai | `http://127.0.0.1:8080/v1` | optional | some installs require a key; optional auth configured per connection |
| Jan | openai | `http://127.0.0.1:1337/v1` | optional | local API server must be enabled in Jan settings |
| vLLM | openai | `http://127.0.0.1:8000/v1` | optional | served model aliases vary; `/v1/models` is the source of truth |
| SGLang | openai | `http://127.0.0.1:30000/v1` | optional | port/version differences possible |
| llama.cpp server | openai | `http://127.0.0.1:8080/v1` | optional | ports vary by build (older 8080, newer may use 9931) |
| TabbyAPI | openai | `http://127.0.0.1:5000/v1` | required by default | api_key can be disabled at startup |
| KoboldCpp | openai | `http://127.0.0.1:5001/v1` | optional | older builds may lack `/v1/models`; enter model id manually |

Evidence levels used here:

- **Documented compatibility**: defaults/ports were checked against upstream
  documentation or source knowledge during implementation research.
- **Fixture-tested compatibility**: the deterministic in-process fixture server in
  `crates/rcommander/tests/generic_provider_acceptance.rs` exercises the protocol.
- **Live-tested compatibility**: none for these presets in this build.
- **Unsupported / unverified functionality**: tools, reasoning controls, images,
  embeddings, structured output, model load/unload, active-context resizing and
  provider balance APIs are not assumed from the "OpenAI-compatible" label.

## 5. Troubleshooting

| Symptom / message | Meaning and next step |
| --- | --- |
| "the server is not running or the address is unreachable" | Nothing listens at the base URL; start the server or fix host/port. |
| "this server does not support model discovery … enter a model identifier manually" | `/v1/models` returned 404/405/501 and no manual model is configured; add a model id under Manual model identifiers. |
| "the server rejected the credentials (HTTP 401/403)" | Stored key missing or wrong; open the wallet/key row for this connection. The key is never echoed in the message. |
| "the model or chat endpoint was not found (HTTP 404)" | Base URL points to the wrong path/API root, or the model id is unavailable on the server. |
| "incompatible OpenAI-compatible response: …" | The server answered, but not with a Chat Completions JSON/SSE shape; check it is the OpenAI-compatible endpoint and not a UI/health page. |
| "the server rate-limited the request (HTTP 429)" | Existing dispatch records a rate-limit notice and waits per scope; retry later. |
| "tool calling / reasoning controls have not been verified …" | This generic adapter refuses unverified features instead of forwarding them blindly. |
| "redirected" | The server redirected a credentialed request and the shared transport refused to follow it. |
| "remote" egress refusal | Enable the owner egress switch or use the reviewed remote flow; loopback generic endpoints still count as unknown locality. |
| Definition problem listed in UI/CLI | The file failed parsing or uses an unsupported engine (`anthropic`); other definitions and existing connections are unaffected. |

CLI inspection (isolated profile only):

```sh
RCOMMANDER_CONFIG_DIR=<temp-profile> target/release/rcommander.exe providers definitions --json
```

## 6. Testing instructions

Targeted automated checks (deterministic, isolated temporary profiles, no live
services, no paid calls):

```sh
cargo test --locked -p rc-llm openai_compatible
cargo test --locked -p rc-core provider_definition
cargo test --locked -p rcommander --test generic_provider_acceptance
cargo test --locked -p rcommander --test i18n_keys
cargo test --locked -p rcommander --test ui_smoke the_models_page_offers_generic
cargo test --locked -p rcommander --test provider_capability_plugin
cargo test --locked -p rcommander --test test_profile_isolation
```

The acceptance suite (`generic_provider_acceptance.rs`) runs an in-process HTTP
fixture on loopback and proves:

1. A definition file installed in the profile after the binary exists is discovered,
   creates two independent connections (different endpoints and keys), discovers
   models, records explicit context metadata, routes and selects a model, performs a
   real streamed chat through production transport, verifies usage/accounting, cancels
   a slow streaming request through the production dispatcher with honest settlement,
   saves and reloads settings and credentials, restores the connection, removes the
   definition without breaking the connection, disables/reinstalls it and recovers.
2. No provider-specific management plugin exists for the acceptance provider.
3. Static definitions (discovery disabled) list and use known model ids without
   calling `/v1/models`; malformed definitions, incompatible engines, missing auth,
   malformed JSON/SSE, 404/503 responses, missing usage, rejected `stream_options`,
   redirects and dead servers produce clear errors without leaking credentials.

Full milestone gates (recorded in `ImplementationStatus.md` and
`DevelopmentHandoff.md`): `cargo fmt --all --check`, workspace Clippy `-D warnings`,
`cargo test --locked --workspace --no-fail-fast`, release build, release CLI smoke on
an isolated profile, then hosted CI.

## 7. Known limitations and out-of-scope items

- No live verification against LM Studio, LocalAI, Jan, KoboldCpp, llama.cpp, vLLM,
  SGLang or TabbyAPI; compatibility with those servers rests on documented protocol
  shape plus fixture evidence. Do not read "fixture-tested" as live-tested.
- Reviewed remote generic turns omit `stream_options`, so a server that only sends a
  final usage chunk when asked will be accounted as `usage_missing` (conservative
  reservation) rather than fabricating exact tokens. Direct provider streaming asks
  for usage and retries without the option on explicit rejection.
- Tools, reasoning controls, multimodal input, embeddings, structured output, model
  management and context-window resizing are not implemented for the generic adapter.
- Context capacity is recorded only when a listing explicitly reports one; otherwise
  no context limit is invented.
- Loopback generic endpoints are not automatically classified local; owner egress
  consent (or a reviewed remote flow) is still required for chat/discovery.
- Presets are files in the repository `providers/` directory; a packaged installer
  must ship that directory alongside the binary (future packaging item).
- Full capability inspection UI, Setup Guide chapters beyond the existing contract,
  executable plugin workers, LocalMaxxer management, shared model storage migration,
  pricing/qualification infrastructure and documentation restructuring remain future
  milestones. The Setup Guide typed configuration registry still reads/writes the
  same `Settings` owner; the new connection fields are optional and defaulted, so
  existing guide steps and old settings stay compatible.
