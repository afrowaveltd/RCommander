# Visual browser and MolmoWeb2 integration — remaining plan

Date: 2026-12-26. Status: foundations only; Priority 3 is intentionally not claimed complete.

## Existing foundations (verified earlier / on this host)

- `rc-runtime/src/visual.rs`: `VisualObservation`, `ViewportScreenshot`, `AccessibilityNode`,
  `ObservationMode` + capability-based `choose_observation_mode`, model→page coordinate mapping
  (`model_point_to_page`), `verify_action_freshness`, `VisualAction::to_browser_action`
  (`point:x,y` click), `estimate_image_tokens`, `measure_visual_context` via
  `ContextBudgetService`, and `RecordingVisualProvider`.
- `rc-runtime/src/browser_chrome.rs`: `ChromeBackend::capture_visual` collects DOM observation,
  CDP screenshot (base64, non-Debug), `Accessibility.getFullAXTree`, frame freshness key, and
  `BrowserAction::Click { target: "point:x,y" }` verifies frame/scroll before dispatching an
  input click. `BrowserSession<ChromeBackend>::capture_visual` is fenced by Active/queue/step
  limits. Existing real-Chrome test `visual_session_fences_frames_and_clicks_the_scrolled_viewport`
  passes on this Windows host. Capture is currently restricted to owner-allowed loopback visual
  fixtures (`visual_fixture_only`); public pages are refused.
- Desktop Task Board now has a **Show Chrome window** toggle so a headed Chrome session can be
  watched and taken over via the existing Takeover/Return controls.

## Remaining implementation (requires a separate reviewed slice)

1. **Real session visual capture:** extend `BrowserBackend` with a visual capture method (generic
   session + worker), return screenshot metadata/DOM/AX through `BrowserWorkerEvent`, and define
   the production privacy gate for public origins.
2. **Masking:** redact sensitive DOM/AX text and mask sensitive inputs in screenshots (password,
   payment, one-time codes, tokens) before any bytes reach a provider or are retained; test a
   sensitive-page fixture with pixel/DOM assertions.
3. **Dynamic viewport/DPI/zoom/scroll:** replace fixed 1280×720 frame metadata with CDP layout
   metrics (`devicePixelRatio`, visual viewport, page scale) and verify stale-frame rejection on
   scroll/resize/zoom.
4. **Visual provider adapter (MolmoWeb2):** a multimodal provider adapter that sends DOM/AX or
   screenshot according to capability/needs, parses model point actions, enforces freshness, and
   returns coordinates in the normalized 0..1000 space. Text-only providers keep DOM mode.
5. **Real image input accounting:** feed `measure_visual_context`/`estimate_image_tokens` into
   task/context budgets and provider cost accounting (provider-reported image tokens when
   available, estimate otherwise).
6. **AB.4 retention:** evidence index with canonical URL, retrieval time, DOM/AX digest and
   masked screenshot digest; retention/pruning tied to owner settings and never storing raw
   page text in logs.
7. **Embedded visible browser window:** a separate RCommander browser window with live frame,
   agent/user control indicator, Takeover/Return and source/evidence panel, sharing the same
   session identity/lease; context preserved on takeover.
8. **Integration scenarios:** multi-page research, permission wait, context regeneration mid-run,
   owner assignment change during load, restart while loading, two isolated agents, owner
   takeover/return, repeated regeneration (some already covered in scheduler/model tests).
