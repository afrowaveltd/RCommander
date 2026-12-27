# Dynamic Provider Setup Guide, Diagnostics and Verification

**Milestone 2B · 26 December 2026 · Implemented and fixture-verified**


> **2B.1 follow-up (2026-12-27):** interactive model discovery is now off the UI
> thread, verification uses the shared resource coordinator with Wait/Defer/Cancel
> admission, and per-attempt scratch/fencing fixes the cancel-retry race. See
> [Background discovery and resource-aware verification](BackgroundDiscoveryAndResourceVerification-2026-12-27.md).
> Statements below that discovery is still synchronous or that wait/defer is
> unimplemented describe the 2B slice and are superseded by that document.
Extends [SetupGuide-2026-12-26.md](SetupGuide-2026-12-26.md),
[ProviderCapabilityArchitecture-2026-12-26.md](ProviderCapabilityArchitecture-2026-12-26.md)
and the existing `rc_runtime::configuration` / `provider_inspection` contracts.
No new independent registry was created: chapters are assembled from `SettingDescriptor`,
`ProviderDefinition`, `ProviderPluginCatalog`, `ProviderConnection`, `ModelCatalog`, passive
`ConnectionInspection` and the host evidence store.

## What is implemented

### Dynamic chapters (shared headless builder)
- `rc-runtime/src/provider_setup.rs` builds a `GuideTree` from saved settings, installed definitions,
  active provider packages, passive capability inspection and previously recorded evidence.
- Stable ids:
  - built-ins: `ai.overview`, `ai.add_provider`, `ai.services`, `ai.defaults`, `ai.routing`,
    `ai.usage`, `ai.diagnostics`, `ai.history`;
  - per connection instance: `provider:<connection id>` with section children
    `:connection`, `:models`, `:context`, `:performance`, `:diagnostics` only when the effective
    suppliers provide the corresponding operations (or the connection is a known local engine);
  - declarative package chapter: `plugin:<plugin id>:<chapter id>`;
  - known-but-not-configured service: `known:<kind>` or `known:definition:<definition id>`.
- Multiple instances of the same provider/definition are separate chapters with independent status,
  endpoint, models and actions. Plugin chapters are matched by `definition_id` **and** protocol
  family; manual/legacy connections and other definitions never inherit them.
- `ProviderPluginManifest` gained declarative `[[setup.chapter]]` entries in the existing
  `[setup]` table (id, title, description, level, order, optional operation relevance gate,
  search_terms; max 16, unique ids, bounded text). No commands, code, permission grant or host
  capability can be contributed by a chapter. Plugin discovery/rendering never executes a plugin.
- Basic inference does not depend on a management package: a connection with no package (or a
  disabled/incompatible package) keeps its connection chapter and its inference operations.
  Unknown/removed provider configuration is preserved (the builder is read-only and skips missing
  connections without editing settings).
- Search uses chapter title/description, ids, operation codes, search terms and linked
  configuration-step title/help/goal aliases (`endpoint`, `adresa`, `vram`, …).
- The Setup Guide left pane keeps the existing scalar step tree and renders dynamic chapters inside
  the AI category, indented by parent. Selecting a chapter is passive. The right pane offers
  `SIMPLE`, `ADVANCED` and `FULL` detail levels; the level only changes displayed detail, never
  validation, authorization or the applied configuration value.

### Active verification in the GUI
- `Model::start_provider_verification` runs opt-in checks on a `WizardTask` worker thread:
  - metadata-only: `GET /models` through the existing provider adapter, bounded by
    `MAX_VERIFICATION_METADATA_TIMEOUT_SECONDS` (10 s), never inference;
  - bounded inference: one request through the existing `Dispatcher`, `LlmBackend`, egress
    transport, credential binding and quota ledger with output capped to 1..=64 tokens and the
    generation timeout clamped to 30 s.
- Jobs write evidence to a temporary `provider-evidence-job-<connection>.json`; only on completion
  does the model check the current connection/model configuration fingerprints. If endpoint,
  credential binding, definition, model or relevant settings changed while the job ran, the result
  is discarded (`Stale`) and never merged. Cancel uses the shared transport cancellation flag and
  drops the task; a late result is ignored. A second concurrent job and a generation check while
  chat/verification inference is busy are refused with a localized message. Timeouts and worker
  failures are reported.
- Providers view gained the same explicit `Verify capabilities` (metadata) and `Test inference`
  (requires selected model) buttons, running state and Cancel; passive inspection stays passive.
- A passive opening of the Guide, switching chapters or searching never contacts a network,
  starts an engine, loads a model, triggers inference or changes configuration.

### Staged, human-readable diagnosis
`rc-runtime/src/provider_diagnostics.rs` provides `diagnose_provider` over existing inspection
facts plus explicit host facts (`DiagnosticEnvironment`). It never probes by itself.
Stages (where applicable): configuration validity, adapter availability, program/service presence,
network reachability, authentication, protocol compatibility, model catalogue/discovery, model
availability, engine readiness, real inference, advanced features, pricing, context facts.
Each stage has one of `ok`, `failed`, `unverified`, `unsupported`, `skipped`,
`permission_required`. The diagnosis reports the first real blocker, other independent issues, a
localized summary key and suggested next action, including the requested reference cases:
- Ollama installed but service not running;
- Strata desktop host vs direct engine API (from observed `ProviderSurface`, never guessed from port);
- provider supports generation but not automatic model listing (manual model path);
- LocalMaxxer present but configured models directory has no recognized model;
- working connection with unknown price;
- previously verified model currently unreachable.

Unknown context, RAM, VRAM and price values remain `None` and are shown as unknown. Context facts
keep architectural (reported) maximum, configured maximum, consumed (when measured), available and
answer reserve separate.

### Typed repairs
- `RepairProposal` fields: stable id, kind, target connection/model, problem key, evidence,
  assumptions, affected settings, proposed change summary, expected outcome, required permission,
  reversibility, verification step, baseline settings revision, optional `ConfigPatch`, action.
- Config repairs are built only from the existing configuration steps (`ai.connection.url`,
  `ai.connection.executable`, `ai.connection.models_dir`, `ai.model.manual_id`, `ai.model.add`,
  `ai.connection.enabled`) through `configuration::propose`; apply goes through
  `configuration::apply` and returns the existing `ApplyReceipt`. Revert goes through
  `configuration::revert`. An outdated proposal is refused as `ConfigError::Stale` and changes
  nothing. Dismissing a proposal changes nothing. Wallet navigation and opening settings are
  action-only repairs with `config_patch: None` and are never reported as configuration changes.
- Applying a repair marks settings dirty (normal save/history path), reloads the quota ledger,
  validates the catalogue, refreshes context indicators and stores the receipt for the Guide's
  Revert action.
- No external/model-download/engine-start repair is offered as a fake button.

### Headless surface for future authorized agents
- All new operations are in `rc-runtime` (no GUI dependency):
  `provider_setup::build_guide_tree`, `provider_diagnostics::{diagnose_provider, propose_repairs,
  apply_repair, revert_repair}` and existing `provider_inspection` / `provider_verification`.
- CLI additions: `rcommander providers diagnosis <connection> [model] [--json]` (passive stages,
  facts and repair proposals) and `rcommander providers guide-tree [--json]` (passive plan).
  Both are read-only; a test asserts zero fixture requests while calling them.

## Honest limits and unresolved items
- Only declarative chapter data is implemented. Executable/process provider plugins, local
  management plugins, engine distribution and automatic downloads are explicitly out of scope.
- `Discover models` in the new Guide/Providers controls still calls the existing discovery service
  path (`Model::discover_models`); in the current single-threaded egui call it runs synchronously
  like the pre-existing Models page action, unlike the new background verification jobs. Moving
  discovery itself to a background job is a follow-up.
- Generation verification refuses to start when chat or another verification inference is busy,
  and displays that refusal; it does not yet reserve VRAM through the full
  `ResourceCoordinator` admission queue or offer a wait/defer dialog, and metadata GETs cannot be
  aborted mid-flight (bounded by the 10 s timeout; cancellation discards the late result).
- The Guide's consumed-context fact is shown only when a caller supplies a measured value; the
  current Model bridge leaves it unknown instead of reusing the chat indicator out of context.
  Chat's own context badge remains the live measurement.
- `Open settings` / choosing another already-configured instance is an action-only repair that
  opens the existing settings page; no automatic route switch is performed.
- No live providers were contacted: all verification is deterministic loopback fixtures and
  unit/integration tests; real Ollama/Strata/LocalMaxxer/remote endpoints remain subject to the
  normal explicit live checks by the owner.
- Ollama local vs cloud models are labelled from the existing `ModelProfile.local` flag in the
  model picker; deeper per-model origin detection is not added here.

## Acceptance scenario coverage (automated)
| Scenario | Evidence |
| --- | --- |
| A fresh profile offline | `provider_setup::tests::tree_shows_known_services_offline_and_search_matches_goals`, `working_ollama_model_selection_offers_actions_without_network_or_changes`, UI smoke dynamic chapter rendering |
| B working Ollama + model selection | `provider_setup::tests::working_ollama_model_selection_offers_actions_without_network_or_changes`; existing Ollama/generation suites; live endpoint not contacted |
| C Strata desktop host vs direct engine | `provider_diagnostics::tests::strata_desktop_host_and_direct_engine_are_distinguished_from_evidence`, `rc-llm` Strata surface tests |
| D generic provider without `/v1/models` manual model | existing 2A `manual_model_without_discovery_and_stream_options_rejection_are_evaluated_independently`, `generic_provider_acceptance`, `provider_diagnostics::tests::unknown_context_price_and_vram_remain_unknown_and_facts_are_separate` |
| E LocalMaxxer existing model, no download/GUI launch | `localmaxxer_existing_model_is_diagnosed_passively_without_starting_or_downloading`, repair tests |
| F two instances same provider isolated | existing 2A `two_connections_same_definition_have_independent_evidence_and_definition_scoped_extensions`, dynamic tree per-instance chapters test |
| G endpoint change during verification | `background_verification_finishes_cancels_and_discards_late_results_after_endpoint_change` (`Stale`) |
| H cancel active test | same test (Cancelled state, late result ignored, UI/model usable) |
| I missing/disabled extension | `plugin_chapter_is_scoped_to_definition_and_hidden_when_disabled_or_incompatible`, existing 2A inference tests |
| J new declarative chapter without recompile | `declarative_package_chapter_appears_after_install_without_recompiling_host`, `setup_chapters_are_declarative_data_only_and_validated` |
| K rejected repair | `repair_proposals_apply_revert_and_reject_stale_or_unapproved_changes`, `wallet_repair_is_action_only_and_never_touches_configuration` |
| L applied repair + rollback | `applied_repair_round_trip_and_stale_refusal_use_configuration_receipts`, runtime repair test |
| M unknown price/context/VRAM not invented | `unknown_context_price_and_vram_remain_unknown_and_facts_are_separate`, CLI diagnosis asserts nulls |
| N unavailable remote does not auto-switch | `unavailable_remote_never_switches_to_another_paid_connection` |
| O opening/browsing chapters makes no request | CLI `cli_capabilities_and_opt_in_verification_use_the_same_service_and_preserve_operations_json` request-count assertion, UI smoke offline chapter test, passive inspection tests |

## Engineering review (requested answers, grounded in this implementation)
1. **Can a complete beginner configure an already available local model without API knowledge?**
   Mostly for the covered paths: the Guide shows plain summaries, discovers existing known services,
   lets the user pick an enabled model, explains local/remote and unknown price, and offers
   `Test connection` / `Test inference`. It still depends on the existing native add-provider and
   file-picker flows for first-time entry of a new endpoint/executable; a fully guided zero-field
   install is not finished.
2. **Can the user recognise why a connection fails?** Yes for the staged evidence-backed checks:
   config, adapter, service/executable, network, auth, protocol, discovery, model, engine,
   inference, advanced, price/context. It shows the first blocker, other independent issues and
   possible causes when ambiguous; without evidence it says "unverified" rather than guessing.
3. **Can the problem be repaired inside the Guide?** Yes for the safe configuration repairs wired
   to existing steps (endpoint, executable path, models directory, manual model, enable connection)
   with reviewable proposal, Stale refusal, apply receipt and revert; wallet opens the native wallet
   dialog. External/install operations remain unavailable with honest explanations.
4. **Can an unknown compatible service be added without source changes?** Yes through existing
   provider definitions/plugin packages discovered from the profile directories; a declarative
   package can add a chapter and operations metadata without recompiling the host. Executable
   management extensions are intentionally not in this milestone.
5. **Can a new plugin add a Guide chapter without changing central GUI?** Yes for declarative
   `[[setup.chapter]]` contributions; the shared tree builder renders them scoped to their
   definition/protocol and display level. The central GUI has no per-provider hardcoded chapter.
6. **Are all diagnostic operations ready for future authorized agents?** Yes at the headless
   service/CLI level (`provider_diagnostics`, `provider_setup`, inspection/verification, plus
   `providers diagnosis`/`guide-tree`); agent-facing tools and AI chat context are deliberately
   left for the next milestone.
7. **Are changes traceable and reversible?** Configuration repairs carry a baseline revision and
   apply through `configuration::propose/apply` with receipts and `revert`; UI marks settings
   dirty through the existing save/history path and keeps the receipt for Revert. Action-only
   repairs change no configuration. Verification evidence is fingerprinted and stale results are
   discarded.
8. **Does the Guide work without any AI provider?** Yes: tree building, search, diagnostics,
   repairs and UI rendering are passive/offline; tests assert zero requests. Active checks require
   an explicit button press; the ordinary file manager and Guide navigation need no AI.
9. **Which parts still require unnecessary technical knowledge?** First-time creation of a
   connection/model still lands on the existing settings page; `providers diagnosis`/`guide-tree`
   JSON is machine-oriented; consumed-context active measurement is not yet surfaced in the
   Guide; discovery is still synchronous in the UI thread; some repair choices (choosing another
   instance/model) open settings instead of completing inline; provider-specific LocalMaxxer
   engine lifecycle controls remain in the existing flows.
10. **What would we change in the design based on the real implementation?** (a) Move existing
    model discovery to the same background job/stale-fingerprint mechanism as verification;
    (b) add a small typed "add connection/model" Guide action surface so a beginner never has to
    open the settings page; (c) integrate the full resource admission/reservation decision into
    generation verification with explicit wait/retry options; (d) persist the last observed Strata
    surface in the shared evidence store instead of an in-memory map; (e) surface the existing
    chat context measurement in the Guide for the selected model rather than leaving active
    context unknown; (f) consider making `providers diagnosis` the default diagnose command after
    preserving old output under a compatibility flag.