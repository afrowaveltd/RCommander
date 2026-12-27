# Durable proposal storage, restart recovery and shared task foundations

Milestone 2E.1 — architecture, contracts, verification and limitations (2026-12-27).

This document records the first practical slice of RCommander's shared persistence
architecture. It is deliberately bounded: typed repair proposals gain durable storage,
deterministic restart recovery and durable revert; existing task/workload infrastructure keeps
its current authorities; no full Workplace UI, external database driver, workload migration,
autonomous replay or cross-agent cooperation is introduced.

## 1. Architectural findings

Before implementation these existing mechanisms were inspected rather than replaced.

| Area | Existing mechanism | Finding | Decision |
| --- | --- | --- | --- |
| Proposals | `rc_runtime::agent_provider_tools::AgentProposalRegistry` | Explicitly documented as runtime-held only; bounded (`MAX_STORED_AGENT_PROPOSALS = 64`); lost on restart. | Keep as a bounded session cache/view; make SQLite records authoritative. |
| Typed repair proposals | `provider_diagnostics::RepairProposal`, `ProposalBinding`, `AgentRepairProposal` | Already typed, bound to connection/model/credential/grant/baseline fingerprints, with action-only and reversible distinctions. | Persist the exact typed proposal plus explicit lifecycle/recovery metadata; do not introduce a second proposal model. |
| Configuration changes | `rc_runtime::configuration`: `revision`, `PlannedChange`, `apply`, `revert`, `ApplyReceipt` | Revisions and before/after semantics already exist; `ApplyReceipt::before` is a private in-memory `Settings` snapshot excluded from serialization. | Reuse revision/apply/revert; store a secret-free durable receipt and a reference to existing configuration history. |
| Configuration publication | `rc_core::config_history::SettingsHistory`, `atomic_file::write_validated_atomic`, `StoreLock` | Durable validated atomic publication and a bounded history/backup store already exist. | Reuse both. SQLite transactions and settings-file publication remain separate durability boundaries. |
| Secrets | `rc_core::secrets::SecretStore` (`EncryptedStore`, `MemoryStore`), `model/routing.rs` key statuses | Credential generation counters are process-local and reset on restart; encrypted wallet bytes/slot are the durable evidence. | Persist only a non-secret credential fingerprint derived from the encrypted credential slot/material; never persist keys. |
| Permissions | `rc_core::agent_tools::{AgentToolGrant, AgentToolPermissions}` | Grants already carry scope, agent, expiry, revocation and are rechecked at review time. | Bind proposal to grant identity/scope fingerprint; revalidate live expiry/revocation/scope on recovery. |
| Audit | `rc_core::audit::AuditSink` and existing agent/provider audit notes | Existing sink and note conventions are sufficient. | Reuse; recovery decisions emit bounded non-secret audit notes, de-duplicated with the model-layer decision audit. |
| Workloads | `rc_core::workload`, `rc_core::executor`, `rc_runtime::workload_board`, `rc_runtime::workload_run` | These already own workload definitions, execution, task graph/attempts, durable run history and recovery. | Do not replace or migrate them. Proposal records carry optional `parent_task_id`/`attempt_id` references and remain standalone when absent. |
| Checkpoints | Existing checkpoint/safe-point protocol (Phase 25.7–25.8, Phase 32 references) | Already owns application checkpoints and Git-safe points. | Do not create a second checkpoint engine; proposal records may carry a `checkpoint_reference` for future linkage. |
| Profile isolation | `RCommander` profile/config directory ownership | Existing profile separation applies to settings, secrets, history and audit. | Store the database at `<profile>/session.sqlite3`; tests use temporary profiles; no owner profile write occurs. |
| Roadmap | Phase 16.34 (`SessionStore`), 25.5–25.11 (durable tasks), P2/HERM.3, AM.5, POL.5 | SQLite behind a shared abstraction was already selected; Workplace prototypes exist as documentation only. | Introduce `rc_runtime::session_store` as the first SessionStore slice and `ProposalStore` as a capability-oriented interface. |

Nothing in the existing code provided durable proposal records, durable receipt/revert references
or a restart classification contract; that missing capability is the only genuinely new state
authority. No competing proposal registry, settings store, credential store, audit sink,
checkpoint engine or workload journal was introduced.

## 2. Storage architecture and backend independence

- **Dependency choice.** `rc-runtime` adds `rusqlite = { version = "0.32.1", features =
  ["bundled"] }`, which resolves to `libsqlite3-sys` 0.30.1 and compiles SQLite through the
  already-used `cc` build dependency. Bundled SQLite requires no external database server and
  keeps ordinary installations local and offline. The lock-file update is included in the
  implementation commit. No PostgreSQL/MariaDB/MSSQL driver or ORM is added.
- **Layering (one authority per concern).**
  - `rc-runtime::session_store`: database file lifecycle, SQLite connection, schema version,
    explicit migrations, transaction/fault plumbing, corruption and lock categorization.
  - `rc-runtime::durable_proposals`: typed records, sealing digest, lifecycle transitions,
    decision history, bounded queries/pagination and retention. `ProposalStore` is the
    application-facing trait; it exposes no rusqlite types or SQL strings.
  - `rc-runtime::proposal_recovery`: pure classification rules used during startup and
    reconciliation, reusing typed proposal/review problems.
  - `rc-runtime::workplace_view`: bounded read-only presentation contract over `ProposalStore`.
  - `rcommander::model::durable_proposals`: application-model glue, startup recovery,
    hydration into the existing in-memory registry, audit and durable apply/reject/revert.
- **Backend independence.** `ProposalStore`, `ProposalQuery`, `ProposalPage`, `ProposalSummary`,
  `DurableProposalRecord`, `RecoveryState`, `WorkplaceProposalService` and error categories are
  SQL-free value types. A future backend can implement the trait with its own transaction/CAS
  mechanism; SQLite remains the only implementation in this milestone.
- **Connection and concurrency.** One `SessionDatabase` wraps a mutex-serialized connection;
  every write transaction uses `BEGIN IMMEDIATE`; `busy_timeout` defaults to 1000 ms. All calls
  are synchronous, bounded (queries capped at 200 rows) and short, and model code invokes them
  only on lifecycle events/owner actions, not in paint loops. A second process/instance gets a
  categorized `storage_locked` error or a clean CAS failure instead of silent overwrite.
- **Durability.** WAL journal mode reduces reader/writer contention; `synchronous = FULL` makes
  each durable commit fsync its WAL. SQLite's commit is the transactional boundary for proposal
  state, intent and receipt records. Publication of `settings.toml` is a different boundary
  (see §6). The database is never required to be an external server; WAL/SHM side files live
  next to the database in the profile directory.
- **Error categories.** `StorageError` maps to stable machine codes: `unavailable`,
  `cannot_open`, `storage_corrupt`, `schema_unsupported`, `migration_failed`, `profile_mismatch`,
  `storage_locked`, `disk_full`, `io`, `invalid_record`, `not_found`, `conflict`. `StorageFailure` is the
  secret-free code/detail pair exposed to the UI/model. Raw SQLite messages are bounded before
  display.
- **Profile isolation.** The path is `profile_dir/session.sqlite3`; opening creates missing
  parent directories only through the profile path, never touches other profiles and never
  deletes or recreates an existing database automatically.

## 3. Database schema, migration and retention policy

Schema version 1 lives in `session_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)` under keys
`schema_version` and `profile_id`. The table also holds future shared-session metadata. The
`profile_id` value is a SHA-256 digest of the canonical profile directory path (never a path
string), written on first bind and checked on every open: a database copied into a different
profile returns `profile_mismatch`, is not modified, and its records are not exposed. Manual
Guide/Settings recovery remains usable in that state.

`durable_proposals` columns:

- Identity: `id` (primary key, never reused), `schema_version`, `proposal_type`
  (`provider.repair`), `domain` (`provider`), `repair_kind`.
- Lifecycle: `state`, `recovery_state`, `recovery_reason`, `created_at`, `updated_at`,
  `record_revision` (CAS counter).
- Binding: `connection_id`, `model_id`, `baseline_revision`, requesting/preparing agent ids,
  `serving_model_id`, `parent_task_id`, `attempt_id`.
- Integrity: `record_digest` (SHA-256 over the sealed body fields) and `record_json` (complete
  typed record body validated by `serde(deny_unknown_fields)`), plus `CHECK` constraints
  (`length(id) > 0`, `schema_version > 0`, `record_revision > 0`, `json_valid(record_json)`).
- `baseline_revision` is stored as TEXT because real configuration revisions exceed signed
  64-bit SQLite INTEGER range (observed value `17997901563593264746`). It is parsed back as
  `u64`.

`durable_proposal_events` stores bounded decision/transition history (`proposal_id` foreign key
REFERENCES `durable_proposals(id) ON DELETE CASCADE`, timestamp, kind, bounded detail), with an
index on `(proposal_id, id)`. Indexes also cover `(state, recovery_state, updated_at DESC)`,
`(connection_id, created_at DESC)`, `(preparing_agent_id, created_at DESC)` and
`(parent_task_id, created_at DESC)`.

**Migrations.** `MIGRATIONS` is an ordered array of versioned SQL migrations. Opening a fresh
file runs migration 1 inside an immediate transaction and records version 1. Opening an older
supported version runs only missing migrations transactionally; failure rolls the transaction
back and leaves the recorded version unchanged with a clear `migration_failed` recovery path.
A newer schema version is rejected with `schema_unsupported` **before** any pragma or write, so
the unsupported future file (and journal mode) is left untouched; the model keeps manual Guide
and configuration recovery available and refuses new durable preparation fail-closed.

**Corruption.** A non-SQLite/corrupt file returns `storage_corrupt` (or `io`) and is never
deleted, truncated or overwritten. A malformed/tampered record row fails typed parsing or
column/body/digest checks and is marked `integrity_invalid` without execution.

**Retention.** Default policy retains terminal records for 90 days and at most 500 terminal
records. `prune_terminal` deletes only old terminal states (`Rejected`/`Reverted`; applied
records remain protected while they may still be revertible; `Applying`/`Reverting`/`Uncertain`
and all pending records are never evicted). Boot recovery runs the default policy once; a
future maintenance UI is out of scope. There is no automatic archival yet; backups should copy
the profile's database (and WAL/SHM when present) or use SQLite's backup API.

## 4. Authoritative state ownership

| State | Authoritative owner | Notes / consistency rule |
| --- | --- | --- |
| Proposal lifecycle, recovery classification, decision history, apply intent, durable receipt | `durable_proposals` in `session.sqlite3` | Persistent source of truth. The in-memory registry is hydrated on boot and updated only after durable transitions. |
| Runtime-held proposal cache | `AgentProposalRegistry` | Session view bounded to 64 entries. Eviction never removes pending/uncertain durable records; `agent_repair_proposals()` and `agent_repair_proposal(id)` fall back to the durable store. |
| Current settings and configuration revision | `Settings` plus existing configuration/history files | Owner changes and settings save paths remain authoritative; proposal baseline/fingerprint checks compare against these. |
| Revert snapshot | Existing `SettingsHistory` backup | Database stores only version/digest/revision references, never a full settings snapshot. |
| Credentials | `SecretStore`/encrypted wallet | Database stores only a non-secret credential-slot fingerprint; raw keys never enter records, UI or audit. |
| Permissions/grants | `AgentToolPermissions` and settings grants | Recovery/review calls revalidate live; a recovered record is never a grant. |
| Audit | Existing `AuditSink` | Recovery and owner decisions emit bounded notes; no duplicate decision audit when durable path already records it. |
| Workload graph/attempts/journal | Existing `workload`, `executor`, `workload_board`, `workload_run` | Unchanged; proposal records may reference `parent_task_id`/`attempt_id` but do not own or modify workload state. |
| Workplace presentation | `WorkplaceProposalService` (computed) | No separate counter/registry; reads authoritative summaries/details on demand. |

## 5. Proposal lifecycle and roles

Durable states: `pending`, `rejected`, `applied`, `reverted`, `applying`, `reverting`,
`uncertain`. Terminal states cannot be reopened by reinsertion or identifier reuse. Identifiers
are unique per preparation across restarts (deterministic base plus per-process monotonic
sequence, wall-clock nanosecond mix and process id), so repeated preparation after rejection or
restart produces a fresh independent identity.

Recovery states: `valid`, `stale`, `expired`, `revoked`, `superseded`, `unavailable`,
`unsupported`, `integrity_invalid`, `uncertain`. Verification is recorded separately
(`not_applicable`, `pending`, `verified`, `failed`, `unavailable`) so an applied proposal can
carry "applied successfully; verification pending" without pretending verification occurred.

Every record models the five responsibilities without manufacturing identities:
`requesting_agent_id` (absent for standalone proposals), `preparing_agent_id`,
`serving_model_id` (empty when no serving model was established; never invented),
`approving_owner` (recorded on owner decision), `executing_runtime` (`rcommander` when a
runtime effect is recorded). `proposal_json` keeps the exact typed `AgentRepairProposal`; the
preparation attempt identity (`id`) is distinct from the repair kind/type. A request by one
agent never inherits another agent's permissions; cross-agent delegation is not implemented.

## 6. Crash consistency, recovery decision table and uncertain effects

SQLite commits and settings-file publication are independent durability boundaries. The
implementation never claims atomicity across them.

Apply protocol for a reversible proposal:

1. Ensure the configuration file exists and matches the in-memory baseline (fail closed if
   another instance changed the on-disk configuration).
2. In one SQLite transaction, claim the proposal: `pending -> applying`, store `ApplyIntent`
   (attempt id, expected before/after revisions, before/after file digests, step) and an event.
3. Publish the configuration through the existing validated atomic save/history path.
4. In one SQLite transaction, finalize `applying -> applied` with a durable receipt containing
   before/after revisions, file digests and a history reference.

Action-only proposals have no configuration effect; they finalize directly without revert.

Startup recovery is deterministic and uses the on-disk settings file (not only memory):

| Recovered record | Condition | Classification / action |
| --- | --- | --- |
| `pending` | Schema/integrity/settings/profile/connection/model/definition/revision/credential/grant/agent/newer checks all pass | `valid`, awaiting owner review; never executed |
| `pending` | Any check fails (profile identity mismatch, changed revision/connection/model/credentials, expired/revoked/replaced grant, unsupported schema, newer same-target proposal, locked/missing wallet evidence) | `stale`/`expired`/`revoked`/`superseded`/`unavailable`/`unsupported` with machine reason; owner prompted for fresh diagnosis/authorization |
| any | Database copied into another profile (`profile_id` mismatch) | Open refused with `profile_mismatch`; records not loaded/exposed; manual recovery remains available |
| `applying` | Published settings match the intent's expected after-state | Finalize `applied` with durable receipt (`reconciled_after_crash`), no replay |
| `applying` | Published settings still match before-state (or publication never started) | Abort back to an explicitly reconciled terminal/pending-safe state per protocol; no automatic retry |
| `applying` | Settings cannot be parsed/compared or match neither side | `uncertain`, requires owner reconciliation; never auto-retried |
| `reverting` | Published settings match the intended restored before-state | Finalize `reverted` |
| `reverting` | Settings still match the applied state | Abort revert, restore `applied` state with clear reason |
| `reverting` | Settings uncertain/unreadable | `uncertain`, reconciliation required |
| `applied` | History material missing/invalid | `unavailable` (`revert_material_missing`), revert disabled honestly |
| unreadable row | Parse/digest/column mismatch or unsupported record version | `integrity_invalid`; no execution; audit `recovery:unreadable` |

Failure-scenario outcomes:

- Crash before durable preparation: no row exists; no actionable proposal is reported.
- Crash after preparation: row recovered and revalidated; owner can inspect/reject or request
  fresh preparation.
- Crash after approval but before execution: durable `applying` (or `pending` if claim lost);
  restart never blindly executes; result is reconciled or marked uncertain.
- Crash during configuration publication: atomic file publication guarantees either old or new
  complete settings; recovery compares against before/after evidence.
- Crash after configuration write but before receipt publication: recovery detects the after
  state and records an applied receipt (`reconciled_after_crash`) without replay.
- Crash after receipt publication: `applied` record and durable receipt recovered consistently.
- Disk full / DB locked / unavailable / corrupt: categorized error, transaction rollback,
  existing file preserved, manual Guide/configuration recovery remains available.
- Conflicting application instance: second approval sees terminal durable state; stale
  in-memory instance fails file-digest/baseline checks and cannot overwrite the first.

Uncertain outcomes are represented as `uncertain`/reconciliation required and are never an
automatic retry. Deterministic fault injection covers `StorageFault::{DiskFullOnCommit,
LockedOnCommit}`, `set_durable_apply_test_interrupt("after_claim"|"after_publish")`, migration
failure and real concurrent writer locking.

## 7. Durable receipts and safe revert

`ApplyReceipt::before` remains an in-memory, non-serialized snapshot for same-session revert;
existing same-session behavior is unchanged. For restart-safe revert, the durable record stores
a secret-free `DurableReceipt` and `DurableRevertReference`:

- before/after settings revisions and optional file digests;
- the existing configuration history backup `history_version` and its digest;
- `reverted` flag, verification status and timestamps.

Why this approach: it preserves exact before/after semantics using the already trusted,
bounded configuration-history store; avoids duplicating a complete settings snapshot (which
could contain sensitive values) in the database; reuses `SettingsHistory::verify_entry` and
`save` validation; and prevents stale overwrite.

Revert protocol:

1. Reject if not applied, already reverted, action-only, recovery not valid, or history
   material missing/invalid (`revert_material_missing`, disable/enable honestly in UI).
2. Revalidate current in-memory revision and on-disk settings digest against the recorded after
   state; if the owner changed settings later, return `ConfigError::Stale` without overwriting
   them.
3. Claim `applied -> reverting` transactionally with expected revisions, publish the exact
   restored before state through the existing history/atomic save path, then finalize
   `reverting -> reverted` with a decision record. Repeated revert is refused.
4. Crash during revert is reconciled on next startup by comparing on-disk settings against the
   recorded states; uncertain results require reconciliation.

Restart revert requires the referenced configuration-history backup to still exist and verify.
If it is missing, the operation is disabled with `RevertMaterialMissing`; the proposal stays
`applied` with recovery `unavailable` and reason `revert_material_missing`. Action-only
proposals are explicitly not reversible after restart (no configuration effect to revert).

## 8. Security, privacy and trust boundaries

Persisted: exact typed proposal (settings identifiers, proposed value, problem/expected keys,
evidence/assumptions, baseline/digests, grant id/scope fingerprint, logical agent id, serving
model id, timestamps, decision history, apply/revert evidence). Not persisted: API keys,
passwords, authorization headers, access tokens, URL credentials, sensitive query parameters,
raw credential values, complete unredacted conversations, model reasoning or settings
snapshots.

Enforcement at the persistence boundary: `DurableProposalRecord::from_proposal` refuses
secret-bearing patches/text via `text_contains_secret_material` (URL userinfo, credential-like
assignments/tokens, etc.) with `InvalidRecord`, and bounds record size to 256 KiB and decision
history to 64 entries. Existing URL scrubbing/masking is used for display and evidence.
Database files, WAL/SHM and audit notes are treated as sensitive local profile content; tests
scan the database and audit for a fixture secret. SQLite does not encrypt the database; OS
profile file permissions are the confidentiality boundary for data at rest.

Treat database content as untrusted input: `record_json` uses schema validation and
`deny_unknown_fields`; load verifies column/body equality, record identity, schema version and
sealed digest; an externally modified payload becomes `integrity_invalid` and cannot create an
executable patch or manufacture authorization. Profile identity is checked at the database
boundary through `session_meta.profile_id` before any proposal is loaded. The digest is an integrity checksum, **not** a
keyed authenticity signature: an attacker who can rewrite the database can recompute an
unkeyed digest. The real security boundaries remain live revalidation (grant/permission,
connection/model/definition fingerprints, configuration revision, baseline, credential
fingerprint, profile isolation) and owner approval at the time of action. If the database is
not writable/available, the model refuses new durable preparation fail-closed while preserving
manual Guide and settings recovery.

Credential continuity across restart cannot rely on the process-local
`credential_generation` counter (it resets to 0). The binding now carries a non-secret
`credential_fingerprint` derived from the encrypted credential-slot material/bytes (or an
explicit `not_required` marker for connections without credentials). On restart the runtime
recomputes it; a changed fingerprint is `credential_changed`, locked/unreadable wallet is
`credential_unavailable`; neither silently authorizes. No secrets are sent to a model merely
because a proposal was recovered.

## 9. Relationship with existing tasks and workloads

Existing workload code and journal remain authoritative and unchanged. Durable proposals
support optional `parent_task_id`, `attempt_id`, `checkpoint_reference`, evidence references,
result/receipt references, last-known state, recovery classification and explicit next owner
action; fields not supplied stay absent. A proposal created outside a workload is a legitimate
standalone record. No workload is created for ordinary Setup Guide interactions, and recovery
never replays a workload action. Each piece of state has the owner listed in §4; future
consolidation into SessionStore can move shared tables under a versioned namespace while
keeping `ProposalStore` as the capability contract and without duplicating these authorities.

## 10. Workplace read model

`rc-runtime::workplace_view` implements a headless read-only service over `ProposalStore`:

- Compact `WorkplaceProposalItem`: stable id, localized title/description keys, preparing agent,
  serving model (when known), proposal type/domain, status, created/updated time, waiting reason
  code/arguments, required owner action, verification status, recovery state/reason,
  `requires_reconciliation`, `revert_available`, integrity flag, related task/attempt/parent
  references and a safe navigation destination (`ReviewProposal`, `ManualSettings`,
  `FreshDiagnosis`, or none).
- Filters: awaiting owner decision, preparing agent, connection, parent task, recently
  completed (`CompletedSince`), expired/invalidated, requires reconciliation; stable cursor
  pagination with bounded `limit` (1–200).
- `WorkplaceTechnicalDetails` on demand exposes only safe technical fields: repair kind, target
  connection/model, affected settings, masked/proposed summary, verification step, grant id,
  baseline revision, credential generation, timestamps, receipt reference summary and optional
  parent task id. No raw settings snapshot, secret or evidence dumps.
- The service computes from authoritative records; it keeps no counters or secondary registry.
  Complete Workplace UI was not implemented.

## 11. Owner-facing integration and localization

- Setup Guide (`ui/setup_guide_view.rs`) shows a compact "Proposals from earlier sessions"
  section when durable recovery notices exist; each notice reports whether the proposal was
  prepared earlier and remains ready for review, became invalid (with localized reason), was
  applied and awaits verification, or requires reconciliation; buttons open the existing
  Security review or manual settings/diagnosis. No startup dialog is raised.
- Options → Security (`ui/dialogs.rs`) shows the same durable notices alongside the existing
  proposal review cards, including "correction was applied successfully; verification pending"
  and interrupted-save reconciliation messages.
- Manual Guide and configuration recovery remain usable if the database cannot be opened; only
  durable proposal preparation is withheld.
- New keys exist in English, Czech and Arabic in both locale trees (`locales/` and
  `crates/rc-i18n/locales/`); RTL and smaller-window wrapping follow existing layouts. The
  Setup Guide recovered-notice surface is covered by a UI accessibility/label test.

## 12. Acceptance-test mapping (A–Z)

Integration tests live in `crates/rcommander/tests/durable_proposals.rs` (25 tests); store,
migration, fault and read-model unit tests live in `rc-runtime` (`session_store`,
`durable_proposals`, `workplace_view`, `proposal_recovery`).

| ID | Scenario | Primary covering tests |
| --- | --- | --- |
| A | Fresh SQLite initialization and schema version | `fresh_sqlite_initializes_schema_and_reopens_existing_database`; `session_store::tests::fresh_database_initializes_schema_version_one_and_reopens` |
| B | Existing supported database reopening | same; `fresh_sqlite_...` restart assertion |
| C | Safe migration and unsupported future schema | `unsupported_future_schema_is_refused_and_manual_guidance_remains_available`; `failed_migration_rolls_back_and_leaves_a_clear_recovery_path`; `newer_schema_is_refused_without_modifying_the_file` |
| D | Pending proposal survives runtime reconstruction | `pending_proposal_survives_runtime_reconstruction`; `proposal_survives_real_child_process_exit_and_parent_reopen` |
| E | Rejected proposal remains rejected after restart | `rejected_proposal_stays_rejected_after_restart`; `terminal_proposals_cannot_be_reopened_by_reinsertion_and_ids_do_not_reuse` |
| F | Applied proposal cannot be applied twice | `durable_receipt_apply_revert_and_stale_revert_across_restarts`; `second_runtime_instance_cannot_duplicate_or_overwrite_approval`; `concurrent_claim_transitions_allow_only_one_winner` |
| G | Repeated preparation independent identities across restarts | `repeated_preparation_produces_independent_ids_across_restarts`; `proposal_survives_real_child_process_exit_and_parent_reopen` |
| H | Changed settings invalidate pending proposal | `changed_settings_invalidate_pending_proposal` |
| I | Removed/changed connection or model invalidates proposal | `removed_or_changed_connection_invalidates_proposal`; runtime recovery unit tests |
| J | Changed/unverifiable credentials handled safely | `changed_or_unverifiable_credentials_block_recovery` |
| K | Expired/revoked/replaced grants cannot authorize recovery | `expired_revoked_or_replaced_grant_blocks_recovery` |
| L | Agent and profile isolation | `profiles_and_agents_are_isolated`; `copied_database_is_refused_by_profile_identity` |
| M | Crash before effect execution | `crash_before_configuration_publication_never_replays_automatically` |
| N | Crash during/after configuration publication | `published_configuration_without_receipt_is_reconciled_after_restart`; existing atomic publication tests |
| O | Crash before durable receipt publication | `published_configuration_without_receipt_is_reconciled_after_restart` |
| P | Uncertain effects never replay automatically | `crash_before_configuration_publication_never_replays_automatically`; store recovery tests |
| Q | Durable revert succeeds where supported; missing material honest | `durable_receipt_apply_revert_and_stale_revert_across_restarts`; `missing_revert_history_material_disables_revert`; `durable_record_round_trips_and_is_bounded` |
| R | Later owner changes prevent stale revert | `durable_receipt_apply_revert_and_stale_revert_across_restarts` (stale segment) |
| S | Corrupt/externally modified proposal cannot create unauthorized effects | `corrupt_external_proposal_cannot_create_unauthorized_effects`; `tampered_record_is_detected_and_marked_integrity_invalid_without_execution` |
| T | Database failure, locking, disk-full, migration failure | `database_failure_and_disk_full_are_categorized_and_safe`; `real_concurrent_writer_lock_is_categorized_not_retried`; `fault_injection_rolls_back_a_committed_write`; `failed_migration_rolls_back_and_leaves_a_clear_recovery_path`; `corrupt_file_is_reported_and_left_intact` |
| U | Concurrent approval attempts cannot duplicate effects | `concurrent_claim_transitions_allow_only_one_winner`; `second_runtime_instance_cannot_duplicate_or_overwrite_approval` |
| V | Pending/uncertain records survive cache eviction | `pending_records_survive_in_memory_cache_eviction`; `bounded_query_filters_pagination_and_retention_protect_pending` |
| W | Secret-free persistence, diagnostics, audit | `secret_material_is_not_persisted_in_database_or_audit`; `secret_bearing_patch_is_refused_at_persistence_boundary` |
| X | Workplace summaries, filtering, pagination, detail | `workplace_read_model_queries_and_details_are_bounded_and_read_only`; `workplace_filters_paginates_and_returns_compact_summaries`; `workplace_detail_exposes_only_safe_technical_fields` |
| Y | Existing workload recovery/proposal workflows compatible | Full existing workspace suites; `existing_unrelated_profile_and_workload_files_are_preserved`; `setup_assistant_repair` 15/15 |
| Z | Complete owner workflow across simulated restarts (UI) | `durable_receipt_apply_revert_and_stale_revert_across_restarts`; `recovered_proposal_notice_renders_in_setup_guide`; `proposal_survives_real_child_process_exit_and_parent_reopen` |

Additional coverage: `retention_and_pagination_protect_pending_and_uncertain_records`,
`second_runtime_instance_cannot_duplicate_or_overwrite_approval`,
`fresh_database_initializes_schema_version_one_and_reopens`,
`bounded_query_filters_pagination_and_retention_protect_pending`,
`durable_record_round_trips_and_is_bounded`,
`terminal_proposals_cannot_be_reopened_by_reinsertion_and_ids_do_not_reuse`.

## 13. Known limitations and future maintenance

- Only local bundled SQLite is implemented; PostgreSQL/MariaDB/MSSQL remain future
  `ProposalStore`/SessionStore backends. There is no full SessionStore API or data migration
  from existing workload journals (out of scope).
- The database uses an unkeyed integrity digest, not a keyed signature; see §8 trust boundary.
  The database file itself is not encrypted at rest.
- Recovery only revalidates pending/applying/reverting records and applied revert material in
  the first bounded page (200 candidates); older pending/uncertain records beyond the first
  page are loaded by id via `load_recovery_candidates` where covered by the store query, but
  bulk installations with very large pending sets would need a paged sweeper in a later
  milestone.
- Recovery runs synchronously during model boot for bounded pages; it performs local file/SQLite
  work only and no network/inference. Very large databases may require moving recovery to a
  background job later.
- Retention prunes old rejected/reverted rows only; there is no archival/export or
  administrative database UI. Applied records are retained while revertible.
- Restart revert depends on the existing configuration-history backup; if history is pruned or
  missing, revert is disabled honestly. Action-only repairs are not revertible. Verification of
  provider functionality remains a separate owner-triggered step (status recorded as pending).
- Durable receipts reference configuration history by version/digest; concurrent external
  edits to history files are detected at revert and refused.
- Serving-model identity may be empty when no serving model existed; requesting agent,
  approving owner and executing runtime are absent until established. Cross-agent delegation,
  task replay, full Workplace UI, knowledge catalogue and shared PostgreSQL are future work.
- `rusqlite`/bundled SQLite adds a C build dependency (`cc`) and increases binary size; it was
  selected because the roadmap already chose SQLite behind an abstraction and offline local
  operation is required. No paid/live provider, model download, owner-profile change or release
  was performed.
- Test-only seams (`test_only_*`, fault injection) are `#[doc(hidden)]` and used to simulate
  external tampering, schema future versions and transaction failures; production code paths do
  not expose them to UI/agents.

## 14. Verification record

See `ImplementationStatus.md` (Milestone 2E.1 entry) and `DevelopmentHandoff.md` for the exact
local commands, counts, commit identifiers, remote state and hosted CI results. Focused
coverage includes the 25-test integration suite above, `rc-runtime` unit suites for storage,
recovery classification, durable proposals and Workplace view, existing proposal and workload
regression suites, localization contracts, and isolated-profile release CLI smoke tests.
