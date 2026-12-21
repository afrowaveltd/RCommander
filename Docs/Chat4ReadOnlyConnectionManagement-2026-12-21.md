# CHAT.4 — managed read-only GitHub connection (2026-12-21)

## Delivered

- `rc_core::github_connection`: owner-scoped `GitHubScope` metadata: stable id, owner label,
  connection label, endpoint, repository allowlist, typed `GitHubRead` permission set,
  wallet `token_account` reference, enabled/revoked state and monotonic grant revision.
  Legacy `research.github` entries normalize in place without copying secrets or broadening
  their repository/secret scope.
- `rc_research::GitHubConnectionService`: headless add/inspect/edit/revoke/reconnect and
  wallet-token storage with owner checks, validation, revision bumps, status and no secret
  readback. `GitHubConnectionGate`: shared runtime revision gate; every GitHub request checks
  the connection/repository/read grant before sending and rechecks the exact revision after
  the answer arrives; a mismatch or revocation withholds the answer (`github.grant_revoked` /
  `github.read_not_permitted`).
- `AppResearch` uses the shared gate, resolves the endpoint/repository/read set and wallet
  token from the current gate snapshot for each call, and therefore supports revocation
  while a read is pending, revocation between the PR and checks requests, account replacement
  with a new revision, and blocks further requests after revocation. Token lookup is live
  through the model wallet; settings, errors, evidence, logs and UI readback never contain it.
- Model-side `GitHubConnections` + Options → **GitHub** page: owner/status/revision, label,
  endpoint, repository allowlist, wallet reference, write-only replacement token, permitted
  read checkboxes, Save, Check configuration, Revoke, Reconnect and GitHub attribution.
  Fields are localized in EN, CS and AR; settings persist across restart.

## Safety and scope

Read-only only: no issue/PR write, comment, merge, release or workflow tool. Existing
`research.github.token_account` stays a wallet reference. A revoked connection remains
stored for inspection but rejects all requests until reconnect; reconnect requires the
wallet secret. A read never turns a green check into a write permission. Native Windows UI
and a real account revocation against a live connector were not exercised in this slice.

## Evidence

- Mock-boundary tests: connection service owner/validation/revoke/reconnect/token non-leak;
  revocation/account replacement fences and answer withholding; read permission refusal;
  host-level two-user isolation and pending revocation; model legacy migration, persistence,
  restart, revoke/reconnect and wrong-owner refusal; Options tab renders (EN/CS/AR keys).
- Next: issue/PR write receipt boundary, merge as separate permission, room participant
  isolation and native Windows/UI acceptance. CHAT.4 remains partial.


## Review follow-up (2026-12-21)

- `GitHubScope.reads` is now `Option<Vec<GitHubRead>>`: a missing legacy key
  normalizes to all reads, while an explicit empty set (`reads = []`) remains a
  real deny-all permission set across serialization and restart. Create/edit
  drafts with no reads are refused instead of expanded; such a stored
  connection shows `NoReads`, `Check configuration` refuses it, and its gate
  returns `read_not_permitted` for every read.
- Every request in a multi-step operation is pinned to the revision captured by
  that operation and rechecks the exact read permission before sending and after
  the answer; permission edits, account replacement or revocation mid-operation
  withhold the answer and stop later requests at both the adapter and host
  boundary.
- `github_connection_save` builds and validates a candidate and writes the
  wallet token before changing settings or the live gate. A failed wallet write
  leaves settings, revision and active permissions unchanged; a new connection
  creates no configuration or gate.

Regression tests cover create/edit rejection of empty reads, explicit-empty
serialization/restart and deny-all gate, multi-step permission edit withholding,
and failed wallet writes for existing and new connections.
