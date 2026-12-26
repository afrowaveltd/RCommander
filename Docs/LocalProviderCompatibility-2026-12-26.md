# Local inference provider compatibility matrix (2026-12-26)

This is a classification of the current RCommander build, not a promise of
support. "Compatible by configuration" exists only where a shipped adapter's
protocol checks can actually succeed; a product that merely speaks a similar
API is not listed as supported until it has been verified.

| Engine / server | Classification today | Evidence / gap |
| --- | --- | --- |
| **Ollama** local | Existing native support (`ProviderKind::Ollama`) | Native API, model listing/pull/remove/update and discovery implemented and tested. |
| **Ollama Cloud** | Existing native support (`ProviderKind::OllamaCloud`) | Native protocol, stored credential, separate connection kind. |
| **Strata** engine | Existing native support (`ProviderKind::Strata`) | OpenAI-compatible Chat Completions + engine `/health`/`/props`; live verified on the owner's Windows install (`qwen3.8-flash-next-coder-iq1_m`, 262,144 context, tools/thinking, streaming). |
| **Strata desktop host** | Compatible with additional configuration (`ProviderKind::Strata`) | Host `/v1` fallback added; `/v1/models` shape fixture-tested. Host exposes no `/props`: RCommander tool calling/reasoning stay unconfirmed and tool requests are refused in host mode. Live host call with running desktop app pending. |
| **llama.cpp server** | Existing native support (`ProviderKind::LlamaCpp`) | Supervised local server, `/v1/chat/completions` + `/v1/models`; model lifecycle owned by runtime binding. |
| **LocalMaxxer** | Native adapter implemented, **not yet wired to ProviderKind/UI** | `rc_llm::LocalMaxxerProvider` over `lmx-engine` 0.2.0 framed stdio IPC; 14 mock tests + live handshake/probe/generation verified. No HTTP API exists. Settings/dispatch selection and benchmark DB remain. |
| **DeepSeek API** | Existing native support (`ProviderKind::DeepSeek`) | Dedicated hosted adapter, balance and credentials. |
| **LM Studio** | Compatible with additional configuration (needs generic OpenAI-compatible connection kind) | Its local server exposes documented OpenAI-compatible `/v1/models` and `/v1/chat/completions`. RCommander has no generic `openai-compatible` connection kind yet; `StrataProvider` requires Strata identity, and `LlamaCppProvider` is bound to the supervised llama.cpp lifecycle. Not locally verified. |
| **LocalAI** | Compatible with additional configuration (same gap) | OpenAI-compatible endpoints documented upstream; not verified locally. |
| **KoboldCpp** | Compatible with additional configuration (same gap) | Provides an OpenAI-compatible `/v1` surface alongside its native API; not verified locally. |
| **Jan** | Compatible with additional configuration (same gap) | Local OpenAI-compatible server (`/v1`); not verified locally. |
| **vLLM** | Requires further investigation / generic compatible kind | OpenAI-compatible server; tool/vision/reasoning metadata varies by model and launch flags; not installed or verified locally. |
| **SGLang** | Requires further investigation / generic compatible kind | OpenAI-compatible server; not installed or verified locally. |
| **TabbyAPI** | Requires further investigation / generic compatible kind | OpenAI-compatible server; not installed or verified locally. |

No presets with invented endpoints were added. Local discovery must stay
limited to owner-approved installation locations, known configuration records
and explicitly selected services; no port scanning.

## Recommended next slice (Priority 4)

1. Add one generic OpenAI-compatible provider kind (or make `ProviderKind`
   presets map to an explicitly editable `base_url` and model id) that reads
   `/v1/models`, performs plain and streaming chat, reports unknown capabilities
   honestly, and preserves the existing approval/credential/proxy broker.
2. Only then add editable presets (LM Studio, LocalAI, KoboldCpp, Jan, vLLM,
   SGLang, TabbyAPI) with verified upstream defaults and capability notes.
3. Wire `ProviderKind::LocalMaxxer` to the new IPC adapter (executable path from
   owner-reviewed startup config, no HTTP base URL) and expose unload/probe in
   the local service view.
