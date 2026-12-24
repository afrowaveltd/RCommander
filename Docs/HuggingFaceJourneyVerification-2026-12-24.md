# Hugging Face end-to-end verification and failure paths (Priority 6)

Owner direction, 2026-12-24.

## Automated scenario

`model::hf_scenario::full_hugging_face_journey_search_download_restart_resume_register_prompt`
runs against a loopback recording Hub fixture (`HubFixtureServer`) with real
`EgressBroker` grants and real GGUF bytes:

1. search `fixture` (Hub search API) → result `org/fixture-model`;
2. open detail (info, tree, sanitized model card) → one Q8_0 GGUF variant;
3. choose variant and default library;
4. review storage/licence/free space;
5. acknowledge terms (review blocker clears);
6. start download (background worker, streamed through broker);
7. pause mid-transfer, drop the whole `Model` to simulate an application restart;
8. rescan receipts in a new `Model` → `Resumable`, resume with Range;
9. verify SHA-256 of resumed content;
10. publish into the library descriptor;
11. probe runtimes (fixture evidence + real RAM/VRAM advice), register in Ollama
    through a recording backend, catalogue entry appears;
12. run a local test prompt through the recording backend and persist `last_test`.

The verified library file is compared byte-for-byte after the whole journey.

## Failure paths verified

- **Corrupted content**: fixture serves bytes with one flipped tail bit; download
  ends `Failed`, staging part is removed, no destination file and descriptor stays
  empty.
- **Insufficient space**: `rc-huggingface` test with an impossible file size proves
  `InsufficientSpace` is returned before any staged write or network call.
- **Disconnected disk**: pause → move library root away → restart reports the
  library unavailable and recovery scan cannot resume it → restore root → refresh
  → scan → `Resumable` → resume completes with original bytes.
- **Library at a new path**: pause → move root → forget old root → attach moved
  root (same portable library id) → scan finds `Resumable` under the new root →
  resume publishes there, no rewrite of the old location.
- **Concurrent downloads**: two receipts with distinct grants run in parallel
  through the shared broker and library; both complete and publish, neither
  descriptor entry is lost, no partial staging files remain.
- **Logout / identity change**: existing `model::hf_download` tests assert logout
  during transfer stops the worker, clears metadata and drops late events without
  publication; `model::hf_browser` tests assert token rotation discards late
  private detail replies. These are regression-covered, not changed here.

## Test-harness changes

- `HubClient::with_base` (loopback recording fixture only; production stays
  `HUB_BASE`) and `BrokerHubTransport::with_fixture_base` (explicit loopback URL,
  otherwise the exact Hub host rule is unchanged). The fixture registers a bounded
  loopback Hub grant in tests only.
- Loopback Hub fixture serves search, info, tree, raw README and ranged resolve
  responses with `Content-Range`, `ETag`, delay/chunking and deterministic bytes.

## Verification

- `cargo test --locked -p rcommander --lib`: **1289 passed, 0 failed, 23 ignored**
  (includes `model::hf_scenario` 4/0, `model::hf_register` 2/0,
  `model::hf_download` 3/0, `model::hf_transport` 12/0).
- `cargo test --locked -p rc-huggingface`: **35/0**.
- `cargo test --locked -p rcommander --test i18n_keys`: **5/0**.
- clippy `-- -D warnings` clean for rc-huggingface all targets and rcommander
  lib+tests.

## Known gaps / next

- The desktop Download Manager keeps one foreground job at a time (busy guard);
  concurrent downloads are verified at the engine/transport layer and descriptor
  lock layer, not as multiple simultaneous rows in the desktop UI.
- Live llama.cpp launch/prompt adapter, live Ollama store mutation, HF.5 benchmark
  feedback, native Windows run and hosted CI for this revision remain.
- Agent Browser, Family House and FamilyNet stay in planning as instructed.
