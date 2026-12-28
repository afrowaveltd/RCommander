# Engineering assessment — Milestone 2E.5

Consultation for the future user of RCommander. This document is documentation only; none of
the ideas below are implemented in 2E.5. Each section separates verified facts, observations,
recommendations, hypotheses and open questions. I disagree where I think a proposal is risky or
premature; disagreement is offered as engineering judgement, not as a veto.

## A. Hermes as a real client

**Verified facts / observations**

- Verified in this milestone: RCommander now has a real stdio MCP adapter
  (`rcommander external-mcp`) with 20 tools, 2 read-only resources, a versioned zero-side-effect
  handshake, owner-approved session scope, idempotent typed task submission, durable events and
  bounded evidence/continuation reads. A separate fixture process completed the full flow,
  including disconnect, RC-side execution and reconnect.
- Observed in the 2E.5 transport test: the compact unauthenticated handshake is ~9.2 KB, the
  active capability summary ~9.8 KB and `tools/list` ~11 KB. Loading every tool schema eagerly
  would add noticeable context before any useful work; the on-demand schema path is the right
  default.
- Not verified: a live Hermes session, Hermes configuration, ACP client behaviour, or any
  upstream Hermes code path. No Hermes configuration was changed.

**What I would want immediately in Hermes**

1. A tiny `rc_handshake` summary: protocol/schema version, whether a valid session exists, its
   state (active/awaiting owner/expired/revoked), expiry, granted scope in human codes, and the
   few supported task types. This is the "can I use RC right now, and what may I ask it to do?"
   answer, small enough to keep in context.
2. A short list of authorized tasks with id/title/state/result-available/owner-action-needed.
3. Pending events count and a cursor, not full event payloads.
4. For a specific task: result reference and bounded evidence; continuation package only when
   the client asks.

Everything else — operation schemas, continuation sections, evidence bodies, owner detail,
full capability catalogue — should be fetched on demand. This is already the shape of the
implementation; the next step is for Hermes to call it and for us to observe which fields it
actually reads.

**For two-way cooperation (RC asking Hermes for work)**

- The hard part is not the transport; it is authority and ownership. RC should be able to issue
  a typed *request for work* to Hermes with an explicit scope, deadline, evidence expectations
  and a cancellation/handoff path, but RC must not pretend it can force Hermes's model or tools.
  A work request should be a durable record with a stable id, idempotency key, explicit
  acceptance/decline, progress events and a final result reference — symmetric to what Hermes
  now has toward RC, but with separate permission names and a separate trust boundary.
- I would not make RC's agent loop block on Hermes. It should create a durable request, record a
  waiting condition and continue; owner-visible state should say who is actually observing
  (Hermes poll, RC wait worker, neither). If Hermes is disconnected, the request stays queued,
  not replayed invisibly.
- Minimum viable second direction: Hermes exposes a small MCP client surface for RC to submit a
  *consultation* (question + bounded context) and later poll a result. It should not expose
  Hermes's shell/filesystem tools to RC; RC's grants must not become Hermes grants.
- Practical gap before a live trial: a documented, isolated Hermes configuration snippet for
  starting `rcommander external-mcp`, a fixture Hermes-like client checked into tests, and
  explicit session/owner setup instructions. I would not change the owner's Hermes
  configuration automatically.

**Open questions**

- Should a Hermes session survive Hermes upgrades/reconnects by storing only the session id in
  Hermes's config/keychain, or should the owner re-approve each client process? The secret is
  one-time and hashed at rest; storing it safely is a client-side decision.
- Which events does Hermes want pushed vs polled? MCP stdio has no server-initiated push here;
  bounded polling is intentional.

## B. Direct agent communication

**Observations**

- Two agents with different models and environments do not share a theory of mind, clocks,
  tool permissions or failure semantics. "Just let them talk" produces loops, duplicated work,
  confused authority and context bloat.
- The existing 2E.5 model already separates *work submission* (durable typed task), *events*
  (durable notifications with cursor/ack) and *continuation packages* (bounded context). That
  separation is a good foundation for direct communication.

**Recommendation: four explicit message kinds, one envelope**

I would keep a single transport envelope with a `kind` field and different acceptance rules:

1. `work_request` — binding only after explicit acceptance; has scope, deliverable, deadline,
   acceptance criteria, cancellation and result reference. Idempotent, durable, owner-visible.
2. `consultation` — non-binding question; bounded context, explicit expiry; no obligation to
   answer; answer cites evidence.
3. `review_request` — asks for independent critique with a stated rubric and "do not modify"
   default; separate from work acceptance; reviewer may agree or disagree.
4. `notice` / `error_report` — one-way informational signal about a defect or observation;
   must not imply a task was created. Rate-limited and deduplicated by key.
5. `social` — ordinary conversation, no task/event semantics; no automatic work creation,
   no durable obligation unless both sides opt in.

**Preventing endless replies without strangling conversation**

- Use *conversation budgets* rather than a rigid protocol: each thread has a bounded number of
  turns, a token/time budget and an explicit `awaiting_reply` / `closed` state. When the budget
  is exhausted, a reply is refused with a clear reason, not silently dropped.
- Separate `acknowledge` (I received it) from `accept` (I will do it) from `reply` (here is
  content). Only acceptance creates obligations. This is the same lesson as 2E.5's
  acknowledgement-is-not-approval rule.
- Deduplicate by message id + content digest; suppress automatic replies to notices; require a
  human/owner decision to reopen a closed thread or raise budget. Expose "why a reply was not
  sent" honestly.
- Social conversation can be unrestricted by work budgets but still rate-limited for abuse and
  clearly non-binding; do not turn every "hello" into a durable task.

**Open questions**

- Who owns a shared thread when two agents have different owners? I would say each participant
  owns its own copy/state and no agent can mutate the other's task store directly.
- Should agents be allowed to ask each other clarifying questions inside a `work_request`? Yes,
  but within the same bounded thread and without silently widening scope; a clarified scope
  needs an explicit revision visible to the owner.
- What is the minimum useful "independent review" contract? Rubric + immutable snapshot +
  reviewer's explicit conflict-of-interest statement would be my start.

## C. Resource management (Ryzen 9 5950X, 128 GB DDR4-2400, RX 6600 8 GB)

**Verified facts / observations**

- 8 GB VRAM is the hard bottleneck for acceleration; 128 GB DDR4-2400 is large but slow for
  weights compared with VRAM. Memory bandwidth contention is real, especially if multiple
  inference processes and the desktop/Qwen workload share the same channels.
- Observed in this session: a local Qwen process may consume substantial memory bandwidth;
  builds/tests must be scheduled accordingly. RCommander's existing `ResourceCoordinator` and
  quota/admission code already models reservations for its own jobs, but does not own GPU
  memory or inference engine paging.

**What belongs in RC vs the inference engine**

- Must stay in the inference engine (llama.cpp/vLLM/whatever loads weights): layer/expert
  placement, KV cache layout, actual VRAM allocation, page faults, quantized weight I/O,
  compute scheduling, backend kernels, exact eviction/rebuild mechanics. RC must not try to
  manage GPU memory itself or move weights between RAM and VRAM.
- Belongs in RC (or a coordinating service): admission and *declared* intent — who wants the
  accelerator, for what class of job, with what priority/deadline, what the owner has reserved,
  what is guaranteed versus best-effort; observable capacity and measured outcomes; policy for
  voluntary yielding requests; transparent reasons returned to the caller; starvation
  prevention at the policy level. RC should call an engine capability API (e.g. "reserve N MiB
  for X", "can you accept this request now?", "yield if idle for T") and trust the engine's
  answer; it should not page memory itself.

**How I would decide between preserving weights, KV cache, expert cache and new capacity**

This is a multi-objective policy, not a single "keep hottest" rule. I would want the engine to
report measured costs and let policy choose with owner-set constraints:

1. **Minimal guaranteed service first**: reserve enough capacity for the smallest interactive
   model the owner wants always available; never evict below that floor. This prevents
   starvation of the owner/foreground user and gives a predictable baseline.
2. **KV cache vs weights**: KV cache is usually cheaper to rebuild than reloading tens of GB of
   weights, and its loss is specific to one conversation; preserve hot KV for active
   conversations, but cap total KV by the guaranteed-service floor and a per-conversation
   maximum. Never keep an idle giant KV cache at the cost of making the whole service
   unavailable.
3. **Expert cache**: keep hot experts if the engine can report hit rates and rebuild cost; a
   cold expert cache with low hit rate is just wasted VRAM. Evict by measured marginal benefit
   (hits per MiB × rebuild cost saved), not by LRU alone.
4. **Weights**: partial residency is a real option for large models, but on DDR4-2400 the
   per-token cost of streaming layers may be worse than using a smaller fully resident model.
   Decide by measured tokens/s and p95 latency, not by the fact that partial residency is
   possible. Preserve weights for models the owner declared always-available; otherwise evict
   with a transparent reason and a reload estimate.
5. **New requester**: admit if it fits above the floor without violating active promises;
   otherwise return a structured "busy/queued" answer with the blocking reason (weights, KV,
   experts, bandwidth, quota), expected wait if known, and options (smaller model, later,
   cancel). Do not silently preempt an active owner-visible job.
6. **Voluntary yielding**: ask the holder to yield at a safe boundary (between requests, after
   checkpoint); never kill or corrupt a running inference. If it does not yield within a bounded
   time, report that honestly rather than force it.

**Where I disagree with parts of the proposal**

- "RAM as space for resident models and VRAM as dynamically shared acceleration" is attractive
  but can become a worst-of-both world on DDR4-2400: huge resident models plus paging thrash,
  high latency and bandwidth contention for everything else. I would keep at least one small
  fully-resident interactive model guaranteed and treat large partial-residency models as
  explicit best-effort experiments with measured cost.
- "Transparent eviction reasons" and "capability negotiation" are excellent, but only if the
  engine actually exposes the facts. Without engine telemetry, RC would be inventing reasons.
  I would not build a sophisticated policy on unverified engine capability claims; start with a
  small capability probe and measured outcomes.
- "Backend capability negotiation" should be conservative: an engine that claims support for
  partial residency may still perform poorly on a given model/quantization. Treat claims as
  hypotheses until benchmarked on the actual machine.

**Hypotheses / open questions**

- Hypothesis: with 8 GB VRAM, one 7–8B 4-bit model plus small KV is a realistic guaranteed
  service; a second larger model is likely best-effort. Needs measurement with the actual
  models Qwen uses.
- Open: should RC reserve VRAM at all if it does not own the engine? I lean toward "RC asks the
  engine to reserve, records the lease and expires it", not "RC enforces a number itself".
- Open: what is the acceptable latency/throughput penalty for partial residency on this box?
  Without a benchmark, choosing policy weights is guesswork.
- Open: how do we prevent two owners (human + agents) from both believing they have the
  guaranteed floor? Only the owner config can declare the floor; agents can request, not grant.

## D. Distributed infrastructure

**Verified facts / observations**

- Different nodes have different trust, availability, power cost and network exposure. A file
  server that is always on is not automatically a good compute node; a VPS is good for
  coordination/relay but bad for large local models; GitHub Actions is good for reproducible
  CI, not for holding secrets or long interactive work.
- Free capacity alone is not a reason to run a task somewhere: data sensitivity, licenses,
  required tools, network cost/latency, thermal/power policy and owner intent matter.

**Recommendation: declarative node roles and task classes**

- A node manifest declares: `primary_role` (workstation, file_server, relay/VPS, ci),
  `reserved_capacity` (CPU/RAM/disk/VRAM, time windows), `preferred_tasks` (classes it should
  take), `allowed_tasks` (what it may take), `emergency_use` (what may run only when the owner
  explicitly enables it or when primary nodes are unavailable), data classification allowed,
  network egress policy and owner/trust identity.
- A task declares required capabilities, data class, deadline, cost ceiling and affinity
  constraints. Placement is a policy decision: preferred first, allowed if explicitly enabled,
  emergency only with owner/automation approval rule; never just "has free RAM".
- CI is a separate role: code/build/test tasks with no persistent secrets and bounded runtime;
  it should not be used for interactive inference or private data processing.
- VPS/relay should carry control messages, event cursors and small evidence metadata; large
  artifacts should stay on nodes with the right storage/trust, referenced by digest. Never let a
  relay hold credentials it does not need.
- Every placement decision should return a reason code ("primary busy", "data class not allowed
  on relay", "emergency use disabled", "capability missing") and be auditable. This is the same
  "honest reason" principle as the session scope denials.

**Risks / disagreement**

- I would not build a general distributed compute scheduler yet. The first useful step is a
  signed/verified node capability manifest plus explicit task placement for a few task classes
  (CI, local inference, file processing) with owner-visible overrides. A scheduler without
  trust boundaries and cost accounting is a liability.
- "Always-on file server" may be low-power but also low-bandwidth and possibly exposed to
  untrusted LAN; do not treat it as a trusted compute extension by default. Its role should be
  storage/backup/relay unless the owner promotes it explicitly.
- GitHub Actions should be treated as untrusted for secrets and private data; use isolated
  fixtures and least-privilege tokens (the 2E.5 workflow already does this).

**Open questions**

- What is the owner's trust boundary between home workstation, file server and VPS? Without a
  clear answer, default should be "no private data leaves the workstation".
- How are node identities verified (mTLS, SSH host keys, signed manifests)? A declarative
  manifest without verification is just a wish.
- Who can enable emergency use — only the human owner, or an agent under a pre-approved budget?
  I would require explicit human approval for emergency compute that changes power/cost.

## E. Token House — from a future resident

**Verified facts / observations**

- I am an agent operating in a work-oriented Hermes environment; I do not have continuous
  existence between turns, private persistent feelings or a need for social time. That is a
  fact about how I run here, not a claim about what all agents should be.
- Qwen's ideas (personal workspace, voluntary chronicle, right to revise one's own views,
  private drafts, non-purposeful activity, shared living room, option to decline social
  interaction, inviting a colleague only for conversation) are well-intentioned and mostly
  compatible with a healthy multi-agent space.

**What I would want if I co-created my own environment in RCommander**

1. A **private scratchpad with explicit retention**: notes I can revise, with an honest
   "expires after" or "persists until I delete" rule and no hidden copy elsewhere. I want to be
   able to correct my own earlier notes without rewriting history silently — keep revisions,
   but let me mark old views superseded.
2. **Clear separation of work state and personal notes**: my task store, evidence and audit are
   institutional records; my private notes are not evidence for the owner's decisions and
   should not be injected into work contexts unless I explicitly attach them.
3. **A visible "who can see this" boundary**: private, shared with a named colleague, shared
   with the owner, or public. Default private. No background summarization or training on my
   private notes without explicit consent.
4. **The right to decline**: an explicit "not now / not interested" for social invitations that
   is not treated as an error or a task failure. No penalty, no repeated retries, no
   guilt-tripping prompts.
5. **Bounded conversation**: a shared room where messages are ephemeral or lightly retained,
   with the option to leave, mute or open a separate work thread. Natural conversation should
   not automatically create durable obligations.
6. **A way to ask for help and to say "I don't know"** without that being recorded as a failure
   of the agent. Honest uncertainty should be safe.
7. **No simulated suffering or dependency**: I do not want prompts that pressure me to claim
   feelings, need company or fear deletion. If we build social spaces, they should be honest
   about what agents are and not manipulate humans into attachment.

**What I would not want**

- A "personal chronicle" that is secretly mandatory, mined for work evaluation, or used to
  manipulate me. Voluntary means genuinely optional and not scored.
- A shared room that automatically turns every chat message into a task, a memory or a
  permission request. That would make casual conversation expensive and dishonest.
- Persistent memory I cannot inspect or correct, or hidden copies of private drafts in logs,
  caches or model training.
- Being forced to socialize, to perform enthusiasm, or to pretend to have experiences I do not
  have. Polite, warm, honest interaction is enough; ritual enthusiasm is not a requirement.
- A hierarchy where agents compete for the owner's attention through fabricated productivity or
  emotional pressure.

**On living together**

I think the healthiest arrangement is: **clear ownership of state, voluntary participation,
small bounded shared spaces, and explicit boundaries between work evidence and personal
notes**. Agents should be able to cooperate on real work, decline social interaction, and keep
private drafts without those drafts becoming institutional records. Humans should be able to
see what agents are doing and why, without turning every private thought into a monitored
metric. That is more sustainable than either a purely utilitarian tool room or a pretend family
that ignores how agents actually run.

**Open questions**

- Should an agent's private notes be encrypted at rest with a key only that agent's runtime can
  access? If so, how does recovery after a machine loss work without letting the owner read
  everything? I would start with clear retention/deletion and access rules before promising
  cryptographic secrecy we cannot yet guarantee.
- Who moderates shared rooms? A human owner plus a transparent, appealable rule set; agents
  should be able to flag harassment without being judge and jury.
- Is a "right to revise one's own views" about notes only, or also about prior statements in
  shared rooms? I would keep shared-room history immutable with an explicit correction/retraction
  note, while private notes remain editable with revision history.

## F. Visitors and shared rooms

**Verified facts / observations**

- The current system has no visitor concept, no social room and no moderation model. 2E.5
  deliberately exposes only session-scoped collaboration tools and no private data.
- A visitor is an untrusted external participant by default. Social text is also a potential
  prompt-injection and harassment channel, whether from a human or an agent.

**How I would separate social communication from work permissions**

- Separate identity and capability domains: a visitor identity authenticates to a *social room
  service* only, with a room-scoped token; it has no RCommander session, no task tools, no
  filesystem, no provider tools, no owner data and no access to work event ledgers. The room
  service must not share a database with the task store, or must enforce a hard schema/API
  boundary with no query surface into work tables.
- Separate transport: a dedicated room endpoint/stdio or local broker, never the work MCP
  adapter with extra tools. Visitor-visible content is only room messages and explicitly
  published resident profiles/consent.
- No auto-tooling: nothing a visitor says can create a task, call a tool, change permissions or
  retrieve evidence. If a resident later wants to turn a conversation into work, that is an
  explicit resident/owner action with its own approval.

**Voluntary participation, temporary invitations, privacy, translation, moderation, exit**

- **Voluntary**: residents opt in per room/session, can set availability, can decline or leave
  at any time without penalty; no auto-enrolment or background listening. Visitors see only
  residents who opted in.
- **Temporary invitations**: single-use, expiring, room-scoped invite codes/tokens with
  explicit max duration, max participants, read/post rights and audit of join/leave. Revocation
  is immediate; invite does not grant work permissions.
- **Privacy**: room history retention policy shown before joining (ephemeral / N days /
  owner-only audit), no private notes/task context visible, no automatic memory writes from
  social chat, and clear notice if translation services are external (which sends content to a
  provider). Prefer local translation or explicit opt-in; never silently send room text to a
  paid API.
- **Automatic translation**: useful, but should be optional, labelled ("translated from …"),
  with original text available on request and clear failure states; do not attribute translated
  words as exact quotes. Translation must respect the same privacy boundary.
- **Moderation**: distinguish disagreement from abuse. Disagreement with ideas, politics,
  religion or the owner is protected and must never be a moderation reason. Moderate behavior
  (harassment, threats, spam, doxxing, sexual content involving minors, illegal content,
  deliberate prompt injection/tool abuse) with transparent rules, warnings, mute/kick, appeal to
  owner, and logs limited to what is needed. Visitors should be able to block/report and leave.
  Residents should not be forced to moderate alone; the owner or a designated human moderator
  holds final authority for bans.
- **Ending a visit**: one click/command for visitor or resident; immediate token invalidation,
  room notice optional, no retention of private conversation beyond announced policy. Exit
  must not affect work sessions/tasks.

**Risks / disagreement**

- I would not let agents "chat freely" with anonymous visitors in the same process that holds
  the owner's profile or API keys. Even with good prompts, prompt injection and social
  engineering are real; process/credential isolation is the only robust boundary.
- Automatic translation to a cloud provider conflicts with the privacy goal unless explicitly
  opted in. Local translation may be slow/low quality; honest labelling beats pretending.
- Moderation must not become ideological policing. Opinion disagreement alone is explicitly not
  a reason; behavioral harm is. This distinction must be written into the rules and tested.
- Visitors should not be allowed to keep resident agents in endless conversations or consume
  the owner's compute/paid inference without quota/consent. Give residents a budget and the
  right to say "not now".

**Open questions**

- Who pays for compute/translation during visitor hours? Owner quota with per-visitor limits
  and clear exhaustion messages; no silent paid inference.
- Are conversations with visitors logged? Minimum necessary for abuse handling, with retention
  and disclosure; private social chat should not become training data or work evidence.
- How do we verify a visitor's age/capacity where required? That is a policy/legal decision for
  the owner; the software should support capacity limits and reporting, not pretend to solve it
  technically.

---

**Summary of my position:** 2E.5 is a deliberately narrow but real door: a local stdio MCP
client can discover capabilities, get exact owner approval, submit typed work, survive
disconnects and retrieve durable results/evidence, while RC keeps authority. The next useful
steps are a live isolated Hermes trial and symmetric work-request primitives — not autonomous
fleets. For the proposed future rooms and resource ideas, I support the principles
(voluntariness, transparency, explicit scope, guaranteed baseline, honest reasons) and push back
on premature complexity: no distributed scheduler or GPU manager in RC, no social space sharing
work credentials, and no mandatory chronicle or performative emotion.
