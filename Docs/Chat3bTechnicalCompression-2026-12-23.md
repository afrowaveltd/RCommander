# CHAT.3b second implementation slice — automatic technical compression wiring (2026-12-23)

This slice connects the previously added `TechnicalCompressionSettings` policy (enabled by
default, 90% trigger, 60% target) to the actual request assembly for ordinary chat (direct
and routed) and room turns. It does not replace or reimplement the existing economic
compression profiles, whole-source analysis, context indicator or transfer/privacy owners.

## Mechanism

- `rc_runtime::chat_context::project_with_technical` extends the existing history projection.
  Mandatory content is never shortened: system instructions, the complete active turn
  (including the whole analyzed workspace/document prompt), the tool-schema and tool-result
  reserve and the output allowance. Only older history is deterministically condensed using
  the existing relevance/recency group selection and exact-excerpt rules.
- The policy is evaluated with the exact arithmetic before every send: current occupancy plus
  the projected active turn; at 89% nothing happens, at exactly 90% or above or on predictive
  overflow older history is reduced toward the target occupancy (ceil target tokens; no UI
  rounding is involved). The 90% threshold is not a hard maximum: a fitting complete source
  is preserved whole even above 90%.
- If protected mandatory content alone exceeds the target, mandatory content is preserved and
  the report names `mandatory_exceeds_target` with the achievable occupancy. If the target
  leaves room for less than one complete history group while the real window still holds the
  latest group, that one recent group is kept rather than erasing all context.
- A `TechnicalCompressionReport` carries trigger/target percentages, predictive-overflow flag,
  before/after occupancy, freed tokens, target and mandatory tokens. It is reported on
  `RequestContextDiagnostics`/`ChatEvent::RequestContext` and room `RoomTurnContext`, stored
  in `ChatSession.last_compression` and exposed through the context indicator's
  `last_compression` and `freed_tokens` fields. A no-op evaluation reports freed 0 instead of
  looping; original history is never mutated, so repeated evaluation is deterministic.
- `ProjectionBudget` carries the saved policy into both chat worker paths and room turns.
  Room's existing digest step still runs; when a technical target was triggered, the digest
  result is re-projected to the target only when protected mandatory content still fits it, so
  a digest cannot silently undo the target, and a tiny protected digest is reported honestly
  instead of dropping all history.
- Economic separation is preserved: an explicit `EconomicMode::Disabled` profile still leaves
  technical protection active (proved in the room test). Turning technical compression off
  leaves the ordinary fit-to-window projection and mandatory protection intact.
- Options → Models now offers localized controls for enable, trigger occupancy and target
  occupancy, with validation on save and clamping to valid ranges. EN/CS/AR keys were added in
  both locale trees.

## Verification (local, isolated profile, no network/paid calls)

- `cargo test --locked -p rc-runtime --lib chat_context` — **9 passed, 0 failed**: existing
  projection tests plus exact 89/90/91% boundaries, target 60% shortening, mandatory-content
  preservation with achievable-target report, disabled policy, predictive overflow below 90%
  and recent-group retention under a tiny target.
- `cargo test --locked -p rcommander --lib technical_compression` — **3 passed**:
  - `technical_compression_shortens_old_chat_history_and_updates_the_indicator` (routed and
    direct): request history shortened, final occupancy <= 60%, report stored, freed tokens
    exposed by the indicator.
  - `disabled_technical_compression_keeps_a_fitting_chat_history`: disabled policy keeps
    fitting history above 60% and reports nothing.
  - `indicator_reports_last_technical_compression_and_freed_tokens`.
- `cargo test --locked -p rcommander --lib technical_compression_protects_room_context_even_when_economic_compression_is_disabled`
  — **1 passed**: economic Disabled still compresses to the technical target; technical
  Disabled keeps the fitting history.
- Existing focused suites: `model::chat` **351/0/12** (was 349/0/12), `model::room`
  **31/0/1** (was 29/0/1), `model::context_indicator` **4/0**, `ui::dialogs` **29/0**,
  `rc-i18n` **68/0**, `rc-core technical_` **3/0**.
- Full workspace/all-targets/Clippy/release gates and CI evidence are recorded in
  `ImplementationStatus.md` and `DevelopmentHandoff.md`.
- Native Windows VM (`SLAVEK-WIN11`, Rust 1.100.1 MSVC, vcpkg OpenSSL 3.5.10
  x64-windows-static-md) targeted tests on `c11122c`: rc-runtime `generation_telemetry`
  10/0, `chat_context` 9/0; rcommander `technical_compression` 4/0, `live_usage_reports`
  1/0, `two_room_agents_keep_independent` 1/0, `model::context_indicator` 4/0; rc-i18n
  68/0.
- Hosted CI for `c11122c`: Quality gates `51294672200` success (Linux workspace and
  Windows authentication guard success; opt-in jobs skipped), Linux UI regressions
  `51294672146` success. Prior P3 commit `93e36bc`: Quality gates `51288028929` and Linux
  UI regressions `51288028994` both success.

## Remaining CHAT.3b work

- Whole-source-first for small original sources, document containers (PDF/DOCX/ODT/XLSX/
  PPTX), multi-document and multimodal requests, and safe streaming/large-source handling.
- Exact serialized remote HTTP request measurement and broker/provider transport limits for
  authorized large-context inference (without bypassing the broker).
- Adaptive progressive range sizing from the live budget/tokenization and full resume
  continuity.
- Live provider-reported/tokenizer-measured accuracy upgrades and the remaining mandatory
  capacity/permission/source-change/interrupt test matrix.
- Pinned context protection (owner priority P4) will feed mandatory pinned items into
  `ContextBudgetFacts`/projection and must be preserved by this compression path.
