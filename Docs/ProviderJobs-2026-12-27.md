# Milestone 2B.1 — Background discovery and resource-aware verification

27 December 2026 · Implementation brief, pending verification. Continue from
[2B](DynamicProviderSetupGuide-2026-12-26.md) and [resource coordination](ResourceCoordination-2026-12-26.md).
This is one desktop slice before agent-facing provider tools. Keep the existing headless
services usable. The follow-ups at the end are outside this assignment.

**User outcome.** While a slow provider lists models I can keep working in the file panels.
If another job occupies my GPU, Test inference explains the conflict. I can wait, defer or
cancel. The selected test runs at most once after capacity returns, provided it still has
permission and still targets the same model. No model is paid to check whether it may start.

## Start with failing tests

The following observations refer to [RC 4b17fe22](https://github.com/afrowaveltd/RCommander/tree/4b17fe22ea7125969e73703e87e8e33dd4a3a817).
Recheck them on the current branch. Treat untested races as hypotheses.

- [Discovery](../crates/rcommander/src/model/routing.rs#L384-L469) lists models, updates
  observations and writes evidence. Moving the entire method to a worker could publish stale
  changes. Separate bounded collection from validated application.
- [Verification](../crates/rcommander/src/model/provider_verification_job.rs#L549-L679)
  already has a worker, fingerprints, cancellation and a temporary evidence path derived
  from the connection ID. Exercise cancel followed by immediate retry on the same connection.
  [WizardTask](../crates/rcommander/src/model/ai_wizard.rs#L60-L100) signals cancellation.
  A worker may still be unwinding when the UI drops its receiver.
- [Guide inventory](../crates/rcommander/src/model/setup_guide.rs#L704-L712) constructs a fresh
  coordinator. It cannot see another instance's reservations. In the reviewed
  [resource service](../crates/rc-runtime/src/resource_coordination.rs#L254-L324), rechecking
  an absent or inactive reservation returns success. Prevent dispatch on a stale claim even
  if that helper currently returns success. Review existing callers before changing semantics.

## A. Model discovery

1. Trace direct and indirect calls from Setup Guide (including LocalMaxxer), Providers,
   Model Library and workload repair. Move interactive listing on these paths off the UI
   thread. Inventory Options draft and post-install/remove callers separately. Preserve their
   transaction boundaries. Report any remaining synchronous paths by name.
2. Share orchestration with verification where practical. Capture a bounded request and its
   intended destination, attempt ID, relevant configuration revision and binding fingerprint.
   Use the existing adapter, authorization and egress path. No speculative execution on
   opening, searching or rendering. Keep manual/static models usable without discovery.
3. Return observations to the owner thread. Revalidate before publishing **any** model,
   health, evidence, selection or settings change. Merge into the current target only. Never
   replace the whole live catalogue with an old snapshot or publish an abandoned Options draft.
   Preserve custom prices, quotas, routes, enabled flags and unrelated edits. A failed list
   cannot erase the catalogue. Preserve the existing policy for newly discovered models.
4. Distinguish cancellation requested, stopped, failed, timed out and stale. Use per-attempt
   scratch data or in-memory results. An old worker must never write or remove a new attempt's
   evidence. Keep side effects already incurred in the ledger even when a result is discarded.

## B. Resource decisions for Test inference

1. Use one owned coordinator for participating operations and the desktop Guide overview.
   Expose actual live reservations and their scope. Preserve the existing chat and verification
   guards. A standalone CLI process cannot infer another process's reservations from an empty
   local coordinator. Label that boundary honestly. No new system daemon is required.
2. Separate metadata checks, local inference and cloud inference using the effective model
   route. Loopback can forward to the cloud. Never infer free or local execution from the URL.
   Keep permissions, quota, ledger, dispatcher, bounded generation and transport controls.
   Do not automatically switch model, provider, privacy boundary or payment method.
3. For local generation, measure resources, identify the shared device/group and estimate
   incremental RAM, VRAM and context costs with provenance. Unknown demand or telemetry must
   stay explicit. Do not silently substitute zero. Offer actionable choices when fit cannot
   be confirmed, including a supported CPU path or manual retry where appropriate.
4. **Wait** keeps a cancellable intent with a bounded queue deadline and wakes on relevant
   changes. **Defer** leaves the test ready for an explicit later retry without automatic
   dispatch. **Cancel** invalidates the attempt. A waiting intent holds no inference slot,
   scarce memory reservation or running generation timeout. Keep the UI responsive. If a
   source cannot signal a change, use bounded deterministic rechecks with backoff.
5. On wake, verify the target, revision, current authorization, budget, cancellation and
   busy state again. Admit once and recheck fresh pressure immediately before dispatch.
   Serialize the start decision against cancellation. An expired, released, unknown or
   superseded claim cannot start work. Enforce the existing 1–64 output token bound.
6. Clean up once on every terminal path, including denial, timeout, panic and shutdown.
   Do not advertise capacity as free solely because the UI stopped watching. Retain the
   running claim until shutdown is confirmed or reconcile uncertain effects and remeasure.
   Never kill or unload an external engine. No automatic replay after a restart.

## Acceptance matrix

| Fixture | Observable pass condition |
| --- | --- |
| Slow listing behind a test barrier | A file-panel action works before the listing is released. Duplicate clicks produce one call. Passive navigation produces none. |
| Two instances, one definition | Change an endpoint or credential binding mid-list. Only the valid target can merge results. An unrelated edit survives. |
| Partial or failed listing | Existing models and owner choices survive. A manual model still works after unsupported discovery. |
| Cancel A, run B, finish A last | Same connection and model. Only B's observations survive. A cannot erase B's scratch data, accounting or reservation. |
| Busy device, then available | The Guide sees a competing reservation. Zero inference calls while blocked, one after release despite duplicate wake events. |
| Defer, cancel, expiry, revoked grant or changed target | Freeing capacity later causes zero dispatches for the old intent. |
| Pressure appears between admission and dispatch | Test cannot start. A missing or released reservation also fails. Report unknown GPU telemetry separately. |
| Exit paths and routing | No leaked reservation after verified termination. No double settlement. Cloud via local proxy keeps cloud policy. No fallback or external process termination. |

Use controlled clocks and deterministic barriers. Preserve EN/CS/AR in both locale trees and
RTL navigation. Run focused tests, existing workspace gates, release CLI smoke and CI on the
actual pushed SHA. Keep all profiles, credentials, temporary files and fixture services isolated.
Record commands, results, skips and any remaining gaps. No live engines, model downloads,
paid inference, release tag or publication are requested for this assignment.

## Follow-ups recorded separately

- Finish Guide-inline connection/model creation, persist observed Strata surface with binding
  invalidation, and show measured active context only for the matching live session. Preserve
  CLI compatibility when considering diagnosis command names.
- Extend shared admission to chat, scheduler, benchmarks and model loading. Distinguish
  physical residency, active requests and logical agent tasks. See the [plan](../ImplementationPlan.md)
  for optional local model limits and retention.
- Reuse [P2 durable waits](P2ProcessIdentityAndWaitRecovery-2026-12-23.md) for cross-session
  tasks. Exercise [Hermes collaboration](HermesInteroperability-2026-12-27.md) independently.
  Agent-facing tools, automatic repair, executable plugins, storage movement and cleanup remain
  separate work. This slice must not silently enable any of them.
