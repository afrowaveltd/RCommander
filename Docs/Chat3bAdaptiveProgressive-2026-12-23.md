# CHAT.3b / P1.3 + P1.4 — adaptive exact progressive requests (2026-12-23)

## What changed

* `ProgressivePass::budget()` no longer caps remote prompts at the old conservative
  `(64 KiB - 1024) / 6 ≈ 10.5 KiB` worst-case expansion. The prompt ceiling starts
  from the owner-approved `InferenceAccess::request_bytes_limit()` while the real
  model window and output/continuity reserves still bound the candidate.
* Every range candidate (plain-text bytes and document units) is now built into its
  actual provider `ChatRequest` and measured with `rc_llm::reviewed_request_bytes`
  before any send. The check runs locally; no provider request is used as a probe.
* If the exact serialized body exceeds the approved limit, `shrink_remote_prompt_budget`
  computes a smaller prompt budget from the actual body ratio and raw candidate size
  (so window-limited and JSON-escaped candidates both shrink correctly), rebuilds the
  candidate locally and re-measures. It is bounded to 8 local steps; inability to fit
  the mandatory prompt fails with `InputTransportLimit`.
* The same exact final verification runs for whole-document/whole-source attempts and
  every progressive range, using the current history/continuity bytes for each pass,
  so later ranges follow the remaining capacity and previous result size.
* Existing source identity/revision checks, offsets/UTF-8/logical unit boundaries,
  audit reads, approval/grant checks and finite limits are unchanged.

## Verified

* `wide_remote_context_cannot_outgrow_the_reviewed_transport`: a 262k remote context
  now sends ranges using the real budget; every actual HTTP body is ≤ 64 KiB and the
  largest is > 20 KiB (the old conservative cap was ~10.5 KiB).
* New `remote_ranges_shrink_locally_for_json_expansion_without_provider_probe_requests`:
  escaping-heavy backslash source with a 64 KiB approved limit completes coverage in
  several requests, every actual body ≤ 64 KiB, tail reached, all requests accepted by
  the recording server (no rejected provider probe).
* `remote_workspace` suite: 16/0; `document_pages` suite: 34/0/2 ignored.

## Remaining

TokenizerMeasured/calibrated precision levels, full 4K–1M/unknown mandatory matrix,
original-selection multi-document grouping, composite waits and the remaining
CHAT.3b closure items stay in `ImplementationPlan.md`/`ImplementationStatus.md`.
