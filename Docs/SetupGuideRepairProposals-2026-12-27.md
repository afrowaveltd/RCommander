# Milestone 2D.2 — Contextual repair proposals and assisted configuration recovery

Design, trust boundaries, proposal lifecycle, acceptance mapping and verification record.
Date: 2026-12-27. Branch: `main`. Follows Milestone 2D.1
([Docs/SetupGuideAssistant-2026-12-27.md](SetupGuideAssistant-2026-12-27.md)).

## 1. Outcome

The read-only Setup Guide assistant may now **prepare** typed repair proposals for the diagnosed
provider connection when the owner explicitly asks for a repair (conversationally or through the
**Prepare a repair** action) and grants the independent `provider.repair.propose` permission.
Proposals are still held and revalidated by the trusted runtime, presented as contextual cards in
the Setup Guide assistant panel, and applied only by an explicit owner decision through the
existing human-review contract (`AgentProposalRegistry`, `review_proposal`,
`apply_reviewed_proposal`, `ApplyReceipt`, `revert_repair`). The assistant never approves,
applies, rejects or reverts anything, never writes configuration and never starts active provider
operations. Manual Guide, passive diagnosis and read-only assistance remain fully usable without
AI, permissions or a model.

## 2. Reused infrastructure (no parallel engine)

| Need | Existing owner reused |
| --- | --- |
| Passive tools, envelopes, schema version | `rc-runtime::agent_provider_tools` (`ProviderToolContext`, `call_tool`, `AgentProposalRegistry`, `review_proposal`, `StoredAgentProposal`, `AgentProposalState`) |
| Typed repairs and binding | `provider_diagnostics::{diagnose_provider, propose_repairs, apply_repair, revert_repair}`, `AgentRepairProposal`, `ProposalBinding`, `apply_reviewed_proposal` |
| Configuration baseline/apply/revert | `configuration::{revision, read_value, propose, apply}` + `ApplyReceipt` |
| Diagnostics environment | shared `provider_diagnostics::passive_diagnostic_environment` (GUI/CLI/agent tools compute the same diagnosis) |
| Permissions | `rc-core::agent_tools` scoped grants (`Settings.agent_tool_grants`), checked at execution and revalidated before publication/review/apply |
| Audit | `AuditSink` / shared audit chain, origins `agent:setup.guide.assistant`, operations `provider-tool:*`, `agent-repair:apply|reject|revert` |
| Owner review UI | existing Options → Security section (`crates/rcommander/src/ui/dialogs.rs`), now sharing presentation helpers with the Setup Guide cards |
| Assistant loop | `rc-runtime::setup_assistant` (bounded 4-round tool loop, context estimation with tool schemas, pruning, cancellation, deterministic fallbacks) |
| Localization | both locale trees `{locales,crates/rc-i18n/locales}/{en,cs,ar}.toml`, enforced by `tests/i18n_keys.rs` |
| Provider admission/privacy | existing admitted `Dispatcher<LlmBackend>`, quota ledger, remote consent and egress policy |

No new configuration store, permission store, diagnostic engine, repair engine or proposal
registry was introduced.

## 3. Identity and least-privilege permissions

- Logical assistant identity remains `setup.guide.assistant`
  (`rc_core::agent_tools::SETUP_ASSISTANT_AGENT_ID`). The serving catalogue model id is audit and
  display metadata only; two agents using the same serving model never share grants.
- The default assistant mode stays **read-only** (the five read-only tools). `propose_provider_repair`
  is added to the offered tool list only when **both** the turn is an explicit/authorized repair
  workflow **and** the assistant identity holds `provider.repair.propose` for the target connection
  at that moment.
- `setup.assistant.repair.permission.*` explains in plain language who is asking, which connection
  is affected, why the permission is needed, what is allowed, what remains prohibited (configuration
  writes, active operations, `provider.active.operation`, autonomous provider contact, extra data
  or permissions for a remote model), and the one-hour expiry. Owner choices: allow temporary
  repair preparation, open detailed permission settings, continue with manual assistance, decline.
- Allowing reuses a valid existing repair grant or creates one narrow assistant- and
  connection-scoped grant (only the missing permission; if read-only permissions were absent they
  are included in the same temporary grant). It never widens, renames, or extends an existing
  grant's expiry. Revocation and expiration take effect immediately and fail closed.
- No agent-callable approve/apply/reject/revert tool exists; no grant in this milestone ever
  includes `provider.active.operation`.
- A conversational repair request (EN/CZ/AR phrase set) only enters the proposal workflow within
  the granted permissions; it is never approval to apply a change.

## 4. Proposal lifecycle and trust boundaries

1. **Preparation (worker turn).** The app builds one `ProviderToolContext` with
   `agent_id = setup.guide.assistant`, the selected serving model id, current credential
   generations, resource snapshot and a **per-turn staging `AgentProposalRegistry`**. The model
   receives only short tool descriptions, compact Guide context and (after a tool call) a compact
   summary of runtime-held proposals: `id`, `kind`, `change_type`, flags, `problem_key`,
   `proposed_correction`, `verify_step` and a note. Full `config_patch`, `ProposalBinding`,
   fingerprints and grant internals never enter model context.
2. **Model output is data.** The only way to create a proposal is the runtime-owned
   `propose_provider_repair` tool with its typed schema. Unknown fields such as a model-supplied
   `config_patch`/`value`, Markdown, JSON or instructions are rejected as `invalid_arguments`
   before any proposal exists; settings stay byte-identical.
3. **Acceptance and publication.** When the owner thread accepts a non-cancelled turn, it iterates
   the staging registry and revalidates each stored proposal with `review_proposal` against the
   live permission store, current connection/model fingerprints, credential generation, provider
   definition and configuration baseline. Only then is the original typed proposal published to
   the profile `AgentProposalRegistry` and its id recorded for the contextual cards. Cancelled
   turns, late worker results after cancellation, revocation during a turn and withheld results
   publish nothing.
4. **Review and application.** Owner actions (Setup Guide card or Options → Security) operate on
   the runtime-held original by id. `approve_agent_repair_proposal` revalidates immediately before
   applying the exact stored typed proposal through the existing configuration contract; a stale,
   rejected, revoked, expired, changed or unknown proposal changes nothing and returns a localized
   explanation plus stable machine code. `reject_agent_repair_proposal` records the decision without
   configuration change. `revert_agent_repair_proposal` uses the existing `ApplyReceipt` contract
   and refuses a stale revert (preserving later configuration changes).
5. **After apply.** The existing refresh path updates passive diagnostics and settings; the card
   distinguishes configuration success (`ApplyReceipt`) from verified provider functionality,
   offers an explicit metadata-only verification action
   (`setup_assistant_verify_connection_metadata`, reusing `start_provider_verification` with
   `VerificationScope::metadata_only()`), preserves admission/resource/privacy/quota/payment
   policies, and offers receipt-based revert while still valid. No paid inference, model download,
   engine start or automatic active provider verification is triggered.
6. **Action-only proposals.** `config_patch: None` proposals only recommend a manual step (for
   example opening the wallet or starting an external application). Approval marks them reviewed
   (`Applied { receipt: None }`); it never executes the operation, and the copy explicitly says a
   recommendation is not proof that the problem is resolved. Navigation to an existing owner
   surface (`Open manual settings` / Guide chapter) is a separate user action.

### Defects discovered and corrected

- **Proposal identifier reuse on repeated preparation (M).** `repair_id(kind, connection, target,
  revision)` was deterministic from the baseline only, so rejecting or re-preparing the same repair
  could collide with an older runtime entry (different binding/grant/terminal state). Proposal ids
  now include a fresh per-preparation unique suffix while keeping the stable prefix, and
  publication/review never re-associates an older entry. Regression tests:
  `repeated_preparation_never_reuses_an_older_proposal_binding_or_state`,
  `proposal_registry_tracks_review_states_without_overwriting_original`,
  `rejection_leaves_configuration_unchanged_and_repeated_preparation_gets_new_binding`.
- **Split-grant reuse (E).** Requesting repair permission when the read-only permission already
  lived in a separate grant created a duplicate grant instead of reusing the valid repair grant.
  Reuse now matches an active assistant/connection grant covering the repair permission; the expiry
  is not extended and no grant is widened.
- **Secret exposure through provider chapter text (V).** The generated provider chapter
  description includes the configured endpoint, which can contain URL credentials or query
  tokens. The assistant context snapshot and runtime `context_message` now scrub URL
  credentials/query/fragment and label the context as data (not verified instructions); the Setup
  Guide chapter description is masked in the UI; audit notes carry no endpoints/credentials.
- **Audit note truncation/duplicate status (audit consistency).** Owner decision audit notes had a
  duplicated `status=status=` prefix and placed `decision=owner` at the end where bounding could
  truncate it for long unique proposal ids. Status/decision now lead the bounded note.

## 5. Contextual cards, alternatives and recovery UI

`crates/rcommander/src/ui/setup_assistant_view.rs` renders runtime-held proposals directly inside
the Setup Guide assistant panel (shared helpers in `ui/agent_proposal_view.rs`, also used by
Options → Security so both surfaces show the same state labels, masked values and actions).

- **Basic information**: problem, proposed solution, affected connection/model, expected benefit,
  whether configuration changes, reversibility, status, validity and a recommended badge for the
  first pending configuration patch (or first pending recommendation). `Show technical details` is a
  nested collapsible, collapsed by default; the basic workflow is understandable without it.
- **Technical details**: setting/target, current value (read-only, masked; secret values shown
  only as configured/missing), proposed value, affected settings, evidence, assumptions,
  unknown/unverified note, verification procedure, proposal id, grant id, baseline revision,
  credential generation, provider definition digest, responsible logical assistant and serving
  model.
- **Owner actions**: Review and apply (label **Review recommendation** for action-only), Reject,
  Open manual settings, Return to Guide chapter, Revert applied change, Verify connection metadata
  (explicit metadata-only check), Prepare a fresh repair, Ask for a fresh diagnosis.
- **Multiple alternatives**: all legitimate proposals returned by the existing repair service are
  listed; one is marked recommended only when its evidence supports it; nothing is auto-applied.
  Applying one proposal that changes the same connection/baseline makes the other stale; approval
  refuses it and the card offers a fresh diagnosis; the stale entry keeps its state instead of
  being silently replaced.
- **Recovery explanations**: each `ProposalProblem` maps to a localized explanation plus its stable
  code (revoked, expired, out of scope, scope changed, connection/model missing or changed,
  credential generation changed, configuration changed including another repair, unknown,
  rejected, already applied, reverted, changed, not reversible). An id whose runtime registry entry
  disappeared renders an honest “Proposal no longer available” card with fresh repair/diagnosis
  options and no apply button.
- **Respectful communication**: system instructions and UI copy use polite, non-blaming language,
  explain jargon simply, ask short helpful questions, state uncertainty and respect decline;
  Simple/Advanced/Full levels change explanation depth only, never diagnostic quality, correctness
  or safety.
- **Accessibility/localization**: wrapped/selectable text, scrolling bounded panel, RTL direction
  respected by egui layout, all new keys translated in English, Czech and Arabic in both trees.

## 6. Acceptance-test mapping

All tests use isolated temporary profiles/workspaces and deterministic in-process loopback
Ollama-protocol fixtures; no live provider, paid inference, model download, owner profile or engine
start is used.

| ID | Scenario | Deterministic coverage |
| --- | --- | --- |
| A | Read-only assistant unchanged without proposal permission | `setup_assistant::tests::assistant_tools_are_only_the_granted_read_only_five_and_never_repair`; `setup_assistant_repair::read_only_turns_hide_repair_tool_and_model_generated_patches_cannot_execute`; `setup_guide_assistant` suite (13) |
| B | Repair tool only in appropriate authorized workflow | `setup_assistant::tests::repair_tool_is_offered_only_in_an_authorized_repair_workflow_and_returns_compact_results` (2048/8192); integration read-only test tool lists |
| C | Missing permission produces contextual permission request | `setup_assistant_repair::missing_repair_permission_gives_contextual_request_and_narrow_scoped_grant`; `repair_permission_prompt_ui_explains_scope_and_allows_or_declines` |
| D | Declining preserves manual assistance | `declining_repair_permission_preserves_manual_and_offline_assistance`; UI prompt decline path; offline zero-provider `setup_guide_assistant::zero_providers_offline_manual_assistance_is_passive_and_never_circular` |
| E | Agent and connection scopes enforced | `missing_repair_permission...` (split grant scope/expiry/reuse/revoke); runtime `two_agents_with_the_same_serving_model_do_not_share_grants`, `agent_identity_grants_do_not_cross_to_assistant_or_other_agents`, `proposal_review_refuses_a_grant_whose_scope_changed_after_preparation` |
| F | Valid typed proposal reaches contextual review UI | `guide_review_card_shows_progressive_details_and_applies_original_proposal`; `end_to_end_diagnosis_proposal_approval_passive_reinspection_and_revert` |
| G | Model-generated configuration patches cannot execute | Runtime `model_supplied_configuration_patch_arguments_are_never_executed`; integration read-only smuggled-patch test (`invalid_arguments`, settings revision unchanged) |
| H | Approval applies exactly original reviewed proposal | `end_to_end...`; `guide_review_card...`; runtime `stale_and_unauthorized_proposals_are_refused_without_effects`; existing `tests/agent_provider_tools.rs` approve flow |
| I | Rejection leaves configuration unchanged | `rejection_leaves_configuration_unchanged_and_repeated_preparation_gets_new_binding` |
| J | Revocation/expiration invalidate pending proposals | `revocation_expiration_and_changed_binding_refuse_application`; runtime `expired_grant_refuses_pending_proposal_review`, `pending_result_is_withheld_when_permission_is_revoked_before_publication`, `an_expired_agent_scoped_grant_publishes_no_data` |
| K | Changed credentials/connection/model/baseline refuse application | Integration `revocation_expiration_and_changed_binding_refuse_application` (baseline, connection, missing/changed model, revocation); runtime `stale_and_unauthorized...` (credential generation, connection missing/changed, baseline) + `model_identity_change_makes_a_proposal_stale` |
| L | Multiple proposals and mutually invalidating alternatives | `multiple_alternatives_mutual_invalidation_and_action_only_review_only`; runtime `proposals_mark_one_existing_option_as_recommended_without_applying_anything`, `repair_proposals_are_typed_passive_and_distinguish_configuration_from_action_only` |
| M | Repeated proposal identities cannot reuse incorrect bindings | Runtime `repeated_preparation_never_reuses_an_older_proposal_binding_or_state` (rejection, grant replacement, other agent, eviction), `proposal_registry_tracks_review_states_without_overwriting_original`; integration rejection test |
| N | Action-only proposals never execute external operations | Integration `multiple_alternatives...` (receipt `None`, no dialog opened, settings revision unchanged); runtime `action_only_proposal_application_never_changes_configuration` |
| O | Applied changes support receipt-based revert | `end_to_end...` and `guide_review_card...`; existing Security-page `security_page_lists_scoped_grants_and_agent_repair_proposals` |
| P | Stale revert preserves subsequent configuration changes | `stale_revert_preserves_subsequent_configuration_changes` |
| Q | Remote assistance disclosure/consent boundaries | `remote_help_consent_compact_context_and_secret_redaction` (no request before consent, explicit per-model consent, compact summary only, no remote permissions); `setup_guide_assistant::remote_assistance_requires_independent_consent_and_refuses_without_transmission` |
| R | Cancellation and late worker results cannot publish proposals | `cancellation_and_late_worker_results_cannot_publish_obsolete_proposals` (gated second round, staging only, cancel + release, zero published); runtime cancellation; `setup_guide_assistant::cancellation_and_return_to_manual_are_responsive_and_do_not_change_settings` |
| S | Guide and Security review surfaces remain consistent | Shared `ui/agent_proposal_view::{proposal_state_key, config_value_display, mask_sensitive_text}` + `masked`/state rendering assertions; integration Guide card apply/revert; existing `plugins_tests::security_page_lists_scoped_grants_and_agent_repair_proposals` |
| T | Small and large context windows | Runtime `small_and_large_windows_bound_context_and_trim_history`, repair test with 2048 and 8192 windows (5 read-only vs 6 repair tools); integration end-to-end uses 2048-token window |
| U | Offline and zero-provider manual recovery | Integration `declining_repair_permission_preserves_manual_and_offline_assistance` (Settings::default, no provider); `setup_guide_assistant::zero_providers_offline_manual_assistance_is_passive_and_never_circular` |
| V | Secret redaction in UI, tool results and audit | `remote_help_consent_compact_context_and_secret_redaction` (secret URL credentials/query absent from tool result, context snapshot, audit); runtime `context_message_scrubs_url_credentials_and_query_secrets_from_provider_text`; `plugins_tests::credential_bearing_values_are_masked_in_the_owner_review_display` |
| W | EN/CS/AR localization and RTL | `localization_czech_arabic_rtl_and_proposal_cards_render` (cs/ar strings, `direction().is_rtl()`, card render); `i18n_keys` (5 tests incl. both locale trees); UI permission prompt test |
| X | End-to-end fixture diagnosis → proposal → approval → passive reinspection | `end_to_end_diagnosis_proposal_approval_passive_reinspection_and_revert` (real dispatcher loopback, audit, approval receipt, passive configuration stage now Ok, no target request, no auto verification, revert) |

Additional negative/concurrency cases: `missing_registry_entry_shows_unknown_card_and_prepares_fresh_repair`
(evicted registry entry), `model_supplied_configuration_patch_arguments_are_never_executed`
(smuggled payload), cancellation gate (concurrent late result), `revocation_expiration_and_changed_binding_refuse_application`
(negative stale review) and the existing 2C/2C.1 suites.

## 7. Verification record

Deterministic, isolated temp profiles/loopback fixtures only; no live providers, paid inference,
model downloads, owner profile or engine starts.

- `cargo fmt --all --check`: clean.
- Focused clippy `-p rc-core -p rc-runtime -p rcommander --all-targets -- -D warnings`: clean;
  full workspace `cargo clippy --locked --workspace --all-targets -- -D warnings`: clean.
- Focused tests: `rc-runtime --lib setup_assistant::tests` 11/11; `rc-runtime --lib
  agent_provider_tools::tests` 28/28; `rcommander --test setup_assistant_repair` 15/15;
  `--test setup_guide_assistant` 13/13; `--test i18n_keys` 5/5; `--test agent_provider_tools`
  7/7; `rcommander --lib ui::dialogs::plugins_tests` 7/7.
- Windows full workspace on clean implementation commit `9383c9dc`:
  `cargo test --locked --workspace --no-fail-fast`: **4612 passed, 0 failed, 45 ignored**,
  exit 0; `cargo test --locked --workspace --all-targets --no-fail-fast`: **4589 passed,
  0 failed, 45 ignored**, exit 0 (`ui_smoke` 140/0/1 ignored; `setup_assistant_repair` 15/15).
- WSL Debian (healthy WSL2, `rustc 1.101.0`, isolated config):
  `cargo test --locked --workspace --all-targets --no-fail-fast`: **4695 passed, 0 failed,
  55 ignored**, exit 0; `cargo test --locked --workspace --no-fail-fast`: **4718 passed,
  0 failed, 55 ignored**, exit 0.
- Clean-HEAD release build version, isolated-profile release CLI smoke and hosted CI run IDs are
  recorded in `ImplementationStatus.md` / `DevelopmentHandoff.md` for the pushed commits.

## 8. Known limitations and explicit non-goals

- Proposal registry and assistant state are session/process-local; restart or eviction intentionally
  drops pending proposals (the UI explains this honestly). Durable proposal/task persistence is
  out of scope.
- The assistant answer stream is non-streaming (as in 2D.1); the panel is bounded/scrollable in
  small windows.
- Verification after apply is an explicit metadata-only check initiated by the owner; no automatic
  paid inference, model download, engine management or active provider verification occurs.
- Remote help receives a compact proposal summary (including the proposed correction URL when
  applicable) after explicit per-model consent; full configuration data stays local.
- No autonomous configuration changes, MCP/ACP interoperability, Workplace UI, executable plugins,
  SQL knowledge catalogue, media generation or unrelated architectural rewrites were started.
- Live provider reachability remains observable only through explicit verification or worker
  failures; loopback fixtures verify the real dispatch/approval paths offline.
