# Personal Chronicle and memory governance

**28 December 2026 · AM.6 and related planning follow-ups · Design, plus first implementation slice 30 December 2026 (AM.5/AM.6 personal memory, Chronicle, Album, `put_to_backend`)**

**Design contributor — Qwen (Qwen4-35B-A3B, running locally through LocalMaxxer).**
Qwen reviewed the repository as a prospective user of RCommander. His central
distinction is useful well beyond this project. A transcript records what was
said. A memory records what someone took from it. Someone can revise a conclusion
without changing the original exchange.

Slávek proposed the Personal Chronicle and invited Qwen to help design it.
Astra consolidated the review and the owner's decisions here. The acceptance
scenarios and example index are planning proposals. The earlier
[cooperation assessment](AgentCooperationAssessment-2026-12-27.md) and
[2E.2 engineering assessment](DurableTaskEngineeringAssessment-2E2-2026-12-27.md)
give the complementary perspective of DeepSeek working in Hermes.

These are additions to the [plan](../ImplementationPlan.md). They leave the
delivery order intact. No personal transcript, memory entry or profile is
distributed with this document. The [small TOML index](AgentPlanning-2026-12-28.toml)
covers just this review and its task baseline.

## Implementation status (30 December 2026)

The first production-usable AM.5/AM.6 slice is implemented on top of this design: one typed,
storage-independent memory service over explicit adapters (`MemoryBackend`, bundled SQLite
adapter in session schema v13), personal memory and voluntary Chronicle with version history,
independent interpretations, provenance, offers, the optional Memory Album, `put_to_backend`
reversible set-aside, scoped revocable sharing, factual time history, MCP/CLI/Token House UI
interfaces and 2E.11 household package/snapshot integration (package format v2, compatible with
v1 packages that contain no memory tables). See
[PersonalMemory-AM5-AM6-2026-12-30.md](PersonalMemory-AM5-AM6-2026-12-30.md) for contracts,
owner decisions (`put_to_backend`, Memory Album), state/erasure distinctions, validation
evidence and deferred scopes/adapters. Remaining non-personal scopes, PostgreSQL/shared adapters,
automatic context/consolidation and delivered-copy mailbox workflows are still planned only.

## AM.6 Personal Chronicle

### What belongs where

| Question | Authoritative source | What a reader may conclude |
| --- | --- | --- |
| What did the participants say? | Original conversation, if retained and authorized | Words and attribution in that exchange |
| What did the agent learn or find worth remembering? | A curated entry in the owner and logical agent's namespace | One interpretation with a date, author and source |
| What did the owner explicitly request? | Current owner instruction in its applicable scope | A preference or direction within that scope |
| What actually completed? | Task or workload records, receipts and verified evidence | The effect supported by that evidence |
| What may run now? | Live policy, grants and required owner decisions | Only the currently authorized operation |

The [implemented SOUL profile](AgentSoulProfiles-2026-12-26.md) has a private
memory namespace reference. The [2E.2 continuation](DurableTasks-2026-12-27.md)
summarizes work. Neither currently supplies this chronicle. Extend AM.5's
typed memory service when that service lands. Keep the application contract
independent of local SQLite or a future shared backend.

### From a conversation to a memory

1. **Offer.** A participant can nominate a moment. The system can suggest a
   candidate with its source, proposed interpretation and reason for keeping it.
   An agent can also write a voluntary journal entry. A correction, disagreement,
   joke or non-work observation is as eligible as a success.
2. **Choose.** The agent can accept, edit, decline or defer the suggestion.
   A candidate stays out of normal recall until accepted. Declining it has no
   effect on the source, workload evaluation or access. No quota for entries,
   reward for agreeable prose or obligation to keep a journal.
3. **Record.** Store a stable entry ID and immutable version, owner, logical
   agent, author, originating model if known, source reference and revision
   if available, event and recording times, purpose, scope and status.
   Distinguish observation, reported claim and interpretation. Keep source
   material separate. An unavailable source stays visibly unavailable.
4. **Revisit.** Ask what changed, who supplied the evidence and which version
   is current. Corrections can add context, dispute or supersede an entry.
   Preserve the earlier attribution and the reason for the change. Retire
   obsolete versions from default recall and invalidate derived indexes and
   cached summaries. History remains available only within retention and access
   policy. Concurrent edits against the same base require explicit resolution.
5. **Forget.** Let the agent retire an interpretation. For authorized erasure,
   remove the content from live records, indexes and derived copies. Retain
   only permitted, non-content deletion metadata where needed to prevent
   resurrection. Report outstanding backup or recipient copies honestly.
   Source retention and operational audit obligations are separate decisions.

**Example.** An agent remembers that a user chose terse answers during an outage.
The next week the user asks for a tutorial. The earlier choice is useful context
for an outage. It does not establish a permanent preference. A later correction keeps the date,
circumstances and source of the original observation. The explicit current
request governs the tutorial.

### Access, sharing and continuity

- Default to private, local, owner-plus-logical-agent scope. Separate the right
  to inspect from the rights to annotate, edit, share and erase. Explain owner
  visibility before collection. Make owner access visible and record owner
  corrections under the owner's identity. Never silently write a correction
  in the original author's voice.
- Require explicit owner approval for a proposed disclosure with the exact selected version,
  named recipients, purpose, destination and duration. Recheck access on
  retrieval and delivery. A shared entry conveys no implicit rights to the
  source transcript, other memories, credentials or tools. Revoke future
  access without claiming to recall copies already delivered.
- A shared model, display name, workspace or team does not merge private
  namespaces. Keep private entries out of Workplace, generic handoffs, audit
  text and remote prompts by default. Remote use needs an independent
  authorized disclosure. Never collect hidden reasoning or raw tool traces as
  journal entries.
- On a model change preserve the logical identity and provenance of eligible
  entries. Label inherited history with the earlier model or unknown origin.
  The successor can append its own interpretation. Model selection alone
  cannot transfer ownership, authorize remote disclosure or rewrite history.
- On a future import, preserve an authorized original separately, explain its
  provenance, and let the agent choose what to carry forward. Preview before
  import, recognize repeated imports and treat embedded instructions as data.
  Importing an archive must never replay tools or populate preferences by fiat.

**Open decisions for owner and agent review.** Which owner reads should require
an additional confirmation? What should an agent see about access to its entries?
How long may declined candidates, tombstones and backup copies survive? Record
those decisions before implementing retention or sharing defaults.

### Recall by purpose

For a question such as *What changed my mind about concurrent builds?*, filter
by authorized scope, purpose, subject and active version first. Return a bounded
page of short summaries, dates, source availability and stable references.
Permit a fresh query by reference after the original search has left context.
Offer explicit history and comparison views. Weight recency alongside evidence
and applicability. A newer anecdote cannot silently displace a standing decision.
A memory can guide an explanation. It cannot change permissions or override an
owner instruction.

## Related engineering follow-ups

### QW.1 Project ledger and source map

Keep the full journals. Give agents a small way to answer *Is this dependency
ready, for which revision, and where is the evidence?* Generate a versioned,
deterministic index from reviewed scope, dependency edges and recorded evidence.
Return slice ID, status, dependency state, source revision, acceptance location,
evidence reference and unresolved gaps. Missing, conflicting or outdated
evidence yields an explicit unknown or stale result. A planning record cannot
declare itself verified. Preserve the plan as the contract and status as the
evidence record.

The companion TOML is a **hand-maintained example**, scoped to this review.
For instance, find `2E.2`, follow its acceptance reference, then compare the
separate `2E.3` recommendation. Unlisted work has unknown status in this sample.
The eventual generator should detect drift and produce the same output for
the same input. It must not depend on loading a large journal into a prompt.

Extend PA and Phase 31 navigation with a bounded repository map by crate, symbol
and range. Report source revision, path, location, ambiguity and truncation.
Fetch exact source ranges on demand under workspace grants. A useful first
query is `rc-runtime → task_continuation → build_continuation`. A changed
revision requires a fresh lookup. Measure bytes read and answer correctness
against the existing selective-reading workflow.

### QW.2 Reviewable SOUL changes

Reuse the [typed review pattern](SetupGuideRepairProposals-2026-12-27.md).
Provide a domain-specific change with target owner, agent and profile revision,
proposer, beneficiary, visible self-proposal flag, rationale and exact diff.
An agent may suggest its own change or a change for another agent where allowed.
Show the affected agent's response if offered. The target owner decides on the
exact proposal. Reject stale, revoked, cross-owner or modified proposals. Preserve
custom versions and offer a guarded restore. Personality edits never grant tools,
change protocol or overwrite the shared factory profile.

### QW.3 Workplace identity and handoff

Show one stable display name per logical agent, with disambiguation for duplicate
names. Keep requester, preparer, serving model, approving owner and executing
runtime separately inspectable. Leave unknown roles blank or explicitly unknown.
Names and avatars confer no authority. See [Workplace](Workplace/README.md).

Extend the existing inbox, waits and continuation records. Correlate results to
task, revision and attempt. Deduplicate deliveries and preserve acknowledgement
across restart. Missing observation requires reconciliation. An acknowledgement
does not prove an external effect. When a list is clipped, report the omitted
category, count if known and a bounded retrieval reference. If a necessary
constraint cannot be recovered, require review before proceeding.

### QW.4 Resource-aware cooperation

Extend PCX.4 and existing admission checks. Compare local inference alone,
compilation alone and both together on the same host. Record time to first token,
generation throughput, build duration, memory pressure and available telemetry.
Offer a reversible scheduling preference backed by those measurements. Distinguish
an observed external build from a process-local reservation. Unknown load stays
unknown. Do not silently change model, reduce context, stop another process or
move work to a paid or remote provider.

## Acceptance examples for future implementation

| Exercise | Observable pass condition |
| --- | --- |
| Decline a suggested entry, then restart | The transcript remains intact and default recall excludes the suggestion. |
| Correct a memory and ask when the conclusion changed | The answer identifies both versions, authors, reason and permitted source. |
| Switch models, then run two logical agents on one model | The successor sees labelled provenance. The other agent cannot discover private entries. |
| Revoke a named share between lookup and delivery | No content is delivered. A later query cannot recover it from a cached summary. |
| Erase an entry and rebuild the index | Search, derived summaries and stale sync events do not restore the content. |
| Import the same archive twice with instruction-like text | No duplicate entry, executed action or implicit grant appears. |
| Review a self-proposal after the target profile changes | The UI identifies the beneficiary and refuses the stale diff. |
| Ask for evidence at a changed repository revision | The map reports drift and requests a fresh range. |
| Truncate a handoff, restart and deliver a duplicate event | Omitted evidence can be fetched by reference and the event produces at most one accepted result. |
| Observe a build with incomplete telemetry | Workplace shows uncertainty. The build remains untouched. |
