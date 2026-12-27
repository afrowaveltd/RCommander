# Agent-facing provider inspection, diagnosis and typed repair proposals

**Milestone 2C · 27 December 2026 · Implemented and fixture-verified**

Extends [DynamicProviderSetupGuide-2026-12-26.md](DynamicProviderSetupGuide-2026-12-26.md) and
[BackgroundDiscoveryAndResourceVerification-2026-12-27.md](BackgroundDiscoveryAndResourceVerification-2026-12-27.md).
No parallel provider catalogue, diagnostic engine, permission system or configuration store was
created: every agent tool delegates to the existing typed services.

## 1. What is implemented

### Headless service — `crates/rc-runtime/src/agent_provider_tools.rs`

One passive service answers every authorized caller (native agent tools now; future Setup Guide
assistant, MCP clients and headless RCommander services later):

| Tool | Permission | Arguments | What it returns |
| --- | --- | --- | --- |
| `list_providers` | `provider.inventory` | optional `kind`, `availability`, `detail=summary\|full`, `limit`, `cursor` | Authorized connections with stable id, label, kind, definition id, configured/enabled, passive availability class + reason code, credential state, model counts, declared/verified operation counts (and codes in full); paginated. |
| `inspect_provider` | `provider.inspect` | `connection`, optional `model`, `detail`, `operation`, `model_limit` | One connection and optional model: declared vs verified capability lists, per-operation declaration/evidence rows (full), provenance, supplier source id, adapter implementation, evidence freshness/environment, limitations, missing-evidence operations, model list, honest installed/loaded/actively-used state from evidence only, explicit `null` unknowns. |
| `diagnose_provider` | `provider.diagnostics` | `connection`, optional `model` | The existing staged passive diagnosis: summary key/detail, first blocker, independent issues, next action, stages with category (`configuration`, `authorization`, `compatibility`, `resource`, `availability`, `billing`, `capability`), facts with `null` for unknown. |
| `inspect_setup_guide` | `setup.guide.inspect` | optional `chapter`, `search`, `level=simple\|advanced\|full`, `limit`, `cursor` | The existing dynamic Guide tree: root chapters or search hits (bounded, cursor), or one chapter with children, linked setting descriptor and prerequisite/dependent dependencies. Level changes displayed detail only. |
| `inspect_resources` | `resource.inspect` | optional `detail`, `limit` | Measured RAM/VRAM/CPU with source codes and `measured`/`unknown` status, estimated reservations from the shared coordinator, explicit process-local visibility scope, full reservation rows (id, provider, engine, model, estimates) without private owner/agent/workload identifiers. |
| `propose_provider_repair` | `provider.repair.propose` | `connection`, optional `model`, `kind`, `limit` | Typed `RepairProposal`s from the existing service, each with id, kind, problem key, proposed correction, evidence, assumptions, affected settings, expected outcome, required approval, baseline revision, reversibility, verification step, change type (`configuration_patch` / `action_only`), `applies_automatically: false`, `status: proposed`, and a binding record (§5). |

Every response is a versioned JSON envelope (`schema_version: 1`, `tool`, `status`,
`passive: true`, `content_trust: "data_only"`, `data` or structured refusal fields
`reason_code`/`required_permission`/`message_key`/`message`/`target_connection`). Denials carry
`data: null` and never reveal another connection's id, endpoint, credential or diagnostic data.

Reason codes: `permission_required`, `target_out_of_scope`, `grant_revoked`, `grant_expired`,
`unknown_connection`, `unknown_model`, `unknown_chapter`, `invalid_arguments`,
`unsupported_argument`, `missing_argument`, `invalid_cursor`, `invalid_detail`,
`agent.tool.repair.stale` problems (`permission_revoked`, `permission_expired`,
`permission_out_of_scope`, `connection_missing`, `connection_changed`, `model_missing`,
`model_changed`, `credential_changed`, `configuration_changed`).

### Typed scoped permissions — `crates/rc-core/src/agent_tools.rs`

- `AgentToolPermission`: `provider.inventory`, `provider.inspect`, `provider.diagnostics`,
  `setup.guide.inspect`, `resource.inspect`, `provider.repair.propose`, and the separate
  `provider.active.operation` reserved for future active actions. `READ_ONLY` lists the six
  grantable passive permissions; an active operation is never implied by any read permission and
  cannot be granted through the read-tool UI entry point.
- `AgentToolGrant`: stable id, label, permission set, connection scope list or
  `allow_any_connection`, optional expiry, `revoked` flag kept for audit explanation. Stored in
  `Settings.agent.agent_tool_grants` (serde default → empty = deny all).
- `AgentToolPermissions`: shared live store (`Arc<Mutex<...>>`) consulted on every call.
  `authorize(permission, connection, now)` → `AgentToolAuthorization {permission, connection,
  grant_id}` or a typed denial reason. `revalidate(...)` re-checks the exact authorization
  (revocation, expiry, removed grant, changed scope) immediately before a computed result is
  published. Fail-closed: no grant, revoked, expired or out-of-scope all deny.

### Native tools and model bridge

- `crates/rc-runtime/src/native/provider_tools.rs`: six thin `NativeTool` adapters
  (`Danger::ReadOnly`) over one shared `ProviderToolContext`.
- `crates/rcommander/src/model/agent_provider_tools.rs`: builds the context from the same
  profile paths, credential presence, observed surfaces, shared resource coordinator, audit
  forward and live permission store the GUI/CLI use; offers a tool to chat only when the owner
  granted its permission (ungranted tools spend no context window but stay in the capability
  catalogue for discovery); owner grant/revoke methods with immediate effect and `chat_stop()` on
  revocation; human-review `review_agent_repair_proposal` / `apply_agent_repair_proposal`.
- `crates/rcommander/src/model/toolchat.rs`: registry includes `offered_provider_agent_tools()`;
  all calls still pass through the existing broker (admission, data-quoted result, audit).
- `crates/rcommander/src/model/capabilities.rs`: the six tools are catalogue records
  (`ReadOnly`, `Allow`, `Local`, `Ready`, schema, fingerprint) so `find_capabilities` /
  `describe_capability` can discover them by purpose even when not offered.
- `crates/rcommander/src/ui/dialogs.rs` (Security → provider inspection tools): owner toggles
  each read permission (Allow/Revoke), backed by the live store and persisted grants.
- `locales/{en,cs,ar}.toml` + `crates/rc-i18n/locales/{en,cs,ar}.toml`: permission names/help,
  refusal messages, tool scope/repair messages; RTL-safe.

### Typed repair proposals and stale binding

`propose_provider_repair` wraps the existing `RepairProposal` in `AgentRepairProposal { proposal,
binding }`. `ProposalBinding` records: connection id, connection fingerprint (evidence
fingerprint over endpoint, account, adapter id/version, protocol version, definition digest),
optional model id and model fingerprint, credential generation, permission, grant id, baseline
configuration revision and creation time.

`review_proposal` checks, in order: live permission revalidation (revoked/expired/scope), target
connection exists, connection fingerprint unchanged, target model exists and fingerprint
unchanged, credential generation unchanged, and configuration revision equals both the binding
and the proposal baseline. Any mismatch is a typed `ProposalProblem`; a stale or unauthorized
proposal is never applied. `apply_reviewed_proposal` (human-review path only; no agent tool
calls it) re-runs the review and then delegates to `provider_diagnostics::apply_repair`, keeping
the existing `ConfigError::Stale`, `ApplyReceipt` and revert behaviour. Action-only proposals
(`config_patch: None`: open wallet/settings) return `Ok(None)` and change nothing; configuration
patches change exactly the named setting through the existing `configuration::propose/apply`
contract.

## 2. Architecture review and reuse

Reused without duplication:

- Provider capability inspection: `ProviderInspectionService`, `ConnectionInspection`,
  `OperationInspection`, `EvidenceView`, `DefinitionState`, `VerificationStatus`.
- Diagnostics and repairs: `provider_diagnostics::diagnose_provider`, `passive_diagnostic_environment`,
  `propose_repairs`, `RepairProposal`, `RepairKind`, `RepairPermission`.
- Setup Guide: `provider_setup::build_guide_tree`, `GuideChapter`, `configuration::find_step`.
- Resource state: `ResourceCoordinator` (shared `Arc<Mutex<...>>`), `ResourceSnapshot`,
  `overview`, `active` reservations.
- Authorization, approval, revocation, audit: `rc_core::policy` (unchanged), `Verdict`,
  `AuditSink`/`AuditLog` (hash chain), broker ToolBroker (unchanged), `agent_origin` identity.
- Configuration: `configuration::revision`, `propose`, `apply_repair`, `ApplyReceipt`,
  `ConfigError`, `ConfigLevel`.
- Tool catalogue: `ToolDefinition`, `Danger`, capability index and discovery tools.
- Credentials: `CredentialAvailability` presence only from `guide_credentials()`; credential
  material is never read by this service.

Genuine gaps filled:

- No agent-facing headless tool contract existed: added `agent_provider_tools` service.
- Existing `policy::Operation` covers file/system actions and cannot express per-connection,
  per-purpose inspection scopes: added a separate typed `AgentToolPermission`/grant model in
  `rc-core::agent_tools`, reusing the shape of `policy::Grant`.
- A connection-scoped grant must not disclose other connections and a pending result must be
  revalidated before publication: implemented in the service and tested.
- Provider-supplied strings could carry endpoints with credentials/query tokens via diagnostic
  details or Guide descriptions: the service scrubs URL userinfo/query/fragment and strips
  control characters before bounding untrusted text.
- The capability catalogue had no provider-tool records and the registry no permission-gated
  offering: added records and gated offering.

## 3. Authorization and visibility matrix

| Permission | Scope target | Covered data | Never exposed |
| --- | --- | --- | --- |
| `provider.inventory` | any or listed connection ids | Only connections covered by an active grant: id, label, kind, definition id, availability class/reason, credential presence code, counts; full detail adds operation codes. | Endpoints, executable paths, credentials, other connections, diagnostic text. |
| `provider.inspect` | one connection (plus optional model) | Declared/verified capabilities, evidence metadata (source, time, freshness, adapter/protocol/version, environment, bounded explanation), definition metadata, model list with explicit nulls, sanitized endpoint in full detail. | Credential material, tokenized URL parts, raw provider payloads, other connections. |
| `provider.diagnostics` | one connection (plus optional model) | Staged statuses/details (URLs scrubbed), blocker, issues, facts, null unknowns. | Credential material, endpoints in raw form, other connections. |
| `setup.guide.inspect` | any or listed connection ids | Guide chapters/search/chapter details; connection chapters only for covered connections, hidden chapter ids answer `unknown_chapter`. | Chapters for uncovered connections, plugin internals beyond declarative metadata. |
| `resource.inspect` | global (grant scope not applicable) | Measured system RAM/VRAM/CPU with source codes, estimated totals, active reservation identifiers/provider/engine/model/estimates, explicit process-local visibility scope. | Reservation owner/agent/workload identifiers, other users' private workload details, cross-process claims. |
| `provider.repair.propose` | one connection (plus optional model) | Typed repairs with binding to baseline/target/grant; action-only vs configuration patch distinction. | Automatic application; applying anything; other connections. |
| `provider.active.operation` | reserved | No 2C tool checks it as satisfied; no read grant implies it; not grantable from the read-tool UI. | Future verification/discovery/apply operations are explicit and separate. |

Every call checks authorization at execution time with the live shared store; the exact
authorization is revalidated before the result is returned (a revocation in between discards the
computed result and returns `grant_revoked` with `data: null`). Collection tools additionally
re-check per-item connection scope before publication. A grant scoped to connection A never
reveals connection B's existence (unknown id and uncovered id return the same refusal shape).

## 4. Passive operation guarantees

All six tools read only: saved settings, installed definitions/plugins, previously recorded
evidence, bounded local file/path checks for configured LocalMaxxer paths, the passed resource
snapshot and the live coordinator/reservation list. They never:

- contact a provider or any network endpoint (integration fixture asserts zero requests),
- trigger model discovery or explicit verification,
- perform inference or consume paid quota,
- start/stop an engine or execute a process,
- download/import/remove a model or file,
- change configuration, switch provider/model or write evidence,
- reserve/allocate GPU/CPU memory or unload anything.

Normal authorized audit recording is the only write, and it happens through the existing
`AuditSink`/hash-chained log. When fresh verification is needed (e.g. `list_models` is
`declared_unverified`), the response identifies the operation and next step; it never fabricates
a verified result. Tests snapshot settings bytes, revision, evidence path, engine fixture
directory and coordinator reservations before/after all tools and assert equality.

## 5. Audit behaviour

Tool calls record one `Event` through the existing sink (chat worker channel drained into the
real log, or a headless sink), never directly into a second log:

- `origin`: the agent identity (`agent_origin(model, connection)`), e.g. `agent:tiny:1b`.
- `operation`: `provider-tool:<permission code>` (e.g. `provider-tool:provider.diagnostics`).
- `target`: the inspected connection id, `inventory`, `resources`, guide chapter id or `-` for
  argument errors.
- `destination`: `agent-tool`.
- `verdict`: `Approved` for `ok`/`not_found`, `Denied` for refusals and stale/revoked results.
- `note`: bounded single-line stable codes only — `permission=…; grant=…; status=ok|denied|stale|
  not_found; target=…; passive=true`, plus `; proposals=<ids>` for prepared proposals or
  `; models=<n>` for inspection; denials record `grant=-; status=denied|stale; reason=…`.

Credentials, endpoints, diagnostic details and provider text are never written to the note; a
test scans the full audit log for the fixture password/token/endpoint and diagnostic keys. A
prepared proposal is recorded as `status=ok; proposals=<id>` and is clearly distinct from any
configuration change, because the tool never applies one and the human-review apply path is a
separate model action.

## 6. Acceptance test mapping

| Case | Evidence |
| --- | --- |
| A. Authorized inventory with multiple provider instances | Runtime `inventory_lists_multiple_instances_with_stable_ids_statuses_and_is_paginated`; integration `inventory_and_inspection_cover_multiple_instances_and_match_the_cli_facts` (two Ollama instances, Strata, LocalMaxxer, two generic instances); model round `provider_tools_are_offered_read_only_only_when_their_permission_is_granted`. |
| B. Equivalent facts through GUI/CLI/agent tools | Integration test above compares per-operation `verified`, `verification`, provenance, adapter implementation, `next_step`, `model_specific`, `model_declared_support` with `providers capabilities --json`, and diagnosis `first_blocker`/`summary_key`/`independent_issues`/`next_action`/stages/facts with `providers diagnosis --json`; `guide_traversal_is_bounded_and_exposes_the_same_tree_as_the_cli` compares the whole guide tree with `providers guide-tree --json`. |
| C. Unauthorized agent gets no protected information and causes no effects | Runtime `unauthorized_agent_receives_no_protected_data_and_audit_records_denial`; integration `unauthorized_agent_gets_no_protected_data_and_passive_tools_change_nothing` (checks no endpoint/secret/token/executable path in denials); model round unoffered/uncovered calls assert `data: null` and no leak. |
| D. Permission revoked before execution | Integration `revoked_permissions_are_enforced_before_execution_and_while_a_result_is_pending` (denied `grant_revoked`, no data); runtime/model round assertions. |
| E. Permission revoked while result is pending | Runtime `pending_result_is_withheld_when_permission_is_revoked_before_publication` (publish hook revokes; result withheld; audit stale); integration same test via `call_tool_with_publish_hook` on the model context (audit stale + immediate subsequent denial). |
| F. Agent cannot inspect a connection outside its grant | Runtime `a_connection_outside_the_grant_is_refused_without_revealing_other_connections`, `grants_are_target_scoped_and_expired_grants_fail_at_execution`; model round scoped-grant denial; integration `repair_proposals_…` out-of-scope grant; integration revoked test scoped inspect denial. |
| G. API keys, passwords, sensitive values never in results/errors/audit | Runtime `malicious_provider_metadata_…`, `audit_records_agent_scope_target_operation_grant_proposal_and_no_secrets`; integration G assertions across inventory/inspect/diagnose/propose/resources/guide for userinfo+query token, plus audit note scan; URL scrub in `safe_text`. |
| H. Passive diagnostics: zero provider requests/inference/downloads/config changes | Integration passive test: loopback `CountingServer` request count 0, settings bytes/revision unchanged, evidence file absent, LocalMaxxer engine dir unchanged, coordinator reservations 0 across all six tools; runtime `passive_tools_change_no_settings_evidence_or_reservations`. |
| I. Stale repair proposal rejected without effects | Runtime `stale_and_unauthorized_proposals_are_refused_without_effects` (repeated use, newer configuration, removed/changed connection, credential generation), `model_identity_change_makes_a_proposal_stale`; integration repair test (changed endpoint, revoked grant, revision preserved, newer value preserved). |
| J. Action-only proposal produces no configuration patch | Runtime `action_only_proposal_application_never_changes_configuration`; integration repair test (`change_type=action_only`, `config_patch=null`, `changes_configuration=false`, apply returns `Ok(None)`, revision unchanged). |
| K. Unknown model size/price/context/VRAM remains explicitly unknown | Runtime `inspect_reports_declared_and_verified_separately_and_keeps_unknowns_null`, `resources_are_process_local_with_measured_estimated_and_unknown_values`; integration K assertions (`context_tokens`, `observed_context_tokens`, `size_bytes`, `price_known`, `loaded`, `actively_used` null); CLI comparison keeps unknown facts null. |
| L. LocalMaxxer, Ollama, Strata, generic fixtures consistent | Integration inventory/inspect/diagnose test compares all four kinds with CLI; LocalMaxxer engine fixture untouched; runtime `strata_desktop_host_diagnosis_uses_the_observed_surface_only`. |
| M. Resource inspection reports visibility scope | Runtime resources test; integration `resource_inspection_reports_process_local_scope_without_private_workloads` (process_local, cross_process=false, estimates, private owner/agent/workload hidden, no reservation change). |
| N. Malicious/misleading provider metadata cannot invoke tools, expand permissions or change instructions | Runtime `malicious_provider_metadata_stays_bounded_data_and_cannot_change_permissions_or_tools` (injection text + control chars in name/description; descriptors unchanged; no permission granted; denial remains); `content_trust: data_only` in every envelope; control-char stripping and URL scrub. |
| O. Large catalogues support bounded progressive inspection | Runtime `large_catalogue_uses_bounded_cursor_pages` (45 connections → 9 pages of 5, invalid cursor refused), guide pagination in integration test (root limit 3 + cursor pages, recursive progressive chapter reads), `inspect` model limit and detail levels. |
| P. Existing chat, verification, discovery, configuration, quota and workspace behaviour remains functional | Full workspace gate (§7) including `rc-core`, `rc-runtime`, `rcommander` lib tests, `provider_capability_inspection` 22 tests, `ui_smoke`, `i18n_keys`; existing exact-list tool tests updated only for permission-gated provider tools (none offered without grants). |
| Q. End-to-end fixture through the real dispatch path | Model round test `an_agent_round_dispatches_the_real_tool_path_with_authorization_results_and_audit` uses `run_tool_loop` + `ToolRound` + broker + real native registry: unoffered tool leaks nothing, scoped grant returns structured diagnosis, out-of-scope connection returns denied with audit, revocation removes the tool and leaks nothing, allowed+denied events land in the hash-chained audit log. |

Additional regression coverage: descriptor contract test (typed schemas, unique names,
fingerprints, passive/permission wording), unsupported/invalid argument tests, `no_tool` grant
fail-closed in `rc-core` (5 tests), provider-tool native registry tests (2), i18n keys.

## 7. Verification record

- `cargo fmt --all --check` — clean.
- `cargo clippy --locked --workspace --all-targets -- -D warnings` — exit 0.
- `cargo test --locked --workspace --no-fail-fast` on Windows 11 with an isolated
  `RCOMMANDER_CONFIG_DIR` — first full run exit 0; repeat run **4554 passed / 1 failed /
  45 ignored / 81 targets**, where the single failure was the pre-existing `rc-research`
  flake `service::tests::a_retrieval_records_reproducible_evidence`, which passed immediately
  on isolated rerun (`1 passed`). No 2C test failed.
- Focused: `rc-core` agent_tools 5/5 (full `rc-core --lib` 1045 passed / 4 ignored),
  `rc-runtime` agent_provider_tools 20/20 + native provider_tools 2/2,
  `rcommander` model agent_provider_tools 4/4,
  integration `agent_provider_tools` 6/6, `i18n_keys` 5/5,
  `provider_capability_inspection` 22/22 (included in the workspace run).
- `CARGO_BUILD_JOBS=6 cargo build --locked --workspace --release` — exit 0 (4m17s).
- Release CLI smoke on an isolated `RCOMMANDER_CONFIG_DIR` profile: `--version` (commit
  `67d3784f133d` dirty build), `providers list --json` (`ok`), `models list --json` (`ok`),
  `resources status --json` (`ok`, `reservation_scope=process_local`,
  `cross_process_reservations_visible=false`, `active_reservations=0`),
  `providers guide-tree --json` (`ok=true`, `passive=true`, 19 chapters),
  `config list --level=simple --json` all exit 0. Owner profile not used.
- WSL Debian 13 (Rust 1.101.0), isolated profile and `CARGO_TARGET_DIR`:
  focused `rc-core agent_tools` (5/5), `rc-runtime agent_provider_tools` (20/20),
  `rcommander --test agent_provider_tools` (6/6) and `--test i18n_keys` (5/5) passed.
  A subsequent full-workspace WSL run failed to compile test binaries because the WSL ext4
  filesystem returned `Input/output error` / `Read-only file system` (environment failure,
  `touch`/`du` also failed afterwards); no code test failed before that. Hosted Linux CI
  supplies the Linux workspace verification for the pushed revision.
- Hosted CI on `b19fb30e5ccb8cbfda7d057a3be0e9c7641cce5f`:
  [Linux UI regressions run 52091334090](https://github.com/afrowaveltd/RCommander/actions/runs/52091334090)
  succeeded; [Quality gates run 52091334107](https://github.com/afrowaveltd/RCommander/actions/runs/52091334107)
  succeeded (Linux format, authentication guard, model/tool contracts, full workspace tests,
  clippy and release workspace build; Windows authentication guard; opt-in SFTP/UI snapshot/
  Windows artifact jobs skipped as configured).

## 8. Known limitations and unverified behaviour

- No live provider, cloud service, Strata desktop host, LocalMaxxer engine, Ollama server or
  generic server was contacted: all evidence is deterministic loopback/file fixtures. No paid
  inference, model download, engine start or release publication occurred.
- Inventory availability is evidence-classified: without fresh host evidence a connection is
  `unknown` (`reachability_unknown`), never assumed reachable or unreachable; LocalMaxxer checks
  only bounded local file facts (`executable_exists`, `models_directory_exists`, recognized
  file count) and never starts the engine.
- `model_state.installed/loaded/actively_used` are `true` only when existing evidence supports
  them and otherwise `null`; a generic adapter that does not declare `LoadModel` can never
  report `loaded=true` from this build's evidence even if a server happens to load models.
- Repair proposals are passive and never applied by an agent: the apply path is the existing
  owner-review contract (`apply_reviewed_proposal`/`apply_agent_repair_proposal`) and no UI
  button for applying an agent proposal was added in 2C (the existing Setup Guide/Providers
  repair UI remains the review surface).
- Tool offering is permission-gated: an ungranted tool is discoverable via
  `find_capabilities`/`describe_capability` but not offered directly; the capability summary
  names the required permission. Models using providers without capability discovery must rely
  on the owner granting permissions first.
- The UI permission section grants any-connection scope only; finer connection-scoped grants are
  expressible in settings/tests and honoured by the service, but no dedicated per-connection
  picker was added.
- No MCP server exposure, ACP/subprocess execution, Setup Guide assistant, executable plugins or
  active operations were implemented (explicitly 2D or later; future review notes recorded
  separately in [AgentToolingEngineeringReview-2026-12-27.md](AgentToolingEngineeringReview-2026-12-27.md)).
- Audit events from `call_provider_agent_tool` are drained through the existing chat audit
  channel; a headless caller that wants immediate persistence must drain/finalize the same way
  the chat loop does (existing behaviour of `AuditForward`).
