# Provider capability architecture, operation catalogue and optional modules

**PROV.1–PROV.4 · Owner direction · 26 December 2026 · Planned with one verified vertical slice**

This document records the architectural decision to keep RCommander's core small while
supporting many AI providers. It extends [Phase 39](../ImplementationPlan.md) (provider
ecosystem), Phase 40 (capability resolution), Phase 44 (on-demand operation) and Phase 27
(plugin workshop). It does not renumber existing contracts and does not claim that working
integrations are replaced.

## 1. What already exists (reused, not duplicated)

| Concern | Existing owner | What the decision reuses |
| --- | --- | --- |
| Protocols and transports | `crates/rc-llm/src/ollama.rs` (native Ollama HTTP), `openai_chat.rs` (Chat Completions), `strata.rs`, `deepseek.rs`, `llama_cpp.rs`, `localmaxxer.rs` (framed stdio IPC, protocol 1), `ollama_cloud.rs` | Protocol implementations stay where they are. A new provider using one of them is configuration, not new Rust code. |
| Provider definitions (declarative) | `crates/rc-core/src/provider_definition.rs` (`Engine::{OpenAi, Ollama, Anthropic}`, `ProviderDefinition`, `parse`) | Reuse the format and its safety refusals (no command credentials, no plain-text header secrets, placeholder resolution). Currently it is **not connected** to the running provider path — this is the missing link. |
| Connection instances | `crates/rc-core/src/providers.rs` (`ProviderKind`, `ProviderConnection`), `crates/rc-core/src/model_catalog.rs` (`ModelCatalog::connections`) | Existing per-connection ids, native-process fields (`executable`, `models_dir`, `startup`), endpoint validation and locality rules. Multiple instances already work for the built-in kinds; declarative definitions must produce the same kind of instance. |
| Model identity and observed facts | `ModelProfile`, `ObservedMetadata`, `Capability`, `crate::locality`, `crate::provider_capacity` | Model-level capabilities, observed-at timestamps, locality derivation and context facts stay the source of truth. |
| Provider management capability contract | `ProviderKind::model_management()` (`ModelManagement { discover, install, remove, update, storage }`) | This is the seed of the universal operation catalogue; extend it with typed operations instead of adding per-provider booleans elsewhere. |
| Management views and diagnostics | `crates/rc-runtime/src/provider_view.rs`, `ai_diagnostics.rs`, `ai_setup.rs`, `crates/rcommander/src/diagnostics_cli.rs` | Views ask the catalogue instead of hardcoding provider checks. |
| Resource coordination | `crates/rc-runtime/src/resource_coordination.rs` | Admission stays in the host; providers and plugins never start a heavy engine blindly. |
| Plugins | `crates/rc-core/src/plugin.rs` (`plugins/<id>/plugin.toml` data manifests, fixed argv, capability defaults to nothing), `crates/rcommander/src/model/plugins.rs` (bundled + user roots, problems reported not fatal) | Reuse manifest discovery conventions and the "broken manifest is reported, never fatal" contract for provider extension manifests. |
| Compatibility limits | Plan section 2g (`compatibility_limits` in plugin manifests) | Provider plugin packages declare the same kind of compatibility limits (app, plugin, protocol versions, supported operations). |

## 2. Concepts that must not be mixed

1. **Transport/protocol** — how bytes reach an engine and what request/response shapes it uses
   (OpenAI Chat Completions, native Ollama, Anthropic Messages, native IPC, future adapters).
2. **Provider definition** — declarative description of a product built on a protocol
   (id, display name, engine, default endpoint, auth requirement, static models, documentation).
3. **Provider connection instance** — one configured endpoint/account/engine/model directory.
   Several independent instances of the same definition are allowed.
4. **Model identity** — namespaced per connection (`connection_id` + provider model id), never a
   bare display name. Equivalence is owner-verified, never inferred from names.
5. **Optional management/plugin extension** — contributes additional operations (context
   tuning, billing, downloads, diagnostics, runtime installation, benchmarking) without
   replacing inference.
6. **Runtime and engine lifecycle** — whether an engine process or model is installed,
   loaded, running, idle or failed.
7. **Model storage** — where weights and provider-managed files live (see
   [SharedModelLibrary](SharedModelLibrary-2026-12-26.md)).
8. **Hardware resource coordination** — RAM/VRAM admission and reservations owned by the host.

A provider can therefore work for ordinary chat with an existing protocol and **no plugin**.
Installing or removing a management plugin must never break otherwise-working inference.

## 3. Generic protocols and provider instances (PROV.1)

Protocol families are implemented once in `rc-llm` behind trait/adapters. Supported families:
OpenAI-compatible Chat Completions, native Ollama, Anthropic Messages, native/local IPC
(LocalMaxxer), and independently extensible adapters for anything else.

Rules:

- A new provider on an existing protocol is a **declarative definition** (JSON in the existing
  `provider_definition` format, extended with stable namespaced id and optional management
  contribution manifest). No host rebuild.
- Provider definitions and connection ids are **stable and namespaced** (for example
  `lmstudio-local`, `ollama-work`, `localmaxxer-kancelar`). Existing saved ids stay valid.
- **Unknown or unavailable providers remain visible and recoverable.** A definition that is
  missing, disabled or incompatible leaves its connection in the catalogue with an explicit
  status and the user's values intact; it is never silently swapped for another provider.
- **Built-in Ollama stays available immediately after installation** and internally publishes
  the same capability contract as optional providers.
- Existing Strata, llama.cpp, DeepSeek, Ollama Cloud and LocalMaxxer integrations keep their
  adapters during migration — no rewrite for architectural purity.

## 4. Universal provider operation catalogue (PROV.2)

RCommander defines **what** can be done; provider adapters and plugins supply **how**.

### 4.1 Operations (illustrative, reconciled with existing contracts)

| Area | Operations |
| --- | --- |
| Discovery and information | `ListModels`, `GetModelInfo`, `GetModelCapabilities`, `GetModelFamily`, `GetQuantization`, `GetContextLimit`, `GetActiveContext`, `GetSupportedParameters`, `GetProviderVersion`, `GetEngineVersion` |
| Inference | `Generate`, `Stream`, `Cancel`, `CountTokens`, `GetUsage`, `GetGenerationStatistics` |
| Configuration | `SetContextSize`, `SetGenerationParameters`, `SetReasoningLevel`, `SetCpuThreads`, `SetGpuOffload`, `SetIdleUnload`, `SetMemoryPolicy` |
| Lifecycle | `DetectRuntime`, `InstallRuntime`, `StartRuntime`, `StopRuntime`, `RestartRuntime`, `LoadModel`, `UnloadModel` |
| Model management | `DiscoverLocalModels`, `DownloadModel`, `ImportModel`, `ExportModel`, `VerifyModel`, `UpdateModel`, `RemoveModel` |
| Diagnostics | `Diagnose`, `TestConnection`, `TestInference`, `ProbeHardware`, `GetMemoryUsage`, `RunBenchmark`, `ProposeRepair`, `ApplyApprovedRepair` |
| Accounting | `GetBalance`, `GetPricing`, `GetRateLimits`, `GetQuota`, `GetQuotaResetTime`, `GetSubscriptionInformation` |

A provider implements a subset. No operation is claimed as supported unless the adapter exists
and the declaration is backed by a test; unsupported vendor APIs are never invented.

### 4.2 Availability, verification and provenance

- **Availability:** `Supported`, `Unsupported`, `Unknown`,
  `TemporarilyUnavailable { reason }`, `RequiresConfiguration { what }`,
  `RequiresOptionalExtension { extension }`, `RequiresAuthorization { what }`.
- **Declaration vs verified availability:** a declaration (manifest/adapter metadata) is kept
  apart from a fresh verification result (for example a runtime probe). The UI shows both:
  "declared, not verified here" is never presented as working.
- **Provenance:** `ProviderReported`, `LocallyMeasured`, `PluginReported`,
  `AdministratorConfigured`, `UserConfigured`, `Estimated`, `Unknown`. Estimates are never
  displayed or accounted as measured facts.
- Capability may depend on engine version, account, model or connection instance, so support is
  evaluated **per connection instance and, where relevant, per model**.
- Without a management plugin, ordinary provider defaults stay usable. Missing extension
  yields `RequiresOptionalExtension`, not a disabled model.

### 4.3 Context facts are distinct

Never collapse these into one "context" number:

1. **Architectural context limit** — engine/model maximum reported by provider or definition.
2. **Configured working context** — owner ceiling (`ModelProfile.context_tokens`).
3. **Active context** — what the loaded runtime actually reserves (`GetActiveContext`).
4. **Current context consumption** — tokens used by the current conversation/request.
5. **Available context** — remaining room for input.
6. **Reserved output capacity** — `max_output_tokens`, validated against the effective ceiling.

Existing `effective_context_tokens()` remains the effective value computed from these inputs;
new catalogue entries expose the components with provenance.

### 4.4 Accounting boundary

A provider plugin may report balance, pricing, rate limits or quota reset time. It **cannot**
authorize expenditure, alter the authoritative quota ledger or turn an unknown price into zero
cost. Unknown price stays unknown and blocks silent metered use exactly as today.

## 5. Optional capability modules (PROV.3)

An extension contributes operations to an existing provider without replacing the inference
implementation. Examples: context management, billing information, hardware tuning, model
downloads, diagnostics, runtime installation, benchmark support.

### 5.1 Deterministic resolution

For one connection instance and one operation, resolution order is:

1. **Owner preference** recorded for that connection (`preferred_source` for the operation),
   if it names a compatible, enabled source that supports the operation.
2. **Host built-in adapter**, when it implements the operation.
3. **Compatible, enabled contributions**, ordered by `(priority ascending, source id
   ascending, version descending)`. A contribution with `priority` lower than the built-in
   default still only wins in step 3, i.e. only for operations the built-in does not supply.
4. Otherwise: `RequiresOptionalExtension` if a known-but-disabled/incompatible contribution
   exists, else `Unsupported`/`Unknown` per the provider's declaration.

There is **no implicit takeover**: installing a plugin never overrides an existing provider
behaviour. To change the supplier of an already-supported operation the owner must record an
explicit preference after inspecting the source. Every capability inspection reports which
component supplies each operation (source id, kind, version, provenance, verified flag).

### 5.2 Trust boundary (host remains authoritative)

The host core remains solely responsible for: permissions, authentication boundaries, secret
storage, network/egress policy, spending authorization, quota enforcement, accounting ledger,
resource admission, audit and owner decisions. A capability module is untrusted data + an
optional isolated worker process; its output is validated like any provider response.

## 6. On-demand module lifecycle (PROV.4)

States: `Available`, `Installed`, `Enabled`, `Loaded`, `RuntimeRunning`, `ModelLoaded`,
`Ready`, `Busy`, `Idle`, `Suspended`, `Incompatible`, `Failed`.

- Discovery reads **lightweight manifests only**. Opening a settings description never loads a
  large engine or starts a process.
- A chat request may activate only the provider transport; an installation request may activate
  only its installer capability.
- Unused optional functionality creates no background threads, processes, network calls or
  memory use. Disabled modules stay inactive.
- Safe unloading (drain/cancel then stop), crash recovery (state recorded, restart reported) and
  version changes (incompatible state with reason, old settings preserved).
- Prefer declarative extensions for simple operations. Executable adapters use a **stable
  versioned process protocol** (for example line/frame-delimited JSON over stdio with an explicit
  protocol version and capability handshake), not an unstable Rust dynamic-library ABI. This
  also makes independently maintained community plugins practical.
- Compatibility considers application API version, plugin version, target app version,
  provider protocol version and supported capabilities, reusing the existing
  `compatibility_limits` design.

## 7. Vertical slice implemented and verified (2026-12-26)

Implemented in `crates/rc-core/src/provider_operations.rs` (headless, no new dependencies):

- `ProviderOperation` catalogue (versioned, `CATALOGUE_VERSION = 1`) with stable `snake_case`
  serialization, parsing and grouping.
- `Availability` (all seven states), `Provenance` (all seven sources), `OperationSupport`
  (declaration + `verified` flag + optional detail), `CapabilitySource` (namespaced id, kind,
  version, priority, compatibility limits, contributions).
- `CapabilityRegistry`: registers built-in and extension sources per connection, validates
  contributions (an extension cannot claim host-only measured/administrator provenance or
  self-verify an operation), resolves an operation deterministically with the rule above,
  supports owner preference, and exposes `suppliers(operation)` so a view can show every
  component including disabled/incompatible ones.
- `resolve_authorized(operation, AuthorizationDecision)` implements the host approval gate for
  operations declared `RequiresAuthorization` (approved proceeds; not requested/denied refuses
  with a typed error; other unavailable states refuse with their availability code).
- `ContextFacts` keeps architectural limit, configured ceiling, active context, current
  consumption, reserved output and computed available context separate (unknown available stays
  `None`).
- Built-in Ollama (plus Strata, llama.cpp, DeepSeek, Ollama Cloud, LocalMaxxer) and a generic
  OpenAI-compatible protocol source are published through the same contract; missing optional
  extension yields `RequiresOptionalExtension` without disabling ordinary operations.
- `crates/rc-core/src/provider_plugin.rs`: `ProviderPluginCatalog::discover_in` reads
  `plugins/providers/<id>/provider.toml` as plain data (never executes anything), parses the
  provider definition (protocol family, endpoint), compatibility limits, optional operation
  contributions (`operation`, optional `note`, optional `requires_authorization`) and credits;
  a broken, duplicate or unknown-operation manifest is reported as a problem and skipped.
  A management package for a built-in provider sets `[defines] id` to the built-in source id
  (`builtin:ollama`, `builtin:localmaxxer`, ...) to be offered for existing connections.
- CLI inspection: `rcommander providers plugins [--json]` lists discovered packages
  (compatibility verdict, enabled state, definition, protocol, operations, credits, problems);
  `rcommander providers operations <connection-id> [--json]` prints the resolved operation
  table for one connection (availability + detail, supplier, provenance, verified flag).
- Tests in `provider_operations::tests` (11) and `provider_plugin::tests` (5) cover:
  declaration vs verified, provenance, API-version rejection, plugin self-verification/claim
  rejection, multi-instance isolation, no implicit takeover, explicit preference, disabled
  source named as `RequiresOptionalExtension`, incompatible source reported and not used,
  deterministic tie-breaking, authorization gate, plugin-reported accounting facts, unknown
  price staying unknown, context quantities, Ollama built-ins, discovery without execution,
  process-plugin argv validation and duplicate-id reporting.

Integration acceptance (synthetic community plugin, no host rebuild):
`crates/rcommander/tests/provider_capability_plugin.rs`:

- Creates an externally packaged provider/manifest folder in a temporary profile's
  `plugins/providers/<id>/provider.toml` (declarative provider definition + optional capability
  contribution, compatibility limits, credits) **after** the host was built.
- Proves ordinary inference works through the built-in protocol adapter with no plugin and
  reports the management operation as `Unsupported`; discovers the package with no compile
  step; shows it as inactive while disabled (`RequiresOptionalExtension` names the plugin);
  enables it to get `set_context_size` supplied by the plugin with `PluginReported` provenance
  and `verified = false` while `generate` still comes from the built-in protocol adapter;
  enforces the host authorization gate on a `requires_authorization` operation (approved runs,
  not-requested/denied refuse); rejects an incompatible plugin version with a reason while
  inference stays intact; removes the package and shows that the saved connection config is
  preserved and inference continues; reinstalls it and recovers the capability with the same
  id and version.
- A second CLI test runs the built `rcommander` binary against an isolated profile containing
  an Ollama connection and a synthetic management package for `builtin:ollama`, verifying
  `providers plugins --json` and `providers operations ollama-local --json` show the extension
  supplier/provenance while built-in `generate` stays on the built-in adapter, and that
  disabling the plugin returns `RequiresOptionalExtension` without breaking inference.

Not claimed in this slice (still planned under PROV.3/PROV.4): executable process-protocol
worker handshake/execution implementation (the manifest format and argv are validated only),
live connection of `provider_definition` into the routing/chat path, persisted owner-preference
UI and plugin-contributed Setup Guide chapters. These are listed in ImplementationStatus.md
and in the review document's next milestone.

## 8. Acceptance tests required for full completion

- Safe profile isolation; configuration backup and recovery (Priority 0, implemented separately).
- Missing provider executable; installed provider executable; passive inspection.
- Multiple instances of one provider; missing optional management plugin; incompatible plugin
  version; capability registration and rejection; plugin crash and cancellation; disabled
  plugin remaining inactive.
- Existing provider compatibility (Ollama/Strata/llama.cpp/DeepSeek/LocalMaxxer).
- Shared model artifact accounting; storage migration interrupted at stages; insufficient disk
  space; unavailable storage root; active model protection.
- Synthetic external provider discovered/configured/inspected/used/cancelled/removed without
  recompiling the host (partially covered by the slice above; executable-worker half remains).
