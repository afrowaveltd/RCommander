# Engineering review of the 2026-12-26 architecture direction

Honest answers from the implementing coding agent, including where I disagree or see risk.
Facts about the repository are checked against the code at the time of writing; upstream
LocalMaxxer claims are unverified hypotheses (no network/upstream source available in this
session) and are marked as such.

## 1. Does the proposed division between generic protocols, providers, management extensions and runtime engines make engineering sense?

Yes, with one caution. The split matches how the problem actually decomposes: a protocol is
code, a provider definition is data, a connection instance is the owner's configuration, a
management extension is optional data+capability, and an engine/runtime is a process with
lifecycle and resources. Keeping those separate is what stops the core from growing a branch
per vendor.

Caveat: the universal operation catalogue can become an over-abstraction if it grows ahead of
real adapters. I recommend keeping the catalogue strictly "reconciled with existing contracts
and backed by at least one tested adapter"; adding an operation *name* with no consumer is
cheap and harmless, but adding semantics or default behaviour for it is not. Also, many
"providers" are really the same OpenAI-compatible protocol with different URLs; the
architecture should openly say that 80% of providers need only a definition, not a plugin.
I implemented exactly that distinction (`provider_plugin` declarative definitions on an
existing protocol; management contribution optional).

## 2. Which responsibilities should permanently remain in the trusted application core?

Permissions, authentication boundaries, credential storage, network/egress policy and proxy
ownership, spending authorization, quota enforcement and the authoritative accounting ledger,
resource admission/reservations, audit trail, owner decisions, profile/storage isolation, and
compatibility verification (including "verified availability" flags). A plugin may report
prices/balances/diagnostics as `PluginReported` facts; it must never be the authority for any
of the above. This is enforced in the new catalogue (`PluginCannotSelfVerify`,
`PluginCannotClaimProvenance`) and should stay that way.

## 3. Which existing parts of RCommander should eventually become optional modules?

- Provider management features: model downloads/installation for non-Ollama providers,
  benchmarks, hardware tuning panels, billing views, repair flows.
- Individual provider adapters that are not the built-in reference (Strata, llama.cpp,
  DeepSeek, LocalMaxxer could ship as built-in plugins/definitions while Ollama stays built-in
  immediate). Existing functionality must keep working; this is a packaging direction, not a
  rewrite.
- Setup Guide provider-specific chapters (generated from the operation catalogue).
- Visual/browser/speech/image capabilities and other heavy integrations — already mostly
  feature-scoped; they should never load for a file-manager-only session.
- Storage automation (adaptive placement) as an explicitly enabled module, not default core
  behaviour.

Things that should **not** become optional: the two-pane file manager, profile/config safety,
localization, basic Ollama/local chat path, policy/audit/quota, and the operation catalogue
itself.

## 4. Can a community developer realistically create a new provider plugin without understanding the entire RCommander codebase?

For a provider on an existing protocol (OpenAI-compatible Chat Completions, native Ollama,
Anthropic Messages, native IPC): **yes** — today the manifest is a small `provider.toml` with
identity, compatibility, protocol/endpoint and optional operations; a developer does not need
Rust or the RCommander source. I proved discovery/validation of such a package in a test.

For a new protocol or an executable management plugin: **not yet fully** — the process
protocol handshake is only specified, and the catalogue semantics (availability/provenance)
still need a short public reference and examples. The documentation in
[ProviderCapabilityArchitecture](ProviderCapabilityArchitecture-2026-12-26.md) is the start;
a minimal example package and a conformance fixture are the missing pieces.

## 5. Can a new provider be integrated without recompiling RCommander?

For a declarative provider on a supported protocol: yes (manifest in the profile plugins
directory; verified by the synthetic acceptance test — no host rebuild). For an executable
process plugin: the host can discover/validate its manifest without recompiling, but actual
worker execution/handshake still needs implementation before I can honestly say yes. For a
brand-new protocol family, an adapter in core or a process plugin implementing that protocol
is still required.

## 6. Can RCommander run as a lightweight file manager with all optional AI functionality inactive?

Yes by design and by current architecture: the new catalogue/plugin modules are pure data types
with no threads, processes, network or background work; discovery reads small manifests only;
disabled plugins never activate. The ordinary app already starts without AI. I did not measure
startup memory/time in this session; a measurement test (file-manager-only profile, no provider
configuration) would be good evidence for the next milestone.

## 7. Can a machine with 16 GB of RAM and no dedicated GPU still benefit?

Yes. The architecture is what makes it practical: small local models on modest hardware remain
first-class (see FamilyHouse size rules: under 10B never penalized for speed), CPU execution is
supported by the protocol/adapters, resource admission prevents overcommit, optional plugins
add no idle cost, and storage coordination lets a small SSD hold engines while a large HDD
holds the model library. The honest limit: a 16 GB CPU-only machine should be guided toward
small models; the architecture must not promise that large models become usable on it.

## 8. Can agents reliably discover and operate provider capabilities without knowing vendor-specific APIs?

For capabilities expressed in the catalogue: yes in principle, because availability,
provenance, authorization requirements and context quantities are typed and inspectable. The
current slice gives the contract and deterministic resolution, but only a CLI/JSON surface for
the catalogue still needs wiring; currently agents cannot yet ask the app "which operations
does connection X support" through the broker. That wiring (typed provider operations exposed
through the existing configuration/agent action path, without exposing secrets) is the next
concrete step.

## 9. Does the proposed model qualification system fairly evaluate small models on weak hardware?

Yes, if the rules are actually enforced in code, not only in docs. The key fairness rules are
correct and unusually thoughtful: under-10B models are never penalized for speed/latency or
inactivity; unknown usage is not zero; grace period for new models; MoE active vs total
parameters; unknown size never penalized; local vs cloud kept separate; deterministic checks
preferred over subjective AI judging; anonymized judging with position-bias reduction; keeping
older generations that are faster for the actual workload. Risks: (a) "actual parameter
metadata where available" is often missing — default must be no penalty; (b) qualification
tests themselves are compute-heavy on weak hardware and must be voluntary, cancellable and
respect resource admission; (c) AI judging could still introduce bias — keep executable tests
primary and store raw results for audit.

## 10. What would help you personally maintain this codebase more independently and reliably?

- The centralized profile isolation and config history I added (no more ad-hoc fixture
  paths; recoverable settings) — this removes a whole class of dangerous mistakes.
- Small, self-contained modules with strong tests near the behaviour (e.g.
  `provider_operations.rs`, `provider_plugin.rs`, `config_history.rs`) instead of more
  responsibilities in `model/mod.rs` (which is already very large ~1900 lines); splitting
  model submodules by domain helps navigation.
- Stable IDs and a machine-readable catalogue (operations, errors, availability codes) that
  tests and docs share, so a new session can verify claims with one command.
- An honest, current `DevelopmentHandoff.md` + `ImplementationStatus.md` entry per slice with
  exact commands and results, and a small `rcommander doctor`/CLI JSON output for state
  inspection.
- Deterministic fixtures and injectable environments for host facts (as done for LocalMaxxer
  inspection) rather than environment-dependent tests.
- Fewer giant markdown files: the plan/status are 16k/20k lines; a short "current truth"
  section at the top and links to focused docs is much easier to trust than searching.

## 11. Which parts of this assignment are unnecessarily complicated or should be redesigned?

- **The size of the single assignment.** Nine priorities in one pass invites shallow work;
  splitting into independent milestones with one vertical slice each is more realistic. I
  implemented Priority 0 fully, the Priority 1 contract slice and documentation; the rest is
  honestly planned, not implemented.
- **Adaptive storage placement** ("expected saved time per storage unit", predictive
  preparation) is the most speculative part: it needs real measured load times and risk of
  excessive SSD writes/moves. I would ship move/copy/manual + pinning and simple capacity rules
  first; only add adaptive optimization after benchmarks exist (Phase 45).
- **A 51-operation catalogue** risks names that no adapter implements. Keep it as a versioned
  vocabulary, but gate UI/capability claims on implemented adapters and treat unimplemented
  operations as `Unknown`, not placeholders.
- **Community profiles** should reuse the existing benchmark/model-identity records and a
  simple signed JSON shape, not a new subsystem; privacy review (no paths/prompts/ids) matters
  more than schema richness.
- **Process plugin protocol**: do not invent a large RPC surface; a tiny JSON-lines stdio
  hello/handle/cancel/shutdown protocol with explicit version and capability list is enough,
  and declarative plugins should cover most cases.
- **FamilyHouse terminology** is fine, but the implementation should be a pure analysis
  function over existing library/usage records returning candidate lists — no daemon, no
  scoring loop, no background watcher (the owner rule already forbids unsolicited cleanup).

## 12. What would you recommend as the next coherent engineering milestone?

**"One real declarative provider end-to-end plus the typed inspection surface."**
Concretely:
1. Connect `rc-core::provider_definition` (extended with the namespaced id/plugin manifest
   format) to `ModelCatalog`/chat routing so a declarative OpenAI-compatible provider can be
   added from configuration and actually used for `/models` and streaming chat through the
   existing `rc-llm::openai_chat` adapter — with no plugin required.
2. Expose `CapabilityRegistry::resolve` / `suppliers` through `rcommander providers
   operations [--connection <id>] --json` and the Providers view (component, provenance,
   verified flag, authorization requirement), plus the typed configuration contract for
   provider presets.
3. Add the process-plugin hello/cancel/shutdown handshake over stdio with one synthetic
   external worker fixture (crash/cancel/unavailable cases).
4. Then LocalMaxxer management operations (verified upstream source first — needs network
   access which was not used here) and only after that StorageCoordinator/FamilyHouse analysis
   over real records.

That order keeps every step verifiable, preserves existing working providers, and gives
ordinary users something usable early.
