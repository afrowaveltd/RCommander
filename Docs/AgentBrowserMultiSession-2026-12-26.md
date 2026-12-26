# Agent Browser — multi-session runtime, background worker and scheduler tool

Date: 2026-12-26. Status: headless runtime and Task Board slice implemented and verified;
desktop wiring of the scheduler browser tool still to do (see Remaining).

## What changed

### 1. Durable session registry (`rc-runtime/src/browser_sessions.rs`)

`BrowserSessionIdentity` binds a browser session to workload, task, project, agent and grant.
`BrowserSessionRecord` persists the identity, config, phase, revision, page count, current URL,
last action, step count and a lease `{ holder, epoch, expires_at_ms }` in
`<profile>/browser_sessions.json` (desktop Task Board) or the scheduler's own registry file.

- Only the exact live holder + epoch may renew the lease or write progress.
- A foreign live lease is refused (`LeaseBusy`); after expiry a takeover bumps the epoch
  (`LeaseFenced` for the old holder).
- `recover_after_restart` marks every live session `Interrupted`, clears its lease and flags
  cleanup; interrupted page state is never resumed or replayed.
- `mark_stopped` keeps a cleanup marker; `acknowledge_cleanup` removes the record only after the
  worker has closed the browser and removed its temporary profile.

### 2. Background browser worker (`BrowserWorker`)

One `BrowserWorker` owns one `BrowserSession<BrowserBackendKind>` on a dedicated thread. The UI
and scheduler only send typed commands (action, step, pause, resume, takeover, return,
clear-denial, refresh, stop) and read an immutable `BrowserWorkerSnapshot`; events come back
through a channel. Chrome launch, navigation, page loads, pause/resume, takeover and shutdown no
longer run on the UI thread. `agent_browser_navigate` and Task Board controls now only queue
commands; worker events are polled in the app update loop (`poll_browser_workers`) and in model
tests.

### 3. Multi-session Task Board (`rcommander/src/model/browser_board.rs`)

- `BrowserBoardState.sessions` is a map keyed by session id (`workload/task/agent`). Several
  agents/ tasks can hold independent sessions, each with its own worker, lease, denial state and
  navigation queue. Grants and denials are still shared only through the owner's explicit grant.
- The board view shows a session selector when more than one session is live; interrupted
  sessions recovered from a restart are shown with a Clean up action.
- Task Board controls apply to the active session; `agent_browser_select_session`,
  `agent_browser_stop_session` and `agent_browser_open_with` are available. A duplicate session
  id is refused instead of replacing the live session.
- On shutdown the model stops all browser workers and waits briefly for cleanup
  (`shutdown_browser_workers`).

### 4. Scheduler browser tool (`rc-runtime/src/browser_tool.rs` + `agent_scheduler.rs`)

- `ProviderAction::Browser { action: BrowserToolAction }` supports `open`, `navigate`, `click`,
  `type`, `scroll`, `back`, `observe`, `close`; the JSON protocol accepts
  `{"action":"browser","browser":{"action":"navigate","url":"..."}}` (etc.) in
  `agent_provider::parse_protocol_reply`.
- `BrowserToolService` owns one independent identity-bound session per scheduler task. Opening
  requires the exact origins explicitly allowed for that task; unknown origins return
  `BROWSER_PERMISSION_REQUIRED`, which the agent can take to the owner with an Inbox Access
  request carrying `browser.origin:<origin>` in `permission_scope`. An answered (non-reject)
  request activates only those origins for that task binding.
- Every browser action registers a durable `WaitKind::Event` in `WaitService`; the scheduler
  releases its inference slot until the worker completion event is delivered, then resumes the
  task with a bounded `BROWSER_RESULT` appendix. Untrusted page text and `untrusted_instructions`
  are included as data only, never as authority.
- Completed tasks append `SOURCES:` markdown links from the pages actually visited. Finished or
  failed tasks stop their session and schedule cleanup. A new process records and purges
  interrupted sessions; it never resumes them.

## Tests run on this Windows host (2026-12-26)

- `cargo test --locked -p rc-runtime --lib browser_sessions` — 3 passed.
- `cargo test --locked -p rc-runtime --lib browser_tool` — 4 passed (lease fencing, restart
  recovery, independent sessions/sources, protocol serde).
- `cargo test --locked -p rc-runtime --lib agent_scheduler::tests::browser` — 2 passed:
  - fixture agent opens → permission required → Inbox Access approved → navigates/clicks → cites
    source;
  - real Chrome: slow page navigation registers a wait while a second task completes on the same
    inference slot, then the first task completes with its source.
- `cargo test --locked -p rcommander --lib browser_board::tests` — 7 passed, including real
  Chrome Task Board navigation, revocation denial, Inbox restoration, concurrent sessions,
  fenced lease and restart interruption/cleanup.
- `cargo test --locked -p rcommander --test i18n_keys` — 5 passed.
- `cargo clippy --locked -p rc-runtime -p rcommander --all-targets -- -D warnings` — clean.

Note: running `cargo test -p rc-runtime --lib browser` also selects three pre-existing
`browser_egress` proxy/tunnel tests that fail on this host (unrelated module, no changes in this
slice); see handoff.

## Remaining / next steps

- Wire the desktop `build_agent_scheduler` to a persistent `Arc<BrowserToolService>` with the
  shared `EgressBroker` grant model (Chrome factory per session); until then the desktop Task
  Board uses its own Chrome/egress path and the scheduler browser tool is exercised by the
  runtime tests.
- Visual browser/MolmoWeb2 integration (Priority 3) and context regeneration (Priority 2) are not
  part of this slice.


## Follow-up (same day): visible Chrome option and additional scenarios

- Task Board browser form now has a **Show Chrome window** checkbox (`draft_visible`,
  `agent.browser.visible_chrome` EN/CS/AR). A Chrome session opened with it starts headed
  (`with_mode(false, None)`, `ViewMode::Visible`) so the owner can watch and use existing
  Takeover / Return controls without losing context; sessions stay independent and keep the same
  worker/lease/identity.
- Added scheduler scenario test **user changes the assignment while a browser page is still
  loading** (real Chrome + slow local page): `revise_task` cancels the pending browser wait, the
  agent completes the revised assignment, and the late slow-page completion cannot overwrite the
  completed task or its result.
- Added context-regeneration restart test: a new service instance on the same profile reloads
  telemetry, private handoff memory and original-history snapshot; the next renewal continues at
  generation 2.
