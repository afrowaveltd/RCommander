# FamilyHouse — model household management and intelligent cleanup

**HOM.1–HOM.5 · Owner direction · 26 December 2026 · Planned (rules accepted, not implemented)**

Extends Phase 45 (RC Model Benchmark, model identity, community tuning) and the Model Library.

## Most important owner rule

**Model cleanup is an explicitly requested operation.** During ordinary RCommander usage:

- show available models and respect existing user selections;
- do not continuously evaluate model usefulness;
- do not initiate unsolicited cleanup, automatic qualification tests, deletion or repeated
  removal recommendations;
- passive operational measurements may be reused only when already collected for normal
  accounting, diagnostics or resource management;
- cleanup analysis starts only when the user requests it;
- by default no model is deleted without explicit owner confirmation.

## Cleanup analysis (owner-requested)

Optional analysis of: exact duplicates, duplicate references, alternative quantizations,
different generations of the same model, functionally overlapping models, installed but unused
models, rarely used models, actual measured performance, recoverable disk space (accounting for
shared artifacts and provider storage), reinstallation availability, existing model bindings,
unique capabilities, offline usefulness.

Usage evidence: installation date, last known use, active days, frequency, completed tasks,
measured inference quality, measured performance, current hardware, relevant preferences.
**Unknown usage history is not zero usage.** A model used once yesterday differs from one used
once six months ago. New models get a configurable grace period (14 days suggested, not
mandatory).

The user may ask for a target: free ~10 GB, ~50 GB, ~100 GB, a custom amount, or show all
reasonable candidates. Report actual recoverable storage, not a naive sum.

## Model size rules (essential)

Parameter size from actual model metadata where available (MoE: distinguish **total** from
**active** parameters explicitly). Unknown size is **never** permission to apply a penalty.

| Size | Rule |
| --- | --- |
| Below 10B | Consider **only** duplicates or genuine functional redundancy. Never recommend removal for poor generation speed, slow first-token latency, or inactivity alone. Do not penalize low-end hardware: a small model at 1 token/s on an old office PC may be the user's only practical offline assistant. Performance may still be measured for scheduling/diagnostics but must not influence cleanup decisions. |
| 10B to below 30B | Configurable performance preferences; no arbitrary universal minimum. |
| 30B and above | Configurable initial threshold ~3 tokens/s for interactive code generation as a preference/evaluation signal only; consider actual use, alternatives and specialist capabilities; never auto-delete below it. Interactive and background workloads are evaluated separately (a slow model can be useful for unattended analysis). |

## Local and cloud models

A newer cloud model does **not** automatically replace an older local model. The user controls
the local model; cloud availability depends on connectivity, account, credits, policy, privacy
permissions and external availability. Evaluate local and cloud capabilities separately.
Optional strategies: Local First, Balanced, Cloud Assisted. A usable cloud alternative may
influence the practical value of a very slow large local model, but any resulting loss of
offline capability must be disclosed.

Optional **Offline Readiness** analysis: a local HTTP endpoint does not prove local inference —
evaluate where the actual weights and execution reside (reuse `rc-core::locality` evidence).

## Real qualification tests (HOM.3, voluntary)

When apparent duplicates cannot be judged confidently, the owner may request a real comparative
qualification test using representative tasks: coding, code correction, instruction following,
Czech understanding, English understanding, structured output, tool-use compatibility,
technical reasoning, translation, and detection of incorrect assumptions.

- Compare under equivalent reasonable conditions; prefer executable correctness checks and
  deterministic evaluation.
- If AI judging is used, anonymize candidate identities and reduce position bias; never rely
  only on subjective AI scoring.
- Respect the under-10B performance exclusion.
- Preserve complementary strengths; a newer generation is not automatically better (a new
  generation may be twice as slow with no meaningful gain in the user's workload). Users may
  keep older generations intentionally.

Evaluation records persist after a model is removed: identity, version/quantization, hardware,
tasks, results, strengths/weaknesses, reason for removal, replacement, recovery information.

**Never remove an agent's identity, SOUL, memory, history or knowledge merely because its
inference model was removed.**

## Acceptance tests required

Explicit confirmation; recent-model grace period; under-10B rule; newer-but-slower generation
kept; local vs cloud distinction; cleanup only on request; shared artifact recoverable-space
accounting; records preserved after removal.

Status: rules accepted and documented; no analysis/qualification engine implemented yet.
