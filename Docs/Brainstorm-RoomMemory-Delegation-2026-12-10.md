# Brainstorm, shared knowledge and explicit user delegation

Owner direction, 2026-12-10. Planning only; no runtime behavior or acceptance
claimed. Inspected main: fceec4a710f223f32bcb4029c3e6dc10e893885b. Extend phases 16.0, 16.22,
16.27–16.30, 25.6/25.10 and 31. Reconcile with PR #78 (tool registry/task
scopes/media) and the latest implementation/handoff before coding. Do not
interrupt current assignments or build a parallel broker, session store or
orchestrator. This is an additive owner decision, not a change to an already
accepted workload's completion criteria.

## 1. Brainstorm as the first collaboration vertical

Offer an optional room in the existing chat UI. Keep ordinary single-model chat
unchanged. A person and two or more logical agents can converse as peers; the
human retains final authority over grants, decisions and stopping. Roles,
personality, provider/model and stable participant identity are independent.
Support sequential roles on the same local model; distinguish this from
independent model evidence. Use existing provider routing, streaming, quota
ledger, cancellation and admission. No external runtime adapter is required for
the first slice; offer external runtimes only when their adapter is verified.

Start with deterministic round-robin, manual selection, @participant and @all,
human interruption/pause/stop, and pass-without-repetition. "Agree among
yourselves" starts a bounded discussion with visible turns, convergence checks,
round/time/token/cost budgets and an honest result (agreement, partial agreement,
unresolved objections, exhausted budget or stopped). Do not manufacture
consensus. Later add raise-hand/request-to-speak and independent-first review.
One agent may act as recorder while others debate; the recorder can identify
contradictions and maintain a draft specification. Testing actual code and
external operations are later tool-enabled work, not implicit Brainstorm rights.

Compose application-owned rules, the existing Collective Collaboration
Principles, a per-agent editable admin/role prompt, optional personality, room
context and current request. Role instructions govern work, not permissions.
Keep private working notes separate from shared messages; private does not mean
unrecoverable against the host administrator. No requirement to expose hidden
model reasoning. Identify the actual provider/model on each response.

## 2. SQLite room state and group memory

Use the planned shared SessionStore/Meeting Room ownership rather than a second
store. SQLite is the local authoritative room state, with schema migrations,
transactional updates and stable participant/message/board/document/decision IDs.
Use relational indexes and, if available in the supported build, FTS5 for
retrieval; embeddings are optional later. Reference stable records in chat so
another participant can retrieve the exact cited material instead of receiving
an entire transcript each turn. The context window is a working subset, not the
source of truth.

Shared room: transcript, board (goals, proposals, decisions, open questions,
tasks, status and evidence), group notes/memory, versioned draft documents and
cross-references. Private agent notes remain separately scoped. Record author,
revision and provenance; distinguish proposed/accepted/rejected/superseded
decisions. Use application-owned transactions, bounded queries and revision
checks; participants use typed room read/search/update operations (or structured
message proposals in the tool-free slice), not arbitrary SQL or direct
unmediated access to the database. Keep room state on disk for recovery and
handoff; do not silently resume an autonomous run or a prior dangerous grant.

All participants, including the human, may contribute to the board and group
memory without per-edit prompts under the room grant. User can correct, undo
or supersede decisions. A recorder cannot fabricate test results or promote
unverified statements to facts. Preserve history and dissent. No filesystem,
shell, network tool, installation or publishing authority follows from a room
message or board entry.

## 3. Reusable knowledge

Extend Phase 16.22/31: extract candidate reusable knowledge from the discussion,
not a blanket copy of chat. Include scope, applicability, limitations, sources,
record IDs, version/date, verification status and correction/supersession.
Keep candidate, verified and disputed records distinct. Agreement is not
evidence. Local cross-room reuse is a separate scope from shared room access;
publication to a public/community service is a separate effect requiring
appropriate authorization. Do not automatically promote private project data,
credentials or personal identifiers. Knowledge belongs to the workspace, not a
particular model; a replacement agent can retrieve it within its grant.

## 4. Proportionate consent: one grant for the actual work

Brainstorm with selected remote participants: the selection flow identifies
which participants/providers are remote and gives one clear confirmation that
shared room content (including existing history, board, shared drafts and
memory) may be sent to those destinations for the session. No repetitive prompts
for ordinary discussion, board edits, retrieval or agent-to-agent turns within
that approved scope. Planning can itself contain confidential information; do
not describe remote discussion as having no egress. Local-only/private records
are not silently added to a remote room. A newly invited remote destination or
a fallback not already covered requires consent; preserve prior approved
destinations without asking again.

Analysis or team improvement: one upfront consent identifies approved inputs,
destinations, work types and session lifetime. Repeated analysis, discussion,
working-copy edits and review within that scope do not ask again. Preserve
ordinary original-replacement review unless explicitly authorized by the
applicable stronger grant. New sources/effects outside a grant use the existing
policy/broker. An existing explicit denial stays authoritative unless the owner
knowingly changes it through the trusted UI. No permission is minted by model
text, tool output, a vote, a role prompt or a supervisor. No default widening
from a normal file analysis to external execution.

"Improve with team": independent first assessments where useful, discussion,
one consolidated working draft, independent review, diff and outcome for the
human. Use existing source snapshots, edit/review/backup pipeline and consent
rather than a duplicate workflow. Initial Brainstorm has room operations only,
not general tools.

## 5. Authority modes (future, separately reviewed)

Keep standard safe defaults. The owner explicitly wants a genuinely permissive
mode, not a disguised always-ask mode. Names other than RED and GOD are
working labels; integrate with the existing danger/permission taxonomy.

- Standard: existing policy and approvals.
- Session Scope: no repetitive approvals within approved sources, destinations
  and effects, including room collaboration.
- RED / Full Control: delegate operations accessible to the current OS account,
  including execution and network access, without per-operation prompts.
  No implicit access to additional wallet entries or new elevation.
- RED+ / Full Control + elevation: additionally authorize use of the already
  approved elevated identity/authentication. Moving to another target using
  the same available identity and granted authority does not trigger a new
  approval merely because the hostname changes; validate identity and target
  binding, including SSH host authenticity. A new wallet credential or distinct
  elevation authority requires authorization unless already granted.
- GOD / Complete User Delegation: explicitly delegate all available user
  identities, brokered wallet uses, accessible connections and elevated
  operations for the session, without per-credential/per-operation approvals
  within that delegation. The owner may choose this to administer their own
  multi-server infrastructure. It cannot grant permissions the user does not
  actually possess, bypass OS authentication, or mint unrelated authority.

RED, RED+ and GOD require the existing typed YES confirmation (not a single
click), an honest risk explanation, visible active mode/participants and clear
session lifetime. Do not persist these grants as defaults or carry them into
another session/new participant. The human can revoke/stop at any time; stop
prevents new broker operations and attempts to cancel active work, not a promise
to undo effects or terminate every detached process. Keep identity/effect
receipts and audit where possible; distinguish failed, unknown and verified
outcomes. Privileged local actors can tamper with local controls/logs; do not
promise immutable audit or containment in an unrestricted mode. Prefer a
controller-side audit for remote administration. Record the actual enforceable
boundary, not a misleading color label.

Full Control is explicit user-risk acceptance, not an OS sandbox. Remote model
disclosure must be described clearly at activation: local and remote execution,
data disclosure, credential use, cost and destructive effects are distinct
risks. Do not silently convert an ordinary remote inference grant to a blanket
external publishing grant. Unknown tool effects and adapter limitations must
be disclosed; do not claim a capability that is unavailable. Existing ordinary
modes and trust checks remain unchanged. Review this design against current
broker contracts and the threat model before runtime implementation.

## 6. Wallet: usable, not readable

Owner decision: neither human nor agent needs a reveal/copy operation for
stored secrets. Provide store/replace/revoke/use and protected backup/restore;
no normal UI/API to display, copy, export plaintext or return a secret to a
model, even in GOD. GOD authorizes brokered use, not a plaintext getter.
Prefer OS credential facilities, non-exportable keys and hardware-backed
operations when available. Scope authentication to the intended identity,
protocol and target; never send secret values to a model or room, prompt,
clipboard, transcript, command line, log or knowledge store.

For future sudo/UAC, prefer native authentication and a dedicated trusted
elevation broker; an arbitrary agent-controlled terminal or program is not
a trusted secret sink. Do not type a wallet password into an unverified prompt.
Support explicitly authorized privileged operations locally and through saved
SSH sessions without requiring direct root login. A credential can be
transiently clear in trusted process memory for password authentication.
Minimize copies/lifetime and exposure; use protected channels and redact
output. No absolute secrecy claim: a same-account unrestricted process may
be able to inspect other process memory/files (depending on OS protections);
root/admin can undermine software protection. The owner explicitly accepts
this residual risk when selecting the permissive mode. Make this clear in
the warning. Keep the distinction between ordinary credential exposure and
a sufficiently privileged actor bypassing the boundary.

## 7. Incremental implementation and acceptance

BRAIN.1 room identity, per-role prompts, local mocked participants, turn
coordination and ordinary chat regression. BRAIN.2 SQLite shared board,
references, memory and recovery using existing store ownership. BRAIN.3 bounded
automatic discussion, dissent, interruption and per-destination session consent;
test budget/route change and revocation. BRAIN.4 candidate knowledge and
versioned drafts, then team improvement through existing review pipeline.
BRAIN.5 optional raise-hand, tool-backed roles and external harness adapters.
AUTH.DELEGATION: later independent security-reviewed work for RED/RED+/GOD
and wallet/elevation, not a dependency for tool-free Brainstorm.

Test first using mock providers, temporary DBs and synthetic credentials:
stable IDs after restart, participant attribution, private-vs-shared boundaries,
concurrent board revisions, context retrieval, no repeated consent within
scope, new destination approval, cancellation/budget exhaustion, preserved
dissent, no authority from room text, unchanged single chat. Test delegated
modes against isolated fixtures only: typed YES, expiry/revocation, same vs
new credential identity, no plaintext reveal API or secret in transcript,
unknown effects and honest stop limitations. Before live use independently
review actual adapters, credential handling and local/remote threat boundaries.
No real production servers, real credentials or destructive operations in
agent-run tests. Maintain English docs and EN/CS/AR UI localization.
