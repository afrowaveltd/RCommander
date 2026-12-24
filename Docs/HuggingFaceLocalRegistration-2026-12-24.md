# Hugging Face local GGUF registration and first use (HF.4)

Owner direction, 2026-12-24. Priority 4 and the remaining plain-language guidance
from Priority 5.

## What changed

- **Verified GGUF inspection** (`rc-huggingface::gguf`): `inspect_gguf_file` /
  `inspect_gguf_bytes` check the real header magic `GGUF`, version 1–3, tensor and
  metadata counts and (bounded metadata parse) `general.architecture` /
  `general.name`. A `.gguf` file with wrong magic is `NotGguf`, an unknown version
  is `UnsupportedVersion`, a short header is `Truncated`; RAM-heavy parsing is
  capped (8 MiB prefix, 4096 entries, 1 MiB strings, array depth 8). Compatibility
  is never inferred from the file extension.
- **Runtime capability and advice** (`rc-huggingface::gguf`): `RuntimeKind`
  (Ollama, llama.cpp, Strata), `RuntimeEvidence`, `HardwareEvidence` (real
  `MemoryFacts` + `DeviceMemoryFacts`), and `advise_runtimes` produce a
  plain-language reason, RAM/VRAM fit (`Fit`), estimated memory need using the
  existing `rc_core::hardware::estimated_need_bytes` (weights + stated 15% + 1 GiB
  + context), copy-required disclosure and extra-copy bytes. Preferred order:
  llama.cpp direct reference (no copy) when available and memory fits, then Ollama
  (copies bytes), never Strata unless it reports verified GGUF registration (it
  does not in this build). Low/unknown memory never claims a recommendation.
- **Local binding store** (`rc-huggingface::register`): versioned owner-scoped
  `RuntimeBinding` records with portable library id and relative paths only (no
  absolute paths/secrets), validation against path escape, history-preserving
  `unregister` (`removed_at`) and a `LocalPromptBackend` contract.
- **Desktop detection and registration** (`model/hf_register.rs`):
  - background `rc-hf-runtimes` probe reads configured local Ollama/Strata
    connections via the existing `local_service::identify` probe (read-only),
    checks `llama-server`/`ollama` on PATH; tests inject fixture evidence/hardware;
  - background `rc-hf-register` worker re-inspects the GGUF header, calls the
    backend and returns the binding; Ollama production backend writes a temporary
    Modelfile outside the library, runs `ollama create <name> -f <modelfile>`
    bounded, verifies the model via existing `OllamaProvider::list_models`, and
    removes the Modelfile;
  - successful Ollama registration adds an enabled local `ModelProfile` to the
    existing `settings.agent.model_catalog` (creating a loopback `ollama-local`
    connection only when none matches) and saves the binding at
    `config_dir/model-bindings.json`; llama.cpp records a binding + exact command
    preview only (no provider adapter exists, so no false catalogue entry);
  - `hf_register_test_prompt` runs one bounded local prompt on a worker through the
    injected/production backend and stores the typed result on the binding;
  - `hf_register_unregister` removes the runtime binding (Ollama backend calls its
    documented delete; llama.cpp is record-only), disables/removes the catalogue
    profile with history, and never deletes the verified library file;
  - identity changes/logout reset the register bridge; late replies are fenced.
- **Desktop UI** (`ui/hf_register_view.rs`, in the Download Manager section):
  engine probe, present/unsupported/missing labels, recommended badge, copy
  warning, model-name input, review card (GGUF version/architecture/files, runtime
  and name, copy or direct-reference explanation, estimated need, RAM/VRAM fit,
  reason, advanced command preview), blockers, Register button, active bindings
  with per-binding prompt test and safe Unregister note. Simple mode shows the
  recommended/selected engine; Advanced shows every engine, version, detail and
  command.
- **Localization:** 79 new EN/CS/AR keys in both locale trees.

## Verification

- `cargo test --locked -p rc-huggingface`: **34/0** (new GGUF header/advice test and
  binding-store test included).
- `cargo test --locked -p rcommander --lib model::hf_`: **24/0**.
  New `model::hf_register` **2/0** use a recording backend and synthetic GGUF v3
  bytes:
  1. probe → invalid name blocker → Ollama review (copy disclosed, llama.cpp
     recommended) → background registration → binding file contains no absolute
     path → catalogue has enabled local Ollama profile → test prompt records reply
     and persists `last_test` → unregister removes binding, disables catalogue
     entry with `removed_at`, and the original GGUF bytes remain intact;
  2. llama.cpp recommendation references the file with zero copy bytes and shows a
     command preview, registration records a binding without calling Ollama or
     adding a false catalogue entry, and a text file named `.gguf` is refused as
     `NotGguf`.
- `cargo clippy --locked -p rc-huggingface --all-targets -- -D warnings` and
  `cargo clippy --locked -p rcommander --lib --tests -- -D warnings`: clean.
- `cargo test --locked -p rcommander --test i18n_keys`: **5/0**.

## Deliberately not done / unverified

- Live Ollama import/delete/prompt was not exercised against the machine's
  production Ollama store; evidence is the recording backend plus the documented
  Ollama 0.40.25 API/CLI (blob/create/delete). No production configuration changed.
- llama.cpp live launch/prompt adapter is not implemented/verified in this build;
  the UI states this and records only the binding + command preview.
- Strata has no verified GGUF file registration; the UI reports that instead of
  assuming support.
- HF.5 benchmark/hardware feedback beyond the preflight estimate, the full
  end-to-end automated scenario (Priority 6 extra failure cases), Windows native
  run and hosted CI remain next.
