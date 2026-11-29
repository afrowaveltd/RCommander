# Owner decisions — 2026-11-29 continuation

Status: accepted direction and planned acceptance criteria, not implemented.
This dependency-ordered addendum extends ImplementationPlan.md without rewriting
completed milestones or changing historical evidence. IDs below are stable
cross-phase work items; assign detailed substeps only after inspecting existing
contracts. No new parallel runtime, broker, scheduler or storage engine.

## R1 — Release acceptance: controlled self-development (Stages A–F/H as needed)
Version 1.0 means verified ordinary file management plus the ability to perform
the development needed to improve RCommander itself using its own harness.
A human submits or approves an improvement; agents inspect actual capabilities
and source, research current references, plan, implement in an isolated checkout,
build/test, independently review, present evidence and prepare integration.
Human-approved activation/update with rollback, not modification of running
executables or self-granted authority. External models and approved IDE/tool
services are allowed, but an external agent harness must not be necessary for
the end-to-end acceptance demonstration. Demonstrate one real improvement
from issue to verified integration; preserve checkpoints across model failure
and restart. Ordinary file management remains usable without AI. Optional
workloads are not all release prerequisites. Track release readiness separately
from overall roadmap and verified functional maturity; no invented percentage.

## R2 — Known room: Explore Yourself and WorkspaceContext (16.0, 16.16–21, 16.31–37, 25)
Default work chat opens with bounded read-only awareness of the opposite panel,
or both when detached: active location, selection, visible entries, preview,
editor and running operation state, where applicable. On-demand reads of ordinary
files in approved workspace scope are available to local agents; avoid loading
entire trees, exclude secrets, respect OS permissions and remote-access policy,
separate cloud disclosure from local reads. Live navigation updates context;
revalidate paths, permissions and selection before each read. No implicit writes,
execution or background model calls. Retain an explicit context-free chat mode.
Explore Yourself indexes the same versioned Help used by humans and effective
tool/plugin registry, runtime status and policy. Distinguish shipped, enabled,
configured, authorized, unavailable and planned; source-linked guidance and
dynamic discovery/description/request of tools rather than all schemas in prompt.
Provide navigation to relevant settings and help. Tests: attached/detached,
navigation races, preview, denied scope, no remote leakage, outdated Help,
disabled tool, no idle generation, plain chat unaffected.

## R3 — Conversational configuration and adaptive permission suggestions (16.0f–h, 16.31–37)
User can configure all supported settings manually but need not configure
everything in advance. Agent requests typed resolution from existing policy:
allow, request scoped approval, activate, configure, install via reviewed
workflow, alternative, or hard deny only where policy forbids. Credentials go
to native secret dialogs/wallet, not chat. Resume the original task after
resolution. No activation implies authorization for all future operations.
Approvals once, task, session, persistent narrowly scoped, deny; revocable,
audited, bound to identity/role, capability/version, resource/account and
operation, separate egress and destructive effects. Default is conservative
and actionable, not a blanket grant. Deterministically count distinct human
approvals within a session (default 3) and distinct sessions with approval
(default 5, including a session-wide approval once per session); configurable
thresholds and disable/snooze. Agent explains benefits, risks, excluded
operations. Never auto-expand a grant; prevent duplicate/spam/manipulated
counts, respect denial and suppression, reassess changed scope or risk.
Test MailCraft read-only vs send/delete/remote disclosure, expiry/revocation,
repeat sessions, denial, and actual resumption with zero unintended effects.

## R4 — Adaptive runtime, activation and economic scheduler (16.2/16.20/16.27–30, 25.5–10, 32)
Extend the existing router/readiness/ledger, not another router. Separate
logical agent identity, model binding, provider availability, activation
policy, physical residency and generation. Four configurable modes per
provider/model: automatic (default local/free), on demand (default subscribed
or inexpensive), last suitable resort (default expensive), manual only
(user choice, not default). Separate explicit disabled state. Effective
provider/model/role/workload preferences cannot override restrictive policy.
Default priority local, approved free, included subscription quota, low paid,
higher paid; use suitability, actual tariff/cache pricing, quotas, deadlines,
RAM/VRAM and owner preferences. Unknown price is not free. Expensive escalation
requires informed confirmation before billable generation; all remote data
permissions and budgets rechecked. Start configured authorized local service
when needed, visible cancellable notification, bounded readiness and no
automatic installation/elevation. On timeout, outage, quota exhaustion or
insufficient ability, notify and choose eligible alternative. Carry durable
history, task/checkpoint/evidence references, and safe compact context; never
repeat effects with unknown outcomes, reconcile first. Restore preferred model
at safe checkpoint, avoid oscillation, honor stop. No idle token spend.
Scheduler owns persistent dependency graph, priorities, deadlines, resource
and estimated token/cost budgets, tariff windows and quota reset events.
Delay eligible translation/review tasks until verified off-peak while
independent work continues; publish reason, scheduled timestamp, countdown
and dependencies on shared Blackboard. Time zones/DST, stale price,
deadline override, no eligible model, restart and cancellation tested.
Actual admission at dispatch rechecks price, budget, policy and capability.
Support automatic, interactive semi-automatic live change messages, and
stepwise review with selected step ranges; version task scope and avoid
unapproved scope creep. Waiting needs no loaded model or LLM polling.

## R5 — Tool Output Store (16.10, 16.32, 25, 31)
Shared bounded result handles for tool output (compiler, logs, PCAP, SQL,
search, tests). Stream complete approved output into RAM or disk, not model
context. Metadata, format, size, status, provenance, stable artifact reference;
read range, search/filter, tail, aggregate, watch, export and release using
deterministic typed adapters. Multiple authorized agents share handles.
Quota, retention, cancellation, safe cleanup, access recheck, redaction and
separate disclosure approval; treat output as untrusted. No raw secrets or
packets in prompts by default. Test large output with bounded excerpts, live
stream/backpressure, restart, cross-agent denial, retention, and export policy.

## R6 — Knowledge Sync and pluggable storage (31, 37.2–6)
Reuse Phase 31 and research evidence. Versioned curated knowledge packages:
RCommander Help, Microsoft Learn and official documentation repositories
first, then other licensed sources. Use official repositories for bulk
incremental import where licensed; Learn MCP for targeted current retrieval
and freshness verification, respect service terms, attribution and rate limits.
Keep versions matching installed SDK, older versions where useful, provenance,
license, hashes and section/symbol anchors. Incremental content-based indexing,
offline labels, refresh via scheduler, deterministic keyword search first,
optional local semantic index. Separate authoritative docs, verified compiler
experiments, project facts and tentative agent notes; no invented facts.
Storage provider contracts for metadata/index, objects and binary artifacts:
SQLite default without server; PostgreSQL shared/server priority; other full
SQL adapters as justified (SQL Server, MariaDB/MySQL candidates). No SQLite
assumption in consumers. Hybrid local cache/shared library with ACL and
explicit synchronization. Future AJIS integration only after implementation
and verified integrity, streaming large binaries, transactional recovery,
versioning and concurrency. REA/driver reconstruction reference: portable
single project container for evidence, original binaries, traces, source,
builds, experiments and decisions, inert binary data; respect clean-room
rules, no proprietary artifacts in Git. Separate knowledge/project/artifact
lifecycles over reusable storage contracts. Test migration, offline, deletion,
revocation, source version, licensed export and binary round trip when supported.

## R7 — Improvement Tracker and model evaluation (Feedback Registry, 16.27–30, 38)
Extend existing Agent Feedback Registry into issue lifecycle: agent proposal,
discussion/endorsement/objection, deduplication, human accept/defer/reject
with reason, assignment to suitable agent, implementation, independent review,
measured benefit, close/reopen. Optional reviewed GitHub issue publication
separate from local records. No self-escalation or automatic activation.
Capture deterministic task metrics: original task/acceptance, task complexity
and environment, duration, provider/model revision, input/output/cache tokens,
actual cost, changes/diff, tests, tools, retries, human intervention and
verified outcome. Independent optionally blinded AI evaluator on authorized
evidence assesses quality, architecture, completeness, instruction compliance
and self-correction; objective tests remain authoritative. No scoring by LOC
or raw token speed alone. Distinguish incomplete and unknown outcomes;
normalize comparable workload conditions and report sample size/uncertainty.
Use Academy standard exams and practical results separately; router may use
evidence within policy, schedule evaluations off-peak, opt-in anonymized
aggregate sharing without source/prompts/identifiers. No paid evaluator by
default without budget. Tests include biased evaluator, incomplete telemetry,
model revision changes, and no private leakage.

## R8 — Reference integrations and workloads (21, 29, 30, 36, 37)
After transport security gate, priority: GitHub (reuse existing Git; read-only
research first), Microsoft Learn, JetBrains RustRover/Rider MCP server,
VS Code/VSCodium, SearXNG, Eclipse and additional tools. Discover actual
schemas and installed capabilities; IDE as MCP server, not just MCP client.
IDECraft should adapt semantic search, diagnostics, refactoring and builds
through common capability broker and scoped project identity; writes/builds
separately authorized, no unconditional IDE execution. Native acceptance
against actual versions and supported licenses, no mandatory paid IDE.
Secure My Computer: interactive read-first local audit of processes,
connections, services, autostart, accounts, patches, firewall, logs and
protection; label suspicion vs verified malware, propose reviewed changes
with backups/rollback and post-check, scoped elevation only. Optional
deterministic System Guardian change events, explicit local monitoring.
NetworkCraft: reuse existing platform tools (libpcap/Npcap/tshark candidates,
license check) for scoped approved capture to Tool Output Store, metadata,
process mapping and filtered analysis. Broad capture only with explicit
scope/duration/limits on authorized systems; no silent interception,
decryption or external disclosure. PrivacyCraft: supported browser interfaces
to classify cookie metadata against maintained tracker lists, preserve sessions,
functional and uncertain cookies; preview, approve selective deletion,
verify and report limitations; never expose session token values or edit live
browser databases unsafely. No guarantee of total malware or tracker removal.
Backend self-development demonstration: optional Debian server/API, PostgreSQL
candidate, plugin registry, improvement tracker, Academy, knowledge exchange,
release/compatibility metadata; reviewed deployment, separate credentials,
offline functionality, no mandatory central service. Scope and schema
approved before deployment; no automatic production access.

## R9 — Change governance (all phases)
Before adding requests, inspect plan/status and architecture, classify,
choose dependency-appropriate new stable item or extend pending scope.
Freeze accepted task acceptance criteria during execution unless human
explicitly approves a versioned change; new requests go to backlog.
Completed milestones preserve historic evidence and get additive follow-up
tasks. Mark actual regressions honestly. Prefer compatible non-invasive
extension. Larger refactoring/architecture change requires separate reviewed
RefactoringPlan with motivation, impact, migration steps, compatibility,
baseline and regression tests, rollback and independent acceptance.
Do not retroactively move completion targets or inflate progress. Track
release readiness, roadmap progress and maturity independently.
