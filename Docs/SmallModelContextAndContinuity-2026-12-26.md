# Small-model context capacity and long-running continuity (2026-12-26)

## Priority 4 — small local model context capacity

### Investigation findings
- Ollama `/api/tags` (used by `rc_llm::OllamaProvider::list_models`) does not report a
  context window; `parse_models` truthfully stores `context_tokens: None`.
- `/api/show` reports the architecture ceiling (`<arch>.context_length`), which is a
  maximum, not the effective window. `/api/ps` reports the actually loaded local
  context (`context_length`), read by `loaded_local_context`.
- The explicit capability check (`generation_capabilities`) therefore records
  `architecture_context` and `effective_context` in `ModelProfile.probed`.
- **Found defect:** `ModelProfile::reported_context_tokens()` /
  `effective_context_tokens()` ignored `probed.effective_context`. The chat context
  indicator and room indicators query those methods, so a local model whose window was
  already measured could still display “unknown capacity”.
- **Fixed:** a probed effective window is now included in reported capacity with the
  same min() precedence as other provider-reported values; the architecture ceiling
  alone is never treated as the effective window. Source classification checks
  `reported_context_tokens()` so a probed window is labelled ProviderReported rather
  than Unknown.
- Local models installed in the host Ollama store at investigation time were 8B–117B
  (no tiny model available); pulling/downloading a model was not done without owner
  approval. Scenario E was therefore not run against a live tiny model. Unit tests
  cover the capacity evidence and unknown-vs-known behavior.

### Tests
- `rc-core::model_catalog::tests::a_probed_effective_window_counts_but_architecture_ceiling_alone_stays_unknown`
  (12 model_catalog tests pass).
- `rcommander::model::context_indicator::tests::local_model_uses_a_probed_effective_window_instead_of_unknown`
  and `architecture_ceiling_alone_does_not_invent_an_effective_window` (7 indicator tests pass).
- Existing unknown-capacity test remains: unknown is reported as unknown, never
  insufficient.

## Priority 6 — verified findings, hypotheses, constraints and self-assessment

- Provider protocol prompt now asks the agent to write durable marker lines in updated
  working context: `VERIFIED:`, `HYPOTHESIS:`, `CONSTRAINT:`, `SELF_ASSESSMENT:`,
  `SELF_ASSESSMENT_UNFINISHED:`, `SELF_ASSESSMENT_UNCERTAIN:` and
  `SELF_ASSESSMENT_RISK:`.
- `ContextRegenerationService::build_input` parses those markers, merges them with the
  previous handoff fields (deduplicated) and keeps hypotheses strictly separate from
  established findings; a hypothesis can never be promoted into findings by renewal.
- `Handoff`/`RegenerationInput` carry `verified_findings`, `unverified_hypotheses`,
  `active_constraints` and structured `SelfAssessment { summary, unfinished,
  uncertainties, risks }`. `render_handoff` emits dedicated sections, labels hypotheses
  as unconfirmed data and renders an honest self-assessment review; `verify_handoff`
  rejects a handoff that loses any of these sections, their distinction or the
  self-assessment summary.
- Scheduler `automatic_context_regeneration_preserves_assignment_and_original_history`
  still passes with the larger handoff; repeated regeneration test now asserts all
  fields survive a second renewal and the hypothesis never becomes a finding.

## Priority 5 status (investigated, no new code this slice)

The live chat already has provider reasoning collapsed by default and separately
hideable (`ai.chat.reasoning.show/hide`, `ui/chat_window.rs::reasoning`), long answers
render as Markdown with copy buttons, and workload steps use collapsing headers in
`workload_view.rs`/`agent_panel.rs`. The verified-finding vs hypothesis distinction is
now explicit in regeneration handoffs (above). No additional UI change was made in
this slice.

## Honest gaps
- Scenario E was not exercised with a live tiny local model because none is installed;
  no large download was started without approval.
- Probe evidence is only recorded by the explicit capability check; automatic chat
  preparation still relies on the runtime’s own measurement for request allocation.
