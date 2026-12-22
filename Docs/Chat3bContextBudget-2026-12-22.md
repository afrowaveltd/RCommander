# CHAT.3b first slice — shared context budget and whole-source-first analysis (2026-12-22)

This slice begins CHAT.3b from the owner's brief on adaptive context management and
whole-source analysis. No paid provider calls were made; no production Ollama
configuration was changed. The existing CHAT.3a.1 transfer and privacy mechanisms are
unchanged.

## 1. Existing limit audit and classification

| Limit | Classification | Decision in this slice |
| --- | --- | --- |
| `MAX_TEXT_BYTES = 8192` | ordinary tool payload contract + safety bound | kept; model-facing `read_selected_text` stays 4–8192 bytes |
| `MAX_ANALYSIS_RANGE_BYTES = 128 KiB` | progressive-range safety bound | kept for range reads and existing tests |
| new `MAX_ANALYSIS_SOURCE_BYTES = 16 MiB` | finite RAM/read safety ceiling for application-owned whole-source read | added on `TextTarget::read_analysis_source`; not a capacity decision |
| `range_bytes_for(context)` fixed bands | historical conservative planning for the progressive fallback | still used when fallback ranges run; the whole-source decision uses measured token capacity instead |
| `bounded_workspace_prompt` 8 KiB total / 8 files | historical conservative path; safe fallback when capacity is unknown or remote | kept as fallback; when a local selected model has a known window the whole-source-first path runs without these byte/file caps |
| `MAX_FILES = 8` in workspace prompt | historical | only in the unknown-window/remote conservative fallback |
| `PAGES_PER_REQUEST = 16`, `RANGES_PER_PASS = 8` | progressive fallback scheduling/UI bounds | kept; whole-source path sends one complete request instead |
| `INFERENCE_REQUEST_BYTES = 64 KiB` | reviewed remote transport/egress grant limit | kept; remote reviewed requests still pass through broker; `ContextBudgetService` models actual serialized request bytes separately |
| remote `(INFERENCE_REQUEST_BYTES - 1024) / 6` | conservative JSON worst-case preliminary estimate | unchanged for progressive remote fallback; new service records transport bytes independently; remote whole-source expansion remains next slice |
| `HARD_MAX_OUTPUT_TOKENS = 16384` | analysis output safety cap, applied with provider/owner caps | kept; not raised |
| `HARD_MAX_RANGE_BYTES` / `OUTPUT_RESERVE` / `MIN_RANGE_BYTES` | progressive reader bounds | kept for fallback and existing diagnostics |
| economic compression profile (CHAT.2a.3a) | provider/profile economic policy | unchanged; technical protection is a separate setting |
| `technical_compression` new setting | owner-configurable policy, default enabled 90% trigger / 60% target | added separately from economic profiles; user can disable or retune |

## 2. Shared headless ContextBudgetService

`rc_runtime::context_budget` is the common pure measurement/planning owner:

* `ContextBudgetFacts` separates max context/input/output, capacity source
  (`OwnerConfigured`, `ProviderReported`, `ModelCatalogue`, `CalibratedEstimate`,
  `ConservativeFallback`, `Unknown`), accuracy (`ProviderReported`, `TokenizerMeasured`,
  `CalibratedEstimate`, `Estimated`, `Unknown`), instructions, history, documents, tool
  schema/results, active turn, other overhead, output reserve, reasoning reserve (with a
  `reasoning_inside_output_budget` switch that prevents double counting), transport limit,
  actual request bytes and `cumulative_billed_tokens`.
* `ContextMeasurement` reports usable capacity, remaining tokens, occupied tokens,
  occupancy percentage (rounded up so exact thresholds are never missed), transport fit,
  remaining transport bytes and keeps cumulative billed usage separate from current
  occupancy.
* `measure_text` uses calibration only from aggregate `(samples, measured_chars,
  measured_tokens)` counts; it never stores user content. The deterministic estimator
  distinguishes ASCII/source (about 4 chars/token), non-ASCII Latin/other (2 chars/token),
  Arabic/Hebrew/Indic (2 chars/token in quarter-token units) and CJK/Hangul (1 char/token).
* `plan_whole_source` implements priority A/B/C: a complete authorized request that fits
  with its reserves is sent whole even above the 90% threshold; if only the complete
  source without old history fits, it proposes safe history compression first; otherwise
  adaptive progressive fallback; unknown capacity or failed transport yields an explicit
  unavailable plan.

## 3. Technical context protection

Added `rc_core::compression::TechnicalCompressionSettings` to `Agent` configuration,
independent of the economic `CompressionConfig`:

* defaults: `enabled = true`, `trigger_percent = 90`, `target_percent = 60`;
* validation requires 1..=100 and target < trigger;
* `evaluate_technical_compression` triggers at 90%/above or on predictive overflow
  (`current + next > window`), even below 90%; disabled economic profiles leave it
  active; unknown zero window is never treated as free.
* Wiring this decision into the chat/room history compression loop remains next slice;
  the policy and service are already test-covered and persisted in settings.

## 4. Whole-source-first analysis

* `TextTarget::read_analysis_source` reads one pinned, authorized local source
  completely (up to the finite 16 MiB safety ceiling) through the same opened handle,
  policy and metadata checks; ordinary `read` stays 8 KiB and `read_analysis_range`
  stays 128 KiB.
* Workspace analysis with a known local catalogue window builds the complete prompt
  from the workspace copies (no 8 KiB/8-file cap), measures instructions + document +
  active turn + output reserve with `ContextBudgetService`, and returns the complete
  prompt when the protected mandatory request fits. Older conversation history is then
  handled by the ordinary context projection around the protected complete source
  (priority B), while the existing projection and privacy rules stay in force.
* Original-selection analysis (`read_original`) uses a new broker-audited
  `ToolRound::read_original_source` / transport `whole` path for sources larger than the
  progressive range band (128 KiB) when the complete source, local authorized history,
  output reserve and (for reviewed remote runs) transport bytes fit. The complete source
  and history are assembled by `original_analysis::whole_source_request`; if they do not
  fit, the existing progressive range schedule runs unchanged. Small sources retain the
  existing progressive behaviour in this slice.
* No economic compression is applied to the analyzed document; local history is not
  silently dropped by the whole-source path (normal projection preserves the active
  whole source and mandatory instructions).

## 5. Verification

Focused tests (all local recording/mock fixtures, no paid calls):

* `cargo test --locked -p rc-runtime --lib context_budget` — **6 passed, 0 failed**:
  script/language estimates and calibration privacy; 4K/32K/128K/1M/unknown matrix,
  exact boundary and one-token over; cumulative billed vs occupancy; reasoning double
  count; transport actual bytes; 89/90/>90 + predictive overflow + economic-disabled
  technical protection + whole-source plan A/B.
* `cargo test --locked -p rc-core --lib whole_source_analysis_read` — **1 passed,
  0 failed**: >1 MiB complete Unicode source read with start/middle/end and bounded
  reader still refusing full payload.
* `cargo test --locked -p rc-core --lib technical_` — **3 passed, 0 failed**.
* `cargo test --locked -p rcommander --lib whole_source_acceptance_receives` — **1
  passed, 0 failed**: 1M window, ~300k-token document (>1.2 MB), ~100k-token authorized
  history; serialized recording backend received the complete document once with
  beginning/middle/end, history and no range instruction.
* `cargo test --locked -p rcommander --lib whole_source_original_analysis_sends` — **1
  passed, 0 failed**: original-selection path sends complete >1 MiB source and history
  in one request.
* Existing `progressive_original_analysis_*` (4 tests) and `progressive_workspace_chat_*`
  (4 tests) and workspace copy chat tests still pass.

Workspace gates, CI and Windows evidence are recorded in `ImplementationStatus.md` and
`DevelopmentHandoff.md`.

## 6. Remaining CHAT.3b work (not claimed done)

* Wire automatic technical compression into the chat/room ordinary request loop
  (target-occupancy history condensation, protection of mandatory facts/identifications/
  decisions/corrections/active source, no infinite loops).
* Whole-source-first for sources <=128 KiB on the original-selection path and for
  document containers (PDF/DOCX/ODT/XLSX/PPTX) using extracted units; multi-document
  whole requests and multimodal cost accounting.
* Remote reviewed whole-source path with exact serialized HTTP body accounting under
  the broker transport limit (no conservative byte/token guess).
* Adaptive progressive range sizing from the dynamic budget per pass, overlap/continuity
  scaling with token measurement, and JSON/Unicode boundary tests.
* Live UI context occupancy indicator (occupancy colors, details panel, cache on draft/
  document/model/tool/completion/restoration/transfer updates, per-room-agent budget).
* Full mandatory test matrix from the brief (4K/32K/128K/1M/unknown integration,
  >128 KiB/>1 MiB/>300k docs, exact boundary, 89/90/>90 with wire requests, user
  threshold changes, switch small↔large, multi-doc, Unicode/Arabic, JSON serialization
  expansion, transport limit, permission revocation mid-analysis, source change,
  interrupt/resume, several agents with different windows).
