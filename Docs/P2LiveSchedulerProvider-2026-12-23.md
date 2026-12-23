# P2 live scheduler provider adapter (2026-12-23)

## Implemented

`rc_runtime::agent_provider::DispatchSchedulerProvider` connects the headless
`AgentScheduler` to the existing application dispatch path instead of a parallel
provider/ledger path:

* Resolves the logical binding through the existing `ModelCatalog` and verifies that the
  binding's provider label matches the catalogue provider kind.
* Builds a normal `DispatchRequest` for the configured task route (`chat` by default),
  text capability, prompt-token estimate, output limit, optional temperature/thinking
  settings, and the caller's explicit remote-use policy (`allow_remote`, default false).
* Uses `Dispatcher::admit` → `Backend::chat` (same `LlmBackend`/transport as chat) →
  `Dispatcher::settle`, so catalogue capabilities, quota reservation/charging, receipts,
  and refusal outcomes come from the existing safety mechanisms. The quota lock is held
  only for admission and settlement, never across the provider call.
* A refused remote request never reaches the backend and leaves the quota ledger
  unchanged. Missing bindings, provider mismatches, context-budget overflow and required
  tools fail before dispatch.
* Real model output is a strict JSON scheduler protocol (`complete`, `fail`, `wait`,
  `wait_all`) with explicit updated context, typed wait kinds, results, and wait targets.
  Invalid protocol output becomes a typed `Fail("provider_protocol_invalid")` preserving
  the previous context; charged tokens are taken from the settlement receipt (or provider
  usage if receipt is absent).
* Task context is delimited as untrusted data in the prompt; protocol instructions are
  the only instructions. Context is checkpointed per task by the scheduler, and resumed
  tasks receive their exact own context.

## Verified tests (`agent_provider`, 5/0 local)

1. `scheduler_resumes_through_production_provider_with_charged_ledger_and_isolated_context`
   — Scheduler + real `DispatchSchedulerProvider` + scripted backend: A waits on CI via
   dispatcher, B completes, CI event wakes A with only A's context, quota ledger charged
   15 tokens across three steps.
2. `production_adapter_uses_dispatcher_admission_quota_and_receipts` — one local
   dispatch, receipt tokens charged, remaining quota reduced.
3. `remote_binding_is_refused_before_backend_when_not_authorized` — remote catalogue
   model refused without backend call or quota change; explicit `allow_remote` permits it.
4. `protocol_wait_and_invalid_answers_are_typed_without_losing_context` — typed wait and
   protocol-error fallback with preserved context/tokens.
5. `binding_mismatch_context_budget_and_tool_requirement_fail_before_dispatch` — all
   pre-dispatch guards refuse without a backend call.

## Clearly remaining (not claimed complete)

* Wiring the adapter into the GUI/chat session store and room model (task-to-conversation
  binding, live owner/project/workspace resolution, automatic resume workflow steps
  1–10 and change-of-task/source/permission staleness checks).
* Provider handover/model-unavailable policy, streaming/cancellation plumbing through
  `SchedulerProvider`, tool-requiring tasks, and tool/receipt execution policy.
* Task board UI for scheduler tasks, agent inbox shared request service and UI,
  WaitForGitHubWorkflow/mock GitHub polling, file-change event backend, quota/resource
  wait probes, conditional wake policies, multi-document original selection, remaining
  CHAT.3b closure matrix, P4 pinned context.
* The adapter uses the existing non-streaming `Backend::chat` dispatch step; streaming
  phase telemetry/cancellation still applies to chat's normal path, not yet to scheduler
  steps.
