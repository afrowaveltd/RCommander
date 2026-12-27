# GPU and memory resource coordination (2026-12-26)

`rc_runtime::resource_coordination` adds a headless, reusable coordinator for
local inference workloads.

## Inventory

`ResourceSnapshot::measure()` reads the machine once (no polling, no process
inspection, no external commands):

- logical CPUs from the standard library,
- total and available physical RAM through `rc_core::hardware::MemoryFacts`
  (`GlobalMemoryStatusEx` on Windows, `/proc/meminfo` on Linux),
- dedicated device memory through `DeviceMemoryFacts` where the platform exposes
  it (Linux `amdgpu` counters). On Windows the DXGI memory-budget API is not wired
  in this slice, so VRAM is reported as **unknown** with its reason, never as zero;
  LocalMaxxer's `probe` supplies the adapter name during engine detection.

System available RAM already includes memory held by engines started outside
RCommander (LocalMaxxer, Strata, Ollama, browsers, games). Where individual GPU
attribution is unavailable the snapshot marks it aggregate-only.

## Reservations and policy

`ResourceCoordinator` records reservations with owner, agent, workload, provider,
engine, model, GPU device, estimated RAM/VRAM, context tokens, timestamps and a
terminal state (`Released`, `Cancelled`, `Recovered`). `admit()` subtracts active
RCommander reservations so concurrent requests cannot rely on the same apparent
free memory; `recheck()` is called immediately before an expensive operation and
detects external pressure that appeared during startup. Since Milestone 2B.1
(2026-12-27) `recheck()` also fails with `ResourceBlock::ReservationMissing`
when the reservation id is unknown, released or terminal; previously it returned
success in that case. Reviewed callers at that revision: only the coordinator's
own tests used it outside the new verification lease. Cancellation, engine crash
and restart recovery all make memory reusable; `recover_after_interruption()`
marks stale active records terminal.

Blocked decisions distinguish insufficient RAM, insufficient VRAM, unknown GPU
telemetry, no dedicated GPU and newly appeared pressure, and carry reversible
actions (wait, reuse loaded model, reduce context, use CPU when supported, review
usage, cancel). The coordinator **never terminates, unloads or reconfigures an
independently owned application**.

Ten deterministic tests cover: two agents sharing one model budget, two
incompatible large models, external allocation appearing during startup, cancelled
pending reservation, engine crash/interrupted load recovery, memory becoming
sufficient, missing telemetry, a machine without a GPU, external workload
pressure, and rechecking a missing/released reservation fails. Milestone 2B.1
also wires the desktop `Model`-owned coordinator into local Test inference and
the Setup Guide overview; see
[Background discovery and resource-aware verification](BackgroundDiscoveryAndResourceVerification-2026-12-27.md).

## CLI overview

`rcommander resources status [--json]` prints the measured/reserved figures and
explicitly says when GPU telemetry is unknown. Since 2B.1 it labels the
reservation scope as process-local (`reservation_scope`, `cross_process_reservations_visible`,
`scope_note` in JSON and a text line), because a fresh CLI process cannot see
another process's reservations without a daemon. Wiring the coordinator into every
model load path (chat, scheduler, benchmarks, model loading) and adding the
resource overview panel/policy presets remain follow-up work; local Test inference
and the Guide overview now share one desktop coordinator, and this is not a claim
that every engine load path already reserves memory through it.
