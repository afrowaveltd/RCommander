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

Extend [Meeting Rooms](Brainstorm-RoomMemory-Delegation-2026-12-10.md).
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
Compare RC, Goose, Hermes and Codex where compatible. Hold the Ollama model
revision and task fixed across runtimes, then vary the model within one runtime.
Repeat isolated fixtures including interrupted work. Record tool availability,
observed events, verified results, cost, time, interventions and uncertainty.
Terminal output alone is incomplete evidence. Recommend by task with user
override. Show worker, branch, base and head revisions, checks, PR and actual
main integration. Keep independent workers in separate worktrees and reconcile
after reconnect. Lab work can follow the pilot independently.
