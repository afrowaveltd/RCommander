# Hugging Face hardware and measured installation probe (HF.5)

Owner direction, 2026-12-24. Priority 4/5 follow-up: measured vs estimated local
performance without inventing numbers.

## What changed

- `rc-huggingface::register`:
  - `BenchmarkSample { prompt_tokens, answer_tokens, elapsed_ms }` and
    `InstallationProbe { runtime, model, samples, total_ms, at, cancelled,
    max_tokens, answer_tokens_per_second_tenths }`.
  - `InstallationProbe::from_samples` computes the median **answer** tokens/s only
    from samples where the backend actually reported a token count; otherwise the
    median is `None` and only wall time is kept.
  - `RuntimeBinding.last_benchmark` persisted locally (serde default, ignored in
    older files), separate from `last_test`.
- `model/hf_register.rs`:
  - `HfRegisterBackend::benchmark` boundary; production Ollama backend times one
    `OllamaProvider::chat` call and passes through `reply.prompt_tokens` /
    `reply.answer_tokens`; llama.cpp/Strata report a typed unsupported key rather
    than fabricating a measurement.
  - `hf_register_benchmark(binding_id)` runs on a `rc-hf-benchmark` worker: at most
    3 short generations (32 output tokens each), and checks a cancellation flag
    before every sample. `hf_register_cancel_benchmark()` requests cancellation;
    the in-flight sample finishes, later samples are skipped and the probe is
    stored with `cancelled = true`.
  - Result is persisted to the binding record and identity-fenced on owner change.
- Desktop UI (`ui/hf_register_view.rs`):
  - per-binding **Measure performance** / **Cancel measurement** with spinner;
  - measured line: `X answer tokens/s (median of N short generations)` when token
    counts exist, otherwise wall time only with an explicit explanation;
  - cancelled note, Advanced total wall time, and a permanent note that this is an
    **installation performance probe, not a standardized model quality score**;
  - the existing review card shows the estimated memory need and RAM/VRAM fit, so
    estimate and measurement are visibly labelled separately.
- Localization: 11 new EN/CS/AR keys in both locale trees.

## Verification

- `cargo test --locked -p rc-huggingface`: **36/0** (new probe median/cancellation
  unit test included).
- `cargo test --locked -p rcommander --lib model::hf_`: **30/0**
  (new `model::hf_register` **3/0**):
  - registration/test prompt flow also runs the 3-sample probe on the recording
    backend (12 answer tokens / 500 ms → 24.0 tokens/s) and verifies persistence;
  - a slow recording backend proves cancellation stops before further samples,
    `cancelled = true` is stored and the UI message key is set.
- `cargo test --locked -p rcommander --test i18n_keys`: **5/0**.
- clippy `-- -D warnings` clean for rc-huggingface (all targets) and rcommander
  (lib + tests).

## Deliberately not done / unverified

- No live measurement was run against the machine's production Ollama store.
- The probe is intentionally not the Phase 45 standardized capability workload;
  connecting Phase 45 evidence to recommendations remains a separate step.
- llama.cpp live benchmark/prompt adapter remains unimplemented/unverified and
  returns a typed message; Strata likewise.
