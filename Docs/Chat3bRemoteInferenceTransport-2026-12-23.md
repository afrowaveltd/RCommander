# CHAT.3b / P1.3 — reviewed remote inference transport slice (2026-12-23)

First verified slice of the owner's P1.3 priority: use the real serialized request size
and an explicit owner-approved request-byte limit for reviewed remote inference, so a
remote model with a large window can receive a complete authorized source in one
request. No paid calls or production provider configuration were changed.

## Existing transport limits audited

| Limit | Meaning found | Decision |
| --- | --- | --- |
| `INFERENCE_REQUEST_BYTES = 64 KiB` | default per-request serialized JSON body ceiling in `InferenceAccess::post` | kept as the default for `approve_inference`; new explicit approval may raise it up to a finite cap |
| `approve_inference` | registered one grant with 64 KiB body assumption; body model/tools checked at post | preserved signature/default; new `approve_inference_with_limit` takes an explicit body byte limit |
| new `INFERENCE_MAX_REQUEST_BYTES = 32 MiB` | finite ceiling for any reviewed inference body | only `InferenceAccess` approvals can reach it; ordinary tools and egress grants keep their limits |
| `INFERENCE_GRANT_SECONDS = 1800` | grant lifetime | unchanged; preview shows 30 minutes |
| `INFERENCE_EXCHANGE_SECONDS = 120` | per-exchange transport deadline | unchanged in this slice; phase-specific/inactivity timeout work remains |
| `INFERENCE_GRANT_BYTES = 128 MiB` | total response budget per grant | unchanged; new request-byte budgets are separate |
| new `INFERENCE_GRANT_REQUEST_BYTES = 128 MiB` | total outbound request budget per grant | new; `GrantState` reserves and settles request bytes separately |
| `EgressRequest.request_bytes` | HTTP transport budget checked as request-target length + body length in `rc-network/src/http/client.rs` | `InferenceAccess` now gives it `approved body limit + exact request-target length` so an exact-64-KiB body is not rejected by the path bytes |
| `AnalysisBudget::with_prompt_byte_limit` remote `(64K-1024)/6` | conservative prompt estimate used by progressive ranges | still present for the legacy remote range path; whole-source remote path now measures the exact serialized adapter body; replacing conservative range sizing with exact post-serialization adjustment remains |
| `HARD_MAX_OUTPUT_TOKENS = 16384` | analysis output safety cap | unchanged |
| `reviewed_stream` transport | requires request model, exact destination and no tools | unchanged; body remains the single serialized string passed to `InferenceAccess::post` |

## What changed

* `rc_llm::reviewed_request_body(kind, request)` / `reviewed_request_bytes` build the
  exact UTF-8 JSON body for each reviewed provider envelope: Ollama and OllamaCloud use
  `chat_body_streaming`; DeepSeek and Strata use the Chat Completions streaming body with
  `stream_options.include_usage`. DeepSeek/Strata reviewed paths now call this helper, so
  measured bytes and sent bytes share one constructor. String escaping, Unicode,
  control-character expansion, parameters and the provider envelope are all accounted
  for by real serialization.
* `rc_network::EgressGrant` gained per-request `max_request_bytes` and total
  `max_total_request_bytes`; `GrantState` tracks/reserves/settles request bytes
  separately from response bytes. `grant_budget` caps both budgets; HTTP transport
  enforces the request budget.
* `EgressBroker::approve_inference_with_limit(destination, model, requests, body_bytes)`
  approves one reviewed destination/model/exchange count with an explicit finite JSON
  body limit (0 or above `INFERENCE_MAX_REQUEST_BYTES` refused). The existing
  `approve_inference` delegates with 64 KiB. `InferenceAccess::post` checks the exact
  `body.len()` against the approved limit and the hard finite ceiling, still requires
  the exact model and no tools, and adds the exact request-target length for the HTTP
  budget; `can_continue` also checks both budgets.
* Remote original-source analysis now sends the authorized conversation history inside
  the single reviewed whole-source request only when the review preview explicitly
  states it. The review stores a history digest/count/token estimate, confirm refuses
  if the transcript changed after the preview, and the previous no-history rule remains
  for workspace and composer scopes (existing test preserved). The preview now shows
  source count, source bytes, estimated tokens, context capacity, the bounded request
  budget and the history disclosure line (EN/CS/AR in both locale trees).
* The progressive whole-source branch uses the actual serialized provider body and the
  approval's exact body limit (plus the real model context window) for its capacity
  decision. The recording HTTP provider acceptance test received exactly one request
  with the complete >1.2 MB / ~300k-token Unicode document and ~100k-token history.

## Tests and evidence

* `cargo test --locked -p rc-network --lib reviewed_inference` — **3 passed, 0 failed**:
  existing grant-scope test plus default 64 KiB−1 / exactly 64 KiB succeed and 64 KiB+1
  is refused with zero new connections; explicit 128 KiB and 1 MiB approvals accept
  their exact limit and refuse +1 byte; 0 and above the finite maximum are refused.
* `cargo test --locked -p rc-network --lib explicit_request_budgets` — **1 passed,
  0 failed**: request-byte reservation/total exhaustion/settlement and zero-budget
  validation.
* `cargo test --locked -p rc-llm --lib reviewed_` — **5 passed, 0 failed** (all reviewed
  provider adapters still pass after sharing the body constructor).
* `cargo test --locked -p rcommander --lib a_reviewed_remote_whole_source_sends` — **1
  passed, 0 failed**: 1M window, complete 1.2 MB/~300k-token document and 400k-character
  (~100k-token) history, review preview includes data/history details, recording HTTP
  provider gets exactly one `POST /api/chat` request with start/middle/end and full
  history; body byte length is checked and serialized JSON parses correctly.
* `cargo test --locked -p rcommander --lib a_changed_history_invalidates` — **1 passed,
  0 failed**: changed transcript after preview invalidates consent, zero wire requests,
  draft/source remain recoverable for a fresh preview.
* `cargo test --locked -p rcommander --lib model::chat::tests::remote_workspace` — **13
  passed, 0 failed** (existing workspace privacy, edits, expiry/endpoint change,
  reopening and transport-limit tests preserved).

Workspace gates and native Windows evidence are recorded after the gate run in
`ImplementationStatus.md` / `DevelopmentHandoff.md`.

## Still open from P1.3 and later priorities

* Remote range path still uses the conservative `(64K-1024)/6` preliminary prompt limit;
  it needs exact serialized-body shrink/retry per range and per approved limit (the
  whole-source path already uses exact bytes).
* Phase-specific connect/send/first-response/stream inactivity/total timeouts and
  permission-expiry separation are not yet implemented; the broker still has one
  exchange deadline.
* Document-container whole-source (PDF/DOCX/ODT/XLSX/PPTX), multi-document grouping,
  adaptive logical-boundary ranges, live accuracy upgrades, full 4K/32K/128K/1M/unknown
  matrix, P2 durable asynchronous runtime and P4 pinned context remain.
