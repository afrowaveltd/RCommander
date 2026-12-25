# Isolated real first-AI acceptance — SmolLM2-360M Q8_0 + verified local llama.cpp (2026-12-25)

Owner-approved existing model file was reused without download:
`~/.cache/rc-model-tests/smollm2-360m-q8/models/smollm2-360m-instruct-q8_0.gguf`.
A real trusted runtime package was built from the existing local llama.cpp build
with `scripts/package-llama-runtime.py` (21 files, manifest digest verified
against its emitted catalog entry) and used as a local trusted package.

Opt-in test: `crates/rcommander/tests/first_ai_acceptance.rs` (ignored by default;
no model download or new model approval in the default suite).

## Real results (Linux x86_64, CPU-only)

`clean_profile_first_run_reuses_existing_model_chats_cancels_and_rolls_back`:
passed, 4.88 s total.

- Clean isolated profile: no runtime store, no profile model directory, fresh
  `hf_storage.json` attached to an isolated library containing the existing
  model as a hard link (no data copy; hard-link fallback copy only if cross-fs).
- BootstrapRuntime step installed the runtime from the verified local package
  into `<clean-profile>/runtimes/llama.cpp/versions/<id>/` through the trusted
  catalog + bounded helper; exactly one active version after install.
- Model resolve against the real Hub metadata reused the existing file (no
  download; file stayed in the isolated library, no `profile/models` copy).
- Storage step selected the exact attached existing library by identity.
- Register/Load/Verify succeeded on CPU; journal saved and reloaded with step
  `Done`.
- Practical qualification recorded: `3/5 passed`, failed
  `uncertainty_admission`, `basic_technical_recommendation`.
- Restart between Load and Verify: new backend hydrated from journal, reloaded
  the vanished runtime once, verified and completed again.
- Real conversation via the installed runtime: reply `"The local setup is ready."`,
  7 answer tokens, first token 157 ms, 244 ms total.
- Pre-cancelled running generation returned cancelled/error cleanly.
- Unload reaped the llama-server process (PID absent) with no orphan.
- Rollback of the completed run removed the binding and kept the pre-existing
  model file.

`unavailable_model_disk_and_untrusted_runtime_do_not_fall_back_or_change_state`:
passed, 0.50 s.

- Detached/missing storage mount was refused honestly; no fallback directory or
  system-disk library was created.
- A folder without a trusted package was refused (`bootstrap.err.runtime_untrusted`);
  runtime version list stayed unchanged.
- Unit test additionally covers a trusted catalog package for another
  OS/architecture: refused with `bootstrap.err.runtime_platform` before any
  directory is created.

## Evidence boundaries

- This is a real headless integration test (real Hub metadata, real runtime
  binary, real llama.cpp inference, real process lifecycle), not a rendered GUI
  click-through. GUI render/widget evidence is separate (`ui_smoke`,
  `egui_kittest`) and a live X11 screenshot pass is recorded separately.
- Native Windows VM was unreachable on 192.168.1.27 during this pass (no ICMP
  answer, TCP/22 refused/no route), so native Windows acceptance remains open.
- No paid inference was used.
