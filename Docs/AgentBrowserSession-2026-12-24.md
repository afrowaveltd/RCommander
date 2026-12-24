# Agent Browser AB.1 — inspectable background session with offline fixture

Owner direction, 2026-12-24. First slice of AB.1; live navigation stays disabled
until AB.2 containment exists.

## What changed (`rc-runtime::agent_browser`)

- **Backend interface** (`BrowserBackend`): `open(config)`, `navigate(url,
  revision, page_count)`, `observe()`, `act(typed action, revision)`,
  `suspend()`, `close()`. Typed actions only: Navigate, Click, Type, Scroll,
  Back — never script execution or OS input injection.
- **Deterministic offline fixture** (`OfflineFixtureBackend`): local docs site
  with a JS-like tab that reveals the answer ("version 4.2.0"), a text field, a
  scrollable region, a redirect, a blocked `http_403` page and an untrusted
  injected-instruction string that is carried as untrusted data and never
  executed. Allowed origins are enforced (file/javascript/other origins refused),
  pages and steps are bounded.
- **Session manager** (`BrowserSession`): owner/project/task/agent binding,
  hidden/visible modes sharing one session and permissions, revision fencing for
  stale actions, bounded queue, pause/resume, `owner_takeover` (fences every
  queued action, suspends backend, refuses agent queue/step), `owner_return`
  (reobserves and bumps revision before accepting work), cancel, stop/dispose,
  and a `TaskBoardActivity` snapshot (agent, task, origin, URL, page count,
  elapsed time, last action, mode, state, queue length, revision, step budget).
- **Evidence result** (`lookup_evidence`): explicit `Found { url, retrieved_at_ms,
  passage, content_digest }`, `NoMatch`, `Blocked { reason, url }` and
  `Incomplete { reason }` (e.g. closed session/empty query). No answer is
  invented from untrusted page text; the caller must treat instructions in page
  content as data.
- **No live network/browser process** is started. Google Chrome is installed on
  the development host but a live backend remains gated on AB.2 containment
  (egress policy at the browser boundary) and is not claimed here.

## Verification

- `cargo test --locked -p rc-runtime --lib agent_browser`: **3/0**:
  1. offline session finds the documented version with source URL, retrieval
     time, passage and content digest; no-match is distinct; hidden/visible share
     state; activity reports agent/task/origin/pages/elapsed/last action;
  2. typing, scrolling, stale-revision refusal with reobserve, redirect, blocked
     page (Blocked evidence), disallowed `file:`/external origins and step limit;
  3. owner takeover fences queued actions, blocks agent work, return reobserves
     with new revision, fresh action works, pause/resume preserves queue, stop
     disposes session and yields Incomplete evidence, second session isolation
     and missing binding refusal.
- clippy `-D warnings` clean for rc-runtime all targets.

## Deliberately not done

- Live headless-Chromium/Windows backend, Task Board UI/sidebar indicator, live
  view/separate window and human takeover UI are not implemented yet; this slice
  provides the headless contract, deterministic fixture and session semantics.
- AB.2 containment, AB.3 MolmoWeb2 scheduler integration and AB.4 evidence index
  remain next.
