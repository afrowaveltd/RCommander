# Reviewed Transport Request Preparation Contract (investigation, 2026-12-26)

Status: investigation complete; one small, well-contained correction implemented with regression
coverage; the broader redesign is recommended as an independent future milestone.

## Problem found

Milestone "Generic Provider Integration" added a reviewed chat path for generic
OpenAI-compatible connections. The reviewed transport approves a serialized request size before
owner confirmation, then reconstructs the body inside the adapter at send time. Two wire forms
exist for the generic adapter: streaming (`"stream":true`) and non-streaming (`"stream":false`).
`"stream":false` is one byte longer.

The previous implementation:

1. omitted `stream_options` from reviewed generic requests to avoid strict servers rejecting it
   (kept: missing usage is settled honestly, not invented);
2. built the approval length from the streaming body, detected that the non-streaming body was one
   byte longer, and then **padded both wire bodies with trailing spaces** to the approved length;
3. rebuilt the body separately in the streaming branch, the non-streaming branch and the approval
   computation.

Trailing spaces are valid JSON whitespace, so it worked, but it was fragile: the actual body,
the selected stream option and the approved bytes were coupled only by string length accounting,
not by a named preparation contract. Any future option that changed body length (or a second
option selection) could silently create an unapproved wire shape.

## Small correction implemented

New shared contract in `rc-llm/src/lib.rs`:

- `reviewed_request_body(kind, request)` now returns the **approval ceiling**: a valid canonical
  JSON body whose length is the maximum over the wire forms the adapter may select. For the
  generic adapter that is the non-streaming form (one byte longer than streaming). It no longer
  pads anything.
- `prepare_reviewed_request_body(kind, request, stream)` builds the **exact outbound body** for
  the selected stream option: canonical JSON, no whitespace padding. For generic
  OpenAI-compatible connections both `true` and `false` are supported; non-generic reviewed
  adapters remain streaming-only and explicitly refuse a plain selection instead of silently
  changing the wire shape.
- `OpenAiCompatibleProvider::chat_reviewed` uses `prepare_reviewed_request_body` in both branches.
  The existing destination/model checks and `InferenceAccess::post` enforcement remain unchanged;
  the broker still enforces `body.len() <= approved ceiling` and validates model/tools.

No approval validation was weakened: the ceiling is still the maximum possible serialized body,
the transport still refuses a larger body or a different model/tools, and the selected stream
option is now built by one function rather than reconstructed by each branch.

Regression coverage:

- `rc-llm` unit test verifies the ceiling equals the plain body length, both prepared bodies are
  valid JSON with matching `stream` flags, neither is padded, plain is exactly one byte longer than
  streaming, and non-generic plain selection is refused.
- `generic_provider_acceptance` now sends a reviewed non-streaming turn through the production
  application path with a streaming-disabled connection and asserts the recorded wire body is
  unpadded, valid JSON, `stream:false`, correct model, and has no `stream_options` or `tools`.

## What remains unresolved (proposal for a future milestone)

The small correction removes padding and the duplicated body builder, but three architectural
gaps remain:

1. **Preparation and approval are still two calls.** `reviewed_request_bytes` is measured when the
   owner review is prepared; the body is rebuilt later when the worker sends. The inputs are pure
   today, but nothing in the type system carries the approved prepared request from review to
   dispatch. A future option, locale-dependent serialisation or tool support could diverge.
2. **Options are not part of the approved artifact.** Stream selection is currently inferred
   inside the adapter from connection configuration. A reviewed request should carry its selected
   options (`stream`, whether `stream_options` is allowed, output cap, reasoning/tools policy) as
   immutable approved fields, not re-read mutable settings at send time.
3. **Stream options fallback is outside the reviewed path.** Ordinary streaming requests may retry
   without `stream_options` when a server rejects it; reviewed generic requests never send it.
   Supporting reviewed opt-in `stream_options` (and a reviewed fallback) requires approval of a
   set of allowed wire forms and an explicit rule that fallback stays within the approved
   destination/model/authorization. That is a transport redesign, not a local patch.

Recommended migration (future milestone):

- Introduce `PreparedReviewedRequest { kind, destination, model, options, body, wire_len }` created
  once from an `ApprovedInferenceScope` and passed unchanged to `InferenceAccess::post_prepared`.
- Have the broker validate `body` against the prepared request and the approved options, not only
  a byte ceiling; keep exact model/destination/authorization binding and one-use grants.
- Represent allowed fallback variants explicitly (for example "streamed with usage option, or
  streamed without it on a documented 400") and record which variant ran in the receipt.
- Migrate Ollama, DeepSeek, Strata and llama.cpp paths behind the same prepared contract, keeping
  their existing disclosure/approval guarantees and regression tests.

This investigation was intentionally bounded and did not redesign the broker. The implemented
correction is safe and fully covered by the existing approval mechanism; the proposal above is
the recommended follow-up before reviewed tools/reasoning or reviewed stream-options fallback.
