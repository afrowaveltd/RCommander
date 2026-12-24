# RC Agent Browser and Web Research

Owner direction, 2026-12-24. Planned extension of STAB.5 / SELF.4 and the
[previewer](Previewer/en.md). [Roadmap](../ImplementationPlan.md).
Keep the existing research hardening gates. These are acceptance criteria,
not current capabilities. HF downloads do not depend on browser automation.

## AB.1 — A background session the owner can inspect

A user asks an agent to find the version of a library that supports a feature.
Prefer an approved API or document fetch. Escalate to a rendered page for
interactive content, then to visual navigation when useful. Record the route
and return the answer with source URL, retrieval time and supporting passage.
Distinguish a blocked page, incomplete exploration and no matching evidence.

Define a small backend interface for opening a session, navigating, observing,
performing a typed action, suspending and closing. Start with a deterministic
offline fixture. Evaluate installed headless Chromium on Linux and Windows,
without requiring a browser for file management. Evaluate native WebView
separately for the embedded view. Keep passive F3 preview isolated from
interactive sessions. Report missing capabilities and offer setup explicitly.

Default to hidden rendering with a visible Task Board activity indicator.
No focus theft or OS mouse/keyboard injection. Show agent, task, current
origin, page count, elapsed time and last action. Allow a live view, separate
window, pause, human takeover, explicit return, stop and session disposal.
Takeover fences queued actions before accepting human input. Reobserve on
return. Hidden and visible modes share the same session and permissions.

## AB.2 — Boundaries before live navigation

- Bind each isolated profile to owner, project, task and agent. Default to
  ephemeral data. Never attach to a personal browser or import cookies.
  Optional persistent or shared sessions require explicit scoped consent,
  participant checks, one active controller and revocation. Keep credentials
  and raw cookies out of prompts, screenshots for models, logs and checkpoints.
  Suspend capture for owner authentication and sensitive input.
- One reviewed public research grant should cover routine reading across
  permitted sites without prompting per click. Enforce existing egress policy
  at the browser network boundary, including redirects, frames, subresources,
  workers, WebSockets and popups. Verify containment with a recording proxy
  and denied destinations. If equivalent enforcement is unavailable, disable
  live browsing for that backend. No direct egress fallback. Restrict local
  files, private networks, clipboard, devices and external handlers separately.
- Treat rendered text, DOM, images, downloads and model actions as untrusted.
  Enforce policy outside the model. Require distinct authority for authenticated
  data, uploads, downloads, sending, publishing, transactions and execution.
  Bind approvals to the exact target, action, data and current revision.
  Pause for ambiguous effects, login, CAPTCHA or restricted access. Use
  Agent Inbox for decisions. Never bypass site controls.
- Local visual inference by default. Remote screenshots or page content require
  reviewed disclosure to the actual recipient. Block sensitive frames when
  safe masking cannot be established. Bound steps, tabs, bytes, time, cost
  and repeated actions. Explain stops and preserve authorized progress.

## AB.3 — MolmoWeb2 and scheduler integration

Use [Ai2's reference implementation](https://github.com/allenai/molmoweb)
and [Ollama model instructions](https://ollama.com/library/molmoweb2) to
verify the current prompt, action vocabulary and coordinate convention.
Keep adapters replaceable. Start at 1280 × 720, record viewport, scroll,
scale, tab, frame ID and navigation revision. Reject stale, malformed or
out-of-bounds actions. Reobserve after navigation or layout change.
Compare 4B and 9B on identical fixtures if installed. Report success, false
actions, latency and peak memory. Do not promise VRAM fit or auto-pull weights.

Delegate through AgentScheduler. Release inference capacity during page loads,
backoff and user waits. Use WaitService, checkpoint, lease fencing, actual
usage and receipts. Check authorization at execution and delivery. On restart
revalidate identity and page state. Never replay an uncertain external effect.
Close the browser process on stop or expiry and clean ephemeral profiles.

## AB.4 — Evidence and acceptance

Index only permitted excerpts and metadata under existing project visibility
and retention rules. Include canonical source, timestamp, content digest,
version and citations. Revalidate freshness, handle changed or withdrawn
content and enforce revocation on lookup. Support purge. No default screenshot
archive. Keep private observations out of public room summaries.

Test first using a local documentation site with JS tabs, scrolling, a stale
button, redirect, injected instructions and a simulated submission. Prove a
second task runs during waits, takeover blocks clicks, revocation blocks
delivery, two owners cannot share state, and crashes never double-submit.
Exercise hidden → inspect → takeover → resume → stop on Linux and Windows.
Verify EN/CS/AR, keyboard access, bounded memory and clean process shutdown.
Record real GUI evidence separately from mock and render tests.
