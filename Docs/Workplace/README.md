> **Milestone KIT.1 (31 December 2026): activity toolkits implemented.** The Workplace now exposes a native Activity toolkit window (current activity/revision, available and requested tools, recommendations, pins, unavailable/unauthorized capabilities, permission requirements, pending toolkit tasks, presets, feedback metrics, inspect/search/describe/prepare/add/return/pin/unpin/reset actions) with EN/CS/AR labels, backed by the shared deterministic toolkit service and ordinary durable Tasks. See [Docs/Toolkits-KIT1-2026-12-31.md](../Toolkits-KIT1-2026-12-31.md).
>
> **Milestone ORD.3 (31 December 2026): collaborative interventions, impact analysis and revision-aware execution implemented.** The Workplace Orders section now exposes assignment-change proposals, impact reports, adaptation gates, revision-specific evidence compatibility, task dependencies and distinct event delivery/acknowledgement cursors, with equivalent owner CLI and MCP operations. See [Docs/Orders-ORD3-2026-12-31.md](../Orders-ORD3-2026-12-31.md).
>
> **Milestone ORD.2 (31 December 2026): standard Order documents and templates implemented.** The
> native Workplace Orders section now includes a versioned document inventory with availability,
> managed-block status, conflict reconciliation, template upgrades, handover brief and a structured
> questions/blockers panel with notes. Essential documents are created idempotently; optional
> documents stay optional and intentional removal is respected. See
> [Docs/Orders-ORD2-2026-12-31.md](../Orders-ORD2-2026-12-31.md).
>
> **Milestone ORD.1 (30 December 2026): shared Order workspace implemented.** The native Workplace
> now includes an Orders section (list/create/refresh, assignment and revision history, participant
> overview, shared drawer artifacts with revision-aware read/edit, comments with stale markers,
> decisions, tasks/evidence, lifecycle, checkpoint/handoff/takeover, export preview, event
> timeline). See [Docs/Orders-ORD1-2026-12-30.md](../Orders-ORD1-2026-12-30.md).
>
# Workplace · interactive design reference

> **Milestone 2E.5 (28 December 2026): external agent sessions.** The owner Workplace now lists
> external client sessions awaiting approval or active, with a progressive detail showing client,
> logical agent, requested/granted permissions in plain language, scope, expiry, origin,
> transport, tasks, observed waits, pending results/events, and approve-exact-scope / reject /
> revoke / close controls. See [Docs/ExternalSessions-2E5-2026-12-28.md](../ExternalSessions-2E5-2026-12-28.md).
>

> **Milestone 2E.4 (28 December 2026): owner controls, lifecycle and bounded continuation review.**
> Background detail now exposes bounded owner actions — acknowledge/dismiss notification, stop
> observation (never terminating external work), review continuation, approve/decline/defer an
> eligible continuation, and inspect bounded evidence previews — with clear lifecycle states
> (Waiting, Observation active, Awaiting acknowledgement, Ready for continuation, Continued, etc.),
> EN/CS/AR + RTL and stable selection. Approval creates one new attempt through the existing
> dispatcher/admission path; acknowledgement never authorizes execution. See
> [Docs/Continuation-2E4-2026-12-28.md](../Continuation-2E4-2026-12-28.md).
>

**Owner-approved direction, 27 December 2026.** The examples use fictional data.

> **Milestone 2E.3 (28 December 2026): deterministic waiting and continuation visibility.**
> Background tabs and detail now surface elapsed waiting time, next scheduled check, deadline,
> automatic-observation state, result availability/acknowledgement, owner-intervention and
> reconciliation indicators, backed by `rc_runtime::task_wait_service` and durable continuation
> events. The waiter runs independently of Workplace visibility and performs zero inference for
> unchanged waits; opening Workplace remains read-only. See
> [Docs/WaitingService-2E3-2026-12-28.md](../WaitingService-2E3-2026-12-28.md).
>
> **Milestone 2E.2 (27 December 2026): first native operational Workplace implemented.**
> The native read-only Workspace surface now lives in
> `crates/rcommander/src/ui/workplace_view.rs` (panel surface + detached window),
> driven by `rc_runtime::workplace_tasks` over the durable task store. It provides the
> agent strip, shared activity feed, background-operation tabs, task/agent/proposal/process
> detail and a copyable continuation package, with honest empty/observation-unavailable
> states and EN/CS/AR localization. Operational controls (kill, reassign, restart, objective
> editing, instruction injection, approval from activity) remain for later milestones;
> the HTML files below stay as design references only. See
> [Docs/DurableTasks-2026-12-27.md](../DurableTasks-2026-12-27.md) for contracts, data flow,
> performance observations and limitations.
>
> The wider Workplace direction (POL.2/POL.5) still builds on the P2 Task Board and
> RCHarness project offices.

| Standalone preview | What to try |
| --- | --- |
| [English](RC-Workplace-EN.html) | Help Gemma choose between “Task” and “Job”. |
| [Česky](RC-Workplace-CS.html) | Pomoz Gemmě vybrat mezi „Úloha“ a „Úkol“. |

On GitHub, open the desired file and choose **Download raw file**. Open the saved
HTML in a browser. Each file works offline on its own. It needs no build, API key
or RC installation. Messages stay in the page until reset or reload.

## Try the workflow

1. Select **DeepSeek**. Follow the current task **T–104** to the Windows build,
   then open **Process output**. The Cargo tab shows the output of **P–81**.
   Notice how the person who requested the task and the agent that started
   the process appear separately.
2. Select **All** and open the event where **Qwen** reports a second icon
   design. Follow the requester link back to DeepSeek. The same task should be
   reachable from its event, its agent and its process.
3. Select **Gemma**, filter the feed to her activity and choose **Reply to Gemma**.
   Pick either label. Her status changes and the feed gains one event. Open
   the conversation again to see the choice. Other demo messages only appear
   in their local conversation.
4. Open **GitHub CI**. The tests have passed but the release build is still
   running. Switch themes, then choose **Reset demo** to replay the scenario.

## What the native view should preserve

| Surface | Information and actions |
| --- | --- |
| Agent strip | Select a recognizable avatar, name and state. Show the current assignment, logical identity, serving model, host and permitted conversation controls. Keep the avatar and selection when the serving model changes. |
| Shared activity | Show authorized events in order. Filter by agent or task. Selecting an event opens the corresponding task and attempt. Retain the reader's place when new events arrive. |
| Task details | Show purpose, requester, current owner, parent, dependencies, state, evidence, and measured progress or the actual wait condition. Link to related agents, processes and results. |
| Background tabs | Identify each job by a readable title and stable ID. Show bounded output and the actual outcome. Offer interactive attachment only for an available interactive session with permission. Closing a tab only detaches the viewer. |
| Layout | Allow a left or right panel, a full workspace and a detachable window for a second monitor. Keep focus, filters, drafts and selections across these changes. |

The examples simplify the data to one task per agent. In RC, bind selections
to stable project, agent, task, attempt and process IDs. Support several tasks
per agent, multiple attempts per task and jobs that outlive a conversation.
Reuse the existing scheduler, event ledger, inbox, permissions and task controls.
The native view should use RC components and themes. The HTML is a design reference.

## Acceptance checks for native implementation

- Open, filter, detach, reattach and restore an existing workspace. Verify zero
  extra model calls, duplicate jobs, duplicate events or implicit permissions.
- Run two agents on one model, change the serving model for one agent, then retry
  a task. Keep the agents distinct and late output attached to the original attempt.
- Answer a pending request once. Confirm that the intended task resumes once
  and that another agent's draft and position survive.
- Distinguish observing output, entering an interactive process, stopping
  observation and cancelling the job. Recheck permissions before attachment
  and stop showing protected output after revocation.
- Exercise narrow panels, both themes, keyboard-only navigation, high contrast,
  EN/CS/AR and RTL. Use text as well as color for state. Unknown progress stays
  unknown. Show actual events and permitted summaries only.

The mock-ups demonstrate navigation and sample state changes. They do not run
commands, connect to agents, attach to terminals or implement the native window
modes. Use the [implementation plan](../../ImplementationPlan.md) for scheduling.


## External colleagues: consultations and work requests (Milestone 2E.6)

The Workplace sidebar includes a **Consultations and work requests** strip beside external
agent sessions. A row shows the conversation title, kind (consultation or work request), state
and an owner-attention marker (`⚠` when owner review or action is needed). Selecting a row
opens a detail pane that answers at a glance: who asked whom, whether delivery waits for an
unavailable/revoked colleague, durable request/reply task states, turn usage, whether a result
exists and is evidence-backed, whether the owner must review it, and the bounded message
history (every external message is labelled **data only**).

Owner actions are limited and explicit: **Accept result** appears only when a work result is
waiting for owner review (it completes the reply task, never the originating task), and
**Stop waiting** cancels the conversation's durable tasks without claiming to terminate the
external agent process. A collapsible technical section shows conversation id, expiry,
originating task and owner notes. Long message bodies wrap; the message pane scrolls within a
fixed height so narrow and detached layouts remain usable; all labels exist in EN/CS/AR with
RTL. The view is read-only until an explicit action, never starts inference, and reuses the
same durable store, waiting service, continuation-event ledger and permission registry as the
rest of RCommander.

## Consultation rounds and peer opinions (Milestone 2E.7)

The Workplace sidebar gains a **Consultation rounds** strip with a **New round** action. The
creation form asks for a title, question, participants (active external sessions holding the
consultation receive permission), optional owner participation, independent first round
(responses sealed until disclosure) or open mode, optional deadline, discussion/revision limits
and shared context references. Drafts are session-only and never persisted until the owner
explicitly creates the round.

A round detail pane shows the question, shared context and evidence references, limits,
participants with localized states and availability, a sealed-responses notice while
independent responses are hidden, recorded responses with stance, position, revision and a
**data only** marker, the deterministic summary (participation counts, position groups,
minority positions, unresolved objections, suggested outcome), the final outcome or
cancellation reason, and the bounded follow-up discussion. Owner controls are explicit:
**Disclose responses**, **Close as …** (converged, partial disagreement, unresolved, insufficient
evidence), **Cancel round**, **Submit my opinion** (stance, optional position label, text) and
**Send follow-up** (clarification request/reply, challenge, evidence, agree, disagree). Sealed
answers from other colleagues are never shown before disclosure; the UI starts no inference,
creates no tasks or memories automatically, and localizes every label in EN/CS/AR with RTL.

## Consultation series and collective knowledge refinement (Milestone 2E.8)

The Workplace sidebar adds a **Consultation series** strip with a **New series** action. The
creation form takes the original title, question, participants (active external sessions with
the consultation receive permission), optional owner participation, independent/open first-round
mode, optional deadline, max rounds, max findings and shared context references. Drafts are
session-only until **Create series**; nothing starts inference or writes durable state before
that explicit action.

A series detail pane explains the process to humans and agent operators: the original question
and context, participant membership and availability, the ordered round timeline with snapshot
ids and outcomes, the shared findings register (category, provenance, review state, revision
count, evidence and the participant review matrix), position evolution across rounds, and the
deterministic series summary with outstanding contradictions, missing evidence, questions,
changed conclusions and technical delivery failures. Sealed current-round answers, structured
results and current-round review evaluations are never shown before disclosure; reviews from an
open round are similarly withheld from views until disclosure. Owner controls are explicit:
**Disclose this round**, **Start next round** (optional focus), **Complete series** and
**Cancel series**. Starting the next round creates a durable shared snapshot and delivers every
continuing participant an invitation containing the snapshot id/version and newly introduced
finding ids with an explicit review request. All labels exist in EN/CS/AR in both locale trees
with RTL support, and the view reuses the existing external-session, consultation and Workplace
components.

## Personal mailboxes and asynchronous correspondence (Milestone 2E.9)

The Workplace sidebar adds a **Mailboxes** strip listing durable personal mailboxes in the
profile. Opening one shows its address, state, unread/total counts and storage use, a row of
standard folders with unread counts and totals (Inbox, Sent, Drafts, Archive, Trash), a
mailbox-scoped search box, and a **Compose** action. The message list shows headers only with
unread/starred markers; selecting a message explicitly retrieves its body, advisory priority,
metadata-only references and attachment metadata, plus the thread timeline. Opening never
marks a message read and never executes or opens message content. Available actions are mark
read/unread, star/unstar, archive, move to Trash, restore from Trash, explicit permanent delete
only for a message already in Trash, reply and forward. Compose/reply/forward offer To/Cc/Bcc,
subject, body, advisory priority, Send, Save draft and Cancel; the Drafts folder lists private
drafts for editing or confirmed discard. All new labels exist in EN/CS/AR in both locale trees
with RTL support; messages are stored and displayed strictly as data, delivery requires no
live resident model and no mailbox action starts inference or creates work. The pane is a
presentation/organization surface over the same schema-v11 profile database used by the MCP
`rc_mailbox` tool and the `rcommander mailbox` owner CLI; mailbox identities themselves are
created/managed through the confirm-gated CLI so a running process cannot self-provision its
own mailbox.

## Planned follow-up after the first habitable TokenHouse slice

[Shared orders and tools on demand](Orders-and-Tooling-2026-12-30.md) covers live requester
participation, revisioned documents and change handling, scoped activity kits and shared
panels. Personal mail remains private and data-only. These are future acceptance cases.
## Capability routing and missing-tool commissioning (KIT.2)

[Capability routing and missing-tool commissioning](../CapabilityRouting-KIT2-2026-12-31.md)
describes deterministic provider-neutral routing, privacy-preserving local fallback, execution
through the existing broker, reviewed existing-solution proposals and consent-gated Workshop
Tasks whose verified tools are registered and rediscovered through the ordinary KIT.1 toolkit
catalogue. Distribution scopes Personal/Project/Household/Public are isolated; nothing is
published externally.

## Workplace operations and recovery (planned, 1 January 2027)

[Agent recovery and operating policies](AgentRecoveryAndPolicies-2027-01-01.md)
covers finite asynchronous Tasks, scoped Soft Reset, emergency control and QA Supervisor
assistance. Agents will design multiple policies and five different workloads, then compare
every policy on every workload. See WOPS.1–5 in the [implementation plan](../../ImplementationPlan.md).
