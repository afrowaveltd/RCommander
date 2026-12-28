# Milestone 2E.2 — Durable tasks, attempts, structured continuation and the first operational Workplace

**Date:** 27 December 2026 · **Branch:** `main` (direct commits, pushed to `origin/main`)
**Scope owner:** RCommander project owner (brief dated 27 December 2026)

This document covers the durable task/attempt architecture, database schema and migration,
state ownership, lifecycle, continuation packages, waiting semantics, restart recovery, the
Workplace read model and presentation contracts, performance observations, security/privacy
boundaries, acceptance-test mapping and known limitations. It is the companion to
[Docs/DurableProposals-2026-12-27.md](DurableProposals-2026-12-27.md) (2E.1) and
[Docs/DurableTaskEngineeringAssessment-2E2-2026-12-27.md](DurableTaskEngineeringAssessment-2E2-2026-12-27.md)
(documentation-only assessment).

## 1. What 2E.1 investigations changed first (completed before 2E.2 code)

1. **Recovery beyond the first page.** Startup proposal recovery is now a persisted, paginated
   run (`proposal_recovery_runs`, schema v2): deterministic keyset pages (25 per page), a bounded
   startup budget (2 pages) plus UI polling (4 pages per poll), no whole-database load, empty
   phase transitions that do not consume the page budget, interruption recorded as `interrupted`
   with `resumed_after_interruption` on the next run, read-only progress status, and fail-closed
   eligibility: records awaiting revalidation return `AwaitingRevalidation` and cannot become
   actionable early. Manual configuration recovery remains available when the database cannot
   open. Regression: `recovery_processes_more_than_two_hundred_records_across_pages_and_survives_restart`.
2. **Supersession scope.** Supersession no longer keys on `grant_id` (which was not even a
   proposal column) but on an explicit `affected_settings` list derived from the sealed proposal
   payload (sorted, deduplicated; old records default to empty). Independent agents, models on
   one connection, repair kinds and setting targets therefore do not invalidate each other. Test:
   `supersession_scope_respects_agent_model_grant_and_settings` plus the 2E.1 integration suite.
3. **Genuine concurrent approval.** The racing test now boots a second runtime from settings
   published to disk and uses deterministic barriers across two independent stores/processes:
   apply happens at most once, concurrent apply/reject yields one legitimate outcome, and a
   stale runtime cannot overwrite later configuration. Test:
   `two_processes_racing_to_approve_apply_exactly_once` / conflict tests in
   `crates/rcommander/tests/durable_proposals.rs`.

## 2. Schema and migration (session database version 3)

`crates/rc-runtime/src/session_store.rs` adds Migration v3 inside the ordered migration list
(WAL, `synchronous = FULL`, `BEGIN IMMEDIATE`, profile identity verified before any write,
schema version checked before any pragma). Tables added:

| Table | Purpose / notable columns |
| --- | --- |
| `durable_tasks` | Stable task identity (`id`, `schema_version`, `title`, `objective`, `task_type`, `domain`, `state`, `current_revision`, `requester_id`, `responsible_agent_id`, `serving_model_id`, `parent_task_id`, `workspace_ref`, `project_ref`, `current_attempt_id`, `waiting_reason_code`, `required_next_action`, `recovery_state`, timestamps, `record_revision`, `record_digest`, `record_json`) with CHECKs on identity/version/JSON validity |
| `durable_task_revisions` | Immutable revision bodies keyed `(task_id, revision)`; `durable_task_revisions` is the accepted history, never overwritten |
| `durable_task_attempts` | One row per execution attempt: parent task, task revision, agent, provider/model, environment, state, start/completion/last activity, sealed record |
| `durable_task_relationships` | Parent/child edges (`relation`, created_at), unique pair |
| `durable_task_evidence` | Metadata rows bound to task/attempt; content is a content-addressed file outside SQLite |
| `durable_task_results` | Result references bound to attempt + task revision (obsolete revisions refused) |
| `durable_task_waiting_conditions` | Typed waiting records (kind, awaited, event source, wake policy, deadline, next check, observation, cancellation scope) |
| `durable_wait_notifications` | Notification-key idempotency table (duplicate completion notifications never create two results) |
| `durable_task_activity` | Bounded append-only activity feed (confirmed vs descriptive) |

Foreign keys use `ON DELETE RESTRICT`; deletion is only allowed for leaf terminal tasks and
removes their dependent rows in one transaction. Indexes cover task state, agent, parent,
attempts, children, evidence/results, waits and activity ordering. Identity-constrained values
are validated and secrets are refused at the persistence boundary.

**Migration evidence.** `existing_2e1_database_migrates_to_current_schema_without_losing_proposals`
builds a faithful v2 database (real 2E.1 proposal row, real recovery table) via the test-only
downgrade fixture, reopens it through the normal profile path and asserts schema v3, unchanged
proposal identity/payload, preserved 2E.1 read model and a usable task store. Unit tests
`version_one_database_migrates_to_the_current_schema_without_losing_records` and
`fresh_database_initializes_the_current_schema_version_and_reopens` cover v1 and fresh opens.

## 3. State ownership and relationship to existing infrastructure

| Concept | Authoritative owner | 2E.2 relationship |
| --- | --- | --- |
| Task / task revision | `rc_runtime::durable_tasks::TaskStore` | New; standalone or referencing a workload |
| Execution attempt | `TaskStore` (`durable_task_attempts`) | New; provider/model/environment are recorded references |
| Waiting condition | `TaskStore` (`WaitingConditionRecord`, `observe_wait`) | Reuses `rc_core::process_identity` for process observations and time evaluation helper |
| Continuation package | Derived read model `task_continuation::build_continuation` from task/revision/attempts/waits/evidence/children | Never stored as a competing source of truth |
| Evidence reference | `TaskStore` metadata + `EvidenceStore` content-addressed file in `<profile>/task-evidence/` | Large output stays out of SQLite; bounded read + digest check |
| Result reference | `TaskStore` (`ResultReference` bound to attempt + revision) | Verified completion evidence only |
| Proposal | `ProposalStore` (2E.1) | Task links proposals by stable id/relation; Workplace detail embeds the existing 2E.1 summary read model |
| Workload journal (`rc_core::workload`) | Existing `Journal` JSON files (`<profile>/workloads/`) | Untouched and authoritative: tasks reference it (`workspace_ref = workload:<id>`), never copy or rewrite it. Test J asserts byte-identical journal before/after task operations |
| Step / executor, provider jobs, background processes, receipts | Existing workload executor / job infrastructure / `ApplyReceipt` | Not migrated; future integration binds them through attempt/evidence/checkpoint references |
| Agent presence / activity | Derived only from confirmed records (`WorkplaceOperationalService`) | No separate presence store; an agent is "working" only with a confirmed non-terminal attempt |

Standalone tasks are fully supported: the task store has no dependency on a workload journal.

## 4. Lifecycle and recovery

States: `Created`, `Ready`, `Running`, `Waiting`, `Paused`, `Blocked`, `AwaitingOwner`,
`Interrupted`, `Reconciling`, `Completed`, `Failed`, `Cancelled`, `Unknown`.

Legal transitions are explicit in `TaskState::allowed_transitions` (for example `Created → Ready,
Paused, Blocked, AwaitingOwner, Cancelled`; terminal states allow none). Invalid transitions are
rejected with `TaskError::InvalidTransition`. Important distinctions enforced by the store:

- An attempt ending (model response, tool completion, process exit) is **not** task completion;
  `finish_attempt` returns the task to `Ready` (or an owner-chosen state), never `Completed`.
- `complete_task` requires a verified result with evidence references; agent claims without
  evidence are refused (`CompletionEvidenceRequired`).
- Revision changes invalidate obsolete attempt results: results bind to `task_revision` and an
  obsolete attempt/revision result is refused.

**Startup reconciliation** (`reconcile_startup`) is a single bounded pass that only classifies:
running tasks and their non-terminal attempts become `Interrupted` with
`ReconcileRequired` and `termination_reason = application_restarted`; automatic transient waits
(compilation, tests, CI workflow, external process, network/provider availability, memory/VRAM)
become `ObservationUnavailable`; owner-approval and other deterministic waits stay active. It
never starts an attempt, never replays an operation and records a report (`ReconciliationReport`)
that Workplace surfaces unobtrusively.

## 5. Continuation packages

`rc_runtime::task_continuation::ContinuationPackage` (schema version 1) is a compact, versioned
JSON summary built from authoritative records:

- objective, title, state, task/revision identity, current scope and explicit exclusions;
- latest revision, latest accepted checkpoint summary (`last_verified_step`), current step;
- remaining work (acceptance criteria of the current revision, plus unfinished children for
  parent tasks, or a generic completion reminder if neither exists);
- relevant artifact/workspace/environment references, repository revision, required permissions;
- evidence *ids* (max 6 references), blockers, pending owner decisions, waiting summaries,
  recommended next action.

It never stores conversations, private reasoning, raw transcripts or large evidence content.
`CONTINUATION_TARGET_BYTES = 4 * 1024` is an engineering target measured in tests; exceeding it
does not truncate fields silently because every list is bounded (`MAX_LIST_ITEMS = 8`,
`MAX_REF_ITEMS = 8`, text clips) at build time. Measured sizes are in section 9.

## 6. Waiting conditions

`WaitingConditionRecord` fields: id, task, optional attempt/attempt agent, `WaitKind` (12 kinds:
compilation, tests, CI workflow, file availability, network availability, provider availability,
memory/VRAM, owner approval, another task's completion, external process, scheduled time, manual
intervention), awaited description, started/last observed timestamps, last observation text,
next check time, deadline, event source (process identity, time, workflow run, file, task,
manual, …), wake policy, automatic-observation flag, resumption-requires-owner flag, result
destination, cancellation scope, state (`Active`, `Satisfied`, `TimedOut`, `Failed`, `Cancelled`,
`ObservationUnavailable`), sealed digest/revision.

Guarantees (each covered by tests):

- Recording and observing a wait requires no model inference; an unchanged observation returns
  `Unchanged` and does not advance the record revision.
- A timeout is not completion: it marks the wait `TimedOut`, moves a waiting task to
  `AwaitingOwner`, never produces verified completion evidence.
- Duplicate completion notifications are idempotent by notification key: the same satisfied wait
  returns the same result / `AlreadySatisfied`/`AlreadyClosed` and never duplicates results.
- Cancellation scopes are separate booleans (`can_stop_observation`, `can_cancel_task`,
  `can_terminate_external_operation`); stopping observation does not cancel the task or the
  external operation, and 2E.2 never terminates external processes.
- Restart never claims a transient external operation is still running: automatic transient
  waits become `ObservationUnavailable` and Workplace reports that honestly.

The milestone provides storage and deterministic observation primitives plus model/UI
integration; a full autonomous scheduling/wake service is out of scope (see the assessment's
recommended next milestone).

## 7. Workplace: data flow and presentation contracts

**Data flow.** `crates/rc-runtime/src/workplace_tasks.rs` (`WorkplaceOperationalService`) is the
read-only headless service over `TaskStore` (+ optional `ProposalStore`). The model layer
(`crates/rcommander/src/model/workplace.rs`) holds bounded cached snapshots in
`WorkplaceState` and refreshes explicitly (open, selection/filter change, manual Refresh, and a
calm 3-second poll only while Workplace is visible). The view
(`crates/rcommander/src/ui/workplace_view.rs`) is pure presentation shared by a left/right
panel surface and a detached window (`PanelSurface::Workplace`), with a narrow-width stacked
layout. Commands: `cm_WorkplacePane`, `cm_WorkplaceWindow`, `cm_WorkplaceFiles` plus menu
entries under Show and Agent menus.

**Presentation contracts.**

- Agent strip: deterministic avatar initial + seed colour, short display name derived from the
  logical agent id, state word and colour (`working`, `waiting`, `needs_owner`, `idle`), task
  counts, last confirmed activity timestamp. `has_confirmed_running_operation` is true only
  when a non-terminal attempt exists for a `Running` task.
- Shared activity: bounded newest-first feed with time, agent link, `Confirmed` / `Status
  message` badge, localized summary key and bounded detail; filter by agent keeps selection
  stable; "load older" appends pages up to 240 cached rows.
- Background tabs: one tab per active non-terminal wait (and observation-unavailable waits),
  showing title, kind, state, initiator, owning task, observation availability note, last
  bounded output and honest limits ("observation lost after restart", "cannot terminate
  external operations").
- Detail view: agent, task, proposal (reusing the 2E.1 `WorkplaceProposalDetail` read model
  and opening the Setup Guide for owner decisions), or background operation. Task detail shows
  objective, requester/responsible agent, parent/children links, revision, current attempt,
  checkpoint, latest result with verified/unverified label, waits, evidence references,
  related proposals, attempt history and the continuation package with a copy button.
- All displayed text is untrusted data: it is rendered as labels, never executed or used as
  instructions. No operational controls (kill, reassign, restart, objective edit, instruction
  injection, direct approval from activity) exist in this version.

**Interaction.** Selection, filtering, navigation (agent ↔ task ↔ background ↔ proposal),
detail inspection, copy continuation JSON, open Setup Guide. Commands are discoverable in
menus and the command palette; back-to-files appears while a Workplace panel is shown.

## 8. Security and privacy boundaries

- Secrets are refused at the persistence boundary: shared URL/bearer detector plus token-like
  assignments (`api_key=`, `token=`, `password=`, `authorization:`, `bearer `, …) in task,
  revision, attempt, wait, activity and evidence metadata text. Storage and overview JSON are
  asserted secret-free in test W.
- Evidence content lives in a profile-local content-addressed file with SHA-256 digest and is
  retrieved only with an explicit byte bound (`workplace_evidence_content`); oversized requests
  return `evidence_limit_exceeded`.
- Profile isolation: the session database is bound to the canonical profile path
  (`profile_mismatch` on a copied database); the task store shares that binding; Workplace
  reports storage unavailability honestly and file panels/manual recovery keep working.
- Continuations and Workplace detail never include credentials, wallets, authorization headers,
  raw conversations, private reasoning or unrestricted tool output.
- All new user-facing strings exist in EN, CS and AR in both locale trees with placeholder
  parity; Arabic renders right-to-left in the shipped locale pack and UI smoke test.

## 9. Performance and measured sizes

Measured by `rc-runtime` test `workplace_tasks::tests::representative_dataset_sizes_are_bounded_and_measured`
(500 tasks, 4 agents, 40 activity rows, one active wait, debug build, Windows desktop) and the
continuation assertions in `durable_workplace.rs`:

- Bounded overview (50 tasks + agents + background tabs): 6 ms; serialized JSON 18,751 bytes.
- Next task page (50): 1 ms. Activity page (≤50): <1 ms. Task detail: <1 ms.
- Cached limits: 50 tasks per page, max 200 cached tasks, 60 activity rows per page, max 240
  cached activity rows, max 24 agents, max 24 background tabs, detail lists bounded to
  8–16 items.
- Continuation packages: the 500-task fixture's detail continuation measured 704 bytes; all
  fixture continuations in the integration suite stay under the 4 KiB target even with a
  512 KiB evidence file recorded, because only evidence ids/digests are stored.

Limitations: these are debug-build desktop measurements on small bounded queries; SQLite
serialises through one connection, so a very large number of simultaneously running tasks
would make each refresh slower even though pages stay bounded. Workplace refreshes only while
visible and does not use a database-wide scan during ordinary repaints.

## 10. Acceptance-test mapping

| ID | Scenario | Evidence (test) |
| --- | --- | --- |
| A | Recovery processes >200 eligible proposal records | `recovery_processes_more_than_two_hundred_records_across_pages_and_survives_restart` (2E.1 suite) |
| B | Supersession respects independent agents, models, objectives | `supersession_scope_respects_agent_model_grant_and_settings` (2E.1 suite) |
| C | Genuine concurrent approval / conflicting owner decisions | `two_processes_racing_to_approve_apply_exactly_once`, `concurrent_apply_and_reject_produce_one_legitimate_outcome` |
| D | Existing 2E.1 database migrates without losing records | `existing_2e1_database_migrates_to_current_schema_without_losing_proposals`; rc-runtime `session_store::tests::version_one_database_migrates_to_the_current_schema_without_losing_records` |
| E | Durable task survives complete application reconstruction | `durable_task_survives_complete_application_reconstruction`; process-level `running_attempt_survives_real_child_process_exit_as_interrupted` |
| F | Multiple attempts preserve identities and history | `durable_tasks::tests::proposal_links_and_attempts_survive_reopen`; `waiting_state_survives_restart_without_execution_and_is_idempotent` |
| G | Invalid lifecycle transitions rejected | `lifecycle_rejects_invalid_transitions_and_revision_invalidates_stale_results`; `durable_tasks::tests::lifecycle_rejects_invalid_transitions_and_requires_completion_evidence` |
| H | Revision change invalidates obsolete attempt results | `lifecycle_rejects_invalid_transitions_and_revision_invalidates_stale_results` |
| I | Parent-child references and cycle prevention | `parent_child_relationships_survive_restart_and_reject_cycles`; `durable_tasks::tests::parent_child_relationships_validate_cycles_and_protect_deletion` |
| J | Existing workload journal remains authoritative | `existing_workload_journal_remains_authoritative_alongside_tasks` |
| K | Compact continuation survives restart | `durable_task_survives_complete_application_reconstruction`; `workplace_tasks` overview/detail tests |
| L | Large evidence retrieved through references | `large_evidence_is_retrieved_through_references_and_continuation_is_compact` |
| M | Waiting state survives restart without automatic execution | `waiting_state_survives_restart_without_execution_and_is_idempotent`; `complete_multi_task_restart_and_observation_scenario` |
| N | Unchanged waiting state consumes zero inference | `waiting_state_survives_restart_without_execution_and_is_idempotent` (Unchanged outcome + stable revision + no new attempt/result) |
| O | Duplicate completion notifications idempotent | same test (AlreadySatisfied/AlreadyClosed, single result id) |
| P | Unknown external-operation state reported honestly | `waiting_state_survives_restart_without_execution_and_is_idempotent`; `restart_observation_unavailable_is_reported_honestly_in_background_tabs`; `background_detail` note key |
| Q | Interrupted operation requires reconciliation | `durable_task_survives_complete_application_reconstruction`; process-level child test; `complete_multi_task_restart_and_observation_scenario` |
| R | Proposal-to-task relationships survive restart | `workplace_service_reads_existing_proposal_summaries_for_navigation` |
| S | Workplace displays real available runtime state | `workplace_displays_real_runtime_state_with_selection_filtering_and_pagination`; `overview_shows_real_state_and_never_invents_activity`; UI smoke |
| T | Agent/task selection, filtering, navigation | `workplace_displays_real_runtime_state_with_selection_filtering_and_pagination`; `workplace_pane_shows_real_state_and_supports_selection_and_detail` |
| U | Background tabs and detail inspection | `waiting_state…`; `restart_observation_unavailable_is_reported_honestly_in_background_tabs`; UI smoke background selection |
| V | Pagination, bounded rendering, stable selection | `workplace_displays_real_runtime_state_with_selection_filtering_and_pagination`; `representative_dataset_sizes_are_bounded_and_measured` |
| W | Secret-free storage and presentation | `secrets_are_refused_and_never_stored_or_presented` |
| X | Profile isolation and permission boundaries | `profile_isolation_and_permission_boundaries_hold_for_task_workplace`; 2E.1 `copied_database_is_refused_by_profile_identity` |
| Y | EN/CS/AR localization, RTL, UI smoke | `workplace_locale_packs_have_matching_keys_in_en_cs_and_ar`; `i18n_keys` suite; `workplace_renders_with_arabic_rtl_strings_and_window_resize` |
| Z | Multi-task restart and observation scenario | `complete_multi_task_restart_and_observation_scenario` |

Fault-injection coverage: `session_store` tests exercise disk-full, lock, unavailable-open and
migration-failure faults (one-shot, explicitly installed); `durable_tasks::tests` covers
fault-injected wait/observation persistence boundaries (`secret_material_and_invalid_input_are_refused_and_storage_faults_roll_back`).

## 11. Known limitations and scope boundaries

- Workplace is observational only; no kill/reassign/restart/objective-edit controls, no
  approval directly from activity text, no interactive process attachment.
- Waiting has durable records and deterministic observation primitives but no autonomous
  scheduler/wake service; no model inference is triggered by waits, and no automatic resume of
  interrupted tasks exists.
- Task↔workload integration is by typed references only; existing workload journals are not
  migrated, copied or replaced.
- Continuation sizes are measured on deterministic fixtures; very large task objectives or
  acceptance lists are clipped at build time rather than failing.
- Evidence preview in the UI is reference-only (content retrieval is a bounded API call).
- No external database drivers, knowledge catalogue SQL, PostgreSQL, MCP/ACP interoperability,
  media generation, executable plugins, cross-agent delegation or model downloads were added.
