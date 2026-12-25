# First AI Setup UX audit and native GUI evidence (2026-12-25)

## Audit through a beginner's eyes

What the wizard now does end to end:

1. **Real hardware** — `hf_bootstrap_inventory()` collects read-only CPU, RAM,
   GPU/VRAM and real disks; virtual/pseudo mounts (`/proc`, `/sys`, `/dev`,
   `/run/user`, snaps, zero-capacity mounts) are filtered out of the simple
   inventory so only useful storage choices remain.
2. **Plain-language options** — the wizard explains it is read-only until
   approval; simple/advanced mode and workload choice are visible.
3. **Runtime and model** — the deterministic starter catalogue recommends a
   small compatible model/runtime; the runtime section now opens expanded at
   the top with probed status, recommended trusted package (backend, licence,
   target, source revision), refresh, install/update, folder selection, and
   installed versions.
4. **Costs** — download size, estimated memory, threads, context, storage and
   warnings are shown in the proposal before approval.
5. **Folder dialog** — model storage management and runtime local package
   selection use the shared asynchronous directory picker (typed/pasted path,
   volumes, favorites, left/right panel shortcuts, new folder, free space and
   write permission, history, keyboard control). The HF window is now
   scrollable so long inventory lists never hide controls below the fold.
6. **Existing library detection** — inventory lists GGUF files found in
   configured libraries; storage selection matches libraries by canonical root,
   descriptor identity and volume fingerprint, never by text prefix.
7. **Reuse without copy** — the real isolated acceptance run reused the existing
   approved SmolLM2 file in an attached library without downloading a second copy
   (`Docs/FirstAiAcceptance-2026-12-25.md`).
8. **Approved install and registration** — the run performs verified runtime
   install, reviewed model resolution/download/skip-existing, binding store
   registration and descriptor update; every step is journaled.
9. **Real inference verification** — Verify runs a real prompt and records token
   rate/TTFT plus the practical qualification report; failures offer CPU
   fallback or attention, never a fake pass.
10. **Conversation handoff** — Completed opens the narrow Bootstrap Agent
    conversation with the approved binding and grounded deterministic context.
11. **Restart restore** — profile, binding and conversation restore only for the
    owner and recorded conversation; a real restart between Load and Verify
    reloads once and completes.
12. **Repair/rollback** — retry/resume, CPU fallback, storage change, scoped
    rollback and runtime version rollback/removal are available; rollback keeps
    pre-existing model files.

Sharded GGUF support: the approved manifest carries all shard paths and optional
projector; bootstrap resolves, verifies, downloads, registers, launches and
rolls back multi-part artifacts (`bootstrap_backend` hydration/manifest tests,
`bootstrap_run` manifest test). The real acceptance model is a single-file GGUF;
multi-shard real inference was not re-run in this pass.

## Native GUI evidence (Xvfb, isolated profile)

Built `target/debug/rcommander` and launched `--ai-setup` under Xvfb :109 with
isolated `HOME`/`XDG_CONFIG_HOME`. `xwininfo` showed window
`"RCommander — ..."` 1100x700 and `app_exit:124` (alive until timeout).
Screenshot inspection confirmed the Hugging Face models window with the
First AI setup wizard: real inventory values (CPU, RAM, GPU, 12 real disks),
expanded **llama.cpp runtime** section with localized labels, status
"No working runtime found: No llama.cpp runtime was found on this computer.",
"No trusted runtime package is offered for this computer yet.", buttons
"Refresh runtime", "Install or update offered package", "Choose local package
folder", trust note, "Installed runtime versions / No runtime version is
installed in this profile yet.", and a vertical scrollbar.

This is a real startup/render check, not a click-through of every dialog:
widget-level behavior is covered by `ui_smoke` (`egui_kittest`) and model tests,
and the headless real setup/chat/cancel/restart/rollback path by
`first_ai_acceptance`.

## Remaining audit notes

- The wizard does not yet embed the shared folder picker directly inside the
  storage choice row; storage folders are chosen in Storage Management and the
  chosen library is then selected by identity. Wiring the picker into the
  proposal step is a follow-up.
- Native Windows GUI acceptance remains blocked because the Windows VM
  (`192.168.1.27`) was unreachable (no route/ICMP, TCP/22 closed) in this pass.
