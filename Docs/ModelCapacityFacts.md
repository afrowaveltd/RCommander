# Model capacity facts and their evidence

This file records **what a provider itself documents** about model capacity, and where the statement
came from, so a recommendation can cite evidence instead of a number somebody remembered. It is the
recording half of STAB.5; the mechanism that reads provider metadata is the existing
`rc_core::generation::GenerationCapabilities` / `ContextCapacity` contract, which is where a reading
is turned into a working limit, and it is not duplicated here.

## How to read an entry

Every entry states four things, because a capacity number without them is not a fact:

* **Unit and scope.** Whether the figure counts input only, input *and* output, or output alone. A
  window that counts both is not an input allowance; a build that treats it as one overstates itself
  by the whole output reserve.
* **Source and date.** The exact documented page, and the day it was read here. Providers change
  their metadata; a figure without a date cannot be re-checked.
* **How the build reads it.** The code path that consumes it, so a claim about behaviour is traceable
  to behaviour and not only to prose.
* **Confidence.** *Documented* means the provider states it in official documentation. *Reported*
  means it arrives over the provider's own API for the exact model. *Unknown* means this build has no
  evidence and must say so rather than fall back to a guess presented as capacity.

## DeepSeek — `GET /models`

Read on 2026-12-10 from [Lists Models](https://api-docs.deepseek.com/api/list-models/) (English
documentation; the page also exists in Chinese).

* `context_window` — *"The total token capacity of the context window, counting both input and
  output tokens."* This is the fact that makes the build's convention correct: every budget reserves
  the output allowance *inside* the window rather than adding it beside one. Confidence: documented,
  and reported per model by the endpoint.
* `max_output_tokens` — *"The maximum number of output tokens the server allows in a single
  response, i.e. the maximum accepted value of `max_tokens`."* Output scope, not a context figure.
  Confidence: documented, and reported per model.
* `effort.supported_levels` — the levels accepted by `reasoning_effort` when thinking mode is
  enabled, **in the provider's recommended display order**, and explicitly excluding `none`, which
  *"turns thinking mode off"*. Confidence: documented, and reported per model.
* `effort.default_level` — the level the server uses when the request does not specify one,
  *"Always one of `supported_levels`"*. Confidence: documented, and reported per model.

The documented example lists `context_window: 1048576` and `max_output_tokens: 393216` for
`DeepSeek-V4.1-Flash` and `DeepSeek-V4-Pro`. Those are the *example's* numbers for the models it
lists; they are not a rule for any other model, and this build does not hard-code them — it reads
what the endpoint reports for the model actually in use.

**Read by.** `rc_llm::deepseek::parse_generation` (`context_window`, `max_output_tokens`) and
`reasoning_support` (the `effort` object), surfaced through `GenerationCapabilities`. Two limits are
deliberately *not* derived: the display order is not treated as an effort ranking, so no
`lowest_effort` is invented from it, and a `default_level` outside the model's own list is dropped
rather than offered.

## Ollama — `/api/show`, `/api/ps`

Read on 2026-12-10 from [Show model details](https://docs.ollama.com/api-reference/show-model-details),
[Running models](https://docs.ollama.com/api/ps), [Context length](https://docs.ollama.com/context-length)
and [Modelfile parameters](https://docs.ollama.com/modelfile).

* `model_info.<architecture>.context_length` — the architecture's trained maximum (the documented
  example shows `gemma4.context_length: 131072`). Confidence: documented, and reported for local
  weights.
* `parameters` includes `num_ctx`, the runtime context allocation. Confidence: documented for local
  models; the cloud service does not expose a runner allocation to a client.
* `/api/ps` describes models currently loaded, including their allocation. Confidence: documented,
  and only meaningful for weights this machine holds.

**Read by.** The Ollama adapters, which require `/api/show` to establish local weights before using
a runner allocation, so a cloud alias never inherits a local runner's number. Ollama documents the
maximum context as the cloud default; that is not an exact figure for an unidentified alias, and this
build reports the alias's effective capacity as unknown rather than borrowing the local number.

## What this file deliberately does not contain

* **No figure without a documented source.** Where a provider publishes only prose ("the maximum
  context"), the entry stays unknown here.
* **No model-family assumptions.** A number documented for one model of a family is not applied to
  its siblings, because the endpoints report per model and that is the only reliable granularity.
* **No pricing or quota derived from capacity.** Those are separate facts with separate owners
  (`capacity.rs` for quota readings, the billing view for money).
* **No owner settings.** Recommended working contexts are recommendations; the owner's choice is
  stored, respected and never overwritten by an updated recommendation.
