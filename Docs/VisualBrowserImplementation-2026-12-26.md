# Visual browser observation, masking and evidence (2026-12-26)

Status: implemented and locally verified on real Chromium (Microsoft Edge 143 as the
installed Chromium runtime on this Windows host; Google Chrome itself is not installed
here). Live MolmoWeb2 model inference and the visible-window UI remain outstanding.

## What was completed

### Phase 0 synchronization
- Reviewed and merged PR #100 (`f27deeeb`) into `main`, then deleted the merged
  `codex/browser-visual-loopback` branch locally and on `origin`.
- Fixed a real desktop integration defect found during review: when a browser operation
  completed, the desktop scheduler model was not woken until the next repaint. Commit
  `72b7ae97` wakes `AgentFlow` on browser worker completion and keeps waiting tasks
  resumable. Covered by `agentflow::tests::desktop_scheduler_wakes_when_a_browser_operation_completes`,
  now executed against a real Chromium binary (previously skipped when Chrome was absent).

### Priority 1 — visual browser observation pipeline
- `ObservationMode` supports `automatic`, `dom_only`, `accessibility_tree`,
  `dom_and_accessibility`, `hybrid` (multimodal) and `screenshot` modes.
  `choose_observation_mode_for` verifies model vision capability, privacy permission and
  remaining context capacity; text-only models always fall back to structured
  DOM/accessibility observations instead of failing.
- Automatic mode avoids an unnecessary screenshot when structured data is sufficient and
  selects visual fallback for complex pages, failed actions, unforced visual tasks or
  unhelpful structured data. Grounding-only models without tools can use screenshot-only.
- `BrowserBackend` exposes an optional `capture_visual` capability; fixture backends
  implement structured visual observation and ChromeBackend implements real capture.
- Real Chrome visual capture now reads viewport geometry dynamically instead of requiring
  one fixed 1280×720 / DPR 1 / zoom 1 window. It records CSS viewport size, device pixel
  ratio, visual-viewport zoom, scroll offsets and screenshot dimensions. Freshness checks
  compare revision, URL, scroll, viewport geometry and frame digest; a changed viewport,
  scroll position or DOM/layout invalidates stale model coordinates.
- Accessibility tree nodes carry CSS bounding boxes when Chrome can provide them
  (`Accessibility.getFullAXTree` + `DOM.getBoxModel`, bounded to 64 geometry lookups per
  observation).
- Visual actions in the shared browser tool protocol:
  - `visual_observe { mode? }` — masked observation, image-token estimate and evidence ID;
  - `visual_click { x, y, revision }` — 0..1000 model-space click checked against the
    latest screenshot revision and frame freshness;
  - `type_focused { text }` and `press_key { key }` for keyboard workflows after a visual
    click. Supported keys include Enter, Tab, Escape, Backspace, Delete, arrows,
    PageUp/PageDown, Home/End, Space, single characters and Control/Alt/Shift/Meta chords.
- Protocol instructions in `agent_provider.rs` document the new actions; scheduler tracks
  estimated image tokens separately in `AgentTaskRecord.estimated_tokens` and includes
  them in regeneration handoff budgets as `estimated_tokens=...`.

### Priority 1.5 — masking before provider/storage/logs
- Structured masking (`visual::mask_sensitive_text`, `is_sensitive_label`,
  `mask_visual_observation`) redacts password/token/secret/API-key/OTP/CVV card values,
  card-number sequences, e-mail addresses and PEM private-key blocks from DOM text, title,
  element labels and accessibility labels. Sensitive element labels become `[masked]`.
- Pixel masking in ChromeBackend injects opaque fixed-position overlays over password,
  email, telephone, autocomplete `cc-*`/`one-time-code`, filled form fields and elements
  containing sensitive keywords before capture, waits for layout, captures, then removes
  the overlays. Pages containing iframes/frames/objects/embeds are refused for visual
  capture because cross-origin pixels cannot be masked reliably.
- Public visual capture is allowed only for explicitly allowed HTTPS origins; loopback
  fixtures remain gated by `allow_loopback_fixtures`. Blocked pages are refused.
- The screenshot bytes sent onward are already masked; raw pre-masking pixels never enter
  observations, appendices, evidence or logs. The masked screenshot itself is not put in
  the text appendix.

### Priority 1.6 — evidence retention (AB.4)
- `BrowserEvidenceStore` in `browser_evidence.rs` stores metadata, page URL/title,
  observation generation/mode, DOM/accessibility digests, optional digest of masked
  screenshot bytes, masking report, source reference and a short masked excerpt.
- Raw page text, raw screenshots, base64 images and credentials are never written.
- Unchanged observations reuse the existing evidence ID instead of duplicating entries.
- Retention defaults: 256 entries, 7 days, 240-character excerpt; configurable through
  `EvidenceRetention`. Explicit owner actions delete one entry or all entries for a task;
  profile directories are separate ownership boundaries.

### Priority 1.3/1.4 — provider-neutral visual helper interface
- `visual_provider.rs` defines `VisualProvider`, `VisualHelperRequest/Reply`,
  `VisualHelperAction` and `VisualUsage` (separating reported usage from estimated usage).
- `MolmoWeb2Provider<T: VisualCompletionTransport>` implements the documented
  `allenai/molmoweb` protocol (`agent/molmoweb2_vllm.py`, read 2026-12-26): system message
  `molmoweb`, goal pair + at most 30 past steps, newest user turn with screenshot data URL
  plus `\n` + URL/observation/`Here is the next screenshot...`, 0..1000 coordinates and a
  `<tool_call>` to `computer_use`. Supported actions: left_click, key, type, scroll,
  visit_url, history_back, wait, terminate; malformed/unsupported actions are reported
  explicitly rather than silently mis-executed.
- Network transport is deliberately a trait boundary so the model call must use an
  approved, brokered provider connection rather than an unapproved raw client.

## Tests and evidence (2026-12-26, Windows, Edge Chromium via `RC_CHROME_PROGRAM`)
- `cargo test --locked -p rc-runtime --lib visual::tests` — 5 passed.
- `browser_evidence` — 4 passed.
- `visual_provider` — 4 passed.
- `browser_chrome::tests::visual` — 2 passed, including real Chromium pixel-masking:
  decoded masked PNG shows dark opaque pixels over the password input and sensitive text
  line while ordinary background pixels remain unchanged.
- `browser_tool` — 6 passed, including real Chromium end-to-end:
  `visual_observe` (hybrid, masked screenshot, estimated image tokens, evidence),
  `visual_click` (model-space center clicks the real button), stale revision replay is
  refused, and a subsequent observation sees the button text change to `Selected`.
- `cargo clippy --locked -p rc-runtime -p rc-core --all-targets -- -D warnings` — clean.
- Full `rc-runtime` lib suite: 584 passed; 4 proxy/environment tests failed locally on
  this host's Windows system-proxy configuration (see handoff); they pass individually.
  These are under investigation and are not caused by the visual changes.

## Honest gaps
- No MolmoWeb2 weights are installed locally (`ollama list` has no molmoweb2); downloading
  a large model requires owner approval, so **live model inference was not verified**.
  The protocol codec/provider is tested with a recording transport.
- The production transport connecting `MolmoWeb2Provider` to an admitted provider session
  is not yet wired; callers must supply it. Text/DOM visual modes already work without it.
- Pixel masking covers sensitive form fields and leaf text nodes matching sensitive
  keywords; arbitrary secrets rendered inside images/canvas or split across many DOM
  nodes cannot be pixel-masked reliably. Iframes are refused rather than approximated.
- A visible Chromium window option (`agent.browser.visible_chrome` checkbox) and
  owner watch/takeover controls came with the merged PR #100 integration; hidden headless
  sessions and owner-return/lease fencing were already present. Live visual-window
  verification with MolmoWeb2 remains untested.
- Other observation modes (DOM-only/AX) on real Chrome are covered by code and tool tests;
  full accessibility geometry on complex public pages has only fixture-level verification.

## Sources
- Official MolmoWeb repository (AllenAI): `https://github.com/allenai/molmoweb`,
  `agent/molmoweb2_vllm.py` and `agent/actions.py` (read 2026-12-26).
- Repository `Docs/VisualBrowserPlan-2026-12-26.md`, `Docs/AgentBrowserMultiSession-2026-12-26.md`,
  `Docs/AgentBrowser-2026-12-24.md` (AB.4).
