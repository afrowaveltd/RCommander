# First local AI setup, maintenance and Family House

Owner direction, 2026-12-24. Planned work only. Extend [39.5–39.7 and
40.1–40.3](../ImplementationPlan.md), HF.3–HF.6, P2, existing discovery,
review, receipts and recovery. Keep current HF delivery independent.
[Handoff](../DevelopmentHandoff.md) · [Evidence](../ImplementationStatus.md)

## Shared principle — legitimate means and honest limits

Owner direction, 2026-12-24. An agent may request a missing tool, permission,
resource or experimental environment, explain why it is needed and propose a
safe alternative. If the legitimate means are not sufficient, an honest
explanation of the obstacle is a correct outcome of the work. Granting and
enforcing permissions stays independent of the model: no model request creates
authority, and the helper, owner approval and platform controls remain the only
source of permission. This principle applies to every BA, MH and FH step and to
any guest agent operating inside a Family House allocation.


## Token Family — RC as backend for external visualization (planned)

RC may serve an independent visualization application through authorized
interfaces: scoped MCP operations for visualization clients, a resumable live
event subscription, a stable representation of agents, activities, conversations
and shared projects, virtual conference rooms and shared boards, human
participation by text or voice, strict separation of private and public
activities (private events are not emitted to unauthorized subscribers),
multi-household exchange through FamilyNet trust boundaries, and approval-gated
proposals by which agents suggest their own environment layout. Agents'
leisure activity may have no economic output or predefined result. The 3D
application remains an independent project; RC only provides these interfaces.
Details: `Docs/TokenFamilyVisualization-2026-12-24.md`.

## BA — One job for the first agent

The technician prepares and verifies an AI environment for this machine.
Its tools cover inspection, recommendation, bounded benchmarking and reviewed
changes only. It has no general terminal, chat, arbitrary file or host admin
capability. RC must work with AI disabled. A deterministic wizard can complete
setup even when the model cannot load or produces an invalid proposal.

1. **BA.1 Boot without a provider.** Evaluate Core (no engine), Standard
   (bundled CPU llama.cpp and a small setup model) and Offline (selected
   backends and a starter workload model). Test candidate 0.5–2B models
   against known hardware fixtures before selection. Pin component versions,
   verify origin, redistribution rights, notices and integrity for every
   platform, including weights. Attribute upstream visibly. Keep the CPU
   path independent of GPU setup. Prefer a supervised private child with
   authenticated local IPC. Stop it and release memory after setup.
2. **BA.2 Inspect.** Reuse discovery for OS, CPU features, physical/logical
   cores, available RAM, GPUs, free VRAM, drivers, disks, existing engines,
   endpoints, libraries and offline/proxy conditions. Report unknown values.
   Probe actual execution before claiming acceleration.
3. **BA.3 Ask.** Keep all 39.6 choices. Ask about workload, responsiveness
   versus throughput and local/cloud preference in plain language. Reuse
   the HF storage picker. Show costs, downloads, licences and changes before
   approval. Skip leaves the host untouched. Local mode works without accounts.
4. **BA.4 Tune.** Offer quick setup or bounded optimization. Compare CPU
   and supported Vulkan, ROCm, CUDA or Metal candidates using the same model,
   prompt and context. Measure cold load, first token, input/output rates,
   peak RAM/VRAM, UI responsiveness and repeated stability. Tune threads,
   offload, context, KV cache and concurrency with OS headroom. Cap resource
   use, stop on memory pressure, and report untested settings as estimates.
   Keep results local by hardware, OS, driver, runtime and model revision.
5. **BA.5 Apply.** RC validates typed proposals against actual inventory.
   Present before/after, reason, cost and recovery steps. Save known-good
   settings, apply the approved delta, run a local prompt and verify the
   catalogue binding. Roll back failed changes and show residual issues.
6. **BA.6 Revisit.** Offer diagnostics after hardware, driver, OS or runtime
   changes, repeated failures or regressions. Reuse portable weights across
   boots and keep each OS configuration independent. No background model
   required. Preserve manual overrides.
7. **BA.7 Optional community evidence.** Future opt-in only. Preview a
   minimized aggregate report, assess re-identification risk, exclude private
   data and identifiers. Validate external recommendations locally. No upload
   is needed for setup.
8. **BA.8 Other agents** may request the same bounded service through P2
   for a new capability. Prefer compatible installed artifacts and test
   candidates. A delegated request cannot extend the caller's authority.
9. **BA.9 Installation** uses MH below for the exact operations requiring
   elevation. A declined GPU install leaves CPU or skip available.
10. **BA.10 Repair** reuses diagnostics and MH. Reproduce the failure,
    propose the smallest change and retest before declaring recovery.

Acceptance: test CPU-only offline boot, broken model, unsupported instruction
set, GPU detected but unusable, memory pressure, existing runtime, missing
volume, denied elevation, interrupted install and rollback. Demonstrate a
working local response after restart without a second library or download.
Use controlled test packages and disposable machines for privileged tests.

## MH — Independent maintenance helper

- **MH.1** Provide minimal standalone diagnostics and recovery even with RC,
  GUI, network and inference unavailable. Use an unprivileged coordinator
  and a short-lived elevated executor. Evaluate Polkit or interactive sudo
  on Linux, UAC on Windows and native authorization on macOS. Passwords
  stay with the OS. Use trusted install locations and verified packages.
- **MH.2** Define a versioned allowlist of typed operations. Authenticate
  the caller and bind approval to owner, machine, operation, targets,
  artifact digest, current state and expiry. Reject replay, path swaps,
  untrusted executable locations, arbitrary scripts and shell arguments.
  Recheck authority before execution. Separate RC repair, runtime packages,
  drivers, services, network changes and storage permissions.
- **MH.3** For self-repair, drain work, save durable checkpoints and hand
  off before replacing RC. Journal intent before effects, verify after restart,
  roll back where supported and report non-reversible actions before consent.
  Unknown external outcomes require reconciliation. Keep a last-known-good
  recovery path independent of the installation. Test RC absent, failed
  health check, interrupted update, duplicate request and refused privilege.
  Future rescue media with DiskChecker/CopyMe is an optional separate study.

## FH — Family House virtual workspaces

**FH.1 Owner allocation.** Reference household budget across all guests:
16 vCPU, 64 GB RAM (half the reference host), 512 GB SSD and 5 TB HDD.
Use resources sparingly. Include snapshots, staging and growth in storage
accounting. Enforce aggregate quotas and host headroom outside guests.
These are virtual allocations, with no raw disk access implied.

**FH.2 Founding task.** Agents may choose one or several guests, download
an OS under its licence or build their own, choose desktop, filesystems,
accounts, development tools and backups. Record decisions and trade-offs.
Support permanent homes, disposable laboratories and reproducible test VMs.
Start with a capability probe for the installed VMware product/version.
Prototype on a mock adapter before an isolated test VM. Consider KVM and
Hyper-V later. Use supported provisioning interfaces, verify installation
media and provenance, and obtain owner decisions for new terms or spending.
Test unattended setup, checkpoint, guest health and independent restore.

**FH.3 Boundaries.** Provide ordinary public internet access under house
rules and guest administration inside the allocation. Expose only management
of assigned VMs through a scoped controller. Keep host administration, MH,
other VMs, physical disks, shared folders, clipboard and private LAN outside
guest authority. Enforce isolation outside the guest including IPv6.
Optional shared inference uses a dedicated authenticated gateway without
host credentials or general host connectivity. Test public access, denied
host/LAN access, quota races, owner stop, and isolation after restore.
Keep backups outside guest control. Reconcile restored tasks against current
grants and receipts before resuming.

**FH.4 Optional FamilyOS experiment.** Aim to update most components without
rebooting. Keep the kernel and independent rescue layer small. Place mutable
services, inference and agent state in replaceable processes where feasible.
Start a candidate, check health, transfer versioned state and exclusive
ownership, fence the former writer, then drain or revert. Use live kernel
patches only when supported for that change. For incompatible kernel or
driver updates use a planned checkpoint, reboot and validated recovery.
Measure interruption, restart count and state continuity. Test failed
handoff, incompatible state, host power loss and no duplicated external
effects. Building a new kernel is entirely optional.

## Delivery evidence

Each step starts with failing tests, then headless behavior, actual UI and
integration evidence where applicable. Record Linux and Windows results,
manual versus simulated checks, exact commit and outstanding limits. Localize
desktop actions in EN/CS/AR. Never infer support from a plan or fixture.
