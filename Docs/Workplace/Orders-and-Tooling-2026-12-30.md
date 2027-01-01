> **Update 31 December 2026 (KIT.1 implemented).** Activity toolkits, on-demand catalogue
> discovery and task-based preparation are implemented over the existing capability catalogue,
> durable Tasks, events and permission/broker path: typed `toolkit` tasks (prepare/add/return/
> replace/explain/recommend/reset/inspect/search/pins/presets/recommendation decisions/feedback),
> deterministic discovery with negation and clarification, compact provider context, native
> Workplace toolkit panel, owner CLI `rcommander toolkit` and MCP `rc_task_submit` support.
> Deterministic benchmark and catalogue inventory are recorded in
> [Docs/Toolkits-KIT1-2026-12-31.md](../Toolkits-KIT1-2026-12-31.md); KIT.2 and CORE.UX below
> remain planned only. Toolkit selection grants no permission and executes no tool.
>
> **Update 31 December 2026 (ORD.3 implemented).** Collaborative interventions, durable event
> delivery cursors (separate from acknowledgement), completed-work-first impact analysis, safe
> task fencing/adaptation gates, revision-specific evidence provenance/compatibility review and
> impact/handoff projections are implemented; see
> [Docs/Orders-ORD3-2026-12-31.md](../Orders-ORD3-2026-12-31.md). ORD.1 and ORD.2 remain
> validated; KIT.1–2 and CORE.UX below remain planned only. Orders are workplace data and stay
> outside residential household packages; the future animated view is not built (stable
> authorized event contract is prepared).

# Shared orders, change control and tools on demand

Owner direction, 30 December 2026. **Planned**. This is an additive backlog after the first
habitable TokenHouse slice. It leaves the accepted delivery sequence and 2E.9 unchanged.
Extend [TR discovery and task scopes](../ToolRegistry-TaskScopes-Media-2026-12-09.md),
the existing Workplace, task store, broker, event and continuation paths. Do not fork
the scheduler, permissions, catalogue or messaging infrastructure. Names below describe
contracts. Implementation chooses compatible identifiers.

## ORD.1 — A shared workspace for each order

An order is the requester's job, containing its revisioned assignment, participants, work
drawer, artifacts, tests, discussion, decisions and dependent Tasks. Bind each child Task
and its results to the order, parent and assignment revision. Derive access from authenticated
identities and current grants. Employment, residence, administration and order participation
are independent. Leaving a job preserves the resident's home and personal history.

The requester can follow **all work on their own order**, including drafts, code as it is
written, intermediate diffs, failed experiments, tool activity, costs, test logs and decisions.
Allow live comments on selected lines, edits, invitations, pauses, takeover, changes and
checkpoint recovery within the corresponding permissions. Check versions before writes and
surface conflicts. A requester can also just watch. Account for work shared by several orders
without exposing another customer's inputs or results.

Use a separate shared drawer per order. All production artifacts belong there, including work
in progress when a worker leaves. Personal drawers, private offices, mail, home activities,
unrelated orders, credentials and private model internals stay outside it. A private office
cannot be used to hide order deliverables. Public workplace areas such as reception and the
catalogue may be visible generally. Filter order events before serialization, including
previews, logs, exports and notifications. Offer both a technical task/dependency view and
an optional animated view driven by the same authorized events without inference.

**Acceptance** — Two customers and a worker on both jobs. One customer observes a live edit,
comments and edits concurrently without silent overwrite. A replacement worker resumes from
the shared drawer. Test isolation across every view, including after grant revocation.

## ORD.2 — Standard documents created with the order

**Implemented 31 December 2026.** The final set adapts the responsibilities below into the ORD.1
drawer: essential `Assignment.md`, `ImplementationPlan.md`, `ImplementationStatus.md`,
`Decisions.md`, `Issues.md`, `DevelopmentHandoff.md`; optional `README.md`, `ChangeLog.md`,
`ImpactAnalysis.md`, `TestPlan.md` (STATUS and RESULTS are projected into
`ImplementationStatus.md`; TASKS into its tasks/evidence section). See
[Docs/Orders-ORD2-2026-12-31.md](../Orders-ORD2-2026-12-31.md) for the authoritative-state and
managed-block synchronization contract, conflict reconciliation, template versioning, structured
issues and validation evidence.

Instantiate a template appropriate to the work, including non-code work such as translation.
Use the same revision history for structured state and editable Markdown views. Import edits
through version checks. Expose the documents through the existing panels and preserve export.
Creation and recovery must be idempotent. Record missing evidence explicitly.

| Document | Responsibility |
| --- | --- |
| Assignment.md | Original brief, current accepted revision, constraints and acceptance criteria |
| ImplementationPlan.md | Ordered steps, dependencies, current step and verification gates |
| ImplementationStatus.md | Actual state by step and revision, evidence, gaps and next action |
| ChangeLog.md | Change ID, author, reason, time, affected revisions and disposition |
| ImpactAnalysis.md | Completed and future work affected, estimates, risks and alternatives |
| Decisions.md | Shared decisions, reasons, alternatives and unresolved objections |
| TestPlan.md | Acceptance checks, regression coverage and evidence requirements |
| Issues.md | Open questions, blockers, owners and resolution |
| DevelopmentHandoff.md | Current revision, artifacts, pending events, checkpoints and safe resumption |

Task events update factual progress. Workers supply explanations and evidence. Keep human
edits and prior passes intact. A newly requested adaptation is distinct from an original
defect. **Acceptance** — Create both a software and a translation order, restart during setup,
then edit, export and hand over each without duplicate documents or divergent revisions.

## ORD.3 — Every intervention is an order event

**Implemented 31 December 2026.** The durable intervention/delivery contract, change request
lifecycle and checkpoints, completed-work-first impact analysis, adaptation gate (tests before
adaptation, compatibility/migration validation, revision-specific verification), evidence
provenance/compatibility review, task dependency/fencing and ORD.2 document projections are
implemented with UI, owner CLI and MCP operations. See
[Docs/Orders-ORD3-2026-12-31.md](../Orders-ORD3-2026-12-31.md). The acceptance scenario uses an
isolated simulated-backend fixture (SQLite plus simulated PostgreSQL), clearly distinguished
from real backend integration; a production PostgreSQL migration is out of scope.

Persist a sequenced event with order ID, event ID, authenticated author, scope, revision and
references for every intervention, including comments. Deliver it to all authorized participants,
not just the worker addressed. Use durable cursors, idempotent replay and snapshot catch-up
on return. Record delivery separately from acknowledgement. A participant who joins later can
inspect the history. Ordinary comments need no new revision or automatic model invocation.
No private mailbox message becomes an order instruction merely by being read.

For an authorized change of assignment:

1. Record the change request and checkpoint. Signal all participants. Pause dependent work
   at safe points and fence publication of stale results. Independent work may continue.
2. Study completed work first. Map the change to artifacts, interfaces, assumptions, tests,
   existing data, migrations and rollback. Identify which earlier results remain valid.
3. Count and classify future changes, including edits, replacements, removals and new work.
   Estimate effort, resources, dependencies and unknowns. Share the impact with the requester.
   Use 2E.7/2E.8 for complex cases, preserving minority findings. A proposal alone cannot
   expand agreed scope. Obtain the scope decision if still pending.
4. Publish the revised brief, plan, test plan and status consistently under the new revision.
   **Make adaptation of affected completed work the first active block.** Write or update
   tests first, adapt the artifacts and run regressions. Put affected unfinished steps after
   that gate. Record a justified empty repair set when nothing completed is affected.
5. Append status against the change ID and revision after each step. Preserve earlier
   verification. Reuse an older result only after explicit compatibility review. On failure
   keep the dependent path blocked and record the next repair. On success resume the
   revised plan, update the handoff and notify the team.

**Acceptance** — Add PostgreSQL alongside SQLite while mailboxes are in progress. Verify that
the existing storage layer and tests are updated first, both backends pass and only then
dependent mailbox work resumes. Cover a sleeping tester, simultaneous change requests,
duplicate delivery, a late result under the old revision, a failed regression, a rejected
proposal and restart mid-change. A comment alone must never replan the order.

## KIT.1 — Order tools as ordinary Tasks

**Implemented 31 December 2026.** See
[Docs/Toolkits-KIT1-2026-12-31.md](../Toolkits-KIT1-2026-12-31.md) for the toolkit ownership and
lifecycle contract, actual catalogue inventory, authorization/isolation guarantees, context
strategy, benchmark methodology and measured results (deterministic baseline; Laya/Tev1
unavailable), UI/CLI/MCP surfaces and known limitations.

An agent can request "I need filesystem, Git and Rust tools for this project" once.
Use an existing typed Task submission and completion event. No status polling loop.
Keep a compact way to ask again even with an empty drawer. Support prepare, add, return,
replace, explain, recommend and reset. Ask for clarification when needed. Explicit requests
take precedence over predictions. An exact tool or known kit needs no model.

Keep activity kits until the activity changes. Allow overlapping kits and personal presets
without exposing private preferences. Optionally prefetch three to five candidates from
declared intent, panel state and authorized events. Never require hidden reasoning. Retain
the selected tool on accepted submission, drop unused siblings from that suggestion batch,
and preserve pins and unrelated kits. Discard delayed results for obsolete activity revisions.
Bound retention by relevance, recency, use and token budget. Track offered, selected, missed
and unused separately. Expire unused offers without injecting them into model context.
Keep provider prompts stable where possible. Always allow explicit catalogue lookup.

Use English internally, preserve original user text and offer localized interaction via the
translation layer. Keep model choice optional and replaceable. Compare deterministic lookup,
Laya, Tev1 and hybrids on unseen intents. The December pilot used 26 external operations
before 2E.9. Refresh from the actual catalogue including mailbox and separate file tools.
Measure top-k coverage, abstention, latency, context tokens including retries and cache effects
at TR catalogue sizes. Recommendations grant no permission, start no operation and cannot
block work if inference is unavailable. Test negation, no-action chat, parallel orders,
stale suggestions and pins. Tune with workers using opt-in, minimized technical feedback.

## KIT.2 — Route capabilities and commission missing tools

A caller requests a stable capability such as translate_text_from_to. The dispatcher selects
an eligible provider from current manifests and availability. Enforce data locality, consent,
cost and budget constraints before ranking quality, load and latency. Local Argos, LibreTranslate,
AfuTrans and an authorized agent are possible providers. Return through the original Task.
Prevent delegation cycles, duplicate effects and unauthorized fallback or disclosure.

Search RC, extensions, MCP, Afrowave applications including PhotoCraft, installed tools and
composable workflows before proposing installation or manufacture. Offer an existing open
solution where suitable. With agreement, create a linked workshop Task for a workflow,
macro, script, extension or project. Test in isolation, review permissions and provenance,
document and register only approved results. Separate personal, project, household and
public distribution. Publication needs explicit authorization.

**Acceptance** — Reroute an unavailable local translator without leaking private text.
Find an existing photo capability before proposing manufacture. Demonstrate a genuinely
missing tool through consent, tests, rejection or registration and subsequent discovery.

## CORE.UX — Shared controls and reliable everyday operations

Audit every low-level function for human and authorized agent parity, gaps, recovery,
performance, accessibility, localization, tests and documentation. Share application logic
across GUI, shortcuts, CLI and MCP while keeping caller-specific grants. Every gap needs
a recorded resolution or explicit boundary. Keep AI optional and unobtrusive.

Support inviting an agent from a context menu, small optional icon or keyboard shortcut.
An agent can open a preview for the user and a user can invite an agent to the current
preview. Share only the authorized object, selection, crop, page or playback position.
Make sharing visible and revocable. Test both directions on an image and a code selection,
including denied remote disclosure and stale selections.

For multi-file copies, continue past recoverable per-item failures, queue bounded retries
and present grouped exceptions at the end with bulk resolution. Preserve stop-on-error
as an option. Pause safely for lost destinations, exhausted space or suspected media failure.
Support durable queues, restart, pause, priority, rate limits, optional verification and
safe moves. Revalidate source and destination before resuming. Never delete a source on
partial failure. Benchmark same-spindle, cross-device, SSD, USB, network and many-small-file
workloads before tuning buffers and concurrency. Test a locked early file, collisions,
restart and disconnect. Unaffected copies must finish without waiting for user input.

**First implementation step after residential work** — Map existing order/workload scopes,
events and grants. Write the two-customer isolation and revision replay tests before
extending storage. Update plan, status and handoff as each slice is actually verified.
## KIT.2 capability routing and workshops (2026-12-31)

Capability routing extends the toolkit/Order tooling layer: a stable capability id is routed to
an eligible exact provider binding under authenticated permissions, verified Order participation
and current assignment revision, with privacy-preserving local-only fallback, broker-backed
execution receipts and deterministic decision explanations. Missing capabilities follow Phase
40.1 resolution (existing providers/native options, reviewed acquisition offers such as
PhotoCraft, then genuinely missing); commissioning uses a consent-gated linked Workshop Task,
declarative verified artifacts, owner-approved registration discoverable through KIT.1 and
Personal/Project/Household/Public distribution isolation (no external publication). See
[CapabilityRouting-KIT2-2026-12-31.md](../CapabilityRouting-KIT2-2026-12-31.md).
