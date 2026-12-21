# RCommander chat, recovery and remote access

Owner direction · 18 December 2026 · Planned acceptance criteria

[Delivery order](../ImplementationPlan.md#chat-continuity-and-remote-access) ·
[Evidence](../ImplementationStatus.md) · [Handoff](../DevelopmentHandoff.md)

A user can start a design discussion on a desktop, work on files while watching
the same conversation in a browser and continue from a phone after a provider
limit or a disconnect. The first release target for this work is a reliable
desktop conversation. The first remote target is a private chat with a home
Ollama instance. Neither requires completing the entire web file manager.

Extend the existing session store, Meeting Rooms, capacity planner, router,
broker, wallets, task ledger and checkpoint references. At baseline
`c7cf648`, start with `rc-runtime` modules `chat_context`, `capacity`,
`workload_exec` and `broker`, and the application’s `model/chat.rs` and
`model/chat_recovery.rs`. Recheck ownership before editing. The workload
handover evidence in 25.11 does not establish chat recovery.

## CHAT.1 — Make one turn reliable

Reconcile [PR #90](https://github.com/afrowaveltd/RCommander/pull/90) against
the current main revision first. Extend its tests for outstanding cases.
Keep the four acceptance questions separate.

| Issue | What the user can verify |
| --- | --- |
| [#86](https://github.com/afrowaveltd/RCommander/issues/86) | Show the actual binding, requested and effective context, known input, reasoning and output limits, and the reported stop reason. Distinguish quota, context, transport and unknown failures. A reasoning-only stop leaves the request recoverable. |
| [#88](https://github.com/afrowaveltd/RCommander/issues/88) | Preserve streamed text, whitespace, UTF-8 and unfinished code across continuation, copy and export. Mark a broken continuation incomplete. |
| [#87](https://github.com/afrowaveltd/RCommander/issues/87) | A sample stays in chat. An authorized save returns a receipt and verified path. Saving never implies execution. |
| [#89](https://github.com/afrowaveltd/RCommander/issues/89) | Show exactly which history, reviewed files and tools are available on a remote turn. Keep unsupported actions unavailable until scoped disclosure and tool execution are verified together. |

An ordinary chat turn follows the same window rule as a document analysis: a
known window (reported live, recorded by the catalogue or stated by the owner)
is used without asking, a fresh report supersedes an older recorded measurement,
and a genuinely unknown window pauses before dispatch with the draft preserved.
The choice is saved for the `Chat` task of that exact binding; declining sends
nothing and keeps the draft. A reviewed remote turn asks the same question
without probing, because a review covers one request to one destination.

Test a long design conversation on local Ollama and a distinct hosted route
using recorded responses. Switch provider mid-discussion, revisit an early
decision and recover the original attachment by reference. Preserve the full
authorized history independently of the prompt that fits each model. Keep
user choices for context and reasoning. Show any projection or reduction in
effective support. Never infer a provider limit from a product name.

## CHAT.2 — One automatic recovery point per conversation or task

Use stable owner and conversation/task IDs. Save the draft and admitted turn,
confirmed output cursor, partial answer, participant and model assignments,
requested settings, workspace revision, attachment references, tool intents,
receipts, outstanding approvals, wait reason and next safe action. Reference
the durable history and evidence. Keep credentials and private model reasoning
out of recovery data. Revalidate grants on resume.

Checkpoint progressively during streaming, at every safe handoff, before
dispatching effects and after verification, even when no quota warning exists.
Keep the pre/post evidence required by CK.1–CK.6 and the audit history.
Only the automatic **recovery pointer** rolls forward. A user can name,
restore or delete independent snapshots. Never collect data still referenced
by a snapshot, active task or required evidence.

1. Keep the current generation A readable. Serialize writers for this key.
2. Stage B separately. Persist it durably, read it back and validate its
   integrity, owner, version, references and consistency with the ledger.
3. Commit the switch from A to B atomically and durably. A stale writer
   cannot publish over a newer generation.
4. Only then reclaim A. After a crash, resolve the committed pointer before
   cleanup. Reconcile a leftover candidate before staging another one.

**Acceptance.** Inject failure before and after each boundary, including full
disk, invalid B, process death and interrupted cleanup. Recover A before the
switch or B afterwards. A failed initial save blocks an unsafe first effect.
After 50 saves and restart, exactly one automatic generation remains per key
and two named snapshots still restore. Verify platform durability separately
from simulated crashes. Stop and explain any unrecoverable inconsistency.

## CHAT.2a — Group chat before collaborative work

**Planned near-term desktop milestone, 18 December 2026.** Start the headless
turn tests alongside CHAT.2. Use its recovery boundary before enabling unattended
discussion. Deliver this room before shared file work, without waiting for
CHAT.3, connectors or web hosting. Extend [Brainstorm and room memory](Brainstorm-RoomMemory-Delegation-2026-12-10.md),
Meeting Rooms 25.6/25.10 and 16.34a.2–3. One coordinator, event log and
permission model serve both ordinary chat and a room. Keep one-agent chat simple.

### CHAT.2a.1 — Who can see a message and who should answer

The owner can turn a conversation into a room, invite, rename, reorder, mute or
remove agents and choose how many to invite. Preview the history each new
participant and provider may receive. Show resource limits and costs before a
round. Queue participants when models must share memory. Avoid a fixed team
size or a requirement to load all models together.

Show the user and agents in a roster beside the transcript. Each has a stable
participant ID, short name, configurable colour and text label. Expand the name
to see role, actual model, provider, locality and instance. Show who's speaking,
who's next, who's reading older messages and who's paused or unavailable.
Two instances of one model can have different roles, instructions, memory,
cursors and budgets. Label shared model identity for evidence review.

Store the audience and requested respondent separately on every message.
Resolve the composer selection to IDs before sending and show a recipient
preview. Quoted mentions in code or documents cannot schedule a reply.

| Composer choice | Readers | Who gets the floor |
| --- | --- | --- |
| Public question to one agent | Authorized room participants | Only the named agent |
| Ask everyone | Authorized room participants | One turn per eligible agent, then the user |
| Private message | Sender and selected recipient only | Recipient, replying privately by default |
| Discuss together | Authorized room participants | Ordered rounds until finished or paused |

Support human-to-agent, agent-to-human and agent-to-agent exchanges.
A question to a human waits for input. Agent requests enter the coordinator's
queue and cannot start recursive calls. Preserve reply links, audience and a
clear private composer indicator. Sharing a private excerpt requires an
explicitly reviewed new public message. Keep private prompts, summaries,
attachments, search hits, notifications, exports and caches within that audience.
Build public replies from public material only, even after a private exchange
with the same model. Isolate provider session state too.

Let the user follow, collapse or hide **public** agent exchanges and reopen
them by round with unread counts. A view filter never changes access rights.
Keep decisions, open questions, costs, requests for the user and Stop in view.
Never include a private exchange in a public digest. Room visibility alone
does not authorize disclosure to a different provider.

### CHAT.2a.2 — One floor, two ways to ask

For example, seat local DeepSeek via Ollama, Gemma via Strata and a hosted
DeepSeek in that order. On **Ask everyone**, capture the eligible roster,
order and question revision. Only the current speaker streams. Each sees
the authorized, committed replies before it and can add a point, challenge
a claim or pass. A pass consumes the slot. A follow-up question inside an
answer cannot extend this round. Return control to the user after the last
slot, with the choice to reply privately, publicly to one or to everyone.
Independent review remains a separate mode with sealed first assessments.

On **Discuss together**, collect an explicit readiness signal per participant
against the same version of the goal, proposals and objections. A material
change invalidates stale signals. Finish when everyone confirms there is
nothing further to add on that version. Distinguish being finished from agreeing
on a solution. Preserve minority views, evidence and unresolved questions.
Silence, pass, timeout and failed calls never count as assent. Pause on stalled
progress, a blocker or the first round, time, token or cost limit. Show why,
what remains and the cost of continuing. No extra moderator call is required.

The user may read silently or intervene at any time. Record an intervention
immediately. By default give it priority at the next turn boundary. Offer
**Interrupt now** to cancel the stream and label its partial text. Let the
user redirect, reorder, skip, pause, resume or stop. Apply roster changes at
a visible boundary and start a fresh round for a changed question. A private
aside never silently changes the public goal. Persist the round, revision,
roster, pending interventions, slot IDs, accepted events and usage with CHAT.2.
Only one final reply may commit per slot. Reject late chunks and duplicate
completions. On restart present unfinished work for review before resuming.

### CHAT.2a.3 — Each participant remembers differently

Keep the full authorized conversation in the indexed SessionStore under the
owner's retention policy. The board helps navigation. Each participant builds
its own working context per room, audience, role and provider binding. A smaller
window must never shrink another participant's memory. Keep the human's scroll
anchor, each agent's reading position and the processed event cursor separate.

1. Before each turn, measure this binding's usable window. Reserve instructions,
   current question, response space, reasoning where applicable and a safety
   margin. Count overlapping provider limits once. Explain an unknown window
   or impossible fit before sending. Show per-agent usage and compaction state.
2. Keep exact current instructions, pinned facts, recent exchanges, corrections
   and unresolved objections. When space runs low, compact older eligible spans
   for this participant only. Use indexed extracts first or the participant's
   own bounded summary. A helper needs its own disclosure and cost approval.
   Charge compaction and retrieval to the same budget. Never request hidden
   reasoning. If summarization fails, retain the previous valid memory and
   originals, fetch smaller excerpts or pause.
3. Save a versioned digest with covered event ranges, gaps, source IDs and
   revisions. Preserve names, numbers, constraints, alternatives, decisions,
   dissent, commitments and unanswered questions. Verify references before
   atomically replacing the prior digest. Replay newer events exactly once.
   Rebuild from original messages to limit drift across repeated compression.
4. Let the agent page back by speaker, topic, time, message ID or citation,
   retrieve bounded adjacent passages and cite an exact revision the user can
   open. Fetch original wording before relying on an uncertain number, code
   fragment or disputed conclusion. Report missing evidence. Recheck access
   before every retrieval or send. Invalidate affected summaries and indexes
   on edits, deletion, revocation or a change of binding. Never transfer an
   agent's private digest to another agent as room history.

#### CHAT.2a.3a — Provider compression policy

**Planned for ordinary chat and rooms, 18 December 2026.** RC selects the
economic preference by provider and connection. The model and runtime
determine what fits. Each participant owns a separate working view. Changing
one view leaves the other participants and the source history intact.

**Two independent decisions before dispatch**

1. Always check technical fit for the actual binding. Apply current disclosure
   rules first. Reuse `GenerationPlan`, `WindowShare` and `chat_context::project`
   to account for framing, instructions, active turn, tool schemas, tool result
   headroom, response and applicable reasoning reserve. Count a shared output
   budget once. If necessary, reduce eligible older context only as far as
   required. If mandatory material alone cannot fit, report the component and
   preserve the draft or checkpoint. An unknown runtime window follows CHAT.1.
   Never substitute a quota percentage or the architecture ceiling.
2. In ordinary use, optionally reduce the cost of *future* requests even
   when everything fits. Apply the profile below to eligible older material,
   remeasure the final request and retain exact references. Economic compression
   cannot lower requested reasoning, reduce answer space or remove evidence
   required for the task. The [45.1 benchmark](../ImplementationPlan.md#451a--maximum-capability)
   always bypasses economic compression.

**Editable factory profiles**

| Effective service | Economic mode | Technical fit check |
| --- | --- | --- |
| Ollama with verified local weights | Disabled | Every request |
| Ollama Cloud, including a hosted model behind a local bridge | Light | Every request |
| Strata with verified local weights | Disabled | Every request |
| DeepSeek API | Light | Every request |
| OpenAI | Aggressive | Every request |
| Other or unclassified, including Anthropic until configured | Light | Every request |

These are initial preferences, independent of price, capability rankings and
guaranteed quotas. Resolve the service from the connection and the established
locality evidence in 39.9. A DeepSeek model served through Ollama Cloud uses
the Ollama Cloud profile. A loopback URL alone cannot establish local inference.
Unknown locality still follows the disclosure policy.

Load versioned, validated profile data through existing settings. Resolve
each field from **connection override → user's provider settings → factory
profile → generic fallback**. Use stable connection IDs, so two accounts with
different tariffs can share a provider. Preserve explicit values including
Disabled, even if they once equalled a factory default. Allow inspection of
the effective value and source, reset to inherited settings per field and
rollback to the last valid profile. Updating defaults requires no new RC
binary, cannot overwrite overrides and cannot grant network or billing rights.

**How much and how often**

- **Disabled** skips economic work. **Light** removes redundant material and
  substitutes verified references for repeated outputs. **Balanced** can
  summarize older completed exchanges. **Aggressive** can retain a shorter
  evidence map with decisions, corrections, unresolved work and citations.
  Preserve the exact material in CHAT.2a.3 at every level. Prefer an extract
  when it conveys the same facts without a model call.
- Expose the trigger as projected window occupancy, every N newly committed
  messages, or either. Let the user set a target occupancy below the trigger
  and how many recent messages to keep verbatim. Count authorized messages
  once per participant. Draft chunks, retries and replayed events never
  advance the counter. Reaching a trigger requests an evaluation, not an
  unconditional summary. Skip unchanged spans. If the protected tail blocks
  the economic target, leave it intact and show the actual result.
- **Adaptive Economy** is optional. Vary strength and frequency within the
  user's bounds using fresh quota windows, observed usage and applicable
  prices. Require a sustained change before switching back. Relax after
  confirmed recovery. Fall back to the configured mode on stale or unknown
  data. Never assume a reset of one window replenished another. The existing
  25.11 drain threshold still takes precedence.
- Offer automatic indexed extraction, self-summary or a named authorized
  helper, including a local model. Verify the helper's actual locality, scope,
  audience and budget separately. Denial or failure leaves the last verified
  view usable. Never silently send history to another destination.
- Estimate the benefit over expected reuse, including retrieval, summary
  input and output, cache hits and invalidating a cached prefix. Skip optional
  paid work without evidence of a net benefit. Show estimated prompt sizes
  before and after, measured provider usage, helper charges and uncertainty
  separately. Rebuild on demand from retained originals, using the current
  access policy and window. A rebuild may require paging.

**Acceptance fixtures**

| Scenario | Required observation |
| --- | --- |
| One model via local Ollama, an Ollama Cloud alias and the direct API | Independent bindings, correct defaults and unchanged originals |
| Two accounts, a factory update, restart and per-field reset | Only inherited fields change. An invalid update leaves the last valid data active |
| Synthetic trigger at 70%, target 50%, cadence 10, recent tail 4 | Test just below, exactly at and above each boundary, including duplicate events, an oversized tail and no eligible messages |
| Disabled with an overflowing request | Technical fit still runs. Mandatory overflow preserves the request without dispatch |
| Cached prefix, expensive helper, stale quota, partial reset | No unsupported savings claim, redundant paid summary or oscillation |
| Private aside, denied helper, correction, user rebuild and route switch | No private marker in any unauthorized payload. Exact corrected evidence remains retrievable |

The numerical fixture values exercise boundaries. Users can change them and
they do not define vendor limits or mandatory factory defaults.

### CHAT.2a.4 — Acceptance before enabling shared work

- Script three different routes and two roles on one model. Verify the exact
  speaker order, one reply per slot, no overlapping streams and no extra calls
  after return to the user. Test adding a late reader, a pass, reordering,
  targeted replies, hidden public exchanges and a question for the human.
- Inject an intervention mid-stream, a stale completion, a disconnect, restart,
  disagreement, unanimous readiness and exhausted budgets. Verify stable
  receipts and that an absent member cannot produce false consensus.
- Use unequal windows and force three compactions on the smallest participant.
  Correct an early number and retain an old dissenting vote. All agents must
  recover the corrected value and cite the original objection after restart.
  The larger windows, transcript and human bookmark remain intact.
- Seed a private marker, switch the recipient back to public and inspect actual
  outbound payloads, retrieval, caches, exports and notifications. Require zero
  unauthorized disclosures, including after failover or revocation.
- Demonstrate a desktop room in both chat surfaces with accessible EN/CS/AR
  controls. The first deliverable is a reviewable proposal with source links.
  Only a later explicit task grant can turn selected decisions into shared
  editing, execution or publication. A vote cannot grant permissions.

## CHAT.3 — Continue automatically within the approved routes

For automatic routing or allowed fallback, choose a compatible, available
replacement without requiring a click. Check required tools, context, data
destination, account, budget and permissions before sending anything. Keep
explicit model-only and Afrowave-only choices binding. A new destination
still needs its own valid authorization under 25.11.6. A prior grant for a
different endpoint cannot travel with the conversation.

Keep the preferred model and requested reasoning, language, style and tool
settings. Apply supported equivalents and display differences. Preserve the
same conversation and participant identity. A switch during a turn drains or
reconciles the old attempt first. Fence late output, retain confirmed text
and continue at the last verified boundary. Never promise token-exact resume
or replay a tool call whose result is uncertain.

> The previous model reached its limit. This chat is continuing with
> {provider} · {model}. {Any change to effective settings}

If no route qualifies, save the pending request and show why it is waiting.
Use a known reset time or an availability event, with bounded backoff when
unknown. Let the user disconnect, cancel or choose another permitted model.
On restart or restored capacity, recheck authorization, expiry, cancellation,
workspace and receipts, then let one worker resume automatically. Separate a
capacity wait from a revoked grant or an unresolved external effect. Resolve
those blockers before continuing. Never loop between failed providers.

**Acceptance.** Exercise a hard limit before output, mid-stream and after a
write. Test both a permitted replacement and no replacement across restart.
Race two reconnecting clients against cancellation. Assert one conversation,
one accepted continuation, no duplicate write or chargeable replay and zero
data sent to a prohibited route. Test an unknown write outcome independently.

### CHAT.3a — Capacity and handover across providers

Apply [the compression policy](#chat2a3a--provider-compression-policy) to
each destination of a normal chat. For an active project takeover, apply
[CHAT.3a.1](#chat3a1--full-context-for-an-active-project) before any
economic reduction. Use the existing 25.11 capacity readers,
quota ledger, recovery boundary and 39.10 eligibility rules. Keep one
accounting record per actual request, including helper calls. Shared quota
pools apply across all agents on the account. Do not infer that two accounts
share capacity from a common provider name.

- Show usage by participant, connection and task, plus the governing account
  window, reset time and reading age when available. Preserve the units and
  distinguish measured, estimated, stale and unknown. Never convert a
  percentage into tokens or hours of work.
- Let the user prefer local processing, a particular route or the least
  costly eligible model meeting the task's quality requirements. Check
  authorization, available memory, capability, context, task evidence and
  reliability first. Explain the decision using quality, measured throughput,
  availability and cost separately. Keep unknown prices visible.
- On a switch, preserve the participant ID, objective, room slot, human
  corrections, unresolved work and verified receipts. Resolve the destination
  profile anew and rebuild from authorized sources. Never forward the old
  prompt or a private digest wholesale. Disclose the effective model and any
  changed support. If an indispensable source cannot be shared, pause with a
  useful reason. Keep the preferred route for future turns.
- Test two agents sharing a quota pool, two independent accounts at one
  provider and a hosted-to-local transfer after a confirmed write. Assert
  one effect, the new profile, no cross-audience data, no silent increase in
  spending and a recoverable wait when no route qualifies. A scored Phase 45
  attempt stays pinned to its original configuration.

#### CHAT.3a.1 — Full context for an active project

**Planned extension · 21 December 2026.** The 20 December CHAT.3 closure
covers the earlier contract. This extension covers a manual model switch,
a provider change, delegation to a different agent and automatic failover
while continuing the same project. Preserve the conversation and task IDs.
Record both identities on delegation and keep authorship intact. Opening a
new independent task is a separate, explicit action.

**Default to the full authorized project history.** Start from retained
originals even when the previous agent used a compressed view. Preserve the
ordered exchanges, initial requirements and corrections, decisions and
rationale, rejected approaches, failed attempts, test results, exact artifact
revisions, open questions, confirmed effects and pending operations. Include
the current workspace and branch revision, requested language, reasoning
setting and required tools. Preserve confirmed partial text as partial.
Verify changed files before relying on old evidence.

Build a revisioned inventory for the receiving participant, account, endpoint
and model. Check audience, retention and disclosure before selecting content.
Keep original message IDs, revisions and attachment references. Distinguish
included content from references, redactions and unavailable evidence. A link
alone cannot establish that its contents were read. Exclude credentials,
hidden reasoning, unrelated conversations and other participants' private
messages. Prior grants and receipts describe past actions. Revalidate actual
permissions independently. A missing essential source blocks continuation
until the owner resolves it. An excerpt-only remote review cannot silently
become permission to send project history.

**Before sending**

1. Resolve the effective destination window and remeasure the complete
   authorized request using that destination's tokenizer or a labelled
   estimate. Reserve instructions, tool schemas, required results, answer
   and reasoning space without double counting. Keep an unknown window
   explicit and use the existing window-choice flow.
2. When it fits, send the complete authorized history in order. Disable
   economic compaction for this transfer, including Adaptive Economy and
   Aggressive defaults. Re-evaluate the normal profile on subsequent turns.
3. When it cannot fit, show the shortfall. Offer a larger eligible route
   or technical compaction with indexed access to the authorized originals.
   Keep mandatory facts exact and give the receiving agent a way to retrieve
   adjacent passages and cite revisions. Check permission on every read.
   Label this mode **Reduced context with look-up**. Pause if essential
   material or recall cannot be supplied. Preserve the source and checkpoint.
4. Preview the old and new agent, model, provider, account and destination,
   data categories and omissions. Show stored history size, current working
   context, projected outgoing tokens, usable space and estimated cost
   separately. Show unknowns honestly. After dispatch, record actual usage
   or charges only where reported. A cached prompt can affect billing.
5. For manual transfer offer **Continue with full context**, an available
   technical fallback when needed and **Cancel**. Warn before a large send.
   Require explicit approval for a new provider or expanded disclosure.
   A remembered preference for a route pair never grants access. Automatic
   takeover can proceed only within a matching pre-approved scope, transfer
   mode and budget. Otherwise checkpoint and request review. Refusal leaves
   the source conversation, chosen model, draft and queue intact.
6. Recheck the approved revision, destination, grants, budget and single
   writer claim immediately before sending. Invalidate stale previews. Drain
   the previous attempt and fence late output. Preserve CHAT.3 restrictions
   on uncertain writes, in-flight claims and partial continuations. Transfer
   receipts as evidence without replaying the actions they describe.

**Acceptance with recording adapters**

- Seed over 300,000 synthetic history tokens, a Czech correction near the
  beginning, a rejected approach, two artifact revisions and a write receipt.
  Start from a compressed view. For a large enough window and Aggressive
  target, compare every authorized ID, revision, order and content with
  the captured request. Check exact fit and one token over after reserves.
- With a smaller window, prove indexed rereading of the correction and the
  failed attempt after restart. Show a reduced transfer, keep originals
  intact and block a required reference that cannot be retrieved.
- Test same-provider switching, cross-provider review, another room agent,
  automatic failover and a queue resumed by two clients. Include a private
  marker, changed account, revoked grant, stale price, unknown capacity,
  changed history during review and cancellation. Require zero unauthorized
  sends, no duplicate effect and accurate preview versus recorded payload.

## CHAT.4 — User connections and agent rooms

A user connects GitHub once to their RC profile and chooses the permitted
repositories and operations. Offer the same brokered actions to capable
models across desktop and web. Start with reading PRs and checks, then
creating an issue and preparing a PR. Treat merge as a separate permission.
Keep local Git identity distinct from remote account credentials.

Keep secrets in the wallet. Validate structured calls from native model tools
or a tested adapter against the same schema and grants. Plain text, printed
commands and remote content cannot authorize an action. For an incompatible
model, offer another approved route or retain the task. Recheck disclosure
before returning results to a different provider. Expose revocation, actual
effects, provenance and visible third-party credits.

Build on CHAT.2a and extend [Meeting Rooms](Brainstorm-RoomMemory-Delegation-2026-12-10.md).
Allow several models in one conversation, each with a role, private context
and separate authority. A user may redirect one participant during work.
Discussion remains tool-free unless execution is authorized separately.

**Acceptance.** Two users connect different test accounts. Switch the model
after listing PRs, revoke access during a pending mutation and reconnect.
No account, private context or permission crosses users or room participants.
Verify one authorized issue by receipt and zero unauthorized writes. Repeat
through the same interface with a second connector fixture.

## WEB.1 — Two hosts, one service contract

Desktop RC works alone, including ordinary two-pane use without AI or a
daemon. It may host selected services. A separately enabled headless service
survives desktop exit and serves multiple clients. On startup the desktop
can discover, authenticate and attach to the correct local profile over
protected OS IPC. Keep one writer per store. A failed attach leaves standalone
use available without silently claiming the same jobs.

Move polling and session ownership out of the window lifecycle under 25.5.
Expose a versioned HTTP command API and resumable event stream with stable
command IDs, monotonically ordered session events, replay cursors and a
snapshot on gaps. Authorize every subscription and operation server-side.
Keep listeners off by default. Start on loopback with authenticated sessions.
Require secure transport, origin and request protection, session expiry and
revocation before enabling remote access. Include a private WireGuard deployment
example. A network connection alone confers no account rights.

**Acceptance.** Close the desktop, finish a simulated streamed answer headlessly
and reopen the same thread in a browser. Reconnect from a stale cursor and
prove the transcript converges without a second model call. Test wrong-profile
attach, denied subscriptions and service shutdown. A personal browser pilot
requires the applicable identity checks below before exposing any data.

## WEB.2 — Bind every session to an isolated profile

RC owns sign-in, session management and revocation. Offer a paired mobile
authenticator by default, with configurable username/password and directory
sign-in. Separate authentication from the rights to view, change, execute
and administer. Isolate conversations, settings, credentials, agents and
workspace roots for each user. Explicit sharing is scoped to the resource.

- **Windows and joined AD accounts.** Default to the effective local
  interactive logon policy. Require Windows to validate the identity and
  applicable rights, including group membership and denial. A site may
  explicitly select another supported policy within OS and domain rules.
  No fallback to an internal or service identity after denial. An LDAP bind,
  an existing directory or successful mobile verification alone is insufficient.
- **Profile lifecycle.** Resolve by verified OS identity. Reuse an existing
  profile or load it when needed. For first use, request supported background
  sign-in and profile initialization without taking the foreground console.
  Verify the required user GPO and sign-in initialization against a normal
  logon. If parity is unavailable, explain the missing step and preserve
  pending work. Do not claim that loading a profile alone applies every policy.
  File operations and child tools run in the correct user context.
- **Internal RC accounts.** A proposed restricted host account
  `RC-roaming` provides only a user's own subtree and explicitly granted
  `PUBLIC` resources. No other host drives, profiles or sibling spaces.
  A shared OS account alone cannot isolate users. Enforce access through the
  broker and OS isolation for processes. Disable unrestricted shell, plugins
  or agent execution where confinement cannot be verified.

**Acceptance.** Test two Windows users, a new and returning domain user,
explicit denial despite valid credentials, changed GPO, directory outage
and an active console that stays undisturbed. Test two internal users against
cross-profile history, path aliases, links, direct tool access and revoked
PUBLIC access. Record real domain results separately from harness tests.

Windows design references checked 2026-12-18 · Microsoft Learn
[Allow log on locally](https://learn.microsoft.com/en-us/windows/security/threat-protection/security-policy-settings/allow-log-on-locally),
[Deny log on locally](https://learn.microsoft.com/en-us/windows/security/threat-protection/security-policy-settings/deny-log-on-locally)
and [LoadUserProfileW](https://learn.microsoft.com/en-us/windows/win32/api/userenv/nf-userenv-loaduserprofilew).

## WEB.3 — Browser chat, then the full Commander

Deliver a responsive text-first web chat using the same service as desktop.
Support streaming, history search, attachments, model selection, group chat,
approvals and recovery. Then expose both file panels, navigation, search,
preview, editing, transfers, Git and authorized terminal operations through
the same policy and evidence. Keep independent focus and optional follow mode.

**Acceptance.** On monitor one select files in Commander. On monitor two
offer that selection to the web conversation without automatically sending
file contents. Show confirmed agent opens, writes, diffs and tests back in
Commander with actor and outcome. Verify the reverse flow from browser to
desktop. Distinguish reported activity from observed events. A reconnect
must neither steal focus nor repeat a command. Test EN, CS and AR.

## WEB.4 — Community pilot on limited mobile data

Publish guaranteed home-compute hours with timezone and next opening.
Within the window offer chat without per-person message or token quotas.
Use available capacity at full speed. Queue fairly or slow down only under
contention. Outside the window, use approved alternatives or retain work for
the next slot. Show acceptance, wait reason and cancellation. Measure aggregate
cost and traffic separately from user quotas. Preserve actual upstream limits
and authorized spending boundaries. Never require a purchase to recover work.

Show **Afrowave** for processing on Afrowave infrastructure and **External**
for a third-party destination, alongside the actual provider and model per
turn and at each switch. Derive this centrally from the verified route
and operator, including local gateways to cloud models. Unknown destinations
are unverified and ineligible for automatic disclosure. Keep desktop technical
locality distinct. Explain history retention and access, list providers and
link their terms in plain language. Reuse valid destination-specific consent.

**Acceptance.** Save drafts, fetch history on demand, transfer only missing
events where possible and make large downloads optional. Measure bytes on
a throttled phone connection. Drop connectivity mid-answer, cross the closing
time and reopen on another device. Verify no lost accepted turn, duplicate
inference or repeated full download on ordinary reconnect.

## LAB.1 — Qualify workers before recommending them

Track [#91](https://github.com/afrowaveltd/RCommander/issues/91) with phases
26, 41 and 45 and the shared [AISettings roadmap](https://github.com/afrowaveltd/AISettings/blob/main/standards/AGENT-LAB-ROADMAP.md).
Use [45.1a Maximum Capability](../ImplementationPlan.md#451a--maximum-capability)
for a formal quality comparison. Record the runtime and adapter as part of the
tested configuration. Keep a worker qualification or installation probe
separate from a complete model benchmark.

Compare RC, Goose, Hermes and Codex where compatible. Hold the Ollama model
revision and task fixed across runtimes, then vary the model within one runtime.
Repeat isolated fixtures including interrupted work. Record tool availability,
observed events, verified results, cost, time, interventions and uncertainty.
Terminal output alone is incomplete evidence. Recommend by task with user
override. Show worker, branch, base and head revisions, checks, PR and actual
main integration. Keep independent workers in separate worktrees and reconcile
after reconnect. Lab work can follow the pilot independently.
