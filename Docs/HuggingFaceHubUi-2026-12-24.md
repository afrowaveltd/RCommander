# Hugging Face Hub desktop search and broker transport (2026-12-24)

## Implemented

* `model/hf_transport.rs`: production `HubTransport` over the application's shared
  `EgressBroker` (`AppEgress`). Registers one bounded `app-huggingface-hub` grant
  (origin `https://huggingface.co`, zones Public, Fetch/Download, 512 requests,
  16 MiB response / 512 MiB total, 30 s deadline), admits a task-scoped caller and
  executes GET requests with the configured proxy through the existing HTTP client.
  Non-Hub destinations are refused before any exchange; bearer tokens travel only in
  Hub requests to the granted origin (never CDN/third-party hosts).
* `model/hf_browser.rs`: background-thread search/detail jobs (no network on render):
  - anonymous public search with text query, pasted Hub URL or `owner/repo`;
  - task/format/quantization filters, sort, limit 20 and cursor pagination/back;
  - repository detail: model info, pinned commit sha, license, files tree and sanitized
    model card; GGUF variant detection with incomplete shard warnings;
  - owner-scoped token connect/logout through the existing profile secret store
    (`huggingface:{owner}:token`), pending-secret flow when locked, rollback on failed
    persistence, no global CLI import;
  - typed localized errors for auth/forbidden/notfound/rate limit/network/broker.
* `ui/hf_browser_view.rs`: Model Library button **Hugging Face models** opens the
  desktop catalogue window: account connect/disconnect, search + filters, results and
  pager, model details/card, human-readable GGUF variant list with sizes and plain
  explanation, incomplete-shard warnings, destination library selector and explicit
  licence acknowledgement checkbox. Simple/advanced modes share all capabilities.
* Localized EN/CS/AR in both locale trees. Storage readings stay cached.

## Verified

* `model::hf_browser` 2/0 (token owner-scoped wallet/logout; unapproved destination
  refused without leaking token), `model::hf_transport` 2/0 (bounded idempotent grant;
  non-Hub and wrong-port destinations denied), `model::hf_storage` 3/0.
* Existing headless Hub parser/search/card tests cover fixtures and malicious Markdown.

## Not yet implemented

* **Background download manager is not connected yet**: the browser prepares a
  reviewed variant + destination + licence acknowledgement but does not yet start a
  transfer. No progress, pause/resume/cancel, atomic publish or catalogue registration.
* No live interactive HF account login/OAuth flow in desktop yet (fine-grained token
  fallback only); no real browser/network live smoke against huggingface.co was run in
  this isolated verification.
* HF.4 registration and AB.1 Agent Browser remain open.
