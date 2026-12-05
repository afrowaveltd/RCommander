# Goose provider infrastructure: reuse investigation (2026-12-05)

This is the evidence behind Phase 39.1's reuse decision. It records what was actually
inspected, what the upstream really contains at a pinned revision, what could be reused,
what could not, and why. Nothing here is a claim that RCommander is *compatible* with
Goose; compatibility is only ever what a test proves.

## What was inspected, and how

Upstream repository: <https://github.com/aaif-goose/goose>.

| Fact | Value | How it was obtained |
| --- | --- | --- |
| Pinned revision | `fa09753f35bfbfc42686c79b2f7e59268ceb9e56` | `GET /repos/aaif-goose/goose/commits/main` on 2026-12-05 |
| Revision description | `chore(release): bump version to 1.62.0 (minor) (#13929)`, committed 2026-12-04 | same |
| Repository licence | Apache-2.0 (`LICENSE` is the unmodified Apache License 2.0 text) | `GET /repos/aaif-goose/goose` reports `license.spdx_id = "Apache-2.0"`; `LICENSE` was read |
| Root `NOTICE` | **None.** The repository root holds `LICENSE` and no `NOTICE` file. | root directory listing |
| Attribution line | `authors = ["AAIF <ai-oss-tools@block.xyz>"]` in the workspace manifest | `GET /crates/../Cargo.toml` |
| Workspace `rust-version` | `1.95.0` | same |

**The paths named in the assignment no longer exist.** At this revision the relevant crates
are `crates/oi-kit-providers` and `crates/oi-kit-provider-types`, not
`crates/goose-providers` and `crates/goose-provider-types`. The rename is commit
`6e2a515` (2026-11-19), *"chore: rename GDK to oi-kit (Open Intelligence Kit) (#13447)"*;
the last commit that touches the old `crates/goose-providers` path is that same commit.
This is exactly the failure mode the plan warns about — a documentation- or
task-description-based assumption that no longer matches the tree — and it is why the
investigation was done against the tree rather than the description.

## What the crates contain

`oi-kit-provider-types` (v0.1.0-alpha.16) is the contract crate: conversation types,
model and context-limit descriptors, errors, retry policy, thinking/reasoning formats,
permissions, image and document payloads, canonical provider metadata.

`oi-kit-providers` (v0.1.0-alpha.16) is the implementation crate, and its own README
lists what it ships:

- **Native providers:** `anthropic`, `openai`, `openai_compatible`, `google`,
  `databricks` (plus `databricks_v2`, `databricks_auth`), `azure_foundry`,
  `snowflake`, `ollama`, `local_inference`.
- **Shared plumbing:** `api_client` (HTTP with auth and retries), `http_status`,
  re-exported `retry`, `cache_semantics`, `thinking` and `formats`.
- **Declarative providers:** `src/declarative/definitions/*.json` — 58 JSON files at this
  revision, including `deepseek.json`, `ollama_cloud.json`, `mistral.json`,
  `lmstudio.json`, `groq.json`, `together.json`, `cerebras.json`, `perplexity.json`,
  `venice.json`, `zhipu.json` and `vercel_ai_gateway.json`. The README states the intent
  directly: *"Most OpenAI-compatible services don't need Rust code — they're a JSON file
  in `src/declarative/definitions/`."*
- **Runtime declarative API:** `deserialize_provider_config` / `from_json`,
  `load_custom_providers(dir)`, `fixed_provider_configs`.

## Dependency requirements, actually

`oi-kit-providers` asks for: `tokio` 1.48, `reqwest` 0.13.2, `rmcp` 3.9.0, `async-trait`
0.1.89, `futures` 0.3.32, `async-stream`, `tokio-stream`, `tokio-util`, `uuid`, `base64`,
`include_dir`, `serde`, `serde_json`, `url`, `urlencoding`, `chrono`, `tracing`, and
optionally `reqwest-websocket`, `pem`, `pkcs8`, `sec1`.

`oi-kit-provider-types` adds `zstd` 0.14.3, `once_cell`, `regex`, `strum`,
`unicode-normalization`, `thiserror`, `anyhow` — and also `rmcp` and `tokio`.

So the smallest thing that pulls in a provider also pulls in an async runtime, an HTTP
client and the Model Context Protocol SDK.

## Why the crate itself was not adopted

RCommander's inference path is synchronous by design and its transport is owned in one
place:

- `rc-llm::Provider` is a plain blocking trait; `rc-network` is the single owner of the
  scoped HTTP transport, proxy resolution and native TLS. `rc-llm` depends on `rc-network`
  and on nothing else that speaks HTTP.
- `oi-kit-providers` brings its own `reqwest`-based `api_client`. Adopting it would put a
  second, independent HTTP stack inside the application, one that does not consult
  `rc-network`'s proxy resolution, scope or TLS policy, and that reaches the network on its
  own schedule.

For a provider library that is a correctness problem, not a taste preference. The
assignment's acceptance criteria (B5) require an imported provider to respect RCommander's
proxy configuration, credential isolation, network and disclosure authorization and
cancellation *through the existing machinery*. A transport that bypasses that machinery
fails those criteria by construction, regardless of how good the provider code is.

The async requirement compounds it: `rc-llm` has no `tokio` runtime, and introducing one
solely to host provider adapters would put a second concurrency model under the GUI's
synchronous worker threads.

Applying the plan's preference order honestly:

| Preference | Verdict for `oi-kit-providers` | Reason |
| --- | --- | --- |
| 1. Direct reuse of a suitable library | **Not appropriate** | Async + its own HTTP client; would bypass `rc-network`'s proxy, scope and TLS ownership, which B5 explicitly forbids |
| 2. Thin adapter around reusable components | **Not appropriate for the transport** | The adapter would have to re-implement the transport anyway to route through `rc-network`, leaving the dependency paying for nothing |
| 3. Selective reuse of provider implementations | **Yes — the declarative definitions** | The definitions are *data*: engine, base URL, environment variables, model list. Data has no transport and no runtime, so it can be consumed by a synchronous adapter that uses `rc-network` |
| 4. Independent implementation where reuse is impractical | **Yes — the Rust adapter** | One synchronous adapter behind the existing `rc-llm::Provider` contract, reading the declarative definition format |

The reuse therefore happens where it is genuinely useful and safe: **the declarative
provider definition format and its data**, not the crate.

## The declarative definition format

Read from `crates/oi-kit-providers/src/declarative.rs` and the definition files at the
pinned revision. `DeclarativeProviderConfig`:

| Field | Meaning |
| --- | --- |
| `name` | Stable identifier used as the connection id |
| `engine` | `openai` (alias `openai_compatible`), `ollama` (alias `ollama_compatible`), `anthropic` (alias `anthropic_compatible`) |
| `display_name`, `description` | What the owner sees |
| `api_key_env` | Environment variable holding the credential |
| `base_url` | Endpoint, which may interpolate `env_vars` (for example `${LMSTUDIO_HOST}/v1/chat/completions`) |
| `env_vars[]` | `{name, required, secret, primary, description, default}` |
| `models[]` | `{name, context_limit, input_token_cost, output_token_cost, currency, supports_cache_control}` |
| `dynamic_models` | `Some(false)` with a static list means no `/v1/models` call; `true` or absent means try the API and fall back on 404 |
| `headers`, `timeout_seconds`, `requires_auth`, `supports_streaming`, `preserves_thinking`, `skip_canonical_filtering` | Transport behaviour |
| `setup` | `{category, setup_method, group, docs_url, field_overrides}` — onboarding metadata |
| `auth` | An alternative to `api_key_env` that runs a command; **RCommander will not adopt this** (see below) |

Only three engines exist. Anything else is a parse error upstream, and it would be a parse
error here too — a definition naming an unknown engine is refused rather than guessed.

Three examples that matter for the priority order in the assignment:

- `deepseek.json` — `engine: openai`, `base_url: https://api.deepseek.com`, three models
  (`deepseek-flash`, `deepseek-v4-pro`, `deepseek-reasoner`), all costs `null`. The nulls
  are the point: upstream does not state prices here, so neither may RCommander.
- `ollama_cloud.json` — `engine: openai`, `base_url: https://ollama.com/v1/chat/completions`,
  `dynamic_models: true`, no static models. Cloud-hosted, and therefore a **remote**
  destination for disclosure purposes despite the name.
- `lmstudio.json` — `requires_auth: false`, `env_vars` defaulting the host to
  `http://localhost:1234`, `dynamic_models: true`. A local service that must not be
  confused with a cloud one.

## What will **not** be adopted, and why

- **`auth` (command-based credential fetch).** Upstream may run a command to obtain or
  refresh a credential. RCommander resolves credentials through the existing secret store
  and never through a spawned command, so this field is refused rather than implemented.
- **`api_key_env` as the credential source.** An environment variable is fine as a
  *hint* for an identifier, but the value itself comes from the existing secure credential
  store. Reading a secret out of the process environment would put it in every child
  process and in every crash dump.
- **`rmcp` and anything MCP-shaped.** MCP is a separate capability with its own broker and
  trust model; a provider library is not allowed to grow a second one.
- **`oi-kit-local-inference`.** On-device inference with CUDA/Vulkan/MLX bindings is a
  different concern (Phase 39.4/E/F territory) and Ollama remains the local reference.
- **The Goose application, its agent orchestration and its unrelated dependencies.** Never
  in scope.

## Licensing and provenance obligations

| Component | Licence | Obligation if reused |
| --- | --- | --- |
| `aaif-goose/goose` repository | Apache-2.0 | Reproduce the licence; state changes; retain attribution; no `NOTICE` file exists to copy |
| The declarative definition *format* | Apache-2.0 | A format is not copyrightable, but the field names, defaults and semantics came from reading upstream, so the source is credited |
| The declarative definition *data* (58 JSON files) | Apache-2.0 | If any file is copied verbatim, its licence text and the modification notice are carried, in `Docs/ThirdPartyNotices.md` |
| `oi-kit-providers`, `oi-kit-provider-types` crates | Apache-2.0 | **Not imported as code**, so no notice is due for the crate itself |

RCommander's own code stays MIT. Apache-2.0 and MIT are compatible in the direction that
matters here — Apache-2.0 code may be included in an MIT-licensed distribution provided the
Apache-2.0 notice and modification statements are preserved, which the acknowledgement
section already planned in `ImplementationPlan.md` (PCX.7) requires anyway.

**Decision recorded for the imported data:** rather than copying upstream's 58 definition
files wholesale, RCommander will define the providers it actually supports, using the
upstream file as *evidence* for the public endpoint and model names. A definition shipped
here is RCommander's own statement about a service, maintained and verified by this project,
written in a format compatible with the upstream one. Anything copied verbatim gets an
entry in `Docs/ThirdPartyNotices.md`. That keeps the obligation honest and small, and avoids
shipping claims about thirty services nobody here has ever tested.

**Honest limitation:** `crates.io` metadata could not be queried from this environment (the
API returned 403), so this document makes **no claim** about whether `oi-kit-providers` is
published there. The investigation is based on the pinned Git revision, and any future
dependency would be pinned to that revision rather than to a floating version.

## What this means for the next step

The technically appropriate path is now unambiguous, and it is not "add a dependency":

1. A **synchronous declarative provider adapter** in `rc-llm`, behind the existing
   `Provider` trait, whose transport is `rc-network`. It reads the definition format above,
   refuses an unknown engine, refuses `auth` and `api_key_env` as credential sources, and
   treats `dynamic_models` exactly as upstream documents it.
2. **First definitions:** native DeepSeek (`https://api.deepseek.com`, engine `openai`),
   Ollama local (engine `ollama`, existing native adapter preserved unchanged — it is not
   replaced merely to standardise it), Ollama Cloud (engine `openai`, marked **remote**), and
   OpenAI-compatible endpoints including OpenRouter, Mistral and LM Studio. Anthropic- and
   Gemini-compatible engines follow, and each one is verified against the service before it
   is claimed.
3. A provider **connection kind** for each, because a definition with no connection and no
   credential identity is dead code — the same prerequisite that blocked the DeepSeek
   balance adapter in the Phase 25.11 A1 investigation.

This is deliberately *not* implemented in this increment: the plan requires the reuse
decision to be recorded and reviewed before the code that depends on it, and a provider
adapter that has never spoken to its service would be exactly the "nominally supported but
nonfunctional" outcome the assignment forbids.
