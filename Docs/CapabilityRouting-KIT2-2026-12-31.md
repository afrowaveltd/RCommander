# KIT.2 — Capability routing, responsible fallback and commissioning missing tools

Date: 2026-12-31. Status: implemented and locally verified; hosted CI and merge recorded in
[ImplementationStatus.md](../ImplementationStatus.md) and
[DevelopmentHandoff.md](../DevelopmentHandoff.md).

This milestone adds KIT.2 capability routing on top of KIT.1 activity toolkits, and first
closes the focused KIT.1 integration findings. All runtime state lives in the existing profile
SQLite database (additive session schema v18) and all invocation authorization still goes
through the existing policy/broker path and durable Task store. No parallel tool registry,
scheduler, broker, permission engine or task database was introduced.

## 1. Focused KIT.1 integration review and corrections

### 1.1 Production provider context

KIT.1's compact `ToolkitService::render_provider_context` rendering was only exercised by
benchmark and test paths. Production chat offered the ordinary catalogue and never injected the
compact toolkit representation.

Correction:

- `Model::active_toolkit_provider_context` reads the current activity toolkit from the profile
  store and renders the compact provider fragment. No toolkit state means original behavior.
- `Model::chat_tools_and_toolkit_context` narrows the offered tools to the exact selected
  toolkit members plus the `find_capabilities` / `describe_capability` discovery pair whenever a
  toolkit is active, including an **empty** active toolkit (which therefore keeps a compact way
  to request tools again). Every call still goes through the ordinary broker/policy path.
- `Model::tool_round_for_binding` carries the compact fragment into the tool round;
  `run_tool_loop` inserts exactly one `<toolkit_context content_trust="data_only">` system message
  for the request and removes it from later history. The complete catalogue and the compact
  representation are never injected together.
- External toolkit Task results now include the same compact `provider_context` fragment.
- `ToolkitProviderContext::cache_reusable_if_fingerprint_unchanged` is always `false` with a new
  `context_fingerprint_stable` flag: fingerprint equality proves deterministic rendering only
  and is never reported as a real prompt-cache hit. The benchmark report has the same split
  (`cache_reusable: false`, `prompt_cache_hits_measured: null`, explicit note).

Measured serialized provider requests (isolated recording mock provider, local Windows build,
200-tool fixture MCP catalogue plus built-in discovery tools; bytes are measured UTF-8 JSON of
the exact `model` + `messages` + `tools` payload; estimated tokens use
`rc_runtime::context_budget::estimate_text_tokens` over those bytes; the mock provider's
`prompt_tokens` is a fixed fixture count and is **not** a real tokenizer count):

| Scenario | Offered tools | Measured request bytes | Estimated tokens | Mock-reported prompt tokens |
|---|---:|---:|---:|---:|
| Existing production behavior (large 200-tool catalogue, no toolkit) | 32 | 16 505 | 4 127 | 9 (fixed fixture) |
| Empty active toolkit (discovery only) | 2 | 3 143 | 786 | 9 (fixed fixture) |
| Five selected tools / large catalogue | 7 | 6 018 | 1 505 | 9 (fixed fixture) |
| Eight selected tools / large catalogue | 10 | 7 743 | 1 936 | 9 (fixed fixture) |
| Eight selected tools / small 8-tool catalogue | 10 | 7 743 | 1 936 | 9 (fixed fixture) |

The five-tool request is 63.5 % smaller than the 32-tool baseline and the eight-tool request is
53.1 % smaller; the eight-tool request is identical between the 200-tool and 8-tool catalogues,
proving the active compact context does not grow with the installed catalogue. Explicit schema
discovery and exact binding invocation remain covered by existing native tool-round tests
(`find_capabilities` / `describe_capability` are offered in every active toolkit request).
These measurements are fixture/transport-recorder evidence, not a claim about a real provider's
prompt cache or tokenizer.

### 1.2 Accurate usage accounting

`ToolkitTaskOperation::Use` is still a metadata-only operation, but it no longer increments a
"used"/executed metric. The native Use button is relabelled **"Select (no execution)"**
(CS/AR localized).

`toolkit_metrics` (migration 18 columns already present) now distinguishes:

- offered, selected, explicitly requested;
- invocation attempted, invocation authorized;
- executed (requires a non-empty broker receipt id), failed (requires a receipt id);
- missed, expired, rejected, cancelled;
- legacy `used` remains wire-compatible and now only aliases successful receipt-backed
  executions.

`ToolkitService::record_invocation_stage` is the authoritative accounting entry point and
refuses `Executed`/`Failed` without a broker receipt. The capability router records toolkit
metrics only from actual broker attempts/receipts. Existing KIT.1 clients still parse `used`.

### 1.3 Benchmark quality and deterministic selection

- Explicit exact tool mentions in natural-language text now take precedence over loose keyword
  or family matches (`git_log` ranks first for "recent Git commits with git_log"), while negative
  clauses ("do not give me git_log") stay excluded.
- Read-only intent no longer recommends state-modifying tools: a deterministic mutation-verb
  gate filters mutating family members and the benchmark reports incorrect effect-class
  recommendations separately.
- Family recommendations are interleaved round-robin so a bounded batch of four covers every
  requested family before adding extra members; a family with no matching implementation remains
  an explicit missing family instead of being hidden by a successful sibling family.
- An explicitly required tool binding is evaluated strictly; another member of the same family
  is never substituted.
- Benchmark reporting now contains: `exact_binding_cases` / `exact_binding_accuracy`,
  `family_coverage_rate`, `multi_capability_cases` / `complete_multi_capability_cases` /
  `complete_multi_capability_coverage_rate`, `incorrect_effect_class_recommendations`,
  `quality_clarification_rate`, `recommendation_batch_limit` (4), `top5_bounded_by_batch`,
  per-case `expected_tool`, `expected_families`, `covered_families`, `missing_families`,
  `family_coverage_complete`, `expected_effect_class`, `effect_class_ok`,
  `incorrect_effect_class`, `clarification_option_count`.
- The original `default_heldout_cases()` benchmark is preserved for comparison (all reports now
  show 0 incorrect effect-class recommendations) and fresh independent held-out cases
  (`fresh_heldout_cases()`, ids `kx_*`) were added, including multi-family requests, exact
  similar-name mention, negation, no-action, ambiguity, unavailable orders and exact binding.

### 1.4 Localization and Order scope review

- Workplace toolkit availability text, recommendation state/reason, missing/unauthorized
  explanations and operation notices are rendered from EN/CS/AR locale keys rather than raw
  runtime messages. Dynamic reason codes map to localized categories with a parameterized
  fallback. New capability labels, statuses, workshop states, distribution scopes, reasons and
  verification checks exist in EN/CS/AR in both locale trees (byte-identical).
- External toolkit task submission now resolves caller-supplied Order IDs and assignment
  revisions against authenticated `OrderService` participation and the current assignment
  revision before they enter a `ToolkitScope`; unauthorized orders receive
  `order_scope_not_authorized`, stale revisions `order_assignment_revision_stale`.
- The capability router and workshops apply the same verification. A caller-supplied scope
  identifier is never proof of access.

## 2. Capability routing architecture

Implemented in `crates/rc-runtime/src/capability_routing.rs`:

- `CapabilityProvider` adapter trait + `ProviderCapability` contract with stable semantic
  capability id, operation, exact binding identity, schema/implementation revisions, input and
  output schema, supported formats/languages/direct pairs/pivot, readiness and reason code,
  declared locality + verified-local-only flag, effects/danger, required permissions, network
  requirement, resource class, cost model (`Free` / `PerCallMicros` / `Unknown`), provenance and
  licence, compatibility, optional measured quality (kept `None` when unknown), optional expected
  latency, timeout and delegation limits.
- `CapabilityRouter::route` applies eligibility before ranking: authenticated identity and
  permissions, verified Order participation/assignment revision, revocation, capability,
  operation, input/output formats, language pair (direct or known pivot), strict input-schema
  validation, declared effects/danger, readiness, locality + disclosure, verified-local-only,
  budget/cost (unknown cost fails a finite budget, exhausted budget is excluded), binding
  revision, stale binding validation, platform compatibility, recent uncertain outcomes,
  delegation depth and delegation-cycle exclusion, explicit exclusions/preferences.
- Deterministic ranking uses only declared/measured facts: verified local before remote, known
  measured quality, measured recent success rate, known cost, known expected latency, then
  stable provider id. An eligible explicit user preference is moved first. With fallback
  prohibited and the preferred provider unavailable, the router returns no provider and never
  substitutes another. No quality score, price or latency is manufactured.
- Persisted decision records (`capability_decisions`) store capability/provider/constraints
  hashes, eligibility/exclusion explanations and the input SHA-256 only — never private input
  text. Provider outcome aggregates (`capability_provider_outcomes`) record attempts,
  successes, failures, uncertain outcomes and last latency.
- `CapabilityRouter::execute` routes, validates live constraints/binding, then executes through
  the existing `ToolBroker` + `ToolTransport` with policy approval derived from declared effects
  (local read-only needs no elevated operation; remote disclosure needs Network; mutating needs
  Execute). Broker receipts are retained as authoritative invocation evidence. Denied/needs
  approval outcomes call no provider.
- Fallback is a fresh route under the original constraints: an unavailable local provider is
  skipped, a failed local provider may fall back to another eligible provider, a private/local-
  only request never falls through to remote, an uncertain provider result (error marked
  uncertain) stops immediately without blind retry/fallback, and live revocation before/inside
  the fallback loop prevents the next provider call. Delegation chains/depth prevent direct and
  indirect cycles. Durable task/attempt identity, idempotency, correlation, cancellation,
  provenance and evidence stay on the existing external durable Task path.

`ExternalTaskType::Capability` adds a typed durable task (`capability_request`) with operations:
providers/inventory, route, execute, resolve_missing, workshop_propose, workshop_consent,
workshop_artifact, workshop_verify, workshop_approve, workshop_reject, workshop_disable,
workshop_remove, workshop_inspect, workshop_list, registrations. Existing MCP task submission
accepts `capability_request`; results/evidence are bounded and `data_only`.

## 3. Providers: real vs fixture vs unavailable

| Provider | Status | Notes |
|---|---|---|
| `native.local_lexicon.translate_text_from_to` | **Real executable binding in this repository** | Deterministic bounded EN/CS/AR lexicon translator (ships in `rc-runtime`), local-only, verified no network, free, read-only. Preserves `{...}`, `{{...}}`, `%s`, URLs, `<...>` tags and code spans; direct EN↔CS, EN↔AR and CS↔AR via EN pivot. Quality is unknown (`null`) and it is not a general-purpose MT engine. |
| Argos Translate | Unavailable descriptor | Reported honestly as `installed_unconfigured` / `unavailable` in inventory; not installed, downloaded or started. |
| LibreTranslate / AfuTrans / translation-capable colleague | Not integrated in this milestone | No claim of availability; only existing registered provider contracts would make them routable. |
| Test fixture adapters (`FixtureProvider`) | Fixture evidence only | Exercise fallback, privacy, budgets, permissions, stale bindings, revocation, timeout/uncertain and distribution isolation. Clearly marked as fixtures in tests. |
| PhotoCraft | Reviewed acquisition offer only | `resolve-missing image.edit` returns an existing-solution proposal (author, version, licence, platform, download size, verification and rollback) without installation; installed native image provider fixture demonstrates the "already ready" distinction. |
| Workshop declarative workflow provider | Real registered provider produced by workshop flow | Executes only built-in declarative transforms (`reverse_words`, `uppercase`, `word_count`) with strict schema validation, digest-bound artifact and no arbitrary code execution. |

## 4. Missing capability resolution and workshop lifecycle

`crates/rc-runtime/src/capability_workshop.rs` implements:

1. `resolve_missing`: checks existing ready providers/native integrations, then reviewed
   acquisition offers (`CapabilityGoal::PdfOcr`/`ImageEdit`, PhotoCraft for image operations),
   then reports the capability genuinely missing and recommends a workshop. It never installs
   or downloads anything. A reviewed download reference is not treated as installed.
2. `propose_workshop`: validated scope (requester, originating Task, capability, behavior,
   transform, input/output contracts, acceptance criteria, environment, permissions,
   dependencies, privacy constraints, ownership, distribution scope, verification requirements).
   Creates only a `proposed` record; no durable Task yet.
3. `consent_workshop`: requires explicit accepted scope; then creates the linked durable
   Workshop Task (`task_type: capability_workshop`, parent = originating Task, exclusions:
   arbitrary code execution, automatic installation, external publication, paid inference) and
   transitions the workshop to `in_progress`.
4. `create_workshop_artifact`: writes a digest-addressed manifest + declarative implementation
   under `<profile>/workshops/wsh_*/rev-N/`; refuses arbitrary/unsupported transforms.
5. `verify_workshop`: deterministic checks for artifact digest integrity, declarative-only
   isolation, declared read-only effect review, licence/provenance, input schema contract,
   functional acceptance on an isolated sample, invalid-input refusal, platform compatibility
   and permission review. Verification is bound to the artifact digest; a changed artifact
   requires revalidation.
6. `reject_workshop`: records rejection, cancels the linked task, registers nothing and
   preserves the original environment.
7. `approve_and_register`: owner-only; requires consent, verification bound to the exact current
   artifact bytes, explicit `public_authorized` for public scope, and current Order assignment
   revision (stale publication is refused preserving historical work). Creates a registration
   record bound to the reviewed artifact digest and completes the linked task.
8. `set_registration_state`: owner-only disable/remove; inactive registrations leave routing
   inventory and KIT.1 discovery while historical records remain inspectable. Registered
   capabilities become ordinary KIT.1 catalogue records (`workshop_capability__...`) — no
   separate permanent discovery system.

Distribution visibility: Personal = owner principal only; Project = only with the matching
authorized Order context; Household = principals in the same profile; Public = visible in this
profile only, and only when the owner explicitly authorized public scope. Nothing is published
externally in this milestone.

## 5. Surfaces

- **Runtime/headless**: `CapabilityTaskService`, `CapabilityRouter`, `CapabilityWorkshopService`.
- **Owner CLI**: `rcommander capability providers|route|execute|resolve-missing|workshop-propose|
  workshop-consent|workshop-artifact|workshop-verify|workshop-approve|workshop-reject|
  workshop-disable|workshop-remove|workshop-inspect|workshops|registrations` with `--json`,
  `--confirm` for mutations, privacy flags and Order scope options.
- **External collaboration MCP**: `task_type: capability` with typed `capability_request`; the
  file-manager MCP remains separate.
- **Workplace UI**: Capability panel (capability id, operation, languages, private/local-only/
  remote disclosure/fallback, budget, provider inventory, routing explanation, safe refusal,
  result, acquisition offer, workshop actions/verification checks, registrations), EN/CS/AR
  localized with RTL labels.

## 6. Tests and mandatory scenarios

Runtime tests: `crates/rc-runtime/src/capability_routing/tests.rs` (11 tests), KIT.1 toolkit
tests extended (`toolkits::tests`, now 7 including fresh benchmark), external capability task
test in `external_sessions::tests` (14 total), separate-process CLI acceptance
`crates/rcommander/tests/capability_cli.rs`, production provider-request measurement test in
`toolchat_native_tests`, i18n key-parity suite.

Mapping:

- **A Private translation fallback**: real local lexicon translation + placeholders/pivot;
  preferred unavailable local -> local fallback with zero remote calls; remote-only or locally
  named forwarding executable -> `NeedsDisclosureApproval` with zero calls; decision records
  contain no input text; uncertain effect stops retry; revocation stops fallback.
- **B Existing photo capability**: `resolve_missing image.edit` -> reviewed PhotoCraft
  acquisition proposal (not installed); fixture installed image provider -> ready; translation ->
  already ready; genuinely missing fixture -> workshop recommended.
- **C Genuinely missing capability**: propose without Task, consent required, linked Task,
  artifact, verification, rejection registers nothing, approval + registration, KIT.1 catalogue
  rediscovery, authorized broker invocation, changed-artifact revalidation refusal,
  disable/removal, historical registration preserved.
- **D Cross-Order isolation**: verified Order participation + assignment revision, unauthorized
  order refusal, scoped decision rows, distribution scope visibility tests, CLI/runtime isolation.
- **E Recovery/stale results**: stale assignment publication refused with historical artifact
  preserved; artifact tampering refused; revocation/uncertain behaviour tested; durable Task
  idempotency and evidence bounded through the existing external task path.

Validation commands and exact results are recorded in `ImplementationStatus.md` and
`DevelopmentHandoff.md` for the delivery commit.

## 7. Known limitations

- The built-in local translator is a bounded deterministic lexicon (not a full MT engine), so
  general text translation quality is intentionally not claimed; quality stays `null`.
- Argos Translate / LibreTranslate / AfuTrans / real colleague providers are not installed or
  integrated here; only the built-in local binding is real-executable evidence.
- Public distribution is profile-local metadata only; external publication is deliberately not
  implemented in this milestone.
- Workshop artifacts are limited to built-in declarative transforms; arbitrary commissioned code
  is refused rather than sandboxed/executed.
- Laya/Tev1 model measurements were not run or downloaded; they remain unavailable and do not
  block deterministic routing.
- No live paid/network provider call occurred; provider-request measurements use an isolated
  mock provider and report bytes/estimates separately from provider token counts.
- Workplace UI has model/localization/compile coverage and existing UI tests; no new pixel
  snapshot or manual desktop session was recorded.

## Follow-up

Production selection, native Workshop workflow, honest discovery, functional acceptance, lexicon correctness and Workplace usability/localization follow-up corrections and evidence are in [KIT2-Followup-2027-01-01.md](KIT2-Followup-2027-01-01.md).
