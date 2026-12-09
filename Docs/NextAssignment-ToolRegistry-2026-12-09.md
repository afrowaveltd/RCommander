# Next development assignment: unified tool registry and multimodal toolkit

This assignment is for the session AFTER the current DeepSeek PA.3a /
document / Craft assignment reaches a coherent verified stopping point.
Do not interrupt or overwrite its work.

Read Docs/ToolRegistry-TaskScopes-Media-2026-12-09.md in this branch and
reconcile it against AGENTS.md, ImplementationPlan.md, ImplementationStatus.md
and the latest DevelopmentHandoff.md. The specification is an additive design
proposal based on 7035f1f; newer implementation takes precedence where verified.
Read the current tree rather than assuming old paths are unchanged.

1. Inspect local status, branch/worktrees, remote history and pending PRs.
   Preserve the current agent's commits and dirty files. Use separate worktree
   if another agent is active. Integrate these two docs only after review.
   Map the spec to existing phases 16, 18, 25, 27, 40, 42; update the plan
   without duplicating systems. Finish any critical unfinished PA.3a or
   document stabilization from the handoff first.
2. Inventory native, plugin and MCP tools and existing effect/authorization
   paths. Produce a grounded capability-to-implementation map, noting gaps.
   Implement TR.1 compact semantic search/describe/binding using the existing
   registry. Measure search/context overhead; no mandatory SQLite or embeddings.
3. Implement TR.2 as a narrow vertical: bounded file search/read/diff and
   targeted revision-checked patch; task-scoped grant through the existing
   policy/broker. A clear local read task needs no redundant confirmation;
   a requested multi-file write task needs one bounded approval at most
   unless scope/effects change. Explicit denies and explicit always-ask
   remain authoritative. Do not auto-trust unknown MCP tools. Execution,
   network, installation, publication and privilege remain separate effects.
   Test canonical roots, stale revisions, nested calls, denial/revocation,
   race windows and audit. Avoid unrestricted shell or a new security engine.
4. Implement TR.3 capability gap resolution and installation offers through
   existing Phase 40/27/Craft mechanisms. Reuse any work the current agent
   completed. Verify actual live schemas and nested effects; no fabricated
   installer or automatic installation. Decline must preserve useful fallback.
5. TR.4: add native image/audio/video basics and local structured graphics
   creation (SVG icon and verified rendered PNG are a useful first scenario).
   Reuse preview/media services. Use typed artifact references rather than
   bulk binary context; bounded processing, source provenance and cancellation.
6. TR.5: progressively add verified optional perceptual/generative engines,
   including audio transcription/TTS and image/video creation where real
   capabilities exist. A text model can orchestrate; it cannot claim to see
   or hear without the necessary evidence. No mandatory GPU/cloud/account.
   Actual media outputs and previews must be verified, not described as done
   on a model's assertion. Keep all paid/live/external install work opt-in.
7. For each slice: regression first, smallest coherent change, relevant
   tests, resource measurements, documentation, focused commit. Prefer a
   finished developer-tool vertical over many partially wired categories.
   Run existing fmt/Clippy/workspace/all-target/localization/Linux/Windows
   gates as supported. Report exact commands and counts, failures/ignores,
   native vs cross-build vs mock/live evidence. Keep EN/CS/AR consistent.
8. Update status and handoff, push verified commits to agreed development
   branch, no main merge/release without owner approval. If session budget
   is low, complete the current coherent slice, commit and leave exact
   next actions. Do not destroy or clean other agents' work.

Reference acceptance: one local analysis with zero unnecessary prompts;
one approved multi-file patch/build/test workflow with no repeated prompts
inside scope; one missing app offer with decline/fallback; one real icon
artifact and bounded audio/video inspection. Resource target: old CPU-only
i5/16 GiB and small model, no network after installation; actual hardware
test only where available. Prioritize reliability and minimal resource use.
