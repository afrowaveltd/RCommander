# Bootstrap Agent grounding and practical qualification (2026-12-25)

## Layer separation

`rc_runtime::bootstrap_qualification::bootstrap_grounding_block` builds an
explicit request block from application-owned data only:

- **Application-verified facts** from `SystemInventory` (summary, available
  RAM, CPU cores, GPU entries/VRAM, disk count; unknown values stay unknown).
- **Deterministic limitation/recommendation** from `RecommendationOutcome`
  (candidate, licence, runtime/backend, threads, context, memory, storage,
  download size, or the exact memory/storage/platform limitation).
- **Model explanation** is marked as the only layer the model may produce; any
  number or step not listed above must be labelled a proposal requiring
  verification.

`chat.rs` appends this block to the system request only while the conversation
has an active Bootstrap Agent specialization; the persisted profile remains the
unchanged narrow contract. With no inventory or recommendation, the block
forbids guessing and points to the deterministic wizard instead. The wizard
itself never depends on model output and continues to show localized
deterministic facts and explanations when a model fails.

## Practical capability suite

`bootstrap_qualification::bootstrap_practical_suite()` is a small versioned
(version 1) five-case check reusing the existing local generation path — no
second model catalogue or benchmark subsystem:

1. instruction following (`READY`),
2. user language (short Czech sentence, rejecting a verbatim prompt echo),
3. structured data (strict `{"ok": true}` JSON),
4. admitting uncertainty about unavailable disk space without inventing a
   number,
5. a simple bounded technical recommendation (1–4 threads for a 4-core CPU).

`run_bootstrap_qualification` records every case pass/fail; generation errors
are failures, never passes. During the Verify step the backend's optional
`qualify` hook runs the suite against the loaded server before handoff; an
absent report never blocks setup, and a failing report is persisted in the
BootstrapRun journal and shown in the wizard with a localized note that the
guide stays fully usable through deterministic explanations.

## Real measurement (SmolLM2-360M-Instruct Q8_0, CPU)

Reusing the already approved local model (no new download) through the opt-in
real test produced:

- `REAL_QUALIFICATION: 3/5 passed`, failed capabilities:
  `uncertainty_admission`, `basic_technical_recommendation`.
- Runtime metrics unchanged: 24 answer tokens, first token 117 ms, 455 ms
  total, ~52.7 tok/s, RSS ~502 MiB; reload 4 tokens/120 ms; 0 GPU devices,
  CPU fallback only.
- The suite's evaluators include regression assertions for the previously
  observed weak-model failures (thread count 128, verbatim Czech echo,
  invented disk capacity).

## Verification

- `cargo test --locked -p rc-runtime --lib bootstrap_qualification`: 4 passed.
- `cargo test --locked -p rc-runtime --lib bootstrap_run`: 9 passed.
- `cargo test --locked -p rcommander --lib model::hf_bootstrap`: 7 passed.
- `cargo test --locked -p rcommander --test i18n_keys`: 5 passed.
- Focused strict Clippy clean (re-run before commit).
- Real opt-in model test re-run with the suite appended (no download).
