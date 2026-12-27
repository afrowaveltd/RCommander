# Engineering assessment for milestone 2D — contextual Setup Guide assistant

Separate design recommendation requested by milestone 2C.1 §7. This is an assessment only;
milestone 2D was not started and no code or settings were changed for it.

## Goal for an inexperienced user

A completely inexperienced person should be able to describe a problem in ordinary language
(“my local model won't answer”, “the test button is stuck”, “I don't know which provider to
choose”), receive an explanation they can understand, grant only the permissions the
assistant actually needs, see and approve any proposed correction, recover manually if no AI
provider works, and return to their original provider after temporary help.

The user's experience level may change the wording, amount of detail and progressive
disclosure — never the quality of the diagnosis or the protection applied.

## Recommended shape

1. **Reuse the 2C/2C.1 services; add a thin contextual presenter.** The Setup Guide already
   has deterministic headless inspection and diagnosis (`provider_inspection`,
   `provider_diagnostics`, `provider_setup`, `configuration` steps). The 2C passive tools and
   the 2C.1 owner review surface already cover inventory, inspection, diagnosis, Setup Guide
   traversal, resource inspection and typed repair proposals. The 2D assistant should be a
   guided front end over those services in the Setup Guide, not a new diagnostic engine,
   permission system or configuration store.

2. **Two layers: deterministic guide always; AI explanation optional.**
   - Without any AI provider (or with no grants), the Setup Guide must still walk the user
     through the current step, show the existing staged diagnosis, allow manual values and
     the existing Test action. This is the recovery path and must never depend on a model.
   - With an AI provider, the assistant can translate the structured diagnosis into plain
     language, ask a few clarifying questions, choose the relevant Setup Guide chapter and
     prepare typed repair proposals. AI is an explanation and navigation helper, not the
     source of truth: facts always come from the typed services and keep their
     provenance/unknown markers.

3. **Separate identities and least privilege.** The assistant is its own logical agent
   identity (for example a dedicated Setup Guide assistant id or the existing Bootstrap
   agent identity, chosen once and reused—not derived from the model serving it). It gets
   explicit, connection-scoped, expiring grants created from the 2C.1 permission form or a
   guided “allow this helper” step:
   - first offer inventory + inspect + diagnosis + guide traversal for the affected
     connection only;
   - ask for `provider.repair.propose` only when the user wants a proposed fix;
   - never request `provider.active.operation` for a read/explain workflow;
   - show which provider connection and which agent will receive the grant, why it is
     needed, when it expires, and make revocation one click. Do not reuse the ordinary chat
     agent's grants for the assistant unless the owner explicitly grants them; a temporary
     help grant should not silently persist beyond its stated expiry.

4. **Understandable diagnosis and explanation.** Present the first blocker in ordinary
   language, then at most a few independent issues; keep technical codes available under
   Advanced. Show what is known, unknown and unverified rather than guessing a cause. Use
   the existing Setup Guide steps as the source of manual instructions and verification, and
   let the user jump to the exact manual step from any assistant message.

5. **Review before any correction.** Reuse the 2C.1 human review surface and typed proposal
   contract unchanged: the assistant only proposes; the owner sees which agent prepared it,
   affected connection/model, problem, evidence and assumptions, current and proposed values
   (URLs/secret status safely displayed), consequences, reversibility and verification. The
   owner approves/rejects by proposal id, can open manual settings, and can revert an applied
   change; stale, rejected, expired or revoked proposals have no effect. No autonomous
   configuration change and no reconstruction of executable changes from chat text.

6. **Temporary help and returning to the original provider.** A common beginner problem is
   that the broken provider is also the one serving the assistant. The assistant must be
   explicit about which provider serves the conversation and which connection is being
   diagnosed; a working temporary provider may be selected to power explanations, with the
   target connection inspected independently. The user should see a clear “using X
   temporarily to help with Y” notice, and a one-click “return to my original provider”
   action/guide once help ends. Switching the chat default or saving provider changes must
   remain an explicit owner decision through the existing configuration contract; temporary
   help must not silently rewrite the user's default provider. If no provider works, the
   deterministic guide path remains fully available.

7. **Recovery without AI.** Before offering AI help, show the manual path: the Setup Guide
   step for the connection, current status, how to configure it by hand, how to run the
   existing Test/verification, and how to revoke temporary grants. This guarantees that a
   failed model, revoked permission or offline assistant never blocks ordinary setup or
   recovery.

8. **Protection does not vary by experience level.** Simple mode can hide advanced fields
   and reduce jargon, but connection/agent scope, expiry, proposal review, revalidation,
   audit and secret masking remain identical. Advanced users get the same facts with more
   technical detail.

## Acceptance themes to carry into 2D

- A user with zero configured providers can still complete manual setup/recovery with the
  assistant unavailable.
- A temporary AI provider can help diagnose a different target connection; the original
  default provider is restored/returned to only by explicit owner action.
- The assistant requests only the minimum connection-scoped read/diagnosis/guide permission
  it needs; repair proposal permission is separate and optional; active-operation permission
  is never implied.
- The assistant identity is independent of the serving model; switching temporary models
  does not widen its grants, and another agent using the same model gets nothing.
- Every proposed correction is reviewed through the existing typed proposal surface and can
  be rejected or reverted with no hidden effect.
- Explanation level changes presentation only; protection, audit and revalidation are the
  same for all users.

## Suggested small next slice for 2D

Start with a read-only contextual assistant inside the Setup Guide that has its own agent
identity, uses inventory/inspect/diagnosis/guide tools, offers a guided temporary-help
provider switch with explicit return, and links to existing deterministic recovery. Add
proposal preparation after the read-only flow and owner-grant UX are verified; do not add
MCP/ACP or active provider management in that slice.
