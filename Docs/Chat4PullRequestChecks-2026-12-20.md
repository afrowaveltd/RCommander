# CHAT.4 — read-only pull request checks (2026-12-20)

## Slice

The first CHAT.4 dependency-ready step — "start with reading PRs and checks" —
is now available through the existing owner-scoped GitHub connection:

- `github.pull_request_checks` accepts an approved `repository` (`owner/name`)
  and a positive pull-request `number`.
- It reads the pull request, validates its head as a 40-hex commit id, and reads
  the check runs for that exact head commit through the same egress grant and
  approved-repository list as every other `github.*` tool.
- The answer includes the pull request details with a bounded untrusted body,
  check name/status/conclusion/app/output summary, both evidence records with
  the pinned commit, content hashes, rate limit and `untrusted: true`, and
  honest pagination/truncation facts.
- The token still comes from the wallet (`research.github.token_account`); it is
  never in configuration, evidence, errors or the answer. No write, comment,
  merge, release or workflow operation is added.

## Security checks

- Unapproved repositories are refused before any socket is opened.
- The tool schema validates `number >= 1` before dispatch; the adapter also
  rejects zero independently.
- The head commit is pinned and revalidated before the check-runs URL is built;
  a missing or malformed head is a malformed-answer refusal, not a guess.
- Check output and the pull-request body are untrusted data, never permissions
  or instructions.

## Evidence

- Mock-boundary tests in `rc-research/src/github/tests.rs` cover pinned
  evidences, token non-disclosure, truncation, missing head, unapproved repo
  and tool argument validation.
- `rcommander/src/research_host.rs` tests publish and dispatch the tool through
  the application's research host and schema.
- Live read-only smoke (`RCOMMANDER_LIVE_GITHUB=1`): read public
  `rust-lang/rustlings` PR #2477 at `05d5ca52`, 8 check runs
  (`fmt`, `dev-check`, Ubuntu/macOS/Windows tests, `rumdl`, `zizmor`, `clippy`),
  both evidences pinned to the same head and marked untrusted.

## Remaining CHAT.4 work (not in this slice)

Connection management UI and per-user wallet grants, creating an issue and
preparing a PR with explicit mutation receipts, treating merge separately,
revocation during a pending mutation (with re-check/reconnect), cross-user and
cross-room account isolation tests, and the second connector fixture remain
open. CHAT.4 is **partial**; this slice adds no mutation authority.
