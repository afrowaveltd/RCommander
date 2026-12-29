# Live local-model validation — consultation series (Milestone 2E.8)

Date: 2026-12-29
Scope: optional live validation with locally available inference only; no paid/cloud provider,
no Hermes profile modification, no model download, no new service and no network listener.

## Environment

- Host: Windows 11, existing local Ollama daemon at `127.0.0.1:11434`.
- Model: `granite4.1:8b` (local Ollama model, already installed; `think: false`, temperature
  0.25, fixed per-call seeds; no `:cloud` model used).
- Binary: debug `rcommander` binary, isolated temporary profile
  (`RCOMMANDER_CONFIG_DIR`), real on-disk SQLite, real `rcommander external-mcp` child process,
  real `rcommander consultation-series` and `rcommander external-sessions` CLI processes.
- Synthetic case (no private data): two witness statements place a courier on the same night
  at 21:15 and 21:40; a ledger records payment at 21:30. Positions: `single_visit`,
  `two_visits`, `record_unreliable`.

## Procedure (reproducible)

1. Request and owner-approve two external sessions with only
   `external.consultation.receive` through the stdio MCP adapter and external-sessions CLI.
2. Owner creates a 2-participant independent series with `--max-rounds 2` through
   `consultation-series create --confirm`.
3. Each participant reads its own sealed invitation from `rc_agent_inbox`, answers from the
   shared context using a fresh local Ollama completion (no chain-of-thought requested), submits
   `rc_agent_respond` (answer + position) and a sealed structured result via
   `rc_consultation_series submit_structured_result`.
4. Owner discloses round 1. Participant alpha registers its explicit concern as an
   `open_question` finding via `rc_consultation_series register_finding`. Participant beta
   reviews that finding with a local-model-chosen review outcome and explanation.
5. Owner starts round 2 (`start-next`). The receipt contains a snapshot id/version and the
   new finding id; invitations explicitly request review. A participant reads the snapshot
   (`section=findings`). Both participants independently reconsider and answer round 2 from the
   disclosed round-1 record, the finding and beta's review, then record explicit position
   evolution (`maintained`/`revised`).
6. Owner discloses round 2, reads the deterministic summary, completes the series and shuts the
   MCP process down. The temporary profile and raw local model outputs are not committed.

## Observed result (sanitized)

- Round 1: alpha `single_visit`; beta `single_visit`. Both explained the 21:30 ledger entry as
  consistent with one visit; both explicitly noted the unknown duration / timestamp precision as
  an open concern (real local model text, not fixtures).
- Finding: alpha's concern was registered after disclosure (`open_question`).
- Review: beta selected `supports` with a local-model explanation referencing the 21:30 ledger
  entry; alpha did not review it (review coverage remained incomplete).
- Round 2 snapshot: `snapshot_findings_total = 1`; invitations contained snapshot id, version
  and finding id (covered by deterministic tests; observed in this run).
- Round 2: both participants maintained `single_visit`; explicit position records:
  alpha `maintained` (`single_visit` → `single_visit`), beta `maintained`.
- Deterministic summary (no model inference): `rounds_total=2`, `rounds_completed=2`,
  `findings_active=1`, `review_coverage_incomplete=true`, `round_limit_reached=true`,
  `no_new_findings=true`, `positions_unchanged=true`, `unanimous_without_support=true`,
  `stable_disagreement=false`, `model_inference=false`. The service honestly flagged that the
  unanimous position had no finding-review coverage from all participants rather than
  declaring truth or consensus.
- Series completion succeeded with state `completed`.

## Interpretation and limits

This validates that real local-model responses flow through the real MCP/CLI processes,
sealing, disclosure, finding registration/review, snapshot creation/paging, position evolution
and deterministic summary end to end. It is deliberately small: two participants used the same
local model with different prompt notes (not two distinct models), one synthetic question, one
finding and two rounds. Both happened to agree, so this run does not exercise a live minority
position or a live contradiction; those paths are covered by deterministic tests including the
historical-investigation scenario. No paid inference, cloud model, new dependency, download or
configuration change was made.
