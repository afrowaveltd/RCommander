# Agent Browser egress, revocation and Task Board integration

Date: 2026-12-25
Scope: AB.2 network boundary enforcement and the AB.3 network-path/Task Board slice.

## Delivered changes

### Normalized network primitives and explicit loopback opt-in — `19a6cf2`

- `rc_core::network::ProxyUrl` and `OriginKey` now have dedicated unit tests
  covering scheme/host normalization, default ports (HTTP 80, HTTPS 443,
  SOCKS5 1080), bracketed IPv6 canonicalization, IPv4-mapped IPv6, malformed
  addresses, credentials/paths/queries/fragments inside a proxy authority and
  loopback classification (`localhost`, `*.localhost`, `127.0.0.1`, `::1`,
  `::ffff:127.0.0.1`).
- `rc-runtime::browser_chrome` uses `OriginKey` for origin allow-list
  comparison. Production sessions no longer have an implicit loopback
  exception: `BrowserSessionConfig::allow_loopback_fixtures` defaults to
  `false`; only explicit test configurations opt in. Visual point actions are
  refused with `visual_fixture_only` unless that opt-in is present.
- Tests: `rc-core` network tests 4/4; Chrome production-session test proves
  loopback URLs are refused by default and normalized HTTPS origins match
  regardless of path, default port spelling or host case.

### Real Chrome network path through EgressBroker — `af22f4e`

- New `rc_runtime::browser_egress::BrowserEgressGateway` is a loopback HTTP
  proxy that enforces every Chrome connection at the existing `EgressBroker`
  boundary: absolute-form HTTP requests, HTTPS `CONNECT` tunnels, WebSockets
  (upgrade through HTTP or `CONNECT`), subresources, redirects and frames.
  There is no direct-egress fallback.
- Route resolution reuses the existing proxy layer: direct, system, environment
  and manual proxy settings are preserved. Public `CONNECT` destinations go
  through the configured upstream proxy using the pinned numeric address; the
  gateway never resolves a destination itself.
- Grant accounting reports real relayed bytes through
  `AuthorizedEgress::finish_relay`; over-budget relays return a typed budget
  refusal and settle at the reserved ceiling. Grants enforce request/byte
  budgets and origin/zones at the network boundary.
- Revocation is checked on every exchange and on active relays/tunnels; an
  active streaming exchange is closed promptly. The gateway returns a typed
  stop notice with code, message and remedy (`remedy.request_grant`); Chrome
  surfaces it as `BrowserObservation.network_denial` and
  `StepOutcome::NetworkDenied`. Unrelated Chrome background probes are filtered
  by relevance to the observed origin.
- `network_restoration_request` builds a durable Inbox Access request bound to
  the owner, workload, agent, project, task, revision, scope digest and exact
  grant; approving it restores the reviewed grant.
- Chrome launch flags force the proxy for all traffic, bypass loopback proxy
  exceptions (`<-loopback>`), disable QUIC, WebRTC non-proxied UDP and
  background/network-time/phishing/translation/updater noise.
- Tests on Linux x86_64, Chrome 159.0.8154.112: at final revision
  `cargo test -p rc-runtime --lib browser_` ran 15 tests (14 passed, 1 ignored
  public smoke, 0 failed): `browser_egress` 7/7 and `browser_chrome` 7/7 plus
  the opt-in public smoke passed separately. Included:
  - `real_chrome_network_path_uses_egress_broker_and_revocation_inbox_restore`
    (real Chrome loads a fixture page and allowed script through the broker,
    navigates onward, revokes the grant, receives an understandable notice,
    asks the owner through Inbox and resumes after approved restore);
  - `real_chrome_uses_configured_manual_and_environment_upstream_proxies`
    (real Chrome with manual and environment proxy settings reaches the local
    upstream proxy and loads page plus script);
  - `connect_tunnel_uses_configured_upstream_proxy_for_public_destinations`
    (pinned numeric `CONNECT` through the configured upstream proxy);
  - gateway allow/deny, budget, manual/environment/direct route, active
    streaming revocation, tunnel revocation and restoration tests;
  - `rc-network` egress suite 61/61 including the new
    `relay_finish_settles_actual_bytes_and_refuses_an_over_budget_report`.

### Task Board integration — `877e436`, `03de0fd`

- Added `rc-runtime::browser_chrome::BrowserBackendKind` so the desktop model
  uses the same session contract for real Chrome and deterministic fixture
  tests, and `BrowserSession::refresh_clock` for live elapsed display.
- Added `rcommander::model::browser_board` and a Task Board section in
  `ui/workload_view.rs`:
  - owner can enter a permission name and comma-separated origins, allow
    browser internet, revoke it, start one real Chrome session bound to a
    project/task/agent/workload, open a URL, pause/resume, take over, return
    control, stop/dispose and ask for restoration through Inbox;
  - public origins require HTTPS; loopback origins are allowed only when
    explicitly listed; the profile must offer network access;
  - the activity row shows agent, project, task, state, current origin, page
    count, elapsed time, last action, queued count, page title/text excerpt,
    grant state and a readable stop notice;
  - answering the Inbox restoration request with approval restores the exact
    reviewed grant and clears the stop notice; rejection leaves it stopped;
  - EN/CS/AR strings in both locale trees; `i18n_keys` 5/5.
  - `rcommander --task-board` opens the Workloads window directly for desktop
    acceptance; an Xvfb :113 1280×800 run was inspected and shows the Agent
    browser controls (permission name, allowed origins, allow/revoke, project/
    task/agent/workload binding, start session, page URL/open and no-session
    notice).
- Tests: `model::browser_board` 4/4 including
  `desktop_task_board_real_chrome_loads_page_revokes_and_restores_through_inbox`:
  real desktop model and real Chrome load a local fixture page and script,
  navigate onward, revoke through the Task Board model, observe a denied
  navigation with zero origin contact, request restoration through Inbox,
  approve it (`Ano, schvaluji.`), navigate again and observe the restored page,
  then stop and dispose. Fixture-backed tests cover controls, takeover fencing,
  render and Inbox restoration without Chrome. Existing `model::agent` suite
  18/18; `ui_smoke` workload run-control regression passes after placing the
  browser section after the workload list.

### Public HTTPS smoke

Opt-in `browser_chrome::tests::real_chrome_public_https_smoke_through_egress_broker`
passed on this host (Linux, Chrome 159.0.8154.112): an owner-style grant for
`https://example.com:443` allowed a real Chrome HTTPS `CONNECT` through the
broker and the gateway, `GET /` succeeded, `Example Domain` was observed with a
non-empty body and no block notice, with `allow_loopback_fixtures = false`.
The test is `#[ignore]` and must be run explicitly with `--ignored`; it is not
part of the default deterministic suite.

## Local gate results

Revision `03de0fd` (Linux x86_64, rustc/cargo 1.97.1, Chrome 159.0.8154.112,
isolated `RCOMMANDER_CONFIG_DIR`, sequential runs):

- `cargo fmt --all --check` — exit 0.
- `cargo clippy --locked --workspace --all-targets -- -D warnings` — exit 0.
- `cargo test --locked --workspace` — exit 0; 4401 passed, 0 failed,
  52 ignored across 74 test binaries.
- `cargo test --locked --workspace --all-targets` — exit 0; 4378 passed,
  0 failed, 52 ignored across 60 test binaries.
- `cargo build --locked --workspace --release` — exit 0.

Ignored tests are the repository's intentional opt-in/live/helper cases. The
public HTTPS smoke (`--ignored`) was run separately on the same host/revision
and passed. Focused runs on the same revision: `rc-network::egress` 61/61,
`rc-runtime::browser_` 14 passed + 1 ignored (public smoke passed separately),
`rcommander::model::browser_board` 4/4, `rcommander::model::agent` 18/18,
`i18n_keys` 5/5, `ui_smoke` workload run-control regression passed.

Hosted CI installs current stable Rust (1.101.0 at this date); it reported
`clippy::try_from_instead_of_from_str` for `ProxyUrl`. `ProxyUrl` now implements
`FromStr` (with `TryFrom<&str>` delegating to it) at `c86cb29`. With the CI
toolchain installed locally, `cargo +1.101.0 fmt --all --check` and
`cargo +1.101.0 clippy --locked --workspace --all-targets -- -D warnings` exit 0
and `cargo +1.101.0 test --locked -p rc-core --lib network` passes 7/7.

Hosted Quality gates run
[51837860094](https://github.com/afrowaveltd/RCommander/actions/runs/51837860094)
on `40ccb40` completed **success**: Linux workspace (formatting, authentication
guard, model/tool contracts, workspace tests, Clippy and release build) and
Windows authentication guard all success; opt-in SFTP/snapshots/Windows test
build were skipped as expected. Linux UI regressions succeeded on `03de0fd`
(run 51833573848); later CLI/docs/`FromStr` changes are covered by the
workspace and UI smoke gates. The final docs-only commit is validated by its
own push run.

## Not done / open

- MolmoWeb2 visual prompt/coordinate dispatch, visual provider adapter and live
  model integration remain open; this slice provides the network boundary and
  desktop Activity Board prerequisites only.
- AgentScheduler/WaitService capacity release during page loads, backoff and
  owner waits is not wired here; no live model is invoked by the browser path.
- A separate visible browser window/headed desktop view and interactive live
  mirroring are not added; the Task Board shows activity, URL, title and text
  excerpt. Screenshot/image masking and AB.4 evidence indexing/retention remain
  open.
- The Task Board model currently manages one active browser session; multiple
  concurrent task sessions and lease fencing across restart need the scheduler
  slice. Grants/sessions are session-scoped and not persisted across restart.
- Chunked HTTP request bodies are refused (`501`); upstream proxy credentials
  are not accepted by the existing proxy settings layer.
- Native Windows VM acceptance was not repeated in this slice (the VM was
  unreachable earlier); Windows CI build is tracked by the hosted workflow.
