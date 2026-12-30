> **Update 30 December 2026 (ORD.1).** Agent tool permissions now total **34** (33 grantable,
> 26 external-grantable) with three order permissions: `external.orders.observe` (read orders the
> session participates in), `external.orders.participate` (comments, drawer edits, tasks/evidence,
> handoff) and `external.orders.manage` (create, invite/remove, lifecycle, assignment decisions).
> Order visibility additionally requires active order participation and is scoped per order; no
> permission grants personal memory, mail, residence or another customer's order. See
> [Docs/Orders-ORD1-2026-12-30.md](Orders-ORD1-2026-12-30.md).

# Milestone 2C.1 — Scoped agent permissions, human repair review and independent configuration recovery

Status: implemented and fixture-verified on 2026-12-27. No provider, engine, cloud service,
paid inference, model download or owner profile was contacted or modified. Only temporary
profiles, in-process loopback fixtures (which received zero requests) and temporary files
were used. Milestone 2D was not started.

## 1. Objective and result

2C gave authorized agents passive tools (inventory, inspection, diagnosis, Setup Guide,
resources and typed repair proposals) with profile-wide connection-scoped grants and a
human-review apply path. 2C.1 closes four concrete gaps without introducing a parallel
identity, permission, diagnostic or configuration system:

1. **Owner-facing permission management** — select one connection, several connections or
   all connections explicitly; select individual read-only permissions; choose an agent
   scope (specific agent(s) or explicitly all agents); choose expiration where supported;
   show grants with effective scope, expiry and status; revoke one or all.
2. **Agent identity separated from the serving model** — permissions bind to a stable
   logical agent identity, not to the model currently serving it.
3. **Human review of agent repair proposals** — the original typed proposal stays under
   runtime ownership; the owner sees who prepared it, the affected connection/model, the
   problem, evidence/assumptions, current and proposed values (safely displayed), expected
   consequences, reversibility and verification; approve/apply, reject, open manual settings
   and revert where supported.
4. **Independent configuration recovery** — an unrelated pre-existing invalid connection no
   longer blocks proposing or applying a repair to another connection, while newly introduced
   invalid state, global invariants and existing invalid state remain enforced and visible.

## 2. Agent identity and permission scope

### 2.1 Identities

- The **requesting agent** is the stable logical identity carried by
  `ProviderToolContext.agent_id` and recorded in `ProposalBinding.agent_id`.
  - Ordinary desktop chat: `chat` — the existing SOUL agent key, now named by
    `rc_core::agent_soul::CHAT_AGENT_ID` and reused by the chat/SOUL paths.
  - Bootstrap agent: `rc_runtime::bootstrap_agent::BOOTSTRAP_AGENT_QUALIFICATION`
    (`bootstrap.local-ai-setup`) while the chat session carries that specialization.
  - Any other existing logical identity string (for example a workload `agent_id`) can be
    selected as an explicit custom agent; no second registry or identity store was created.
- The **serving model** is `ProviderToolContext.model_id`, the catalogue model id currently
  selected for the session. It is audit/display metadata only: it never grants, widens or
  narrows a permission. `ProposalBinding.serving_model_id` records it at preparation time.
- The **inspected connection** stays a separate grant target (`connections` /
  `allow_any_connection`) and the inspected model stays the optional target model.
- The **authorization scope** is the grant's `(permissions, connections, agents, expires,
  revoked)` tuple.

`current_agent_id()` returns the Bootstrap qualification when the chat session has a
specialization and `chat` otherwise. Changing the serving model in the same session does not
change the agent identity; two independent agents using the same underlying model remain
separate identities.

### 2.2 Review of existing authorization binding before 2C.1

- `Settings` is profile-scoped, so `Settings.agent.agent_tool_grants` was shared by every
  session and workspace inside the profile. Workspaces and sessions were not (and are not)
  grant subjects; only the profile, connection target and — new in 2C.1 — the logical agent
  bind a grant.
- 2C authorization checked only `(permission, connection, expiry, revoked)` and built the
  audit origin with `broker::agent_origin(model, connection)` = `agent:<serving model>`.
  That meant a provider-tool grant was effectively available to any agent context in the
  profile (at the time only the ordinary chat agent), and an agent was indistinguishable from
  the model serving it.
- The existing `policy` pre-approvals are per tool/scope with server+scope keys and the
  broker records the model-based origin for ordinary tool calls. 2C.1 does not replace that
  infrastructure: it keeps the same settings store, live shared permission snapshot, broker
  audit log and model/policy refresh path, and adds the smallest binding needed to separate
  requester agent identity from the serving model.

### 2.2 Grant extension and migration semantics

`rc_core::agent_tools::AgentToolGrant` gained:

- `agents: Vec<String>` (skipped when empty in serialized settings);
- `allow_any_agent: bool` with a missing-field deserialization default of `true`.

Migration rules:

- A 2C grant had no agent fields and was profile-wide (there was one built-in chat agent).
  Loading old settings therefore yields `allow_any_agent = true`, preserving the grant's
  effective scope. This neither narrows nor broadens existing permissions and requires no
  data migration.
- `AgentToolGrant::new` keeps the same profile-wide default for programmatic and 2C-test
  compatibility; `.agent(id)` / `.agents([...])` narrow it, `.any_agent()` makes a broad
  scope explicit. The owner UI always sets a scope explicitly and creates a new grant from
  the chosen form; it never edits or widens an existing grant.
- `authorize`/`is_granted`/`revalidate` (the 2C agent-less calls) only accept a grant with
  `allow_any_agent = true`, so an agent-scoped grant can never be treated as broad by an
  older caller. Every tool path uses the agent-aware `authorize_for`, `is_granted_for` and
  `revalidate_for` with the live requesting agent.
- Denial reason `agent_out_of_scope` (code `agent_out_of_scope`, message key
  `agent.tool.deny.agent_out_of_scope`) informs the agent that the permission is not granted
  to it without revealing which other agent holds a grant. Priority is: no matching grant →
  `permission_required`; matching grant but none for this agent → `agent_out_of_scope`;
  matching agent grant revoked → `grant_revoked`; expired → `grant_expired`; connection not
  covered → `target_out_of_scope`.
- Audit origin is `agent:<agent_id>`; the audit note records `agent=<id>; model=<serving id>;
  permission=...; grant=...` with sanitized, bounded identifiers. The serving model is no
  longer used as the agent origin.

Reconciliation tests cover the same agent under two different serving models (permitted in
both), two agents under the same model (one permitted, one refused with `agent_out_of_scope`),
agent-scoped revalidation after revocation, and old settings JSON/TOML without agent fields.

## 3. Owner permission management UI

`Options → Security` (`crates/rcommander/src/ui/dialogs.rs`) now has:

- **Existing grants** — a collapsed row per grant whose header shows permissions, effective
  connections, effective agents, expiry and status (Active / Expired / Revoked). Expanding
  shows the same fields, the stable grant id and a per-grant **Revoke** button. A
  **Revoke all grants** button is shown while any grant is active. Revocation updates the
  live shared store immediately and mirrors the change into the open options draft so saving
  does not resurrect a revoked grant.
- **Create a scoped grant** (progressive disclosure, closed by default) — permission
  checkboxes (the six read-only permissions, with existing name/help keys); connection
  selection with explicit **All connections (explicitly selected)** or a multi-select list of
  the current profile connections; agent selection with explicit **All agents in this
  profile (explicitly selected)**, checkboxes for the chat agent and Bootstrap agent, and an
  “Another agent id…” input that adds explicit custom identities; an **Advanced** subsection
  with expiration (no expiry, 1 hour, 1 day, 7 days) and an effective-scope summary.
- Validation is model-side (`Model::grant_agent_tool_scope`): empty permissions, unknown or
  empty connections, empty agents, control characters in agent ids and non-future expiry are
  refused with localization keys; nothing is granted on error. A request creates exactly the
  chosen scope; a narrow request never mutates a broader existing grant.
- Settings compatibility: grants are still stored in `Settings.agent.agent_tool_grants`;
  legacy settings load without changes (Section 2.2). All new text exists in EN/CS/AR in
  both locale trees; the Security section uses the existing RTL-safe layout primitives.

## 4. Human review of agent repair proposals

### 4.1 Runtime ownership and lifecycle

- `rc_runtime::agent_provider_tools::AgentProposalRegistry` is a session-scoped, bounded
  (64 entries) store of `StoredAgentProposal { proposal, state, updated_at }` held by
  `Model` and shared with worker contexts. Proposals are **not persisted**: after a restart
  they are gone and a stale baseline could not be applied anyway.
- The service publishes a typed proposal only after the call was authorized, computed and
  revalidated against the live permissions and result scope. A withheld result (for example
  revocation while pending) leaves no proposal in the registry.
- A duplicate proposal id never overwrites an existing entry or its owner decision.
  `AgentProposalState` is `Pending → Rejected` or `Pending → Applied { receipt: Option<Box<ApplyReceipt>> }`
  and `Applied → Reverted`. Action-only proposals have `Applied { receipt: None }` and no
  revert.
- `ProposalBinding` now also carries `agent_id` and `serving_model_id` (serde-defaulted for
  compatibility with 2C-shaped proposals) alongside the existing connection/model
  fingerprints, credential generation, permission, grant id and baseline revision.

### 4.2 Owner review surface

The same Security page lists runtime-held proposals with their state. Expanding a proposal
shows:

- preparing agent (`agent_id`) and serving model (`serving_model_id`), separately;
- affected connection and optional model;
- the problem description, evidence and assumptions (localized keys);
- for configuration patches: the setting step, target, current value and proposed value;
  for action-only proposals: an explicit explanation that only a dialog is recommended;
- expected outcome, reversibility and how the repair can be verified;
- for applied proposals: the existing `ApplyReceipt` step id; for pending proposals that no
  longer pass review, the stale explanation and stable refusal code;
- actions: **Approve and apply**, **Reject**, **Open manual settings** (Models, or Wallet for
  `open_wallet`) and **Revert applied change** when a receipt exists.

**Safe display:** current/proposed values are rendered from typed `ConfigValue`s; URLs pass
through `mask_sensitive_text` (userinfo, query string and fragment removed), secret values
are represented only as `configured (value never shown)` / `not configured`, and no
credential is placed in the registry, UI labels, audit records or proposal envelopes.
Evidence and assumptions are rendered as data, never executed or reconstructed into a
change.

### 4.3 Exact correspondence and revalidation

- UI actions address proposals **by id**. `Model::approve_agent_repair_proposal(id)` loads
  the stored original typed proposal and applies it; the UI never supplies a proposal or
  reconstructs one from chat text.
- `Model::apply_agent_repair_proposal(&proposal)` additionally checks registry integrity:
  if an entry exists for that id, a differing copy is refused with `proposal_changed` and a
  rejected/applied/reverted entry is refused with `proposal_rejected` /
  `proposal_already_applied` / `proposal_reverted`.
- Immediately before apply, `review_proposal` revalidates the live permission grant (for the
  preparing agent and connection), target connection fingerprint, target model identity,
  credential generation and configuration revision against the stored binding, using the
  existing `ProposalReviewEnvironment` path. Failures produce no configuration change.
- Applied configuration changes continue through `provider_diagnostics::apply_repair` →
  `configuration::propose/apply` and preserve the existing `ApplyReceipt` and revert
  contract. `revert_agent_repair_proposal(id)` uses the receipt stored in the registry state
  and the existing `configuration::revert`; after an unrelated settings edit, the existing
  `Stale` rule applies. Revoking permission while a proposal is pending does not modify
  configuration; approving then fails before any write (and is audited as refused).
- Audit records use the existing hash-chained `AuditLog`:
  `agent-repair:apply` (Approved + `status=applied` or `status=action_only_reviewed`;
  Denied + `status=refused`), `agent-repair:reject` (Denied + `status=rejected`,
  `decision=owner`) and `agent-repair:revert` (Approved + `status=reverted`,
  `decision=owner`). Origin is `agent:<preparing agent id>`; notes contain agent, serving
  model, permission, grant, proposal id, connection and status only — never values, URLs or
  credentials.

Nothing in the agent tool layer applies a proposal automatically; the tools remain passive
and review-only.

## 5. Independent configuration recovery

### 5.1 Findings instead of a single first error

`rc_core::model_catalog::CatalogFinding { code, subject, detail }` with
`ModelCatalog::validate_findings()` enumerates every validation finding deterministically,
with stable codes/subjects and URL-safe details (a bad URL finding reports the reason, never
the URL or its credentials). Existing `ModelCatalog::validate()` behavior is unchanged for
existing callers.

`rc_runtime::configuration::ensure_no_new_catalog_findings(baseline, candidate)` compares
the multisets of findings: every candidate finding must match an identical baseline finding.
A candidate that keeps an unrelated pre-existing finding is allowed; a candidate that
removes findings (repairing the target) is allowed; a candidate that adds or changes any
finding is refused with `ConfigError::InvalidValue` naming the finding's detail and subject.
The check runs in both `propose` and `apply` (before `*settings = draft`), so even a forged
proposal cannot introduce invalid state.

### 5.2 Guarantees and limits

- An unrelated invalid connection (for example an empty base URL, invalid id, duplicate id,
  duplicate model binding, missing identity, invalid price/context limits or dangling
  quota/route reference) remains visible in `validate_findings()` and `validate()` and does
  not prevent proposing or applying a repair to another connection.
- Global invariants are not disabled: duplicate ids, duplicate model bindings, quota and
  route references, invalid limits and context/output relationships still produce findings;
  introducing or changing any finding fails the proposal/apply with the explicit reason.
- Changes touch only the targeted setting (and existing derived changes from the existing
  configuration contract); unrelated connections/settings are not deleted, disabled or
  rewritten. Tests compare the full settings tree before/after and verify revert restores
  the exact baseline.
- `Model::apply_provider_repair` no longer runs a full-catalog rejection after applying;
  the authoritative compare happens inside `configuration::apply` before assignment.
- If a particular global invariant genuinely prevents the requested repair, the candidate
  finding check refuses the change and reports the finding detail and subject explicitly
  (rather than disabling validation).

## 6. Passive, privacy and security properties

- The six tools remain `Danger::ReadOnly`, passive, permission-gated and never contact a
  provider, download models, start engines, run inference, reserve memory or change
  configuration; the loopback fixture in the integration test received zero requests.
- Proposal preparation remains review-only; approval/application/rejection/revert are
  owner-action methods that no agent tool calls.
- No credential disclosure: UI display masks URL credentials/query/fragment and never shows
  secret values; audit notes contain only stable identifiers and codes; catalog findings avoid
  URLs; proposal registry stores typed proposals without credentials.
- Revocation remains immediate for follow-up calls and pending results; agent-scoped
  revocation affects only that agent's grant independently.

## 7. Acceptance test mapping

| Acceptance area | Where verified |
| --- | --- |
| Single and multiple connection selection; explicit all-connection grant | `Model::owner_scoped_grants_are_explicit_agent_scoped_and_never_widen_existing_grants`, integration `owner_scoped_grants_agent_identity_and_independent_recovery_preserve_unrelated_invalid_state`, UI form interaction in `security_page_lists_scoped_grants_and_agent_repair_proposals` |
| Independent grant revocation | same model/integration tests; `revalidation_tracks_agent_scope_changes_and_independent_revocation` |
| Expiration and permission changes | `agent_tools` scoped tests, runtime `an_expired_agent_scoped_grant_publishes_no_data`, model invalid-expiry validation |
| Agent identity isolation (same model / different model) | runtime `agent_identity_is_independent_of_the_serving_model_for_tools_and_audit`, core scoped/revalidation tests, model offering across serving-model change |
| Existing settings migration and compatibility | core `settings_with_2c_grants_load_without_silently_narrowing_or_broadening_them`; legacy JSON grant test |
| Proposal review and rejection without effects | model owner-review test; UI review test (approve/revert) |
| Approved application and receipt; revert | model owner-review test; integration apply/revert with receipt; UI approve/revert |
| Stale proposal refusal; revocation during review | model owner-review test; existing 2C stale tests; runtime permission revalidation |
| Exact correspondence between reviewed and applied change | `ProposalProblem::ProposalChanged` tampered-copy test; id-based approval in model/UI/integration; runtime registry original-preservation test |
| Independent recovery with another invalid connection | runtime `independent_connection_repair_succeeds_while_unrelated_invalid_connection_stays_visible`; integration test with `catalog-broken` |
| Preservation of global configuration invariants | runtime `a_change_that_introduces_a_new_catalogue_finding_is_refused_even_with_baseline_broken` and `apply_rechecks_new_catalog_findings_before_writing_anything` |
| No credential disclosure in UI, logs or audit | UI `credential_bearing_values_are_masked_in_the_owner_review_display`; integration audit assertions; runtime audit test; finding-detail URL check |
| Existing 2C passive guarantees | existing 2C integration tests (zero loopback requests, zero changes) plus new integration zero-request assertion |
| EN/CS/AR and RTL behavior | new keys appended to all six locale packs; `i18n_keys` test validates every UI literal across locales; Security page uses existing RTL-safe egui layout; UI render test exercises the form/proposal page |
| Relevant GUI regression and integration tests | `ui::dialogs::plugins_tests` (7 passed), `tests/agent_provider_tools` (7 passed), plus workspace gates |

## 8. Verification record

Recorded in `ImplementationStatus.md` and `DevelopmentHandoff.md` with exact commands,
revisions, counts and hosted CI links. Verification used isolated temporary
`RCOMMANDER_CONFIG_DIR` profiles; no owner configuration, wallet, models or services were
touched.

## 9. Known limitations

- Runtime agent repair proposals are intentionally session-scoped and not persisted; a
  restart clears pending proposals.
- The owner review surface lives in `Options → Security`; dedicated chat/Setup Guide panes
  remain for 2D.
- `Revert` follows the existing `ApplyReceipt` contract: any later settings edit (including
  creating/revoking a grant, which writes settings) makes the receipt stale and refuses
  revert rather than overwriting newer settings.
- Catalog validation findings cover the model catalogue's global invariants; there was no
  separate general settings validator to preserve. New global invariants should be added as
  `CatalogFinding`s or an equivalent explicit finding so the baseline/candidate comparison
  continues to enforce them.
- MCP/ACP integration, active provider operations and milestone 2D are out of scope and not
  started.
