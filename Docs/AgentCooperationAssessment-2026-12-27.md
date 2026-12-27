# Engineering assessment — preparation for future agent cooperation

Date: 2026-12-27. Milestone 2D.2 (contextual repair proposals). Documentation and assessment
only; none of the future systems below was implemented. Prepared from the implemented 2C–2D.2
mechanisms and from working as an agent inside Hermes.

## Verified implementation facts (2D.2)

- `setup.guide.assistant` is a stable logical agent id; a proposal binding stores the preparing
  logical agent, serving catalogue model, grant id/fingerprint, connection/model identity and
  fingerprints, credential generation, provider definition digest and configuration baseline.
- The runtime holds the only executable representation: `AgentRepairProposal` in
  `AgentProposalRegistry`; models receive only compact proposal ids/summaries and cannot submit a
  configuration patch (unknown fields are rejected as `invalid_arguments`).
- Permission is checked at tool execution and revalidated immediately before publication, review
  and application; review/apply/revert are owner-only app methods, not agent-callable tools.
- `apply_reviewed_proposal` applies the exact stored typed proposal through
  `configuration::propose/apply` and returns an `ApplyReceipt`; `revert_repair` reuses that receipt
  contract and refuses when configuration changed later.
- Audit uses one hash chain with origin `agent:<logical-id>`, operation codes and bounded notes;
  proposal ids include a per-preparation unique suffix so repeated preparation never collides with
  an older binding/terminal state.

## Observations from working inside Hermes

- My own harness separates **acting identity** (this assistant/session), **serving model**
  (metadata), **approval authority** (the human/workspace policy) and **execution** (tools run by
  the harness). RCommander 2D.2 already mirrors the last three; a future generic proposal layer
  should treat requesting agent, preparing agent, serving model, approving human and executing
  runtime as five distinct fields rather than collapsing them into one "author" string.
- Context compression and handoff are facts of agent life: a proposal id plus a compact summary is
  cheap and reliable to carry across turns; a full typed patch is not, and re-deriving a patch from
  prose is dangerous. The design that keeps the typed object in a trusted owner and passes only
  stable references is the right one for any host.
- Tools that can change state work best when the "prepare" step is separable from "apply" and
  when the owner sees exactly what will change, with a machine-checkable stale/invalidation reason
  rather than only prose.

## Recommendations for future milestones (not implemented)

1. **Agent requests another agent's proposal.** Add a typed `request_proposal` handoff record
   carrying requester identity, preparer identity, target object reference, purpose and scope.
   The preparer runs under its own grants; the requester never inherits them. The result is a
   proposal id in the preparer's runtime registry and a short summary; the approving human sees
   both identities. Never let the requesting agent "prepare on behalf of" silently widen scope.
2. **Generic proposal lifecycle.** Extract the parts that are already domain-neutral: stable id
   with fresh preparation suffix, target fingerprint set, baseline revision, credential/
   environment generation, permission/grant scope, state machine
   (Pending/Rejected/Applied{receipt?}/Reverted), revalidation before every transition, bounded
   registry with terminal-first eviction, and receipts with revert preconditions. Configuration,
   files, source code, databases and media can each supply a typed patch/applier adapter and a
   fingerprint provider; the registry/review/audit/ID rules should stay one shared service.
3. **Five distinct roles.** Model them explicitly in the binding: `requesting_agent_id`,
   `preparing_agent_id`, `serving_model_id`, `approved_by` (human/owner policy decision) and
   `executed_by` (runtime service + version). Audit and UI should show them separately; only the
   `preparing_agent_id` plus grant governs preparation, and only an owner decision transitions a
   proposal to Applied.
4. **What survives compression/handoff/restart.** Survive: proposal id, typed proposal hash or
   canonical digest, target fingerprint, baseline revision, grant id, state and receipt reference,
   plus a short human summary and the invalidation reason if refused. Do not carry credentials,
   raw secrets, whole configuration structures or model-authored patches in summaries. After an
   application restart, treat process-local registry entries as gone: refuse with an honest
   "no longer available" reason and require fresh preparation unless a future durable store keeps
   the exact typed object behind the same revalidation rules.
5. **Workplace representation.** A proposal should be a first-class card/thread item with the same
   progressive disclosure as the 2D.2 card: basic problem → proposed change → owner actions;
   expandable technical details and binding; visible state badge shared by every surface; link to
   the affected object/chapter; audit trail; and explicit stale/unknown states. Multiple
   alternatives should appear as a small set with one recommended and explicit mutual
   invalidation, never as auto-applied batches.
6. **Discovering a successful procedure from a SQL catalogue.** Store procedures as typed,
   versioned recipes with preconditions/fingerprints, tool names and parameter schemas, not free
   prose. Retrieval should use deterministic filters (problem code, provider kind, version,
   observed stage failure) plus a bounded ranked search; the agent may propose applying a recipe
   only through the same typed proposal service. Record success only from an actual receipt plus
   explicit verification result, never from an acknowledgement.
7. **Correcting/superseding/retiring a procedure.** Give procedures stable ids and immutable
   versions; a correction creates a new version with a reason and evidence link; supersession
   points old → new; retirement marks a version unavailable without deleting its audit history.
   If a procedure fails verification or revalidation, automatically lower its ranking/flag it for
   review; never silently rewrite a previously reviewed procedure. Reuse the proposal lifecycle
   (prepare/approve/retire) for catalogue changes owned by humans.
8. **What would make my work easier if RCommander hosted me.** Deterministic, bounded tool
   envelopes with stable machine codes and explicit unknowns (already present); a compact source
   map/index service instead of rereading large files; durable evidence/checkpoint artifacts that
   outlive the context window; explicit handoff records with next action and pending checks;
   clear separation between "prepare" and "apply" with owner-review cards; cancellation and
   revalidation semantics I can rely on; and consistent audit/status endpoints that let me verify
   an effect instead of inferring it from a successful tool response.

## Boundary

These are architectural recommendations only. Milestone 2D.2 deliberately stopped at contextual
typed repair proposals; autonomous configuration changes, durable task/proposal persistence,
Workplace UI, SQL knowledge storage, MCP/ACP interoperability, executable plugins, media
generation and unrelated refactors were not started.
