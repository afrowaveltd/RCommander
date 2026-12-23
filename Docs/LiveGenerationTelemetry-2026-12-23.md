# Priority 3 — Live generation telemetry (2026-12-23, implemented locally)

The chat speed indicator previously stayed empty (`—`) during active generation because
`ChatUsage::snapshot()` required a completed round with provider-reported output tokens and
a provider generation duration, and returned `None` for the rate while streaming. A test
deliberately asserted `live.rate == None`. This slice replaces that per-turn counter with
the shared headless `rc_runtime::generation_telemetry` tracker and wires timestamps from
provider receipt through chat and room turns.

## Mechanism

- `rc_runtime::generation_telemetry::GenerationTracker` uses monotonic `Instant` timestamps
  carried by the stream events themselves (`ChatEvent::Chunk/ReasoningChunk/AnalysisOutput/
  GenerationContent/RoundStarted/RoundUsage`, `RoomEvent::Chunk/Reasoning/ReplyUsage/Done`).
  The worker stamps an event when the provider callback receives it, so a busy UI poll loop
  does not stretch the measured interval.
- Active generation time starts at the first non-empty generated content (visible text or
  provider-supplied reasoning) and excludes queueing, connection, model load, prompt
  preparation, user/approval waits, tool execution, MCP waits and another task's wait.
  Known waits close the active segment; resumed content starts a new segment.
- A detected stream silence uses an adaptive threshold: `max(15s, 4 × observed content
  interval)` capped at 300s. It pauses the displayed state, freezes active time at the last
  content receipt, and preserves the last usable rate instead of dropping to zero. Keep-alive
  and empty/metadata events never start the generation clock or reset silence.
- While streaming, output tokens are a local estimate from generated characters (`≈`), with
  an instant-ratio EMA smoothed over a 3s time constant. When a round completes, provider
  token counts and a provider generation duration replace the estimates. A provider that
  supplies only one of tokens/duration yields a locally measured qualified estimate (`≈`);
  both supplied yields an exact provider-confirmed rate (no `≈`). Missing output with no
  content stays `—`.
- Reasoning tokens reported by the provider are tracked separately and never added on top of
  reported output tokens. Cached input tokens are parsed where the provider exposes them
  (OpenAI-compatible `prompt_tokens_details.cached_tokens` / DeepSeek
  `prompt_cache_hit_tokens`). Hidden provider reasoning is never requested or reconstructed.
- `GenerationStats` exposes state, request count, input/output, estimated flags, current
  rate, average active rate, provider-confirmed rate, TTFT, time to first visible answer,
  active generation time, waiting time, total time, reasoning/cached tokens and characters.
- Chat displays the live rate (with paused/waiting state when the last rate is retained) and
  exposes the full breakdown on hover via localized details. Room keeps one tracker per
  participant and round attempt; per-agent speed/state/output is shown in the roster with
  the same detailed hover, independent of any other agent even on the same model.
- `format_rate` distinguishes `312.8` (provider-confirmed), `≈ 312.8` (local estimate) and
  `—` (insufficient data), including low decimal rates (`≈ 0.10`).

## Verification (local, recording/controlled-clock only)

- `cargo test --locked -p rc-runtime --lib generation_telemetry` — **10 passed, 0 failed**:
  rates 0.1/0.5/1.4/20/150/300/1000 tok/s live before completion; 30s tool wait excluded
  from active time; reasoning before visible text with separate TTFT/first-visible and no
  double count; missing provider duration/token fallback estimates; adaptive silence pause
  preserving last rate and resuming without the gap; keep-alive/irregular blocks; two
  independent instances of the same model; interruption preserves partial stats; exact vs
  approximate vs unavailable formatting.
- `cargo test --locked -p rcommander --lib chat_usage_` — **2 passed** (updated tests no
  longer expect `live.rate == None`; missing-count test still proves no invented rate).
- `cargo test --locked -p rcommander --lib live_usage_reports_a_rate_before_completion_and_keeps_it_after_stop`
  — **1 passed**: chat poll path receives timestamped events, reports a live rate before
  `Done`, then preserves stats as `Interrupted` after stop.
- `cargo test --locked -p rcommander --lib two_room_agents_keep_independent_generation_statistics`
  — **1 passed**: two room agents on different models keep separate counters.
- Existing focused suites: `model::chat` 349/0/12, `model::room` 29/0/1,
  `ui::room_window` 7/0, `ui::chat_window` 49/0, `rc-llm` 72/0/1, `rc-i18n` 68/0.
- Full local gates are recorded in `ImplementationStatus.md` and `DevelopmentHandoff.md`.

No paid provider requests were made and no production Ollama/Strata configuration was read
or changed.

## Deliberately remaining / limits

- A dedicated clickable task-board/detail dialog for the full statistics was not added; chat
  and room expose the breakdown as localized hover text plus the public
  `chat_usage`/`room_generation_usage`/`generation_usage_details` API for a future surface and
  benchmark aggregation.
- The local character estimate is a qualified approximation until provider usage arrives; it
  never claims to be exact GPU inference time.
- Provider-specific streaming token counts (where a provider emits them mid-stream) are not
  parsed yet; the tracker uses provider totals at round completion.
