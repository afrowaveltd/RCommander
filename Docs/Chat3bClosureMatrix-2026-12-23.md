# CHAT.3b closure matrix and P2 start (2026-12-23)

Status vocabulary: **Verified** (behaviour exercised by focused tests on local Linux
and native Windows VM, with hosted CI where noted), **Implemented** (code present,
focused tests pass, some integration/edge verification still pending), **Partial**
(explicit subset works; listed gaps remain), **Planned** (not implemented),
**Blocked** (external dependency/platform limitation).

CHAT.3b is **not** declared complete: Priority 3 original-selection multi-document
grouping, composite/P2 runtime breadth, OCR/multimodal, the full capacity/precision
matrix and P4 remain.

## 1. Dynamic progressive requests (P1.3 + P1.4)

| Requirement | Status | Modules / evidence | Remaining |
|---|---|---|---|
| Replace conservative `(64K-1024)/6` cap | Verified | `model/chat/progressive.rs`, `rc-llm::reviewed_request_bytes`; `remote_workspace` 16/0 on Linux+Windows; new escaping-heavy shrink test and wide-context >20 KiB range test | — |
| Measure final serialized provider body before send | Verified | same; whole-source/document and every range candidate measured locally through the real reviewed envelope; `a_reviewed_remote_whole_source...` one-request history test | No provider probe requests used by design |
| Bounded local shrinking, final re-check, no artificial tiny ranges | Verified | `shrink_remote_prompt_budget` + `MAX_ADAPTIVE_STEPS`; `remote_ranges_shrink_locally_for_json_expansion_without_provider_probe_requests` | Exact tokenizer-based binary search not needed; proportional local loop verified for ASCII and 2× JSON escaping |
| Per-pass capacity/result-size adaptation | Verified | budget + current history/continuity are part of each pass's exact body measurement | Full tokenizer precision levels below |
| Preserve logical boundaries, UTF-8/offsets/identity/revision/audit | Verified | `original_text`, `original_analysis`, `document_analysis`, `progressive`; existing range/document/workspace tests + document_pages 34/0/2 | — |

## 2. Phase timeouts and inactivity

| Requirement | Status | Modules / evidence | Remaining |
|---|---|---|---|
| Separate DNS/proxy/TCP/TLS/upload/first-response/inactivity/total/authorization bounds | Verified (transport) | `rc-network/http.rs`, `http/client.rs`, `egress/broker.rs`; `http::tests` 12/0 Linux+Windows; inactivity and first-response deadline tests | DNS/proxy/TCP/upload fault injection and dedicated upload timeout test; TLS handshake uses socket deadline |
| Monotonic time, configurable limits | Implemented | `PhaseTimeouts`, `Budget.phase_timeouts`, `StreamControl` phase, `EgressRequest::with_phase_timeouts` | User-facing configuration surface for InferenceAccess defaults not yet added |
| Keepalive is not generation progress | Verified | `generation_telemetry` 11/0; keepalive activity test; provider sets Generating/Reasoning only on real generated content | — |
| Unknown/unauthorized retry prevention | Verified | existing broker expiry/revocation/cancellation tests (fail closed, no reconnection); request send state enforced by broker/error paths | Dedicated mid-long-stream revocation test still desirable |
| Phase state to telemetry/UI + localized labels | Implemented (partial) | `TransportPhase::code`, `GenerationStats.transport_phase_code`, chat/room polling, usage badge/details; EN/CS/AR keys in both locale trees; rc-i18n 68/0 Linux+Windows | Failed-phase localized line in every error surface; provider-specific phase events outside Ollama |

## 3. Original-selection multi-document analysis

| Requirement | Status | Modules / evidence | Remaining |
|---|---|---|---|
| Workspace multi-file whole prompt incl. documents | Verified | `workspace.rs`; workbook+Markdown one-request test, workspace PDF page test; document_pages 34/0/2 | — |
| Original-selection unified inventory + strategies A/B/C/D | Partial | single source whole-source-first and per-source progressive verified | Combined multi-source request, grouped documents, shared synthesis with source-range lookup |
| Related-file grouping (`.h`/`.c`, table+docs) | Partial | workspace combines selected copies; deterministic grouping not implemented for original selection | Deterministic grouping and citation lookup from synthesis |
| Source change/missing/permissions/provider change during multi-analysis | Implemented | existing document/workspace revision/pin/review tests; changed-document tests | Multi-source group invalidation and selective preservation tests |
| Citation granularity limits | Implemented (viewer) | rc_viewer units/ranges and workspace/document labels | Cross-source citation UI/retrieval |

## 4. PDF, OCR and multimodal content

| Requirement | Status | Modules / evidence | Remaining |
|---|---|---|---|
| PDF extracted volume before remote review | Verified (when viewer/poppler extracts) | `remote.rs::source_extracted_volume`; `document_pages` 34/0/2 | Textless/incomplete returns conservative None; explicit “OCR required” review flag not surfaced as separate preview state |
| Distinguish text / textless / partial / damaged | Partial | rc_viewer textless/unsupported diagnostics already in document path | Unified user-facing classification/preview across all formats |
| Local OCR or multimodal provider path | Planned | — | No OCR engine dependency added; no image authorization/base64-cost/provider-capability path |
| Never imply text model saw images; image cost accounting | Partial | existing textless notes prevent false visual claims | Multimodal request envelope/accounting planned |

## 5. Sources over 16 MiB

| Requirement | Status | Modules / evidence | Remaining |
|---|---|---|---|
| Safe progressive path above 16 MiB whole-source ceiling | Verified | `source_beyond_whole_source_ceiling_continues_through_progressive_ranges`; `document_pages` 34/0/2 Linux+Windows | Memory-buffer stress measurement beyond 16 MiB fixture |
| Streaming/bounded temp storage/cleanup for giant containers | Partial | existing rc_viewer extraction/limits and 16 MiB whole ceiling; range path uses bounded reads | Container decompression-bomb stress tests and disk-temp pipeline for >16 MiB extracted documents |

## 6. Measurement accuracy and mandatory matrix

| Requirement | Status | Modules / evidence | Remaining |
|---|---|---|---|
| Capacity sources ProviderReported/TokenizerMeasured/CalibratedEstimate/Estimated/Unknown | Partial | `rc-runtime/context_budget.rs` has capacity source/accuracy types and whole-request fit; context_budget tests 6/0 | TokenizerMeasured calibration path and old-usage invalidation matrix not fully wired |
| 4K/32K/128K/1M/unknown × boundaries/occupancy/compression combinations | Partial | representative tests in context_budget/progressive/remote_workspace/document_pages | Consolidated audited matrix covering every listed boundary/89%/90%/>90%/mandatory-60%/economic toggle still missing |
| End-to-end recording HTTP bodies, orders, no unauthorized data | Verified for covered scenarios | `remote_workspace` 16/0 incl. one-request 300k/history, DOCX, workspace review privacy, changed history, expiry; recording server drains full bodies | Full matrix expansion incl. slow connection/revocation mid-analysis/unknown outcome/model change/multi-agent room pairings |

## 7. P2 durable asynchronous agent runtime — first headless slice

| Requirement | Status | Modules / evidence | Remaining |
|---|---|---|---|
| Stable task/agent identity, typed wait state, durable registration | Verified | `rc-runtime/agent_waits.rs`, additive `Workload.waits/task_outcomes/delivered_events`; `agent_waits` 7/0 Linux+Windows | Full Created/Queued/Ready/Running/WaitingFor*/Suspended/Cancelling/OutcomeUnknown task machine |
| Delay/WaitUntil/File/Process(Linux)/Agent/Event waits | Verified (subset) | same; process exit verified Linux; Windows unknown stays Pending | FileChange, GitHub workflow, approval, provider, quota, resource, user adapters, bounded backoff polling |
| Restart/recovery, duplicate wake/event, cancellation isolation, timeout, dependent completion | Verified | same 7/0: restart, event-before-register/duplicate, timeout, conflict outcome, isolated cancel | Composite WaitAll/Any/Quorum/ContinueWith, cycle detection, cancellation propagation |
| Release inference slot / no model requests while waiting | Verified in controlled simulation | `one_slot_two_projects_wait_without_model_requests_and_wake_ready_work_once`; no `ChatRequest` in WaitService | Real scheduler/model safe-point integration and board UI wait reason/timings |
| Headless reuse across desktop/TUI/server | Implemented (library) | rc-runtime headless API; no UI coupling | Workload board integration, active/generation time exclusion integration |

## 8. P4 pinned context and remaining P3 telemetry

| Requirement | Status | Modules / evidence | Remaining |
|---|---|---|---|
| Pinned context contract/scopes/dedup/pinned revision/persistence/budget protection/UI | Planned | plan note only | Entire P4 slice |
| Task-board clickable telemetry detail, mid-stream provider usage, multi-agent stats | Partial | existing live generation telemetry/room independent usage; phase added to usage details | Clickable task-board detail, provider mid-stream usage, wait-vs-active UI integration |

## Verification evidence snapshot (2026-12-23)

* Local Linux gates for commits through `61acacc`: fmt clean, strict clippy clean,
  workspace **4,171 / 0 / 48**, all-targets **4,148 / 0 / 48**, release build clean.
* Focused Linux suites: `remote_workspace` 16/0, `document_pages` 34/0/2 ignored,
  `agent_waits` 7/0, `generation_telemetry` 11/0, `rc-network http::tests` 12/0,
  `rc-llm reviewed_` 5/0, `rc-i18n` 68/0.
* Native Windows VM (`SLAVEK-WIN11`, tree `61acacc`): same focused suites pass
  (agent_waits 7/0, telemetry 11/0, http 12/0, remote_workspace 16/0, document_pages
  34/0/2 ignored, rc-i18n 68/0). Pre-existing `rc-core workload` lease tests that rely
  on Linux `/proc` dead-pid takeover fail on Windows because `pid_alive` returns
  `None` there; this is an existing platform limitation, not changed by this slice.
* Hosted CI for `61acacc`: Linux UI regressions `51379397601` **success**; Quality
  gates `51379397502` **success** (Linux workspace and Windows authentication guard).
