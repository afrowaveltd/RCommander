# Shared model library and storage coordination

**LIB.1–LIB.4 · Owner direction · 26 December 2026 · Planned**

Extends Phase 40 and the existing Model Library / Hugging Face storage work
(`Docs/HuggingFaceStorage-2026-12-24.md`). Nothing here changes current storage placement by
default.

## Goals

One logical model library spanning multiple physical storage roots, without duplicating
artifacts or assuming every provider uses the same layout just because it reads GGUF.

Typical owner hardware: a smaller SSD (~240 GB), a large HDD (Seagate ~10 TB), possibly NVMe,
external disks or NAS.

## StorageCoordinator (new headless service, reusing existing probes)

Multiple registered **storage roots** with stable ids. Each root records:

- display name, location, storage type (SSD/HDD/NVMe/network/removable/unknown)
- capacity and available space (existing volume/free-space probes)
- minimum free-space reserve (never fill the system disk)
- performance characteristics (measured read throughput when available; otherwise unknown)
- read/write availability (read-only or currently unavailable roots are reported, not hidden)
- removable status
- ownership/management permissions (owner-managed vs provider-managed)
- preferred purpose (engines, models, shared models, plugins, profiles, benchmarks, cache,
  downloads)

Illustrative logical layout under a root (not mandatory; provider-managed layouts are detected,
not forced):

```
AI/
    Engines/
    Models/
        Shared/
        Ollama/
        Strata/
        LocalMaxxer/
        LlamaCpp/
    Plugins/
    Profiles/
    Benchmarks/
    Cache/
    Downloads/
```

Keep distinguishable: immutable model artifacts, provider-managed files/blobs, runtime caches
(safe to delete), engine-generated mutable data (do not move while a runtime owns it) and
user-generated private models/fine-tunes.

## Sharing and accounting

- A shared artifact may be referenced by several providers when technically supported
  (verified by content identity and layout, not by extension alone).
- Detect existing shared objects, hard links and provider-managed blob stores where possible;
  count recoverable space once. Unknown sharing is reported as unknown, not double-counted.
- Preserve provenance when available: original source/repository, revision, variant,
  quantization, required files, known digests, licence.

## Storage strategies (owner-chosen)

| Strategy | Behaviour |
| --- | --- |
| Move | Relocate after verified copy; save space; no duplicates kept |
| Copy | Keep additional copies (explicitly chosen) |
| Adaptive | Place according to capacity, measured load times, load frequency, scheduled workloads, model size, available RAM and runtime state |
| Manual | Owner picks the root per model/provider |

- Ordinary publicly downloadable models are **not** critical irreplaceable user data; no
  mandatory redundant storage is imposed. Private fine-tunes, custom models and unavailable
  upstream artifacts are marked irreplaceable and never auto-moved.
- Optional pinning per model: always keep on selected SSD, on selected HDD, keep multiple
  copies, allow automatic management, or never move automatically.
- **Automation is disabled until the owner explicitly enables it.** Default behaviour preserves
  existing placement.

When authorized, adaptive placement uses measured facts: a model loaded once every morning and
kept in RAM all day benefits less from SSD placement than a smaller model repeatedly loaded and
unloaded. Predictive preparation is allowed only for scheduled work the owner approved. Avoid
excessive SSD writes and unnecessary tier moves.

## Safe migration

For cross-filesystem moves: copy to a temporary location on the destination → verify bytes and
digest → register the new location in the library → only then remove the source. Never remove a
source before the destination is verified and usable. Respect active workloads and runtime
ownership (an active model is protected; a running engine's files are not moved). Interruption
at any stage must leave either the old or verified new copy usable and the library consistent.

## Acceptance tests required

- Shared model artifact accounting (hard link/shared blob counted once; unknown sharing
  reported unknown).
- Migration interrupted at each stage (copy incomplete, verification failed, registration
  failed before removal, removal failed after registration).
- Insufficient disk space (reserve respected, no partial destination, source intact).
- Unavailable storage root (read-only/offline reported; dependent models shown unavailable, not
  silently relocated).
- Active model protection (runtime-owned files are not moved).
- Default placement unchanged when automation is off; automation only after explicit enable.

Status: design only; no `StorageCoordinator` code exists yet. Reuse `rc-core::drive`,
`rc-core::checksum`, `rc-core::atomic_file`, `rc-runtime::model_library`, and the existing
Hugging Face download/storage services rather than building a second file-copy engine.
