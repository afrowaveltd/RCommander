# CHAT.3b second slice — live cached context indicator and details (2026-12-22)

This slice adds the visible per-chat and per-room-agent context indicator requested in
CHAT.3b §9, on top of the shared `ContextBudgetService` from the first slice. No paid
provider calls were made.

## Behaviour

* **Compact badge in chat**: a clickable, frame-less line under the chat toolbar shows
  state glyph/colour and text such as `Context: 684210 / 1000000 tokens (68 %) Available:
  251790`, colour-coded for normal, elevated, near-compression, compressing and
  insufficient capacity. The state also has a glyph and localized label, so colour is
  never the only cue (accessibility/high-contrast safe).
* **Details dialog**: `Dialog::ContextDetails` lists capacity + input/output limits +
  capacity source, occupancy/usable/remaining + accuracy label, every component
  (instructions, history, documents/attachments, tool definitions, tool results, active
  draft/question, other overhead, output reserve, reasoning reserve and the shared
  generation budget actually counted), the separate technical-compression policy, last
  compression/freed tokens, separate cumulative billed usage, and the cached-estimate
  note.
* **Caching and invalidation**: `Model::context_indicator_cache` stores the measurement
  under a cheap key (selected model id/window/output, transcript line count/last length,
  draft length/last byte, turn sequence, workspace file count/bytes/source metadata,
  technical settings). Rendering reads the cache; the indicator recomputes only when
  the key changes. Source/document sizes use metadata estimates, never file reads on
  the paint thread. `refresh_chat_context_indicator` is available for explicit events.
* **Shared reasoning accounting**: reasoning is marked as inside the shared output
  budget for the indicator, so it is displayed as a component but never added twice.
* **Room isolation**: each room agent's `room_context_indicator(participant)` measures
  its own binding, model context window, visible room history and own output reserve;
  the room indicator is independent per agent. Two agents on different windows are
  tested to disagree/insufficient independently.
* **Localization**: all new labels are in EN/CS/AR in both locale trees; the rc-i18n
  key/placeholder/pack parity tests pass.

## Tests

* `cargo test --locked -p rcommander --lib context_indicator` — **3 passed, 0 failed**:
  cache hit/recompute on draft change with capacity source; state coverage and
  occupancy/overflow; two room agents with different windows have independent
  indicators.
* `cargo test --locked -p rc-i18n --lib` — **68 passed, 0 failed**.
* Workspace gates and counts are recorded in `ImplementationStatus.md` /
  `DevelopmentHandoff.md`.

## Evidence folded into this commit

* First-slice commit `7190e75` hosted CI: Quality gates run `51194727239` **success**
  (Linux workspace and Windows authentication guard; opt-in artifact/Real SFTP/UI
  snapshot jobs skipped), Linux UI regressions run `51194727203` **success**.
* Native Windows VM (`SLAVEK-WIN11`, cargo 1.100.1 MSVC, vcpkg OpenSSL 3.5.10
  x64-windows-static-md, `C:\Users\vmware\RCommander-main`) targeted tests on the
  combined tree: rc-runtime context_budget 6/0, rc-core whole read 1/0, rc-core
  technical 3/0, rcommander whole_source 2/0, rcommander context_indicator 3/0, rc-i18n
  68/0. Hosted CI for the second-slice code commit `e505cae`: Quality gates run
`51199703054` **success** (Linux workspace success, Windows authentication guard
success; opt-in artifact/Real SFTP/UI snapshot jobs skipped), Linux UI regressions
run `51199703518` **success**.

## Still not done in this slice

* Wiring the technical-compression decision into the ordinary chat/room request loop
  (history condensation to the 60% target while protecting mandatory evidence and active
  source); the policy/settings/evaluator already exist from the first slice.
* Provider-reported/tokenizer/calibrated accuracy switching from live completion usage
  (the service and labels exist; the chat indicator currently reports the deterministic
  estimate unless a call site supplies a better measurement).
* Last-compression/freed-token values are wired as None/0 until compression is actually
  applied; the UI already renders them.
* Full mandatory matrix and remote exact serialized-body expansion remain as recorded
  in `Docs/Chat3bContextBudget-2026-12-22.md`.
