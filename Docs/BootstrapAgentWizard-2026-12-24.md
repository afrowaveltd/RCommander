# Bootstrap Agent foundations and bounded maintenance contract

Owner direction, 2026-12-24. Priorities 3 and the privileged-operation boundary.

## Headless bootstrap (`rc-runtime::bootstrap`)

- **Read-only inventory** (`collect_inventory`): OS/arch/version, CPU model,
  physical/logical cores and useful instruction features (Linux `/proc/cpuinfo`),
  installed and available RAM (`MemoryFacts`), GPU identity/driver/VRAM from
  sysfs + `DeviceMemoryFacts`, fixed/removable disks with real free space,
  available runtimes (`llama-server`, `ollama`, `strata` via the shared
  `find_program`) and explicit `unknowns` labels. No engine is started and no
  setting is written. Desktop adds existing local model files from the configured
  libraries read-only.
- **Deterministic recommendation** (`recommend`): small starter catalogue
  (SmolLM2 360M, Qwen2.5 0.5B, Llama 3.2 1B; sizes labelled estimates until the
  Hub review shows exact bytes), memory need via `estimated_need_bytes`, RAM/VRAM
  fits, storage headroom, CPU/GPU tier, bounded thread count, context, copy cost
  and plain-language reason/warning keys. Missing runtime proposes the bundled
  CPU llama.cpp package; missing memory returns `NeedsMoreMemory` instead of a
  pretend recommendation; unknown memory is labelled unknown; unsupported
  architecture is refused; insufficient/unknown storage is explicit.
- **Wizard state machine** (`BootstrapWizard`): welcome → inventory →
  recommendation → proposal → verified / needs-attention. Owner can change mode,
  workload or candidate; `build_proposal` lists typed `PlannedChange`s
  (`InstallRuntimePackage{requires_helper}`, `DownloadModel` with exact review
  required, `RegisterModel`, `AddCatalogueProfile`); `approve(owner)` records
  approval only and executes nothing; `skip` leaves the host untouched;
  `record_verification` accepts only a real probe/prompt outcome.
- **Desktop bridge/UI** (`model/hf_bootstrap.rs`, `ui/bootstrap_view.rs`):
  "First AI setup" toggle inside the Hugging Face browser works before any
  model exists; inventory card, workload/mode selectors, recommendation with
  alternatives, proposal/approval, open the ordinary HF browser prefilled with
  the chosen repo, verify from an actual local test/llama.cpp telemetry, skip.
  EN/CS/AR strings in both locale trees.
- **Bounded maintenance contract** (`rc-runtime::maintenance`): typed allowlist
  kinds (runtime package, service, driver, storage permission, network, repair),
  request validation (normalized absolute targets only, shell metacharacters and
  traversal rejected, artifact digest required for installs, package version,
  expiry, owner/machine/current state), SHA-256 request fingerprint, single-use
  approval bound to owner/machine/kind/targets/digest/expiry, replay rejection
  and pre-execution revalidation. Nothing in this module executes or elevates.

## Verification

- `cargo test --locked -p rc-runtime --lib bootstrap`: **4/0** — inventory with
  no runtime recommends the smallest model and bundled runtime with costs and
  explanation; unknown memory/GPU fit/insufficient memory, storage and platform
  cases; candidate override and skip; real read-only inventory on this host.
- `cargo test --locked -p rc-runtime --lib maintenance`: **2/0** — approval bond,
  replay, expiry, machine/target/digest changes, shell/script/traversal targets,
  missing or malformed digests, too many targets.
- `cargo test --locked -p rcommander --lib model::hf_bootstrap`: **1/0** — wizard
  bridge runs without a model, approval writes no runtime/model files, opens the
  browser prefilled, refuses verification before a real local test and accepts a
  successful local test afterwards; skip records no changes.
- `cargo test --locked -p rcommander --test i18n_keys`: **5/0**; clippy
  `-D warnings` clean for rc-runtime and rcommander.

## Deliberately not done / unverified

- No runtime package installation, model download or privileged change was
  executed by the wizard in this session; the proposal/helper path is a reviewed
  contract and the download still goes through HF review.
- Automatic execution of the approved plan (auto-install bundled runtime, auto
  download) and BA.4 tuning / BA.5 apply / BA.6 revisit / BA.7 community evidence
  / BA.10 repair remain next. The model-driven Bootstrap Agent conversational
  takeover waits for the first working model.
- Native Windows run of the wizard is not verified yet.
