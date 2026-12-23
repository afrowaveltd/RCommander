# Phase timeouts, stream inactivity and transport phase telemetry (2026-12-23)

## Transport model

* `rc_network::http::TransportPhase` (shared through `StreamControl`) records monotonic
  phases: Idle, DNS resolution, proxy connection, connecting, TLS handshake, uploading,
  awaiting response, awaiting first content, reasoning, generating, stream inactive,
  completed, failed/cancelled. Each has a stable localized code
  (`transport.phase.*` in both EN/CS/AR locale trees).
* `rc_network::http::PhaseTimeouts` configures DNS, proxy connect, direct connect, TLS
  handshake, upload, first response and stream-inactivity ceilings. `Budget` carries
  it; `EgressRequest::with_phase_timeouts` passes a caller's configuration through the
  broker's grant budget. The total `Budget::timeout` and grant deadline remain final
  bounds; authorization expiry/revocation still fail closed via existing broker checks.
* `BudgetSocket` enforces phase deadlines and resets an inactivity clock on real body
  bytes only. A silent stream fails with `HttpErrorKind::TimedOut`, phase
  `StreamInactive`, and the control phase stays visibly inactive. Keepalives/metadata
  never set `Generating`; the Ollama adapter sets Reasoning/Generating only on actual
  generated reasoning/text chunks.
* `HttpError.phase` reports the failing phase. `GenerationTracker`/`GenerationStats`
  carry the live phase code; chat and room polling update it from the job's
  `StreamControl`; the chat usage line and details surface localized phase labels while
  active/waiting. Waiting time remains excluded from active generation speed by the
  existing telemetry tests.

## Verified

* New `stream_inactivity_during_body_is_a_typed_phase_timeout`: partial body then a
  silence longer than the configured inactivity ceiling returns TimedOut with
  `StreamInactive` well before the 5 s total deadline.
* New `waiting_for_the_first_response_has_its_own_phase_deadline`: server stalls before
  headers; returns TimedOut with `AwaitingResponse` in under 2 s while total is 5 s.
* Existing cancellation/redirect/TLS/framing tests and `rc-llm reviewed_` 5/0 stay green;
  `generation_telemetry` 11/0 includes phase-without-generation assertion; rc-i18n 68/0.

## Limitations / remaining

* Failure phase is present on `HttpError`; chat error text does not yet display a
  separate localized failed-phase line in every surface.
* DNS/proxy/TCP/upload slow-path fault injection and an upload-deadline test remain;
  TLS handshake uses the socket deadline rather than a separately interruptible native
  handshake.
* `InferenceAccess` currently uses default phase ceilings; a user-configurable setting
  surface is not added yet. Defaults: DNS 5 s, proxy connect 10 s, direct connect 8 s,
  TLS 15 s, upload 30 s, first response 180 s, stream inactivity 300 s.
* Provider-specific phase events for non-Ollama adapters and a dedicated task-board
  phase column remain.
