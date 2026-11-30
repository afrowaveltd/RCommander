# Agent workspace and Git safety — acceptance requirement (2026-11-30)

Status: owner-directed acceptance requirement, partly implemented. This extends
the existing contracts without adding a second engine. Stable item IDs are
`AG-01`–`AG-06`; each names the phase that already owns the mechanism.

Origin: during the Phase 37.3 session an agent ran `git reset --hard` while the
working tree held uncommitted integration work and destroyed it. The work was
rebuilt from context and re-committed, but the incident shows that "the agent
knows what it is doing" is not a control. The requirement below turns the lesson
into something a test can check.

## Requirement

An agent that develops software in this repository must operate in an
appropriately isolated workspace, and every potentially destructive Git operation
it performs must be mediated by the existing authorization and evidence
machinery. Mistakes and their corrections become durable evidence rather than
private embarrassment.

| ID | Requirement | Owner in the existing architecture | Status |
| --- | --- | --- | --- |
| AG-01 | Each agent operates in an appropriately isolated workspace: its own branch and, where two agents share a checkout, its own `git worktree`. A dirty tree belonging to one agent is never reused or cleared by another. | Phase 25.1–25.10 `SessionStore` / working copies; Phase 21.5 portable technician profile | partly implemented (branch per assignment; worktree use is a documented practice, not enforced) |
| AG-02 | A recoverable checkpoint exists and is verified **before** an approved destructive action. The checkpoint records repository, branch, `HEAD`, dirty state and time, is written atomically and is read back before the operation runs. A checkpoint that cannot be verified fails the operation. | Phase 32.1–32.2 checkpoint references; Phase 25.7–25.8 verified drain and safe point | implemented for the application's branch switch and branch create (`model::checkpoint`) |
| AG-03 | Denied operations produce no filesystem and no repository change. A refused authorization, a failed checkpoint or a cancelled approval leaves the working tree exactly as it was. | Phase 16.0f–16.32 policy and tool broker; Phase 15.8 Git write operations | implemented for the guarded Git commands; the general rule already holds for the policy engine |
| AG-04 | Recovery is tested rather than assumed: a test performs the destructive step and then the documented recovery, and asserts the repository is back at the recorded state. | Phase 15.8 DoD, Phase 32 workflow DoD | implemented (`checkpoint::tests::recovery_from_a_recorded_checkpoint_actually_restores_the_branch`) |
| AG-05 | Agent mistakes and corrective actions become durable evidence for the existing evaluation and improvement tracking, with the original task, the failure mode and the corrective diff linked. No private context or secret in the record. | Agent Feedback Registry (Phase 37, owner decision R7); Phase 36 evidence | planned — the Feedback Registry exists as a contract, not yet as a running queue |
| AG-06 | Git operations that an agent performs **through the application** are authorized by the same broker and policy as any other effect, and are audited. Nothing may reach a repository write path around the broker. | Phase 16.32 tool broker, Phase 16.36 egress/broker, Phase 15.8 | implemented for the branch commands and push (existing `evaluate` path); a per-operation capability token is not yet introduced |

## What is deliberately not built

- No second checkpoint engine, task scheduler or workspace store. `AG-02` records
  one file per destructive step and leaves durable session/checkpoint state to
  Phase 25 and Phase 32.
- No automatic stashing or automatic commit before every operation. Silently
  committing on the owner's behalf would be a different kind of harm.
- No claim of crash or power-loss recovery. The checkpoint is a record, not a
  filesystem transaction; `Docs/OwnerDecisions-2026-11-29.md` R5 and the Phase 25
  contract already scope that separately.

## Acceptance evidence required before this is "done"

1. A test per guarded destructive command that (a) records the checkpoint,
   (b) performs the operation, (c) performs the documented recovery and asserts
   the recorded state.
2. A test that a checkpoint failure leaves the repository untouched and reports
   why.
3. A test that a denied or revoked grant performs neither a repository nor a
   filesystem change.
4. A record in `ImplementationStatus.md` naming the exact commands, counts and
   platform, and marking AG-01 and AG-05 as still open until they are real.

## Operator practice (the part no code can enforce)

- Commit each verified slice; do not carry large uncommitted work.
- Look before you leap: `git status --short` before any structural Git command.
- Never discard someone else's uncommitted work; ask the owner.
- Report a data-loss incident immediately, with what was lost and what was
  recovered.
