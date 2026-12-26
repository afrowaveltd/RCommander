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
  A management package is offered only when its `[defines] id` equals the connection's
  `definition_id` (Milestone 2A correction: legacy/manual connections have no definition identity
  and receive no definition-targeted extension; a package for one definition never applies to
  another provider that merely shares the adapter/protocol).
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


## 9. Milestone 2A implementation — verified capabilities and unified inspection (2026-12-26)

Detailed behaviour, evidence paths and acceptance mapping are recorded here; short status and
handoff entries point to this section and to
[ReviewedTransportRequestContract-2026-12-26.md](ReviewedTransportRequestContract-2026-12-26.md).

### 9.1 Identity separation

The inspection service never derives definition identity from the built-in adapter source id. It
keeps six identities apart:

| Identity | Source | Example |
| --- | --- | --- |
| Protocol family | `ProviderKind` / plugin protocol | `openai_chat` |
| Built-in adapter | `builtin::for_kind(kind)` | `builtin:openai-compatible` |
| Provider definition | `ProviderConnection.definition_id` matched against `ProviderDefinitionCatalog` and plugin `[defines] id` | `lm-studio` |
| Connection instance | `ProviderConnection.id` | one saved endpoint/account |
| Model | `ModelProfile.id` and provider `model_id` | `lm-1:qwen` / `qwen2.5` |
| Management extension | `ProviderPluginManifest.id` targeting one definition id and protocol | `acme.lmstudio-context` |

Consequences:

- A plugin for `lm-studio` applies only to connections whose `definition_id == "lm-studio"` and
  whose protocol matches the extension protocol family. A Jan connection, a manual connection, or
  a different OpenAI-compatible connection gets none of it.
- Two connections created from the same definition both receive the definition's extensions, but
  their credentials, health, evidence and endpoint fingerprints remain per connection instance.
- Legacy/manual connections with no `definition_id` remain fully usable with built-in capabilities
  and receive no definition-targeted extension.
- `diagnostics_cli.rs` now calls the shared inspection service instead of constructing its own
  registry with `builtin_source.id` as definition id.

### 9.2 Capability dimensions and provenance

Each operation row keeps these facts separate:

- **Adapter implementation** (`implemented`, `not_implemented`, `unknown`): what the compiled
  adapter/extension code supplies at all.
- **Declaration** (`resolution`): declared availability from the registry (built-in adapter source,
  active extension source, explicit preference), with provenance and supplier.
- **Provenance correction**: static built-in declarations are `AdapterDeclared`, not
  `ProviderReported`. `PluginReported` means an extension claims it; neither is host-verified.
  `ProviderReported` remains reserved for facts a provider itself reported.
- **Host evidence** (`evidence` / `stale_evidence`): what was actually observed for this
  connection/model and configuration fingerprint.
- **Verification status**: `verified`, `not_observed`, `observed_not_supported`,
  `declared_unverified`, `unavailable`, `unknown`. A plugin declaration is never upgraded to
  verified by itself.
- **Effective availability**: declaration overlaid with current facts — connection disabled,
  credential missing/locked/unavailable (configuration/authorization, never "unsupported"),
  fresh reachability failure (`temporarily_unavailable`, history preserved), or observed endpoint
  refusal (`unsupported` for model discovery on that endpoint).
- **Authorization**: owner approval required by the source itself is reported separately; technical
  support never grants authorization. A locked wallet shows as authorization needed only for the
  operation's current availability; the capability itself stays declared.
- **Model capability**: for a selected model, known metadata capabilities (tool calling, reasoning,
  structured output, context limit) are exposed as declared support, distinct from host evidence.
  Model-specific evidence is never associated with another model.

### 9.3 Evidence model and persistence

`crates/rc-core/src/provider_evidence.rs` stores bounded, sanitized observations in the isolated
profile file `<profile>/provider-evidence.json` (schema 1, atomic write with the existing
`atomic_file` helper, load problems reported without replacing stored data). One observation holds:

`operation`, `connection_id`, `adapter_id`, `adapter_version`, optional `definition_id`,
optional `model_id`, optional `engine_version`, optional `protocol_version`, `source`
(`ordinary_operation`, `provider_listing`, `active_probe`, ...), `observed_at`, `status`,
sanitized `explanation`, `config_fingerprint`, `environment` (`live` or `fixture`), and bounded
collection limits. No prompt, response text, headers, credential or raw diagnostic body is stored;
explanations are host-authored or sanitized/truncated. Connection reachability is stored
separately (`health`) and never overwrites capability evidence.

The configuration fingerprint is a SHA-256 digest of:

- connection identity, endpoint, locality-relevant fields, credential slot/account binding,
  definition identity, timeouts, streaming and model-discovery settings and the model binding;
- model identity, context/capability configuration and observed metadata (for model-specific
  observations);
- adapter source id and version, protocol version, and the installed definition digest (file bytes
  or extension definition summary).

Changing one connection changes only its fingerprint; evidence for another connection or model
remains fresh. Endpoint/account/definition/adapter/model/configuration changes make old evidence
stale and visible as `stale_evidence` with a reason while fresh evidence becomes
`declared_unverified`. A temporarily unreachable endpoint keeps historical `verified` evidence
fresh (same configuration) while current availability reports `temporarily_unavailable`; a later
successful reachability observation recovers current availability. The same applies to a failed
metadata request: it is health evidence, not evidence that an operation is unsupported. A stored
observation with `status = not_supported` (for example `/v1/models` 404) is the only negative
capability evidence from a provider response; authentication errors, transport failures and
missing credentials never produce `not_supported`.

### 9.4 Passive inspection and active verification

`crates/rc-runtime/src/provider_inspection.rs` is the single headless passive service used by the
CLI, the Providers view and future Setup Guide / agent callers. It reads configuration, installed
definitions/plugins, model metadata and saved evidence only. It never starts an engine, loads a
model, downloads anything, contacts a provider or submits inference. Tests verify a request count
stays unchanged when inspecting an offline connection.

`crates/rc-runtime/src/provider_verification.rs` plus `Model::verify_provider_capabilities` provide
an explicit opt-in active harness:

- metadata check (`metadata_listing`): calls the provider's model listing only; records listing
  evidence (remote discovery verified, manual fallback/declared static not claimed as discovered),
  explicit context metadata as model evidence, or safe reachability failure;
- bounded generation check (`--generation`): requires an explicit model, sends one tiny plain chat
  request through the existing `Dispatcher`, `QuotaLedger`, transport and egress authorization with
  output clamped to `1..=64` tokens and timeouts clamped (metadata ≤10 s, generation ≤30 s);
- evidence from streaming, usage, `stream_options` outcome are recorded independently; a
  rejected `stream_options` followed by a successful stream without it records streaming verified
  and `stream_options` observed-not-supported; usage absent records `get_usage = not_observed`;
- never runs automatically from passive inspection or opening the view; CLI opt-in only
  (`rcommander providers verify <connection> [model] [--generation] [--allow-remote] [--json]`);
  remote endpoints require `--allow-remote` or existing owner remote-model permission;
- environment (`live`/`fixture`) is recorded; deterministic fixture tests use isolated temporary
  profiles and mark fixture observations as fixture where they assert evidence origin.

Ordinary successful operations also update evidence without redundant tests: connection test /
model discovery record listing/health/context evidence; successful generic chat records
`generate`, `stream` (when streaming), `get_usage` (verified only when reported, otherwise
observed-not-observed), and reachability. Native provider behaviour was not changed by this
evidence hook.

### 9.5 Unified service, CLI and GUI

- CLI: `providers operations <id> [model] [--json]` keeps existing fields
  (`operation`, `availability`, `provenance`, `supplier`, `verified` = host-verified evidence now)
  and adds `declaration_verified`, `effective_availability`, `verification`,
  `adapter_implementation`, `evidence`, `stale_evidence`, `authorization_required`,
  `model_declared_support`, `next_step`, definition/extensions/models/health/credential metadata.
  `providers capabilities <id> [model] [--json]` is the focused inspection view; `providers verify`
  is the opt-in active harness. `providers definitions`, `providers plugins` and existing
  `providers list|inspect|test|diagnose|probe` operations remain.
- GUI: Providers view row has a collapsed "Capabilities" section. It shows a plain-language
  summary (identity, definition state, extensions, health), a model selector (whole connection by
  default; selecting a model reveals model-specific evidence), the key operations, and an
  expandable "All operations" technical view with supplier, provenance, implementation, evidence
  source/time/environment, stale reason, authorization, model declaration and suggested next step.
  It is passive only; no network or engine action runs on the UI thread. Standard egui collapsing
  headers/combo box/buttons/labels provide keyboard navigation and high-contrast/theme support;
  availability is always text, never colour alone; all operation names and states are localized in
  English, Czech and Arabic (both locale trees, RTL-safe ordinary layout).
- Shared result: CLI JSON and GUI call the same `Model::provider_capability_inspection` ->
  `ProviderInspectionService` path, so the same connection produces the same facts everywhere.

### 9.6 Generic OpenAI-compatible behaviour verified

- Dynamic model discovery verified only when `/v1/models` returns a valid listing; 404/manual
  fallback records `list_models` observed-not-supported and next step "enter a manual model";
  a static definition never calls `/v1/models` and never claims discovery evidence.
- Manual model identifiers work for chat even when discovery is unsupported.
- Streaming verified only from a validated streamed response; a streaming-disabled connection or
  server rejection without fallback stays unverified/not observed.
- Usage verified only when the provider actually reports tokens; missing usage is
  `not_observed`, never "verified usage reporting".
- `stream_options` verified / observed-not-supported independently from streaming and usage.
- Explicit context metadata (`context_length`/`max_model_len` or static definition context) is
  verified only when explicitly provided; no universal context is invented.
- Tools, reasoning controls, structured output, runtime context adjustment, image/audio/embedding
  operations remain unsupported/unclaimed by the conservative generic adapter; a definition or
  plugin claiming them does not enable them.
- Cancellation, tools, reasoning, model lifecycle and engine operations stay outside the generic
  verified set.

### 9.7 Reviewed transport debt

See [ReviewedTransportRequestContract-2026-12-26.md](ReviewedTransportRequestContract-2026-12-26.md).
Implemented small correction: `prepare_reviewed_request_body` builds canonical, unpadded wire
bodies for the selected stream option while `reviewed_request_body` returns the conservative
approval ceiling; a reviewed non-streaming production turn and the streaming path are covered by
tests. Remaining issues (prepared request not carried across approval/dispatch, approved options
not immutable, stream-options fallback outside reviewed path) are documented as a proposed future
milestone, not silently redesigned here.

### 9.8 Acceptance coverage (Milestone 2A scenarios)

`crates/rc-runtime/src/provider_inspection.rs` unit tests (6) cover identity scoping, adapter vs
provider-reported provenance, stale/fresh evidence per connection, historical evidence across
temporary unavailability, and missing credentials as configuration. `crates/rcommander/tests/
provider_capability_inspection.rs` (4) plus existing `generic_provider_acceptance.rs` and
`provider_capability_plugin.rs` cover:

- A: LM Studio vs Jan vs manual generic connections; only the matching definition receives its
  extension;
- B: two connections from one definition, one with streaming+usage, one plain without usage;
  independent evidence and independent model evidence on the same connection;
- C: `/v1/models` 404 with manual model still generating;
- D: plugin/extension claim shown as `declared_unverified`, never verified; adapter built-ins use
  `adapter_declared`;
- E: stopped endpoint keeps historical verified evidence while current availability is
  `temporarily_unavailable`; server return restores availability;
- F: endpoint change makes only that connection's evidence stale;
- G: passive inspection of an offline endpoint performs zero requests; headless UI test opens and
  expands the section while offline;
- H: server rejecting `stream_options` streams without it; streaming and usage evaluated
  independently;
- I: disabled management plugin does not prevent built-in inference; extension shown disabled;
- J: restart reloads valid evidence from the isolated profile and the evidence file contains no
  API keys; unrelated connection evidence stays independent;
- existing native Ollama/Strata/llama.cpp/DeepSeek/LocalMaxxer tests remain green.

### 9.9 Remaining limits / not implemented

Not in this milestone (kept for later approved work): executable plugin workers, plugin process
protocol, LocalMaxxer management plugin or engine-only packaging, full agent-facing provider
tools, full Setup Guide capability chapters, shared model storage migration, automatic storage
optimization, FamilyHouse cleanup, model qualification infrastructure, community hardware profiles.
Evidence is not yet collected for native providers' ordinary turns beyond the generic chat hook; engine/API version is optional metadata not populated unless supplied by a provider probe.
Live verification against real LM Studio/LocalAI/Jan/vLLM/SGLang/llama.cpp/TabbyAPI/KoboldCpp
installations remains unperformed; only deterministic fixture servers were used. The GUI exposes
passive inspection only (active verification is CLI opt-in).
